//! Text-to-speech with Supertonic (Supertone): character ids go through a
//! duration predictor and a text encoder, a flow-matching vector estimator
//! denoises a latent in a few steps, and a vocoder turns it into a waveform.
//! A port of the essentials of the reference `helper.py`.

use std::path::Path;

use ort::session::Session;

use crate::json::Json;
use crate::rt::{self, err};
use crate::text;
use crate::{Audio, Result, TtsOptions, VoiceError};

/// Flow-matching steps (the reference default for this model). Measured by
/// transcribing the output again: 2-3 steps lose words noticeably more
/// often, 4 to 8 steps are indistinguishable.
const DEFAULT_STEPS: usize = 5;
/// How much faster than the raw duration prediction "speed 1.0" speaks. The
/// reference uses 1.05; at that pace short sentences often come out with
/// skipped or repeated words and up to a second of dead air. 20% faster
/// (about 160 words per minute) more than halved those failures in round
/// trip tests without hurting long sentences.
const BASE_SPEED: f32 = 1.05 * 1.2;
/// Longest text handed to the model in one go, in characters.
const MAX_CHUNK_CHARS: usize = 300;
/// Pause between chunks, in seconds.
const CHUNK_PAUSE: f32 = 0.3;
const LANGUAGE: &str = "en";
/// Frames quieter than this fraction of the peak count as silence.
const SILENCE_RATIO: f32 = 0.0125;
/// Silence kept before the first and after the last sound.
const LEAD_IN_MS: usize = 40;
const LEAD_OUT_MS: usize = 120;
/// Output level: loudest sample after normalisation, and the gain limit.
const TARGET_PEAK: f32 = 0.9;
const MAX_GAIN: f32 = 10.0;
/// The voice with the fewest round-trip errors in testing.
const DEFAULT_VOICE: &str = "F1";

struct Style {
    name: String,
    /// Style tokens for the text encoder / vector estimator, with shape.
    ttl: Vec<f32>,
    ttl_shape: [usize; 3],
    /// Style tokens for the duration predictor, with shape.
    dp: Vec<f32>,
    dp_shape: [usize; 3],
}

pub(crate) struct Tts {
    duration_predictor: Session,
    text_encoder: Session,
    vector_estimator: Session,
    vocoder: Session,
    /// Unicode code point -> model character id (negative = unsupported).
    indexer: Vec<i64>,
    styles: Vec<Style>,
    sample_rate: u32,
    /// Waveform samples per latent frame.
    chunk_size: usize,
    /// Channels of the (compressed) latent.
    latent_channels: usize,
    steps: usize,
}

fn read_json(path: &Path) -> Result<Json> {
    let text = std::fs::read_to_string(path).map_err(|e| VoiceError(format!("cannot read {}: {e}", path.display())))?;
    Json::parse(&text).map_err(|e| VoiceError(format!("{}: {e}", path.display())))
}

fn load_style(path: &Path, name: &str) -> Result<Style> {
    let json = read_json(path)?;
    let tensor = |key: &str| -> Result<(Vec<f32>, [usize; 3])> {
        let bad = || VoiceError(format!("{}: malformed `{key}` tensor", path.display()));
        let node = json.get(key).ok_or_else(bad)?;
        let dims: Vec<usize> = node.get("dims").and_then(Json::as_array).ok_or_else(bad)?.iter().filter_map(Json::as_f64).map(|d| d as usize).collect();
        let mut data = Vec::new();
        node.get("data").ok_or_else(bad)?.flatten_f32(&mut data);
        if dims.len() != 3 || dims[0] != 1 || data.is_empty() || data.len() != dims.iter().product::<usize>() {
            return Err(bad());
        }
        Ok((data, [dims[0], dims[1], dims[2]]))
    };
    let (ttl, ttl_shape) = tensor("style_ttl")?;
    let (dp, dp_shape) = tensor("style_dp")?;
    Ok(Style { name: name.to_string(), ttl, ttl_shape, dp, dp_shape })
}

