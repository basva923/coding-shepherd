//! English text to phonemes, for a synthesiser that reads phonemes (Kokoro).
//!
//! The alphabet is the one Kokoro was trained on (misaki's: IPA, with one
//! letter per diphthong and stress marks in front of the stressed vowel),
//! and so is the lexicon: about 180 000 words, downloaded with the model.
//! A word the lexicon lacks is, in this order: a known word with an ending
//! (`-s`, `-ed`, `-ing`), an abbreviation that is spelled out, two known
//! words written as one ("worktree"), or read by letter-to-sound rules.
//!
//! This replaces a phonemiser program on the server (espeak-ng) and a
//! part-of-speech tagger: a word with two pronunciations gets its usual one.

use std::path::Path;

use crate::json::Json;
use crate::{Result, VoiceError};

const PRIMARY: char = 'ˈ';
const SECONDARY: char = 'ˌ';
const VOWELS: &str = "AIOQWYaiuæɑɒɔəɛɜɪʊʌᵻ";
const CONSONANTS: &str = "bdfhjklmnpstvwzðŋɡɹɾʃʒʤʧθ";
/// After these a `t` is a flap in American English ("waited", "writing").
const FLAP_BEFORE: &str = "AIOWYiuæɑəɛɪɹʊʌ";

/// Words of the trade the lexicon lacks or gets wrong.
const TRADE: &[(&str, &str)] = &[
    ("arg", "ˈɑɹɡ"),
    ("config", "kənfˈɪɡ"),
    ("dev", "dˈɛv"),
    ("env", "ˈɛnv"),
    ("json", "ʤˈAsən"),
    ("kokoro", "kəkˈɔɹO"),
    ("kubectl", "kjˈub kəntɹˈOl"),
    ("kubernetes", "kˌubəɹnˈɛɾiz"),
    ("linux", "lˈɪnəks"),
    ("mysql", "mˌI ˌɛskjuˈɛl"),
    ("nginx", "ˈɛnʤɪn ˈɛks"),
    ("oauth", "ˈOˌɔθ"),
    ("param", "pəɹˈæm"),
    ("plugin", "plˈʌɡˌɪn"),
    ("popup", "pˈɑpˌʌp"),
    ("postgres", "pˈOstɡɹɛs"),
    ("pytest", "pˈItˌɛst"),
    ("readme", "ɹˈidmi"),
    ("redis", "ɹˈɛdɪs"),
    ("rustc", "ɹˈʌst sˈi"),
    ("sqlite", "ˌɛskjuˌɛlˈIt"),
    ("stderr", "stˈændəɹd ˈɛɹəɹ"),
    ("stdin", "stˈændəɹd ˈɪn"),
    ("stdout", "stˈændəɹd ˈWt"),
    ("sudo", "sˈudu"),
    ("todo", "tədˈu"),
    ("vite", "vˈit"),
    ("wasm", "wˈɑzəm"),
    ("webauthn", "wˈɛb ɔθˈɛn"),
    ("yaml", "jˈæməl"),
    ("yml", "jˈæməl"),
];

/// Abbreviations that look like words but are said letter by letter.
/// (One without a vowel is spelled anyway.)
const SPELLED: &[&str] = &["api", "aws", "ci", "cli", "cpu", "gpu", "ide", "ip", "uat", "ui", "url"];

/// The pronunciation lexicon: every word and its phonemes in one string,
/// with a sorted index into it. A map of owned strings would take four
/// times the memory for the same lookups.
struct Lexicon {
    /// `word\tphonemes\n`, repeated.
    text: String,
    /// Where each entry starts, ordered by word.
    entries: Vec<u32>,
}

