//! Offline signal analysis, read-only operators, and anchored multi-run diff CLI
//! (`haltd analyze fft|operator|diff|fixture`), sharing `crates/analysis` and
//! `crates/operator` with the daemon (SSOT, zero hardware needed).

use std::path::{Path, PathBuf};
use std::time::Duration;

use analysis::{
    compute_spectrum, SpectrumOptions, WindowKind, FLAG_GAP_TRUNCATED, FLAG_JITTER_WARNING,
    MAX_RAW_FFT_SAMPLES,
};
use clap::Subcommand;
use haltd_operator::{
    compare_runs, generate_offline_fixtures, run_operator, run_static_pipeline, AnchorBoundaryKind,
    CanFrameDecoder, DiffAnchor, DiffRequest, DiffStatus, ExecutionLimits, ExtractOptions,
    OperatorManifest, PipelineAlignMode, RunOperatorRequest, SidecarCache, StaticPipelineConfig,
    SyncU16FrameDecoder,
};
use haltd_run::{OpenedRun, SampleValue};
use serde_json::{json, Value};
use tsdb::{ReplayStore, TimelineView};

use crate::cli_error::CliError;
use crate::commands::export_cmd::resolve_v3_run_dir;

#[derive(Subcommand)]
pub(crate) enum AnalyzeCommand {
    /// Compute single-sided FFT spectrum, fundamental frequency, harmonics, and THD for a recording.
    Fft {
        /// Path to an HLREC v2 recording directory or standalone `.hlrec` file.
        recording: PathBuf,
        /// Series name (defaults to the first series in the recording).
        #[arg(long)]
        series: Option<String>,
        /// Window start offset in seconds from recording start.
        #[arg(long)]
        t0: Option<f64>,
        /// Window end offset in seconds from recording start.
        #[arg(long)]
        t1: Option<f64>,
        /// Power-of-two FFT size (64..=65536; auto-selected when omitted).
        #[arg(long)]
        n: Option<usize>,
        /// Window function (`hann`, `flattop`, `blackman-harris`, `rect`).
        #[arg(long, default_value = "hann")]
        window: String,
        /// Disable 50%-overlap Welch averaging (compute a single FFT frame).
        #[arg(long)]
        no_average: bool,
        /// Include raw magnitude bins in `--json` output.
        #[arg(long)]
        include_bins: bool,
    },
    /// Execute a read-only offline operator (manifest JSON or builtin ID) on an HLREC v3 run.
    Operator {
        /// Path to an offline HLREC v3 run directory (read-only; never modified).
        run_dir: PathBuf,
        /// Operator manifest JSON path, or builtin name (`builtin:can_frame_decoder`, `builtin:sync_u16_decoder`).
        #[arg(long)]
        operator: String,
        /// Optional JSON object passed as operator config.
        #[arg(long, default_value = "{}")]
        config: String,
        /// Optional sidecar derived cache directory (evictable; never writes inside run_dir).
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Chunk size for input events and RTT byte slices (e.g. 1, 7, 4096).
        #[arg(long, default_value_t = 4096)]
        batch_size: usize,
        /// Subprocess timeout in milliseconds.
        #[arg(long, default_value_t = 10_000)]
        timeout_ms: u64,
        /// Optional decoded waveform ID to align with `--align-signal` in static pipeline mode.
        #[arg(long)]
        decoded_waveform: Option<String>,
        /// Optional reference scalar signal (e.g. `iq`) for bounded backward AsOf join.
        #[arg(long)]
        align_signal: Option<String>,
        /// Maximum backward AsOf tolerance in milliseconds.
        #[arg(long, default_value_t = 2.0)]
        tolerance_ms: f64,
        /// Anomaly threshold on the aligned reference signal.
        #[arg(long, default_value_t = 10.0)]
        threshold: f64,
    },
    /// Compare two HLREC v3 runs around an explicit common anchor (never raw wall clock).
    Diff {
        /// Left (baseline) HLREC v3 run directory.
        left_run: PathBuf,
        /// Right (candidate) HLREC v3 run directory.
        right_run: PathBuf,
        /// Anchor kind: `fault`, `reset`, `stop`, `threshold`.
        #[arg(long, default_value = "fault")]
        anchor: String,
        /// Optional exception number when `--anchor fault`.
        #[arg(long)]
        exception: Option<u32>,
        /// Anchor signal name when `--anchor threshold`.
        #[arg(long)]
        anchor_signal: Option<String>,
        /// Threshold value when `--anchor threshold`.
        #[arg(long)]
        anchor_threshold: Option<f64>,
        /// Optional signal name(s) to compare (empty = all shared signals).
        #[arg(long)]
        signal: Vec<String>,
        /// Relative-time AsOf tolerance in milliseconds.
        #[arg(long, default_value_t = 2.0)]
        tolerance_ms: f64,
        /// Optional required maximum timing error budget in milliseconds (e.g. 2.0).
        #[arg(long)]
        max_error_ms: Option<f64>,
    },
    /// Generate deterministic offline HLREC v3 fixture runs (`run_fw_a`, `run_fw_b`) for testing.
    Fixture {
        /// Output directory where synthetic runs will be created.
        out_dir: PathBuf,
    },
}

