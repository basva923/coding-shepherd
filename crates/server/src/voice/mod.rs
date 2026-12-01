//! Voice: speech-to-text and text-to-speech on the server's own CPU.
//!
//! Two ways to use it:
//! - asynchronous: `POST /api/voice/stt` turns a recorded clip into text for
//!   the composer, `POST /api/voice/tts` reads a message aloud;
//! - live: a hands-free conversation with one session (`live.rs`), whose
//!   turn-taking is `dialogue.rs`.
//!
//! This module is the engines: which models are loaded, and the two things
//! everything else asks of them — [`VoiceService::transcribe`] and
//! [`VoiceService::synthesize`]. Whatever recognises or speaks later (a
//! streaming recogniser, another voice) goes behind those two.
//!
//! Audio never leaves the machines involved: browser → this server.
//! Models are downloaded once, on the user's request, into the data
//! directory.

pub mod dialogue;
pub mod live;
pub mod text;

use crate::app::app;
use crate::http::{Api, ApiError, body, finish};
use salvo::http::header::CONTENT_TYPE;
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use text::speakable;

/// Input sample rate expected from browsers (mono, 16-bit little endian).
pub const INPUT_RATE: usize = 16_000;
/// Longest utterance accepted, in seconds.
pub const MAX_UTTERANCE_SECS: usize = 90;
const MAX_TTS_CHARS: usize = 4000;

#[cfg(feature = "voice")]
type Engine = shepherd_voice::Voice;
#[cfg(not(feature = "voice"))]
struct Engine;

#[cfg_attr(not(feature = "voice"), allow(dead_code))]
enum State {
    Off,
    Loading(String),
    Ready(Arc<Engine>),
    Failed(String),
}

pub struct VoiceService {
    model_dir: PathBuf,
    state: RwLock<State>,
    /// The live conversations that are open.
    pub live: live::Live,
}

/// Mono float samples with their rate.
pub struct Speech {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl VoiceService {
    pub fn new(model_dir: PathBuf) -> Self {
        Self { model_dir, state: RwLock::new(State::Off), live: live::Live::default() }
    }

    fn marker(&self) -> PathBuf {
        self.model_dir.join(".enabled")
    }

    /// Load the models at start-up if the user enabled voice before.
    pub fn autostart(&'static self) {
        if self.marker().is_file() {
            self.enable("", "");
        }
    }

    /// The models in use, or chosen last: speech recognition, then speech
    /// synthesis. The marker file holds their ids, separated by a space
    /// (one written by an earlier version only names the first).
    fn chosen(&self) -> (String, String) {
        let marker = std::fs::read_to_string(self.marker()).unwrap_or_default();
        let mut ids = marker.split_whitespace();
        (ids.next().unwrap_or(DEFAULT_STT).to_owned(), ids.next().unwrap_or(DEFAULT_TTS).to_owned())
    }

    pub fn status(&self) -> Value {
        let available = cfg!(feature = "voice");
        let mut status = match &*self.state.read().unwrap() {
            State::Off => json!({"available": available, "state": "off"}),
            State::Loading(progress) => json!({"available": available, "state": "loading", "progress": progress}),
            State::Failed(error) => json!({"available": available, "state": "failed", "error": error}),
            State::Ready(engine) => json!({"available": available, "state": "ready", "voices": voices(engine)}),
        };
        let (stt, tts) = self.chosen();
        status["stt"] = json!(stt);
        status["stt_models"] = stt_models();
        status["tts"] = json!(tts);
        status["tts_models"] = tts_models();
        status
    }

    fn engine(&self) -> Result<Arc<Engine>, ApiError> {
        match &*self.state.read().unwrap() {
            State::Ready(engine) => Ok(engine.clone()),
            State::Loading(_) => Err(ApiError::unavailable("voice models are still loading")),
            State::Failed(error) => Err(ApiError::unavailable(format!("voice is unavailable: {error}"))),
            State::Off => Err(ApiError::unavailable("voice is not enabled yet")),
        }
    }

