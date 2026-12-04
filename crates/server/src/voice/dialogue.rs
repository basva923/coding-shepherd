//! Who has the floor: the rules of a spoken conversation.
//!
//! A [`Dialogue`] is told what happens — the session writes, the person
//! says something, a sentence was made into speech — and answers with what
//! is to be done about it ([`Effect`]). It does nothing itself: no clock, no
//! model, no network. That is what makes turn-taking, which is all edge
//! cases, something that can be tested by example; the conversation around
//! it (`live.rs`) only carries things in and out.
//!
//! The rules:
//!
//! - **What the session says is spoken**, sentence by sentence, as it is
//!   written. Each sentence has a number within the *floor* it belongs to.
//! - **Speaking takes the floor.** When the person says something, a new
//!   floor begins: every sentence of the one before that was not played yet
//!   is dropped, in the browser (by its floor number) and here — and so is
//!   the rest of the message that was being written, which would otherwise
//!   go on being read aloud over the person who just interrupted it.
//! - **The agent is told what was not heard.** It wrote its reply to the
//!   end; a person who was interrupted knows where. The message that took
//!   the floor carries how far the reply was played.
//! - **Not every sound is a turn.** Nothing intelligible, or "mm-hmm" while
//!   the reply is being read, leaves the floor where it is: the browser,
//!   which paused when it heard a voice, goes on where it was. "Stop" while
//!   the reply is read ends the reading and bothers nobody.
//! - **A conversation that is joined half-way through a turn** says nothing
//!   of that turn: half a sentence is worse than none.

use super::text::{SentenceBuffer, has_words, speakable};
use serde::Deserialize;
use serde_json::{Value, json};
use shepherd_protocol::{Event, SessionState, kind};
use std::collections::{HashMap, HashSet, VecDeque};

/// Sentences of the current floor whose text is kept, to say what was heard.
const SENTENCES_KEPT: usize = 64;
/// Messages that may be written at once; an agent writes one.
const MAX_MESSAGES: usize = 16;
/// How much of what was heard the agent is told: the end of it.
const HEARD_CHARS: usize = 140;

/// Where playback stood when the person began to speak, as the browser saw it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Position {
    /// The floor the browser was on.
    pub epoch: u64,
    /// The number of the last sentence of that floor that was played to its end.
    pub played: u64,
    /// How much of the sentence after it was played, 0 to 1.
    pub part: f32,
    /// Whether a reply was being read (or was waiting to be) at that moment.
    pub speaking: bool,
}

/// What a [`Dialogue`] wants done.
#[derive(Debug, PartialEq)]
pub enum Effect {
    /// An event for the browser.
    Tell(Value),
    /// Make speech of a sentence.
    Speak { epoch: u64, seq: u64, text: String },
    /// Pass what was said on to the session. `heard`: it cut the reply
    /// short, and that is how far the reply was heard. `answers`: it is
    /// the answer to this question of the session, which was read out.
    Send { text: String, heard: Option<String>, answers: Option<String> },
    /// The floor moved on: whatever belongs to an earlier one can go.
    Forget { before: u64 },
}

pub struct Dialogue {
    /// The floor: a number that goes up each time the person takes it.
    epoch: u64,
    /// The last sentence number handed out on this floor.
    seq: u64,
    /// The latest sentences of this floor, with their numbers.
    said: VecDeque<(u64, String)>,
    /// Sentences handed to the synthesiser that are not back yet.
    in_the_making: usize,
    /// Messages being written, by id.
    writing: HashMap<String, SentenceBuffer>,
    /// Messages whose rest is not to be said: they were being written when
    /// the person took the floor, or before the conversation began.
    dropped: HashSet<String>,
    /// The session is at work.
    active: bool,
    /// The conversation began in the middle of a turn, which stays unsaid.
    joined_mid_turn: bool,
    /// The reading was ended without a message (a stop word, the button):
    /// how far it was heard, for the message that comes next.
    cut_short: Option<String>,
    /// The browser knows that nothing more is coming.
    idle_told: bool,
    /// The question of the session that was read out and has no answer
    /// yet: what is said next answers it. Only a question that was heard
    /// can be answered by voice; anything else that is said is a message.
    asked: Option<String>,
}

