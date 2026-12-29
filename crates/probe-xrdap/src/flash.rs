//! A short-lived probe-rs session drives its own ARM sequences and FlashLoader.
//! This adapter only frames CMSIS-DAP transactions over the actor's open link.
use super::{Endpoint, Probe, XrDap};
use probe_api::{
    ConnectCfg, DownloadStats, FlashBackend, ProbeBackend, ProbeError, ProbeExt, Progress, Result,
    TransportKind,
};
use probe_rs::{
    architecture::arm::{
        sequences::ArmDebugSequence, ArmCommunicationInterface, ArmDebugInterface, ArmError,
        DapError, DapProbe, RawDapAccess, RegisterAddress,
    },
    probe::{DebugProbe, DebugProbeError as Error, WireProtocol},
    CoreStatus, Permissions,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use targets::TargetRegistry;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    pub serial: String,
    pub cpuid: u32,
    pub uid: [u8; 12],
}

pub(super) enum State {
    Ready,
    Prepared { path: PathBuf, bytes: Vec<u8> },
    Programmed,
    Failed,
}

impl State {
    pub(super) fn ensure_ready(&self) -> Result<()> {
        if matches!(self, Self::Ready) {
            Ok(())
        } else {
            Err(failed("XR-DAP flash incomplete; explicitly reconnect if needed and reload before running or sampling"))
        }
    }
}

pub fn supports_flash_transport(kind: TransportKind) -> bool {
    matches!(kind, TransportKind::Usb | TransportKind::Tcp)
}

pub fn supported(cfg: &ConnectCfg) -> bool {
    crate::validate(cfg).is_ok()
        && super::recovery::stm32_uid_base(&cfg.device).is_some()
        && TargetRegistry::for_workspace(cfg.workspace.as_deref())
            .and_then(|reg| reg.target_for_flash(&cfg.device))
            .is_ok_and(|t| !t.flash_algorithms.is_empty())
}

// One DAP block fits both a 5-byte write header and a 4-byte read header.
// 250 words is the tested ceiling on the 1024-byte XR-DAP link.
fn block_words(packet_size: usize) -> usize {
    (packet_size.saturating_sub(5) / 4).clamp(1, 250)
}

struct Link {
    handle: Arc<Mutex<Option<Probe>>>,
    speed: u32,
    words: usize,
    tcp: bool,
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
        // The target sequence owns reset. Reconnecting SWD or forcing a
        // core-only VECTRESET cannot turn its failure into a system reset.
        Ok(ArmCommunicationInterface::create(self, sequence, false))
    }
    fn into_probe(self: Box<Self>) -> Box<dyn DebugProbe> {
        self
    }
}
impl DapProbe for Link {}

fn transfer_error(response: u8) -> Option<DapError> {
    if response & 0x08 != 0 {
        return Some(DapError::Protocol(WireProtocol::Swd));
    }
    if response & 0x10 != 0 {
        return Some(DapError::IncorrectParity);
    }
    match response & 0x07 {
        1 => None,
        2 => Some(DapError::WaitResponse),
        4 => Some(DapError::FaultResponse),
        7 => Some(DapError::NoAcknowledge),
        _ => Some(DapError::Protocol(WireProtocol::Swd)),
    }
}

impl Link {
    fn new(device: &mut XrDap, speed: u32) -> Result<Self> {
        // attached() needs unique ownership before we lend the handle.
        let words = block_words(device.attached()?.packet_size());
        Ok(Self {
            handle: device.probe.clone(),
            speed,
            words,
            tcp: device.info.transport == TransportKind::Tcp,
        })
    }

    fn send(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        let mut handle = self
            .handle
            .lock()
            .map_err(|_| Error::Other("XR-DAP session poisoned".into()))?;
        let result = handle
            .as_mut()
            .ok_or_else(|| Error::Other("lost XR-DAP".into()))?
            .xfer(data);
        if self.tcp && result.is_err() {
            // Even probe-rs cleanup must not issue another command on a stream
            // whose last transaction has an unknown outcome.
            handle.take();
        }
        result.map_err(|e| Error::Other(e.to_string()))
    }
    fn transfer(
        &mut self,
        addr: RegisterAddress,
        count: usize,
        write: Option<&[u32]>,
    ) -> Result<Vec<u8>, ArmError> {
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
        if answer.len() == 2 && answer[0] == req[0] && answer[1] == 0xff {
            return Err(ArmError::Dap(DapError::WaitResponse));
        }
        let header = if count == 1 { 3 } else { 4 };
        if answer.len() >= header && answer[0] == req[0] {
            if let Some(dap) = transfer_error(answer[header - 1]) {
                return Err(ArmError::Dap(dap));
            }
        }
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
            ))
            .into());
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
        let bytes: [u8; 4] = data
            .try_into()
            .map_err(|_| Error::Other("XR-DAP register read returned unexpected length".into()))?;
        Ok(u32::from_le_bytes(bytes))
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

