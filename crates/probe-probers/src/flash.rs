//! Reuse the workspace ELF reader and the attached session's FlashLoader.
//! No mass erase, implicit binary base, second probe open or custom algorithm runner.
use crate::{error, ProbeRs};
use object::{
    elf,
    read::elf::{FileHeader, ProgramHeader},
    LittleEndian,
};
use probe_api::{DownloadStats, FlashBackend, ProbeError, Progress, Result};
use probe_rs::{
    flashing::{DownloadOptions, FlashLoader, FlashProgress, ProgressEvent},
    MemoryInterface, Target,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn invalid(detail: impl Into<String>) -> ProbeError {
    ProbeError::FlashFailed {
        detail: detail.into(),
    }
}

fn validate_range(target: &Target, start: u64, size: u64) -> Result<()> {
    if size == 0 {
        return Err(invalid("empty load range"));
    }
    let end = start
        .checked_add(size)
        .filter(|&end| end <= (1 << 32))
        .ok_or_else(|| invalid("ELF load address overflow"))?;
    let region = target
        .memory_region_by_address(start)
        .and_then(|m| m.as_nvm_region())
        // NVM access.write is CPU-store access, not algorithm availability.
        .filter(|r| !r.is_alias && r.is_readable() && r.is_executable() && r.range.end >= end)
        .ok_or_else(|| {
            invalid(format!(
                "ELF range {start:#x}..{end:#x} is not contained in executable flash"
            ))
        })?;
    let core = &target.cores[0].name;
    // FlashLoader chooses the unique/default algorithm and checks its RAM layout
    // before erase. Require that every possible choice respects the bank edges.
    let mut covered = false;
    for algo in &target.flash_algorithms {
        let props = &algo.flash_properties;
        let bank = &props.address_range;
        if bank.start > region.range.start
            || bank.end < region.range.end
            || (!algo.cores.is_empty() && !algo.cores.contains(core))
        {
            continue;
        }
        covered = true;
        for addr in [start, end - 1] {
            let offset = addr - bank.start;
            let sector = props
                .sectors
                .iter()
                .rev()
                .find(|s| s.address <= offset && s.size > 0)
                .ok_or_else(|| invalid("missing flash sector description"))?;
            let base = addr - (offset - sector.address) % sector.size;
            if base < region.range.start || sector.size > region.range.end - base {
                return Err(invalid(format!(
                    "erase sector at {base:#x} exceeds flash region"
                )));
            }
        }
    }
    if !covered {
        return Err(invalid(format!("no flash algorithm for {start:#x}")));
    }
    Ok(())
}

fn sector_end(target: &Target, addr: u64) -> Option<u64> {
    let region = target
        .memory_region_by_address(addr)
        .and_then(|m| m.as_nvm_region())?;
    let core = &target.cores[0].name;
    let matching = target.flash_algorithms.iter().filter(|algo| {
        let bank = &algo.flash_properties.address_range;
        bank.start <= region.range.start
            && bank.end >= region.range.end
            && (algo.cores.is_empty() || algo.cores.contains(core))
    });
    // Prefer the default algorithm (matches FlashLoader's selection).
    let algo = matching
        .clone()
        .find(|a| a.default)
        .or_else(|| matching.into_iter().next())?;
    let props = &algo.flash_properties;
    let offset = addr.checked_sub(props.address_range.start)?;
    let sector = props
        .sectors
        .iter()
        .rev()
        .find(|s| s.address <= offset && s.size > 0)?;
    let base = addr - (offset - sector.address) % sector.size;
    base.checked_add(sector.size)
}

fn parse_segments<'a>(target: &Target, image: &'a [u8]) -> Result<Vec<(u64, &'a [u8])>> {
    let endian = LittleEndian;
    let header = elf::FileHeader32::<LittleEndian>::parse(image)
        .map_err(|e| error::flash("ELF header", e))?;
    if header.e_type(endian) != elf::ET_EXEC || header.e_machine(endian) != elf::EM_ARM {
        return Err(invalid(
            "expected an executable little-endian ARM ELF32 image",
        ));
    }
    let headers = header
        .program_headers(endian, image)
        .map_err(|e| error::flash("ELF segments", e))?;
    let mut segments = Vec::new();
    for ph in headers {
        if ph.p_type(endian) != elf::PT_LOAD || ph.p_filesz(endian) == 0 {
            continue;
        }
        if ph.p_filesz(endian) > ph.p_memsz(endian) {
            return Err(invalid("ELF segment exceeds memory size"));
        }
        // Initialized data has a RAM VMA but a flash load address.
        let address = u64::from(ph.p_paddr(endian));
        let data = ph
            .data(endian, image)
            .map_err(|_| invalid("truncated ELF load segment"))?;
        validate_range(target, address, data.len() as u64)?;
        segments.push((address, data));
    }
    if segments.is_empty() {
        return Err(invalid("ELF has no flash data"));
    }
    Ok(segments)
}

