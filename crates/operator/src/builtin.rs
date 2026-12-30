//! Official statically-linked read-only Rust operators.
//!
//! Every built-in operator processes chunk-size-agnostic [`OperatorInputEvent`] streams,
//! clears partial framing state on `Gap`/`Reset`/`ClockReanchor`/`BuildChanged`,
//! preserves raw `TimeQuality`, and emits only generic derived views.

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use haltd_run::TimeQuality;
use serde_json::{json, Value};

use crate::schema::{
    DerivedPoint, DerivedSink, DerivedSpan, DerivedTableRow, DerivedViewKind, DiagnosticCard,
    EvidenceRef, OperatorError, OperatorInputDecl, OperatorInputEvent, OperatorManifest,
    OperatorOutputDecl, OperatorResult, OperatorRuntime, SpanSeverity, OPERATOR_SCHEMA_VERSION,
};

/// Official read-only operator trait (statically linked inside `haltd-operator`).
pub trait ReadOnlyOperator {
    fn manifest(&self) -> OperatorManifest;
    fn process_batch(
        &mut self,
        events: &[OperatorInputEvent],
        sink: &mut DerivedSink,
    ) -> OperatorResult<()>;
    fn finish(&mut self, sink: &mut DerivedSink) -> OperatorResult<()>;
}

/// Construct a built-in official operator by manifest runtime name.
pub fn create_builtin(
    name: &str,
    config: &Value,
) -> OperatorResult<Box<dyn ReadOnlyOperator + Send>> {
    let channel = config
        .get("channel")
        .map(|value| {
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    OperatorError::ManifestInvalid("channel must be a non-negative u32".to_owned())
                })
        })
        .transpose()?;
    match name {
        "sync_u16_decoder" => {
            let channel = channel.unwrap_or(0);
            Ok(Box::new(SyncU16FrameDecoder::new(channel)))
        }
        "can_frame_decoder" => {
            let channel = channel.unwrap_or(2);
            Ok(Box::new(CanFrameDecoder::new(channel)))
        }
        other => Err(OperatorError::UnknownBuiltin(other.to_owned())),
    }
}

/// One byte carried through stateful cross-batch framing with exact provenance.
#[derive(Clone, Copy, Debug)]
struct StampedByte {
    byte: u8,
    byte_offset: u64,
    host_capture_ns: i64,
    clock_epoch: u64,
    time_quality: TimeQuality,
}

/// Official reference 4-byte sync frame decoder (`AA 55 <u16 LE>`).
///
/// Serves as the Rust differential reference for `OP-31`:
/// - Byte-by-byte, split-header, and whole-batch inputs produce identical output.
/// - `Gap`, `Reset`, `ClockReanchor`, and `BuildChanged` drop partial state immediately.
/// - Trailing incomplete bytes at `End` are discarded without zero-padding.
/// - Resynchronizes byte-by-byte after noise bytes.
pub struct SyncU16FrameDecoder {
    channel: u32,
    buf: Vec<StampedByte>,
    frames_decoded: u64,
    resync_drops: u64,
    discontinuities: u64,
}

impl SyncU16FrameDecoder {
    pub fn new(channel: u32) -> Self {
        Self {
            channel,
            buf: Vec::with_capacity(8),
            frames_decoded: 0,
            resync_drops: 0,
            discontinuities: 0,
        }
    }

    pub fn manifest_for(channel: u32) -> OperatorManifest {
        OperatorManifest {
            schema_version: OPERATOR_SCHEMA_VERSION,
            id: "official.sync_u16_decoder".to_owned(),
            version: "1.0.0".to_owned(),
            description: "Read-only 4-byte AA 55 <u16 LE> cross-batch frame decoder".to_owned(),
            runtime: OperatorRuntime::BuiltinRust {
                name: "sync_u16_decoder".to_owned(),
            },
            read_only: true,
            inputs: vec![OperatorInputDecl::RawRtt { channel }],
            outputs: vec![
                OperatorOutputDecl {
                    id: "sync_u16.value".to_owned(),
                    kind: DerivedViewKind::Waveform,
                    unit: Some("raw".to_owned()),
                },
                OperatorOutputDecl {
                    id: "sync_u16.frames".to_owned(),
                    kind: DerivedViewKind::Table,
                    unit: None,
                },
            ],
            knowledge_version: "v1".to_owned(),
        }
    }

