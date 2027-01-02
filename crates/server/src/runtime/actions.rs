//! Transient approval queue for DAP actions (`flash`, `break_at`,
//! `read.fault`, `read.tasks`, `read.stackDump`) requested by CLI/WebUI/Agent
//! callers. Only a paired WebSocket operator may approve execution on the DAP
//! controller thread.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use haltd_contracts::SessionStamp;
use haltd_session::broker::{BrokerPhase, ClientRole, Requester, TargetIdentity};
use serde_json::{json, Value};

use super::V2Runtime;

const MAX_PENDING_ACTIONS: usize = 16;
const MAX_ACTION_RESULTS: usize = 32;
const ACTION_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub enum PendingActionKind {
    Flash {
        elf: Option<PathBuf>,
        halt: bool,
    },
    BreakAt {
        target: String,
        timeout_ms: u64,
        locals: bool,
        backtrace: bool,
        resume: bool,
    },
    ReadFault,
    ReadTasks {
        backtrace: bool,
    },
    ReadStackDump,
}

impl PendingActionKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Flash { .. } => "flash",
            Self::BreakAt { .. } => "break_at",
            Self::ReadFault => "read.fault",
            Self::ReadTasks { .. } => "read.tasks",
            Self::ReadStackDump => "read.stackDump",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingAction {
    pub ticket: u64,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub target: TargetIdentity,
    pub kind: PendingActionKind,
    pub reason: String,
    created: Instant,
}

#[derive(Clone, Debug)]
struct ActionOutcome {
    ticket: u64,
    kind: &'static str,
    status: &'static str,
    result: Value,
    error: Option<String>,
    at_ns: i64,
}

#[derive(Default)]
struct ActionStore {
    pending: Vec<PendingAction>,
    results: VecDeque<ActionOutcome>,
}

#[derive(Default)]
pub(super) struct Actions(Mutex<ActionStore>);

impl V2Runtime {
    fn lock_actions(&self) -> std::sync::MutexGuard<'_, ActionStore> {
        let mut store = self.actions.0.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = self.broker.stamp();
        let target = self.broker.target();
        store
            .pending
            .retain(|a| a.stamp == stamp && a.target == target && a.created.elapsed() < ACTION_TTL);
        store
    }

    pub(crate) fn request_action(
        &self,
        stamp: SessionStamp,
        requester: Requester,
        kind: PendingActionKind,
        reason: String,
    ) -> Result<u64, String> {
        let target = self.broker.target();
        if !matches!(
            requester.role,
            ClientRole::WebUi | ClientRole::Cli | ClientRole::Agent
        ) || self.dap_owner().is_none()
            || self.broker.phase() != BrokerPhase::Idle
            || self.broker.stamp() != stamp
        {
            return Err("no current idle DAP controller; action not queued".into());
        }
        if requester.id.len() > 96 || requester.id.chars().any(char::is_control) {
            return Err("invalid requester id".into());
        }
        let mut store = self.lock_actions();
        if store.pending.len() >= MAX_PENDING_ACTIONS {
            return Err("pending action queue full".into());
        }
        let ticket = self.next_internal_request_id().0;
        store.pending.push(PendingAction {
            ticket,
            requester,
            stamp,
            target,
            kind,
            reason,
            created: Instant::now(),
        });
        Ok(ticket)
    }

    pub(crate) fn pending_actions(&self) -> Vec<Value> {
        self.lock_actions()
            .pending
            .iter()
            .map(|a| {
                let mut detail = json!({
                    "ticket": a.ticket,
                    "kind": a.kind.label(),
                    "requester": {"id": a.requester.id.as_ref(), "role": a.requester.role.as_str()},
                    "reason": a.reason,
                });
                match &a.kind {
                    PendingActionKind::Flash { elf, halt } => {
                        detail["elf"] = json!(elf);
                        detail["halt"] = json!(halt);
                    }
                    PendingActionKind::BreakAt {
                        target,
                        timeout_ms,
                        locals,
                        backtrace,
                        resume,
                    } => {
                        detail["target"] = json!(target);
                        detail["timeoutMs"] = json!(timeout_ms);
                        detail["locals"] = json!(locals);
                        detail["backtrace"] = json!(backtrace);
                        detail["resume"] = json!(resume);
                    }
                    PendingActionKind::ReadTasks { backtrace } => {
                        detail["backtrace"] = json!(backtrace);
                    }
                    PendingActionKind::ReadFault | PendingActionKind::ReadStackDump => {}
                }
                detail
            })
            .collect()
    }

    pub(crate) fn take_action(
        &self,
        ticket: u64,
        approve: bool,
        reason: Option<&str>,
    ) -> Result<Option<PendingAction>, &'static str> {
        let mut store = self.lock_actions();
        let idx = store
            .pending
            .iter()
            .position(|a| a.ticket == ticket)
            .ok_or("unknown or expired action ticket")?;
        let action = store.pending.remove(idx);
        if !approve {
            let err = reason.unwrap_or("denied by operator").to_owned();
            push_outcome(
                &mut store.results,
                ActionOutcome {
                    ticket,
                    kind: action.kind.label(),
                    status: "denied",
                    result: Value::Null,
                    error: Some(err),
                    at_ns: now_ns(),
                },
            );
            return Ok(None);
        }
        Ok(Some(action))
    }

    pub(crate) fn record_action_result(
        &self,
        ticket: u64,
        kind: &'static str,
        status: &'static str,
        result: Value,
        error: Option<String>,
    ) {
        let mut store = self.actions.0.lock().unwrap_or_else(|e| e.into_inner());
        push_outcome(
            &mut store.results,
            ActionOutcome {
                ticket,
                kind,
                status,
                result,
                error,
                at_ns: now_ns(),
            },
        );
    }

    pub(crate) fn action_status(&self, ticket: u64) -> Value {
        let store = self.lock_actions();
        if let Some(pending) = store.pending.iter().find(|a| a.ticket == ticket) {
            return json!({
                "ticket": ticket,
                "kind": pending.kind.label(),
                "status": "pending",
            });
        }
        if let Some(done) = store.results.iter().find(|r| r.ticket == ticket) {
            return json!({
                "ticket": ticket,
                "kind": done.kind,
                "status": done.status,
                "result": done.result,
                "error": done.error,
                "atNs": done.at_ns,
            });
        }
        json!({"ticket": ticket, "status": "not_found"})
    }
}

fn push_outcome(results: &mut VecDeque<ActionOutcome>, outcome: ActionOutcome) {
    if results.len() >= MAX_ACTION_RESULTS {
        results.pop_front();
    }
    results.push_back(outcome);
}

fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}
