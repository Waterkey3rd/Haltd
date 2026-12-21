use super::*;
use probe_api::{
    ConnectCfg, HardwareSampler, LinkProfile, ProbeBackend, ProbeExt, ProbeKind, SampleBlock,
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    time::Instant,
};
use xrdap::{
    cortex,
    raw::{
        frame::{parse_tcp_header, TCP_HEADER_LEN, TCP_TYPE_REQUEST, TCP_TYPE_RESPONSE},
        transport::{tcp::TcpTransport, Transport},
    },
};
use xrdap_sim::{Sim, SERIAL};

fn descriptor(transport: TransportKind, selector: &str) -> ProbeDescriptor {
    ProbeDescriptor {
        kind: ProbeKind::XrDap,
        transport,
        selector: selector.into(),
        serial: selector
            .strip_prefix("mdns:")
            .or_else(|| selector.strip_prefix("usb:"))
            .map(str::to_owned),
        product: "XR-DAP".into(),
        vid: None,
        pid: None,
        busy: None,
        permission_denied: false,
    }
}

fn found(serial: &str, host: &str) -> Found {
    Found {
        serial: Some(serial.into()),
        product: None,
        addr: Addr::Tcp { host: host.into() },
        note: None,
        uart_port: None,
    }
}

#[test]
fn lan_descriptors_keep_port_and_prefer_a_usable_serial() {
    let host = "192.0.2.7:4321";
    let mut advertised = found("abc", host);
    advertised.product = Some("XR-DAP-S3".into());
    let (address, p) = lan_descriptor(advertised.clone()).unwrap();
    assert_eq!(address, host);
    assert_eq!(p.kind, ProbeKind::XrDap);
    assert_eq!(p.transport, TransportKind::Tcp);
    assert_eq!(p.product, "XR-DAP-S3");
    assert_eq!(p.selector, "mdns:abc");
    assert_eq!(p.serial.as_deref(), Some("abc"));
    for serial in [None, Some(""), Some("   "), Some("bad\nline")] {
        advertised.serial = serial.map(str::to_owned);
        let (_, p) = lan_descriptor(advertised.clone()).unwrap();
        assert_eq!(p.selector, "tcp:192.0.2.7:4321");
        assert!(p.serial.is_none());
    }
    advertised.addr = Addr::Usb { serial: None };
    assert!(lan_descriptor(advertised).is_none());
}

#[test]
fn only_mdns_browses_and_only_one_exact_address_is_accepted() {
    use TransportKind::{Serial, Tcp, Usb};
    for (kind, selector, expected) in [
        (Usb, "usb:abc", Endpoint::Usb("abc".into())),
        (Serial, "serial:COM7", Endpoint::Serial("COM7".into())),
        (
            Tcp,
            "tcp:probe.local:4321",
            Endpoint::Tcp {
                host: "probe.local:4321".into(),
                expected_serial: None,
            },
        ),
    ] {
        let plan =
            PreparedEndpoint::resolve(&descriptor(kind, selector), |_| panic!("unexpected browse"))
                .unwrap();
        assert_eq!(plan.endpoint, expected);
    }
    assert!(matches!(
        XrDap::open(&descriptor(Tcp, "tcp:probe.local"), "other.local"),
        Err(ProbeError::Unsupported(_))
    ));
    let selected = descriptor(Tcp, "mdns:abc");
    let unrelated = found("prefix-abc", "192.0.2.1:3241");
    let a = found("abc", "192.0.2.2:3241");
    let b = found("abc", "192.0.2.3:3241");
    for results in [vec![unrelated.clone()], vec![a.clone(), b.clone()]] {
        assert!(matches!(
            PreparedEndpoint::resolve(&selected, |sn| unique_host(sn, results)),
            Err(ProbeError::ProbeNotFound { .. })
        ));
    }
    for item in [a, b] {
        let plan = PreparedEndpoint::resolve(&selected, |sn| {
            unique_host(sn, vec![unrelated.clone(), item.clone(), item.clone()])
        })
        .unwrap();
        assert_eq!(plan.selector, "mdns:abc");
        let Endpoint::Mdns { serial, host } = plan.endpoint else {
            panic!()
        };
        assert_eq!(serial, "abc");
        assert_eq!(Addr::Tcp { host }, item.addr);
    }
}

