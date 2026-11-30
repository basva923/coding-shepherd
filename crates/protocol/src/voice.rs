//! How an agent learns that a message was spoken.
//!
//! In a live voice conversation every message the person speaks reaches the
//! agent with [`TAG`] in front, and every agent's instructions carry
//! [`RULE`]: a tagged message is answered in plain spoken text, because the
//! answer is read aloud. The rule is per message, so the moment the person
//! types again (the voice conversation has ended) code and Markdown are
//! fine again. The trace stores what was said without the tag.
//!
//! The tag only ever travels towards an agent. A model that sees it in
//! front of what it is told tends to put it in front of what it says; the
//! rule asks it not to, and [`unmarked`] and [`Unmark`] take it off whatever
//! comes back, so no reply and nothing passed on to another session shows it.

/// Put in front of a message that was spoken.
pub const TAG: &str = "[voice]";

/// Part of the instructions of every agent session.
pub const RULE: &str = "Voice: a user message that starts with \"[voice]\" was spoken in a live voice conversation, and your reply to it is read \
aloud. Reply to it in plain spoken text only: a few short sentences, no code, no Markdown (no headings, lists, tables, emphasis or links), and no \
file paths, ids or URLs unless the user asks for them. This only shapes your reply: do the work itself as usual. A spoken message reached you \
through speech recognition, which mishears words (names and technical terms above all): go by what the user evidently meant, never by a word \
that makes no sense where it stands, and ask when you cannot tell what was meant. The \"[voice]\" mark is put there for you: never write it \
yourself, not in a reply and not in what you pass on. Messages without \"[voice]\" were typed: reply to those as you normally would, with code \
and Markdown where they help.";

/// What the agent is sent for a message from `source`.
pub fn wire_text(text: &str, source: &str) -> String {
    if source == "voice" { format!("{TAG} {text}") } else { text.to_owned() }
}

/// What an agent wrote, without the mark it may have put in front. Only
/// there: further on, the same characters are something it is talking about.
pub fn unmarked(text: &str) -> &str {
    let mut rest = text;
    while let Some(after) = rest.trim_start().strip_prefix(TAG) {
        rest = after;
    }
    if rest.len() == text.len() { text } else { rest.trim_start() }
}

/// [`unmarked`] for a reply that arrives in pieces: the start is held back
/// until it is clear whether it is the mark.
#[derive(Default)]
pub struct Unmark {
    /// The start of the reply, while it may still turn out to be the mark.
    held: String,
    decided: bool,
}

impl Unmark {
    /// Take the next piece; returns what can be shown now.
    pub fn push(&mut self, piece: &str) -> String {
        if self.decided {
            return piece.to_owned();
        }
        self.held.push_str(piece);
        let start = unmarked(&self.held).trim_start();
        // Nothing but marks so far, or what may become one.
        if TAG.starts_with(start) {
            return String::new();
        }
        self.decided = true;
        let shown = unmarked(&self.held).to_owned();
        self.held = String::new();
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_spoken_messages_are_tagged() {
        assert_eq!(wire_text("hello", "voice"), "[voice] hello");
        assert_eq!(wire_text("hello", "web"), "hello");
        assert!(RULE.contains(TAG), "the rule names the tag it explains");
        assert!(RULE.contains("mishears"), "what was heard is not always what was said");
        assert!(RULE.contains("never write it"), "the tag is not the agent's to use");
    }

    #[test]
    fn the_tag_is_taken_off_what_an_agent_wrote() {
        assert_eq!(unmarked("[voice] Done."), "Done.");
        assert_eq!(unmarked("  [voice][voice]\nDone."), "Done.");
        assert_eq!(unmarked("  Done."), "  Done.", "a reply without the mark is left as it is");
        assert_eq!(unmarked("The [voice] mark means spoken."), "The [voice] mark means spoken.", "only in front");
        assert_eq!(unmarked("[voice]"), "");

        // In pieces, however they are cut.
        let streamed = |pieces: &[&str]| {
            let mut unmark = Unmark::default();
            pieces.iter().map(|piece| unmark.push(piece)).collect::<Vec<_>>()
        };
        assert_eq!(streamed(&["[vo", "ice] ", "All ", "done."]), ["", "", "All ", "done."]);
        assert_eq!(streamed(&["[", "voice]All", " [voice] done."]), ["", "All", " [voice] done."]);
        assert_eq!(streamed(&[" ", "[view] ", "it"]), ["", " [view] ", "it"], "what only looked like the mark is shown whole");
        assert_eq!(streamed(&["Done", "."]), ["Done", "."]);
        assert_eq!(streamed(&["[voice]", " "]), ["", ""]);
    }
}
