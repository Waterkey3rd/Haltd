//! TCP-only diagnostics. Never send control requests on a running sample stream.
use super::{driver, XrDap};
use probe_api::{Recovery, Result, TransportKind};
use std::sync::Weak;
use std::time::Duration;
use xrdap::{
    open::OpenOptions,
    raw::transport::{tcp::TcpTransport, Transport},
    Error, WifiStatus,
};

const FEATURE_WIFI: u32 = 1 << 4;
const TCP_HINT: &str = "check Wi-Fi signal, probe power, AP load and LAN/client isolation";

pub(super) fn tcp_error(error: Error) -> Error {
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
// Count timeouts on the single transport, not independently in each caller.
// Host's quiet-period drains have no outstanding request and do not count.
const TIMEOUT_LIMIT: u8 = 3;

pub(super) struct TcpLink<T> {
    inner: T,
    failed: bool,
    pending: Option<u8>,
    timeouts: u8,
    recovery: Option<Weak<Recovery>>,
}

impl<T> TcpLink<T> {
    pub(super) fn new(inner: T, recovery: Option<Weak<Recovery>>) -> Self {
        Self {
            inner,
            recovery,
            failed: false,
            pending: None,
            timeouts: 0,
        }
    }

    fn remaining(&mut self) -> xrdap::Result<Duration> {
        if let Some(weak) = &self.recovery {
            if let Some(budget) = weak.upgrade() {
                return budget.remaining().map_err(|e| Error::Io(e.to_string()));
            }
            // Once the verified session has been handed back, normal I/O
            // must no longer be bounded by the old recovery deadline.
            self.recovery = None;
        }
        Ok(Duration::MAX)
    }

    fn io<R>(&mut self, op: impl FnOnce(&mut T) -> xrdap::Result<R>) -> xrdap::Result<R> {
        if self.failed {
            return Err(Error::Io(format!("XR-DAP TCP connection lost; {TCP_HINT}")));
        }
        match op(&mut self.inner) {
            Ok(value) => Ok(value),
            Err(e) => {
                self.failed = !matches!(e, Error::Timeout(_));
                Err(tcp_error(e))
            }
        }
    }
}

impl<T: Transport> Transport for TcpLink<T> {
    fn send(&mut self, request: &[u8]) -> xrdap::Result<()> {
        self.remaining()?;
        self.io(|t| t.send(request))?;
        self.pending = request.first().copied();
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> xrdap::Result<Vec<u8>> {
        let timeout = timeout.min(self.remaining()?);
        let result = self.io(|t| t.recv(timeout));
        match &result {
            Ok(data)
                if self.pending.is_some()
                    && (data.first().copied() == self.pending || data == &[0xff]) =>
            {
                self.pending = None;
                self.timeouts = 0;
            }
            Err(Error::Timeout(_)) => {
                if let Some(cmd) = self.pending.take() {
                    self.timeouts += 1;
                    if cmd == xrdap::raw::vendor::CMD_INFO || self.timeouts >= TIMEOUT_LIMIT {
                        self.failed = true;
                        return Err(Error::Io(format!(
                            "XR-DAP TCP response deadline lost; {TCP_HINT}"
                        )));
                    }
                }
            }
            _ => {}
        }
        result
    }
    fn control(&mut self, request: &[u8]) -> xrdap::Result<Option<Vec<u8>>> {
        self.remaining()?;
        let result = self.io(|t| t.control(request));
        if result.is_err() {
            self.failed = true; // control and DAP frames can no longer be paired
        }
        result
    }
    fn describe(&self) -> String {
        self.inner.describe()
    }
    fn set_packet_size(&mut self, size: usize) {
        self.inner.set_packet_size(size);
    }
}

// Until a firmware/board combination has been measured, prefetch is opt-in
// on the daemon. The probe's own advertised credits remain a hard upper bound.
fn depth_limit(value: Option<&str>) -> u8 {
    match value {
        Some("2") => 2,
        Some("3") => 3,
        Some("4") => 4,
        _ => 1,
    }
}

impl XrDap {
    pub(super) fn open_tcp(host: &str) -> Result<Self> {
        let timeout = OpenOptions::default().timeout;
        let inner = TcpTransport::connect(host, timeout)
            .map_err(tcp_error)
            .map_err(driver)?;
        Self::identify_tcp(inner, None)
    }

    pub(super) fn identify_tcp(
        inner: TcpTransport,
        recovery: Option<Weak<Recovery>>,
    ) -> Result<Self> {
        let limit = depth_limit(std::env::var("HALTD_XRDAP_TCP_DEPTH").ok().as_deref());
        Self::identify_pipelined(inner, TransportKind::Tcp, limit, recovery)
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
            "XR-DAP TCP {host} serial={serial}; {}; sampling depth limit={}",
            wifi_summary(status.as_ref()),
            self.pipeline_depth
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
    use xrdap::{dap::Probe, raw::vendor::wifi};

    #[test]
    fn tcp_prefetch_requires_an_explicit_valid_depth() {
        for input in [None, Some(""), Some("0"), Some("5"), Some("bad")] {
            assert_eq!(depth_limit(input), 1);
        }
        for n in 1..=4 {
            assert_eq!(depth_limit(Some(&n.to_string())), n);
        }
    }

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
        let mut link = TcpLink::new(xrdap_sim::Sim::new().link(), None);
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

    #[test]
    fn only_real_consecutive_request_timeouts_retire_the_stream() {
        struct Quiet(bool);
        impl Transport for Quiet {
            fn send(&mut self, _: &[u8]) -> xrdap::Result<()> {
                Ok(())
            }
            fn recv(&mut self, _: Duration) -> xrdap::Result<Vec<u8>> {
                if self.0 {
                    Ok(vec![0x81])
                } else {
                    Err(Error::Timeout("quiet".into()))
                }
            }
            fn describe(&self) -> String {
                "quiet".into()
            }
        }
        let mut link = TcpLink::new(Quiet(false), None);
        link.send(&[0x81]).unwrap();
        for _ in 0..5 {
            assert!(matches!(link.recv(Duration::ZERO), Err(Error::Timeout(_))));
        }
        assert_eq!(link.timeouts, 1);
        link.inner.0 = true;
        link.send(&[0x81]).unwrap();
        link.recv(Duration::ZERO).unwrap();
        assert_eq!(link.timeouts, 0);
        link.inner.0 = false;
        for n in 1..=TIMEOUT_LIMIT {
            link.send(&[0x81]).unwrap();
            let err = driver(link.recv(Duration::ZERO).unwrap_err());
            assert_eq!(
                matches!(err, ProbeError::ProbeNotFound { .. }),
                n == TIMEOUT_LIMIT
            );
        }
        assert!(link.send(&[0x81]).is_err());
    }

    #[test]
    fn replacement_io_is_cancelled_before_sending() {
        let sim = xrdap_sim::Sim::new();
        let budget = std::sync::Arc::new(Recovery::for_transport(TransportKind::Tcp));
        let mut link = TcpLink::new(sim.link(), Some(std::sync::Arc::downgrade(&budget)));
        budget.cancel();
        assert!(link.send(&[0, 1]).is_err());
        assert!(sim.requests().is_empty());
    }
}
