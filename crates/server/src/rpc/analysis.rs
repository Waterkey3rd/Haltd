//! `analysis.spectrum` RPC handler returning 8-byte-aligned `KIND_SPECTRUM` frames (WS) or JSON.

use analysis::{
    compute_spectrum, SpectrumOptions, SpectrumResult, WindowKind, MAX_RAW_FFT_SAMPLES,
};
use haltd_protocol::wire::{KIND_SPECTRUM, WIRE_VERSION as VERSION};
use serde_json::{json, Value};

use super::{i64_param, invalid, ok, server_error, u32_param, App, Reply, RpcResult};

/// Encode a [`SpectrumResult`] as a strictly 8-byte-aligned `KIND_SPECTRUM` (kind=7) binary frame.
///
/// Layout (little-endian):
/// - `[0..8]` frame header: `u8 kind=7, u8 ver=2, u16 reserved=0, u32 request_id`
/// - `[8..56]` payload header (48 B): `u32 series_id, u32 bins, u32 flags, u16 n_harm, u16 n_avg,
///   f64 df_hz, f64 fs_hz, f64 f0_hz, f32 f0_amp, f32 thd`
/// - `[56..]` SoA harmonics: `f64 harm_hz[n_harm]`, `f32 harm_amp[n_harm]`,
///   `u16 harm_order[n_harm]`, padded with `0..7` zero bytes to an 8-byte boundary
/// - `[..end]` spectrum bins: `f32 amplitudes[bins]` (starts at 8-byte aligned offset)
pub(crate) fn encode_spectrum_frame(
    request_id: u32,
    series_id: u32,
    spec: &SpectrumResult,
) -> Vec<u8> {
    let n_harm = spec.harmonics.len().min(u16::MAX as usize);
    let bins = spec.amplitudes.len();
    let harm_bytes = n_harm * (8 + 4 + 2);
    let pad = (8 - ((56 + harm_bytes) % 8)) % 8;
    let total_len = 56 + harm_bytes + pad + bins * 4;

    let mut frame = Vec::with_capacity(total_len);
    frame.extend_from_slice(&[KIND_SPECTRUM, VERSION, 0, 0]);
    frame.extend_from_slice(&request_id.to_le_bytes());

    frame.extend_from_slice(&series_id.to_le_bytes());
    frame.extend_from_slice(&(bins as u32).to_le_bytes());
    frame.extend_from_slice(&spec.flags.to_le_bytes());
    frame.extend_from_slice(&(n_harm as u16).to_le_bytes());
    frame.extend_from_slice(&spec.averages.to_le_bytes());
    frame.extend_from_slice(&spec.df_hz.to_le_bytes());
    frame.extend_from_slice(&spec.fs_hz.to_le_bytes());
    frame.extend_from_slice(&spec.f0_hz.to_le_bytes());
    frame.extend_from_slice(&spec.f0_amp.to_le_bytes());
    frame.extend_from_slice(&spec.thd.to_le_bytes());

    for h in &spec.harmonics[..n_harm] {
        frame.extend_from_slice(&h.freq_hz.to_le_bytes());
    }
    for h in &spec.harmonics[..n_harm] {
        frame.extend_from_slice(&h.amplitude.to_le_bytes());
    }
    for h in &spec.harmonics[..n_harm] {
        frame.extend_from_slice(&h.order.to_le_bytes());
    }
    frame.resize(frame.len() + pad, 0);
    debug_assert_eq!(frame.len() % 8, 0);
    for &amp in &spec.amplitudes {
        frame.extend_from_slice(&amp.to_le_bytes());
    }
    debug_assert_eq!(frame.len(), total_len);
    frame
}

