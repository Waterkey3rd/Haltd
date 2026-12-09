//! Optional flash programming and native breakpoint hooks.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{BpHandle, BpKind, Result};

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
