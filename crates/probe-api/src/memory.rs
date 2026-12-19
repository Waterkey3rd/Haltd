//! Cached probe memory reads and atomic scalar/bit-field writes shared across
//! `engine`, `sampler`, and other callers of [`ProbeHandle`].

use std::collections::HashMap;

use crate::actor::{Priority, ProbeHandle};
use crate::{AccessWidth, Probe, ProbeError, ProbeExt, Result};

/// Validate the whole transfer before issuing even the first bus operation.
pub fn checked_width(addr: u32, len: usize, w: AccessWidth) -> Result<AccessWidth> {
    let aligned = |n: u32| addr.is_multiple_of(n) && len.is_multiple_of(n as usize);
    if len as u64 > (1u64 << 32) - u64::from(addr)
        || (w != AccessWidth::Auto && !aligned(w.bytes()))
    {
        return Err(ProbeError::Memory {
            addr,
            len,
            detail: format!(": invalid address range or alignment for {w:?}"),
        });
    }
    Ok(match w {
        AccessWidth::Auto if aligned(4) => AccessWidth::U32,
        AccessWidth::Auto => AccessWidth::U8,
        _ => w,
    })
}

const BLOCK: usize = 64;

/// Bit-field sub-range inside a little-endian scalar word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitFieldSpec {
    pub bit_offset: u32,
    pub bit_size: u32,
}

/// Block cache over the probe, valid while the cached window stays coherent
/// (for instance while the target is halted, or for one background sweep).
pub struct CachedMemory {
    handle: ProbeHandle,
    priority: Priority,
    blocks: HashMap<u32, Option<Box<[u8; BLOCK]>>>,
    exact: HashMap<(u32, usize), Result<Vec<u8>>>,
}

impl CachedMemory {
    pub fn new(handle: ProbeHandle) -> Self {
        Self::with_priority(handle, Priority::P0)
    }

    /// Read at a lower priority, for background work.
    pub fn with_priority(handle: ProbeHandle, priority: Priority) -> Self {
        Self {
            handle,
            priority,
            blocks: HashMap::new(),
            exact: HashMap::new(),
        }
    }

    fn read_direct(&self, addr: u32, buf: &mut [u8]) -> Result<()> {
        let length = buf.len();
        let bytes = self
            .handle
            .call_blocking(self.priority, move |probe: &mut dyn Probe| {
                let mut bytes = vec![0u8; length];
                probe
                    .read_mem(addr, &mut bytes, AccessWidth::Auto)
                    .map(|()| bytes)
            })??;
        buf.copy_from_slice(&bytes);
        Ok(())
    }

    fn block(&mut self, base: u32) -> Option<&[u8; BLOCK]> {
        if !self.blocks.contains_key(&base) {
            let mut bytes = Box::new([0u8; BLOCK]);
            let loaded = self
                .read_direct(base, &mut bytes[..])
                .is_ok()
                .then_some(bytes);
            self.blocks.insert(base, loaded);
        }
        self.blocks[&base].as_deref()
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.exact.clear();
    }

    /// Prefetch exact static scalar addresses once per watch sweep. Never
    /// widen, deduplicate or speculate on peripheral and system registers.
    pub fn prefetch(&mut self, ranges: impl Iterator<Item = (u32, usize)>) {
        let keys: std::collections::BTreeSet<_> = ranges
            .filter(|(a, n)| matches!(n, 1 | 2 | 4 | 8) && (*a as u64 + *n as u64) <= 0x4000_0000)
            .collect();
        if keys.is_empty() {
            return;
        }
        let input = keys.clone();
        let result = self
            .handle
            .call_blocking(self.priority, move |p: &mut dyn Probe| {
                let mut buffers: Vec<_> = input.iter().map(|(_, len)| vec![0; *len]).collect();
                let mut batch: Vec<_> = input
                    .iter()
                    .zip(&mut buffers)
                    .map(|(&(a, _), b)| crate::ScatterRead::new(a, b, AccessWidth::Auto))
                    .collect();
                p.read_scatter(&mut batch)?;
                let states: Vec<_> = batch.into_iter().map(|r| r.status).collect();
                Ok::<_, ProbeError>(
                    states
                        .into_iter()
                        .zip(buffers)
                        .map(|(s, b)| s.map(|_| b))
                        .collect::<Vec<_>>(),
                )
            });
        match result.and_then(|v| v) {
            Ok(results) => self.exact.extend(keys.into_iter().zip(results)),
            Err(e) => self.exact.extend(
                keys.into_iter()
                    .map(|k| (k, Err(ProbeError::Other(e.to_string())))),
            ),
        }
    }