    /// Download (first time) and load the models in the background: the
    /// speech recognition model `stt` and the speech synthesis model `tts`
    /// (ids from `stt_models` and `tts_models`; empty keeps the one chosen
    /// before). Choosing another model while voice is on unloads the ones
    /// in use first: holding both would double the memory voice needs, for
    /// the few seconds a switch takes.
    #[cfg(feature = "voice")]
    pub fn enable(&'static self, stt: &str, tts: &str) {
        let current = self.chosen();
        let stt = shepherd_voice::SttModel::from_id(if stt.is_empty() { &current.0 } else { stt }).unwrap_or_default();
        let tts = shepherd_voice::TtsModel::from_id(if tts.is_empty() { &current.1 } else { tts }).unwrap_or_default();
        {
            let mut state = self.state.write().unwrap();
            match &*state {
                State::Loading(_) => return,
                State::Ready(_) if current.0 == stt.id() && current.1 == tts.id() => return,
                _ => *state = State::Loading("starting".into()),
            }
        }
        tokio::task::spawn_blocking(move || {
            let config = shepherd_voice::VoiceConfig {
                model_dir: self.model_dir.clone(),
                threads: 0,
                stt,
                tts,
                download_env: shepherd_protocol::proxy::current().env_vars(),
            };
            let progress = |line: &str| {
                shepherd_protocol::info!("voice: {line}");
                *self.state.write().unwrap() = State::Loading(line.to_owned());
                app().hub.notice(None, "voice", line);
            };
            let loaded =
                std::fs::create_dir_all(&self.model_dir).map_err(|e| e.to_string()).and_then(|_| Engine::load(&config, &progress).map_err(|e| e.to_string()));
            let next = match loaded {
                Ok(engine) => {
                    let _ = std::fs::write(self.marker(), format!("{} {}", stt.id(), tts.id()));
                    shepherd_protocol::info!("voice: ready");
                    State::Ready(Arc::new(engine))
                }
                Err(error) => {
                    shepherd_protocol::error!("voice: {error}");
                    State::Failed(error)
                }
            };
            *self.state.write().unwrap() = next;
            app().hub.notice(None, "voice", "status");
        });
    }

    #[cfg(not(feature = "voice"))]
    pub fn enable(&'static self, _stt: &str, _tts: &str) {
        *self.state.write().unwrap() = State::Failed("this build does not include voice support".into());
    }

    pub async fn transcribe(&self, samples: Vec<f32>) -> Result<String, ApiError> {
        let engine = self.engine()?;
        tokio::task::spawn_blocking(move || transcribe(&engine, &samples)).await.map_err(|e| ApiError::internal(e.to_string()))?.map_err(ApiError::internal)
    }

    pub async fn synthesize(&self, text: String, voice: String, speed: f32) -> Result<Speech, ApiError> {
        let engine = self.engine()?;
        tokio::task::spawn_blocking(move || synthesize(&engine, &text, &voice, speed))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?
            .map_err(ApiError::internal)
    }
}

/// The models voice starts with.
const DEFAULT_STT: &str = "parakeet-110m";
const DEFAULT_TTS: &str = "supertonic-2";

#[cfg(feature = "voice")]
fn stt_models() -> Value {
    shepherd_voice::SttModel::ALL.iter().map(|m| json!({"id": m.id(), "name": m.name(), "download_mb": m.download_size() / 1_000_000})).collect()
}
#[cfg(not(feature = "voice"))]
fn stt_models() -> Value {
    json!([])
}

#[cfg(feature = "voice")]
fn tts_models() -> Value {
    shepherd_voice::TtsModel::ALL.iter().map(|m| json!({"id": m.id(), "name": m.name(), "download_mb": m.download_size() / 1_000_000})).collect()
}
#[cfg(not(feature = "voice"))]
fn tts_models() -> Value {
    json!([])
}

#[cfg(feature = "voice")]
fn voices(engine: &Engine) -> Vec<String> {
    engine.voices()
}
#[cfg(feature = "voice")]
fn transcribe(engine: &Engine, samples: &[f32]) -> Result<String, String> {
    engine.transcribe(samples).map(|text| text.trim().to_owned()).map_err(|e| e.to_string())
}
#[cfg(feature = "voice")]
fn synthesize(engine: &Engine, text: &str, voice: &str, speed: f32) -> Result<Speech, String> {
    // Each model has voices of its own, and a browser remembers the one it
    // chose: a voice this model lacks is the default voice, not an error.
    let voice = if engine.voices().iter().any(|name| name.eq_ignore_ascii_case(voice)) { voice } else { "" };
    let options = shepherd_voice::TtsOptions { voice: voice.to_owned(), speed: if speed.is_finite() { speed.clamp(0.5, 2.0) } else { 1.0 } };
    engine.synthesize(text, &options).map(|audio| Speech { samples: audio.samples, sample_rate: audio.sample_rate }).map_err(|e| e.to_string())
}

#[cfg(not(feature = "voice"))]
fn voices(_: &Engine) -> Vec<String> {
    Vec::new()
}
#[cfg(not(feature = "voice"))]
fn transcribe(_: &Engine, _: &[f32]) -> Result<String, String> {
    Err("voice support is not built in".into())
}
#[cfg(not(feature = "voice"))]
fn synthesize(_: &Engine, _: &str, _: &str, _: f32) -> Result<Speech, String> {
    Err("voice support is not built in".into())
}

// ---------------------------------------------------------------------------
// audio helpers
// ---------------------------------------------------------------------------

/// 16-bit little-endian PCM bytes → float samples.
pub fn pcm16_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair) as f32 / 32768.0).collect()
}

