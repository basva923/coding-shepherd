//! Speech-to-text with NVIDIA Parakeet TDT: a FastConformer encoder over
//! log-mel features ([`crate::mel`]) and a "token and duration transducer"
//! decoder, decoded greedily. Both models this crate offers
//! ([`crate::SttModel`]) are this architecture, in the ONNX layout of
//! `onnx-asr`: `encoder-model*.onnx`, `decoder_joint-model*.onnx` (the
//! prediction network and the joint network in one) and `vocab.txt`.
//!
//! TDT greedy decoding: at each encoder frame the joint network gives the
//! next token and how many frames to move on. A real token is kept and
//! updates the decoder's state; the frame advances by the predicted
//! duration, or by one when nothing (blank) was predicted or too many
//! tokens came from one frame.

use std::path::Path;

use ort::session::Session;
use ort::value::{DynValue, TensorElementType, ValueType};

use crate::mel::{Mel, SAMPLE_RATE};
use crate::rt::{self, err};
use crate::{Result, VoiceError};

/// Longer input is split at a quiet moment: memory grows with the length
/// of a segment, and an utterance is rarely this long anyway.
const MAX_SEGMENT: usize = 20 * SAMPLE_RATE;
/// Shorter than this is not speech.
const MIN_SAMPLES: usize = SAMPLE_RATE / 10;
/// Peak level below which input is treated as silence (about -54 dBFS).
const SILENCE_PEAK: f32 = 0.002;
/// Silence added before and after the audio (0.1 s): a word that starts
/// right at the edge is otherwise easily lost.
const EDGE_PADDING: usize = SAMPLE_RATE / 10;
/// The durations a TDT model predicts, in encoder frames.
const DURATIONS: [usize; 5] = [0, 1, 2, 3, 4];
/// Tokens one frame may produce before the decoder is moved on.
const MAX_TOKENS_PER_FRAME: usize = 10;

/// The two LSTM states of the prediction network.
type States = (Vec<f32>, Vec<f32>);

pub(crate) struct Stt {
    mel: Mel,
    encoder: Session,
    decoder: Session,
    vocab: Vocab,
    /// Shape of each decoder state: `[layers, 1, hidden]`.
    state_shape: [usize; 3],
    /// The decoder takes its token as 64-bit integers (older exports).
    wide_targets: bool,
}

impl Stt {
    /// Load `encoder`, `decoder` and `vocab.txt` from `dir`; `mels` is the
    /// number of mel bins the encoder was trained on.
    pub(crate) fn load(dir: &Path, encoder: &str, decoder: &str, mels: usize, threads: usize) -> Result<Stt> {
        let vocab = Vocab::load(&dir.join("vocab.txt"))?;
        let encoder_session = rt::session(&dir.join(encoder), threads)?;
        let decoder_session = rt::session(&dir.join(decoder), threads)?;
        rt::require_inputs(&encoder_session, encoder, &["audio_signal", "length"])?;
        rt::require_inputs(&decoder_session, decoder, &["encoder_outputs", "targets", "target_length", "input_states_1", "input_states_2"])?;

        let mut state_shape = [0usize; 3];
        let mut wide_targets = false;
        for input in decoder_session.inputs() {
            if let ValueType::Tensor { shape, ty, .. } = input.dtype() {
                if input.name() == "input_states_1" && shape.len() == 3 && shape[0] > 0 && shape[2] > 0 {
                    state_shape = [shape[0] as usize, 1, shape[2] as usize];
                }
                if input.name() == "targets" {
                    wide_targets = *ty == TensorElementType::Int64;
                }
            }
        }
        if state_shape[0] == 0 {
            return Err(VoiceError(format!("{decoder}: cannot tell the shape of its state (not a Parakeet TDT decoder?)")));
        }
        Ok(Stt { mel: Mel::new(mels), encoder: encoder_session, decoder: decoder_session, vocab, state_shape, wide_targets })
    }

