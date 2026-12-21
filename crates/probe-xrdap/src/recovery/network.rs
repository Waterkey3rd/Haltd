//! A resolver thread may outlive a cancelled libc DNS lookup, but never owns
//! the lease or opens a socket to a candidate probe.
use crate::{driver, endpoint::unique_host, Endpoint, XrDap};
use probe_api::{ProbeError, Recovery, Result};
use std::{
    net::{SocketAddr, ToSocketAddrs},
    sync::{mpsc, Arc},
    time::Duration,
};
use xrdap::raw::transport::tcp::{with_default_port, TcpTransport};

const MDNS_WAIT: Duration = Duration::from_millis(800);
const CONNECT_WAIT: Duration = Duration::from_secs(2);

fn resolve(
    endpoint: Endpoint,
    wait: Duration,
    browse: impl FnOnce(Duration) -> xrdap::Result<Vec<xrdap::discover::Found>>,
) -> Result<(Endpoint, Vec<SocketAddr>)> {
    let mut endpoint = endpoint;
    let host = match &mut endpoint {
        Endpoint::Tcp { host, .. } => host,
        Endpoint::Mdns { serial, host } => {
            let found = browse(wait).map_err(driver)?;
            // Never reuse the previous IP, choose by order, or try USB.
            *host = unique_host(serial, found).map_err(|e| ProbeError::Other(e.to_string()))?;
            host
        }
        _ => return Err(ProbeError::NotConnected),
    };
    let addresses = with_default_port(host)
        .to_socket_addrs()
        .map_err(|e| ProbeError::ProbeNotFound {
            selector: Some(host.clone()),
            detail: e.to_string(),
        })?
        .collect();
    Ok((endpoint, addresses))
}

fn lookup<T: Send + 'static>(
    budget: &Recovery,
    resolve: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    budget.remaining()?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("xrdap-resolve".into())
        .spawn(move || {
            let _ = tx.send(resolve());
        })
        .map_err(|e| ProbeError::Other(e.to_string()))?;
    loop {
        let wait = budget.remaining()?.min(Duration::from_millis(20));
        match rx.recv_timeout(wait) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ProbeError::NotConnected),
        }
    }
}

fn dial<T>(
    addresses: Vec<SocketAddr>,
    budget: &Recovery,
    mut connect: impl FnMut(SocketAddr, Duration) -> xrdap::Result<T>,
) -> Result<T> {
    let mut last = ProbeError::ProbeNotFound {
        selector: None,
        detail: "no XR-DAP TCP addresses".into(),
    };
    for addr in addresses {
        let timeout = budget.remaining()?.min(CONNECT_WAIT);
        match connect(addr, timeout) {
            Ok(link) => {
                budget.remaining()?;
                return Ok(link);
            }
            Err(e @ (xrdap::Error::Io(_) | xrdap::Error::Timeout(_))) => {
                last = driver(crate::tcp::tcp_error(e))
            }
            Err(e) => return Err(driver(e)),
        }
    }
    Err(last)
}

pub(super) fn reopen(
    endpoint: &Endpoint,
    budget: &Arc<Recovery>,
    _lease: &std::fs::File,
) -> Result<XrDap> {
    let endpoint = endpoint.clone();
    let wait = budget.remaining()?.min(MDNS_WAIT);
    let (endpoint, addresses) = lookup(budget, move || {
        resolve(endpoint, wait, xrdap::discover::mdns)
    })?;
    let link = dial(addresses, budget, |addr, timeout| {
        TcpTransport::connect(&addr.to_string(), timeout)
    })?;
    let mut device = XrDap::identify_tcp(link, Some(Arc::downgrade(budget)))?;
    device.endpoint = Some(endpoint);
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xrdap::{addr::Addr, discover::Found};

    #[test]
    fn mdns_refreshes_exact_serial_and_never_reuses_a_stale_address() {
        let mdns = Endpoint::Mdns {
            serial: "abc".into(),
            host: "192.0.2.1:3241".into(),
        };
        let found = |n| Found {
            addr: Addr::Tcp {
                host: format!("192.0.2.{n}:4000"),
            },
            serial: Some("abc".into()),
            product: None,
            note: None,
            uart_port: None,
        };
        for results in [vec![], vec![found(2), found(3)]] {
            assert!(matches!(
                resolve(mdns.clone(), MDNS_WAIT, |_| Ok(results)),
                Err(ProbeError::Other(_))
            ));
        }
        let (updated, addresses) = resolve(mdns, MDNS_WAIT, |wait| {
            assert_eq!(wait, Duration::from_millis(800));
            Ok(vec![found(2)])
        })
        .unwrap();
        assert_eq!(
            updated,
            Endpoint::Mdns {
                serial: "abc".into(),
                host: "192.0.2.2:4000".into()
            }
        );
        assert_eq!(addresses[0].to_string(), "192.0.2.2:4000");
        let direct = Endpoint::Tcp {
            host: "192.0.2.3".into(),
            expected_serial: None,
        };
        let (same, addresses) =
            resolve(direct.clone(), MDNS_WAIT, |_| panic!("unexpected mDNS")).unwrap();
        assert_eq!(same, direct);
        assert_eq!(addresses[0].to_string(), "192.0.2.3:3241");
    }

    #[test]
    fn a_blocked_resolver_cannot_hold_the_lease_or_open_a_late_connection() {
        let (tx, rx) = mpsc::channel::<()>();
        let budget = Recovery::new(Some(Duration::from_millis(30)));
        let result = lookup(&budget, move || {
            let _ = rx.recv_timeout(Duration::from_secs(2));
            Ok(())
        });
        assert!(matches!(result, Err(ProbeError::Timeout { .. })));
        drop(tx);
    }

    #[test]
    fn multiple_addresses_share_one_deadline_and_busy_never_falls_through() {
        let addresses = vec!["192.0.2.1:3241".parse().unwrap(); 3];
        let budget = Recovery::new(Some(Duration::from_millis(120)));
        let mut waits = Vec::new();
        let result = dial(addresses.clone(), &budget, |_, wait| {
            waits.push(wait);
            if waits.len() == 1 {
                std::thread::sleep(Duration::from_millis(5));
                return Err(xrdap::Error::Io("down".into()));
            }
            Ok(())
        });
        result.unwrap();
        assert_eq!(waits.len(), 2);
        assert!(waits[1] < waits[0] && waits[0] <= Duration::from_millis(120));
        let mut calls = 0;
        let result = dial::<()>(addresses, &budget, |_, _| {
            calls += 1;
            Err(xrdap::Error::Busy("other client".into()))
        });
        assert!(matches!(result, Err(ProbeError::ProbeBusy { .. })));
        assert_eq!(calls, 1);
    }
}