/// What was said, as the lists below have it: lower case, without punctuation.
fn plain(text: &str) -> String {
    let lowered: String = text.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' }).collect();
    lowered.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sounds of someone listening. Said while a reply is read, they are not a turn.
fn is_backchannel(text: &str) -> bool {
    const SOUNDS: &[&str] = &["uh huh", "mm hmm", "mhm", "mm", "mmm", "hmm", "hm", "uh", "um", "ah", "oh", "aha", "i see"];
    SOUNDS.contains(&plain(text).as_str())
}

/// Ways of saying "stop talking". Said while a reply is read, they end the
/// reading; the session goes on with its work and is not told.
fn is_hush(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "stop",
        "stop it",
        "stop talking",
        "please stop",
        "stop please",
        "okay stop",
        "ok stop",
        "quiet",
        "be quiet",
        "hush",
        "shut up",
        "enough",
        "that's enough",
        "thats enough",
        "silence",
        "wait",
        "wait a second",
        "wait a moment",
        "hold on",
        "one moment",
        "one second",
        "just a moment",
        "just a second",
    ];
    WORDS.contains(&plain(text).as_str())
}

/// The end of a text, at most `max` characters of it, cut at a word.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().skip(count - max).collect();
    let from = cut.find(' ').map_or(0, |space| space + 1);
    format!("…{}", &cut[from..])
}

