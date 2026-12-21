//! Resolve before releasing an existing session; acquire the lease only at open.
//! A resolved mDNS address is not the selector or proof of the probe identity.
use super::{driver, reserve, XrDap};
use probe_api::{ProbeDescriptor, ProbeError, ProbeKind, Result, TransportKind};
use std::{fs::File, path::Path, time::Duration};
use xrdap::{
    addr::{Addr, Spec},
    discover::Found,
    open::{open, OpenOptions},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Endpoint {
    Usb(String),
    Tcp {
        host: String,
        expected_serial: Option<String>,
    },
    Mdns {
        serial: String,
        host: String,
    },
    Serial(String),
}

/// Browse XR-DAP advertisements without opening a probe. Keep the advertised
/// address next to the stable selector so callers can report ambiguous serials.
pub fn discover_lan(timeout: Duration) -> Result<Vec<(String, ProbeDescriptor)>> {
    let found = xrdap::discover::mdns(timeout).map_err(driver)?;
    Ok(found.into_iter().filter_map(lan_descriptor).collect())
}

fn lan_descriptor(found: Found) -> Option<(String, ProbeDescriptor)> {
    let Addr::Tcp { host } = found.addr else {
        return None;
    };
    let serial = found
        .serial
        .filter(|s| !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control));
    let selector = match &serial {
        Some(sn) => format!("mdns:{sn}"),
        None => format!("tcp:{host}"),
    };
    let probe = ProbeDescriptor {
        kind: ProbeKind::XrDap,
        transport: TransportKind::Tcp,
        product: found.product.unwrap_or_else(|| "XR-DAP".into()),
        selector,
        serial,
        vid: None,
        pid: None,
        busy: None,
        permission_denied: false,
    };
    Some((host, probe))
}

/// Resolve only a complete serial number. Repeated announcements of the same
/// address are harmless, but distinct addresses must never be picked by order.
pub fn mdns_endpoint(serial: &str) -> Result<String> {
    let found = xrdap::discover::mdns(Duration::from_millis(1500)).map_err(driver)?;
    unique_host(serial, found)
}

pub(super) fn unique_host(serial: &str, found: Vec<Found>) -> Result<String> {
    let mut hosts = found.into_iter().filter_map(|f| match f.addr {
        Addr::Tcp { host } if f.serial.as_deref() == Some(serial) => Some(host),
        _ => None,
    });
    hosts
        .next()
        .filter(|first| hosts.all(|h| h == *first))
        .ok_or_else(|| ProbeError::ProbeNotFound {
            selector: Some(format!("mdns:{serial}")),
            detail: "expected one exact XR-DAP mDNS match".into(),
        })
}

/// Preflight result. Opening it never invokes Host Auto or repeats discovery.
pub struct PreparedEndpoint {
    selector: String,
    endpoint: Endpoint,
}

impl PreparedEndpoint {
    pub fn prepare(selected: &ProbeDescriptor) -> Result<Self> {
        Self::resolve(selected, mdns_endpoint)
    }

    fn resolve(
        selected: &ProbeDescriptor,
        lookup: impl FnOnce(&str) -> Result<String>,
    ) -> Result<Self> {
        let selector = &selected.selector;
        let (scheme, value) = selector.split_once(':').unwrap_or_default();
        if value.is_empty() || value.trim() != value {
            return Err(ProbeError::Unsupported("invalid XR-DAP endpoint".into()));
        }
        let endpoint = match (selected.transport, scheme) {
            (TransportKind::Usb, "usb") if selected.serial.as_deref() == Some(value) => {
                Endpoint::Usb(value.into())
            }
            (TransportKind::Serial, "serial") => Endpoint::Serial(value.into()),
            (TransportKind::Tcp, "tcp") => Endpoint::Tcp {
                host: value.into(),
                expected_serial: selected.serial.clone(),
            },
            (TransportKind::Tcp, "mdns") if selected.serial.as_deref() == Some(value) => {
                Endpoint::Mdns {
                    serial: value.into(),
                    host: lookup(value)?,
                }
            }
            _ => {
                return Err(ProbeError::Unsupported(
                    "inconsistent XR-DAP endpoint".into(),
                ))
            }
        };
        Ok(Self {
            selector: selector.clone(),
            endpoint,
        })
    }

    pub fn open(self) -> Result<XrDap> {
        self.open_at(&std::env::temp_dir().join("haltd-xrdap.lock"))
    }

    fn open_at(self, path: &Path) -> Result<XrDap> {
        // A network address or serial port could alias any local USB probe.
        let lease = reserve(path)?;
        let mut device = self.endpoint.open_unlocked(&lease)?;
        if let Some(serial) = self.endpoint.expected_serial() {
            if device.info.serial.as_deref() != Some(serial) {
                return Err(ProbeError::ProbeNotFound {
                    selector: Some(self.selector.clone()),
                    detail: "XR-DAP serial changed while opening".into(),
                });
            }
        }

        if let Endpoint::Tcp { host, .. } | Endpoint::Mdns { host, .. } = &self.endpoint {
            device.note_tcp_connection(host)?;
        }
        device.info.selector = Some(self.selector);
        device.lease = Some(lease);
        Ok(device)
    }
}

impl XrDap {
    /// Open a previously resolved address without browsing again.
    pub fn open(selected: &ProbeDescriptor, address: &str) -> Result<Self> {
        let address = address.trim();
        if address.is_empty() {
            return Err(ProbeError::Unsupported("missing XR-DAP endpoint".into()));
        }
        let prepared = PreparedEndpoint::resolve(selected, |_| Ok(address.into()))?;
        let resolved = match &prepared.endpoint {
            Endpoint::Usb(s) | Endpoint::Serial(s) | Endpoint::Tcp { host: s, .. } => s,
            Endpoint::Mdns { host, .. } => host,
        };
        if resolved != address {
            return Err(ProbeError::Unsupported("XR-DAP endpoint mismatch".into()));
        }
        prepared.open()
    }
}

impl Endpoint {
    pub(super) fn expected_serial(&self) -> Option<&str> {
        match self {
            Self::Usb(serial) | Self::Mdns { serial, .. } => Some(serial),
            Self::Tcp {
                expected_serial, ..
            } => expected_serial.as_deref(),
            Self::Serial(_) => None,
        }
    }

    /// Only for initial open under a new lease or replacement under the old lease.
    pub(super) fn open_unlocked(&self, _lease: &File) -> Result<XrDap> {
        let mut device = match self {
            Self::Usb(serial) => XrDap::open_usb(serial)?,
            Self::Tcp { host, .. } | Self::Mdns { host, .. } => XrDap::open_tcp(host)?,
            Self::Serial(port) => {
                let addr = Addr::Serial { port: port.clone() };
                let probe = open(&Spec::Addr(addr), &OpenOptions::default()).map_err(driver)?;
                XrDap::identify(probe, TransportKind::Serial)?
            }
        };
        device.endpoint = Some(self.clone());
        Ok(device)
    }
}

#[cfg(test)]
mod tests;