    pub(crate) fn transcribe(&mut self, samples: &[f32]) -> Result<String> {
        let mut text = String::new();
        for segment in split_segments(samples, MAX_SEGMENT) {
            let part = self.transcribe_segment(segment)?;
            if !part.is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&part);
            }
        }
        Ok(text)
    }

    fn transcribe_segment(&mut self, samples: &[f32]) -> Result<String> {
        if samples.len() < MIN_SAMPLES {
            return Ok(String::new());
        }
        let mut audio = vec![0f32; EDGE_PADDING];
        audio.extend(samples.iter().map(|&s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }));
        audio.resize(audio.len() + EDGE_PADDING, 0.0);
        if audio.iter().fold(0f32, |m, s| m.max(s.abs())) < SILENCE_PEAK {
            return Ok(String::new());
        }

        let (features, frames) = self.mel.features(&audio);
        if frames < 2 {
            return Ok(String::new());
        }
        let mels = features.len() / frames;
        let (encoded, width, length) = {
            let input = rt::tensor_f32(&[1, mels, frames], features)?;
            let lengths = rt::tensor_i64(&[1], vec![frames as i64])?;
            let mut outputs = self.encoder.run(ort::inputs!["audio_signal" => input, "length" => lengths]).map_err(|e| err("speech encoder failed", e))?;
            let encoded = outputs.remove("outputs").ok_or_else(|| VoiceError("speech encoder returned no outputs".into()))?;
            let (shape, data) = rt::extract_f32(&encoded, "speech encoder output")?;
            let length = match outputs.remove("encoded_lengths") {
                Some(value) => value.try_extract_tensor::<i64>().map_err(|e| err("encoded_lengths", e))?.1.first().copied().unwrap_or(0).max(0) as usize,
                None => shape.get(2).copied().unwrap_or(0),
            };
            // [1, width, frames]
            if shape.len() != 3 || shape[0] != 1 {
                return Err(VoiceError(format!("speech encoder: unexpected output shape {shape:?}")));
            }
            (transpose(&data, shape[1], shape[2]), shape[1], length.min(shape[2]))
        };

        let blank = self.vocab.blank;
        let state_len = self.state_shape.iter().product::<usize>();
        let mut states = (vec![0f32; state_len], vec![0f32; state_len]);
        let mut last = blank as i64;
        let mut tokens: Vec<usize> = Vec::new();
        let (mut t, mut emitted) = (0usize, 0usize);
        while t < length {
            let frame = &encoded[t * width..(t + 1) * width];
            let (logits, next) = self.step(frame, last, &states)?;
            let vocab = self.vocab.len();
            if logits.len() < vocab + DURATIONS.len() {
                return Err(VoiceError(format!("speech decoder: {} outputs for a vocabulary of {vocab}", logits.len())));
            }
            let token = argmax(&logits[..vocab]);
            let duration = DURATIONS[argmax(&logits[vocab..vocab + DURATIONS.len()])];
            if token != blank {
                tokens.push(token);
                last = token as i64;
                states = next;
                emitted += 1;
            }
            if duration > 0 {
                t += duration;
                emitted = 0;
            } else if token == blank || emitted >= MAX_TOKENS_PER_FRAME {
                t += 1;
                emitted = 0;
            }
        }
        Ok(self.vocab.decode(&tokens))
    }

    /// One run of the prediction and joint networks: logits and new state.
    fn step(&mut self, frame: &[f32], last: i64, states: &States) -> Result<(Vec<f32>, States)> {
        let width = frame.len();
        let encoder_output = rt::view_f32(&[1, width, 1], frame)?;
        let state_1 = rt::view_f32(&self.state_shape, &states.0)?;
        let state_2 = rt::view_f32(&self.state_shape, &states.1)?;
        let (targets, target_length): (DynValue, DynValue) = if self.wide_targets {
            (rt::tensor_i64(&[1, 1], vec![last])?.into_dyn(), rt::tensor_i64(&[1], vec![1])?.into_dyn())
        } else {
            (rt::tensor_i32(&[1, 1], vec![last as i32])?.into_dyn(), rt::tensor_i32(&[1], vec![1])?.into_dyn())
        };
        let mut outputs = self
            .decoder
            .run(ort::inputs![
                "encoder_outputs" => encoder_output,
                "targets" => targets,
                "target_length" => target_length,
                "input_states_1" => state_1,
                "input_states_2" => state_2,
            ])
            .map_err(|e| err("speech decoder failed", e))?;
        let take = |outputs: &mut ort::session::SessionOutputs, name: &str| -> Result<Vec<f32>> {
            let value = outputs.remove(name).ok_or_else(|| VoiceError(format!("speech decoder returned no {name}")))?;
            Ok(rt::extract_f32(&value, name)?.1)
        };
        let logits = take(&mut outputs, "outputs")?;
        let next = (take(&mut outputs, "output_states_1")?, take(&mut outputs, "output_states_2")?);
        Ok((logits, next))
    }
}

