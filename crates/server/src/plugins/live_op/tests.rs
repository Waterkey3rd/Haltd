use super::*;

#[test]
fn raw_tail_preserves_nonmonotonic_times_quality_and_missing_vs_invalid() {
    let db = Tsdb::default();
    let ext = ExternalSourceRegistry::new();
    let runs = RunService::new();
    let quality = TimeQuality::TargetSynced {
        estimated_error_ns: 17,
    };
    let info = ext
        .register_series(
            &db,
            RegisterSeriesSpec {
                name: "iq".into(),
                role: SourceRole::Source,
                source_group: None,
                group: None,
                color: None,
                unit: Some("A".into()),
                time_quality: quality,
                owner_id: None,
            },
        )
        .unwrap();
    let id = info.series_id;
    let ring = db.get(id).unwrap();
    ext.push_samples(
        &db,
        &runs,
        id,
        &[(20, SampleValue::Missing), (10, SampleValue::Invalid)],
        Some(9),
    )
    .unwrap();
    let mut cursor = 0;
    let (points, dropped, unit, tq) = read_input(&ext, &ring, &mut cursor);
    assert_eq!((cursor, dropped, tq), (2, 0, quality));
    assert_eq!(unit.as_deref(), Some("A"));
    let event = |i: usize| {
        OperatorInputEvent::from_sample(SourceId(id), "iq", unit.as_deref(), tq, &points[i], 0)
    };
    assert!(matches!(
        event(0),
        OperatorInputEvent::Sample {
            source_seq: 9,
            host_capture_ns: 20,
            value: None,
            invalid: false,
            ..
        }
    ));
    assert!(matches!(
        event(1),
        OperatorInputEvent::Sample {
            source_seq: 10,
            host_capture_ns: 10,
            value: None,
            invalid: true,
            ..
        }
    ));
    ext.push_samples(
        &db,
        &runs,
        id,
        &vec![(40, SampleValue::Value(1.)); 8192],
        None,
    )
    .unwrap();
    let (_, dropped, _, _) = read_input(&ext, &ring, &mut 0);
    assert_eq!(dropped, 2);
    assert_eq!(read_input(&ext, &ring, &mut cursor).1, 0);
}

#[test]
fn replacement_input_starts_at_its_own_first_sample() {
    let db = Tsdb::default();
    let old = db.create_series("sim".into(), None, None);
    let (mut id, mut cursor, mut seq) = (Some(old.id()), 99, 100);
    db.remove_series(old.id());
    let new = db.create_series("sim".into(), None, None);
    new.push(1, 2.);
    let input = resolve_input(&db, "sim", &mut id, &mut cursor, &mut seq).unwrap();
    assert_eq!((id, cursor, seq), (Some(new.id()), 0, 0));
    assert_eq!(input.read_since(cursor, 1).v, vec![2.]);
}

#[test]
fn byte_channel_restart_resets_cursor_and_reports_rebind_gap() {
    let ext = ExternalSourceRegistry::new();
    let runs = RunService::new();
    let spec = crate::runtime::RegisterByteChannelSpec {
        channel: Some(25),
        name: "can.rebind".into(),
        role: SourceRole::Source,
        source_group: None,
        time_quality: TimeQuality::HostCaptureOnly,
        owner_id: Some("p.can".into()),
    };
    ext.register_byte_channel(spec.clone()).unwrap();
    ext.push_bytes(
        &runs,
        25,
        vec![1, 2, 3, 4],
        Some(10),
        0,
        None,
        0,
        true,
        None,
    )
    .unwrap();
    let rtt = Rtt::new(Arc::new(Tsdb::default()));
    let streams = ByteStreams(&rtt, &ext);
    let mut cursor = streams.subscribe(25, false);
    assert_eq!(cursor.offset, 4);
    assert!(!streams.read(25, &mut cursor, 4).unwrap().1);
    assert!(ext.unregister_byte_channel(25));
    assert!(streams.read(25, &mut cursor, 4).is_err());
    ext.register_byte_channel(spec).unwrap();
    assert!(streams.read(25, &mut cursor, 4).unwrap().0.is_empty());
    ext.push_bytes(&runs, 25, vec![9], Some(20), 0, None, 0, true, None)
        .unwrap();
    let (chunks, reset) = streams.read(25, &mut cursor, 4).unwrap();
    assert!(reset);
    let next = cursor.offset;
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].bytes, vec![9]);
    assert_eq!(next, 1);
}

#[test]
fn stop_terminates_promptly_when_child_ignores_stdin_or_floods_stdout() {
    use std::time::Instant;
    for code in [
        "import time; time.sleep(10)",
        r#"import sys
input()
while True:
print('{"type":"warning","message":"live-flood-0123456789"}', flush=True)"#,
    ] {
        let db = Arc::new(Tsdb::default());
        let rtt = Rtt::new(Arc::clone(&db));
        let ext = Arc::new(ExternalSourceRegistry::new());
        let sig = db.create_series("sim.iq".into(), None, None);
        sig.push(10_000, 1.0);
        let manifest = OperatorManifest {
            schema_version: haltd_operator::OPERATOR_SCHEMA_VERSION,
            id: "test.hostile.live".into(),
            version: "1".into(),
            description: String::new(),
            runtime: haltd_operator::OperatorRuntime::CommandSubprocess {
                command: vec!["python3".into(), "-c".into(), code.into()],
            },
            read_only: true,
            inputs: vec![OperatorInputDecl::ScalarTrack {
                name: "sim.iq".into(),
            }],
            outputs: vec![],
            knowledge_version: "v1".into(),
        };
        let handle = LiveOperatorHandle::spawn(
            LiveAttachSpec {
                operator_id: "test.hostile.live".into(),
                plugin_id: "test.hostile.live".into(),
                manifest,
                manifest_dir: None,
                config: serde_json::Value::Null,
                session_context: haltd_operator::OperatorSessionContext::default(),
                channel_override: None,
                align: None,
                batch_timeout: Duration::from_millis(250),
                from_start: true,
            },
            db,
            rtt,
            ext,
            RunServiceProxy::derived_only(),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(60));
        let started = Instant::now();
        handle.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stop hung for {:?}",
            started.elapsed()
        );
    }
}

#[test]
fn detects_every_gap_in_one_page() {
    let chunks = [0, 8, 15].map(|byte_offset| haltd_contracts::ByteChunk {
        channel: 2,
        byte_offset,
        host_capture_ns: 0,
        clock_epoch: 0,
        raw_tick: None,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: vec![0; 3],
    });
    let mut events = vec![];
    assert_eq!(emit_bytes(&mut events, 2, 0, false, chunks.to_vec(), 0), 9);
    assert!(matches!(
        events[1],
        OperatorInputEvent::Gap {
            missed: Some(5),
            ..
        }
    ));
    assert!(matches!(
        events[3],
        OperatorInputEvent::Gap {
            missed: Some(4),
            ..
        }
    ));
}
