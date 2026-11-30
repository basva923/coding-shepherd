//! One-time model download. Files are pinned to exact commits (Hugging
//! Face; GitHub for the pronunciation lexicon), fetched with `curl` into `<file>.part` and renamed into place when complete.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{Result, VoiceError};

/// One file of a model: where it comes from and where it goes.
#[derive(Clone)]
pub(crate) struct ModelFile {
    /// Repository URL up to and including the commit, without trailing slash.
    pub base: &'static str,
    /// Path inside the repository.
    pub remote: &'static str,
    /// Path below the model directory.
    pub local: &'static str,
    /// Exact size in bytes; anything else on disk is treated as corrupt.
    pub size: u64,
}

const PARAKEET_110M: &str = "https://huggingface.co/OpenVoiceOS/nvidia-parakeet-tdt_ctc-110m-onnx/resolve/40cd0e28e787fc8a2635abf5258e0f886b5304a9";
const PARAKEET_V3: &str = "https://huggingface.co/efederici/parakeet-tdt-0.6b-v3-onnx-int4/resolve/9828da0021d81df726b3d5ddb2d6d04354942749";
const SUPERTONIC: &str = "https://huggingface.co/Supertone/supertonic-2/resolve/75e6727618a02f323c720cba9478152d4bc16ca4";
const KOKORO: &str = "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231";
/// The lexicon Kokoro's training text was turned into phonemes with.
const MISAKI: &str = "https://raw.githubusercontent.com/hexgrad/misaki/fba1236595f2d2bf21d414ba6e57d25256afada3";

pub(crate) const PARAKEET_110M_DIR: &str = "parakeet-tdt-ctc-110m";
pub(crate) const PARAKEET_V3_DIR: &str = "parakeet-tdt-0.6b-v3";
pub(crate) const SUPERTONIC_DIR: &str = "supertonic-2";
pub(crate) const KOKORO_DIR: &str = "kokoro-82m";
/// Model directories of earlier versions, removed once voice loads.
pub(crate) const OBSOLETE_DIRS: &[&str] = &["moonshine-base"];

const fn file(base: &'static str, remote: &'static str, local: &'static str, size: u64) -> ModelFile {
    ModelFile { base, remote, local, size }
}

/// Supertonic 2, small files first.
pub(crate) const SUPERTONIC_FILES: &[ModelFile] = &[
    file(SUPERTONIC, "onnx/tts.json", "supertonic-2/tts.json", 8_699),
    file(SUPERTONIC, "onnx/unicode_indexer.json", "supertonic-2/unicode_indexer.json", 262_196),
    file(SUPERTONIC, "voice_styles/F1.json", "supertonic-2/voices/F1.json", 420_050),
    file(SUPERTONIC, "voice_styles/F2.json", "supertonic-2/voices/F2.json", 420_293),
    file(SUPERTONIC, "voice_styles/F3.json", "supertonic-2/voices/F3.json", 419_887),
    file(SUPERTONIC, "voice_styles/F4.json", "supertonic-2/voices/F4.json", 419_642),
    file(SUPERTONIC, "voice_styles/F5.json", "supertonic-2/voices/F5.json", 419_709),
    file(SUPERTONIC, "voice_styles/M1.json", "supertonic-2/voices/M1.json", 420_510),
    file(SUPERTONIC, "voice_styles/M2.json", "supertonic-2/voices/M2.json", 420_285),
    file(SUPERTONIC, "voice_styles/M3.json", "supertonic-2/voices/M3.json", 420_005),
    file(SUPERTONIC, "voice_styles/M4.json", "supertonic-2/voices/M4.json", 419_957),
    file(SUPERTONIC, "voice_styles/M5.json", "supertonic-2/voices/M5.json", 419_619),
    file(SUPERTONIC, "onnx/duration_predictor.onnx", "supertonic-2/duration_predictor.onnx", 1_521_526),
    file(SUPERTONIC, "onnx/text_encoder.onnx", "supertonic-2/text_encoder.onnx", 27_431_318),
    file(SUPERTONIC, "onnx/vocoder.onnx", "supertonic-2/vocoder.onnx", 101_405_066),
    file(SUPERTONIC, "onnx/vector_estimator.onnx", "supertonic-2/vector_estimator.onnx", 132_471_364),
];

