//! Explicit serial and network endpoints never enter the local USB selection
//! algorithm. Passive USB candidates, including Auto, pass through the same gate.
use super::{DaemonRequest, Opener, NO_XR_FLASH};
use probe_api::{ProbeConfig, ProbeDescriptor, ProbeError, ProbeKind, Result, TransportKind};

fn authorize(daemon: Option<&DaemonRequest<'_>>, transport: TransportKind) -> Result<()> {
    let request = daemon.ok_or_else(|| {
        ProbeError::Unsupported(
            "XR-DAP is daemon-only; start 'haltd serve --ensure' and attach through DAP first"
                .into(),
        )
    })?;
    #[cfg(feature = "xrdap")]
    let allowed = probe_xrdap::supports_flash_transport(transport)
        && probe_xrdap::supports_flash_target(request.connect);
    #[cfg(not(feature = "xrdap"))]
    let allowed = {
        let _ = transport;
        false
    };
    if request.download && !allowed {
        return Err(ProbeError::Unsupported(NO_XR_FLASH.into()));
    }
    #[cfg(feature = "xrdap")]
    {
        probe_xrdap::validate(request.connect)?;
        Ok(())
    }
    #[cfg(not(feature = "xrdap"))]
    Err(super::unavailable(ProbeKind::XrDap))
}

fn bare_network_selector(raw: &str) -> bool {
    if raw.parse::<std::net::IpAddr>().is_ok() || raw.parse::<std::net::SocketAddr>().is_ok() {
        return true;
    }
    let host = match raw.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        Some(_) => return false,
        None => raw,
    };
    host.trim_end_matches('.')
        .to_ascii_lowercase()
        .ends_with(".local")
}

pub(super) fn explicit(
    cfg: &ProbeConfig,
    daemon: Option<&DaemonRequest<'_>>,
) -> Result<Option<Opener>> {
    let raw = cfg.selector.as_deref().unwrap_or_default().trim();
    let (prefix, endpoint) = raw.split_once(':').unwrap_or_default();
    let typed = matches!(prefix, "tcp" | "serial" | "mdns" | "usb");
    if cfg.kind != ProbeKind::XrDap && !(cfg.kind == ProbeKind::Auto && typed) {
        return Ok(None);
    }
    if !typed && cfg.kind == ProbeKind::XrDap && bare_network_selector(raw) {
        return Err(ProbeError::Unsupported(
            "XR-DAP network selector requires a prefix; use tcp:<host> or mdns:<serial>".into(),
        ));
    }
    let transport = match prefix {
        "tcp" | "mdns" => TransportKind::Tcp,
        "serial" => TransportKind::Serial,
        _ => TransportKind::Usb,
    };
    authorize(daemon, transport)?;
    if typed && (endpoint.trim().is_empty() || endpoint != endpoint.trim()) {
        return Err(ProbeError::Unsupported("invalid XR-DAP endpoint".into()));
    }
    if transport == TransportKind::Usb {
        return Ok(None); // resolve USB serial and ambiguity passively
    }
    let download = daemon.is_some_and(|d| d.download);
    let pin = cfg
        .expected_serial
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let serial = match prefix {
        "mdns" if pin.is_some_and(|s| s != endpoint) => {
            return Err(ProbeError::Unsupported(
                "XR-DAP mDNS serial conflicts with probe.expectedSerial".into(),
            ));
        }
        "mdns" => Some(endpoint.to_owned()),
        "tcp" if download && pin.is_none() => {
            return Err(ProbeError::Unsupported(NO_XR_FLASH.into()))
        }
        "tcp" => pin.map(str::to_owned),
        _ => None,
    };
    let selected = ProbeDescriptor {
        kind: ProbeKind::XrDap,
        transport,
        selector: raw.into(),
        serial,
        product: "XR-DAP".into(),
        vid: None,
        pid: None,
        busy: None,
        permission_denied: false,
    };
    prepare(selected, download).map(Some)
}

pub(super) fn usb(selected: ProbeDescriptor, daemon: Option<&DaemonRequest<'_>>) -> Result<Opener> {
    authorize(daemon, TransportKind::Usb)?;
    selected
        .serial
        .as_ref()
        .ok_or_else(|| ProbeError::ProbeNotFound {
            selector: None,
            detail: "XR-DAP USB needs an unambiguous serial number".into(),
        })?;
    prepare(selected, daemon.is_some_and(|d| d.download))
}

#[cfg(not(feature = "xrdap"))]
fn prepare(_: ProbeDescriptor, _: bool) -> Result<Opener> {
    Err(super::unavailable(ProbeKind::XrDap))
}

