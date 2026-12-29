//! Unified probe instantiation and enumeration facade across probe backends.

use std::path::Path;

use haltd_protocol::DeviceCatalogEntry;
use probe_api::{Probe, ProbeConfig, ProbeDescriptor, ProbeError, ProbeInfo, ProbeKind, Result};
use probe_jlink::{JLink, JLinkOptions};
use targets::{overlay_family_for_device, TargetRegistry};

mod discovery;
mod listing;
mod xr;

pub(crate) const NO_XR_FLASH: &str =
    "XR-DAP download requires a supported flash target and USB, mdns:<serial> or tcp: with probe.expectedSerial; use attach or flash=never";
pub(crate) struct DaemonRequest<'a> {
    pub connect: &'a probe_api::ConnectCfg,
    pub switching: bool,
    pub download: bool,
}

type Opener = Box<dyn FnOnce() -> Result<Box<dyn Probe>>>;
pub use discovery::enumerate_probes;
pub use listing::{list_probes, ListedProbe, ProbeList};
pub use probe_probers::matches_selector;
#[cfg(feature = "xrdap")]
pub use probe_xrdap::{WifiLink, WifiReport, WifiSelector};

fn parse_jlink_serial(selector: Option<&str>) -> Result<Option<u32>> {
    let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u32>()
        .map(Some)
        .map_err(|_| ProbeError::ProbeNotFound {
            selector: Some(raw.to_owned()),
            detail: format!("J-Link selector must be a numeric USB serial number, got {raw:?}"),
        })
}

/// Open a debug probe matching [`ProbeConfig`].
pub fn open_probe(cfg: &ProbeConfig) -> Result<Box<dyn Probe>> {
    prepare_probe(cfg, None)?()
}

/// Validate candidates and load the driver without taking ownership of a probe.
pub(crate) fn prepare_probe(
    cfg: &ProbeConfig,
    daemon: Option<DaemonRequest<'_>>,
) -> Result<Opener> {
    if cfg.dll.is_some() && !matches!(cfg.kind, ProbeKind::Auto | ProbeKind::JLink) {
        return Err(ProbeError::Unsupported("a DLL requires J-Link".into()));
    }
    if cfg.kind == ProbeKind::Mock {
        return Err(unavailable(cfg.kind));
    }
    if cfg.kind == ProbeKind::JLink || cfg.dll.is_some() {
        parse_jlink_serial(cfg.selector.as_deref())?;
    }
    if let Some(open) = xr::explicit(cfg, daemon.as_ref())? {
        return Ok(open);
    }
    let candidate = discovery::choose(cfg)?;
    let selected = candidate.descriptor().clone();
    let open: Opener = match selected.kind {
        ProbeKind::XrDap => return xr::usb(selected, daemon.as_ref()),
        ProbeKind::JLink => {
            let open = JLink::prepare(JLinkOptions {
                dll: cfg.dll.clone(),
                serial: parse_jlink_serial(selected.serial.as_deref())?,
                log_file: cfg.log_file.clone(),
            })?;
            Box::new(move || Ok(Box::new(open()?)))
        }
        ProbeKind::ProbeRs => {
            let open = candidate.prepare(daemon.filter(|d| d.switching).map(|d| d.connect))?;
            Box::new(move || Ok(Box::new(open()?)))
        }
        other => return Err(unavailable(other)),
    };
    Ok(Box::new(move || {
        let probe = open()?;
        discovery::verify(&selected, &probe.info())?;
        Ok(probe)
    }))
}

fn unavailable(kind: ProbeKind) -> ProbeError {
    ProbeError::Unsupported(format!("{kind} backend is not enabled in this build"))
}

/// Convert connected [`ProbeInfo`] into a [`ProbeDescriptor`].
pub fn descriptor_from_info(info: &ProbeInfo) -> ProbeDescriptor {
    ProbeDescriptor {
        kind: info.kind,
        transport: info.transport,
        product: info.product.clone(),
        selector: info
            .selector
            .clone()
            .or_else(|| info.serial.clone())
            .unwrap_or_default(),
        serial: info.serial.clone(),
        vid: info.vid,
        pid: info.pid,
        busy: None,
        permission_denied: false,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogSource {
    #[default]
    All,
    Jlink,
    ProbeRs,
}

impl std::str::FromStr for CatalogSource {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "all" => Ok(Self::All),
            "jlink" => Ok(Self::Jlink),
            "probe-rs" => Ok(Self::ProbeRs),
            _ => Err("source must be all, jlink or probe-rs"),
        }
    }
}

