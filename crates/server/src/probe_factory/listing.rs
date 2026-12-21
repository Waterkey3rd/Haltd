//! Presentation only. Auto and open continue to use the passive USB inventory.
use super::enumerate_probes;
use probe_api::{ProbeDescriptor, Result};
use serde::Serialize;
use std::time::Duration;

#[derive(Serialize)]
pub struct ListedProbe {
    #[serde(flatten)]
    pub probe: ProbeDescriptor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous: bool,
}

#[derive(Serialize)]
pub struct ProbeList {
    pub probes: Vec<ListedProbe>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[cfg(feature = "xrdap")]
use probe_xrdap::discover_lan;

#[cfg(not(feature = "xrdap"))]
fn discover_lan(_: Duration) -> Result<Vec<(String, ProbeDescriptor)>> {
    Err(super::unavailable(probe_api::ProbeKind::XrDap))
}

/// Both the CLI and RPC opt in explicitly. A timeout alone never enables LAN.
pub fn list_probes(
    include_lan: bool,
    timeout_ms: Option<u64>,
) -> std::result::Result<ProbeList, &'static str> {
    list_with(include_lan, timeout_ms, enumerate_probes, discover_lan)
}

fn list_with(
    include_lan: bool,
    timeout_ms: Option<u64>,
    local: impl FnOnce() -> Vec<ProbeDescriptor>,
    browse: impl FnOnce(Duration) -> Result<Vec<(String, ProbeDescriptor)>>,
) -> std::result::Result<ProbeList, &'static str> {
    let ms = timeout_ms.unwrap_or(1500);
    if !(200..=5000).contains(&ms) {
        return Err("LAN timeout must be between 200 and 5000 ms");
    }
    let mut list = ProbeList {
        probes: local()
            .into_iter()
            .map(|probe| ListedProbe {
                probe,
                address: None,
                ambiguous: false,
            })
            .collect(),
        warnings: Vec::new(),
    };
    if !include_lan {
        return Ok(list);
    }
    let mut remote = match browse(Duration::from_millis(ms)) {
        Ok(probes) => probes,
        Err(e) => {
            list.warnings
                .push(format!("XR-DAP LAN discovery failed: {e}"));
            return Ok(list);
        }
    };
    // Sort the network tail only. A named selector may have several addresses;
    // anonymous probes already have distinct tcp:<ip:port> selectors.
    remote.sort_by(|(a, p), (b, q)| (&p.selector, a).cmp(&(&q.selector, b)));
    remote.dedup_by(|(a, p), (b, q)| a == b && p.selector == q.selector);
    for group in remote.chunk_by(|(_, p), (_, q)| p.selector == q.selector) {
        let ambiguous = group.len() > 1;
        if ambiguous {
            list.warnings.push(format!(
                "ambiguous XR-DAP selector {}: multiple LAN addresses; verify the probe before selecting an address",
                group[0].1.selector
            ));
        }
        for (address, probe) in group {
            list.probes.push(ListedProbe {
                probe: probe.clone(),
                address: Some(address.clone()),
                ambiguous,
            });
        }
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::{ProbeError, ProbeKind, TransportKind};
    use serde_json::json;

    fn usb() -> Vec<ProbeDescriptor> {
        vec![ProbeDescriptor {
            kind: ProbeKind::XrDap,
            transport: TransportKind::Usb,
            product: "XR-DAP".into(),
            selector: "usb:abc".into(),
            serial: Some("abc".into()),
            vid: None,
            pid: None,
            busy: None,
            permission_denied: false,
        }]
    }

    #[test]
    fn local_shape_unchanged_and_timeout_alone_does_not_browse() {
        for timeout in [None, Some(200), Some(5000)] {
            let list =
                list_with(false, timeout, usb, |_| panic!("unexpected LAN traffic")).unwrap();
            assert_eq!(json!(list), json!({"probes":usb()}));
        }
        for ms in [199, 5001, u64::MAX] {
            assert!(list_with(true, Some(ms), || panic!(), |_| panic!()).is_err());
        }
    }

    #[test]
    fn usb_first_preserve_distinct_lan_addresses_and_flag_conflicts() {
        let list = list_with(true, None, usb, |timeout| {
            assert_eq!(timeout, Duration::from_millis(1500));
            let lan = |n, named| {
                let host = format!("192.0.2.{n}:3241");
                let mut p = usb().pop().unwrap();
                p.transport = TransportKind::Tcp;
                if named {
                    p.selector = "mdns:abc".into();
                } else {
                    p.selector = format!("tcp:{host}");
                    p.serial = None;
                }
                (host, p)
            };
            Ok(vec![
                lan(2, true),
                lan(3, false),
                lan(1, true),
                lan(2, true),
                lan(4, false),
            ])
        })
        .unwrap();
        assert_eq!(list.probes.len(), 5);
        assert_eq!(list.probes[0].probe.selector, "usb:abc");
        assert_eq!(list.warnings.len(), 1);
        let rows = json!(list.probes);
        assert_eq!(rows[1]["address"], "192.0.2.1:3241");
        assert_eq!(rows[2]["address"], "192.0.2.2:3241");
        for i in [1, 2] {
            assert_eq!(rows[i]["ambiguous"], true);
            assert_eq!(rows[i]["selector"], "mdns:abc");
        }
        assert_eq!(rows[3]["selector"], "tcp:192.0.2.3:3241");
        assert_eq!(rows[4]["selector"], "tcp:192.0.2.4:3241");
        assert!(!list.probes[3].ambiguous);
    }

    #[test]
    fn scan_failure_is_not_a_local_inventory_failure() {
        let list = list_with(true, Some(250), usb, |timeout| {
            assert_eq!(timeout, Duration::from_millis(250));
            Err(ProbeError::Other("mDNS unavailable".into()))
        })
        .unwrap();
        assert_eq!(json!(list.probes), json!(usb()));
        assert!(list.warnings[0].contains("mDNS unavailable"));
    }
}
