//! P0-04b offline data-pipeline tests: raw RTT bytes & gaps, piecewise clock
//! reanchor & precision checks, fault cards with missing ELF/RTOS, disk-full
//! policies (StopRecording / DegradeDrop), power-loss + missing-index recovery,
//! and minimal offline Bundle export with redaction preview & tamper detection.

mod common;

use std::fs;
use std::io::Write;
use std::sync::Arc;

use common::{batch, desc, hash_bytes, pt, Scratch, MS};
use haltd_contracts::ManualClock;
use haltd_run::{
    recompute_aligned, AlignedCell, BoundaryKind, BundleBuilder, BundleRequest, ClockDomain,
    ClockReanchorReason, ClockSegment, DiskFullPolicy, FaultCard, FaultFrame, FaultWatchItem,
    IncompleteReason, LossCount, MissingResource, OpenedBundle, OpenedRun, RawRttChunk,
    RedactionPolicy, ResolvedPlan, RttChannelDesc, RunCompleteness, RunConfig, RunEngine, RunError,
    SampleValue, SourceId, StorageBudget, TimeQuality, TimingEvidenceError, MANIFEST_FILE,
};

#[test]
fn t1_raw_rtt_bytes_read_boundaries_gaps_and_timing_evidence() {
    let tmp = Scratch::new("p04b-rtt");
    let clock = Arc::new(ManualClock::new(10 * MS));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    let run = RunEngine::create(cfg, None).unwrap();

    run.register_rtt_channel(RttChannelDesc {
        stream: None,
        channel: 2,
        name: "can_raw".to_owned(),
        time_quality: TimeQuality::HostCaptureOnly,
    })
    .unwrap();
    run.record_clock_segment(ClockSegment {
        clock_domain: ClockDomain::HostMonotonic,
        epoch: 1,
        mapping_version: 1,
        anchor_host_ns: 10 * MS,
        anchor_raw_tick: 0,
        ns_per_tick: 1.0,
        estimated_error_ns: None,
        time_quality: TimeQuality::HostCaptureOnly,
        reason: ClockReanchorReason::Initial,
    })
    .unwrap();

    // First chunk bytes [0..4), then jump to byte_offset 16 -> exact 12-byte gap!
    run.append_rtt_chunk(RawRttChunk {
        channel: 2,
        byte_offset: 0,
        host_capture_ns: 10 * MS,
        raw_tick: None,
        clock_epoch: 1,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: vec![0xAA, 0x01, 0x02, 0x03],
    })
    .unwrap();
    run.append_rtt_chunk(RawRttChunk {
        channel: 2,
        byte_offset: 16,
        host_capture_ns: 15 * MS,
        raw_tick: None,
        clock_epoch: 1,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: false,
        bytes: vec![0xBB, 0x04, 0x05, 0x06],
    })
    .unwrap();

    // Non-monotonic byte_offset must fail explicitly.
    let err = run
        .append_rtt_chunk(RawRttChunk {
            channel: 2,
            byte_offset: 18,
            host_capture_ns: 16 * MS,
            raw_tick: None,
            clock_epoch: 1,
            time_quality: TimeQuality::HostCaptureOnly,
            read_boundary: true,
            bytes: vec![0xFF],
        })
        .unwrap_err();
    assert!(matches!(
        err,
        RunError::NonMonotonicRttOffset { channel: 2, .. }
    ));

    let summary = run.seal().unwrap();
    assert_eq!(summary.rtt_channels.len(), 1);
    assert_eq!(summary.rtt_channels[0].bytes_received, 8);
    assert_eq!(summary.rtt_channels[0].bytes_persisted, 8);
    assert_eq!(
        summary.rtt_channels[0].byte_gaps,
        LossCount::Exact { count: 12 }
    );

    let reopened = OpenedRun::open(tmp.path()).unwrap();
    let chunks = reopened.rtt_chunks();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].bytes, vec![0xAA, 0x01, 0x02, 0x03]);
    assert!(chunks[0].read_boundary);
    assert_eq!(chunks[1].byte_offset, 16);
    assert!(!chunks[1].read_boundary);
    assert!(reopened.boundaries().iter().any(|b| matches!(
        b.kind,
        BoundaryKind::Gap {
            missed_samples: Some(12),
            ..
        }
    )));

    // HostCaptureOnly must refuse 2 ms bus-jitter precision assertion.
    let cmap = reopened.clock_map();
    let timing_err = cmap.require_precision(1, 2 * MS as u64).unwrap_err();
    assert!(matches!(
        timing_err,
        TimingEvidenceError::InsufficientTimeEvidence {
            required_error_ns: 2_000_000,
            actual: TimeQuality::HostCaptureOnly,
        }
    ));
}

