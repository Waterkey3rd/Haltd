//! End-to-end tests against a real GCC -O2 -g DWARF 5 image.
#![cfg(has_arm_gcc)]

use std::path::{Path, PathBuf};

use probe_api::{AccessWidth, Probe};
use probe_mock::MockProbe;
use symbols::{
    CoreRegisters, FormatOptions, FrameKind, FrameRegisters, LoadOptions, Located, MemoryReader,
    SymbolDb, UnwindStopReason,
};

const FIXTURE: &str = env!("FIXTURE_ELF");
const DATA_BASE: u32 = 0x2000_0000;

struct ProbeMemory(MockProbe);

impl MemoryReader for ProbeMemory {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        self.0
            .read_mem(addr, buf, AccessWidth::Auto)
            .map_err(|e| e.to_string())
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("haltd-fixture-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn load() -> SymbolDb {
    SymbolDb::load(
        Path::new(FIXTURE),
        &LoadOptions {
            no_cache: true,
            ..LoadOptions::default()
        },
    )
    .unwrap()
}

/// A target holding the image's initialized data and read-only data.
fn target() -> ProbeMemory {
    let elf = std::fs::read(FIXTURE).unwrap();
    let (_, data) = section(&elf, ".data");
    let (rodata_addr, rodata) = section(&elf, ".rodata");
    let mut mock = MockProbe::new();
    let mut ram = vec![0u8; 0x4000];
    ram[..data.len()].copy_from_slice(&data);
    mock.add_region(DATA_BASE, ram);
    mock.add_region(rodata_addr, rodata);
    ProbeMemory(mock)
}

/// Load address and contents of an ELF32 section.
fn section(elf: &[u8], name: &str) -> (u32, Vec<u8>) {
    let le32 = |at: usize| u32::from_le_bytes(elf[at..at + 4].try_into().unwrap()) as usize;
    let le16 = |at: usize| u16::from_le_bytes(elf[at..at + 2].try_into().unwrap()) as usize;
    let (shoff, shentsize, shnum, shstrndx) = (le32(32), le16(46), le16(48), le16(50));
    let header = |i: usize| shoff + i * shentsize;
    let strings = le32(header(shstrndx) + 16);
    for i in 0..shnum {
        let start = strings + le32(header(i));
        let end = start + elf[start..].iter().position(|b| *b == 0).unwrap();
        if &elf[start..end] == name.as_bytes() {
            let offset = le32(header(i) + 16);
            let contents = elf[offset..offset + le32(header(i) + 20)].to_vec();
            return (le32(header(i) + 12) as u32, contents);
        }
    }
    panic!("no section {name}");
}

fn value(db: &SymbolDb, memory: &mut ProbeMemory, expression: &str) -> String {
    db.read_expression(expression, memory, &FormatOptions::default())
        .unwrap_or_else(|e| panic!("{expression}: {e}"))
        .value
}

#[test]
fn reads_scalars_through_paths() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "g_counter"), "51966");
    assert_eq!(value(&db, &mut m, "fw::g_state.base_id"), "287454020");
    assert_eq!(value(&db, &mut m, "fw::g_state.items[0].a"), "-5");
    assert_eq!(value(&db, &mut m, "fw::g_state.items[2].gain"), "-0.25");
    assert_eq!(value(&db, &mut m, "fw::g_state.matrix[1][2]"), "6");
    assert_eq!(value(&db, &mut m, "fw::g_buffer.data[3]"), "3.5");
    assert_eq!(value(&db, &mut m, "fw::g_buffer.size"), "4");
}

#[test]
fn reads_bitfields_with_sign() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "fw::g_state.items[0].enabled"), "1");
    assert_eq!(value(&db, &mut m, "fw::g_state.items[0].level"), "-2");
    assert_eq!(value(&db, &mut m, "fw::g_state.items[1].level"), "3");
    assert_eq!(value(&db, &mut m, "fw::g_state.items[1].enabled"), "0");
}

