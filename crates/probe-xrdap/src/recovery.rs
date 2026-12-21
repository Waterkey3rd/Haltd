//! Replace only the failed transport under the existing daemon reservation.
//! No cross-link discovery or slot selection. The old stream is never restarted here.
mod network;
use super::{Endpoint, XrDap};
use probe_api::{AccessWidth, ConnectCfg, ProbeBackend, ProbeError, Result, TargetInfo};
use probe_api::{Recovery, TransportKind};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const USB_BACKOFF: [u64; 3] = [100, 300, 900];
const TCP_BACKOFF: [u64; 3] = [200, 500, 1500];

fn backoff(budget: &Recovery, ms: u64) -> Result<()> {
    let until = Instant::now() + Duration::from_millis(ms);
    loop {
        let left = budget.remaining()?;
        let delay = until.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            return Ok(());
        }
        std::thread::sleep(delay.min(left).min(Duration::from_millis(20)));
    }
}

pub(super) fn stm32_uid_base(device: &str) -> Option<u32> {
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

impl XrDap {
    pub(super) fn read_uid(&mut self, device: &str) -> Result<[u8; 12]> {
        let base = stm32_uid_base(device)
            .ok_or_else(|| ProbeError::Unsupported("target UID address not mapped".into()))?;
        let mut uid = [0; 12];
        self.read_mem(base, &mut uid, AccessWidth::U32)?;
        if uid == [0; 12] || uid == [255; 12] {
            return Err(ProbeError::Unsupported("missing target UID".into()));
        }
        Ok(uid)
    }

    pub(super) fn restore_transport(
        &mut self,
        cfg: &ConnectCfg,
        budget: &Arc<Recovery>,
    ) -> Result<TargetInfo> {
        let endpoint = self.endpoint.as_ref().ok_or(ProbeError::NotConnected)?;
        let serial = self
            .info
            .serial
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or(ProbeError::NotConnected)?;
        if endpoint.expected_serial().is_some_and(|s| s != serial) {
            return Err(ProbeError::NotConnected);
        }
        self.replace_link(cfg, budget, |old| {
            let lease = old.lease.as_ref().ok_or(ProbeError::NotConnected)?;
            let endpoint = old.endpoint.as_ref().ok_or(ProbeError::NotConnected)?;
            match (endpoint, old.info.transport) {
                (Endpoint::Usb(_), TransportKind::Usb) => endpoint.open_unlocked(lease),
                (Endpoint::Tcp { .. } | Endpoint::Mdns { .. }, TransportKind::Tcp) => {
                    network::reopen(endpoint, budget, lease)
                }
                _ => Err(ProbeError::NotConnected),
            }
        })
    }

    fn replace_link(
        &mut self,
        cfg: &ConnectCfg,
        budget: &Recovery,
        mut acquire: impl FnMut(&Self) -> Result<Self>,
    ) -> Result<TargetInfo> {
        let delays = match self.info.transport {
            TransportKind::Usb => USB_BACKOFF,
            TransportKind::Tcp => TCP_BACKOFF,
            _ => return Err(ProbeError::Unsupported("XR-DAP reconnect transport".into())),
        };
        self.flash_state.ensure_ready()?;
        let identity = self.identity.as_ref().ok_or_else(|| {
            ProbeError::Unsupported("cannot verify XR-DAP identity for reconnect".into())
        })?;
        if identity.serial.trim().is_empty() || self.info.serial.as_ref() != Some(&identity.serial)
        {
            return Err(ProbeError::NotConnected);
        }
        budget.remaining()?;
        self.stream = None;
        self.registers = None;
        self.flash_config = None;
        std::sync::Arc::get_mut(&mut self.probe)
            .and_then(|m| m.get_mut().ok())
            .ok_or(ProbeError::NotConnected)?
            .take();
        for ms in delays {
            backoff(budget, ms)?;
            let mut next = match acquire(self) {
                Ok(p) => p,
                Err(ProbeError::ProbeNotFound { .. }) => continue,
                Err(ProbeError::Timeout { .. }) if !self.is_usb() => continue,
                Err(e) => return Err(e),
            };
            budget.remaining()?;
            if next.info.serial != self.info.serial
                || (self.peer.is_some() && next.peer != self.peer)
                || next.info.transport != self.info.transport
            {
                return Err(ProbeError::NotConnected);
            }
            let target = match next.connect(cfg) {
                Err(ProbeError::ProbeNotFound { .. } | ProbeError::Timeout { .. })
                    if !self.is_usb() =>
                {
                    continue
                }
                result => result?,
            };
            budget.remaining()?;
            if next.peer != self.peer
                || self.identity != next.identity
                || target.cpuid != identity.cpuid
            {
                return Err(ProbeError::NotConnected);
            }
            next.info.selector.clone_from(&self.info.selector);
            next.lease = self.lease.take();
            *self = next;
            return Ok(target);
        }
        Err(ProbeError::NotConnected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use xrdap_sim::Sim;
    fn radio(sim: &Sim, slot: u8) -> XrDap {
        sim.enable_radio_slots(slot, 255, [true; 8]);
        let mut d = XrDap::identify(
            xrdap::dap::Probe::new(Box::new(sim.link()), Duration::from_millis(25)),
            TransportKind::Usb,
        )
        .unwrap();
        d.identity = Some(crate::flash::Identity {
            serial: xrdap_sim::SERIAL.into(),
            cpuid: xrdap_sim::CPUID,
            uid: [9; 12],
        });
        d
    }
    #[test]
    fn recovery_rejects_changed_peers_before_swd_and_never_retries_busy() {
        let budget = Recovery::for_transport(TransportKind::Usb);
        let mut old = radio(&Sim::new(), 0);
        let sim = Sim::new();
        assert!(old
            .replace_link(&ConnectCfg::default(), &budget, |_| Ok(radio(&sim, 1)))
            .is_err());
        assert!(!sim.requests().iter().any(|r| r[0] == 2));
        let mut attempts = 0;
        let mut old = radio(&Sim::new(), 0);
        let path =
            std::env::temp_dir().join(format!("haltd-xrdap-replace-{}.lock", std::process::id()));
        old.lease = Some(crate::reserve(&path).unwrap());
        let err = old.replace_link(&ConnectCfg::default(), &budget, |previous| {
            assert!(previous.probe.lock().unwrap().is_none());
            assert!(matches!(
                crate::reserve(&path),
                Err(ProbeError::ProbeBusy { .. })
            ));
            attempts += 1;
            Err(ProbeError::ProbeBusy {
                detail: "busy".into(),
            })
        });
        assert!(matches!(err, Err(ProbeError::ProbeBusy { .. })));
        assert_eq!(attempts, 1);
        assert!(matches!(
            crate::reserve(&path),
            Err(ProbeError::ProbeBusy { .. })
        ));
        drop(old);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod tcp_tests;
