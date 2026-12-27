use std::path::Path;
use std::sync::{Arc, Mutex};

use haltd_protocol::wire::KIND_QUERY;
use sampler::BindListener;
use serde_json::{json, Value};
use tsdb::{RollingConfig, RollingRecorder, Tsdb};

use crate::control::ControlBus;
use crate::ws::Subscriptions;

use super::{App, CsvExportRequest, Reply};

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
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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

    // New daemon-unified RPCs validate params and report disconnected cleanly.
    let missing_expr = app
        .dispatch("eval.truthy", &json!({}), &json!(15), &subs)
        .unwrap_err();
    assert_eq!(missing_expr.code, -32602);
    let truthy_disconnected = app
        .dispatch("eval.truthy", &json!({"expr": "1"}), &json!(16), &subs)
        .unwrap_err();
    assert_eq!(
        truthy_disconnected.data.as_ref().map(|d| d.code),
        Some("E_PROBE_OPEN")
    );

    let tasks_disconnected = app
        .dispatch("target.tasks", &json!({}), &json!(17), &subs)
        .unwrap_err();
    assert_eq!(
        tasks_disconnected.data.as_ref().map(|d| d.code),
        Some("E_PROBE_OPEN")
    );

    let missing_target = app
        .dispatch("target.breakAt", &json!({}), &json!(18), &subs)
        .unwrap_err();
    assert_eq!(missing_target.code, -32602);
    let break_disconnected = app
        .dispatch(
            "target.breakAt",
            &json!({"target": "main"}),
            &json!(19),
            &subs,
        )
        .unwrap_err();
    assert_eq!(
        break_disconnected.data.as_ref().map(|d| d.code),
        Some("E_PROBE_OPEN")
    );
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
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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

    // Recording state notifications broadcast on start and stop.
    let mut rx = app.subscribe_record_events();
    let rec_path = dir.join("test.hlrec");
    let Ok(Reply::Json(status_before)) =
        app.dispatch("record.status", &json!({}), &json!(10), &subs)
    else {
        panic!("record.status");
    };
    assert_eq!(status_before["active"], json!(false));

    assert!(app
        .dispatch(
            "record.start",
            &json!({"path": rec_path}),
            &json!(11),
            &subs
        )
        .is_ok());
    let started_note = rx.try_recv().expect("start notification");
    assert!(started_note.active);
    assert_eq!(
        started_note.path.as_deref(),
        Some(rec_path.to_string_lossy().as_ref())
    );

    assert!(app
        .dispatch("record.stop", &json!({}), &json!(12), &subs)
        .is_ok());
    let stopped_note = rx.try_recv().expect("stop notification");
    assert!(!stopped_note.active);
    assert_eq!(
        stopped_note.last_recording_path.as_deref(),
        Some(rec_path.to_string_lossy().as_ref())
    );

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
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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
fn rolling_playback_list_open_save_delete_and_disconnect_seal_work_end_to_end() {
    let dir = std::env::temp_dir().join(format!("haltd-rpc-pb-{}", std::process::id()));
    let ws = dir.join("ws");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(ws.join(".haltd")).unwrap();

    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    let rtt = ::rtt::Rtt::new(tsdb.clone());
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
    let app = App::new(sampler, rtt, control);
    let s = tsdb.create_series("g_spd".to_owned(), Some("Motor".to_owned()), None);
    sampler_add_listener_and_start_rolling(&app, tsdb.clone(), &ws);

    // Push samples & disconnect event while rolling is active.
    s.push(1_000_000_000, 12.5);
    s.push(2_000_000_000, 25.0);
    tsdb.push_event(tsdb::EventKind::Disconnected, json!({"reason": "usb"}));
    std::thread::sleep(std::time::Duration::from_millis(80));

    // Simulate active manual recording too, then trigger BindListener::disconnected.
    let subs = Subscriptions::default();
    let rec_path = ws.join("manual.hlrec");
    assert!(app
        .dispatch(
            "record.start",
            &json!({"workspace": ws, "path": rec_path}),
            &json!(1),
            &subs
        )
        .is_ok());

    let mut disc_rx = app.subscribe_disconnect_events();
    Arc::clone(&app).disconnected("USB unplugged");
    let disc_note = disc_rx.try_recv().expect("disconnect notification");
    assert_eq!(disc_note.reason, "USB unplugged");
    assert_eq!(disc_note.rolling.as_ref().unwrap().status, "interrupted");
    assert!(disc_note.saved_path.is_some());

    // record.list finds rolling buffer
    let Ok(Reply::Json(list1)) =
        app.dispatch("record.list", &json!({"workspace": ws}), &json!(2), &subs)
    else {
        panic!("record.list");
    };
    assert_eq!(list1["recordings"][0]["id"], json!("rolling"));
    assert_eq!(list1["recordings"][0]["status"], json!("interrupted"));

    // record.saveRolling persists saved hlrec
    let Ok(Reply::Json(saved)) = app.dispatch(
        "record.saveRolling",
        &json!({"workspace": ws}),
        &json!(3),
        &subs,
    ) else {
        panic!("record.saveRolling");
    };
    assert_eq!(saved["ok"], json!(true));
    let saved_name = Path::new(saved["path"].as_str().unwrap())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // record.open rolling enters playback mode seamlessly
    let Ok(Reply::Json(opened)) = app.dispatch(
        "record.open",
        &json!({"workspace": ws, "target": "rolling"}),
        &json!(4),
        &subs,
    ) else {
        panic!("record.open");
    };
    assert_eq!(opened["playback"]["id"], json!("rolling"));
    assert_eq!(opened["seriesCount"], json!(1));

    let Ok(Reply::Json(tl)) = app.dispatch("timeline.list", &json!({}), &json!(5), &subs) else {
        panic!("timeline.list in playback");
    };
    assert_eq!(tl["source"], json!("playback"));
    assert_eq!(tl["series"][0]["name"], json!("g_spd"));
    let pb_series_id = tl["series"][0]["seriesId"].as_u64().unwrap() as u32;

    let Ok(Reply::Binary(qframe)) = app.dispatch(
        "timeline.query",
        &json!({"seriesIds": [pb_series_id], "t0": 0, "t1": 2_000_000_000i64, "widthPx": 16}),
        &json!(6),
        &subs,
    ) else {
        panic!("timeline.query in playback");
    };
    assert_eq!(qframe[0], KIND_QUERY);

    // timeline.stats and timeline.search work over ReplayStore playback
    let Ok(Reply::Json(st_res)) = app.dispatch(
        "timeline.stats",
        &json!({"seriesIds": [pb_series_id], "t0": 0, "t1": 2_000_000_000i64}),
        &json!(61),
        &subs,
    ) else {
        panic!("timeline.stats in playback");
    };
    assert_eq!(st_res["stats"][0]["count"], json!(2));
    assert_eq!(st_res["stats"][0]["min"], json!(12.5));
    assert_eq!(st_res["stats"][0]["max"], json!(25.0));

    let Ok(Reply::Json(search_res)) = app.dispatch(
        "timeline.search",
        &json!({
            "seriesId": pb_series_id,
            "t0": 0,
            "t1": 2_000_000_000i64,
            "predicate": {"kind": "valueIn", "lo": 20.0, "hi": 30.0},
            "direction": "forward",
            "limit": 10
        }),
        &json!(62),
        &subs,
    ) else {
        panic!("timeline.search in playback");
    };
    assert_eq!(search_res["hits"].as_array().unwrap().len(), 1);
    assert_eq!(search_res["hits"][0]["value"], json!(25.0));

    let Ok(Reply::Json(ev)) = app.dispatch("events.query", &json!({}), &json!(7), &subs) else {
        panic!("events.query in playback");
    };
    assert!(ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == json!(haltd_protocol::wire::EVENT_DISCONNECTED)));

    let (csv_bytes, rows) = app
        .export_csv_bytes(&CsvExportRequest {
            series_ids: vec![pb_series_id],
            t0: i64::MIN,
            t1: i64::MAX,
            zoh: true,
            relative_time: true,
            from_recording: false,
            hlrec_path: None,
            series_names: None,
        })
        .expect("playback csv");
    assert_eq!(rows, 2);
    assert!(String::from_utf8(csv_bytes).unwrap().contains("g_spd"));

    // Close playback returns to live view
    assert!(app
        .dispatch("record.close", &json!({}), &json!(8), &subs)
        .is_ok());
    let Ok(Reply::Json(tl_live)) = app.dispatch("timeline.list", &json!({}), &json!(9), &subs)
    else {
        panic!("timeline.list back in live");
    };
    assert_eq!(tl_live["source"], json!("live"));

    // record.delete rejects path traversal and removes saved recording
    assert!(app
        .dispatch(
            "record.delete",
            &json!({"workspace": ws, "id": "../escape.hlrec"}),
            &json!(10),
            &subs,
        )
        .is_err());
    assert!(app
        .dispatch(
            "record.delete",
            &json!({"workspace": ws, "id": saved_name}),
            &json!(11),
            &subs,
        )
        .is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_list_requires_explicit_boolean_and_bounded_timeout() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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

fn sampler_add_listener_and_start_rolling(app: &Arc<App>, tsdb: Arc<Tsdb>, ws: &Path) {
    let mut cfg = RollingConfig::with_dir(app.recordings_root(Some(ws)).unwrap().join("rolling"));
    cfg.flush_interval_ms = 20;
    cfg.sync_interval_ms = 50;
    *app.rolling.lock().unwrap() = Some(RollingRecorder::start(tsdb, cfg).unwrap());
}

#[test]
fn flash_reload_routes_the_stop_policy_in_the_same_command() {
    use crate::control::{Control, Incoming};
    let sampler = sampler::Sampler::new(Arc::new(Tsdb::default()));
    let rtt = ::rtt::Rtt::new(sampler.tsdb().clone());
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    control.set_controller(Some(tx));
    let app = App::new(sampler, rtt, control);
    let worker = std::thread::spawn(move || {
        for expected in [true, false] {
            let Incoming::Control(Control::Reload { elf, halt }, reply) = rx.recv().unwrap() else {
                panic!("expected one reload command");
            };
            assert_eq!(elf.as_deref(), Some(Path::new("app.elf")));
            assert_eq!(halt, expected);
            reply.send(Ok(json!({"halted": halt}))).unwrap();
        }
    });
    for params in [
        json!({"elf":"app.elf", "halt":true}),
        json!({"elf":"app.elf"}),
    ] {
        assert!(app
            .dispatch(
                "flash.reload",
                &params,
                &json!(1),
                &Subscriptions::default()
            )
            .is_ok());
    }
    worker.join().unwrap();
}

#[test]
fn project_patch_and_svd_resolve_rpcs_work_end_to_end() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    let rtt = ::rtt::Rtt::new(tsdb);
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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