#[test]
fn follows_pointers_and_references() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "g_state_ptr->mode"), "Run");
    assert_eq!(value(&db, &mut m, "(*g_state_ptr).mode"), "Run");
    assert_eq!(value(&db, &mut m, "g_state_ptr->cursor->gain"), "2.5");
    assert_eq!(value(&db, &mut m, "g_state_ptr->cursor[1].a"), "7");
    assert_eq!(value(&db, &mut m, "g_state_ref.items[1].a"), "6");
    let reference = db
        .read_expression("g_state_ref", &mut m, &FormatOptions::default())
        .unwrap();
    let object = db
        .read_expression("fw::g_state", &mut m, &FormatOptions::default())
        .unwrap();
    assert_eq!(reference.addr, object.addr);
    assert_eq!(reference.value, object.value);
    assert_eq!(
        value(&db, &mut m, "&g_state_ref"),
        value(&db, &mut m, "&fw::g_state")
    );
    // References expand directly to referent members, never a synthetic `*` child.
    let ref_place = match db
        .evaluate(&symbols::parse("g_state_ref").unwrap(), &mut m)
        .unwrap()
    {
        symbols::Evaluated::Place(p) => p,
        other => panic!("expected place, got {other:?}"),
    };
    let ref_children: Vec<String> = db
        .children(&ref_place, &mut m)
        .unwrap()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(ref_children.iter().any(|n| n == "mode"), "{ref_children:?}");
    assert!(!ref_children.iter().any(|n| n == "*"), "{ref_children:?}");
    // Struct pointers also expand directly to pointee fields (no synthetic `*` layer).
    let ptr_place = match db
        .evaluate(&symbols::parse("g_state_ptr").unwrap(), &mut m)
        .unwrap()
    {
        symbols::Evaluated::Place(p) => p,
        other => panic!("expected place, got {other:?}"),
    };
    let ptr_children: Vec<String> = db
        .children(&ptr_place, &mut m)
        .unwrap()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(ptr_children.iter().any(|n| n == "mode"), "{ptr_children:?}");
    assert!(!ptr_children.iter().any(|n| n == "*"), "{ptr_children:?}");
    // Older explicit dereference expressions remain valid.
    assert_eq!(value(&db, &mut m, "(*g_state_ref).items[1].a"), "6");
    assert_eq!(value(&db, &mut m, "(*g_state_ref).cursor->gain"), "2.5");
}

#[test]
fn finds_anonymous_union_members_and_bases() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "fw::g_state.word"), "2882343476");
    assert_eq!(value(&db, &mut m, "g_state_ptr->base_id"), "287454020");
}

#[test]
fn resolves_scoped_statics() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "fw::Widget::s_count"), "77");
    assert_eq!(value(&db, &mut m, "fw::hidden"), "5");
    assert_eq!(value(&db, &mut m, "bump::s_calls"), "11");
}

#[test]
fn accepts_unqualified_names_when_unique() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "g_state.mode"), "Run");
    assert_eq!(value(&db, &mut m, "s_count"), "77");
}

#[test]
fn renders_aggregates() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "fw::g_state.name"), "\"arm\"");
    assert_eq!(
        value(&db, &mut m, "fw::g_state.matrix"),
        "[[1, 2, 3], [4, 5, 6]]"
    );
    assert_eq!(
        value(&db, &mut m, "fw::g_state.items[0]"),
        "{a = -5, enabled = 1, level = -2, gain = 1.5}"
    );
    assert_eq!(
        value(&db, &mut m, "fw::g_buffer"),
        "{data = [0.5, 1.5, 2.5, 3.5], size = 4}"
    );
    let whole = value(&db, &mut m, "fw::g_state");
    assert!(
        whole.starts_with("{<Base> = {base_id = 287454020}, items = ["),
        "{whole}"
    );
    assert!(whole.contains("mode = Run"), "{whole}");
}

#[test]
fn takes_addresses() {
    let db = load();
    let mut m = target();
    let direct = db
        .read_expression("fw::g_state.items[1]", &mut m, &FormatOptions::default())
        .unwrap();
    let address = value(&db, &mut m, "&fw::g_state.items[1]");
    assert_eq!(address, format!("{:#010x}", direct.addr.unwrap()));
    assert_eq!(value(&db, &mut m, "*&fw::g_state.mode"), "Run");
}

#[test]
fn completes_forward_declarations_from_another_unit() {
    let db = load();
    let mut m = target();
    assert_eq!(value(&db, &mut m, "g_opaque->hidden_value"), "23130");
}

#[test]
fn reports_precise_errors() {
    let db = load();
    let mut m = target();
    let mut message = |expression: &str| {
        db.read_expression(expression, &mut m, &FormatOptions::default())
            .unwrap_err()
            .to_string()
    };
    assert!(message("no_such_symbol").contains("no symbol"));
    assert!(message("fw::g_state.nothing").contains("no member"));
    assert!(message("fw::g_state.items[3]").contains("out of range"));
    assert!(message("fw::g_state.mode->x").contains("not a pointer"));
    assert!(message("&fw::g_state.items[0].level").contains("bit-field"));
}

