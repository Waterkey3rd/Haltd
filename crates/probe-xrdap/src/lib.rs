//! Native XR-DAP backend owned by the daemon. No shared transport or auxiliary process.
mod flash;
pub use flash::supported as supports_flash_target;
mod memory;
mod pipeline;
mod recovery;
mod sampling;
#[cfg(test)]
mod tests;

use probe_api::cortex_m::{
    read_raw_reg_direct, write_raw_reg_direct, RegisterSet, DHCSR, DHCSR_C_DEBUGEN,
    DHCSR_C_MASKINTS, DHCSR_KEY, DHCSR_S_HALT,
};
use probe_api::{
    AccessWidth, ConnectCfg, Interface, LinkProfile, ProbeBackend, ProbeCapabilities, ProbeError,
    ProbeExt, ProbeInfo, ProbeKind, Reg, ResetKind, Result, TargetInfo, TransportKind,
};
use std::time::{Duration, Instant};
use targets::{probe_rs_target::CoreType, TargetRegistry};
use xrdap::{
    addr::{Addr, Spec},
    cortex::{self, AfterReset, CoreState},
    dap::Probe,
    open::{open, OpenOptions},
    raw::transport::usb::{PID, VID},
    RadioPairState, RadioRole, RadioRoleSetting,
};

fn driver(e: xrdap::Error) -> ProbeError {
    match e {
        xrdap::Error::Busy(detail) => ProbeError::ProbeBusy { detail },
        xrdap::Error::Timeout(detail) => ProbeError::Timeout {
            op: "XR-DAP".into(),
            detail,
        },
        xrdap::Error::Io(detail) | xrdap::Error::Select(detail) => ProbeError::ProbeNotFound {
            selector: None,
            detail,
        },
        e => ProbeError::Other(format!("XR-DAP: {e}")),
    }
}

/// Preflight does not open a probe or issue discovery traffic.
pub fn validate(cfg: &ConnectCfg) -> Result<CoreType> {
    if cfg.interface != Interface::Swd
        || cfg.speed_khz == 0
        || cfg.speed_khz.checked_mul(1000).is_none()
    {
        return Err(ProbeError::Unsupported(
            "XR-DAP requires SWD with a valid nonzero clock".into(),
        ));
    }
    TargetRegistry::builtin()
        .target_for_attach(&cfg.device)
        .map(|t| t.cores[0].core_type)
        .map_err(|e| ProbeError::ConnectFailed {
            target: cfg.device.clone(),
            detail: e.to_string(),
        })
}

/// Only explicit mdns:<full serial> selectors initiate LAN discovery.
pub fn mdns_endpoint(serial: &str) -> Result<String> {
    let found = xrdap::discover::mdns(Duration::from_millis(1500)).map_err(driver)?;
    let mut hosts = found.into_iter().filter_map(|f| match f.addr {
        Addr::Tcp { host } if f.serial.as_deref() == Some(serial) => Some(host),
        _ => None,
    });
    match (hosts.next(), hosts.next()) {
        (Some(host), None) => Ok(host),
        _ => Err(ProbeError::ProbeNotFound {
            selector: Some(serial.to_owned()),
            detail: "expected one exact XR-DAP mDNS match".into(),
        }),
    }
}

pub struct XrDap {
    probe: std::sync::Arc<std::sync::Mutex<Option<Probe>>>,
    target_uid: Option<[u8; 12]>,
    flash_failed: bool,
    flash_config: Option<ConnectCfg>,
    stream: Option<sampling::Stream>,
    window: std::sync::Arc<pipeline::Window>,
    usb_depth: u8,
    info: ProbeInfo,
    profile: LinkProfile,
    peer: Option<[u8; 12]>,
    speed_khz: u32,
    registers: Option<RegisterSet>,
    // Drop the native handle first; keep the reservation through disconnect.
    _lease: Option<std::fs::File>,
}

fn reserve(path: &std::path::Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| ProbeError::Other(format!("XR-DAP lease: {e}")))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(ProbeError::ProbeBusy {
            detail: "another haltd owns XR-DAP".into(),
        }),
        Err(e) => Err(ProbeError::Other(format!("XR-DAP lease: {e}"))),
    }
}