impl Tts {
    pub(crate) fn load(dir: &Path, threads: usize) -> Result<Tts> {
        let config_path = dir.join("tts.json");
        let config = read_json(&config_path)?;
        let number = |section: &str, key: &str| -> Result<usize> {
            config
                .get(section)
                .and_then(|s| s.get(key))
                .and_then(Json::as_f64)
                .filter(|v| *v >= 1.0 && *v <= 1e6)
                .map(|v| v as usize)
                .ok_or_else(|| VoiceError(format!("{}: missing or invalid {section}.{key}", config_path.display())))
        };
        let sample_rate = number("ae", "sample_rate")? as u32;
        let base_chunk_size = number("ae", "base_chunk_size")?;
        let compress = number("ttl", "chunk_compress_factor")?;
        let latent_dim = number("ttl", "latent_dim")?;

        let indexer_path = dir.join("unicode_indexer.json");
        let indexer: Vec<i64> = read_json(&indexer_path)?.as_array().unwrap_or(&[]).iter().map(|v| v.as_f64().unwrap_or(-1.0) as i64).collect();
        if !indexer.iter().any(|&id| id >= 0) {
            return Err(VoiceError(format!("{}: not a character index table", indexer_path.display())));
        }

        // Every `<name>.json` in voices/ is a voice.
        let voices_dir = dir.join("voices");
        let mut names: Vec<String> = std::fs::read_dir(&voices_dir)
            .map_err(|e| VoiceError(format!("cannot read {}: {e}", voices_dir.display())))?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter_map(|file| file.strip_suffix(".json").map(str::to_string))
            .collect();
        names.sort();
        let mut styles = Vec::with_capacity(names.len());
        for name in &names {
            styles.push(load_style(&voices_dir.join(format!("{name}.json")), name)?);
        }
        if styles.is_empty() {
            return Err(VoiceError(format!("no voice styles found in {}", voices_dir.display())));
        }

        let duration_predictor = rt::session(&dir.join("duration_predictor.onnx"), threads)?;
        let text_encoder = rt::session(&dir.join("text_encoder.onnx"), threads)?;
        let vector_estimator = rt::session(&dir.join("vector_estimator.onnx"), threads)?;
        let vocoder = rt::session(&dir.join("vocoder.onnx"), threads)?;
        rt::require_inputs(&duration_predictor, "duration_predictor.onnx", &["text_ids", "style_dp", "text_mask"])?;
        rt::require_inputs(&text_encoder, "text_encoder.onnx", &["text_ids", "style_ttl", "text_mask"])?;
        rt::require_inputs(
            &vector_estimator,
            "vector_estimator.onnx",
            &["noisy_latent", "text_emb", "style_ttl", "latent_mask", "text_mask", "current_step", "total_step"],
        )?;
        rt::require_inputs(&vocoder, "vocoder.onnx", &["latent"])?;

        let steps = std::env::var("SHEPHERD_VOICE_TTS_STEPS").ok().and_then(|v| v.parse().ok()).filter(|n| (1..=32).contains(n)).unwrap_or(DEFAULT_STEPS);
        Ok(Tts {
            duration_predictor,
            text_encoder,
            vector_estimator,
            vocoder,
            indexer,
            styles,
            sample_rate,
            chunk_size: base_chunk_size * compress,
            latent_channels: latent_dim * compress,
            steps,
        })
    }

    pub(crate) fn voices(&self) -> Vec<String> {
        self.styles.iter().map(|s| s.name.clone()).collect()
    }

    fn style_index(&self, voice: &str) -> Result<usize> {
        let wanted = if voice.trim().is_empty() { DEFAULT_VOICE } else { voice.trim() };
        if let Some(i) = self.styles.iter().position(|s| s.name.eq_ignore_ascii_case(wanted)) {
            return Ok(i);
        }
        if voice.trim().is_empty() {
            return Ok(0);
        }
        Err(VoiceError(format!("unknown voice `{voice}` (available: {})", self.voices().join(", "))))
    }