fn read_current_flash(
    session: &mut probe_rs::Session,
    segments: &[(u64, &[u8])],
    progress: &dyn Fn(Progress),
) -> Result<Vec<Vec<u8>>> {
    const CHUNK: usize = 4096;
    let total: usize = segments.iter().map(|(_, d)| d.len()).sum();
    let mut core = session
        .core(0)
        .map_err(|e| error::flash("open core before compare", e))?;
    core.halt(Duration::from_millis(500))
        .map_err(|e| error::flash("halt before compare", e))?;
    progress(Progress {
        action: "Verify".into(),
        item: String::new(),
        percent: 0,
    });
    let mut done = 0usize;
    let mut snapshots = Vec::with_capacity(segments.len());
    for &(base, data) in segments {
        let mut buf = vec![0u8; data.len()];
        let mut off = 0usize;
        while off < data.len() {
            let n = (data.len() - off).min(CHUNK);
            core.read(base + off as u64, &mut buf[off..off + n])
                .map_err(|e| error::flash("read flash before programming", e))?;
            off += n;
            done += n;
            if let Some(pct) = (100 * done).checked_div(total) {
                progress(Progress {
                    action: "Verify".into(),
                    item: String::new(),
                    percent: pct.min(99) as i32,
                });
            }
        }
        snapshots.push(buf);
    }
    Ok(snapshots)
}

fn stage_diff(
    target: &Target,
    segments: &[(u64, &[u8])],
    current: &[Vec<u8>],
) -> Result<(FlashLoader, bool)> {
    let mut loader = target.flash_loader();
    let mut changed = false;
    for (idx, &(base, data)) in segments.iter().enumerate() {
        let existing = current
            .get(idx)
            .filter(|b| b.len() == data.len())
            .ok_or_else(|| invalid("incomplete flash comparison"))?;
        let seg_end = base + data.len() as u64;
        let mut cur = base;
        while cur < seg_end {
            let end = sector_end(target, cur)
                .unwrap_or(seg_end)
                .min(seg_end)
                .max(cur + 1);
            let start_off = (cur - base) as usize;
            let end_off = (end - base) as usize;
            if data[start_off..end_off] != existing[start_off..end_off] {
                loader
                    .add_data(cur, &data[start_off..end_off])
                    .map_err(|e| error::flash("stage ELF", e))?;
                changed = true;
            }
            cur = end;
        }
    }
    Ok((loader, changed))
}

#[cfg(test)]
fn load(target: &Target, image: &[u8]) -> Result<FlashLoader> {
    let segments = parse_segments(target, image)?;
    let mut loader = target.flash_loader();
    for (base, data) in segments {
        loader
            .add_data(base, data)
            .map_err(|e| error::flash("stage ELF", e))?;
    }
    Ok(loader)
}

fn options(progress: &dyn Fn(Progress)) -> DownloadOptions<'_> {
    let mut options = DownloadOptions::default();
    options.keep_unwritten_bytes = true;
    options.verify = true;
    let mut counts = [(0u64, 0u64); 4];
    options.progress = FlashProgress::new(move |event| {
        let (op, percent) = match event {
            ProgressEvent::AddProgressBar { operation, total } => {
                counts[operation as usize] = (0, total.unwrap_or(0));
                return;
            }
            ProgressEvent::Started(op) => (op, 0),
            ProgressEvent::Progress {
                operation, size, ..
            } => {
                let (done, total) = &mut counts[operation as usize];
                *done += size;
                if *total == 0 {
                    return;
                }
                (operation, (100 * *done / *total).min(99) as i32)
            }
            ProgressEvent::Finished(op) => (op, 100),
            _ => return,
        };
        progress(Progress {
            action: format!("{op:?}"),
            item: String::new(),
            percent,
        });
    });
    options
}