impl XrDap {
    /// Only an already selected endpoint may reach the driver. No Host Auto fallback.
    pub fn open(selected: &probe_api::ProbeDescriptor, endpoint: &str) -> Result<Self> {
        let transport = selected.transport;
        let endpoint = endpoint.trim();
        if endpoint.is_empty() {
            return Err(ProbeError::Unsupported("missing XR-DAP endpoint".into()));
        }
        let addr = match transport {
            TransportKind::Usb => Addr::Usb {
                serial: Some(endpoint.into()),
            },
            TransportKind::Serial => Addr::Serial {
                port: endpoint.into(),
            },
            TransportKind::Tcp => Addr::Tcp {
                host: endpoint.into(),
            },
            _ => return Err(ProbeError::Unsupported("XR-DAP transport".into())),
        };
        // Before identity is known, a TCP or serial address could alias any USB
        // probe. Conservatively admit just one XR-DAP per local temp namespace.
        let lease = reserve(&std::env::temp_dir().join("haltd-xrdap.lock"))?;
        let mut driver = if matches!(addr, Addr::Usb { .. }) {
            Self::open_usb(endpoint)?
        } else {
            let probe = open(&Spec::Addr(addr), &OpenOptions::default()).map_err(driver)?;
            Self::identify(probe, transport)?
        };
        driver.info.selector = Some(selected.selector.clone());
        driver._lease = Some(lease);
        Ok(driver)
    }

    fn identify(mut probe: Probe, transport: TransportKind) -> Result<Self> {
        let id = probe.identity().map_err(driver)?;
        let vendor = probe.vendor_info().map_err(driver)?;
        if vendor.features & 3 != 3 {
            return Err(ProbeError::Unsupported(
                "XR-DAP requires vendor READ and WRITE".into(),
            ));
        }
        let usb = transport == TransportKind::Usb;
        let mut profile = match transport {
            TransportKind::Serial => LinkProfile::SerialMediumLatency,
            TransportKind::Tcp => LinkProfile::WirelessHighLatency,
            _ => LinkProfile::WiredLowLatency,
        };
        let mut peer = None;
        // The radio bridge is still a USB transport. Read only its current pairing;
        // never scan, switch slots, change roles or pair as a side effect of attach.
        if usb && vendor.features & (1 << 5) != 0 {
            match probe.radio_settings() {
                Ok(r) if r.pair_state == RadioPairState::Running => {
                    return Err(ProbeError::ProbeBusy {
                        detail: "XR-DAP pairing in progress".into(),
                    });
                }
                Ok(r) if r.role == RadioRole::Local => {}
                Ok(r) => {
                    // AUTO reports Remote while waiting for DAP_Connect; once
                    // connected it resolves to Local (wired SWD) or Host (paired radio).
                    let standby =
                        r.role_setting == RadioRoleSetting::Auto && r.role == RadioRole::Remote;
                    if !r.paired || (r.role != RadioRole::Host && !standby) {
                        return Err(ProbeError::Unsupported(format!(
                            "XR-DAP radio: setting={:?}, role={:?}, paired={}, state={:?}, safe_mode={}",
                            r.role_setting, r.role, r.paired, r.pair_state, r.safe_mode
                        )));
                    }
                    profile = LinkProfile::WirelessHighLatency;
                    peer = Some(r.peer_uid);
                }
                Err(
                    xrdap::Error::Protocol(_)
                    | xrdap::Error::Status {
                        status: xrdap::raw::control::STATUS_UNSUPPORTED,
                        ..
                    },
                ) => {
                    // Older bridges can expose diagnostics without the slot protocol.
                    if probe.diag().is_ok_and(|d| d.radio_running()) {
                        profile = LinkProfile::WirelessHighLatency;
                    }
                }
                Err(xrdap::Error::Status {
                    status: xrdap::raw::control::RADIO_STATUS_BUSY,
                    ..
                }) => {
                    return Err(ProbeError::ProbeBusy {
                        detail: "XR-DAP radio".into(),
                    });
                }
                Err(e) => return Err(driver(e)),
            }
        }
        let info = ProbeInfo {
            kind: ProbeKind::XrDap,
            transport,
            vid: usb.then_some(VID),
            pid: usb.then_some(PID),
            product: id.product.unwrap_or_else(|| "XR-DAP".into()),
            serial: id.serial,
            firmware: id.firmware.unwrap_or_default(),
            caps: vendor.features,
            cap_names: vendor
                .feature_names()
                .into_iter()
                .map(String::from)
                .collect(),
            ..Default::default()
        };
        Ok(Self {
            probe: std::sync::Arc::new(std::sync::Mutex::new(Some(probe))),
            target_uid: None,
            flash_failed: false,
            flash_config: None,
            stream: None,
            window: Default::default(),
            usb_depth: 1,
            info,
            profile,
            peer,
            speed_khz: 1000,
            registers: None,
            _lease: None,
        })
    }