impl XrDap {
    /// A serial read from the current IP is not evidence of user intent.
    pub fn flash_transport_verified(&self) -> bool {
        let Some(serial) = self.info.serial.as_deref().filter(|s| !s.trim().is_empty()) else {
            return false;
        };
        supports_flash_transport(self.info.transport)
            && (self.is_usb()
                || self.endpoint.as_ref().and_then(Endpoint::expected_serial) == Some(serial))
    }

    fn verify_flash_identity(&mut self, cfg: &ConnectCfg) -> Result<()> {
        if self.stream.is_some() || self.window.pending() != 0 {
            return Err(ProbeError::ProbeBusy {
                detail: "drain XR-DAP sampling before download".into(),
            });
        }
        if !self.flash_transport_verified() {
            return Err(failed("missing verified XR-DAP probe serial"));
        }
        // Revoke target access on a failed physical identity check. The
        // engine's best-effort FPB restore/halt must not write to another board.
        self.check_attached_identity(cfg).inspect_err(|_| {
            self.registers = None;
            self.identity = None;
            self.flash_config = None;
        })
    }

    fn check_attached_identity(&mut self, cfg: &ConnectCfg) -> Result<()> {
        let expected = self
            .identity
            .clone()
            .ok_or_else(|| failed("missing target identity"))?;
        // Read the physical probe first, before touching the target.
        let serial = self.attached()?.identity().map_err(crate::driver)?.serial;
        if serial.as_ref() != Some(&expected.serial) {
            return Err(failed("XR-DAP serial changed"));
        }
        self.verify_peer()?;
        if self.read_u32(xrdap::cortex::CPUID)? != expected.cpuid {
            return Err(failed("target CPUID changed"));
        }
        if self.read_uid(&cfg.device)? != expected.uid {
            return Err(failed("target UID changed"));
        }
        Ok(())
    }
}

impl FlashBackend for XrDap {
    fn begin_transaction(&mut self, path: &Path) -> Result<()> {
        let cfg = self.flash_config.clone().ok_or(ProbeError::NotConnected)?;
        let target = TargetRegistry::for_workspace(cfg.workspace.as_deref())
            .and_then(|reg| reg.target_for_flash(&cfg.device))
            .map_err(failed)?;
        let bytes = probe_probers::read_elf(&target, path)?;
        self.verify_flash_identity(&cfg)?;
        self.flash_state = State::Prepared {
            path: path.to_owned(),
            bytes,
        };
        Ok(())
    }

    fn finish_transaction(&mut self, success: bool) -> Result<()> {
        let previous = std::mem::replace(&mut self.flash_state, State::Failed);
        if success {
            if !matches!(previous, State::Programmed) {
                return Err(failed("XR-DAP download did not complete"));
            }
            let cfg = self.flash_config.clone().ok_or(ProbeError::NotConnected)?;
            self.verify_flash_identity(&cfg)?;
            self.flash_state = State::Ready;
        }
        Ok(())
    }

