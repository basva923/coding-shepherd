//! Text-to-speech, whichever model does it: the text is cut into chunks,
//! each chunk is normalised and handed to the engine, and what comes back
//! is trimmed, joined and brought to one level.

use std::path::Path;

use crate::text;
use crate::{Audio, Result, TtsModel, TtsOptions, VoiceError};

/// Longest text handed to a model in one go, in characters.
const MAX_CHUNK_CHARS: usize = 300;
/// Pause between chunks, in seconds.
const CHUNK_PAUSE: f32 = 0.3;
/// Frames quieter than this fraction of the peak count as silence.
const SILENCE_RATIO: f32 = 0.0125;
/// Silence kept before the first and after the last sound.
const LEAD_IN_MS: usize = 40;
const LEAD_OUT_MS: usize = 120;
/// Output level: loudest sample after normalisation, and the gain limit.
const TARGET_PEAK: f32 = 0.9;
const MAX_GAIN: f32 = 10.0;

/// One speech model. It reads a chunk of normalised text in one of its
/// voices; everything around that is the same for every model.
pub(crate) trait Engine: Send {
    fn voices(&self) -> Vec<String>;
    /// The voice used when none is asked for.
    fn default_voice(&self) -> &'static str;
    fn sample_rate(&self) -> u32;
    /// Whether the model can read this character.
    fn reads(&self, c: char) -> bool;
    /// Speak one normalised chunk in the voice at index `voice` of
    /// [`Engine::voices`]. `rng` is for models that start from noise.
    fn speak(&mut self, normalized: &str, voice: usize, speed: f32, rng: &mut Rng) -> Result<Vec<f32>>;
}

pub(crate) struct Tts {
    engine: Box<dyn Engine>,
    voices: Vec<String>,
}

impl Tts {
    pub(crate) fn load(model: TtsModel, model_dir: &Path, threads: usize) -> Result<Tts> {
        let engine: Box<dyn Engine> = match model {
            TtsModel::Supertonic2 => Box::new(crate::supertonic::Supertonic::load(&model_dir.join(crate::download::SUPERTONIC_DIR), threads)?),
            TtsModel::Kokoro82m => Box::new(crate::kokoro::Kokoro::load(&model_dir.join(crate::download::KOKORO_DIR), threads)?),
        };
        let voices = engine.voices();
        Ok(Tts { engine, voices })
    }

    pub(crate) fn voices(&self) -> Vec<String> {
        self.voices.clone()
    }

    fn voice_index(&self, voice: &str) -> Result<usize> {
        let wanted = if voice.trim().is_empty() { self.engine.default_voice() } else { voice.trim() };
        if let Some(i) = self.voices.iter().position(|name| name.eq_ignore_ascii_case(wanted)) {
            return Ok(i);
        }
        if voice.trim().is_empty() {
            return Ok(0);
        }
        Err(VoiceError(format!("unknown voice `{voice}` (available: {})", self.voices.join(", "))))
    }

    pub(crate) fn synthesize(&mut self, text: &str, opts: &TtsOptions) -> Result<Audio> {
        let voice = self.voice_index(&opts.voice)?;
        let speed = if opts.speed.is_finite() { opts.speed.clamp(0.5, 2.0) } else { 1.0 };
        let sample_rate = self.engine.sample_rate();

        let mut samples: Vec<f32> = Vec::new();
        let mut rng = Rng(0x5eed_0fc0_ffee);
        for chunk in text::chunk_text(text, MAX_CHUNK_CHARS) {
            let normalized = text::normalize(&chunk, &|c| self.engine.reads(c));
            if normalized.is_empty() {
                continue;
            }
            let mut wav = self.engine.speak(&normalized, voice, speed, &mut rng)?;
            for s in wav.iter_mut() {
                *s = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
            }
            let mut wav = trim_silence(&wav, sample_rate as usize).to_vec();
            // The cuts can land mid-wave: fade the edges.
            let fade = (sample_rate as usize / 200).min(wav.len() / 2);
            for i in 0..fade {
                let gain = i as f32 / fade as f32;
                wav[i] *= gain;
                let last = wav.len() - 1 - i;
                wav[last] *= gain;
            }
            if !samples.is_empty() {
                samples.resize(samples.len() + (CHUNK_PAUSE * sample_rate as f32) as usize, 0.0);
            }
            samples.extend_from_slice(&wav);
        }
        if samples.is_empty() {
            return Err(VoiceError("nothing to synthesize: the text contains no speakable characters".into()));
        }
        normalize_peak(&mut samples);
        Ok(Audio { samples, sample_rate })
    }
}

