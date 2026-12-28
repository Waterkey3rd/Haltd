//! `.haltd/project.yaml` (DESIGN §7.2), the parts the debug engine uses.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub use haltd_protocol::{DiscoveredElf, ProjectSummary};
use probe_api::{ProbeConfig, ProbeKind};
use serde::{de, Deserialize, Serialize};
use serde_json::Value;

fn deserialize_opt_string_or_int<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: de::Deserializer<'de>,
{
    struct OptStringOrIntVisitor;

    impl<'de> de::Visitor<'de> for OptStringOrIntVisitor {
        type Value = Option<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("null, a string selector, or a non-negative integer serial")
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: de::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            if v >= 0 {
                Ok(Some(v.to_string()))
            } else {
                Err(de::Error::custom("serial/selector cannot be negative"))
            }
        }

        fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
            let trimmed = s.trim();
            Ok(Some(trimmed.to_owned()))
        }
    }

    deserializer.deserialize_any(OptStringOrIntVisitor)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub probe: LocalProbeConfig,
    pub target: TargetConfig,
    pub build: BuildConfig,
    pub debug: DebugConfig,
    /// Rule files, relative to the workspace.
    pub visualizers: Vec<String>,
    pub sampling: SamplingOptions,
    pub rtt: RttOptions,
    pub recording: RecordingOptions,
    /// CMSIS-SVD file for the peripheral view, relative to the workspace.
    pub svd: Option<String>,
}

/// Machine-local probe selection (`probe:` in `.haltd/local.yaml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalProbeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProbeKind>,
    #[serde(
        default,
        alias = "serial",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_int"
    )]
    pub selector: Option<String>,
    /// Full serial required for direct tcp: programming; not a device selector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dll: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
}