/// `[width][frames]` to `[frames][width]`, so each frame is contiguous.
fn transpose(data: &[f32], width: usize, frames: usize) -> Vec<f32> {
    let mut out = vec![0f32; data.len()];
    for w in 0..width {
        for f in 0..frames {
            out[f * width + w] = data[w * frames + f];
        }
    }
    out
}

fn argmax(values: &[f32]) -> usize {
    let mut best = 0;
    for (i, v) in values.iter().enumerate() {
        if *v > values[best] {
            best = i;
        }
    }
    best
}

/// Split long audio into pieces of at most `max` samples, cutting at the
/// quietest spot in the last few seconds of each piece so words stay whole.
fn split_segments(samples: &[f32], max: usize) -> Vec<&[f32]> {
    let window = SAMPLE_RATE / 5;
    let hop = SAMPLE_RATE / 20;
    let search = (6 * SAMPLE_RATE).min(max / 2);
    let mut segments = Vec::new();
    let mut rest = samples;
    while rest.len() > max {
        let mut cut = max;
        let mut quietest = f32::INFINITY;
        let mut start = max - search;
        while start + window <= max {
            let energy: f32 = rest[start..start + window].iter().map(|s| s * s).sum();
            if energy < quietest {
                quietest = energy;
                cut = start + window / 2;
            }
            start += hop;
        }
        let (head, tail) = rest.split_at(cut);
        segments.push(head);
        rest = tail;
    }
    segments.push(rest);
    segments
}

/// The model's SentencePiece vocabulary, from `vocab.txt` (`<piece> <id>`
/// per line). `▁` starts a word; `<blk>` is the blank; other `<…>` pieces
/// are special tokens and never part of the text.
struct Vocab {
    pieces: Vec<Option<String>>,
    blank: usize,
}

impl Vocab {
    fn load(path: &Path) -> Result<Vocab> {
        let text = std::fs::read_to_string(path).map_err(|e| err(&format!("cannot read {}", path.display()), e))?;
        Vocab::parse(&text).map_err(|e| VoiceError(format!("{}: {e}", path.display())))
    }

    fn parse(text: &str) -> std::result::Result<Vocab, String> {
        let mut pieces: Vec<Option<String>> = Vec::new();
        let mut blank = None;
        for (number, line) in text.lines().enumerate() {
            let Some((piece, id)) = line.rsplit_once(' ') else {
                if line.trim().is_empty() {
                    continue;
                }
                return Err(format!("line {} is not `<piece> <id>`", number + 1));
            };
            let id: usize = id.trim().parse().map_err(|_| format!("line {}: bad id", number + 1))?;
            if id > 1_000_000 {
                return Err(format!("line {}: id out of range", number + 1));
            }
            if pieces.len() <= id {
                pieces.resize(id + 1, None);
            }
            if piece == "<blk>" {
                blank = Some(id);
            }
            let special = piece.starts_with('<') && piece.ends_with('>') && piece.len() > 2;
            pieces[id] = (!special).then(|| piece.replace('▁', " "));
        }
        let blank = blank.unwrap_or(pieces.len().saturating_sub(1));
        if pieces.len() < 2 {
            return Err("no vocabulary".into());
        }
        Ok(Vocab { pieces, blank })
    }

