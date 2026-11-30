//! Log-mel features the way NVIDIA NeMo computes them for its speech
//! models (`AudioToMelSpectrogramPreprocessor`): pre-emphasis, a 512-point
//! FFT over 25 ms Hann windows every 10 ms, a Slaney mel filter bank, the
//! natural log, and per-bin normalisation over the utterance.
//!
//! A purpose-built module instead of a DSP library: one transform, one size.

use std::f32::consts::PI;

pub(crate) const SAMPLE_RATE: usize = 16_000;
const N_FFT: usize = 512;
const WINDOW: usize = 400;
pub(crate) const HOP: usize = 160;
const PREEMPHASIS: f32 = 0.97;
/// Added before the log so silence stays finite (NeMo's `log_zero_guard`).
const LOG_GUARD: f32 = 5.960_464_5e-8; // 2^-24
const NORM_EPS: f32 = 1e-5;
const BINS: usize = N_FFT / 2 + 1;

pub(crate) struct Mel {
    mels: usize,
    /// Hann window, zero-padded to the FFT size and centred in it.
    window: Vec<f32>,
    /// `mels` rows of `BINS` weights.
    filters: Vec<f32>,
    fft: Fft,
}

impl Mel {
    pub(crate) fn new(mels: usize) -> Mel {
        let mut window = vec![0f32; N_FFT];
        let offset = (N_FFT - WINDOW) / 2;
        for i in 0..WINDOW {
            // Symmetric Hann, as torch.hann_window(periodic=False).
            window[offset + i] = 0.5 - 0.5 * (2.0 * PI * i as f32 / (WINDOW - 1) as f32).cos();
        }
        Mel { mels, window, filters: slaney_filters(mels), fft: Fft::new(N_FFT) }
    }

    /// Features of 16 kHz audio: `(features, frames)` with the features laid
    /// out as `[mels][frames]`, ready for an encoder input of shape
    /// `[1, mels, frames]`.
    pub(crate) fn features(&self, samples: &[f32]) -> (Vec<f32>, usize) {
        let (mut out, frames) = self.log_mel(samples);
        // Each bin to zero mean and unit variance over the utterance.
        for m in 0..if frames == 0 { 0 } else { self.mels } {
            let row = &mut out[m * frames..(m + 1) * frames];
            let mean = row.iter().sum::<f32>() / frames as f32;
            let variance = row.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / (frames - 1) as f32;
            let scale = 1.0 / (variance.sqrt() + NORM_EPS);
            row.iter_mut().for_each(|x| *x = (*x - mean) * scale);
        }
        (out, frames)
    }

    /// The log-mel energies before normalisation.
    fn log_mel(&self, samples: &[f32]) -> (Vec<f32>, usize) {
        let frames = samples.len() / HOP;
        if frames < 2 {
            return (Vec::new(), 0);
        }
        // Pre-emphasis, then the signal centred: N_FFT/2 zeros on each side.
        let pad = N_FFT / 2;
        let mut signal = vec![0f32; samples.len() + 2 * pad];
        let mut previous = 0f32;
        for (i, &s) in samples.iter().enumerate() {
            let s = if s.is_finite() { s } else { 0.0 };
            signal[pad + i] = if i == 0 { s } else { s - PREEMPHASIS * previous };
            previous = s;
        }

        let mut out = vec![0f32; self.mels * frames];
        let mut re = vec![0f32; N_FFT];
        let mut im = vec![0f32; N_FFT];
        let mut power = [0f32; BINS];
        for frame in 0..frames {
            let start = frame * HOP;
            for i in 0..N_FFT {
                re[i] = signal[start + i] * self.window[i];
                im[i] = 0.0;
            }
            self.fft.run(&mut re, &mut im);
            for (k, p) in power.iter_mut().enumerate() {
                *p = re[k] * re[k] + im[k] * im[k];
            }
            for m in 0..self.mels {
                let weights = &self.filters[m * BINS..(m + 1) * BINS];
                let energy: f32 = weights.iter().zip(power.iter()).map(|(w, p)| w * p).sum();
                out[m * frames + frame] = (energy + LOG_GUARD).ln();
            }
        }
        (out, frames)
    }
}

fn hz_to_mel(hz: f32) -> f32 {
    // Slaney: linear below 1 kHz, logarithmic above.
    let (step, min_log_hz) = (200.0 / 3.0, 1000.0);
    if hz < min_log_hz { hz / step } else { min_log_hz / step + (hz / min_log_hz).ln() / (6.4f32.ln() / 27.0) }
}

fn mel_to_hz(mel: f32) -> f32 {
    let (step, min_log_hz) = (200.0 / 3.0, 1000.0);
    let min_log_mel = min_log_hz / step;
    if mel < min_log_mel { mel * step } else { min_log_hz * ((mel - min_log_mel) * (6.4f32.ln() / 27.0)).exp() }
}

