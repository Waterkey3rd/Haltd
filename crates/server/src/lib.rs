//! Long-running backend and its Debug Adapter Protocol front end (DESIGN §4.2).

pub mod bridge;
pub mod control;
pub mod daemon;
pub mod dap;
pub mod diagnose;
mod http;
pub mod launch;
pub mod plugins;
mod presets;
pub mod probe_factory;
pub mod protocol;
mod rpc;
pub mod runtime;
mod ws;

/// DAP listens one port above the HTTP/WebSocket port.
pub const DAP_PORT_OFFSET: u16 = 1;
pub const DEFAULT_PORT: u16 = 47210;
/// Compile-time build identifier reported on `/api/identity` so VSIX upgrades
/// never silently connect to an older daemon running the same semver version.
pub const BUILD_ID: &str = env!("HALTD_BUILD_ID");

/// Resolve hardware memory regions for `device` in the shape consumed by `symbols::SymbolDb::memory_map`.
pub fn memory_region_specs(device: &str) -> Vec<symbols::MemoryRegionSpec> {
    let Some(resolved) = targets::TargetRegistry::builtin().resolve(device, None) else {
        return Vec::new();
    };
    resolved
        .memory_regions
        .into_iter()
        .filter_map(|r| {
            let kind = match r.kind {
                targets::MemoryKind::Flash => "flash",
                targets::MemoryKind::Ram => "ram",
                targets::MemoryKind::Generic => return None,
            };
            Some(symbols::MemoryRegionSpec {
                name: r.name,
                kind: kind.to_owned(),
                start: r.start,
                size: r.size,
            })
        })
        .collect()
}
