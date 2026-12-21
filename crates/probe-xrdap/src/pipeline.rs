//! A single USB or TCP FIFO below Host's synchronous Probe. Only identical SUB_READ
//! requests may overlap. The first poll stays synchronous for Host's time anchor.
//! No worker or second interface: the probe actor drives both sides.
use super::{driver, tcp::TcpLink, XrDap};
use probe_api::{Recovery, TransportKind};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicU8, Ordering::Relaxed},
    Arc, Weak,
};
use std::time::{Duration, Instant};
use xrdap::{
    dap::{Probe, ID_PACKET_COUNT},
    open::OpenOptions,
    raw::{
        transport::{usb::UsbTransport, Transport},
        vendor::CMD_SUB_READ,
    },
    Error, Result,
};

const MAX_DEPTH: u8 = 4;

// XRDAP-Host flattens nusb errors to text. Annotate only a lost USB
// device, not a timeout, SWD fault or an out-of-order pipeline reply.
fn usb_error(mut e: Error) -> Error {
    if let Error::Io(detail) = &mut e {
        if detail.contains("device disconnected")
            || detail.contains("os error 108")
            || detail.contains("Errno 108")
        {
            detail.push_str(
                "; XR-DAP USB link lost: check the cable. Laptop Type-A power may dip during \
                 radio TX (possible brownout); try a short cable on a well-powered USB-C port \
                 and power Host and Remote separately",
            );
        }
    }
    e
}

#[derive(Default)]
pub(super) struct Window {
    // Shared only because Probe owns its boxed Transport. All access is
    // serialized by the actor; neither side needs a lock or a separate queue.
    desired: AtomicU8,
    pending: AtomicU8,
}

impl Window {
    pub fn set(&self, depth: u8) {
        self.desired.store(depth.clamp(1, MAX_DEPTH), Relaxed);
    }
    pub fn pending(&self) -> u8 {
        self.pending.load(Relaxed)
    }
}

struct Pipeline<T> {
    inner: T,
    kind: TransportKind,
    // READ responses carry no request identifier. The byte limit is part of
    // the request and must not change while earlier reads are still pending.
    read_request: Option<[u8; 3]>,
    window: Arc<Window>,
    in_flight: u8,
    // Debug requests fence older SUB_READs. Preserve them for SamplerState
    // instead of letting Probe::recv_answer discard unrelated command IDs.
    ready: VecDeque<Vec<u8>>,
    // Logical request awaiting its own reply. Distinct from speculative reads.
    expected: Option<u8>,
    failed: bool,
}

impl XrDap {
    pub(super) fn open_usb(serial: &str) -> probe_api::Result<Self> {
        let usb = UsbTransport::open(Some(serial)).map_err(driver)?;
        Self::identify_usb(usb)
    }

    fn identify_usb(transport: impl Transport + 'static) -> probe_api::Result<Self> {
        Self::identify_pipelined(transport, TransportKind::Usb, MAX_DEPTH, None)
    }

    pub(super) fn identify_pipelined(
        transport: impl Transport + 'static,
        kind: TransportKind,
        limit: u8,
        recovery: Option<Weak<Recovery>>,
    ) -> probe_api::Result<Self> {
        let window = Arc::new(Window::default());
        let fifo = Pipeline::new(transport, window.clone(), kind);
        // Count TCP timeouts on logical requests. A transport below the FIFO
        // would overwrite its pending opcode on each speculative send.
        let link: Box<dyn Transport> = match kind {
            TransportKind::Usb => Box::new(fifo),
            TransportKind::Tcp => Box::new(TcpLink::new(fifo, recovery)),
            _ => {
                return Err(probe_api::ProbeError::Unsupported(
                    "XR-DAP FIFO transport".into(),
                ))
            }
        };
        let mut probe = Probe::new(link, OpenOptions::default().timeout);
        // Missing optional metadata means no pipelining; do not hide I/O failures.
        let count = match probe.dap_info(ID_PACKET_COUNT) {
            Ok(data) => data,
            Err(Error::Protocol(_)) => Vec::new(),
            Err(e) => return Err(driver(e)),
        };
        let mut device = Self::identify(probe, kind)?;
        device.pipeline_depth = negotiated_depth(&count, limit);
        device.window = window;
        Ok(device)
    }
}

fn negotiated_depth(count: &[u8], limit: u8) -> u8 {
    match count {
        [n] => (*n).min(limit).clamp(1, MAX_DEPTH),
        _ => 1,
    }
}

