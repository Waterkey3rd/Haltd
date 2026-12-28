use super::*;

#[test]
fn missing_sections_take_defaults() {
    let config: ProjectConfig = serde_yaml::from_str("target: { family: stm32h7 }").unwrap();
    assert_eq!(config.target.family.as_deref(), Some("stm32h7"));
    assert!(config.debug.mask_interrupts_on_step);
    assert_eq!(config.debug.flash_breakpoints, FlashBreakpoints::Auto);
}

#[test]
fn debug_options_parse() {
    let config: ProjectConfig = serde_yaml::from_str(
        "debug: { maskInterruptsOnStep: false, flashBreakpoints: never, freezeOnHalt: [iwdg1] }",
    )
    .unwrap();
    assert!(!config.debug.mask_interrupts_on_step);
    assert_eq!(config.debug.flash_breakpoints, FlashBreakpoints::Never);
    assert_eq!(config.debug.freeze_on_halt, ["iwdg1"]);
}

#[test]
fn device_names_map_to_families() {
    assert_eq!(family_for_device("STM32H723VG"), Some("stm32h7"));
    assert_eq!(family_for_device("STM32H743ZI"), Some("stm32h74"));
    assert_eq!(family_for_device("STM32G474RE"), Some("stm32g4"));
    assert_eq!(family_for_device("STM32G431CB"), Some("stm32g4"));
    assert_eq!(family_for_device("stm32f103c8"), Some("stm32f1"));
    assert_eq!(family_for_device("nRF52840"), None);
}

#[test]
fn rtt_options_default_true_and_parse_camel_case() {
    let default_cfg: ProjectConfig = serde_yaml::from_str("").unwrap();
    assert!(default_cfg.rtt.auto_decode);
    assert!(default_cfg.rtt.auto_timeline);
    let parsed: ProjectConfig = serde_yaml::from_str(
        "rtt: { config: custom.yaml, autoDecode: false, autoTimeline: false }",
    )
    .unwrap();
    assert_eq!(parsed.rtt.config.as_deref(), Some("custom.yaml"));
    assert!(!parsed.rtt.auto_decode);
    assert!(!parsed.rtt.auto_timeline);
}

#[test]
fn recording_options_take_defaults_and_parse_camel_case() {
    let default_cfg: ProjectConfig = serde_yaml::from_str("").unwrap();
    assert_eq!(default_cfg.recording, RecordingOptions::default());
    assert!(default_cfg.recording.auto_rolling);
    assert_eq!(default_cfg.recording.retention_secs, 300);
    assert_eq!(default_cfg.recording.max_size_mb, 512);
    assert_eq!(default_cfg.recording.segment_secs, 10);
    assert_eq!(default_cfg.recording.segment_max_mb, 4);
    assert_eq!(default_cfg.recording.flush_interval_ms, 200);
    assert_eq!(default_cfg.recording.sync_interval_ms, 1000);

    let parsed: ProjectConfig = serde_yaml::from_str(
        "recording: { autoRolling: false, retentionSecs: 600, maxSizeMb: 256, segmentSecs: 15, segmentMaxMb: 8, flushIntervalMs: 100, syncIntervalMs: 500 }",
    )
    .unwrap();
    assert!(!parsed.recording.auto_rolling);
    assert_eq!(parsed.recording.retention_secs, 600);
    assert_eq!(parsed.recording.max_size_mb, 256);
    assert_eq!(parsed.recording.segment_secs, 15);
    assert_eq!(parsed.recording.segment_max_mb, 8);
    assert_eq!(parsed.recording.flush_interval_ms, 100);
    assert_eq!(parsed.recording.sync_interval_ms, 500);
}