impl Lexicon {
    /// `files` in order of trust: an earlier file's entry wins.
    fn load(files: &[&Path]) -> Result<Lexicon> {
        let mut text = String::new();
        for path in files {
            let source = std::fs::read_to_string(path).map_err(|e| VoiceError(format!("cannot read {}: {e}", path.display())))?;
            let Json::Obj(words) = Json::parse(&source).map_err(|e| VoiceError(format!("{}: {e}", path.display())))? else {
                return Err(VoiceError(format!("{}: not a pronunciation lexicon", path.display())));
            };
            for (word, value) in &words {
                // A word that differs by part of speech lists its usual form as DEFAULT.
                let Some(phonemes) = value.as_str().or_else(|| value.get("DEFAULT").and_then(Json::as_str)) else { continue };
                if word.is_empty() || phonemes.is_empty() || word.contains(['\t', '\n']) || phonemes.contains(['\t', '\n']) {
                    continue;
                }
                text.push_str(word);
                text.push('\t');
                text.push_str(phonemes);
                text.push('\n');
            }
        }
        if text.len() >= u32::MAX as usize {
            return Err(VoiceError("the pronunciation lexicon is too large".into()));
        }
        let mut entries: Vec<u32> =
            std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i as u32 + 1)).filter(|&start| (start as usize) < text.len()).collect();
        let word = |start: u32| text[start as usize..].split('\t').next().unwrap_or_default();
        // Stable, so of two entries for one word the earlier file's stays first.
        entries.sort_by(|a, b| word(*a).cmp(word(*b)));
        entries.dedup_by(|later, first| word(*later) == word(*first));
        if entries.len() < 1000 {
            return Err(VoiceError("the pronunciation lexicon is almost empty".into()));
        }
        Ok(Lexicon { text, entries })
    }

    fn entry(&self, start: u32) -> (&str, &str) {
        let line = self.text[start as usize..].split('\n').next().unwrap_or_default();
        line.split_once('\t').unwrap_or((line, ""))
    }

    fn get(&self, word: &str) -> Option<&str> {
        let found = self.entries.binary_search_by(|start| self.entry(*start).0.cmp(word)).ok()?;
        Some(self.entry(self.entries[found]).1)
    }
}

pub(crate) struct Phonemizer {
    lexicon: Lexicon,
}

/// A piece of a sentence, on its way to phonemes.
enum Piece {
    Word { text: String, phonemes: String },
    Punct(char),
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|first| first.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
}

/// The stressed syllables of `phonemes`, all made secondary: for the part
/// of a compound that does not carry the stress.
fn demote(phonemes: &str) -> String {
    phonemes.replace(PRIMARY, &SECONDARY.to_string())
}

impl Phonemizer {
    pub(crate) fn load(gold: &Path, silver: &Path) -> Result<Phonemizer> {
        Ok(Phonemizer { lexicon: Lexicon::load(&[gold, silver])? })
    }

    /// A word as it stands in the lexicon, whatever its capitals.
    fn listed(&self, word: &str) -> Option<String> {
        let lower = word.to_ascii_lowercase();
        if let Some((_, phonemes)) = TRADE.iter().find(|(known, _)| *known == lower) {
            return Some((*phonemes).to_owned());
        }
        self.lexicon.get(word).or_else(|| self.lexicon.get(&lower)).or_else(|| self.lexicon.get(&capitalized(&lower))).map(str::to_owned)
    }