/// Encode mono float samples as a 16-bit PCM WAV file.
pub fn wav(speech: &Speech) -> Vec<u8> {
    let data_len = (speech.samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend(b"RIFF");
    out.extend((36 + data_len).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // mono
    out.extend(speech.sample_rate.to_le_bytes());
    out.extend((speech.sample_rate * 2).to_le_bytes()); // bytes per second
    out.extend(2u16.to_le_bytes()); // block align
    out.extend(16u16.to_le_bytes()); // bits per sample
    out.extend(b"data");
    out.extend(data_len.to_le_bytes());
    for sample in &speech.samples {
        out.extend(((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

async fn status(_req: &mut Request) -> Api {
    Ok(app().voice.status())
}
crate::endpoint!(status_handler => status);

#[derive(Deserialize, Default)]
struct Enable {
    /// The speech recognition model; empty keeps the current one.
    #[serde(default)]
    stt: String,
    /// The speech synthesis model; empty keeps the current one.
    #[serde(default)]
    tts: String,
}

async fn enable(req: &mut Request) -> Api {
    // An empty body (older pages) enables voice as it was.
    let input: Enable = req.parse_json_with_max_size(1024).await.unwrap_or_default();
    let offered = |models: Value, id: &str| id.is_empty() || models.as_array().is_some_and(|models| models.iter().any(|m| m["id"] == id));
    if !offered(stt_models(), &input.stt) {
        return Err(ApiError::bad("unknown speech recognition model"));
    }
    if !offered(tts_models(), &input.tts) {
        return Err(ApiError::bad("unknown speech synthesis model"));
    }
    app().voice.enable(&input.stt, &input.tts);
    Ok(app().voice.status())
}
crate::endpoint!(enable_handler => enable);

/// Body: raw PCM, mono, 16 kHz, 16-bit little endian.
async fn stt(req: &mut Request) -> Api {
    let limit = INPUT_RATE * 2 * MAX_UTTERANCE_SECS;
    let bytes = req.payload_with_max_size(limit).await.map_err(|e| ApiError::bad(format!("audio rejected: {e}")))?.clone();
    if bytes.len() < INPUT_RATE / 5 {
        return Ok(json!({"text": ""})); // under 100 ms: nothing was said
    }
    let text = app().voice.transcribe(pcm16_to_f32(&bytes)).await?;
    Ok(json!({"text": text}))
}
crate::endpoint!(stt_handler => stt);

#[derive(Deserialize)]
struct TtsRequest {
    text: String,
    #[serde(default)]
    voice: String,
    #[serde(default = "one")]
    speed: f32,
}

fn one() -> f32 {
    1.0
}

#[handler]
pub async fn tts_handler(req: &mut Request, res: &mut Response) {
    let result: Result<Vec<u8>, ApiError> = async {
        let input: TtsRequest = body(req).await?;
        let text: String = speakable(&input.text).chars().take(MAX_TTS_CHARS).collect();
        if !text.chars().any(char::is_alphanumeric) {
            return Err(ApiError::bad("nothing to say"));
        }
        Ok(wav(&app().voice.synthesize(text, input.voice, input.speed).await?))
    }
    .await;
    match result {
        Ok(bytes) => {
            let _ = res.add_header(CONTENT_TYPE, "audio/wav", true);
            let _ = res.write_body(bytes);
        }
        Err(e) => finish(res, Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_pcm_conversion() {
        let speech = Speech { samples: vec![0.0, 1.0, -1.0, 2.0], sample_rate: 24_000 };
        let bytes = wav(&speech);
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 24_000);
        assert_eq!(i16::from_le_bytes([bytes[46], bytes[47]]), 32767);
        assert_eq!(i16::from_le_bytes([bytes[50], bytes[51]]), 32767, "out-of-range samples are clamped");
        let back = pcm16_to_f32(&[0x00, 0x40, 0x00, 0xc0, 0xff]);
        assert_eq!(back, vec![0.5, -0.5], "a dangling byte is ignored");
    }
}