    fn drain_frames(&mut self, sink: &mut DerivedSink) {
        let mut i = 0usize;
        while i < self.buf.len() {
            if self.buf[i].byte != 0xAA {
                self.resync_drops += 1;
                i += 1;
                continue;
            }
            if i + 1 >= self.buf.len() {
                break;
            }
            if self.buf[i + 1].byte != 0x55 {
                self.resync_drops += 1;
                i += 1;
                continue;
            }
            if i + 4 > self.buf.len() {
                break;
            }
            let first = self.buf[i];
            let last = self.buf[i + 3];
            let val = u16::from_le_bytes([self.buf[i + 2].byte, self.buf[i + 3].byte]);
            let evidence = EvidenceRef {
                run_id: None,
                channel: Some(self.channel),
                source_id: None,
                byte_offset_start: Some(first.byte_offset),
                byte_offset_end: Some(last.byte_offset.saturating_add(1)),
                source_seq: None,
                host_capture_ns: Some(first.host_capture_ns),
                time_quality: first.time_quality,
            };
            sink.push_waveform_point(
                "sync_u16.value",
                "Sync U16 Value",
                Some("raw"),
                DerivedPoint {
                    t_ns: first.host_capture_ns,
                    value: Some(f64::from(val)),
                    invalid: false,
                    tentative: false,
                    clock_epoch: first.clock_epoch,
                    time_quality: first.time_quality,
                    evidence: evidence.clone(),
                },
            );
            let mut cells = BTreeMap::new();
            cells.insert("value".to_owned(), json!(val));
            cells.insert("byteOffset".to_owned(), json!(first.byte_offset));
            sink.push_table_row(
                "sync_u16.frames",
                "Decoded Sync U16 Frames",
                &["byteOffset", "value"],
                DerivedTableRow {
                    t_ns: first.host_capture_ns,
                    clock_epoch: first.clock_epoch,
                    time_quality: first.time_quality,
                    cells,
                    evidence,
                },
            );
            self.frames_decoded += 1;
            i += 4;
        }
        if i > 0 {
            self.buf.drain(0..i);
        }
    }
}

impl ReadOnlyOperator for SyncU16FrameDecoder {
    fn manifest(&self) -> OperatorManifest {
        Self::manifest_for(self.channel)
    }

