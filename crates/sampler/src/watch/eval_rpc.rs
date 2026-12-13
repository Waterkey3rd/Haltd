use probe_api::actor::Priority;
use probe_api::{AccessWidth, Probe};
use serde_json::{json, Value};
use symbols::Evaluated;

use crate::codec::Scalar;
use crate::{ProbeMemory, Sampler};

use super::render::{
    eval_for_watch, format_bit_range, format_hex_addr, little_endian, resolve_evaluated,
    EvaluatedTick,
};
use super::EvalReadRequest;

impl Sampler {
    /// One-shot non-halting read of an expression or `0x...` memory address.
    pub fn eval_read(&self, target: &str, count: usize, width: usize) -> Result<Value, String> {
        let bound = self.bound().ok_or("no target is connected")?;
        if let Some(addr) = parse_hex_addr(target) {
            let (item_count, access, total) = validate_hex_read(count, width)?;
            let bytes = bound
                .binding
                .handle
                .call_blocking(Priority::P3, move |probe: &mut dyn Probe| {
                    let mut buf = vec![0u8; total];
                    probe.read_mem(addr, &mut buf, access).map(|()| buf)
                })
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            return Ok(format_hex_read(target, addr, width, item_count, &bytes));
        }

        let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
        let tick = eval_for_watch(&bound, target, &mut memory, false)?;
        format_eval_tick(target, tick)
    }

    /// Batch non-halting read of multiple memory ranges or expressions.
    /// Contiguous or non-contiguous hex-address reads share a single probe actor job.
    pub fn eval_read_batch(&self, items: &[EvalReadRequest]) -> Result<Value, String> {
        let bound = self.bound().ok_or("no target is connected")?;
        let mut results: Vec<Option<Value>> = vec![None; items.len()];
        let mut hex_jobs: Vec<(usize, u32, usize, usize, AccessWidth, usize)> = Vec::new();
        let mut expr_indices: Vec<usize> = Vec::new();

        for (idx, item) in items.iter().enumerate() {
            if let Some(addr) = parse_hex_addr(&item.target) {
                match validate_hex_read(item.count, item.width) {
                    Ok((item_count, access, total)) => {
                        hex_jobs.push((idx, addr, item_count, item.width, access, total));
                    }
                    Err(err) => {
                        results[idx] = Some(json!({
                            "ok": false,
                            "target": item.target,
                            "error": err,
                        }));
                    }
                }
            } else {
                expr_indices.push(idx);
            }
        }

        if !hex_jobs.is_empty() {
            let probe_plan: Vec<(usize, u32, AccessWidth, usize)> = hex_jobs
                .iter()
                .map(|&(idx, addr, _, _, access, total)| (idx, addr, access, total))
                .collect();
            let raw_reads = bound
                .binding
                .handle
                .call_blocking(Priority::P3, move |probe: &mut dyn Probe| {
                    probe_plan
                        .into_iter()
                        .map(|(idx, addr, access, total)| {
                            let mut buf = vec![0u8; total];
                            let res = probe
                                .read_mem(addr, &mut buf, access)
                                .map(|()| buf)
                                .map_err(|e| e.to_string());
                            (idx, res)
                        })
                        .collect::<Vec<_>>()
                })
                .map_err(|e| e.to_string())?;

            for ((idx, addr, item_count, width, _, _), (_, res)) in
                hex_jobs.into_iter().zip(raw_reads)
            {
                let target = &items[idx].target;
                results[idx] = Some(match res {
                    Ok(bytes) => {
                        let mut val = format_hex_read(target, addr, width, item_count, &bytes);
                        val["ok"] = json!(true);
                        val
                    }
                    Err(err) => json!({
                        "ok": false,
                        "target": target,
                        "error": err,
                    }),
                });
            }
        }

        if !expr_indices.is_empty() {
            let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
            for idx in expr_indices {
                let target = &items[idx].target;
                let entry = match eval_for_watch(&bound, target, &mut memory, false)
                    .and_then(|tick| format_eval_tick(target, tick))
                {
                    Ok(mut val) => {
                        val["ok"] = json!(true);
                        val
                    }
                    Err(err) => json!({
                        "ok": false,
                        "target": target,
                        "error": err,
                    }),
                };
                results[idx] = Some(entry);
            }
        }

        let out: Vec<Value> = results
            .into_iter()
            .map(|entry| entry.unwrap_or(Value::Null))
            .collect();
        Ok(json!({ "items": out }))
    }