impl Dialogue {
    /// `active`: the session is in the middle of a turn right now.
    pub fn new(active: bool) -> Dialogue {
        Dialogue {
            epoch: 1,
            seq: 0,
            said: VecDeque::new(),
            in_the_making: 0,
            writing: HashMap::new(),
            dropped: HashSet::new(),
            active,
            joined_mid_turn: active,
            cut_short: None,
            idle_told: !active,
            asked: None,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// How the conversation stands, for a browser that starts listening.
    pub fn hello(&self) -> Value {
        json!({"t": "ready", "epoch": self.epoch, "busy": self.active})
    }

    fn speak(&mut self, sentences: Vec<String>, out: &mut Vec<Effect>) {
        for text in sentences {
            self.seq += 1;
            self.said.push_back((self.seq, text.clone()));
            if self.said.len() > SENTENCES_KEPT {
                self.said.pop_front();
            }
            self.in_the_making += 1;
            self.idle_told = false;
            out.push(Effect::Speak { epoch: self.epoch, seq: self.seq, text });
        }
    }

    /// Tell the browser, once, that the turn is over and all of it was sent.
    fn settle(&mut self, out: &mut Vec<Effect>) {
        if !self.active && self.in_the_making == 0 && !self.idle_told {
            self.idle_told = true;
            out.push(Effect::Tell(json!({"t": "idle", "epoch": self.epoch})));
        }
    }

    /// A piece of a message that is being written.
    pub fn delta(&mut self, id: &str, text: &str) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.joined_mid_turn {
            // Its beginning was before our time: the rest stays unsaid too.
            if self.dropped.len() < MAX_MESSAGES * 4 {
                self.dropped.insert(id.to_owned());
            }
            return out;
        }
        if self.dropped.contains(id) || (!self.writing.contains_key(id) && self.writing.len() >= MAX_MESSAGES) {
            return out;
        }
        let sentences = self.writing.entry(id.to_owned()).or_default().push(text);
        self.speak(sentences, &mut out);
        out
    }

    /// Pieces were lost on the way here: wait for the messages as stored.
    pub fn lost(&mut self) {
        self.writing.values_mut().for_each(SentenceBuffer::lost);
    }

    /// An event of the session's trace.
    pub fn event(&mut self, event: &Event) -> Vec<Effect> {
        let mut out = Vec::new();
        let text = |key: &str| event.data.get(key).and_then(Value::as_str).unwrap_or_default();
        match event.kind.as_str() {
            kind::ASSISTANT => {
                let id = text("id");
                let buffer = self.writing.remove(id);
                if !self.dropped.remove(id) && !self.joined_mid_turn {
                    // The message as it was stored is what was written:
                    // whatever of it was not said from the pieces is said now.
                    let sentences = buffer.unwrap_or_default().complete(text("text"));
                    self.speak(sentences, &mut out);
                }
            }
            kind::STATE => {
                let Some(state) = SessionState::parse(text("state")) else { return out };
                if state.is_active() {
                    if !self.active {
                        self.active = true;
                        self.idle_told = false;
                        out.push(Effect::Tell(json!({"t": "busy"})));
                    }
                } else {
                    self.active = false;
                    self.joined_mid_turn = false;
                    // A turn that ended took its question with it.
                    self.asked = None;
                    // A message that was never finished (the turn was
                    // stopped) is not finished here either.
                    self.writing.clear();
                    self.dropped.clear();
                }
            }
            // Speech is the only channel here: what waits on the screen has to be said.
            kind::QUESTION if !self.joined_mid_turn => self.ask(event, &mut out),
            kind::QUESTION_DONE if self.asked.as_deref() == Some(text("id")) => self.asked = None,
            // Approving is done on the screen: a misheard word must not run a command.
            kind::PERMISSION if !self.joined_mid_turn => {
                let what = tail_free(&speakable(text("title")), 120);
                self.speak(
                    vec![format!("This needs your approval on the screen{}", if has_words(&what) { format!(": {what}.") } else { ".".into() })],
                    &mut out,
                );
            }
            kind::ERROR if !self.joined_mid_turn => self.speak(vec!["Something went wrong. Have a look at the screen.".into()], &mut out),
            _ => {}
        }
        self.settle(&mut out);
        out
    }

    /// Read a question of the session out, with its options. What the
    /// person says next is its answer.
    fn ask(&mut self, event: &Event, out: &mut Vec<Effect>) {
        let text = |key: &str| event.data.get(key).and_then(Value::as_str).unwrap_or_default();
        let choices: Vec<String> = event
            .data
            .get("choices")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(|choice| speakable(choice).trim_end_matches('.').to_owned()).take(6).collect())
            .unwrap_or_default();
        let mut question = tail_free(&speakable(text("question")), 400);
        if !choices.is_empty() {
            question.push_str(&format!(" The options are: {}.", choices.join("; ")));
        }
        if has_words(&question) && !text("id").is_empty() {
            self.asked = Some(text("id").to_owned());
            self.speak(vec![question], out);
        }
    }

    /// The session was waiting for an answer to this question when the
    /// conversation began. It is said, although the turn it belongs to is
    /// not: it is what the session waits for, and nobody can answer by
    /// voice what they were never asked.
    pub fn waiting_on(&mut self, question: &Event) -> Vec<Effect> {
        let mut out = Vec::new();
        self.ask(question, &mut out);
        out
    }

    /// A sentence was made into speech (`clip`: where to fetch it), or could not be.
    pub fn spoken(&mut self, epoch: u64, seq: u64, clip: Result<u64, String>) -> Vec<Effect> {
        let mut out = Vec::new();
        // Asked for on a floor that is gone: nobody waits for it.
        if epoch != self.epoch {
            return out;
        }
        self.in_the_making = self.in_the_making.saturating_sub(1);
        match clip {
            Ok(clip) => {
                let text = self.said.iter().find(|(number, _)| *number == seq).map(|(_, text)| text.clone()).unwrap_or_default();
                out.push(Effect::Tell(json!({"t": "say", "epoch": epoch, "seq": seq, "clip": clip, "text": text})));
            }
            Err(message) => out.push(Effect::Tell(json!({"t": "error", "message": message}))),
        }
        self.settle(&mut out);
        out
    }