/// Neither source needs an open probe. Only the combined view tolerates a missing default DLL.
pub fn list_device_catalog(
    dll: Option<&Path>,
    filter: Option<&str>,
    source: CatalogSource,
) -> Result<Vec<DeviceCatalogEntry>> {
    list_workspace_devices(dll, filter, source, None)
}

/// Read-only device discovery uses the same pack roots as target.describe.
pub fn list_workspace_devices(
    dll: Option<&Path>,
    filter: Option<&str>,
    source: CatalogSource,
    workspace: Option<&Path>,
) -> Result<Vec<DeviceCatalogEntry>> {
    let native = if source == CatalogSource::ProbeRs {
        vec![]
    } else {
        match probe_jlink::list_devices(dll) {
            Ok(raw) => raw,
            Err(ProbeError::LibraryLoad { .. })
                if dll.is_none() && source == CatalogSource::All =>
            {
                vec![]
            }
            Err(error) => return Err(error),
        }
    };
    let registry = if source == CatalogSource::Jlink {
        TargetRegistry::with_builtins()
    } else {
        TargetRegistry::for_workspace(workspace)
            .map_err(|e| ProbeError::Unsupported(e.to_string()))?
    };
    Ok(merge_catalog(
        &registry,
        native,
        filter.unwrap_or_default(),
        source,
    ))
}

