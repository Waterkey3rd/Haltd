//! Reload uses one programming path. Preview pins the image and physical MCU,
//! verifies flash before applying patches, and waits for the controller rebind.
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use probe_api::{AccessWidth, ProbeError, ProbeExt};
use symbols::SymbolDb;

use crate::breakpoints::ResolvedBreakpoint;
use crate::coresight::regs::CPUID;
use crate::rtos::freertos::FreeRtos;

use super::execution::download;
use super::{load_symbols, EngineError, HaltedMemory, Result, RunState, Session};

/// A new build may replace the requested path while the sampler is draining.
/// Give the path-based driver exactly the file we used for DWARF and its hash.
struct Snapshot(PathBuf);

impl Snapshot {
    fn capture(source: &Path) -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut src = fs::File::open(source)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        loop {
            let path = std::env::temp_dir().join(format!(
                "haltd-reload-{}-{}.elf",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = match options.open(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                result => result?,
            };
            let snapshot = Self(path);
            std::io::copy(&mut src, &mut file)?;
            return Ok(snapshot);
        }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.0) {
            tracing::warn!("cannot remove reload snapshot: {e}");
        }
    }
}

impl Session {
    /// Pin once at preview attach, never learn a replacement UID during reload.
    pub fn pin_reload_target(&mut self) -> Result<()> {
        if self.reload_uid.is_none() {
            self.reload_uid = Some(self.live_uid(false)?);
        } else {
            self.verify_reload_target(false)?;
        }
        Ok(())
    }

    pub fn reload_uid(&self) -> Option<[u8; 12]> {
        self.reload_uid
    }

    fn live_uid(&self, require_halt: bool) -> Result<[u8; 12]> {
        let base = probe_api::flash::stm32_uid_base(&self.target.device).ok_or_else(|| {
            ProbeError::Unsupported("target UID not mapped for preview reload".into())
        })?;
        let bound = self.bound_probe.clone();
        let cpuid = self.target.cpuid;
        self.call(move |probe| {
            let live = probe.live_info()?;
            if live.serial.as_deref().is_none_or(|s| s.trim().is_empty()) {
                return Err(ProbeError::Unsupported(
                    "probe has no unique serial number for preview reload pinning".into(),
                ));
            }
            if live.kind != bound.kind
                || live.transport != bound.transport
                || live.serial != bound.serial
                || probe.read_u32(CPUID)? != cpuid
            {
                return Err(ProbeError::Other(
                    "reload probe or core identity changed".into(),
                ));
            }
            let mut uid = [0; 12];
            probe.read_mem(base, &mut uid, AccessWidth::U32)?;
            if uid == [0; 12] || uid == [255; 12] {
                return Err(ProbeError::Other("missing target UID".into()));
            }
            if require_halt && !probe.is_halted()? {
                return Err(ProbeError::Other("target running during reload".into()));
            }
            Ok(uid)
        })
    }

    pub(super) fn verify_reload_target(&self, halted: bool) -> Result<()> {
        if Some(self.live_uid(halted)?) != self.reload_uid {
            return Err(EngineError::Other("reload target UID changed".into()));
        }
        Ok(())
    }

    fn verify_flash(&self, db: &SymbolDb) -> Result<()> {
        for (mut addr, bytes) in db.flash_sections()? {
            for chunk in bytes.chunks(4096) {
                let len = chunk.len();
                let actual = self.call(move |probe| {
                    let mut data = vec![0; len];
                    probe.read_mem(addr, &mut data, AccessWidth::Auto)?;
                    Ok(data)
                })?;
                if actual != chunk {
                    return Err(EngineError::Other(format!(
                        "flash verify failed at {addr:#010x}"
                    )));
                }
                addr += len as u32;
            }
        }
        Ok(())
    }

    /// Never resume or issue compensating writes on an uncertain preview link.
    pub fn quarantine_reload(&mut self) {
        self.flash_blocked = true;
        self.handle.retire();
        self.invalidate();
        self.last_halted_snapshot = None;
    }

    /// Build & Reload: program the image and re-bind everything to it.
    pub fn reload(
        &mut self,
        elf: Option<PathBuf>,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
    ) -> Result<Vec<ResolvedBreakpoint>> {
        self.reload_with(elf, progress, || Ok(()))
    }

