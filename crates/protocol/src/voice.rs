//! How an agent learns that a message was spoken.
//!
//! In a live voice conversation every message the person speaks reaches the
//! agent with [`TAG`] in front, and every agent's instructions carry
//! [`RULE`]: a tagged message is answered in plain spoken text, because the
//! answer is read aloud. The rule is per message, so the moment the person
//! types again (the voice conversation has ended) code and Markdown are
//! fine again. The trace stores what was said without the tag.
//!
//! What Shepherd passes on to a coding session while it answers a spoken
//! message carries the tag as well (the server adds it, see
//! `orchestrator.rs`): the session then knows that the request went through
//! speech recognition and that its answer will be told, not shown.

/// Put in front of a message that was spoken.
pub const TAG: &str = "[voice]";

/// Part of the instructions of every agent session.
pub const RULE: &str = "Voice: a user message that starts with \"[voice]\" was spoken in a live voice conversation, and your reply to it is read \
aloud. Reply to it in plain spoken text only: a few short sentences, no code, no Markdown (no headings, lists, tables, emphasis or links), and no \
file paths, ids or URLs unless the user asks for them. This only shapes your reply: do the work itself as usual. A spoken message reached you \
through speech recognition, which mishears words (names and technical terms above all): go by what the user evidently meant, never by a word \
that makes no sense where it stands, and ask when you cannot tell what was meant. Messages without \"[voice]\" were typed: reply to those as \
you normally would, with code and Markdown where they help.";

/// `text` marked as spoken (once, however often it is marked).
pub fn tagged(text: &str) -> String {
    let text = text.trim_start();
    format!("{TAG} {}", text.strip_prefix(TAG).unwrap_or(text).trim_start())
}

/// What the agent is sent for a message from `source`.
pub fn wire_text(text: &str, source: &str) -> String {
    if source == "voice" { tagged(text) } else { text.to_owned() }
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
        assert_eq!(tagged("[voice]  hello"), "[voice] hello", "marked once");
    }
}