    /// A listed word with `-s`, `-ed` or `-ing` (the rules of English spelling).
    fn inflected(&self, word: &str) -> Option<String> {
        let ends = |suffix: &str| word.ends_with(suffix);
        let cut = |n: usize| &word[..word.len() - n];
        let last = |stem: &str| stem.chars().next_back().unwrap_or(' ');
        let before_last = |stem: &str| stem.chars().rev().nth(1).unwrap_or(' ');
        if word.len() >= 3 && ends("s") {
            let stem = if !ends("ss") && self.listed(cut(1)).is_some() {
                self.listed(cut(1))
            } else if (ends("'s") || (word.len() > 4 && ends("es") && !ends("ies"))) && self.listed(cut(2)).is_some() {
                self.listed(cut(2))
            } else if word.len() > 4 && ends("ies") {
                self.listed(&format!("{}y", cut(3)))
            } else {
                None
            };
            if let Some(stem) = stem {
                let ending = match last(&stem) {
                    c if "ptkfθ".contains(c) => "s",
                    c if "szʃʒʧʤ".contains(c) => "ᵻz",
                    _ => "z",
                };
                return Some(stem + ending);
            }
        }
        if word.len() >= 4 && ends("d") {
            let stem = if !ends("dd") && self.listed(cut(1)).is_some() {
                self.listed(cut(1))
            } else if word.len() > 4 && ends("ed") && !ends("eed") {
                self.listed(cut(2))
            } else {
                None
            };
            if let Some(stem) = stem {
                return Some(match last(&stem) {
                    c if "pkfθʃsʧ".contains(c) => stem + "t",
                    'd' => stem + "ᵻd",
                    't' if FLAP_BEFORE.contains(before_last(&stem)) => format!("{}ɾᵻd", &stem[..stem.len() - 1]),
                    't' => stem + "ᵻd",
                    _ => stem + "d",
                });
            }
        }
        if word.len() >= 5 && ends("ing") {
            let bytes = word.as_bytes();
            let doubled =
                word.len() > 5 && (ends("cking") || (bytes[bytes.len() - 4] == bytes[bytes.len() - 5] && b"bcdgklmnprstvxz".contains(&bytes[bytes.len() - 4])));
            let stem = if word.len() > 5 && self.listed(cut(3)).is_some() {
                self.listed(cut(3))
            } else if let Some(stem) = self.listed(&format!("{}e", cut(3))) {
                Some(stem)
            } else if doubled {
                self.listed(cut(4))
            } else {
                None
            };
            if let Some(stem) = stem {
                return Some(if last(&stem) == 't' && FLAP_BEFORE.contains(before_last(&stem)) {
                    format!("{}ɾɪŋ", &stem[..stem.len() - 1])
                } else {
                    stem + "ɪŋ"
                });
            }
        }
        None
    }

    fn known(&self, word: &str) -> Option<String> {
        self.listed(word).or_else(|| self.inflected(word)).or_else(|| self.inflected(&word.to_ascii_lowercase()))
    }

    /// Letter by letter, the stress on the last one.
    fn spell(&self, word: &str) -> String {
        let letters: Vec<String> = word
            .chars()
            .filter(char::is_ascii_alphabetic)
            .filter_map(|c| self.lexicon.get(c.to_ascii_uppercase().encode_utf8(&mut [0; 4])))
            .map(demote)
            .collect();
        let Some((last, rest)) = letters.split_last() else { return String::new() };
        rest.concat() + &last.replace(SECONDARY, &PRIMARY.to_string())
    }

    /// Two known words written as one. Of several ways to cut, the most
    /// even one: it is the least likely to be a coincidence.
    fn compound(&self, word: &str) -> Option<String> {
        if word.len() < 6 || !word.is_ascii() {
            return None;
        }
        let cut =
            (3..=word.len() - 3).filter(|&i| self.known(&word[..i]).is_some() && self.known(&word[i..]).is_some()).max_by_key(|&i| i.min(word.len() - i))?;
        Some(self.known(&word[..cut])? + &demote(&self.known(&word[cut..])?))
    }

    /// One word (ASCII letters and apostrophes) as phonemes. Never empty
    /// for a word with a letter in it.
    fn word(&self, word: &str) -> String {
        let word = word.trim_matches('\'');
        if let Some(phonemes) = self.known(word) {
            return phonemes;
        }
        let lower = word.to_ascii_lowercase();
        let letters = word.chars().filter(char::is_ascii_alphabetic).count();
        let upper = word.chars().all(|c| !c.is_ascii_lowercase());
        if letters <= 1 || SPELLED.contains(&lower.as_str()) || !lower.contains(['a', 'e', 'i', 'o', 'u', 'y']) || (upper && letters <= 5) {
            return self.spell(word);
        }
        // camelCase and PascalCase: each part is a word.
        let humps = split_humps(word);
        if humps.len() > 1 {
            return humps.iter().enumerate().map(|(i, part)| if i == 0 { self.word(part) } else { demote(&self.word(part)) }).collect();
        }
        if let Some(phonemes) = self.compound(&lower) {
            return phonemes;
        }
        if upper {
            return self.spell(word);
        }
        letter_to_sound(&lower)
    }