    pub fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        if let Some(result) = self.exact.get(&(addr, buf.len())) {
            return match result {
                Ok(bytes) => {
                    buf.copy_from_slice(bytes);
                    Ok(())
                }
                Err(e) => Err(ProbeError::Other(e.to_string())),
            };
        }
        if addr >= 0x4000_0000 || buf.len() > 4 * BLOCK {
            return self.read_direct(addr, buf);
        }
        let mut offset = 0;
        while offset < buf.len() {
            let current = addr.wrapping_add(offset as u32);
            let base = current & !(BLOCK as u32 - 1);
            let within = (current - base) as usize;
            let count = (BLOCK - within).min(buf.len() - offset);
            match self.block(base) {
                Some(block) => {
                    buf[offset..offset + count].copy_from_slice(&block[within..within + count]);
                }
                // A 64-byte cache line can straddle mapped and unmapped memory.
                None => return self.read_direct(addr, buf),
            }
            offset += count;
        }
        Ok(())
    }
}

fn validate_bit_write(size: usize, bits: Option<BitFieldSpec>) -> Result<()> {
    if size == 0 || size > 8 {
        return Err(ProbeError::Other(format!(
            "unsupported scalar size {size} bytes"
        )));
    }
    if let Some(bits) = bits {
        let max_bits = (size as u32) * 8;
        if bits.bit_size == 0 || bits.bit_offset.saturating_add(bits.bit_size) > max_bits {
            return Err(ProbeError::Other(format!(
                "invalid bit-field range {}:{} for {size}-byte scalar",
                bits.bit_offset, bits.bit_size
            )));
        }
    }
    Ok(())
}

fn write_bits_validated(
    probe: &mut dyn Probe,
    addr: u32,
    size: usize,
    bits: Option<BitFieldSpec>,
    value: u64,
) -> Result<()> {
    let mut bytes = value.to_le_bytes();
    if let Some(bits) = bits {
        let mut current = [0u8; 8];
        probe.read_mem(addr, &mut current[..size], AccessWidth::U8)?;
        let old = u64::from_le_bytes(current);
        let mask = (u64::MAX >> (64 - bits.bit_size)) << bits.bit_offset;
        bytes = ((old & !mask) | ((value << bits.bit_offset) & mask)).to_le_bytes();
    }
    match size {
        4 if addr.is_multiple_of(4) => probe.write_u32(
            addr,
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        ),
        _ => probe.write_mem(addr, &bytes[..size], AccessWidth::U8),
    }
}

/// Write an already-encoded scalar value directly on `probe`, preserving
/// neighbouring bits when `bits` is present.
pub fn write_bits_direct(
    probe: &mut dyn Probe,
    addr: u32,
    size: usize,
    bits: Option<BitFieldSpec>,
    value: u64,
) -> Result<()> {
    validate_bit_write(size, bits)?;
    write_bits_validated(probe, addr, size, bits, value)
}

