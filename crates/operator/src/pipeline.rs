//! Static M3 analysis pipeline: `Bytes -> Decoded Frame -> AsOf align with iq -> Span`.
//!
//! Runs any read-only decoder operator (built-in Rust OR external Python subprocess),
//! validates units and clock metadata, aligns decoded frames against a reference scalar
//! signal (e.g. `iq`) using bounded backward AsOf or bounded linear interpolation, and
//! emits generic derived waveforms, joined tables, anomaly spans, and diagnostics.

use std::collections::BTreeMap;
use std::path::Path;

use haltd_run::{OpenedRun, TimeQuality};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::asof::{align_linear_bounded, asof_backward, AlignMatch, AlignQuery, ReferenceSample};
use crate::cache::SidecarCache;
use crate::extract::{infer_epoch, ExtractOptions};
use crate::host::{run_operator, ExecutionLimits, OperatorExecution, RunOperatorRequest};
use crate::schema::{
    DerivedOutput, DerivedPoint, DerivedSpan, DerivedTable, DerivedTableRow, DerivedWaveform,
    DiagnosticCard, EvidenceRef, OperatorManifest, OperatorResult, SpanSeverity,
};

/// Alignment mode used in the static M3 join stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PipelineAlignMode {
    BackwardAsOf,
    BoundedLinear,
}

/// Configuration for the static `Bytes -> Frame -> AsOf align -> Span` pipeline.
#[derive(Clone, Debug)]
pub struct StaticPipelineConfig<'a> {
    pub decoder_manifest: &'a OperatorManifest,
    pub decoder_manifest_dir: Option<&'a Path>,
    pub decoder_config: Value,
    pub decoded_waveform_id: String,
    pub reference_signal: String,
    pub align_mode: PipelineAlignMode,
    pub tolerance_ns: i64,
    pub anomaly_ref_threshold: f64,
    pub extract: ExtractOptions,
    pub limits: ExecutionLimits,
    pub cache: Option<&'a SidecarCache>,
}

/// Combined outcome of running the static M3 pipeline.
#[derive(Clone, Debug)]
pub struct StaticPipelineResult {
    pub decoder_exec: OperatorExecution,
    pub output: DerivedOutput,
    pub aligned_count: usize,
    pub missing_count: usize,
    pub anomaly_spans: usize,
}