    /// How far the reply on this floor was heard, when it was not heard to
    /// its end: the last words of it. `None` when nothing was left unheard.
    fn heard(&self, at: &Position) -> Option<String> {
        // A browser that is on another floor heard nothing of this one.
        let (played, part) = if at.epoch == self.epoch { (at.played.min(self.seq), at.part) } else { (0, 0.0) };
        let more_was_coming = self.writing.values().any(SentenceBuffer::has_more);
        if played >= self.seq && !more_was_coming {
            return None;
        }
        let mut heard: Vec<&str> = self.said.iter().filter(|(number, _)| *number <= played).map(|(_, text)| text.as_str()).collect();
        // The sentence that was cut: the words that were out by then.
        let cut = self.said.iter().find(|(number, _)| *number == played + 1).map(|(_, text)| text.as_str()).unwrap_or_default();
        let words: Vec<&str> = cut.split_whitespace().collect();
        let out = (words.len() as f32 * part.clamp(0.0, 1.0)).floor() as usize;
        heard.extend(&words[..out.min(words.len())]);
        Some(tail(&heard.join(" "), HEARD_CHARS))
    }

    /// The person takes the floor: what was not played is not to be played,
    /// and what was being written is not to be said.
    fn take_floor(&mut self, out: &mut Vec<Effect>) {
        self.epoch += 1;
        self.seq = 0;
        self.said.clear();
        self.in_the_making = 0;
        self.joined_mid_turn = false;
        let cut: Vec<String> = self.writing.drain().map(|(id, _)| id).collect();
        self.dropped.extend(cut);
        out.push(Effect::Forget { before: self.epoch });
    }

    /// What the person said in utterance `utterance` (or why it could not
    /// be made out), and where playback stood when they began.
    pub fn transcript(&mut self, utterance: u64, text: Result<String, String>, at: Position) -> Vec<Effect> {
        let mut out = Vec::new();
        let heard = |text: &str, accepted: bool, epoch: u64| {
            Effect::Tell(json!({"t": "heard", "utterance": utterance, "text": text, "accepted": accepted, "epoch": epoch}))
        };
        let text = match text {
            Ok(text) => text.trim().to_owned(),
            Err(message) => {
                out.push(Effect::Tell(json!({"t": "error", "message": message})));
                out.push(heard("", false, self.epoch));
                return out;
            }
        };
        // A sound that was no speech, or someone showing that they listen:
        // the floor stays where it is.
        if !has_words(&text) || (at.speaking && is_backchannel(&text)) {
            out.push(heard(&text, false, self.epoch));
            return out;
        }
        let unheard = self.heard(&at);
        if at.speaking && is_hush(&text) {
            self.cut_short = unheard.or(self.cut_short.take());
            self.take_floor(&mut out);
            out.push(heard(&text, false, self.epoch));
            self.settle(&mut out);
            return out;
        }
        let unheard = unheard.or(self.cut_short.take());
        self.take_floor(&mut out);
        out.push(heard(&text, true, self.epoch));
        out.push(Effect::Send { text, heard: unheard, answers: self.asked.take() });
        out
    }

    /// The person ended the reading by hand.
    pub fn interrupt(&mut self, at: Position) -> Vec<Effect> {
        let mut out = Vec::new();
        self.cut_short = self.heard(&at).or(self.cut_short.take());
        self.take_floor(&mut out);
        out.push(Effect::Tell(json!({"t": "floor", "epoch": self.epoch})));
        self.settle(&mut out);
        out
    }
}

