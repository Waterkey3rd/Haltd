//! Deterministic offline synthetic `HLREC v3` fixture generator (SSOT for CLI, tests, and SDK).
//!
//! Creates self-contained boardless runs containing raw RTT CAN + `AA 55 <u16 LE>` streams,
//! `iq` scalar series, Gap/Reset boundaries, piecewise clock segments, and fault cards.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use haltd_contracts::{ManualClock, RunId};
use haltd_run::{
    Batch, BoundaryKind, ClockDomain, ClockReanchorReason, ClockSegment, FaultCard, FaultFrame,
    MissingResource, RawRttChunk, RttChannelDesc, RunConfig, RunEngine, RunMetadata, SamplePoint,
    SampleValue, SourceDesc, SourceId, TimeQuality,
};

use crate::builtin::CanFrameDecoder;
use crate::schema::OperatorResult;

/// Paths of a generated pair of synthetic offline runs (`firmware_a` and `firmware_b`).
#[derive(Clone, Debug)]
pub struct GeneratedFixtures {
    pub run_a_dir: PathBuf,
    pub run_b_dir: PathBuf,
}

/// Generate two deterministic offline `HLREC v3` runs (`fw_a` and `fw_b`) under `out_dir`.
///
/// - Both runs carry raw RTT ch2 (framed CAN with noise, checksum error, byte gap, reset,
///   and incomplete tail), raw RTT ch3 (`AA 55 <u16 LE>` edge cases), scalar `iq` (`A`),
///   `ClockSegment`s, and a `HardFault` `FaultCard` for anchored diff comparison.
pub fn generate_offline_fixtures(out_dir: &Path) -> OperatorResult<GeneratedFixtures> {
    let run_a_dir = out_dir.join("run_fw_a");
    let run_b_dir = out_dir.join("run_fw_b");
    write_fixture_run(&run_a_dir, "fw-a-blake3-0001", 0.0, 1_000_000_000)?;
    write_fixture_run(&run_b_dir, "fw-b-blake3-0002", 2.5, 9_500_000_000)?;
    Ok(GeneratedFixtures {
        run_a_dir,
        run_b_dir,
    })
}

