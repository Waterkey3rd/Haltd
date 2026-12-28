//! M5 / P1-03 upgrade/rollback drill on a clean empty-cache machine and cross-crate
//! frozen minimal public surface consistency verification.

mod p0_05_common;

use std::path::PathBuf;
use std::sync::Arc;

use haltd_catalog::PACK_SCHEMA_VERSION;
use haltd_operator::OPERATOR_SCHEMA_VERSION;
use haltd_run::{
    frozen_public_surface, inspect_artifact_readonly, MissingResource, OpenedBundle,
    ReadabilityClass,
};
use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
use haltd_session::tool_spec::TOOL_MANIFEST_SCHEMA_VERSION;
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::{Channel, LaunchProfile};
use server::preview::PreviewRuntime;

use p0_05_common::{http_rpc, Scratch};

#[test]
fn p1_03_empty_cache_upgrade_rollback_drill_preserves_isolation_and_offline_bundles() {
    let tmp = Scratch::new("p1-03-drill");
    let workspace = tmp.path().join("clean_project");
    let stable_cache = tmp.path().join("empty_stable_cache");
    let preview_cache = tmp.path().join("empty_preview_cache");

    // 1. Stable daemon starts cleanly on empty cache (simulating pre-upgrade 0.10.1 installation).
    let stable_profile = LaunchProfile::for_channel(Channel::Stable, &stable_cache);
    let preview_profile = LaunchProfile::for_channel(Channel::Preview, &preview_cache);
    assert_ne!(stable_profile.http_port, preview_profile.http_port);
    assert_ne!(stable_profile.dap_port, preview_profile.dap_port);
    assert_ne!(
        stable_profile.project_write_dir,
        preview_profile.project_write_dir
    );

    let stable_daemon = start_embedded_daemon(0, 0, None).unwrap();

    // 2. Upgrade to Preview side-by-side: stable daemon stays alive and untouched while preview
    //    records an HLREC v3 Run and exports a minimal offline Bundle v1 without ELF.
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-p103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::new(preview_profile, broker);
    let preview_daemon = start_embedded_daemon(0, 0, Some(Arc::clone(&runtime))).unwrap();

    let started = http_rpc(
        preview_daemon.http_port(),
        "preview.run.start",
        json!({
            "workspace": workspace.to_string_lossy(),
            "sources": [{"id": 1, "name": "iq", "unit": "A"}],
        }),
    )["result"]
        .clone();
    let run_id = started["runId"].as_str().unwrap().to_owned();
    let run_dir = PathBuf::from(started["dir"].as_str().unwrap());
    assert!(run_dir.to_string_lossy().contains(".haltd-preview"));

    let _ = http_rpc(
        preview_daemon.http_port(),
        "preview.run.append",
        json!({
            "runId": run_id,
            "sourceId": 1,
            "samples": [
                {"sourceSeq": 1, "hostCaptureNs": 1_000_000, "value": 1.25},
                {"sourceSeq": 2, "hostCaptureNs": 2_000_000, "value": 2.50}
            ]
        }),
    );
    let _ = http_rpc(
        preview_daemon.http_port(),
        "preview.run.stop",
        json!({"runId": run_id}),
    );

    let bundle_dir = tmp.path().join("exported_bundle_v1");
    let export_resp = http_rpc(
        preview_daemon.http_port(),
        "preview.bundle.export",
        json!({
            "sourceRunDir": run_dir.to_string_lossy(),
            "outputDir": bundle_dir.to_string_lossy(),
            "elfAvailable": false,
        }),
    )["result"]
        .clone();
    assert_eq!(export_resp["executesCode"], json!(false));

    // 3. Rollback drill: shut down preview daemon; stable daemon continues serving uninterrupted.
    preview_daemon.shutdown();
    let stable_status = http_rpc(stable_daemon.http_port(), "session.status", json!({}));
    assert!(stable_status["result"].is_object(), "{stable_status}");
    stable_daemon.shutdown();

    // 4. Clean empty-cache offline read after rollback: raw Run & Bundle v1 remain readable & untouched!
    let run_report = inspect_artifact_readonly(&run_dir);
    assert!(run_report.input_untouched);
    assert_eq!(run_report.readability, ReadabilityClass::FullRecomputable);
    assert_eq!(run_report.total_samples, 2);

    let bundle_report = inspect_artifact_readonly(&bundle_dir);
    assert!(bundle_report.input_untouched);
    assert!(bundle_report
        .missing_resources
        .contains(&MissingResource::MissingElf));
    let opened_bundle = OpenedBundle::open(&bundle_dir).unwrap();
    assert!(!opened_bundle.manifest().executes_code);
    assert_eq!(opened_bundle.batches().len(), 1);
}

#[test]
fn p1_03_frozen_public_surface_versions_stay_in_sync_across_v2_crates() {
    let surface = frozen_public_surface();
    assert_eq!(surface.operator_schema_version, OPERATOR_SCHEMA_VERSION);
    assert_eq!(
        surface.tool_manifest_schema_version,
        TOOL_MANIFEST_SCHEMA_VERSION
    );
    assert_eq!(surface.pack_schema_version, PACK_SCHEMA_VERSION);
    assert_eq!(surface.product_version, env!("CARGO_PKG_VERSION"));
}
