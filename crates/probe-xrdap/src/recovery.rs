//! Replace only the failed USB handle under the existing daemon reservation.
//! No cross-link discovery or slot selection. The old stream is never restarted here.
use super::{Endpoint, XrDap};
use probe_api::{AccessWidth, ConnectCfg, ProbeBackend, ProbeError, Result, TargetInfo};
use std::time::Duration;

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

    pub(super) fn restore_transport(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        let Some(Endpoint::Usb(serial)) = &self.endpoint else {
            return Err(ProbeError::Unsupported(
                "only USB recovery is enabled".into(),
            ));
        };
        if serial.is_empty() || self.info.serial.as_ref() != Some(serial) {
            return Err(ProbeError::NotConnected);
        }
        self.replace_link(cfg, |old| {
            let lease = old.lease.as_ref().ok_or(ProbeError::NotConnected)?;
            old.endpoint
                .as_ref()
                .ok_or(ProbeError::NotConnected)?
                .open_unlocked(lease)
        })
    }

    fn replace_link(
        &mut self,
        cfg: &ConnectCfg,
        mut acquire: impl FnMut(&Self) -> Result<Self>,
    ) -> Result<TargetInfo> {
        if !self.is_usb()
            || self.flash_state.ensure_ready().is_err()
            || self.identity.is_none()
            || self.info.serial.is_none()
        {
            return Err(ProbeError::Unsupported(
                "cannot verify XR-DAP identity for reconnect".into(),
            ));
        }
        self.stream = None;
        self.registers = None;
        self.flash_config = None;
        std::sync::Arc::get_mut(&mut self.probe)
            .and_then(|m| m.get_mut().ok())
            .ok_or(ProbeError::NotConnected)?
            .take();
        for ms in [100, 300, 900] {
            std::thread::sleep(Duration::from_millis(ms));
            let mut next = match acquire(self) {
                Ok(p) => p,
                Err(ProbeError::ProbeNotFound { .. }) => continue,
                Err(e) => return Err(e),
            };
            if next.info.serial != self.info.serial
                || (self.peer.is_some() && next.peer != self.peer)
                || next.info.transport != self.info.transport
            {
                return Err(ProbeError::NotConnected);
            }
            let target = next.connect(cfg)?;
            if next.peer != self.peer || self.identity != next.identity {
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
    use probe_api::TransportKind;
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
        let mut old = radio(&Sim::new(), 0);
        let sim = Sim::new();
        assert!(old
            .replace_link(&ConnectCfg::default(), |_| Ok(radio(&sim, 1)))
            .is_err());
        assert!(!sim.requests().iter().any(|r| r[0] == 2));
        let mut attempts = 0;
        let mut old = radio(&Sim::new(), 0);
        let path =
            std::env::temp_dir().join(format!("haltd-xrdap-replace-{}.lock", std::process::id()));
        old.lease = Some(crate::reserve(&path).unwrap());
        let err = old.replace_link(&ConnectCfg::default(), |previous| {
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
