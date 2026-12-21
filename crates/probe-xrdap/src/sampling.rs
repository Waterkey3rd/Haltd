//! One Host sampler per actor. Counters are cumulative in the wire protocol.
use super::{driver, XrDap};
use probe_api::{
    HardwareSampler, ProbeError, Result, SampleBlock, SampleCaps, SampleFrame, SamplePollStats,
    SampleSourceKind,
};
use std::time::{Duration, Instant};
use xrdap::{
    watch::{HostFrame, SamplerState, Stats, Var},
    Item,
};

/// Hold `depth = 1` briefly after congestion before re-expanding the pipeline.
const CONGESTION_COOLDOWN: Duration = Duration::from_millis(500);

// Heuristics from the 10 MHz 1:1 overload test, not a diagnosis.
// Neither condition indicates a USB disconnect or changes the sampling clock.
pub(super) fn radio_pressure(rtt: Duration, stats: &SamplePollStats) -> bool {
    rtt >= Duration::from_millis(25) || (stats.skipped != 0 && stats.dropped_frames != 0)
}

// A full ring alone can mean the host needs MORE outstanding reads.
// Only simultaneous probe skips and drops trigger TCP cooldown. A poll
// served from prefetched data is not a network RTT measurement.
pub(super) fn tcp_pressure(stats: &SamplePollStats) -> bool {
    stats.skipped != 0 && stats.dropped_frames != 0
}

fn is_radio_busy(e: &xrdap::Error) -> bool {
    matches!(e, xrdap::Error::Status { status: 0xFF, .. })
}

pub(super) struct Stream {
    state: SamplerState,
    previous: Stats,
    payload: Vec<u8>,
    missing: Vec<usize>,
    congested_until: Option<Instant>,
}

impl Stream {
    fn emit(
        &mut self,
        frames: Vec<HostFrame>,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<()> {
        for frame in frames {
            self.missing.clear();
            let mut offset = 0;
            if frame.values.len() != self.state.items().len() {
                return Err(ProbeError::Other("XR-DAP sample count".into()));
            }
            for (v, item) in frame.values.into_iter().zip(self.state.items()) {
                let end = offset + item.item.size as usize;
                match v {
                    Some(Some(data)) if data.len() == end - offset => {
                        self.payload[offset..end].copy_from_slice(&data)
                    }
                    Some(Some(_)) => return Err(ProbeError::Other("XR-DAP sample width".into())),
                    _ => self.missing.push(offset),
                }
                offset = end;
            }
            on_frame(SampleFrame {
                timestamp_ticks: frame.probe_us,
                host_unix_us: Some(frame.host_unix_us),
                payload: &self.payload,
                missing: &self.missing,
            });
        }
        Ok(())
    }

    fn delta(&mut self) -> SamplePollStats {
        let s = self.state.stats();
        let last = std::mem::replace(&mut self.previous, s);
        SamplePollStats {
            records: s.frames.wrapping_sub(last.frames),
            dropped_frames: s.dropped.wrapping_sub(last.dropped),
            skipped: s.skipped.wrapping_sub(last.skipped),
            missing: s.missing.wrapping_sub(last.missing),
            failed_values: s.failed_values.wrapping_sub(last.failed_values),
            backlog: s.backlog,
            pending_reads: 0,
            ring_bytes: s.ring_bytes,
            sampling: Some(self.state.sampling_on_probe()),
        }
    }
}

impl HardwareSampler for XrDap {
    fn sample_caps(&mut self) -> Result<SampleCaps> {
        let p = self.attached()?;
        let info = p.vendor_info().map_err(driver)?;
        if info.features & 4 == 0 {
            return Err(ProbeError::Unsupported("XR-DAP sampling".into()));
        }
        // SUB_START: 8-byte header, 11-byte direct item + divider and phase.
        let fit = p.packet_size().saturating_sub(8) / 15;
        Ok(SampleCaps {
            kind: SampleSourceKind::ProbeTimed,
            max_blocks: u32::from(info.max_items).min(fit as u32),
            max_item_bytes: if info.features & 8 != 0 { 8 } else { 4 },
            max_freq_hz: 100_000,
            min_freq_hz: 1,
            ..Default::default()
        })
    }