    fn process_batch(
        &mut self,
        events: &[OperatorInputEvent],
        sink: &mut DerivedSink,
    ) -> OperatorResult<()> {
        for ev in events {
            match ev {
                OperatorInputEvent::Bytes {
                    channel,
                    byte_offset,
                    host_capture_ns,
                    clock_epoch,
                    time_quality,
                    data_base64,
                    ..
                } if *channel == self.channel => {
                    let raw = BASE64.decode(data_base64).map_err(|e| {
                        OperatorError::ProtocolViolation {
                            operator_id: self.manifest().id,
                            detail: format!("invalid base64 payload: {e}"),
                        }
                    })?;
                    for (idx, &b) in raw.iter().enumerate() {
                        self.buf.push(StampedByte {
                            byte: b,
                            byte_offset: byte_offset.saturating_add(idx as u64),
                            host_capture_ns: *host_capture_ns,
                            clock_epoch: *clock_epoch,
                            time_quality: *time_quality,
                        });
                    }
                    self.drain_frames(sink);
                }
                OperatorInputEvent::Gap { channel, .. }
                    if channel.is_none() || *channel == Some(self.channel) =>
                {
                    self.buf.clear();
                    self.discontinuities += 1;
                }
                OperatorInputEvent::Reset { .. }
                | OperatorInputEvent::ClockReanchor { .. }
                | OperatorInputEvent::BuildChanged { .. } => {
                    self.buf.clear();
                    self.discontinuities += 1;
                }
                OperatorInputEvent::End { .. } => {
                    // Never zero-pad incomplete trailing bytes.
                    self.buf.clear();
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn finish(&mut self, sink: &mut DerivedSink) -> OperatorResult<()> {
        self.buf.clear();
        let mut metrics = BTreeMap::new();
        metrics.insert("framesDecoded".to_owned(), json!(self.frames_decoded));
        metrics.insert("resyncDrops".to_owned(), json!(self.resync_drops));
        metrics.insert("discontinuities".to_owned(), json!(self.discontinuities));
        sink.push_diagnostic(DiagnosticCard {
            id: "sync_u16.summary".to_owned(),
            title: "Sync U16 Decoder Summary".to_owned(),
            severity: SpanSeverity::Info,
            t_ns: None,
            summary: format!(
                "Decoded {} frames ({} resync drops, {} discontinuity resets)",
                self.frames_decoded, self.resync_drops, self.discontinuities
            ),
            metrics,
            evidence: Vec::new(),
            note: "Read-only derived framing; host capture timestamps do not establish bus jitter."
                .to_owned(),
        });
        Ok(())
    }
}

/// Official binary CAN-over-RTT frame decoder.
///
/// Frame layout: `[0xAA, 0x55, can_id_u32_le (4B), dlc (1B, 0..=8), payload (dlc B), xor_crc (1B)]`,
/// where `xor_crc` is XOR of `can_id` bytes, `dlc`, and `payload` bytes.
/// First two payload bytes (when `dlc >= 2`) decode a signed i16 scaled by `0.01` as `can.torque_nm`.
pub struct CanFrameDecoder {
    channel: u32,
    buf: Vec<StampedByte>,
    frames_ok: u64,
    crc_errors: u64,
    gaps_seen: u64,
    host_only_seen: bool,
}

impl CanFrameDecoder {
    pub fn new(channel: u32) -> Self {
        Self {
            channel,
            buf: Vec::with_capacity(32),
            frames_ok: 0,
            crc_errors: 0,
            gaps_seen: 0,
            host_only_seen: false,
        }
    }

    pub fn manifest_for(channel: u32) -> OperatorManifest {
        OperatorManifest {
            schema_version: OPERATOR_SCHEMA_VERSION,
            id: "official.can_frame_decoder".to_owned(),
            version: "1.0.0".to_owned(),
            description:
                "Read-only framed CAN-over-RTT decoder emitting waveform, table, and spans"
                    .to_owned(),
            runtime: OperatorRuntime::BuiltinRust {
                name: "can_frame_decoder".to_owned(),
            },
            read_only: true,
            inputs: vec![OperatorInputDecl::RawRtt { channel }],
            outputs: vec![
                OperatorOutputDecl {
                    id: "can.torque_nm".to_owned(),
                    kind: DerivedViewKind::Waveform,
                    unit: Some("Nm".to_owned()),
                },
                OperatorOutputDecl {
                    id: "can.frames".to_owned(),
                    kind: DerivedViewKind::Table,
                    unit: None,
                },
                OperatorOutputDecl {
                    id: "can.anomalies".to_owned(),
                    kind: DerivedViewKind::Span,
                    unit: None,
                },
            ],
            knowledge_version: "v1".to_owned(),
        }
    }

    /// Encode one canonical CAN frame for synthetic fixtures and tests.
    pub fn encode_frame(can_id: u32, payload: &[u8]) -> Vec<u8> {
        let dlc = payload.len().min(8) as u8;
        let id_bytes = can_id.to_le_bytes();
        let mut xor = dlc;
        for b in id_bytes {
            xor ^= b;
        }
        for &b in &payload[..usize::from(dlc)] {
            xor ^= b;
        }
        let mut out = Vec::with_capacity(8 + usize::from(dlc));
        out.extend_from_slice(&[0xAA, 0x55]);
        out.extend_from_slice(&id_bytes);
        out.push(dlc);
        out.extend_from_slice(&payload[..usize::from(dlc)]);
        out.push(xor);
        out
    }

    fn drain_frames(&mut self, sink: &mut DerivedSink) {
        let mut i = 0usize;
        while i < self.buf.len() {
            if self.buf[i].byte != 0xAA {
                i += 1;
                continue;
            }
            if i + 1 >= self.buf.len() {
                break;
            }
            if self.buf[i + 1].byte != 0x55 {
                i += 1;
                continue;
            }
            if i + 7 > self.buf.len() {
                break;
            }
            let dlc = self.buf[i + 6].byte;
            if dlc > 8 {
                i += 1;
                continue;
            }
            let frame_len = 8 + usize::from(dlc);
            if i + frame_len > self.buf.len() {
                break;
            }
            let mut xor = dlc;
            for b in &self.buf[i + 2..i + 6] {
                xor ^= b.byte;
            }
            for b in &self.buf[i + 7..i + 7 + usize::from(dlc)] {
                xor ^= b.byte;
            }
            let crc = self.buf[i + frame_len - 1].byte;
            let first = self.buf[i];
            let last = self.buf[i + frame_len - 1];
            if !matches!(first.time_quality, TimeQuality::TargetSynced { .. }) {
                self.host_only_seen = true;
            }
            let evidence = EvidenceRef {
                run_id: None,
                channel: Some(self.channel),
                source_id: None,
                byte_offset_start: Some(first.byte_offset),
                byte_offset_end: Some(last.byte_offset.saturating_add(1)),
                source_seq: None,
                host_capture_ns: Some(first.host_capture_ns),
                time_quality: first.time_quality,
            };
            if xor != crc {
                self.crc_errors += 1;
                sink.push_span(DerivedSpan {
                    id: format!("can.crc_err.{}", first.byte_offset),
                    track: "can.anomalies".to_owned(),
                    start_ns: first.host_capture_ns,
                    end_ns: last.host_capture_ns,
                    label: "CAN checksum error".to_owned(),
                    severity: SpanSeverity::Error,
                    time_quality: first.time_quality,
                    detail: format!(
                        "expected xor 0x{xor:02x}, got 0x{crc:02x} at byte_offset {}",
                        first.byte_offset
                    ),
                    evidence: vec![evidence],
                });
                i += 1;
                continue;
            }
            let can_id = u32::from_le_bytes([
                self.buf[i + 2].byte,
                self.buf[i + 3].byte,
                self.buf[i + 4].byte,
                self.buf[i + 5].byte,
            ]);
            let payload: Vec<u8> = self.buf[i + 7..i + 7 + usize::from(dlc)]
                .iter()
                .map(|sb| sb.byte)
                .collect();
            let torque_nm = if payload.len() >= 2 {
                let raw = i16::from_le_bytes([payload[0], payload[1]]);
                Some(f64::from(raw) * 0.01)
            } else {
                None
            };
            sink.push_waveform_point(
                "can.torque_nm",
                "CAN Torque",
                Some("Nm"),
                DerivedPoint {
                    t_ns: first.host_capture_ns,
                    value: torque_nm,
                    invalid: false,
                    tentative: false,
                    clock_epoch: first.clock_epoch,
                    time_quality: first.time_quality,
                    evidence: evidence.clone(),
                },
            );
            let payload_hex = payload
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            let mut cells = BTreeMap::new();
            cells.insert("canId".to_owned(), json!(format!("0x{can_id:03X}")));
            cells.insert("dlc".to_owned(), json!(dlc));
            cells.insert("payloadHex".to_owned(), json!(payload_hex));
            cells.insert("torqueNm".to_owned(), json!(torque_nm));
            sink.push_table_row(
                "can.frames",
                "Decoded CAN Frames",
                &["canId", "dlc", "payloadHex", "torqueNm"],
                DerivedTableRow {
                    t_ns: first.host_capture_ns,
                    clock_epoch: first.clock_epoch,
                    time_quality: first.time_quality,
                    cells,
                    evidence,
                },
            );
            self.frames_ok += 1;
            i += frame_len;
        }
        if i > 0 {
            self.buf.drain(0..i);
        }
    }
}

impl ReadOnlyOperator for CanFrameDecoder {
    fn manifest(&self) -> OperatorManifest {
        Self::manifest_for(self.channel)
    }

    fn process_batch(
        &mut self,
        events: &[OperatorInputEvent],
        sink: &mut DerivedSink,
    ) -> OperatorResult<()> {
        for ev in events {
            match ev {
                OperatorInputEvent::Bytes {
                    channel,
                    byte_offset,
                    host_capture_ns,
                    clock_epoch,
                    time_quality,
                    data_base64,
                    ..
                } if *channel == self.channel => {
                    let raw = BASE64.decode(data_base64).map_err(|e| {
                        OperatorError::ProtocolViolation {
                            operator_id: self.manifest().id,
                            detail: format!("invalid base64 payload: {e}"),
                        }
                    })?;
                    for (idx, &b) in raw.iter().enumerate() {
                        self.buf.push(StampedByte {
                            byte: b,
                            byte_offset: byte_offset.saturating_add(idx as u64),
                            host_capture_ns: *host_capture_ns,
                            clock_epoch: *clock_epoch,
                            time_quality: *time_quality,
                        });
                    }
                    self.drain_frames(sink);
                }
                OperatorInputEvent::Gap {
                    channel,
                    host_time_ns,
                    missed,
                    reason,
                    ..
                } if channel.is_none() || *channel == Some(self.channel) => {
                    self.buf.clear();
                    self.gaps_seen += 1;
                    let missed_str = missed
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "unknown".to_owned());
                    sink.push_span(DerivedSpan {
                        id: format!("can.gap.{host_time_ns}.{}", self.gaps_seen),
                        track: "can.anomalies".to_owned(),
                        start_ns: *host_time_ns,
                        end_ns: *host_time_ns,
                        label: "RTT byte gap".to_owned(),
                        severity: SpanSeverity::Warn,
                        time_quality: TimeQuality::HostCaptureOnly,
                        detail: format!(
                            "partial frame cleared on gap ({reason}, missed={missed_str})"
                        ),
                        evidence: Vec::new(),
                    });
                }
                OperatorInputEvent::Reset { .. }
                | OperatorInputEvent::ClockReanchor { .. }
                | OperatorInputEvent::BuildChanged { .. } => {
                    self.buf.clear();
                }
                OperatorInputEvent::End { .. } => {
                    self.buf.clear();
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn finish(&mut self, sink: &mut DerivedSink) -> OperatorResult<()> {
        self.buf.clear();
        let mut metrics = BTreeMap::new();
        metrics.insert("framesOk".to_owned(), json!(self.frames_ok));
        metrics.insert("crcErrors".to_owned(), json!(self.crc_errors));
        metrics.insert("gapsSeen".to_owned(), json!(self.gaps_seen));
        let note = if self.host_only_seen {
            "Input carries HostCaptureOnly timestamps; 2 ms CAN bus jitter claims are not supported."
        } else {
            "All frames carried target-synced timestamps."
        };
        sink.push_diagnostic(DiagnosticCard {
            id: "can.summary".to_owned(),
            title: "CAN Frame Decoder Summary".to_owned(),
            severity: if self.crc_errors > 0 {
                SpanSeverity::Warn
            } else {
                SpanSeverity::Info
            },
            t_ns: None,
            summary: format!(
                "Decoded {} valid CAN frames ({} checksum errors, {} gaps)",
                self.frames_ok, self.crc_errors, self.gaps_seen
            ),
            metrics,
            evidence: Vec::new(),
            note: note.to_owned(),
        });
        Ok(())
    }
}
