//! Capture on the owning controller. Decode immutable bytes off the probe thread.
use super::{parse_address, Dap, Diagnostic, Handled};
use haltd_operator::DiscoveredPlugin;
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc};

struct Window {
    db: Arc<symbols::SymbolDb>,
    base: u32,
    address: u32,
    bytes: Vec<u8>,
    count: usize,
    skip: i64,
    resolve: bool,
    source: &'static str,
    stop: Option<String>,
}

impl Dap {
    pub(super) fn disassemble(
        &mut self,
        args: &Value,
        web: bool,
        reply: impl FnOnce(Handled) + Send + 'static,
    ) {
        let plugins = self.preview.plugins().clone();
        let Some(provider) = plugins.decoder.lock().unwrap().clone() else {
            return reply(Err("enable a decoder plugin first".into()));
        };
        if plugins.decoding.swap(true, Ordering::AcqRel) {
            return reply(Err("decoder busy".into()));
        }
        let window = match self.controller_io(|dap| dap.capture_code(args, web)) {
            Ok(w) => w,
            Err(e) => {
                plugins.decoding.store(false, Ordering::Release);
                return reply(Err(e));
            }
        };
        let epoch = Arc::downgrade(&self.core.code_epoch);
        std::thread::spawn(move || {
            let result = window.decode(&provider, web);
            let current = epoch.upgrade().is_some()
                && plugins
                    .decoder
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &provider));
            plugins.decoding.store(false, Ordering::Release);
            reply(if current {
                result
            } else {
                Err("stale disassembly window".into())
            });
        });
    }

    fn capture_code(&mut self, p: &Value, web: bool) -> Result<Window, Diagnostic> {
        let source = if web {
            match p["source"].as_str() {
                Some("elf") => "elf",
                Some("target") => "target",
                _ => return Err("expected elf or target".into()),
            }
        } else {
            "target"
        };
        let stop = self.core.active_stop.map(|id| id.to_string());
        if source == "target"
            && (stop.is_none() || (web && p["stopId"] != stop.as_deref().unwrap()))
        {
            return Err("expected current halted stop".into());
        }
        let integer = |key: &str| {
            if p[key].is_null() {
                Ok(0)
            } else {
                p[key].as_i64().ok_or("expected integer offset")
            }
        };
        let address = parse_address(
            p["memoryReference"]
                .as_str()
                .ok_or("missing memoryReference")?,
            integer("offset")?,
        )?;
        let skip = integer("instructionOffset")?;
        let count = p["instructionCount"]
            .as_u64()
            .filter(|n| (1..=256).contains(n))
            .ok_or("expected 1..256 instructions")? as usize;
        if address & 1 != 0 || skip.unsigned_abs() > 256 {
            return Err("unaligned address or excessive instruction offset".into());
        }
        let session = self.session()?;
        let db = session.symbols().clone();
        // Thumb has no reliable backwards decoder. Walk from a known function boundary.
        let base = if skip < 0 {
            db.function_start_at(address)
                .filter(|a| *a <= address && address - *a <= 2048 && a & 1 == 0)
                .ok_or("no nearby function boundary")?
        } else {
            address
        };
        let length = (address - base) as usize + 4 * (count + skip.max(0) as usize);
        let mut bytes = if source == "elf" {
            db.code_slice(base, length)
                .ok_or("address outside executable ELF sections")?
                .to_vec()
        } else {
            session.read_code_window(base, length)?
        };
        // Never present a truncated 32-bit prefix to the provider as a 16-bit row.
        let mut end = 0;
        while end + 2 <= bytes.len() {
            let half = u16::from_le_bytes([bytes[end], bytes[end + 1]]);
            let size = if symbols::is_thumb_32(half) { 4 } else { 2 };
            if end + size > bytes.len() {
                break;
            }
            end += size;
        }
        bytes.truncate(end);
        Ok(Window {
            base,
            address,
            bytes,
            count,
            skip,
            db,
            resolve: web || p["resolveSymbols"] == true,
            source,
            stop,
        })
    }
}

impl Window {
    fn decode(&self, provider: &DiscoveredPlugin, web: bool) -> Handled {
        let rows = provider.manifest.decode(
            &provider.manifest_path,
            &provider.trust_digest,
            self.base,
            &self.bytes,
        )?;
        let anchor = rows
            .iter()
            .position(|row| row.offset == (self.address - self.base) as usize)
            .ok_or("not an instruction boundary")?;
        let start = anchor as i64 + self.skip;
        let mut instructions = Vec::with_capacity(self.count);
        for row in &rows {
            let data = &self.bytes[row.offset..row.offset + row.size];
            let wide = symbols::is_thumb_32(u16::from_le_bytes([data[0], data[1]]));
            if wide != (row.size == 4) {
                return Err("inconsistent Thumb instruction width".into());
            }
        }
        for i in start..start + self.count as i64 {
            let Some(row) = rows.get(i as usize) else {
                let address = if i < 0 {
                    self.base.saturating_sub((-i * 2) as u32)
                } else {
                    let end = rows.last().map_or(0, |r| r.offset + r.size);
                    self.base
                        .saturating_add((end + 2 * (i as usize - rows.len())) as u32)
                };
                instructions.push(json!({"address":format!("{address:#010x}"),"instruction":"<unavailable>","presentationHint":"invalid"}));
                continue;
            };
            let address = self.base + row.offset as u32;
            let data = &self.bytes[row.offset..row.offset + row.size];
            let hex = data
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            let mut out = json!({"address":format!("{address:#010x}"),"instructionBytes":hex,
                "instruction":format!("{} {}",row.mnemonic,row.operands).trim_end()});
            if self.resolve {
                if let Some(symbol) = self.db.symbol_at(address) {
                    out["symbol"] = json!(symbol);
                }
            }
            instructions.push(out);
        }
        let mut result = json!({"instructions":instructions});
        if web {
            result["source"] = json!(self.source);
            result["stopId"] = json!(self.stop);
        }
        Ok(result)
    }
}
