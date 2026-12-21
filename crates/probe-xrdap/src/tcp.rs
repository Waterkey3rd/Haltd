//! TCP-only diagnostics. Never send control requests on a running sample stream.
use super::{driver, XrDap};
use probe_api::{Result, TransportKind};
use std::time::Duration;
use xrdap::{
    dap::Probe,
    open::OpenOptions,
    raw::transport::{tcp::TcpTransport, Transport},
    Error, WifiStatus,
};

const FEATURE_WIFI: u32 = 1 << 4;
const TCP_HINT: &str = "check Wi-Fi signal, probe power, AP load and LAN/client isolation";

fn tcp_error(error: Error) -> Error {
    match error {
        Error::Io(detail) => Error::Io(format!("{detail}; {TCP_HINT}")),
        Error::Timeout(detail) => Error::Timeout(format!("{detail}; {TCP_HINT}")),
        // A bad frame header is different from an unsupported vendor command.
        Error::Protocol(_) => Error::Io(format!("invalid XR-DAP TCP frame; {TCP_HINT}")),
        other => other,
    }
}

// Host may fall back to 0x86 if the INFO preceding wifi_status failed. Never
// send that fallback on a broken stream or pair a late reply with a new command.
struct TcpLink<T> {
    inner: T,
    failed: bool,
    info_request: bool,
}

impl<T> TcpLink<T> {
    fn io<R>(&mut self, op: impl FnOnce(&mut T) -> xrdap::Result<R>) -> xrdap::Result<R> {
        if self.failed {
            return Err(Error::Io(format!("XR-DAP TCP connection lost; {TCP_HINT}")));
        }
        op(&mut self.inner)
            .inspect_err(|e| {
                // Leave ordinary DAP receive timeouts to Host's stale-reply
                // drain. Failure of the optional INFO must not be swallowed.
                self.failed = self.info_request || !matches!(e, Error::Timeout(_));
            })
            .map_err(tcp_error)
    }
}

impl<T: Transport> Transport for TcpLink<T> {
    fn send(&mut self, request: &[u8]) -> xrdap::Result<()> {
        self.info_request = request == [xrdap::raw::vendor::CMD_INFO];
        self.io(|t| t.send(request))
    }
    fn recv(&mut self, timeout: Duration) -> xrdap::Result<Vec<u8>> {
        self.io(|t| t.recv(timeout))
    }
    fn control(&mut self, request: &[u8]) -> xrdap::Result<Option<Vec<u8>>> {
        self.io(|t| t.control(request))
    }
    fn describe(&self) -> String {
        self.inner.describe()
    }
    fn set_packet_size(&mut self, size: usize) {
        self.inner.set_packet_size(size);
    }
}

impl XrDap {
    pub(super) fn open_tcp(host: &str) -> Result<Self> {
        let timeout = OpenOptions::default().timeout;
        let inner = TcpTransport::connect(host, timeout)
            .map_err(tcp_error)
            .map_err(driver)?;
        let link = TcpLink {
            inner,
            failed: false,
            info_request: false,
        };
        Self::identify(Probe::new(Box::new(link), timeout), TransportKind::Tcp)
    }

    pub(super) fn note_tcp_connection(&mut self, host: &str) -> Result<()> {
        let status = if self.info.caps & FEATURE_WIFI != 0 {
            match self.exclusive()?.wifi_status() {
                Ok(status) => Some(status),
                // A decoded frame with no supported status is harmless. Never
                // print the parser's raw reply, which may include the SSID.
                Err(Error::Status { .. } | Error::Protocol(_)) => None,
                Err(e) => return Err(driver(e)),
            }
        } else {
            None
        };
        let serial = self.info.serial.as_deref().unwrap_or("unknown");
        self.connection_note = Some(format!(
            "XR-DAP TCP {host} serial={serial}; {}",
            wifi_summary(status.as_ref())
        ));
        Ok(())
    }
}

fn wifi_summary(status: Option<&WifiStatus>) -> String {
    let Some(status) = status else {
        return "Wi-Fi status unavailable".into();
    };
    let signal = if status.connected {
        format!("IP={} RSSI={} dBm", status.ip, status.rssi)
    } else {
        "Wi-Fi not associated".into()
    };
    format!(
        "{signal}; reset={} ({})",
        status.reset_reason_text(),
        status.reset_reason
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::{ProbeBackend, ProbeError};
    use xrdap::raw::vendor::wifi;

    #[test]
    fn connection_summary_is_redacted_and_reports_brownout() {
        let status =
            wifi::parse_status(&[0x86, 0, 3, 192, 0, 2, 10, 204, 3, b'l', b'a', b'b', 0, 5])
                .unwrap();
        let summary = wifi_summary(Some(&status));
        assert!(summary.contains("192.0.2.10") && summary.contains("-52 dBm"));
        assert!(summary.contains("brownout") || summary.contains("欠压"));
        assert!(!summary.contains("lab"));
    }

    #[test]
    fn old_firmware_is_not_queried() {
        let sim = xrdap_sim::Sim::new();
        sim.set_features(3);
        let probe = Probe::new(Box::new(sim.link()), Duration::from_secs(1));
        let mut device = XrDap::identify(probe, TransportKind::Tcp).unwrap();
        let before = sim.requests();
        device.note_tcp_connection("probe.local").unwrap();
        assert!(device.connection_note().unwrap().contains("unavailable"));
        assert_eq!(before, sim.requests());
        assert!(sim.control_requests().is_empty());
    }

    #[test]
    fn legacy_status_uses_only_the_read_opcode() {
        let sim = xrdap_sim::Sim::new();
        sim.set_features(3 | FEATURE_WIFI);
        let probe = Probe::new(Box::new(sim.link()), Duration::from_secs(1));
        let mut device = XrDap::identify(probe, TransportKind::Tcp).unwrap();
        device.note_tcp_connection("probe.local").unwrap();
        let requests = sim.requests();
        let wifi: Vec<_> = requests
            .into_iter()
            .filter(|r| r[0] == wifi::CMD_WIFI)
            .collect();
        assert_eq!(wifi, [wifi::status_request()]);
        assert!(sim.control_requests().is_empty());
        assert!(device.connection_note().unwrap().contains("reset="));
    }

    #[test]
    fn transport_failure_during_status_is_not_an_unsupported_command() {
        let mut link = TcpLink {
            inner: xrdap_sim::Sim::new().link(),
            failed: false,
            info_request: false,
        };
        let err = link
            .io::<()>(|_| Err(Error::Protocol("bad frame".into())))
            .unwrap_err();
        assert!(matches!(driver(err), ProbeError::ProbeNotFound { .. }));
        let msg = link.send(&wifi::status_request()).unwrap_err().to_string();
        assert!(msg.contains("Wi-Fi") && !msg.contains("Type-A"));
        assert!(
            matches!(tcp_error(Error::Timeout("read".into())), Error::Timeout(s) if s.contains("Wi-Fi"))
        );
    }
}