fn merge_catalog(
    registry: &TargetRegistry,
    native: Vec<probe_jlink::DeviceEntry>,
    filter: &str,
    source: CatalogSource,
) -> Vec<DeviceCatalogEntry> {
    use std::collections::BTreeMap;

    let mut entries = BTreeMap::new();
    let chips = if source == CatalogSource::Jlink {
        vec![]
    } else {
        registry.search(filter)
    };
    for chip in chips {
        entries.insert(
            chip.name.to_ascii_uppercase(),
            DeviceCatalogEntry {
                match_kind: chip.match_kind.into(),
                family_name: Some(chip.family_name),
                name: chip.name,
                core: chip.core,
                manufacturer: chip.manufacturer,
                flash_size: chip.flash_size,
                ram_size: chip.ram_size,
                family: chip.family,
                sources: vec![chip.source.to_owned()],
                matched_package: chip.matched_package,
            },
        );
    }
    let needle = filter.trim().to_ascii_uppercase();
    for entry in native {
        let key = entry.name.to_ascii_uppercase();
        if let Some(shared) = entries.get_mut(&key) {
            // Registry supplies the memory map; preserve native device spelling.
            if !shared.sources.iter().any(|s| s == "jlink") {
                shared.sources.push("jlink".into());
                shared.name = entry.name;
                // J-Link may know the concrete core where the architecture
                // only gives us a family (e.g. Cortex-M4/M7).
                if shared.core.contains('/')
                    && !shared.core.contains(" + ")
                    && !entry.core.is_empty()
                    && !entry.core.starts_with("0x")
                {
                    shared.core = entry.core;
                }
            }
        } else if let Some(kind) = targets::catalog_name_match(&key, &needle) {
            entries.insert(
                key,
                DeviceCatalogEntry {
                    match_kind: kind.into(),
                    family_name: None,
                    family: overlay_family_for_device(&entry.name).map(str::to_owned),
                    name: entry.name,
                    core: entry.core,
                    manufacturer: entry.manufacturer,
                    flash_size: u64::from(entry.flash_size),
                    ram_size: u64::from(entry.ram_size),
                    sources: vec!["jlink".into()],
                    matched_package: None,
                },
            );
        }
    }
    entries.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::TransportKind;

    #[test]
    fn standalone_cannot_open_daemon_only_or_unimplemented_backends() {
        for kind in [ProbeKind::XrDap, ProbeKind::Mock] {
            let err = match open_probe(&ProbeConfig {
                kind,
                ..ProbeConfig::default()
            }) {
                Ok(_) => panic!("expected error for {kind}"),
                Err(err) => err,
            };
            assert!(
                matches!(err, ProbeError::Unsupported(_)),
                "unexpected error for {kind}: {err}"
            );
        }
    }

    #[test]
    fn parse_jlink_serial_accepts_numeric_and_rejects_non_numeric_selectors() {
        assert_eq!(parse_jlink_serial(None).unwrap(), None);
        assert_eq!(parse_jlink_serial(Some("   ")).unwrap(), None);
        assert_eq!(
            parse_jlink_serial(Some(" 69402581 ")).unwrap(),
            Some(69402581)
        );

        let err = match open_probe(&ProbeConfig {
            kind: ProbeKind::JLink,
            selector: Some("xrdap-1a2b.local".to_owned()),
            ..ProbeConfig::default()
        }) {
            Ok(_) => panic!("expected invalid selector error"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ProbeError::ProbeNotFound {
                selector: Some(ref s),
                ..
            } if s == "xrdap-1a2b.local"
        ));
    }

    #[test]
    fn descriptor_from_info_preserves_kind_transport_and_serial() {
        let info = ProbeInfo {
            kind: ProbeKind::JLink,
            transport: TransportKind::Usb,
            product: "J-Link V9".to_owned(),
            serial: Some("69402581".to_owned()),
            ..ProbeInfo::default()
        };
        assert_eq!(
            descriptor_from_info(&info),
            ProbeDescriptor {
                kind: ProbeKind::JLink,
                transport: TransportKind::Usb,
                product: "J-Link V9".to_owned(),
                selector: "69402581".to_owned(),
                serial: Some("69402581".to_owned()),
                vid: None,
                pid: None,
                busy: None,
                permission_denied: false,
            }
        );
    }

    #[test]
    fn builtin_catalog_filters_case_insensitively() {
        let filtered = merge_catalog(
            TargetRegistry::builtin(),
            vec![],
            "  stm32h743  ",
            CatalogSource::All,
        );
        assert!(!filtered.is_empty());
        assert!(filtered
            .iter()
            .all(|entry| entry.name.to_ascii_uppercase().contains("STM32H743")));
        assert!(filtered
            .iter()
            .all(|entry| entry.family.as_deref() == Some("stm32h74")
                || entry.family.as_deref() == Some("stm32h7")));
    }

    #[test]
    fn catalog_unions_sources_without_treating_aliases_as_additional_devices() {
        let native = |name: &str| probe_jlink::DeviceEntry {
            name: name.into(),
            manufacturer: "ST".into(),
            core: "Cortex-M7".into(),
            ram_size: 1,
            flash_size: 1,
        };
        let merged = merge_catalog(
            TargetRegistry::builtin(),
            vec![native("stm32h743ii"), native("STM32H743_native")],
            "STM32H743",
            CatalogSource::All,
        );
        let shared = merged.iter().find(|e| e.name == "stm32h743ii").unwrap();
        assert_eq!(shared.sources, ["probe-rs", "jlink"]);
        assert_eq!(shared.core, "Cortex-M7");
        assert_eq!(shared.flash_size, 2 * 1024 * 1024);
        assert!(merged
            .iter()
            .any(|e| e.name == "STM32H743_native" && e.sources == ["jlink"]));
        assert!(merged
            .iter()
            .any(|e| e.name == "STM32H743ZI" && e.sources == ["probe-rs"]));
        let alias = merge_catalog(
            TargetRegistry::builtin(),
            vec![native("STM32H743II")],
            "STM32H743IIT6",
            CatalogSource::All,
        );
        let single = merge_catalog(
            TargetRegistry::builtin(),
            vec![native("STM32H743II")],
            "stm32h743ii",
            CatalogSource::Jlink,
        );
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].sources, ["jlink"]);
        assert_eq!(single[0].match_kind, "exact");
        assert_eq!(alias[0].match_kind, "package");
        assert_eq!(alias.len(), 1);
        assert_eq!(alias[0].matched_package.as_deref(), Some("STM32H743IITx"));
        assert_eq!(alias[0].sources, ["probe-rs", "jlink"]);
    }
}