pub(crate) fn run_analyze(action: &AnalyzeCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        AnalyzeCommand::Fft { .. } => run_fft(action, json_out),
        AnalyzeCommand::Operator { .. } => run_operator_cli(action, json_out),
        AnalyzeCommand::Diff { .. } => run_diff_cli(action, json_out),
        AnalyzeCommand::Fixture { out_dir } => {
            let fixtures = generate_offline_fixtures(out_dir)
                .map_err(|e| CliError::target(format!("fixture generation failed: {e}")))?;
            if json_out {
                println!(
                    "{}",
                    json!({
                        "ok": true,
                        "runADir": fixtures.run_a_dir,
                        "runBDir": fixtures.run_b_dir,
                    })
                );
            } else {
                println!("Generated offline HLREC v3 fixtures:");
                println!("  run_a: {}", fixtures.run_a_dir.display());
                println!("  run_b: {}", fixtures.run_b_dir.display());
            }
            Ok(())
        }
    }
}

fn load_manifest_or_builtin(
    spec: &str,
    config: &Value,
) -> Result<(OperatorManifest, Option<PathBuf>), CliError> {
    if let Some(name) = spec.strip_prefix("builtin:") {
        let ch = config["channel"].as_u64();
        let manifest = match name {
            "can_frame_decoder" => CanFrameDecoder::manifest_for(ch.unwrap_or(2) as u32),
            "sync_u16_decoder" => SyncU16FrameDecoder::manifest_for(ch.unwrap_or(3) as u32),
            other => {
                return Err(CliError::usage(format!(
                    "unknown builtin operator {other:?}"
                )))
            }
        };
        return Ok((manifest, None));
    }
    let path = PathBuf::from(spec);
    let manifest = OperatorManifest::load(&path)
        .map_err(|e| CliError::usage(format!("failed to load operator manifest: {e}")))?;
    let dir = path.parent().map(Path::to_path_buf);
    Ok((manifest, dir))
}

fn run_operator_cli(action: &AnalyzeCommand, json_out: bool) -> Result<(), CliError> {
    let AnalyzeCommand::Operator {
        run_dir,
        operator: operator_spec,
        config: config_raw,
        cache_dir,
        batch_size,
        timeout_ms,
        decoded_waveform,
        align_signal,
        tolerance_ms,
        threshold,
    } = action
    else {
        return Err(CliError::usage("expected operator subcommand"));
    };
    let config: Value = serde_json::from_str(config_raw)
        .map_err(|e| CliError::usage(format!("invalid --config JSON: {e}")))?;
    let (manifest, manifest_dir) = load_manifest_or_builtin(operator_spec, &config)?;
    let run = OpenedRun::open(run_dir)
        .map_err(|e| CliError::target(format!("cannot open run {}: {e}", run_dir.display())))?;
    let cache = cache_dir.as_deref().map(SidecarCache::new);
    let extract = ExtractOptions {
        batch_size: (*batch_size).max(1),
        time_range_ns: None,
    };
    let limits = ExecutionLimits {
        timeout: Duration::from_millis(*timeout_ms),
        ..ExecutionLimits::default()
    };

    let (output, cache_hit) = if let Some(ref_sig) = align_signal.as_deref() {
        let wf_id = decoded_waveform
            .as_deref()
            .unwrap_or("can.torque_nm")
            .to_owned();
        let res = run_static_pipeline(
            &run,
            &StaticPipelineConfig {
                decoder_manifest: &manifest,
                decoder_manifest_dir: manifest_dir.as_deref(),
                decoder_config: config,
                decoded_waveform_id: wf_id,
                reference_signal: ref_sig.to_owned(),
                align_mode: PipelineAlignMode::BackwardAsOf,
                tolerance_ns: (*tolerance_ms * 1_000_000.0).round() as i64,
                anomaly_ref_threshold: *threshold,
                extract,
                limits,
                cache: cache.as_ref(),
            },
        )
        .map_err(|e| CliError::target(format!("pipeline failed: {e}")))?;
        (res.output, res.decoder_exec.cache_hit)
    } else {
        let mut req = RunOperatorRequest::new(&manifest);
        req.manifest_dir = manifest_dir.as_deref();
        req.config = config;
        req.extract = extract;
        req.limits = limits;
        req.cache = cache.as_ref();
        let exec = run_operator(&run, &req)
            .map_err(|e| CliError::target(format!("operator failed: {e}")))?;
        (exec.output, exec.cache_hit)
    };

    if json_out {
        let val = serde_json::to_value(&output)
            .map_err(|e| CliError::target(format!("serialize failed: {e}")))?;
        println!(
            "{}",
            json!({ "ok": true, "cacheHit": cache_hit, "derived": val })
        );
    } else {
        println!(
            "Operator {} v{} on run {} (cacheHit={})",
            output.operator_id, output.operator_version, output.run_id, cache_hit
        );
        println!(
            "  waveforms={}, tables={}, spans={}, diagnostics={}",
            output.waveforms.len(),
            output.tables.len(),
            output.spans.len(),
            output.diagnostics.len()
        );
        for d in &output.diagnostics {
            println!("  [{}] {}: {}", d.id, d.title, d.summary);
        }
    }
    Ok(())
}

