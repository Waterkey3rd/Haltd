use crate::error;
use probe_api::{AccessWidth, ProbeError, Result};
use probe_rs::{Core, MemoryInterface};

fn checked_width(addr: u32, len: usize, w: AccessWidth) -> Result<AccessWidth> {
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

// Use bounded scratch space, including for single-word FPB/register polling.
// Never use a wider transfer for an explicitly sized MMIO request.
const WORDS: usize = 128;
pub fn read(core: &mut Core<'_>, addr: u32, buf: &mut [u8], width: AccessWidth) -> Result<()> {
    let len = buf.len();
    let err = |e| error::memory("read", addr, len, e);
    let base = u64::from(addr);
    match checked_width(addr, len, width)? {
        AccessWidth::U32 => {
            let mut scratch = [0u32; WORDS];
            for (i, chunk) in buf.chunks_mut(4 * WORDS).enumerate() {
                let words = &mut scratch[..chunk.len() / 4];
                core.read_32(base + (i * 4 * WORDS) as u64, words)
                    .map_err(err)?;
                for (dst, v) in chunk.as_chunks_mut::<4>().0.iter_mut().zip(words) {
                    dst.copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        AccessWidth::U16 => {
            let mut scratch = [0u16; WORDS];
            for (i, chunk) in buf.chunks_mut(2 * WORDS).enumerate() {
                let words = &mut scratch[..chunk.len() / 2];
                core.read_16(base + (i * 2 * WORDS) as u64, words)
                    .map_err(err)?;
                for (dst, v) in chunk.as_chunks_mut::<2>().0.iter_mut().zip(words) {
                    dst.copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        _ if len != 0 => core.read_8(base, buf).map_err(err)?,
        _ => {}
    }
    Ok(())
}

pub fn write(core: &mut Core<'_>, addr: u32, buf: &[u8], width: AccessWidth) -> Result<()> {
    let len = buf.len();
    let err = |e| error::memory("write", addr, len, e);
    let base = u64::from(addr);
    let width = checked_width(addr, len, width)?;
    if len == 0 {
        return Ok(());
    }
    match width {
        AccessWidth::U32 => {
            let mut scratch = [0u32; WORDS];
            for (i, chunk) in buf.chunks(4 * WORDS).enumerate() {
                let words = &mut scratch[..chunk.len() / 4];
                for (dst, v) in words.iter_mut().zip(chunk.as_chunks::<4>().0) {
                    *dst = u32::from_le_bytes(*v);
                }
                core.write_32(base + (i * 4 * WORDS) as u64, words)
                    .map_err(err)?;
            }
        }
        AccessWidth::U16 => {
            let mut scratch = [0u16; WORDS];
            for (i, chunk) in buf.chunks(2 * WORDS).enumerate() {
                let words = &mut scratch[..chunk.len() / 2];
                for (dst, v) in words.iter_mut().zip(chunk.as_chunks::<2>().0) {
                    *dst = u16::from_le_bytes(*v);
                }
                core.write_16(base + (i * 2 * WORDS) as u64, words)
                    .map_err(err)?;
            }
        }
        _ => core.write_8(base, buf).map_err(err)?,
    }
    core.flush().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_width_is_never_widened_and_ranges_do_not_wrap() {
        for width in [AccessWidth::U8, AccessWidth::U16, AccessWidth::U32] {
            assert_eq!(checked_width(0, 4, width).unwrap(), width);
        }
        assert!(checked_width(1, 2, AccessWidth::U16).is_err());
        assert!(checked_width(0, 3, AccessWidth::U16).is_err());
        assert!(checked_width(2, 4, AccessWidth::U32).is_err());
        assert!(checked_width(0, 2, AccessWidth::U32).is_err());
        assert!(checked_width(u32::MAX, 2, AccessWidth::Auto).is_err());
        assert_eq!(
            checked_width(u32::MAX, 1, AccessWidth::Auto).unwrap(),
            AccessWidth::U8
        );
        assert_eq!(
            checked_width(1, 4, AccessWidth::Auto).unwrap(),
            AccessWidth::U8
        );
    }
}