#[test]
fn indexes_functions_and_elf_symbols() {
    let db = load();
    let bump = db.functions("bump");
    assert_eq!(bump.len(), 1);
    assert!(bump[0].low >= 0x0800_0000);
    let found = db.function_at(bump[0].low).unwrap();
    assert_eq!(found.name, "bump");
    assert!(db.function_at(0x0700_0000).is_none());

    let (addr, size) = db.elf_symbol("g_counter").unwrap();
    assert!(addr >= DATA_BASE);
    assert_eq!(size, 4);
    let counter = db.globals("g_counter");
    assert_eq!((counter[0].addr, counter[0].size), (addr, 4));
}

#[test]
fn excludes_objects_discarded_by_the_linker() {
    let db = load();
    assert!(db.globals("g_discarded").is_empty());
}

#[test]
fn indexes_types_and_source_files() {
    let db = load();
    assert!(db.type_by_name("fw::Inner").is_some());
    assert!(db.type_by_name("fw::Buffer<float, 4>").is_some());
    assert!(db.type_by_name("Opaque").is_some());

    let files = db.source_files("tests/fixtures/basic.cpp");
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(std::path::Path::new(&files[0]).is_absolute(), "{files:?}");
    // A partial path component must not match.
    assert!(db.source_files("ixtures/basic.cpp").is_empty());
}

#[test]
fn cache_hit_gives_identical_answers() {
    let dir = scratch("cache");
    let options = LoadOptions {
        cache_dir: Some(dir),
        no_cache: false,
    };
    let first = SymbolDb::load(Path::new(FIXTURE), &options).unwrap();
    assert!(!first.stats().cache_hit);
    let second = SymbolDb::load(Path::new(FIXTURE), &options).unwrap();
    assert!(second.stats().cache_hit);
    assert_eq!(first.hash(), second.hash());
    assert_eq!(first.stats().globals, second.stats().globals);

    let mut m = target();
    assert_eq!(value(&second, &mut m, "fw::g_state.items[2].gain"), "-0.25");
}

const STACK: u32 = DATA_BASE + 0x2000;

fn write_words(m: &mut ProbeMemory, addr: u32, words: &[u32]) {
    for (index, word) in words.iter().enumerate() {
        m.0.write_mem(
            addr + index as u32 * 4,
            &word.to_le_bytes(),
            AccessWidth::Auto,
        )
        .unwrap();
    }
}

fn names(frames: &[symbols::StackFrame]) -> Vec<String> {
    frames
        .iter()
        .map(|frame| match frame.kind {
            FrameKind::Exception {
                number,
                heuristic: false,
            } => format!("<exception {number}>"),
            FrameKind::Exception {
                number,
                heuristic: true,
            } => format!("<exception {number} (heuristic)>"),
            FrameKind::Code => frame.function.clone().unwrap_or_default(),
        })
        .collect()
}

/// PC on the final `pop`, where the pushed registers are still on the stack.
fn in_with_frame(db: &SymbolDb) -> u32 {
    db.functions("with_frame")[0].high - 2
}

fn return_into_entry(db: &SymbolDb) -> u32 {
    (db.functions("entry")[0].low + 4) | 1
}

#[test]
fn unwinds_through_a_pushed_return_address() {
    let db = load();
    let mut m = target();
    write_words(&mut m, STACK, &[0, return_into_entry(&db)]);
    let mut start = CoreRegisters::default();
    start.r[13] = STACK;
    start.r[15] = in_with_frame(&db);

    let frames = db.unwind(&start, &mut m).unwrap();
    assert_eq!(names(&frames), ["with_frame", "entry"]);
    assert_eq!(frames[1].sp, STACK + 8);
}

#[test]
fn unwinds_through_an_exception_on_the_main_stack() {
    let db = load();
    let mut m = target();
    let interrupted_pc = in_with_frame(&db);
    write_words(
        &mut m,
        STACK,
        &[0, 0, 0, 0, 0, 0xBAD, interrupted_pc, 0x0100_0000],
    );
    write_words(&mut m, STACK + 0x20, &[0, return_into_entry(&db)]);
    let mut start = CoreRegisters {
        xpsr: 15,
        msp: STACK,
        ..CoreRegisters::default()
    };
    start.r[13] = STACK;
    start.r[14] = 0xFFFF_FFF9;
    start.r[15] = db.functions("bump")[0].low;

    let frames = db.unwind(&start, &mut m).unwrap();
    assert_eq!(
        names(&frames),
        ["bump", "<exception 15>", "with_frame", "entry"]
    );
}

