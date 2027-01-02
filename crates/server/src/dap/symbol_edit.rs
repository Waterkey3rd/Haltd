//! Typed expression edits for the paired operator.
use haltd_catalog::{LivePaths, ReadAdmissionBudget};
use haltd_contracts::SessionStamp;
use haltd_session::broker::{RamRange, Requester};
use probe_api::actor::Priority;
use probe_api::memory::{write_bits_direct, BitFieldSpec};
use probe_api::{AccessWidth, Probe};
use serde_json::{json, Value};
use symbols::{MemoryReader, Scalar, SymbolDb};

use super::{Dap, Handled};

struct EditMemory<'a> {
    probe: &'a mut dyn Probe,
    db: &'a SymbolDb,
    ranges: &'a [RamRange],
}

impl MemoryReader for EditMemory<'_> {
    fn read(&mut self, addr: u32, out: &mut [u8]) -> Result<(), String> {
        if self
            .ranges
            .iter()
            .any(|range| range.contains_span(addr, out.len()))
        {
            self.probe
                .read_mem(addr, out, AccessWidth::Auto)
                .map_err(|error| error.to_string())
        } else if let Some(bytes) = self.db.rodata_slice(addr, out.len()) {
            out.copy_from_slice(bytes);
            Ok(())
        } else {
            Err("expression reads require plain RAM or ELF rodata".into())
        }
    }
}

impl Dap {
    pub(super) fn edit_symbol(
        &mut self,
        params: &Value,
        owner: &Requester,
        stamp: SessionStamp,
    ) -> Handled {
        let expr = params["expr"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or("invalid expression")?
            .to_owned();
        let path: Vec<String> =
            serde_json::from_value(params["path"].clone()).map_err(|_| "invalid symbol path")?;
        if path.len() > 32 || path.iter().map(String::len).sum::<usize>() > 4096 {
            return Err("symbol path exceeds edit budget".into());
        }
        let value = params["value"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 256)
            .ok_or("invalid edit value")?
            .to_owned();
        let expected = params["address"]
            .as_str()
            .ok_or("missing displayed address")?;
        let expected = super::parse_address(expected, 0)?;
        let target = self.sampler.capture_target().ok_or("no target bound")?;
        let db = target.symbols;
        if params["firmwareDigest"] != db.hash() {
            return Err("stale firmware".into());
        }
        let rules = target.visualizers.unwrap_or_default();
        let runtime = self.preview.clone();
        let handle = self.session()?.probe_handle();
        let broker = runtime.broker();
        let result = broker
            .with_dap_ram_edit(owner, stamp, |ranges| {
                let runtime = runtime.clone();
                handle.call_blocking(Priority::P3, move |probe| {
                    let plan = rules
                        .prepare_live(
                            &db,
                            &mut EditMemory {
                                probe,
                                db: &db,
                                ranges: &ranges,
                            },
                            &expr,
                            &path,
                            ReadAdmissionBudget::default(),
                            &mut LivePaths::default(),
                        )
                        .map_err(|error| error.to_string())?;
                    let place = plan.place().ok_or("expression has no writable location")?;
                    let scalar = Scalar::of(&db, &place)
                        .ok_or("expand this value to edit a scalar field")?;
                    if place.addr != expected {
                        return Err("target address changed since the row was displayed".into());
                    }
                    if !ranges
                        .iter()
                        .any(|r| r.contains_span(place.addr, scalar.size as usize))
                    {
                        return Err("writes require an approved plain RAM span".into());
                    }
                    let raw = db.encode_place_value(&place, &value)?;
                    if symbols::classify_scalar_kind(&db, &place) == Some("bool") && raw > 1 {
                        return Err("expected true, false, 1 or 0".into());
                    }
                    if runtime.broker().stamp() != stamp {
                        return Err("session changed before edit".into());
                    }
                    let bits = scalar.bits.map(|bits| BitFieldSpec {
                        bit_offset: bits.bit_offset,
                        bit_size: bits.bit_size,
                    });
                    Ok::<_, String>(write_bits_direct(
                        probe,
                        place.addr,
                        scalar.size as usize,
                        bits,
                        raw,
                    ))
                })
            })
            .map_err(|error| error.to_string())?
            .map_err(super::fail)??;
        if let Err(error) = result {
            let reason = format!("symbol write outcome uncertain: {error}");
            self.fail_debug_operation(reason.clone());
            return Err(reason.into());
        }
        if broker.stamp() != stamp {
            return Err("session changed during edit".into());
        }
        self.session()?.invalidate_cached_values();
        self.client
            .event("invalidated", json!({"areas":["variables"]}));
        Ok(json!({"written":true}))
    }
}