#[test]
fn t2_piecewise_clock_reanchor_refuses_cross_epoch_and_resets_zoh() {
    let tmp = Scratch::new("p04b-clock");
    let clock = Arc::new(ManualClock::new(25 * MS));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    let run = RunEngine::create(cfg, None).unwrap();
    run.register_source(desc(
        1,
        "iq",
        Some("A"),
        TimeQuality::TargetSynced {
            estimated_error_ns: 100_000,
        },
    ))
    .unwrap();
    run.register_source(desc(
        2,
        "id",
        Some("A"),
        TimeQuality::TargetSynced {
            estimated_error_ns: 100_000,
        },
    ))
    .unwrap();

    run.record_clock_segment(ClockSegment {
        clock_domain: ClockDomain::ProbeUs,
        epoch: 1,
        mapping_version: 1,
        anchor_host_ns: 10 * MS,
        anchor_raw_tick: 1_000,
        ns_per_tick: 1_000.0,
        estimated_error_ns: Some(100_000),
        time_quality: TimeQuality::TargetSynced {
            estimated_error_ns: 100_000,
        },
        reason: ClockReanchorReason::Initial,
    })
    .unwrap();
    run.append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(5.0))]))
        .unwrap();
    run.append_batch(batch(2, vec![pt(1, 10 * MS, SampleValue::Value(1.0))]))
        .unwrap();

    // Halt/Resume opens epoch 2 at 25 ms -> emits ClockReanchor boundary.
    run.record_clock_segment(ClockSegment {
        clock_domain: ClockDomain::ProbeUs,
        epoch: 2,
        mapping_version: 1,
        anchor_host_ns: 25 * MS,
        anchor_raw_tick: 50_000,
        ns_per_tick: 1_000.0,
        estimated_error_ns: Some(250_000),
        time_quality: TimeQuality::TargetSynced {
            estimated_error_ns: 250_000,
        },
        reason: ClockReanchorReason::HaltResume,
    })
    .unwrap();
    // Non-advancing epoch must fail.
    assert!(run
        .record_clock_segment(ClockSegment {
            clock_domain: ClockDomain::ProbeUs,
            epoch: 2,
            mapping_version: 1,
            anchor_host_ns: 30 * MS,
            anchor_raw_tick: 55_000,
            ns_per_tick: 1_000.0,
            estimated_error_ns: Some(250_000),
            time_quality: TimeQuality::TargetSynced {
                estimated_error_ns: 250_000,
            },
            reason: ClockReanchorReason::DriftUpdate,
        })
        .is_err());

    // After ClockReanchor at 25 ms, only source 1 emits at 30 ms; source 2 MUST NOT ZOH-hold 1.0!
    run.append_batch(batch(1, vec![pt(2, 30 * MS, SampleValue::Value(6.0))]))
        .unwrap();
    run.seal().unwrap();

    let reopened = OpenedRun::open(tmp.path()).unwrap();
    let cmap = reopened.clock_map();
    let delta_same = cmap
        .checked_delta_ns(1, 1_000, 1, 3_500, 2 * MS as u64)
        .unwrap();
    assert_eq!(delta_same, 2_500_000);
    let cross_err = cmap
        .checked_delta_ns(1, 1_000, 2, 50_000, 2 * MS as u64)
        .unwrap_err();
    assert_eq!(
        cross_err,
        TimingEvidenceError::CrossEpochForbidden {
            from_epoch: 1,
            to_epoch: 2,
        }
    );

    let rows = recompute_aligned(
        &reopened.batches(),
        &reopened.boundaries(),
        &[SourceId(1), SourceId(2)],
        true,
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].t_ns, 30 * MS);
    assert_eq!(
        rows[1].columns,
        vec![AlignedCell::Sample(6.0), AlignedCell::Missing]
    );
}

