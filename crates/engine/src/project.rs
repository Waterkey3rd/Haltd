//! `.haltd/project.yaml` (DESIGN §7.2), the parts the debug engine uses.

use std::cmp::Reverse;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub use haltd_protocol::ProjectSummary;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub target: TargetConfig,
    pub debug: DebugConfig,
    /// Rule files, relative to the workspace.
    pub visualizers: Vec<String>,
    pub sampling: SamplingOptions,
    pub rtt: RttOptions,
    pub recording: RecordingOptions,
    /// CMSIS-SVD file for the peripheral view, relative to the workspace.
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
            hss: HssOptions::default(),
            watch_rate_hz: 5,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TargetConfig {
    /// Profile under `devices/`; inferred from the device name when absent.
    pub family: Option<String>,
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

impl ProjectConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_yaml::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))
    }

    /// Resolve visualizer Lua rule files for a workspace: includes
    /// `.haltd/visualizers.lua` if present, followed by `configured` entries
    /// (keeping later entries higher priority without duplicates).
    pub fn resolve_visualizer_files(workspace: &Path, configured: &[String]) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let default_file = workspace.join(".haltd").join("visualizers.lua");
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

/// Strip `//` and `/* ... */` comments outside strings so `.vscode/*.json` parses reliably.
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

fn parse_jsonc(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let stripped = strip_jsonc_comments(&text);
    serde_json::from_str(&stripped).ok()
}

fn find_build_command(root: &Path, task_label: Option<&str>) -> Option<String> {
    let tasks_val = parse_jsonc(&root.join(".vscode/tasks.json"));
    if let (Some(label), Some(tasks_json)) = (task_label, tasks_val.as_ref()) {
        if let Some(tasks) = tasks_json["tasks"].as_array() {
            if let Some(found) = tasks.iter().find(|t| t["label"].as_str() == Some(label)) {
                if let Some(cmd) = found["command"].as_str() {
                    let args: Vec<&str> = found["args"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let raw_cmd = if args.is_empty() {
                        cmd.to_owned()
                    } else {
                        format!("{cmd} {}", args.join(" "))
                    };
                    return Some(expand_ws_var(&raw_cmd, root));
                }
            }
        }
    }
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

fn find_fallback_elf(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut candidates: Vec<(u128, PathBuf)> = Vec::new();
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
                    let mtime_ns = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos());
                    candidates.push((mtime_ns, path));
                }
            }
        }
    }
    candidates.sort_by(|a, b| Reverse(a.0).cmp(&Reverse(b.0)).then_with(|| a.1.cmp(&b.1)));
    candidates.into_iter().next().map(|(_, path)| path)
}

/// Discover Haltd project configuration, device, ELF, build command, and active Timeline preset.
pub fn discover_project(dir: &Path) -> Result<ProjectSummary, String> {
    let root = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let launch = parse_jsonc(&root.join(".vscode/launch.json"));
    let haltd_cfg = launch.as_ref().and_then(|val| {
        val["configurations"]
            .as_array()?
            .iter()
            .find(|cfg| cfg["type"].as_str() == Some("haltd"))
            .cloned()
    });

    let mut device = haltd_cfg
        .as_ref()
        .and_then(|c| c["device"].as_str().map(str::to_owned));
    if device.is_none() {
        device = detect_device_from_ioc(&root);
    }

    let interface = haltd_cfg
        .as_ref()
        .and_then(|c| c["interface"].as_str().map(str::to_owned));
    let speed_khz = haltd_cfg.as_ref().and_then(|c| c["speed"].as_u64());
    let pre_launch_task = haltd_cfg
        .as_ref()
        .and_then(|c| c["preLaunchTask"].as_str().map(str::to_owned));

    let elf_raw = haltd_cfg
        .as_ref()
        .and_then(|c| c["elf"].as_str().map(|s| expand_ws_var(s, &root)));
    let elf_path = elf_raw
        .map(PathBuf::from)
        .or_else(|| find_fallback_elf(&root));
    let elf_exists = elf_path.as_ref().is_some_and(|p| p.is_file());
    let elf = elf_path.map(|p| p.to_string_lossy().into_owned());

    let project_yaml_path = haltd_cfg
        .as_ref()
        .and_then(|c| {
            c["project"]
                .as_str()
                .map(|s| PathBuf::from(expand_ws_var(s, &root)))
        })
        .unwrap_or_else(|| root.join(".haltd/project.yaml"));
    let project_cfg = if project_yaml_path.is_file() {
        ProjectConfig::load(&project_yaml_path).ok()
    } else {
        None
    };

    let svd = haltd_cfg
        .as_ref()
        .and_then(|c| c["svd"].as_str().map(|s| expand_ws_var(s, &root)))
        .or_else(|| {
            project_cfg.as_ref().and_then(|p| {
                p.svd
                    .as_ref()
                    .map(|s| root.join(s).to_string_lossy().into_owned())
            })
        });

    let family = project_cfg
        .as_ref()
        .and_then(|p| p.target.family.clone())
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

    let build_command = find_build_command(&root, pre_launch_task.as_deref());

    Ok(ProjectSummary {
        ok: true,
        root: root.to_string_lossy().into_owned(),
        device,
        family,
        interface,
        speed_khz,
        elf,
        elf_exists,
        svd,
        pre_launch_task,
        build_command,
        project_yaml: project_yaml_path
            .is_file()
            .then(|| project_yaml_path.to_string_lossy().into_owned()),
        freeze_on_halt,
        active_preset,
        preset_signals,
    })
}

