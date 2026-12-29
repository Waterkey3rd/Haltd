use super::*;

#[test]
fn builtin_h7_and_h74_layouts_and_overlays_resolve() {
    let reg = TargetRegistry::builtin();

    let h723 = reg.resolve("STM32H723VG", None).unwrap();
    assert_eq!(h723.overlay.as_ref().unwrap().family, "stm32h7");
    assert!(h723.covers(MemoryKind::Ram, 0x2404_FFFF));
    assert!(!h723.covers(MemoryKind::Ram, 0x2405_0000));
    assert!(h723.covers(MemoryKind::Flash, 0x080F_FFFF));

    let h743 = reg.resolve("STM32H743IIT6", None).unwrap();
    assert_eq!(h743.chip.name, "STM32H743II");
    assert_eq!(h743.overlay.as_ref().unwrap().family, "stm32h74");
    assert!(h743.covers(MemoryKind::Ram, 0x2407_FFFF));
    assert!(h743.covers(MemoryKind::Ram, 0x3004_7FFF));
    assert!(h743.covers(MemoryKind::Flash, 0x081F_FFFF));
    assert!(h743.is_flash_overlap(0x0800_1000, 16));
    assert!(!h743.is_flash_overlap(0x2000_0000, 16));
}

#[test]
fn builtin_g4_and_f1_cover_expected_ram_and_flash() {
    let reg = TargetRegistry::builtin();

    let g4 = reg.resolve("STM32G431CB", None).unwrap();
    assert_eq!(g4.overlay.as_ref().unwrap().family, "stm32g4");
    assert_eq!(g4.chip.name, "STM32G431CB");
    for (kind, end) in [
        (MemoryKind::Ram, 0x1000_2800),
        (MemoryKind::Ram, 0x2000_8000),
        (MemoryKind::Flash, 0x0802_0000),
    ] {
        assert!(g4.covers(kind, end - 1));
        assert!(!g4.covers(kind, end));
    }
    let g474 = reg.resolve("STM32G474RE", None).unwrap();
    assert!(g474.covers(MemoryKind::Flash, 0x0807_ffff));

    let f1 = reg.resolve("stm32f103c8", None).unwrap();
    assert_eq!(f1.overlay.as_ref().unwrap().family, "stm32f1");
    assert!(f1.covers(MemoryKind::Ram, 0x2000_4FFF));
    assert!(!f1.covers(MemoryKind::Ram, 0x2000_5000));
    assert!(f1.covers(MemoryKind::Flash, 0x0800_FFFF));
    assert!(!f1.covers(MemoryKind::Flash, 0x0801_0000));
    assert!(!f1.is_flash_overlap(0x0800_0004, 0));
}

#[test]
fn chips_without_overlay_still_resolve_memory_map() {
    let reg = TargetRegistry::builtin();
    let f4 = reg.resolve("STM32F407VG", None).unwrap();
    assert!(f4.overlay.is_none());
    assert!(f4.covers(MemoryKind::Ram, 0x2001_FFFF));
    assert!(f4.covers(MemoryKind::Flash, 0x080F_FFFF));
    assert!(!f4.memory_bounds().is_empty());

    let nrf = reg.target_for_attach("nRF52840_xxAA").unwrap();
    assert!(!nrf.flash_algorithms.is_empty());
    assert!(reg.resolve("unknown-xyz", None).is_none());
}