#[test]
fn takes_the_exception_frame_from_the_process_stack_with_padding() {
    let db = load();
    let mut m = target();
    let process_stack = STACK + 0x400;
    write_words(
        &mut m,
        process_stack,
        &[0, 0, 0, 0, 0, 0, in_with_frame(&db), 0x0100_0200],
    );
    write_words(&mut m, process_stack + 0x24, &[0, return_into_entry(&db)]);
    let mut start = CoreRegisters {
        xpsr: 11,
        msp: STACK,
        psp: process_stack,
        ..CoreRegisters::default()
    };
    start.r[13] = STACK;
    start.r[14] = 0xFFFF_FFFD;
    start.r[15] = db.functions("bump")[0].low;

    let frames = db.unwind(&start, &mut m).unwrap();
    assert_eq!(
        names(&frames),
        ["bump", "<exception 11>", "with_frame", "entry"]
    );
}

#[test]
fn a_memory_fault_ends_the_walk_with_what_was_found() {
    let db = load();
    let mut m = target();
    let mut start = CoreRegisters::default();
    start.r[13] = 0x1000_0000;
    start.r[15] = in_with_frame(&db);
    let frames = db.unwind(&start, &mut m).unwrap();
    assert_eq!(names(&frames), ["with_frame"]);
}

#[test]
fn stops_at_the_task_exit_stub_planted_as_a_return_address() {
    let db = load();
    let mut m = target();
    let stub = db.functions("prvTaskExitError")[0].low;
    write_words(&mut m, STACK, &[0, stub | 1]);
    let mut start = CoreRegisters::default();
    start.r[13] = STACK;
    start.r[15] = in_with_frame(&db);
    let (frames, reason) = db.unwind_detailed(&start, &mut m, 64).unwrap();
    assert_eq!(names(&frames), ["with_frame", "prvTaskExitError"]);
    assert_eq!(reason, UnwindStopReason::Bottom);
}

#[test]
fn unwinds_naked_pendsv_handler_to_interrupted_task_via_psp_heuristic() {
    let db = load();
    let mut m = target();
    let (pendsv_addr, _) = db.elf_symbol("sim_pendsv_handler").unwrap();
    let switch_fn = db.functions("c_switch_context")[0].clone();
    let stub = db.functions("prvTaskExitError")[0].low;
    // Find the instruction right after `bl c_switch_context` inside sim_pendsv_handler.
    // Prologue: mrs (4), stmdb r0! (4), stmdb sp! (4), bl (4) -> return offset is +16.
    let return_in_pendsv = (pendsv_addr + 16) | 1;

    let msp = STACK;
    let psp = STACK + 0x400;
    // MSP has {r0, r3} pushed by sim_pendsv_handler (no LR pushed on MSP!)
    write_words(&mut m, msp, &[psp - 9 * 4, 0]);
    // Task stack below PSP has FreeRTOS {r4-r11, EXC_RETURN}
    let mut below: Vec<u32> = (4..=11).collect();
    below.push(0xFFFF_FFFD);
    write_words(&mut m, psp - 9 * 4, &below);
    // Hardware exception frame at PSP interrupted inside `with_frame`
    write_words(
        &mut m,
        psp,
        &[0, 0, 0, 0, 0, 0, in_with_frame(&db), 0x0100_0000],
    );
    // `with_frame` pushed {r3, lr = prvTaskExitError}
    write_words(&mut m, psp + 0x20, &[0, stub | 1]);

    let mut start = CoreRegisters {
        xpsr: 14,
        msp,
        psp,
        ..CoreRegisters::default()
    };
    start.r[13] = msp;
    start.r[14] = return_in_pendsv;
    start.r[15] = switch_fn.low;

    let (frames, reason) = db.unwind_detailed(&start, &mut m, 64).unwrap();
    assert_eq!(
        names(&frames),
        [
            "c_switch_context",
            "sim_pendsv_handler",
            "<exception 14 (heuristic)>",
            "with_frame",
            "prvTaskExitError",
        ]
    );
    assert_eq!(reason, UnwindStopReason::Bottom);
}

