//! Text-to-speech with Kokoro 82M (v1.0): one network from phonemes and a
//! voice's style vector to a 24 kHz waveform. The text is turned into
//! phonemes here (`phonemes.rs`); the model's alphabet comes with it, in
//! `tokenizer.json`.

use std::collections::HashMap;
use std::path::Path;

use ort::session::Session;

use crate::json::Json;
use crate::phonemes::Phonemizer;
use crate::rt::{self, err};
use crate::tts::{Engine, Rng};
use crate::{Result, VoiceError};

const SAMPLE_RATE: u32 = 24_000;
/// Width of a style vector.
const STYLE: usize = 256;
/// A voice file holds one style vector per number of phonemes, up to this many.
const MAX_PHONEMES: usize = 510;
/// The voice its makers rate best.
const DEFAULT_VOICE: &str = "af_heart";

struct Voice {
    name: String,
    /// `MAX_PHONEMES` style vectors, one after the other.
    styles: Vec<f32>,
}

pub(crate) struct Kokoro {
    model: Session,
    /// Phoneme or punctuation mark → token id.
    alphabet: HashMap<char, i64>,
    voices: Vec<Voice>,
    phonemizer: Phonemizer,
}

impl Kokoro {
    pub(crate) fn load(dir: &Path, threads: usize) -> Result<Kokoro> {
        let tokenizer_path = dir.join("tokenizer.json");
        let source = std::fs::read_to_string(&tokenizer_path).map_err(|e| VoiceError(format!("cannot read {}: {e}", tokenizer_path.display())))?;
        let tokenizer = Json::parse(&source).map_err(|e| VoiceError(format!("{}: {e}", tokenizer_path.display())))?;
        let mut alphabet = HashMap::new();
        if let Some(Json::Obj(vocab)) = tokenizer.get("model").and_then(|model| model.get("vocab")) {
            for (symbol, id) in vocab {
                let mut chars = symbol.chars();
                if let (Some(c), None, Some(id)) = (chars.next(), chars.next(), id.as_f64()) {
                    alphabet.insert(c, id as i64);
                }
            }
        }
        // Token 0 pads both ends; it is not something to say.
        alphabet.retain(|_, id| *id > 0);
        if alphabet.len() < 40 {
            return Err(VoiceError(format!("{}: not a phoneme alphabet", tokenizer_path.display())));
        }

        // Every `<name>.bin` in voices/ is a voice.
        let voices_dir = dir.join("voices");
        let mut names: Vec<String> = std::fs::read_dir(&voices_dir)
            .map_err(|e| VoiceError(format!("cannot read {}: {e}", voices_dir.display())))?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter_map(|file| file.strip_suffix(".bin").map(str::to_string))
            .collect();
        names.sort();
        let mut voices = Vec::with_capacity(names.len());
        for name in names {
            let path = voices_dir.join(format!("{name}.bin"));
            let bytes = std::fs::read(&path).map_err(|e| VoiceError(format!("cannot read {}: {e}", path.display())))?;
            if bytes.len() != MAX_PHONEMES * STYLE * 4 {
                return Err(VoiceError(format!("{}: not a voice ({} bytes)", path.display(), bytes.len())));
            }
            let styles = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            voices.push(Voice { name, styles });
        }
        if voices.is_empty() {
            return Err(VoiceError(format!("no voices found in {}", voices_dir.display())));
        }

        let phonemizer = Phonemizer::load(&dir.join("us_gold.json"), &dir.join("us_silver.json"))?;
        let model = rt::session(&dir.join("model.onnx"), threads)?;
        rt::require_inputs(&model, "model.onnx", &["input_ids", "style", "speed"])?;
        Ok(Kokoro { model, alphabet, voices, phonemizer })
    }
}

impl Engine for Kokoro {
    fn voices(&self) -> Vec<String> {
        self.voices.iter().map(|v| v.name.clone()).collect()
    }

    fn default_voice(&self) -> &'static str {
        DEFAULT_VOICE
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    /// The phonemiser reads plain English text.
    fn reads(&self, c: char) -> bool {
        c.is_ascii()
    }

    fn speak(&mut self, normalized: &str, voice: usize, speed: f32, _rng: &mut Rng) -> Result<Vec<f32>> {
        let phonemes = self.phonemizer.phonemize(normalized);
        let mut ids: Vec<i64> = phonemes.chars().filter_map(|c| self.alphabet.get(&c).copied()).take(MAX_PHONEMES).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // The style depends on how much there is to say.
        let style_at = (ids.len() - 1).min(MAX_PHONEMES - 1) * STYLE;
        let style = &self.voices[voice].styles[style_at..style_at + STYLE];
        ids.insert(0, 0);
        ids.push(0);
        let outputs = self
            .model
            .run(ort::inputs![
                "input_ids" => rt::view_i64(&[1, ids.len()], &ids)?,
                "style" => rt::view_f32(&[1, STYLE], style)?,
                "speed" => rt::view_f32(&[1], &[speed])?,
            ])
            .map_err(|e| err("speech model failed", e))?;
        Ok(rt::extract_f32(&outputs[0], "speech model output")?.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_fails_cleanly_on_missing_or_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("shepherd-voice-test-{}-kokoro", std::process::id()));
        let voices = dir.join("voices");
        std::fs::create_dir_all(&voices).unwrap();
        let files = [dir.join("tokenizer.json"), voices.join("x.bin")];

        let e = Kokoro::load(&dir, 1).err().expect("empty directory").0;
        assert!(e.contains("tokenizer.json"), "{e}");
        std::fs::write(&files[0], r#"{"model": {"vocab": {"$": 0, "a": 43}}}"#).unwrap();
        let e = Kokoro::load(&dir, 1).err().expect("no alphabet").0;
        assert!(e.contains("not a phoneme alphabet"), "{e}");
        let vocab: Vec<String> = ('a'..='z').chain('A'..='Z').enumerate().map(|(i, c)| format!("\"{c}\": {}", i + 1)).collect();
        std::fs::write(&files[0], format!("{{\"model\": {{\"vocab\": {{{}}}}}}}", vocab.join(", "))).unwrap();
        let e = Kokoro::load(&dir, 1).err().expect("no voices").0;
        assert!(e.contains("no voices"), "{e}");
        std::fs::write(&files[1], [0u8; 100]).unwrap();
        let e = Kokoro::load(&dir, 1).err().expect("corrupt voice").0;
        assert!(e.contains("x.bin") && e.contains("not a voice"), "{e}");
        std::fs::write(&files[1], vec![0u8; MAX_PHONEMES * STYLE * 4]).unwrap();
        let e = Kokoro::load(&dir, 1).err().expect("no lexicon").0;
        assert!(e.contains("us_gold.json"), "{e}");

        for f in &files {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&voices);
        let _ = std::fs::remove_dir(&dir);
    }
}
