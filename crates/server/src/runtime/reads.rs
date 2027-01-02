//! Bounded, broker-gated [`symbols::MemoryReader`] shared by `read.truthy`
//! and live `symbols.inspect`. Never bypasses `ControlBroker` admission.

use haltd_catalog::{LivePaths, PreparedInspect, PureVisualizers, ReadAdmissionBudget};
use haltd_contracts::SessionStamp;
use haltd_session::broker::{
    ControlFeedback, FeedbackOutcome, RamRange, RamReadSession, ReadBudget, RequestId, Requester,
};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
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

pub(crate) struct BrokerMemoryReader<'a> {
    session: RamReadSession<'a>,
    runtime: &'a V2Runtime,
    failed: Vec<(u32, usize, String)>,
    budget: ReadBudget,
    ram: Vec<RamRange>,
    db: &'a SymbolDb,
    blocks: Vec<(u32, Vec<u8>, &'static str, Option<i64>)>,
    live_inspect: bool,
    pub failure: Option<ControlFeedback>,
}

#[derive(Clone, Hash, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct InspectItem {
    pub expr: String,
    #[serde(default)]
    pub path: Vec<String>,
}

type FixedPlaces = Arc<Mutex<HashMap<InspectItem, PreparedInspect>>>;
pub(super) struct InspectCache {
    db: Weak<SymbolDb>,
    stamp: SessionStamp,
    rules: PureVisualizers,
    fixed: FixedPlaces,
}

impl V2Runtime {
    /// Replace the cache on rebind or rule reload. An in-flight old request
    /// can only populate its own detached cache. No lock spans probe I/O.
    fn fixed_places(
        &self,
        db: &Arc<SymbolDb>,
        stamp: SessionStamp,
        rules: &PureVisualizers,
    ) -> FixedPlaces {
        let mut cache = self.inspect.lock().expect("inspect cache");
        let weak = Arc::downgrade(db);
        if let Some(c) = cache.as_ref() {
            if c.db.ptr_eq(&weak) && c.stamp == stamp && c.rules == *rules {
                return c.fixed.clone();
            }
        }
        let fixed = FixedPlaces::default();
        *cache = Some(InspectCache {
            db: weak,
            stamp,
            rules: rules.clone(),
            fixed: fixed.clone(),
        });
        fixed
    }

    pub(crate) fn inspect_batch(
        &self,
        db: &Arc<SymbolDb>,
        stamp: SessionStamp,
        rules: &PureVisualizers,
        reads: &mut BrokerMemoryReader<'_>,
        items: &[InspectItem],
        depth: usize,
        limit: usize,
    ) -> Vec<Result<symbols::InspectNode, String>> {
        let fixed = self.fixed_places(db, stamp, rules);
        let mut paths = LivePaths::default();
        let plans: Vec<Result<PreparedInspect, String>> = items
            .iter()
            .map(|item| {
                if let Some(plan) = fixed.lock().expect("fixed places").get(item).cloned() {
                    return Ok(plan);
                }
                let plan = rules
                    .prepare_live(
                        db,
                        reads,
                        &item.expr,
                        &item.path,
                        ReadAdmissionBudget::default(),
                        &mut paths,
                    )
                    .map_err(|e| e.to_string())?;
                if plan.fixed() {
                    let mut cache = fixed.lock().expect("fixed places");
                    if cache.len() >= 1024 {
                        cache.clear();
                    }
                    cache.insert(item.clone(), plan.clone());
                }
                Ok(plan)
            })
            .collect();
        let spans: Vec<_> = plans
            .iter()
            .filter_map(|p| p.as_ref().ok()?.span())
            .filter(|&(a, n)| {
                n > 0
                    && n <= reads.budget.max_bytes
                    && reads.ram.iter().any(|r| r.contains_span(a, n))
                    && reads.cached(a, n).is_none()
            })
            .collect();
        reads.fetch(&spans);
        plans
            .into_iter()
            .map(|plan| {
                let mut node = rules
                    .render_live(db, reads, plan?, depth, limit)
                    .map_err(|e| e.to_string())?;
                node.writable = node.scalar_kind.is_some()
                    && node.raw_address.zip(node.size).is_some_and(|(addr, size)| {
                        (1..=8).contains(&size)
                            && reads
                                .ram
                                .iter()
                                .any(|range| range.contains_span(addr, size as usize))
                    });
                Ok(node)
            })
            .collect()
    }

