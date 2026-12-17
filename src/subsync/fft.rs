//! In-place radix-2 FFT, enough to cross-correlate activity signals of a few million frames.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    fn mul(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }
}

/// Transforms `data` in place; its length must be a power of two. The inverse transform is
/// not normalized.
pub fn transform(data: &mut [Complex], inverse: bool) {
    let size = data.len();
    debug_assert!(size.is_power_of_two());
    let mut swapped = 0;
    for index in 1..size {
        let mut bit = size >> 1;
        while swapped & bit != 0 {
            swapped ^= bit;
            bit >>= 1;
        }
        swapped |= bit;
        if index < swapped {
            data.swap(index, swapped);
        }
    }
    let sign = if inverse { 1.0 } else { -1.0 };
    let mut width = 2;
    while width <= size {
        let angle = sign * 2.0 * PI / width as f64;
        let half = width / 2;
        let twiddles: Vec<Complex> = (0..half)
            .map(|step| Complex {
                re: (angle * step as f64).cos(),
                im: (angle * step as f64).sin(),
            })
            .collect();
        for block in data.chunks_exact_mut(width) {
            let (low, high) = block.split_at_mut(half);
            for ((even, odd), twiddle) in low.iter_mut().zip(high.iter_mut()).zip(&twiddles) {
                let rotated = odd.mul(*twiddle);
                *odd = Complex {
                    re: even.re - rotated.re,
                    im: even.im - rotated.im,
                };
                even.re += rotated.re;
                even.im += rotated.im;
            }
        }
        width *= 2;
    }
}

/// The spectrum of `signal`, zero padded to `size`.
pub fn spectrum(signal: &[f64], size: usize) -> Vec<Complex> {
    let mut data = vec![Complex::default(); size];
    for (slot, value) in data.iter_mut().zip(signal) {
        slot.re = *value;
    }
    transform(&mut data, false);
    data
}

/// `out[lag] = sum over t of probe[t] * reference[t + lag]`, for lags `0..size`, where
/// negative lags wrap to the end. Both spectra must come from [`spectrum`] with the same size.
pub fn cross_correlate(reference: &[Complex], probe: &[Complex]) -> Vec<f64> {
    let size = reference.len();
    let mut product: Vec<Complex> = reference
        .iter()
        .zip(probe)
        .map(|(r, p)| {
            r.mul(Complex {
                re: p.re,
                im: -p.im,
            })
        })
        .collect();
    transform(&mut product, true);
    product.iter().map(|value| value.re / size as f64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correlation_matches_the_direct_sum() {
        let reference = [1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, -1.0, 1.0, 1.0];
        let probe = [1.0, 1.0, -1.0];
        let size = 16;
        let correlation = cross_correlate(&spectrum(&reference, size), &spectrum(&probe, size));
        for lag in -2_i64..8 {
            let direct: f64 = probe
                .iter()
                .enumerate()
                .filter_map(|(t, p)| {
                    let index = t as i64 + lag;
                    (0..reference.len() as i64)
                        .contains(&index)
                        .then(|| p * reference[index as usize])
                })
                .sum();
            let slot = lag.rem_euclid(size as i64) as usize;
            assert!((correlation[slot] - direct).abs() < 1e-9, "lag {lag}");
        }
    }
}
