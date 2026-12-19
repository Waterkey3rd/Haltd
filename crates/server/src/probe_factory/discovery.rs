//! One passive scan. Lister includes the J-Link USB driver: use its device
//! descriptors, never its open path, for probes owned by the native DLL.
use probe_api::{ProbeConfig, ProbeDescriptor, ProbeError, ProbeInfo, ProbeKind, Result};
use probe_probers::{matches_selector, Candidate};

pub fn enumerate_probes() -> Vec<ProbeDescriptor> {
    inventory(probe_probers::list())
        .into_iter()
        .map(Candidate::into_descriptor)
        .collect()
}

pub(super) fn choose(cfg: &ProbeConfig) -> Result<Candidate> {
    select(cfg, inventory(probe_probers::list()))
}

fn rank(kind: ProbeKind) -> u8 {
    match kind {
        ProbeKind::JLink => 0,
        ProbeKind::XrDap => 1,
        ProbeKind::ProbeRs => 2,
        _ => 3,
    }
}

fn inventory(mut entries: Vec<Candidate>) -> Vec<Candidate> {
    entries.sort_by(|a, b| {
        let (a, b) = (a.descriptor(), b.descriptor());
        (rank(a.kind), &a.selector).cmp(&(rank(b.kind), &b.selector))
    });
    let mut probes: Vec<Candidate> = Vec::new();
    for entry in entries {
        let p = entry.descriptor();
        // Two identical reports from the same driver/interface may be clones.
        let duplicate = probes.iter().any(|other| {
            (other.interface() != entry.interface() || other.descriptor().kind != p.kind)
                && same_unit(other.descriptor(), p)
        });
        if !duplicate {
            probes.push(entry);
        }
    }
    probes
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

fn select(cfg: &ProbeConfig, probes: Vec<Candidate>) -> Result<Candidate> {
    let selector = cfg
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut matches: Vec<_> = probes
        .into_iter()
        .filter(|candidate| {
            let p = candidate.descriptor();
            (cfg.kind == ProbeKind::Auto || cfg.kind == p.kind)
                && (cfg.dll.is_none() || p.kind == ProbeKind::JLink)
                && selector.is_none_or(|raw| matches_selector(p, raw))
        })
        .collect();
    let failure = |detail| ProbeError::ProbeNotFound {
        selector: cfg.selector.clone(),
        detail,
    };
    let Some(best) = matches.iter().map(|p| rank(p.descriptor().kind)).min() else {
        return Err(failure(format!("no matching local {} probe", cfg.kind)));
    };
    matches.retain(|p| rank(p.descriptor().kind) == best);
    if matches.len() != 1 {
        let choices: Vec<_> = matches
            .iter()
            .map(|c| {
                let p = c.descriptor();
                if p.selector.is_empty() {
                    "unknown serial (disconnect other probes)".to_owned()
                } else {
                    format!("--probe {} --serial {}", p.kind, p.selector)
                }
            })
            .collect();
        return Err(failure(format!("ambiguous probe: {}", choices.join(", "))));
    }
    let candidate = matches.remove(0);
    check_access(candidate.descriptor())?;
    Ok(candidate)
}

fn check_access(p: &ProbeDescriptor) -> Result<()> {
    if p.busy == Some(true) {
        return Err(ProbeError::ProbeBusy {
            detail: p.selector.clone(),
        });
    }
    if p.permission_denied {
        return Err(ProbeError::PermissionDenied {
            detail: format!("{} {}", p.kind, p.selector),
        });
    }
    Ok(())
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
    use probe_api::TransportKind;
    use probe_rs::probe::{
        cmsisdap::CmsisDapFactory, jlink::JLinkFactory, list::ProbeListItem, DebugProbeInfo,
    };

    fn inventory(items: Vec<ProbeListItem>) -> Vec<Candidate> {
        super::inventory(items.into_iter().map(Candidate::from).collect())
    }
    fn select(cfg: &ProbeConfig, probes: Vec<Candidate>) -> Result<ProbeDescriptor> {
        super::select(cfg, probes).map(Candidate::into_descriptor)
    }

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
        assert_eq!(devices[0].descriptor().kind, ProbeKind::JLink);
        assert_eq!(devices[0].descriptor().selector, "123");
        assert_eq!(
            serde_json::to_value(devices[0].descriptor()).unwrap()["busy"],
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
        let xr = select(&config(ProbeKind::Auto, "usb:x"), devices.clone()).unwrap();
        assert_eq!(xr.kind, ProbeKind::XrDap);
        assert_eq!(xr.selector, "usb:x");
        assert!(
            matches!(crate::probe_factory::xr::usb(xr,None),Err(ProbeError::Unsupported(s)) if s.contains("daemon-only"))
        );
        assert!(select(&config(ProbeKind::XrDap, "usb:y"), devices.clone()).is_err());
        assert_eq!(
            select(&ProbeConfig::default(), devices).unwrap().kind,
            ProbeKind::XrDap
        );
    }

    #[test]
    fn inaccessible_or_busy_probe_does_not_redirect_to_another_board() {
        let mut denied = jlink("123");
        denied.accessibility = probe_rs::probe::list::Accessibility::PermissionDenied;
        let devices = inventory(vec![denied, usb(3, 4, Some("y"))]);
        let mut busy = devices[0].descriptor().clone();
        busy.busy = Some(true);
        assert!(matches!(
            check_access(&busy),
            Err(ProbeError::ProbeBusy { .. })
        ));

        assert!(matches!(
            select(&config(ProbeKind::JLink, "123"), devices),
            Err(ProbeError::PermissionDenied { .. })
        ));
    }

    #[test]
    fn reject_replacement_between_scan_and_open() {
        let expected = Candidate::from(jlink("123")).into_descriptor();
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