#[test]
fn tcp_loopback_preserves_selection_and_holds_lease_through_disconnect() {
    let sim = Sim::new();
    let host = sim.serve_tcp().to_string();
    let path =
        std::env::temp_dir().join(format!("haltd-xrdap-loopback-{}.lock", std::process::id()));
    let direct = descriptor(TransportKind::Tcp, &format!("tcp:{host}"));
    let mdns = |serial: &str| {
        PreparedEndpoint::resolve(
            &descriptor(TransportKind::Tcp, &format!("mdns:{serial}")),
            |sn| unique_host(sn, vec![found(serial, &host)]),
        )
        .unwrap()
    };
    assert!(matches!(
        mdns("wrong").open_at(&path),
        Err(ProbeError::ProbeNotFound { .. })
    ));
    assert!(!sim.requests().iter().any(|r| r[0] == 2));

    let mut pinned = direct.clone();
    pinned.serial = Some("wrong".into());
    assert!(matches!(
        PreparedEndpoint::prepare(&pinned).unwrap().open_at(&path),
        Err(ProbeError::ProbeNotFound { .. })
    ));
    assert!(sim.control_requests().is_empty());
    let mut device = mdns(SERIAL).open_at(&path).unwrap();
    assert!(device.flash_transport_verified());
    let note = device.connection_note().unwrap();
    assert!(note.contains(&host) && note.contains(SERIAL) && note.contains("reset="));
    assert_eq!(device.info().selector, Some(format!("mdns:{SERIAL}")));
    assert_eq!(device.info().serial.as_deref(), Some(SERIAL));
    assert_eq!(device.info().transport, TransportKind::Tcp);
    assert_eq!(
        device.capabilities().link_profile,
        LinkProfile::WirelessHighLatency
    );
    let cfg = ConnectCfg {
        device: "STM32F407VG".into(),
        ..Default::default()
    };
    assert_eq!(device.connect(&cfg).unwrap().cpuid, xrdap_sim::CPUID);
    assert!(device.flash_backend().is_none());
    assert!(device.reconnect(&cfg).is_err());

    // Sim implements the system debug registers, not core DCRSR transfers.
    device.halt().unwrap();
    assert!(sim.is_halted());
    let original = device.read_u32(cortex::DEMCR).unwrap();
    device.write_u32(cortex::DEMCR, original ^ 1).unwrap();
    assert_eq!(device.read_u32(cortex::DEMCR).unwrap(), original ^ 1);
    device.write_u32(cortex::DEMCR, original).unwrap();
    device.resume().unwrap();

    let ram = 0x2000_0000;
    device.write_u32(ram, 42).unwrap();
    assert_eq!(device.read_u32(ram).unwrap(), 42);
    device
        .start_sampling(
            &[SampleBlock {
                addr: ram,
                num_bytes: 4,
            }],
            1000,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut frames = 0;
    while frames == 0 {
        assert!(Instant::now() < deadline, "no TCP samples");
        std::thread::sleep(Duration::from_millis(2));
        device
            .poll_samples(&mut vec![], &mut |f| {
                assert_eq!(f.payload, 42u32.to_le_bytes());
                frames += 1;
            })
            .unwrap();
    }
    device.stop_and_drain(&mut |_| {}).unwrap();
    assert!(!sim.is_sampling());
    device.disconnect().unwrap();
    assert_eq!(sim.control_requests(), [vec![0]]); // Wi-Fi status only; no polling or writes
    assert!(matches!(
        PreparedEndpoint::prepare(&direct).unwrap().open_at(&path),
        Err(ProbeError::ProbeBusy { .. })
    ));
    drop(device);
    let reopened = PreparedEndpoint::prepare(&direct)
        .unwrap()
        .open_at(&path)
        .unwrap();
    assert_eq!(reopened.info().selector, Some(direct.selector));
    assert!(!reopened.flash_transport_verified());
    drop(reopened);
    pinned.serial = Some(SERIAL.into());
    let verified = PreparedEndpoint::prepare(&pinned)
        .unwrap()
        .open_at(&path)
        .unwrap();
    assert!(verified.flash_transport_verified());
    drop(verified);
    std::fs::remove_file(path).unwrap();
}

// A synchronous loopback proxy: the test controls exactly which bytes reach
// Host before a deadline. No races between a sleeping writer and the reader.
struct Relay {
    client: TcpStream,
    sim: TcpStream,
}

impl Relay {
    fn new() -> (Self, TcpTransport) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TcpTransport::connect(
            &listener.local_addr().unwrap().to_string(),
            Duration::from_secs(2),
        )
        .unwrap();
        let (client, _) = listener.accept().unwrap();
        let sim = TcpStream::connect(Sim::new().serve_tcp()).unwrap();
        for stream in [&client, &sim] {
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.set_nodelay(true).unwrap();
        }
        (Self { client, sim }, link)
    }

    fn frame(stream: &mut TcpStream, kind: u8) -> Vec<u8> {
        let mut header = [0; TCP_HEADER_LEN];
        stream.read_exact(&mut header).unwrap();
        let len = parse_tcp_header(&header, kind).unwrap();
        let mut frame = header.to_vec();
        frame.resize(TCP_HEADER_LEN + len, 0);
        stream.read_exact(&mut frame[TCP_HEADER_LEN..]).unwrap();
        frame
    }

    fn forward_request(&mut self) -> Vec<u8> {
        let request = Self::frame(&mut self.client, TCP_TYPE_REQUEST);
        self.sim.write_all(&request).unwrap();
        Self::frame(&mut self.sim, TCP_TYPE_RESPONSE)
    }
}

#[test]
fn tcp_late_fragment_coalesced_reply_and_eof() {
    let (mut relay, mut link) = Relay::new();
    let wait = Duration::from_secs(2);
    link.send(&[0, 1]).unwrap(); // DAP_Info vendor
    link.send(&[0, 3]).unwrap(); // DAP_Info serial
    let first = relay.forward_request();
    let second = relay.forward_request();
    assert_ne!(first, second);
    let (prefix, tail) = first.split_at(TCP_HEADER_LEN + 1);
    relay.client.write_all(prefix).unwrap();
    assert!(matches!(
        link.recv(Duration::from_millis(10)),
        Err(xrdap::Error::Timeout(_))
    ));
    relay.client.write_all(&[tail, &second].concat()).unwrap();
    assert_eq!(link.recv(wait).unwrap(), first[TCP_HEADER_LEN..]);
    assert_eq!(link.recv(wait).unwrap(), second[TCP_HEADER_LEN..]);
    link.send(&[0, 3]).unwrap();
    let truncated = relay.forward_request();
    relay.client.write_all(&truncated[..4]).unwrap();
    drop(relay);
    assert!(matches!(
        link.recv(wait).map_err(crate::driver),
        Err(ProbeError::ProbeNotFound { .. })
    ));
}
