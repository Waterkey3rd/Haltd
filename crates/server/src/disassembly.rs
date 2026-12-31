//! Bounded Thumb snapshots shared by the offline CLI, WS and DAP.
use crate::{controller::parse_address, diagnose::Diagnostic};
use haltd_operator::DiscoveredPlugin;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

pub fn offline(
    provider: &DiscoveredPlugin,
    elf: &Path,
    address: &str,
    count: usize,
) -> Result<Value, Diagnostic> {
    let db = Arc::new(symbols::SymbolDb::load_arm32(elf, &Default::default())?);
    let args = json!({"memoryReference":address,"instructionCount":count,"resolveSymbols":true});
    Window::capture(&args, db, None, None, true)?.decode(provider, true)
}

pub(crate) struct Window {
    db: Arc<symbols::SymbolDb>,
    pub(crate) base: u32,
    pub(crate) length: usize,
    address: u32,
    bytes: Vec<u8>,
    count: usize,
    skip: i64,
    resolve: bool,
    source: &'static str,
    stop: Option<String>,
}

impl Window {
    pub(crate) fn capture(
        p: &Value,
        db: Arc<symbols::SymbolDb>,
        session: Option<&mut engine::session::Session>,
        stop: Option<String>,
        web: bool,
    ) -> Result<Self, Diagnostic> {
        let source = if session.is_some() { "target" } else { "elf" };
        let window = Self::plan(p, db, stop, web, source)?;
        let bytes = if let Some(session) = session {
            session.read_code_window(window.base, window.length)?
        } else {
            window
                .db
                .code_slice(window.base, window.length)
                .ok_or("address outside executable ELF sections")?
                .to_vec()
        };
        Ok(window.fill(bytes))
    }

    pub(crate) fn plan(
        p: &Value,
        db: Arc<symbols::SymbolDb>,
        stop: Option<String>,
        web: bool,
        source: &'static str,
    ) -> Result<Self, Diagnostic> {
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
        // Thumb has no reliable backwards decoder. Walk from a known function boundary.
        let base = if skip < 0 {
            db.function_start_at(address)
                .filter(|a| *a <= address && address - *a <= 2048 && a & 1 == 0)
                .ok_or("no nearby function boundary")?
        } else {
            address
        };
        let length = (address - base) as usize + 4 * (count + skip.max(0) as usize);
        if source == "snapshot" && (skip != 0 || count > 64 || !p["stopId"].is_null()) {
            return Err(
                "snapshot expects 1..64 instructions, no stopId or instruction offset".into(),
            );
        }
        Ok(Window {
            base,
            address,
            bytes: Vec::new(),
            length,
            count,
            skip,
            db,
            resolve: web || p["resolveSymbols"] == true,
            source,
            stop,
        })
    }

    pub(crate) fn fill(mut self, mut bytes: Vec<u8>) -> Self {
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
        self.bytes = bytes;
        self
    }
}

impl Window {
    pub(crate) fn decode(
        &self,
        provider: &DiscoveredPlugin,
        web: bool,
    ) -> Result<Value, Diagnostic> {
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
