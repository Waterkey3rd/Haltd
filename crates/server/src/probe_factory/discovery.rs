//! One passive scan. Lister includes the J-Link USB driver: use its device
//! descriptors, never its open path, for probes owned by the native DLL.
use probe_api::{
    ProbeConfig, ProbeDescriptor, ProbeError, ProbeInfo, ProbeKind, Result, TransportKind,
};
use probe_rs::probe::{
    blackmagic::BlackMagicProbeFactory,
    jlink::JLinkFactory,
    list::{Accessibility, Lister, ProbeListItem},
    sifliuart::SifliUartFactory,
    DebugProbeSelector,
};

pub fn enumerate_probes() -> Vec<ProbeDescriptor> {
    inventory(Lister::new().list_all_with_access())
}

fn rank(kind: ProbeKind) -> u8 {
    match kind {
        ProbeKind::JLink => 0,
        ProbeKind::XrDap => 1,
        ProbeKind::ProbeRs => 2,
        _ => 3,
    }
}

fn describe(item: ProbeListItem) -> ProbeDescriptor {
    let info = item.info;
    let (vid, pid) = (info.vendor_id, info.product_id);
    let kind = if (vid, pid) == (0x1d50, 0x6199)
        || info.identifier.to_ascii_uppercase().contains("XR-DAP")
    {
        ProbeKind::XrDap
    } else if info.is_probe_type::<JLinkFactory>() {
        ProbeKind::JLink
    } else {
        ProbeKind::ProbeRs
    };
    let transport = if info.is_probe_type::<BlackMagicProbeFactory>()
        || info.is_probe_type::<SifliUartFactory>()
    {
        TransportKind::Serial
    } else {
        TransportKind::Usb
    };
    let mut serial = info
        .serial_number
        .filter(|s| !s.trim().trim_matches('0').is_empty());
    if kind == ProbeKind::JLink {
        // SEGGER USB strings can be zero padded. The DLL takes a non-zero u32.
        serial = serial
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&sn| sn != 0)
            .map(|sn| sn.to_string());
    }
    let selector = if kind == ProbeKind::JLink {
        serial.clone().unwrap_or_default()
    } else {
        let id = format!("{vid:04x}:{pid:04x}");
        match &serial {
            Some(sn) => format!("{id}:{sn}"),
            None => id,
        }
    };
    ProbeDescriptor {
        kind,
        transport,
        product: info.identifier,
        selector,
        serial,
        vid: Some(vid),
        pid: Some(pid),
        busy: None,
        permission_denied: item.accessibility == Accessibility::PermissionDenied,
    }
}

fn inventory(items: Vec<ProbeListItem>) -> Vec<ProbeDescriptor> {
    let mut entries: Vec<_> = items
        .into_iter()
        .map(|item| (item.info.interface, describe(item)))
        .collect();
    entries.sort_by(|(_, a), (_, b)| (rank(a.kind), &a.selector).cmp(&(rank(b.kind), &b.selector)));
    let mut probes: Vec<(Option<u8>, ProbeDescriptor)> = Vec::new();
    for (interface, p) in entries {
        // Collapse alternate drivers/interfaces only. Two identical reports
        // from one interface may be two cloned units with the same serial.
        let duplicate = probes.iter().any(|(iface, other)| {
            (*iface != interface || other.kind != p.kind) && same_unit(other, &p)
        });
        if duplicate {
            continue;
        }
        probes.push((interface, p));
    }
    probes.into_iter().map(|(_, p)| p).collect()
}

fn same_unit(preferred: &ProbeDescriptor, other: &ProbeDescriptor) -> bool {
    let Some(serial) = other.serial.as_deref() else {
        return false;
    };
    preferred.vid == other.vid
        && preferred.pid == other.pid
        && preferred.transport == other.transport
        && (preferred.serial == other.serial
            || (preferred.kind == ProbeKind::JLink && matches_selector(preferred, serial)))
}

