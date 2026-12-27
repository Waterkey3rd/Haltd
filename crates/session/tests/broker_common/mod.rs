//! Shared deterministic fixtures for P0-05b `ControlBroker` integration tests.

use std::sync::Arc;
use std::time::Duration;

use haltd_contracts::ManualClock;
use haltd_session::broker::{
    ClientRole, ControlBroker, FeedbackOutcome, GrantId, ParamGrantSpec, ParamPlaceSpec, RamRange,
    ReadBudget, RequestId, Requester, TargetIdentity,
};

pub const MS: Duration = Duration::from_millis(1);
pub const RAM_BASE: u32 = 0x2000_0000;
pub const RAM_LEN: u32 = 0x0001_0000; // 64 KiB plain RAM
pub const MMIO_ADDR: u32 = 0x4000_0000;

pub fn setup_broker() -> (ControlBroker, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let target = TargetIdentity::new("STM32H723VG", "fw-digest-v1");
    let budget = ReadBudget {
        max_bytes: 64,
        min_interval_ns: 20_000_000,
        cache_fresh_ns: 50_000_000,
    };
    let broker = ControlBroker::with_clock(
        target,
        vec![RamRange::new(RAM_BASE, RAM_LEN)],
        budget,
        clock.clone(),
    )
    .expect("create broker");
    (broker, clock)
}

pub fn dap() -> Requester {
    Requester::new("vscode-dap-1", ClientRole::Dap)
}

pub fn webui() -> Requester {
    Requester::new("webui-tab-1", ClientRole::WebUi)
}

pub fn cli() -> Requester {
    Requester::new("cli-1", ClientRole::Cli)
}

pub fn agent() -> Requester {
    Requester::new("mcp-agent-1", ClientRole::Agent)
}

pub fn grant_pid_kp(broker: &ControlBroker, req_id: u64) -> GrantId {
    let fb = broker.grant_param(
        RequestId(req_id),
        dap(),
        ParamGrantSpec {
            grantee: webui(),
            symbol: "g_pid.kp".into(),
            type_name: "f32".into(),
            place: ParamPlaceSpec::FixedPlainRam {
                addr: RAM_BASE + 0x100,
                size_bytes: 4,
            },
            min_value: 0.0,
            max_value: 10.0,
            min_interval_ns: 10_000_000, // 10 ms
            ttl_ns: 100_000_000,         // 100 ms
            initial_value: Some(1.25),
        },
        "allow PID Kp tuning in [0, 10]",
    );
    match fb.outcome {
        FeedbackOutcome::ParamGranted { grant_id, .. } => grant_id,
        other => panic!("expected ParamGranted, got {other:?}"),
    }
}
