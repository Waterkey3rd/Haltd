//! P0-04b preview data-line HTTP JSON-RPC integration test:
//! `preview.plan.admit`, `preview.run.appendRtt`, `preview.run.reanchorClock`,
//! `preview.run.recordFault`, `preview.bundle.export` (preview + write),
//! `preview.bundle.inspect`, and missing-index `preview.run.summary` — all with
//! ZERO hardware probe calls.

mod p0_05_common;

use std::fs;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_mock::MockProbe;
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::{Channel, LaunchProfile};
use server::preview::{PreviewRuntime, ProbeHandleExecutor};

use p0_05_common::{http_rpc, Scratch};

fn total_probe_calls(handle: &ProbeHandle) -> u64 {
    handle.stats().iter().map(|q| q.executed).sum()
}

fn spawn_connected_mock() -> (ProbeActor, ProbeHandle) {
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, vec![0u8; 0x1000]);
    let actor = ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    handle
        .call_blocking(Priority::P0, |p| {
            p.connect(&probe_api::ConnectCfg::default())
        })
        .expect("actor connect")
        .expect("mock connect");
    (actor, handle)
}

#[test]
fn p0_04b_preview_plan_rtt_clock_fault_bundle_and_missing_index_zero_probe_calls() {
    let tmp = Scratch::new("p04b-rpc");
    let (actor, probe_handle) = spawn_connected_mock();
    let profile = LaunchProfile::for_channel(Channel::Preview, &tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-p04b"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::with_hardware(
        profile,
        broker,
        Arc::new(ProbeHandleExecutor::new(probe_handle.clone(), None)),
    );
    let daemon = start_embedded_daemon(0, 0, Some(Arc::clone(&runtime))).unwrap();
    let calls_start = total_probe_calls(&probe_handle);

    // 1. CapturePlan admission: valid plan admitted, MMIO + unexplained RTT rejected (0 probe calls).
    let admitted = http_rpc(
        daemon.http_port(),
        "preview.plan.admit",
        json!({
            "probeKind": "jlink",
            "speedKhz": 4000,
            "plan": {
                "signals": [{
                    "id": 1,
                    "name": "iq",
                    "expr": "g_hss[0]",
                    "unit": "A",
                    "explicitAddr": 0x20000100_u32,
                    "explicitSize": 4,
                    "rateHz": 1000,
                    "priority": 10,
                    "constraint": {
                        "allowRateDowngrade": false,
                        "allowPollFallback": false,
                        "noImplicitHalt": true
                    }
                }],
                "rttChannels": [{
                    "channel": 0,
                    "name": "Terminal",
                    "expectedBytesPerSec": 1024,
                    "requireTargetSyncErrorNs": null
                }],
                "triggerWindow": {"label": "fault", "preWindowMs": 10000, "postWindowMs": 3000},
                "storageBudget": {"maxTotalBytes": null, "maxBytesPerSec": null, "onFull": "stopRecording"}
            }
        }),
    );
    assert_eq!(
        admitted["result"]["status"],
        json!("admitted"),
        "{admitted}"
    );
    let resolved_plan = admitted["result"]["plan"].clone();
    assert!(!resolved_plan["planDigest"].as_str().unwrap().is_empty());

    let rejected = http_rpc(
        daemon.http_port(),
        "preview.plan.admit",
        json!({
            "plan": {
                "signals": [{
                    "id": 1,
                    "name": "mmio",
                    "expr": "GPIOA->ODR",
                    "unit": null,
                    "explicitAddr": 0x4001080C_u32,
                    "explicitSize": 4,
                    "rateHz": 1000,
                    "priority": 10,
                    "constraint": {
                        "allowRateDowngrade": false,
                        "allowPollFallback": false,
                        "noImplicitHalt": true
                    }
                }],
                "rttChannels": [{
                    "channel": 2,
                    "name": "can",
                    "expectedBytesPerSec": 2048,
                    "requireTargetSyncErrorNs": 2000000
                }],
                "triggerWindow": null,
                "storageBudget": {"maxTotalBytes": null, "maxBytesPerSec": null, "onFull": "stopRecording"}
            }
        }),
    );
    assert_eq!(
        rejected["result"]["status"],
        json!("rejected"),
        "{rejected}"
    );
    assert_eq!(rejected["result"]["reasons"].as_array().unwrap().len(), 2);

    // 2. Start Run binding resolvedPlan + RTT channel, ingest batch, raw RTT, clock reanchor, and fault card.
    let started = http_rpc(
        daemon.http_port(),
        "preview.run.start",
        json!({
            "dir": tmp.path().join("runs").to_string_lossy(),
            "sources": [{"id": 1, "name": "iq", "unit": "A"}],
            "rttChannels": [{"channel": 0, "name": "Terminal"}],
            "resolvedPlan": resolved_plan,
        }),
    );
    let run_id = started["result"]["runId"].as_str().unwrap().to_owned();
    let run_dir = started["result"]["dir"].as_str().unwrap().to_owned();

    let _ = http_rpc(
        daemon.http_port(),
        "preview.run.append",
        json!({
            "runId": run_id,
            "sourceId": 1,
            "samples": [{"sourceSeq": 1, "hostCaptureNs": 10000000, "value": 4.5}],
        }),
    );
    let rtt_rep = http_rpc(
        daemon.http_port(),
        "preview.run.appendRtt",
        json!({
            "runId": run_id,
            "channel": 0,
            "byteOffset": 0,
            "hostCaptureNs": 12000000,
            "bytesBase64": BASE64.encode(b"T1:4200\n"),
            "readBoundary": true,
        }),
    );
    assert!(
        rtt_rep["result"]["revision"].as_u64().unwrap() >= 2,
        "{rtt_rep}"
    );

    let clk1 = http_rpc(
        daemon.http_port(),
        "preview.run.reanchorClock",
        json!({
            "runId": run_id,
            "segment": {
                "clockDomain": {"kind": "probeUs"},
                "epoch": 1,
                "mappingVersion": 1,
                "anchorHostNs": 10000000,
                "anchorRawTick": 100,
                "nsPerTick": 1000.0,
                "estimatedErrorNs": 500000,
                "timeQuality": {"kind": "targetSynced", "estimated_error_ns": 500000},
                "reason": "initial"
            }
        }),
    );
    assert!(clk1.get("error").is_none(), "{clk1}");

    let fault_rep = http_rpc(
        daemon.http_port(),
        "preview.run.recordFault",
        json!({
            "runId": run_id,
            "faultCard": {
                "cardId": 0,
                "observedHostNs": 15000000,
                "stopId": 3,
                "exception": 3,
                "exceptionName": "HardFault",
                "summary": "Fault on SN-602710142",
                "imprecise": false,
                "cfsr": 0,
                "hfsr": 0,
                "mmfar": 0,
                "bfar": 0,
                "afsr": 0,
                "frames": [{
                    "pc": 134250000,
                    "function": "fault_div0",
                    "file": "/home/waterkey/code/Stm32/screen/App/jlinkd_test.cpp",
                    "line": 115,
                    "locationUnavailable": null
                }],
                "watchSnapshot": [],
                "rtos": null,
                "missingResources": [{"kind": "missingRtos"}]
            }
        }),
    );
    assert_eq!(fault_rep["result"]["cardId"], json!(1), "{fault_rep}");

    let stopped = http_rpc(
        daemon.http_port(),
        "preview.run.stop",
        json!({"runId": run_id}),
    );
    assert_eq!(
        stopped["result"]["summary"]["rttChannels"][0]["bytesPersisted"],
        json!(8)
    );
    assert_eq!(
        stopped["result"]["summary"]["faultCards"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. Redaction preview + minimal offline Bundle export + inspect.
    let bundle_out = tmp.path().join("bundle");
    let preview_red = http_rpc(
        daemon.http_port(),
        "preview.bundle.export",
        json!({
            "sourceRunDir": run_dir,
            "previewOnly": true,
            "elfAvailable": false,
            "redaction": {"stripAbsolutePaths": true, "redactTokens": ["SN-602710142"]},
        }),
    );
    assert_eq!(
        preview_red["result"]["entries"].as_array().unwrap().len(),
        2
    );

    let exported = http_rpc(
        daemon.http_port(),
        "preview.bundle.export",
        json!({
            "sourceRunDir": run_dir,
            "outputDir": bundle_out.to_string_lossy(),
            "elfAvailable": false,
            "redaction": {"stripAbsolutePaths": true, "redactTokens": ["SN-602710142"]},
        }),
    );
    assert_eq!(
        exported["result"]["executesCode"],
        json!(false),
        "{exported}"
    );

    let inspected = http_rpc(
        daemon.http_port(),
        "preview.bundle.inspect",
        json!({"dir": bundle_out.to_string_lossy()}),
    );
    assert_eq!(inspected["result"]["batchesCount"], json!(1), "{inspected}");
    assert_eq!(inspected["result"]["rttChunksCount"], json!(1));
    assert_eq!(
        inspected["result"]["manifest"]["faultCards"][0]["frames"][0]["file"],
        json!("<redacted-path>/jlinkd_test.cpp")
    );
    assert_eq!(
        inspected["result"]["compat"]["readability"]["class"],
        json!("partiallyReadable")
    );
    assert_eq!(inspected["result"]["compat"]["inputUntouched"], json!(true));

    // 4. Delete run_manifest.json on a copy -> preview.run.summary recovers read-only & explains missingIndex.
    let no_idx_dir = tmp.path().join("run_no_idx");
    fs::create_dir_all(&no_idx_dir).unwrap();
    fs::copy(
        std::path::Path::new(&run_dir).join("seg_000001.hlrec3"),
        no_idx_dir.join("seg_000001.hlrec3"),
    )
    .unwrap();
    let no_idx_compat = http_rpc(
        daemon.http_port(),
        "preview.bundle.inspect",
        json!({"dir": no_idx_dir.to_string_lossy()}),
    );
    assert_eq!(
        no_idx_compat["result"]["compat"]["readability"]["class"],
        json!("partiallyReadable")
    );
    assert_eq!(
        no_idx_compat["result"]["compat"]["inputUntouched"],
        json!(true)
    );
    let no_idx_sum = http_rpc(
        daemon.http_port(),
        "preview.run.summary",
        json!({"dir": no_idx_dir.to_string_lossy()}),
    );
    assert_eq!(
        no_idx_sum["result"]["totalSamples"],
        json!(1),
        "{no_idx_sum}"
    );
    assert_eq!(
        no_idx_sum["result"]["completeness"]["status"],
        json!("incomplete")
    );
    assert_eq!(
        total_probe_calls(&probe_handle),
        calls_start,
        "all P0-04b plan/run/bundle RPCs must issue ZERO hardware probe calls"
    );

    daemon.shutdown();
    actor.shutdown().expect("shutdown mock actor");
}

#[test]
fn offline_preview_does_not_invent_jlink_hss_for_other_probes() {
    let tmp = Scratch::new("preview-poll");
    let profile = LaunchProfile::for_channel(Channel::Preview, tmp.path());
    let preview = PreviewRuntime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, Some(preview)).unwrap();
    for kind in ["probe-rs", "xrdap", "auto"] {
        let mut params = json!({
            "probeKind":kind, "maxFreqHz":10000, "maxBlocks":99,
            "plan": {
                "signals":[{
                    "id":1, "name":"iq", "expr":"iq", "rateHz":1000, "priority":0,
                    "explicitAddr":0x20000100_u32, "explicitSize":4,
                    "constraint":{"allowRateDowngrade":true,"allowPollFallback":true,"noImplicitHalt":true}
                }],
                "rttChannels":[], "storageBudget":{"onFull":"stopRecording"}
            }
        });
        let reply = http_rpc(daemon.http_port(), "preview.plan.admit", params.clone());
        let plan = &reply["result"]["plan"];
        assert_eq!(plan["probeKind"], kind, "{reply}");
        assert_eq!(plan["streamRateHz"], 0);
        assert_eq!(plan["streamBlocks"], json!([]));
        assert_eq!(plan["signals"][0]["origin"]["kind"], "polled");
        assert_eq!(plan["signals"][0]["actualRateHz"], 100);
        assert!(plan["signals"][0]["downgradeReason"].is_string());

        params["plan"]["signals"][0]["constraint"]["allowRateDowngrade"] = json!(false);
        let rejected = http_rpc(daemon.http_port(), "preview.plan.admit", params.clone());
        assert_eq!(
            rejected["result"]["reasons"][0]["code"],
            "hardRateUnsupported"
        );
        params["plan"]["signals"][0]["rateHz"] = json!(50);
        params["plan"]["signals"][0]["constraint"]["allowPollFallback"] = json!(false);
        let rejected = http_rpc(daemon.http_port(), "preview.plan.admit", params);
        assert_eq!(
            rejected["result"]["reasons"][0]["code"],
            "hardStreamBudgetExceeded"
        );
    }
    daemon.shutdown();
}