    fn char_id(&self, c: char) -> Option<i64> {
        self.indexer.get(c as usize).copied().filter(|&id| id >= 0)
    }

    pub(crate) fn synthesize(&mut self, text: &str, opts: &TtsOptions) -> Result<Audio> {
        let style = self.style_index(&opts.voice)?;
        let speed = if opts.speed.is_finite() { opts.speed.clamp(0.5, 2.0) } else { 1.0 };

        let mut samples: Vec<f32> = Vec::new();
        let mut rng = Rng(0x5eed_0fc0_ffee);
        for chunk in text::chunk_text(text, MAX_CHUNK_CHARS) {
            let normalized = text::normalize(&chunk, &|c| self.char_id(c).is_some());
            if normalized.is_empty() {
                continue;
            }
            let wav = self.synthesize_chunk(&normalized, style, speed, &mut rng)?;
            if !samples.is_empty() {
                samples.resize(samples.len() + (CHUNK_PAUSE * self.sample_rate as f32) as usize, 0.0);
            }
            samples.extend_from_slice(&wav);
        }
        if samples.is_empty() {
            return Err(VoiceError("nothing to synthesize: the text contains no speakable characters".into()));
        }
        normalize_peak(&mut samples);
        Ok(Audio { samples, sample_rate: self.sample_rate })
    }

    /// Run the four models for one normalised chunk of text.
    fn synthesize_chunk(&mut self, normalized: &str, style: usize, speed: f32, rng: &mut Rng) -> Result<Vec<f32>> {
        // Multilingual releases expect the text wrapped in a language tag; the
        // original English-only model has no `<` in its alphabet.
        let tagged = if self.char_id('<').is_some() { format!("<{LANGUAGE}>{normalized}</{LANGUAGE}>") } else { normalized.to_string() };
        let text_ids: Vec<i64> = tagged.chars().filter_map(|c| self.char_id(c)).collect();
        let n = text_ids.len();
        let text_mask = vec![1f32; n];
        let style = &self.styles[style];

        let seconds = {
            let outputs = self
                .duration_predictor
                .run(ort::inputs![
                    "text_ids" => rt::view_i64(&[1, n], &text_ids)?,
                    "style_dp" => rt::view_f32(&style.dp_shape, &style.dp)?,
                    "text_mask" => rt::view_f32(&[1, 1, n], &text_mask)?,
                ])
                .map_err(|e| err("duration predictor failed", e))?;
            let (_, data) = rt::extract_f32(&outputs[0], "duration predictor output")?;
            data.first().copied().unwrap_or(0.0) / (speed * BASE_SPEED)
        };
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err(VoiceError(format!("duration predictor returned an invalid duration ({seconds})")));
        }
        // Guard against a runaway prediction: nobody speaks slower than 1 char/s.
        let seconds = seconds.min(n as f32 + 2.0);

        let (emb_shape, text_emb) = {
            let outputs = self
                .text_encoder
                .run(ort::inputs![
                    "text_ids" => rt::view_i64(&[1, n], &text_ids)?,
                    "style_ttl" => rt::view_f32(&style.ttl_shape, &style.ttl)?,
                    "text_mask" => rt::view_f32(&[1, 1, n], &text_mask)?,
                ])
                .map_err(|e| err("text encoder failed", e))?;
            rt::extract_f32(&outputs[0], "text encoder output")?
        };

