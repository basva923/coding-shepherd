//! On-device speech-to-text and text-to-speech.
//!
//! The server only depends on the small blocking API below; everything about
//! which models are used and how they are run stays inside this crate.
//!
//! * Speech-to-text: NVIDIA Parakeet TDT, log-mel features in, text out.
//!   Two sizes ([`SttModel`]): the 110M model (English) is the default and
//!   runs live on a fraction of one core in under 400 MB; the 0.6B v3 model
//!   (25 European languages, 4-bit encoder) needs about twice that.
//! * Text-to-speech: Supertonic (Supertone), character-level, 44.1 kHz out.
//!
//! Both run on the CPU through ONNX Runtime. Model files are downloaded once
//! into [`VoiceConfig::model_dir`] (see `download.rs` for the pinned URLs).
//!
//! The environment variable `SHEPHERD_VOICE_TTS_STEPS` (1..=32, default 5)
//! overrides the number of synthesis refinement steps; each step costs about
//! 5 ms per second of generated audio.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

mod audio;
mod download;
mod json;
mod mel;
mod rt;
mod stt;
mod text;
mod tts;

pub use audio::{resample, wav_decode, wav_encode};

#[derive(Debug)]
pub struct VoiceError(pub String);

impl std::fmt::Display for VoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for VoiceError {}

pub type Result<T> = std::result::Result<T, VoiceError>;

/// The speech recognition model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SttModel {
    /// NVIDIA Parakeet TDT-CTC 110M, int8. English. About 136 MB to
    /// download, under 400 MB in memory, about 8% of one core while it
    /// listens.
    #[default]
    Parakeet110m,
    /// NVIDIA Parakeet TDT 0.6B v3 with a 4-bit encoder. 25 European
    /// languages, the best accuracy. About 410 MB to download and 750 MB in
    /// memory, about 25% of one core.
    ParakeetV3,
}

impl SttModel {
    pub const ALL: [SttModel; 2] = [SttModel::Parakeet110m, SttModel::ParakeetV3];

    pub fn id(self) -> &'static str {
        match self {
            SttModel::Parakeet110m => "parakeet-110m",
            SttModel::ParakeetV3 => "parakeet-0.6b-v3",
        }
    }

    pub fn from_id(id: &str) -> Option<SttModel> {
        SttModel::ALL.into_iter().find(|m| m.id() == id)
    }

    pub fn name(self) -> &'static str {
        match self {
            SttModel::Parakeet110m => "Parakeet 110M — English, light",
            SttModel::ParakeetV3 => "Parakeet 0.6B v3 — 25 languages, most accurate",
        }
    }

    /// Download size, in bytes.
    pub fn download_size(self) -> u64 {
        self.files().iter().map(|f| f.size).sum()
    }

    fn files(self) -> &'static [download::ModelFile] {
        match self {
            SttModel::Parakeet110m => download::PARAKEET_110M_FILES,
            SttModel::ParakeetV3 => download::PARAKEET_V3_FILES,
        }
    }

    fn load(self, model_dir: &std::path::Path, threads: usize) -> Result<stt::Stt> {
        match self {
            SttModel::Parakeet110m => {
                stt::Stt::load(&model_dir.join(download::PARAKEET_110M_DIR), "encoder-model.int8.onnx", "decoder_joint-model.int8.onnx", 80, threads)
            }
            SttModel::ParakeetV3 => {
                stt::Stt::load(&model_dir.join(download::PARAKEET_V3_DIR), "encoder-model.int4.onnx", "decoder_joint-model.int8.onnx", 128, threads)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct VoiceConfig {
    /// Directory the model files live in (downloaded on first use).
    pub model_dir: PathBuf,
    /// Inference threads; 0 = pick automatically.
    pub threads: usize,
    /// Which speech recognition model to use.
    pub stt: SttModel,
    /// Extra environment for the one-time model download, which is where a
    /// proxy is configured (`HTTPS_PROXY` and friends).
    pub download_env: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct TtsOptions {
    /// One of [`Voice::voices`]; empty = default voice.
    pub voice: String,
    /// 1.0 = normal speed.
    pub speed: f32,
}

impl Default for TtsOptions {
    fn default() -> Self {
        Self { voice: String::new(), speed: 1.0 }
    }
}

/// Mono float PCM in -1.0..=1.0.
#[derive(Debug, Clone)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Loaded STT + TTS models. Cheap to share behind an `Arc`; all methods block.
///
/// Calls may come from several threads at once: transcription and synthesis
/// run independently of each other, two calls of the same kind queue up.
pub struct Voice {
    stt: Mutex<stt::Stt>,
    tts: Mutex<tts::Tts>,
    voices: Vec<String>,
}

/// A panic while holding the lock leaves the sessions themselves intact.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Physical cores (hyper-threads do not help inference), from /proc/cpuinfo.
fn physical_cores() -> usize {
    let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let Ok(info) = std::fs::read_to_string("/proc/cpuinfo") else { return logical };
    let mut cores = std::collections::BTreeSet::new();
    let mut package = "";
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        match key.trim() {
            "physical id" => package = value.trim(),
            "core id" => {
                cores.insert((package, value.trim()));
            }
            _ => {}
        }
    }
    if cores.is_empty() { logical } else { cores.len().min(logical) }
}

/// Models this small stop scaling after a handful of threads.
const MAX_AUTO_THREADS: usize = 4;

impl Voice {
    /// Download any missing model files into `cfg.model_dir`, then load them.
    /// `progress` receives short human-readable status lines.
    pub fn load(cfg: &VoiceConfig, progress: &dyn Fn(&str)) -> Result<Voice> {
        let threads = if cfg.threads == 0 { physical_cores().clamp(1, MAX_AUTO_THREADS) } else { cfg.threads.min(64) };
        let files: Vec<download::ModelFile> = cfg.stt.files().iter().chain(download::TTS_FILES).cloned().collect();
        download::ensure(&cfg.model_dir, &files, &cfg.download_env, progress)?;
        progress(&format!("loading voice models ({threads} threads)"));
        let stt = cfg.stt.load(&cfg.model_dir, threads)?;
        let tts = tts::Tts::load(&cfg.model_dir.join(download::TTS_DIR), threads)?;
        // What an earlier version downloaded and nothing uses any more.
        for dir in download::OBSOLETE_DIRS {
            let path = cfg.model_dir.join(dir);
            if path.is_dir() && std::fs::remove_dir_all(&path).is_ok() {
                progress(&format!("removed the old {dir} model"));
            }
        }
        let voices = tts.voices();
        progress("voice models ready");
        Ok(Voice { stt: Mutex::new(stt), tts: Mutex::new(tts), voices })
    }

    /// Transcribe 16 kHz mono audio.
    pub fn transcribe(&self, samples_16k: &[f32]) -> Result<String> {
        lock(&self.stt).transcribe(samples_16k)
    }

    /// Synthesize one utterance (a sentence or short paragraph).
    pub fn synthesize(&self, text: &str, opts: &TtsOptions) -> Result<Audio> {
        lock(&self.tts).synthesize(text, opts)
    }

    /// Names accepted in [`TtsOptions::voice`].
    pub fn voices(&self) -> Vec<String> {
        self.voices.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Voice>();
    }

    #[test]
    fn auto_thread_count_is_sane() {
        let cores = physical_cores();
        assert!(cores >= 1 && cores <= std::thread::available_parallelism().unwrap().get());
    }
}
