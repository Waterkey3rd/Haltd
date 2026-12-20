//! A short-lived probe-rs session drives its own ARM sequences and FlashLoader.
//! This adapter only frames CMSIS-DAP transactions over the actor's open link.
use super::{Probe, XrDap};
use probe_api::{
    ConnectCfg, DownloadStats, FlashBackend, ProbeBackend, ProbeError, ProbeExt, Progress, Result,
};
use probe_rs::{
    architecture::arm::{
        sequences::ArmDebugSequence, ArmCommunicationInterface, ArmDebugInterface, ArmError,
        DapProbe, RawDapAccess, RegisterAddress,
    },
    probe::{DebugProbe, DebugProbeError as Error, WireProtocol},
    CoreStatus, Permissions,
};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use targets::TargetRegistry;

pub fn supported(cfg: &ConnectCfg) -> bool {
    TargetRegistry::builtin()
        .target_for_attach(&cfg.device)
        .is_ok_and(|t| t.name.eq_ignore_ascii_case("STM32F103C8"))
}

struct Link {
    handle: Arc<Mutex<Option<Probe>>>,
    speed: u32,
    words: usize,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("XR-DAP flash session")
    }
}

fn unsupported() -> Error {
    Error::Other("XR-DAP flash bridge: SWD only, no reset pin".into())
}

impl DebugProbe for Link {
    fn get_name(&self) -> &str {
        "XR-DAP"
    }
    fn speed_khz(&self) -> u32 {
        self.speed
    }
    fn set_speed(&mut self, speed: u32) -> Result<u32, Error> {
        if speed == self.speed {
            Ok(speed)
        } else {
            Err(Error::UnsupportedSpeed(speed))
        }
    }
    fn attach(&mut self) -> Result<(), Error> {
        Ok(())
    }
    fn detach(&mut self) -> Result<(), probe_rs::Error> {
        Ok(())
    }
    fn target_reset(&mut self) -> Result<(), Error> {
        Err(unsupported())
    }
    fn target_reset_assert(&mut self) -> Result<(), Error> {
        Err(unsupported())
    }
    fn target_reset_deassert(&mut self) -> Result<(), Error> {
        Err(unsupported())
    }
    fn select_protocol(&mut self, p: WireProtocol) -> Result<(), Error> {
        if p == WireProtocol::Swd {
            Ok(())
        } else {
            Err(Error::UnsupportedProtocol(p))
        }
    }
    fn active_protocol(&self) -> Option<WireProtocol> {
        Some(WireProtocol::Swd)
    }
    fn has_arm_interface(&self) -> bool {
        true
    }
    fn try_as_dap_probe(&mut self) -> Option<&mut dyn DapProbe> {
        Some(self)
    }
    fn try_get_arm_debug_interface<'p>(
        self: Box<Self>,
        sequence: Arc<dyn ArmDebugSequence>,
    ) -> Result<Box<dyn ArmDebugInterface + 'p>, (Box<dyn DebugProbe>, ArmError)> {
        Ok(ArmCommunicationInterface::create(self, sequence, false))
    }
    fn into_probe(self: Box<Self>) -> Box<dyn DebugProbe> {
        self
    }
}
impl DapProbe for Link {}

impl Link {
    fn send(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.handle
            .lock()
            .map_err(|_| Error::Other("XR-DAP session poisoned".into()))?
            .as_mut()
            .ok_or_else(|| Error::Other("lost XR-DAP".into()))?
            .xfer(data)
            .map_err(|e| Error::Other(e.to_string()))
    }
    fn transfer(
        &mut self,
        addr: RegisterAddress,
        count: usize,
        write: Option<&[u32]>,
    ) -> Result<Vec<u8>, Error> {
        let op = addr.a2_and_3() | u8::from(addr.is_ap()) | (u8::from(write.is_none()) << 1);
        let mut req = if count == 1 {
            vec![5, 0, 1, op]
        } else {
            vec![6, 0, count as u8, (count >> 8) as u8, op]
        };
        if let Some(values) = write {
            req.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        }
        let answer = self.send(&req)?;
        let header = if count == 1 { 3 } else { 4 };
        let required = header + if write.is_none() { count * 4 } else { 0 };
        if answer.len() < required
            || answer[0] != req[0]
            || answer[1] != count as u8
            || (header == 4 && answer[2] != (count >> 8) as u8)
            || answer[header - 1] != 1
        {
            return Err(Error::Other(format!(
                "XR-DAP incomplete transfer {op:#x}, expected {count} words, reply {:02x?}",
                &answer[..answer.len().min(header)]
            )));
        }
        Ok(answer[header..required].to_vec())
    }
}