    /// A normalised chunk of text (plain ASCII, see `text::normalize`) as
    /// phonemes with its punctuation, ready for the model's alphabet.
    pub(crate) fn phonemize(&self, text: &str) -> String {
        let mut pieces: Vec<Piece> = tokenize(text)
            .into_iter()
            .map(|token| match token {
                Token::Punct(c) => Piece::Punct(c),
                Token::Word(text) => Piece::Word { phonemes: self.word(&text), text },
            })
            .collect();
        // A few short words depend on what follows them.
        for i in (0..pieces.len()).rev() {
            // Whether the next word starts with a vowel; `None` at a pause.
            let next_vowel = match pieces.get(i + 1) {
                Some(Piece::Word { phonemes, .. }) => phonemes.chars().find(|c| VOWELS.contains(*c) || CONSONANTS.contains(*c)).map(|c| VOWELS.contains(c)),
                _ => None,
            };
            let next_is_to = matches!(pieces.get(i + 1), Some(Piece::Word { text, .. }) if text.eq_ignore_ascii_case("to"));
            let starts_clause = i == 0 || matches!(pieces[i - 1], Piece::Punct(_));
            let Piece::Word { text, phonemes } = &mut pieces[i] else { continue };
            let special = match text.as_str() {
                "a" => Some("ɐ"),
                // The article at the start of a sentence, the letter elsewhere.
                "A" if starts_clause && next_vowel.is_some() => Some("ɐ"),
                "an" | "An" => Some("ɐn"),
                "I" => Some("ˌI"),
                "the" | "The" => Some(if next_vowel == Some(true) { "ði" } else { "ðə" }),
                "to" | "To" => Some(match next_vowel {
                    None => "tu",
                    Some(true) => "tʊ",
                    Some(false) => "tə",
                }),
                "in" | "In" => Some(if next_vowel.is_none() { "ˈɪn" } else { "ɪn" }),
                "used" | "Used" if next_is_to => Some("jˈust"),
                "vs" => Some("vˈɜɹsəs"),
                _ => None,
            };
            if let Some(special) = special {
                *phonemes = special.to_owned();
            }
        }
        let mut out = String::new();
        for piece in &pieces {
            match piece {
                Piece::Word { phonemes, .. } if phonemes.is_empty() => {}
                Piece::Word { phonemes, .. } => {
                    if !out.is_empty() && !out.ends_with('(') {
                        out.push(' ');
                    }
                    out.push_str(phonemes);
                }
                Piece::Punct('(') => {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push('(');
                }
                Piece::Punct('—') => out.push_str(" —"),
                // Punctuation with nothing said before it says nothing.
                Piece::Punct(c) if !out.is_empty() && !out.ends_with(*c) => out.push(*c),
                Piece::Punct(_) => {}
            }
        }
        // The model's alphabet writes the flap and the glottal stop this way.
        out.replace('ɾ', "T").replace('ʔ', "t")
    }
}

/// "getUserName" → get, User, Name; "HTTPServer" → HTTP, Server.
fn split_humps(word: &str) -> Vec<&str> {
    let bytes = word.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    for i in 1..bytes.len() {
        let lower_then_upper = bytes[i - 1].is_ascii_lowercase() && bytes[i].is_ascii_uppercase();
        let acronym_then_word = bytes[i - 1].is_ascii_uppercase() && bytes[i].is_ascii_uppercase() && bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase);
        if lower_then_upper || acronym_then_word {
            parts.push(&word[start..i]);
            start = i;
        }
    }
    parts.push(&word[start..]);
    parts
}

enum Token {
    Word(String),
    Punct(char),
}