#[test]
fn resolve_visualizer_files_picks_up_default_and_deduplicates() {
    let dir = std::env::temp_dir().join(format!("haltd-proj-vis-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let haltd_dir = dir.join(".haltd");
    let sub_dir = dir.join("build").join("Debug");
    std::fs::create_dir_all(&haltd_dir).unwrap();
    std::fs::create_dir_all(&sub_dir).unwrap();

    let default_yaml = haltd_dir.join("visualizers.yaml");
    let extra_yaml = haltd_dir.join("extra.yaml");
    std::fs::write(&default_yaml, "[]\n").unwrap();
    std::fs::write(&extra_yaml, "-- extra\n").unwrap();

    // Implicit .haltd/visualizers.yaml is picked up before configured files.
    let resolved = ProjectConfig::resolve_visualizer_files(&dir, &[".haltd/extra.yaml".into()]);
    assert_eq!(resolved, vec![default_yaml.clone(), extra_yaml.clone()]);

    // Explicit ordering overrides implicit placement without duplication.
    let ordered = ProjectConfig::resolve_visualizer_files(
        &dir,
        &[".haltd/extra.yaml".into(), ".haltd/visualizers.yaml".into()],
    );
    let extra = extra_yaml.clone();
    assert_eq!(ordered, vec![extra_yaml, default_yaml.clone()]);

    // discover_visualizer_files picks up default without project.yaml, and both with it.
    assert_eq!(
        ProjectConfig::discover_visualizer_files(&dir),
        vec![default_yaml.clone()]
    );
    std::fs::write(
        haltd_dir.join("project.yaml"),
        "visualizers:\n  - .haltd/extra.yaml\n",
    )
    .unwrap();
    assert_eq!(
        ProjectConfig::discover_visualizer_files(&dir),
        vec![default_yaml, extra]
    );

    // find_haltd_workspace walks upward from nested subdirectories.
    assert_eq!(
        find_haltd_workspace(&sub_dir).as_deref(),
        Some(dir.as_path())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strips_jsonc_comments_without_corrupting_urls() {
    let src = r#"{
        // comment
        "url": "http://127.0.0.1:47110/ws", /* inline */
        "device": "STM32F103C8"
    }"#;
    let val: Value = serde_json::from_str(&strip_jsonc_comments(src)).unwrap();
    assert_eq!(val["url"], "http://127.0.0.1:47110/ws");
    assert_eq!(val["device"], "STM32F103C8");
}

#[test]
fn discovers_haltd_project_yaml_with_local_overrides_and_ignores_vscode() {
    let dir = std::env::temp_dir().join(format!("haltd-engine-proj-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".vscode")).unwrap();
    fs::create_dir_all(dir.join(".haltd")).unwrap();
    // Legacy .vscode/launch.json must be ignored completely by Rust engine discovery.
    fs::write(
        dir.join(".vscode/launch.json"),
        r#"{
          "configurations": [{
            "name": "Haltd: Build & Debug",
            "type": "haltd",
            "request": "launch",
            "device": "STM32H743ZI",
            "elf": "${workspaceFolder}/build/legacy.elf"
          }]
        }"#,
    )
    .unwrap();
    fs::write(
        dir.join(".haltd/project.yaml"),
        "target:\n  device: STM32F103C8\n  elf: build/fw.elf\n  interface: SWD\n  speed: 4000\nbuild:\n  command: cmake --build build\ndebug:\n  maskInterruptsOnStep: false\n",
    )
    .unwrap();
    fs::write(
        dir.join(".haltd/local.yaml"),
        "target:\n  speed: 8000\n  serial: 99887766\n",
    )
    .unwrap();
    fs::write(
        dir.join(".haltd/timeline-presets.json"),
        r#"{"version":1,"activePreset":"Default","presets":[{"name":"Default","signals":[{"kind":"expr","expr":"g_x","mode":"hss"}]}]}"#,
    )
    .unwrap();

    let summary = discover_project(&dir).unwrap();
    assert_eq!(summary.device.as_deref(), Some("STM32F103C8"));
    assert_eq!(summary.family.as_deref(), Some("stm32f1"));
    assert_eq!(summary.speed_khz, Some(8000));
    assert_eq!(summary.serial.as_deref(), Some("99887766"));
    assert_eq!(summary.probe_selector.as_deref(), Some("99887766"));
    assert!(Path::new(summary.elf.as_deref().unwrap()).ends_with(Path::new("build/fw.elf")));
    assert_eq!(
        summary.build_command.as_deref(),
        Some("cmake --build build")
    );
    assert_eq!(summary.config_source.as_deref(), Some("project.yaml"));
    assert_eq!(summary.active_preset.as_deref(), Some("Default"));
    assert_eq!(summary.preset_signals, 1);

    let merged = ProjectConfig::load_workspace(&dir).unwrap();
    assert_eq!(merged.target.serial.as_deref(), Some("99887766"));
    assert_eq!(
        merged.effective_probe_config().selector.as_deref(),
        Some("99887766")
    );
    assert!(!merged.debug.mask_interrupts_on_step);
    assert_eq!(merged.recording.retention_secs, 300);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_project_writes_yaml_local_yaml_and_idempotent_gitignore() {
    let dir = std::env::temp_dir().join(format!("haltd-engine-init-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("build")).unwrap();
    fs::write(dir.join("CMakeLists.txt"), "project(demo)\n").unwrap();

    let init = init_project(
        &dir,
        &InitProjectOptions {
            device: Some("STM32G474RE".to_owned()),
            elf: Some("build/demo.elf".to_owned()),
            interface: Some("SWD".to_owned()),
            speed: Some(8000),
            probe_kind: Some(ProbeKind::JLink),
            serial: Some("123456".to_owned()),
            dll: Some("/opt/jlink/libjlinkarm.so".to_owned()),
            build_command: None,
            force: false,
        },
    )
    .unwrap();
    assert!(init.ok);
    assert!(init.local_yaml.is_some());

    let gitignore = fs::read_to_string(dir.join(".haltd/.gitignore")).unwrap();
    for entry in ["recordings/", "runs/", "state.json", "local.yaml"] {
        assert!(gitignore.lines().any(|l| l.trim() == entry));
    }
    ensure_haltd_gitignore(&dir).unwrap();
    let gitignore_again = fs::read_to_string(dir.join(".haltd/.gitignore")).unwrap();
    assert_eq!(gitignore, gitignore_again);

    let project_text = fs::read_to_string(dir.join(".haltd/project.yaml")).unwrap();
    assert!(project_text.contains("STM32G474RE"));
    assert!(!project_text.contains("123456"));

    let summary = discover_project(&dir).unwrap();
    assert_eq!(summary.device.as_deref(), Some("STM32G474RE"));
    assert_eq!(summary.probe_kind.as_deref(), Some("jlink"));
    assert_eq!(summary.probe_selector.as_deref(), Some("123456"));
    assert_eq!(summary.serial.as_deref(), Some("123456"));
    assert_eq!(summary.dll.as_deref(), Some("/opt/jlink/libjlinkarm.so"));
    assert_eq!(
        summary.build_command.as_deref(),
        Some("cmake --build build")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn direct_tcp_pin_is_independent_of_the_endpoint() {
    let mut cfg: ProjectConfig =
        serde_yaml::from_str("probe: {kind: xrdap, selector: 'tcp:probe.local'}").unwrap();
    assert!(cfg.effective_probe_config().expected_serial.is_none());
    cfg.apply_local(serde_yaml::from_str("probe: {expectedSerial: XR-ABC}").unwrap());
    let probe = cfg.effective_probe_config();
    assert_eq!(probe.selector.as_deref(), Some("tcp:probe.local"));
    assert_eq!(probe.expected_serial.as_deref(), Some("XR-ABC"));
    cfg.apply_local(serde_yaml::from_str("probe: {expectedSerial: ''}").unwrap());
    assert!(cfg.effective_probe_config().expected_serial.is_none());
}

#[test]
fn explicit_local_probe_choice_can_clear_inherited_selection() {
    let project = "probe: {kind: jlink, selector: 123, dll: old.so}";
    for (local, expected) in [
        (
            r#"probe: {kind: auto, selector: "", dll: ""}"#,
            ProbeConfig::default(),
        ),
        (
            r#"probe: {kind: xrdap, serial: "tcp:x.local", dll: ""}"#,
            ProbeConfig {
                kind: ProbeKind::XrDap,
                selector: Some("tcp:x.local".into()),
                ..Default::default()
            },
        ),
    ] {
        let mut cfg: ProjectConfig = serde_yaml::from_str(project).unwrap();
        let yaml = format!("{local}\ntarget: {{serial: 456, dll: legacy.so}}");
        cfg.apply_local(serde_yaml::from_str(&yaml).unwrap());
        assert_eq!(cfg.effective_probe_config(), expected);
    }
    let mut cfg: ProjectConfig = serde_yaml::from_str(project).unwrap();
    cfg.apply_local(serde_yaml::from_str("probe: {kind: auto}").unwrap());
    assert_eq!(
        cfg.effective_probe_config().selector.as_deref(),
        Some("123")
    );
}

#[test]
fn local_yaml_supports_legacy_int_serial_and_new_probe_section() {
    let dir = std::env::temp_dir().join(format!("haltd-engine-local-probe-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".haltd")).unwrap();
    fs::write(
        dir.join(".haltd/project.yaml"),
        "target:\n  device: STM32G474RE\n  elf: build/app.elf\n",
    )
    .unwrap();

    // 1. Legacy integer `target.serial` in `.haltd/local.yaml`
    fs::write(
        dir.join(".haltd/local.yaml"),
        "target:\n  serial: 69402581\n  dll: /opt/segger/libjlinkarm.so\n",
    )
    .unwrap();
    let legacy_cfg = ProjectConfig::load_workspace(&dir).unwrap();
    assert_eq!(
        legacy_cfg.effective_probe_config(),
        ProbeConfig {
            kind: ProbeKind::Auto,
            selector: Some("69402581".to_owned()),
            dll: Some(PathBuf::from("/opt/segger/libjlinkarm.so")),
            expected_serial: None,
            log_file: None,
        }
    );

    // 2. Modern `probe:` section with XR-DAP selector
    fs::write(
        dir.join(".haltd/local.yaml"),
        "probe:\n  kind: xrdap\n  selector: \"tcp:xrdap-1a2b.local\"\n",
    )
    .unwrap();
    let modern_cfg = ProjectConfig::load_workspace(&dir).unwrap();
    assert_eq!(
        modern_cfg.effective_probe_config(),
        ProbeConfig {
            kind: ProbeKind::XrDap,
            selector: Some("tcp:xrdap-1a2b.local".to_owned()),
            dll: None,
            expected_serial: None,
            log_file: None,
        }
    );
    let summary = discover_project(&dir).unwrap();
    assert_eq!(summary.probe_kind.as_deref(), Some("xrdap"));
    assert_eq!(
        summary.probe_selector.as_deref(),
        Some("tcp:xrdap-1a2b.local")
    );
    assert_eq!(summary.serial.as_deref(), Some("tcp:xrdap-1a2b.local"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sampling_options_support_generic_rate_hz_period_us_and_legacy_hss() {
    let generic_period: SamplingOptions =
        serde_yaml::from_str("periodUs: 250\nwatchRateHz: 10\n").unwrap();
    assert_eq!(generic_period.effective_period_us(), 250);
    assert_eq!(generic_period.watch_rate_hz, 10);

    let rate_only: SamplingOptions = serde_yaml::from_str("rateHz: 2000\n").unwrap();
    assert_eq!(rate_only.effective_period_us(), 500);

    let legacy_hss: SamplingOptions = serde_yaml::from_str("hss:\n  periodUs: 2000\n").unwrap();
    assert_eq!(legacy_hss.effective_period_us(), 2000);

    let default_opts = SamplingOptions::default();
    assert_eq!(default_opts.effective_period_us(), 1000);
}

#[test]
fn fallback_elf_prefers_newest_valid_arm_elf_and_ignores_non_arm() {
    let dir =
        std::env::temp_dir().join(format!("haltd-engine-arm-elf-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("build")).unwrap();

    // Fake non-ARM ELF (x86_64 e_machine = 62)
    let mut bad_elf = vec![0u8; 64];
    bad_elf[0..4].copy_from_slice(b"\x7fELF");
    bad_elf[4] = 1;
    bad_elf[5] = 1;
    bad_elf[18..20].copy_from_slice(&62u16.to_le_bytes());
    fs::write(dir.join("build/bad.elf"), &bad_elf).unwrap();

    // Valid ARM ELF header (ELF32 LE, e_machine = 40)
    let mut arm_elf = vec![0u8; 64];
    arm_elf[0..4].copy_from_slice(b"\x7fELF");
    arm_elf[4] = 1;
    arm_elf[5] = 1;
    arm_elf[18..20].copy_from_slice(&40u16.to_le_bytes());
    fs::write(dir.join("build/fw.elf"), &arm_elf).unwrap();

    let summary = discover_project(&dir).unwrap();
    assert!(summary.elf.as_deref().unwrap().ends_with("fw.elf"));
    assert!(summary.elf_exists);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn discover_project_preserves_speed_auto_flag() {
    let dir = std::env::temp_dir().join(format!("haltd-engine-speed-auto-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".haltd")).unwrap();

    fs::write(
        dir.join(".haltd/project.yaml"),
        "target:\n  device: STM32H723VG\n  speed: \"auto\"\n",
    )
    .unwrap();
    let auto_summary = discover_project(&dir).unwrap();
    assert!(auto_summary.speed_auto);
    assert_eq!(auto_summary.speed_khz, Some(4000));

    fs::write(
        dir.join(".haltd/project.yaml"),
        "target:\n  device: STM32H723VG\n  speed: 8000\n",
    )
    .unwrap();
    let fixed_summary = discover_project(&dir).unwrap();
    assert!(!fixed_summary.speed_auto);
    assert_eq!(fixed_summary.speed_khz, Some(8000));

    let _ = fs::remove_dir_all(&dir);
}