/// Write an already-encoded scalar value to `addr`, preserving neighbouring bits
/// when `bits` is present.
pub fn write_bits(
    handle: &ProbeHandle,
    addr: u32,
    size: usize,
    bits: Option<BitFieldSpec>,
    value: u64,
) -> Result<()> {
    validate_bit_write(size, bits)?;
    handle.call_blocking(Priority::P0, move |probe: &mut dyn Probe| {
        write_bits_validated(probe, addr, size, bits, value)
    })?
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::actor::test_stub::StubProbe;
    use crate::actor::ProbeActor;

    #[test]
    fn cached_memory_hits_block_cache_straddles_and_clears() {
        let mut stub = StubProbe::new(0x2000_0000, 128);
        for (idx, b) in stub.ram.iter_mut().enumerate() {
            *b = idx as u8;
        }
        let reads = stub.read_calls.clone();
        let actor = ProbeActor::spawn(Box::new(stub));
        let mut mem = CachedMemory::new(actor.handle());

        // First 4-byte read pulls one 64-byte block; second within same block hits cache.
        let mut buf = [0u8; 4];
        mem.read(0x2000_0004, &mut buf).unwrap();
        assert_eq!(buf, [4, 5, 6, 7]);
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        mem.read(0x2000_0010, &mut buf).unwrap();
        assert_eq!(buf, [16, 17, 18, 19]);
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        // Straddling 64-byte boundary pulls the second block once.
        let mut across = [0u8; 4];
        mem.read(0x2000_003E, &mut across).unwrap();
        assert_eq!(across, [62, 63, 64, 65]);
        assert_eq!(reads.load(Ordering::Relaxed), 2);

        // Clearing cache forces fresh reads.
        mem.clear();
        mem.read(0x2000_0000, &mut buf).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn cached_memory_falls_back_on_partial_tail_block_and_large_reads() {
        // 80 bytes: block [0..64) succeeds, block [64..128) fails out-of-bounds,
        // so reading 4 bytes at offset 70 falls back to read_direct.
        let mut stub = StubProbe::new(0x2000_0000, 80);
        stub.ram[70..74].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        let actor = ProbeActor::spawn(Box::new(stub));
        let mut mem = CachedMemory::new(actor.handle());

        let mut tail = [0u8; 4];
        mem.read(0x2000_0046, &mut tail).unwrap();
        assert_eq!(tail, [0xAA, 0xBB, 0xCC, 0xDD]);

        // Unmapped address returns error.
        assert!(mem.read(0x2000_0060, &mut tail).is_err());

        // Empty read is a no-op.
        mem.read(0x2000_0000, &mut []).unwrap();
    }

    #[test]
    fn write_bits_handles_aligned_unaligned_bitfields_and_invalid_bounds() {
        let mut stub = StubProbe::new(0x2000_0000, 32);
        stub.ram[8..12].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        let actor = ProbeActor::spawn(Box::new(stub));
        let handle = actor.handle();

        // Aligned 32-bit write.
        write_bits(&handle, 0x2000_0000, 4, None, 0xDEAD_BEEF).unwrap();
        // Unaligned 16-bit write.
        write_bits(&handle, 0x2000_0005, 2, None, 0xCAFE).unwrap();
        // Bit-field RMW at offset 8 (preserve surrounding bits).
        write_bits(
            &handle,
            0x2000_0008,
            4,
            Some(BitFieldSpec {
                bit_offset: 8,
                bit_size: 8,
            }),
            0xAB,
        )
        .unwrap();

        // Validation guards.
        assert!(write_bits(&handle, 0x2000_0000, 0, None, 0).is_err());
        assert!(write_bits(&handle, 0x2000_0000, 9, None, 0).is_err());
        assert!(write_bits(
            &handle,
            0x2000_0000,
            2,
            Some(BitFieldSpec {
                bit_offset: 12,
                bit_size: 8,
            }),
            0,
        )
        .is_err());

        let probe = actor.shutdown().unwrap();
        let mut verify = probe;
        assert_eq!(verify.read_u32(0x2000_0000).unwrap(), 0xDEAD_BEEF);
        let mut unaligned = [0u8; 2];
        verify
            .read_mem(0x2000_0005, &mut unaligned, AccessWidth::U8)
            .unwrap();
        assert_eq!(u16::from_le_bytes(unaligned), 0xCAFE);
        assert_eq!(verify.read_u32(0x2000_0008).unwrap(), 0x1234_AB78);
    }

    #[test]
    fn write_bits_direct_performs_aligned_bitfield_and_validation() {
        let mut stub = StubProbe::new(0x2000_0000, 16);
        stub.ram[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());

        write_bits_direct(&mut stub, 0x2000_0000, 4, None, 0xCAFE_BABE).unwrap();
        write_bits_direct(
            &mut stub,
            0x2000_0004,
            4,
            Some(BitFieldSpec {
                bit_offset: 16,
                bit_size: 8,
            }),
            0xEF,
        )
        .unwrap();
        assert!(write_bits_direct(&mut stub, 0x2000_0000, 0, None, 0).is_err());
        assert_eq!(stub.read_u32(0x2000_0000).unwrap(), 0xCAFE_BABE);
        assert_eq!(stub.read_u32(0x2000_0004).unwrap(), 0x12EF_5678);
    }
}