    pub(crate) fn broker_reads<'a>(
        &'a self,
        db: &'a SymbolDb,
        stamp: SessionStamp,
        id: RequestId,
        requester: Requester,
        live_inspect: bool,
    ) -> BrokerMemoryReader<'a> {
        BrokerMemoryReader {
            session: self
                .broker
                .ram_read_session(id, requester, stamp, db.hash()),
            runtime: self,
            failed: Vec::new(),
            budget: self.broker.read_budget(),
            ram: self.broker.ram_ranges(),
            db,
            blocks: Vec::new(),
            live_inspect,
            failure: None,
        }
    }
}

impl BrokerMemoryReader<'_> {
    fn cached(&self, addr: u32, len: usize) -> Option<Result<&[u8], String>> {
        for (base, bytes, ..) in &self.blocks {
            if let Some(off) = addr.checked_sub(*base).map(|n| n as usize) {
                if let Some(slice) = bytes.get(off..off.saturating_add(len)) {
                    return Some(Ok(slice));
                }
            }
        }
        self.failed
            .iter()
            .find(|(a, n, _)| {
                addr.checked_sub(*a)
                    .is_some_and(|off| (off as usize).saturating_add(len) <= *n)
            })
            .map(|(_, _, e)| Err(e.clone()))
    }

    fn fetch(&mut self, spans: &[(u32, usize)]) {
        if spans.is_empty() || self.failure.is_some() {
            return;
        }
        let mut issued = Vec::new();
        let results = if self.live_inspect {
            self.session.scatter(spans, |blocks| {
                issued.extend_from_slice(blocks);
                self.runtime.hardware().read_ram_batch(blocks)
            })
        } else {
            debug_assert_eq!(spans.len(), 1);
            vec![self.session.read(spans[0].0, spans[0].1, |a, n| {
                self.runtime.hardware().read_ram(a, n)
            })]
        };
        for (i, fb) in results.into_iter().enumerate() {
            match fb.outcome {
                FeedbackOutcome::RamRead {
                    addr,
                    bytes,
                    origin,
                    captured_at_ns,
                    stale: false,
                    ..
                } => self
                    .blocks
                    .push((addr, bytes, origin.as_str(), Some(captured_at_ns))),
                FeedbackOutcome::Denied {
                    code: haltd_session::broker::DenyCode::InvalidRequest,
                    ref detail,
                } if issued.get(i).is_some() => {
                    let (a, n) = issued[i];
                    self.failed.push((a, n, detail.to_string()));
                }
                _ => {
                    self.failure = Some(fb);
                    break;
                }
            }
        }
    }

    pub fn is_current(&self) -> bool {
        self.session.is_current()
    }

    pub fn finish(self) -> Result<ReadSummary, String> {
        if !self.session.is_current() {
            return Err("stale expression binding".into());
        }
        if self.failure.is_some() {
            return Err("expression read rejected".into());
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

impl MemoryReader for BrokerMemoryReader<'_> {
    fn read(&mut self, addr: u32, out: &mut [u8]) -> Result<(), String> {
        if out.is_empty() {
            return Ok(());
        }
        if let Some(bytes) = self.cached(addr, out.len()) {
            out.copy_from_slice(bytes?);
            return Ok(());
        }
        let in_ram = self.ram.iter().any(|r| r.contains_span(addr, out.len()));
        if self.live_inspect && !in_ram {
            if let Some(bytes) = self.db.rodata_slice(addr, out.len()) {
                out.copy_from_slice(bytes);
                self.blocks
                    .push((addr, bytes.to_vec(), "ELF .rodata", None));
                return Ok(());
            }
            return Err("outside approved RAM and ELF rodata".into());
        }
        self.fetch(&[(addr, out.len())]);
        out.copy_from_slice(
            self.cached(addr, out.len())
                .ok_or("expression read rejected")??,
        );
        Ok(())
    }
}
