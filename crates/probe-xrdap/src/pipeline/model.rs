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
}

impl Transport for Delayed {
    fn describe(&self) -> String {
        "simulated USB".into()
    }
    fn send(&mut self, req: &[u8]) -> Result<()> {
        assert!(self.requests.len() < self.depth as usize);
        self.last = (self.last + Duration::from_micros(900))
            .max(Instant::now() + Duration::from_micros(2800));
        self.requests.push_back((self.last, req.to_vec()));
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let (at, req) = self.requests.pop_front().expect("response without request");
        thread::sleep(at.saturating_duration_since(Instant::now()));
        if req == [0, ID_PACKET_COUNT] {
            return Ok(vec![0, 1, self.depth]);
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
