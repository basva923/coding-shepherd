//! Text preparation for speech synthesis: splitting long input into chunks
//! at sentence boundaries, and normalising each chunk to the character set
//! the model knows. Follows the reference Supertonic pipeline, plus a few
//! rules for chat/markdown style text.

/// Abbreviations whose trailing period does not end a sentence.
const ABBREVIATIONS: &[&str] =
    &["Mr.", "Mrs.", "Ms.", "Dr.", "Prof.", "Sr.", "Jr.", "Ph.D.", "etc.", "e.g.", "i.e.", "vs.", "Inc.", "Ltd.", "Co.", "Corp.", "St.", "Ave.", "Blvd."];

fn ends_sentence_like(text: &str) -> bool {
    matches!(text.chars().next_back(), Some('.' | '!' | '?' | ':' | ';' | ','))
}

/// Strip a markdown list/heading/quote marker. Returns the remaining text
/// and whether the line is a block of its own (list item or heading).
fn strip_marker(line: &str) -> (&str, bool) {
    for marker in ["- ", "* ", "+ ", "\u{2022} "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return (rest.trim_start(), true);
        }
    }
    let unhashed = line.trim_start_matches('#');
    if unhashed.len() != line.len() && unhashed.starts_with(' ') {
        return (unhashed.trim_start(), true);
    }
    if let Some(rest) = line.strip_prefix("> ") {
        return (rest.trim_start(), false);
    }
    // Numbered items ("1. foo", "2) foo") keep their number.
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let numbered = digits > 0 && digits <= 3 && (line[digits..].starts_with(". ") || line[digits..].starts_with(") "));
    (line, numbered)
}

/// Join the lines of one paragraph. Wrapped prose is joined with spaces;
/// list items and headings become sentences of their own.
fn join_lines(paragraph: &str) -> String {
    let mut out = String::new();
    let mut previous_was_block = false;
    for line in paragraph.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("```") {
            continue;
        }
        let (body, is_block) = strip_marker(line);
        if body.is_empty() {
            continue;
        }
        if !out.is_empty() {
            if (is_block || previous_was_block) && !ends_sentence_like(&out) {
                out.push('.');
            }
            out.push(' ');
        }
        out.push_str(body);
        previous_was_block = is_block;
    }
    out
}

/// True when the period ending `before` belongs to an abbreviation or a
/// single-letter initial ("J. Smith") rather than ending a sentence.
fn is_abbreviation(before: &str) -> bool {
    let word_start = |prefix: &str| !prefix.chars().next_back().is_some_and(|c| c.is_alphanumeric());
    for abbreviation in ABBREVIATIONS {
        if let Some(prefix) = before.strip_suffix(abbreviation)
            && word_start(prefix)
        {
            return true;
        }
    }
    let mut tail = before.chars().rev();
    tail.next() == Some('.') && tail.next().is_some_and(|c| c.is_ascii_uppercase()) && !tail.next().is_some_and(|c| c.is_alphanumeric())
}

/// Split at `.`, `!` or `?` followed by whitespace, except after
/// abbreviations and before a lowercase continuation.
pub(crate) fn split_sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !matches!(c, '.' | '!' | '?') || !chars.peek().is_some_and(|(_, next)| next.is_whitespace()) {
            continue;
        }
        let end = i + c.len_utf8();
        if c == '.' && is_abbreviation(&text[..end]) {
            continue;
        }
        while chars.peek().is_some_and(|(_, next)| next.is_whitespace()) {
            chars.next();
        }
        // A lowercase letter does not start a sentence ("at 5 p.m. today").
        if c == '.' && chars.peek().is_some_and(|(_, next)| next.is_lowercase()) {
            continue;
        }
        sentences.push(text[start..end].trim());
        start = chars.peek().map_or(text.len(), |(next, _)| *next);
    }
    if !text[start..].trim().is_empty() {
        sentences.push(text[start..].trim());
    }
    sentences
}

