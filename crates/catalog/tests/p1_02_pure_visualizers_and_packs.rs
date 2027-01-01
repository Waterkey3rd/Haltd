//! M4 / P1-02 integration tests for zero-Lua pure-Rust declarative visualizers,
//! hardware read-admission budgets, `.FLM`-fenced Pack validation, and per-backend support matrix.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use haltd_catalog::{
    official_pack_support_matrix, validate_pack, AdmittedMemoryReader, AxisStatus, CatalogError,
    ChipPackManifest, DeclarativeChildProjection, DeclarativeTypeRule, PackArtifact,
    PackArtifactKind, PackMemoryKind, PackMemoryRegion, ProbeBackendId, PureVisualizers,
    ReadAdmissionBudget, PACK_SCHEMA_VERSION,
};
use symbols::MemoryReader;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("haltd-p1-02-cat-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct SliceMemory {
    regions: Vec<(u32, Vec<u8>)>,
}

impl MemoryReader for SliceMemory {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        for (base, data) in &self.regions {
            let start = u64::from(*base);
            let end = start + data.len() as u64;
            let req_start = u64::from(addr);
            let req_end = req_start + buf.len() as u64;
            if req_start >= start && req_end <= end {
                let off = (req_start - start) as usize;
                buf.copy_from_slice(&data[off..off + buf.len()]);
                return Ok(());
            }
        }
        Err(format!("unmapped read at {addr:#010x} ({} B)", buf.len()))
    }
}