fn write_fixture_run(
    dir: &Path,
    firmware_digest: &str,
    iq_bias_a: f64,
    time_base_ns: i64,
) -> OperatorResult<()> {
    let clock = Arc::new(ManualClock::new(time_base_ns));
    let mut cfg = RunConfig::new(dir);
    cfg.clock = clock.clone();
    let run_id = RunId::generate().map_err(haltd_run::RunError::CreateId)?;
    let mut meta = RunMetadata::new(run_id, None, time_base_ns);
    meta.firmware_digest = Some(firmware_digest.to_owned());
    meta.time_quality = TimeQuality::TargetSynced {
        estimated_error_ns: 200_000,
    };

    let engine = RunEngine::create_with_metadata(cfg, meta)?;
    engine.register_source(SourceDesc {
        id: SourceId(1),
        name: "iq".to_owned(),
        unit: Some("A".to_owned()),
        schema_rev: 1,
        time_quality: TimeQuality::TargetSynced {
            estimated_error_ns: 200_000,
        },
    })?;
    engine.register_rtt_channel(RttChannelDesc {
        stream: None,
        channel: 2,
        name: "can_raw".to_owned(),
        time_quality: TimeQuality::HostCaptureOnly,
    })?;
    engine.register_rtt_channel(RttChannelDesc {
        stream: None,
        channel: 3,
        name: "sync_u16_raw".to_owned(),
        time_quality: TimeQuality::HostCaptureOnly,
    })?;
    engine.record_clock_segment(ClockSegment {
        clock_domain: ClockDomain::TargetCycleCounter {
            core_hz: 72_000_000,
        },
        epoch: 0,
        mapping_version: 1,
        anchor_host_ns: time_base_ns,
        anchor_raw_tick: 0,
        ns_per_tick: 1_000_000_000.0 / 72_000_000.0,
        estimated_error_ns: Some(200_000),
        time_quality: TimeQuality::TargetSynced {
            estimated_error_ns: 200_000,
        },
        reason: ClockReanchorReason::Initial,
    })?;

    // 1. Scalar `iq` stream across 0..20 ms with an overcurrent spike around 8..12 ms.
    let mut samples = Vec::new();
    for i in 0..20u64 {
        let t = time_base_ns + (i as i64) * 1_000_000;
        let base_iq = if (8..=12).contains(&i) {
            15.0 + iq_bias_a
        } else {
            2.0 + iq_bias_a * 0.2
        };
        samples.push(SamplePoint {
            source_seq: i + 1,
            host_capture_ns: t,
            raw_tick: Some(i * 72_000),
            value: SampleValue::Value(base_iq),
        });
    }
    engine.append_batch(Batch {
        source_id: SourceId(1),
        schema_rev: 1,
        samples,
    })?;

    // 2. Raw RTT ch2 (CAN frames: noise + valid frames + bad CRC + byte gap + incomplete tail).
    let f1 = CanFrameDecoder::encode_frame(0x201, &(120i16).to_le_bytes()); // 1.20 Nm
    let f2 = CanFrameDecoder::encode_frame(0x201, &(450i16).to_le_bytes()); // 4.50 Nm (during iq spike)
    let f3 = CanFrameDecoder::encode_frame(0x201, &(480i16).to_le_bytes()); // 4.80 Nm (during iq spike)
    let mut bad = CanFrameDecoder::encode_frame(0x201, &(300i16).to_le_bytes());
    if let Some(last) = bad.last_mut() {
        *last ^= 0xFF; // corrupt checksum
    }
    let f4 = CanFrameDecoder::encode_frame(0x201, &(150i16).to_le_bytes()); // 1.50 Nm (after gap)

    let mut ch2_part1 = vec![0xDE, 0xAD]; // noise prefix before sync
    ch2_part1.extend_from_slice(&f1);
    engine.append_rtt_chunk(RawRttChunk {
        channel: 2,
        byte_offset: 0,
        host_capture_ns: time_base_ns + 2_500_000,
        raw_tick: None,
        clock_epoch: 0,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: ch2_part1.clone(),
    })?;

    let mut off = ch2_part1.len() as u64;
    engine.append_rtt_chunk(RawRttChunk {
        channel: 2,
        byte_offset: off,
        host_capture_ns: time_base_ns + 9_500_000,
        raw_tick: None,
        clock_epoch: 0,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: f2.clone(),
    })?;
    off += f2.len() as u64;

    let mut ch2_part3 = f3.clone();
    ch2_part3.extend_from_slice(&bad);
    // Start of a partial frame right before a byte gap (must NOT be stitched across gap).
    ch2_part3.extend_from_slice(&[0xAA, 0x55, 0x01, 0x02]);
    engine.append_rtt_chunk(RawRttChunk {
        channel: 2,
        byte_offset: off,
        host_capture_ns: time_base_ns + 11_500_000,
        raw_tick: None,
        clock_epoch: 0,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: ch2_part3.clone(),
    })?;
    off += ch2_part3.len() as u64;

    // Jump byte_offset by +10 bytes to inject an explicit RTT byte gap, then send valid frame + 2B tail.
    let mut ch2_part4 = f4;
    ch2_part4.extend_from_slice(&[0xAA, 0x55]); // incomplete tail (must not zero-pad)
    engine.append_rtt_chunk(RawRttChunk {
        channel: 2,
        byte_offset: off + 10,
        host_capture_ns: time_base_ns + 16_500_000,
        raw_tick: None,
        clock_epoch: 0,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: ch2_part4,
    })?;

    // 3. Raw RTT ch3 (`AA 55 <u16 LE>` edge cases: 0, 4660, gap split, trailing residue).
    engine.append_rtt_chunk(RawRttChunk {
        channel: 3,
        byte_offset: 0,
        host_capture_ns: time_base_ns + 3_000_000,
        raw_tick: None,
        clock_epoch: 0,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: vec![
            0x99, 0xAA, 0x55, 0x00, 0x00, 0xAA, 0x55, 0x34, 0x12, 0xAA, 0x55, 0x34,
        ],
    })?;
    // Gap of 4 bytes before `0x12` so `AA 55 34` + Gap + `12` must NOT stitch into 0x1234!
    engine.append_rtt_chunk(RawRttChunk {
        channel: 3,
        byte_offset: 16,
        host_capture_ns: time_base_ns + 14_000_000,
        raw_tick: None,
        clock_epoch: 0,
        time_quality: TimeQuality::HostCaptureOnly,
        read_boundary: true,
        bytes: vec![0x12, 0xAA, 0x55, 0x78, 0x56, 0xAA],
    })?;

    // 4. Record an explicit FaultCard at +10 ms for anchored multi-run diffing.
    engine.record_fault_card(FaultCard {
        card_id: 1,
        arch: "arm-cortex-m".to_owned(),
        observed_host_ns: time_base_ns + 10_000_000,
        stop_id: Some(1),
        exception: 3,
        exception_name: "HardFault".to_owned(),
        summary: "Synthetic overcurrent fault anchor".to_owned(),
        imprecise: false,
        fault_registers: FaultCard::cortex_m_registers(0x0000_8200, 0x4000_0000, 0, 0x2000_1234, 0),
        frames: vec![FaultFrame {
            pc: 0x0800_1234,
            function: None,
            file: None,
            line: None,
            location_unavailable: Some("synthetic offline fixture (no ELF)".to_owned()),
        }],
        watch_snapshot: Vec::new(),
        rtos: None,
        missing_resources: vec![MissingResource::MissingElf, MissingResource::MissingRtos],
    })?;

    clock
        .advance(Duration::from_nanos(19_500_000))
        .map_err(|e| crate::schema::OperatorError::ManifestInvalid(e.to_string()))?;
    engine.append_boundary(BoundaryKind::End)?;
    engine.seal()?;
    Ok(())
}
