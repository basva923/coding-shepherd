//! End-to-end tests against the real models. The sentences are ones the
//! recogniser has no homophone choice in ("pull"/"poll", "suite"/"sweet"
//! do differ on a round trip). They run only when
//! `SHEPHERD_VOICE_MODELS` points at a model directory (missing files are
//! downloaded into it, about 400 MB; `SHEPHERD_VOICE_STT=parakeet-0.6b-v3`
//! tests the larger recogniser):
//!
//!   SHEPHERD_VOICE_MODELS=/tmp/voice-work/models cargo test -p shepherd-voice --test models

use std::sync::{Arc, OnceLock};

use shepherd_voice::{SttModel, TtsModel, TtsOptions, Voice, VoiceConfig, resample, wav_decode, wav_encode};

/// One shared instance: loading takes a couple of seconds.
fn voice() -> Option<Arc<Voice>> {
    static VOICE: OnceLock<Option<Arc<Voice>>> = OnceLock::new();
    VOICE
        .get_or_init(|| {
            let Some(model_dir) = std::env::var_os("SHEPHERD_VOICE_MODELS") else {
                eprintln!("skipped: SHEPHERD_VOICE_MODELS is not set");
                return None;
            };
            // SHEPHERD_VOICE_STT=parakeet-0.6b-v3 tests the larger recogniser.
            let stt = std::env::var("SHEPHERD_VOICE_STT").ok().and_then(|id| SttModel::from_id(&id)).unwrap_or_default();
            let tts = std::env::var("SHEPHERD_VOICE_TTS").ok().and_then(|id| TtsModel::from_id(&id)).unwrap_or_default();
            let cfg = VoiceConfig { model_dir: model_dir.into(), threads: 0, stt, tts, download_env: Vec::new() };
            Some(Arc::new(Voice::load(&cfg, &|line| eprintln!("{line}")).expect("models load")))
        })
        .clone()
}

fn words(text: &str) -> String {
    let cleaned: String = text.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' }).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn round_trip(voice: &Voice, text: &str) -> String {
    let audio = voice.synthesize(text, &TtsOptions::default()).expect("synthesis");
    assert!(audio.sample_rate >= 16_000);
    assert!(audio.samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    // Through the WAV container and down to 16 kHz, as the server would do.
    let decoded = wav_decode(&wav_encode(&audio)).expect("wav");
    assert_eq!(decoded.samples.len(), audio.samples.len());
    voice.transcribe(&resample(&decoded.samples, decoded.sample_rate, 16_000)).expect("transcription")
}

#[test]
fn speech_round_trip() {
    let Some(voice) = voice() else { return };
    let heard = round_trip(&voice, "The build finished and all twelve tests passed.");
    // The recogniser writes numbers as digits.
    assert_eq!(words(&heard).replace("12", "twelve"), "the build finished and all twelve tests passed");
    let heard = round_trip(&voice, "Deployment to staging is complete, but the database migration took longer than expected.");
    assert_eq!(words(&heard), "deployment to staging is complete but the database migration took longer than expected");
}

#[test]
fn voices_speed_and_errors() {
    let Some(voice) = voice() else { return };
    let voices = voice.voices();
    assert!(voices.len() >= 2, "{voices:?}");
    let text = "Please review the changes before I merge them.";
    let normal = voice.synthesize(text, &TtsOptions::default()).unwrap();
    let seconds = normal.samples.len() as f32 / normal.sample_rate as f32;
    assert!((1.0..8.0).contains(&seconds), "{seconds} s");
    // Deterministic: same text, same audio.
    assert_eq!(normal.samples, voice.synthesize(text, &TtsOptions::default()).unwrap().samples);
    let fast = voice.synthesize(text, &TtsOptions { voice: voices[1].clone(), speed: 1.5 }).unwrap();
    assert!(fast.samples.len() < normal.samples.len());

    assert!(voice.synthesize(text, &TtsOptions { voice: "no-such-voice".into(), speed: 1.0 }).is_err());
    assert!(voice.synthesize("", &TtsOptions::default()).is_err());
    assert!(voice.synthesize(" \u{1f389} ", &TtsOptions::default()).is_err());
    assert!(voice.synthesize(text, &TtsOptions { voice: String::new(), speed: f32::NAN }).is_ok());
}

#[test]
fn long_text_is_chunked() {
    let Some(voice) = voice() else { return };
    let sentence = "This is one sentence of a longer status report about the work that was done today. ";
    let text = sentence.repeat(6);
    assert!(text.len() > 400);
    let audio = voice.synthesize(&text, &TtsOptions::default()).unwrap();
    let seconds = audio.samples.len() as f32 / audio.sample_rate as f32;
    assert!((15.0..60.0).contains(&seconds), "{seconds} s");
    let heard = voice.transcribe(&resample(&audio.samples, audio.sample_rate, 16_000)).unwrap();
    assert!(words(&heard).matches("status report").count() >= 5, "{heard}");
}

#[test]
fn silence_noise_and_tiny_inputs_do_not_fail() {
    let Some(voice) = voice() else { return };
    assert_eq!(voice.transcribe(&[]).unwrap(), "");
    assert_eq!(voice.transcribe(&[0.0; 100]).unwrap(), "");
    assert_eq!(voice.transcribe(&vec![0.0; 48_000]).unwrap(), "");
    assert!(voice.transcribe(&[f32::NAN; 16_000]).is_ok());
    // Deterministic pseudo-noise: whatever comes out, it must be short and not an error.
    let mut state = 1u32;
    let noise: Vec<f32> = (0..32_000)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / 8_388_608.0 - 1.0
        })
        .collect();
    assert!(voice.transcribe(&noise).unwrap().len() < 200);
}

#[test]
fn concurrent_use_from_threads() {
    let Some(voice) = voice() else { return };
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let voice = voice.clone();
            std::thread::spawn(move || {
                if i % 2 == 0 {
                    round_trip(&voice, "All checks have passed.")
                } else {
                    let audio = voice.synthesize("Please review the changes before I merge them.", &TtsOptions::default()).unwrap();
                    voice.transcribe(&resample(&audio.samples, audio.sample_rate, 16_000)).unwrap()
                }
            })
        })
        .collect();
    for (i, handle) in handles.into_iter().enumerate() {
        let heard = words(&handle.join().expect("no panic"));
        let expected = if i % 2 == 0 { "all checks have passed" } else { "please review the changes before i merge them" };
        assert_eq!(heard, expected);
    }
}
