//! Integration tests for Phase B: probe-free live data injection (`source.*`, `timeline.push`),
//! 8B-aligned binary wire (`KIND_SAMPLES` seq/dropped + `KIND_BYTES`), and `source` vs `derived`
//! isolation guaranteeing derived tracks never pollute immutable `HLREC v3` raw segments.

use crate::p0_05_common;

use std::path::PathBuf;
use std::sync::Arc;

use haltd_protocol::frames::{
    decode_bytes_frame, decode_samples_frame, encode_bytes_frame, encode_samples_frame, BytesFrame,
    SampleBlock, BYTES_FLAG_ABSOLUTE_TIME, BYTES_FLAG_READ_BOUNDARY, SAMPLE_FLAG_ABSOLUTE_TIME,
    SAMPLE_FLAG_DERIVED,
};
use haltd_run::{OpenedRun, SampleValue, TimeQuality};
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::LaunchProfile;
use server::runtime::V2Runtime;

use p0_05_common::{http_rpc, Scratch};

#[test]
fn probe_free_live_source_injects_scope_fft_and_isolated_hlrec_run() {
    let tmp = Scratch::new("ext-b-probe-free");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();

    // 1. Register raw external simulator source + CAN raw byte channel + derived live operator track.
    let sim_reg = http_rpc(
        port,
        "source.register",
        json!({
            "name": "iq",
            "role": "source",
            "sourceGroup": "sim",
            "unit": "A",
            "timeQuality": { "kind": "targetSynced", "estimated_error_ns": 50000 },
            "ownerId": "plugin.sim",
        }),
    );
    assert!(sim_reg.get("error").is_none(), "{sim_reg}");
    let sim_id = sim_reg["result"]["seriesId"].as_u64().unwrap() as u32;
    assert_eq!(sim_reg["result"]["name"], json!("sim.iq"));

    let revisions = || http_rpc(port, "source.derivedOverlays", json!({}))["result"].clone();
    let before = revisions();
    let derived_reg = http_rpc(
        port,
        "source.register",
        json!({
            "name": "power_w",
            "role": "derived",
            "sourceGroup": "foc",
            "unit": "W",
            "ownerId": "plugin.foc",
        }),
    );
    assert!(derived_reg.get("error").is_none(), "{derived_reg}");
    let derived_id = derived_reg["result"]["seriesId"].as_u64().unwrap() as u32;

    let after = revisions();
    assert_ne!(before["seriesRevision"], after["seriesRevision"]);
    assert_eq!(before["revision"], after["revision"]);
    let can_reg = http_rpc(
        port,
        "source.register",
        json!({
            "kind": "bytes",
            "name": "can0",
            "role": "source",
            "sourceGroup": "bus",
            "channel": 20,
            "ownerId": "plugin.can",
        }),
    );
    assert!(can_reg.get("error").is_none(), "{can_reg}");
    assert_eq!(can_reg["result"]["channel"], json!(20));

    // Reject reserving hardware RTT channel (<16) for external bytes.
    let bad_ch = http_rpc(
        port,
        "source.register",
        json!({ "kind": "bytes", "name": "bad", "channel": 2 }),
    );
    assert!(bad_ch.get("error").is_some(), "{bad_ch}");

    // 2. Verify all external/derived series immediately appear in `timeline.list`.
    let listed = http_rpc(port, "timeline.list", json!({}));
    let list_arr = listed["result"]["series"].as_array().unwrap();
    assert!(list_arr
        .iter()
        .any(|s| s["seriesId"] == json!(sim_id) && s["mode"] == json!("external")));
    assert!(list_arr.iter().any(|s| {
        s["seriesId"] == json!(derived_id)
            && s["mode"] == json!("derived")
            && s["derived"] == json!(true)
    }));

    // 3. Start an explicit Run with attachLive=true (zero hardware probe connected!).
    let run_root = tmp.path().join("runs");
    let started = http_rpc(
        port,
        "run.start",
        json!({
            "dir": run_root.to_string_lossy(),
            "attachLive": true,
        }),
    );
    assert!(started.get("error").is_none(), "{started}");
    let run_dir = PathBuf::from(started["result"]["dir"].as_str().unwrap());

    // 4. Push 128 sine samples @ 1 kHz into `sim.iq` (with one explicit Missing sample),
    //    push derived samples into `foc.power_w`, and push CAN bytes into ch 20.
    let mut sim_samples = Vec::with_capacity(128);
    let mut derived_samples = Vec::with_capacity(128);
    for i in 0..128i64 {
        let t_ns = (i + 1) * 1_000_000;
        let val = (std::f64::consts::TAU * 50.0 * (i as f64) / 1000.0).sin() * 10.0;
        if i == 64 {
            sim_samples.push(json!([t_ns, null]));
        } else {
            sim_samples.push(json!([t_ns, val]));
        }
        derived_samples.push(json!([t_ns, val * val]));
    }
    let push_sim = http_rpc(
        port,
        "timeline.push",
        json!({
            "seriesId": sim_id,
            "timeMode": "relative",
            "samples": sim_samples,
        }),
    );
    assert_eq!(push_sim["result"]["accepted"], json!(128), "{push_sim}");
    assert_eq!(push_sim["result"]["recording"], json!("queued"));

    let push_der = http_rpc(
        port,
        "timeline.push",
        json!({
            "seriesId": derived_id,
            "timeMode": "relative",
            "samples": derived_samples,
        }),
    );
    assert_eq!(push_der["result"]["accepted"], json!(128), "{push_der}");
    assert_eq!(
        push_der["result"]["recording"],
        json!("inactive"),
        "derived tracks must NEVER persist into raw HLREC v3 segments"
    );

    let push_can = http_rpc(
        port,
        "source.pushBytes",
        json!({
            "channel": 20,
            "bytes": [0xAA, 0x55, 0x10, 0x27],
            "timeMode": "relative",
            "hostCaptureNs": 50_000_000,
        }),
    );
    assert_eq!(push_can["result"]["bytesAccepted"], json!(4), "{push_can}");
    assert_eq!(push_can["result"]["recording"], json!("queued"));

    assert_eq!(
        revisions(),
        after,
        "sample/byte pushes must not invalidate the catalog"
    );
    // 5. Real-time FFT (`analysis.spectrum`) and `timeline.stats` work on probe-free data!
    let fft = http_rpc(
        port,
        "analysis.spectrum",
        json!({
            "seriesId": derived_id,
            "t0": 0,
            "t1": 200_000_000,
            "n": 128,
            "format": "json",
        }),
    );
    assert!(fft.get("error").is_none(), "{fft}");
    assert!(fft["result"]["fsHz"].as_f64().unwrap() > 900.0);

    // 6. Stop Run and verify HLREC v3 raw evidence integrity and derived isolation.
    let stopped = http_rpc(port, "run.stop", json!({}));
    assert!(stopped.get("error").is_none(), "{stopped}");

    let opened = OpenedRun::open(&run_dir).expect("reopen sealed run");
    let source_names: Vec<&str> = opened.sources().iter().map(|s| s.name.as_str()).collect();
    assert!(
        source_names.contains(&"sim.iq"),
        "raw external source must be recorded: {source_names:?}"
    );
    assert!(
        !source_names.contains(&"foc.power_w"),
        "derived track leaked into immutable HLREC v3 raw run: {source_names:?}"
    );
    let sim_src = opened
        .sources()
        .iter()
        .find(|s| s.name == "sim.iq")
        .unwrap();
    assert_eq!(
        sim_src.time_quality,
        TimeQuality::TargetSynced {
            estimated_error_ns: 50_000
        }
    );
    let all_pts: Vec<_> = opened
        .batches()
        .into_iter()
        .filter(|b| b.source_id == sim_src.id)
        .flat_map(|b| b.samples)
        .collect();
    assert_eq!(all_pts.len(), 128);
    assert_eq!(all_pts[64].value, SampleValue::Missing);
    assert_eq!(opened.rtt_chunks().len(), 1);
    assert_eq!(opened.rtt_chunks()[0].channel, 20);
    assert_eq!(opened.rtt_chunks()[0].bytes, vec![0xAA, 0x55, 0x10, 0x27]);

    // 7. Owner cleanup unregisters series cleanly and bumps seriesRevision without overlay churn.
    let before_unreg = revisions();
    let unreg = http_rpc(
        port,
        "source.unregister",
        json!({ "ownerId": "plugin.foc" }),
    );
    assert_eq!(unreg["result"]["seriesRemoved"], json!(1));
    let after_unreg = revisions();
    assert_ne!(
        before_unreg["seriesRevision"],
        after_unreg["seriesRevision"]
    );
    assert_eq!(before_unreg["revision"], after_unreg["revision"]);
    let after_list = http_rpc(port, "timeline.list", json!({}));
    assert!(!after_list["result"]["series"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["seriesId"] == json!(derived_id)));

    // 8. Binary codec round-trip for WS zero-copy frames.
    let raw_samples = encode_samples_frame(
        9,
        0,
        &[SampleBlock {
            series_id: sim_id,
            dropped: 0,
            flags: SAMPLE_FLAG_ABSOLUTE_TIME | SAMPLE_FLAG_DERIVED,
            t_ns: &[100_000, 200_000],
            values: &[1.5, 2.5],
        }],
    );
    let dec_s = decode_samples_frame(&raw_samples).unwrap();
    assert_eq!(dec_s.seq, 9);
    assert_eq!(
        dec_s.blocks[0].flags,
        SAMPLE_FLAG_ABSOLUTE_TIME | SAMPLE_FLAG_DERIVED
    );
    let raw_bytes = encode_bytes_frame(BytesFrame {
        flags: BYTES_FLAG_ABSOLUTE_TIME | BYTES_FLAG_READ_BOUNDARY,
        channel: 20,
        byte_offset: 4,
        t_ns: 60_000_000,
        clock_epoch: 0,
        payload: &[0xDE, 0xAD],
    });
    assert_eq!(
        decode_bytes_frame(&raw_bytes).unwrap().payload,
        &[0xDE, 0xAD]
    );

    daemon.shutdown();
}

