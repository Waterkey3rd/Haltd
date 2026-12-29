use std::sync::Arc;

use serde_json::{json, Value};
use tsdb::Tsdb;

use crate::control::ControlBus;
use crate::ws::Subscriptions;

use super::{App, Reply};

#[test]
fn timeline_subscribe_replace_preserves_existing_cursors_and_prunes_removed() {
    let tsdb = Arc::new(Tsdb::default());
    let s1 = tsdb.create_series("s1".to_owned(), None, None);
    let s2 = tsdb.create_series("s2".to_owned(), None, None);
    let s3 = tsdb.create_series("s3".to_owned(), None, None);
    s1.push(100, 1.0);
    s2.push(100, 2.0);
    let sampler = sampler::Sampler::new(tsdb);
    let rtt = ::rtt::Rtt::new(sampler.tsdb().clone());
    let control = ControlBus::new();
    let app = App::new(sampler, rtt, control);
    let subs = Subscriptions::default();

    // Initial replace subscription starts s1 and s2 at total() = 1.
    assert!(app
        .dispatch(
            "timeline.subscribe",
            &json!({"seriesIds": [s1.id(), s2.id()], "replace": true}),
            &json!(1),
            &subs,
        )
        .is_ok());
    assert_eq!(subs.lock().unwrap().series.get(&s1.id()), Some(&1));
    assert_eq!(subs.lock().unwrap().series.get(&s2.id()), Some(&1));

    // New sample arrives on s1 before next replace subscribe.
    s1.push(200, 10.0);
    s3.push(200, 30.0);
    assert!(app
        .dispatch(
            "timeline.subscribe",
            &json!({"seriesIds": [s1.id(), s3.id()], "replace": true}),
            &json!(2),
            &subs,
        )
        .is_ok());
    let guard = subs.lock().unwrap();
    assert_eq!(guard.series.get(&s1.id()), Some(&1)); // kept existing cursor
    assert_eq!(guard.series.get(&s2.id()), None); // pruned
    assert_eq!(guard.series.get(&s3.id()), Some(&1)); // initialized at total()
    drop(guard);

    // Non-replace subscribe keeps legacy cursor reset behavior.
    s1.push(300, 20.0);
    assert!(app
        .dispatch(
            "timeline.subscribe",
            &json!({"seriesIds": [s1.id()]}),
            &json!(3),
            &subs,
        )
        .is_ok());
    assert_eq!(subs.lock().unwrap().series.get(&s1.id()), Some(&3));
}

#[test]
fn rtt_read_and_disconnected_eval_control_paths_behave_cleanly() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb);
    let rtt = ::rtt::Rtt::new(sampler.tsdb().clone());
    let control = ControlBus::new();
    let app = App::new(sampler, rtt, control);
    let subs = Subscriptions::default();

    let Ok(Reply::Json(tail_reply)) = app.dispatch(
        "rtt.read",
        &json!({"ch": 0, "fromTail": true}),
        &json!(10),
        &subs,
    ) else {
        panic!("expected JSON reply from rtt.read");
    };
    assert_eq!(tail_reply["cursor"], json!(0));
    assert_eq!(tail_reply["data"], json!(""));

    assert!(app
        .dispatch(
            "eval.read",
            &json!({"target": "0x20000000"}),
            &json!(11),
            &subs
        )
        .is_err());
    assert!(app
        .dispatch("eval.readBatch", &json!({}), &json!(111), &subs)
        .is_err());
    assert!(app
        .dispatch("eval.readBatch", &json!({"items": []}), &json!(112), &subs)
        .is_err());
    let too_many: Vec<Value> = (0..257).map(|_| json!({"target": "0x20000000"})).collect();
    assert!(app
        .dispatch(
            "eval.readBatch",
            &json!({"items": too_many}),
            &json!(113),
            &subs
        )
        .is_err());
    assert!(app
        .dispatch(
            "eval.readBatch",
            &json!({"items": [{"target": 123}]}),
            &json!(114),
            &subs
        )
        .is_err());
    assert!(app
        .dispatch(
            "eval.readBatch",
            &json!({"items": [{"target": "0x20000000"}]}),
            &json!(115),
            &subs
        )
        .is_err());
    assert!(app
        .dispatch(
            "visualizers.reload",
            &json!({"files": "bad"}),
            &json!(116),
            &subs
        )
        .is_err());
    assert!(app
        .dispatch(
            "visualizers.reload",
            &json!({"files": [123]}),
            &json!(117),
            &subs
        )
        .is_err());
    assert!(app
        .dispatch("visualizers.reload", &json!({}), &json!(118), &subs)
        .is_err());
    assert!(app
        .dispatch(
            "eval.write",
            &json!({"target": "0x20000000", "value": "1"}),
            &json!(12),
            &subs,
        )
        .is_err());
    assert!(app
        .dispatch("target.reset", &json!({"halt": true}), &json!(13), &subs)
        .is_err());
    assert!(app
        .dispatch("session.fault", &json!({}), &json!(14), &subs)
        .is_err());

    for method in ["eval.truthy", "target.tasks", "target.breakAt"] {
        let err = app
            .dispatch(method, &json!({}), &json!(15), &subs)
            .unwrap_err();
        assert_eq!(err.data.as_ref().map(|d| d.code), Some("E_UNSUPPORTED"));
    }
}

