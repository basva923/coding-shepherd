//! WAV container encode/decode and sample-rate conversion.

use crate::{Audio, Result, VoiceError};

/// Encode as 16-bit PCM mono WAV.
pub fn wav_encode(audio: &Audio) -> Vec<u8> {
    let data_len = (audio.samples.len() * 2).min(u32::MAX as usize - 36) as u32;
    let rate = audio.sample_rate;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&rate.saturating_mul(2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in audio.samples.iter().take(data_len as usize / 2) {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Decode a WAV file (integer PCM 8/16/24/32-bit or 32/64-bit float, any
/// channel count) to mono float samples at the file's own sample rate.
pub fn wav_decode(bytes: &[u8]) -> Result<Audio> {
    let bad = |what: &str| VoiceError(format!("invalid WAV: {what}"));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad("missing RIFF/WAVE header"));
    }
    // (format tag, channels, sample rate, bits per sample)
    let mut fmt: Option<(u16, usize, u32, usize)> = None;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let declared = u32_at(bytes, pos + 4) as usize;
        let body = pos + 8;
        // Streamed files leave the data size as 0 or 0xFFFFFFFF; clamp to what is there.
        let available = bytes.len() - body;
        let size = if id == b"data" && (declared == 0 || declared > available) { available } else { declared.min(available) };
        let chunk = &bytes[body..body + size];
        if id == b"fmt " {
            if size < 16 {
                return Err(bad("fmt chunk too short"));
            }
            let mut tag = u16_at(chunk, 0);
            if tag == 0xFFFE && size >= 26 {
                tag = u16_at(chunk, 24); // WAVE_FORMAT_EXTENSIBLE: real tag starts the sub-format GUID
            }
            fmt = Some((tag, u16_at(chunk, 2) as usize, u32_at(chunk, 4), u16_at(chunk, 14) as usize));
        } else if id == b"data" {
            data = Some(chunk);
            break;
        }
        pos = body + size + (size & 1);
    }
    let (tag, channels, sample_rate, bits) = fmt.ok_or_else(|| bad("no fmt chunk before data"))?;
    let data = data.ok_or_else(|| bad("no data chunk"))?;
    if channels == 0 || sample_rate == 0 {
        return Err(bad("zero channels or sample rate"));
    }
    let width = bits / 8;
    let read: fn(&[u8]) -> f32 = match (tag, bits) {
        (1, 8) => |b| (b[0] as f32 - 128.0) / 128.0,
        (1, 16) => |b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (1, 24) => |b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (1, 32) => |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (3, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (3, 64) => |b| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        _ => return Err(VoiceError(format!("unsupported WAV encoding (format tag {tag}, {bits} bits)"))),
    };
    let frame = width * channels;
    let scale = 1.0 / channels as f32;
    let samples = data
        .chunks_exact(frame)
        .map(|f| {
            let sum: f32 = f.chunks_exact(width).map(read).sum();
            let v = sum * scale;
            if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 }
        })
        .collect();
    Ok(Audio { samples, sample_rate })
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Zeroth-order modified Bessel function (power series), for the Kaiser window.
fn bessel_i0(x: f64) -> f64 {
    let half_sq = x * x / 4.0;
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-12 {
        term *= half_sq / (k * k);
        sum += term;
        k += 1.0;
    }
    sum
}

/// Number of sinc zero crossings on each side of the kernel centre.
const SINC_ZEROS: f64 = 16.0;
/// Kaiser window shape; ~80 dB stop-band rejection.
const KAISER_BETA: f64 = 8.0;
/// Pass-band edge as a fraction of the lower Nyquist frequency.
const ROLLOFF: f64 = 0.94;

/// Band-limited (Kaiser-windowed sinc) sample-rate conversion. The low-pass
/// follows the lower of the two rates, so downsampling does not alias.
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || from == 0 || to == 0 || samples.is_empty() {
        return samples.to_vec();
    }
    let divisor = gcd(from as u64, to as u64);
    // Output sample `i` sits at input position `i * step / phases`.
    let phases = (to as u64 / divisor) as usize;
    let step = from as u64 / divisor;
    let cutoff = (to as f64 / from as f64).min(1.0) * ROLLOFF;
    let half = (SINC_ZEROS / cutoff).ceil() as isize;
    let taps = (2 * half + 1) as usize;
    let out_len = ((samples.len() as u64 * to as u64).div_ceil(from as u64)) as usize;

    let inv_i0 = 1.0 / bessel_i0(KAISER_BETA);
    let kernel = |x: f64| -> f64 {
        let r = x / (half as f64 + 1.0);
        if r.abs() >= 1.0 {
            return 0.0;
        }
        let window = bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) * inv_i0;
        let t = std::f64::consts::PI * cutoff * x;
        let sinc = if t.abs() < 1e-9 { 1.0 } else { t.sin() / t };
        cutoff * sinc * window
    };
    // Taps for one fractional offset, normalised to unity DC gain.
    let fill = |frac: f64, row: &mut [f32]| {
        let mut sum = 0.0;
        for (k, dst) in row.iter_mut().enumerate() {
            let v = kernel(k as f64 - half as f64 - frac);
            sum += v;
            *dst = v as f32;
        }
        let gain = (1.0 / sum) as f32;
        row.iter_mut().for_each(|v| *v *= gain);
    };
    let convolve = |centre: isize, row: &[f32]| -> f32 {
        let first = centre - half;
        let lo = (-first).max(0) as usize;
        let hi = (samples.len() as isize - first).clamp(0, taps as isize) as usize;
        if lo >= hi {
            return 0.0;
        }
        let input = &samples[(first + lo as isize) as usize..(first + hi as isize) as usize];
        row[lo..hi].iter().zip(input).map(|(a, b)| a * b).sum()
    };

    let mut out = Vec::with_capacity(out_len);
    // Common rate pairs reduce to a small number of distinct phases: tabulate them.
    if phases.saturating_mul(taps) <= 1 << 21 {
        let mut table = vec![0f32; phases * taps];
        for (p, row) in table.chunks_exact_mut(taps).enumerate() {
            fill(p as f64 / phases as f64, row);
        }
        for i in 0..out_len as u64 {
            let pos = i * step;
            let phase = (pos % phases as u64) as usize;
            out.push(convolve((pos / phases as u64) as isize, &table[phase * taps..(phase + 1) * taps]));
        }
    } else {
        let mut row = vec![0f32; taps];
        for i in 0..out_len as u64 {
            let pos = i * step;
            fill((pos % phases as u64) as f64 / phases as f64, &mut row);
            out.push(convolve((pos / phases as u64) as isize, &row));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| 0.5 * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn wav_round_trip_pcm16() {
        let audio = Audio { samples: sine(440.0, 16000, 0.25), sample_rate: 16000 };
        let bytes = wav_encode(&audio);
        assert_eq!(bytes.len(), 44 + audio.samples.len() * 2);
        assert_eq!(&bytes[0..4], b"RIFF");
        let back = wav_decode(&bytes).unwrap();
        assert_eq!(back.sample_rate, 16000);
        assert_eq!(back.samples.len(), audio.samples.len());
        for (a, b) in audio.samples.iter().zip(&back.samples) {
            assert!((a - b).abs() < 1.0 / 16000.0, "{a} vs {b}");
        }
    }

    #[test]
    fn wav_encode_clamps_out_of_range() {
        let bytes = wav_encode(&Audio { samples: vec![2.0, -2.0, 0.0], sample_rate: 8000 });
        let back = wav_decode(&bytes).unwrap();
        assert!((back.samples[0] - 1.0).abs() < 1e-3);
        assert!((back.samples[1] + 1.0).abs() < 1e-3);
        assert_eq!(back.samples[2], 0.0);
    }

    /// Hand-built float32 stereo WAV with an extra chunk before `data`.
    #[test]
    fn wav_decode_float_stereo_downmix() {
        let frames: [(f32, f32); 3] = [(0.5, 0.5), (1.0, 0.0), (-0.25, -0.75)];
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&48000u32.to_le_bytes());
        b.extend_from_slice(&(48000u32 * 8).to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(b"LIST");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(b"abc\0"); // odd-sized chunk plus pad byte
        b.extend_from_slice(b"data");
        b.extend_from_slice(&24u32.to_le_bytes());
        for (l, r) in frames {
            b.extend_from_slice(&l.to_le_bytes());
            b.extend_from_slice(&r.to_le_bytes());
        }
        let audio = wav_decode(&b).unwrap();
        assert_eq!(audio.sample_rate, 48000);
        assert_eq!(audio.samples, vec![0.5, 0.5, -0.5]);
    }

    #[test]
    fn wav_decode_rejects_garbage() {
        assert!(wav_decode(b"").is_err());
        assert!(wav_decode(b"not a wav file at all").is_err());
        assert!(wav_decode(b"RIFF\0\0\0\0WAVEdata\x04\0\0\0\0\0\0\0").is_err());
        let mut truncated = wav_encode(&Audio { samples: vec![0.1; 100], sample_rate: 16000 });
        truncated.truncate(101);
        assert_eq!(wav_decode(&truncated).unwrap().samples.len(), (101 - 44) / 2);
    }

    #[test]
    fn resample_length_and_energy() {
        let input = sine(440.0, 44100, 1.0);
        let out = resample(&input, 44100, 16000);
        assert_eq!(out.len(), 16000);
        let ratio = rms(&out[800..15200]) / rms(&input);
        assert!((ratio - 1.0).abs() < 0.02, "energy ratio {ratio}");
        // Still a 440 Hz tone: about 880 zero crossings per second.
        let crossings = out.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
        assert!((870..=890).contains(&crossings), "{crossings} zero crossings");

        let up = resample(&out, 16000, 44100);
        assert_eq!(up.len(), 44100);
        let ratio = rms(&up[2000..42000]) / rms(&input);
        assert!((ratio - 1.0).abs() < 0.02, "energy ratio {ratio}");
    }

    #[test]
    fn resample_removes_content_above_new_nyquist() {
        // 10 kHz cannot be represented at 16 kHz; it must be filtered out, not aliased.
        let out = resample(&sine(10_000.0, 44100, 0.5), 44100, 16000);
        assert!(rms(&out) < 0.002, "alias energy {}", rms(&out));
        // 3 kHz is in band at 16 kHz and must survive.
        let out = resample(&sine(3000.0, 48000, 0.5), 48000, 16000);
        assert!((rms(&out[400..7600]) / 0.3536 - 1.0).abs() < 0.02);
    }

    #[test]
    fn resample_edge_cases() {
        assert!(resample(&[], 44100, 16000).is_empty());
        assert_eq!(resample(&[0.1, 0.2], 16000, 16000), vec![0.1, 0.2]);
        // Awkward ratio takes the direct (untabulated) path.
        let out = resample(&sine(200.0, 44101, 0.2), 44101, 15999);
        assert_eq!(out.len(), (8820usize * 15999).div_ceil(44101));
        assert!((rms(&out[300..2900]) / 0.3536 - 1.0).abs() < 0.03);
        // DC stays DC.
        let out = resample(&[0.25; 4000], 8000, 16000);
        assert!(out[2000..6000].iter().all(|v| (v - 0.25).abs() < 1e-3));
    }
}