#[test]
fn unwinds_empty_fde_naked_caller_via_thumb_prologue_scanner() {
    let db = load();
    let mut m = target();
    let (naked_addr, _) = db.elf_symbol("sim_naked_caller").unwrap();
    let switch_fn = db.functions("c_switch_context")[0].clone();
    let stub = db.functions("prvTaskExitError")[0].low;
    // Prologue: push {r4, lr} (2B), sub sp, #8 (2B), bl c_switch_context (4B) -> +8.
    let return_in_naked = (naked_addr + 8) | 1;

    // Frame layout inside sim_naked_caller: [sp+0..8]=local, [sp+8]=r4, [sp+12]=lr.
    write_words(&mut m, STACK, &[0, 0, 0x4444_4444, stub | 1]);
    let mut start = CoreRegisters::default();
    start.r[13] = STACK;
    start.r[14] = return_in_naked;
    start.r[15] = switch_fn.low;

    let (frames, reason) = db.unwind_detailed(&start, &mut m, 64).unwrap();
    assert_eq!(
        names(&frames),
        ["c_switch_context", "sim_naked_caller", "prvTaskExitError"]
    );
    assert_eq!(reason, UnwindStopReason::Bottom);
}

fn marker_line(marker: &str) -> u32 {
    let source = include_str!("fixtures/basic.cpp");
    let needle = format!("// LINE:{marker}");
    source
        .lines()
        .position(|line| line.contains(&needle))
        .unwrap_or_else(|| panic!("no marker {marker}")) as u32
        + 1
}

const SOURCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/basic.cpp");

#[test]
fn lines_and_addresses_map_both_ways() {
    let db = load();
    let line = marker_line("before_inline");
    let resolved = db.resolve_line(SOURCE, line).unwrap().unwrap();
    assert!(resolved.file.ends_with("fixtures/basic.cpp"));
    assert!(!resolved.addresses.is_empty());
    let function = &db.functions("uses_inline")[0];
    let statements = db.statements_in(function.low, function.high).unwrap();
    for address in &resolved.addresses {
        // Optimized code can have several rows at one address, so look for
        // the line among them rather than expecting it to be the last.
        assert!(
            statements
                .iter()
                .any(|(at, location)| at == address && location.line == resolved.line),
            "{address:#x}"
        );
        assert!(db.is_statement_start(*address).unwrap());
    }
}

#[test]
fn a_build_tree_elsewhere_still_matches_by_path_tail() {
    let db = load();
    let line = marker_line("before_inline");
    let moved = db
        .resolve_line("/other/checkout/fixtures/basic.cpp", line)
        .unwrap();
    assert!(moved.is_some());
    assert!(db.resolve_line("/x/unrelated.cpp", line).unwrap().is_none());
}

#[test]
fn a_blank_line_slides_forward_to_the_next_code() {
    let db = load();
    let code = marker_line("after_gap");
    let resolved = db.resolve_line(SOURCE, code - 1).unwrap().unwrap();
    assert_eq!(resolved.line, code);
}

#[test]
fn no_code_within_ten_lines_is_unresolved() {
    let db = load();
    // The top of the file is only declarations for far more than ten lines.
    assert!(db.resolve_line(SOURCE, 1).unwrap().is_none());
}

/// Addresses inside `uses_inline` where `add_twice` is active.
fn inlined_addresses(db: &SymbolDb) -> Vec<u32> {
    let function = &db.functions("uses_inline")[0];
    (function.low..function.high)
        .step_by(2)
        .filter(|pc| db.scope_at(*pc).unwrap().len() == 2)
        .collect()
}

#[test]
fn reports_the_inline_chain_with_its_call_site() {
    let db = load();
    let addresses = inlined_addresses(&db);
    assert!(!addresses.is_empty());
    let chain = db.scope_at(addresses[0]).unwrap();
    assert_eq!(chain[0].name, "uses_inline");
    assert!(!chain[0].is_inlined);
    assert_eq!(chain[1].name, "add_twice");
    assert!(chain[1].is_inlined);
    let call = chain[1].call_site.as_ref().unwrap();
    assert_eq!(call.line, marker_line("inline_call"));
    assert!(chain[1].vars.iter().any(|var| var.name == "v"));
}

#[test]
fn code_without_debug_info_has_no_scope() {
    let db = load();
    assert!(db.scope_at(0x0700_0000).unwrap().is_empty());
}

fn regs_with(values: &[(usize, u32)]) -> [Option<u32>; 16] {
    let mut r = [Some(0); 16];
    for (index, value) in values {
        r[*index] = Some(*value);
    }
    r
}

fn locate_param(db: &SymbolDb, m: &mut ProbeMemory, pc: u32, r: &[Option<u32>; 16]) -> Located {
    let chain = db.scope_at(pc).unwrap();
    let var = chain[0].vars.iter().find(|v| v.name == "x").unwrap();
    let frame = FrameRegisters {
        pc,
        r,
        s: None,
        cfa: None,
    };
    db.locate(var, &frame, m).unwrap()
}

