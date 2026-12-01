//! From what an agent writes to what is said: Markdown made speakable, and
//! a message cut into sentences while it is still being written.

/// Turn chat markdown into something pleasant to hear: no markup, no code,
/// no URLs, no internal ids.
pub fn speakable(text: &str) -> String {
    speakable_part(text, &mut false)
}

/// [`speakable`] for a part of a text. `in_code`: whether the part starts
/// inside a code block, and afterwards whether it ends in one.
fn speakable_part(text: &str, in_code: &mut bool) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            // Say once that code was skipped rather than reading symbols aloud.
            if !*in_code {
                out.push_str(" (code omitted) ");
            }
            *in_code = !*in_code;
            continue;
        }
        if *in_code {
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
            if ["ses_", "wrk_", "usr_", "prj_", "rtn_"].iter().any(|prefix| bare.starts_with(prefix)) && bare.len() > 12 {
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

/// Whether text has anything in it that can be said.
pub fn has_words(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

/// Cuts a message into speakable sentences while it is being written.
///
/// The pieces that stream in are a head start, never the truth: pieces can
/// be lost on the way, and the message as it is stored in the end is what
/// was written. So the buffer counts what it has let go as sentences, and
/// [`SentenceBuffer::complete`] — given the whole message — says the rest,
/// whatever arrived before: nothing twice, nothing left out.
#[derive(Default)]
pub struct SentenceBuffer {
    /// How much of the message became sentences so far, counted in
    /// characters that are not white space (so that a difference in spacing
    /// between the pieces and the whole does not move the place).
    released: usize,
    /// What came after that and is not a sentence yet.
    pending: String,
    /// Pieces were lost: what is pending cannot be trusted, wait for the whole.
    broken: bool,
    /// What is pending starts inside a code block.
    in_code: bool,
}

/// Shortest fragment worth a synthesis call of its own.
const MIN_CHARS: usize = 24;
/// A message is never held back for longer than this without a sentence
/// end: speech should start, and a buffer should not grow without bound.
const MAX_PENDING: usize = 1200;
/// The longest piece that is made into speech at once. A longer one is a
/// long wait for its first sound, a lot to hold, and a lot to throw away
/// when it is interrupted.
const MAX_SPOKEN: usize = 300;

/// A sentence in pieces of at most [`MAX_SPOKEN`] characters, cut after a
/// comma where there is one, else between words.
fn pieces(sentence: &str, out: &mut Vec<String>) {
    let mut rest = sentence.trim();
    while let Some((limit, _)) = rest.char_indices().nth(MAX_SPOKEN) {
        let head = &rest[..limit];
        let cut = head.rfind(", ").filter(|at| *at > limit / 2).map(|at| at + 1).or_else(|| head.rfind(' ')).filter(|at| *at > 0).unwrap_or(limit);
        out.push(rest[..cut].trim().to_owned());
        rest = rest[cut..].trim_start();
    }
    if has_words(rest) {
        out.push(rest.to_owned());
    }
}

fn ink(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).count()
}

impl SentenceBuffer {
    /// Add streamed text; returns the sentences that are now complete.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        if self.broken {
            return Vec::new();
        }
        self.pending.push_str(text);
        self.release(false)
    }

    /// The message is complete, and this is all of it: returns whatever of
    /// it was not said yet.
    pub fn complete(&mut self, whole: &str) -> Vec<String> {
        // Find where the sentences that were let go end in the whole.
        let mut seen = 0;
        let rest = match self.released {
            0 => whole,
            released => whole
                .char_indices()
                .find_map(|(index, c)| {
                    seen += usize::from(!c.is_whitespace());
                    (seen == released).then(|| &whole[index + c.len_utf8()..])
                })
                // Shorter than what was said already: nothing is left.
                .unwrap_or(""),
        };
        self.pending = rest.to_owned();
        self.broken = false;
        let said = self.release(true);
        self.in_code = false;
        said
    }

    /// Pieces of the message were lost on the way.
    pub fn lost(&mut self) {
        self.pending.clear();
        self.broken = true;
    }

    /// Whether more of the message is on its way than was said.
    pub fn has_more(&self) -> bool {
        self.broken || has_words(&self.pending)
    }

    /// Let go of the complete sentences; with `all`, of everything.
    fn release(&mut self, all: bool) -> Vec<String> {
        let mut raw = Vec::new();
        while let Some(end) = self.boundary() {
            raw.push(self.pending.drain(..end).collect::<String>());
        }
        if all || self.pending.len() > MAX_PENDING {
            raw.push(std::mem::take(&mut self.pending));
        }
        let mut said = Vec::new();
        for sentence in raw {
            self.released += ink(&sentence);
            pieces(&speakable_part(&sentence, &mut self.in_code), &mut said);
        }
        said
    }

    /// Byte index just past the first usable sentence end, if any.
    fn boundary(&self) -> Option<usize> {
        let mut chars = self.pending.char_indices().peekable();
        let mut fences = usize::from(self.in_code);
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
            if is_end && fences.is_multiple_of(2) && self.pending[..end].trim().chars().count() >= MIN_CHARS {
                return Some(end);
            }
        }
        None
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
        assert!(has_words("ok") && !has_words(" … ```"));
    }

    #[test]
    fn sentences_are_released_as_they_complete() {
        let mut buffer = SentenceBuffer::default();
        assert!(buffer.push("The tests are run").is_empty());
        assert_eq!(buffer.push("ning now. I will tell you when they fin"), vec!["The tests are running now."]);
        assert!(buffer.push("ish.").is_empty(), "no trailing whitespace yet, the sentence may continue");
        assert!(buffer.has_more());
        assert_eq!(buffer.push(" Short. And"), vec!["I will tell you when they finish."]);
        // "Short." alone is below the minimum and rides along with what follows.
        let whole = "The tests are running now. I will tell you when they finish. Short. And done.";
        assert_eq!(buffer.complete(whole), vec!["Short. And done."]);
        assert!(!buffer.has_more());
        assert!(buffer.complete(whole).is_empty(), "nothing is said twice");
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
    fn the_whole_message_says_what_the_pieces_did_not() {
        let whole = "First the build is fixed, then the tests. After that I will open the pull request for you.";
        // Nothing streamed: all of it.
        assert_eq!(
            SentenceBuffer::default().complete(whole),
            ["First the build is fixed, then the tests.", "After that I will open the pull request for you."]
        );
        // Pieces were lost after the first sentence went out: the rest still comes, once.
        let mut buffer = SentenceBuffer::default();
        assert_eq!(buffer.push("First the build is fixed, then the tests. After th"), ["First the build is fixed, then the tests."]);
        buffer.lost();
        assert!(buffer.push("garbled, with a gap before it. And more.").is_empty(), "what follows a gap is not said");
        assert!(buffer.has_more());
        assert_eq!(buffer.complete(whole), ["After that I will open the pull request for you."]);
        // The pieces and the whole may differ in white space.
        let mut buffer = SentenceBuffer::default();
        assert_eq!(buffer.push("  First the build is fixed,\nthen the tests.  \n"), ["First the build is fixed,"]);
        assert_eq!(buffer.complete(whole), ["then the tests. After that I will open the pull request for you."]);
        // A whole that is shorter than what was said leaves nothing.
        let mut buffer = SentenceBuffer::default();
        buffer.push("First the build is fixed, then the tests. ");
        assert!(buffer.complete("First the build.").is_empty());
    }

    #[test]
    fn a_message_without_a_sentence_end_is_not_held_for_ever() {
        let mut buffer = SentenceBuffer::default();
        let long = "word ".repeat(MAX_PENDING / 5 + 10);
        let said = buffer.push(&long);
        assert!(!buffer.has_more());
        // And what is let go is made into speech in pieces that are short enough to interrupt.
        assert!(said.len() > 3 && said.iter().all(|piece| piece.chars().count() <= MAX_SPOKEN), "{said:?}");
        assert_eq!(said.join(" "), long.trim());
        let mut listed = Vec::new();
        pieces(&format!("{}, and then {}", "first this ".repeat(20).trim(), "that ".repeat(30)), &mut listed);
        assert!(listed[0].ends_with("first this,"), "cut after the comma: {listed:?}");
        // Nor is code read aloud when a long block is let go in parts.
        let mut buffer = SentenceBuffer::default();
        let code = format!("The patch is long, here it is:\n```\n{}", "let x = 1;\n".repeat(MAX_PENDING / 10));
        let mut said = buffer.push(&code);
        said.extend(buffer.push(&"let y = 2;\n".repeat(MAX_PENDING / 10)));
        said.extend(buffer.push("```\nThat is all of the patch for now.\n"));
        let all = said.join(" ");
        assert!(!all.contains("let"), "{all}");
        assert!(all.contains("The patch is long") && all.contains("(code omitted)") && all.contains("That is all of the patch for now."), "{all}");
    }
}