#[test]
fn t3_fault_card_with_stop_id_missing_elf_and_missing_rtos_never_blocks() {
    let tmp = Scratch::new("p04b-fault");
    let run = RunEngine::create(RunConfig::new(tmp.path()), None).unwrap();
    let card_id = run
        .record_fault_card(FaultCard {
            card_id: 0,
            arch: "arm-cortex-m".to_owned(),
            observed_host_ns: 99 * MS,
            stop_id: Some(7),
            exception: 3,
            exception_name: "HardFault".to_owned(),
            summary: "Forced HardFault -> UsageFault (DIVBYZERO)".to_owned(),
            imprecise: false,
            fault_registers: FaultCard::cortex_m_registers(0x0200_0000, 0x4000_0000, 0, 0, 0),
            frames: vec![FaultFrame {
                pc: 0x0800_1234,
                function: None,
                file: None,
                line: None,
                location_unavailable: Some("missing ELF".to_owned()),
            }],
            watch_snapshot: vec![FaultWatchItem {
                name: "iq".to_owned(),
                value: "18.4".to_owned(),
                unit: Some("A".to_owned()),
                capture_ns: 98 * MS,
                time_quality: TimeQuality::HostCaptureOnly,
            }],
            rtos: None,
            missing_resources: vec![MissingResource::MissingElf, MissingResource::MissingRtos],
        })
        .unwrap();
    assert_eq!(card_id, 1);
    run.seal().unwrap();

    // O(1) read_summary exposes fault cards and missing resources without scanning raw segments.
    let summary = OpenedRun::read_summary(tmp.path()).unwrap();
    assert_eq!(summary.fault_cards.len(), 1);
    assert_eq!(summary.fault_cards[0].stop_id, Some(7));
    assert_eq!(
        summary.fault_cards[0].frames[0]
            .location_unavailable
            .as_deref(),
        Some("missing ELF")
    );
    assert!(summary
        .missing_resources
        .contains(&MissingResource::MissingElf));

    // Verify architecture-neutral RISC-V fault card round-trips with 64-bit PC and CSR map.
    let rv_tmp = Scratch::new("p04b-riscv-fault");
    let rv_run = RunEngine::create(RunConfig::new(rv_tmp.path()), None).unwrap();
    rv_run
        .record_fault_card(FaultCard {
            card_id: 0,
            arch: "riscv64".to_owned(),
            observed_host_ns: 200 * MS,
            stop_id: Some(9),
            exception: 5,
            exception_name: "LoadAccessFault".to_owned(),
            summary: "RISC-V load access fault".to_owned(),
            imprecise: false,
            fault_registers: std::collections::BTreeMap::from([
                ("mcause".to_owned(), 5),
                ("mepc".to_owned(), 0x0000_0001_8000_0400),
                ("mtval".to_owned(), 0xDEAD_BEEF_0000_0010),
            ]),
            frames: vec![FaultFrame {
                pc: 0x0000_0001_8000_0400,
                function: Some("trap_handler".to_owned()),
                file: None,
                line: None,
                location_unavailable: None,
            }],
            watch_snapshot: Vec::new(),
            rtos: None,
            missing_resources: Vec::new(),
        })
        .unwrap();
    rv_run.seal().unwrap();
    let rv_summary = OpenedRun::read_summary(rv_tmp.path()).unwrap();
    assert_eq!(rv_summary.fault_cards[0].arch, "riscv64");
    assert_eq!(
        rv_summary.fault_cards[0].frames[0].pc,
        0x0000_0001_8000_0400
    );
    assert_eq!(
        rv_summary.fault_cards[0].fault_registers.get("mcause"),
        Some(&5)
    );
    assert!(summary
        .missing_resources
        .contains(&MissingResource::MissingRtos));
}