    // Preserve the SWD error. A reply from the paired remote distinguishes
    // a working radio bridge from a missing response on the target side.
    fn connect_error(&mut self, cfg: &ConnectCfg, e: xrdap::Error) -> ProbeError {
        let xrdap::Error::Target(mut detail) = e else {
            return driver(e);
        };
        if let Some(uid) = self.peer {
            let Ok(probe) = self.exclusive() else {
                return ProbeError::NotConnected;
            };
            match probe.radio_settings() {
                Ok(r) if r.paired && r.peer_uid == uid => {
                    detail.push_str(&format!(
                        "; radio {:?}/{:?}, paired",
                        r.role_setting, r.role
                    ));
                    match probe.remote_diag() {
                        Ok(d) => {
                            detail.push_str(&format!(
                                "; remote replied (uptime={} ms, radio={}, tx={}, rx={}, errors={})",
                                d.uptime_ms,
                                d.radio_running(),
                                d.radio_tx,
                                d.radio_rx,
                                d.radio_err
                            ));
                        }
                        Err(e) => detail.push_str(&format!("; remote diagnostic: {e}")),
                    }
                }
                Ok(_) => detail.push_str("; radio peer changed"),
                Err(e) => detail.push_str(&format!("; radio status: {e}")),
            }
        }
        ProbeError::ConnectFailed {
            target: cfg.device.clone(),
            detail,
        }
    }

    pub fn is_usb(&self) -> bool {
        self.info.transport == TransportKind::Usb
    }

    pub fn paired_usb(&self) -> bool {
        self.peer.is_some() && self.is_usb()
    }

    // After DAP_Connect an AUTO radio probe resolves to either Local (wired
    // SWD) or Host (wireless bridge). Reject probes that stay in Remote.
    fn reconcile_radio_after_connect(&mut self) -> Result<()> {
        if !self.is_usb() || self.info.caps & (1 << 5) == 0 {
            return Ok(());
        }
        let r = match self.exclusive()?.radio_settings() {
            Ok(r) => r,
            Err(
                xrdap::Error::Protocol(_)
                | xrdap::Error::Status {
                    status: xrdap::raw::control::STATUS_UNSUPPORTED,
                    ..
                },
            ) => return self.verify_peer(),
            Err(e) => return Err(driver(e)),
        };
        if r.pair_state == RadioPairState::Running {
            return Err(ProbeError::NotConnected);
        }
        match r.role {
            RadioRole::Local => {
                self.peer = None;
                self.profile = LinkProfile::WiredLowLatency;
                Ok(())
            }
            RadioRole::Host if r.paired && self.peer.is_none_or(|uid| r.peer_uid == uid) => {
                self.peer = Some(r.peer_uid);
                self.profile = LinkProfile::WirelessHighLatency;
                Ok(())
            }
            _ => Err(ProbeError::NotConnected),
        }
    }

    fn verify_peer(&mut self) -> Result<()> {
        if let Some(uid) = self.peer {
            let r = self.exclusive()?.radio_settings().map_err(driver)?;
            if r.role != RadioRole::Host
                || !r.paired
                || r.peer_uid != uid
                || r.pair_state == RadioPairState::Running
            {
                return Err(ProbeError::NotConnected);
            }
        }
        Ok(())
    }

    fn attached(&mut self) -> Result<&mut Probe> {
        self.registers.ok_or(ProbeError::NotConnected)?;
        self.exclusive()
    }

    // The flash session is the only temporary second owner. Normal I/O
    // requires unique ownership and never takes a mutex on the hot path.
    fn exclusive(&mut self) -> Result<&mut Probe> {
        Self::unique(&mut self.probe)
    }
    fn unique(link: &mut std::sync::Arc<std::sync::Mutex<Option<Probe>>>) -> Result<&mut Probe> {
        std::sync::Arc::get_mut(link)
            .and_then(|m| m.get_mut().ok()?.as_mut())
            .ok_or(ProbeError::NotConnected)
    }