#[test]
fn location_lists_follow_the_pc() {
    let db = load();
    let mut m = target();
    let function = db.functions("with_frame")[0].clone();
    // On entry the argument is in R0.
    let at_entry = locate_param(&db, &mut m, function.low, &regs_with(&[(0, 7)]));
    assert_eq!(at_entry, Located::Bytes(7u32.to_le_bytes().to_vec()));
}

#[test]
fn an_unknown_register_is_optimized_out_not_garbage() {
    let db = load();
    let mut m = target();
    let function = db.functions("with_frame")[0].clone();
    let mut r = regs_with(&[]);
    r[0] = None;
    assert_eq!(
        locate_param(&db, &mut m, function.low, &r),
        Located::OptimizedOut
    );
}

#[test]
fn a_pc_outside_every_entry_is_optimized_out() {
    let db = load();
    let mut m = target();
    let function = db.functions("uses_inline")[0].clone();
    let chain = db.scope_at(function.low).unwrap();
    let var = chain[0].vars.iter().find(|v| v.name == "total").unwrap();
    let r = regs_with(&[]);
    let frame = FrameRegisters {
        pc: function.low.wrapping_sub(0x100),
        r: &r,
        s: None,
        cfa: None,
    };
    assert_eq!(
        db.locate(var, &frame, &mut m).unwrap(),
        Located::OptimizedOut
    );
}

#[test]
fn optimized_functions_stop_at_their_entry() {
    let db = load();
    let function = db.functions("uses_inline")[0].clone();
    assert!(db.is_optimized(function.low).unwrap());
    let after = db.after_prologue(function.low, function.high).unwrap();
    assert_eq!(after, function.low);
}

#[test]
fn completes_globals_and_encodes_enum_names() {
    let db = load();
    let mut m = target();
    let completions = db.complete_globals("g_state", 10);
    assert!(completions.iter().any(|c| c.name == "g_state_ptr"));

    let parsed = symbols::parse("g_state_ptr->mode").unwrap();
    let symbols::Evaluated::Place(place) = db.evaluate(&parsed, &mut m).unwrap() else {
        panic!("expected Place");
    };
    let run_val = db.encode_place_value(&place, "Run").unwrap();
    let current = db
        .render_place(&place, &mut m, &FormatOptions::default())
        .unwrap();
    assert_eq!(current, "Run");
    assert!(run_val <= 16);
}

#[test]
fn resolves_scoped_candidates_and_global_c_fallbacks() {
    let db = load();

    // Inner namespace candidate matches directly without touching global fallback.
    let scoped = db.resolve_candidates(&[
        "fw::bump::g_state.mode".to_owned(),
        "fw::g_state.mode".to_owned(),
        "g_state.mode".to_owned(),
    ]);
    assert!(scoped.matched);
    assert_eq!(scoped.resolved, "fw::g_state.mode");
    assert!(scoped.address.is_some());

    // Global C symbol referenced from inside a C++ namespace skips invalid prefixes.
    let c_global = db.resolve_candidates(&["fw::g_counter".to_owned(), "g_counter".to_owned()]);
    assert!(c_global.matched);
    assert_eq!(c_global.resolved, "g_counter");

    // Unique unqualified name normalizes to its qualified DWARF path.
    let normalized = db.resolve_candidates(&["s_count".to_owned()]);
    assert!(normalized.matched);
    assert_eq!(normalized.resolved, "fw::Widget::s_count");

    // Nonexistent member prevents false match on a prefix.
    let bad_member = db.resolve_candidates(&[
        "fw::g_state.no_such_field".to_owned(),
        "g_state.no_such_field".to_owned(),
    ]);
    assert!(!bad_member.matched);
    assert_eq!(bad_member.resolved, "g_state.no_such_field");

    // Explicit global `::` prevents falling back to `fw::g_state`.
    let explicit = db.resolve_candidates(&["::g_state".to_owned()]);
    assert!(!explicit.matched);
    assert_eq!(explicit.resolved, "::g_state");
}