#[test]
fn t4_disk_full_stop_and_degrade_plus_power_loss_and_missing_index_recovery() {
    // A. DiskFullPolicy::StopRecording refuses excess writes and keeps Incomplete even after seal.
    let stop_dir = Scratch::new("p04b-full-stop");
    let mut cfg_stop = RunConfig::new(stop_dir.path());
    cfg_stop.storage_budget = StorageBudget {
        max_total_bytes: Some(500),
        max_bytes_per_sec: None,
        on_full: DiskFullPolicy::StopRecording,
    };
    let run_stop = RunEngine::create(cfg_stop, None).unwrap();
    run_stop
        .register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();
    run_stop
        .append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(1.0))]))
        .unwrap();
    let big_pts: Vec<_> = (2..=20u64)
        .map(|i| pt(i, (i as i64) * 10 * MS, SampleValue::Value(i as f64)))
        .collect();
    let full_err = run_stop.append_batch(batch(1, big_pts)).unwrap_err();
    assert!(matches!(full_err, RunError::StorageFull { .. }));
    let sealed_full = run_stop.seal().unwrap();
    assert!(matches!(
        sealed_full.completeness,
        RunCompleteness::Incomplete { ref reasons }
            if reasons.iter().any(|r| matches!(r, IncompleteReason::StorageFull { .. }))
    ));
    assert!(matches!(
        run_stop.append_batch(batch(1, vec![pt(21, 210 * MS, SampleValue::Value(0.0))])),
        Err(RunError::AlreadySealed)
    ));

    // B. DiskFullPolicy::DegradeDrop accounts dropped samples under recorder_dropped, not capture_gaps.
    let deg_dir = Scratch::new("p04b-full-degrade");
    let mut cfg_deg = RunConfig::new(deg_dir.path());
    cfg_deg.storage_budget = StorageBudget {
        max_total_bytes: Some(500),
        max_bytes_per_sec: None,
        on_full: DiskFullPolicy::DegradeDrop,
    };
    let run_deg = RunEngine::create(cfg_deg, None).unwrap();
    run_deg
        .register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();
    run_deg
        .append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(1.0))]))
        .unwrap();
    let overflow: Vec<_> = (2..=15u64)
        .map(|i| pt(i, (i as i64) * 10 * MS, SampleValue::Value(i as f64)))
        .collect();
    run_deg.append_batch(batch(1, overflow)).unwrap();
    let deg_summary = run_deg.seal().unwrap();
    assert_eq!(deg_summary.sources[0].recorder_dropped, 14);
    assert_eq!(
        deg_summary.sources[0].capture_gaps,
        LossCount::Exact { count: 0 }
    );
    assert!(matches!(
        deg_summary.completeness,
        RunCompleteness::Incomplete { ref reasons }
            if reasons.iter().any(|r| matches!(r, IncompleteReason::StorageFull { .. }))
    ));

    // C. Power-loss (unsealed + truncated tail) + deleted run_manifest.json (missing index):
    //    read-only recovery reconstructs all committed evidence without altering any byte!
    let crash_dir = Scratch::new("p04b-missing-idx");
    let mut cfg_c = RunConfig::new(crash_dir.path());
    cfg_c.max_segment_samples = 2;
    let run_c = RunEngine::create(cfg_c, None).unwrap();
    run_c
        .set_resolved_plan(ResolvedPlan {
            plan_digest: String::new(),
            firmware_digest: None,
            probe_kind: "jlink".to_owned(),
            speed_khz: 4000,
            stream_rate_hz: 1000,
            stream_blocks: Vec::new(),
            stream_record_cost_bytes: 0,
            stream_budget_bytes: Some(150),
            signals: Vec::new(),
            rtt_channels: Vec::new(),
            trigger_window: None,
            storage_budget: StorageBudget::default(),
            estimated_bytes_per_sec: 34_000,
            estimated_window_bytes: 0,
            deferred_layout_verification: false,
        })
        .unwrap();
    run_c
        .register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();
    run_c
        .register_rtt_channel(RttChannelDesc {
            stream: None,
            channel: 0,
            name: "term".to_owned(),
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();
    run_c
        .append_batch(batch(
            1,
            vec![
                pt(1, 10 * MS, SampleValue::Value(1.5)),
                pt(2, 20 * MS, SampleValue::Value(2.5)),
            ],
        ))
        .unwrap();
    run_c
        .append_rtt_chunk(RawRttChunk {
            channel: 0,
            byte_offset: 0,
            host_capture_ns: 25 * MS,
            raw_tick: None,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
            read_boundary: true,
            bytes: b"T1:99\n".to_vec(),
        })
        .unwrap();
    drop(run_c); // Simulate sudden power loss before seal()!

    // Delete run_manifest.json (missing index) and append 7 corrupt tail bytes to unsealed seg_000002.
    fs::remove_file(crash_dir.path().join(MANIFEST_FILE)).unwrap();
    let seg2 = crash_dir.path().join("seg_000002.hlrec3");
    let mut f = fs::OpenOptions::new().append(true).open(&seg2).unwrap();
    f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03])
        .unwrap();
    drop(f);

    let seg1_hash_before = hash_bytes(&crash_dir.path().join("seg_000001.hlrec3"));
    let seg2_hash_before = hash_bytes(&seg2);

    let rec_summary = OpenedRun::read_summary(crash_dir.path()).unwrap();
    assert_eq!(rec_summary.total_samples, 2);
    assert!(rec_summary.resolved_plan_digest.is_some());
    assert!(matches!(
        rec_summary.completeness,
        RunCompleteness::Incomplete { ref reasons }
            if reasons.contains(&IncompleteReason::MissingIndex)
                && reasons.contains(&IncompleteReason::MissingSealMarker)
                && reasons.contains(&IncompleteReason::TruncatedTail { dropped_tail_bytes: 7 })
    ));

    let reopened = OpenedRun::open(crash_dir.path()).unwrap();
    assert_eq!(reopened.batches().len(), 1);
    assert_eq!(reopened.rtt_chunks().len(), 1);
    assert_eq!(reopened.rtt_chunks()[0].bytes, b"T1:99\n");
    assert!(reopened.resolved_plan().is_some());

    // Strict immutability: zero bytes modified during missing-index recovery!
    assert!(!crash_dir.path().join(MANIFEST_FILE).exists());
    assert_eq!(
        hash_bytes(&crash_dir.path().join("seg_000001.hlrec3")),
        seg1_hash_before
    );
    assert_eq!(hash_bytes(&seg2), seg2_hash_before);
}

