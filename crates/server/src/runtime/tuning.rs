//! Transient requests for a grant, never a queue of writes. Only DAP can
//! consume a request. The broker still validates the actual grant and write.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{encode_param_bytes, V2Runtime};
use haltd_contracts::SessionStamp;
use haltd_session::broker::{
    BrokerPhase, ClientRole, ParamGrantSpec, ParamPlaceSpec, Requester, TargetIdentity,
};
use serde_json::{json, Value};
use symbols::{SymbolDb, VirtualMembers};

pub(super) struct Proposal {
    ticket: u64,
    requester: Requester,
    stamp: SessionStamp,
    target: TargetIdentity,
    symbol: String,
    type_name: &'static str,
    addr: u32,
    size: u8,
    value: f64,
    created: Instant,
}

#[derive(Default)]
pub(super) struct Proposals(Mutex<Vec<Proposal>>);

impl V2Runtime {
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
        visualizers: Option<&dyn VirtualMembers>,
        stamp: SessionStamp,
        requester: Requester,
        symbol: &str,
        value: f64,
    ) -> Result<u64, String> {
        let target = self.broker.target();
        if !matches!(requester.role, ClientRole::WebUi | ClientRole::Cli)
            || self.dap_owner().is_none()
            || self.broker.phase() != BrokerPhase::Idle
            || self.broker.stamp() != stamp
            || target.firmware_digest.as_ref() != db.hash()
        {
            return Err("no current idle DAP controller; request not queued".into());
        }
        if requester.id.len() > 96 || requester.id.chars().any(char::is_control) {
            return Err("invalid requester or symbol".into());
        }
        let (addr, size, type_name) = self.resolve_parameter(db, visualizers, symbol, value)?;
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
            type_name,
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
                    "typeName":p.type_name,"addr":format!("{:#010x}",p.addr),"sizeBytes":p.size,"value":p.value,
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
            || encode_param_bytes(p.size, p.type_name, min).is_err()
            || encode_param_bytes(p.size, p.type_name, max).is_err()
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
                type_name: p.type_name.into(),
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

impl V2Runtime {
    pub(crate) fn resolve_parameter(
        &self,
        db: &SymbolDb,
        visualizers: Option<&dyn VirtualMembers>,
        symbol: &str,
        value: f64,
    ) -> Result<(u32, u32, &'static str), String> {
        if symbol.len() > 256 || symbol.chars().any(char::is_control) {
            return Err("invalid symbol".into());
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
            .inspect_expression_virtual(symbol, 0, 0, visualizers)
            .map_err(|e| e.to_string())?;
        let addr = node.raw_address.ok_or("fixed symbol required")?;
        let (size, type_name): (u32, &'static str) = match (node.scalar_kind, node.size) {
            (Some("float"), Some(4)) => (4, "f32"),
            (Some("float"), Some(8)) => (8, "f64"),
            (Some("signed"), Some(1)) => (1, "i8"),
            (Some("signed"), Some(2)) => (2, "i16"),
            (Some("signed"), Some(4)) => (4, "i32"),
            (Some("signed"), Some(8)) => (8, "i64"),
            (Some("unsigned"), Some(1)) => (1, "u8"),
            (Some("unsigned"), Some(2)) => (2, "u16"),
            (Some("unsigned"), Some(4)) => (4, "u32"),
            (Some("unsigned"), Some(8)) => (8, "u64"),
            (Some("bool"), Some(1)) => (1, "bool"),
            _ => return Err("parameter tuning requires a fixed numeric scalar".into()),
        };
        encode_param_bytes(size as u8, type_name, value)?;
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
        Ok((addr, size, type_name))
    }
}
