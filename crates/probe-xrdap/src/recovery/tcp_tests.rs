use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use xrdap::{
    raw::{
        frame::{parse_tcp_header, tcp_frame, TCP_HEADER_LEN, TCP_TYPE_REQUEST, TCP_TYPE_RESPONSE},
        transport::Transport,
        vendor::read_request,
    },
    Item,
};
use xrdap_sim::{Sim, SERIAL};

fn previous(host: String) -> XrDap {
    let probe = xrdap::dap::Probe::new(Box::new(Sim::new().link()), Duration::from_secs(1));
    let mut old = XrDap::identify(probe, TransportKind::Tcp).unwrap();
    old.info.selector = Some(format!("tcp:{host}"));
    old.endpoint = Some(Endpoint::Tcp {
        host,
        expected_serial: None,
    });
    old.identity = Some(crate::flash::Identity {
        serial: SERIAL.into(),
        cpuid: xrdap_sim::CPUID,
        uid: [9; 12],
    });
    old
}

#[test]
fn cancelled_or_expired_budget_and_failed_flash_never_acquire_a_candidate() {
    let cfg = ConnectCfg::default();
    let mut old = previous("192.0.2.1".into());
    let budget = Recovery::for_transport(TransportKind::Tcp);
    budget.cancel();
    assert!(old.replace_link(&cfg, &budget, |_| panic!()).is_err());
    let short = Recovery::new(Some(Duration::from_millis(10)));
    assert!(matches!(
        old.replace_link(&cfg, &short, |_| panic!()),
        Err(ProbeError::Timeout { .. })
    ));
    old.flash_state = crate::flash::State::Failed;
    let fresh = Recovery::for_transport(TransportKind::Tcp);
    assert!(matches!(
        old.replace_link(&cfg, &fresh, |_| panic!()),
        Err(ProbeError::FlashFailed { .. })
    ));
}

#[test]
fn replacement_serial_is_checked_before_swd() {
    let sim = Sim::new();
    let mut old = previous("192.0.2.1".into());
    let mut calls = 0;
    let budget = Recovery::for_transport(TransportKind::Tcp);
    let err = old.replace_link(&ConnectCfg::default(), &budget, |_| {
        calls += 1;
        let probe = xrdap::dap::Probe::new(Box::new(sim.link()), Duration::from_secs(1));
        let mut next = XrDap::identify(probe, TransportKind::Tcp)?;
        next.info.serial = Some("other".into());
        Ok(next)
    });
    assert!(matches!(err, Err(ProbeError::NotConnected)));
    assert_eq!(calls, 1);
    assert!(!sim.requests().iter().any(|r| r[0] == 2));
}

// Serve the simulator over actual framed TCP, redirecting the STM32F4 UID
// request to RAM because the simulator has no physical UID bank.
fn serve(listener: TcpListener, sim: Sim, uid: u8) {
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.set_nodelay(true).unwrap();
    let mut link = sim.link();
    sim.load(0x2000_0000, &[uid; 12]);
    let read = |base: u32| {
        read_request(&[
            Item::direct(0, 4, base),
            Item::direct(1, 4, base + 4),
            Item::direct(2, 4, base + 8),
        ])
    };
    let uid_read = read(0x1fff_7a10);
    let mut header = [0; TCP_HEADER_LEN];
    while stream.read_exact(&mut header).is_ok() {
        let mut req = vec![0; parse_tcp_header(&header, TCP_TYPE_REQUEST).unwrap()];
        stream.read_exact(&mut req).unwrap();
        if req == uid_read {
            req = read(0x2000_0000);
        }
        link.send(&req).unwrap();
        let reply = link.recv(Duration::from_secs(1)).unwrap();
        stream
            .write_all(&tcp_frame(&reply, TCP_TYPE_RESPONSE))
            .unwrap();
    }
}

#[test]
fn tcp_reopen_retains_selector_and_lock_but_never_promotes_an_unpinned_address() {
    let path = std::env::temp_dir().join(format!("haltd-recovery-{}.lock", std::process::id()));
    let cfg = ConnectCfg {
        device: "STM32F407VG".into(),
        ..Default::default()
    };
    for (uid, changed_cpu) in [(9, false), (8, false), (9, true)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut old = previous(listener.local_addr().unwrap().to_string());
        old.lease = Some(crate::reserve(&path).unwrap());
        if changed_cpu {
            old.identity.as_mut().unwrap().cpuid ^= 1;
        }
        let selector = old.info.selector.clone();
        let sim = Sim::new();
        let remote = sim.clone();
        let worker = std::thread::spawn(move || serve(listener, remote, uid));
        let result = old.reconnect(&cfg);
        assert_eq!(result.is_ok(), uid == 9 && !changed_cpu, "{result:?}");
        assert_eq!(old.info.selector, selector);
        assert!(matches!(
            crate::reserve(&path),
            Err(ProbeError::ProbeBusy { .. })
        ));
        assert!(old.flash_backend().is_none());
        if result.is_ok() {
            assert!(old.is_halted().is_ok());
        } else {
            assert!(old.is_halted().is_err());
        }
        drop(old);
        worker.join().unwrap();
        assert_eq!(sim.requests().iter().filter(|r| r[0] == 2).count(), 1);
        assert!(!sim
            .requests()
            .iter()
            .any(|r| r[0] == xrdap::raw::vendor::CMD_WRITE));
    }
    std::fs::remove_file(path).unwrap();
}
