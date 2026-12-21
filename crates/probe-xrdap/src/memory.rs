//! Bound scratch space per batch. Host handles the actual packet boundaries.
use probe_api::{memory::checked_width, AccessWidth, ProbeError, Result, ScatterRead};
use xrdap::{dap::Probe, raw::vendor::MAX_ITEMS, Item, ItemResult};

use super::driver;

fn check(item: &Item, r: &ItemResult, expected: usize) -> Result<()> {
    if r.status != 0 {
        return Err(ProbeError::Memory {
            addr: item.base,
            len: item.size as usize,
            detail: format!(
                ": XR-DAP item {} status {} ({})",
                r.id,
                r.status,
                xrdap::item_status_text(r.status, &[])
            ),
        });
    }
    if item.id != r.id || r.value.len() != expected {
        return Err(ProbeError::Other("XR-DAP malformed item reply".into()));
    }
    Ok(())
}

fn flush(
    p: &mut Probe,
    reads: &mut [ScatterRead<'_>],
    items: &mut Vec<Item>,
    owners: &mut Vec<usize>,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let results = p.read(items).map_err(driver)?;
    if results.len() != items.len() {
        return Err(ProbeError::Other("XR-DAP incomplete read".into()));
    }
    for ((item, i), r) in items.drain(..).zip(owners.drain(..)).zip(results) {
        let dst = &mut reads[i];
        if dst.status.is_err() {
            continue;
        }
        let start = (item.base - dst.addr) as usize;
        let size = item.size as usize;
        dst.status =
            check(&item, &r, size).map(|()| dst.buf[start..start + size].copy_from_slice(&r.value));
    }
    Ok(())
}

pub(super) fn scatter(p: &mut Probe, reads: &mut [ScatterRead<'_>]) -> Result<()> {
    let mut items = Vec::with_capacity(MAX_ITEMS);
    let mut owners = Vec::with_capacity(MAX_ITEMS);
    for i in 0..reads.len() {
        let r = &mut reads[i];
        let (addr, len) = (r.addr, r.buf.len());
        let size = match checked_width(addr, len, r.width) {
            Ok(w) => w.bytes() as usize,
            Err(e) => {
                r.status = Err(e);
                continue;
            }
        };
        r.status = Ok(());
        for offset in (0..len).step_by(size) {
            items.push(Item::direct(
                items.len() as u16,
                size as u8,
                addr + offset as u32,
            ));
            owners.push(i);
            if items.len() == MAX_ITEMS {
                flush(p, reads, &mut items, &mut owners)?;
                if reads[i].status.is_err() {
                    break;
                }
            }
        }
    }
    flush(p, reads, &mut items, &mut owners)
}

pub(super) fn write(p: &mut Probe, addr: u32, width: AccessWidth, data: &[u8]) -> Result<()> {
    let size = checked_width(addr, data.len(), width)?.bytes() as usize;
    for (i, chunk) in data.chunks(MAX_ITEMS * size).enumerate() {
        let values: Vec<_> = chunk
            .chunks_exact(size)
            .enumerate()
            .map(|(j, v)| {
                let at = addr + ((i * MAX_ITEMS + j) * size) as u32;
                (Item::direct(j as u16, size as u8, at), v.to_vec())
            })
            .collect();
        let results = p.write(&values).map_err(driver)?;
        if results.len() != values.len() {
            return Err(ProbeError::Other("XR-DAP incomplete write".into()));
        }
        for ((item, _), r) in values.iter().zip(results) {
            check(item, &r, 0)?;
        }
    }
    Ok(())
}
