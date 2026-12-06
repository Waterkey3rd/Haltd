//! `.haltd/project.yaml` (DESIGN §7.2), the parts the debug engine uses.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub target: TargetConfig,
    pub debug: DebugConfig,
    /// Rule files, relative to the workspace.
    pub visualizers: Vec<String>,
    pub sampling: SamplingOptions,
    pub rtt: RttOptions,
    /// CMSIS-SVD file for the peripheral view, relative to the workspace.
    pub svd: Option<String>,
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
}
