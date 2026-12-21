use super::*;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
};
use xrdap::raw::{
    frame::{
        parse_tcp_header, tcp_frame, TCP_HEADER_LEN, TCP_TYPE_CONTROL_REQUEST,
        TCP_TYPE_CONTROL_RESPONSE, TCP_TYPE_REQUEST, TCP_TYPE_RESPONSE,
    },
    transport::tcp::TcpTransport,
};

const READ: &[u8] = &[CMD_SUB_READ, 0xe8, 3];
const WAIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Wire {
    replies: VecDeque<Vec<u8>>,
    sent: u8,
    controls: u8,
    fail_control: bool,
}

impl Transport for Wire {
    fn send(&mut self, req: &[u8]) -> Result<()> {
        self.sent += 1;
        self.replies.push_back(vec![req[0], self.sent]);
        Ok(())
    }
    fn recv(&mut self, _: Duration) -> Result<Vec<u8>> {
        self.replies
            .pop_front()
            .ok_or_else(|| Error::Timeout("lost reply".into()))
    }
    fn describe(&self) -> String {
        "test TCP".into()
    }
    fn control(&mut self, req: &[u8]) -> Result<Option<Vec<u8>>> {
        self.controls += 1;
        assert!(
            self.replies.is_empty(),
            "control would discard prefetched data"
        );
        if self.fail_control {
            return Err(Error::Timeout("lost type 4".into()));
        }
        Ok(Some(vec![req[0], 0]))
    }
}

fn primed() -> Pipeline<Wire> {
    let mut fifo = Pipeline::new(Wire::default(), Arc::default(), TransportKind::Tcp);
    fifo.window.set(4);
    fifo.send(READ).unwrap();
    assert_eq!(fifo.recv(WAIT).unwrap(), [CMD_SUB_READ, 1]);
    fifo
}

#[test]
fn unknown_or_small_credit_count_wins_over_requested_depth() {
    for bytes in [&[][..], &[0], &[1], &[4, 0]] {
        assert_eq!(negotiated_depth(bytes, 4), 1);
    }
    assert_eq!(negotiated_depth(&[2], 4), 2);
    assert_eq!(negotiated_depth(&[4], 2), 2);
    assert_eq!(negotiated_depth(&[255], 255), 4);
}

#[test]
fn mixed_ready_and_wire_credits_survive_control_and_debug_in_order() {
    let mut fifo = primed();
    for expected in 2..=50 {
        assert_eq!(fifo.control(&[0x40]).unwrap(), Some(vec![0x40, 0]));
        assert_eq!(fifo.window.pending(), 3);
        assert_eq!(fifo.ready.len(), 3);
        assert_eq!(fifo.in_flight, 0);
        fifo.send(READ).unwrap();
        assert_eq!(fifo.recv(WAIT).unwrap(), [CMD_SUB_READ, expected]);
        assert_eq!((fifo.ready.len(), fifo.in_flight), (2, 1));
    }
    fifo.send(&[0x81]).unwrap();
    assert_eq!(fifo.recv(WAIT).unwrap(), [0x81, 54]);
    fifo.window.set(1);
    for expected in 51..=53 {
        fifo.send(READ).unwrap();
        assert_eq!(fifo.recv(WAIT).unwrap(), [CMD_SUB_READ, expected]);
    }
    assert_eq!((fifo.window.pending(), fifo.inner.sent), (0, 54));
}

#[test]
fn failed_fence_never_sends_control_or_replays_writes() {
    for wrong_command in [false, true] {
        let mut fifo = primed();
        fifo.inner.replies.truncate(1);
        if wrong_command {
            fifo.inner.replies.push_back(vec![0x81]);
        }
        assert!(matches!(fifo.control(&[0x40]), Err(Error::Io(_))));
        assert_eq!(fifo.inner.controls, 0);
        assert!(fifo.send(&[0x82]).is_err());
        assert_eq!(fifo.inner.sent, 4);
    }
    let mut fifo = primed();
    fifo.inner.fail_control = true;
    assert!(matches!(fifo.control(&[0x40]), Err(Error::Io(_))));
    assert!(fifo.control(&[0x40]).is_err());
    assert!(fifo.send(READ).is_err());
    assert_eq!(fifo.inner.controls, 1);
}

