//! Optional per-family debug enhancements (`postConnect` & `freezeOnHalt`) loaded
//! from built-in `devices/*.yaml` or external user/workspace overlay directories.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::{Result, TargetError};

const BUILTIN_OVERLAYS: &[(&str, &str)] = &[
    ("stm32h7", include_str!("../../../devices/stm32h7.yaml")),
    ("stm32h74", include_str!("../../../devices/stm32h74.yaml")),
    ("stm32g4", include_str!("../../../devices/stm32g4.yaml")),
    ("stm32f1", include_str!("../../../devices/stm32f1.yaml")),
];

fn default_overlay_arch() -> String {
    "arm-cortex-m".to_owned()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RegisterWrite {
    pub name: String,
    pub addr: u32,
    pub set: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct RegisterBit {
    pub addr: u32,
    pub bit: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TargetOverlay {
    pub family: String,
    /// Architecture identifier (default `"arm-cortex-m"`).
    #[serde(default = "default_overlay_arch")]
    pub arch: String,
    /// Case-insensitive device prefixes matched automatically (longest prefix wins).
    #[serde(default)]
    pub match_prefixes: Vec<String>,
    #[serde(default)]
    pub post_connect: Vec<RegisterWrite>,
    #[serde(default)]
    pub freeze: BTreeMap<String, RegisterBit>,
}

impl TargetOverlay {
    /// Parse and validate one overlay YAML definition.
    pub fn from_yaml(family_hint: &str, yaml: &str) -> Result<Self> {
        let overlay: Self =
            serde_yaml::from_str(yaml).map_err(|error| TargetError::InvalidOverlay {
                family: family_hint.to_owned(),
                detail: error.to_string(),
            })?;
        if overlay.family.trim().is_empty() {
            return Err(TargetError::InvalidOverlay {
                family: family_hint.to_owned(),
                detail: "overlay family must be non-empty".to_owned(),
            });
        }
        if overlay.freeze.values().any(|reg| reg.bit >= 32) {
            return Err(TargetError::InvalidOverlay {
                family: overlay.family.clone(),
                detail: "freeze bit must be in 0..32".into(),
            });
        }
        if overlay.arch.trim().is_empty() {
            return Err(TargetError::InvalidOverlay {
                family: overlay.family.clone(),
                detail: "overlay arch must be non-empty".to_owned(),
            });
        }
        Ok(overlay)
    }

    /// Load one overlay YAML file from disk.
    pub fn from_file(path: &Path) -> Result<Self> {
        let yaml = std::fs::read_to_string(path).map_err(|source| TargetError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let hint = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("overlay");
        Self::from_yaml(hint, &yaml)
    }

    /// All built-in overlays parsed once and cached for the process lifetime.
    pub fn builtins() -> &'static [TargetOverlay] {
        static CACHE: OnceLock<Vec<TargetOverlay>> = OnceLock::new();
        CACHE.get_or_init(|| {
            BUILTIN_OVERLAYS
                .iter()
                .map(|(family, yaml)| {
                    Self::from_yaml(family, yaml)
                        .expect("built-in device overlay YAML must be valid")
                })
                .collect()
        })
    }

    /// Load a built-in debug overlay profile by family name.
    pub fn builtin(family: &str) -> Result<Self> {
        Self::builtins()
            .iter()
            .find(|ov| ov.family.eq_ignore_ascii_case(family))
            .cloned()
            .ok_or_else(|| TargetError::UnknownOverlay(family.to_owned()))
    }

    /// Return the longest matching prefix length if this overlay matches `device`.
    pub fn match_prefix_len(&self, device: &str) -> Option<usize> {
        let upper = device.trim().to_ascii_uppercase();
        self.match_prefixes
            .iter()
            .filter_map(|prefix| {
                let p = prefix.trim().to_ascii_uppercase();
                (!p.is_empty() && upper.starts_with(&p)).then_some(p.len())
            })
            .max()
    }
}

/// Find the best matching overlay for `device` across `overlays`.
///
/// Longest matching prefix wins; on equal length, later entries win so external
/// user/workspace overlays cleanly override built-in ones.
pub fn find_overlay_for_device<'a>(
    overlays: &'a [TargetOverlay],
    device: &str,
) -> Option<&'a TargetOverlay> {
    let mut best: Option<(usize, &'a TargetOverlay)> = None;
    for overlay in overlays {
        if let Some(len) = overlay.match_prefix_len(device) {
            if best.is_none_or(|(best_len, _)| len >= best_len) {
                best = Some((len, overlay));
            }
        }
    }
    best.map(|(_, overlay)| overlay)
}

/// Built-in debug overlay family name for a target device string (SSOT).
pub fn overlay_family_for_device(device: &str) -> Option<&'static str> {
    find_overlay_for_device(TargetOverlay::builtins(), device).map(|ov| ov.family.as_str())
}

/// Load all `*.yaml` / `*.yml` overlays from a directory in deterministic order.
/// Missing directory is ignored (`Ok(empty)`); malformed YAML fails fast.
pub fn load_overlays_from_dir(dir: &Path) -> Result<Vec<TargetOverlay>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .map_err(|source| TargetError::Io {
            path: dir.to_path_buf(),
            source,
        })?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
                })
        })
        .collect();
    paths.sort();
    let mut overlays = Vec::with_capacity(paths.len());
    for path in paths {
        overlays.push(TargetOverlay::from_file(&path)?);
    }
    Ok(overlays)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_h7_and_h74_overlays_parse() {
        let h7 = TargetOverlay::builtin("stm32h7").unwrap();
        assert_eq!(h7.arch, "arm-cortex-m");
        assert_eq!(h7.post_connect[0].set, 0x0060_0187);
        assert_eq!(h7.freeze["iwdg1"].addr, 0x5C00_1054);
        assert_eq!(h7.freeze["iwdg1"].bit, 18);
        assert_eq!(h7.freeze["wwdg1"].bit, 6);

        let h74 = TargetOverlay::builtin("stm32h74").unwrap();
        assert_eq!(h74.post_connect[0].set, 0x0060_0007);
        assert_eq!(h74.freeze["hrtim"].bit, 29);
    }

    #[test]
    fn builtin_g4_and_f1_overlays_parse() {
        let g4 = TargetOverlay::builtin("stm32g4").unwrap();
        assert_eq!(g4.post_connect[0].addr, 0xE004_2004);
        assert_eq!(g4.freeze["iwdg"].addr, 0xE004_2008);
        assert_eq!(g4.freeze["iwdg"].bit, 12);
        assert_eq!(g4.freeze["tim1"].addr, 0xE004_2010);
        assert_eq!(g4.freeze["tim1"].bit, 11);

        let f1 = TargetOverlay::builtin("stm32f1").unwrap();
        assert_eq!(f1.post_connect[0].addr, 0xE004_2004);
        assert_eq!(f1.freeze["iwdg"].bit, 8);
    }

    #[test]
    fn unknown_family_is_an_error() {
        assert!(TargetOverlay::builtin("stm32xx").is_err());
    }

    #[test]
    fn device_names_map_to_overlay_families_via_longest_prefix() {
        assert_eq!(overlay_family_for_device("STM32H723VG"), Some("stm32h7"));
        assert_eq!(overlay_family_for_device("STM32H743ZI"), Some("stm32h74"));
        assert_eq!(overlay_family_for_device("STM32G474RE"), Some("stm32g4"));
        assert_eq!(overlay_family_for_device("stm32f103c8"), Some("stm32f1"));
        assert_eq!(overlay_family_for_device("nRF52840"), None);
    }

    #[test]
    fn rejects_freeze_bits_outside_a_register() {
        let yaml = "family: custom\nfreeze: { timer: {addr: 1, bit: 32} }";
        assert!(TargetOverlay::from_yaml("custom", yaml).is_err());
    }

    #[test]
    fn external_overlay_directory_loads_and_overrides_prefix() {
        let dir = std::env::temp_dir().join(format!("haltd-overlay-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("gd32f4.yaml"),
            r#"
family: gd32f4
arch: arm-cortex-m
matchPrefixes: [GD32F4]
postConnect:
  - { name: DBG_CTL0, addr: 0xE0042004, set: 0x00000007 }
freeze:
  fwdgt: { addr: 0xE0042008, bit: 12 }
"#,
        )
        .unwrap();
        let loaded = load_overlays_from_dir(&dir).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].family, "gd32f4");
        let matched = find_overlay_for_device(&loaded, "GD32F407VET6").unwrap();
        assert_eq!(matched.freeze["fwdgt"].bit, 12);

        // Broken YAML fails fast instead of silently ignoring.
        std::fs::write(dir.join("broken.yaml"), "family: [invalid").unwrap();
        assert!(matches!(
            load_overlays_from_dir(&dir),
            Err(TargetError::InvalidOverlay { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