#[test]
fn t5_minimal_offline_bundle_redaction_preview_missing_elf_and_tamper_detection() {
    let run_dir = Scratch::new("p04b-bundle-src");
    let bundle_dir = Scratch::new("p04b-bundle-out");
    let run = RunEngine::create(RunConfig::new(run_dir.path()), None).unwrap();
    run.register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();
    run.append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(3.25))]))
        .unwrap();
    run.record_fault_card(FaultCard {
        card_id: 1,
        arch: "arm-cortex-m".to_owned(),
        observed_host_ns: 12 * MS,
        stop_id: Some(4),
        exception: 3,
        exception_name: "HardFault".to_owned(),
        summary: "HardFault on probe SN-602710142".to_owned(),
        imprecise: false,
        fault_registers: FaultCard::cortex_m_registers(0, 0, 0, 0, 0),
        frames: vec![FaultFrame {
            pc: 0x0800_4000,
            function: Some("motor_step".to_owned()),
            file: Some("/home/alice/private-repo/src/motor.c".to_owned()),
            line: Some(88),
            location_unavailable: None,
        }],
        watch_snapshot: Vec::new(),
        rtos: None,
        missing_resources: vec![MissingResource::MissingRtos],
    })
    .unwrap();
    run.seal().unwrap();

    let seg_before = hash_bytes(&run_dir.path().join("seg_000001.hlrec3"));
    let req = BundleRequest {
        source_run_dir: run_dir.path().to_path_buf(),
        output_dir: bundle_dir.path().to_path_buf(),
        resolved_plan: None,
        elf_available: false,
        redaction: RedactionPolicy {
            strip_absolute_paths: true,
            redact_tokens: vec!["SN-602710142".to_owned()],
        },
    };

    // Preview redaction before writing anything.
    let preview = BundleBuilder::preview_redaction(&req).unwrap();
    assert_eq!(preview.entries.len(), 2);
    assert!(preview
        .entries
        .iter()
        .any(|e| e.redacted_value == "<redacted-path>/motor.c"));
    assert!(preview
        .entries
        .iter()
        .any(|e| e.redacted_value == "HardFault on probe <redacted>"));

    let exported = BundleBuilder::export(&req).unwrap();
    assert!(!exported.executes_code);
    assert_eq!(
        hash_bytes(&run_dir.path().join("seg_000001.hlrec3")),
        seg_before
    );

    // Reopen offline without hardware or ELF.
    let opened = OpenedBundle::open(bundle_dir.path()).unwrap();
    assert!(!opened.manifest().executes_code);
    assert!(opened
        .manifest()
        .missing_resources
        .contains(&MissingResource::MissingElf));
    assert_eq!(
        opened.manifest().fault_cards[0].frames[0].file.as_deref(),
        Some("<redacted-path>/motor.c")
    );
    assert_eq!(
        opened.manifest().fault_cards[0].summary,
        "HardFault on probe <redacted>"
    );
    assert_eq!(opened.batches().len(), 1);

    // 1-byte tamper inside bundled segment must be rejected on open.
    let bundled_seg = bundle_dir.path().join("run/seg_000001.hlrec3");
    let mut bytes = fs::read(&bundled_seg).unwrap();
    bytes[25] ^= 0xFF;
    fs::write(&bundled_seg, bytes).unwrap();
    let tamper_err = OpenedBundle::open(bundle_dir.path()).unwrap_err();
    assert!(matches!(tamper_err, RunError::InvalidBundle(msg) if msg.contains("digest mismatch")));
}

#[test]
fn closed_byte_stream_recovers_even_without_a_surviving_chunk() {
    use haltd_run::{ByteOrigin, ByteStreamSpan};
    let tmp = Scratch::new("stream-edges");
    let run = RunEngine::create(RunConfig::new(tmp.path()), None).unwrap();
    let stream = ByteStreamSpan {
        origin: ByteOrigin::External,
        physical_channel: 21,
        generation: 3,
        start: 19,
        end: None,
    };
    run.register_rtt_channel(RttChannelDesc {
        stream: Some(stream),
        channel: 100,
        name: "uart".into(),
        time_quality: TimeQuality::HostCaptureOnly,
    })
    .unwrap();
    run.close_byte_stream(100, 27).unwrap();
    let sealed = run.seal().unwrap();
    assert_eq!(
        sealed.rtt_channels[0].byte_gaps,
        LossCount::Exact { count: 8 }
    );
    fs::remove_file(tmp.path().join(MANIFEST_FILE)).unwrap();
    let recovered = OpenedRun::open(tmp.path()).unwrap();
    assert_eq!(recovered.summary().rtt_channels, sealed.rtt_channels);
}