#[test]
fn inspects_static_trees_leaves_and_section_sizes_offline() {
    let db = load();

    let state = db.inspect_expression("g_state", 3, 64).unwrap();
    assert_eq!(state.expr, "fw::g_state");
    assert!(state.expandable);
    assert!(state.plottable);
    assert!(!state.deref_requires_target);
    assert!(state.address.is_some());

    let gain = db
        .inspect_expression("fw::g_state.items[2].gain", 2, 64)
        .unwrap();
    assert_eq!(gain.type_name, "float");
    assert_eq!(gain.scalar_kind, Some("float"));
    assert_eq!(gain.size, Some(4));
    assert!(!gain.expandable);
    assert!(gain.plottable);

    let level = db
        .inspect_expression("fw::g_state.items[0].level", 1, 64)
        .unwrap();
    assert!(level.bit_range.is_some());
    assert_eq!(level.scalar_kind, Some("signed"));

    let ptr = db.inspect_expression("g_state_ptr", 2, 64).unwrap();
    assert!(ptr.deref_requires_target);
    assert!(!ptr.expandable);
    assert!(ptr.children.is_empty());

    assert!(db.inspect_expression("g_state_ptr->mode", 2, 64).is_err());

    let leaves = db.inspect_leaves("fw::g_state.items[0]").unwrap();
    assert!(leaves.iter().any(|l| l.expr == "fw::g_state.items[0].a"));
    assert!(leaves.iter().any(|l| l.expr == "fw::g_state.items[0].gain"));
    assert!(leaves
        .iter()
        .any(|l| l.expr == "fw::g_state.items[0].level"));

    let listed = db.list_globals(Some("g_state"), 20);
    assert!(listed.iter().any(|g| g.name == "fw::g_state"));
    assert!(listed.iter().any(|g| g.name == "g_state_ptr"));

    let sizes = db.section_sizes(10).unwrap();
    assert!(sizes.flash_bytes > 0);
    assert!(sizes.ram_bytes > 0);
    assert!(!sizes.sections.is_empty());
    assert!(!sizes.largest_functions.is_empty());
}

#[test]
fn evaluates_pointer_casts_against_memory() {
    let db = load();
    let mut m = target();
    let gain_node = db
        .inspect_expression("fw::g_state.items[2].gain", 0, 16)
        .unwrap();
    let gain_addr = gain_node.raw_address.unwrap();
    let expr = format!("*(float*){gain_addr:#010x}");
    let read = db
        .read_expression(&expr, &mut m, &FormatOptions::default())
        .unwrap();
    assert_eq!(read.value, "-0.25");
    assert_eq!(read.addr, Some(gain_addr));

    let state_addr = db.globals("fw::g_state")[0].addr;
    let arrow_expr = format!("((fw::State*){state_addr:#010x})->base_id");
    let arrow_read = db
        .read_expression(&arrow_expr, &mut m, &FormatOptions::default())
        .unwrap();
    assert_eq!(arrow_read.value, "287454020");
}