/// Execute `Bytes -> Frame -> AsOf(reference_signal) -> Span` strictly read-only.
pub fn run_static_pipeline(
    run: &OpenedRun,
    cfg: &StaticPipelineConfig<'_>,
) -> OperatorResult<StaticPipelineResult> {
    let mut req = RunOperatorRequest::new(cfg.decoder_manifest);
    req.manifest_dir = cfg.decoder_manifest_dir;
    req.config = cfg.decoder_config.clone();
    req.extract = cfg.extract.clone();
    req.limits = cfg.limits.clone();
    req.cache = cfg.cache;

    let decoder_exec = run_operator(run, &req)?;
    let mut output = decoder_exec.output.clone();

    let Some(decoded_wf) = output
        .waveforms
        .iter()
        .find(|w| w.id == cfg.decoded_waveform_id)
        .cloned()
    else {
        output.warnings.push(format!(
            "decoded waveform {:?} not produced by operator {:?}",
            cfg.decoded_waveform_id, cfg.decoder_manifest.id
        ));
        return Ok(StaticPipelineResult {
            decoder_exec,
            output,
            aligned_count: 0,
            missing_count: 0,
            anomaly_spans: 0,
        });
    };

    let Some(ref_src) = run
        .sources()
        .iter()
        .find(|s| s.name == cfg.reference_signal)
    else {
        output.warnings.push(format!(
            "reference signal {:?} not present in run {}",
            cfg.reference_signal,
            run.summary().run_id
        ));
        return Ok(StaticPipelineResult {
            decoder_exec,
            output,
            aligned_count: 0,
            missing_count: decoded_wf.points.len(),
            anomaly_spans: 0,
        });
    };

    let clock_segments = run.clock_segments();
    let mut ref_samples = Vec::new();
    for batch in run.batches() {
        if batch.source_id != ref_src.id {
            continue;
        }
        for pt in batch.samples {
            ref_samples.push(ReferenceSample {
                point: pt,
                clock_epoch: infer_epoch(clock_segments, pt.host_capture_ns),
            });
        }
    }

    let queries: Vec<AlignQuery> = decoded_wf
        .points
        .iter()
        .map(|p| AlignQuery {
            t_ns: p.t_ns,
            clock_epoch: p.clock_epoch,
            time_quality: p.time_quality,
        })
        .collect();
    let boundaries = run.boundaries();
    let matches = match cfg.align_mode {
        PipelineAlignMode::BackwardAsOf => asof_backward(
            &queries,
            &ref_samples,
            &boundaries,
            Some(ref_src.id),
            cfg.tolerance_ns,
        ),
        PipelineAlignMode::BoundedLinear => align_linear_bounded(
            &queries,
            &ref_samples,
            &boundaries,
            Some(ref_src.id),
            cfg.tolerance_ns,
        ),
    };

    let mut aligned_points = Vec::with_capacity(decoded_wf.points.len());
    let mut join_rows = Vec::with_capacity(decoded_wf.points.len());
    let mut aligned_count = 0usize;
    let mut missing_count = 0usize;
    let mut anomaly_spans = 0usize;
    let mut active_span: Option<(i64, i64, f64, Vec<EvidenceRef>)> = None;

    for (pt, m) in decoded_wf.points.iter().zip(matches.iter()) {
        let mut cells = BTreeMap::new();
        cells.insert("decodedValue".to_owned(), json!(pt.value));
        cells.insert("refSignal".to_owned(), json!(&cfg.reference_signal));
        cells.insert("refUnit".to_owned(), json!(&ref_src.unit));

        let ref_val = match *m {
            AlignMatch::Matched {
                value,
                ref_t_ns,
                skew_ns,
                ..
            } => {
                aligned_count += 1;
                cells.insert("refValue".to_owned(), json!(value));
                cells.insert("skewNs".to_owned(), json!(skew_ns));
                cells.insert("alignStatus".to_owned(), json!("matched"));
                cells.insert("refTimeNs".to_owned(), json!(ref_t_ns));
                Some(value)
            }
            AlignMatch::Interpolated { value, gap_ns, .. } => {
                aligned_count += 1;
                cells.insert("refValue".to_owned(), json!(value));
                cells.insert("skewNs".to_owned(), json!(gap_ns));
                cells.insert("alignStatus".to_owned(), json!("interpolated"));
                Some(value)
            }
            AlignMatch::Missing { reason } => {
                missing_count += 1;
                cells.insert("refValue".to_owned(), Value::Null);
                cells.insert("alignStatus".to_owned(), json!(reason));
                None
            }
        };

        let combined_quality = worst_time_quality(pt.time_quality, ref_src.time_quality);
        aligned_points.push(DerivedPoint {
            t_ns: pt.t_ns,
            value: ref_val,
            invalid: false,
            tentative: false,
            clock_epoch: pt.clock_epoch,
            time_quality: combined_quality,
            evidence: pt.evidence.clone(),
        });
        join_rows.push(DerivedTableRow {
            t_ns: pt.t_ns,
            clock_epoch: pt.clock_epoch,
            time_quality: combined_quality,
            cells,
            evidence: pt.evidence.clone(),
        });

        let exceeded = ref_val.is_some_and(|v| v.abs() >= cfg.anomaly_ref_threshold);
        if exceeded {
            let v = ref_val.unwrap_or(0.0);
            match &mut active_span {
                Some((_, end_ns, peak, evs)) => {
                    *end_ns = pt.t_ns;
                    if v.abs() > peak.abs() {
                        *peak = v;
                    }
                    evs.push(pt.evidence.clone());
                }
                None => {
                    active_span = Some((pt.t_ns, pt.t_ns, v, vec![pt.evidence.clone()]));
                }
            }
        } else if let Some((start_ns, end_ns, peak, evs)) = active_span.take() {
            anomaly_spans += 1;
            output.spans.push(build_anomaly_span(AnomalySpanInput {
                idx: anomaly_spans,
                ref_signal: &cfg.reference_signal,
                unit: ref_src.unit.as_deref(),
                start_ns,
                end_ns,
                peak,
                threshold: cfg.anomaly_ref_threshold,
                time_quality: combined_quality,
                evidence: evs,
            }));
        }
    }

    if let Some((start_ns, end_ns, peak, evs)) = active_span.take() {
        anomaly_spans += 1;
        let combined_quality = worst_time_quality(decoded_wf.time_quality, ref_src.time_quality);
        output.spans.push(build_anomaly_span(AnomalySpanInput {
            idx: anomaly_spans,
            ref_signal: &cfg.reference_signal,
            unit: ref_src.unit.as_deref(),
            start_ns,
            end_ns,
            peak,
            threshold: cfg.anomaly_ref_threshold,
            time_quality: combined_quality,
            evidence: evs,
        }));
    }

    output.waveforms.push(DerivedWaveform {
        id: format!(
            "aligned.{}.at.{}",
            cfg.reference_signal, cfg.decoded_waveform_id
        ),
        name: format!("{} aligned at {}", cfg.reference_signal, decoded_wf.name),
        unit: ref_src.unit.clone(),
        time_quality: worst_time_quality(decoded_wf.time_quality, ref_src.time_quality),
        points: aligned_points,
    });
    output.tables.push(DerivedTable {
        id: format!("join.{}.{}", cfg.decoded_waveform_id, cfg.reference_signal),
        name: format!("Joined {} with {}", decoded_wf.name, cfg.reference_signal),
        columns: vec![
            "decodedValue".to_owned(),
            "refSignal".to_owned(),
            "refValue".to_owned(),
            "refUnit".to_owned(),
            "alignStatus".to_owned(),
            "skewNs".to_owned(),
        ],
        rows: join_rows,
    });

    let mut metrics = BTreeMap::new();
    metrics.insert("alignedCount".to_owned(), json!(aligned_count));
    metrics.insert("missingCount".to_owned(), json!(missing_count));
    metrics.insert("anomalySpans".to_owned(), json!(anomaly_spans));
    metrics.insert("toleranceNs".to_owned(), json!(cfg.tolerance_ns));
    output.diagnostics.push(DiagnosticCard {
        id: "pipeline.asof.summary".to_owned(),
        title: "Static Pipeline Alignment Summary".to_owned(),
        severity: if anomaly_spans > 0 {
            SpanSeverity::Warn
        } else {
            SpanSeverity::Info
        },
        t_ns: None,
        summary: format!(
            "Aligned {aligned_count} frames with {} ({missing_count} unmatched, {anomaly_spans} anomaly spans)",
            cfg.reference_signal
        ),
        metrics,
        evidence: Vec::new(),
        note: "Derived join respects clock epochs and discontinuities; correlation is not causation."
            .to_owned(),
    });

    output.spans.sort_by(|a, b| {
        (a.start_ns, a.end_ns, &a.track, &a.id).cmp(&(b.start_ns, b.end_ns, &b.track, &b.id))
    });
    output
        .diagnostics
        .sort_by(|a, b| (a.t_ns, &a.id).cmp(&(b.t_ns, &b.id)));

    Ok(StaticPipelineResult {
        decoder_exec,
        output,
        aligned_count,
        missing_count,
        anomaly_spans,
    })
}

