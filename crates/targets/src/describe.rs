//! Serializable target description for CLI, RPC, and visual configuration views.

use serde::{Deserialize, Serialize};

use crate::{
    catalog_sizes, core_type_label, ExternalFlashAlgoInfo, MemoryKind, ResolvedTarget, Result,
    TargetRegistry,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRegionDto {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub size: u32,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterWriteDto {
    pub name: String,
    pub addr: u32,
    pub set: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreezePeripheralDto {
    pub name: String,
    pub addr: u32,
    pub bit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetOverlayDto {
    pub family: String,
    pub arch: String,
    pub post_connect: Vec<RegisterWriteDto>,
    pub freeze: Vec<FreezePeripheralDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetDescription {
    pub ok: bool,
    pub name: String,
    pub family_name: String,
    pub manufacturer: String,
    pub core: String,
    pub source: String,
    pub flash_size: u64,
    pub ram_size: u64,
    pub memory_regions: Vec<MemoryRegionDto>,
    pub flash_algorithms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_flash_algorithms: Vec<ExternalFlashAlgoInfo>,
    pub overlay: Option<TargetOverlayDto>,
}

impl ResolvedTarget {
    /// Summarize chip memory layout, flash algorithms, and debug overlay for UI/CLI consumers.
    pub fn describe(&self, manufacturer: String) -> TargetDescription {
        let (flash_size, ram_size) = catalog_sizes(&self.chip);
        let core = self
            .chip
            .cores
            .iter()
            .map(|c| core_type_label(c.core_type))
            .collect::<Vec<_>>()
            .join(" + ");
        let memory_regions = self
            .memory_regions
            .iter()
            .map(|region| MemoryRegionDto {
                name: region.name.clone(),
                start: region.start,
                end: region.start.saturating_add(region.size),
                size: region.size,
                kind: match region.kind {
                    MemoryKind::Flash => "flash".to_owned(),
                    MemoryKind::Ram => "ram".to_owned(),
                    MemoryKind::Generic => "generic".to_owned(),
                },
            })
            .collect();
        let flash_algorithms = self
            .flash_algorithms
            .iter()
            .map(|algo| algo.name.clone())
            .collect();
        let overlay = self.overlay.as_ref().map(|ov| TargetOverlayDto {
            family: ov.family.clone(),
            arch: ov.arch.clone(),
            post_connect: ov
                .post_connect
                .iter()
                .map(|reg| RegisterWriteDto {
                    name: reg.name.clone(),
                    addr: reg.addr,
                    set: reg.set,
                })
                .collect(),
            freeze: ov
                .freeze
                .iter()
                .map(|(name, bit)| FreezePeripheralDto {
                    name: name.clone(),
                    addr: bit.addr,
                    bit: bit.bit,
                })
                .collect(),
        });
        TargetDescription {
            ok: true,
            name: self.chip.name.clone(),
            family_name: self.family_name.clone(),
            manufacturer,
            core,
            source: self.source.to_owned(),
            flash_size,
            ram_size,
            memory_regions,
            flash_algorithms,
            external_flash_algorithms: self.external_flash_algorithms.clone(),
            overlay,
        }
    }
}

impl TargetRegistry {
    /// Resolve a device strictly and return its full serializable hardware description.
    pub fn describe(
        &self,
        device: &str,
        overlay_family: Option<&str>,
    ) -> Result<TargetDescription> {
        let (_, family, _) = self.unique_chip(device)?;
        let manufacturer = family
            .manufacturer
            .and_then(|id| id.get())
            .unwrap_or("Unknown")
            .to_owned();
        let resolved = self.resolve_strict(device, overlay_family)?;
        Ok(resolved.describe(manufacturer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_stm32h723_with_regions_and_overlay() {
        let desc = TargetRegistry::builtin()
            .describe("STM32H723VG", None)
            .expect("STM32H723VG should resolve");
        assert!(desc.ok);
        assert_eq!(desc.name, "STM32H723VG");
        assert!(desc.flash_size >= 1024 * 1024);
        assert!(desc.ram_size >= 256 * 1024);
        assert!(desc.memory_regions.iter().any(|r| r.kind == "flash"));
        assert!(desc.memory_regions.iter().any(|r| r.kind == "ram"));
        let overlay = desc.overlay.expect("stm32h7 overlay expected");
        assert_eq!(overlay.family, "stm32h7");
        assert!(overlay.freeze.iter().any(|p| p.name == "tim1"));
        assert!(overlay.freeze.iter().any(|p| p.name == "iwdg1"));
        assert!(!overlay.post_connect.is_empty());
    }

    #[test]
    fn describes_chip_without_overlay() {
        let desc = TargetRegistry::builtin()
            .describe("nRF52840_xxAA", None)
            .expect("nRF52840_xxAA should resolve");
        assert!(desc.overlay.is_none());
        assert!(!desc.memory_regions.is_empty());
    }
}