impl<T: Transport> Pipeline<T> {
    fn new(inner: T, window: Arc<Window>, kind: TransportKind) -> Self {
        Self {
            inner,
            kind,
            read_request: None,
            window,
            in_flight: 0,
            ready: VecDeque::new(),
            expected: None,
            failed: false,
        }
    }

    fn check(&self) -> Result<()> {
        if self.failed {
            Err(Error::Io(
                "XR-DAP response order lost; reconnect required".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn annotate(&self, e: Error) -> Error {
        if self.kind == TransportKind::Usb {
            usb_error(e)
        } else {
            e
        }
    }

    fn retire(&mut self, e: Error) -> Error {
        self.failed = true;
        Error::Io(format!("XR-DAP {:?} pipeline: {e}", self.kind))
    }

    fn sample(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let response = self.inner.recv(timeout)?;
        if response.first() != Some(&CMD_SUB_READ) {
            return Err(Error::Protocol(
                "unexpected XR-DAP SUB_READ response".into(),
            ));
        }
        self.in_flight -= 1;
        Ok(response)
    }

    fn fence(&mut self, deadline: Instant) -> Result<()> {
        while self.in_flight > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout("XR-DAP sample drain deadline".into()));
            }
            let data = self.sample(left)?;
            self.ready.push_back(data);
        }
        // Moving in-flight data to ready does not consume a sampler credit.
        Ok(())
    }

    fn receive(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let expected = self.expected.take();
        if expected == Some(CMD_SUB_READ) {
            let data = match self.ready.pop_front() {
                Some(data) => data,
                None => self.sample(timeout)?,
            };
            self.window
                .pending
                .store(self.in_flight + self.ready.len() as u8, Relaxed);
            return Ok(data);
        }
        let left = if self.in_flight == 0 {
            timeout
        } else {
            let deadline = Instant::now() + timeout;
            self.fence(deadline)?;
            deadline.saturating_duration_since(Instant::now())
        };
        let reply = self.inner.recv(left)?;
        // Host can discard unrelated ids after a timeout in synchronous mode.
        // While prefetching, an extra/missing response breaks FIFO alignment.
        if self.window.pending() != 0 && reply.first().copied() != expected && reply != [0xff] {
            return Err(Error::Protocol("unexpected XR-DAP debug response".into()));
        }
        Ok(reply)
    }
}

impl<T: Transport> Transport for Pipeline<T> {
    fn send(&mut self, req: &[u8]) -> Result<()> {
        self.check()?;
        if self.expected.is_some() {
            return Err(self.retire(Error::Protocol("unconsumed XR-DAP response".into())));
        }
        // CMSIS-DAP TransferAbort (0x07) is the only command with no response.
        self.expected = req.first().copied().filter(|&cmd| cmd != 0x07);
        if self.expected != Some(CMD_SUB_READ) {
            // At most depth - 1 reads outstanding, so one command always fits.
            return self
                .inner
                .send(req)
                .inspect_err(|_| self.failed = self.in_flight != 0)
                .map_err(|e| self.annotate(e));
        }
        let Ok(request) = <[u8; 3]>::try_from(req) else {
            return Err(self.retire(Error::Protocol("invalid SUB_READ".into())));
        };
        if self.window.pending() != 0 && self.read_request != Some(request) {
            return Err(self.retire(Error::Protocol("SUB_READ changed during prefetch".into())));
        }
        self.read_request = Some(request);
        let depth = self.window.desired.load(Relaxed).max(1);
        while self.in_flight + (self.ready.len() as u8) < depth {
            self.inner
                .send(req)
                .inspect_err(|_| self.failed = true)
                .map_err(|e| self.annotate(e))?;
            self.in_flight += 1;
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.check()?;
        let pipelined = self.window.pending() != 0 || self.in_flight > 1;
        match self.receive(timeout).map_err(|e| self.annotate(e)) {
            Err(e) if pipelined => {
                // Replies carry no sequence ID. Never match a late packet to
                // the next stream, or retry a command of uncertain outcome.
                Err(self.retire(e))
            }
            Err(e) => {
                self.in_flight = 0;
                Err(e)
            }
            ok => ok,
        }
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
    fn set_packet_size(&mut self, size: usize) {
        self.inner.set_packet_size(size)
    }
    fn control(&mut self, req: &[u8]) -> Result<Option<Vec<u8>>> {
        self.check()?;
        if self.kind == TransportKind::Usb {
            // USB EP0 is independent of the bulk response stream.
            return self.inner.control(req).map_err(usb_error);
        }
        // Host TCP control clears its receive buffer before sending type 3.
        // Drain every type 2 reply under ONE deadline before entering it.
        if self.expected.is_some() {
            return Err(self.retire(Error::Protocol("control during DAP transfer".into())));
        }
        self.fence(Instant::now() + OpenOptions::default().timeout)
            .map_err(|e| self.retire(e))?;
        let answer = self.inner.control(req).map_err(|e| self.retire(e))?;
        if answer
            .as_ref()
            .is_some_and(|data| data.first() != req.first())
        {
            return Err(self.retire(Error::Protocol("unexpected TCP control response".into())));
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::{ConnectCfg, HardwareSampler, ProbeBackend, ProbeExt, SampleBlock};
    use xrdap_sim::Sim;

    #[derive(Default)]
    struct Fifo {
        queue: VecDeque<Vec<u8>>,
        sent: u8,
        peak: usize,
    }
    impl Transport for Fifo {
        fn send(&mut self, r: &[u8]) -> Result<()> {
            self.sent += 1;
            self.queue.push_back(vec![r[0], self.sent]);
            self.peak = self.peak.max(self.queue.len());
            Ok(())
        }
        fn recv(&mut self, _: Duration) -> Result<Vec<u8>> {
            self.queue
                .pop_front()
                .ok_or_else(|| Error::Timeout("empty".into()))
        }
        fn describe(&self) -> String {
            "FIFO".into()
        }
    }

    const READ: &[u8] = &[CMD_SUB_READ, 0xe8, 3];

    #[test]
    fn control_uses_one_credit_and_does_not_steal_older_samples() {
        for depth in [1, 2, 4, 255] {
            let window = Arc::new(Window::default());
            window.set(depth);
            let mut t = Pipeline::new(Fifo::default(), window.clone(), TransportKind::Usb);
            t.send(READ).unwrap();
            assert_eq!(t.recv(Duration::from_secs(1)).unwrap(), [CMD_SUB_READ, 1]);
            let limit = depth.min(MAX_DEPTH);
            assert_eq!(window.pending(), limit - 1);
            t.send(&[0x81]).unwrap();
            assert_eq!(t.recv(Duration::from_secs(1)).unwrap(), [0x81, limit + 1]);
            window.set(1);
            for id in 2..=limit {
                t.send(READ).unwrap();
                assert_eq!(t.recv(Duration::from_secs(1)).unwrap(), [CMD_SUB_READ, id]);
            }
            assert_eq!(t.inner.sent, limit + 1);
            assert_eq!(t.inner.peak, usize::from(limit));
            assert_eq!(window.pending(), 0);
        }
    }

    #[test]
    fn power_hint_requires_a_usb_disconnect_and_keeps_the_cause() {
        for msg in [
            "USB receive failed: device disconnected",
            "USB send failed (os error 108)",
        ] {
            let e = driver(usb_error(Error::Io(msg.into())));
            let probe_api::ProbeError::ProbeNotFound { detail, .. } = e else {
                panic!("{e}")
            };
            assert!(detail.starts_with(msg) && detail.contains("possible brownout"));
            assert!(detail.contains("Type-A") && detail.contains("USB-C"));
        }
        for e in [
            Error::Timeout("USB".into()),
            Error::Io("USB stalled".into()),
        ] {
            let message = e.to_string();
            assert_eq!(usb_error(e).to_string(), message);
        }
    }

    #[test]
    fn pipelined_timeout_or_mismatched_command_retires_link() {
        for timeout in [false, true] {
            let mut t = Pipeline::new(Fifo::default(), Arc::default(), TransportKind::Usb);
            t.window.set(4);
            t.send(READ).unwrap();
            if timeout {
                t.inner.queue.clear();
            } else {
                t.inner.queue[0][0] = 0x81;
            }
            assert!(matches!(t.recv(Duration::ZERO), Err(Error::Io(_))));
            assert!(t.send(&[0x82]).is_err());
            assert_eq!(t.inner.sent, 4);
        }
    }

    #[test]
    fn real_host_decoder_drains_prefetch_across_debug_and_restarts_cleanly() {
        let sim = Sim::new();
        let mut d = XrDap::identify_usb(sim.link()).unwrap();
        assert_eq!(d.pipeline_depth, 1);
        d.pipeline_depth = 4; // simulator advertises a single credit
        d.connect(&ConnectCfg {
            device: "STM32F407VG".into(),
            ..Default::default()
        })
        .unwrap();
        let blocks: Vec<_> = (0..32)
            .map(|i| SampleBlock {
                addr: 0x20000000 + 4 * i,
                num_bytes: 4,
            })
            .collect();
        for debug in [true, false] {
            d.start_sampling(&blocks, 160).unwrap();
            std::thread::sleep(Duration::from_millis(10));
            let mut ticks = Vec::new();
            let mut capture = |f: probe_api::SampleFrame<'_>| ticks.push(f.timestamp_ticks);
            let a = d.poll_samples(&mut vec![], &mut capture).unwrap();
            assert_eq!(a.pending_reads, 0);
            assert!(a.backlog > 0);
            let b = d.poll_samples(&mut vec![], &mut capture).unwrap();
            assert_eq!(b.pending_reads, 3);
            if debug {
                assert_eq!(d.read_u32(0xe000ed00).unwrap(), xrdap_sim::CPUID);
            }
            let c = d.stop_and_drain(&mut capture).unwrap();
            assert_eq!(d.window.pending(), 0);
            assert_eq!(a.records + b.records + c.records, ticks.len() as u64);
            assert!(c.records > 0 && !sim.is_sampling());
            assert!(ticks.windows(2).all(|w| w[1] - w[0] == 160));
        }
    }

    #[test]
    fn congestion_0xff_collapses_window_and_stop_still_drains() {
        struct InjectBusy {
            inner: xrdap_sim::Link,
            sub_reads: usize,
        }
        impl Transport for InjectBusy {
            fn send(&mut self, req: &[u8]) -> Result<()> {
                self.inner.send(req)
            }
            fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
                let resp = self.inner.recv(timeout)?;
                if resp.first() == Some(&CMD_SUB_READ) {
                    self.sub_reads += 1;
                    if self.sub_reads == 2 {
                        return Ok(vec![CMD_SUB_READ, 0xFF]);
                    }
                }
                Ok(resp)
            }
            fn describe(&self) -> String {
                self.inner.describe()
            }
            fn set_packet_size(&mut self, size: usize) {
                self.inner.set_packet_size(size)
            }
            fn control(&mut self, req: &[u8]) -> Result<Option<Vec<u8>>> {
                self.inner.control(req)
            }
        }

        for (depth, paired) in [(1, false), (4, false), (4, true)] {
            let sim = Sim::new();
            if paired {
                sim.enable_radio_slots(0, 1, [true; 8]);
            }
            sim.set_ring_bytes(2048);
            sim.skip_every(Some(4));
            let link = InjectBusy {
                inner: sim.link(),
                sub_reads: 0,
            };
            let mut d = XrDap::identify_usb(link).unwrap();
            d.pipeline_depth = depth;
            d.connect(&ConnectCfg {
                device: "STM32F407VG".into(),
                ..Default::default()
            })
            .unwrap();
            let blocks: Vec<_> = (0..16)
                .map(|i| SampleBlock {
                    addr: 0x20000000 + 4 * i,
                    num_bytes: 4,
                })
                .collect();
            d.start_sampling(&blocks, 160).unwrap();
            std::thread::sleep(Duration::from_millis(10));
            // Only the paired bridge backs off on simultaneous skips and drops.
            let a = d.poll_samples(&mut vec![], &mut |_| {}).unwrap();
            assert!(a.backlog > 0 && a.skipped > 0 && a.dropped_frames > 0);
            let expected = if paired { 1 } else { depth };
            assert_eq!(d.window.desired.load(Relaxed), expected);
            let b = d.poll_samples(&mut vec![], &mut |_| {});
            if expected == 1 {
                assert!(
                    matches!(b, Err(probe_api::ProbeError::Timeout { detail, .. })
                    if detail.contains("0xFF") && detail.contains("channels"))
                );
            } else {
                assert_eq!(b.unwrap().pending_reads, 3);
            }
            assert_eq!(d.window.desired.load(Relaxed), 1);
            // Stop drains prefetched replies and cleanly stops the simulator.
            d.stop_and_drain(&mut |_| {}).unwrap();
            assert_eq!(d.window.pending(), 0);
            assert!(!sim.is_sampling());
        }
    }
}

#[cfg(test)]
mod model;

#[cfg(test)]
mod tcp_tests;
