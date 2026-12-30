//! Release reference samples and decoded queries together in event-time order.
use super::live_op::LiveAlignConfig;
use haltd_operator::{
    asof_backward, AlignMatch, AlignQuery, DerivedOutput, DerivedPoint, DerivedSpan, DerivedTable,
    DerivedTableRow, DerivedWaveform, EvidenceRef, ReferenceSample, SpanSeverity,
};
use haltd_run::{
    Batch, BoundaryEvent, BoundaryKind, LiveWatermarkAligner, SamplePoint, SampleValue, SourceId,
    TimeQuality,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_REF_HISTORY: usize = 4096;
/// Minimum wall-clock silence before flushing idle queries (3x live poll cadence),
/// preventing normal poll jitter from prematurely advancing `last_emitted_t`.
const MIN_IDLE_FLUSH_WAIT: Duration = Duration::from_millis(60);
const REFERENCE: SourceId = SourceId(1);
const QUERY: SourceId = SourceId(2);

pub(super) struct LiveJoin {
    cfg: LiveAlignConfig,
    watermark: LiveWatermarkAligner,
    pending_ref: BTreeMap<i64, SamplePoint>,
    pending_queries: BTreeMap<i64, Vec<DerivedPoint>>,
    history: VecDeque<ReferenceSample>,
    boundaries: VecDeque<BoundaryEvent>,
    next_boundary_seq: u64,
    ref_unit: Option<String>,
    ref_quality: TimeQuality,
    last_input: Instant,
    waveform_name: String,
    anomaly_seq: usize,
}

impl LiveJoin {
    pub fn new(cfg: &LiveAlignConfig) -> Self {
        Self {
            cfg: cfg.clone(),
            watermark: LiveWatermarkAligner::new(vec![REFERENCE, QUERY], cfg.watermark_ns, false),
            pending_ref: BTreeMap::new(),
            pending_queries: BTreeMap::new(),
            history: VecDeque::new(),
            boundaries: VecDeque::new(),
            next_boundary_seq: 1,
            ref_unit: None,
            ref_quality: TimeQuality::HostCaptureOnly,
            last_input: Instant::now(),
            waveform_name: String::new(),
            anomaly_seq: 0,
        }
    }

    pub fn set_reference_meta(&mut self, unit: Option<String>, quality: TimeQuality) {
        self.ref_unit = unit;
        self.ref_quality = quality;
    }

    pub fn note_gap(&mut self, host_time_ns: i64, missed_samples: Option<u64>, reason: String) {
        let seq = self.next_boundary_seq;
        self.next_boundary_seq = self.next_boundary_seq.saturating_add(1);
        self.boundaries.push_back(BoundaryEvent {
            seq,
            host_time_ns,
            kind: BoundaryKind::Gap {
                source_id: Some(REFERENCE),
                missed_samples,
                reason,
            },
        });
        while self.boundaries.len() > MAX_REF_HISTORY {
            self.boundaries.pop_front();
        }
    }

    pub fn reference(&mut self, points: Vec<SamplePoint>) {
        if points.is_empty() {
            return;
        }
        self.last_input = Instant::now();
        for &p in &points {
            self.pending_ref.insert(p.host_capture_ns, p);
        }
        self.watermark.push_batch(&Batch {
            source_id: REFERENCE,
            schema_rev: 1,
            samples: points,
        });
    }

    pub fn note_input_activity(&mut self) {
        self.last_input = Instant::now();
    }

    fn idle_flush_wait(&self) -> Duration {
        Duration::from_nanos(self.cfg.watermark_ns.max(0) as u64).max(MIN_IDLE_FLUSH_WAIT)
    }

    fn idle_due_at(&self, now: Instant) -> bool {
        !self.pending_queries.is_empty()
            && now.saturating_duration_since(self.last_input) >= self.idle_flush_wait()
    }

    pub fn idle_due(&self) -> bool {
        self.idle_due_at(Instant::now())
    }

    /// Returns rejected late points and whether queue pressure forced an early flush.
    pub fn process(&mut self, out: &mut DerivedOutput, finish: bool) -> (u64, bool) {
        self.process_at(out, finish, Instant::now())
    }

    fn process_at(&mut self, out: &mut DerivedOutput, finish: bool, now: Instant) -> (u64, bool) {
        if let Some(wf) = out
            .waveforms
            .iter()
            .find(|w| w.id == self.cfg.decoded_waveform_id && !w.points.is_empty())
        {
            self.last_input = now;
            self.waveform_name.clone_from(&wf.name);
            let mut samples = Vec::with_capacity(wf.points.len());
            for p in &wf.points {
                self.pending_queries
                    .entry(p.t_ns)
                    .or_default()
                    .push(p.clone());
                samples.push(SamplePoint {
                    source_seq: p.evidence.source_seq.unwrap_or(0),
                    host_capture_ns: p.t_ns,
                    raw_tick: None,
                    value: SampleValue::Missing,
                });
            }
            self.watermark.push_batch(&Batch {
                source_id: QUERY,
                schema_rev: 1,
                samples,
            });
        }
        let late = self.watermark.take_late_events();
        for ev in &late {
            if ev.source_id == REFERENCE {
                self.pending_ref.remove(&ev.event_t_ns);
            } else {
                self.pending_queries.remove(&ev.event_t_ns);
            }
        }
        let pressure = self.watermark.pending_len() > MAX_REF_HISTORY * 2;
        let rows = if finish || pressure {
            self.watermark.drain(true)
        } else if self.idle_due_at(now) {
            // Only flush up to the latest waiting query so future buffered reference
            // samples do not unnecessarily advance `last_emitted_t`.
            let max_q = self
                .pending_queries
                .keys()
                .next_back()
                .copied()
                .unwrap_or(i64::MIN);
            let wm_cutoff = self.watermark.watermark_cutoff().unwrap_or(i64::MIN);
            self.watermark.drain_up_to(max_q.max(wm_cutoff))
        } else {
            self.watermark.drain(false)
        };
        let mut ready = Vec::new();
        for row in rows {
            if let Some(point) = self.pending_ref.remove(&row.t_ns) {
                self.history.push_back(ReferenceSample {
                    point,
                    clock_epoch: 0,
                });
            }
            if let Some(mut queries) = self.pending_queries.remove(&row.t_ns) {
                ready.append(&mut queries);
            }
        }
        if !ready.is_empty() {
            let bounds: Vec<BoundaryEvent> = self.boundaries.iter().cloned().collect();
            apply_live_alignment(
                out,
                &self.cfg,
                &self.history,
                &bounds,
                self.ref_unit.as_deref(),
                self.ref_quality,
                &mut self.anomaly_seq,
                &self.waveform_name,
                &ready,
            );
        }
        while self.history.len() > MAX_REF_HISTORY {
            self.history.pop_front();
        }
        if let Some(oldest) = self.history.front() {
            while self
                .boundaries
                .front()
                .is_some_and(|b| b.host_time_ns < oldest.point.host_capture_ns)
            {
                self.boundaries.pop_front();
            }
        }
        if pressure {
            out.warnings
                .push("Watermark buffer full, emitted tentative alignment".into());
        }
        (late.len() as u64, pressure)
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_live_alignment(
    out: &mut DerivedOutput,
    cfg: &LiveAlignConfig,
    ref_history: &VecDeque<ReferenceSample>,
    boundaries: &[BoundaryEvent],
    ref_unit: Option<&str>,
    ref_quality: TimeQuality,
    anomaly_seq: &mut usize,
    waveform_name: &str,
    points: &[DerivedPoint],
) {
    let queries: Vec<AlignQuery> = points
        .iter()
        .map(|p| AlignQuery {
            t_ns: p.t_ns,
            clock_epoch: p.clock_epoch,
            time_quality: p.time_quality,
        })
        .collect();
    let ref_slice: Vec<ReferenceSample> = ref_history.iter().copied().collect();
    let matches = asof_backward(
        &queries,
        &ref_slice,
        boundaries,
        Some(REFERENCE),
        cfg.tolerance_ns,
    );

    let mut aligned_pts = Vec::with_capacity(points.len());
    let mut rows = Vec::with_capacity(points.len());
    for (pt, m) in points.iter().zip(matches) {
        let mut cells = BTreeMap::new();
        cells.insert("decodedValue".to_owned(), json!(pt.value));
        cells.insert("refSignal".to_owned(), json!(&cfg.reference_signal));
        let ref_val = match m {
            AlignMatch::Matched { value, skew_ns, .. } => {
                cells.insert("refValue".to_owned(), json!(value));
                cells.insert("skewNs".to_owned(), json!(skew_ns));
                cells.insert("alignStatus".to_owned(), json!("matched"));
                Some(value)
            }
            AlignMatch::Interpolated { value, gap_ns, .. } => {
                cells.insert("refValue".to_owned(), json!(value));
                cells.insert("skewNs".to_owned(), json!(gap_ns));
                cells.insert("alignStatus".to_owned(), json!("interpolated"));
                Some(value)
            }
            AlignMatch::Missing { reason } => {
                cells.insert("refValue".to_owned(), Value::Null);
                cells.insert("alignStatus".to_owned(), json!(reason));
                None
            }
        };
        aligned_pts.push(DerivedPoint {
            t_ns: pt.t_ns,
            value: ref_val,
            invalid: false,
            tentative: pt.tentative,
            clock_epoch: pt.clock_epoch,
            time_quality: pt.time_quality,
            evidence: pt.evidence.clone(),
        });
        rows.push(DerivedTableRow {
            t_ns: pt.t_ns,
            clock_epoch: pt.clock_epoch,
            time_quality: pt.time_quality,
            cells,
            evidence: pt.evidence.clone(),
        });
        if let Some(v) = ref_val.filter(|v| v.abs() >= cfg.anomaly_threshold) {
            *anomaly_seq += 1;
            out.spans.push(DerivedSpan {
                id: format!("live.anomaly.{anomaly_seq}"),
                track: "live.anomalies".to_owned(),
                start_ns: pt.t_ns,
                end_ns: pt.t_ns,
                label: format!("{} over threshold (live)", cfg.reference_signal),
                severity: SpanSeverity::Error,
                time_quality: pt.time_quality,
                detail: format!("live aligned value {v:.3} >= {:.3}", cfg.anomaly_threshold),
                evidence: vec![EvidenceRef {
                    host_capture_ns: Some(pt.t_ns),
                    time_quality: pt.time_quality,
                    ..EvidenceRef::default()
                }],
            });
        }
    }
    out.waveforms.push(DerivedWaveform {
        id: format!(
            "aligned.{}.at.{}",
            cfg.reference_signal, cfg.decoded_waveform_id
        ),
        name: format!("{} aligned at {}", cfg.reference_signal, waveform_name),
        unit: ref_unit.map(str::to_owned),
        time_quality: ref_quality,
        points: aligned_pts,
    });
    out.tables.push(DerivedTable {
        id: format!("join.{}.{}", cfg.decoded_waveform_id, cfg.reference_signal),
        name: format!(
            "Live joined {} with {}",
            waveform_name, cfg.reference_signal
        ),
        columns: vec![
            "decodedValue".to_owned(),
            "refSignal".to_owned(),
            "refValue".to_owned(),
            "alignStatus".to_owned(),
            "skewNs".to_owned(),
        ],
        rows,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_waits_for_reference_inside_watermark() {
        let mut join = LiveJoin::new(&LiveAlignConfig {
            reference_signal: "iq".into(),
            decoded_waveform_id: "torque".into(),
            tolerance_ns: 10,
            watermark_ns: 1_000_000_000,
            anomaly_threshold: 15.,
        });
        let mut out: DerivedOutput = serde_json::from_value(json!({
            "schemaVersion":1,"operatorId":"test","operatorVersion":"1","runId":"live",
            "inputDigest":"","cacheKey":"","waveforms":[{
                "id":"torque","name":"Torque","timeQuality":{"kind":"hostCaptureOnly"},
                "points":[{"tNs":100,"value":1.0,"timeQuality":{"kind":"hostCaptureOnly"}}]
            }]
        }))
        .unwrap();
        join.process(&mut out, false);
        assert!(out.tables.is_empty());
        out.waveforms.clear();
        let point = |host_capture_ns, value| SamplePoint {
            source_seq: 1,
            host_capture_ns,
            raw_tick: None,
            value: SampleValue::Value(value),
        };
        join.reference(vec![point(99, 17.), point(1_000_000_101, 5.)]);
        join.process(&mut out, false);
        assert_eq!(out.tables[0].rows[0].cells["refValue"], 17.);
        assert_eq!(out.spans.len(), 1);
        join.reference(vec![point(98, 2.)]);
        assert_eq!(join.process(&mut out, false), (1, false));
        assert_eq!(out.spans.len(), 1);
    }

    #[test]
    fn gap_boundary_fences_asof_match_and_preserves_reference_metadata() {
        let quality = TimeQuality::TargetSynced {
            estimated_error_ns: 25_000,
        };
        let mut join = LiveJoin::new(&LiveAlignConfig {
            reference_signal: "iq".into(),
            decoded_waveform_id: "torque".into(),
            tolerance_ns: 100,
            watermark_ns: 50,
            anomaly_threshold: 15.,
        });
        join.set_reference_meta(Some("A".into()), quality);
        join.reference(vec![SamplePoint {
            source_seq: 1,
            host_capture_ns: 100,
            raw_tick: None,
            value: SampleValue::Value(18.0),
        }]);
        join.note_gap(110, Some(3), "reference gap".into());
        let mut out: DerivedOutput = serde_json::from_value(json!({
            "schemaVersion":1,"operatorId":"test","operatorVersion":"1","runId":"live",
            "inputDigest":"","cacheKey":"","waveforms":[{
                "id":"torque","name":"Torque","timeQuality":{"kind":"hostCaptureOnly"},
                "points":[{"tNs":120,"value":2.0,"timeQuality":{"kind":"hostCaptureOnly"}}]
            }]
        }))
        .unwrap();
        join.process(&mut out, true);
        let aligned = out
            .waveforms
            .iter()
            .find(|w| w.id == "aligned.iq.at.torque")
            .unwrap();
        assert_eq!(aligned.unit.as_deref(), Some("A"));
        assert_eq!(aligned.time_quality, quality);
        assert_eq!(aligned.points[0].value, None);
        assert_eq!(
            out.tables[0].rows[0].cells["alignStatus"],
            json!("crossedBoundary")
        );
    }

    #[test]
    fn idle_flush_waits_for_queries_and_preserves_future_reference_samples() {
        let mut join = LiveJoin::new(&LiveAlignConfig {
            reference_signal: "iq".into(),
            decoded_waveform_id: "torque".into(),
            tolerance_ns: 5_000_000,
            watermark_ns: 20_000_000,
            anomaly_threshold: 15.0,
        });
        let ref_pt = |t_ns, value| SamplePoint {
            source_seq: 1,
            host_capture_ns: t_ns,
            raw_tick: None,
            value: SampleValue::Value(value),
        };
        let empty_out = || -> DerivedOutput {
            serde_json::from_value(json!({
                "schemaVersion":1,"operatorId":"test","operatorVersion":"1","runId":"live",
                "inputDigest":"","cacheKey":""
            }))
            .unwrap()
        };
        let query_out = |t_ns, value| -> DerivedOutput {
            serde_json::from_value(json!({
                "schemaVersion":1,"operatorId":"test","operatorVersion":"1","runId":"live",
                "inputDigest":"","cacheKey":"","waveforms":[{
                    "id":"torque","name":"Torque","timeQuality":{"kind":"hostCaptureOnly"},
                    "points":[{"tNs":t_ns,"value":value,"timeQuality":{"kind":"hostCaptureOnly"}}]
                }]
            }))
            .unwrap()
        };

        // Reference samples up to 30ms arrive with no queries yet.
        join.reference(vec![
            ref_pt(10_000_000, 4.0),
            ref_pt(20_000_000, 18.5),
            ref_pt(30_000_000, 6.0),
        ]);
        let t0 = join.last_input;
        assert_eq!(join.process_at(&mut empty_out(), false, t0), (0, false));
        // Even long after watermark_ns, reference-only buffer must not idle-flush
        // (doing so would advance last_emitted_t to 30ms and falsely reject 11ms/21ms queries).
        let later = t0 + Duration::from_secs(1);
        assert!(!join.idle_due_at(later));
        assert_eq!(join.process_at(&mut empty_out(), false, later), (0, false));

        // First query at 11ms arrives within watermark (10ms was emitted by 30-20=10ms).
        let mut q1 = query_out(11_000_000, 2.5);
        assert_eq!(join.process_at(&mut q1, false, later), (0, false));
        assert!(q1.tables.is_empty());

        // Idle flush after MIN_IDLE_FLUSH_WAIT drains only up to 11ms, NOT 30ms.
        let after_idle = later + Duration::from_millis(80);
        assert!(join.idle_due_at(after_idle));
        let mut flushed1 = empty_out();
        assert_eq!(
            join.process_at(&mut flushed1, false, after_idle),
            (0, false)
        );
        assert_eq!(flushed1.tables[0].rows[0].cells["refValue"], json!(4.0));

        // Second query at 21ms still arrives cleanly without being rejected as late.
        let mut q2 = query_out(21_000_000, 3.5);
        assert_eq!(join.process_at(&mut q2, false, after_idle), (0, false));
        let mut flushed2 = empty_out();
        assert_eq!(
            join.process_at(&mut flushed2, false, after_idle + Duration::from_millis(80)),
            (0, false)
        );
        assert_eq!(flushed2.tables[0].rows[0].cells["refValue"], json!(18.5));
        assert_eq!(flushed2.spans.len(), 1);
    }
}