/// Built-in profile name for a J-Link device string.
pub fn family_for_device(device: &str) -> Option<&'static str> {
    let device = device.to_ascii_uppercase();
    if device.starts_with("STM32H74") || device.starts_with("STM32H75") {
        Some("stm32h74")
    } else if device.starts_with("STM32H7") {
        Some("stm32h7")
    } else if device.starts_with("STM32G4") {
        Some("stm32g4")
    } else if device.starts_with("STM32F1") {
        Some("stm32f1")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_sections_take_defaults() {
        let config: ProjectConfig = serde_yaml::from_str("target: { family: stm32h7 }").unwrap();
        assert_eq!(config.target.family.as_deref(), Some("stm32h7"));
        assert!(config.debug.mask_interrupts_on_step);
        assert_eq!(config.debug.flash_breakpoints, FlashBreakpoints::Auto);
    }

    #[test]
    fn debug_options_parse() {
        let config: ProjectConfig = serde_yaml::from_str(
            "debug: { maskInterruptsOnStep: false, flashBreakpoints: never, freezeOnHalt: [iwdg1] }",
        )
        .unwrap();
        assert!(!config.debug.mask_interrupts_on_step);
        assert_eq!(config.debug.flash_breakpoints, FlashBreakpoints::Never);
        assert_eq!(config.debug.freeze_on_halt, ["iwdg1"]);
    }

    #[test]
    fn device_names_map_to_families() {
        assert_eq!(family_for_device("STM32H723VG"), Some("stm32h7"));
        assert_eq!(family_for_device("STM32H743ZI"), Some("stm32h74"));
        assert_eq!(family_for_device("STM32G474RE"), Some("stm32g4"));
        assert_eq!(family_for_device("STM32G431CB"), Some("stm32g4"));
        assert_eq!(family_for_device("stm32f103c8"), Some("stm32f1"));
        assert_eq!(family_for_device("nRF52840"), None);
    }

    #[test]
    fn rtt_options_default_true_and_parse_camel_case() {
        let default_cfg: ProjectConfig = serde_yaml::from_str("").unwrap();
        assert!(default_cfg.rtt.auto_decode);
        assert!(default_cfg.rtt.auto_timeline);
        let parsed: ProjectConfig = serde_yaml::from_str(
            "rtt: { config: custom.yaml, autoDecode: false, autoTimeline: false }",
        )
        .unwrap();
        assert_eq!(parsed.rtt.config.as_deref(), Some("custom.yaml"));
        assert!(!parsed.rtt.auto_decode);
        assert!(!parsed.rtt.auto_timeline);
    }

    #[test]
    fn recording_options_take_defaults_and_parse_camel_case() {
        let default_cfg: ProjectConfig = serde_yaml::from_str("").unwrap();
        assert_eq!(default_cfg.recording, RecordingOptions::default());
        assert!(default_cfg.recording.auto_rolling);
        assert_eq!(default_cfg.recording.retention_secs, 300);
        assert_eq!(default_cfg.recording.max_size_mb, 512);
        assert_eq!(default_cfg.recording.segment_secs, 10);
        assert_eq!(default_cfg.recording.segment_max_mb, 4);
        assert_eq!(default_cfg.recording.flush_interval_ms, 200);
        assert_eq!(default_cfg.recording.sync_interval_ms, 1000);

        let parsed: ProjectConfig = serde_yaml::from_str(
            "recording: { autoRolling: false, retentionSecs: 600, maxSizeMb: 256, segmentSecs: 15, segmentMaxMb: 8, flushIntervalMs: 100, syncIntervalMs: 500 }",
        )
        .unwrap();
        assert!(!parsed.recording.auto_rolling);
        assert_eq!(parsed.recording.retention_secs, 600);
        assert_eq!(parsed.recording.max_size_mb, 256);
        assert_eq!(parsed.recording.segment_secs, 15);
        assert_eq!(parsed.recording.segment_max_mb, 8);
        assert_eq!(parsed.recording.flush_interval_ms, 100);
        assert_eq!(parsed.recording.sync_interval_ms, 500);
    }

    #[test]
    fn resolve_visualizer_files_picks_up_default_and_deduplicates() {
        let dir = std::env::temp_dir().join(format!("haltd-proj-vis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let haltd_dir = dir.join(".haltd");
        let sub_dir = dir.join("build").join("Debug");
        std::fs::create_dir_all(&haltd_dir).unwrap();
        std::fs::create_dir_all(&sub_dir).unwrap();

        let default_lua = haltd_dir.join("visualizers.lua");
        let extra_lua = haltd_dir.join("extra.lua");
        std::fs::write(&default_lua, "-- default\n").unwrap();
        std::fs::write(&extra_lua, "-- extra\n").unwrap();

        // Implicit .haltd/visualizers.lua is picked up before configured files.
        let resolved = ProjectConfig::resolve_visualizer_files(&dir, &[".haltd/extra.lua".into()]);
        assert_eq!(resolved, vec![default_lua.clone(), extra_lua.clone()]);

        // Explicit ordering overrides implicit placement without duplication.
        let ordered = ProjectConfig::resolve_visualizer_files(
            &dir,
            &[".haltd/extra.lua".into(), ".haltd/visualizers.lua".into()],
        );
        assert_eq!(ordered, vec![extra_lua, default_lua]);

        // find_haltd_workspace walks upward from nested subdirectories.
        assert_eq!(
            find_haltd_workspace(&sub_dir).as_deref(),
            Some(dir.as_path())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_jsonc_comments_without_corrupting_urls() {
        let src = r#"{
            // comment
            "url": "http://127.0.0.1:47110/ws", /* inline */
            "device": "STM32F103C8"
        }"#;
        let val: Value = serde_json::from_str(&strip_jsonc_comments(src)).unwrap();
        assert_eq!(val["url"], "http://127.0.0.1:47110/ws");
        assert_eq!(val["device"], "STM32F103C8");
    }

    #[test]
    fn discovers_launch_tasks_and_presets_in_temp_workspace() {
        let dir =
            std::env::temp_dir().join(format!("haltd-engine-proj-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".vscode")).unwrap();
        fs::create_dir_all(dir.join(".haltd")).unwrap();
        fs::write(
            dir.join(".vscode/launch.json"),
            r#"{
              "configurations": [{
                "name": "Haltd: Build & Debug",
                "type": "haltd",
                "request": "launch",
                "device": "STM32F103C8",
                "elf": "${workspaceFolder}/build/fw.elf",
                "preLaunchTask": "Build FW"
              }]
            }"#,
        )
        .unwrap();
        fs::write(
            dir.join(".vscode/tasks.json"),
            r#"{
              "tasks": [{
                "label": "Build FW",
                "command": "cmake",
                "args": ["--build", "build"]
              }]
            }"#,
        )
        .unwrap();
        fs::write(
            dir.join(".haltd/timeline-presets.json"),
            r#"{"version":1,"activePreset":"Default","presets":[{"name":"Default","signals":[{"kind":"expr","expr":"g_x","mode":"hss"}]}]}"#,
        )
        .unwrap();

        let summary = discover_project(&dir).unwrap();
        assert_eq!(summary.device.as_deref(), Some("STM32F103C8"));
        assert_eq!(summary.family.as_deref(), Some("stm32f1"));
        assert_eq!(
            summary.build_command.as_deref(),
            Some("cmake --build build")
        );
        assert_eq!(summary.active_preset.as_deref(), Some("Default"));
        assert_eq!(summary.preset_signals, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_elf_prefers_newest_valid_arm_elf_and_ignores_non_arm() {
        let dir =
            std::env::temp_dir().join(format!("haltd-engine-arm-elf-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("build")).unwrap();

        // Fake non-ARM ELF (x86_64 e_machine = 62)
        let mut bad_elf = vec![0u8; 64];
        bad_elf[0..4].copy_from_slice(b"\x7fELF");
        bad_elf[4] = 1;
        bad_elf[5] = 1;
        bad_elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        fs::write(dir.join("build/bad.elf"), &bad_elf).unwrap();

        // Valid ARM ELF header (ELF32 LE, e_machine = 40)
        let mut arm_elf = vec![0u8; 64];
        arm_elf[0..4].copy_from_slice(b"\x7fELF");
        arm_elf[4] = 1;
        arm_elf[5] = 1;
        arm_elf[18..20].copy_from_slice(&40u16.to_le_bytes());
        fs::write(dir.join("build/fw.elf"), &arm_elf).unwrap();

        let summary = discover_project(&dir).unwrap();
        assert!(summary.elf.as_deref().unwrap().ends_with("fw.elf"));
        assert!(summary.elf_exists);

        let _ = fs::remove_dir_all(&dir);
    }
}
