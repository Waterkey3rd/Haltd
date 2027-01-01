use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct MapMem(BTreeMap<u32, u32>);

impl MapMem {
    fn write_words(&mut self, base: u32, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            self.0.insert(base + i as u32 * 4, *w);
        }
    }
}

impl MemoryReader for MapMem {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> std::result::Result<(), String> {
        if !addr.is_multiple_of(4) || buf.len() != 4 {
            return Err(format!("unaligned read at {addr:#x}"));
        }
        let word = self
            .0
            .get(&addr)
            .copied()
            .ok_or_else(|| format!("unmapped {addr:#x}"))?;
        buf.copy_from_slice(&word.to_le_bytes());
        Ok(())
    }
}

#[test]
fn frame_size_accounts_for_fpu_and_alignment() {
    assert_eq!(exception_frame_size(0xFFFF_FFFD, 0), 0x20);
    assert_eq!(exception_frame_size(0xFFFF_FFFD, 1 << 9), 0x24);
    assert_eq!(exception_frame_size(0xFFFF_FFED, 0), 0x68);
    assert_eq!(exception_frame_size(0xFFFF_FFED, 1 << 9), 0x6C);
}

#[test]
fn exc_return_is_recognized() {
    assert!(is_exc_return(0xFFFF_FFF9));
    assert!(is_exc_return(0xFFFF_FFED));
    assert!(!is_exc_return(u32::MAX));
    assert!(!is_exc_return(0x0800_1234));
}

#[test]
fn analyzes_thumb_prologues_and_skips_it_blocks() {
    let mut mem = MapMem::default();
    let sp = 0x2000_1000;
    // Stack contents after:
    //   push {r4, lr}          -> [sp+16]=r4, [sp+20]=lr
    //   sub sp, #16            -> 4 words local
    //   stmdb sp!, {r5, r6}    -> [sp+0]=r5, [sp+4]=r6
    mem.write_words(sp, &[55, 66, 0, 0, 0, 0, 44, 0x0800_2221]);

    let code_halfwords: Vec<u16> = vec![
        0xB510, // push {r4, lr}
        0xB084, // sub sp, #16
        0xBF08, // it eq (1 instruction follows)
        0xB084, // subeq sp, #16 (skipped because inside IT block!)
        0xE92D, 0x0060, // push.w {r5, r6}
    ];
    let bytes: Vec<u8> = code_halfwords
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();

    let regs = [Some(0); 16];
    let (cfa, caller) = analyze_thumb_bytes(&bytes, sp, &regs, true, &mut mem)
        .unwrap()
        .unwrap();
    assert_eq!(cfa, sp + 32);
    assert_eq!(caller[4], Some(44));
    assert_eq!(caller[5], Some(55));
    assert_eq!(caller[6], Some(66));
    assert_eq!(caller[LR], Some(0x0800_2221));
}

#[test]
fn recovers_psp_exception_boundary_heuristically() {
    let mut mem = MapMem::default();
    let psp = 0x2000_4000;
    let msp = 0x2000_0800;
    // Write FreeRTOS-style r4-r11 + EXC_RETURN below PSP
    let mut below: Vec<u32> = (104..=111).collect();
    below.push(EXC_RETURN_BASIC_THREAD_PSP);
    mem.write_words(psp - 9 * 4, &below);
    // Hardware exception frame at PSP
    mem.write_words(
        psp,
        &[10, 11, 12, 13, 112, 0x0800_3001, 0x0800_2004, 0x0100_0000],
    );
    mem.write_words(ICSR, &[ICSR_RETTOBASE]);

    let mut regs = [Some(0); 16];
    regs[SP] = Some(msp);
    let (frame, caller, next_xpsr) =
        try_recover_psp_exception(&mut mem, 14, msp, psp, false, &regs).unwrap();
    assert_eq!(
        frame.kind,
        FrameKind::Exception {
            number: 14,
            heuristic: true
        }
    );
    assert_eq!(caller[4], Some(104));
    assert_eq!(caller[11], Some(111));
    assert_eq!(caller[PC], Some(0x0800_2004));
    assert_eq!(caller[LR], Some(0x0800_3001));
    assert_eq!(caller[SP], Some(psp + 0x20));
    assert_eq!(next_xpsr, 0x0100_0000);
}