/// Cut a chunk into words and punctuation. Numbers and symbols become the
/// words they are read as.
fn tokenize(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or(' ');
    let mut tokens = Vec::new();
    let word = |tokens: &mut Vec<Token>, text: &str| tokens.push(Token::Word(text.to_owned()));
    let mut dollars = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let previous = if i == 0 { ' ' } else { chars[i - 1] };
        if c.is_ascii_alphabetic() {
            let start = i;
            while at(i).is_ascii_alphabetic() || (at(i) == '\'' && at(i + 1).is_ascii_alphabetic()) {
                i += 1;
            }
            tokens.push(Token::Word(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while at(i).is_ascii_digit() || (matches!(at(i), '.' | ',') && at(i + 1).is_ascii_digit()) {
                i += 1;
            }
            let number: String = chars[start..i].iter().collect();
            let suffix: String = chars[i..].iter().take(2).collect::<String>().to_ascii_lowercase();
            let ordinal = matches!(suffix.as_str(), "st" | "nd" | "rd" | "th") && !at(i + 2).is_ascii_alphanumeric() && !number.contains('.');
            if ordinal {
                i += 2;
            }
            for spoken in number_words(&number, ordinal) {
                word(&mut tokens, &spoken);
            }
            if std::mem::take(&mut dollars) {
                word(&mut tokens, if number == "1" { "dollar" } else { "dollars" });
            }
            continue;
        }
        match c {
            '.' if at(i + 1) == '.' => {
                while at(i) == '.' {
                    i += 1;
                }
                tokens.push(Token::Punct('…'));
                continue;
            }
            // "main.rs", "example.com": the dot is said.
            '.' if previous.is_ascii_alphanumeric() && at(i + 1).is_ascii_alphanumeric() => word(&mut tokens, "dot"),
            ';' | ':' | ',' | '.' | '!' | '?' | '(' | ')' => tokens.push(Token::Punct(c)),
            '-' if previous == ' ' && at(i + 1) == ' ' => tokens.push(Token::Punct('—')),
            '-' if previous == ' ' && at(i + 1).is_ascii_digit() => word(&mut tokens, "minus"),
            '%' => word(&mut tokens, "percent"),
            '&' => word(&mut tokens, "and"),
            '+' => word(&mut tokens, "plus"),
            '$' if at(i + 1).is_ascii_digit() => dollars = true,
            _ => {}
        }
        i += 1;
    }
    tokens
}

const ONES: [&str; 20] = [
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
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
const ORDINALS: &[(&str, &str)] =
    &[("one", "first"), ("two", "second"), ("three", "third"), ("five", "fifth"), ("eight", "eighth"), ("nine", "ninth"), ("twelve", "twelfth")];

fn cardinal(n: u64, out: &mut Vec<String>) {
    for (size, name) in [(1_000_000_000, "billion"), (1_000_000, "million"), (1000, "thousand")] {
        if n >= size {
            cardinal(n / size, out);
            out.push(name.into());
            if !n.is_multiple_of(size) {
                cardinal(n % size, out);
            }
            return;
        }
    }
    if n >= 100 {
        out.push(ONES[(n / 100) as usize].into());
        out.push("hundred".into());
        if !n.is_multiple_of(100) {
            cardinal(n % 100, out);
        }
    } else if n >= 20 {
        out.push(TENS[(n / 10) as usize].into());
        if !n.is_multiple_of(10) {
            out.push(ONES[(n % 10) as usize].into());
        }
    } else {
        out.push(ONES[n as usize].into());
    }
}

/// A number as written ("1,250", "3.14", "1.2.3", "007", "2nd") as the
/// words it is read as.
fn number_words(number: &str, ordinal: bool) -> Vec<String> {
    let mut out = Vec::new();
    let digits = |part: &str, out: &mut Vec<String>| out.extend(part.chars().filter_map(|c| c.to_digit(10)).map(|d| ONES[d as usize].to_owned()));
    let parts: Vec<String> = number.split('.').map(|part| part.replace(',', "")).collect();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push("point".into());
        }
        // Whole numbers are counted; decimals, codes and very long numbers are read digit by digit.
        let counted = (i == 0 || parts.len() > 2) && part.len() <= 12 && !(part.len() > 1 && part.starts_with('0'));
        match part.parse::<u64>() {
            Ok(value) if counted => cardinal(value, &mut out),
            _ => digits(part, &mut out),
        }
    }
    if ordinal && let Some(last) = out.last_mut() {
        *last = match ORDINALS.iter().find(|(cardinal, _)| cardinal == last) {
            Some((_, ordinal)) => (*ordinal).to_owned(),
            None if last.ends_with('y') => format!("{}ieth", &last[..last.len() - 1]),
            None => format!("{last}th"),
        };
    }
    out
}

