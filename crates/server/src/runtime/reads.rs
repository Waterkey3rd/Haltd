//! Bounded, broker-gated [`symbols::MemoryReader`] shared by `read.truthy`
//! and live `symbols.inspect`. Never bypasses `ControlBroker` admission.

use haltd_contracts::SessionStamp;
use haltd_session::broker::{
    ControlFeedback, FeedbackOutcome, RamRange, RamReadSession, ReadBudget, RequestId, Requester,
};
use serde::Serialize;
use symbols::{MemoryReader, SymbolDb};

use super::V2Runtime;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadSummary {
    pub origin: Option<String>,
    pub captured_at_ns: Option<i64>,
    pub age_ns: Option<i64>,
    pub stale: bool,
}

pub(crate) struct BrokerMemoryReader<'a, F> {
    session: RamReadSession<'a>,
    fetch: F,
    budget: ReadBudget,
    ram: Vec<RamRange>,
    db: &'a SymbolDb,
    blocks: Vec<(u32, Vec<u8>, &'static str, Option<i64>)>,
    allow_elf: bool,
    pub failure: Option<ControlFeedback>,
    error: Option<String>,
}

impl V2Runtime {
    pub(crate) fn broker_reads<'a>(
        &'a self,
        db: &'a SymbolDb,
        stamp: SessionStamp,
        id: RequestId,
        requester: Requester,
        allow_elf: bool,
    ) -> BrokerMemoryReader<'a, impl FnMut(u32, usize) -> Result<Vec<u8>, String> + 'a> {
        BrokerMemoryReader {
            session: self
                .broker
                .ram_read_session(id, requester, stamp, db.hash()),
            fetch: move |addr, len| self.hardware().read_ram(addr, len),
            budget: self.broker.read_budget(),
            ram: self.broker.ram_ranges(),
            db,
            blocks: Vec::new(),
            allow_elf,
            failure: None,
            error: None,
        }
    }
}

impl<F: FnMut(u32, usize) -> Result<Vec<u8>, String>> BrokerMemoryReader<'_, F> {
    pub fn is_current(&self) -> bool {
        self.session.is_current()
    }

    pub fn finish(self) -> Result<ReadSummary, String> {
        if !self.session.is_current() {
            return Err("stale expression binding".into());
        }
        if let Some(err) = self.error {
            return Err(err);
        }
        let now = self.session.now_ns();
        let (mut origins, mut captured_min, mut age_max, mut stale) =
            (Vec::new(), None, None, false);
        for (_, _, origin, captured) in &self.blocks {
            if !origins.contains(origin) {
                origins.push(*origin);
            }
            if let Some(t) = *captured {
                captured_min = Some(captured_min.map_or(t, |m: i64| m.min(t)));
                let age = now.saturating_sub(t).max(0);
                age_max = Some(age_max.map_or(age, |m: i64| m.max(age)));
                stale |= age as u64 > self.budget.cache_fresh_ns;
            }
        }
        Ok(ReadSummary {
            origin: (!origins.is_empty()).then(|| origins.join(" + ")),
            captured_at_ns: captured_min,
            age_ns: age_max,
            stale,
        })
    }
}

impl<F: FnMut(u32, usize) -> Result<Vec<u8>, String>> MemoryReader for BrokerMemoryReader<'_, F> {
    fn read(&mut self, addr: u32, out: &mut [u8]) -> Result<(), String> {
        if let Some(err) = &self.error {
            return Err(err.clone());
        }
        if out.is_empty() {
            return Ok(());
        }
        for (base, bytes, _, _) in &self.blocks {
            if let Some(off) = addr.checked_sub(*base).map(|s| s as usize) {
                if off.checked_add(out.len()).is_some_and(|e| e <= bytes.len()) {
                    out.copy_from_slice(&bytes[off..off + out.len()]);
                    return Ok(());
                }
            }
        }
        let in_ram = self.ram.iter().any(|r| r.contains_span(addr, out.len()));
        if self.allow_elf && !in_ram {
            if let Some(bytes) = self.db.rodata_slice(addr, out.len()) {
                out.copy_from_slice(bytes);
                self.blocks
                    .push((addr, bytes.to_vec(), "ELF .rodata", None));
                return Ok(());
            }
        }
        let fb = self.session.read(addr, out.len(), &mut self.fetch);
        match fb.outcome {
            FeedbackOutcome::RamRead {
                bytes,
                origin,
                captured_at_ns,
                stale: false,
                ..
            } if bytes.len() == out.len() => {
                out.copy_from_slice(&bytes);
                self.blocks
                    .push((addr, bytes, origin.as_str(), Some(captured_at_ns)));
                Ok(())
            }
            _ => {
                self.failure = Some(fb);
                self.error = Some("expression read rejected".into());
                Err("expression read rejected".into())
            }
        }
    }
}