/// Cut the dead air a model puts before and after short utterances (up to
/// a second), keeping a short margin. Silence inside the speech is kept.
fn trim_silence(wav: &[f32], sample_rate: usize) -> &[f32] {
    let frame = (sample_rate / 100).max(1);
    let peak = wav.iter().fold(0f32, |m, s| m.max(s.abs()));
    // Frame energy threshold: 38 dB below the peak.
    let threshold = (peak * SILENCE_RATIO).powi(2) * frame as f32;
    let loud = |f: &[f32]| f.iter().map(|s| s * s).sum::<f32>() > threshold;
    let Some(first) = wav.chunks(frame).position(loud) else { return wav };
    let last = wav.chunks(frame).rposition(loud).unwrap_or(first);
    let start = (first * frame).saturating_sub(LEAD_IN_MS * sample_rate / 1000);
    let end = ((last + 1) * frame + LEAD_OUT_MS * sample_rate / 1000).min(wav.len());
    &wav[start..end]
}

/// Scale so the loudest sample sits at `TARGET_PEAK`; the model's own level
/// is low (peaks around 0.2) and differs between voices.
fn normalize_peak(samples: &mut [f32]) {
    let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    if peak > 1e-4 {
        let gain = (TARGET_PEAK / peak).min(MAX_GAIN);
        samples.iter_mut().for_each(|s| *s *= gain);
    }
}

/// SplitMix64 with Box-Muller: plenty for sampling the initial noise, and a
/// fixed seed makes synthesis reproducible.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in (0, 1].
    fn uniform(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32 + 1.0) / 16_777_216.0
    }

    pub(crate) fn normal(&mut self) -> f32 {
        let (u1, u2) = (self.uniform(), self.uniform());
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f32::consts::PI * u2).cos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_standard_normal_and_reproducible() {
        let mut rng = Rng(42);
        let values: Vec<f32> = (0..50_000).map(|_| rng.normal()).collect();
        assert!(values.iter().all(|v| v.is_finite()));
        let mean = values.iter().sum::<f32>() / values.len() as f32;
        let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / values.len() as f32;
        assert!(mean.abs() < 0.02, "mean {mean}");
        assert!((var - 1.0).abs() < 0.03, "variance {var}");
        let mut again = Rng(42);
        assert_eq!(values[..8], (0..8).map(|_| again.normal()).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn trims_outer_silence_only() {
        let rate = 44_100;
        let tone = |n: usize| (0..n).map(|i| 0.2 * (i as f32 * 0.05).sin());
        // 0.8 s hiss-level noise, 0.3 s tone, 0.4 s gap, 0.3 s tone, 0.5 s silence.
        let mut wav: Vec<f32> = (0..rate * 8 / 10).map(|i| if i % 2 == 0 { 2e-4 } else { -2e-4 }).collect();
        wav.extend(tone(rate * 3 / 10));
        wav.extend(std::iter::repeat_n(0.0, rate * 4 / 10));
        wav.extend(tone(rate * 3 / 10));
        wav.extend(std::iter::repeat_n(0.0, rate / 2));
        let trimmed = trim_silence(&wav, rate);
        let expected = rate * (300 + 400 + 300 + LEAD_IN_MS + LEAD_OUT_MS) / 1000;
        assert!(trimmed.len().abs_diff(expected) <= rate / 50, "{} vs {expected}", trimmed.len());
        // Nothing to trim, all silence, empty: unchanged.
        let speech: Vec<f32> = tone(1000).collect();
        assert_eq!(trim_silence(&speech, rate).len(), 1000);
        assert_eq!(trim_silence(&[0.0; 5000], rate).len(), 5000);
        assert!(trim_silence(&[], rate).is_empty());
    }

    #[test]
    fn peak_normalisation_is_bounded() {
        let mut quiet = vec![0.0, 0.1, -0.2, 0.05];
        normalize_peak(&mut quiet);
        assert!((quiet[2] + TARGET_PEAK).abs() < 1e-6 && (quiet[1] - TARGET_PEAK / 2.0).abs() < 1e-6);
        let mut faint = vec![0.001, -0.002];
        normalize_peak(&mut faint);
        assert!((faint[1] + 0.002 * MAX_GAIN).abs() < 1e-6);
        let mut silent = vec![0.0; 4];
        normalize_peak(&mut silent);
        assert_eq!(silent, vec![0.0; 4]);
    }
}
