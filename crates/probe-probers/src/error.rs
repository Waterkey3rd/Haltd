//! Classify transport failures by type, not by vendor-specific text.
use probe_api::ProbeError;
use probe_rs::{
    architecture::arm::ArmError,
    probe::{DebugProbeError, ProbeCreationError},
};
use std::{error::Error, io::ErrorKind};

fn classify(
    op: &'static str,
    error: &(dyn Error + 'static),
    fallback: impl FnOnce(String) -> ProbeError,
) -> ProbeError {
    let mut detail = format!("{op}: {error}");
    let mut source = error.source();
    while let Some(e) = source {
        detail.push_str(&format!(": {e}"));
        source = e.source();
    }
    let mut source = Some(error);
    while let Some(e) = source {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            match io.kind() {
                ErrorKind::PermissionDenied => return ProbeError::PermissionDenied { detail },
                ErrorKind::ResourceBusy | ErrorKind::WouldBlock => {
                    return ProbeError::ProbeBusy { detail }
                }
                ErrorKind::TimedOut => {
                    return ProbeError::Timeout {
                        op: op.into(),
                        detail,
                    }
                }
                ErrorKind::NotConnected | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => {
                    return ProbeError::NotConnected
                }
                _ => {}
            }
        }
        if let Some(e) = e.downcast_ref::<DebugProbeError>() {
            match e {
                DebugProbeError::Timeout => {
                    return ProbeError::Timeout {
                        op: op.into(),
                        detail,
                    }
                }
                DebugProbeError::NotAttached => return ProbeError::NotConnected,
                DebugProbeError::UnsupportedProtocol(_)
                | DebugProbeError::UnsupportedSpeed(_)
                | DebugProbeError::NotImplemented { .. }
                | DebugProbeError::InterfaceNotAvailable { .. }
                | DebugProbeError::CommandNotSupportedByProbe { .. } => {
                    return ProbeError::Unsupported(detail)
                }
                _ => {}
            }
        }
        if matches!(
            e.downcast_ref::<probe_rs::Error>(),
            Some(probe_rs::Error::Timeout)
        ) || matches!(e.downcast_ref::<ArmError>(), Some(ArmError::Timeout))
        {
            return ProbeError::Timeout {
                op: op.into(),
                detail,
            };
        }
        if matches!(
            e.downcast_ref::<ArmError>(),
            Some(ArmError::UnsupportedTransferWidth(_) | ArmError::NotImplemented(_))
        ) {
            return ProbeError::Unsupported(detail);
        }
        source = e.source();
    }
    fallback(detail)
}

pub fn open(selector: &str, e: DebugProbeError) -> ProbeError {
    classify("open", &e, |detail| match e {
        DebugProbeError::ProbeCouldNotBeCreated(ProbeCreationError::NotFound) => {
            ProbeError::ProbeNotFound {
                selector: Some(selector.into()),
                detail,
            }
        }
        _ => ProbeError::Other(format!("{selector}: {detail}")),
    })
}

pub fn connect(op: &'static str, target: &str, e: impl Error + 'static) -> ProbeError {
    classify(op, &e, |detail| ProbeError::ConnectFailed {
        target: target.into(),
        detail,
    })
}

pub fn core(op: &'static str, e: probe_rs::Error) -> ProbeError {
    classify(op, &e, ProbeError::Other)
}

pub fn memory(op: &'static str, addr: u32, len: usize, e: probe_rs::Error) -> ProbeError {
    classify(op, &e, |detail| ProbeError::Memory {
        addr,
        len,
        detail: format!(": {detail}"),
    })
}

pub fn flash(op: &'static str, e: impl Error + 'static) -> ProbeError {
    classify(op, &e, |detail| ProbeError::FlashFailed { detail })
}