/// Triangular filters from 0 Hz to the Nyquist frequency, area-normalised
/// ("slaney"), as librosa's `mel(htk=False, norm="slaney")`.
fn slaney_filters(mels: usize) -> Vec<f32> {
    let top = hz_to_mel(SAMPLE_RATE as f32 / 2.0);
    let points: Vec<f32> = (0..mels + 2).map(|i| mel_to_hz(top * i as f32 / (mels + 1) as f32)).collect();
    let mut filters = vec![0f32; mels * BINS];
    for m in 0..mels {
        let (low, centre, high) = (points[m], points[m + 1], points[m + 2]);
        let norm = 2.0 / (high - low);
        for k in 0..BINS {
            let hz = k as f32 * SAMPLE_RATE as f32 / N_FFT as f32;
            let rising = (hz - low) / (centre - low);
            let falling = (high - hz) / (high - centre);
            filters[m * BINS + k] = rising.min(falling).max(0.0) * norm;
        }
    }
    filters
}

/// An in-place radix-2 complex FFT of one fixed size.
struct Fft {
    n: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
    reversed: Vec<usize>,
}

impl Fft {
    fn new(n: usize) -> Fft {
        assert!(n.is_power_of_two());
        let bits = n.trailing_zeros();
        let reversed = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        let angle = |k: usize| -2.0 * std::f64::consts::PI * k as f64 / n as f64;
        Fft { n, cos: (0..n / 2).map(|k| angle(k).cos() as f32).collect(), sin: (0..n / 2).map(|k| angle(k).sin() as f32).collect(), reversed }
    }

    fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        for (i, &j) in self.reversed.iter().enumerate() {
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut size = 2;
        while size <= n {
            let half = size / 2;
            let stride = n / size;
            for start in (0..n).step_by(size) {
                for k in 0..half {
                    let (c, s) = (self.cos[k * stride], self.sin[k * stride]);
                    let (a, b) = (start + k, start + k + half);
                    let (tr, ti) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            size *= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_matches_a_direct_transform() {
        let n = 16;
        let fft = Fft::new(n);
        let signal: Vec<f32> = (0..n).map(|i| ((i * 7 % 5) as f32 - 2.0) * 0.3).collect();
        let (mut re, mut im) = (signal.clone(), vec![0f32; n]);
        fft.run(&mut re, &mut im);
        for k in 0..n {
            let (mut dr, mut di) = (0f64, 0f64);
            for (t, x) in signal.iter().enumerate() {
                let a = -2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
                dr += *x as f64 * a.cos();
                di += *x as f64 * a.sin();
            }
            assert!((re[k] as f64 - dr).abs() < 1e-4 && (im[k] as f64 - di).abs() < 1e-4, "bin {k}");
        }
    }

    #[test]
    fn the_mel_scale_round_trips_and_filters_cover_the_band() {
        for hz in [0.0, 300.0, 999.0, 1000.0, 4000.0, 8000.0] {
            assert!((mel_to_hz(hz_to_mel(hz)) - hz).abs() < 0.05, "{hz}");
        }
        let filters = slaney_filters(80);
        for m in 0..80 {
            assert!(filters[m * BINS..(m + 1) * BINS].iter().any(|&w| w > 0.0), "filter {m} is empty");
        }
    }

    #[test]
    fn a_tone_lights_up_its_own_band() {
        let mel = Mel::new(80);
        let samples: Vec<f32> = (0..SAMPLE_RATE).map(|i| 0.5 * (2.0 * PI * 440.0 * i as f32 / SAMPLE_RATE as f32).sin()).collect();
        let (features, frames) = mel.log_mel(&samples);
        assert_eq!(frames, SAMPLE_RATE / HOP);
        assert!(features.iter().all(|x| x.is_finite()));
        let (normalised, _) = mel.features(&samples);
        let first_row_mean = normalised[..frames].iter().sum::<f32>() / frames as f32;
        assert!(first_row_mean.abs() < 1e-3 && normalised.iter().all(|x| x.is_finite()));
        // Strongest bin (averaged over time) near 440 Hz, i.e. low in the 80.
        let average = |m: usize| features[m * frames..(m + 1) * frames].iter().sum::<f32>();
        let loudest = (0..80).max_by(|&a, &b| average(a).total_cmp(&average(b))).unwrap();
        let centre = mel_to_hz(hz_to_mel(8000.0) * (loudest + 1) as f32 / 81.0);
        assert!((300.0..650.0).contains(&centre), "loudest band at {centre} Hz");
        assert_eq!(mel.features(&samples[..100]).1, 0, "too short to say anything");
    }
}