impl LocalProbeConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Optional machine-local overrides stored in `.haltd/local.yaml` (gitignored).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalOverride {
    #[serde(skip_serializing_if = "LocalProbeConfig::is_empty")]
    pub probe: LocalProbeConfig,
    #[serde(skip_serializing_if = "TargetConfig::is_empty")]
    pub target: TargetConfig,
    #[serde(skip_serializing_if = "BuildConfig::is_empty")]
    pub build: BuildConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub svd: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RecordingOptions {
    /// Automatically stream samples into `<workspace>/.haltd/recordings/rolling/`.
    pub auto_rolling: bool,
    /// Rolling retention duration in seconds (default 5 minutes).
    pub retention_secs: u64,
    /// Per-project disk size safety cap for rolling segments in MiB (default 512 MiB).
    pub max_size_mb: u64,
    /// Rotation interval per rolling segment in seconds.
    pub segment_secs: u64,
    /// Size cap per rolling segment in MiB before rotating early.
    pub segment_max_mb: u64,
    /// Background memory -> OS page cache flush interval in ms.
    pub flush_interval_ms: u64,
    /// Background `sync_data()` disk sync interval in ms.
    pub sync_interval_ms: u64,
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            auto_rolling: true,
            retention_secs: 300,
            max_size_mb: 512,
            segment_secs: 10,
            segment_max_mb: 4,
            flush_interval_ms: 200,
            sync_interval_ms: 1000,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RttOptions {
    /// Decoder configuration, relative to the workspace.
    pub config: Option<String>,
    /// Automatically decode unconfigured RTT channels from ELF types or key=value text.
    pub auto_decode: bool,
    /// Automatically add decoded RTT signals to the Timeline.
    pub auto_timeline: bool,
}

impl Default for RttOptions {
    fn default() -> Self {
        Self {
            config: None,
            auto_decode: true,
            auto_timeline: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SamplingOptions {
    pub rate_hz: Option<u32>,
    pub period_us: Option<u32>,
    pub hss: HssOptions,
    pub watch_rate_hz: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HssOptions {
    pub period_us: u32,
}

impl Default for HssOptions {
    fn default() -> Self {
        Self { period_us: 1000 }
    }
}

impl Default for SamplingOptions {
    fn default() -> Self {
        Self {
            rate_hz: None,
            period_us: None,
            hss: HssOptions::default(),
            watch_rate_hz: 5,
        }
    }
}

impl SamplingOptions {
    /// Resolve configured sample period in microseconds (`sampling.periodUs`,
    /// `sampling.rateHz`, or legacy `sampling.hss.periodUs`).
    pub fn effective_period_us(&self) -> u32 {
        if let Some(period) = self.period_us.filter(|p| *p > 0) {
            return period;
        }
        if let Some(hz) = self.rate_hz.filter(|r| *r > 0) {
            return (1_000_000 / hz).max(1);
        }
        self.hss.period_us.max(1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SpeedSetting {
    KHz(u32),
    Mode(String),
}

impl SpeedSetting {
    /// Convert configured clock setting to kHz (`"auto"` -> `4000`).
    pub fn to_khz(&self) -> Result<u32, String> {
        match self {
            Self::KHz(v) if *v > 0 => Ok(*v),
            Self::KHz(_) => Err("target.speed must be greater than 0 kHz".to_owned()),
            Self::Mode(raw) => {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("auto") {
                    Ok(4000)
                } else {
                    trimmed
                        .parse::<u32>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or_else(|| format!("invalid target.speed {raw:?}"))
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TargetConfig {
    /// Target device name, such as `STM32H723VG`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Profile under `devices/`; inferred from the device name when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Firmware ELF path, relative to the workspace root or absolute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elf: Option<String>,
    /// Transport interface (`SWD` or `JTAG`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    /// Interface clock in kHz or `"auto"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<SpeedSetting>,
    /// Legacy J-Link probe serial number (prefer `probe.selector` in `.haltd/local.yaml`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_int"
    )]
    pub serial: Option<String>,
    /// Legacy explicit J-Link DLL path (prefer `probe.dll` in `.haltd/local.yaml`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dll: Option<String>,
    /// Default flash behavior on launch (`always`, `changed`, or `never`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flash: Option<String>,
    /// Whether launch should run to `main` after reset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_to_main: Option<bool>,
    /// Whether launch should stop at reset vector entry instead of running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_on_entry: Option<bool>,
}

impl TargetConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BuildConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

impl BuildConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlashBreakpoints {
    #[default]
    Auto,
    Never,
    Always,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DebugConfig {
    pub mask_interrupts_on_step: bool,
    pub vector_catch: bool,
    pub freeze_on_halt: Vec<String>,
    pub flash_breakpoints: FlashBreakpoints,
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            mask_interrupts_on_step: true,
            vector_catch: true,
            freeze_on_halt: Vec::new(),
            flash_breakpoints: FlashBreakpoints::Auto,
        }
    }
}

fn merge_opt<T>(dst: &mut Option<T>, src: Option<T>) {
    if src.is_some() {
        *dst = src;
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

impl ProjectConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_yaml::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))
    }

    pub fn load_local(path: &Path) -> Result<LocalOverride, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_yaml::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))
    }

    /// Resolve effective probe selection from `.haltd/local.yaml` (`probe:` with
    /// backward-compatible fallback to legacy `target.serial` / `target.dll`).
    pub fn effective_probe_config(&self) -> ProbeConfig {
        ProbeConfig {
            kind: self.probe.kind.unwrap_or(ProbeKind::Auto),
            expected_serial: non_empty(self.probe.expected_serial.clone()),
            selector: non_empty(self.probe.selector.clone())
                .or_else(|| non_empty(self.target.serial.clone())),
            dll: non_empty(self.probe.dll.clone())
                .or_else(|| non_empty(self.target.dll.clone()))
                .map(PathBuf::from),
            log_file: non_empty(self.probe.log_file.clone()).map(PathBuf::from),
        }
    }

    /// Overlay machine-local overrides from `.haltd/local.yaml` without
    /// clobbering unspecified shared sections (`debug`, `sampling`, etc.).
    pub fn apply_local(&mut self, local: LocalOverride) {
        merge_opt(&mut self.probe.kind, local.probe.kind);
        merge_opt(&mut self.probe.expected_serial, local.probe.expected_serial);
        merge_opt(&mut self.target.device, non_empty(local.target.device));
        merge_opt(&mut self.target.family, non_empty(local.target.family));
        merge_opt(&mut self.target.elf, non_empty(local.target.elf));
        merge_opt(
            &mut self.target.interface,
            non_empty(local.target.interface),
        );
        merge_opt(&mut self.target.speed, local.target.speed);

        let local_target_serial = non_empty(local.target.serial);
        merge_opt(&mut self.target.serial, local_target_serial.clone());
        // The probe picker writes explicit empty strings to clear an inherited
        // selector or DLL without deleting the user's legacy target fields.
        // Omitted values still inherit, as do empty fields without a chosen kind.
        if local.probe.kind.is_some() && local.probe.selector.as_deref() == Some("") {
            self.probe.selector = None;
            self.target.serial = None;
        } else if let Some(selector) = non_empty(local.probe.selector) {
            self.probe.selector = Some(selector);
        } else if let Some(serial) = local_target_serial {
            self.target.serial = Some(serial);
            self.probe.selector = None;
        }

        let local_target_dll = non_empty(local.target.dll);
        merge_opt(&mut self.target.dll, local_target_dll.clone());
        if local.probe.kind.is_some() && local.probe.dll.as_deref() == Some("") {
            self.probe.dll = None;
            self.target.dll = None;
        } else if let Some(dll) = non_empty(local.probe.dll) {
            self.probe.dll = Some(dll);
        } else if let Some(dll) = local_target_dll {
            self.target.dll = Some(dll);
            self.probe.dll = None;
        }

        merge_opt(&mut self.probe.log_file, non_empty(local.probe.log_file));
        merge_opt(&mut self.target.flash, non_empty(local.target.flash));
        merge_opt(&mut self.target.run_to_main, local.target.run_to_main);
        merge_opt(&mut self.target.stop_on_entry, local.target.stop_on_entry);
        merge_opt(&mut self.build.command, non_empty(local.build.command));
        merge_opt(&mut self.build.cwd, non_empty(local.build.cwd));
        merge_opt(&mut self.svd, non_empty(local.svd));
    }

    /// Load `<workspace>/.haltd/project.yaml` (if present) and overlay `<workspace>/.haltd/local.yaml`.
    pub fn load_workspace(workspace: &Path) -> Result<Self, String> {
        let haltd_dir = workspace.join(".haltd");
        let project_path = haltd_dir.join("project.yaml");
        let mut cfg = if project_path.is_file() {
            Self::load(&project_path)?
        } else {
            Self::default()
        };
        let local_path = haltd_dir.join("local.yaml");
        if local_path.is_file() {
            cfg.apply_local(Self::load_local(&local_path)?);
        }
        Ok(cfg)
    }

    /// Load an explicit project file and overlay sibling `local.yaml` if present.
    pub fn load_with_local(project_path: &Path) -> Result<Self, String> {
        let mut cfg = Self::load(project_path)?;
        if let Some(local_path) = project_path.parent().map(|dir| dir.join("local.yaml")) {
            if local_path.is_file() {
                cfg.apply_local(Self::load_local(&local_path)?);
            }
        }
        Ok(cfg)
    }

    /// Reads `.haltd/project.yaml` under `workspace` (when present) and returns
    /// all resolved visualizer rule paths in load order.
    pub fn discover_visualizer_files(workspace: &Path) -> Vec<PathBuf> {
        let project_yaml = workspace.join(".haltd").join("project.yaml");
        let configured = if project_yaml.is_file() {
            Self::load(&project_yaml)
                .map(|cfg| cfg.visualizers)
                .unwrap_or_else(|error| {
                    tracing::warn!("cannot load {}: {error}", project_yaml.display());
                    Vec::new()
                })
        } else {
            Vec::new()
        };
        Self::resolve_visualizer_files(workspace, &configured)
    }

    /// Resolve declarative visualizer rule files for a workspace: includes
    /// `.haltd/visualizers.yaml` if present, followed by `configured` entries
    /// (keeping later entries higher priority without duplicates).
    pub fn resolve_visualizer_files(workspace: &Path, configured: &[String]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let default_file = workspace.join(".haltd").join("visualizers.yaml");
        let default_canon = std::fs::canonicalize(&default_file).ok();
        let same_file = |a: &Path, b: &Path, b_canon: Option<&PathBuf>| -> bool {
            if a == b {
                return true;
            }
            match (std::fs::canonicalize(a).ok(), b_canon) {
                (Some(ac), Some(bc)) => ac == *bc,
                _ => false,
            }
        };

        let explicit: Vec<PathBuf> = configured.iter().map(|file| workspace.join(file)).collect();
        if default_file.is_file()
            && !explicit
                .iter()
                .any(|p| same_file(p, &default_file, default_canon.as_ref()))
        {
            out.push(default_file);
        }
        for path in explicit {
            let path_canon = std::fs::canonicalize(&path).ok();
            out.retain(|existing| !same_file(existing, &path, path_canon.as_ref()));
            out.push(path);
        }
        out
    }
}

/// Walk upward from `start` until a directory containing `.haltd` is found
/// (stopping if `.git` is reached without `.haltd`).
pub fn find_haltd_workspace(start: &Path) -> Option<PathBuf> {
    let abs = if start.is_relative() {
        std::env::current_dir().ok()?.join(start)
    } else {
        start.to_path_buf()
    };
    let mut cur = if abs.is_file() {
        abs.parent()?.to_path_buf()
    } else {
        abs
    };
    loop {
        if cur.join(".haltd").is_dir() {
            return Some(cur);
        }
        if cur.join(".git").exists() {
            return None;
        }
        if !cur.pop() {
            return None;
        }
    }
}

/// Strip `//` and `/* ... */` comments outside strings so JSONC config files parse reliably.
pub fn strip_jsonc_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i]);
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn expand_ws_var(raw: &str, root: &Path) -> String {
    let root_str = root.to_string_lossy();
    raw.replace("${workspaceFolder}", &root_str)
}

/// Expand `${workspaceFolder}` and resolve relative paths against `root`.
pub fn resolve_workspace_path(root: &Path, raw: &str) -> PathBuf {
    let expanded = expand_ws_var(raw.trim(), root);
    let path = PathBuf::from(&expanded);
    if path.is_relative() {
        root.join(path)
    } else {
        path
    }
}

/// Ensure `<workspace>/.haltd/.gitignore` ignores local/transient data files idempotently.
pub fn ensure_haltd_gitignore(workspace: &Path) -> io::Result<()> {
    let haltd_dir = workspace.join(".haltd");
    fs::create_dir_all(&haltd_dir)?;
    let path = haltd_dir.join(".gitignore");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let required = [
        (
            "recordings/",
            &["recordings/", "recordings", "/recordings/"][..],
        ),
        ("runs/", &["runs/", "runs", "/runs/"][..]),
        ("state.json", &["state.json", "/state.json"][..]),
        ("local.yaml", &["local.yaml", "/local.yaml"][..]),
    ];
    let mut missing = Vec::new();
    for (canonical, aliases) in required {
        let present = existing.lines().any(|line| {
            let trimmed = line.trim();
            aliases.contains(&trimmed)
        });
        if !present {
            missing.push(canonical);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    for entry in missing {
        updated.push_str(entry);
        updated.push('\n');
    }
    fs::write(&path, updated)
}

fn parse_jsonc(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let stripped = strip_jsonc_comments(&text);
    serde_json::from_str(&stripped).ok()
}

fn find_build_command(root: &Path) -> Option<String> {
    if root.join("CMakePresets.json").is_file() {
        if let Ok(text) = fs::read_to_string(root.join("CMakePresets.json")) {
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                if let Some(preset) = val["buildPresets"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|p| p["name"].as_str())
                {
                    return Some(format!("cmake --build --preset {preset}"));
                }
                if let Some(dir) = val["configurePresets"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|p| p["binaryDir"].as_str())
                {
                    let clean = dir
                        .replace("${sourceDir}/", "")
                        .replace("${sourceDir}", ".");
                    return Some(format!("cmake --build {clean}"));
                }
            }
        }
        return Some("cmake --build build".to_owned());
    }
    if root.join("CMakeLists.txt").is_file() {
        return Some("cmake --build build".to_owned());
    }
    if root.join("Makefile").is_file() {
        return Some("make -j".to_owned());
    }
    None
}

fn detect_device_from_ioc(root: &Path) -> Option<String> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("ioc") {
            if let Ok(text) = fs::read_to_string(&path) {
                for line in text.lines() {
                    if let Some(val) = line
                        .strip_prefix("Mcu.UserName=")
                        .or_else(|| line.strip_prefix("Mcu.Name="))
                    {
                        let clean = val.trim().trim_end_matches('x').trim_end_matches('X');
                        if !clean.is_empty() {
                            return Some(clean.to_owned());
                        }
                    }
                }
            }
        }
    }
    None
}

fn is_arm_elf(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 20];
    if file.read_exact(&mut buf).is_err() {
        return false;
    }
    buf[0] == 0x7f
        && buf[1] == b'E'
        && buf[2] == b'L'
        && buf[3] == b'F'
        && buf[4] == 1
        && buf[5] == 1
        && u16::from_le_bytes([buf[18], buf[19]]) == 40
}

fn discover_arm_elfs(root: &Path) -> Vec<DiscoveredElf> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut candidates: Vec<(u128, u64, u64, PathBuf)> = Vec::new();
    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(
                    name,
                    ".git"
                        | "node_modules"
                        | "target"
                        | ".cache"
                        | ".vscode"
                        | "Drivers"
                        | "Middlewares"
                ) {
                    continue;
                }
                stack.push((path, depth + 1));
            } else {
                let is_elf_ext = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("elf") || e.eq_ignore_ascii_case("axf")
                });
                if is_elf_ext && is_arm_elf(&path) {
                    let meta = fs::metadata(&path).ok();
                    let size = meta.as_ref().map_or(0, fs::Metadata::len);
                    let dur = meta
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                    let mtime_ns = dur.map_or(0, |d| d.as_nanos());
                    let mtime_ms = dur.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
                    candidates.push((mtime_ns, mtime_ms, size, path));
                }
            }
        }
    }
    candidates.sort_by(|a, b| Reverse(a.0).cmp(&Reverse(b.0)).then_with(|| a.3.cmp(&b.3)));
    candidates
        .into_iter()
        .take(24)
        .map(|(_, mtime_ms, size, path)| {
            let full = path.to_string_lossy().into_owned();
            let rel_path = relativize_to_root(root, &full);
            DiscoveredElf {
                path: full,
                rel_path,
                size,
                mtime_ms,
            }
        })
        .collect()
}

