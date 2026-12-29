//! Target chip metadata registry powered by the probe-rs Registry and optional
//! `devices/*.yaml` debug overlays.

mod describe;
mod flash_gate;
pub mod overlay;

use std::collections::BTreeSet;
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
use flash_gate::ExternalFamilyEntry;
pub use flash_gate::{
    confirm_external_flash_digest, is_external_flash_digest_confirmed, ExternalFlashAlgoInfo,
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
    #[error("external flash algorithm for {device:?} from {source_origin} (blake3: {blake3_hex}) requires explicit confirmation before flashing")]
    UnconfirmedExternalFlashAlgorithm {
        device: String,
        source_origin: String,
        blake3_hex: String,
    },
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
    pub external_flash_algorithms: Vec<ExternalFlashAlgoInfo>,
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
    external: Vec<ExternalFamilyEntry>,
    overlays: Vec<TargetOverlay>,
    confirmed_flash_digests: BTreeSet<String>,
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
            confirmed_flash_digests: BTreeSet::new(),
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
            .filter(|p| !p.is_symlink() && p.is_dir())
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
            .chain(self.external.iter().map(|e| ("external", &e.family)))
    }

    fn families_with_meta(
        &self,
    ) -> impl Iterator<Item = (&'static str, &ChipFamily, Option<&ExternalFamilyEntry>)> {
        self.builtin.iter().map(|f| ("probe-rs", f, None)).chain(
            self.external
                .iter()
                .map(|e| ("external", &e.family, Some(e))),
        )
    }

    /// Explicitly confirm an external target YAML's `blake3` digest on this registry instance.
    pub fn confirm_flash_digest(&mut self, blake3_hex: &str) {
        let norm = blake3_hex.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            self.confirmed_flash_digests.insert(norm);
        }
    }

    /// True if `blake3_hex` is confirmed either on this instance or process-wide.
    pub fn is_flash_digest_confirmed(&self, blake3_hex: &str) -> bool {
        let norm = blake3_hex.trim().to_ascii_lowercase();
        self.confirmed_flash_digests.contains(&norm) || is_external_flash_digest_confirmed(&norm)
    }

    /// External files extend this instance; never replace a whole built-in family.
    pub fn add_family_from_yaml(&mut self, yaml: &str) -> Result<()> {
        self.add_family_with_origin(yaml, "inline".to_owned())
    }

    fn add_family_with_origin(&mut self, yaml: &str, source_origin: String) -> Result<()> {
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
        self.external
            .push(ExternalFamilyEntry::new(family, source_origin, yaml));
        Ok(())
    }

    pub fn add_family_from_file(&mut self, path: &Path) -> Result<()> {
        let yaml = std::fs::read_to_string(path).map_err(|source| TargetError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        self.add_family_with_origin(&yaml, path.display().to_string())
    }

    /// Unlike Registry::get_target_by_name, never accept a partial name, even
    /// when there is currently only one completion. Count chips, not aliases.
    fn unique_chip_meta(
        &self,
        device: &str,
    ) -> Result<(
        &'static str,
        &ChipFamily,
        &Chip,
        Option<&ExternalFamilyEntry>,
    )> {
        let device = device.trim();
        let mut hits = self
            .families_with_meta()
            .flat_map(|(source, family, ext)| {
                family
                    .variants
                    .iter()
                    .map(move |chip| (source, family, chip, ext))
            })
            .filter(|(_, _, chip, _)| {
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
                .map(|(source, f, c, _)| format!("{source}:{}:{}", f.name, c.name))
                .collect();
            return Err(TargetError::Ambiguous {
                device: device.into(),
                candidates,
            });
        }
        Ok(found)
    }

    fn unique_chip(&self, device: &str) -> Result<(&'static str, &ChipFamily, &Chip)> {
        let (source, family, chip, _) = self.unique_chip_meta(device)?;
        Ok((source, family, chip))
    }

    /// Resolve a single supported core before opening a probe. Hand the returned
    /// Target to attach directly, not its name (which would trigger another lookup).
    ///
    /// External targets with unconfirmed Flash algorithms remain attachable for
    /// read-only debugging/HSS/RTT, with their Flash algorithms stripped until
    /// explicitly confirmed by digest.
    pub fn target_for_attach(&self, device: &str) -> Result<Target> {
        self.build_probe_rs_target(device, false)
    }

    /// Resolve a target for Flash programming, enforcing explicit digest
    /// confirmation for any external target carrying Flash algorithms.
    pub fn target_for_flash(&self, device: &str) -> Result<Target> {
        self.build_probe_rs_target(device, true)
    }

    fn build_probe_rs_target(&self, device: &str, for_flash: bool) -> Result<Target> {
        let (_, family, chip, ext) = self.unique_chip_meta(device)?;
        let [core] = chip.cores.as_slice() else {
            return Err(TargetError::CoreSelection(chip.name.clone()));
        };
        if !core.core_type.is_cortex_m() {
            return Err(TargetError::UnsupportedCore(chip.name.clone()));
        }
        if chip.memory_map.is_empty() {
            return Err(TargetError::MissingMap(chip.name.clone()));
        }
        let has_flash_algos = !chip.flash_algorithms.is_empty()
            && chip
                .flash_algorithms
                .iter()
                .any(|name| family.get_algorithm_for_chip(name, chip).is_some());
        let unconfirmed_ext =
            ext.filter(|e| has_flash_algos && !self.is_flash_digest_confirmed(&e.blake3_hex));
        if for_flash {
            if let Some(entry) = unconfirmed_ext {
                return Err(TargetError::UnconfirmedExternalFlashAlgorithm {
                    device: chip.name.clone(),
                    source_origin: entry.source_origin.clone(),
                    blake3_hex: entry.blake3_hex.clone(),
                });
            }
        }
        // Target::new is private. Restrict the builder to exactly the verified
        // definition so even a wildcard from another family cannot capture it.
        let mut selected = family.clone();
        selected
            .variants
            .retain(|candidate| candidate.name == chip.name);
        if unconfirmed_ext.is_some() {
            // Strip unconfirmed external Flash algorithms so attach/debug stays zero-code.
            for v in &mut selected.variants {
                v.flash_algorithms.clear();
            }
            selected.flash_algorithms.clear();
        }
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
        let (source, family, chip, ext) = self.unique_chip_meta(device)?;
        let overlay = self.resolve_overlay(device, overlay_family)?;
        let flash_algorithms: Vec<RawFlashAlgorithm> = chip
            .flash_algorithms
            .iter()
            .filter_map(|name| family.get_algorithm_for_chip(name, chip))
            .collect();
        let external_flash_algorithms = match ext {
            Some(entry) => {
                let confirmed = self.is_flash_digest_confirmed(&entry.blake3_hex);
                flash_algorithms
                    .iter()
                    .map(|algo| ExternalFlashAlgoInfo {
                        name: algo.name.clone(),
                        source_origin: entry.source_origin.clone(),
                        blake3_hex: entry.blake3_hex.clone(),
                        confirmed,
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let memory_regions = chip.memory_map.iter().filter_map(convert_region).collect();
        Ok(ResolvedTarget {
            source,
            chip: chip.clone(),
            family_name: family.name.clone(),
            memory_regions,
            flash_algorithms,
            external_flash_algorithms,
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
mod tests;
