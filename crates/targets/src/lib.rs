//! Target chip metadata registry powered by `probe-rs-target` and optional
//! `devices/*.yaml` debug overlays.

pub mod overlay;

use std::path::Path;
use std::sync::OnceLock;

use probe_rs_target::{
    Chip, ChipFamily, CoreType, MemoryRegion as ProbeMemoryRegion, RawFlashAlgorithm,
};
use serde::Serialize;

pub use overlay::{overlay_family_for_device, RegisterBit, RegisterWrite, TargetOverlay};
pub use probe_rs_target;

const BUILTIN_STM32H7: &str = include_str!("../builtin/stm32h7.yaml");
const BUILTIN_STM32G4: &str = include_str!("../builtin/stm32g4.yaml");
const BUILTIN_STM32F1: &str = include_str!("../builtin/stm32f1.yaml");
const BUILTIN_STM32F4: &str = include_str!("../builtin/stm32f4.yaml");
const BUILTIN_STM32L4: &str = include_str!("../builtin/stm32l4.yaml");

pub type Result<T, E = TargetError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum TargetError {
    #[error("no built-in device overlay for {0:?}")]
    UnknownOverlay(String),
    #[error("invalid device overlay {family}: {detail}")]
    InvalidOverlay { family: String, detail: String },
    #[error("cannot read target description {}: {source}", path.display())]
    Io {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error("invalid target YAML: {0}")]
    InvalidYaml(String),
    #[error("invalid target definition: {0}")]
    Validation(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    Ram,
    Flash,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub name: String,
    pub start: u32,
    pub size: u32,
    pub kind: MemoryKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetCatalogEntry {
    pub name: String,
    pub manufacturer: String,
    pub core: String,
    pub flash_size: u64,
    pub ram_size: u64,
    pub family: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ResolvedTarget {
    pub chip: Chip,
    pub family_name: String,
    pub memory_regions: Vec<MemoryRegion>,
    pub flash_algorithms: Vec<RawFlashAlgorithm>,
    pub overlay: Option<TargetOverlay>,
}

impl ResolvedTarget {
    /// Convert memory map to `(start, end, is_ram)` tuples consumed by `sampler`.
    pub fn memory_bounds(&self) -> Vec<(u32, u32, bool)> {
        self.memory_regions
            .iter()
            .filter_map(|region| match region.kind {
                MemoryKind::Ram => {
                    Some((region.start, region.start.saturating_add(region.size), true))
                }
                MemoryKind::Flash => Some((
                    region.start,
                    region.start.saturating_add(region.size),
                    false,
                )),
                MemoryKind::Generic => None,
            })
            .collect()
    }

    /// True if `[addr, addr + len)` overlaps any flash region on this target.
    pub fn is_flash_overlap(&self, addr: u32, len: usize) -> bool {
        let end = u64::from(addr).saturating_add(len as u64);
        self.memory_regions.iter().any(|region| {
            region.kind == MemoryKind::Flash
                && u64::from(addr) < u64::from(region.start) + u64::from(region.size)
                && end > u64::from(region.start)
        })
    }

    pub fn covers(&self, kind: MemoryKind, addr: u32) -> bool {
        self.memory_regions.iter().any(|region| {
            region.kind == kind
                && addr >= region.start
                && u64::from(addr) < u64::from(region.start) + u64::from(region.size)
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct TargetRegistry {
    families: Vec<ChipFamily>,
}

impl TargetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Built-in target registry with common STM32 families compiled in.
    pub fn builtin() -> &'static Self {
        static BUILTIN: OnceLock<TargetRegistry> = OnceLock::new();
        BUILTIN.get_or_init(|| {
            let mut reg = Self::new();
            for yaml in [
                BUILTIN_STM32H7,
                BUILTIN_STM32G4,
                BUILTIN_STM32F1,
                BUILTIN_STM32F4,
                BUILTIN_STM32L4,
            ] {
                reg.add_family_from_yaml(yaml)
                    .expect("built-in target YAML must be valid");
            }
            reg
        })
    }

    pub fn add_family_from_yaml(&mut self, yaml: &str) -> Result<()> {
        let family: ChipFamily =
            serde_yaml::from_str(yaml).map_err(|e| TargetError::InvalidYaml(e.to_string()))?;
        family.validate().map_err(TargetError::Validation)?;
        self.families.push(family);
        Ok(())
    }

    pub fn add_family_from_file(&mut self, path: &Path) -> Result<()> {
        let yaml = std::fs::read_to_string(path).map_err(|source| TargetError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        self.add_family_from_yaml(&yaml)
    }

    /// Resolve target chip metadata and optional debug overlay.
    pub fn resolve(&self, device: &str, overlay_family: Option<&str>) -> Option<ResolvedTarget> {
        let (family, chip) = self.find_chip(device, overlay_family)?;
        let overlay = self.resolve_overlay(device, overlay_family);
        let flash_algorithms = chip
            .flash_algorithms
            .iter()
            .filter_map(|name| family.get_algorithm_for_chip(name, chip))
            .collect();
        let memory_regions = chip.memory_map.iter().filter_map(convert_region).collect();
        Some(ResolvedTarget {
            chip: chip.clone(),
            family_name: family.name.clone(),
            memory_regions,
            flash_algorithms,
            overlay,
        })
    }

    /// Resolve optional `devices/*.yaml` debug overlay independently of chip map.
    pub fn resolve_overlay(
        &self,
        device: &str,
        overlay_family: Option<&str>,
    ) -> Option<TargetOverlay> {
        let family = overlay_family
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| overlay_family_for_device(device))?;
        TargetOverlay::builtin(family).ok()
    }

    /// Convenience helper returning `(start, end, is_ram)` tuples for `sampler`.
    pub fn memory_bounds_for(
        &self,
        device: &str,
        overlay_family: Option<&str>,
    ) -> Vec<(u32, u32, bool)> {
        self.resolve(device, overlay_family)
            .map(|target| target.memory_bounds())
            .unwrap_or_default()
    }

    /// Enumerate all known chip variants across registered families.
    pub fn list_catalog(&self) -> Vec<TargetCatalogEntry> {
        let mut entries = Vec::new();
        for family in &self.families {
            let manufacturer = family
                .manufacturer
                .and_then(|code| code.get())
                .unwrap_or("Generic")
                .to_owned();
            for chip in &family.variants {
                let core = chip
                    .cores
                    .first()
                    .map(|c| core_type_label(c.core_type).to_owned())
                    .unwrap_or_else(|| "ARM".to_owned());
                let (mut flash_size, mut ram_size) = (0u64, 0u64);
                for region in &chip.memory_map {
                    let r = region.address_range();
                    let len = r.end.saturating_sub(r.start);
                    match region {
                        ProbeMemoryRegion::Nvm(_) => flash_size = flash_size.saturating_add(len),
                        ProbeMemoryRegion::Ram(ram) if !ram.is_alias => {
                            ram_size = ram_size.saturating_add(len);
                        }
                        _ => {}
                    }
                }
                entries.push(TargetCatalogEntry {
                    family: overlay_family_for_device(&chip.name).map(str::to_owned),
                    name: chip.name.clone(),
                    manufacturer: manufacturer.clone(),
                    core,
                    flash_size,
                    ram_size,
                });
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    fn find_chip<'a>(
        &'a self,
        device: &str,
        overlay_family: Option<&str>,
    ) -> Option<(&'a ChipFamily, &'a Chip)> {
        let upper = device.trim().to_ascii_uppercase();
        if !upper.is_empty() {
            // Tier 1: exact chip name or package variant match.
            for family in &self.families {
                for chip in &family.variants {
                    if chip
                        .package_variants()
                        .any(|variant| variant.eq_ignore_ascii_case(&upper))
                    {
                        return Some((family, chip));
                    }
                }
            }
            // Tier 2: longest prefix match on order code / variant stem (>= 8 chars, e.g. STM32H743IIT6 -> STM32H743).
            let mut best: Option<(usize, &ChipFamily, &Chip)> = None;
            for family in &self.families {
                for chip in &family.variants {
                    for variant in chip.package_variants() {
                        let var_upper = variant.to_ascii_uppercase();
                        let common = common_prefix_len(&upper, &var_upper);
                        if common >= 8 && best.is_none_or(|(score, _, _)| common > score) {
                            best = Some((common, family, chip));
                        }
                    }
                }
            }
            if let Some((_, family, chip)) = best {
                return Some((family, chip));
            }
        }

        // Tier 3: known STM32 series stem fallback.
        let fallback_name = series_representative(&upper, overlay_family)?;
        for family in &self.families {
            if let Some(chip) = family
                .variants
                .iter()
                .find(|chip| chip.name.eq_ignore_ascii_case(fallback_name))
            {
                return Some((family, chip));
            }
        }
        None
    }
}

fn series_representative(upper: &str, overlay_family: Option<&str>) -> Option<&'static str> {
    if upper.starts_with("STM32H74") || upper.starts_with("STM32H75") {
        Some("STM32H743ZI")
    } else if upper.starts_with("STM32H7") {
        Some("STM32H723VG")
    } else if upper.starts_with("STM32G4") {
        Some("STM32G474RE")
    } else if upper.starts_with("STM32F1") {
        Some("STM32F103C8")
    } else if upper.starts_with("STM32F4") {
        Some("STM32F407VG")
    } else if upper.starts_with("STM32L4") {
        Some("STM32L476RG")
    } else {
        match overlay_family {
            Some("stm32h74") => Some("STM32H743ZI"),
            Some("stm32h7") => Some("STM32H723VG"),
            Some("stm32g4") => Some("STM32G474RE"),
            Some("stm32f1") => Some("STM32F103C8"),
            _ => None,
        }
    }
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

fn convert_region(region: &ProbeMemoryRegion) -> Option<MemoryRegion> {
    let range = region.address_range();
    let start = u32::try_from(range.start).ok()?;
    let size = u32::try_from(range.end.saturating_sub(range.start)).ok()?;
    let (name, kind) = match region {
        ProbeMemoryRegion::Ram(r) => (
            r.name.clone().unwrap_or_else(|| "RAM".to_owned()),
            MemoryKind::Ram,
        ),
        ProbeMemoryRegion::Nvm(n) => (
            n.name.clone().unwrap_or_else(|| "FLASH".to_owned()),
            MemoryKind::Flash,
        ),
        ProbeMemoryRegion::Generic(g) => (
            g.name.clone().unwrap_or_else(|| "GENERIC".to_owned()),
            MemoryKind::Generic,
        ),
    };
    Some(MemoryRegion {
        name,
        start,
        size,
        kind,
    })
}

fn core_type_label(core: CoreType) -> &'static str {
    match core {
        CoreType::Armv6m => "Cortex-M0/M0+",
        CoreType::Armv7m => "Cortex-M3",
        CoreType::Armv7em => "Cortex-M4/M7",
        CoreType::Armv8m => "Cortex-M23/M33",
        CoreType::Armv7a => "Cortex-A",
        CoreType::Armv7r => "Cortex-R",
        CoreType::Armv8a => "ARMv8-A",
        CoreType::Riscv => "RISC-V 32",
        CoreType::Riscv64 => "RISC-V 64",
        CoreType::Xtensa => "Xtensa",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_h7_and_h74_layouts_and_overlays_resolve() {
        let reg = TargetRegistry::builtin();

        let h723 = reg.resolve("STM32H723VG", None).unwrap();
        assert_eq!(h723.overlay.as_ref().unwrap().family, "stm32h7");
        assert!(h723.covers(MemoryKind::Ram, 0x2404_FFFF));
        assert!(!h723.covers(MemoryKind::Ram, 0x2405_0000));
        assert!(h723.covers(MemoryKind::Flash, 0x080F_FFFF));

        let h743 = reg.resolve("STM32H743IIT6", None).unwrap();
        assert_eq!(h743.chip.name, "STM32H743ZI");
        assert_eq!(h743.overlay.as_ref().unwrap().family, "stm32h74");
        assert!(h743.covers(MemoryKind::Ram, 0x2407_FFFF));
        assert!(h743.covers(MemoryKind::Ram, 0x3004_7FFF));
        assert!(h743.covers(MemoryKind::Flash, 0x081F_FFFF));
        assert!(h743.is_flash_overlap(0x0800_1000, 16));
        assert!(!h743.is_flash_overlap(0x2000_0000, 16));
    }

    #[test]
    fn builtin_g4_and_f1_cover_expected_ram_and_flash() {
        let reg = TargetRegistry::builtin();

        let g4 = reg.resolve("STM32G431CB", None).unwrap();
        assert_eq!(g4.overlay.as_ref().unwrap().family, "stm32g4");
        assert!(g4.covers(MemoryKind::Ram, 0x1000_7FFF), "CCM");
        assert!(g4.covers(MemoryKind::Ram, 0x2001_FFFF));
        assert!(g4.covers(MemoryKind::Flash, 0x0807_FFFF));

        let f1 = reg.resolve("stm32f103c8", None).unwrap();
        assert_eq!(f1.overlay.as_ref().unwrap().family, "stm32f1");
        assert!(f1.covers(MemoryKind::Ram, 0x2001_7FFF));
        assert!(f1.covers(MemoryKind::Flash, 0x080F_FFFF));
    }

    #[test]
    fn chips_without_overlay_still_resolve_memory_map() {
        let reg = TargetRegistry::builtin();
        let f4 = reg.resolve("STM32F407VG", None).unwrap();
        assert!(f4.overlay.is_none());
        assert!(f4.covers(MemoryKind::Ram, 0x2001_FFFF));
        assert!(f4.covers(MemoryKind::Flash, 0x080F_FFFF));
        assert!(!f4.memory_bounds().is_empty());

        // Unknown chips resolve cleanly to None without erroring.
        assert!(reg.resolve("nRF52840_xxAA", None).is_none());
    }

    #[test]
    fn external_yaml_with_flash_algorithm_loads_into_registry() {
        let custom_yaml = r#"
name: CustomMcu
manufacturer:
  id: 0x20
  cc: 0x00
variants:
  - name: CUSTOM_CHIP_1
    part: 0x1234
    svd: null
    cores:
      - name: main
        type: armv8m
        core_access_options: !Arm
          ap: !v1 0
          targetsel: null
          debug_base: null
          cti_base: null
          jtag_tap: null
    memory_map:
      - !Ram
        name: SRAM
        range: { start: 0x20000000, end: 0x20010000 }
        cores: [main]
      - !Nvm
        name: FLASH
        range: { start: 0x08000000, end: 0x08040000 }
        cores: [main]
    flash_algorithms: [custom_algo]
    rtt_scan_ranges: null
flash_algorithms:
  - name: custom_algo
    description: Custom Flash Algorithm
    default: true
    instructions: AAAA
    load_address: 0x20000000
    data_load_address: 0x20001000
    pc_init: 0x20000001
    pc_uninit: 0x20000011
    pc_program_page: 0x20000021
    pc_erase_sector: 0x20000031
    pc_erase_all: null
    pc_verify: null
    pc_blank_check: null
    pc_read: null
    data_section_offset: 0x100
    flash_properties:
      address_range: { start: 0x08000000, end: 0x08040000 }
      page_size: 0x800
      erased_byte_value: 0xff
      program_page_timeout: 500
      erase_sector_timeout: 1000
      sectors:
        - { size: 0x800, address: 0x0 }
    cores: [main]
    stack_size: 1024
"#;
        let mut reg = TargetRegistry::new();
        reg.add_family_from_yaml(custom_yaml).unwrap();
        let resolved = reg.resolve("CUSTOM_CHIP_1", None).unwrap();
        assert_eq!(resolved.family_name, "CustomMcu");
        assert_eq!(resolved.flash_algorithms.len(), 1);
        assert_eq!(resolved.flash_algorithms[0].name, "custom_algo");
        assert_eq!(resolved.flash_algorithms[0].instructions, vec![0, 0, 0]);
        assert!(resolved.covers(MemoryKind::Flash, 0x0803_FFFF));
    }

    #[test]
    fn catalog_lists_builtin_chips_with_sizes_and_manufacturer() {
        let catalog = TargetRegistry::builtin().list_catalog();
        assert!(catalog.len() >= 5);
        let h723 = catalog.iter().find(|e| e.name == "STM32H723VG").unwrap();
        assert_eq!(h723.manufacturer, "STMicroelectronics");
        assert_eq!(h723.family.as_deref(), Some("stm32h7"));
        assert_eq!(h723.flash_size, 0x0010_0000);
        // ITCM + DTCM + D1 + D2 + D3 = 64K + 128K + 320K + 32K + 16K = 560 KiB
        assert_eq!(h723.ram_size, 560 * 1024);

        let h743 = catalog.iter().find(|e| e.name == "STM32H743ZI").unwrap();
        // Excludes D2_ALIAS (is_alias: true)
        assert_eq!(h743.flash_size, 0x0020_0000);
        // ITCM 64K + DTCM 128K + D1 512K + D2 288K + D3 64K + BKPSRAM 4K = 1060 KiB
        assert_eq!(h743.ram_size, 1060 * 1024);
    }
}
