//! Transient requests for a grant, never a queue of writes. Only DAP can
//! consume a request. The broker still validates the actual grant and write.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::PreviewRuntime;
use haltd_contracts::SessionStamp;
use haltd_session::broker::{
    BrokerPhase, ClientRole, ParamGrantSpec, ParamPlaceSpec, Requester, TargetIdentity,
};
use serde_json::{json, Value};
use symbols::SymbolDb;

pub(super) struct Proposal {
    ticket: u64,
    requester: Requester,
    stamp: SessionStamp,
    target: TargetIdentity,
    symbol: String,
    addr: u32,
    size: u8,
    value: f64,
    created: Instant,
}

#[derive(Default)]
pub(super) struct Proposals(Mutex<Vec<Proposal>>);

impl PreviewRuntime {
    fn current_proposals(&self) -> std::sync::MutexGuard<'_, Vec<Proposal>> {
        let mut queue = self.proposals.0.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = self.broker.stamp();
        let target = self.broker.target();
        queue.retain(|p| {
            p.stamp == stamp && p.target == target && p.created.elapsed() < Duration::from_secs(60)
        });
        queue
    }

    pub(crate) fn request_param(
        &self,
        db: &SymbolDb,
        stamp: SessionStamp,
        requester: Requester,
        symbol: &str,
        value: f64,
    ) -> Result<u64, String> {
        let target = self.broker.target();
        if requester.role != ClientRole::WebUi
            || self.dap_owner().is_none()
            || self.broker.phase() != BrokerPhase::Idle
            || self.broker.stamp() != stamp
            || target.firmware_digest.as_ref() != db.hash()
        {
            return Err("no current idle DAP controller; request not queued".into());
        }
        if symbol.len() > 256
            || requester.id.len() > 96
            || symbol.chars().any(char::is_control)
            || requester.id.chars().any(char::is_control)
        {
            return Err("invalid requester or symbol".into());
        }
        let expr = symbols::parse(symbol).map_err(|e| e.to_string())?;
        let mut root = &expr;
        while let symbols::Expr::Member(base, _) | symbols::Expr::Index(base, 0..) = root {
            root = base;
        }
        if !matches!(root, symbols::Expr::Path(_)) {
            return Err("a fixed ELF variable or field is required".into());
        }
        let node = db
            .inspect_expression(symbol, 0, 0)
            .map_err(|e| e.to_string())?;
        let addr = node.raw_address.ok_or("fixed symbol required")?;
        let size = match (node.scalar_kind, node.size) {
            (Some("float"), Some(4)) if (value as f32).is_finite() => 4,
            (Some("float"), Some(8)) if value.is_finite() => 8,
            _ => return Err("Live Watch tuning requires a finite f32/f64 value".into()),
        };
        if node.bit_range.is_some()
            || !addr.is_multiple_of(size)
            || !self
                .broker
                .ram_ranges()
                .iter()
                .any(|r| r.contains_span(addr, size as usize))
        {
            return Err("only aligned fixed RAM scalars can be tuned".into());
        }
        let mut queue = self.current_proposals();
        if queue.len() >= 32
            || queue
                .iter()
                .any(|p| p.requester == requester && p.symbol == symbol)
        {
            return Err("approval already pending or list full".into());
        }
        let ticket = self.next_internal_request_id().0;
        queue.push(Proposal {
            ticket,
            requester,
            stamp,
            target,
            symbol: symbol.into(),
            addr,
            size: size as u8,
            value,
            created: Instant::now(),
        });
        Ok(ticket)
    }

    pub(crate) fn pending_params(&self) -> Vec<Value> {
        self.current_proposals()
            .iter()
            .map(|p| {
                json!({
                    "ticket":p.ticket,"granteeId":p.requester.id.as_ref(),"symbol":p.symbol,
                    "addr":format!("{:#010x}",p.addr),"sizeBytes":p.size,"value":p.value,
                })
            })
            .collect()
    }

    pub(crate) fn take_param_request(
        &self,
        ticket: u64,
        args: &Value,
    ) -> Result<Option<(SessionStamp, TargetIdentity, ParamGrantSpec)>, &'static str> {
        let mut queue = self.current_proposals();
        let index = queue
            .iter()
            .position(|p| p.ticket == ticket)
            .ok_or("unknown or expired parameter request")?;
        let p = queue.remove(index);
        if args["approve"] != true {
            return Ok(None);
        }
        let min = args["minValue"].as_f64().ok_or("missing minValue")?;
        let max = args["maxValue"].as_f64().ok_or("missing maxValue")?;
        let ttl_ns = args["ttlNs"].as_u64().ok_or("missing ttlNs")?;
        let min_interval_ns = args["minIntervalNs"]
            .as_u64()
            .ok_or("missing minIntervalNs")?;
        if min > p.value
            || max < p.value
            || (p.size == 4 && (!(min as f32).is_finite() || !(max as f32).is_finite()))
            || min_interval_ns == 0
            || ttl_ns == 0
        {
            return Err("invalid tuning bounds, rate or lifetime");
        }
        Ok(Some((
            p.stamp,
            p.target,
            ParamGrantSpec {
                grantee: p.requester,
                symbol: p.symbol.into(),
                type_name: if p.size == 4 { "f32" } else { "f64" }.into(),
                place: ParamPlaceSpec::FixedPlainRam {
                    addr: p.addr,
                    size_bytes: p.size,
                },
                min_value: min,
                max_value: max,
                min_interval_ns,
                ttl_ns,
                initial_value: None,
            },
        )))
    }
}