fn run_diff_cli(action: &AnalyzeCommand, json_out: bool) -> Result<(), CliError> {
    let AnalyzeCommand::Diff {
        left_run: left_dir,
        right_run: right_dir,
        anchor: anchor_kind,
        exception,
        anchor_signal,
        anchor_threshold,
        signal: signals,
        tolerance_ms,
        max_error_ms,
    } = action
    else {
        return Err(CliError::usage("expected diff subcommand"));
    };
    let anchor = match anchor_kind.as_str() {
        "fault" => DiffAnchor::FaultCard {
            exception: *exception,
        },
        "reset" => DiffAnchor::Boundary {
            boundary: AnchorBoundaryKind::Reset,
        },
        "stop" => DiffAnchor::Boundary {
            boundary: AnchorBoundaryKind::Stop,
        },
        "threshold" => {
            let sig = anchor_signal.as_deref().ok_or_else(|| {
                CliError::usage("--anchor-signal is required for threshold anchor")
            })?;
            let th = anchor_threshold.ok_or_else(|| {
                CliError::usage("--anchor-threshold is required for threshold anchor")
            })?;
            DiffAnchor::ThresholdCrossing {
                signal: sig.to_owned(),
                threshold: th,
                rising: true,
            }
        }
        other => {
            return Err(CliError::usage(format!(
                "unsupported --anchor {other:?} (expected fault|reset|stop|threshold)"
            )))
        }
    };
    let left = OpenedRun::open(left_dir)
        .map_err(|e| CliError::target(format!("cannot open left run: {e}")))?;
    let right = OpenedRun::open(right_dir)
        .map_err(|e| CliError::target(format!("cannot open right run: {e}")))?;
    let req = DiffRequest {
        anchor,
        signals: signals.to_vec(),
        tolerance_ns: (*tolerance_ms * 1_000_000.0).round() as i64,
        relative_window_ns: None,
        require_max_error_ns: max_error_ms.map(|ms| (ms * 1_000_000.0).round().max(0.0) as u64),
    };
    let report = compare_runs(&left, &right, &req);
    if json_out {
        println!(
            "{}",
            json!({ "ok": matches!(report.status, DiffStatus::Compared), "report": report })
        );
    } else {
        match &report.status {
            DiffStatus::Compared => {
                println!(
                    "Diff {} vs {} ({} signals):",
                    report.left_run_id,
                    report.right_run_id,
                    report.signals.len()
                );
                for s in &report.signals {
                    println!(
                        "  {} ({}): points={} max|delta|={:.4} rms={:.4} mean={:.4}",
                        s.signal,
                        s.unit.as_deref().unwrap_or("-"),
                        s.compared_points,
                        s.max_abs_delta,
                        s.rms_delta,
                        s.mean_delta
                    );
                }
                println!("  note: {}", report.note);
            }
            DiffStatus::Rejected { reason } => {
                println!("Diff rejected: {reason:?}");
            }
        }
    }
    if matches!(report.status, DiffStatus::Rejected { .. }) {
        return Err(CliError::usage("diff preconditions rejected"));
    }
    Ok(())
}

