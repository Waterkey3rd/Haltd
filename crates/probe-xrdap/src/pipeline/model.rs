//! Optional scheduling experiment, NOT hardware results. Run with
//! cargo test -p probe-xrdap compare_windows -- --ignored --nocapture
use super::*;
use probe_api::{
    actor::{Priority, ProbeActor},
    ConnectCfg, HardwareSampler, ProbeBackend, SampleBlock, SamplePollStats,
};
use std::{sync::Mutex, thread};
use xrdap_sim::Sim;

// Model a FIFO with 2.8 ms latency but one completion slot every 0.9 ms.
// Advance the simulator when each request reaches its completion slot.
struct Delayed {
    link: xrdap_sim::Link,
    requests: VecDeque<(Instant, Vec<u8>)>,
    last: Instant,
    depth: u8,
    // None retains the original wired USB model.
    tcp_rtt_ms: Option<u64>,
    sequence: usize,
}

impl Transport for Delayed {
    fn describe(&self) -> String {
        if self.tcp_rtt_ms.is_some() {
            "simulated TCP"
        } else {
            "simulated USB"
        }
        .into()
    }
    fn send(&mut self, req: &[u8]) -> Result<()> {
        assert!(self.requests.len() < self.depth as usize);
        let (slot_us, latency_us) = match self.tcp_rtt_ms {
            None => (900, 2800),
            Some(ms) => {
                // Repeat the same jitter sequence at all depths. Deliver FIFO
                // even when the next packet would arrive ahead of its predecessor.
                let pct = [100, 110, 90, 125, 75, 105, 95, 100];
                let delay = ms * 10 * pct[self.sequence % pct.len()];
                self.sequence += 1;
                (200, delay)
            }
        };
        self.last = (self.last + Duration::from_micros(slot_us))
            .max(Instant::now() + Duration::from_micros(latency_us));
        self.requests.push_back((self.last, req.to_vec()));
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let (at, mut req) = self.requests.pop_front().expect("response without request");
        thread::sleep(at.saturating_duration_since(Instant::now()));
        if req == [0, ID_PACKET_COUNT] {
            return Ok(vec![0, 1, self.depth]);
        }
        // Sim has no instruction execution. Model immediate re-halt on a
        // single step, retaining the driver's actual DAP request sequence.
        if self.tcp_rtt_ms.is_some()
            && req.starts_with(&[xrdap::raw::vendor::CMD_WRITE, 1])
            && req.len() == 17
            && req[6..10] == probe_api::cortex_m::DHCSR.to_le_bytes()
            && req[13] & 4 != 0
        {
            req[13] = (req[13] & !4) | 2;
        }
        self.link.send(&req)?;
        self.link.recv(timeout)
    }
}

#[test]
#[ignore = "wall-clock experiment with synthetic link delay"]
fn compare_windows() {
    for (burst, depth) in [(4, 1), (1, 1), (1, 4)] {
        let sim = Sim::new();
        sim.set_ring_bytes(32768);
        let mut device = XrDap::identify_usb(Delayed {
            link: sim.link(),
            requests: VecDeque::new(),
            last: Instant::now(),
            tcp_rtt_ms: None,
            sequence: 0,
            depth,
        })
        .unwrap();
        device
            .connect(&ConnectCfg {
                device: "STM32F407VG".into(),
                speed_khz: 24000,
                ..Default::default()
            })
            .unwrap();
        let blocks: Vec<_> = (0..32)
            .map(|i| SampleBlock {
                addr: 0x20000000 + 4 * i,
                num_bytes: 4,
            })
            .collect();
        device.start_sampling(&blocks, 160).unwrap();
        let interval = device.poll_interval().unwrap();
        let actor = ProbeActor::spawn(Box::new(device));
        let h = actor.handle();
        let stats = Arc::new(Mutex::new(SamplePollStats::default()));
        let output = stats.clone();
        let read = move |probe: &mut dyn ProbeBackend| {
            let hw = probe.hardware_sampler().unwrap();
            for _ in 0..burst {
                let s = hw.poll_samples(&mut vec![], &mut |_| {}).unwrap();
                let mut total = output.lock().unwrap();
                total.records += s.records;
                total.dropped_frames += s.dropped_frames;
                total.missing += s.missing;
                total.skipped += s.skipped;
                if s.pending_reads == 0 && (s.backlog == 0 || s.records == 0) {
                    return false;
                }
            }
            burst == 1
        };
        let task = h.periodic_drain(interval, read).unwrap();
        thread::sleep(Duration::from_millis(300));
        let before = *stats.lock().unwrap();
        let start = Instant::now();
        thread::sleep(Duration::from_secs(3));
        let end = *stats.lock().unwrap();
        let elapsed = start.elapsed().as_secs_f64();
        h.cancel(task).unwrap();
        h.call_blocking(Priority::P0, |p| {
            p.hardware_sampler().unwrap().stop_sampling()
        })
        .unwrap()
        .unwrap();
        let fps = (end.records - before.records) as f64 / elapsed;
        println!(
            "MODEL burst={burst} depth={depth} fps={fps:.1} KiB/s={:.1} drop={} skip={} missing={}",
            fps * 128. / 1024.,
            end.dropped_frames - before.dropped_frames,
            end.skipped - before.skipped,
            end.missing - before.missing
        );
        actor.shutdown().unwrap();
        assert!(!sim.is_sampling());
    }
}

