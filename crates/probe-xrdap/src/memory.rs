//! The Host crate handles packet limits; cap our own scratch space per batch.
//! Never widen an explicit MMIO operation or retry a partially committed write.
use probe_api::{memory::checked_width, AccessWidth, ProbeError, Result};
use xrdap::{raw::vendor::MAX_ITEMS, Item};

use super::{driver, XrDap};

pub(super) enum Transfer<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

impl XrDap {
    pub(super) fn transfer(
        &mut self,
        addr: u32,
        width: AccessWidth,
        mut transfer: Transfer<'_>,
    ) -> Result<()> {
        let len = match &transfer {
            Transfer::Read(buf) => buf.len(),
            Transfer::Write(buf) => buf.len(),
        };
        let size = checked_width(addr, len, width)?.bytes() as usize;
        let probe = self.attached()?;
        for start in (0..len).step_by(MAX_ITEMS * size) {
            let end = len.min(start + MAX_ITEMS * size);
            let items: Vec<_> = (start..end)
                .step_by(size)
                .enumerate()
                .map(|(id, offset)| Item::direct(id as u16, size as u8, addr + offset as u32))
                .collect();
            let results = if let Transfer::Write(bytes) = &transfer {
                let values: Vec<_> = items
                    .iter()
                    .cloned()
                    .zip(bytes[start..end].chunks_exact(size).map(<[u8]>::to_vec))
                    .collect();
                probe.write(&values)
            } else {
                probe.read(&items)
            }
            .map_err(driver)?;
            if results.len() != items.len() {
                return Err(ProbeError::Other("XR-DAP incomplete memory reply".into()));
            }
            for (item, result) in items.iter().zip(results) {
                if result.status != 0
                    || result.id != item.id
                    || (matches!(transfer, Transfer::Read(_)) && result.value.len() != size)
                {
                    return Err(ProbeError::Memory {
                        addr: item.base,
                        len: size,
                        detail: format!(
                            ": XR-DAP item {} status {} ({})",
                            result.id,
                            result.status,
                            xrdap::item_status_text(result.status, &[])
                        ),
                    });
                }
                if let Transfer::Read(dst) = &mut transfer {
                    let offset = (item.base - addr) as usize;
                    dst[offset..offset + size].copy_from_slice(&result.value);
                }
            }
        }
        Ok(())
    }
}