/// A word nothing else knows, read by the commonest spelling rules of
/// English, with the stress on the first syllable. Rough, but it is the
/// last resort: names and made-up identifiers end up here.
fn letter_to_sound(word: &str) -> String {
    let w = word.as_bytes();
    let vowel = |i: usize| w.get(i).is_some_and(|c| b"aeiouy".contains(c));
    let mut out = String::new();
    let mut said_vowel = false;
    let mut i = 0;
    while i < w.len() {
        let rest = &word[i..];
        let last = |n: usize| i + n == w.len();
        // (letters read, their sound)
        let (read, sound): (usize, &str) = if rest.starts_with("tion") {
            (4, "ʃən")
        } else if rest.starts_with("sion") {
            (4, "ʒən")
        } else if rest == "ture" {
            (4, "ʧəɹ")
        } else if rest.starts_with("igh") {
            (3, "I")
        } else if rest.starts_with("tch") {
            (3, "ʧ")
        } else if rest.starts_with("dge") {
            (3, "ʤ")
        } else if rest.starts_with("sch") {
            (3, "sk")
        } else if rest.starts_with("ch") {
            (2, "ʧ")
        } else if rest.starts_with("sh") {
            (2, "ʃ")
        } else if rest.starts_with("th") {
            (2, "θ")
        } else if rest.starts_with("ph") {
            (2, "f")
        } else if rest.starts_with("ck") {
            (2, "k")
        } else if rest.starts_with("qu") {
            (2, "kw")
        } else if rest.starts_with("wh") {
            (2, "w")
        } else if i == 0 && rest.starts_with("wr") {
            (2, "ɹ")
        } else if i == 0 && (rest.starts_with("kn") || rest.starts_with("gn")) {
            (2, "n")
        } else if rest.starts_with("ng") {
            (2, if vowel(i + 2) { "ŋɡ" } else { "ŋ" })
        } else if rest.starts_with("gh") {
            (2, if i == 0 { "ɡ" } else { "" })
        } else if !vowel(i) && w.get(i + 1) == Some(&w[i]) {
            // A doubled consonant is said once.
            (1, "")
        } else if rest.starts_with("ee") || rest.starts_with("ea") {
            (2, "i")
        } else if rest.starts_with("oo") {
            (2, "u")
        } else if rest.starts_with("ou") {
            (2, "W")
        } else if rest.starts_with("ow") {
            (2, if last(2) { "O" } else { "W" })
        } else if rest.starts_with("oi") || rest.starts_with("oy") {
            (2, "Y")
        } else if rest.starts_with("ai") || rest.starts_with("ay") {
            (2, "A")
        } else if rest.starts_with("au") || rest.starts_with("aw") {
            (2, "ɔ")
        } else if rest.starts_with("oa") {
            (2, "O")
        } else if rest.starts_with("ew") || rest.starts_with("eu") {
            (2, "ju")
        } else if rest == "ue" {
            (2, "u")
        } else if rest == "ie" || rest == "ey" {
            (2, "i")
        } else if rest.starts_with("ar") && !vowel(i + 2) {
            (2, "ɑɹ")
        } else if rest.starts_with("or") && !vowel(i + 2) {
            (2, "ɔɹ")
        } else if (rest.starts_with("er") || rest.starts_with("ir") || rest.starts_with("ur")) && !vowel(i + 2) {
            (2, if last(2) { "əɹ" } else { "ɜɹ" })
        } else if vowel(i) && w[i] != b'y' && !vowel(i + 1) && w.get(i + 1).is_some_and(|c| *c != b'x') && w.get(i + 2) == Some(&b'e') && last(3) {
            // A final e makes the vowel before it long ("make", "node").
            (
                1,
                match w[i] {
                    b'a' => "A",
                    b'e' => "i",
                    b'i' => "I",
                    b'o' => "O",
                    _ => "u",
                },
            )
        } else {
            (
                1,
                match w[i] {
                    b'e' if last(1) => {
                        if said_vowel {
                            ""
                        } else {
                            "i"
                        }
                    }
                    b'y' if i == 0 => "j",
                    b'y' if last(1) => {
                        if said_vowel {
                            "i"
                        } else {
                            "I"
                        }
                    }
                    b'y' => "ɪ",
                    b'a' if last(1) && i > 0 => "ə",
                    b'o' if last(1) => "O",
                    b'i' if last(1) => "i",
                    b'u' if last(1) => "u",
                    b'a' => "æ",
                    b'e' => "ɛ",
                    b'i' => "ɪ",
                    b'o' => "ɑ",
                    b'u' => "ʌ",
                    b'c' => {
                        if matches!(w.get(i + 1), Some(b'e' | b'i' | b'y')) {
                            "s"
                        } else {
                            "k"
                        }
                    }
                    b'g' => {
                        if matches!(w.get(i + 1), Some(b'e' | b'i' | b'y')) {
                            "ʤ"
                        } else {
                            "ɡ"
                        }
                    }
                    b'j' => "ʤ",
                    b'q' => "k",
                    b'r' => "ɹ",
                    b'x' => {
                        if i == 0 {
                            "z"
                        } else {
                            "ks"
                        }
                    }
                    _ => &word[i..i + 1],
                },
            )
        };
        if !said_vowel && sound.chars().any(|c| VOWELS.contains(c)) {
            said_vowel = true;
            // The stress mark stands right in front of the vowel.
            let vowel_at = sound.char_indices().find(|(_, c)| VOWELS.contains(*c)).map_or(0, |(at, _)| at);
            out.push_str(&sound[..vowel_at]);
            out.push(PRIMARY);
            out.push_str(&sound[vowel_at..]);
        } else {
            out.push_str(sound);
        }
        i += read;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lexicon of the few words the tests need, in the format of the real one.
    fn phonemizer() -> Phonemizer {
        // Tests run side by side: each gets a directory of its own.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "shepherd-voice-test-{}-lexicon-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut gold = String::from("{");
        for i in 0..1200 {
            gold.push_str(&format!("\"filler{i}\": \"f\", "));
        }
        for (letter, sound) in [
            ("A", "ˈA"),
            ("B", "bˈi"),
            ("C", "sˈi"),
            ("I", "ˈI"),
            ("L", "ˈɛl"),
            ("M", "ˈɛm"),
            ("N", "ˈɛn"),
            ("P", "pˈi"),
            ("R", "ˈɑɹ"),
            ("U", "jˈu"),
            ("X", "ˈɛks"),
        ] {
            gold.push_str(&format!("\"{letter}\": \"{sound}\", "));
        }
        gold.push_str(
            r#""the": "ði", "to": "tu", "test": "tˈɛst", "pass": "pˈæs", "wait": "wˈAt", "merge": "mˈɜɹʤ", "run": "ɹˈʌn", "work": "wˈɜɹk",
            "tree": "tɹˈi", "apple": "ˈæpᵊl", "build": "bˈɪld", "used": {"DEFAULT": "jˈuzd", "VBD": "jˈust"}, "it": "ɪt", "two": "tˈu",
            "hundred": "hˈʌndɹəd", "five": "fˈIv", "point": "pˈYnt", "one": "wˈʌn", "second": "sˈɛkənd", "dot": "dˈɑt", "main": "mˈAn",
            "git": "ɡˈɪt", "hub": "hˈʌb", "all": "ˈɔl", "percent": "pəɹsˈɛnt", "twenty": "twˈɛnti", "city": "sˈɪɾi"}"#,
        );
        let (gold_path, silver_path) = (dir.join("gold.json"), dir.join("silver.json"));
        std::fs::write(&gold_path, gold).unwrap();
        std::fs::write(&silver_path, r#"{"test": "wrong", "silver": "sˈɪlvəɹ"}"#).unwrap();
        let phonemizer = Phonemizer::load(&gold_path, &silver_path).unwrap();
        let _ = std::fs::remove_file(&gold_path);
        let _ = std::fs::remove_file(&silver_path);
        let _ = std::fs::remove_dir(&dir);
        phonemizer
    }

    #[test]
    fn the_lexicon_is_looked_up_whatever_the_capitals() {
        let p = phonemizer();
        assert_eq!(p.word("test"), "tˈɛst", "the first file wins");
        assert_eq!(p.word("silver"), "sˈɪlvəɹ");
        assert_eq!(p.word("Test"), "tˈɛst");
        assert_eq!(p.word("TEST"), "tˈɛst");
        assert_eq!(p.word("used"), "jˈuzd", "a word with several forms gets its usual one");
        assert!(Lexicon::load(&[Path::new("/nonexistent/lexicon.json")]).is_err());
    }

    #[test]
    fn endings_follow_the_stem() {
        let p = phonemizer();
        assert_eq!(p.word("tests"), "tˈɛsts");
        assert_eq!(p.word("passes"), "pˈæsᵻz");
        assert_eq!(p.word("runs"), "ɹˈʌnz");
        assert_eq!(p.word("merged"), "mˈɜɹʤd");
        assert_eq!(p.word("passed"), "pˈæst");
        assert_eq!(p.word("waited"), "wˈAɾᵻd");
        assert_eq!(p.word("running"), "ɹˈʌnɪŋ");
        assert_eq!(p.word("merging"), "mˈɜɹʤɪŋ");
        assert_eq!(p.word("cities"), "sˈɪɾiz");
    }

    #[test]
    fn unknown_words_are_spelled_joined_or_sounded_out() {
        let p = phonemizer();
        assert_eq!(p.word("API"), "ˌApˌiˈI");
        assert_eq!(p.word("api"), "ˌApˌiˈI", "a known abbreviation in lower case");
        assert_eq!(p.word("npm"), "ˌɛnpˌiˈɛm", "no vowel: it cannot be a word");
        assert_eq!(p.word("worktree"), "wˈɜɹktɹˌi");
        assert_eq!(p.word("GitHub"), "ɡˈɪthˌʌb");
        assert_eq!(p.word("config"), "kənfˈɪɡ", "a word of the trade");
        assert_eq!(p.word("configs"), "kənfˈɪɡz");
        assert_eq!(letter_to_sound("blame"), "blˈAm");
        assert_eq!(letter_to_sound("shipping"), "ʃˈɪpɪŋ");
        assert_eq!(letter_to_sound("station"), "stˈæʃən");
        assert_eq!(letter_to_sound("zig"), "zˈɪɡ");
        assert_eq!(letter_to_sound("knight"), "nˈIt");
        assert_eq!(letter_to_sound("deno"), "dˈɛnO");
        assert_eq!(split_humps("getUserName"), ["get", "User", "Name"]);
        assert_eq!(split_humps("HTTPServer"), ["HTTP", "Server"]);
    }

    #[test]
    fn numbers_are_read_as_words() {
        let words = |number: &str, ordinal: bool| number_words(number, ordinal).join(" ");
        assert_eq!(words("0", false), "zero");
        assert_eq!(words("12", false), "twelve");
        assert_eq!(words("1,250", false), "one thousand two hundred fifty");
        assert_eq!(words("2000000", false), "two million");
        assert_eq!(words("3.14", false), "three point one four");
        assert_eq!(words("1.2.30", false), "one point two point thirty");
        assert_eq!(words("007", false), "zero zero seven");
        assert_eq!(words("2", true), "second");
        assert_eq!(words("20", true), "twentieth");
        assert_eq!(words("44", true), "forty fourth");
        assert_eq!(words("12345678901234567890", false).split(' ').count(), 20, "too long to count: digit by digit");
    }

    #[test]
    fn a_sentence_keeps_its_punctuation_and_its_small_words_adapt() {
        let p = phonemizer();
        assert_eq!(p.phonemize("Run the test, it used to pass."), "ɹˈʌn ðə tˈɛst, ɪt jˈust tə pˈæs.");
        assert_eq!(p.phonemize("The apple (to the apple)."), "ði ˈæpᵊl (tə ði ˈæpᵊl).");
        assert_eq!(p.phonemize("Wait... all 25% - to main.test?"), "wˈAt… ˈɔl twˈɛnti fˈIv pəɹsˈɛnt — tə mˈAn dˈɑt tˈɛst?");
        assert_eq!(p.phonemize("A test."), "ɐ tˈɛst.");
        // The flap is written the way the model's alphabet has it.
        assert_eq!(p.phonemize("waited"), "wˈATᵻd");
        assert_eq!(p.phonemize("?!"), "");
        assert_eq!(p.phonemize(""), "");
    }
}
