//! Local, read-only management. Do not use the debug open path: it requires
//! target-access capabilities and may query pairing state.
use super::{driver, lease_path, reserve};
use probe_api::{ProbeError, Result};
use std::{net::Ipv4Addr, str::FromStr};
use xrdap::{
    addr::{Addr, Spec},
    dap::Probe,
    discover::{self, Found},
    open::{open, OpenOptions},
    Error, WifiStatus,
};

pub(super) const FEATURE_WIFI: u32 = 1 << 4;
const FEATURE_CONTROL: u32 = 1 << 5;

/// Always a specific local endpoint, never Host Auto or serial-number discovery.
#[derive(Clone, Debug)]
pub struct WifiSelector(Addr);

impl FromStr for WifiSelector {
    type Err = &'static str;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        const USAGE: &str = "use usb:<full-serial> or serial:<Espressif USB Serial/JTAG port>";
        let (kind, value) = raw.split_once(':').ok_or(USAGE)?;
        if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
            return Err(USAGE);
        }
        match kind {
            "usb" => Ok(Self(Addr::Usb {
                serial: Some(value.into()),
            })),
            "serial" => Ok(Self(Addr::Serial { port: value.into() })),
            _ => Err(USAGE),
        }
    }
}

impl WifiSelector {
    pub fn status(&self) -> Result<WifiReport> {
        let _lease = reserve(&lease_path())?;
        let devices = match self.0 {
            Addr::Usb { .. } => discover::usb().map_err(driver)?,
            // Only descriptor-derived 303A:1001 ports with a usable chip MAC.
            // Never open other serial ports to identify them.
            Addr::Serial { .. } => discover::find(&discover::Options {
                usb: false,
                mdns: false,
                ask_serial: false,
                ..Default::default()
            }),
            Addr::Tcp { .. } => unreachable!(),
        };
        let serial = self.unique_serial(devices)?;
        let mut probe =
            open(&Spec::Addr(self.0.clone()), &OpenOptions::default()).map_err(driver)?;
        inspect(&mut probe, serial)
    }

    fn unique_serial(&self, devices: Vec<Found>) -> Result<String> {
        let mut matches = devices.into_iter().filter(|f| f.addr == self.0);
        matches
            .next()
            .and_then(|f| f.serial)
            .filter(|sn| !sn.is_empty() && matches.next().is_none())
            .ok_or_else(|| ProbeError::ProbeNotFound {
                selector: Some(self.0.spec()),
                detail: "expected one local XR-DAP USB serial or Espressif 303A:1001 port".into(),
            })
    }
}

/// Absence of a Wi-Fi feature is distinct from a disconnected station.
#[derive(Debug)]
pub struct WifiReport {
    pub serial: String,
    pub firmware: Option<String>,
    pub vendor_version: u8,
    pub control_port: bool,
    pub status: Option<WifiLink>,
}

/// Only expose telemetry, not the saved SSID or the raw vendor reply.
#[derive(Debug)]
pub struct WifiLink {
    pub started: bool,
    pub connected: bool,
    pub ip: Option<Ipv4Addr>,
    pub rssi_dbm: Option<i8>,
    pub nvs_rebuilt: bool,
    pub reset_reason: u8,
    pub reset_text: &'static str,
}

impl From<WifiStatus> for WifiLink {
    fn from(s: WifiStatus) -> Self {
        Self {
            started: s.started,
            connected: s.connected,
            ip: s.connected.then_some(s.ip),
            rssi_dbm: s.connected.then_some(s.rssi),
            nvs_rebuilt: s.nvs_rebuilt,
            reset_reason: s.reset_reason,
            reset_text: s.reset_reason_text(),
        }
    }
}

fn inspect(probe: &mut Probe, serial: String) -> Result<WifiReport> {
    let identity = probe.identity().map_err(driver)?;
    if identity.serial.as_ref() != Some(&serial) {
        return Err(ProbeError::ProbeNotFound {
            selector: None,
            detail: "XR-DAP serial differs from the selected USB descriptor".into(),
        });
    }
    // Host rejects unknown vendor protocol versions before any Wi-Fi query.
    let info = probe.vendor_info().map_err(driver)?;
    let status = if info.features & FEATURE_WIFI == 0 {
        None
    } else {
        Some(probe.wifi_status().map_err(status_error)?.into())
    };
    Ok(WifiReport {
        serial,
        firmware: identity.firmware,
        vendor_version: info.version,
        control_port: info.features & FEATURE_CONTROL != 0,
        status,
    })
}

