//! Optional flash programming and native breakpoint hooks.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{BpHandle, BpKind, Probe, ProbeError, ResetKind, Result};

/// Reject a missing/empty file before disturbing a running target. Loaders
/// that understand the image format must also check its load addresses.
pub fn validate_file(path: &Path) -> Result<()> {
    let meta = path.metadata().map_err(|e| ProbeError::FlashFailed {
        detail: format!("inspect {}: {e}", path.display()),
    })?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(ProbeError::FlashFailed {
            detail: format!("not a non-empty firmware file: {}", path.display()),
        });
    }
    Ok(())
}

/// A halt alone does not reset DMA, watchdogs or MPU state. Never substitute
/// one for a failed reset, even when the core was already halted.
pub fn reset_and_halt(probe: &mut dyn Probe) -> Result<()> {
    probe.reset(ResetKind::Normal, true)?;
    if !probe.is_halted()? {
        return Err(ProbeError::FlashFailed {
            detail: "core still running after reset".into(),
        });
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub action: String,
    pub item: String,
    pub percent: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadStats {
    pub elapsed: Duration,
}

/// Optional target flash programming capability implemented by probes with a
/// native loader (`J-Link`, `probe-rs`) or external flasher.
pub trait FlashBackend {
    /// Called after sampling drains, before the engine changes the target.
    /// A failed preflight must not start a programming transaction.
    fn begin_transaction(&mut self, _path: &Path) -> Result<()> {
        Ok(())
    }

    /// Only a successful program, post-reset and rebind may lift a backend gate.
    fn finish_transaction(&mut self, _success: bool) -> Result<()> {
        Ok(())
    }

    fn download(&mut self, elf_or_bin: &Path, progress: &dyn Fn(Progress))
        -> Result<DownloadStats>;
}

/// Optional native breakpoint override hook.
///
/// Backends such as J-Link implement this hook to retain vendor HW/Flash
/// breakpoints and native step-past-breakpoint coordination; backends that
/// return `None` are served uniformly via `engine::coresight::fpb`.
pub trait BreakpointHook {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> Result<BpHandle>;
    fn clear_bp(&mut self, handle: BpHandle) -> Result<()>;
}
