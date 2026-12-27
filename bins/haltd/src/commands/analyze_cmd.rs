//! Offline signal analysis CLI (`haltd analyze fft`), sharing `crates/analysis` with the daemon.

use std::path::PathBuf;

use analysis::{
    compute_spectrum, SpectrumOptions, WindowKind, FLAG_GAP_TRUNCATED, FLAG_JITTER_WARNING,
    MAX_RAW_FFT_SAMPLES,
};
use clap::Subcommand;
use serde_json::json;
use tsdb::{ReplayStore, TimelineView};

use crate::cli_error::CliError;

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
}

pub(crate) fn run_analyze(action: &AnalyzeCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        AnalyzeCommand::Fft {
            recording,
            series,
            t0,
            t1,
            n,
            window,
            no_average,
            include_bins,
        } => {
            let store = ReplayStore::open(recording).map_err(|e| {
                CliError::target(format!("cannot open {}: {e}", recording.display()))
            })?;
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
            let win =
                WindowKind::parse(Some(window)).map_err(|e| CliError::usage(e.to_string()))?;
            let spec = compute_spectrum(
                &raw.t,
                &raw.v,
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
                    "series": src.meta().name,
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
                    src.meta().name,
                    spec.fft_size,
                    spec.averages,
                    spec.fs_hz,
                    spec.df_hz
                );
                println!(
                    "  f0   = {:.3} Hz  (amp {:.6})   THD = {:.2}%",
                    spec.f0_hz,
                    spec.f0_amp,
                    spec.thd * 100.0
                );
                if spec.flags & FLAG_GAP_TRUNCATED != 0 {
                    println!(
                        "  note: input contained a gap/halt; analyzed longest contiguous segment"
                    );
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
    }
}
