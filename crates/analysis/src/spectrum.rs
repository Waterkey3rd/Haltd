//! Uniform resampling, gap detection, windowing, Welch PSD averaging, and harmonic/THD extraction.

use std::cell::RefCell;
use std::f64::consts::TAU;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::fft::RealFft;

pub const FLAG_JITTER_WARNING: u32 = 1 << 0;
pub const FLAG_GAP_TRUNCATED: u32 = 1 << 1;
pub const FLAG_ZERO_PADDED: u32 = 1 << 2;

/// Refuse raw FFT reads larger than 4M points rather than silently decimating (which aliases).
pub const MAX_RAW_FFT_SAMPLES: usize = 4_000_000;
const MIN_FFT_LEN: usize = 64;
const MAX_FFT_LEN: usize = 65_536;
const DEFAULT_MAX_FFT_LEN: usize = 8_192;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowKind {
    #[default]
    Hann,
    FlatTop,
    BlackmanHarris,
    Rect,
}

impl WindowKind {
    pub fn parse(raw: Option<&str>) -> Result<Self, AnalysisError> {
        match raw.unwrap_or("hann").to_ascii_lowercase().as_str() {
            "hann" | "hanning" => Ok(Self::Hann),
            "flattop" | "flat-top" | "flat_top" => Ok(Self::FlatTop),
            "blackmanharris" | "blackman-harris" | "blackman_harris" => Ok(Self::BlackmanHarris),
            "rect" | "rectangular" | "none" => Ok(Self::Rect),
            other => Err(AnalysisError::InvalidParam(format!(
                "unknown window {other:?}; expected hann, flattop, blackman-harris, or rect"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SpectrumOptions {
    pub fft_size: Option<usize>,
    pub window: WindowKind,
    pub welch_average: bool,
    pub max_harmonics: usize,
}

impl Default for SpectrumOptions {
    fn default() -> Self {
        Self {
            fft_size: None,
            window: WindowKind::Hann,
            welch_average: true,
            max_harmonics: 10,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarmonicPeak {
    pub order: u16,
    pub freq_hz: f64,
    pub amplitude: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpectrumResult {
    pub fft_size: usize,
    pub df_hz: f64,
    pub fs_hz: f64,
    pub f0_hz: f64,
    pub f0_amp: f32,
    pub thd: f32,
    pub averages: u16,
    pub flags: u32,
    pub jitter_ratio: f64,
    pub harmonics: Vec<HarmonicPeak>,
    pub amplitudes: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnalysisError {
    InsufficientSamples(usize),
    TooManySamples(usize),
    InvalidParam(String),
}

impl fmt::Display for AnalysisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientSamples(n) => {
                write!(f, "need at least 16 finite samples for FFT, got {n}")
            }
            Self::TooManySamples(n) => write!(
                f,
                "window has {n} samples (limit {MAX_RAW_FFT_SAMPLES}); narrow the time range"
            ),
            Self::InvalidParam(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AnalysisError {}

fn build_window(kind: WindowKind, n: usize) -> (Vec<f64>, f64) {
    let mut w = Vec::with_capacity(n);
    let denom = n as f64;
    let mut sum = 0.0f64;
    for i in 0..n {
        let p = TAU * i as f64 / denom;
        let val = match kind {
            WindowKind::Rect => 1.0,
            WindowKind::Hann => 0.5 - 0.5 * p.cos(),
            WindowKind::BlackmanHarris => {
                0.35875 - 0.48829 * p.cos() + 0.14128 * (2.0 * p).cos() - 0.01168 * (3.0 * p).cos()
            }
            WindowKind::FlatTop => {
                0.21557895 - 0.41663158 * p.cos() + 0.277263158 * (2.0 * p).cos()
                    - 0.083578947 * (3.0 * p).cos()
                    + 0.006947368 * (4.0 * p).cos()
            }
        };
        sum += val;
        w.push(val);
    }
    let coherent_gain = (sum / denom).max(1e-12);
    (w, coherent_gain)
}

struct ContiguousSegment {
    median_dt: f64,
    jitter_ratio: f64,
    saw_gap: bool,
}

fn resample_longest_contiguous(
    times: &[i64],
    values: &[f64],
    scratch: &mut Vec<f64>,
) -> Result<ContiguousSegment, AnalysisError> {
    // Keep the TSDB columns borrowed unless missing values require compaction.
    let filtered;
    let (times, values) = if values.iter().all(|v| v.is_finite()) {
        (times, values)
    } else {
        filtered = times
            .iter()
            .copied()
            .zip(values.iter().copied())
            .filter(|(_, v)| v.is_finite())
            .unzip::<_, _, Vec<_>, Vec<_>>();
        (filtered.0.as_slice(), filtered.1.as_slice())
    };
    if times.len() < 16 {
        return Err(AnalysisError::InsufficientSamples(times.len()));
    }
    if times.len() > MAX_RAW_FFT_SAMPLES {
        return Err(AnalysisError::TooManySamples(times.len()));
    }

    scratch.clear();
    scratch.reserve_exact(times.len() - 1);
    let mut max_dt = 0;
    for pair in times.windows(2) {
        let dt = pair[1].saturating_sub(pair[0]);
        if dt > 0 {
            max_dt = max_dt.max(dt);
            scratch.push(dt as f64);
        }
    }
    if scratch.len() < 8 {
        return Err(AnalysisError::InvalidParam(
            "timestamps are not strictly increasing".to_owned(),
        ));
    }
    // Only positive intervals were inserted. Keep the upper median for even lengths.
    let mid = scratch.len() / 2;
    let median_dt = *scratch.select_nth_unstable_by(mid, f64::total_cmp).1;

    // Split on gaps > 3x median period (halts, disconnects) and keep the longest run.
    let gap_threshold = median_dt * 3.0;
    let saw_gap = max_dt as f64 > gap_threshold;
    let range = if saw_gap {
        longest_run(times, gap_threshold)
    } else {
        0..times.len()
    };
    let seg = &times[range.clone()];
    if seg.len() < 16 {
        return Err(AnalysisError::InsufficientSamples(seg.len()));
    }

    // Compute jitter ratio std(dt) / median(dt) on the chosen contiguous segment.
    let intervals = seg
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]).max(0) as f64);
    let count = intervals.len() as f64;
    // Positive integer deltas telescope exactly while their sum fits in f64's 53 bits.
    let span = seg[seg.len() - 1].saturating_sub(seg[0]);
    let mean_dt = if scratch.len() == times.len() - 1 && span <= 1 << 53 {
        span as f64 / count
    } else {
        intervals.clone().sum::<f64>() / count
    };
    let var_dt = intervals.map(|d| (d - mean_dt).powi(2)).sum::<f64>() / count;
    let jitter_ratio = var_dt.sqrt() / median_dt;
    // The selected median is independent of scratch. Reuse the intervals for the signal.
    resample_uniform(seg, &values[range], median_dt, scratch);
    Ok(ContiguousSegment {
        median_dt,
        jitter_ratio,
        saw_gap,
    })
}

fn longest_run(times: &[i64], gap_threshold: f64) -> std::ops::Range<usize> {
    let mut best = 0..0;
    let mut start = 0;
    for end in 1..=times.len() {
        if end == times.len() || times[end].saturating_sub(times[end - 1]) as f64 > gap_threshold {
            // Keep the first run on ties.
            if end - start > best.len() {
                best = start..end;
            }
            start = end;
        }
    }
    best
}

// Inlining this loop into spectrum preprocessing regressed the 120k-point release benchmark.
#[inline(never)]
fn resample_uniform(seg: &[i64], values: &[f64], median_dt: f64, out: &mut Vec<f64>) {
    // Subtract before converting: epoch-sized nanoseconds exceed f64 precision.
    let relative = |i: usize| seg[i].saturating_sub(seg[0]) as f64;
    let count =
        ((relative(seg.len() - 1) / median_dt).floor() as usize + 1).min(MAX_RAW_FFT_SAMPLES);
    out.clear();
    out.reserve_exact(count);
    // Carry both endpoints forward, avoiding repeated timestamp conversions.
    let mut right = 1;
    let mut ta = 0.0;
    let mut tb = relative(right);
    for k in 0..count {
        let target = k as f64 * median_dt;
        while tb < target && right + 1 < seg.len() {
            ta = tb;
            right += 1;
            tb = relative(right);
        }
        let va = values[right - 1];
        let denom = tb - ta;
        let v = if denom <= 0.0 {
            va
        } else {
            let alpha = ((target - ta) / denom).clamp(0.0, 1.0);
            va + alpha * (values[right] - va)
        };
        out.push(v);
    }
}

fn choose_fft_size(sample_count: usize, requested: Option<usize>) -> Result<usize, AnalysisError> {
    if let Some(n) = requested {
        if !n.is_power_of_two() || !(MIN_FFT_LEN..=MAX_FFT_LEN).contains(&n) {
            return Err(AnalysisError::InvalidParam(format!(
                "fft size must be a power of 2 in {MIN_FFT_LEN}..={MAX_FFT_LEN}, got {n}"
            )));
        }
        return Ok(n);
    }
    let mut n = MIN_FFT_LEN;
    while n * 2 <= sample_count && n * 2 <= DEFAULT_MAX_FFT_LEN {
        n *= 2;
    }
    Ok(n)
}

fn parabolic_peak(amps: &[f32], k: usize, df_hz: f64) -> (f64, f32) {
    if k == 0 || k + 1 >= amps.len() {
        return (k as f64 * df_hz, amps[k]);
    }
    // Only interpolate true local maxima; monotone skirts must not be extrapolated.
    if amps[k] < amps[k - 1] || amps[k] < amps[k + 1] {
        return (k as f64 * df_hz, amps[k]);
    }
    let a = f64::from(amps[k - 1]).max(1e-20).ln();
    let b = f64::from(amps[k]).max(1e-20).ln();
    let c = f64::from(amps[k + 1]).max(1e-20).ln();
    let denom = a - 2.0 * b + c;
    if denom >= -1e-12 {
        return (k as f64 * df_hz, amps[k]);
    }
    let delta = (0.5 * (a - c) / denom).clamp(-0.5, 0.5);
    let freq = (k as f64 + delta) * df_hz;
    let peak_amp = (b - 0.25 * (a - c) * delta).exp() as f32;
    (freq.max(0.0), peak_amp.max(amps[k]))
}

// Bound retained storage to one transform size per worker, without locking across RPCs.
thread_local! {
    static SAMPLES: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

struct Workspace {
    fft: RealFft,
    kind: WindowKind,
    window: (Vec<f64>, f64),
    power: Vec<f64>,
}

impl Workspace {
    fn average(&mut self, uniform: &[f64], welch_average: bool) -> (Vec<f32>, u16) {
        let Self {
            fft,
            window: (window, coherent_gain),
            power: power_acc,
            ..
        } = self;
        let n = fft.input.len();
        let bins = power_acc.len();
        power_acc.fill(0.0);
        let step = if welch_average { n / 2 } else { n };
        let mut start = 0usize;
        let mut averages = 0u16;
        loop {
            let end = (start + n).min(uniform.len());
            let slice = &uniform[start..end];
            let mean = slice.iter().sum::<f64>() / slice.len().max(1) as f64;
            for (i, slot) in fft.input.iter_mut().enumerate() {
                *slot = if i < slice.len() {
                    ((slice[i] - mean) * window[i]) as f32
                } else {
                    0.0
                };
            }

            for (acc, c) in power_acc.iter_mut().zip(fft.run()) {
                *acc += f64::from(c.re).powi(2) + f64::from(c.im).powi(2);
            }
            averages = averages.saturating_add(1);
            if !welch_average || start + n >= uniform.len() || averages == u16::MAX {
                break;
            }
            start += step;
            if start + n > uniform.len() {
                break;
            }
        }

        let norm_scale = 2.0 / (n as f64 * *coherent_gain);
        let inv_avg = 1.0 / f64::from(averages.max(1));
        let mut amplitudes = Vec::with_capacity(bins);
        for (k, &pwr) in power_acc.iter().enumerate() {
            let rms_bin = (pwr * inv_avg).sqrt();
            let scale = if k == 0 || k + 1 == bins {
                norm_scale * 0.5
            } else {
                norm_scale
            };
            amplitudes.push((rms_bin * scale) as f32);
        }

        (amplitudes, averages)
    }
}

/// Compute single-sided amplitude spectrum, fundamental frequency, harmonics, and THD.
pub fn compute_spectrum(
    times_ns: &[i64],
    values: &[f64],
    opts: SpectrumOptions,
) -> Result<SpectrumResult, AnalysisError> {
    if times_ns.len() != values.len() {
        return Err(AnalysisError::InvalidParam(
            "timestamps and values length mismatch".to_owned(),
        ));
    }
    SAMPLES.with_borrow_mut(|scratch| {
        let result = spectrum_with_scratch(times_ns, values, opts, scratch);
        // Retain at most 1 MiB per worker, even after large offline queries or errors.
        if scratch.capacity() > 131_072 {
            *scratch = Vec::new();
        }
        result
    })
}

fn spectrum_with_scratch(
    times_ns: &[i64],
    values: &[f64],
    opts: SpectrumOptions,
    uniform: &mut Vec<f64>,
) -> Result<SpectrumResult, AnalysisError> {
    let ContiguousSegment {
        median_dt,
        jitter_ratio,
        saw_gap,
    } = resample_longest_contiguous(times_ns, values, uniform)?;
    let fs_hz = 1e9 / median_dt;

    let n = choose_fft_size(uniform.len(), opts.fft_size)?;

    let mut flags = 0u32;
    if jitter_ratio > 0.05 {
        flags |= FLAG_JITTER_WARNING;
    }
    if saw_gap {
        flags |= FLAG_GAP_TRUNCATED;
    }
    if uniform.len() < n {
        flags |= FLAG_ZERO_PADDED;
    }

    let bins = n / 2 + 1;
    let (amplitudes, averages) = WORKSPACE.with_borrow_mut(|cache| {
        if cache.as_ref().is_some_and(|w| w.fft.input.len() != n) {
            *cache = None;
        }
        let work = cache.get_or_insert_with(|| Workspace {
            fft: RealFft::new(n),
            kind: opts.window,
            window: build_window(opts.window, n),
            power: vec![0.0; bins],
        });
        if work.kind != opts.window {
            work.window = build_window(opts.window, n);
            work.kind = opts.window;
        }
        work.average(uniform, opts.welch_average)
    });

    let df_hz = fs_hz / n as f64;
    let min_search_bin = if matches!(opts.window, WindowKind::Rect) {
        1
    } else {
        2
    }
    .min(bins.saturating_sub(1));

    let mut f0_bin = min_search_bin;
    let mut f0_raw = 0.0f32;
    for (k, &amp) in amplitudes.iter().enumerate().skip(min_search_bin) {
        if amp > f0_raw {
            f0_raw = amp;
            f0_bin = k;
        }
    }
    let (f0_hz, f0_amp) = if f0_raw > 0.0 {
        parabolic_peak(&amplitudes, f0_bin, df_hz)
    } else {
        (0.0, 0.0)
    };

    let mut harmonics = Vec::new();
    let max_h = opts.max_harmonics.min(16);
    let mut harm_pwr = 0.0f64;
    let f0_bins = f0_hz / df_hz;
    if f0_hz > 0.0 && f0_amp > 0.0 && f0_bins >= 1.5 {
        let max_radius = ((f0_bins * 0.4).floor() as usize).min(2);
        let mut prev_bin = f0_bin;
        for order in 2..=max_h {
            let expected_hz = f0_hz * order as f64;
            if expected_hz >= fs_hz * 0.495 {
                break;
            }
            let center = (expected_hz / df_hz).round() as usize;
            let lo = center.saturating_sub(max_radius).max(prev_bin + 1);
            let hi = (center + max_radius).min(bins - 1);
            if lo > hi {
                continue;
            }
            let mut best_k = center.clamp(lo, hi);
            let mut best_a = 0.0f32;
            for (k, &amp) in amplitudes.iter().enumerate().take(hi + 1).skip(lo) {
                if amp > best_a {
                    best_a = amp;
                    best_k = k;
                }
            }
            prev_bin = best_k;
            let (fh, ah) = parabolic_peak(&amplitudes, best_k, df_hz);
            harm_pwr += f64::from(ah) * f64::from(ah);
            harmonics.push(HarmonicPeak {
                order: order as u16,
                freq_hz: fh,
                amplitude: ah,
            });
        }
    }
    let thd = if f0_amp > 0.0 {
        (harm_pwr.sqrt() / f64::from(f0_amp)) as f32
    } else {
        0.0
    };

    Ok(SpectrumResult {
        fft_size: n,
        df_hz,
        fs_hz,
        f0_hz,
        f0_amp,
        thd,
        averages,
        flags,
        jitter_ratio,
        harmonics,
        amplitudes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_samples_keep_time_and_value_aligned_across_scratch_reuse() {
        let times: Vec<_> = (0..128).map(|i| i * 1_000_000i64).collect();
        let mut values: Vec<_> = (0..128).map(|i| (i as f64).sin()).collect();
        let analyze = |t: &[i64], v: &[f64]| compute_spectrum(t, v, SpectrumOptions::default());
        let full = analyze(&times, &values).unwrap();
        let expected = analyze(&times[32..], &values[32..]).unwrap();
        let original = values.clone();
        values[27..31].fill(f64::NAN);
        values[31] = f64::INFINITY;
        let mut actual = analyze(&times, &values).unwrap();
        assert_ne!(actual.flags & FLAG_GAP_TRUNCATED, 0);
        actual.flags &= !FLAG_GAP_TRUNCATED;
        assert_eq!(actual, expected);
        assert_eq!(
            analyze(&[0; 128], &values),
            Err(AnalysisError::InvalidParam(
                "timestamps are not strictly increasing".to_owned()
            ))
        );
        assert_eq!(analyze(&times, &original).unwrap(), full);
    }

    #[test]
    fn gap_threshold_is_strict_and_equal_runs_keep_the_first() {
        let times = [0, 10, 40, 71, 81, 91, 130];
        assert_eq!(longest_run(&times, 30.0), 0..3);
        assert_eq!(longest_run(&times, 29.0), 3..6);
    }

    #[test]
    fn jitter_preserves_interval_sum_for_backwards_and_large_timestamps() {
        let mut backwards: Vec<i64> = (0..17).map(|i| i * 10).collect();
        backwards[5] = 35;
        let large = (0..17).map(|i| i * ((1i64 << 50) + 1)).collect();
        for times in [backwards, large] {
            let seg = resample_longest_contiguous(&times, &[1.0; 17], &mut Vec::new()).unwrap();
            let dt = times.windows(2).map(|w| (w[1] - w[0]).max(0) as f64);
            let mean = dt.clone().sum::<f64>() / 16.0;
            let variance = dt.map(|x| (x - mean).powi(2)).sum::<f64>() / 16.0;
            assert_eq!(seg.jitter_ratio, variance.sqrt() / seg.median_dt);
        }
    }

    #[test]
    fn interpolation_advances_across_short_intervals_and_reuses_long_ones() {
        let base = 1_700_000_000_000_000_000i64;
        let times = [0, 1, 2, 6, 18].map(|t| base + t);
        let mut out = Vec::new();
        resample_uniform(&times, &[0.0, 1.0, 2.0, 10.0, 4.0], 4.0, &mut out);
        assert_eq!(out, [0.0, 6.0, 9.0, 7.0, 5.0]);
    }

    #[test]
    fn even_interval_count_uses_upper_median_before_splitting_gaps() {
        let mut times = vec![0];
        for _ in 0..8 {
            times.push(times.last().unwrap() + 100);
            times.push(times.last().unwrap() + 400);
        }
        let segment = resample_longest_contiguous(&times, &[1.0; 17], &mut Vec::new()).unwrap();
        assert_eq!(segment.median_dt, 400.0);
        assert!(!segment.saw_gap);
    }

    #[test]
    fn reused_workspace_tracks_length_window_and_signal() {
        let times: Vec<_> = (0..512).map(|i| i * 1_000_000i64).collect();
        let tone: Vec<_> = (0..512).map(|i| (TAU * i as f64 / 8.0).sin()).collect();
        let measure = |n, window, signal: &[f64]| {
            compute_spectrum(
                &times,
                signal,
                SpectrumOptions {
                    fft_size: Some(n),
                    window,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let hann = measure(128, WindowKind::Hann, &tone);
        assert!((hann.amplitudes[15] - 0.5).abs() < 1e-5);
        let rect = measure(128, WindowKind::Rect, &tone);
        assert!(rect.amplitudes[15] < 1e-5);
        let silent = measure(128, WindowKind::Rect, &[0.0; 512]);
        assert!(silent.amplitudes.iter().all(|&a| a == 0.0));
        assert_eq!(measure(256, WindowKind::Rect, &tone).amplitudes.len(), 129);
        assert_eq!(measure(128, WindowKind::Hann, &tone), hann);
    }

    #[test]
    fn extracts_fundamental_harmonics_thd_and_handles_halt_gap() {
        let fs = 10_000.0;
        let dt_ns = 100_000i64; // 100 us = 10 kHz
        let f0 = 317.5; // non-bin-aligned frequency tests parabolic interpolation
        let mut times = Vec::new();
        let mut values = Vec::new();

        // Short pre-halt burst (500 pts)
        for i in 0..500i64 {
            let t = i * dt_ns;
            times.push(t);
            values.push(0.0);
        }
        // 50 ms Halt gap, then 16,384 pts of 2.0*sin(f0) + 0.2*sin(2*f0) + 0.1*sin(3*f0) + DC 5.0
        let base_t = 500 * dt_ns + 50_000_000;
        for i in 0..16_384i64 {
            let t_s = i as f64 / fs;
            let v = 5.0
                + 2.0 * (TAU * f0 * t_s).sin()
                + 0.2 * (TAU * 2.0 * f0 * t_s).sin()
                + 0.1 * (TAU * 3.0 * t_s * f0).sin();
            times.push(base_t + i * dt_ns);
            values.push(v);
        }

        let res = compute_spectrum(
            &times,
            &values,
            SpectrumOptions {
                fft_size: Some(4096),
                window: WindowKind::Hann,
                welch_average: true,
                max_harmonics: 5,
            },
        )
        .unwrap();

        assert_ne!(res.flags & FLAG_GAP_TRUNCATED, 0);
        assert_eq!(res.flags & FLAG_JITTER_WARNING, 0);
        assert!(res.averages >= 5);
        assert!(
            (res.f0_hz - f0).abs() < 0.25,
            "f0={} expected {f0}",
            res.f0_hz
        );
        assert!(
            (res.f0_amp - 2.0).abs() < 0.05,
            "f0_amp={} expected ~2.0",
            res.f0_amp
        );
        // Expected THD = sqrt(0.2^2 + 0.1^2) / 2.0 = 0.1118
        assert!(
            (res.thd - 0.1118).abs() < 0.02,
            "thd={} expected ~0.1118",
            res.thd
        );
        assert_eq!(res.harmonics[0].order, 2);
        assert!((res.harmonics[0].amplitude - 0.2).abs() < 0.02);
    }

    #[test]
    fn flags_high_jitter_polling_signals() {
        let mut times = Vec::new();
        let mut values = Vec::new();
        let mut t = 0i64;
        for i in 0..512 {
            // Alternating 8 ms and 12 ms (~20% jitter)
            t += if i % 2 == 0 { 8_000_000 } else { 12_000_000 };
            times.push(t);
            values.push((i as f64 * 0.2).sin());
        }
        let res = compute_spectrum(&times, &values, SpectrumOptions::default()).unwrap();
        assert_ne!(res.flags & FLAG_JITTER_WARNING, 0);
        assert!(res.jitter_ratio > 0.05);
    }

    #[test]
    fn low_frequency_harmonics_remain_strictly_increasing_past_f0() {
        let fs = 10_000.0;
        let dt_ns = 100_000i64;
        let times: Vec<i64> = (0..8192).map(|i| i * dt_ns).collect();
        // Slow ramp + very low-frequency wave whose DC skirt sits near bin 2.
        let values: Vec<f64> = (0..8192)
            .map(|i| {
                let t = i as f64 / fs;
                1000.0 * t + 500.0 * (TAU * 0.5 * t).sin()
            })
            .collect();
        let res = compute_spectrum(
            &times,
            &values,
            SpectrumOptions {
                fft_size: Some(4096),
                max_harmonics: 6,
                ..SpectrumOptions::default()
            },
        )
        .unwrap();
        let mut prev_hz = res.f0_hz;
        for h in &res.harmonics {
            assert!(
                h.freq_hz > prev_hz,
                "harmonic H{} ({} Hz) must exceed previous ({} Hz)",
                h.order,
                h.freq_hz,
                prev_hz
            );
            prev_hz = h.freq_hz;
        }
    }
}