struct AnomalySpanInput<'a> {
    idx: usize,
    ref_signal: &'a str,
    unit: Option<&'a str>,
    start_ns: i64,
    end_ns: i64,
    peak: f64,
    threshold: f64,
    time_quality: TimeQuality,
    evidence: Vec<EvidenceRef>,
}

fn build_anomaly_span(input: AnomalySpanInput<'_>) -> DerivedSpan {
    let unit_str = input.unit.unwrap_or("");
    DerivedSpan {
        id: format!("pipeline.anomaly.{}", input.idx),
        track: "pipeline.anomalies".to_owned(),
        start_ns: input.start_ns,
        end_ns: input.end_ns,
        label: format!("{} over threshold", input.ref_signal),
        severity: SpanSeverity::Error,
        time_quality: input.time_quality,
        detail: format!(
            "aligned {} peaked at {:.3}{unit_str} (threshold >= {:.3}{unit_str})",
            input.ref_signal, input.peak, input.threshold
        ),
        evidence: input.evidence,
    }
}

fn worst_time_quality(a: TimeQuality, b: TimeQuality) -> TimeQuality {
    match (a, b) {
        (TimeQuality::Unknown, _) | (_, TimeQuality::Unknown) => TimeQuality::Unknown,
        (TimeQuality::HostCaptureOnly, _) | (_, TimeQuality::HostCaptureOnly) => {
            TimeQuality::HostCaptureOnly
        }
        (
            TimeQuality::TargetSynced {
                estimated_error_ns: ea,
            },
            TimeQuality::TargetSynced {
                estimated_error_ns: eb,
            },
        ) => TimeQuality::TargetSynced {
            estimated_error_ns: ea.saturating_add(eb),
        },
    }
}