#[test]
fn external_yaml_with_flash_algorithm_loads_into_registry() {
    let custom_yaml = r#"
name: CustomMcu
manufacturer:
  id: 0x20
  cc: 0x00
variants:
  - name: CUSTOM_CHIP_1
    part: 0x1234
    svd: null
    cores:
      - name: main
        type: armv8m
        core_access_options: !Arm
          ap: !v1 0
          targetsel: null
          debug_base: null
          cti_base: null
          jtag_tap: null
    memory_map:
      - !Ram
        name: SRAM
        range: { start: 0x20000000, end: 0x20010000 }
        cores: [main]
      - !Nvm
        name: FLASH
        range: { start: 0x08000000, end: 0x08040000 }
        cores: [main]
    flash_algorithms: [custom_algo]
    rtt_scan_ranges: null
flash_algorithms:
  - name: custom_algo
    description: Custom Flash Algorithm
    default: true
    instructions: AAAA
    load_address: 0x20000000
    data_load_address: 0x20001000
    pc_init: 0x20000001
    pc_uninit: 0x20000011
    pc_program_page: 0x20000021
    pc_erase_sector: 0x20000031
    pc_erase_all: null
    pc_verify: null
    pc_blank_check: null
    pc_read: null
    data_section_offset: 0x100
    flash_properties:
      address_range: { start: 0x08000000, end: 0x08040000 }
      page_size: 0x800
      erased_byte_value: 0xff
      program_page_timeout: 500
      erase_sector_timeout: 1000
      sectors:
        - { size: 0x800, address: 0x0 }
    cores: [main]
    stack_size: 1024
"#;
    let mut reg = TargetRegistry::new();
    reg.add_family_from_yaml(custom_yaml).unwrap();
    let resolved = reg.resolve("CUSTOM_CHIP_1", None).unwrap();
    assert_eq!(resolved.family_name, "CustomMcu");
    assert_eq!(resolved.flash_algorithms.len(), 1);
    assert_eq!(resolved.flash_algorithms[0].name, "custom_algo");
    assert_eq!(resolved.flash_algorithms[0].instructions, vec![0, 0, 0]);
    assert!(resolved.covers(MemoryKind::Flash, 0x0803_FFFF));
    assert_eq!(resolved.source, "external");
    let unconfirmed_attach = reg.target_for_attach("custom_chip_1").unwrap();
    assert!(unconfirmed_attach.flash_algorithms.is_empty());
    assert_eq!(unconfirmed_attach.memory_map, resolved.chip.memory_map);
    reg.confirm_flash_digest(&resolved.external_flash_algorithms[0].blake3_hex);
    let attach = reg.target_for_attach("custom_chip_1").unwrap();
    assert_eq!(attach.flash_algorithms[0].instructions, vec![0, 0, 0]);
    assert_eq!(attach.memory_map, resolved.chip.memory_map);
    assert!(reg.add_family_from_yaml(custom_yaml).is_err());
    assert_eq!(reg.list_catalog().len(), 1);
    reg.add_family_from_yaml(&custom_yaml.replace("CustomMcu", "ConflictingMcu"))
        .unwrap();
    assert!(matches!(
        reg.target_for_attach("CUSTOM_CHIP_1"),
        Err(TargetError::Ambiguous { .. })
    ));
    assert!(reg.memory_bounds_for("CUSTOM_CHIP_1", None).is_empty());
}

#[test]
fn catalog_lists_builtin_chips_with_sizes_and_manufacturer() {
    let catalog = TargetRegistry::builtin().list_catalog();
    assert!(catalog.len() >= 5);
    for (name, flash, ram) in [
        ("STM32F103C8", 64, 20),
        ("STM32G431CB", 128, 32),
        ("STM32G474RE", 512, 128),
        ("STM32L476RG", 1024, 128),
        ("STM32F407VG", 1024, 192),
        ("nRF52840_xxAA", 1024, 256),
    ] {
        let e = catalog.iter().find(|e| e.name == name).unwrap();
        assert_eq!(
            (e.flash_size, e.ram_size),
            (flash * 1024, ram * 1024),
            "{name}"
        );
    }
    let h723 = catalog.iter().find(|e| e.name == "STM32H723VG").unwrap();
    assert_eq!(h723.manufacturer, "STMicroelectronics");
    assert_eq!(h723.family.as_deref(), Some("stm32h7"));
    assert_eq!(h723.flash_size, 0x0010_0000);
    // ITCM + DTCM + D1 + D2 + D3 = 64K + 128K + 320K + 32K + 16K = 560 KiB
    assert_eq!(h723.ram_size, 560 * 1024);

    let h743 = catalog.iter().find(|e| e.name == "STM32H743ZI").unwrap();
    // Registry describes the primary SRAM banks, not D2 alias or backup SRAM.
    assert_eq!(h743.flash_size, 0x0020_0000);
    // ITCM 64K + DTCM 128K + D1 512K + D2 288K + D3 64K = 1056 KiB
    assert_eq!(h743.ram_size, 1056 * 1024);
}