impl FlashBackend for ProbeRs {
    fn download(&mut self, path: &Path, progress: &dyn Fn(Progress)) -> Result<DownloadStats> {
        // Re-check workspace external Flash algorithm confirmation before flashing.
        let cfg = self.connect_cfg()?.clone();
        let registry = targets::TargetRegistry::for_workspace(cfg.workspace.as_deref())
            .map_err(|e| invalid(e.to_string()))?;
        let _ = registry
            .target_for_flash(&cfg.device)
            .map_err(|e| invalid(e.to_string()))?;
        let bytes = read_elf(self.session()?.target(), path)?;
        probe_api::flash::reset_and_halt(self)?;
        program_elf(self.session()?, &bytes, progress)
    }
}

/// Check all load ranges before reset and keep the exact bytes we checked.
pub fn read_elf(target: &Target, path: &Path) -> Result<Vec<u8>> {
    probe_api::flash::validate_file(path)?;
    let bytes =
        std::fs::read(path).map_err(|e| invalid(format!("read {}: {e}", path.display())))?;
    parse_segments(target, &bytes)?;
    Ok(bytes)
}

/// Validate, pre-verify against target flash to skip unchanged sectors,
/// preserve untouched bytes, program and verify through an existing session.
pub fn download_elf(
    session: &mut probe_rs::Session,
    path: &Path,
    progress: &dyn Fn(Progress),
) -> Result<DownloadStats> {
    let bytes = read_elf(session.target(), path)?;
    program_elf(session, &bytes, progress)
}