    /// One-shot write to an expression or `0x...` memory address.
    pub fn eval_write(&self, target: &str, value: &str, width: usize) -> Result<Value, String> {
        let bound = self.bound().ok_or("no target is connected")?;
        if let Some(addr) = parse_hex_addr(target) {
            let access = access_width_for(width)?;
            let encoded = parse_raw_int(value, width)?;
            let raw = encoded.to_le_bytes();
            bound
                .binding
                .handle
                .call_blocking(Priority::P3, move |probe: &mut dyn Probe| {
                    probe.write_mem(addr, &raw[..width], access)
                })
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if let Ok(mut table) = self.watches.table.lock() {
                table.refresh_all = true;
            }
            let hex_val = format!("0x{encoded:0width$x}", width = width * 2);
            return Ok(json!({
                "target": target,
                "address": format_hex_addr(addr),
                "width": width,
                "value": encoded.to_string(),
                "rawHex": hex_val,
            }));
        }

        let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
        let evaluated = resolve_evaluated(&bound, target, &mut memory)?;
        let Evaluated::Place(place) = evaluated else {
            return Err("only writable memory-backed variables can be set".to_owned());
        };
        let scalar =
            Scalar::of(&bound.binding.db, &place).ok_or("only numeric values can be written")?;
        Self::write_scalar(&bound, place, scalar, value)?;
        if let Ok(mut table) = self.watches.table.lock() {
            table.refresh_all = true;
        }
        self.eval_read(target, 1, 4)
    }

    /// Evaluate a C/C++ expression to a truthy scalar using the exact same
    /// evaluator semantics as `haltd wait-for` / `haltd assert`.
    pub fn eval_truthy(&self, expr: &str) -> Result<(bool, String), String> {
        let bound = self.bound().ok_or("no target is connected")?;
        let parsed = symbols::parse(expr).map_err(|e| e.to_string())?;
        let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
        let rules = bound.rules.lock().expect("rules lock");
        let virtuals = rules.as_ref().map(|r| r as &dyn symbols::VirtualMembers);
        let num = bound
            .binding
            .db
            .evaluate_number_virtual(&parsed, &mut memory, &[], virtuals)
            .map_err(|e| e.to_string())?;
        Ok((num.is_true(), num.to_string()))
    }
}

fn validate_hex_read(count: usize, width: usize) -> Result<(usize, AccessWidth, usize), String> {
    let access = access_width_for(width)?;
    let item_count = count.clamp(1, 4096);
    let total = item_count
        .checked_mul(width)
        .ok_or_else(|| "read size overflow".to_owned())?;
    Ok((item_count, access, total))
}

fn format_hex_read(
    target: &str,
    addr: u32,
    width: usize,
    item_count: usize,
    bytes: &[u8],
) -> Value {
    let values: Vec<u32> = bytes
        .chunks(width)
        .map(|chunk| little_endian(chunk) as u32)
        .collect();
    let hex_values: Vec<String> = values
        .iter()
        .map(|v| format!("0x{v:0width$x}", width = width * 2))
        .collect();
    json!({
        "target": target,
        "address": format_hex_addr(addr),
        "width": width,
        "count": item_count,
        "values": values,
        "hexValues": hex_values,
        "value": if hex_values.len() == 1 { hex_values[0].clone() } else { hex_values.join(" ") },
        "rawHex": hex_values.first().cloned(),
    })
}

fn format_eval_tick(target: &str, tick: EvaluatedTick) -> Result<Value, String> {
    match tick {
        EvaluatedTick::Place {
            place,
            rendered,
            type_name,
            ..
        } => {
            if let Some(err) = rendered.error {
                return Err(err);
            }
            Ok(json!({
                "target": target,
                "value": rendered.value,
                "type": type_name,
                "address": format_hex_addr(place.addr),
                "bitRange": format_bit_range(&place),
                "size": rendered.size,
                "rawHex": rendered.raw_hex,
                "scalarKind": rendered.scalar_kind,
            }))
        }
        EvaluatedTick::Computed {
            type_name,
            value,
            raw_hex,
            scalar_kind,
            size,
        } => Ok(json!({
            "target": target,
            "value": value,
            "type": type_name,
            "address": Value::Null,
            "bitRange": Value::Null,
            "size": size,
            "rawHex": raw_hex,
            "scalarKind": scalar_kind,
        })),
    }
}