#[test]
fn preserves_single_member_names_supports_virtuals_and_synthetic_casts() {
    let db = load();
    let mut m = target();

    // Single-member wrapper struct must preserve intermediate member name in leaves
    let wrap_leaves = db.inspect_leaves("g_single_wrap").unwrap();
    let wrap_exprs: Vec<&str> = wrap_leaves.iter().map(|l| l.expr.as_str()).collect();
    assert_eq!(
        wrap_exprs,
        vec!["g_single_wrap.inner.x", "g_single_wrap.inner.y"]
    );
    for leaf in &wrap_leaves {
        let parsed = symbols::parse(&leaf.expr).unwrap();
        let (_, static_place) = db.static_place(&parsed).unwrap();
        assert_eq!(static_place.addr, leaf.raw_address);
        let symbols::Evaluated::Place(dyn_place) = db.evaluate(&parsed, &mut m).unwrap() else {
            panic!("expected Place");
        };
        assert_eq!(dyn_place.addr, leaf.raw_address);
    }

    // Synthetic primitive fallback (f32 shorthand + double not present in basic.cpp DWARF)
    let x_addr = db
        .inspect_expression("g_single_wrap.inner.x", 0, 16)
        .unwrap()
        .raw_address
        .unwrap();
    let f32_expr = format!("*(f32*){x_addr:#010x}");
    assert_eq!(value(&db, &mut m, &f32_expr), "4.5");

    let dbl_addr = x_addr + 0x100;
    m.0.write_mem(dbl_addr, &(-6.25f64).to_le_bytes(), AccessWidth::Auto)
        .unwrap();
    let dbl_expr = format!("*(double*){dbl_addr:#010x}");
    assert_eq!(value(&db, &mut m, &dbl_expr), "-6.25");
    let dbl_leaf = db.inspect_leaves(&dbl_expr).unwrap();
    assert_eq!(dbl_leaf.len(), 1);
    assert_eq!(dbl_leaf[0].raw_address, dbl_addr);
    assert_eq!(dbl_leaf[0].scalar_kind, "float");

    // Generic VirtualMembers integration on inspect / static_place / read / evaluate_number
    struct SwapPairVirtual;
    impl symbols::VirtualMembers for SwapPairVirtual {
        fn member(
            &self,
            db: &SymbolDb,
            place: symbols::Place,
            name: &str,
            _memory: &mut dyn MemoryReader,
        ) -> Option<symbols::Place> {
            let children = self.children(db, place, _memory)?;
            children
                .into_iter()
                .find(|(child, _)| child == name)
                .map(|(_, p)| p)
        }

        fn children(
            &self,
            db: &SymbolDb,
            place: symbols::Place,
            _memory: &mut dyn MemoryReader,
        ) -> Option<Vec<(String, symbols::Place)>> {
            if db.type_name(place.ty) != "SingleWrap" {
                return None;
            }
            let x = db
                .static_place(&symbols::parse("g_single_wrap.inner.x").unwrap())
                .ok()?
                .1;
            let y = db
                .static_place(&symbols::parse("g_single_wrap.inner.y").unwrap())
                .ok()?
                .1;
            Some(vec![("[0]".to_owned(), x), ("[1]".to_owned(), y)])
        }
    }

    let virt = SwapPairVirtual;
    let node = db
        .inspect_expression_virtual("g_single_wrap", 2, 16, Some(&virt))
        .unwrap();
    assert_eq!(node.children.len(), 2);
    assert_eq!(node.children[0].name, "[0]");
    assert_eq!(node.children[1].name, "[1]");

    let leaves = db
        .inspect_leaves_virtual("g_single_wrap", Some(&virt))
        .unwrap();
    let leaf_exprs: Vec<&str> = leaves.iter().map(|l| l.expr.as_str()).collect();
    assert_eq!(leaf_exprs, vec!["g_single_wrap[0]", "g_single_wrap[1]"]);

    let parsed_idx = symbols::parse("g_single_wrap[1]").unwrap();
    let (_, static_y) = db.static_place_virtual(&parsed_idx, Some(&virt)).unwrap();
    assert_eq!(static_y.addr, leaves[1].raw_address);

    let read_y = db
        .read_expression_virtual(
            "g_single_wrap[1]",
            &mut m,
            &FormatOptions::default(),
            Some(&virt),
        )
        .unwrap();
    assert_eq!(read_y.value, "-5.5");

    let cond = symbols::parse("g_single_wrap[0] > 4.0").unwrap();
    assert_eq!(
        db.evaluate_number_virtual(&cond, &mut m, &[], Some(&virt))
            .unwrap(),
        symbols::Number::Int(1)
    );

    let oob_err = db
        .inspect_expression_virtual("g_single_wrap[2]", 1, 16, Some(&virt))
        .unwrap_err()
        .to_string();
    assert!(oob_err.contains("out of range"), "{oob_err}");
}

#[test]
fn live_matrix_children_match_static_indices_and_reject_address_overflow() {
    let db = load();
    let mut memory = target();
    let place = |expr| db.static_place(&symbols::parse(expr).unwrap()).unwrap().1;
    let mut matrix = place("fw::g_state.matrix");
    let rows = db.children(&matrix, &mut memory).unwrap();
    assert_eq!(rows[1].1, place("fw::g_state.matrix[1]"));
    let cells = db.children(&rows[1].1, &mut memory).unwrap();
    assert_eq!(cells[2].1, place("fw::g_state.matrix[1][2]"));
    matrix.addr = u32::MAX;
    assert!(db.children(&matrix, &mut memory).is_err());
}

#[test]
fn rodata_slice_and_child_expr_semantics() {
    let db = load();
    let (base, data) = section(&std::fs::read(FIXTURE).unwrap(), ".rodata");
    assert_eq!(db.rodata_slice(base, data.len()), Some(data.as_slice()));
    assert_eq!(db.rodata_slice(base, data.len() + 1), None);
    assert_eq!(db.rodata_slice(DATA_BASE, 4), None);

    assert_eq!(symbols::child_expr("p", "*"), "(*(p))");
    assert_eq!(symbols::child_expr_at("p", "field", true), "p->field");
    assert_eq!(symbols::child_expr_at("p", "[0]", true), "(*(p))[0]");
    assert_eq!(symbols::child_expr("a", "b"), "a.b");
    assert_eq!(symbols::child_expr("a", "[2]"), "a[2]");
    assert_eq!(symbols::child_expr("a", "<Base>"), "a");
}
