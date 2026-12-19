//! Read-only P0 baseline. Compare the same two operations directly and through
//! the production actor. No change to the actor's scheduling or normal jlbench run.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::{
    AccessWidth, Histogram, HistogramSummary, Probe, ProbeExt, ProbeInfo, SampleBlock,
    SampleSourceKind, TargetInfo,
};
use serde::Serialize;

const WATCH_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Serialize)]
pub struct Baseline {
    probe: ProbeInfo,
    target: TargetInfo,
    ram_addr: u32,
    period_us: u32,
    watch_interval_ms: u128,
    direct: Operations<HistogramSummary>,
    actor: Vec<Phase>,
}

#[derive(Serialize, Default)]
struct Operations<T> {
    read_u32: T,
    is_halted: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Load {
    Idle,
    Hss,
    HssWatch,
}

#[derive(Serialize)]
struct Phase {
    load: Load,
    seconds: f64,
    p0: Operations<Timing>,
    hss_polls: u64,
    hss_records: u64,
    hss_overruns: u64,
    watch_reads: u64,
}

#[derive(Serialize)]
struct Timing {
    round_trip: HistogramSummary,
    execution: HistogramSummary,
}

#[derive(Default)]
struct Samples(Vec<Duration>);

impl Samples {
    // The normal histogram uses log2 buckets. Use actual nearest ranks for
    // regression comparisons: a 5% change can stay inside the same bucket.
    fn summary(mut self) -> HistogramSummary {
        let mut histogram = Histogram::default();
        for &d in &self.0 {
            histogram.record(d);
        }
        self.0.sort_unstable();
        let rank = |percent: usize| {
            let i = (self.0.len() * percent).div_ceil(100);
            self.0[i - 1].as_micros() as u64
        };
        HistogramSummary {
            p50_us: rank(50),
            p99_us: rank(99),
            ..histogram.summary()
        }
    }
}

#[derive(Clone, Copy)]
enum Op {
    Read(u32),
    Halted,
}

impl Op {
    fn measure(self, probe: &mut dyn Probe) -> probe_api::Result<Duration> {
        let start = Instant::now();
        match self {
            Self::Read(addr) => {
                probe.read_u32(addr)?;
            }
            Self::Halted => {
                probe.is_halted()?;
            }
        }
        Ok(start.elapsed())
    }
}

#[derive(Default)]
struct Calls {
    round_trip: Samples,
    execution: Samples,
}

impl Calls {
    fn record(&mut self, handle: &ProbeHandle, op: Op) -> Result<()> {
        let start = Instant::now();
        let execution = handle.call_blocking(Priority::P0, move |p| op.measure(p))??;
        self.round_trip.0.push(start.elapsed());
        self.execution.0.push(execution);
        Ok(())
    }