/// Kokoro 82M v1.0 with its American English voices, and the lexicon.
pub(crate) const KOKORO_FILES: &[ModelFile] = &[
    file(KOKORO, "tokenizer.json", "kokoro-82m/tokenizer.json", 3_497),
    file(KOKORO, "voices/af_heart.bin", "kokoro-82m/voices/af_heart.bin", 522_240),
    file(KOKORO, "voices/af_bella.bin", "kokoro-82m/voices/af_bella.bin", 522_240),
    file(KOKORO, "voices/af_nicole.bin", "kokoro-82m/voices/af_nicole.bin", 522_240),
    file(KOKORO, "voices/af_sarah.bin", "kokoro-82m/voices/af_sarah.bin", 522_240),
    file(KOKORO, "voices/af_kore.bin", "kokoro-82m/voices/af_kore.bin", 522_240),
    file(KOKORO, "voices/am_michael.bin", "kokoro-82m/voices/am_michael.bin", 522_240),
    file(KOKORO, "voices/am_fenrir.bin", "kokoro-82m/voices/am_fenrir.bin", 522_240),
    file(KOKORO, "voices/am_puck.bin", "kokoro-82m/voices/am_puck.bin", 522_240),
    file(MISAKI, "misaki/data/us_gold.json", "kokoro-82m/us_gold.json", 3_000_469),
    file(MISAKI, "misaki/data/us_silver.json", "kokoro-82m/us_silver.json", 3_099_517),
    file(KOKORO, "onnx/model.onnx", "kokoro-82m/model.onnx", 325_532_232),
];

/// Parakeet TDT-CTC 110M, int8: English, the light default.
pub(crate) const PARAKEET_110M_FILES: &[ModelFile] = &[
    file(PARAKEET_110M, "vocab.txt", "parakeet-tdt-ctc-110m/vocab.txt", 9_953),
    file(PARAKEET_110M, "decoder_joint-model.int8.onnx", "parakeet-tdt-ctc-110m/decoder_joint-model.int8.onnx", 5_367_901),
    file(PARAKEET_110M, "encoder-model.int8.onnx", "parakeet-tdt-ctc-110m/encoder-model.int8.onnx", 131_112_569),
];

/// Parakeet TDT 0.6B v3 with a 4-bit encoder: 25 European languages.
pub(crate) const PARAKEET_V3_FILES: &[ModelFile] = &[
    file(PARAKEET_V3, "vocab.txt", "parakeet-tdt-0.6b-v3/vocab.txt", 93_939),
    file(PARAKEET_V3, "decoder_joint-model.int8.onnx", "parakeet-tdt-0.6b-v3/decoder_joint-model.int8.onnx", 18_202_004),
    file(PARAKEET_V3, "encoder-model.int4.onnx", "parakeet-tdt-0.6b-v3/encoder-model.int4.onnx", 390_929_172),
];

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Download every file of `files` that is not yet complete under `model_dir`.
pub(crate) fn ensure(model_dir: &Path, files: &[ModelFile], env: &[(String, String)], progress: &dyn Fn(&str)) -> Result<()> {
    let missing: Vec<&ModelFile> = files.iter().filter(|f| size_of(&model_dir.join(f.local)) != f.size).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let total: u64 = missing.iter().map(|f| f.size).sum();
    progress(&format!("downloading {} voice model file(s), {} in total", missing.len(), megabytes(total)));
    for (i, f) in missing.iter().enumerate() {
        let label = format!("[{}/{}] {}", i + 1, missing.len(), f.local);
        let url = format!("{}/{}", f.base, f.remote);
        fetch(&url, &model_dir.join(f.local), Some(f.size), &label, env, progress)?;
    }
    progress("voice models downloaded");
    Ok(())
}

