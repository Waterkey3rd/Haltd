//! Unified probe instantiation and enumeration facade across probe backends.

use probe_api::{Probe, ProbeConfig, ProbeDescriptor, ProbeError, ProbeInfo, ProbeKind, Result};
use probe_jlink::{JLink, JLinkOptions};

fn parse_jlink_serial(selector: Option<&str>) -> Result<Option<u32>> {
    let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u32>()
        .map(Some)
        .map_err(|_| ProbeError::ProbeNotFound {
            selector: Some(raw.to_owned()),
            detail: format!("J-Link selector must be a numeric USB serial number, got {raw:?}"),
        })
}

/// Open a debug probe matching [`ProbeConfig`].
pub fn open_probe(cfg: &ProbeConfig) -> Result<Box<dyn Probe>> {
    match cfg.kind {
        ProbeKind::Auto | ProbeKind::JLink => {
            let serial = parse_jlink_serial(cfg.selector.as_deref())?;
            let probe = JLink::open(&JLinkOptions {
                dll: cfg.dll.clone(),
                serial,
                log_file: cfg.log_file.clone(),
            })?;
            Ok(Box::new(probe))
        }
        ProbeKind::ProbeRs => Err(ProbeError::Unsupported(
            "probe-rs backend is planned for 0.10 and not yet enabled in this build".to_owned(),
        )),
        ProbeKind::XrDap => Err(ProbeError::Unsupported(
            "xrdap backend is planned for 0.10 and not yet enabled in this build".to_owned(),
        )),
        ProbeKind::Mock => Err(ProbeError::Unsupported(
            "mock probe backend is only available in tests".to_owned(),
        )),
    }
}

/// Convert connected [`ProbeInfo`] into a [`ProbeDescriptor`].
pub fn descriptor_from_info(info: &ProbeInfo) -> ProbeDescriptor {
    ProbeDescriptor {
        kind: info.kind,
        transport: info.transport,
        product: info.product.clone(),
        selector: info.serial.clone().unwrap_or_default(),
        serial: info.serial.clone(),
    }
}

/// Enumerate attached probes without disrupting active sessions.
///
/// Multi-backend USB/serial/mDNS enumeration lands in 0.10.
pub fn enumerate_probes() -> Vec<ProbeDescriptor> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::TransportKind;

    #[test]
    fn open_probe_reports_unsupported_for_unimplemented_backends() {
        for kind in [ProbeKind::ProbeRs, ProbeKind::XrDap, ProbeKind::Mock] {
            let err = match open_probe(&ProbeConfig {
                kind,
                ..ProbeConfig::default()
            }) {
                Ok(_) => panic!("expected error for {kind}"),
                Err(err) => err,
            };
            assert!(
                matches!(err, ProbeError::Unsupported(_)),
                "unexpected error for {kind}: {err}"
            );
        }
    }

    #[test]
    fn parse_jlink_serial_accepts_numeric_and_rejects_non_numeric_selectors() {
        assert_eq!(parse_jlink_serial(None).unwrap(), None);
        assert_eq!(parse_jlink_serial(Some("   ")).unwrap(), None);
        assert_eq!(
            parse_jlink_serial(Some(" 69402581 ")).unwrap(),
            Some(69402581)
        );

        let err = match open_probe(&ProbeConfig {
            kind: ProbeKind::JLink,
            selector: Some("xrdap-1a2b.local".to_owned()),
            ..ProbeConfig::default()
        }) {
            Ok(_) => panic!("expected invalid selector error"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ProbeError::ProbeNotFound {
                selector: Some(ref s),
                ..
            } if s == "xrdap-1a2b.local"
        ));
    }

    #[test]
    fn descriptor_from_info_preserves_kind_transport_and_serial() {
        let info = ProbeInfo {
            kind: ProbeKind::JLink,
            transport: TransportKind::Usb,
            product: "J-Link V9".to_owned(),
            serial: Some("69402581".to_owned()),
            ..ProbeInfo::default()
        };
        assert_eq!(
            descriptor_from_info(&info),
            ProbeDescriptor {
                kind: ProbeKind::JLink,
                transport: TransportKind::Usb,
                product: "J-Link V9".to_owned(),
                selector: "69402581".to_owned(),
                serial: Some("69402581".to_owned()),
            }
        );
        assert!(enumerate_probes().is_empty());
    }
}
