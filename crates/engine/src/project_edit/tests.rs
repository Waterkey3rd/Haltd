use super::*;

#[test]
fn upsert_project_preserves_comments_and_replaces_multiline_freeze_list() {
    let existing = "\
# Team shared config
target:
  device: \"STM32H723VG\" # comment
  speed: 4000
debug:
  # keep this safety note
  maskInterruptsOnStep: true
  freezeOnHalt:
    - tim1
    - iwdg1
  vectorCatch: true
";
    let res = upsert_project_yaml(
        Some(existing),
        &ProjectPatch {
            mask_interrupts_on_step: Some(false),
            vector_catch: Some(false),
            freeze_on_halt: Some(vec![
                "tim1".into(),
                "tim8".into(),
                "iwdg1".into(),
                "tim1".into(),
            ]),
            ..ProjectPatch::default()
        },
    );
    assert!(res.changed);
    assert!(res.text.contains("# keep this safety note"));
    assert!(res.text.contains("  maskInterruptsOnStep: false\n"));
    assert!(res.text.contains("  freezeOnHalt: [tim1, tim8, iwdg1]\n"));
    assert!(!res.text.contains("- tim1"));
    assert!(res.text.contains("  vectorCatch: false\n"));
    let parsed: ProjectConfig = serde_yaml::from_str(&res.text).unwrap();
    assert!(!parsed.debug.mask_interrupts_on_step);
    assert!(!parsed.debug.vector_catch);
    assert_eq!(parsed.debug.freeze_on_halt, vec!["tim1", "tim8", "iwdg1"]);
}

#[test]
fn upsert_local_preserves_serial_alias_and_flow_style_and_rejects_ambiguous() {
    let flow = "probe: {kind: jlink, serial: 123, logFile: debug.log} # flow\n";
    let res = upsert_local_yaml(
        Some(flow),
        &LocalPatch {
            probe_kind: Some("xrdap".into()),
            probe_selector: Some("mdns:XRobot-ABC".into()),
            ..LocalPatch::default()
        },
    )
    .unwrap();
    assert!(res.changed);
    assert!(res.text.contains("serial: \"mdns:XRobot-ABC\""));
    assert!(res.text.contains("logFile: debug.log"));
    assert!(res.text.contains("# flow"));
    assert!(!res.text.contains("selector:"));

    for bad in [
        "probe: {kind: auto,\n selector: abc}\n",
        "probe: {serial: ABC, selector: DEF}\n",
        "probe: *defaults\n",
        "probe:\n  kind: auto\nprobe: {kind: jlink}\n",
    ] {
        let err = upsert_local_yaml(
            Some(bad),
            &LocalPatch {
                probe_kind: Some("xrdap".into()),
                probe_selector: Some("mdns:ABC".into()),
                ..LocalPatch::default()
            },
        );
        assert!(err.is_err(), "expected failure for {bad:?}");
    }
}

