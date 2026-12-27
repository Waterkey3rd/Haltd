//! Shared wire constants, exit codes, and JSON-RPC/event DTOs (SSOT across daemon, CLI, and clients).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Stable CLI exit codes shared by `bins/haltd` and RPC error mapping.
pub mod exit_code {
    pub const OK: i32 = 0;
    pub const USAGE: i32 = 1;
    pub const NO_PROBE: i32 = 2;
    pub const TARGET_ERROR: i32 = 3;
    pub const SYMBOL_ERROR: i32 = 4;
    pub const ASSERTION_FAILED: i32 = 5;
    pub const PROBE_BUSY: i32 = 6;
}

/// Binary WebSocket frame headers and `Tsdb` event discriminators.
pub mod wire {
    pub const KIND_SAMPLES: u8 = 1;
    pub const KIND_RTT: u8 = 2;
    pub const KIND_EVENT: u8 = 3;
    pub const KIND_QUERY: u8 = 4;
    pub const KIND_QUERY_RAW: u8 = 5;
    pub const KIND_QUERY_UNCHANGED: u8 = 6;
    pub const KIND_SPECTRUM: u8 = 7;
    pub const WIRE_VERSION: u8 = 2;

    pub const EVENT_HALTED: u16 = 1;
    pub const EVENT_RESUMED: u16 = 2;
    pub const EVENT_RESET: u16 = 3;
    pub const EVENT_RELOAD: u16 = 4;
    pub const EVENT_SAMPLING_CHANGED: u16 = 5;
    pub const EVENT_FAULT: u16 = 6;
    pub const EVENT_DISCONNECTED: u16 = 7;
}

/// Structured error diagnostic carried inside JSON-RPC `error.data`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticDto {
    pub id: u32,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub causes: Vec<String>,
    #[serde(default)]
    pub actions: Vec<String>,
}

/// Deterministic mapping from backend `Diagnostic.code` (`"E_*"`) to CLI exit code.
pub fn diagnostic_exit_code(code: &str) -> i32 {
    match code {
        "E_DLL_NOT_FOUND" | "E_PROBE_OPEN" | "E_CONNECT_CORE" | "E_PROBE_PERMISSION" => {
            exit_code::NO_PROBE
        }
        "E_SESSION_BUSY" => exit_code::PROBE_BUSY,
        "E_SYMBOL" => exit_code::SYMBOL_ERROR,
        "E_TIMEOUT" => exit_code::ASSERTION_FAILED,
        "E_ELF" | "E_CONFIG" => exit_code::USAGE,
        "E_FLASH"
        | "E_MEM_ACCESS"
        | "E_TARGET_RUNNING"
        | "E_EXTERNAL_DEBUGGER"
        | "E_HW_BP_LIMIT"
        | "E_HSS_UNAVAILABLE"
        | "E_UNSUPPORTED"
        | "E_INTERNAL" => exit_code::TARGET_ERROR,
        _ => exit_code::TARGET_ERROR,
    }
}

/// Deterministic mapping from backend `Diagnostic.code` (`"E_*"`) to CLI machine error code.
pub fn diagnostic_cli_code(code: &str, message: &str) -> &'static str {
    match code {
        "E_DLL_NOT_FOUND" | "E_PROBE_OPEN" | "E_CONNECT_CORE" => "PROBE_CONNECTION_FAILED",
        "E_PROBE_PERMISSION" => "PROBE_PERMISSION_DENIED",
        "E_SESSION_BUSY" => "PROBE_BUSY",
        "E_SYMBOL" => {
            if message.to_ascii_lowercase().contains("ambiguous") {
                "SYMBOL_AMBIGUOUS"
            } else {
                "SYMBOL_NOT_FOUND"
            }
        }
        "E_ELF" | "E_CONFIG" => "INVALID_ARGUMENT",
        "E_TARGET_RUNNING" => "TARGET_RUNNING",
        "E_TIMEOUT" => "BREAKPOINT_TIMEOUT",
        "E_FLASH" => "FLASH_ERROR",
        "E_MEM_ACCESS" => "MEMORY_ACCESS_ERROR",
        _ => "TARGET_ERROR",
    }
}

const PRESETS_VERSION: u32 = 1;