/// Fetch `url` to `dest` atomically (`dest.part`, then rename). `expected`
/// is the exact size the finished file must have, when known.
pub(crate) fn fetch(url: &str, dest: &Path, expected: Option<u64>, label: &str, env: &[(String, String)], progress: &dyn Fn(&str)) -> Result<()> {
    let fail = |why: String| VoiceError(format!("download of {url} failed: {why}"));
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| fail(format!("cannot create {}: {e}", parent.display())))?;
    }
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = Path::new(&part);
    match expected {
        Some(size) => progress(&format!("{label}: downloading {}", megabytes(size))),
        None => progress(&format!("{label}: downloading")),
    }

    let mut child = Command::new("curl")
        .args(["-fL", "--retry", "3", "--connect-timeout", "30", "-sS", "-o"])
        .arg(part)
        .arg(url)
        .envs(env.iter().map(|(name, value)| (name.as_str(), value.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("cannot run curl ({e}); curl is required to download the voice models")))?;

    // Poll so long downloads report how far along they are.
    let mut last_report = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(part);
                return Err(fail(format!("waiting for curl: {e}")));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
        if last_report.elapsed() >= Duration::from_secs(2) {
            last_report = Instant::now();
            let have = size_of(part);
            match expected {
                Some(size) if size > 0 => progress(&format!("{label}: {}%", (have * 100 / size).min(100))),
                _ => progress(&format!("{label}: {}", megabytes(have))),
            }
        }
    };

    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
        }
        let _ = std::fs::remove_file(part);
        return Err(fail(format!("curl {status}: {}", stderr.trim())));
    }
    let have = size_of(part);
    let wrong_size = match expected {
        Some(size) => have != size,
        None => have == 0,
    };
    if wrong_size {
        let _ = std::fs::remove_file(part);
        let want = expected.map(|s| s.to_string()).unwrap_or_else(|| "more than 0".into());
        return Err(fail(format!("got {have} bytes, expected {want}")));
    }
    std::fs::rename(part, dest).map_err(|e| fail(format!("cannot move file into place at {}: {e}", dest.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("shepherd-voice-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Remove exactly the named files and (then empty) directories.
    fn cleanup(files: &[&Path], dirs: &[&Path]) {
        for f in files {
            let _ = std::fs::remove_file(f);
        }
        for d in dirs {
            let _ = std::fs::remove_dir(d);
        }
    }

    fn have_curl() -> bool {
        Command::new("curl").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
    }

    #[test]
    fn manifest_is_pinned_and_unique() {
        let all: Vec<&ModelFile> = [SUPERTONIC_FILES, KOKORO_FILES, PARAKEET_110M_FILES, PARAKEET_V3_FILES].iter().flat_map(|list| list.iter()).collect();
        let mut locals: Vec<&str> = all.iter().map(|f| f.local).collect();
        locals.sort_unstable();
        locals.dedup();
        assert_eq!(locals.len(), all.len());
        for f in all {
            assert!(f.size > 0);
            assert!([PARAKEET_110M_DIR, PARAKEET_V3_DIR, SUPERTONIC_DIR, KOKORO_DIR].iter().any(|dir| f.local.starts_with(&format!("{dir}/"))), "{}", f.local);
            // .../<40 hex chars>: a commit, never a branch.
            let commit = f.base.rsplit('/').next().unwrap();
            assert!(
                (f.base.starts_with("https://huggingface.co/") && f.base.contains("/resolve/")) || f.base.starts_with("https://raw.githubusercontent.com/")
            );
            assert!(commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()), "{commit}");
        }
    }

    #[test]
    fn ensure_skips_complete_files_without_network() {
        let dir = scratch("skip");
        std::fs::write(dir.join("a.bin"), b"12345").unwrap();
        let files = [file("https://invalid.invalid/x/resolve/0", "a.bin", "a.bin", 5)];
        let lines = RefCell::new(Vec::new());
        ensure(&dir, &files, &[], &|l| lines.borrow_mut().push(l.to_string())).unwrap();
        assert!(lines.borrow().is_empty());
        cleanup(&[&dir.join("a.bin")], &[&dir]);
    }

    #[test]
    fn fetch_is_atomic_and_checks_size() {
        if !have_curl() {
            eprintln!("skipped: curl not installed");
            return;
        }
        let dir = scratch("fetch");
        let source = dir.join("source.bin");
        std::fs::write(&source, vec![7u8; 4096]).unwrap();
        let url = format!("file://{}", source.display());
        let lines = RefCell::new(Vec::new());
        let log = |l: &str| lines.borrow_mut().push(l.to_string());

        let dest = dir.join("nested/dir/model.bin");
        fetch(&url, &dest, Some(4096), "model.bin", &[], &log).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), vec![7u8; 4096]);
        assert!(!dir.join("nested/dir/model.bin.part").exists());
        assert!(lines.borrow()[0].contains("model.bin"));

        // Wrong size: error, nothing left behind.
        let dest2 = dir.join("short.bin");
        let e = fetch(&url, &dest2, Some(5000), "short.bin", &[], &log).unwrap_err();
        assert!(e.0.contains("expected 5000"), "{e}");
        assert!(!dest2.exists() && !dir.join("short.bin.part").exists());

        // Missing source: curl's own error is reported.
        let e = fetch(&format!("{url}.nope"), &dest2, None, "nope", &[], &log).unwrap_err();
        assert!(e.0.contains("curl"), "{e}");
        assert!(!dest2.exists());
        cleanup(&[&dest, &source], &[&dir.join("nested/dir"), &dir.join("nested"), &dir]);
    }
}