fn ws_write_client_frame(stream: &mut std::net::TcpStream, opcode: u8, payload: &[u8]) {
    use std::io::Write;
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(0x80 | (opcode & 0x0F));
    if payload.len() < 126 {
        frame.push(0x80 | (payload.len() as u8));
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame).expect("write ws frame");
}

fn ws_read_server_text(stream: &mut std::net::TcpStream) -> Option<String> {
    use std::io::Read;
    let mut hdr = [0u8; 2];
    if stream.read_exact(&mut hdr).is_err() {
        return None;
    }
    let opcode = hdr[0] & 0x0F;
    let len_byte = hdr[1] & 0x7F;
    let len = match len_byte {
        126 => {
            let mut b = [0u8; 2];
            stream.read_exact(&mut b).ok()?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            stream.read_exact(&mut b).ok()?;
            u64::from_be_bytes(b) as usize
        }
        n => n as usize,
    };
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).ok()?;
    (opcode == 1).then(|| String::from_utf8_lossy(&body).into_owned())
}

#[test]
fn websocket_binary_uploads_preserve_order_during_active_recording() {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    use std::time::Duration;

    let tmp = Scratch::new("ext-b-ws-ordered");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let manifest: haltd_operator::PluginManifest = serde_json::from_value(json!({
        "id": "test.ws.ordered",
        "name": "Ordered Source",
        "version": "0.1.0",
        "role": "source",
        "entry": "src.py",
        "permissions": ["push"],
    }))
    .unwrap();
    let token = runtime.plugins().issue_token(&manifest);

    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();

    // Start active live recording so WS binary ingest executes via `spawn_blocking`.
    let run_root = tmp.path().join("runs");
    let started = http_rpc(
        port,
        "run.start",
        json!({ "dir": run_root, "attachLive": true }),
    );
    assert!(started.get("error").is_none(), "{started}");
    let run_dir = PathBuf::from(started["result"]["dir"].as_str().unwrap());

    // Open real RFC 6455 WebSocket to `/ws`.
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut ws = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("ws connect");
    ws.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let upgrade = format!(
        "GET /ws HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    ws.write_all(upgrade.as_bytes()).unwrap();
    let mut hdr_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !hdr_buf.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).unwrap();
        hdr_buf.push(byte[0]);
    }
    assert!(String::from_utf8_lossy(&hdr_buf).contains("101"));

    // Pipeline `source.register` (Text) immediately followed by 24 ordered binary frames
    // with strictly increasing `byteOffset` — must never race on token binding or reorder.
    let reg_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "source.register",
        "params": {
            "_pluginToken": token,
            "kind": "bytes",
            "channel": 28,
            "name": "ordered_bus",
            "role": "source",
        }
    })
    .to_string();
    ws_write_client_frame(&mut ws, 1, reg_req.as_bytes());
    for i in 0..24u64 {
        let payload = [i as u8, (i as u8).wrapping_add(1), 0x5A, 0xA5];
        let frame = encode_bytes_frame(BytesFrame {
            flags: BYTES_FLAG_READ_BOUNDARY,
            channel: 28,
            byte_offset: i * 4,
            t_ns: ((i + 1) * 1_000_000) as i64,
            clock_epoch: 0,
            payload: &payload,
        });
        ws_write_client_frame(&mut ws, 2, &frame);
    }
    // Send a trailing RPC barrier so we know all preceding inline binary frames completed.
    let sync_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "source.list",
        "params": {}
    })
    .to_string();
    // Wait for `source.register` reply and verify zero `source.binaryError` notifications.
    let reg_reply = ws_read_server_text(&mut ws).expect("register reply");
    assert!(reg_reply.contains("\"channel\":28"), "{reg_reply}");
    ws_write_client_frame(&mut ws, 1, sync_req.as_bytes());
    // `source.list` is denied because token only has `push`, which still acts as an error barrier;
    // any binary error would arrive BEFORE it.
    let second = ws_read_server_text(&mut ws).expect("barrier reply");
    assert!(
        !second.contains("source.binaryError"),
        "ordered WS binary upload must not fail: {second}"
    );
    drop(ws);

    let stopped = http_rpc(port, "run.stop", json!({}));
    assert!(stopped.get("error").is_none(), "{stopped}");
    let opened = OpenedRun::open(&run_dir).unwrap();
    let chunks: Vec<_> = opened
        .rtt_chunks()
        .into_iter()
        .filter(|c| c.channel == 28)
        .collect();
    assert_eq!(chunks.len(), 24, "expected all 24 ordered binary chunks");
    for (i, c) in chunks.iter().enumerate() {
        assert_eq!(c.byte_offset, (i as u64) * 4);
        assert_eq!(c.bytes[0], i as u8);
    }

    daemon.shutdown();
}