    fn halted_registers(&mut self) -> Result<RegisterSet> {
        if !self.is_halted()? {
            return Err(ProbeError::Other(
                "core must be halted for register access".into(),
            ));
        }
        self.registers.ok_or(ProbeError::NotConnected)
    }
}

impl ProbeBackend for XrDap {
    fn info(&self) -> ProbeInfo {
        self.info.clone()
    }

    fn live_info(&mut self) -> Result<ProbeInfo> {
        let mut info = self.info();
        info.serial = self.attached()?.identity().map_err(driver)?.serial;
        self.verify_peer()?;
        self.is_halted()?;
        Ok(info)
    }

    fn capabilities(&self) -> ProbeCapabilities {
        ProbeCapabilities {
            link_profile: self.profile,
            supports_hw_sampler: self.info.caps & 4 != 0,
            max_sample_rate_hz: if self.info.caps & 4 != 0 {
                100_000
            } else {
                100
            },
            supports_pin_reset: false,
            ..Default::default()
        }
    }

    fn flash_backend(&mut self) -> Option<&mut dyn probe_api::FlashBackend> {
        self.flash_config.as_ref()?;
        Some(self)
    }

    fn hardware_sampler(&mut self) -> Option<&mut dyn probe_api::HardwareSampler> {
        if self.capabilities().supports_hw_sampler {
            Some(self)
        } else {
            None
        }
    }