fn run_fft(action: &AnalyzeCommand, json_out: bool) -> Result<(), CliError> {
    let AnalyzeCommand::Fft {
        recording,
        series,
        t0,
        t1,
        n,
        window,
        no_average,
        include_bins,
    } = action
    else {
        return Err(CliError::usage("expected fft subcommand"));
    };
    let (series_name, times, values) = if let Some(run_dir) = resolve_v3_run_dir(recording) {
        let run = OpenedRun::open(&run_dir)
            .map_err(|e| CliError::target(format!("cannot open {}: {e}", run_dir.display())))?;
        let source = match series.as_deref() {
            Some(name) => run
                .sources()
                .iter()
                .find(|s| s.name == name)
                .ok_or_else(|| CliError::usage(format!("series {name:?} not found")))?,
            None => run
                .sources()
                .first()
                .ok_or_else(|| CliError::target("recording contains no series"))?,
        };
        let mut pts: Vec<(i64, f64)> = Vec::new();
        for batch in run.iter_batches() {
            if batch.source_id != source.id {
                continue;
            }
            for s in &batch.samples {
                if let SampleValue::Value(v) = s.value {
                    pts.push((s.host_capture_ns, v));
                }
            }
        }
        pts.sort_unstable_by_key(|(t, _)| *t);
        let origin = pts.first().map_or(0, |(t, _)| *t);
        let end_all = pts.last().map_or(origin, |(t, _)| *t);
        let abs_t0 = t0.map_or(origin, |s| origin.saturating_add((s * 1e9) as i64));
        let abs_t1 = t1.map_or(end_all.saturating_add(1), |s| {
            origin.saturating_add((s * 1e9) as i64)
        });
        let mut ts = Vec::new();
        let mut vs = Vec::new();
        for (t, v) in pts {
            if t >= abs_t0 && t < abs_t1 {
                ts.push(t);
                vs.push(v);
                if ts.len() > MAX_RAW_FFT_SAMPLES {
                    break;
                }
            }
        }
        (source.name.clone(), ts, vs)
    } else {
        let store = ReplayStore::open(recording)
            .map_err(|e| CliError::target(format!("cannot open {}: {e}", recording.display())))?;
        let list = store.list_series();
        let src = match series.as_deref() {
            Some(name) => list
                .into_iter()
                .find(|s| s.meta().name == name)
                .ok_or_else(|| CliError::usage(format!("series {name:?} not found")))?,
            None => list
                .into_iter()
                .next()
                .ok_or_else(|| CliError::target("recording contains no series"))?,
        };
        let (origin, end_all) = store.time_bounds().unwrap_or((0, 0));
        let abs_t0 = t0.map_or(origin, |s| origin.saturating_add((s * 1e9) as i64));
        let abs_t1 = t1.map_or(end_all.saturating_add(1), |s| {
            origin.saturating_add((s * 1e9) as i64)
        });
        let raw = src
            .read_range(abs_t0, abs_t1, MAX_RAW_FFT_SAMPLES + 1)
            .map_err(|e| CliError::target(e.to_string()))?;
        (src.meta().name, raw.t, raw.v)
    };
    let win = WindowKind::parse(Some(window)).map_err(|e| CliError::usage(e.to_string()))?;
    let spec = compute_spectrum(
        &times,
        &values,
        SpectrumOptions {
            fft_size: *n,
            window: win,
            welch_average: !*no_average,
            max_harmonics: 10,
        },
    )
    .map_err(|e| CliError::usage(e.to_string()))?;

    if json_out {
        let mut val = json!({
            "ok": true,
            "series": series_name,
            "fftSize": spec.fft_size,
            "bins": spec.amplitudes.len(),
            "fsHz": spec.fs_hz,
            "dfHz": spec.df_hz,
            "f0Hz": spec.f0_hz,
            "f0Amp": spec.f0_amp,
            "thd": spec.thd,
            "averages": spec.averages,
            "flags": spec.flags,
            "jitterRatio": spec.jitter_ratio,
            "harmonics": spec.harmonics,
        });
        if *include_bins {
            val["amplitudes"] = json!(spec.amplitudes);
        }
        println!("{val}");
    } else {
        println!(
            "FFT {} (N={}, avg={}, fs={:.2} Hz, df={:.3} Hz)",
            series_name, spec.fft_size, spec.averages, spec.fs_hz, spec.df_hz
        );
        println!(
            "  f0   = {:.3} Hz  (amp {:.6})   THD = {:.2}%",
            spec.f0_hz,
            spec.f0_amp,
            spec.thd * 100.0
        );
        if spec.flags & FLAG_GAP_TRUNCATED != 0 {
            println!("  note: input contained a gap/halt; analyzed longest contiguous segment");
        }
        if spec.flags & FLAG_JITTER_WARNING != 0 {
            println!(
                "  warn: sampling jitter {:.1}% (>5%); spectrum accuracy may be degraded",
                spec.jitter_ratio * 100.0
            );
        }
        for h in spec.harmonics.iter().take(5) {
            println!(
                "  H{}   = {:.3} Hz  (amp {:.6})",
                h.order, h.freq_hz, h.amplitude
            );
        }
    }
    Ok(())
}