/// Text cut to `max` characters at a word, when it is longer.
fn tail_free(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    format!("{}…", head.rsplit_once(' ').map_or(head.as_str(), |(before, _)| before))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, data: Value) -> Event {
        Event { seq: 0, ts: 0, kind: kind.into(), data }
    }
    fn state(state: &str) -> Event {
        event(kind::STATE, json!({"state": state}))
    }
    /// The sentences an answer asks to be spoken.
    fn sentences(effects: &[Effect]) -> Vec<&str> {
        effects.iter().filter_map(|e| if let Effect::Speak { text, .. } = e { Some(text.as_str()) } else { None }).collect()
    }
    /// The events an answer has for the browser, by their kind.
    fn told(effects: &[Effect]) -> Vec<String> {
        effects.iter().filter_map(|e| if let Effect::Tell(value) = e { Some(value["t"].as_str().unwrap().to_owned()) } else { None }).collect()
    }
    fn at(epoch: u64, played: u64, part: f32, speaking: bool) -> Position {
        Position { epoch, played, part, speaking }
    }

    const STORY: &str = "The build is fixed and the tests pass again. There are two things left to decide. The first is the name of the flag.";

    /// A dialogue in which the session has said all of `STORY`, made into speech.
    fn told_a_story() -> Dialogue {
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        let said = d.event(&event(kind::ASSISTANT, json!({"id": "m1", "text": STORY})));
        assert_eq!(sentences(&said).len(), 3);
        for seq in 1..=3 {
            d.spoken(1, seq, Ok(seq));
        }
        d
    }

    #[test]
    fn a_reply_is_spoken_as_it_is_written_and_only_once() {
        let mut d = Dialogue::new(false);
        assert_eq!(told(&d.event(&state("running"))), ["busy"]);
        assert!(d.delta("m1", "The build is fixed and the te").is_empty());
        let first = d.delta("m1", "sts pass again. There are two");
        assert_eq!(first, [Effect::Speak { epoch: 1, seq: 1, text: "The build is fixed and the tests pass again.".into() }]);
        // The stored message says the rest, not what was said already.
        let rest = d.event(&event(kind::ASSISTANT, json!({"id": "m1", "text": STORY})));
        assert_eq!(sentences(&rest), ["There are two things left to decide.", "The first is the name of the flag."]);
        // Each sentence is announced when its speech is there, with its text.
        let say = d.spoken(1, 1, Ok(7));
        assert_eq!(say, [Effect::Tell(json!({"t": "say", "epoch": 1, "seq": 1, "clip": 7, "text": "The build is fixed and the tests pass again."}))]);
        // The turn is over when the session says so and every sentence is out.
        assert!(told(&d.event(&state("idle"))).is_empty(), "two sentences are still being made");
        d.spoken(1, 2, Ok(8));
        assert_eq!(told(&d.spoken(1, 3, Ok(9))), ["say", "idle"]);
        assert!(told(&d.event(&state("idle"))).is_empty(), "idle is said once");
        // A message that was not streamed is said whole.
        d.event(&state("running"));
        let whole = d.event(&event(kind::ASSISTANT, json!({"id": "m2", "text": "All done."})));
        assert_eq!(whole, [Effect::Speak { epoch: 1, seq: 4, text: "All done.".into() }]);
    }

    #[test]
    fn lost_pieces_do_not_lose_or_repeat_sentences() {
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        assert_eq!(sentences(&d.delta("m1", "The build is fixed and the tests pass again. There a")).len(), 1);
        d.lost();
        assert!(d.delta("m1", "to decide. The first is the").is_empty(), "what follows a gap would be said garbled");
        let rest = d.event(&event(kind::ASSISTANT, json!({"id": "m1", "text": STORY})));
        assert_eq!(sentences(&rest), ["There are two things left to decide.", "The first is the name of the flag."]);
    }

    #[test]
    fn speaking_takes_the_floor_and_the_old_reply_stays_unsaid() {
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        d.delta("m1", "The build is fixed and the tests pass again. There are two things left to decide. The fir");
        d.spoken(1, 1, Ok(1));
        d.spoken(1, 2, Ok(2));
        // The person speaks while the second sentence is being played.
        let taken = d.transcript(1, Ok("Skip that, what about the flag?".into()), at(1, 1, 0.5, true));
        assert_eq!(
            taken,
            [
                Effect::Forget { before: 2 },
                Effect::Tell(json!({"t": "heard", "utterance": 1, "text": "Skip that, what about the flag?", "accepted": true, "epoch": 2})),
                Effect::Send {
                    text: "Skip that, what about the flag?".into(),
                    heard: Some("The build is fixed and the tests pass again. There are two".into()),
                    answers: None,
                },
            ]
        );
        // The message that was being written goes on arriving: none of it is said.
        assert!(d.delta("m1", "st is the name of the flag. And a lot more follows here.").is_empty());
        assert!(d.event(&event(kind::ASSISTANT, json!({"id": "m1", "text": STORY}))).is_empty());
        // Speech that was still being made for the old floor is not announced.
        assert!(d.spoken(1, 3, Ok(3)).is_empty());
        // What the session writes next is the answer, on the new floor.
        let answer = d.delta("m2", "The flag is called dry-run for now. ");
        assert_eq!(answer, [Effect::Speak { epoch: 2, seq: 1, text: "The flag is called dry-run for now.".into() }]);
    }

    #[test]
    fn the_agent_is_told_how_far_it_was_heard() {
        // Heard to the end: a new turn, not an interruption.
        let mut d = told_a_story();
        d.event(&state("idle"));
        let turn = d.transcript(1, Ok("Call it dry-run.".into()), at(1, 3, 0.0, false));
        assert!(matches!(&turn[2], Effect::Send { heard: None, .. }), "{turn:?}");
        // Cut before anything was played.
        let mut d = told_a_story();
        let turn = d.transcript(1, Ok("Wait, which tests?".into()), at(1, 0, 0.0, true));
        assert!(matches!(&turn[2], Effect::Send { heard: Some(heard), .. } if heard.is_empty()), "{turn:?}");
        // Cut in the last sentence: the end of what was heard, not all of it.
        let mut d = told_a_story();
        let turn = d.transcript(1, Ok("The second one first.".into()), at(1, 2, 0.4, true));
        let Effect::Send { heard: Some(heard), .. } = &turn[2] else { panic!("{turn:?}") };
        assert_eq!(heard, "The build is fixed and the tests pass again. There are two things left to decide. The first is");
        assert!(tail(&"word ".repeat(100), 30).starts_with('…') && tail(&"word ".repeat(100), 30).chars().count() <= 31);
        // A browser that is still on an earlier floor heard nothing of this one.
        let mut d = told_a_story();
        let turn = d.transcript(1, Ok("Hello?".into()), at(0, 3, 0.0, true));
        assert!(matches!(&turn[2], Effect::Send { heard: Some(heard), .. } if heard.is_empty()));
        // Speaking while the agent works in silence interrupts nothing.
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        let turn = d.transcript(1, Ok("Also run the linter.".into()), at(1, 0, 0.0, false));
        assert!(matches!(&turn[2], Effect::Send { heard: None, .. }));
        // But a sentence that was being written is one the person will never hear.
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        d.delta("m1", "I will now");
        let turn = d.transcript(1, Ok("Also run the linter.".into()), at(1, 0, 0.0, false));
        assert!(matches!(&turn[2], Effect::Send { heard: Some(heard), .. } if heard.is_empty()));
    }

    #[test]
    fn a_sound_is_not_a_turn() {
        let mut d = told_a_story();
        // Nothing that can be made out: the reading goes on.
        let noise = d.transcript(1, Ok(" … ".into()), at(1, 1, 0.3, true));
        assert_eq!(noise, [Effect::Tell(json!({"t": "heard", "utterance": 1, "text": "…", "accepted": false, "epoch": 1}))]);
        // Someone who listens says so: the reading goes on.
        for sound in ["Mm-hmm.", "uh huh", "I see."] {
            let listening = d.transcript(2, Ok(sound.into()), at(1, 1, 0.3, true));
            assert_eq!(told(&listening), ["heard"], "{sound}");
            assert_eq!(d.epoch(), 1, "{sound}");
        }
        // The same sound after the reply is an answer like any other.
        let answer = d.transcript(3, Ok("Hmm.".into()), at(1, 3, 0.0, false));
        assert!(matches!(&answer[2], Effect::Send { text, heard: None, .. } if text == "Hmm."), "{answer:?}");
        // Recognition that failed says so, and leaves the floor alone.
        let mut d = told_a_story();
        assert_eq!(told(&d.transcript(1, Err("the model is gone".into()), at(1, 1, 0.0, true))), ["error", "heard"]);
        assert_eq!(d.epoch(), 1);
    }

    #[test]
    fn stop_ends_the_reading_and_the_next_message_says_so() {
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        d.delta("m1", "The build is fixed and the tests pass again. There are two things left to decide. The fir");
        d.spoken(1, 1, Ok(1));
        let hush = d.transcript(1, Ok("Stop.".into()), at(1, 1, 0.0, true));
        // The floor moves, so what was queued is dropped; the session is not told.
        assert_eq!(hush, [Effect::Forget { before: 2 }, Effect::Tell(json!({"t": "heard", "utterance": 1, "text": "Stop.", "accepted": false, "epoch": 2}))]);
        assert!(d.delta("m1", "st is the name. More of the same message follows.").is_empty());
        // The session goes on with its work, and what it writes next is said.
        assert_eq!(sentences(&d.delta("m2", "The pull request is open now. ")), ["The pull request is open now."]);
        // What the person says next (having heard that) carries how far the first reply was heard.
        let next = d.transcript(2, Ok("What was the first thing?".into()), at(2, 1, 0.0, false));
        assert!(matches!(&next[2], Effect::Send { heard: Some(heard), .. } if heard == "The build is fixed and the tests pass again."), "{next:?}");
        // "Stop" when nothing is being read is a message: it may mean the work.
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        let stop = d.transcript(1, Ok("Stop.".into()), at(1, 0, 0.0, false));
        assert!(matches!(&stop[2], Effect::Send { text, .. } if text == "Stop."));
        // The button does what the word does.
        let mut d = told_a_story();
        let pressed = d.interrupt(at(1, 1, 0.0, true));
        assert_eq!(pressed, [Effect::Forget { before: 2 }, Effect::Tell(json!({"t": "floor", "epoch": 2}))]);
        let next = d.transcript(1, Ok("Go on.".into()), at(2, 0, 0.0, false));
        assert!(matches!(&next[2], Effect::Send { heard: Some(heard), .. } if heard == "The build is fixed and the tests pass again."));
    }

    #[test]
    fn a_turn_joined_half_way_stays_unsaid() {
        let mut d = Dialogue::new(true);
        assert_eq!(d.hello(), json!({"t": "ready", "epoch": 1, "busy": true}));
        assert!(d.delta("m1", "…and that is why the second half of this sentence makes no sense. ").is_empty());
        assert!(d.event(&event(kind::ASSISTANT, json!({"id": "m1", "text": "All of it."}))).is_empty());
        assert_eq!(told(&d.event(&state("idle"))), ["idle"]);
        // The next turn is said.
        d.event(&state("running"));
        assert_eq!(sentences(&d.event(&event(kind::ASSISTANT, json!({"id": "m2", "text": "Here I am."})))), ["Here I am."]);
        // Taking the floor in a turn that was joined half-way: its messages stay unsaid, the answer is not.
        let mut d = Dialogue::new(true);
        d.delta("m1", "half a sentence that began before. ");
        d.transcript(1, Ok("Are you there?".into()), at(1, 0, 0.0, false));
        assert!(d.delta("m1", "And its end, which nobody should hear either. ").is_empty());
        assert_eq!(sentences(&d.delta("m2", "Yes, I am here and listening. ")), ["Yes, I am here and listening."]);
    }

    #[test]
    fn what_waits_on_the_screen_is_said() {
        let mut d = Dialogue::new(false);
        d.event(&state("running"));
        let question =
            d.event(&event(kind::QUESTION, json!({"id": "q1", "question": "Which **approach** do you prefer?", "choices": ["Quick fix", "Proper refactor."]})));
        assert_eq!(sentences(&question), ["Which approach do you prefer? The options are: Quick fix; Proper refactor."]);
        let approval = d.event(&event(kind::PERMISSION, json!({"id": "p1", "title": "Run a shell command", "detail": "rm -rf build/"})));
        assert_eq!(sentences(&approval), ["This needs your approval on the screen: Run a shell command."]);
        // What is said next answers the question that was read out, and only that one.
        let said = d.transcript(1, Ok("The proper refactor.".into()), at(1, 2, 0.0, false));
        assert!(matches!(said.last(), Some(Effect::Send { text, answers: Some(id), .. }) if text == "The proper refactor." && id == "q1"), "{said:?}");
        let more = d.transcript(2, Ok("And add tests.".into()), at(2, 0, 0.0, false));
        assert!(matches!(more.last(), Some(Effect::Send { answers: None, .. })), "a second sentence is a message: {more:?}");
        // A question somebody else answered, or whose turn ended, is not answered by what is said later.
        d.event(&event(kind::QUESTION, json!({"id": "q2", "question": "Sure?"})));
        d.event(&event(kind::QUESTION_DONE, json!({"id": "q2", "answer": "Yes"})));
        assert!(matches!(d.transcript(3, Ok("Go on.".into()), at(3, 0, 0.0, false)).last(), Some(Effect::Send { answers: None, .. })));
        d.event(&event(kind::QUESTION, json!({"id": "q3", "question": "Sure?"})));
        d.event(&state("idle"));
        assert!(matches!(d.transcript(4, Ok("Go on.".into()), at(4, 0, 0.0, false)).last(), Some(Effect::Send { answers: None, .. })));
        // A conversation that begins while the session waits on a question: nothing of that turn
        // was heard, so a message is a message — until the question is read out.
        let mut d = Dialogue::new(true);
        assert!(d.event(&event(kind::QUESTION, json!({"id": "q7", "question": "Missed?"}))).is_empty());
        assert!(matches!(d.transcript(1, Ok("Hello?".into()), at(1, 0, 0.0, false)).last(), Some(Effect::Send { answers: None, .. })));
        let mut d = Dialogue::new(true);
        let waiting = d.waiting_on(&event(kind::QUESTION, json!({"id": "q8", "question": "Which one?", "choices": ["A", "B"]})));
        assert_eq!(sentences(&waiting), ["Which one? The options are: A; B."]);
        assert!(matches!(d.transcript(1, Ok("B.".into()), at(1, 1, 0.0, false)).last(), Some(Effect::Send { answers: Some(id), .. }) if id == "q8"));
        assert_eq!(sentences(&d.event(&event(kind::ERROR, json!({"message": "boom"})))), ["Something went wrong. Have a look at the screen."]);
        // Speech that could not be made is an error, and does not hold up the end of the turn.
        let mut d = told_a_story();
        d.event(&state("running"));
        d.event(&event(kind::ASSISTANT, json!({"id": "m9", "text": "One more."})));
        d.event(&state("idle"));
        assert_eq!(told(&d.spoken(1, 4, Err("no voice".into()))), ["error", "idle"]);
    }

    #[test]
    fn words_that_stop_and_sounds_that_listen() {
        assert!(is_hush("Stop!") && is_hush("  hold on… ") && is_hush("That's enough.") && is_hush("STOP TALKING"));
        assert!(!is_hush("stop the build") && !is_hush("wait for the tests") && !is_hush(""));
        assert!(is_backchannel("Mm-hmm.") && is_backchannel("uh-huh") && is_backchannel("I see"));
        assert!(!is_backchannel("yes") && !is_backchannel("okay") && !is_backchannel("I see a problem"));
    }
}