#[test]
fn mismatched_read_limit_and_failed_pipelined_debug_retire_without_refill() {
    let mut fifo = primed();
    assert!(fifo.send(&[CMD_SUB_READ, 0, 2]).is_err());
    assert!(fifo.send(READ).is_err());
    assert_eq!(fifo.inner.sent, 4);

    let mut fifo = primed();
    fifo.send(&[0x82]).unwrap();
    fifo.inner.replies.pop_back();
    assert!(matches!(fifo.recv(WAIT), Err(Error::Io(_))));
    assert!(fifo.send(&[0x82]).is_err());
    assert_eq!(fifo.inner.sent, 5);
}

#[test]
fn tcp_does_not_use_the_radio_rtt_cutoff_or_usb_power_hint() {
    let mut stats = probe_api::SamplePollStats {
        dropped_frames: 10,
        ..Default::default()
    };
    assert!(!crate::sampling::tcp_pressure(&stats));
    stats.skipped = 1;
    assert!(crate::sampling::tcp_pressure(&stats));
    stats.dropped_frames = 0;
    assert!(!crate::sampling::tcp_pressure(&stats));
    let fifo = primed();
    let e = fifo.annotate(Error::Io("device disconnected".into()));
    assert!(!e.to_string().contains("Type-A"));
}

fn packet(stream: &mut TcpStream, kind: u8) -> Vec<u8> {
    let mut header = [0; TCP_HEADER_LEN];
    stream.read_exact(&mut header).unwrap();
    let len = parse_tcp_header(&header, kind).unwrap();
    let mut data = vec![0; len];
    stream.read_exact(&mut data).unwrap();
    data
}

#[test]
fn real_tcp_coalesced_sub_reads_survive_type_3_control_buffer_clear() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let link = TcpTransport::connect(&listener.local_addr().unwrap().to_string(), WAIT).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    server.set_read_timeout(Some(WAIT)).unwrap();
    let sender = std::thread::spawn(move || {
        let mut responses = Vec::new();
        for n in 1..=4 {
            assert_eq!(packet(&mut server, TCP_TYPE_REQUEST), READ);
            responses.extend(tcp_frame(&[CMD_SUB_READ, n], TCP_TYPE_RESPONSE));
        }
        server.write_all(&responses).unwrap();
        assert_eq!(packet(&mut server, TCP_TYPE_CONTROL_REQUEST), [0x40]);
        server
            .write_all(&tcp_frame(&[0x40, 0], TCP_TYPE_CONTROL_RESPONSE))
            .unwrap();
    });
    let window = Arc::new(Window::default());
    window.set(4);
    let mut link = TcpLink::new(
        Pipeline::new(link, window.clone(), TransportKind::Tcp),
        None,
    );
    link.send(READ).unwrap();
    assert_eq!(link.recv(WAIT).unwrap(), [CMD_SUB_READ, 1]);
    assert_eq!(link.control(&[0x40]).unwrap(), Some(vec![0x40, 0]));
    sender.join().unwrap();
    window.set(1);
    for n in 2..=4 {
        link.send(READ).unwrap();
        assert_eq!(link.recv(WAIT).unwrap(), [CMD_SUB_READ, n]);
    }
    assert_eq!(window.pending(), 0);
}

#[test]
fn unexpected_debug_id_and_expired_fence_cannot_lose_a_sample() {
    let mut fifo = primed();
    fifo.send(&[0x81]).unwrap();
    *fifo.inner.replies.back_mut().unwrap() = vec![CMD_SUB_READ, 5];
    assert!(matches!(fifo.recv(WAIT), Err(Error::Io(_))));
    assert!(fifo.control(&[0x40]).is_err());
    assert_eq!(fifo.inner.controls, 0);

    let mut fifo = primed();
    assert!(matches!(fifo.fence(Instant::now()), Err(Error::Timeout(_))));
    assert_eq!(fifo.in_flight, 3);
    assert_eq!(fifo.ready.len(), 0);
}