impl App {
    pub(super) fn analysis_spectrum(&self, params: &Value, id: &Value) -> RpcResult {
        let series_id = u32_param(params, "seriesId")?;
        let t0 = i64_param(params, "t0")?;
        let t1 = i64_param(params, "t1")?;
        if t1 <= t0 {
            return Err(invalid("analysis.spectrum needs t1 > t0"));
        }
        let window =
            WindowKind::parse(params["window"].as_str()).map_err(|e| invalid(&e.to_string()))?;
        let fft_size = params["n"].as_u64().map(|n| n as usize);
        let welch_average = params["average"].as_bool().unwrap_or(true);
        let max_harmonics = params["maxHarmonics"].as_u64().unwrap_or(10) as usize;
        let want_json = params["format"].as_str() == Some("json") || id.as_u64().is_none();

        let raw = if let Some(samples) = params.get("offlineSamples") {
            if series_id != 0 {
                return Err(invalid("offline FFT input requires seriesId 0"));
            }
            let pairs = samples
                .as_array()
                .ok_or_else(|| invalid("offlineSamples must be an array"))?;
            if pairs.len() > 65_536 {
                return Err(invalid("offline FFT window exceeds 65536 samples"));
            }
            let mut raw = tsdb::RawWindow::default();
            for pair in pairs {
                let t = pair[0]
                    .as_i64()
                    .ok_or_else(|| invalid("invalid FFT time"))?;
                if t < t0
                    || t >= t1
                    || raw.t.last().is_some_and(|prev| *prev >= t)
                    || t.checked_sub(t0).is_none()
                {
                    return Err(invalid("offline FFT times must increase within the window"));
                }
                let v = pair[1]
                    .as_f64()
                    .ok_or_else(|| invalid("offline FFT requires finite values"))?;
                raw.t.push(t);
                raw.v.push(v);
            }
            raw
        } else {
            let (view, origin_ns) = self.resolve_timeline_view(params)?;
            let series = view
                .get_series(series_id)
                .ok_or_else(|| server_error("no such series"))?;
            let abs_t0 = t0.saturating_add(origin_ns);
            let abs_t1 = t1.saturating_add(origin_ns);

            // Read one past MAX_RAW_FFT_SAMPLES to detect overflow cleanly without silent decimation.
            series
                .read_range(abs_t0, abs_t1, MAX_RAW_FFT_SAMPLES + 1)
                .map_err(server_error)?
        };
        if raw.t.len() > MAX_RAW_FFT_SAMPLES {
            return Err(invalid(&format!(
                "window exceeds {MAX_RAW_FFT_SAMPLES} samples; narrow [t0, t1] for FFT"
            )));
        }

        let spec = compute_spectrum(
            &raw.t,
            &raw.v,
            SpectrumOptions {
                fft_size,
                window,
                welch_average,
                max_harmonics,
            },
        )
        .map_err(|e| invalid(&e.to_string()))?;

        if want_json {
            let include_bins = params["includeBins"].as_bool().unwrap_or(false);
            let mut val = json!({
                "seriesId": series_id,
                "fftSize": spec.fft_size,
                "bins": spec.amplitudes.len(),
                "dfHz": spec.df_hz,
                "fsHz": spec.fs_hz,
                "f0Hz": spec.f0_hz,
                "f0Amp": spec.f0_amp,
                "thd": spec.thd,
                "averages": spec.averages,
                "flags": spec.flags,
                "jitterRatio": spec.jitter_ratio,
                "harmonics": spec.harmonics,
            });
            if include_bins {
                val["amplitudes"] = json!(spec.amplitudes);
            }
            return ok(val);
        }

        let req_id = id
            .as_u64()
            .ok_or_else(|| invalid("binary analysis.spectrum needs a numeric id"))?
            as u32;
        Ok(Reply::Binary(encode_spectrum_frame(
            req_id, series_id, &spec,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn spectrum_frame_is_strictly_8_byte_aligned_for_odd_and_even_harmonics() {
        let fs = 10_000.0;
        let dt = 100_000i64;
        let times: Vec<i64> = (0..2048).map(|i| i * dt).collect();
        let values: Vec<f64> = (0..2048)
            .map(|i| {
                (TAU * 500.0 * i as f64 / fs).sin() + 0.2 * (TAU * 1000.0 * i as f64 / fs).sin()
            })
            .collect();
        for max_h in [2usize, 3, 5] {
            let spec = compute_spectrum(
                &times,
                &values,
                SpectrumOptions {
                    fft_size: Some(1024),
                    max_harmonics: max_h,
                    ..SpectrumOptions::default()
                },
            )
            .unwrap();
            let frame = encode_spectrum_frame(99, 7, &spec);
            assert_eq!(frame[0], KIND_SPECTRUM);
            assert_eq!(frame[1], VERSION);
            assert_eq!(u32::from_le_bytes(frame[4..8].try_into().unwrap()), 99);
            assert_eq!(u32::from_le_bytes(frame[8..12].try_into().unwrap()), 7);
            let bins = u32::from_le_bytes(frame[12..16].try_into().unwrap()) as usize;
            assert_eq!(bins, 513);
            let n_harm = u16::from_le_bytes(frame[20..22].try_into().unwrap()) as usize;
            let amp_offset = (56 + n_harm * 14).next_multiple_of(8);
            assert_eq!(amp_offset % 8, 0);
            assert_eq!(frame.len(), amp_offset + bins * 4);
        }
    }
}