/// Options for initializing `<root>/.haltd/project.yaml` and `.haltd/.gitignore`.
#[derive(Clone, Debug, Default)]
pub struct InitProjectOptions {
    pub device: Option<String>,
    pub elf: Option<String>,
    pub interface: Option<String>,
    pub speed: Option<u32>,
    pub probe_kind: Option<ProbeKind>,
    pub serial: Option<String>,
    pub dll: Option<String>,
    pub build_command: Option<String>,
    pub force: bool,
}

/// Summary of files written by `init_project`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitProjectResult {
    pub ok: bool,
    pub root: String,
    pub project_yaml: String,
    pub local_yaml: Option<String>,
    pub gitignore: String,
    pub device: Option<String>,
    pub elf: Option<String>,
    pub build_command: Option<String>,
}

fn yaml_quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn relativize_to_root(root: &Path, raw_path: &str) -> String {
    let expanded = resolve_workspace_path(root, raw_path);
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let candidate = fs::canonicalize(&expanded).unwrap_or(expanded);
    match candidate.strip_prefix(&canon_root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => raw_path.to_owned(),
    }
}

/// Discover Haltd project configuration from `.haltd/project.yaml` (+ `.haltd/local.yaml`),
/// falling back to workspace build files, CubeMX `.ioc`, and newest ARM ELF.
pub fn discover_project(dir: &Path) -> Result<ProjectSummary, String> {
    let root = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let project_yaml_path = root.join(".haltd/project.yaml");
    let local_yaml_path = root.join(".haltd/local.yaml");
    let has_project_yaml = project_yaml_path.is_file();
    let has_local_yaml = local_yaml_path.is_file();

    let raw_project = if has_project_yaml {
        Some(ProjectConfig::load(&project_yaml_path)?)
    } else {
        None
    };
    let raw_local = if has_local_yaml {
        Some(ProjectConfig::load_local(&local_yaml_path)?)
    } else {
        None
    };
    let project_cfg = if has_project_yaml || has_local_yaml {
        let mut merged = raw_project.clone().unwrap_or_default();
        if let Some(local) = raw_local.clone() {
            merged.apply_local(local);
        }
        Some(merged)
    } else {
        None
    };

    let discovered_elfs = discover_arm_elfs(&root);
    let mut provenance: BTreeMap<String, String> = BTreeMap::new();
    let pick_source = |in_local: bool, in_project: bool, has_auto: bool| -> String {
        if in_local {
            "local.yaml".to_owned()
        } else if in_project {
            "project.yaml".to_owned()
        } else if has_auto {
            "auto".to_owned()
        } else {
            "default".to_owned()
        }
    };

    let device = project_cfg
        .as_ref()
        .and_then(|c| non_empty(c.target.device.clone()))
        .or_else(|| detect_device_from_ioc(&root));
    provenance.insert(
        "device".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| non_empty(l.target.device.clone()))
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| non_empty(p.target.device.clone()))
                .is_some(),
            device.is_some(),
        ),
    );

    let interface = project_cfg
        .as_ref()
        .and_then(|c| non_empty(c.target.interface.clone()));
    provenance.insert(
        "interface".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| non_empty(l.target.interface.clone()))
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| non_empty(p.target.interface.clone()))
                .is_some(),
            false,
        ),
    );

    let speed_auto = project_cfg
        .as_ref()
        .and_then(|c| c.target.speed.as_ref())
        .is_some_and(
            |s| matches!(s, SpeedSetting::Mode(raw) if raw.trim().eq_ignore_ascii_case("auto")),
        );
    let speed_khz = project_cfg
        .as_ref()
        .and_then(|c| c.target.speed.as_ref())
        .and_then(|s| s.to_khz().ok())
        .map(u64::from);
    provenance.insert(
        "speedKhz".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| l.target.speed.as_ref())
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| p.target.speed.as_ref())
                .is_some(),
            false,
        ),
    );

    let effective_probe = project_cfg
        .as_ref()
        .map(ProjectConfig::effective_probe_config);
    let probe_kind = project_cfg
        .as_ref()
        .and_then(|c| c.probe.kind)
        .map(|kind| kind.as_str().to_owned());
    let probe_selector = effective_probe.as_ref().and_then(|p| p.selector.clone());
    let serial = probe_selector.clone();
    let dll = effective_probe
        .as_ref()
        .and_then(|p| p.dll.as_ref())
        .map(|p| p.to_string_lossy().into_owned());
    provenance.insert(
        "probe".to_owned(),
        pick_source(
            raw_local.as_ref().is_some_and(|l| {
                !l.probe.is_empty()
                    || non_empty(l.target.serial.clone()).is_some()
                    || non_empty(l.target.dll.clone()).is_some()
            }),
            raw_project.as_ref().is_some_and(|p| {
                !p.probe.is_empty()
                    || non_empty(p.target.serial.clone()).is_some()
                    || non_empty(p.target.dll.clone()).is_some()
            }),
            false,
        ),
    );

    let elf_path = project_cfg
        .as_ref()
        .and_then(|c| non_empty(c.target.elf.clone()))
        .map(|raw| resolve_workspace_path(&root, &raw))
        .or_else(|| discovered_elfs.first().map(|e| PathBuf::from(&e.path)));
    let elf_exists = elf_path.as_ref().is_some_and(|p| p.is_file());
    let elf_mtime_ms = elf_path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(0));
    let elf = elf_path.map(|p| p.to_string_lossy().into_owned());
    provenance.insert(
        "elf".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| non_empty(l.target.elf.clone()))
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| non_empty(p.target.elf.clone()))
                .is_some(),
            elf.is_some(),
        ),
    );

    let svd = project_cfg
        .as_ref()
        .and_then(|c| non_empty(c.svd.clone()))
        .map(|raw| {
            resolve_workspace_path(&root, &raw)
                .to_string_lossy()
                .into_owned()
        });
    provenance.insert(
        "svd".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| non_empty(l.svd.clone()))
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| non_empty(p.svd.clone()))
                .is_some(),
            false,
        ),
    );

    let flash = project_cfg
        .as_ref()
        .and_then(|c| non_empty(c.target.flash.clone()));
    provenance.insert(
        "flash".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| non_empty(l.target.flash.clone()))
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| non_empty(p.target.flash.clone()))
                .is_some(),
            false,
        ),
    );
    let run_to_main = project_cfg.as_ref().and_then(|c| c.target.run_to_main);
    provenance.insert(
        "runToMain".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| l.target.run_to_main)
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| p.target.run_to_main)
                .is_some(),
            false,
        ),
    );
    let mask_interrupts_on_step = project_cfg
        .as_ref()
        .map(|c| c.debug.mask_interrupts_on_step);
    let vector_catch = project_cfg.as_ref().map(|c| c.debug.vector_catch);

    let family = project_cfg
        .as_ref()
        .and_then(|p| non_empty(p.target.family.clone()))
        .or_else(|| {
            device
                .as_deref()
                .and_then(family_for_device)
                .map(str::to_owned)
        });

    let freeze_on_halt = project_cfg
        .as_ref()
        .map(|p| p.debug.freeze_on_halt.clone())
        .unwrap_or_default();
    provenance.insert(
        "freezeOnHalt".to_owned(),
        pick_source(false, !freeze_on_halt.is_empty(), false),
    );

    let (active_preset, preset_signals) = parse_jsonc(&root.join(".haltd/timeline-presets.json"))
        .map(|val| {
            let active = val["activePreset"].as_str().map(str::to_owned);
            let count = active
                .as_deref()
                .and_then(|name| {
                    val["presets"]
                        .as_array()?
                        .iter()
                        .find(|p| p["name"].as_str() == Some(name))
                        .and_then(|p| p["signals"].as_array().map(Vec::len))
                })
                .unwrap_or(0);
            (active, count)
        })
        .unwrap_or((None, 0));

    let build_command = project_cfg
        .as_ref()
        .and_then(|c| non_empty(c.build.command.clone()))
        .or_else(|| find_build_command(&root));
    provenance.insert(
        "buildCommand".to_owned(),
        pick_source(
            raw_local
                .as_ref()
                .and_then(|l| non_empty(l.build.command.clone()))
                .is_some(),
            raw_project
                .as_ref()
                .and_then(|p| non_empty(p.build.command.clone()))
                .is_some(),
            build_command.is_some(),
        ),
    );

    let config_source = if has_project_yaml {
        Some("project.yaml".to_owned())
    } else if has_local_yaml {
        Some("local.yaml".to_owned())
    } else {
        Some("auto".to_owned())
    };

    Ok(ProjectSummary {
        ok: true,
        root: root.to_string_lossy().into_owned(),
        device,
        family,
        interface,
        speed_khz,
        speed_auto,
        probe_kind,
        probe_selector,
        serial,
        dll,
        elf,
        elf_exists,
        elf_mtime_ms,
        svd,
        build_command,
        project_yaml: has_project_yaml.then(|| project_yaml_path.to_string_lossy().into_owned()),
        local_yaml: has_local_yaml.then(|| local_yaml_path.to_string_lossy().into_owned()),
        config_source,
        flash,
        run_to_main,
        mask_interrupts_on_step,
        vector_catch,
        freeze_on_halt,
        active_preset,
        preset_signals,
        discovered_elfs,
        provenance,
    })
}