    fn download(&mut self, path: &Path, progress: &dyn Fn(Progress)) -> Result<DownloadStats> {
        let managed = matches!(self.flash_state, State::Prepared { .. });
        if !managed {
            self.begin_transaction(path)?;
        }
        let State::Prepared {
            path: checked,
            bytes,
        } = std::mem::replace(&mut self.flash_state, State::Failed)
        else {
            return Err(failed("XR-DAP download not prepared"));
        };
        if checked != path {
            return Err(failed("XR-DAP firmware path changed"));
        }
        let cfg = self.flash_config.clone().ok_or(ProbeError::NotConnected)?;
        let target = TargetRegistry::for_workspace(cfg.workspace.as_deref())
            .and_then(|reg| reg.target_for_flash(&cfg.device))
            .map_err(failed)?;
        self.verify_flash_identity(&cfg)?;
        probe_api::flash::reset_and_halt(self)?;
        let link = Link::new(self, cfg.speed_khz)?;
        let outcome = (|| {
            let mut session = probe_rs::probe::Probe::new(link)
                .attach(target, Permissions::default())
                .map_err(failed)?;
            probe_probers::program_elf(&mut session, &bytes, progress)
        })();
        // Do not attempt a second TCP operation after a failed download.
        if self.info.transport == TransportKind::Tcp && outcome.is_err() {
            return outcome;
        }
        // Session drop powers down the DP. Re-initialise on the same transport,
        // never re-open USB and never retry an erase or program operation.
        let restore = (|| {
            self.exclusive()?
                .connect(cfg.speed_khz * 1000)
                .map_err(failed)?;
            self.verify_flash_identity(&cfg)?;
            self.halt()
        })();
        let stats = match (outcome, restore) {
            (Err(e), Err(r)) => Err(failed(format!("{e}; restoring SWD: {r}"))),
            (result, Ok(())) => result,
            (_, Err(e)) => Err(e),
        }?;
        self.flash_state = State::Programmed;
        if !managed {
            self.finish_transaction(true)?;
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_rs::architecture::arm::dp::DpRegisterAddress;
    use std::time::Duration;

    #[test]
    fn transfer_block_uses_dap_packet_size() {
        assert_eq!(block_words(64), 14);
        assert_eq!(block_words(512), 126);
        assert_eq!(block_words(1024), 250);
    }

    #[test]
    fn same_transport_is_returned_and_no_second_connect_is_sent() {
        let sim = xrdap_sim::Sim::new();
        sim.enable_radio_slots(0, 1, [true; 8]);
        let raw = Probe::new(Box::new(sim.link()), Duration::from_millis(50));
        let mut device = XrDap::identify(raw, probe_api::TransportKind::Usb).unwrap();
        device
            .connect(&ConnectCfg {
                device: "STM32F407VG".into(),
                ..Default::default()
            })
            .unwrap();
        let mut link = Link::new(&mut device, 1000).unwrap();
        assert_eq!(link.words, 250);
        let dp = RegisterAddress::DpRegister(DpRegisterAddress {
            address: 0,
            bank: None,
        });
        assert_eq!(link.raw_read_register(dp).unwrap(), xrdap_sim::DPIDR);
        assert!(link.target_reset().is_err());
        assert!(link.select_protocol(WireProtocol::Jtag).is_err());
        assert!(device.attached().is_err());
        drop(link);
        assert!(device.attached().is_ok());
        assert_eq!(sim.requests().iter().filter(|r| r[0] == 2).count(), 1);
    }

    #[test]
    fn flash_requires_concrete_target_algorithm_and_uid_mapping() {
        for (device, expected) in [
            ("STM32F103C8", true),
            ("STM32F103C8T6", true),
            ("STM32F103CB", true),
            ("STM32F407VG", true),
            ("STM32G474RE", true),
            ("STM32H723VG", true),
            ("nRF52840_xxAA", false),
            ("STM32F103", false),
            ("", false),
            ("UNKNOWN_MCU", false),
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
        assert!(!supported(&ConnectCfg {
            device: "STM32F407VG".into(),
            interface: probe_api::Interface::Jtag,
            ..Default::default()
        }));
    }

    #[test]
    fn transfer_error_maps_cmsis_dap_ack_and_protocol_bits() {
        assert!(transfer_error(0x01).is_none());
        assert!(matches!(transfer_error(0x02), Some(DapError::WaitResponse)));
        assert!(matches!(
            transfer_error(0x04),
            Some(DapError::FaultResponse)
        ));
        assert!(matches!(
            transfer_error(0x07),
            Some(DapError::NoAcknowledge)
        ));
        assert!(matches!(
            transfer_error(0x08),
            Some(DapError::Protocol(WireProtocol::Swd))
        ));
        assert!(matches!(
            transfer_error(0x11),
            Some(DapError::IncorrectParity)
        ));
    }
}

#[cfg(test)]
mod identity_tests;