#[derive(Default)]
struct Measurements {
    records: u64,
    dropped: u64,
    skipped: u64,
    backlog_max: u32,
    pending_max: u8,
}

fn p95(mut values: Vec<Duration>) -> f64 {
    values.sort_unstable();
    values[(values.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1000.
}

#[test]
#[ignore = "wall-clock model: jittered TCP, no physical Wi-Fi or instruction execution"]
fn compare_tcp_windows() {
    for rtt in [2, 5, 10] {
        for depth in [1, 2, 4] {
            let sim = Sim::new();
            sim.set_ring_bytes(32768);
            let link = Delayed {
                link: sim.link(),
                requests: VecDeque::new(),
                last: Instant::now(),
                depth: 4,
                tcp_rtt_ms: Some(rtt),
                sequence: 0,
            };
            let mut device =
                XrDap::identify_pipelined(link, TransportKind::Tcp, depth, None).unwrap();
            assert_eq!(device.pipeline_depth, depth);
            device
                .connect(&ConnectCfg {
                    device: "STM32F407VG".into(),
                    ..Default::default()
                })
                .unwrap();
            let blocks: Vec<_> = (0..32)
                .map(|i| SampleBlock {
                    addr: 0x2000_0000 + 4 * i,
                    num_bytes: 4,
                })
                .collect();
            device.start_sampling(&blocks, 160).unwrap();
            let interval = device.poll_interval().unwrap();
            let actor = ProbeActor::spawn(Box::new(device));
            let handle = actor.handle();
            let measurements = Arc::new(Mutex::new(Measurements::default()));
            let out = measurements.clone();
            let mut last_tick = None;
            let task = handle
                .periodic_drain(interval, move |probe| {
                    let s = probe
                        .hardware_sampler()
                        .unwrap()
                        .poll_samples(&mut vec![], &mut |f| {
                            if let Some(last) = last_tick {
                                assert!(f.timestamp_ticks > last, "duplicate or reordered sample");
                            }
                            last_tick = Some(f.timestamp_ticks);
                        })
                        .unwrap();
                    let mut m = out.lock().unwrap();
                    m.records += s.records;
                    m.dropped += u64::from(s.dropped_frames);
                    m.skipped += u64::from(s.skipped);
                    m.backlog_max = m.backlog_max.max(s.backlog);
                    m.pending_max = m.pending_max.max(s.pending_reads);
                    s.pending_reads != 0 || (s.records != 0 && s.backlog != 0)
                })
                .unwrap();
            thread::sleep(Duration::from_millis(200));
            *measurements.lock().unwrap() = Measurements::default();
            let start = Instant::now();
            let mut halt = Vec::new();
            let mut step = Vec::new();
            for n in 1..=20 {
                thread::sleep(
                    (start + Duration::from_millis(100 * n))
                        .saturating_duration_since(Instant::now()),
                );
                let before = Instant::now();
                handle
                    .call_blocking(Priority::P0, |p| p.halt())
                    .unwrap()
                    .unwrap();
                halt.push(before.elapsed());
                let before = Instant::now();
                handle
                    .call_blocking(Priority::P0, |p| p.step_instr())
                    .unwrap()
                    .unwrap();
                step.push(before.elapsed());
                handle
                    .call_blocking(Priority::P0, |p| p.resume())
                    .unwrap()
                    .unwrap();
            }
            handle.cancel(task).unwrap();
            let m = std::mem::take(&mut *measurements.lock().unwrap());
            let fps = m.records as f64 / start.elapsed().as_secs_f64();
            let tail = handle
                .call_blocking(Priority::P0, |p| {
                    p.hardware_sampler().unwrap().stop_and_drain(&mut |_| {})
                })
                .unwrap()
                .unwrap();
            assert_eq!((tail.backlog, tail.pending_reads), (0, 0));
            assert!(m.records > 0 && m.pending_max < depth);
            println!("TCP_MODEL rtt_ms={rtt} depth={depth} fps={fps:.1} records={} drop={} skip={} backlog_max={} pending_max={} halt_p95_ms={:.2} step_p95_ms={:.2}",
                m.records,m.dropped,m.skipped,m.backlog_max,m.pending_max,p95(halt),p95(step));
            actor.shutdown().unwrap();
        }
    }
}
