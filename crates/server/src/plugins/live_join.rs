//! Release reference samples and decoded queries together in event-time order.
use super::live_op::LiveAlignConfig;
use haltd_operator::{
    asof_backward, AlignMatch, AlignQuery, DerivedOutput, DerivedPoint, DerivedSpan, DerivedTable,
    DerivedTableRow, DerivedWaveform, EvidenceRef, ReferenceSample, SpanSeverity,
};
use haltd_run::{Batch, LiveWatermarkAligner, SamplePoint, SampleValue, SourceId, TimeQuality};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_REF_HISTORY: usize = 4096;
const REFERENCE: SourceId = SourceId(1);
const QUERY: SourceId = SourceId(2);

pub(super) struct LiveJoin {
    cfg: LiveAlignConfig,
    watermark: LiveWatermarkAligner,
    pending_ref: BTreeMap<i64, SamplePoint>,
    pending_queries: BTreeMap<i64, Vec<DerivedPoint>>,
    history: VecDeque<ReferenceSample>,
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
            last_input: Instant::now(),
            waveform_name: String::new(),
            anomaly_seq: 0,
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

    pub fn idle_due(&self) -> bool {
        self.watermark.pending_len() > 0
            && self.last_input.elapsed()
                >= Duration::from_nanos(self.cfg.watermark_ns.max(0) as u64)
    }

    /// Returns rejected late points and whether queue pressure forced an early flush.
    pub fn process(&mut self, out: &mut DerivedOutput, finish: bool) -> (u64, bool) {
        if let Some(wf) = out
            .waveforms
            .iter()
            .find(|w| w.id == self.cfg.decoded_waveform_id && !w.points.is_empty())
        {
            self.last_input = Instant::now();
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
        let mut ready = Vec::new();
        for row in self.watermark.drain(finish || pressure || self.idle_due()) {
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
            apply_live_alignment(
                out,
                &self.cfg,
                &self.history,
                &mut self.anomaly_seq,
                &self.waveform_name,
                &ready,
            );
        }
        while self.history.len() > MAX_REF_HISTORY {
            self.history.pop_front();
        }
        if pressure {
            out.warnings
                .push("Watermark buffer full, emitted tentative alignment".into());
        }
        (late.len() as u64, pressure)
    }
}

fn apply_live_alignment(
    out: &mut DerivedOutput,
    cfg: &LiveAlignConfig,
    ref_history: &VecDeque<ReferenceSample>,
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
        &[],
        Some(SourceId(1)),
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
        unit: None,
        time_quality: TimeQuality::HostCaptureOnly,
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
}