    /// Resolve symbols before stopping a healthy stream or disturbing the old
    /// image. Controllers must drain their sampler at this boundary.
    pub fn reload_with(
        &mut self,
        elf: Option<PathBuf>,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
        drain: impl FnOnce() -> probe_api::Result<()>,
    ) -> Result<Vec<ResolvedBreakpoint>> {
        self.reload_inner(
            elf,
            progress,
            || Ok(()),
            drain,
            None::<fn(&Self) -> probe_api::Result<()>>,
        )
    }

    /// `admit` fences the owner *after* file validation, before `drain`. A
    /// rejected admission is not a flash failure. After admission all errors
    /// keep the warm-session gate latched, including a failed sampler rebind.
    pub fn reload_guarded(
        &mut self,
        elf: Option<PathBuf>,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
        admit: impl FnOnce() -> probe_api::Result<()>,
        drain: impl FnOnce() -> probe_api::Result<()>,
        rebind: impl FnOnce(&Self) -> probe_api::Result<()>,
    ) -> Result<Vec<ResolvedBreakpoint>> {
        self.reload_inner(elf, progress, admit, drain, Some(rebind))
    }

    fn reload_inner(
        &mut self,
        elf: Option<PathBuf>,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
        admit: impl FnOnce() -> probe_api::Result<()>,
        drain: impl FnOnce() -> probe_api::Result<()>,
        rebind: Option<impl FnOnce(&Self) -> probe_api::Result<()>>,
    ) -> Result<Vec<ResolvedBreakpoint>> {
        let guarded = rebind.is_some();
        let path = elf.unwrap_or_else(|| self.options.elf.clone());
        self.check_flash(&path)?;
        let snapshot = guarded
            .then(|| Snapshot::capture(&path))
            .transpose()
            .map_err(|e| EngineError::Other(format!("cannot snapshot reload ELF: {e}")))?;
        let image = snapshot.as_ref().map_or(&path, |s| &s.0).clone();
        let db = load_symbols(&image)?;
        let rtos = FreeRtos::detect(&db)?;
        if guarded {
            if self.reload_uid.is_none() {
                return Err(
                    ProbeError::Unsupported("no verified MCU UID for reload".into()).into(),
                );
            }
            let bounds = self.memory_bounds();
            for (addr, data) in db.flash_sections()? {
                if !bounds.iter().any(|&(start, end, ram)| {
                    !ram && addr >= start
                        && addr
                            .checked_add(data.len() as u32)
                            .is_some_and(|n| n <= end)
                }) {
                    return Err(EngineError::Other(format!(
                        "ELF section outside verified flash at {addr:#010x}"
                    )));
                }
            }
        }
        admit()?;
        if guarded {
            self.flash_blocked = true;
        }
        drain()?;
        let suspend = guarded.then(|| self.handle.suspend_background());
        if guarded {
            self.verify_reload_target(false)?;
        }
        let resolved = self.flash_transaction(image.clone(), guarded, |session| {
            if session.state == RunState::Running {
                session.call(|probe| probe.halt())?;
                session.state = RunState::Halted;
            }
            if guarded {
                session.verify_reload_target(true)?;
            }
            session.drop_detached()?;
            // Removed first so stale BKPTs do not disturb the sector comparison.
            let handle = session.handle.clone();
            session.breakpoints.unplace_all(&handle)?;

            if guarded {
                session.verify_reload_target(true)?;
            }
            session.call(move |probe| download(probe, &image, &progress))?;
            if guarded {
                session.verify_reload_target(false)?;
                session.verify_flash(&db)?;
            }
            session.reset_halt_for(&db, guarded)?;
            if guarded {
                session.verify_reload_target(true)?;
            }
            let mut resolved = session.breakpoints.rebind(&db, &handle)?;
            let mut memory = HaltedMemory::new(handle.clone());
            resolved.extend(session.breakpoints.rebind_data(&handle, |expression| {
                let parsed = symbols::parse(expression).ok()?;
                match db.evaluate(&parsed, &mut memory).ok()? {
                    symbols::Evaluated::Place(place) if place.bits.is_none() => {
                        Some((place.addr, db.place_size(&place).ok()? as u32))
                    }
                    _ => None,
                }
            })?);
            Ok(resolved)
        })?;
        drop(suspend);
        self.options.elf = path;
        self.db = db;
        self.rtos = rtos;
        if let Some(rebind) = rebind {
            self.verify_reload_target(true)?;
            rebind(self)?;
            self.verify_reload_target(true)?;
            self.flash_blocked = false;
        }
        Ok(resolved)
    }
}