#[test]
fn search_ranking_does_not_decide_selection() {
    let packages = ["MCUx".to_owned()];
    assert_eq!(catalog_name_match("MCU1-A", "MCU1"), Some("prefix"));
    assert_eq!(
        match_device("MCU1-A", &packages, DeviceQuery::Search("MCU1")),
        Some(("prefix", None))
    );
    assert_eq!(
        match_device("MCU1-A", &packages, DeviceQuery::Select("mcu1")),
        Some(("package", Some("MCUx")))
    );
    assert_eq!(
        match_device("MCU1-A", &packages, DeviceQuery::Select("MCUA")),
        None
    );
}

#[test]
fn only_complete_unambiguous_names_select_a_target() {
    let reg = TargetRegistry::builtin();
    assert!(reg.search("  stm32h743 ").len() > 1);
    for name in [
        "",
        "STM32H74",
        "STM32H743I",
        "STM32H743IIT",
        "STM32H743IIT!",
        "STM32H743IIT6X",
        "Corte1-M3",
    ] {
        assert!(
            matches!(
                reg.target_for_attach(name),
                Err(TargetError::UnknownChip(_))
            ),
            "{name}"
        );
        assert!(reg.memory_bounds_for(name, Some("stm32h74")).is_empty());
    }
    let exact = reg.search(" stm32h743ii ");
    assert!(exact
        .iter()
        .any(|entry| entry.match_kind == "exact" && entry.name == "STM32H743II"));
    let hits = reg.search("stm32h743iit6");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_kind, "package");
    assert_eq!(hits[0].matched_package.as_deref(), Some("STM32H743IITx"));
    assert_eq!(
        reg.target_for_attach(" stm32h743iit6 ").unwrap().name,
        "STM32H743II"
    );
    assert_eq!(
        reg.target_for_attach("STM32H743ZIT6").unwrap().name,
        "STM32H743ZI"
    );
    assert_eq!(
        reg.target_for_attach("STM32L476RGT6").unwrap().name,
        "STM32L476RG"
    );
}

#[test]
fn catalog_presence_is_not_permission_to_attach() {
    let reg = TargetRegistry::builtin();
    assert!(matches!(
        reg.target_for_attach("riscv"),
        Err(TargetError::UnsupportedCore(_))
    ));
    assert!(matches!(
        reg.target_for_attach("Cortex-M3"),
        Err(TargetError::MissingMap(_))
    ));
    for name in ["RP2040", "STM32H745ZI", "STM32H747XI"] {
        assert!(reg.resolve(name, None).is_some());
        assert!(matches!(
            reg.target_for_attach(name),
            Err(TargetError::CoreSelection(_))
        ));
    }
}

#[test]
fn an_overlay_alone_cannot_create_a_memory_map() {
    let reg = TargetRegistry::builtin();
    assert!(reg.resolve_overlay("Unknown", None).unwrap().is_none());
    assert_eq!(
        reg.resolve_overlay("Unknown", Some("stm32g4"))
            .unwrap()
            .unwrap()
            .family,
        "stm32g4"
    );
    assert!(reg.resolve("Unknown", Some("stm32g4")).is_none());
}