    fn finish(self) -> Timing {
        Timing {
            round_trip: self.round_trip.summary(),
            execution: self.execution.summary(),
        }
    }
}

#[derive(Default)]
struct Background {
    records: u64,
    error: Option<probe_api::ProbeError>,
}

fn register_load(
    handle: &ProbeHandle,
    addr: u32,
    interval: Duration,
    watch: bool,
    background: &Arc<Mutex<Background>>,
) -> Result<()> {
    let state = background.clone();
    let mut scratch = vec![0; 64 * 1024];
    handle.periodic(Priority::P1, interval, move |probe| {
        let poll = probe
            .hardware_sampler()
            .ok_or(probe_api::ProbeError::NotConnected)
            .and_then(|hw| hw.poll_samples(&mut scratch, &mut |_| {}));
        let mut bg = state.lock().expect("baseline counters");
        match poll {
            Ok(stats) => bg.records += stats.records,
            Err(error) => {
                bg.error.get_or_insert(error);
            }
        }
    })?;
    if watch {
        // Model a single CachedMemory line per Live Watch refresh, not a UI client.
        let state = background.clone();
        handle.periodic(Priority::P3, WATCH_INTERVAL, move |probe| {
            if let Err(error) = probe.read_mem(addr, &mut [0; 64], AccessWidth::Auto) {
                state
                    .lock()
                    .expect("baseline counters")
                    .error
                    .get_or_insert(error);
            }
        })?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub struct Settings {
    addr: u32,
    iterations: usize,
    period_us: u32,
    duration: Duration,
}

fn phase(mut probe: Box<dyn Probe>, cfg: Settings, load: Load) -> Result<(Box<dyn Probe>, Phase)> {
    let hss = load != Load::Idle;
    let watch = load == Load::HssWatch;
    let mut interval = None;
    if hss {
        let hw = probe.hardware_sampler().context("HSS unavailable")?;
        let caps = hw.sample_caps()?;
        ensure!(
            caps.kind == SampleSourceKind::JLinkHss,
            "expected J-Link HSS"
        );
        ensure!(!caps.read_interval.is_zero(), "invalid HSS read interval");
        hw.start_sampling(
            &[SampleBlock {
                addr: cfg.addr,
                num_bytes: 4,
            }],
            cfg.period_us,
        )?;
        interval = Some(caps.read_interval);
    }

    let actor = ProbeActor::spawn(probe);
    let handle = actor.handle();
    let bg = Arc::new(Mutex::new(Background::default()));
    let mut calls = Operations::<Calls>::default();
    let start = Instant::now();
    let measured = (|| -> Result<()> {
        if let Some(interval) = interval {
            register_load(&handle, cfg.addr, interval, watch, &bg)?;
        }
        // Spread requests over the load window, instead of finishing all P0
        // requests before the first background tick.
        for i in 1..=cfg.iterations {
            // Avoid locking the default 200 samples to every fifth 10 ms drain.
            let due = cfg
                .duration
                .mul_f64(i as f64 / (cfg.iterations as f64 + 1.0));
            std::thread::sleep(due.saturating_sub(start.elapsed()));
            calls.read_u32.record(&handle, Op::Read(cfg.addr))?;
            calls.is_halted.record(&handle, Op::Halted)?;
            if let Some(error) = bg.lock().expect("baseline counters").error.take() {
                return Err(error.into());
            }
        }
        std::thread::sleep(cfg.duration.saturating_sub(start.elapsed()));
        Ok(())
    })();
    let seconds = start.elapsed().as_secs_f64();
    // Join before stopping HSS: no cancelled callback can run on a stopped stream.
    let mut probe = actor.shutdown()?;
    if hss {
        probe
            .hardware_sampler()
            .context("HSS disappeared")?
            .stop_sampling()?;
    }
    measured?;
    let mut bg = bg.lock().expect("baseline counters");
    if let Some(error) = bg.error.take() {
        return Err(error.into());
    }
    let stats = handle.stats();
    let p1 = &stats[Priority::P1 as usize];
    let watch_reads = stats[Priority::P3 as usize].executed;
    ensure!(!hss || bg.records > 0, "HSS returned no records");
    ensure!(!watch || watch_reads > 0, "Watch load did not run");
    Ok((
        probe,
        Phase {
            load,
            seconds,
            p0: Operations {
                read_u32: calls.read_u32.finish(),
                is_halted: calls.is_halted.finish(),
            },
            hss_polls: p1.executed,
            hss_records: bg.records,
            hss_overruns: p1.overruns,
            watch_reads,
        },
    ))
}

impl Settings {
    pub fn new(addr: u32, iterations: usize, period_us: u32, duration: Duration) -> Result<Self> {
        ensure!(
            iterations > 0 && period_us > 0 && !duration.is_zero(),
            "iterations, HSS period and duration must be positive"
        );
        ensure!(
            addr.is_multiple_of(4) && addr.checked_add(63).is_some(),
            "expected 64 readable bytes at a word-aligned RAM address"
        );
        Ok(Self {
            addr,
            iterations,
            period_us,
            duration,
        })
    }
}

pub fn run(mut probe: Box<dyn Probe>, target: TargetInfo, cfg: Settings) -> Result<Baseline> {
    let Settings {
        addr,
        iterations,
        period_us,
        ..
    } = cfg;
    let info = probe.info();
    let mut direct = Operations::<Samples>::default();
    for _ in 0..iterations {
        direct
            .read_u32
            .0
            .push(Op::Read(addr).measure(probe.as_mut())?);
        direct.is_halted.0.push(Op::Halted.measure(probe.as_mut())?);
    }
    let mut actor = Vec::new();
    for load in [Load::Idle, Load::Hss, Load::HssWatch] {
        let (returned, sample) =
            phase(probe, cfg, load).with_context(|| format!("actor baseline: {load:?}"))?;
        probe = returned;
        actor.push(sample);
    }
    Ok(Baseline {
        probe: info,
        target,
        ram_addr: addr,
        period_us,
        watch_interval_ms: WATCH_INTERVAL.as_millis(),
        direct: Operations {
            read_u32: direct.read_u32.summary(),
            is_halted: direct.is_halted.summary(),
        },
        actor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use probe_mock::MockProbe;

    const RAM: u32 = 0x2000_0000;

    fn settings() -> Settings {
        Settings::new(RAM, 5, 1000, Duration::from_millis(50)).unwrap()
    }

    fn mock(size: usize) -> Box<MockProbe> {
        let mut probe = Box::new(MockProbe::new());
        probe.add_region(RAM, vec![0; size]);
        probe.set_hss_auto(10, RAM, 1);
        probe
    }

    #[test]
    fn measures_both_p0_operations_under_each_load() {
        let result = run(mock(64), TargetInfo::default(), settings()).unwrap();
        assert_eq!(result.direct.read_u32.count, 5);
        assert_eq!(result.direct.is_halted.count, 5);
        assert_eq!(result.actor.len(), 3);
        for phase in &result.actor {
            for op in [&phase.p0.read_u32, &phase.p0.is_halted] {
                assert_eq!(op.round_trip.count, 5);
                assert_eq!(op.execution.count, 5);
                assert!(op.round_trip.p50_us >= op.execution.p50_us);
                assert!(op.round_trip.p99_us >= op.execution.p99_us);
            }
            assert_eq!(phase.hss_polls > 0, phase.load != Load::Idle);
            assert_eq!(phase.hss_records, phase.hss_polls * 10);
            assert_eq!(phase.watch_reads > 0, phase.load == Load::HssWatch);
        }
        let json = serde_json::to_value(result).unwrap();
        assert_eq!(json["actor"][2]["load"], "hss_watch");
    }

    #[test]
    fn hss_stops_before_returning_probe() {
        let (mut probe, _) = phase(mock(64), settings(), Load::Hss).unwrap();
        assert!(probe
            .hardware_sampler()
            .unwrap()
            .poll_samples(&mut vec![], &mut |_| {})
            .is_err());
    }

    #[test]
    fn failed_watch_cannot_be_reported_as_a_successful_phase() {
        // The word read and HSS succeed, but a 64-byte watch line is not mapped.
        let error = phase(mock(4), settings(), Load::HssWatch).err().unwrap();
        assert!(matches!(
            error.downcast_ref::<probe_api::ProbeError>(),
            Some(probe_api::ProbeError::Memory { len: 64, .. })
        ));
    }

    #[test]
    fn empty_stream_does_not_count_as_load() {
        let mut probe = MockProbe::new();
        probe.add_region(RAM, vec![0; 64]);
        let err = phase(Box::new(probe), settings(), Load::Hss).err().unwrap();
        assert!(err.to_string().contains("no records"));
    }

    #[test]
    fn nearest_rank_not_log_bucket_upper_bound() {
        let s = Samples((1..=100).rev().map(Duration::from_micros).collect()).summary();
        assert_eq!((s.count, s.p50_us, s.p99_us, s.max_us), (100, 50, 99, 100));
    }

    #[test]
    fn baseline_is_opt_in_and_rejects_invalid_or_intrusive_runs() {
        let normal = crate::Cli::try_parse_from(["jlbench"]).unwrap();
        let baseline = crate::Cli::try_parse_from(["jlbench", "--actor-baseline"]).unwrap();
        assert!(!normal.actor_baseline && baseline.actor_baseline);
        assert_eq!(normal.out.to_str(), Some("jlbench-report.json"));
        assert_eq!(baseline.out.to_str(), Some("jlbench-actor-baseline.json"));
        for flag in ["--allow-flash", "--allow-halt"] {
            assert!(crate::Cli::try_parse_from(["jlbench", "--actor-baseline", flag]).is_err());
        }
        let t = Duration::from_secs(1);
        assert!(Settings::new(RAM, 0, 1000, t).is_err());
        assert!(Settings::new(RAM, 10, 0, t).is_err());
        assert!(Settings::new(RAM, 10, 1000, Duration::ZERO).is_err());
        assert!(Settings::new(RAM + 1, 10, 1000, t).is_err());
        assert!(Settings::new(u32::MAX - 3, 10, 1000, t).is_err());
    }
}
