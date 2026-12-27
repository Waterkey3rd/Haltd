//! Lightweight pure-function signal analysis (real Radix-2 FFT, resampling, Welch PSD, THD).
//!
//! Zero I/O and zero external DSP dependencies; shared across WebUI RPC, replay, and CLI (SSOT).

#![forbid(unsafe_code)]

mod fft;
mod spectrum;

pub use fft::{rfft_f32, Complex32};
pub use spectrum::{
    compute_spectrum, AnalysisError, HarmonicPeak, SpectrumOptions, SpectrumResult, WindowKind,
    FLAG_GAP_TRUNCATED, FLAG_JITTER_WARNING, FLAG_ZERO_PADDED, MAX_RAW_FFT_SAMPLES,
};
