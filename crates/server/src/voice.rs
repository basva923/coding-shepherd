//! Voice: speech-to-text and text-to-speech on the server's own CPU.
//!
//! Two ways to use it:
//! - asynchronous: `POST /api/voice/stt` turns a recorded clip into text for
//!   the composer, `POST /api/voice/tts` reads a message aloud;
//! - live: a hands-free conversation with one session. The browser detects
//!   speech and sends each utterance; the server transcribes it, sends it to
//!   the session, and speaks the reply sentence by sentence while it is
//!   still being generated. Speaking over the reply cancels it ("barge-in").
//!
//! A live conversation needs no connection of its own. Like the rest of the
//! UI it uses the page's connection: an event stream carries what happens
//! (`GET /api/voice/live`), utterances are ordinary uploads, and each spoken
//! sentence is an ordinary download. A WebSocket would be one more
//! connection to establish — through the proxy, through DNS — and that is
//! the part that fails on real networks while everything else still works.
//!
//! Audio never leaves the machines involved: browser → this server.
//! Models are downloaded once, on the user's request, into the data
//! directory.

use crate::app::app;
use crate::http::{Api, ApiError, body, finish, param};
use crate::hub::{Detail, UiMsg};
use crate::live::frame;
use salvo::http::body::BodySender;
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use shepherd_protocol::{Delivery, SessionState, enc, kind};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc};

/// Input sample rate expected from browsers (mono, 16-bit little endian).
pub const INPUT_RATE: usize = 16_000;
/// Longest utterance accepted, in seconds.
const MAX_UTTERANCE_SECS: usize = 90;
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
    /// The live conversations that are open, by id.
    live: Mutex<HashMap<String, Conversation>>,
}

