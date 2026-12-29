//! Target chip metadata registry powered by the probe-rs Registry and optional
//! `devices/*.yaml` debug overlays.

mod describe;
pub mod overlay;

use std::path::Path;
use std::sync::OnceLock;

use probe_rs::config::{Registry, Target};
use probe_rs_target::{
    Chip, ChipFamily, CoreType, MemoryRegion as ProbeMemoryRegion, RawFlashAlgorithm,
};
use serde::Serialize;

pub use describe::{
    FreezePeripheralDto, MemoryRegionDto, RegisterWriteDto, TargetDescription, TargetOverlayDto,
};
pub use overlay::{
    find_overlay_for_device, load_overlays_from_dir, overlay_family_for_device, RegisterBit,
    RegisterWrite, TargetOverlay,
};
pub use probe_rs_target;

/// Decode the architectural core family independently of the selected chip.
pub fn cortex_m_type(cpuid: u32) -> Option<CoreType> {
    if cpuid >> 24 != 0x41 {
        return None;
    }
    Some(match (cpuid >> 4) & 0xfff {
        0xc20 | 0xc21 | 0xc60 => CoreType::Armv6m,
        0xc23 => CoreType::Armv7m,
        0xc24 | 0xc27 => CoreType::Armv7em,
        0xd20..=0xd24 | 0xd31 => CoreType::Armv8m,
        _ => return None,
    })
}

pub type Result<T, E = TargetError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum TargetError {
    #[error("unknown target {0:?}; specify the complete chip or package name")]
    UnknownChip(String),
    #[error("ambiguous target {device:?}: {candidates:?}")]
    Ambiguous {
        device: String,
        candidates: Vec<String>,
    },
    #[error("target {0:?} requires an explicit core selection")]
    CoreSelection(String),
    #[error("target {0:?} is not a supported Cortex-M")]
    UnsupportedCore(String),
    #[error("target {0:?} has no memory map")]
    MissingMap(String),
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
    pub match_kind: &'static str,
    pub family_name: String,
    pub source: &'static str,
    pub matched_package: Option<String>,
    pub name: String,
    pub manufacturer: String,
    pub core: String,
    pub flash_size: u64,
    pub ram_size: u64,
    pub family: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ResolvedTarget {
    pub source: &'static str,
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
        if len == 0 {
            return false;
        }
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
    // Share the upstream data even when a project adds private definitions.
    builtin: &'static [ChipFamily],
    external: Vec<ChipFamily>,
    overlays: Vec<TargetOverlay>,
}

/// Summary of external families and overlays loaded from directories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExternalLoadStats {
    pub families: usize,
    pub overlays: usize,
}

