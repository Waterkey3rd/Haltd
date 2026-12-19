use std::time::Duration;

use probe_api::{
    HardwareSampler, HssApi, HssBlock, HssCaps, Result, SampleBlock, SampleCaps, SampleFrame,
    SamplePollStats, SampleSourceKind, HSS_FLAG_TIMESTAMP_US, HSS_RECORD_HEADER_BYTES,
};

use crate::ffi::{HssBlockDesc, HssCapsRaw};
use crate::jlink::{call_error, dll, JLink};

const HSS_READ_BUF: usize = 64 * 1024;
const HSS_DELIVERY_LATENCY_NS: i64 = 3_000_000;

impl HardwareSampler for JLink {
    fn sample_caps(&mut self) -> Result<SampleCaps> {
        let raw = query_hss_caps(self)?;
        Ok(SampleCaps {
            max_item_bytes: 0,
            kind: SampleSourceKind::JLinkHss,
            max_blocks: raw.max_blocks,
            max_freq_hz: raw.max_freq_hz,
            min_freq_hz: 20,
            word_aligned: true,
            merge_gap_bytes: 32,
            block_overhead_bytes: 8,
            clock_tick_ns: 1000.0,
            delivery_latency_ns: HSS_DELIVERY_LATENCY_NS,
            read_interval: Duration::from_millis(10),
        })
    }

    fn start_sampling(&mut self, blocks: &[SampleBlock], period_us: u32) -> Result<()> {
        let descriptors: Vec<HssBlockDesc> = blocks
            .iter()
            .map(|block| HssBlockDesc {
                addr: block.addr,
                num_bytes: block.num_bytes,
                flags: 0,
                reserved: 0,
            })
            .collect();
        self.hss_payload_bytes = blocks.iter().map(|block| block.num_bytes as usize).sum();
        self.hss_partial.clear();
        let code = dll!(
            self,
            JLINK_HSS_Start(
                descriptors.as_ptr(),
                descriptors.len() as i32,
                period_us as i32,
                HSS_FLAG_TIMESTAMP_US as i32,
            )
        );
        if code < 0 {
            return Err(call_error("JLINK_HSS_Start", code));
        }
        Ok(())
    }

    fn poll_samples(
        &mut self,
        scratch: &mut Vec<u8>,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        if scratch.len() < HSS_READ_BUF {
            scratch.resize(HSS_READ_BUF, 0);
        }
        let partial_len = self.hss_partial.len();
        if partial_len >= scratch.len() {
            scratch.resize(partial_len + HSS_READ_BUF, 0);
        }
        if partial_len > 0 {
            scratch[..partial_len].copy_from_slice(&self.hss_partial);
        }
        let read_len = {
            let dst = &mut scratch[partial_len..];
            let code = dll!(self, JLINK_HSS_Read(dst.as_mut_ptr(), dst.len() as u32));
            if code < 0 {
                return Err(call_error("JLINK_HSS_Read", code));
            }
            code as usize
        };
        let total = partial_len + read_len;
        let records = unpack_hss_records(
            &scratch[..total],
            self.hss_payload_bytes,
            &mut self.hss_partial,
            on_frame,
        );
        Ok(SamplePollStats {
            records,
            dropped_frames: 0,
            ..Default::default()
        })
    }

    fn stop_sampling(&mut self) -> Result<()> {
        self.hss_partial.clear();
        self.hss_payload_bytes = 0;
        let code = dll!(self, JLINK_HSS_Stop());
        if code < 0 {
            return Err(call_error("JLINK_HSS_Stop", code));
        }
        Ok(())
    }
}

pub(crate) fn unpack_hss_records(
    bytes: &[u8],
    payload_bytes: usize,
    partial: &mut Vec<u8>,
    on_frame: &mut dyn FnMut(SampleFrame<'_>),
) -> u64 {
    let record_size = HSS_RECORD_HEADER_BYTES + payload_bytes;
    let whole = bytes.len() - (bytes.len() % record_size);
    let mut records = 0u64;
    for record in bytes[..whole].chunks_exact(record_size) {
        let timestamp_ticks = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
        on_frame(SampleFrame {
            host_unix_us: None,
            missing: &[],
            timestamp_ticks: u64::from(timestamp_ticks),
            payload: &record[HSS_RECORD_HEADER_BYTES..],
        });
        records += 1;
    }
    partial.clear();
    partial.extend_from_slice(&bytes[whole..]);
    records
}

fn query_hss_caps(jlink: &mut JLink) -> Result<HssCaps> {
    let mut raw = HssCapsRaw::default();
    let code = dll!(jlink, JLINK_HSS_GetCaps(&mut raw));
    if code < 0 {
        return Err(call_error("JLINK_HSS_GetCaps", code));
    }
    Ok(HssCaps {
        max_blocks: raw.words[0],
        max_freq_hz: raw.words[1],
        caps: raw.words[2],
        raw: raw.words,
    })
}

impl HssApi for JLink {
    fn hss_caps(&mut self) -> Result<HssCaps> {
        query_hss_caps(self)
    }

    fn hss_start(&mut self, blocks: &[HssBlock], period_us: u32, flags: u32) -> Result<()> {
        let descriptors: Vec<HssBlockDesc> = blocks
            .iter()
            .map(|block| HssBlockDesc {
                addr: block.addr,
                num_bytes: block.num_bytes,
                flags: 0,
                reserved: 0,
            })
            .collect();
        let code = dll!(
            self,
            JLINK_HSS_Start(
                descriptors.as_ptr(),
                descriptors.len() as i32,
                period_us as i32,
                flags as i32,
            )
        );
        if code < 0 {
            return Err(call_error("JLINK_HSS_Start", code));
        }
        Ok(())
    }

    fn hss_read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let code = dll!(self, JLINK_HSS_Read(buf.as_mut_ptr(), buf.len() as u32));
        if code < 0 {
            return Err(call_error("JLINK_HSS_Read", code));
        }
        Ok(code as usize)
    }

    fn hss_stop(&mut self) -> Result<()> {
        let code = dll!(self, JLINK_HSS_Stop());
        if code < 0 {
            return Err(call_error("JLINK_HSS_Stop", code));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_hss_records_handles_partial_tail_across_calls() {
        let mut full = Vec::new();
        full.extend_from_slice(&1000u32.to_le_bytes());
        full.extend_from_slice(&[1, 2, 3, 4]);
        full.extend_from_slice(&2000u32.to_le_bytes());
        full.extend_from_slice(&[5, 6, 7, 8]);

        let (first, rest) = full.split_at(10); // 1 full record (8 B) + 2 bytes of second header
        let mut partial = Vec::new();
        let mut frames = Vec::new();

        let n1 = unpack_hss_records(first, 4, &mut partial, &mut |frame| {
            frames.push((frame.timestamp_ticks, frame.payload.to_vec()));
        });
        assert_eq!(n1, 1);
        assert_eq!(partial.len(), 2);

        let mut combined = partial.clone();
        combined.extend_from_slice(rest);
        let n2 = unpack_hss_records(&combined, 4, &mut partial, &mut |frame| {
            frames.push((frame.timestamp_ticks, frame.payload.to_vec()));
        });
        assert_eq!(n2, 1);
        assert!(partial.is_empty());
        assert_eq!(
            frames,
            vec![(1000, vec![1, 2, 3, 4]), (2000, vec![5, 6, 7, 8])]
        );
    }
}