/// Mono float samples with their rate.
pub struct Speech {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl VoiceService {
    pub fn new(model_dir: PathBuf) -> Self {
        Self { model_dir, state: RwLock::new(State::Off), live: Mutex::new(HashMap::new()) }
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
// audio and text helpers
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

/// Turn chat markdown into something pleasant to hear: no markup, no code,
/// no URLs, no internal ids.
pub fn speakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            // Say once that code was skipped rather than reading symbols aloud.
            if !in_code {
                out.push_str(" (code omitted) ");
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        let content = trimmed.trim_start_matches(['#', '>', ' ']);
        let content = ["- ", "* ", "+ "].iter().find_map(|bullet| content.strip_prefix(bullet)).unwrap_or(content);
        for word in content.split_whitespace() {
            let bare = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '/' && c != ':');
            if bare.starts_with("http://") || bare.starts_with("https://") {
                out.push_str("a link ");
                continue;
            }
            // Internal ids mean nothing when spoken.
            if ["ses_", "wrk_", "usr_"].iter().any(|prefix| bare.starts_with(prefix)) && bare.len() > 12 {
                continue;
            }
            // [label](url) → label
            let word = match (word.find("]("), word.rfind(')')) {
                (Some(mid), Some(end)) if end > mid => format!("{}{}", &word[..mid], &word[end + 1..]),
                _ => word.to_owned(),
            };
            out.extend(word.chars().filter(|c| !matches!(c, '*' | '`' | '_' | '[' | ']' | '#' | '~' | '|')));
            out.push(' ');
        }
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Splits streamed text into speakable sentences as soon as they complete.
#[derive(Default)]
pub struct SentenceBuffer {
    pending: String,
}

impl SentenceBuffer {
    /// Shortest fragment worth a synthesis call of its own.
    const MIN_CHARS: usize = 24;

    /// Add streamed text; returns the sentences that are now complete.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.pending.push_str(text);
        let mut done = Vec::new();
        while let Some(end) = self.boundary() {
            let sentence: String = self.pending.drain(..end).collect();
            done.push(sentence);
        }
        done.into_iter().map(|s| speakable(&s)).filter(|s| s.chars().any(char::is_alphanumeric)).collect()
    }

    /// Byte index just past the first usable sentence end, if any.
    fn boundary(&self) -> Option<usize> {
        let mut chars = self.pending.char_indices().peekable();
        let mut fences = 0usize;
        while let Some((index, c)) = chars.next() {
            if c == '`' && self.pending[index..].starts_with("```") && (index == 0 || !self.pending[..index].ends_with('`')) {
                fences += 1;
            }
            let next = chars.peek().map(|(_, n)| *n);
            let is_end = match c {
                '\n' => true,
                '.' | '!' | '?' | ':' | ';' => next.is_some_and(char::is_whitespace),
                _ => false,
            };
            let end = index + c.len_utf8();
            // Never cut inside a code block, and do not emit fragments such as
            // "e.g." or "1." that are too short to stand alone.
            if is_end && fences.is_multiple_of(2) && self.pending[..end].trim().chars().count() >= Self::MIN_CHARS {
                return Some(end);
            }
        }
        None
    }

    /// Whatever is left when the message is complete.
    pub fn finish(&mut self) -> Option<String> {
        let rest = speakable(&std::mem::take(&mut self.pending));
        rest.chars().any(char::is_alphanumeric).then_some(rest)
    }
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

// ---------------------------------------------------------------------------
// live conversation
// ---------------------------------------------------------------------------

/// One person, a few tabs.
const MAX_CONVERSATIONS: usize = 8;
/// Spoken sentences kept until the browser fetches them.
const MAX_CLIPS: usize = 24;
const KEEPALIVE: Duration = Duration::from_secs(15);

/// What the browser tells a conversation.
enum Heard {
    /// A complete utterance: raw PCM, mono, 16 kHz, 16-bit little endian.
    Utterance(Vec<u8>),
    /// The user started talking: stop talking over them.
    Cancel,
}

/// Synthesized sentences waiting to be fetched, oldest first.
#[derive(Default)]
struct Clips {
    next: u64,
    waiting: VecDeque<(u64, Vec<u8>)>,
}

impl Clips {
    fn add(&mut self, wav: Vec<u8>) -> u64 {
        self.next += 1;
        self.waiting.push_back((self.next, wav));
        // A browser that stopped fetching must not make these pile up.
        while self.waiting.len() > MAX_CLIPS {
            self.waiting.pop_front();
        }
        self.next
    }

    fn take(&mut self, clip: u64) -> Option<Vec<u8>> {
        let index = self.waiting.iter().position(|(id, _)| *id == clip)?;
        self.waiting.remove(index).map(|(_, wav)| wav)
    }
}

struct Conversation {
    heard: mpsc::UnboundedSender<Heard>,
    clips: Arc<Mutex<Clips>>,
}

/// `GET /api/voice/live?session_id=…&voice=…&speed=…` — open a conversation.
/// The answer is an event stream; its first event names the conversation,
/// which is what the other three endpoints take.
#[handler]
pub async fn live_handler(req: &mut Request, res: &mut Response) {
    let app = app();
    let Some(login) = app.auth.stream_login(req) else {
        return finish(res, Err(ApiError::unauthorized("sign in required")));
    };
    let session_id = req.query::<String>("session_id").unwrap_or_default();
    let voice: String = req.query::<String>("voice").unwrap_or_default().chars().take(40).collect();
    let speed = req.query::<f32>("speed").unwrap_or(1.0);
    if app.hub.session(&session_id).is_none() {
        return finish(res, Err(ApiError::not_found("unknown session")));
    }
    if let Err(error) = app.voice.engine() {
        return finish(res, Err(error));
    }
    let id = enc::random_b32(20);
    let (heard, commands) = mpsc::unbounded_channel();
    let clips = Arc::new(Mutex::new(Clips::default()));
    {
        let mut live = app.voice.live.lock().unwrap();
        if live.len() >= MAX_CONVERSATIONS {
            drop(live);
            return finish(res, Err(ApiError::too_many("too many voice conversations are open; end one first")));
        }
        live.insert(id.clone(), Conversation { heard, clips: clips.clone() });
    }
    let _ = res.add_header(CONTENT_TYPE, "text/event-stream", true);
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    let _ = res.add_header("x-accel-buffering", "no", true);
    let out = res.channel();
    // Subscribe before answering, so no reply is missed.
    let updates = app.hub.subscribe();
    tokio::spawn(async move {
        tokio::select! {
            _ = converse(&id, session_id, voice, speed, commands, clips, out, updates) => {}
            // The conversation ends with the sign-in it was opened with.
            _ = app.auth.ended(login) => {}
        }
        app.voice.live.lock().unwrap().remove(&id);
    });
}

fn conversation(req: &Request) -> Result<(mpsc::UnboundedSender<Heard>, Arc<Mutex<Clips>>), ApiError> {
    let id = param(req, "id")?;
    let live = app().voice.live.lock().unwrap();
    let conversation = live.get(&id).ok_or_else(|| ApiError::not_found("that voice conversation has ended"))?;
    Ok((conversation.heard.clone(), conversation.clips.clone()))
}

/// `POST /api/voice/live/{id}/utterance` — what the user just said. The
/// transcript and the reply arrive on the conversation's event stream.
async fn utterance(req: &mut Request) -> Api {
    let (heard, _) = conversation(req)?;
    let limit = INPUT_RATE * 2 * MAX_UTTERANCE_SECS;
    let bytes = req.payload_with_max_size(limit).await.map_err(|e| ApiError::bad(format!("audio rejected: {e}")))?.to_vec();
    heard.send(Heard::Utterance(bytes)).map_err(|_| ApiError::not_found("that voice conversation has ended"))?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(utterance_handler => utterance);

/// `POST /api/voice/live/{id}/cancel` — barge-in.
async fn cancel(req: &mut Request) -> Api {
    let (heard, _) = conversation(req)?;
    heard.send(Heard::Cancel).map_err(|_| ApiError::not_found("that voice conversation has ended"))?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(cancel_handler => cancel);

/// `GET /api/voice/live/{id}/audio/{clip}` — one spoken sentence, once.
#[handler]
pub async fn audio_handler(req: &mut Request, res: &mut Response) {
    let clip = conversation(req).and_then(|(_, clips)| {
        let wanted = req.param::<u64>("clip").unwrap_or(0);
        clips.lock().unwrap().take(wanted).ok_or_else(|| ApiError::not_found("that sentence is no longer available"))
    });
    match clip {
        Ok(bytes) => {
            let _ = res.add_header(CONTENT_TYPE, "audio/wav", true);
            let _ = res.add_header(CACHE_CONTROL, "no-store", true);
            let _ = res.write_body(bytes);
        }
        Err(error) => finish(res, Err(error)),
    }
}

enum Produced {
    Transcript(Result<String, String>),
    Audio { generation: u64, text: String, wav: Result<Vec<u8>, String> },
}

/// Run one conversation until the browser goes away.
#[allow(clippy::too_many_arguments)]
async fn converse(
    id: &str,
    session_id: String,
    voice: String,
    speed: f32,
    mut commands: mpsc::UnboundedReceiver<Heard>,
    clips: Arc<Mutex<Clips>>,
    mut out: BodySender,
    mut updates: broadcast::Receiver<UiMsg>,
) {
    let app = app();
    // Everything queued for speech carries the generation it belongs to;
    // bumping the generation cancels whatever has not been played yet.
    let generation = Arc::new(AtomicU64::new(0));
    let (speak, mut to_speak) = mpsc::unbounded_channel::<(u64, String)>();
    let (produced_tx, mut produced) = mpsc::unbounded_channel::<Produced>();

    let (synth_generation, synth_out, synth_voice) = (generation.clone(), produced_tx.clone(), voice);
    tokio::spawn(async move {
        while let Some((item_generation, text)) = to_speak.recv().await {
            if item_generation != synth_generation.load(Ordering::SeqCst) {
                continue;
            }
            let wav = app.voice.synthesize(text.clone(), synth_voice.clone(), speed).await.map(|speech| wav(&speech)).map_err(|e| e.message);
            if synth_out.send(Produced::Audio { generation: item_generation, text, wav }).is_err() {
                break;
            }
        }
    });

    let mut buffers: HashMap<String, SentenceBuffer> = HashMap::new();
    let mut queued = 0usize; // sentences sent to the synthesizer, not yet delivered
    let mut turn_over = true;
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.tick().await;

    macro_rules! tell {
        ($value:expr) => {
            if out.send_data(frame(&$value.to_string())).await.is_err() {
                break;
            }
        };
    }

    // The loop runs once to say hello, then for every event.
    let mut greeted = false;
    loop {
        if !greeted {
            greeted = true;
            tell!(json!({"t": "ready", "id": id}));
            continue;
        }
        tokio::select! {
            heard = commands.recv() => match heard {
                Some(Heard::Cancel) => {
                    generation.fetch_add(1, Ordering::SeqCst);
                    queued = 0;
                    buffers.clear();
                    clips.lock().unwrap().waiting.clear();
                }
                Some(Heard::Utterance(pcm)) => {
                    // Under 100 ms: nothing was said.
                    if pcm.len() < INPUT_RATE / 5 {
                        tell!(json!({"t": "transcript", "text": ""}));
                        continue;
                    }
                    let out = produced_tx.clone();
                    tokio::spawn(async move {
                        let _ = out.send(Produced::Transcript(app.voice.transcribe(pcm16_to_f32(&pcm)).await.map_err(|e| e.message)));
                    });
                }
                None => break,
            },
            update = updates.recv() => {
                let message = match update {
                    Ok(message) => message,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                if message.session.as_deref() != Some(session_id.as_str()) {
                    continue;
                }
                let Some(detail) = message.detail.as_deref() else { continue };
                let mut sentences: Vec<String> = Vec::new();
                let mut settled = false;
                match detail {
                    Detail::Live { kind: live_kind, data } if live_kind == kind::ASSISTANT_DELTA => {
                        let id = data.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                        turn_over = false;
                        sentences = buffers.entry(id).or_default().push(data.get("text").and_then(Value::as_str).unwrap_or_default());
                    }
                    Detail::Events(events) => {
                        for event in events {
                            match event.kind.as_str() {
                                kind::ASSISTANT => {
                                    let id = event.data.get("id").and_then(Value::as_str).unwrap_or_default();
                                    match buffers.remove(id) {
                                        // Streamed: only the tail is left to say.
                                        Some(mut buffer) => sentences.extend(buffer.finish()),
                                        // Not streamed: say the whole message.
                                        None => {
                                            let mut buffer = SentenceBuffer::default();
                                            sentences.extend(buffer.push(event.data.get("text").and_then(Value::as_str).unwrap_or_default()));
                                            sentences.extend(buffer.finish());
                                        }
                                    }
                                }
                                kind::STATE => {
                                    let state = event.data.get("state").and_then(Value::as_str).and_then(SessionState::parse);
                                    settled = state.is_some_and(|s| !s.is_active());
                                    turn_over = settled;
                                }
                                kind::ERROR => sentences.push("Something went wrong; check the screen.".into()),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                let current = generation.load(Ordering::SeqCst);
                for sentence in sentences {
                    queued += 1;
                    let _ = speak.send((current, sentence));
                }
                if settled && queued == 0 {
                    tell!(json!({"t": "idle"}));
                }
            }
            Some(item) = produced.recv() => match item {
                Produced::Transcript(Ok(text)) => {
                    tell!(json!({"t": "transcript", "text": text}));
                    if !text.chars().any(char::is_alphanumeric) {
                        continue;
                    }
                    // Talking to a busy agent redirects it rather than queueing behind it.
                    let busy = app.hub.session(&session_id).is_some_and(|s| SessionState::parse(&s.state).is_some_and(SessionState::is_active));
                    let mode = if busy { Delivery::Steer } else { Delivery::Enqueue };
                    if let Err(message) = app.hub.send_message(&session_id, &text, mode, "voice") {
                        tell!(json!({"t": "error", "message": message}));
                    }
                }
                Produced::Transcript(Err(message)) => tell!(json!({"t": "error", "message": message})),
                Produced::Audio { generation: item_generation, text, wav } => {
                    if item_generation != generation.load(Ordering::SeqCst) {
                        continue; // cancelled while it was being synthesized
                    }
                    queued = queued.saturating_sub(1);
                    match wav {
                        Ok(bytes) => {
                            let clip = clips.lock().unwrap().add(bytes);
                            tell!(json!({"t": "speaking", "text": text, "clip": clip}));
                        }
                        Err(message) => tell!(json!({"t": "error", "message": message})),
                    }
                    if queued == 0 && turn_over {
                        tell!(json!({"t": "idle"}));
                    }
                }
            },
            // Keeps the stream open through proxies and notices a browser that went away.
            _ = keepalive.tick() => tell!(json!({"t": "ping"})),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_becomes_speech() {
        let text = "## Result\n- The **build** passed, see `cargo test`.\n- Docs: [guide](https://example.com/x) and https://example.com/y\n```rust\nfn main() {}\n```\nSession ses_01abcdefghijklmnop is idle.";
        assert_eq!(speakable(text), "Result The build passed, see cargo test. Docs: guide and a link (code omitted) Session is idle.");
        assert_eq!(speakable("***"), "");
    }

    #[test]
    fn sentences_are_released_as_they_complete() {
        let mut buffer = SentenceBuffer::default();
        assert!(buffer.push("The tests are run").is_empty());
        assert_eq!(buffer.push("ning now. I will tell you when they fin"), vec!["The tests are running now."]);
        assert!(buffer.push("ish.").is_empty(), "no trailing whitespace yet, the sentence may continue");
        assert_eq!(buffer.push(" Short. And"), vec!["I will tell you when they finish."]);
        // "Short." alone is below the minimum and rides along with what follows.
        assert_eq!(buffer.finish().as_deref(), Some("Short. And"));
        assert_eq!(buffer.finish(), None);
    }

    #[test]
    fn code_blocks_are_never_split_or_spoken() {
        let mut buffer = SentenceBuffer::default();
        assert!(buffer.push("Here is the fix for the parser bug:\n```\nlet a = 1.\nlet b = 2.\n").len() <= 1);
        let rest: Vec<String> = buffer.push("```\nThat should resolve the failing test.\n");
        let all = rest.join(" ");
        assert!(!all.contains("let a"), "{all}");
        assert!(all.contains("That should resolve the failing test."), "{all}");
    }

    #[test]
    fn spoken_sentences_are_fetched_once_and_do_not_pile_up() {
        let mut clips = Clips::default();
        let first = clips.add(vec![1]);
        let second = clips.add(vec![2]);
        assert_eq!(clips.take(second), Some(vec![2]));
        assert_eq!(clips.take(second), None, "a sentence is handed out once");
        assert_eq!(clips.take(first), Some(vec![1]));
        for i in 0..MAX_CLIPS + 5 {
            clips.add(vec![i as u8]);
        }
        assert_eq!(clips.waiting.len(), MAX_CLIPS);
        assert_eq!(clips.take(3), None, "the oldest were dropped");
    }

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