#[test]
fn external_pack_directory_loads_targets_and_overlays_without_code_changes() {
    let dir = std::env::temp_dir().join(format!("haltd-target-pack-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("targets")).unwrap();
    std::fs::create_dir_all(dir.join("overlays")).unwrap();
    std::fs::write(
        dir.join("targets/gd32e23x.yaml"),
        r#"
name: GD32E23xCustom
manufacturer:
  id: 0x20
  cc: 0x00
variants:
  - name: GD32E230C8_CUSTOM
    part: 0x2300
    svd: null
    cores:
      - name: main
        type: armv8m
        core_access_options: !Arm
          ap: !v1 0
          targetsel: null
          debug_base: null
          cti_base: null
          jtag_tap: null
    memory_map:
      - !Ram
        name: SRAM
        range: { start: 0x20000000, end: 0x20002000 }
        cores: [main]
      - !Nvm
        name: FLASH
        range: { start: 0x08000000, end: 0x08010000 }
        cores: [main]
    flash_algorithms: []
    rtt_scan_ranges: null
flash_algorithms: []
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("overlays/gd32e23x.yaml"),
        r#"
family: gd32e23x
arch: arm-cortex-m
matchPrefixes: [GD32E230]
postConnect:
  - { name: DBG_CTL0, addr: 0x40015804, set: 0x00000007 }
freeze:
  fwdgt: { addr: 0x40015808, bit: 12 }
"#,
    )
    .unwrap();

    let mut reg = TargetRegistry::with_builtins();
    let stats = reg.load_external_dir(&dir).unwrap();
    assert_eq!(
        stats,
        ExternalLoadStats {
            families: 1,
            overlays: 1
        }
    );
    let desc = reg.describe("GD32E230C8_CUSTOM", None).unwrap();
    assert_eq!(desc.source, "external");
    let ov = desc.overlay.expect("external overlay auto-matched");
    assert_eq!(ov.family, "gd32e23x");
    assert_eq!(ov.arch, "arm-cortex-m");
    assert_eq!(ov.freeze[0].name, "fwdgt");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn external_flash_algorithm_reports_provenance_strips_on_attach_and_requires_confirmation() {
    let ws = std::env::temp_dir().join(format!("haltd-flash-gate-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ws);
    let target_file = ws.join(".haltd/packs/custom/targets/custom_flash.yaml");
    std::fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    let yaml = r#"
name: CustomFlashFamily
manufacturer:
  id: 0x20
  cc: 0x00
variants:
  - name: CUSTOM_FLASH_M4
    part: 0x4200
    svd: null
    cores:
      - name: main
        type: armv7em
        core_access_options: !Arm
          ap: !v1 0
          targetsel: null
          debug_base: null
          cti_base: null
          jtag_tap: null
    memory_map:
      - !Ram
        name: SRAM
        range: { start: 0x20000000, end: 0x20010000 }
        cores: [main]
      - !Nvm
        name: FLASH
        range: { start: 0x08000000, end: 0x08040000 }
        cores: [main]
    flash_algorithms: [custom_algo]
    rtt_scan_ranges: null
flash_algorithms:
  - name: custom_algo
    description: Custom external flash loader
    default: true
    instructions: AAAA
    load_address: 0x20000000
    pc_init: 0
    pc_uninit: 4
    pc_program_page: 8
    pc_erase_sector: 12
    data_section_offset: 16
    flash_properties:
      address_range: { start: 0x08000000, end: 0x08040000 }
      page_size: 256
      erased_byte_value: 255
      program_page_timeout: 500
      erase_sector_timeout: 500
      sectors:
        - size: 4096
          address: 0
"#;
    std::fs::write(&target_file, yaml).unwrap();

    let mut reg = TargetRegistry::for_workspace(Some(&ws)).unwrap();
    let desc = reg.describe("CUSTOM_FLASH_M4", None).unwrap();
    assert_eq!(desc.external_flash_algorithms.len(), 1);
    let info = &desc.external_flash_algorithms[0];
    assert_eq!(info.name, "custom_algo");
    assert!(info.source_origin.contains("custom_flash.yaml"));
    assert_eq!(info.blake3_hex.len(), 64);
    assert!(!info.confirmed);

    // Zero-code attach works with external flash algorithms stripped.
    let attach_target = reg.target_for_attach("CUSTOM_FLASH_M4").unwrap();
    assert!(
        attach_target.flash_algorithms.is_empty(),
        "unconfirmed external flash algorithms must be stripped on attach"
    );

    // Flashing MUST fail with explicit provenance & blake3 digest before confirmation.
    let err = reg.target_for_flash("CUSTOM_FLASH_M4").unwrap_err();
    assert!(
        matches!(
            err,
            TargetError::UnconfirmedExternalFlashAlgorithm {
                ref blake3_hex,
                ..
            } if blake3_hex == &info.blake3_hex
        ),
        "unexpected error: {err:?}"
    );

    // Explicit confirmation by matching blake3 digest enables flash algorithms.
    reg.confirm_flash_digest(&info.blake3_hex);
    let desc_after = reg.describe("CUSTOM_FLASH_M4", None).unwrap();
    assert!(desc_after.external_flash_algorithms[0].confirmed);
    let flash_target = reg.target_for_flash("CUSTOM_FLASH_M4").unwrap();
    assert_eq!(flash_target.flash_algorithms.len(), 1);
    let attach_after = reg.target_for_attach("CUSTOM_FLASH_M4").unwrap();
    assert_eq!(attach_after.flash_algorithms.len(), 1);

    let _ = std::fs::remove_dir_all(&ws);
}