impl TargetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn builtin() -> &'static Self {
        static UPSTREAM: OnceLock<Registry> = OnceLock::new();
        static BUILTIN: OnceLock<TargetRegistry> = OnceLock::new();
        BUILTIN.get_or_init(|| Self {
            builtin: UPSTREAM
                .get_or_init(Registry::from_builtin_families)
                .families(),
            external: Vec::new(),
            overlays: TargetOverlay::builtins().to_vec(),
        })
    }

    /// Create an extensible registry sharing the static built-in families and overlays.
    pub fn with_builtins() -> Self {
        Self::builtin().clone()
    }

    /// Build a registry with built-in definitions plus optional external pack/device directories.
    ///
    /// Checks (if present): `HALTD_PACKS_DIR`, `~/.config/haltd/{devices,packs/*}`,
    /// and `<workspace>/.haltd/{devices,packs/*}`.
    pub fn for_workspace(workspace: Option<&Path>) -> Result<Self> {
        let mut reg = Self::with_builtins();
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        if let Ok(env_dir) = std::env::var("HALTD_PACKS_DIR") {
            let p = std::path::PathBuf::from(env_dir.trim());
            if !p.as_os_str().is_empty() {
                roots.push(p);
            }
        }
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let cfg = std::path::PathBuf::from(home).join(".config").join("haltd");
            roots.push(cfg.join("devices"));
            roots.push(cfg.join("packs"));
        }
        if let Some(ws) = workspace {
            let dot = ws.join(".haltd");
            roots.push(dot.join("devices"));
            roots.push(dot.join("packs"));
        }
        for dir in roots {
            reg.load_external_dir(&dir)?;
        }
        Ok(reg)
    }

    /// Register an external overlay; overrides any prior overlay with the same family name.
    pub fn add_overlay(&mut self, overlay: TargetOverlay) {
        self.overlays
            .retain(|existing| !existing.family.eq_ignore_ascii_case(&overlay.family));
        self.overlays.push(overlay);
    }

    pub fn add_overlay_from_file(&mut self, path: &Path) -> Result<()> {
        self.add_overlay(TargetOverlay::from_file(path)?);
        Ok(())
    }

    /// Load overlays and/or target families from a directory.
    ///
    /// Supports both flat overlay directories (`*.yaml`) and pack directories
    /// containing `targets/*.yaml`, `overlays/*.yaml`, or nested pack subdirs.
    pub fn load_external_dir(&mut self, dir: &Path) -> Result<ExternalLoadStats> {
        if !dir.is_dir() {
            return Ok(ExternalLoadStats::default());
        }
        let mut stats = ExternalLoadStats::default();
        let targets_dir = dir.join("targets");
        let overlays_dir = dir.join("overlays");
        if targets_dir.is_dir() || overlays_dir.is_dir() {
            stats.families += self.load_families_from_dir(&targets_dir)?;
            for ov in load_overlays_from_dir(&overlays_dir)? {
                self.add_overlay(ov);
                stats.overlays += 1;
            }
            return Ok(stats);
        }
        // Flat overlays dir (e.g. `devices/*.yaml`) + optional nested pack subdirectories.
        for ov in load_overlays_from_dir(dir)? {
            self.add_overlay(ov);
            stats.overlays += 1;
        }
        let mut subdirs: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .map_err(|source| TargetError::Io {
                path: dir.to_path_buf(),
                source,
            })?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            let sub_stats = self.load_external_dir(&sub)?;
            stats.families += sub_stats.families;
            stats.overlays += sub_stats.overlays;
        }
        Ok(stats)
    }

    fn load_families_from_dir(&mut self, dir: &Path) -> Result<usize> {
        if !dir.is_dir() {
            return Ok(0);
        }
        let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .map_err(|source| TargetError::Io {
                path: dir.to_path_buf(),
                source,
            })?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
                    })
            })
            .collect();
        paths.sort();
        for path in &paths {
            self.add_family_from_file(path)?;
        }
        Ok(paths.len())
    }

    fn families(&self) -> impl Iterator<Item = (&'static str, &ChipFamily)> {
        self.builtin
            .iter()
            .map(|f| ("probe-rs", f))
            .chain(self.external.iter().map(|f| ("external", f)))
    }

    /// External files extend this instance; never replace a whole built-in family.
    pub fn add_family_from_yaml(&mut self, yaml: &str) -> Result<()> {
        let family: ChipFamily =
            serde_yaml::from_str(yaml).map_err(|e| TargetError::InvalidYaml(e.to_string()))?;
        family.validate().map_err(TargetError::Validation)?;
        if self
            .families()
            .any(|(_, existing)| existing.name.eq_ignore_ascii_case(&family.name))
        {
            return Err(TargetError::Validation(format!(
                "duplicate family {:?}",
                family.name
            )));
        }
        self.external.push(family);
        Ok(())
    }

    pub fn add_family_from_file(&mut self, path: &Path) -> Result<()> {
        let yaml = std::fs::read_to_string(path).map_err(|source| TargetError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        self.add_family_from_yaml(&yaml)
    }

    /// Unlike Registry::get_target_by_name, never accept a partial name, even
    /// when there is currently only one completion. Count chips, not aliases.
    fn unique_chip(&self, device: &str) -> Result<(&'static str, &ChipFamily, &Chip)> {
        let device = device.trim();
        let mut hits = self
            .families()
            .flat_map(|(source, family)| {
                family
                    .variants
                    .iter()
                    .map(move |chip| (source, family, chip))
            })
            .filter(|(_, _, chip)| {
                match_device(
                    &chip.name,
                    &chip.package_variants,
                    DeviceQuery::Select(device),
                )
                .is_some()
            });
        let found = hits
            .next()
            .ok_or_else(|| TargetError::UnknownChip(device.into()))?;
        if let Some(second) = hits.next() {
            let candidates = [found, second]
                .into_iter()
                .chain(hits)
                .map(|(source, f, c)| format!("{source}:{}:{}", f.name, c.name))
                .collect();
            return Err(TargetError::Ambiguous {
                device: device.into(),
                candidates,
            });
        }
        Ok(found)
    }

    /// Resolve a single supported core before opening a probe. Hand the returned
    /// Target to attach directly, not its name (which would trigger another lookup).
    pub fn target_for_attach(&self, device: &str) -> Result<Target> {
        let (_, family, chip) = self.unique_chip(device)?;
        let [core] = chip.cores.as_slice() else {
            return Err(TargetError::CoreSelection(chip.name.clone()));
        };
        if !core.core_type.is_cortex_m() {
            return Err(TargetError::UnsupportedCore(chip.name.clone()));
        }
        if chip.memory_map.is_empty() {
            return Err(TargetError::MissingMap(chip.name.clone()));
        }
        // Target::new is private. Restrict the builder to exactly the verified
        // definition so even a wildcard from another family cannot capture it.
        let mut selected = family.clone();
        selected
            .variants
            .retain(|candidate| candidate.name == chip.name);
        let mut builder = Registry::new();
        builder
            .add_target_family(selected)
            .map_err(|e| TargetError::Validation(e.to_string()))?;
        builder
            .get_target_by_name(&chip.name)
            .map_err(|e| TargetError::Validation(e.to_string()))
    }

    /// Metadata lookup does not itself imply attach or flash support.
    pub fn resolve_strict(
        &self,
        device: &str,
        overlay_family: Option<&str>,
    ) -> Result<ResolvedTarget> {
        let (source, family, chip) = self.unique_chip(device)?;
        let overlay = self.resolve_overlay(device, overlay_family)?;
        let flash_algorithms = chip
            .flash_algorithms
            .iter()
            .filter_map(|name| family.get_algorithm_for_chip(name, chip))
            .collect();
        let memory_regions = chip.memory_map.iter().filter_map(convert_region).collect();
        Ok(ResolvedTarget {
            source,
            chip: chip.clone(),
            family_name: family.name.clone(),
            memory_regions,
            flash_algorithms,
            overlay,
        })
    }

    pub fn resolve(&self, device: &str, overlay_family: Option<&str>) -> Option<ResolvedTarget> {
        self.resolve_strict(device, overlay_family).ok()
    }

    /// A missing optional profile is normal; a broken built-in or external file is not.
    pub fn resolve_overlay(
        &self,
        device: &str,
        overlay_family: Option<&str>,
    ) -> Result<Option<TargetOverlay>> {
        if let Some(family) = overlay_family.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(ov) = self
                .overlays
                .iter()
                .rev()
                .find(|ov| ov.family.eq_ignore_ascii_case(family))
            {
                return Ok(Some(ov.clone()));
            }
            return match TargetOverlay::builtin(family) {
                Ok(ov) => Ok(Some(ov)),
                Err(TargetError::UnknownOverlay(_)) => Ok(None),
                Err(err) => Err(err),
            };
        }
        let overlays = if self.overlays.is_empty() {
            TargetOverlay::builtins()
        } else {
            self.overlays.as_slice()
        };
        Ok(find_overlay_for_device(overlays, device).cloned())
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
        self.search("")
    }

    /// Discovery only. Prefixes and substrings can suggest but never select a target.
    pub fn search(&self, query: &str) -> Vec<TargetCatalogEntry> {
        let needle = query.trim().to_ascii_uppercase();
        let mut entries = Vec::new();
        for (source, family) in self.families() {
            let family_hit = family.name.to_ascii_uppercase().contains(&needle);
            let manufacturer = family
                .manufacturer
                .and_then(|code| code.get())
                .unwrap_or("Generic")
                .to_owned();
            for chip in &family.variants {
                let (match_kind, matched_package) = if let Some(hit) = match_device(
                    &chip.name,
                    &chip.package_variants,
                    DeviceQuery::Search(&needle),
                ) {
                    (hit.0, hit.1.map(str::to_owned))
                } else if let Some(package) = chip
                    .package_variants
                    .iter()
                    .find(|p| p.to_ascii_uppercase().contains(&needle))
                {
                    ("package-substring", Some(package.clone()))
                } else if family_hit {
                    ("family", None)
                } else {
                    continue;
                };
                let core = chip
                    .cores
                    .iter()
                    .map(|c| core_type_label(c.core_type))
                    .collect::<Vec<_>>()
                    .join(" + ");
                let (flash_size, ram_size) = catalog_sizes(chip);
                let overlay_pool = if self.overlays.is_empty() {
                    TargetOverlay::builtins()
                } else {
                    self.overlays.as_slice()
                };
                entries.push(TargetCatalogEntry {
                    match_kind,
                    family_name: family.name.clone(),
                    source,
                    matched_package,
                    family: find_overlay_for_device(overlay_pool, &chip.name)
                        .map(|ov| ov.family.clone()),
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
}

// Catalog sizes describe the primary banks, not every address at which a
// byte can be accessed. Keep the full original map for address checks.
pub(crate) fn catalog_sizes(chip: &Chip) -> (u64, u64) {
    let mut nvm = 0u64;
    let mut boot = 0u64;
    let mut ram = 0u64;
    for region in &chip.memory_map {
        let range = region.address_range();
        let len = range.end.saturating_sub(range.start);
        match region {
            ProbeMemoryRegion::Nvm(r) if !r.is_alias => {
                nvm = nvm.saturating_add(len);
                if r.is_boot_memory() {
                    boot = boot.saturating_add(len);
                }
            }
            ProbeMemoryRegion::Ram(r) if !r.is_alias => {
                // Some 0.32 descriptions omit is_alias on paired bus windows.
                let paired = r
                    .name
                    .as_deref()
                    .and_then(|name| name.strip_suffix("_ICODE"))
                    .is_some_and(|base| {
                        chip.memory_map.iter().any(|other| {
                            let ProbeMemoryRegion::Ram(other) = other else {
                                return false;
                            };
                            !other.is_alias
                                && other.name.as_deref().and_then(|n| n.strip_suffix("_DCODE"))
                                    == Some(base)
                                && other.range.end.saturating_sub(other.range.start) == len
                        })
                    });
                if !paired {
                    ram = ram.saturating_add(len);
                }
            }
            _ => {}
        }
    }
    // Avoid adding separate OTP/configuration regions to bootable flash.
    (if boot == 0 { nvm } else { boot }, ram)
}

/// Search only. Never use a prefix or substring to resolve a connection.
pub fn catalog_name_match(name: &str, uppercase_filter: &str) -> Option<&'static str> {
    match_device(name, &[], DeviceQuery::Search(uppercase_filter)).map(|(kind, _)| kind)
}

enum DeviceQuery<'a> {
    Select(&'a str),
    Search(&'a str),
}

// Only discovery may rank a partial chip name above a matching package.
// Selection counts each chip once, even when several package aliases match.
fn match_device<'a>(
    name: &str,
    packages: &'a [String],
    query: DeviceQuery<'_>,
) -> Option<(&'static str, Option<&'a str>)> {
    let input = match query {
        DeviceQuery::Select("") => return None,
        DeviceQuery::Search("") => return Some(("all", None)),
        DeviceQuery::Select(s) | DeviceQuery::Search(s) => s,
    };
    if name.eq_ignore_ascii_case(input) {
        return Some(("exact", None));
    }
    if let DeviceQuery::Search(needle) = query {
        if let Some(pos) = name.to_ascii_uppercase().find(needle) {
            return Some((if pos == 0 { "prefix" } else { "substring" }, None));
        }
    }
    packages
        .iter()
        .find(|p| package_matches(p, input))
        .map(|p| ("package", Some(p.as_str())))
}

// Only explicit package patterns may substitute a lowercase x. Ordinary chip
// names (e.g. Cortex-M3) are always literal. No truncation or series fallback.
fn package_matches(pattern: &str, input: &str) -> bool {
    pattern.len() == input.len()
        && pattern
            .bytes()
            .zip(input.bytes())
            .all(|(p, c)| p.eq_ignore_ascii_case(&c) || (p == b'x' && c.is_ascii_digit()))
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

pub(crate) fn core_type_label(core: CoreType) -> &'static str {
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
        assert_eq!(h743.chip.name, "STM32H743II");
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
        assert_eq!(g4.chip.name, "STM32G431CB");
        for (kind, end) in [
            (MemoryKind::Ram, 0x1000_2800),
            (MemoryKind::Ram, 0x2000_8000),
            (MemoryKind::Flash, 0x0802_0000),
        ] {
            assert!(g4.covers(kind, end - 1));
            assert!(!g4.covers(kind, end));
        }
        let g474 = reg.resolve("STM32G474RE", None).unwrap();
        assert!(g474.covers(MemoryKind::Flash, 0x0807_ffff));

        let f1 = reg.resolve("stm32f103c8", None).unwrap();
        assert_eq!(f1.overlay.as_ref().unwrap().family, "stm32f1");
        assert!(f1.covers(MemoryKind::Ram, 0x2000_4FFF));
        assert!(!f1.covers(MemoryKind::Ram, 0x2000_5000));
        assert!(f1.covers(MemoryKind::Flash, 0x0800_FFFF));
        assert!(!f1.covers(MemoryKind::Flash, 0x0801_0000));
        assert!(!f1.is_flash_overlap(0x0800_0004, 0));
    }

    #[test]
    fn chips_without_overlay_still_resolve_memory_map() {
        let reg = TargetRegistry::builtin();
        let f4 = reg.resolve("STM32F407VG", None).unwrap();
        assert!(f4.overlay.is_none());
        assert!(f4.covers(MemoryKind::Ram, 0x2001_FFFF));
        assert!(f4.covers(MemoryKind::Flash, 0x080F_FFFF));
        assert!(!f4.memory_bounds().is_empty());

        let nrf = reg.target_for_attach("nRF52840_xxAA").unwrap();
        assert!(!nrf.flash_algorithms.is_empty());
        assert!(reg.resolve("unknown-xyz", None).is_none());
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
        assert_eq!(resolved.source, "external");
        let attach = reg.target_for_attach("custom_chip_1").unwrap();
        assert_eq!(attach.flash_algorithms[0].instructions, vec![0, 0, 0]);
        assert_eq!(attach.memory_map, resolved.chip.memory_map);
        assert!(reg.add_family_from_yaml(custom_yaml).is_err());
        assert_eq!(reg.list_catalog().len(), 1);
        reg.add_family_from_yaml(&custom_yaml.replace("CustomMcu", "ConflictingMcu"))
            .unwrap();
        assert!(matches!(
            reg.target_for_attach("CUSTOM_CHIP_1"),
            Err(TargetError::Ambiguous { .. })
        ));
        assert!(reg.memory_bounds_for("CUSTOM_CHIP_1", None).is_empty());
    }

    #[test]
    fn catalog_lists_builtin_chips_with_sizes_and_manufacturer() {
        let catalog = TargetRegistry::builtin().list_catalog();
        assert!(catalog.len() >= 5);
        for (name, flash, ram) in [
            ("STM32F103C8", 64, 20),
            ("STM32G431CB", 128, 32),
            ("STM32G474RE", 512, 128),
            ("STM32L476RG", 1024, 128),
            ("STM32F407VG", 1024, 192),
            ("nRF52840_xxAA", 1024, 256),
        ] {
            let e = catalog.iter().find(|e| e.name == name).unwrap();
            assert_eq!(
                (e.flash_size, e.ram_size),
                (flash * 1024, ram * 1024),
                "{name}"
            );
        }
        let h723 = catalog.iter().find(|e| e.name == "STM32H723VG").unwrap();
        assert_eq!(h723.manufacturer, "STMicroelectronics");
        assert_eq!(h723.family.as_deref(), Some("stm32h7"));
        assert_eq!(h723.flash_size, 0x0010_0000);
        // ITCM + DTCM + D1 + D2 + D3 = 64K + 128K + 320K + 32K + 16K = 560 KiB
        assert_eq!(h723.ram_size, 560 * 1024);

        let h743 = catalog.iter().find(|e| e.name == "STM32H743ZI").unwrap();
        // Registry describes the primary SRAM banks, not D2 alias or backup SRAM.
        assert_eq!(h743.flash_size, 0x0020_0000);
        // ITCM 64K + DTCM 128K + D1 512K + D2 288K + D3 64K = 1056 KiB
        assert_eq!(h743.ram_size, 1056 * 1024);
    }

    #[test]
    fn search_ranking_does_not_decide_selection() {
        let packages = ["MCUx".to_owned()];
        assert_eq!(catalog_name_match("MCU1-A", "MCU1"), Some("prefix"));
        assert_eq!(
            match_device("MCU1-A", &packages, DeviceQuery::Search("MCU1")),
            Some(("prefix", None))
        );
        assert_eq!(
            match_device("MCU1-A", &packages, DeviceQuery::Select("mcu1")),
            Some(("package", Some("MCUx")))
        );
        assert_eq!(
            match_device("MCU1-A", &packages, DeviceQuery::Select("MCUA")),
            None
        );
    }

    #[test]
    fn only_complete_unambiguous_names_select_a_target() {
        let reg = TargetRegistry::builtin();
        assert!(reg.search("  stm32h743 ").len() > 1);
        for name in [
            "",
            "STM32H74",
            "STM32H743I",
            "STM32H743IIT",
            "STM32H743IIT!",
            "STM32H743IIT6X",
            "Corte1-M3",
        ] {
            assert!(
                matches!(
                    reg.target_for_attach(name),
                    Err(TargetError::UnknownChip(_))
                ),
                "{name}"
            );
            assert!(reg.memory_bounds_for(name, Some("stm32h74")).is_empty());
        }
        let exact = reg.search(" stm32h743ii ");
        assert!(exact
            .iter()
            .any(|entry| entry.match_kind == "exact" && entry.name == "STM32H743II"));
        let hits = reg.search("stm32h743iit6");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_kind, "package");
        assert_eq!(hits[0].matched_package.as_deref(), Some("STM32H743IITx"));
        assert_eq!(
            reg.target_for_attach(" stm32h743iit6 ").unwrap().name,
            "STM32H743II"
        );
        assert_eq!(
            reg.target_for_attach("STM32H743ZIT6").unwrap().name,
            "STM32H743ZI"
        );
        assert_eq!(
            reg.target_for_attach("STM32L476RGT6").unwrap().name,
            "STM32L476RG"
        );
    }

    #[test]
    fn catalog_presence_is_not_permission_to_attach() {
        let reg = TargetRegistry::builtin();
        assert!(matches!(
            reg.target_for_attach("riscv"),
            Err(TargetError::UnsupportedCore(_))
        ));
        assert!(matches!(
            reg.target_for_attach("Cortex-M3"),
            Err(TargetError::MissingMap(_))
        ));
        for name in ["RP2040", "STM32H745ZI", "STM32H747XI"] {
            assert!(reg.resolve(name, None).is_some());
            assert!(matches!(
                reg.target_for_attach(name),
                Err(TargetError::CoreSelection(_))
            ));
        }
    }

    #[test]
    fn an_overlay_alone_cannot_create_a_memory_map() {
        let reg = TargetRegistry::builtin();
        assert!(reg.resolve_overlay("Unknown", None).unwrap().is_none());
        assert_eq!(
            reg.resolve_overlay("Unknown", Some("stm32g4"))
                .unwrap()
                .unwrap()
                .family,
            "stm32g4"
        );
        assert!(reg.resolve("Unknown", Some("stm32g4")).is_none());
    }

    #[test]
    fn external_pack_directory_loads_targets_and_overlays_without_code_changes() {
        let dir =
            std::env::temp_dir().join(format!("haltd-target-pack-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("targets")).unwrap();
        std::fs::create_dir_all(dir.join("overlays")).unwrap();
        std::fs::write(
            dir.join("targets/gd32e23x.yaml"),
            r#"
name: GD32E23xCustom
manufacturer:
  id: 0x20
  cc: 0x00
variants:
  - name: GD32E230C8_CUSTOM
    part: 0x2300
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
        range: { start: 0x20000000, end: 0x20002000 }
        cores: [main]
      - !Nvm
        name: FLASH
        range: { start: 0x08000000, end: 0x08010000 }
        cores: [main]
    flash_algorithms: []
    rtt_scan_ranges: null
flash_algorithms: []
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("overlays/gd32e23x.yaml"),
            r#"
family: gd32e23x
arch: arm-cortex-m
matchPrefixes: [GD32E230]
postConnect:
  - { name: DBG_CTL0, addr: 0x40015804, set: 0x00000007 }
freeze:
  fwdgt: { addr: 0x40015808, bit: 12 }
"#,
        )
        .unwrap();

        let mut reg = TargetRegistry::with_builtins();
        let stats = reg.load_external_dir(&dir).unwrap();
        assert_eq!(
            stats,
            ExternalLoadStats {
                families: 1,
                overlays: 1
            }
        );
        let desc = reg.describe("GD32E230C8_CUSTOM", None).unwrap();
        assert_eq!(desc.source, "external");
        let ov = desc.overlay.expect("external overlay auto-matched");
        assert_eq!(ov.family, "gd32e23x");
        assert_eq!(ov.arch, "arm-cortex-m");
        assert_eq!(ov.freeze[0].name, "fwdgt");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