    fn start_sampling(&mut self, blocks: &[SampleBlock], period_us: u32) -> Result<()> {
        self.flash_state.ensure_ready()?;
        if self.stream.is_some() {
            return Err(ProbeError::ProbeBusy {
                detail: "active XR-DAP sampler".into(),
            });
        }
        let caps = self.sample_caps()?;
        if blocks.is_empty() || blocks.len() > caps.max_blocks as usize || period_us < 10 {
            return Err(ProbeError::Unsupported(
                "XR-DAP sampling layout or period".into(),
            ));
        }
        let mut vars = Vec::with_capacity(blocks.len());
        let mut bytes = 0;
        for (i, b) in blocks.iter().enumerate() {
            let n = b.num_bytes;
            if !n.is_power_of_two()
                || n > caps.max_item_bytes
                || !b.addr.is_multiple_of(n.min(4))
                || b.addr.checked_add(n - 1).is_none()
            {
                return Err(ProbeError::Unsupported(
                    "XR-DAP sample width or address".into(),
                ));
            }
            bytes += n as usize;
            vars.push(Var {
                item: Item::direct(i as u16, n as u8, b.addr),
                div: 1,
                phase: Some(0),
            });
        }
        let state =
            SamplerState::start(self.attached()?, vars, period_us, false).map_err(driver)?;
        self.window.set(1);
        self.stream = Some(Stream {
            state,
            previous: Stats::default(),
            payload: vec![0; bytes],
            missing: Vec::new(),
            congested_until: None,
        });
        Ok(())
    }
    fn poll_interval(&self) -> Option<Duration> {
        self.stream
            .as_ref()
            .map(|s| s.state.poll_interval().min(Duration::from_millis(5)))
    }
    fn poll_samples(
        &mut self,
        _scratch: &mut Vec<u8>,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        let radio = self.paired_usb();
        let tcp = self.info.transport == probe_api::TransportKind::Tcp;
        let s = self.stream.as_mut().ok_or(ProbeError::NotConnected)?;
        let probe = Self::unique(&mut self.probe)?;
        let start = radio.then(Instant::now);
        let (frames, remaining) = match s.state.poll(probe) {
            Ok(pair) => pair,
            Err(e) if !tcp && is_radio_busy(&e) => {
                // Remote SWD starvation delayed the bridge past its forwarding
                // timeout (0xFF). Collapse to depth=1 immediately so queued
                // requests do not cascade on an overloaded link.
                self.window.set(1);
                s.congested_until = Some(Instant::now() + CONGESTION_COOLDOWN);
                let pending = self.window.pending();
                if pending > 0 {
                    return Ok(SamplePollStats {
                        pending_reads: pending,
                        ..s.delta()
                    });
                }
                return Err(ProbeError::Timeout {
                    op: "XR-DAP SUB_READ".into(),
                    detail: "status 0xFF; check the radio link; if SWD is overloaded, reduce \
                             channels or sample rate"
                        .into(),
                });
            }
            Err(e) => return Err(driver(e)),
        };
        let elapsed = start.map(|t| t.elapsed()); // exclude the consumer callback
        let pending = self.window.pending();
        s.emit(frames, on_frame)?;
        let stats = s.delta();
        if (tcp && tcp_pressure(&stats)) || elapsed.is_some_and(|rtt| radio_pressure(rtt, &stats)) {
            s.congested_until = Some(Instant::now() + CONGESTION_COOLDOWN);
        }
        let cooled = s
            .congested_until
            .is_none_or(|until| Instant::now() >= until);
        // Grow only on real pressure. Keep the window warm while replies are
        // well filled; an empty response always stops speculative refills.
        let busy = stats.records != 0
            && (remaining != 0
                || (pending != 0
                    && (stats.records as usize) * s.payload.len()
                        >= probe.packet_size().min(1024) / 2));
        self.window.set(if busy && cooled {
            self.pipeline_depth
        } else {
            1
        });
        Ok(SamplePollStats {
            pending_reads: pending,
            ..stats
        })
    }
    fn stop_and_drain(
        &mut self,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        let tcp = self.info.transport == probe_api::TransportKind::Tcp;
        let Some(s) = self.stream.as_mut() else {
            return Ok(SamplePollStats::default());
        };
        // Consume every prefetched reply before STOP, including empty or 0xFF
        // replies. Only then is Host's remaining == 0 termination rule safe.
        self.window.set(1);
        let probe = Self::unique(&mut self.probe)?;
        for _ in 0..self.window.pending() {
            match s.state.poll(probe) {
                Ok((frames, _)) => s.emit(frames, on_frame)?,
                Err(e) if !tcp && is_radio_busy(&e) => {}
                Err(e) => return Err(driver(e)),
            }
        }
        // Retry SUB_STOP briefly if a SWD-starved remote returned 0xFF.
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(40));
            }
            match s.state.stop_sampling(probe) {
                Ok(()) => break,
                Err(e) if !tcp && is_radio_busy(&e) && attempt < 2 => continue,
                Err(e) => return Err(driver(e)),
            }
        }
        let mut retries = 0u8;
        for _ in 0..64 {
            match s.state.poll(probe) {
                Ok((frames, remaining)) => {
                    let empty = frames.is_empty();
                    s.emit(frames, on_frame)?;
                    if remaining == 0 || empty {
                        break;
                    }
                }
                Err(e) if !tcp && is_radio_busy(&e) && retries < 2 => {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => return Err(driver(e)),
            }
        }
        let stats = s.delta();
        if stats.backlog != 0 || stats.sampling == Some(true) {
            return Err(ProbeError::Other("XR-DAP tail not drained".into()));
        }
        self.stream = None;
        Ok(stats)
    }
    fn stop_sampling(&mut self) -> Result<()> {
        self.stop_and_drain(&mut |_| {}).map(|_| ())
    }
}