fn matches_selector(p: &ProbeDescriptor, raw: &str) -> bool {
    if p.kind == ProbeKind::JLink {
        return raw
            .parse::<u32>()
            .is_ok_and(|sn| p.selector == sn.to_string());
    }
    if p.serial.as_deref() == Some(raw) {
        return true;
    }
    raw.parse::<DebugProbeSelector>().is_ok_and(|id| {
        id.interface.is_none()
            && p.vid == Some(id.vendor_id)
            && p.pid == Some(id.product_id)
            && (id.serial_number.is_none() || id.serial_number == p.serial)
    })
}

pub(super) fn select(cfg: &ProbeConfig, probes: Vec<ProbeDescriptor>) -> Result<ProbeDescriptor> {
    let selector = cfg
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut matches: Vec<_> = probes
        .into_iter()
        .filter(|p| {
            (cfg.kind == ProbeKind::Auto || cfg.kind == p.kind)
                && (cfg.dll.is_none() || p.kind == ProbeKind::JLink)
                && selector.is_none_or(|raw| matches_selector(p, raw))
        })
        .collect();
    let failure = |detail| ProbeError::ProbeNotFound {
        selector: cfg.selector.clone(),
        detail,
    };
    let Some(best) = matches.iter().map(|p| rank(p.kind)).min() else {
        return Err(failure(format!("no matching local {} probe", cfg.kind)));
    };
    matches.retain(|p| rank(p.kind) == best);
    if matches.len() != 1 {
        let choices: Vec<_> = matches
            .iter()
            .map(|p| {
                if p.selector.is_empty() {
                    "unknown serial (disconnect other probes)".to_owned()
                } else {
                    format!("--probe {} --serial {}", p.kind, p.selector)
                }
            })
            .collect();
        return Err(failure(format!("ambiguous probe: {}", choices.join(", "))));
    }
    let p = matches.remove(0);
    if p.busy == Some(true) {
        return Err(ProbeError::ProbeBusy { detail: p.selector });
    }
    if p.permission_denied {
        return Err(ProbeError::PermissionDenied {
            detail: format!("{} {}", p.kind, p.selector),
        });
    }
    Ok(p)
}