/// Break one over-long sentence at clause boundaries (or spaces, or as a
/// last resort mid-word) into pieces of at most `max_len` characters.
fn split_long(sentence: &str, max_len: usize, out: &mut Vec<String>) {
    let mut rest = sentence.trim();
    while rest.chars().count() > max_len {
        let limit = rest.char_indices().nth(max_len).map_or(rest.len(), |(i, _)| i);
        let window = &rest[..limit];
        let min = limit / 3;
        let clause = window.rmatch_indices([',', ';', ':']).map(|(i, _)| i + 1).find(|&i| i > min);
        let space = window.rmatch_indices(' ').map(|(i, _)| i).find(|&i| i > min);
        let cut = clause.or(space).unwrap_or(limit);
        out.push(rest[..cut].trim().to_string());
        rest = rest[cut..].trim();
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
}

/// Split text into chunks of at most `max_len` characters: paragraphs are
/// never merged, sentences are packed together while they fit.
pub(crate) fn chunk_text(text: &str, max_len: usize) -> Vec<String> {
    let max_len = max_len.max(8);
    let mut chunks = Vec::new();
    let mut paragraph = String::new();
    // A blank line ends a paragraph; the trailing "" flushes the last one.
    for line in text.lines().chain(std::iter::once("")) {
        if !line.trim().is_empty() {
            paragraph.push_str(line);
            paragraph.push('\n');
            continue;
        }
        let joined = join_lines(&paragraph);
        paragraph.clear();
        let mut current = String::new();
        let mut current_len = 0;
        for sentence in split_sentences(&joined) {
            let len = sentence.chars().count();
            if current_len > 0 && current_len + 1 + len <= max_len {
                current.push(' ');
                current.push_str(sentence);
                current_len += 1 + len;
                continue;
            }
            if current_len > 0 {
                chunks.push(std::mem::take(&mut current));
            }
            if len > max_len {
                split_long(sentence, max_len, &mut chunks);
                current_len = 0;
            } else {
                current.push_str(sentence);
                current_len = len;
            }
        }
        if current_len > 0 {
            chunks.push(current);
        }
    }
    chunks
}

/// Precomposed Latin letters as (bases, precomposed, combining mark); the
/// model was trained on decomposed (NFKD) text.
const DECOMPOSE: &[(&str, &str, char)] = &[
    ("AEIOUaeiou", "ÀÈÌÒÙàèìòù", '\u{300}'),
    ("AEIOUYaeiouy", "ÁÉÍÓÚÝáéíóúý", '\u{301}'),
    ("AEIOUaeiou", "ÂÊÎÔÛâêîôû", '\u{302}'),
    ("ANOano", "ÃÑÕãñõ", '\u{303}'),
    ("AEIOUYaeiouy", "ÄËÏÖÜŸäëïöüÿ", '\u{308}'),
    ("Cc", "Çç", '\u{327}'),
];

/// Letters whose diacritic the model does not know, folded to plain ASCII.
const FOLD: &[(&str, &str)] = &[
    ("ÅåĀāĂăĄą", "AaAaAaAa"),
    ("ĆćČčĈĉ", "CcCcCc"),
    ("ĎďĐđ", "DdDd"),
    ("ĒēĘęĚě", "EeEeEe"),
    ("ĞğĜĝ", "GgGg"),
    ("ĪīİıĮį", "IiIiIi"),
    ("ŁłĽľ", "LlLl"),
    ("ŃńŇň", "NnNn"),
    ("ØøŌōŐő", "OoOoOo"),
    ("ŘřŔŕ", "RrRr"),
    ("ŚśŠšŞş", "SsSsSs"),
    ("ŤťŢţ", "TtTt"),
    ("ŪūŮůŰűŲų", "UuUuUuUu"),
    ("ŹźŻżŽž", "ZzZzZz"),
];

/// A small, table-driven stand-in for Unicode NFKD covering Latin text,
/// Hangul and the compatibility characters that show up in chat text.
fn decompose(c: char, out: &mut String) {
    if c.is_ascii() {
        out.push(c);
        return;
    }
    for (bases, composed, mark) in DECOMPOSE {
        if let Some(i) = composed.chars().position(|p| p == c) {
            out.extend(bases.chars().nth(i));
            out.push(*mark);
            return;
        }
    }
    for (from, to) in FOLD {
        if let Some(i) = from.chars().position(|p| p == c) {
            out.extend(to.chars().nth(i));
            return;
        }
    }
    match c {
        '\u{a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{2028}' | '\u{2029}' | '\u{3000}' => out.push(' '),
        '\u{200b}'..='\u{200d}' | '\u{feff}' | '\u{fe0e}' | '\u{fe0f}' => {}
        '\u{2026}' => out.push_str("..."),
        'ß' => out.push_str("ss"),
        'Æ' => out.push_str("Ae"),
        'æ' => out.push_str("ae"),
        'Œ' => out.push_str("Oe"),
        '\u{fb01}' => out.push_str("fi"),
        '\u{fb02}' => out.push_str("fl"),
        // Full-width ASCII forms.
        '\u{ff01}'..='\u{ff5e}' => out.extend(char::from_u32(c as u32 - 0xfee0)),
        // Hangul syllables decompose algorithmically into jamo.
        '\u{ac00}'..='\u{d7a3}' => {
            let s = c as u32 - 0xac00;
            out.extend(char::from_u32(0x1100 + s / 588));
            out.extend(char::from_u32(0x1161 + (s % 588) / 28));
            let trailing = s % 28;
            if trailing > 0 {
                out.extend(char::from_u32(0x11a7 + trailing));
            }
        }
        _ => out.push(c),
    }
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1f300..=0x1faff | 0x2600..=0x27bf | 0x1f1e6..=0x1f1ff)
}