#[test]
fn offline_project_paths_presets_and_record_state_broadcast_work_without_probe() {
    let dir = std::env::temp_dir().join(format!("haltd-rpc-offline-{}", std::process::id()));
    let ws1 = dir.join("ws1");
    let ws2 = dir.join("ws2");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(ws1.join(".haltd")).unwrap();
    std::fs::create_dir_all(ws2.join(".haltd")).unwrap();
    std::fs::write(
        ws1.join(".haltd/project.yaml"),
        "target:\n  device: STM32F103C8\n  elf: build/a.elf\n",
    )
    .unwrap();
    std::fs::write(
        ws2.join(".haltd/project.yaml"),
        "target:\n  device: STM32G474RE\n  elf: build/b.elf\n",
    )
    .unwrap();

    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb);
    let rtt = ::rtt::Rtt::new(sampler.tsdb().clone());
    let control = ControlBus::new();
    let app = App::new(sampler, rtt, control);
    let subs = Subscriptions::default();

    let Ok(Reply::Json(paths_val)) = app.dispatch("paths.info", &json!({}), &json!(1), &subs)
    else {
        panic!("paths.info must succeed");
    };
    assert!(paths_val.get("cacheRoot").is_some());

    let Ok(Reply::Json(proj1)) =
        app.dispatch("project.discover", &json!({"dir": ws1}), &json!(2), &subs)
    else {
        panic!("project.discover must succeed");
    };
    assert_eq!(proj1["device"], json!("STM32F103C8"));
    assert_eq!(proj1["family"], json!("stm32f1"));

    // Presets stay isolated across ws1 and ws2.
    assert!(app
        .dispatch(
            "timeline.presets.appendSignals",
            &json!({"workspace": ws1, "exprs": ["g_one", "g_one"]}),
            &json!(3),
            &subs,
        )
        .is_ok());
    assert!(app
        .dispatch(
            "timeline.presets.appendSignals",
            &json!({"workspace": ws2, "exprs": ["g_two"]}),
            &json!(4),
            &subs,
        )
        .is_ok());
    let Ok(Reply::Json(list1)) = app.dispatch(
        "timeline.presets.list",
        &json!({"workspace": ws1}),
        &json!(5),
        &subs,
    ) else {
        panic!("presets list ws1");
    };
    let Ok(Reply::Json(list2)) = app.dispatch(
        "timeline.presets.list",
        &json!({"workspace": ws2}),
        &json!(6),
        &subs,
    ) else {
        panic!("presets list ws2");
    };
    assert_eq!(list1["presets"][0]["signals"].as_array().unwrap().len(), 1);
    assert_eq!(list1["presets"][0]["signals"][0]["expr"], json!("g_one"));
    assert_eq!(list2["presets"][0]["signals"][0]["expr"], json!("g_two"));

    assert!(app
        .dispatch(
            "timeline.presets.removeSignal",
            &json!({"workspace": ws1, "expr": "g_one"}),
            &json!(7),
            &subs,
        )
        .is_ok());
    let Ok(Reply::Json(list1_after)) = app.dispatch(
        "timeline.presets.list",
        &json!({"workspace": ws1}),
        &json!(8),
        &subs,
    ) else {
        panic!("presets list ws1 after remove");
    };
    assert!(list1_after["presets"][0]["signals"]
        .as_array()
        .unwrap()
        .is_empty());

    // Missing ELF reports E_ELF diagnostic.
    let missing_elf_err = match app.dispatch(
        "symbols.inspect",
        &json!({"workspace": ws1, "expr": "g_one"}),
        &json!(9),
        &subs,
    ) {
        Err(err) => err,
        Ok(_) => panic!("missing ELF should fail"),
    };
    assert_eq!(missing_elf_err.data.as_ref().map(|d| d.code), Some("E_ELF"));

    let started = app.preview_run_start(&json!({"workspace":ws1})).unwrap();
    let Reply::Json(started) = started else {
        panic!("expected Run")
    };
    assert!(started["dir"].as_str().unwrap().contains(".haltd"));
    app.preview_run_stop(&json!({"runId": started["runId"]}), false)
        .unwrap();
    for method in ["record.start", "record.open", "record.stop"] {
        assert_eq!(
            app.dispatch(method, &json!({}), &json!(11), &subs)
                .unwrap_err()
                .code,
            -32601
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn offline_symbols_rpcs_inspect_resolve_list_sizes_and_cache_by_elf_metadata() {
    let dir = std::env::temp_dir().join(format!("haltd-rpc-sym-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("fw.cpp");
    let elf = dir.join("fw.elf");
    std::fs::write(
        &src,
        r#"
            struct Motor { float speed; int count; };
            namespace app { Motor g_motor = { 1.5f, 7 }; }
            int g_flag = 42;
            extern "C" void entry() {}
            "#,
    )
    .unwrap();

    let compiled = std::process::Command::new("arm-none-eabi-g++")
        .args([
            "-mcpu=cortex-m4",
            "-mthumb",
            "-std=c++20",
            "-O0",
            "-g",
            "-gdwarf-5",
            "-nostdlib",
            "-Wl,-e,entry",
            "-Wl,-Ttext=0x08000000",
            "-Wl,-Tdata=0x20000000",
        ])
        .arg(&src)
        .arg("-o")
        .arg(&elf)
        .status()
        .is_ok_and(|s| s.success());
    if !compiled {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb);
    let rtt = ::rtt::Rtt::new(sampler.tsdb().clone());
    let control = ControlBus::new();
    let app = App::new(sampler, rtt, control);
    let subs = Subscriptions::default();

    let Ok(Reply::Json(insp)) = app.dispatch(
        "symbols.inspect",
        &json!({"elf": elf, "expr": "app::g_motor", "depth": 2}),
        &json!(1),
        &subs,
    ) else {
        panic!("symbols.inspect must succeed");
    };
    assert_eq!(insp["ok"], json!(true));
    assert_eq!(insp["leaves"].as_array().unwrap().len(), 2);
    assert_eq!(app.symbol_cache.lock().unwrap().len(), 1);

    // Second query hits cache without growing it.
    let Ok(Reply::Json(resolved)) = app.dispatch(
        "symbols.resolve",
        &json!({"elf": elf, "candidates": ["app::g_motor", "g_motor"]}),
        &json!(2),
        &subs,
    ) else {
        panic!("symbols.resolve must succeed");
    };
    assert_eq!(resolved["matched"], json!(true));
    assert_eq!(app.symbol_cache.lock().unwrap().len(), 1);

    let Ok(Reply::Json(listed)) = app.dispatch(
        "symbols.list",
        &json!({"elf": elf, "filter": "g_flag", "limit": 10}),
        &json!(3),
        &subs,
    ) else {
        panic!("symbols.list must succeed");
    };
    assert!(listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["name"] == json!("g_flag")));

    let Ok(Reply::Json(sizes)) = app.dispatch(
        "symbols.sizes",
        &json!({"elf": elf, "top": 5}),
        &json!(4),
        &subs,
    ) else {
        panic!("symbols.sizes must succeed");
    };
    assert_eq!(sizes["ok"], json!(true));
    assert!(sizes["ramBytes"].as_u64().unwrap() >= 8);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_list_requires_explicit_boolean_and_bounded_timeout() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    let control = ControlBus::new();
    let app = App::new(sampler, ::rtt::Rtt::new(tsdb), control);
    let subs = Subscriptions::default();
    let list = |params: &Value| app.dispatch("probe.list", params, &json!(1), &subs);
    for params in [
        Value::Null,
        json!({}),
        json!({"includeLan":false, "timeoutMs":200}),
    ] {
        let Reply::Json(reply) = list(&params).unwrap() else {
            panic!("expected JSON");
        };
        assert!(reply["probes"].is_array());
        assert!(reply.get("warnings").is_none());
    }
    for params in [
        json!({"includeLan":"true"}),
        json!({"includeLan":1}),
        json!({"timeoutMs":-1}),
        json!({"timeoutMs":"500"}),
        json!({"includeLan":true,"timeoutMs":199}),
        json!({"timeoutMs":5001}),
    ] {
        assert_eq!(list(&params).unwrap_err().code, super::INVALID_PARAMS);
    }
    #[cfg(not(feature = "xrdap"))]
    {
        let Reply::Json(reply) = list(&json!({"includeLan":true})).unwrap() else {
            panic!("expected a probe list");
        };
        assert!(reply["probes"].is_array());
        assert!(reply["warnings"][0]
            .as_str()
            .unwrap()
            .contains("not enabled"));
    }
}

#[test]
fn devices_list_filters_and_rejects_invalid_dll() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    let rtt = ::rtt::Rtt::new(tsdb);
    let control = ControlBus::new();
    let app = App::new(sampler, rtt, control);
    let subs = Subscriptions::default();

    let Ok(Reply::Json(reply)) = app.dispatch(
        "devices.list",
        &json!({"filter": "stm32h743"}),
        &json!(1),
        &subs,
    ) else {
        panic!("devices.list must succeed with J-Link or built-in target fallback");
    };
    let Ok(Reply::Json(package)) = app.dispatch(
        "devices.list",
        &json!({
            "filter":"stm32h743iit6", "source":"probe-rs", "dll":"/missing.so"
        }),
        &json!(2),
        &subs,
    ) else {
        panic!("registry-only must not load the DLL")
    };
    assert_eq!(package["devices"][0]["matchKind"], "package");
    assert_eq!(package["devices"][0]["sources"], json!(["probe-rs"]));
    assert!(app
        .dispatch(
            "devices.list",
            &json!({"source":"unknown"}),
            &json!(3),
            &subs
        )
        .is_err());
    let list = reply["devices"].as_array().expect("devices array");
    assert!(!list.is_empty());
    assert!(list.iter().all(|entry| entry["name"]
        .as_str()
        .is_some_and(|name| name.to_ascii_uppercase().contains("STM32H743"))
        && entry["family"].as_str().is_some()));

    assert!(app
        .dispatch(
            "devices.list",
            &json!({"dll": "/nonexistent/haltd-missing-jlink.so"}),
            &json!(2),
            &subs,
        )
        .is_err());

    let Ok(Reply::Json(desc)) = app.dispatch(
        "target.describe",
        &json!({"device": "STM32H723VG"}),
        &json!(4),
        &subs,
    ) else {
        panic!("target.describe must succeed for builtin STM32H723VG");
    };
    assert_eq!(desc["name"], "STM32H723VG");
    assert_eq!(desc["overlay"]["family"], "stm32h7");
    assert!(!desc["memoryRegions"].as_array().unwrap().is_empty());
}

#[test]
fn project_patch_and_svd_resolve_rpcs_work_end_to_end() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    let rtt = ::rtt::Rtt::new(tsdb);
    let control = ControlBus::new();
    let app = App::new(sampler, rtt, control);
    let subs = Subscriptions::default();

    let ws = std::env::temp_dir().join(format!("haltd-rpc-patch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ws);
    std::fs::create_dir_all(&ws).unwrap();

    let Ok(Reply::Json(patched)) = app.dispatch(
        "project.patch",
        &json!({
            "dir": ws,
            "project": { "device": "STM32H723VG", "speed": 8000, "freezeOnHalt": ["iwdg1", "tim1"] },
            "local": { "probeKind": "xrdap", "probeSelector": "mdns:XRobot-TEST" }
        }),
        &json!(1),
        &subs,
    ) else {
        panic!("project.patch should succeed");
    };
    assert_eq!(patched["ok"], json!(true));
    assert_eq!(patched["wroteFile"], json!("both"));

    let Ok(Reply::Json(summary)) =
        app.dispatch("project.discover", &json!({ "dir": ws }), &json!(2), &subs)
    else {
        panic!("project.discover should succeed after patch");
    };
    assert_eq!(summary["device"], json!("STM32H723VG"));
    assert_eq!(summary["speedKhz"], json!(8000));
    assert_eq!(summary["probeKind"], json!("xrdap"));
    assert_eq!(summary["probeSelector"], json!("mdns:XRobot-TEST"));

    let Ok(Reply::Json(svd)) = app.dispatch(
        "svd.resolve",
        &json!({ "device": "STM32H723VG" }),
        &json!(3),
        &subs,
    ) else {
        panic!("svd.resolve should succeed");
    };
    assert_eq!(svd["device"], json!("STM32H723VG"));
    assert!(!svd["directUrls"].as_array().unwrap().is_empty());

    let Ok(Reply::Json(plan)) = app.dispatch(
        "probe.select",
        &json!({ "dir": ws, "kind": "auto", "selector": "", "dryRun": true }),
        &json!(4),
        &subs,
    ) else {
        panic!("probe.select dryRun should succeed");
    };
    assert_eq!(plan["applied"], json!(false));
    let Ok(Reply::Json(applied)) = app.dispatch(
        "probe.select",
        &json!({
            "dir": ws,
            "kind": "auto",
            "selector": "",
            "expectedHash": plan["localHash"],
        }),
        &json!(5),
        &subs,
    ) else {
        panic!("probe.select apply should succeed");
    };
    assert_eq!(applied["applied"], json!(true));
    assert!(app
        .dispatch(
            "probe.select",
            &json!({ "dir": ws, "kind": "xrdap", "selector": "bad-endpoint" }),
            &json!(6),
            &subs,
        )
        .is_err());

    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn live_batch_preserves_hss_diagnostics_only_for_known_rejections() {
    use super::runs_rpc::validate_live_batch;
    use sampler::{Mode, SeriesStatus};
    let ok = SeriesStatus {
        series_id: 1,
        name: "a".into(),
        root: "a".into(),
        mode: Mode::Hss,
        actual_mode: "hss",
        rate_hz: 1000.0,
        error: None,
    };
    assert!(validate_live_batch(std::slice::from_ref(&ok), 1).is_ok());
    for msg in [
        "this address cannot use HSS",
        "HSS capacity exceeded",
        "hardware sampling is not supported by this probe",
    ] {
        let failed = SeriesStatus {
            series_id: 2,
            actual_mode: "none",
            error: Some(msg.into()),
            ..ok.clone()
        };
        let rpc = validate_live_batch(&[ok.clone(), failed.clone()], 2).unwrap_err();
        assert_eq!(rpc.code, -32602);
        assert_eq!(
            rpc.message,
            "live sampler could not install the admitted plan"
        );
        let diag = rpc.data.unwrap();
        assert_eq!(diag.message, rpc.message);
        assert_eq!((diag.id, diag.code), (1013, "E_HSS_UNAVAILABLE"));
        assert_eq!(diag.detail.as_deref(), Some(msg));
        assert_eq!(
            crate::diagnose::Diagnostic::from_message(msg).code,
            diag.code
        );
        let mut other = SeriesStatus {
            actual_mode: "none",
            ..ok.clone()
        };
        for error in [None, Some("HSS budget variable not found")] {
            other.error = error.map(str::to_owned);
            let mixed = validate_live_batch(&[failed.clone(), other.clone()], 2).unwrap_err();
            assert_eq!(mixed.data.unwrap().code, "E_INTERNAL");
        }
        assert_eq!(
            validate_live_batch(&[failed], 2)
                .unwrap_err()
                .data
                .unwrap()
                .code,
            "E_INTERNAL"
        );
    }
}

#[test]
fn offline_fft_is_read_only_and_matches_live_spectrum() {
    let db = Arc::new(Tsdb::default());
    let app = App::new(
        sampler::Sampler::new(db.clone()),
        ::rtt::Rtt::new(db.clone()),
        ControlBus::new(),
    );
    let signal = db.create_series("signal".into(), None, None);
    let mut pairs = vec![];
    for i in 0..256 {
        let t = i * 1_000_000i64;
        let value = (i as f64 * std::f64::consts::TAU / 16.0).sin();
        signal.push(app.origin_ns() + t, value);
        pairs.push(json!([t, value]));
    }
    let mut params = json!({"seriesId": signal.id(), "t0":0, "t1":256_000_000, "format":"json","includeBins":true});
    let Reply::Json(live) = app.analysis_spectrum(&params, &json!(1)).unwrap() else {
        panic!()
    };
    params["seriesId"] = json!(0);
    params["offlineSamples"] = json!(pairs);
    let Reply::Json(local) = app.analysis_spectrum(&params, &json!(1)).unwrap() else {
        panic!()
    };
    assert_eq!(live["amplitudes"], local["amplitudes"]);
    assert_eq!(db.list().len(), 1);
}

#[test]
fn workspace_target_describe_and_flash_algorithm_confirmation_rpc() {
    let ws = std::env::temp_dir().join(format!("haltd-rpc-flash-confirm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ws);
    let target_file = ws.join(".haltd/packs/custom/targets/rpc_flash.yaml");
    std::fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    std::fs::write(
        &target_file,
        r#"
name: RpcFlashFamily
manufacturer:
  id: 0x20
  cc: 0x00
variants:
  - name: RPC_CUSTOM_M4
    part: 0x4201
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
    flash_algorithms: [rpc_algo]
    rtt_scan_ranges: null
flash_algorithms:
  - name: rpc_algo
    description: Custom RPC flash loader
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
"#,
    )
    .unwrap();

    let db = Arc::new(Tsdb::default());
    let app = App::new(
        sampler::Sampler::new(db.clone()),
        ::rtt::Rtt::new(db),
        ControlBus::new(),
    );
    let subs = Subscriptions::default();

    let Reply::Json(desc_before) = app
        .dispatch(
            "target.describe",
            &json!({"device": "RPC_CUSTOM_M4", "workspace": ws}),
            &json!(1),
            &subs,
        )
        .unwrap()
    else {
        panic!()
    };
    let algos = desc_before["externalFlashAlgorithms"].as_array().unwrap();
    assert_eq!(algos.len(), 1);
    assert_eq!(algos[0]["confirmed"], json!(false));
    let digest = algos[0]["blake3Hex"].as_str().unwrap().to_owned();

    // Wrong digest must be rejected.
    assert!(app
        .dispatch(
            "target.confirmFlashAlgorithm",
            &json!({"device": "RPC_CUSTOM_M4", "workspace": ws, "blake3Hex": "deadbeef"}),
            &json!(2),
            &subs,
        )
        .is_err());

    // Matching digest confirms the external Flash algorithm.
    let Reply::Json(conf) = app
        .dispatch(
            "target.confirmFlashAlgorithm",
            &json!({"device": "RPC_CUSTOM_M4", "workspace": ws, "blake3Hex": digest}),
            &json!(3),
            &subs,
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(conf["confirmed"], json!(true));
    let Reply::Json(desc_after) = app
        .dispatch(
            "target.describe",
            &json!({"device": "RPC_CUSTOM_M4", "workspace": ws}),
            &json!(4),
            &subs,
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        desc_after["externalFlashAlgorithms"][0]["confirmed"],
        json!(true)
    );
    assert!(!crate::memory_region_specs_for_workspace("RPC_CUSTOM_M4", Some(&ws)).is_empty());

    let _ = std::fs::remove_dir_all(&ws);
}
