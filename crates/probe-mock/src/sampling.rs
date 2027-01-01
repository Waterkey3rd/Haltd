//! Simulated hardware sampler and raw HSS stream.
use super::*;

impl HardwareSampler for MockProbe {
    fn sample_caps(&mut self) -> Result<SampleCaps> {
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => Ok(SampleCaps {
                max_item_bytes: 0,
                kind: SampleSourceKind::JLinkHss,
                max_blocks: 8,
                max_freq_hz: self.capabilities.max_sample_rate_hz,
                min_freq_hz: 20,
                word_aligned: true,
                merge_gap_bytes: 32,
                block_overhead_bytes: 8,
                clock_tick_ns: 1000.0,
                delivery_latency_ns: 0,
                read_interval: Duration::from_millis(10),
            }),
            SampleSourceKind::ProbeTimed => Ok(SampleCaps {
                max_blocks: 16,
                max_freq_hz: self.capabilities.max_sample_rate_hz,
                ..SampleCaps::default()
            }),
        }
    }

    fn start_sampling(&mut self, blocks: &[SampleBlock], period_us: u32) -> Result<()> {
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => {
                let hss_blocks: Vec<HssBlock> = blocks
                    .iter()
                    .map(|b| HssBlock {
                        addr: b.addr,
                        num_bytes: b.num_bytes,
                    })
                    .collect();
                self.hss_start(&hss_blocks, period_us, HSS_FLAG_TIMESTAMP_US)
            }
            SampleSourceKind::ProbeTimed => {
                self.timed_running = true;
                self.timed_blocks = blocks.to_vec();
                Ok(())
            }
        }
    }

    fn poll_samples(
        &mut self,
        scratch: &mut Vec<u8>,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        if self.inject_disconnect.load(Ordering::SeqCst) {
            return Err(ProbeError::NotConnected);
        }
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => {
                let payload_len = self
                    .hss
                    .as_ref()
                    .ok_or_else(|| ProbeError::Other("HSS has not been started".to_owned()))?
                    .blocks
                    .iter()
                    .map(|b| b.num_bytes as usize)
                    .sum::<usize>();
                let record_size = HSS_RECORD_HEADER_BYTES + payload_len;
                if scratch.len() < record_size * 16 {
                    scratch.resize(record_size * 16, 0);
                }
                let n = self.hss_read(scratch)?;
                let whole = n - (n % record_size);
                let mut records = 0u64;
                for record in scratch[..whole].chunks_exact(record_size) {
                    let ts = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
                    on_frame(SampleFrame {
                        host_unix_us: None,
                        missing: &[],
                        timestamp_ticks: u64::from(ts),
                        payload: &record[HSS_RECORD_HEADER_BYTES..],
                    });
                    records += 1;
                }
                Ok(SamplePollStats {
                    records,
                    dropped_frames: 0,
                    ..Default::default()
                })
            }
            SampleSourceKind::ProbeTimed => {
                if !self.timed_running {
                    return Err(ProbeError::Other(
                        "hardware sampling has not been started".to_owned(),
                    ));
                }
                let mut records = 0u64;
                while let Some((timestamp_ticks, payload)) = self.timed_frames.pop_front() {
                    on_frame(SampleFrame {
                        host_unix_us: None,
                        missing: &[],
                        timestamp_ticks,
                        payload: &payload,
                    });
                    records += 1;
                }
                let dropped_frames = std::mem::take(&mut self.timed_dropped);
                Ok(SamplePollStats {
                    records,
                    dropped_frames,
                    ..Default::default()
                })
            }
        }
    }

    fn stop_sampling(&mut self) -> Result<()> {
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => self.hss_stop(),
            SampleSourceKind::ProbeTimed => {
                self.timed_running = false;
                self.timed_blocks.clear();
                Ok(())
            }
        }
    }
}

impl HssApi for MockProbe {
    fn hss_caps(&mut self) -> Result<HssCaps> {
        Ok(HssCaps {
            max_blocks: 8,
            max_freq_hz: 1_000_000,
            caps: 0,
            raw: [0; 8],
        })
    }

    fn hss_start(&mut self, blocks: &[HssBlock], period_us: u32, flags: u32) -> Result<()> {
        self.hss = Some(HssRun {
            blocks: blocks.to_vec(),
            period_us,
            timestamps: flags & HSS_FLAG_TIMESTAMP_US != 0,
            sequence: 0,
        });
        Ok(())
    }

    fn hss_read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.inject_disconnect.load(Ordering::SeqCst) {
            return Err(ProbeError::NotConnected);
        }
        let run = self
            .hss
            .as_ref()
            .ok_or_else(|| ProbeError::Other("HSS has not been started".to_owned()))?;
        let payload: usize = run.blocks.iter().map(|b| b.num_bytes as usize).sum();
        let record_size = payload + HSS_RECORD_HEADER_BYTES;
        let capacity = u32::try_from(buf.len() / record_size).unwrap_or(u32::MAX);
        let auto = self.hss_auto;
        if let Some(auto) = auto {
            self.pending_hss_records += auto.records_per_read;
        }
        let records = self.pending_hss_records.min(capacity);
        self.pending_hss_records -= records;

        let blocks = run.blocks.clone();
        let (period_us, timestamps) = (run.period_us, run.timestamps);
        let mut sequence = run.sequence;
        let mut written = 0;
        for _ in 0..records {
            if let Some(auto) = auto {
                let (region, offset) = self.range(auto.counter_addr, 4)?;
                let bytes = &mut self.regions[region].data[offset..offset + 4];
                let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                bytes.copy_from_slice(&value.wrapping_add(auto.step).to_le_bytes());
            }
            let header = if timestamps {
                sequence.wrapping_mul(period_us)
            } else {
                sequence
            };
            buf[written..written + 4].copy_from_slice(&header.to_le_bytes());
            written += HSS_RECORD_HEADER_BYTES;
            for block in &blocks {
                let (region, offset) = self.range(block.addr, block.num_bytes as usize)?;
                let end = offset + block.num_bytes as usize;
                buf[written..written + block.num_bytes as usize]
                    .copy_from_slice(&self.regions[region].data[offset..end]);
                written += block.num_bytes as usize;
            }
            sequence = sequence.wrapping_add(1);
        }
        if let Some(run) = self.hss.as_mut() {
            run.sequence = sequence;
        }
        Ok(written)
    }

    fn hss_stop(&mut self) -> Result<()> {
        self.hss = None;
        Ok(())
    }
}