    fn len(&self) -> usize {
        self.pieces.len()
    }

    fn decode(&self, ids: &[usize]) -> String {
        let text: String = ids.iter().filter_map(|&id| self.pieces.get(id).and_then(|p| p.as_deref())).collect();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOCAB: &str = "<unk> 0\n▁The 1\n▁build 2\n▁pass 3\ned 4\n. 5\n<|nospeech|> 6\n▁café 7\n<blk> 8\n";

    #[test]
    fn the_vocabulary_decodes_words_and_skips_special_tokens() {
        let vocab = Vocab::parse(VOCAB).unwrap();
        assert_eq!((vocab.len(), vocab.blank), (9, 8));
        assert_eq!(vocab.decode(&[1, 2, 3, 4, 5]), "The build passed.");
        assert_eq!(vocab.decode(&[0, 6, 7, 8, 999]), "café");
        assert_eq!(vocab.decode(&[]), "");
    }

    #[test]
    fn a_wrong_vocabulary_is_refused() {
        assert!(Vocab::parse("").is_err());
        assert!(Vocab::parse("nonsense").is_err());
        assert!(Vocab::parse("▁a x\n").is_err());
        assert!(Vocab::parse("▁a 99999999999\n").is_err());
    }

    #[test]
    fn frames_become_contiguous() {
        // width 2, frames 3: [[a b c] [d e f]] -> [a d b e c f]
        assert_eq!(transpose(&[1., 2., 3., 4., 5., 6.], 2, 3), vec![1., 4., 2., 5., 3., 6.]);
    }

    #[test]
    fn long_audio_is_split_at_quiet_spots() {
        // 50 s of "speech" with silent gaps around 17 s and 35 s.
        let mut audio = vec![0.3f32; 50 * SAMPLE_RATE];
        for gap in [17 * SAMPLE_RATE, 35 * SAMPLE_RATE] {
            audio[gap..gap + SAMPLE_RATE / 2].fill(0.0);
        }
        let segments = split_segments(&audio, MAX_SEGMENT);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments.iter().map(|s| s.len()).sum::<usize>(), audio.len());
        assert!(segments.iter().all(|s| s.len() <= MAX_SEGMENT));
        let first_cut = segments[0].len();
        assert!((17 * SAMPLE_RATE..17 * SAMPLE_RATE + SAMPLE_RATE / 2).contains(&first_cut), "cut at {first_cut}");
        assert_eq!(split_segments(&audio[..1000], MAX_SEGMENT).len(), 1);
        assert_eq!(split_segments(&[], MAX_SEGMENT).len(), 1);
    }

    /// Needs the runtime but no model: bad files must give errors, not panics.
    #[test]
    fn load_fails_cleanly_on_missing_or_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("shepherd-voice-test-{}-stt", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = ["vocab.txt", "encoder.onnx", "decoder.onnx"].map(|f| dir.join(f));
        let load = || Stt::load(&dir, "encoder.onnx", "decoder.onnx", 80, 1).err().expect("must fail").0;

        assert!(load().contains("vocab.txt"));
        std::fs::write(&files[0], "nonsense").unwrap();
        assert!(load().contains("vocab.txt"));
        std::fs::write(&files[0], VOCAB).unwrap();
        let e = load();
        assert!(e.contains("encoder.onnx") && e.contains("not found"), "{e}");
        std::fs::write(&files[1], b"this is not an onnx model").unwrap();
        let e = load();
        assert!(e.contains("cannot load model") && e.contains("encoder.onnx"), "{e}");

        for f in &files {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&dir);
    }
}
