//! Optional flash programming and native breakpoint hooks.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{BpHandle, BpKind, Probe, ProbeError, ResetKind, Result};

/// Known STM32 UID register locations shared by reconnect and preview Reload.
pub fn stm32_uid_base(device: &str) -> Option<u32> {
    let upper = device.trim().to_ascii_uppercase();
    if upper.starts_with("STM32F1") {
        Some(0x1fff_f7e8)
    } else if upper.starts_with("STM32F4") || upper.starts_with("STM32F2") {
        Some(0x1fff_7a10)
    } else if upper.starts_with("STM32F7") {
        Some(0x1ff0_f420)
    } else if upper.starts_with("STM32G4") || upper.starts_with("STM32L4") {
        Some(0x1fff_7590)
    } else if upper.starts_with("STM32H7") {
        Some(0x1ff1_e800)
    } else {
        None
    }
}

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
