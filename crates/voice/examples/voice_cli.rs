//! Manual test tool for `shepherd-voice`.
//!
//!   voice_cli tts "<text>" out.wav [voice] [speed]
//!   voice_cli stt in.wav
//!   voice_cli roundtrip "<text>" ["<text>" ...]
//!   voice_cli voices
//!
//! Models are read from (and downloaded to) `$SHEPHERD_VOICE_MODELS`, default
//! `/tmp/voice-work/models`. `$SHEPHERD_VOICE_THREADS` overrides the thread count;
//! `$SHEPHERD_VOICE_VOICE` and `$SHEPHERD_VOICE_SPEED` apply to `roundtrip`.

use std::time::Instant;

use shepherd_voice::{Audio, SttModel, TtsModel, TtsOptions, Voice, VoiceConfig, resample, wav_decode, wav_encode};

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn seconds(audio: &Audio) -> f64 {
    audio.samples.len() as f64 / audio.sample_rate as f64
}

fn load() -> AnyResult<Voice> {
    let model_dir = std::env::var("SHEPHERD_VOICE_MODELS").unwrap_or_else(|_| "/tmp/voice-work/models".into()).into();
    let threads = std::env::var("SHEPHERD_VOICE_THREADS").ok().and_then(|t| t.parse().ok()).unwrap_or(0);
    let start = Instant::now();
    let stt = std::env::var("SHEPHERD_VOICE_STT").ok().and_then(|id| SttModel::from_id(&id)).unwrap_or_default();
    let tts = std::env::var("SHEPHERD_VOICE_TTS").ok().and_then(|id| TtsModel::from_id(&id)).unwrap_or_default();
    let voice = Voice::load(&VoiceConfig { model_dir, threads, stt, tts, download_env: Vec::new() }, &|line| eprintln!("  {line}"))?;
    eprintln!("load: {:.0} ms", ms(start));
    Ok(voice)
}

/// Lowercase words without punctuation, for comparing transcripts.
fn words(text: &str) -> Vec<String> {
    let cleaned: String = text.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' }).collect();
    cleaned.split_whitespace().map(str::to_string).collect()
}

/// Rewrite spelled-out numbers as digits ("forty two" -> "42"): the speech
/// recogniser writes numbers as digits whatever the input text looked like.
fn digits(words: &[String]) -> Vec<String> {
    const UNITS: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 8] = ["twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    let mut out = Vec::new();
    let mut number: Option<u64> = None;
    for word in words {
        let current = number.unwrap_or(0);
        if let Some(unit) = UNITS.iter().position(|u| u == word) {
            number = Some(current + unit as u64);
        } else if let Some(ten) = TENS.iter().position(|t| t == word) {
            number = Some(current + (ten as u64 + 2) * 10);
        } else if word == "hundred" && number.is_some() {
            number = Some(current * 100);
        } else if word == "thousand" && number.is_some() {
            number = Some(current * 1000);
        } else {
            out.extend(number.take().map(|n| n.to_string()));
            out.push(word.clone());
        }
    }
    out.extend(number.map(|n| n.to_string()));
    out
}

fn tts(voice: &Voice, text: &str, opts: &TtsOptions) -> AnyResult<Audio> {
    let start = Instant::now();
    let audio = voice.synthesize(text, opts)?;
    let took = ms(start);
    eprintln!("tts: {took:.0} ms for {:.2} s of audio (rtf {:.3})", seconds(&audio), took / 1000.0 / seconds(&audio));
    Ok(audio)
}

fn stt(voice: &Voice, audio: &Audio) -> AnyResult<String> {
    let start = Instant::now();
    let samples = resample(&audio.samples, audio.sample_rate, 16_000);
    let resample_ms = ms(start);
    let start = Instant::now();
    let text = voice.transcribe(&samples)?;
    eprintln!("stt: {:.0} ms for {:.2} s of audio (+ {resample_ms:.1} ms resampling from {} Hz)", ms(start), seconds(audio), audio.sample_rate);
    Ok(text)
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    match (arg(0), arg(1), arg(2)) {
        (Some("tts"), Some(text), Some(out)) => {
            let voice = load()?;
            let opts = TtsOptions { voice: arg(3).unwrap_or("").into(), speed: arg(4).and_then(|s| s.parse().ok()).unwrap_or(1.0) };
            tts(&voice, text, &opts)?; // warm-up; the second run is the representative one
            let audio = tts(&voice, text, &opts)?;
            std::fs::write(out, wav_encode(&audio))?;
            eprintln!("wrote {out}");
        }
        (Some("stt"), Some(input), _) => {
            let voice = load()?;
            let audio = wav_decode(&std::fs::read(input)?)?;
            stt(&voice, &audio)?;
            println!("{}", stt(&voice, &audio)?);
        }
        (Some("roundtrip"), Some(_), _) => {
            let voice = load()?;
            let speed = std::env::var("SHEPHERD_VOICE_SPEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
            let opts = TtsOptions { voice: std::env::var("SHEPHERD_VOICE_VOICE").unwrap_or_default(), speed };
            let mut failures = 0;
            for pass in ["cold", "warm"] {
                eprintln!("--- {pass} pass");
                for text in &args[1..] {
                    // Through the WAV container, as the server would send it.
                    let audio = wav_decode(&wav_encode(&tts(&voice, text, &opts)?))?;
                    let heard = stt(&voice, &audio)?;
                    if pass == "warm" {
                        let (said, got) = (words(text), words(&heard));
                        let verdict = if said == got {
                            "OK  "
                        } else if digits(&said) == digits(&got) {
                            "OK* " // same words once numbers are written as digits
                        } else {
                            failures += 1;
                            "DIFF"
                        };
                        println!("{verdict} said:  {text}\n     heard: {heard}");
                    }
                }
            }
            if failures > 0 {
                return Err(format!("{failures} transcript(s) differ").into());
            }
        }
        (Some("voices"), _, _) => println!("{}", load()?.voices().join(" ")),
        _ => {
            eprintln!("usage: voice_cli tts \"<text>\" out.wav [voice] [speed] | stt in.wav | roundtrip \"<text>\"... | voices");
            std::process::exit(2);
        }
    }
    Ok(())
}