pub(super) fn verify(expected: &ProbeDescriptor, actual: &ProbeInfo) -> Result<()> {
    if expected.kind != actual.kind
        || expected.transport != actual.transport
        || (expected.serial.is_some() && expected.serial != actual.serial)
    {
        return Err(ProbeError::ProbeNotFound {
            selector: Some(expected.selector.clone()),
            detail: format!(
                "identity changed while opening: got {} {:?} {:?}",
                actual.kind, actual.transport, actual.serial
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_rs::probe::{cmsisdap::CmsisDapFactory, DebugProbeInfo};

    fn usb(vid: u16, pid: u16, serial: Option<&str>) -> ProbeListItem {
        ProbeListItem::accessible(DebugProbeInfo::new(
            "same product",
            vid,
            pid,
            serial.map(str::to_owned),
            &CmsisDapFactory,
            Some(0),
            false,
        ))
    }

    fn jlink(sn: &str) -> ProbeListItem {
        ProbeListItem::accessible(DebugProbeInfo::new(
            "J-Link",
            0x1366,
            0x0101,
            Some(sn.into()),
            &JLinkFactory,
            None,
            false,
        ))
    }

    fn config(kind: ProbeKind, selector: &str) -> ProbeConfig {
        ProbeConfig {
            kind,
            selector: Some(selector.into()),
            ..Default::default()
        }
    }

    #[test]
    fn only_alternate_views_of_an_identified_device_are_merged() {
        let first = usb(1, 2, Some("abc"));
        let mut second = first.clone();
        second.info.interface = Some(1);
        let devices = inventory(vec![
            first,
            second,
            usb(2, 2, Some("abc")),
            usb(1, 2, None),
            usb(1, 2, None),
        ]);
        assert_eq!(devices.len(), 4);
        let err = select(&ProbeConfig::default(), devices).unwrap_err();
        assert!(err.to_string().contains("ambiguous"));
        let clones = inventory(vec![jlink("0012"), jlink("12")]);
        assert!(select(&config(ProbeKind::JLink, "12"), clones).is_err());
    }

    #[test]
    fn native_and_generic_views_prefer_the_native_driver() {
        let devices = inventory(vec![usb(0x1366, 0x0101, Some("000123")), jlink("000123")]);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].kind, ProbeKind::JLink);
        assert_eq!(devices[0].selector, "123");
        assert_eq!(
            serde_json::to_value(&devices[0]).unwrap()["busy"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn auto_uses_local_order_and_reports_all_equal_rank_selectors() {
        let mut devices = inventory(vec![usb(1, 2, Some("abc")), jlink("000123"), jlink("913")]);
        let message = select(&ProbeConfig::default(), devices.clone())
            .unwrap_err()
            .to_string();
        assert!(message.contains("--serial 123") && message.contains("--serial 913"));
        assert!(!message.contains("abc"));
        let chosen = select(&config(ProbeKind::Auto, "000913"), devices.clone()).unwrap();
        assert_eq!(chosen.serial.as_deref(), Some("913"));
        devices.remove(0);
        assert_eq!(
            select(&ProbeConfig::default(), devices).unwrap().kind,
            ProbeKind::JLink
        );
    }

    #[test]
    fn generic_selection_is_exact_and_obeys_dll_constraint() {
        let devices = inventory(vec![usb(0x123, 0xab, Some("ABC")), jlink("12")]);
        for selector in ["0123:00AB:ABC", "ABC", "123:ab"] {
            let mut cfg = config(ProbeKind::Auto, selector);
            assert_eq!(
                select(&cfg, devices.clone()).unwrap().kind,
                ProbeKind::ProbeRs
            );
            cfg.dll = Some("some.dll".into());
            assert!(select(&cfg, devices.clone()).is_err());
        }
        for selector in ["abc", "0123:00ab:abc", "0123:00ab:", "12", "bad"] {
            assert!(select(&config(ProbeKind::ProbeRs, selector), devices.clone()).is_err());
        }
    }

    #[test]
    fn reserved_xrdap_is_not_a_generic_probe_even_with_a_cmsis_interface() {
        let devices = inventory(vec![usb(0x1d50, 0x6199, Some("x")), usb(3, 4, Some("y"))]);
        assert!(select(&config(ProbeKind::ProbeRs, "x"), devices.clone()).is_err());
        assert_eq!(
            select(&ProbeConfig::default(), devices).unwrap().kind,
            ProbeKind::XrDap
        );
    }

    #[test]
    fn inaccessible_or_busy_probe_does_not_redirect_to_another_board() {
        let mut devices = inventory(vec![jlink("123"), usb(3, 4, Some("y"))]);
        devices[0].busy = Some(true);
        assert!(matches!(
            select(&ProbeConfig::default(), devices.clone()),
            Err(ProbeError::ProbeBusy { .. })
        ));
        devices[0].busy = None;
        devices[0].permission_denied = true;
        assert!(matches!(
            select(&config(ProbeKind::JLink, "123"), devices),
            Err(ProbeError::PermissionDenied { .. })
        ));
    }

    #[test]
    fn reject_replacement_between_scan_and_open() {
        let expected = describe(jlink("123"));
        let mut actual = ProbeInfo {
            kind: ProbeKind::JLink,
            transport: TransportKind::Usb,
            serial: Some("123".into()),
            ..Default::default()
        };
        verify(&expected, &actual).unwrap();
        actual.serial = Some("321".into());
        assert!(verify(&expected, &actual).is_err());
        actual.serial = None;
        assert!(verify(&expected, &actual).is_err());
        actual.serial = Some("123".into());
        actual.transport = TransportKind::Tcp;
        assert!(verify(&expected, &actual).is_err());
        actual.transport = TransportKind::Usb;
        actual.kind = ProbeKind::ProbeRs;
        assert!(verify(&expected, &actual).is_err());
    }

    #[test]
    fn missing_dll_fails_before_open() {
        let options = probe_jlink::JLinkOptions {
            dll: Some("/missing/haltd-test/libjlinkarm.so".into()),
            ..Default::default()
        };
        assert!(matches!(
            probe_jlink::JLink::prepare(options),
            Err(ProbeError::LibraryLoad { .. })
        ));
    }
}