impl RawDapAccess for Link {
    fn into_probe(self: Box<Self>) -> Box<dyn DebugProbe> {
        self
    }
    fn core_status_notification(&mut self, _: CoreStatus) -> Result<(), Error> {
        Ok(())
    }
    fn raw_read_register(&mut self, addr: RegisterAddress) -> Result<u32, ArmError> {
        let data = self.transfer(addr, 1, None)?;
        Ok(u32::from_le_bytes(data[..4].try_into().unwrap()))
    }
    fn raw_write_register(&mut self, addr: RegisterAddress, value: u32) -> Result<(), ArmError> {
        self.transfer(addr, 1, Some(&[value]))?;
        Ok(())
    }
    fn raw_write_block(&mut self, addr: RegisterAddress, words: &[u32]) -> Result<(), ArmError> {
        for chunk in words.chunks(self.words) {
            self.transfer(addr, chunk.len(), Some(chunk))?;
        }
        Ok(())
    }
    fn raw_read_block(&mut self, addr: RegisterAddress, words: &mut [u32]) -> Result<(), ArmError> {
        for chunk in words.chunks_mut(self.words) {
            let data = self.transfer(addr, chunk.len(), None)?;
            for (dst, src) in chunk.iter_mut().zip(data.as_chunks::<4>().0) {
                *dst = u32::from_le_bytes(*src);
            }
        }
        Ok(())
    }
    fn jtag_sequence(&mut self, _: u8, _: bool, _: u64) -> Result<(), Error> {
        Err(unsupported())
    }
    fn swj_sequence(&mut self, n: u8, bits: u64) -> Result<(), Error> {
        if !(1..=64).contains(&n) {
            return Err(unsupported());
        }
        let mut req = vec![0x12, n];
        req.extend_from_slice(&bits.to_le_bytes()[..(n as usize).div_ceil(8)]);
        if !self.send(&req)?.starts_with(&[0x12, 0]) {
            return Err(Error::Other("SWJ sequence failed".into()));
        }
        Ok(())
    }
    fn swj_pins(&mut self, _: u32, _: u32, _: u32) -> Result<u32, Error> {
        Err(unsupported())
    }
}

fn failed(e: impl std::fmt::Display) -> ProbeError {
    ProbeError::FlashFailed {
        detail: e.to_string(),
    }
}

impl FlashBackend for XrDap {
    fn download(&mut self, path: &Path, progress: &dyn Fn(Progress)) -> Result<DownloadStats> {
        let cfg = self.flash_config.clone().ok_or(ProbeError::NotConnected)?;
        if self.stream.is_some() {
            return Err(ProbeError::ProbeBusy {
                detail: "drain XR-DAP sampling before download".into(),
            });
        }
        self.verify_peer()?;
        let uid = self.read_uid()?;
        if Some(uid) != self.target_uid {
            return Err(failed("target UID changed before download"));
        }
        let cpuid = self.read_u32(0xe000_ed00)?;
        if (cpuid >> 4) & 0xfff != 0xc23 || self.read_u32(0xe004_2000)? & 0xfff != 0x410 {
            return Err(failed("expected STM32F103 medium density Cortex-M3"));
        }
        let target = TargetRegistry::builtin()
            .target_for_attach(&cfg.device)
            .map_err(failed)?;
        let bytes = probe_probers::read_elf(&target, path)?;
        probe_api::flash::reset_and_halt(self)?;
        let words = (self.attached()?.packet_size().saturating_sub(5) / 4).clamp(1, 128);
        let link = Link {
            handle: self.probe.clone(),
            speed: cfg.speed_khz,
            words,
        };
        self.flash_failed = true;
        let outcome = (|| {
            let mut session = probe_rs::probe::Probe::new(link)
                .attach(target, Permissions::default())
                .map_err(failed)?;
            probe_probers::program_elf(&mut session, &bytes, progress)
        })();
        // Session drop powers down the DP. Re-initialise on the same transport,
        // never re-open USB and never retry an erase or program operation.
        let restore = (|| {
            self.exclusive()?
                .connect(cfg.speed_khz * 1000)
                .map_err(failed)?;
            self.verify_peer()?;
            if self.read_u32(0xe000_ed00)? != cpuid || self.read_uid()? != uid {
                return Err(failed("CPUID changed after download"));
            }
            self.halt()
        })();
        self.flash_failed = outcome.is_err() || restore.is_err();
        match (outcome, restore) {
            (Err(e), Err(r)) => Err(failed(format!("{e}; restoring SWD: {r}"))),
            (result, Ok(())) => result,
            (_, Err(e)) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_rs::architecture::arm::dp::DpRegisterAddress;
    use std::time::Duration;
    #[test]
    fn same_transport_is_returned_and_no_second_connect_is_sent() {
        let sim = xrdap_sim::Sim::new();
        let mut raw = Probe::new(Box::new(sim.link()), Duration::from_millis(50));
        raw.connect(1_000_000).unwrap();
        let mut handle = Arc::new(Mutex::new(Some(raw)));
        let mut link = Link {
            handle: handle.clone(),
            speed: 1000,
            words: 32,
        };
        let dp = RegisterAddress::DpRegister(DpRegisterAddress {
            address: 0,
            bank: None,
        });
        assert_eq!(link.raw_read_register(dp).unwrap(), xrdap_sim::DPIDR);
        assert!(link.target_reset().is_err());
        assert!(link.select_protocol(WireProtocol::Jtag).is_err());
        assert!(Arc::get_mut(&mut handle).is_none());
        drop(link);
        assert!(XrDap::unique(&mut handle).is_ok());
        assert_eq!(sim.requests().iter().filter(|r| r[0] == 2).count(), 1);
    }

    #[test]
    fn only_c8_and_its_package_alias_are_in_scope() {
        for (device, expected) in [
            ("STM32F103C8", true),
            ("STM32F103C8T6", true),
            ("STM32F103CB", false),
            ("STM32F103", false),
        ] {
            assert_eq!(
                supported(&ConnectCfg {
                    device: device.into(),
                    ..Default::default()
                }),
                expected,
                "{device}"
            );
        }
    }
}