/// Normalise one chunk for the synthesiser. Characters for which
/// `supported` is false are replaced by spaces. Returns an empty string
/// when nothing speakable is left.
pub(crate) fn normalize(text: &str, supported: &dyn Fn(char) -> bool) -> String {
    let mut s = String::with_capacity(text.len() + 8);
    for c in text.chars().filter(|c| !is_emoji(*c)) {
        decompose(c, &mut s);
    }

    // Markdown emphasis: drop `*` unless it stands between spaces/digits ("2 * 3").
    let chars: Vec<char> = s.chars().collect();
    let operand = |c: Option<&char>| c.is_some_and(|c| c.is_whitespace() || c.is_ascii_digit());
    s = chars.iter().enumerate().filter(|(i, c)| **c != '*' || (*i > 0 && operand(chars.get(i - 1)) && operand(chars.get(i + 1)))).map(|(_, c)| *c).collect();

    for (from, to) in [
        ("\u{2013}", "-"),
        ("\u{2011}", "-"),
        ("\u{2014}", "-"),
        ("\u{2212}", "-"),
        ("_", " "),
        ("\u{201c}", "\""),
        ("\u{201d}", "\""),
        ("\u{2018}", "'"),
        ("\u{2019}", "'"),
        ("\u{b4}", "'"),
        ("`", ""),
        ("[", " "),
        ("]", " "),
        ("|", " "),
        ("/", " "),
        ("#", " "),
        ("\u{2192}", " "),
        ("\u{2190}", " "),
        ("\\", ""),
        ("\u{2665}", ""),
        ("\u{2606}", ""),
        ("\u{2661}", ""),
        ("\u{a9}", ""),
        ("@", " at "),
        ("=", " equals "),
        ("e.g.,", "for example, "),
        ("i.e.,", "that is, "),
        // Angle brackets would be read as (language) tags by the model.
        ("<", " "),
        (">", " "),
    ] {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }
    // Unknown combining marks are dropped (keeping the base letter); any
    // other unknown character becomes a space.
    s = s.chars().filter(|c| !('\u{300}'..='\u{36f}').contains(c) || supported(*c)).map(|c| if c.is_whitespace() || !supported(c) { ' ' } else { c }).collect();

    // Collapse whitespace first so the punctuation fixes below see single spaces.
    let mut collapsed = String::with_capacity(s.len());
    for word in s.split(' ').filter(|w| !w.is_empty()) {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    s = collapsed;
    for (from, to) in [(" ,", ","), (" .", "."), (" !", "!"), (" ?", "?"), (" ;", ";"), (" :", ":")] {
        s = s.replace(from, to);
    }
    while s.contains("\"\"") {
        s = s.replace("\"\"", "\"");
    }
    while s.contains("''") {
        s = s.replace("''", "'");
    }
    let s = s.trim();
    if !s.chars().any(|c| c.is_alphanumeric()) {
        return String::new();
    }
    let mut s = s.to_string();
    if !matches!(s.chars().next_back(), Some('.' | '!' | '?' | ';' | ':' | ',' | '\'' | '"' | ')')) {
        s.push('.');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascii(c: char) -> bool {
        c.is_ascii() && !"#=@[\\]^_`{|}".contains(c) || ('\u{300}'..='\u{308}').contains(&c)
    }

    #[test]
    fn splits_sentences_but_not_abbreviations() {
        assert_eq!(split_sentences("The build finished. All tests passed!  Ship it?"), vec!["The build finished.", "All tests passed!", "Ship it?"]);
        assert_eq!(split_sentences("Dr. Smith met Mr. Jones at 5 p.m. today. They left."), vec!["Dr. Smith met Mr. Jones at 5 p.m. today.", "They left."]);
        assert_eq!(split_sentences("See J. R. Tolkien, e.g. The Hobbit. Done"), vec!["See J. R. Tolkien, e.g. The Hobbit.", "Done"]);
        // No whitespace after the period: versions, file names, decimals.
        assert_eq!(split_sentences("Bump to v1.2.3 in main.rs now."), vec!["Bump to v1.2.3 in main.rs now."]);
        // "summer." must not be mistaken for the abbreviation "Mr.".
        assert_eq!(split_sentences("Wait for HMr. Next one."), vec!["Wait for HMr.", "Next one."]);
        assert!(split_sentences("   ").is_empty());
        assert_eq!(split_sentences("no punctuation"), vec!["no punctuation"]);
    }

    #[test]
    fn chunks_respect_paragraphs_and_length() {
        let text = "First sentence. Second sentence.\n\nNew paragraph here.";
        assert_eq!(chunk_text(text, 300), vec!["First sentence. Second sentence.", "New paragraph here."]);
        assert_eq!(chunk_text(text, 20), vec!["First sentence.", "Second sentence.", "New paragraph here."]);
        assert!(chunk_text("", 300).is_empty());
        assert!(chunk_text(" \n\n \n", 300).is_empty());
    }

    #[test]
    fn long_sentences_are_split_at_clauses() {
        let sentence = "alpha beta gamma, delta epsilon zeta, eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau";
        let chunks = chunk_text(sentence, 40);
        assert!(chunks.len() >= 3, "{chunks:?}");
        assert!(chunks.iter().all(|c| c.chars().count() <= 40), "{chunks:?}");
        assert_eq!(chunks[0], "alpha beta gamma, delta epsilon zeta,");
        assert_eq!(chunks.join(" "), sentence);
        // No spaces at all: hard split, nothing lost, no panic on multi-byte text.
        let word = "é".repeat(50);
        let chunks = chunk_text(&word, 16);
        assert_eq!(chunks.concat(), word);
        assert!(chunks.iter().all(|c| c.chars().count() <= 16));
    }

    #[test]
    fn list_items_become_sentences_and_wrapped_lines_join() {
        let text = "Summary\n- fixed the parser\n- added tests\nAll good";
        assert_eq!(chunk_text(text, 300), vec!["Summary. fixed the parser. added tests. All good"]);
        assert_eq!(chunk_text("a wrapped\nline of prose.", 300), vec!["a wrapped line of prose."]);
        assert_eq!(chunk_text("## Heading\nBody text.", 300), vec!["Heading. Body text."]);
        assert_eq!(chunk_text("1. first\n2. second", 300), vec!["1. first. 2. second"]);
        assert_eq!(chunk_text("```\nlet x = 1;\n```", 300), vec!["let x = 1;"]);
    }

    #[test]
    fn normalizes_symbols_and_spacing() {
        assert_eq!(normalize("Hello  world", &ascii), "Hello world.");
        assert_eq!(normalize("\u{201c}Done\u{201d} \u{2014} it\u{2019}s fine !", &ascii), "\"Done\" - it's fine!");
        assert_eq!(normalize("see src/main_loop.rs", &ascii), "see src main loop.rs.");
        assert_eq!(normalize("**Bold** and *italic*, 2 * 3", &ascii), "Bold and italic, 2 * 3.");
        assert_eq!(normalize("mail bob@example.com", &ascii), "mail bob at example.com.");
        assert_eq!(normalize("x = 5 {ok}", &ascii), "x equals 5 ok.");
        assert_eq!(normalize("a <b> c", &ascii), "a b c.");
        assert_eq!(normalize("Wait\u{2026}", &ascii), "Wait...");
        assert_eq!(normalize("run `cargo test` or 'this'", &ascii), "run cargo test or 'this'");
        assert_eq!(normalize("Really?", &ascii), "Really?");
    }

    #[test]
    fn normalizes_unicode() {
        assert_eq!(normalize("café déjà vu", &ascii), "cafe\u{301} de\u{301}ja\u{300} vu.");
        assert_eq!(normalize("Ångström façade", &|c| c.is_ascii()), "Angstrom facade.");
        assert_eq!(normalize("ok 👍 ✅ done 🚀", &ascii), "ok done.");
        assert_eq!(normalize("ｆｕｌｌ\u{a0}width", &ascii), "full width.");
        let mut jamo = String::new();
        decompose('한', &mut jamo);
        assert_eq!(jamo, "\u{1112}\u{1161}\u{11ab}");
    }

    #[test]
    fn nothing_speakable_gives_empty() {
        assert_eq!(normalize("", &ascii), "");
        assert_eq!(normalize("  \n ", &ascii), "");
        assert_eq!(normalize("🎉🎉", &ascii), "");
        assert_eq!(normalize("--- ***", &ascii), "");
        assert_eq!(normalize("日本語", &ascii), "");
    }
}