/// Initialize `<dir>/.haltd/project.yaml`, optional `.haltd/local.yaml`, and `.haltd/.gitignore`.
pub fn init_project(dir: &Path, opts: &InitProjectOptions) -> Result<InitProjectResult, String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create project directory {}: {e}", dir.display()))?;
    let root = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let haltd_dir = root.join(".haltd");
    ensure_haltd_gitignore(&root).map_err(|e| {
        format!(
            "cannot update {}: {e}",
            haltd_dir.join(".gitignore").display()
        )
    })?;

    let project_yaml_path = haltd_dir.join("project.yaml");
    if project_yaml_path.exists() && !opts.force {
        return Err(format!(
            "{} already exists (pass --force to overwrite)",
            project_yaml_path.display()
        ));
    }

    let discovered = discover_project(&root).ok();
    let device = non_empty(opts.device.clone())
        .or_else(|| discovered.as_ref().and_then(|d| d.device.clone()));
    let family = device
        .as_deref()
        .and_then(family_for_device)
        .map(str::to_owned);
    let raw_elf =
        non_empty(opts.elf.clone()).or_else(|| discovered.as_ref().and_then(|d| d.elf.clone()));
    let rel_elf = raw_elf.map(|e| relativize_to_root(&root, &e));
    let interface = non_empty(opts.interface.clone())
        .or_else(|| discovered.as_ref().and_then(|d| d.interface.clone()))
        .unwrap_or_else(|| "SWD".to_owned());
    let speed = opts.speed.unwrap_or_else(|| {
        discovered
            .as_ref()
            .and_then(|d| d.speed_khz)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(4000)
    });
    let build_command = non_empty(opts.build_command.clone())
        .or_else(|| discovered.as_ref().and_then(|d| d.build_command.clone()));

    let mut yaml = String::from("# Haltd official project configuration (team-shared)\n# Machine-local probe selection belongs in .haltd/local.yaml (gitignored).\ntarget:\n");
    if let Some(ref dev) = device {
        yaml.push_str(&format!("  device: {}\n", yaml_quote(dev)));
    }
    if let Some(ref fam) = family {
        yaml.push_str(&format!("  family: {fam}\n"));
    }
    if let Some(ref elf_val) = rel_elf {
        yaml.push_str(&format!("  elf: {}\n", yaml_quote(elf_val)));
    }
    yaml.push_str(&format!("  interface: {interface}\n"));
    yaml.push_str(&format!("  speed: {speed}\n"));
    yaml.push_str("  flash: changed\n  runToMain: true\n");

    if let Some(ref cmd) = build_command {
        yaml.push_str(&format!("\nbuild:\n  command: {}\n", yaml_quote(cmd)));
    }

    yaml.push_str(
        "\ndebug:\n  maskInterruptsOnStep: true\n  vectorCatch: true\n  flashBreakpoints: auto\n  freezeOnHalt: []\n\nsampling:\n  periodUs: 1000\n  watchRateHz: 5\n\nrtt:\n  autoDecode: true\n  autoTimeline: true\n\nrecording:\n  autoRolling: true\n  retentionSecs: 300\n  maxSizeMb: 512\n",
    );

    fs::write(&project_yaml_path, yaml)
        .map_err(|e| format!("cannot write {}: {e}", project_yaml_path.display()))?;

    let mut local_written = None;
    let local_selector = non_empty(opts.serial.clone());
    let local_dll = non_empty(opts.dll.clone());
    if opts.probe_kind.is_some() || local_selector.is_some() || local_dll.is_some() {
        let local_path = haltd_dir.join("local.yaml");
        let existing_local = if local_path.is_file() {
            ProjectConfig::load_local(&local_path).unwrap_or_default()
        } else {
            LocalOverride::default()
        };
        let mut updated = existing_local;
        if let Some(kind) = opts.probe_kind {
            updated.probe.kind = Some(kind);
        }
        if let Some(selector) = local_selector {
            updated.probe.selector = Some(selector);
        }
        if let Some(dll_val) = local_dll {
            updated.probe.dll = Some(dll_val);
        }
        let body = serde_yaml::to_string(&updated)
            .map_err(|e| format!("cannot serialize {}: {e}", local_path.display()))?;
        fs::write(&local_path, body)
            .map_err(|e| format!("cannot write {}: {e}", local_path.display()))?;
        local_written = Some(local_path.to_string_lossy().into_owned());
    }

    Ok(InitProjectResult {
        ok: true,
        root: root.to_string_lossy().into_owned(),
        project_yaml: project_yaml_path.to_string_lossy().into_owned(),
        local_yaml: local_written,
        gitignore: haltd_dir.join(".gitignore").to_string_lossy().into_owned(),
        device,
        elf: rel_elf,
        build_command,
    })
}

/// Built-in overlay profile name for a target device string (SSOT in `targets`).
pub use targets::overlay_family_for_device as family_for_device;

#[cfg(test)]
mod tests;