fn parse_hex_addr(text: &str) -> Option<u32> {
    let digits = text
        .trim()
        .strip_prefix("0x")
        .or_else(|| text.trim().strip_prefix("0X"))?;
    u32::from_str_radix(digits, 16).ok()
}

fn access_width_for(width: usize) -> Result<AccessWidth, String> {
    match width {
        1 => Ok(AccessWidth::U8),
        2 => Ok(AccessWidth::U16),
        4 => Ok(AccessWidth::U32),
        _ => Err(format!("unsupported width {width}; expected 1, 2, or 4")),
    }
}

fn parse_raw_int(text: &str, width: usize) -> Result<u64, String> {
    let s = text.trim();
    let val: i128 = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).map_err(|_| format!("invalid hex value {text:?}"))?
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2).map_err(|_| format!("invalid binary value {text:?}"))?
    } else {
        s.parse::<i128>()
            .map_err(|_| format!("invalid integer value {text:?}"))?
    };
    let bits = (width * 8) as u32;
    let max_u = (1i128 << bits) - 1;
    let min_s = -(1i128 << (bits - 1));
    if val < min_s || val > max_u {
        return Err(format!("{text} does not fit in {bits} bits"));
    }
    Ok((val as u64) & (max_u as u64))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use symbols::SymbolDb;

    use super::*;

    #[test]
    fn hex_address_and_raw_int_parsing_check_widths() {
        assert_eq!(parse_hex_addr("0x20000000"), Some(0x2000_0000));
        assert_eq!(parse_hex_addr("1234"), None);
        assert_eq!(parse_raw_int("0xff", 1), Ok(255));
        assert_eq!(parse_raw_int("-1", 1), Ok(255));
        assert!(parse_raw_int("256", 1).is_err());
        assert_eq!(parse_raw_int("0b1010", 2), Ok(10));
    }

    #[test]
    fn eval_read_batch_reads_non_contiguous_blocks_in_single_actor_call() {
        let mut mock = probe_mock::MockProbe::new();
        let mut region_a = vec![0u8; 16];
        region_a[0..4].copy_from_slice(&1.5f32.to_le_bytes());
        region_a[4..8].copy_from_slice(&(-2.25f32).to_le_bytes());
        let mut region_b = vec![0u8; 8];
        region_b[0..2].copy_from_slice(&0x1234u16.to_le_bytes());
        mock.add_region(0x2000_0000, region_a);
        mock.add_region(0x2000_1000, region_b);

        let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
        let handle = actor.handle();
        let probe = handle
            .call_blocking(Priority::P0, |p| p.info())
            .expect("probe info");

        let elf_path =
            std::env::temp_dir().join(format!("haltd-watch-batch-test-{}.elf", std::process::id()));
        let mut hdr = vec![0u8; 52];
        hdr[0..4].copy_from_slice(b"\x7fELF");
        hdr[4] = 1;
        hdr[5] = 1;
        hdr[6] = 1;
        hdr[16..18].copy_from_slice(&2u16.to_le_bytes());
        hdr[18..20].copy_from_slice(&40u16.to_le_bytes());
        hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
        hdr[40..42].copy_from_slice(&52u16.to_le_bytes());
        std::fs::write(&elf_path, hdr).expect("write minimal ELF");
        let db = Arc::new(
            SymbolDb::load(
                &elf_path,
                &symbols::LoadOptions {
                    cache_dir: None,
                    no_cache: true,
                },
            )
            .expect("load minimal ELF"),
        );
        let _ = std::fs::remove_file(&elf_path);

        let sampler = Sampler::new(Arc::new(tsdb::Tsdb::default()));
        sampler.bind(crate::Binding {
            handle: handle.clone(),
            db,
            device: "STM32F103C8".to_owned(),
            elf: elf_path,
            speed_khz: 4000,
            probe,
            memory: Vec::new(),
            visualizer_files: Vec::new(),
            config: crate::SamplingConfig::default(),
            rtt_config: None,
            rtt_auto: crate::RttAuto::default(),
            workspace: None,
        });

        let before_p3 = handle.stats()[Priority::P3 as usize].executed;
        let reply = sampler
            .eval_read_batch(&[
                EvalReadRequest {
                    target: "0x20000000".to_owned(),
                    count: 2,
                    width: 4,
                },
                EvalReadRequest {
                    target: "0x20001000".to_owned(),
                    count: 1,
                    width: 2,
                },
                EvalReadRequest {
                    target: "0x20000000".to_owned(),
                    count: 1,
                    width: 3, // invalid width isolated to this item
                },
                EvalReadRequest {
                    target: "0x20009000".to_owned(),
                    count: 1,
                    width: 4, // unmapped address isolated to this item
                },
            ])
            .expect("batch read succeeds");
        let after_p3 = handle.stats()[Priority::P3 as usize].executed;
        assert_eq!(after_p3 - before_p3, 1);

        let items = reply["items"].as_array().expect("items array");
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["ok"], json!(true));
        assert_eq!(items[0]["values"][0], json!(1.5f32.to_bits()));
        assert_eq!(items[0]["values"][1], json!((-2.25f32).to_bits()));
        assert_eq!(items[1]["ok"], json!(true));
        assert_eq!(items[1]["values"][0], json!(0x1234));
        assert_eq!(items[1]["hexValues"][0], json!("0x1234"));
        assert_eq!(items[2]["ok"], json!(false));
        assert!(items[2]["error"]
            .as_str()
            .unwrap()
            .contains("unsupported width"));
        assert_eq!(items[3]["ok"], json!(false));
        assert!(!items[3]["error"].as_str().unwrap().is_empty());

        sampler.unbind();
        let _ = actor.shutdown();
    }

    #[test]
    fn eval_truthy_requires_target_and_matches_scalar_truthiness() {
        let sampler = Sampler::new(Arc::new(tsdb::Tsdb::default()));
        assert_eq!(
            sampler.eval_truthy("1 == 1").unwrap_err(),
            "no target is connected"
        );

        let mut mock = probe_mock::MockProbe::new();
        mock.add_region(0x2000_0000, 7u32.to_le_bytes().to_vec());
        let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
        let handle = actor.handle();
        let probe = handle
            .call_blocking(Priority::P0, |p| p.info())
            .expect("probe info");

        let elf_path =
            std::env::temp_dir().join(format!("haltd-watch-truthy-{}.elf", std::process::id()));
        let mut hdr = vec![0u8; 52];
        hdr[0..4].copy_from_slice(b"\x7fELF");
        hdr[4] = 1;
        hdr[5] = 1;
        hdr[6] = 1;
        hdr[16..18].copy_from_slice(&2u16.to_le_bytes());
        hdr[18..20].copy_from_slice(&40u16.to_le_bytes());
        hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
        hdr[40..42].copy_from_slice(&52u16.to_le_bytes());
        std::fs::write(&elf_path, hdr).expect("write minimal ELF");
        let db = Arc::new(
            SymbolDb::load(
                &elf_path,
                &symbols::LoadOptions {
                    cache_dir: None,
                    no_cache: true,
                },
            )
            .expect("load minimal ELF"),
        );
        let _ = std::fs::remove_file(&elf_path);

        sampler.bind(crate::Binding {
            handle: handle.clone(),
            db,
            device: "STM32F103C8".to_owned(),
            elf: elf_path,
            speed_khz: 4000,
            probe,
            memory: Vec::new(),
            visualizer_files: Vec::new(),
            config: crate::SamplingConfig::default(),
            rtt_config: None,
            rtt_auto: crate::RttAuto::default(),
            workspace: None,
        });

        assert_eq!(
            sampler.eval_truthy("1 + 1 == 2"),
            Ok((true, "1".to_owned()))
        );
        assert_eq!(sampler.eval_truthy("0"), Ok((false, "0".to_owned())));
        assert_eq!(
            sampler.eval_truthy("*((unsigned int*)0x20000000) == 7"),
            Ok((true, "1".to_owned()))
        );

        sampler.unbind();
        let _ = actor.shutdown();
    }
}