const fn default_version() -> u32 {
    PRESETS_VERSION
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PresetSignal {
    pub kind: String,
    pub expr: String,
    pub mode: String,
    pub group: Option<String>,
    pub color: Option<String>,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PresetTrack {
    #[serde(default = "default_true")]
    pub auto_y: bool,
    pub y_min: Option<f64>,
    pub y_max: Option<f64>,
    pub height_px: Option<u32>,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimelinePreset {
    pub name: String,
    #[serde(default)]
    pub updated_at: String,
    pub rate_hz: Option<u32>,
    pub division: Option<f64>,
    #[serde(default)]
    pub split_lanes: bool,
    #[serde(default = "default_true")]
    pub show_bands: bool,
    #[serde(default)]
    pub signals: Vec<PresetSignal>,
    #[serde(default)]
    pub tracks: BTreeMap<String, PresetTrack>,
}

impl Default for TimelinePreset {
    fn default() -> Self {
        Self {
            name: String::new(),
            updated_at: String::new(),
            rate_hz: None,
            division: None,
            split_lanes: false,
            show_bands: true,
            signals: Vec::new(),
            tracks: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimelinePresetFile {
    #[serde(default = "default_version")]
    pub version: u32,
    pub active_preset: Option<String>,
    #[serde(default)]
    pub presets: Vec<TimelinePreset>,
}

impl Default for TimelinePresetFile {
    fn default() -> Self {
        Self {
            version: PRESETS_VERSION,
            active_preset: None,
            presets: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredElf {
    pub path: String,
    pub rel_path: String,
    pub size: u64,
    pub mtime_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub ok: bool,
    pub root: String,
    pub device: Option<String>,
    pub family: Option<String>,
    pub interface: Option<String>,
    pub speed_khz: Option<u64>,
    #[serde(default)]
    pub speed_auto: bool,
    pub probe_kind: Option<String>,
    pub probe_selector: Option<String>,
    pub serial: Option<String>,
    pub dll: Option<String>,
    pub elf: Option<String>,
    pub elf_exists: bool,
    #[serde(default)]
    pub elf_mtime_ms: Option<u64>,
    pub svd: Option<String>,
    pub build_command: Option<String>,
    pub project_yaml: Option<String>,
    #[serde(default)]
    pub local_yaml: Option<String>,
    pub config_source: Option<String>,
    #[serde(default)]
    pub flash: Option<String>,
    #[serde(default)]
    pub run_to_main: Option<bool>,
    #[serde(default)]
    pub mask_interrupts_on_step: Option<bool>,
    #[serde(default)]
    pub vector_catch: Option<bool>,
    pub freeze_on_halt: Vec<String>,
    pub active_preset: Option<String>,
    pub preset_signals: usize,
    #[serde(default)]
    pub discovered_elfs: Vec<DiscoveredElf>,
    #[serde(default)]
    pub provenance: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathsInfo {
    pub cache_root: Option<String>,
    pub serve_log: Option<String>,
    pub recordings_dir: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCatalogEntry {
    #[serde(default)]
    pub match_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_name: Option<String>,
    /// Descriptor provenance, not a claim of debugging or flashing support.
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_package: Option<String>,
    pub name: String,
    pub core: String,
    pub manufacturer: String,
    pub flash_size: u64,
    pub ram_size: u64,
    pub family: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStateNotification {
    pub active: bool,
    pub path: Option<String>,
    pub started_ns: Option<i64>,
    pub samples: u64,
    pub dropped: u64,
    pub last_recording_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolCompleteItem {
    pub name: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub address: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolResolveReply {
    pub resolved: String,
    pub matched: bool,
    pub address: Option<String>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollingStatusDto {
    pub active: bool,
    pub dir: String,
    pub segments: usize,
    pub span_secs: f64,
    pub total_bytes: u64,
    pub retention_secs: u64,
    pub samples: u64,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackMetaDto {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub path: String,
    pub status: String,
    pub recovered: bool,
    pub dropped_tail_bytes: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub samples: u64,
    pub bytes: u64,
    pub segments: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingItemDto {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub path: String,
    pub status: String,
    pub recovered: bool,
    pub span_secs: f64,
    pub samples: u64,
    pub bytes: u64,
    pub segments: usize,
    pub modified_unix_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDisconnectedNotification {
    pub reason: String,
    pub rolling: Option<RollingStatusDto>,
    pub saved_path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_codes_map_deterministically_to_exit_and_cli_codes() {
        for code in ["E_DLL_NOT_FOUND", "E_PROBE_OPEN", "E_CONNECT_CORE"] {
            assert_eq!(diagnostic_exit_code(code), exit_code::NO_PROBE);
            assert_eq!(diagnostic_cli_code(code, "x"), "PROBE_CONNECTION_FAILED");
        }
        assert_eq!(
            diagnostic_exit_code("E_PROBE_PERMISSION"),
            exit_code::NO_PROBE
        );
        assert_eq!(
            diagnostic_cli_code("E_PROBE_PERMISSION", "x"),
            "PROBE_PERMISSION_DENIED"
        );
        assert_eq!(
            diagnostic_exit_code("E_SESSION_BUSY"),
            exit_code::PROBE_BUSY
        );
        assert_eq!(diagnostic_cli_code("E_SESSION_BUSY", "x"), "PROBE_BUSY");

        assert_eq!(diagnostic_exit_code("E_SYMBOL"), exit_code::SYMBOL_ERROR);
        assert_eq!(
            diagnostic_cli_code("E_SYMBOL", "no symbol named foo"),
            "SYMBOL_NOT_FOUND"
        );
        assert_eq!(
            diagnostic_cli_code("E_SYMBOL", "'foo' is ambiguous: a, b"),
            "SYMBOL_AMBIGUOUS"
        );

        for code in ["E_ELF", "E_CONFIG"] {
            assert_eq!(diagnostic_exit_code(code), exit_code::USAGE);
            assert_eq!(diagnostic_cli_code(code, "x"), "INVALID_ARGUMENT");
        }

        for code in [
            "E_FLASH",
            "E_MEM_ACCESS",
            "E_TARGET_RUNNING",
            "E_EXTERNAL_DEBUGGER",
            "E_HW_BP_LIMIT",
            "E_HSS_UNAVAILABLE",
            "E_UNSUPPORTED",
            "E_INTERNAL",
            "E_UNKNOWN_FUTURE",
        ] {
            assert_eq!(diagnostic_exit_code(code), exit_code::TARGET_ERROR);
        }
        assert_eq!(diagnostic_cli_code("E_FLASH", "x"), "FLASH_ERROR");
        assert_eq!(
            diagnostic_cli_code("E_MEM_ACCESS", "x"),
            "MEMORY_ACCESS_ERROR"
        );
        assert_eq!(
            diagnostic_cli_code("E_TARGET_RUNNING", "x"),
            "TARGET_RUNNING"
        );
        assert_eq!(
            diagnostic_exit_code("E_TIMEOUT"),
            exit_code::ASSERTION_FAILED
        );
        assert_eq!(diagnostic_cli_code("E_TIMEOUT", "x"), "BREAKPOINT_TIMEOUT");
    }

    #[test]
    fn protocol_dtos_round_trip_json() {
        let presets = TimelinePresetFile {
            version: 1,
            active_preset: Some("Default".to_owned()),
            presets: vec![TimelinePreset {
                name: "Default".to_owned(),
                rate_hz: Some(1000),
                signals: vec![PresetSignal {
                    kind: "expr".to_owned(),
                    expr: "g_x".to_owned(),
                    mode: "hss".to_owned(),
                    ..PresetSignal::default()
                }],
                ..TimelinePreset::default()
            }],
        };
        let encoded = serde_json::to_string(&presets).unwrap();
        let decoded: TimelinePresetFile = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, presets);

        let project = ProjectSummary {
            ok: true,
            root: "/tmp/proj".to_owned(),
            device: Some("STM32F103C8".to_owned()),
            family: Some("stm32f1".to_owned()),
            interface: Some("swd".to_owned()),
            speed_khz: Some(4000),
            speed_auto: false,
            probe_kind: Some("jlink".to_owned()),
            probe_selector: Some("123456".to_owned()),
            serial: Some("123456".to_owned()),
            dll: None,
            elf: Some("/tmp/proj/build/fw.elf".to_owned()),
            elf_exists: true,
            elf_mtime_ms: Some(1_700_000_000_000),
            svd: None,
            build_command: Some("cmake --build build".to_owned()),
            project_yaml: Some("/tmp/proj/.haltd/project.yaml".to_owned()),
            local_yaml: None,
            config_source: Some("project.yaml".to_owned()),
            flash: Some("changed".to_owned()),
            run_to_main: Some(true),
            mask_interrupts_on_step: Some(true),
            vector_catch: Some(true),
            freeze_on_halt: vec!["iwdg1".to_owned()],
            active_preset: Some("Default".to_owned()),
            preset_signals: 1,
            discovered_elfs: Vec::new(),
            provenance: BTreeMap::from([("device".to_owned(), "project.yaml".to_owned())]),
        };
        let proj_rt: ProjectSummary =
            serde_json::from_str(&serde_json::to_string(&project).unwrap()).unwrap();
        assert_eq!(proj_rt, project);

        let rec = RecordingStateNotification {
            active: true,
            path: Some("/tmp/a.hlrec".to_owned()),
            started_ns: Some(12345),
            samples: 99,
            dropped: 0,
            last_recording_path: Some("/tmp/a.hlrec".to_owned()),
        };
        let rec_rt: RecordingStateNotification =
            serde_json::from_str(&serde_json::to_string(&rec).unwrap()).unwrap();
        assert_eq!(rec_rt, rec);

        let diag = DiagnosticDto {
            id: 1002,
            code: "E_PROBE_OPEN".to_owned(),
            message: "probe missing".to_owned(),
            detail: None,
            causes: vec!["unplugged".to_owned()],
            actions: vec!["plug it in".to_owned()],
        };
        let diag_rt: DiagnosticDto =
            serde_json::from_str(&serde_json::to_string(&diag).unwrap()).unwrap();
        assert_eq!(diag_rt, diag);
    }

    #[test]
    fn ts_protocol_contracts_stay_in_sync_with_rust() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let ext_ts = std::fs::read_to_string(root.join("../../vscode-ext/src/shared/protocol.ts"))
            .expect("vscode-ext shared protocol.ts");
        let web_ts = std::fs::read_to_string(root.join("../../webui/src/protocol.ts"))
            .expect("webui protocol.ts");
        assert!(
            ext_ts.contains("../../../webui/src/protocol"),
            "vscode-ext/src/shared/protocol.ts must re-export ../../../webui/src/protocol"
        );

        let checks = [
            format!("KIND_SAMPLES: {},", wire::KIND_SAMPLES),
            format!("KIND_RTT: {},", wire::KIND_RTT),
            format!("KIND_EVENT: {},", wire::KIND_EVENT),
            format!("KIND_QUERY: {},", wire::KIND_QUERY),
            format!("KIND_QUERY_RAW: {},", wire::KIND_QUERY_RAW),
            format!("KIND_QUERY_UNCHANGED: {},", wire::KIND_QUERY_UNCHANGED),
            format!("KIND_SPECTRUM: {},", wire::KIND_SPECTRUM),
            format!("VERSION: {},", wire::WIRE_VERSION),
            format!("EVENT_HALTED: {},", wire::EVENT_HALTED),
            format!("EVENT_RESUMED: {},", wire::EVENT_RESUMED),
            format!("EVENT_RESET: {},", wire::EVENT_RESET),
            format!("EVENT_RELOAD: {},", wire::EVENT_RELOAD),
            format!("EVENT_SAMPLING_CHANGED: {},", wire::EVENT_SAMPLING_CHANGED),
            format!("EVENT_FAULT: {},", wire::EVENT_FAULT),
            format!("EVENT_DISCONNECTED: {},", wire::EVENT_DISCONNECTED),
        ];
        for needle in checks {
            assert!(web_ts.contains(&needle), "missing constant: {needle}");
        }
        for iface in [
            "export interface HaltdDiagnostic",
            "export interface TimelinePresetFile",
            "export interface DiscoveredElf",
            "export interface ProjectSummary",
            "export interface TargetDescription",
            "export interface ElfMemoryMap",
            "probeKind: string | null;",
            "probeSelector: string | null;",
            "serial: string | null;",
            "export interface PathsInfo",
            "export interface DeviceCatalogEntry",
            "export interface RecordingStateNotification",
            "export interface RollingStatusDto",
            "export interface PlaybackMetaDto",
            "export interface RecordingItemDto",
            "export interface SessionDisconnectedNotification",
            "export interface SymbolResolveReply",
            "export interface WatchInfo",
            "export interface WatchValue",
        ] {
            assert!(web_ts.contains(iface), "missing interface: {iface}");
        }
    }
}
