//! RealFFT adapter shared by the spectrum pipeline and the public real transform.

use realfft::{num_complex::Complex32 as Bin, RealFftPlanner, RealToComplex};
use std::{cell::RefCell, sync::Arc};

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

pub(crate) struct RealFft {
    plan: Arc<dyn RealToComplex<f32>>,
    pub input: Vec<f32>,
    output: Vec<Bin>,
    scratch: Vec<Bin>,
}

impl RealFft {
    pub fn new(n: usize) -> Self {
        let plan = RealFftPlanner::<f32>::new().plan_fft_forward(n);
        Self {
            input: plan.make_input_vec(),
            output: plan.make_output_vec(),
            scratch: plan.make_scratch_vec(),
            plan,
        }
    }

    // RealFFT uses the input as workspace. Callers refill every element before each transform.
    pub fn run(&mut self) -> &[Bin] {
        self.plan
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .expect("FFT buffers were allocated by this plan");
        &self.output
    }
}

/// Forward real FFT of power-of-two length `N >= 4` returning the `N/2 + 1` non-negative bins.
pub fn rfft_f32(input: &[f32], out: &mut Vec<Complex32>) {
    let n = input.len();
    assert!(
        n >= 4 && n.is_power_of_two(),
        "rfft_f32 requires power-of-two length >= 4, got {n}"
    );
    thread_local! {
        static CACHE: RefCell<Option<RealFft>> = const { RefCell::new(None) };
    }
    CACHE.with_borrow_mut(|cache| {
        if cache.as_ref().is_some_and(|fft| fft.input.len() != n) {
            *cache = None;
        }
        let fft = cache.get_or_insert_with(|| RealFft::new(n));
        fft.input.copy_from_slice(input);
        out.clear();
        out.extend(fft.run().iter().map(|c| Complex32::new(c.re, c.im)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;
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