#[test]
fn json_byte_pages_keep_wide_positions_and_reset_reused_channels() {
    let tmp = Scratch::new("byte-pages");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, runtime).unwrap();
    let rpc = |method: &str, args| http_rpc(daemon.http_port(), method, args);
    let reg = json!({"kind":"bytes","name":"uart","channel":20});
    rpc("source.register", reg.clone());
    let push = rpc(
        "source.pushBytes",
        json!({"channel":20,"bytes":[1,2],"byteOffset":"9007199254740993","hostCaptureNs":"9007199254740995"}),
    );
    assert_eq!(push["result"]["byteOffset"], "9007199254740993", "{push}");
    let page = rpc(
        "source.readBytes",
        json!({"channel":20,"sinceOffset":"9007199254740994"}),
    );
    let row = &page["result"]["chunks"][0];
    assert_eq!(row["readBoundary"], false, "{page}");
    assert_eq!(row["hostCaptureNs"], "9007199254740995");
    assert_eq!(page["result"]["nextOffset"], "9007199254740995");
    assert!(rpc(
        "source.readBytes",
        json!({"channel":20,"sinceOffset":"18446744073709551616"})
    )["error"]
        .is_object());
    rpc("source.unregister", json!({"channel":20}));
    rpc("source.register", reg);
    rpc("source.pushBytes", json!({"channel":20,"bytes":[3]}));
    let next = rpc(
        "source.readBytes",
        json!({"channel":20,"sinceOffset":page["result"]["nextOffset"],"streamGeneration":page["result"]["streamGeneration"]}),
    );
    assert_eq!(next["result"]["reset"], true, "{next}");
    assert_eq!(next["result"]["nextOffset"], "1");
}