#[test]
fn patch_workspace_routes_shadowed_fields_to_local_and_clears_inherited_dll() {
    let dir = std::env::temp_dir().join(format!("haltd-pedit-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".haltd")).unwrap();
    fs::write(
        dir.join(".haltd/project.yaml"),
        "target:\n  device: \"STM32H723VG\"\n  speed: 4000\nprobe:\n  kind: jlink\n  dll: \"shared.so\"\n",
    )
    .unwrap();
    fs::write(dir.join(".haltd/local.yaml"), "target:\n  speed: 8000\n").unwrap();

    // Speed is shadowed in local.yaml, so editing speed updates local.yaml instead of project.yaml.
    let speed_res = patch_workspace(
        &dir,
        Some(&ProjectPatch {
            speed: Some(SpeedSetting::Mode("auto".into())),
            ..ProjectPatch::default()
        }),
        None,
    )
    .unwrap();
    assert_eq!(speed_res.wrote_file.as_deref(), Some("local"));
    let cfg = ProjectConfig::load_workspace(&dir).unwrap();
    assert_eq!(cfg.target.speed, Some(SpeedSetting::Mode("auto".into())));

    // Switching to xrdap clears inherited shared.so DLL automatically.
    let probe_res = patch_workspace(
        &dir,
        None,
        Some(&LocalPatch {
            probe_kind: Some("xrdap".into()),
            probe_selector: Some("mdns:XRobot-123".into()),
            ..LocalPatch::default()
        }),
    )
    .unwrap();
    assert_eq!(probe_res.wrote_file.as_deref(), Some("local"));
    let cfg2 = ProjectConfig::load_workspace(&dir).unwrap();
    assert_eq!(cfg2.effective_probe_config().kind, ProbeKind::XrDap);
    assert_eq!(cfg2.effective_probe_config().dll, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_xrdap_endpoint_matches_strict_scheme_and_host_rules() {
    for valid in [
        "tcp:probe.local:3241",
        "tcp:[::1]:3241",
        "tcp:192.168.1.50",
        "mdns:XRobot-XRDAP-ABC",
        "usb:abc123",
        "serial:COM7",
    ] {
        assert!(
            validate_xrdap_endpoint(valid).is_ok(),
            "expected ok: {valid}"
        );
    }
    for invalid in [
        "probe.local",
        "tcp:",
        "tcp:host:0",
        "tcp:host:65536",
        "tcp:host:test",
        "mdns:abc\nprobe:",
        "mdns:has space",
        "mdns:a:b",
        "serial: COM7",
    ] {
        assert!(
            validate_xrdap_endpoint(invalid).is_err(),
            "expected err: {invalid}"
        );
    }
}

#[test]
fn select_probe_supports_dry_run_optimistic_lock_and_clears_inherited_fields() {
    let dir = std::env::temp_dir().join(format!("haltd-psel-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 1. dry_run never creates .haltd/ on disk and detects concurrent external edits.
    let plan = select_probe(
        &dir,
        &ProbeSelectOptions {
            kind: "xrdap".into(),
            selector: "mdns:XRobot-XRDAP-ABC".into(),
            dry_run: true,
            expected_hash: None,
        },
    )
    .unwrap();
    assert!(!plan.applied);
    assert!(plan.changed);
    assert!(!dir.join(".haltd").exists());

    fs::create_dir_all(dir.join(".haltd")).unwrap();
    let local_file = dir.join(".haltd/local.yaml");
    fs::write(&local_file, "probe: {kind: jlink, selector: 123}\n").unwrap();
    let stale_err = select_probe(
        &dir,
        &ProbeSelectOptions {
            kind: "xrdap".into(),
            selector: "mdns:XRobot-XRDAP-ABC".into(),
            dry_run: false,
            expected_hash: Some(plan.local_hash),
        },
    );
    assert!(stale_err.unwrap_err().contains("changed"));

    // 2. Inherited DLL cleared when selecting xrdap; auto clears inherited serial & dll.
    let project_file = dir.join(".haltd/project.yaml");
    let shared =
        "probe: {kind: jlink, selector: 777, dll: \"shared.so\"}\ntarget: {device: STM32F407VG}\n";
    fs::write(&project_file, shared).unwrap();
    let legacy = "# Leave this alone\ntarget: {serial: 42, dll: legacy.so, speed: 4000}\n";
    for probe_block in [
        "probe: {kind: jlink, serial: 123, logFile: debug.log} # flow\n",
        "probe:\n  kind: jlink\n  serial: 123 # serial\n  logFile: debug.log\n",
    ] {
        fs::write(&local_file, format!("{legacy}{probe_block}")).unwrap();
        let preview = select_probe(
            &dir,
            &ProbeSelectOptions {
                kind: "xrdap".into(),
                selector: "mdns:XRobot-XRDAP-ABC".into(),
                dry_run: true,
                expected_hash: None,
            },
        )
        .unwrap();
        assert!(preview.clear_dll);

        let saved = select_probe(
            &dir,
            &ProbeSelectOptions {
                kind: "xrdap".into(),
                selector: "mdns:XRobot-XRDAP-ABC".into(),
                dry_run: false,
                expected_hash: Some(preview.local_hash),
            },
        )
        .unwrap();
        assert!(saved.applied);
        let persisted = fs::read_to_string(&local_file).unwrap();
        assert!(persisted.starts_with(legacy));
        assert!(persisted.includes_line("logFile: debug.log"));
        assert!(!persisted.contains("selector:"));
        let cfg = ProjectConfig::load_workspace(&dir).unwrap();
        assert_eq!(cfg.effective_probe_config().kind, ProbeKind::XrDap);
        assert_eq!(
            cfg.effective_probe_config().selector.as_deref(),
            Some("mdns:XRobot-XRDAP-ABC")
        );
        assert_eq!(cfg.effective_probe_config().dll, None);

        select_probe(
            &dir,
            &ProbeSelectOptions {
                kind: "auto".into(),
                selector: String::new(),
                dry_run: false,
                expected_hash: None,
            },
        )
        .unwrap();
        let auto_cfg = ProjectConfig::load_workspace(&dir).unwrap();
        assert_eq!(auto_cfg.effective_probe_config().kind, ProbeKind::Auto);
        assert_eq!(auto_cfg.effective_probe_config().selector, None);
        assert_eq!(auto_cfg.effective_probe_config().dll, None);
        assert_eq!(fs::read_to_string(&project_file).unwrap(), shared);
    }

    let _ = fs::remove_dir_all(&dir);
}

trait StrContainsLine {
    fn includes_line(&self, sub: &str) -> bool;
}
impl StrContainsLine for str {
    fn includes_line(&self, sub: &str) -> bool {
        self.contains(sub)
    }
}
