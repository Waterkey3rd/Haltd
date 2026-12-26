use super::*;
use probe_api::{ProbeDescriptor, ProbeKind, TransportKind};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "haltd-udev-test-{}-{}-{seq}",
        std::process::id(),
        label
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn canonical_rules_cover_xrdap_stlink_and_cmsis_dap_v2_and_omit_jlink_by_default() {
    assert_eq!(
        parse_rules_version(BASE_RULES).as_deref(),
        Some(HALTD_VERSION)
    );
    assert!(is_managed_by_haltd(BASE_RULES));

    // XR-DAP USB (1d50:6199) and Espressif USB Serial/JTAG (303a:1001 USB + tty)
    assert!(builtin_covers_vid_pid(0x1d50, 0x6199));
    assert!(builtin_covers_vid_pid(0x303a, 0x1001));
    assert!(BASE_RULES.contains(
        r#"SUBSYSTEM=="tty", ATTRS{idVendor}=="303a", ATTRS{idProduct}=="1001", ENV{HALTD_PROBE}="1""#
    ));

    // All 10 ST-Link PIDs supported by probe-rs 0.32
    for pid in [
        0x3748u16, 0x374b, 0x374a, 0x3742, 0x3752, 0x374e, 0x374f, 0x3753, 0x3754, 0x3757,
    ] {
        assert!(
            builtin_covers_vid_pid(0x0483, pid),
            "missing ST-Link PID 0483:{pid:04x}"
        );
    }

    // CMSIS-DAP v2 generic match + key known probes
    assert!(BASE_RULES.contains(r#"ATTR{product}=="*CMSIS-DAP*""#));
    assert!(BASE_RULES.contains(r#"ATTR{product}=="*CMSIS_DAP*""#));
    for (vid, pid) in [(0x0d28, 0x0204), (0x2e8a, 0x000c), (0x1a86, 0x8012)] {
        assert!(builtin_covers_vid_pid(vid, pid));
    }

    // J-Link is omitted by default (SEGGER software installs 99-jlink.rules)
    assert!(!BASE_RULES.contains(r#"ATTR{idVendor}=="1366""#));
    assert!(BASE_RULES.contains(r#"TAG+="uaccess""#));
    assert!(BASE_RULES.contains(r#"ENV{ID_MM_DEVICE_IGNORE}="1""#));
}

#[test]
fn render_supports_group_mode_with_jlink_and_extra_vid_pid_and_rejects_bad_input() {
    let rendered = render_rules(&UdevRenderArgs {
        group: Some("plugdev".to_owned()),
        mode: Some("0660".to_owned()),
        with_jlink: true,
        extra_vid_pids: vec!["CAFE:BEEF".to_owned()],
    })
    .unwrap();

    assert!(rendered.contains(r#"ATTR{idVendor}=="1366""#));
    assert!(rendered.contains(r#"ATTR{idVendor}=="cafe", ATTR{idProduct}=="beef""#));
    assert!(rendered.contains(r#", GROUP="plugdev", MODE="0660""#));

    // Reject shell/udev injection in group or invalid VID:PID
    assert!(render_rules(&UdevRenderArgs {
        group: Some("plugdev\", RUN+=\"/bin/sh".to_owned()),
        ..Default::default()
    })
    .is_err());
    assert!(parse_vid_pid("123:4567").is_err());
    assert!(parse_vid_pid("zzzz:1234").is_err());
    assert!(parse_vid_pid("0483").is_err());
}

#[test]
fn status_and_file_lifecycle_detect_missing_outdated_custom_probes_and_refuse_unmanaged_delete() {
    let dir = temp_dir("status");
    let rules_file = dir.join(RULES_FILENAME);
    fs::write(dir.join("99-jlink.rules"), "# segger\n").unwrap();

    let denied_custom = ProbeDescriptor {
        kind: ProbeKind::ProbeRs,
        transport: TransportKind::Usb,
        product: "Custom DAP".into(),
        selector: "1234:abcd:0001".into(),
        serial: Some("0001".into()),
        vid: Some(0x1234),
        pid: Some(0xabcd),
        busy: None,
        permission_denied: true,
    };

    // Before install: detects missing rules, other rules, headless hint, and custom VID:PID
    let before = collect_status(&dir, std::slice::from_ref(&denied_custom), true);
    assert!(!before.installed);
    assert!(!before.up_to_date);
    assert_eq!(before.other_probe_rules, vec!["99-jlink.rules"]);
    assert_eq!(before.permission_denied_probes.len(), 1);
    assert!(!before.permission_denied_probes[0].covered_by_builtin);
    let rec = before.recommended_action.as_deref().unwrap();
    assert!(rec.contains("--extra-vid-pid 1234:abcd"));
    assert!(rec.contains("--group plugdev"));

    // Write rules and verify status reports up-to-date when probes are accessible
    let rules = render_rules(&UdevRenderArgs::default()).unwrap();
    write_rules_file(&rules_file, &rules, &UdevRenderArgs::default()).unwrap();
    let after = collect_status(&dir, &[], false);
    assert!(after.installed);
    assert!(after.managed_by_haltd);
    assert!(after.up_to_date);
    assert!(after.recommended_action.is_none());

    // Managed file removes cleanly
    remove_rules_file(&rules_file).unwrap();
    assert!(!rules_file.exists());

    // Unmanaged file is never deleted
    fs::write(&rules_file, "# user hand-written rules\n").unwrap();
    assert!(remove_rules_file(&rules_file).is_err());
    assert!(rules_file.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_parses_probe_udev_subcommands() {
    use crate::cli::{Cli, Command, ProbeCommand};
    use clap::Parser;

    let print = Cli::parse_from([
        "haltd",
        "probe",
        "udev",
        "print",
        "--with-jlink",
        "--group",
        "plugdev",
        "--extra-vid-pid",
        "faed:4873",
    ]);
    assert!(matches!(
        print.command,
        Command::Probe {
            action: ProbeCommand::Udev(UdevCommand::Print(_))
        }
    ));

    let status = Cli::parse_from(["haltd", "probe", "udev", "status", "--json"]);
    assert!(status.json);
    assert!(matches!(
        status.command,
        Command::Probe {
            action: ProbeCommand::Udev(UdevCommand::Status)
        }
    ));

    let install = Cli::parse_from([
        "haltd",
        "probe",
        "udev",
        "install",
        "--mode",
        "0666",
        "--no-reload",
    ]);
    assert!(matches!(
        install.command,
        Command::Probe {
            action: ProbeCommand::Udev(UdevCommand::Install {
                no_reload: true,
                ..
            })
        }
    ));

    // Reject invalid mode values
    assert!(Cli::try_parse_from(["haltd", "probe", "udev", "print", "--mode", "0777"]).is_err());
}