fn status_error(e: Error) -> ProbeError {
    match e {
        // Host includes a hex dump of the (possibly partial) SSID in parse errors.
        Error::Protocol(_) => ProbeError::Other("invalid XR-DAP Wi-Fi status reply".into()),
        Error::Status { status, .. } => {
            ProbeError::Other(format!("XR-DAP Wi-Fi status rejected (0x{status:02X})"))
        }
        other => driver(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use xrdap::raw::{
        transport::Transport,
        vendor::{wifi, CMD_INFO},
    };
    use xrdap_sim::{Sim, SERIAL};

    #[test]
    fn descriptor_must_be_unique_on_the_requested_transport() {
        let usb: WifiSelector = "usb:SN".parse().unwrap();
        let port: WifiSelector = "serial:COM3".parse().unwrap();
        let device = Found {
            addr: usb.0.clone(),
            serial: Some("SN".into()),
            product: None,
            note: None,
            uart_port: None,
        };
        let serial = Found {
            addr: port.0.clone(),
            ..device.clone()
        };
        assert!(usb.unique_serial(vec![serial.clone()]).is_err());
        assert!(usb
            .unique_serial(vec![device.clone(), device.clone()])
            .is_err());
        assert_eq!(
            port.unique_serial(vec![device, serial.clone()]).unwrap(),
            "SN"
        );
        assert!(port
            .unique_serial(vec![Found {
                serial: None,
                ..serial
            }])
            .is_err());
    }

    fn probe(sim: &Sim) -> Probe {
        Probe::new(Box::new(sim.link()), Duration::from_secs(1))
    }

    #[test]
    fn mismatch_stops_at_identity_and_missing_capability_stops_at_info() {
        let sim = Sim::new();
        sim.set_features(FEATURE_WIFI);
        assert!(matches!(
            inspect(&mut probe(&sim), "other".into()),
            Err(ProbeError::ProbeNotFound { .. })
        ));
        assert!(sim.requests().iter().all(|r| r[0] == 0));
        sim.set_features(FEATURE_CONTROL);
        let r = inspect(&mut probe(&sim), SERIAL.into()).unwrap();
        assert!(r.control_port && r.status.is_none());
        assert!(sim.requests().iter().all(|r| matches!(r[0], 0 | CMD_INFO)));
        assert!(sim.control_requests().is_empty());
    }

    #[test]
    fn reads_only_status_without_target_access_or_debug_features() {
        for control in [false, true] {
            let sim = Sim::new();
            sim.set_features(FEATURE_WIFI | if control { FEATURE_CONTROL } else { 0 });
            let r = inspect(&mut probe(&sim), SERIAL.into()).unwrap();
            assert_eq!(r.serial, SERIAL);
            assert_eq!(r.control_port, control);
            let s = r.status.unwrap();
            assert!(!s.connected && s.ip.is_none() && s.rssi_dbm.is_none());
            let non_info: Vec<_> = sim
                .requests()
                .into_iter()
                .filter(|r| !matches!(r[0], 0 | CMD_INFO))
                .collect();
            if control {
                assert!(non_info.is_empty());
                assert_eq!(sim.control_requests(), [vec![wifi::OP_STATUS]]);
            } else {
                assert_eq!(non_info, [wifi::status_request()]);
                assert!(sim.control_requests().is_empty());
            }
        }
    }

    struct FutureVersion(xrdap_sim::Link);
    impl Transport for FutureVersion {
        fn send(&mut self, req: &[u8]) -> xrdap::Result<()> {
            self.0.send(req)
        }
        fn recv(&mut self, timeout: Duration) -> xrdap::Result<Vec<u8>> {
            let mut reply = self.0.recv(timeout)?;
            if reply[0] == CMD_INFO {
                reply[2] = 255;
            }
            Ok(reply)
        }
        fn describe(&self) -> String {
            self.0.describe()
        }
    }

    #[test]
    fn unknown_vendor_version_never_sends_a_wifi_request() {
        let sim = Sim::new();
        sim.set_features(FEATURE_WIFI | FEATURE_CONTROL);
        let mut p = Probe::new(Box::new(FutureVersion(sim.link())), Duration::from_secs(1));
        assert!(inspect(&mut p, SERIAL.into()).is_err());
        assert!(sim.requests().iter().all(|r| matches!(r[0], 0 | CMD_INFO)));
        assert!(sim.control_requests().is_empty());
    }

    #[test]
    fn redact_ssid_in_both_valid_and_truncated_replies() {
        let reply = [0x86, 0, 3, 192, 0, 2, 1, 204, 3, b'l', b'a', b'b', 0, 5];
        let s = WifiLink::from(wifi::parse_status(&reply).unwrap());
        assert_eq!(s.rssi_dbm, Some(-52));
        assert_eq!(s.reset_reason, 5);
        assert!(!format!("{s:?}").contains("lab"));
        let e = wifi::parse_status(&reply[..12]).unwrap_err();
        assert!(
            matches!(status_error(e), ProbeError::Other(s) if s == "invalid XR-DAP Wi-Fi status reply")
        );
        assert!(matches!(
            status_error(Error::Timeout("late".into())),
            ProbeError::Timeout { .. }
        ));
    }
}
