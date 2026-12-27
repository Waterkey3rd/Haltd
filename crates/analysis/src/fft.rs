//! Zero-dependency iterative Radix-2 real FFT using N/2 complex packing (`f32` core).

use std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Complex32 {
    pub re: f32,
    pub im: f32,
}

impl Complex32 {
    #[inline]
    pub const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    #[inline]
    pub fn norm_sq_f64(self) -> f64 {
        let r = f64::from(self.re);
        let i = f64::from(self.im);
        r * r + i * i
    }
}

/// In-place iterative Radix-2 Cooley-Tukey forward complex FFT (`len` must be a power of 2).
fn cfft_in_place(buf: &mut [Complex32]) {
    let n = buf.len();
    debug_assert!(n.is_power_of_two());
    if n <= 1 {
        return;
    }

    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            buf.swap(i, j);
        }
    }

    // Butterfly stages with per-stage twiddle table to avoid transcendental calls per butterfly.
    let mut half = 1usize;
    while half < n {
        let step = half << 1;
        let angle_step = -TAU / step as f32;
        // Stack/small Vec twiddles for current stage (at most N/2 <= 16384 entries).
        let mut twiddles = Vec::with_capacity(half);
        for k in 0..half {
            let (s, c) = (angle_step * k as f32).sin_cos();
            twiddles.push(Complex32::new(c, s));
        }

        let mut base = 0usize;
        while base < n {
            for k in 0..half {
                let u = buf[base + k];
                let v = buf[base + k + half];
                let w = twiddles[k];
                let tr = v.re * w.re - v.im * w.im;
                let ti = v.re * w.im + v.im * w.re;
                buf[base + k] = Complex32::new(u.re + tr, u.im + ti);
                buf[base + k + half] = Complex32::new(u.re - tr, u.im - ti);
            }
            base += step;
        }
        half = step;
    }
}

/// Forward real FFT of power-of-two length `N >= 4` returning the `N/2 + 1` non-negative bins.
///
/// Packs the `N` real inputs into an `N/2`-point complex FFT and unpacks the conjugate-symmetric
/// spectrum for ~2x speedup over an `N`-point complex FFT.
pub fn rfft_f32(input: &[f32], out: &mut Vec<Complex32>) {
    let n = input.len();
    assert!(
        n >= 4 && n.is_power_of_two(),
        "rfft_f32 requires power-of-two length >= 4, got {n}"
    );
    let m = n >> 1;
    let mut packed = Vec::with_capacity(m);
    for pair in input.as_chunks::<2>().0 {
        packed.push(Complex32::new(pair[0], pair[1]));
    }
    cfft_in_place(&mut packed);

    out.clear();
    out.resize(m + 1, Complex32::default());
    let z0 = packed[0];
    out[0] = Complex32::new(z0.re + z0.im, 0.0);
    out[m] = Complex32::new(z0.re - z0.im, 0.0);

    let inv_n_tau = -TAU / n as f32;
    let half_m = m >> 1;
    for k in 1..half_m {
        let a = packed[k];
        let b = packed[m - k];
        let er = 0.5 * (a.re + b.re);
        let ei = 0.5 * (a.im - b.im);
        let or = 0.5 * (a.im + b.im);
        let oi = 0.5 * (b.re - a.re);

        let (wi, wr) = (inv_n_tau * k as f32).sin_cos();
        let tr = or * wr - oi * wi;
        let ti = or * wi + oi * wr;

        out[k] = Complex32::new(er + tr, ei + ti);
        out[m - k] = Complex32::new(er - tr, -(ei - ti));
    }
    let zm = packed[half_m];
    out[half_m] = Complex32::new(zm.re, -zm.im);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU as TAU64;

    fn naive_rdft(input: &[f32]) -> Vec<(f64, f64)> {
        let n = input.len();
        let mut out = Vec::with_capacity(n / 2 + 1);
        for k in 0..=n / 2 {
            let mut re = 0.0f64;
            let mut im = 0.0f64;
            for (idx, &x) in input.iter().enumerate() {
                let ang = -TAU64 * (k * idx) as f64 / n as f64;
                re += f64::from(x) * ang.cos();
                im += f64::from(x) * ang.sin();
            }
            out.push((re, im));
        }
        out
    }

    #[test]
    fn rfft_matches_naive_dft_within_1e_minus_5() {
        for n in [16usize, 64, 256, 1024] {
            let sig: Vec<f32> = (0..n)
                .map(|i| {
                    let t = i as f32 / n as f32;
                    (TAU * 3.0 * t).sin() + 0.45 * (TAU * 11.0 * t + 0.7).cos() + 0.15
                })
                .collect();
            let mut fast = Vec::new();
            rfft_f32(&sig, &mut fast);
            let reference = naive_rdft(&sig);
            assert_eq!(fast.len(), reference.len());

            let peak_mag = reference
                .iter()
                .map(|(r, i)| (r * r + i * i).sqrt())
                .fold(1.0f64, f64::max);
            let mut max_rel_err = 0.0f64;
            for (f, (rr, ri)) in fast.iter().zip(&reference) {
                let dr = f64::from(f.re) - rr;
                let di = f64::from(f.im) - ri;
                max_rel_err = max_rel_err.max((dr * dr + di * di).sqrt() / peak_mag);
            }
            assert!(
                max_rel_err < 1e-5,
                "rfft n={n} max relative error {max_rel_err} exceeded 1e-5"
            );
        }
    }

    #[test]
    fn rfft_8192_throughput_smoke() {
        let n = 8192usize;
        let sig: Vec<f32> = (0..n)
            .map(|i| (TAU * 13.0 * i as f32 / n as f32).sin())
            .collect();
        let mut out = Vec::with_capacity(n / 2 + 1);
        // Warmup
        rfft_f32(&sig, &mut out);
        let iters = 200u32;
        let start = std::time::Instant::now();
        for _ in 0..iters {
            rfft_f32(std::hint::black_box(&sig), &mut out);
        }
        let us_per_fft = start.elapsed().as_secs_f64() * 1e6 / f64::from(iters);
        eprintln!("rfft_f32(8192): {us_per_fft:.2} us/iter");
        assert!(out[13].norm_sq_f64() > 1e6);
    }
}
