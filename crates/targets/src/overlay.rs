//! Optional per-family debug enhancements (`DBGMCU` & `freezeOnHalt`) loaded
//! from `devices/*.yaml`.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{Result, TargetError};

const STM32H7_YAML: &str = include_str!("../../../devices/stm32h7.yaml");
const STM32H74_YAML: &str = include_str!("../../../devices/stm32h74.yaml");
const STM32G4_YAML: &str = include_str!("../../../devices/stm32g4.yaml");
const STM32F1_YAML: &str = include_str!("../../../devices/stm32f1.yaml");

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
    #[serde(default)]
    pub post_connect: Vec<RegisterWrite>,
    #[serde(default)]
    pub freeze: BTreeMap<String, RegisterBit>,
}

impl TargetOverlay {
    /// Load a built-in debug overlay profile by family name.
    pub fn builtin(family: &str) -> Result<Self> {
        let yaml = match family {
            "stm32h7" => STM32H7_YAML,
            "stm32h74" => STM32H74_YAML,
            "stm32g4" => STM32G4_YAML,
            "stm32f1" => STM32F1_YAML,
            other => return Err(TargetError::UnknownOverlay(other.to_owned())),
        };
        serde_yaml::from_str(yaml).map_err(|error| TargetError::InvalidOverlay {
            family: family.to_owned(),
            detail: error.to_string(),
        })
    }
}

/// Built-in debug overlay family name for a target device string (SSOT).
pub fn overlay_family_for_device(device: &str) -> Option<&'static str> {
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
    fn builtin_h7_overlay_parses() {
        let p = TargetOverlay::builtin("stm32h7").unwrap();
        assert_eq!(p.post_connect[0].set, 0x0060_0187);
        assert_eq!(p.freeze["iwdg1"].addr, 0x5C00_1054);
        assert_eq!(p.freeze["iwdg1"].bit, 18);
        assert_eq!(p.freeze["wwdg1"].bit, 6);
    }

    #[test]
    fn builtin_h74_overlay_differs_from_h72() {
        let p = TargetOverlay::builtin("stm32h74").unwrap();
        // No DBG_STOPD3 or DBG_STANDBYD3 on these parts.
        assert_eq!(p.post_connect[0].set, 0x0060_0007);
        assert_eq!(p.freeze["iwdg1"].addr, 0x5C00_1054);
        assert_eq!(p.freeze["hrtim"].bit, 29);
    }

    #[test]
    fn builtin_g4_overlay_parses() {
        let p = TargetOverlay::builtin("stm32g4").unwrap();
        assert_eq!(p.post_connect[0].addr, 0xE004_2004);
        assert_eq!(p.freeze["iwdg"].addr, 0xE004_2008);
        assert_eq!(p.freeze["iwdg"].bit, 12);
        assert_eq!(p.freeze["tim1"].addr, 0xE004_2010);
        assert_eq!(p.freeze["tim1"].bit, 11);
    }

    #[test]
    fn f1_overlay_parses() {
        let p = TargetOverlay::builtin("stm32f1").unwrap();
        assert_eq!(p.post_connect[0].addr, 0xE004_2004);
        assert_eq!(p.freeze["iwdg"].bit, 8);
    }

    #[test]
    fn unknown_family_is_an_error() {
        assert!(TargetOverlay::builtin("stm32xx").is_err());
    }

    #[test]
    fn device_names_map_to_overlay_families() {
        assert_eq!(overlay_family_for_device("STM32H723VG"), Some("stm32h7"));
        assert_eq!(overlay_family_for_device("STM32H743ZI"), Some("stm32h74"));
        assert_eq!(overlay_family_for_device("STM32G474RE"), Some("stm32g4"));
        assert_eq!(overlay_family_for_device("stm32f103c8"), Some("stm32f1"));
        assert_eq!(overlay_family_for_device("nRF52840"), None);
    }
}
