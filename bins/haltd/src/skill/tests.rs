use super::version::{compare_versions, parse_skill_version, HALTD_VERSION, MANIFEST_FILE};
use super::*;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "haltd-skill-test-{}-{}-{seq}",
        std::process::id(),
        label
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_frontmatter_version_and_compares_semver() {
    let md = "---\nname: haltd\nmetadata:\n  version: \"0.10.1\"\n---\n# Body\n";
    assert_eq!(parse_skill_version(md).as_deref(), Some("0.10.1"));

    let legacy_top = "---\nname: haltd\nversion: 0.9.3\n---\n";
    assert_eq!(parse_skill_version(legacy_top).as_deref(), Some("0.9.3"));

    let missing = "---\nname: haltd\ndescription: none\n---\n";
    assert_eq!(parse_skill_version(missing), None);

    assert_eq!(compare_versions("0.10.1", "0.9.9"), Some(Ordering::Greater));
    assert_eq!(compare_versions("0.10.1", "0.10.1"), Some(Ordering::Equal));
    assert_eq!(
        compare_versions("0.10.1-rc.1", "0.10.1"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.10.1-rc.10", "0.10.1-rc.2"),
        Some(Ordering::Greater)
    );
    assert_eq!(compare_versions("not-a-ver", "0.10.1"), None);
}

#[test]
fn embedded_skill_assets_exclude_pycache_and_install_all_targets_and_custom_path() {
    let assets = embedded_asset_paths();
    assert!(!assets
        .iter()
        .any(|p| p.contains("__pycache__") || p.ends_with(".pyc")));

    let root = temp_dir("targets");
    let home = temp_dir("home");

    for &target in SkillTarget::ALL {
        let local_scope = SkillScope {
            target: Some(target),
            global: false,
            dir: Some(&root),
            path: None,
        };
        install_skill_with_home(&local_scope, false, false, Some(&home)).unwrap();
        let dest = target.destination(&root, false);
        assert!(
            dest.join("SKILL.md").is_file(),
            "missing local {:?}",
            target
        );
        assert!(dest.join(MANIFEST_FILE).is_file());

        // Re-installing identical files without --force skips cleanly.
        install_skill_with_home(&local_scope, false, false, Some(&home)).unwrap();
    }

    let custom = root.join("my-custom-agent/skills/haltd");
    let custom_scope = SkillScope {
        target: None,
        global: false,
        dir: None,
        path: Some(&custom),
    };
    install_skill_with_home(&custom_scope, false, false, Some(&home)).unwrap();
    assert!(custom.join("SKILL.md").is_file());
    assert!(custom.join("scripts/capture.py").is_file());

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn check_and_update_detect_outdated_modified_newer_and_prune_stale_files() {
    let root = temp_dir("lifecycle");
    let home = temp_dir("lifecycle-home");
    let scope = SkillScope {
        target: Some(SkillTarget::Claude),
        global: false,
        dir: Some(&root),
        path: None,
    };

    // 1. Not installed yet.
    let before = build_check_report(&scope, Some(&home)).unwrap();
    assert!(!before.ok);
    assert_eq!(before.status, SkillSyncStatus::NotInstalled);

    // 2. Fresh install must immediately pass version & integrity check.
    install_skill_with_home(&scope, false, false, Some(&home)).unwrap();
    let dest = SkillTarget::Claude.destination(&root, false);
    let fresh = build_check_report(&scope, Some(&home)).unwrap();
    assert!(fresh.ok, "fresh install must be up_to_date: {fresh:?}");
    assert_eq!(fresh.status, SkillSyncStatus::UpToDate);
    assert_eq!(
        fresh.checked[0].skill_version.as_deref(),
        Some(HALTD_VERSION)
    );

    // 3. Simulate outdated version + stale managed file + user custom file.
    fs::write(
        dest.join("SKILL.md"),
        "---\nname: haltd\nmetadata:\n  version: \"0.9.0\"\n---\nold\n",
    )
    .unwrap();
    fs::write(dest.join("reference/old-removed.md"), "stale").unwrap();
    fs::write(dest.join("user-notes.md"), "keep me").unwrap();
    let mut manifest = read_manifest(&dest).unwrap();
    manifest.files.push("reference/old-removed.md".to_owned());
    fs::write(
        dest.join(MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let outdated = build_check_report(&scope, Some(&home)).unwrap();
    assert!(!outdated.ok);
    assert_eq!(outdated.status, SkillSyncStatus::Outdated);
    assert_eq!(outdated.checked[0].skill_version.as_deref(), Some("0.9.0"));

    // Update refreshes files, prunes stale managed file, and preserves user file.
    let update = run_update_skill(&scope, false, false, Some(&home)).unwrap();
    assert!(update.updated[0].updated);
    assert_eq!(update.updated[0].previous_version.as_deref(), Some("0.9.0"));
    assert_eq!(update.updated[0].removed, vec!["reference/old-removed.md"]);
    assert!(!dest.join("reference/old-removed.md").exists());
    assert!(dest.join("user-notes.md").is_file());

    // 4. Simulate installed skill newer than this haltd binary.
    fs::write(
        dest.join("SKILL.md"),
        "---\nname: haltd\nmetadata:\n  version: \"99.0.0\"\n---\nfuture\n",
    )
    .unwrap();
    let newer = build_check_report(&scope, Some(&home)).unwrap();
    assert!(!newer.ok);
    assert_eq!(newer.status, SkillSyncStatus::NewerSkill);
    assert!(run_update_skill(&scope, false, false, Some(&home)).is_err());
    // Explicit --force allows downgrade.
    let forced = run_update_skill(&scope, false, true, Some(&home)).unwrap();
    assert!(forced.updated[0].updated);

    // 5. Simulate modified file while version matches.
    fs::write(dest.join("templates/verify.yaml"), "modified: true\n").unwrap();
    let modified = build_check_report(&scope, Some(&home)).unwrap();
    assert!(!modified.ok);
    assert_eq!(modified.status, SkillSyncStatus::Modified);
    assert!(modified.checked[0]
        .modified_files
        .contains(&"templates/verify.yaml".to_owned()));

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn embedded_skill_md_version_matches_cargo_pkg_version() {
    let raw = SkillAssets::get("SKILL.md").expect("embedded SKILL.md");
    let text = std::str::from_utf8(raw.data.as_ref()).expect("utf8 SKILL.md");
    assert_eq!(
        parse_skill_version(text).as_deref(),
        Some(HALTD_VERSION),
        "skills/haltd/SKILL.md metadata.version must equal Cargo workspace version"
    );
}

#[test]
fn skill_cli_parses_mainstream_targets_custom_path_check_and_update() {
    use crate::cli::{Cli, Command, SkillCommand};
    use clap::Parser;

    for target in [
        "claude", "agents", "codex", "cursor", "gemini", "copilot", "windsurf", "opencode",
    ] {
        let cli = Cli::parse_from(["haltd", "skill", "install", "--target", target]);
        assert!(matches!(
            cli.command,
            Command::Skill {
                action: SkillCommand::Install {
                    target: Some(_),
                    path: None,
                    ..
                }
            }
        ));
    }

    let custom = Cli::parse_from([
        "haltd",
        "skill",
        "install",
        "--path",
        "/tmp/custom-agent/skills/haltd",
    ]);
    assert!(matches!(
        custom.command,
        Command::Skill {
            action: SkillCommand::Install {
                target: None,
                path: Some(_),
                ..
            }
        }
    ));

    // Must reject neither --target nor --path, and both together.
    assert!(Cli::try_parse_from(["haltd", "skill", "install"]).is_err());
    assert!(Cli::try_parse_from([
        "haltd", "skill", "install", "--target", "claude", "--path", "/tmp/x"
    ])
    .is_err());

    let check = Cli::parse_from(["haltd", "skill", "check", "--json"]);
    assert!(matches!(
        check.command,
        Command::Skill {
            action: SkillCommand::Check { .. }
        }
    ));

    let update = Cli::parse_from(["haltd", "skill", "update", "--all", "--json"]);
    assert!(matches!(
        update.command,
        Command::Skill {
            action: SkillCommand::Update { all: true, .. }
        }
    ));
}

#[test]
fn auto_discovery_finds_multiple_installs_and_requires_all_for_batch_update() {
    let root = temp_dir("multi");
    let home = temp_dir("multi-home");

    install_skill_with_home(
        &SkillScope {
            target: Some(SkillTarget::Claude),
            global: false,
            dir: Some(&root),
            path: None,
        },
        false,
        false,
        Some(&home),
    )
    .unwrap();
    install_skill_with_home(
        &SkillScope {
            target: Some(SkillTarget::Cursor),
            global: false,
            dir: Some(&root),
            path: None,
        },
        false,
        false,
        Some(&home),
    )
    .unwrap();

    let scan = SkillScope {
        target: None,
        global: false,
        dir: Some(&root),
        path: None,
    };
    let check = build_check_report(&scan, Some(&home)).unwrap();
    assert_eq!(check.checked.len(), 2);

    // Without --all, updating multiple discovered locations refuses.
    assert!(run_update_skill(&scan, false, false, Some(&home)).is_err());
    // With --all, updates both cleanly.
    let updated = run_update_skill(&scan, true, false, Some(&home)).unwrap();
    assert_eq!(updated.updated.len(), 2);

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&home);
}