    fn connect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        if self.registers.is_some() {
            return Err(ProbeError::ProbeBusy {
                detail: "already attached".into(),
            });
        }
        let expected = validate(cfg)?;
        self.exclusive()?
            .connect(cfg.speed_khz * 1000)
            .map_err(|e| self.connect_error(cfg, e))?;
        self.reconcile_radio_after_connect()?;
        let p = self.exclusive()?;
        let cpuid = cortex::info(p).map_err(driver)?.cpuid;
        if targets::cortex_m_type(cpuid) != Some(expected) {
            return Err(ProbeError::ConnectFailed {
                target: cfg.device.clone(),
                detail: format!("expected {expected:?}, read CPUID {cpuid:#010x}"),
            });
        }
        let halted = cortex::status(p).map_err(driver)?.state == CoreState::Halted;
        let baseline = expected == CoreType::Armv6m || (cpuid >> 4) & 0xfff == 0xd20;
        let fpu = !baseline
            && expected != CoreType::Armv7m
            && cortex::read_u32(p, 0xe000_ef40).is_ok_and(|mvfr0| mvfr0 & 0xf0 != 0);
        self.registers = Some(RegisterSet { baseline, fpu });
        self.speed_khz = cfg.speed_khz;
        // Attach remains available when identity cannot be established,
        // but neither download nor warm recovery may skip UID validation.
        self.target_uid = None;
        self.flash_config = None;
        if self.is_usb() && flash::supported(cfg) {
            if let Ok(uid) = self.read_uid(&cfg.device) {
                self.target_uid = Some(uid);
                self.flash_config = Some(cfg.clone());
            }
        }
        // A zero count asks the engine to read FP_CTRL on the same actor.
        Ok(TargetInfo {
            device: cfg.device.clone(),
            speed_khz: cfg.speed_khz,
            cpuid,
            halted,
            hw_breakpoints: 0,
        })
    }

    fn reconnect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        self.restore_transport(cfg)
    }
    fn disconnect(&mut self) -> Result<()> {
        if self.stream.is_some() {
            let _ = probe_api::HardwareSampler::stop_sampling(self);
            self.stream = None;
        }
        self.registers = None;
        self.target_uid = None;
        self.flash_config = None;
        self.exclusive()?.disconnect();
        Ok(())
    }

    fn halt(&mut self) -> Result<()> {
        cortex::halt(self.attached()?).map(|_| ()).map_err(driver)
    }
    fn resume(&mut self) -> Result<()> {
        if self.flash_failed {
            return Err(ProbeError::FlashFailed {
                detail: "download failed; keep core halted until verified".into(),
            });
        }
        // Write DHCSR directly instead of xrdap::cortex::resume(), which polls
        // up to 100 ms for !Halted and stalls when a tight loop hits a
        // breakpoint faster than one link round-trip.
        self.attached()?;
        self.write_u32(DHCSR, DHCSR_KEY | DHCSR_C_DEBUGEN)
    }
    fn is_halted(&mut self) -> Result<bool> {
        Ok(cortex::status(self.attached()?).map_err(driver)?.state == CoreState::Halted)
    }
    fn reset(&mut self, kind: ResetKind, halt_after: bool) -> Result<()> {
        if kind != ResetKind::Normal {
            return Err(ProbeError::Unsupported(format!("XR-DAP reset {kind:?}")));
        }
        let after = if halt_after {
            AfterReset::Halt
        } else {
            AfterReset::Run
        };
        match cortex::reset(self.attached()?, after) {
            Ok(status) => {
                if halt_after && status.state != CoreState::Halted {
                    return Err(ProbeError::Other("XR-DAP reset did not halt".into()));
                }
                Ok(())
            }
            Err(first_err) => self.recover_after_slow_reset(halt_after, first_err),
        }
    }

    fn step_instr(&mut self) -> Result<()> {
        let dhcsr = self.read_u32(DHCSR)?;
        if dhcsr & DHCSR_S_HALT == 0 {
            return Err(ProbeError::Other("step requires a halted core".into()));
        }
        // The engine owns MASKINTS. Preserve it through C_STEP and on failure.
        const C_STEP: u32 = 1 << 2;
        self.write_u32(
            DHCSR,
            DHCSR_KEY | DHCSR_C_DEBUGEN | C_STEP | (dhcsr & DHCSR_C_MASKINTS),
        )?;
        let until = Instant::now() + Duration::from_millis(500);
        while !self.is_halted()? {
            if Instant::now() >= until {
                return Err(ProbeError::Timeout {
                    op: "XR-DAP step".into(),
                    detail: "core did not halt".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        self.halted_registers()?
            .read(ids, out, |id| read_raw_reg_direct(self, id.into()))
    }
    fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
        let (sel, word) = self
            .halted_registers()?
            .encode(id, v, |s| read_raw_reg_direct(self, s.into()))?;
        write_raw_reg_direct(self, sel.into(), word)
    }
    fn read_scatter(&mut self, reads: &mut [probe_api::ScatterRead<'_>]) -> Result<()> {
        let wireless = self.profile == LinkProfile::WirelessHighLatency;
        memory::scatter(self.attached()?, reads, wireless)
    }

    fn read_mem(&mut self, addr: u32, buf: &mut [u8], width: AccessWidth) -> Result<()> {
        let mut r = probe_api::ScatterRead::new(addr, buf, width);
        self.read_scatter(std::slice::from_mut(&mut r))?;
        r.status
    }
    fn write_mem(&mut self, addr: u32, data: &[u8], width: AccessWidth) -> Result<()> {
        let wireless = self.profile == LinkProfile::WirelessHighLatency;
        memory::write(self.attached()?, addr, width, data, wireless)
    }
}

impl XrDap {
    // A slow POR may outlast the host timeout. Reopening SWD alone is
    // not evidence of reset; require a fresh reset indication and the
    // requested state. Do not issue a second reset or substitute VECTRESET.
    fn recover_after_slow_reset(
        &mut self,
        halt_after: bool,
        first_err: xrdap::Error,
    ) -> Result<()> {
        self.stream = None;
        let clock_hz = self.speed_khz.max(100) * 1000;
        let deadline = Instant::now() + Duration::from_millis(1600);
        let mut reconnected = false;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            if self.exclusive()?.connect(clock_hz).is_ok() {
                reconnected = true;
                break;
            }
        }
        if !reconnected {
            return Err(driver(first_err));
        }
        let status = cortex::status(self.exclusive()?).map_err(|e| {
            ProbeError::Other(format!("{first_err}; reading status after reconnect: {e}"))
        })?;
        let expected_state = if halt_after {
            status.state == CoreState::Halted
        } else {
            matches!(status.state, CoreState::Running | CoreState::Sleeping)
        };
        if !status.reset_seen || !expected_state {
            return Err(ProbeError::Other(format!(
                "{first_err}; reset not confirmed after SWD reconnect: {status:?}"
            )));
        }
        Ok(())
    }
}