/// Program a checked snapshot, rechecking against the actual attached target.
pub fn program_elf(
    session: &mut probe_rs::Session,
    bytes: &[u8],
    progress: &dyn Fn(Progress),
) -> Result<DownloadStats> {
    let started = Instant::now();
    let segments = parse_segments(session.target(), bytes)?;
    let current = read_current_flash(session, &segments, progress)?;
    let (loader, changed) = stage_diff(session.target(), &segments, &current)?;
    if !changed {
        progress(Progress {
            action: "Verify".into(),
            item: String::new(),
            percent: 100,
        });
        return Ok(DownloadStats {
            elapsed: started.elapsed(),
        });
    }
    loader
        .commit(session, options(progress))
        .map_err(|e| error::flash("program/verify ELF", e))?;
    Ok(DownloadStats {
        elapsed: started.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_rs::{probe::fake_probe::FakeProbe, Permissions};
    use std::cell::RefCell;
    use targets::TargetRegistry;

    // ELF32 little-endian ARM executable; VMA in RAM, load address in flash.
    fn image(address: u32) -> Vec<u8> {
        let mut data = vec![0u8; 88];
        data[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        for (i, v) in [(16, 2u16), (18, 40), (40, 52), (42, 32), (44, 1)] {
            data[i..i + 2].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in [
            (20, 1u32),
            (28, 52),
            (52, 1),
            (56, 84),
            (60, 0x2000_0000),
            (64, address),
            (68, 4),
            (72, 4),
            (84, 0x1122_3344),
        ] {
            data[i..i + 4].copy_from_slice(&v.to_le_bytes());
        }
        data
    }

    #[test]
    fn elf_uses_physical_address_and_builds_sector_plan_without_erasing() {
        let target = TargetRegistry::builtin()
            .target_for_attach("nRF51822_xxAC")
            .unwrap();
        let loader = load(&target, &image(0x100)).unwrap();
        assert_eq!(
            loader.data().next(),
            Some((0x100, &[0x44, 0x33, 0x22, 0x11][..]))
        );
        let mut session = FakeProbe::with_mocked_core()
            .into_probe()
            .attach(target, Permissions::default())
            .unwrap();
        let mut opts = options(&|_| {});
        assert!(
            opts.keep_unwritten_bytes && opts.verify && !opts.do_chip_erase && !opts.skip_erase
        );
        opts.dry_run = true;
        loader.commit(&mut session, opts).unwrap();
    }

    #[test]
    fn rejects_bad_images_out_of_bank_writes_and_missing_algorithms() {
        let mut target = TargetRegistry::builtin()
            .target_for_attach("STM32F103C8")
            .unwrap();
        let base = 0x0800_0000;
        let mut wrong = image(base);
        wrong[18] = 3;
        for bad in [
            vec![1, 2],
            wrong,
            image(base)[..86].to_vec(),
            image(0x2000_0000),
            image(u32::MAX),
        ] {
            assert!(matches!(
                load(&target, &bad),
                Err(ProbeError::FlashFailed { .. })
            ));
        }
        load(&target, &image(base)).unwrap();
        assert!(validate_range(&target, 0x0800_fffe, 4).is_err());
        assert!(validate_range(&target, 0x0800_0000, 0).is_err());
        // A loadable byte is not sufficient: the entire erase sector must fit.
        let mut clipped = target.clone();
        for region in &mut clipped.memory_map {
            if let probe_rs::config::MemoryRegion::Nvm(bank) = region {
                if bank.range.start == u64::from(base) {
                    bank.range.end = bank.range.start + 8;
                }
            }
        }
        assert!(
            matches!(load(&clipped,&image(base)),Err(ProbeError::FlashFailed{detail}) if detail.contains("erase sector"))
        );
        target.flash_algorithms.clear();
        assert!(load(&target, &image(base)).is_err());
    }

    #[test]
    fn progress_flows_through_probe_api() {
        use probe_rs::flashing::ProgressOperation::Verify;
        let seen = RefCell::new(Vec::new());
        let report = |p: Progress| seen.borrow_mut().push((p.action, p.percent));
        let mut opts = options(&report);
        opts.progress.emit(ProgressEvent::AddProgressBar {
            operation: Verify,
            total: Some(8),
        });
        opts.progress.emit(ProgressEvent::Started(Verify));
        opts.progress.emit(ProgressEvent::Progress {
            operation: Verify,
            size: 4,
            time: Default::default(),
        });
        opts.progress.emit(ProgressEvent::Finished(Verify));
        assert_eq!(
            *seen.borrow(),
            [
                ("Verify".into(), 0),
                ("Verify".into(), 50),
                ("Verify".into(), 100)
            ]
        );
    }

    #[test]
    fn stage_diff_skips_matching_sectors_and_rejects_incomplete_reads() {
        let target = TargetRegistry::builtin()
            .target_for_attach("STM32F103C8")
            .unwrap();
        let base = 0x0800_0000u64;
        let mut desired = vec![0xA5u8; 2048];
        let mut existing = desired.clone();

        // Identical flash: nothing staged, changed = false.
        let (loader, changed) = stage_diff(
            &target,
            &[(base, &desired)],
            std::slice::from_ref(&existing),
        )
        .unwrap();
        assert!(!changed);
        assert!(loader.data().next().is_none());

        // Mutate one byte in sector 1 (0x0800_0400..0x0800_0800): only sector 1 staged.
        desired[1024 + 16] = 0x5A;
        let (loader, changed) = stage_diff(
            &target,
            &[(base, &desired)],
            std::slice::from_ref(&existing),
        )
        .unwrap();
        assert!(changed);
        let staged: Vec<(u64, usize)> = loader.data().map(|(a, d)| (a, d.len())).collect();
        assert_eq!(staged, vec![(base + 1024, 1024)]);

        assert!(stage_diff(&target, &[(base, &desired)], &[]).is_err());
        existing.clear();
        assert!(stage_diff(&target, &[(base, &desired)], &[existing]).is_err());
    }

    #[test]
    fn download_elf_skips_commit_when_target_flash_already_matches() {
        let target = TargetRegistry::builtin()
            .target_for_attach("nRF51822_xxAC")
            .unwrap();
        // FakeProbe mocked memory returns zeros; build a valid ELF with 4 zero bytes at 0x100.
        let mut elf = image(0x100);
        elf[84..88].copy_from_slice(&0u32.to_le_bytes());
        let dir =
            std::env::temp_dir().join(format!("probe-probers-preverify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("match.elf");
        std::fs::write(&path, &elf).unwrap();

        let mut session = FakeProbe::with_mocked_core()
            .into_probe()
            .attach(target, Permissions::default())
            .unwrap();
        let seen = RefCell::new(Vec::new());
        let stats = download_elf(&mut session, &path, &|p| {
            seen.borrow_mut().push((p.action, p.percent));
        })
        .unwrap();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);

        assert!(stats.elapsed.as_secs() < 5);
        let events = seen.borrow();
        assert_eq!(events.first(), Some(&("Verify".into(), 0)));
        assert_eq!(events.last(), Some(&("Verify".into(), 100)));
    }
}