#[test]
fn p1_02_pack_validation_verifies_blake3_and_rejects_flm_executables() {
    let tmp = Scratch::new("pack");
    let svd_bytes = b"<device><name>STM32F103C8</name></device>";
    fs::write(tmp.path().join("stm32f103.svd"), svd_bytes).unwrap();
    let svd_hash = blake3::hash(svd_bytes).to_hex().to_string();

    let valid_manifest = ChipPackManifest {
        schema_version: PACK_SCHEMA_VERSION,
        id: "official.stm32f1".to_owned(),
        version: "1.0.0".to_owned(),
        source_origin: "https://example.invalid/stm32f1-pack".to_owned(),
        arch: "arm-cortex-m".to_owned(),
        family: "STM32F1".to_owned(),
        chips: vec!["STM32F103C8".to_owned()],
        memory_map: vec![
            PackMemoryRegion {
                name: "FLASH".to_owned(),
                start: 0x0800_0000,
                size: 64 * 1024,
                kind: PackMemoryKind::Flash,
            },
            PackMemoryRegion {
                name: "SRAM".to_owned(),
                start: 0x2000_0000,
                size: 20 * 1024,
                kind: PackMemoryKind::Ram,
            },
        ],
        svd_path: Some("stm32f103.svd".to_owned()),
        artifacts: vec![PackArtifact {
            path: "stm32f103.svd".to_owned(),
            kind: PackArtifactKind::Svd,
            blake3_hex: svd_hash.clone(),
        }],
    };
    let ok = validate_pack(&valid_manifest, Some(tmp.path())).unwrap();
    assert_eq!(ok.artifacts_verified, 1);
    assert_eq!(ok.chip_count, 1);
    assert_eq!(ok.region_count, 2);

    // 1. Corrupting one byte fails blake3 verification.
    fs::write(
        tmp.path().join("stm32f103.svd"),
        b"<device>TAMPERED</device>",
    )
    .unwrap();
    let err = validate_pack(&valid_manifest, Some(tmp.path())).unwrap_err();
    assert!(
        matches!(err, CatalogError::ArtifactDigestMismatch { .. }),
        "{err}"
    );

    // 2. Executable .FLM artifact is rejected in artifacts or svd_path.
    let mut flm_svd = valid_manifest.clone();
    flm_svd.svd_path = Some("algo.FLM".to_owned());
    assert!(matches!(
        validate_pack(&flm_svd, None),
        Err(CatalogError::ExecutableFlmForbidden { .. })
    ));

    let mut flm_by_kind = valid_manifest.clone();
    flm_by_kind.artifacts = vec![PackArtifact {
        path: "algo.bin".to_owned(),
        kind: PackArtifactKind::FlmAlgorithm,
        blake3_hex: svd_hash.clone(),
    }];
    assert!(matches!(
        validate_pack(&flm_by_kind, None),
        Err(CatalogError::ExecutableFlmForbidden { .. })
    ));

    let mut flm_by_ext = valid_manifest.clone();
    flm_by_ext.artifacts = vec![PackArtifact {
        path: "STM32F10x_64.FLM".to_owned(),
        kind: PackArtifactKind::ChipDescriptor,
        blake3_hex: svd_hash.clone(),
    }];
    assert!(matches!(
        validate_pack(&flm_by_ext, None),
        Err(CatalogError::ExecutableFlmForbidden { .. })
    ));

    // 3. Structural & path-safety rejections.
    let mut bad_schema = valid_manifest.clone();
    bad_schema.schema_version = 99;
    assert!(matches!(
        validate_pack(&bad_schema, None),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut empty_id = valid_manifest.clone();
    empty_id.id = "  ".to_owned();
    assert!(matches!(
        validate_pack(&empty_id, None),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut no_chips = valid_manifest.clone();
    no_chips.chips.clear();
    assert!(matches!(
        validate_pack(&no_chips, None),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut no_regions = valid_manifest.clone();
    no_regions.memory_map.clear();
    assert!(matches!(
        validate_pack(&no_regions, None),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut bad_hex = valid_manifest.clone();
    bad_hex.artifacts[0].blake3_hex = "not-hex".to_owned();
    assert!(matches!(
        validate_pack(&bad_hex, None),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut traversal = valid_manifest.clone();
    traversal.artifacts = vec![PackArtifact {
        path: "../escape.svd".to_owned(),
        kind: PackArtifactKind::Svd,
        blake3_hex: svd_hash,
    }];
    assert!(matches!(
        validate_pack(&traversal, Some(tmp.path())),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut zero_region = valid_manifest.clone();
    zero_region.artifacts.clear();
    zero_region.memory_map[0].size = 0;
    assert!(matches!(
        validate_pack(&zero_region, None),
        Err(CatalogError::PackInvalid(_))
    ));

    let mut overflow_region = valid_manifest.clone();
    overflow_region.artifacts.clear();
    overflow_region.memory_map.push(PackMemoryRegion {
        name: "OVERFLOW".to_owned(),
        start: u64::MAX - 0xFFF,
        size: 0x2000,
        kind: PackMemoryKind::Peripheral,
    });
    assert!(matches!(
        validate_pack(&overflow_region, None),
        Err(CatalogError::PackInvalid(_))
    ));

    // Architecture-neutral 64-bit RISC-V pack validates cleanly without Cortex-M lock-in.
    let rv64_pack = ChipPackManifest {
        schema_version: PACK_SCHEMA_VERSION,
        id: "community.rv64-demo".to_owned(),
        version: "0.1.0".to_owned(),
        source_origin: "https://example.invalid/rv64-pack".to_owned(),
        arch: "riscv64".to_owned(),
        family: "RV64Demo".to_owned(),
        chips: vec!["RV64DEMO_A1".to_owned()],
        memory_map: vec![PackMemoryRegion {
            name: "DRAM".to_owned(),
            start: 0x0000_0001_0000_0000,
            size: 64 * 1024 * 1024,
            kind: PackMemoryKind::Ram,
        }],
        svd_path: None,
        artifacts: Vec::new(),
    };
    let rv64_ok = validate_pack(&rv64_pack, None).unwrap();
    assert_eq!(rv64_ok.arch, "riscv64");

    let mut overlap = valid_manifest;
    overlap.artifacts.clear();
    overlap.memory_map.push(PackMemoryRegion {
        name: "BAD_OVERLAP".to_owned(),
        start: 0x2000_1000,
        size: 1024,
        kind: PackMemoryKind::Ram,
    });
    assert!(matches!(
        validate_pack(&overlap, None),
        Err(CatalogError::PackInvalid(_))
    ));
}

#[test]
fn p1_02_declarative_rule_loading_handles_yaml_json_and_errors() {
    let tmp = Scratch::new("decl-loader");
    let rules = vec![DeclarativeTypeRule {
        match_prefix: "CustomRing".to_owned(),
        summary_template: Some("head={head}".to_owned()),
        children: vec![DeclarativeChildProjection {
            name: "head".to_owned(),
            field_path: "head".to_owned(),
        }],
        hide_children: false,
    }];
    let yaml_path = tmp.path().join("rules.yaml");
    let json_path = tmp.path().join("rules.json");
    let bad_json = tmp.path().join("bad.json");
    fs::write(&yaml_path, serde_yaml::to_string(&rules).unwrap()).unwrap();
    fs::write(&json_path, serde_json::to_string(&rules).unwrap()).unwrap();
    fs::write(&bad_json, "{not valid json").unwrap();

    let loaded = PureVisualizers::load_with_files(&[&yaml_path, &json_path]).unwrap();
    assert!(format!("{loaded:?}").contains("CustomRing"));

    let mut vis = PureVisualizers::with_builtin();
    assert!(matches!(
        vis.load_rules_file(&bad_json),
        Err(CatalogError::Json(_))
    ));
    assert!(matches!(
        vis.load_rules_file(&tmp.path().join("missing.yaml")),
        Err(CatalogError::Io(_))
    ));
}

#[test]
fn p1_02_backend_support_matrix_separates_jlink_probers_and_xrdap() {
    let matrix = official_pack_support_matrix();
    assert_eq!(matrix.rows.len(), 6);

    let jlink = matrix
        .rows
        .iter()
        .find(|r| r.backend == ProbeBackendId::JLink)
        .unwrap();
    assert!(jlink.v2_enabled);
    assert!(matches!(jlink.identify, AxisStatus::Verified { .. }));
    assert!(matches!(jlink.connect, AxisStatus::Verified { .. }));
    assert!(matches!(jlink.uid, AxisStatus::Verified { .. }));
    assert!(matches!(jlink.debug, AxisStatus::Verified { .. }));
    assert!(matches!(jlink.flash, AxisStatus::Verified { .. }));

    // Non-J-Link formal backends must NOT inherit J-Link verification claims.
    for id in [
        ProbeBackendId::ProbeRsStLink,
        ProbeBackendId::ProbeRsCmsisDapV2,
        ProbeBackendId::XrDapWired,
        ProbeBackendId::XrDapWireless1To1,
    ] {
        let row = matrix.rows.iter().find(|r| r.backend == id).unwrap();
        assert!(row.v2_enabled);
        assert!(matches!(row.debug, AxisStatus::SupportedUnverified { .. }));
        assert!(matches!(row.flash, AxisStatus::SupportedUnverified { .. }));
    }

    // XR-DAP TCP preview is explicitly separated and never upgraded silently.
    let tcp = matrix
        .rows
        .iter()
        .find(|r| r.backend == ProbeBackendId::XrDapTcpPreview)
        .unwrap();
    assert!(tcp.v2_enabled);
    assert!(matches!(tcp.debug, AxisStatus::PreviewOnly { .. }));
    assert!(matches!(tcp.flash, AxisStatus::PreviewOnly { .. }));
}

#[test]
fn p1_02_admitted_memory_reader_enforces_read_and_byte_budgets() {
    let mut mem = SliceMemory {
        regions: vec![(0x2000_0000, vec![0x42u8; 64])],
    };
    let mut reader = AdmittedMemoryReader::new(
        &mut mem,
        ReadAdmissionBudget {
            max_reads: 2,
            max_bytes: 8,
        },
    );
    let mut buf = [0u8; 4];
    reader.read(0x2000_0000, &mut buf).unwrap();
    reader.read(0x2000_0004, &mut buf).unwrap();
    assert_eq!(reader.reads_used(), 2);
    assert_eq!(reader.bytes_used(), 8);

    let err = reader.read(0x2000_0008, &mut buf).unwrap_err();
    assert!(err.contains("budget exceeded"), "{err}");
    assert!(matches!(
        reader.take_budget_error(),
        Some(CatalogError::ReadBudgetExceeded {
            reads: 3,
            bytes: 12,
            max_reads: 2,
            max_bytes: 8
        })
    ));
}

#[cfg(has_arm_gcc)]
mod real_elf_parity {
    use super::*;
    use haltd_catalog::inspect_static_type;
    use symbols::{LoadOptions, Place, SymbolDb, VirtualMembers};

    const FIXTURE: &str = env!("FIXTURE_ELF");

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

    fn setup() -> (SymbolDb, SliceMemory, PureVisualizers) {
        let db = SymbolDb::load(
            Path::new(FIXTURE),
            &LoadOptions {
                no_cache: true,
                ..LoadOptions::default()
            },
        )
        .unwrap();
        let elf = fs::read(FIXTURE).unwrap();
        let (data_addr, mut data) = section(&elf, ".data");
        data.resize(0x2000, 0);
        let (ro_addr, ro) = section(&elf, ".rodata");
        let mem = SliceMemory {
            regions: vec![(data_addr, data), (ro_addr, ro)],
        };
        (db, mem, PureVisualizers::with_builtin())
    }

    fn place(db: &SymbolDb, name: &str) -> Place {
        let var = db.globals(name).into_iter().next().unwrap();
        Place::new(var.addr, db.variable_type(&var).unwrap().unwrap())
    }

    #[test]
    fn p1_02_zero_lua_pure_visualizers_match_all_builtin_cpp_types_and_enforce_budget() {
        let (db, mut mem, rules) = setup();

        // Static layout inspection requires ZERO memory reads and reports fields or NotFound.
        let static_info = inspect_static_type(&db, "g_custom_ring").unwrap();
        assert_eq!(static_info.qualified_type, "CustomRing");
        assert!(static_info.size_bytes > 0);
        assert!(static_info.fields.iter().any(|f| f.name == "head"));
        assert!(matches!(
            inspect_static_type(&db, "no_such_symbol_xyz"),
            Err(CatalogError::Symbol(_))
        ));

        let sum = |mem: &mut SliceMemory, name: &str| {
            rules
                .render_admitted(&db, mem, place(&db, name), ReadAdmissionBudget::default())
                .unwrap()
                .unwrap()
                .summary
                .unwrap()
        };

        // Units, Eigen, arrays (plain, alias, single-base derived), optional.
        assert_eq!(sum(&mut mem, "g_unit"), "1.5 rad");
        assert_eq!(sum(&mut mem, "g_torque"), "2 m^2·kg/s^2");
        assert_eq!(sum(&mut mem, "g_mm"), "3 ×0.001 m");
        assert_eq!(sum(&mut mem, "g_vector"), "[1, 2, 3]");
        assert_eq!(sum(&mut mem, "g_matrix"), "[1, 3, 5; 2, 4, 6]");
        assert_eq!(sum(&mut mem, "g_row_major"), "[1, 2, 3; 4, 5, 6]");
        assert_eq!(sum(&mut mem, "g_quat"), "w=0.9 x=0.1 y=0.2 z=0.3");
        assert_eq!(sum(&mut mem, "g_array"), "[7, 8, 9]");
        assert_eq!(sum(&mut mem, "g_alias_array"), "[1.25, 2.5, -3.75]");
        assert!(sum(&mut mem, "g_derived_array").starts_with('['));
        assert_eq!(sum(&mut mem, "g_some"), "2.5");
        assert_eq!(sum(&mut mem, "g_none"), "nullopt");
        assert_eq!(sum(&mut mem, "g_opt_wrench_none"), "nullopt");
        assert!(rules
            .apply(&db, &mut mem, place(&db, "g_opt_wrench"))
            .is_some());

        // Containers: std::tuple, nested tuple, std::variant, std::span, std::string_view, etl::vector.
        let tuple_sum = sum(&mut mem, "g_tuple");
        assert!(
            tuple_sum.contains('5') && tuple_sum.contains("2.5"),
            "{tuple_sum}"
        );
        let ctrl_tuple_vis = rules
            .apply(&db, &mut mem, place(&db, "g_ctrl_tuple"))
            .unwrap();
        assert_eq!(ctrl_tuple_vis.children.as_ref().unwrap().len(), 4);

        let variant_sum = sum(&mut mem, "g_variant");
        assert_eq!(variant_sum, "index 1: 1.25");

        // Synthetic valueless std::variant (_M_index = 255).
        let var_place = place(&db, "g_variant");
        let (idx_off, _) = db.find_member(var_place.ty, "_M_index").unwrap().unwrap();
        let data_base = mem.regions[0].0;
        let idx_byte = (var_place.addr - data_base) as usize + idx_off as usize;
        let saved_idx = mem.regions[0].1[idx_byte];
        mem.regions[0].1[idx_byte] = 255;
        assert_eq!(sum(&mut mem, "g_variant"), "valueless");
        mem.regions[0].1[idx_byte] = saved_idx;

        assert_eq!(sum(&mut mem, "g_span"), "[11, 22, 33]");
        assert_eq!(sum(&mut mem, "g_view"), "\"hello\"");
        assert_eq!(sum(&mut mem, "g_etl"), "[5, 6]");

        // Plain struct without matching rule returns None.
        assert!(rules.apply(&db, &mut mem, place(&db, "g_plain")).is_none());

        // VirtualMembers::children and VirtualMembers::member (resolving=true path).
        let opt_children = rules.children(&db, place(&db, "g_none"), &mut mem).unwrap();
        assert_eq!(opt_children.len(), 2);
        assert_eq!(opt_children[0].0, "has_value");
        assert_eq!(opt_children[1].0, "value");
        assert!(rules
            .member(&db, place(&db, "g_derived_array"), "[1]", &mut mem)
            .is_some());

        // VirtualMembers expression evaluation works with zero Lua.
        let expr = symbols::parse("g_array[1]").unwrap();
        let evaluated = db.evaluate_virtual(&expr, &mut mem, Some(&rules)).unwrap();
        assert!(matches!(evaluated, symbols::Evaluated::Place(_)));

        // PureVisualizers::inspect_live coalesces contiguous composite reads (e.g. Eigen::Matrix)
        // into a single memory read so tight hop budgets never fail on multi-element objects.
        let mat = rules
            .inspect_live(
                &db,
                &mut mem,
                "g_matrix",
                &[],
                1,
                16,
                ReadAdmissionBudget {
                    max_reads: 1,
                    max_bytes: 64,
                },
            )
            .unwrap();
        assert_eq!(mat.value.as_deref(), Some("[1, 3, 5; 2, 4, 6]"));
        assert!(mat.expandable);
        assert_eq!(mat.children.len(), 6);
        assert_eq!(mat.children[1].name, "[0,1]");
        let cell = rules
            .inspect_live(
                &db,
                &mut mem,
                "g_matrix",
                &["[0,1]".to_owned()],
                0,
                0,
                ReadAdmissionBudget::default(),
            )
            .unwrap();
        assert_eq!(cell.value.as_deref(), Some("3"));

        let empty_opt = rules
            .inspect_live(
                &db,
                &mut mem,
                "g_none",
                &[],
                1,
                16,
                ReadAdmissionBudget::default(),
            )
            .unwrap();
        assert_eq!(empty_opt.value.as_deref(), Some("nullopt"));
        assert!(!empty_opt.expandable);
        assert!(empty_opt.children.is_empty());

        let computed = rules
            .inspect_live(
                &db,
                &mut mem,
                "1 + 2",
                &[],
                0,
                0,
                ReadAdmissionBudget::default(),
            )
            .unwrap();
        assert_eq!(computed.value.as_deref(), Some("3"));
        assert!(computed.dynamic);

        // Tight read admission budget rejects excessive reads cleanly.
        let err = rules
            .render_admitted(
                &db,
                &mut mem,
                place(&db, "g_matrix"),
                ReadAdmissionBudget {
                    max_reads: 2,
                    max_bytes: 8,
                },
            )
            .unwrap_err();
        assert!(
            matches!(err, CatalogError::ReadBudgetExceeded { .. }),
            "{err}"
        );

        // Pure declarative YAML & JSON custom rules (hide_children, nested field, missing field, unclosed brace).
        let tmp = Scratch::new("decl-rule");
        let yaml_path = tmp.path().join("custom.yaml");
        let custom_rules = vec![
            DeclarativeTypeRule {
                match_prefix: "units::unit_t<".to_owned(),
                summary_template: Some("custom_unit={m_value} miss={nope} {unclosed".to_owned()),
                children: vec![DeclarativeChildProjection {
                    name: "raw".to_owned(),
                    field_path: "m_value".to_owned(),
                }],
                hide_children: false,
            },
            DeclarativeTypeRule {
                match_prefix: "CustomRing".to_owned(),
                summary_template: Some("head={head} buf={storage}".to_owned()),
                children: Vec::new(),
                hide_children: true,
            },
        ];
        fs::write(&yaml_path, serde_yaml::to_string(&custom_rules).unwrap()).unwrap();
        let custom = PureVisualizers::load_with_files(&[&yaml_path]).unwrap();
        let vis = custom
            .render_admitted(
                &db,
                &mut mem,
                place(&db, "g_unit"),
                ReadAdmissionBudget::default(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            vis.summary.as_deref(),
            Some("custom_unit=1.5 miss=<missing> {unclosed")
        );
        assert_eq!(vis.children.unwrap()[0].0, "raw");

        let ring_vis = custom
            .apply(&db, &mut mem, place(&db, "g_custom_ring"))
            .unwrap();
        assert!(
            ring_vis
                .summary
                .as_deref()
                .unwrap()
                .starts_with("head=2 buf="),
            "{ring_vis:?}"
        );
        assert!(ring_vis.children.unwrap().is_empty());
    }
}
