//! Replace only the failed USB handle under the existing daemon reservation.
//! No cross-link discovery or slot selection. The old stream is never restarted here.
use super::{driver, XrDap};
use probe_api::{
    AccessWidth, ConnectCfg, ProbeBackend, ProbeError, Result, TargetInfo, TransportKind,
};
use std::time::Duration;
use xrdap::{
    addr::{Addr, Spec},
    open::{open, OpenOptions},
};

impl XrDap {
    // STM32F103 medium density: UID_BASE from the STM32F1 device header.
    pub(super) fn read_uid(&mut self) -> Result<[u8; 12]> {
        let mut uid = [0; 12];
        self.read_mem(0x1fff_f7e8, &mut uid, AccessWidth::U32)?;
        if uid == [0; 12] || uid == [255; 12] {
            return Err(ProbeError::Unsupported("missing STM32F103 UID".into()));
        }
        Ok(uid)
    }

    pub(super) fn restore_transport(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        let serial = self
            .info
            .serial
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or(ProbeError::NotConnected)?;
        let spec = Spec::Addr(Addr::Usb {
            serial: Some(serial),
        });
        self.replace_link(cfg, || {
            let probe = open(&spec, &OpenOptions::default()).map_err(driver)?;
            Self::identify(probe, TransportKind::Usb)
        })
    }

    fn replace_link(
        &mut self,
        cfg: &ConnectCfg,
        mut acquire: impl FnMut() -> Result<Self>,
    ) -> Result<TargetInfo> {
        if !self.paired_usb()
            || self.flash_failed
            || self.target_uid.is_none()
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
            let mut next = match acquire() {
                Ok(p) => p,
                Err(ProbeError::ProbeNotFound { .. }) => continue,
                Err(e) => return Err(e),
            };
            if next.info.serial != self.info.serial
                || next.peer != self.peer
                || next.info.transport != self.info.transport
            {
                return Err(ProbeError::NotConnected);
            }
            let target = next.connect(cfg)?;
            if self.target_uid != next.target_uid {
                return Err(ProbeError::NotConnected);
            }
            next.info.selector.clone_from(&self.info.selector);
            next._lease = self._lease.take();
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
        d.target_uid = Some([9; 12]);
        d
    }
    #[test]
    fn recovery_rejects_changed_peers_before_swd_and_never_retries_busy() {
        let mut old = radio(&Sim::new(), 0);
        let sim = Sim::new();
        assert!(old
            .replace_link(&ConnectCfg::default(), || Ok(radio(&sim, 1)))
            .is_err());
        assert!(!sim.requests().iter().any(|r| r[0] == 2));
        let mut attempts = 0;
        let mut old = radio(&Sim::new(), 0);
        let err = old.replace_link(&ConnectCfg::default(), || {
            attempts += 1;
            Err(ProbeError::ProbeBusy {
                detail: "busy".into(),
            })
        });
        assert!(matches!(err, Err(ProbeError::ProbeBusy { .. })));
        assert_eq!(attempts, 1);
    }
}
