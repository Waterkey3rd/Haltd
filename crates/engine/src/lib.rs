//! Debug engine (DESIGN §5.5).

use std::path::Path;

use haltd_protocol::DeviceCatalogEntry;
use probe_api::ProbeError;
use targets::{overlay_family_for_device, TargetRegistry};

pub mod breakpoints;
pub mod conditions;
pub mod coresight;
pub mod fault;
pub mod project;
pub mod rtos;
pub mod session;
pub mod step;

/// List supported target devices from the J-Link library when available, or
/// fall back to the built-in `targets` catalog when no J-Link library exists.
pub fn list_device_catalog(
    dll: Option<&Path>,
    filter: Option<&str>,
) -> probe_api::Result<Vec<DeviceCatalogEntry>> {
    let entries = match probe_jlink::list_devices(dll) {
        Ok(raw) => raw
            .into_iter()
            .map(|entry| DeviceCatalogEntry {
                family: overlay_family_for_device(&entry.name).map(str::to_owned),
                name: entry.name,
                core: entry.core,
                manufacturer: entry.manufacturer,
                flash_size: u64::from(entry.flash_size),
                ram_size: u64::from(entry.ram_size),
            })
            .collect(),
        Err(ProbeError::LibraryLoad { .. }) if dll.is_none() => catalog_from_builtin(),
        Err(error) => return Err(error),
    };
    Ok(filter_catalog(entries, filter))
}

fn catalog_from_builtin() -> Vec<DeviceCatalogEntry> {
    TargetRegistry::builtin()
        .list_catalog()
        .into_iter()
        .map(|entry| DeviceCatalogEntry {
            name: entry.name,
            core: entry.core,
            manufacturer: entry.manufacturer,
            flash_size: entry.flash_size,
            ram_size: entry.ram_size,
            family: entry.family,
        })
        .collect()
}

fn filter_catalog(
    mut entries: Vec<DeviceCatalogEntry>,
    filter: Option<&str>,
) -> Vec<DeviceCatalogEntry> {
    if let Some(needle) = filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
    {
        entries.retain(|entry| entry.name.to_ascii_uppercase().contains(&needle));
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_filters_case_insensitively() {
        let filtered = filter_catalog(catalog_from_builtin(), Some("  stm32h743  "));
        assert!(!filtered.is_empty());
        assert!(filtered
            .iter()
            .all(|entry| entry.name.to_ascii_uppercase().contains("STM32H743")));
        assert!(filtered
            .iter()
            .all(|entry| entry.family.as_deref() == Some("stm32h74")
                || entry.family.as_deref() == Some("stm32h7")));
    }
}