#[cfg(feature = "xrdap")]
fn prepare(selected: ProbeDescriptor, download: bool) -> Result<Opener> {
    let endpoint = probe_xrdap::PreparedEndpoint::prepare(&selected)?;
    Ok(Box::new(move || {
        use probe_api::Probe;
        let probe = endpoint.open()?;
        super::discovery::verify(&selected, &probe.info())?;
        if download && !probe.flash_transport_verified() {
            return Err(ProbeError::Unsupported(NO_XR_FLASH.into()));
        }
        Ok(Box::new(probe))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::ConnectCfg;

    fn request(cfg: &ConnectCfg, download: bool) -> DaemonRequest<'_> {
        DaemonRequest {
            connect: cfg,
            switching: false,
            download,
        }
    }

    #[test]
    fn bare_network_addresses_are_not_usb_serials() {
        let target = ConnectCfg::default();
        for raw in [
            "192.0.2.1",
            "192.0.2.1:3241",
            "xrdap-1a2b.local",
            "probe.LOCAL.:4000",
            "::1",
            "[::1]:3241",
        ] {
            let cfg = ProbeConfig {
                kind: ProbeKind::XrDap,
                selector: Some(raw.into()),
                ..Default::default()
            };
            assert!(matches!(explicit(&cfg, Some(&request(&target, true))),
                Err(ProbeError::Unsupported(s)) if s.contains("use tcp:<host> or mdns:<serial>")));
            assert!(matches!(
                explicit(
                    &ProbeConfig {
                        kind: ProbeKind::Auto,
                        ..cfg
                    },
                    None
                ),
                Ok(None)
            ));
        }
        for raw in ["XRobot-XRDAP-ABC", "12345678", "usb:probe.local"] {
            let cfg = ProbeConfig {
                kind: ProbeKind::XrDap,
                selector: Some(raw.into()),
                ..Default::default()
            };
            let answer = explicit(&cfg, Some(&request(&target, false)));
            #[cfg(feature = "xrdap")]
            assert!(matches!(answer, Ok(None)));
            #[cfg(not(feature = "xrdap"))]
            assert!(matches!(answer, Err(ProbeError::Unsupported(s)) if s.contains("not enabled")));
        }
    }

    #[test]
    fn standalone_and_flash_never_open_an_endpoint() {
        let target = ConnectCfg::default();
        let bad_target = ConnectCfg {
            device: "STM32F103".into(),
            ..Default::default()
        };
        for prefix in ["usb:test", "serial:COM7", "tcp:192.0.2.1", "mdns:test"] {
            for kind in [ProbeKind::Auto, ProbeKind::XrDap] {
                let cfg = ProbeConfig {
                    kind,
                    selector: Some(prefix.into()),
                    ..Default::default()
                };
                assert!(
                    matches!(explicit(&cfg, None), Err(ProbeError::Unsupported(s)) if s.contains("haltd serve"))
                );
                if prefix.starts_with("usb:") {
                    // Valid Cortex-M targets on USB pass preflight and defer to passive USB selection.
                    #[cfg(feature = "xrdap")]
                    assert!(matches!(
                        explicit(&cfg, Some(&request(&target, true))),
                        Ok(None)
                    ));
                    assert!(
                        matches!(explicit(&cfg, Some(&request(&bad_target, true))), Err(ProbeError::Unsupported(s)) if s == NO_XR_FLASH)
                    );
                } else if prefix.starts_with("mdns:") {
                    // Check eligibility without browsing the LAN in a unit test.
                    #[cfg(feature = "xrdap")]
                    authorize(Some(&request(&target, true)), TransportKind::Tcp).unwrap();
                    assert!(
                        matches!(explicit(&cfg, Some(&request(&bad_target, true))), Err(ProbeError::Unsupported(s)) if s == NO_XR_FLASH)
                    );
                } else {
                    assert!(
                        matches!(explicit(&cfg, Some(&request(&target, true))), Err(ProbeError::Unsupported(s)) if s == NO_XR_FLASH)
                    );
                }
            }
        }
    }

    #[cfg(feature = "xrdap")]
    #[test]
    fn direct_tcp_download_needs_an_explicit_serial_before_open() {
        let target = ConnectCfg {
            device: "STM32F407VG".into(),
            ..Default::default()
        };
        let daemon = request(&target, true);
        let mut cfg = ProbeConfig {
            kind: ProbeKind::XrDap,
            selector: Some("tcp:192.0.2.1".into()),
            ..Default::default()
        };
        for pin in [None, Some("  ".into())] {
            cfg.expected_serial = pin;
            assert!(
                matches!(explicit(&cfg, Some(&daemon)), Err(ProbeError::Unsupported(s)) if s.contains("expectedSerial"))
            );
        }
        cfg.expected_serial = Some("verified".into());
        assert!(matches!(explicit(&cfg, Some(&daemon)), Ok(Some(_))));
        cfg.selector = Some("mdns:other".into());
        assert!(
            matches!(explicit(&cfg, Some(&daemon)), Err(ProbeError::Unsupported(s)) if s.contains("conflicts"))
        );
        cfg.selector = Some("serial:COM7".into());
        assert!(explicit(&cfg, Some(&daemon)).is_err());
    }

    #[test]
    fn endpoint_preflight_does_not_connect_or_fall_back() {
        let target = ConnectCfg {
            device: "STM32F103C8".into(),
            ..Default::default()
        };
        let daemon = request(&target, false);
        for selector in ["serial:COM7", "tcp:192.0.2.1:3241"] {
            let mut cfg = ProbeConfig {
                kind: ProbeKind::XrDap,
                selector: Some(selector.into()),
                ..Default::default()
            };
            let prepared = explicit(&cfg, Some(&daemon));
            #[cfg(feature = "xrdap")]
            assert!(matches!(prepared, Ok(Some(_))));
            #[cfg(not(feature = "xrdap"))]
            assert!(matches!(prepared, Err(ProbeError::Unsupported(_))));
            cfg.selector = Some("tcp:".into());
            assert!(explicit(&cfg, Some(&daemon)).is_err());
        }
    }
}