        let wav_len = (seconds * self.sample_rate as f32) as usize;
        let frames = wav_len.div_ceil(self.chunk_size).max(1);
        let latent_shape = [1, self.latent_channels, frames];
        let latent_mask = vec![1f32; frames];
        let mut latent: Vec<f32> = (0..self.latent_channels * frames).map(|_| rng.normal()).collect();
        let total = [self.steps as f32];
        for step in 0..self.steps {
            let current = [step as f32];
            let outputs = self
                .vector_estimator
                .run(ort::inputs![
                    "noisy_latent" => rt::view_f32(&latent_shape, &latent)?,
                    "text_emb" => rt::view_f32(&emb_shape, &text_emb)?,
                    "style_ttl" => rt::view_f32(&style.ttl_shape, &style.ttl)?,
                    "latent_mask" => rt::view_f32(&[1, 1, frames], &latent_mask)?,
                    "text_mask" => rt::view_f32(&[1, 1, n], &text_mask)?,
                    "current_step" => rt::view_f32(&[1], &current)?,
                    "total_step" => rt::view_f32(&[1], &total)?,
                ])
                .map_err(|e| err("vector estimator failed", e))?;
            let (shape, next) = rt::extract_f32(&outputs[0], "vector estimator output")?;
            if shape != latent_shape {
                return Err(VoiceError(format!("vector estimator returned shape {shape:?}, expected {latent_shape:?}")));
            }
            latent = next;
        }

        let mut wav = {
            let outputs = self.vocoder.run(ort::inputs!["latent" => rt::view_f32(&latent_shape, &latent)?]).map_err(|e| err("vocoder failed", e))?;
            rt::extract_f32(&outputs[0], "vocoder output")?.1
        };
        wav.truncate(wav_len.max(1));
        for s in wav.iter_mut() {
            *s = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
        }
        let mut wav = trim_silence(&wav, self.sample_rate as usize).to_vec();
        // The cuts can land mid-wave: fade the edges.
        let fade = (self.sample_rate as usize / 200).min(wav.len() / 2);
        for i in 0..fade {
            let gain = i as f32 / fade as f32;
            wav[i] *= gain;
            let last = wav.len() - 1 - i;
            wav[last] *= gain;
        }
        Ok(wav)
    }
}

/// Cut the dead air the model puts before and after short utterances (up to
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
struct Rng(u64);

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

    fn normal(&mut self) -> f32 {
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

    #[test]
    fn load_fails_cleanly_on_missing_or_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("shepherd-voice-test-{}-tts", std::process::id()));
        let voices = dir.join("voices");
        std::fs::create_dir_all(&voices).unwrap();
        let files = [dir.join("tts.json"), dir.join("unicode_indexer.json"), voices.join("X1.json")];

        let e = Tts::load(&dir, 1).err().expect("empty directory").0;
        assert!(e.contains("tts.json"), "{e}");
        std::fs::write(&files[0], r#"{"ae": {"sample_rate": 44100}}"#).unwrap();
        let e = Tts::load(&dir, 1).err().expect("incomplete config").0;
        assert!(e.contains("ae.base_chunk_size"), "{e}");
        std::fs::write(&files[0], r#"{"ae": {"sample_rate": 44100, "base_chunk_size": 512}, "ttl": {"chunk_compress_factor": 6, "latent_dim": 24}}"#).unwrap();
        std::fs::write(&files[1], "[-1, -1]").unwrap();
        let e = Tts::load(&dir, 1).err().expect("empty index").0;
        assert!(e.contains("unicode_indexer.json"), "{e}");
        std::fs::write(&files[1], "[-1, 0, 1]").unwrap();
        let e = Tts::load(&dir, 1).err().expect("no voices").0;
        assert!(e.contains("no voice styles"), "{e}");
        std::fs::write(&files[2], r#"{"style_ttl": {"dims": [1, 2, 2], "data": [[[1, 2], [3]]]}}"#).unwrap();
        let e = Tts::load(&dir, 1).err().expect("malformed voice").0;
        assert!(e.contains("X1.json") && e.contains("style_ttl"), "{e}");
        std::fs::write(&files[2], r#"{"style_ttl": {"dims": [1, 1, 2], "data": [[[1, 2]]]}, "style_dp": {"dims": [1, 1, 1], "data": [[[3]]]}}"#).unwrap();
        let e = Tts::load(&dir, 1).err().expect("missing models").0;
        assert!(e.contains("duration_predictor.onnx") && e.contains("not found"), "{e}");

        for f in &files {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&voices);
        let _ = std::fs::remove_dir(&dir);
    }
}
