//! Single consolidated integration-test binary for `crates/server`.
//!
//! Keeping all server integration tests under one `tests/suite/main.rs` entry
//! avoids linking 16 separate ~300 MB binaries and shares compiled helper
//! modules (`p0_05_common`, `stepping_common`) across the whole suite.

mod p0_05_common;
mod stepping_common;

mod ext_b_live_sources;
mod ext_c_plugins_and_live_ops;
mod p0_04b_data_line;
mod p0_05_control_and_run_keepalive;
mod p0_05_launch_and_isolation;
mod p0_05_stepping_and_reload;
mod p0_05a_launch;
mod p0_06a_debug_semantics;
mod p0_06b_stepping;
mod p0_06c_breakpoints;
mod p0_07_reload;
mod p0_08_gate_g;
mod p1_01_analyze;
mod p1_02_tool_and_pack;
mod p1_03_upgrade_rollback_and_frozen_surface;
mod web_operator;
