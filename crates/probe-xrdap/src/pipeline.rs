//! A single USB FIFO below Host's synchronous Probe. Only identical SUB_READ
//! requests may overlap. The first poll stays synchronous for Host's time anchor.
//! No worker or second interface: the probe actor drives both sides.
use super::{driver, XrDap};
use probe_api::TransportKind;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicU8, Ordering::Relaxed},
    Arc,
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
    usb: T,
    window: Arc<Window>,
    in_flight: u8,
    // Debug requests fence older SUB_READs. Preserve them for SamplerState
    // instead of letting Probe::recv_answer discard unrelated command IDs.
    ready: VecDeque<Vec<u8>>,
    reading: bool,
    failed: bool,
}

impl XrDap {
    pub(super) fn open_usb(serial: &str) -> probe_api::Result<Self> {
        let usb = UsbTransport::open(Some(serial)).map_err(driver)?;
        Self::identify_usb(usb)
    }

    fn identify_usb(transport: impl Transport + 'static) -> probe_api::Result<Self> {
        let window = Arc::new(Window::default());
        let link = Pipeline::new(transport, window.clone());
        let mut probe = Probe::new(Box::new(link), OpenOptions::default().timeout);
        // Missing optional metadata means no pipelining; do not hide I/O failures.
        let count = match probe.dap_info(ID_PACKET_COUNT) {
            Ok(data) => data,
            Err(Error::Protocol(_)) => Vec::new(),
            Err(e) => return Err(driver(e)),
        };
        let mut device = Self::identify(probe, TransportKind::Usb)?;
        device.usb_depth = match count.as_slice() {
            [n] => (*n).clamp(1, MAX_DEPTH),
            _ => 1,
        };
        device.window = window;
        Ok(device)
    }
}

impl<T: Transport> Pipeline<T> {
    fn new(usb: T, window: Arc<Window>) -> Self {
        Self {
            usb,
            window,
            in_flight: 0,
            ready: VecDeque::new(),
            reading: false,
            failed: false,
        }
    }

    fn check(&self) -> Result<()> {
        if self.failed {
            Err(Error::Io(
                "XR-DAP USB response order lost; reconnect required".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn sample(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let response = self.usb.recv(timeout)?;
        if response.first() != Some(&CMD_SUB_READ) {
            return Err(Error::Protocol(
                "unexpected XR-DAP SUB_READ response".into(),
            ));
        }
        self.in_flight -= 1;
        Ok(response)
    }

    fn receive(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if self.reading {
            self.reading = false;
            let data = match self.ready.pop_front() {
                Some(data) => data,
                None => self.sample(timeout)?,
            };
            self.window
                .pending
                .store(self.in_flight + self.ready.len() as u8, Relaxed);
            return Ok(data);
        }
        if self.in_flight == 0 {
            return self.usb.recv(timeout);
        }
        let deadline = Instant::now() + timeout;
        while self.in_flight > 0 {
            let data = self.sample(deadline.saturating_duration_since(Instant::now()))?;
            self.ready.push_back(data);
        }
        self.usb
            .recv(deadline.saturating_duration_since(Instant::now()))
    }
}

impl<T: Transport> Transport for Pipeline<T> {
    fn send(&mut self, req: &[u8]) -> Result<()> {
        self.check()?;
        self.reading = matches!(req, [CMD_SUB_READ, _, _]);
        if !self.reading {
            // At most depth - 1 reads outstanding, so one command always fits.
            return self
                .usb
                .send(req)
                .inspect_err(|_| self.failed = self.in_flight != 0)
                .map_err(usb_error);
        }
        let depth = self.window.desired.load(Relaxed).max(1);
        while self.in_flight + (self.ready.len() as u8) < depth {
            self.usb
                .send(req)
                .inspect_err(|_| self.failed = true)
                .map_err(usb_error)?;
            self.in_flight += 1;
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.check()?;
        let pipelined = self.window.pending() != 0 || self.in_flight > 1;
        match self.receive(timeout).map_err(usb_error) {
            Err(e) if pipelined => {
                // Replies carry no sequence ID. Never match a late packet to
                // the next stream, or retry a command of uncertain outcome.
                self.failed = true;
                Err(Error::Io(format!("XR-DAP USB pipeline: {e}")))
            }
            Err(e) => {
                self.in_flight = 0;
                Err(e)
            }
            ok => ok,
        }
    }

    fn describe(&self) -> String {
        self.usb.describe()
    }
    fn set_packet_size(&mut self, size: usize) {
        self.usb.set_packet_size(size)
    }
    fn control(&mut self, req: &[u8]) -> Result<Option<Vec<u8>>> {
        self.check()?;
        self.usb.control(req).map_err(usb_error)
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
            let mut t = Pipeline::new(Fifo::default(), window.clone());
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
            assert_eq!(t.usb.sent, limit + 1);
            assert_eq!(t.usb.peak, usize::from(limit));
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
            let mut t = Pipeline::new(Fifo::default(), Arc::default());
            t.window.set(4);
            t.send(READ).unwrap();
            if timeout {
                t.usb.queue.clear();
            } else {
                t.usb.queue[0][0] = 0x81;
            }
            assert!(matches!(t.recv(Duration::ZERO), Err(Error::Io(_))));
            assert!(t.send(&[0x82]).is_err());
            assert_eq!(t.usb.sent, 4);
        }
    }

    #[test]
    fn real_host_decoder_drains_prefetch_across_debug_and_restarts_cleanly() {
        let sim = Sim::new();
        let mut d = XrDap::identify_usb(sim.link()).unwrap();
        assert_eq!(d.usb_depth, 1);
        d.usb_depth = 4; // simulator advertises a single credit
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
            d.usb_depth = depth;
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
