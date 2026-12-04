//! Live voice: a spoken conversation with one session.
//!
//! The parts, and what each of them owns:
//!
//! - **The browser** hears and plays. It detects when someone speaks, sends
//!   each utterance, plays the sentences it is given — and stops playing at
//!   once when a voice is heard, without asking anyone.
//! - **The dialogue** ([`super::dialogue`]) decides. Whether what was said
//!   takes the floor, what of the session's reply is spoken, what the agent
//!   is told about an interruption: rules without any machinery.
//! - **This module** carries: the session's events in, utterances to the
//!   recogniser, sentences to the synthesiser, events and speech out.
//!
//! Between browser and server the conversation is a handful of ordinary
//! requests on the page's own connection — no connection of its own, which
//! is the part that fails on real networks while everything else still
//! works:
//!
//! ```text
//! POST   /api/voice/live                    open: {session_id, voice, speed} → {id}
//! GET    /api/voice/live/{id}/events?after  what happens, as an event stream
//! POST   /api/voice/live/{id}/utterance     what was said (audio), and where playback stood
//! POST   /api/voice/live/{id}/interrupt     stop reading (the button)
//! GET    /api/voice/live/{id}/audio/{clip}  one spoken sentence
//! DELETE /api/voice/live/{id}               end
//! ```
//!
//! Three things make it hold up:
//!
//! - **A conversation outlives its stream.** Events are numbered and the
//!   latest are kept, so a stream that breaks — a network change, a proxy
//!   that tidies up — comes back and continues after the last event it had.
//!   A conversation nobody listens to for a while ends by itself.
//! - **The stream of the session is a head start, not the truth.** Pieces
//!   of a reply that go missing on the way here are noticed by their numbers
//!   and read from the store, so no sentence is lost and none is said twice.
//! - **Nothing is made far ahead.** Speech is made a few sentences ahead of
//!   what the browser has fetched, and the browser fetches a few ahead of
//!   what it plays: a long reply costs neither side more than a short one,
//!   and an interruption throws little away.

use super::dialogue::{Dialogue, Effect, Position};
use super::{INPUT_RATE, MAX_UTTERANCE_SECS, pcm16_to_f32, wav};
use crate::app::app;
use crate::http::{Api, ApiError, body, finish, param};
use crate::hub::{Detail, UiMsg};
use crate::live::frame;
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use shepherd_protocol::{Delivery, SessionState, enc, kind};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, broadcast, mpsc, watch};

/// One person, a few tabs.
const MAX_CONVERSATIONS: usize = 8;
/// A conversation without a stream lives this long: time for a stream to
/// come back, not for a forgotten tab to hold the models.
const GRACE: Duration = Duration::from_secs(45);
/// Events kept for a stream that comes back.
const EVENTS_KEPT: usize = 256;
/// Sentences made ahead of what the browser has fetched.
const MAX_AHEAD: usize = 8;
/// Fetched sentences kept a little longer, for a download that is tried again.
const CLIPS_KEPT: usize = 4;
/// Utterances that may wait to be recognised.
const MAX_WAITING: usize = 4;
const KEEPALIVE: Duration = Duration::from_secs(15);

/// The conversations that are open, by id.
#[derive(Default)]
pub struct Live {
    open: Mutex<HashMap<String, Arc<Conversation>>>,
}

/// What the browser is told: numbered events, the latest of them kept.
#[derive(Default)]
struct Outbox {
    next: u64,
    kept: VecDeque<(u64, Arc<str>)>,
}

impl Outbox {
    fn push(&mut self, mut event: Value) -> u64 {
        self.next += 1;
        event["n"] = json!(self.next);
        self.kept.push_back((self.next, Arc::from(event.to_string())));
        if self.kept.len() > EVENTS_KEPT {
            self.kept.pop_front();
        }
        self.next
    }

    /// The events after number `after`, and whether some in between are gone.
    fn since(&self, after: u64) -> (Vec<(u64, Arc<str>)>, bool) {
        let missed = self.kept.front().is_some_and(|(first, _)| *first > after + 1);
        (self.kept.iter().filter(|(number, _)| *number > after).cloned().collect(), missed)
    }
}

struct Clip {
    id: u64,
    epoch: u64,
    wav: Arc<Vec<u8>>,
    fetched: bool,
}

/// Spoken sentences, from when they are made until the browser has them.
#[derive(Default)]
struct Clips {
    next: u64,
    list: VecDeque<Clip>,
}

impl Clips {
    fn add(&mut self, epoch: u64, wav: Vec<u8>) -> u64 {
        self.next += 1;
        self.list.push_back(Clip { id: self.next, epoch, wav: Arc::new(wav), fetched: false });
        self.next
    }

    /// Hand a sentence out. It stays for a moment, in case the download fails.
    fn fetch(&mut self, id: u64) -> Option<Arc<Vec<u8>>> {
        let clip = self.list.iter_mut().find(|clip| clip.id == id)?;
        clip.fetched = true;
        let wav = clip.wav.clone();
        let mut fetched = self.list.iter().filter(|clip| clip.fetched).count();
        self.list.retain(|clip| {
            let drop = clip.fetched && fetched > CLIPS_KEPT;
            fetched -= usize::from(drop);
            !drop
        });
        Some(wav)
    }

    /// Sentences nobody has fetched yet.
    fn waiting(&self) -> usize {
        self.list.iter().filter(|clip| !clip.fetched).count()
    }

    /// The floor moved on: drop what belongs to an earlier one.
    fn forget(&mut self, before: u64) {
        self.list.retain(|clip| clip.epoch >= before);
    }
}

struct Conversation {
    /// The sign-in it was opened with, and ends with.
    login: [u8; 32],
    /// Utterances on their way to the recogniser: number, audio, position.
    hear: mpsc::Sender<(u64, Vec<u8>, Position)>,
    /// The button that ends the reading.
    press: mpsc::Sender<Position>,
    outbox: Mutex<Outbox>,
    /// The number of the latest event; streams wait for it to change.
    latest: watch::Sender<u64>,
    clips: Mutex<Clips>,
    /// Woken when a sentence is fetched: the next one may be made.
    fetched: Notify,
    /// How many streams listen, and since when none does.
    listeners: Mutex<(usize, Instant)>,
    /// Becomes true when the conversation is over.
    over: watch::Sender<bool>,
}

impl Conversation {
    fn tell(&self, event: Value) {
        let number = self.outbox.lock().unwrap().push(event);
        self.latest.send_replace(number);
    }

    /// How long nobody has been listening.
    fn unheard_for(&self) -> Duration {
        let listeners = self.listeners.lock().unwrap();
        if listeners.0 > 0 { Duration::ZERO } else { listeners.1.elapsed() }
    }

    fn end(&self) {
        self.over.send_replace(true);
    }
}

fn one() -> f32 {
    1.0
}

#[derive(Deserialize)]
struct Open {
    session_id: String,
    #[serde(default)]
    voice: String,
    #[serde(default = "one")]
    speed: f32,
}

/// `POST /api/voice/live` — open a conversation with a session.
#[handler]
pub async fn open_handler(req: &mut Request, res: &mut Response) {
    let result: Api = async {
        let app = app();
        let login = app.auth.stream_login(req).ok_or_else(|| ApiError::unauthorized("sign in required"))?;
        let input: Open = body(req).await?;
        let session = app.hub.session(&input.session_id).ok_or_else(|| ApiError::not_found("unknown session"))?;
        app.voice.engine()?;
        let id = enc::random_b32(20);
        let (hear, utterances) = mpsc::channel(MAX_WAITING);
        let (press, presses) = mpsc::channel(4);
        let conversation = Arc::new(Conversation {
            login,
            hear,
            press,
            outbox: Mutex::default(),
            latest: watch::channel(0).0,
            clips: Mutex::default(),
            fetched: Notify::new(),
            listeners: Mutex::new((0, Instant::now())),
            over: watch::channel(false).0,
        });
        {
            let mut open = app.voice.live.open.lock().unwrap();
            if open.len() >= MAX_CONVERSATIONS {
                // One that nobody listens to makes room: the one that has
                // been unheard longest. (A page that was closed, a tab that
                // was reloaded.) Only when all are in use is this refused.
                let idle = open.iter().map(|(id, c)| (c.unheard_for(), id.clone())).filter(|(unheard, _)| !unheard.is_zero()).max();
                let Some((_, idle)) = idle else {
                    return Err(ApiError::too_many("too many voice conversations are open; end one first"));
                };
                if let Some(ended) = open.remove(&idle) {
                    ended.end();
                }
            }
            open.insert(id.clone(), conversation.clone());
        }
        let voice: String = input.voice.chars().take(40).collect();
        // Subscribe before answering, so nothing the session says is missed.
        let updates = app.hub.subscribe();
        let owned = id.clone();
        tokio::spawn(async move {
            converse(&conversation, session.id, voice, input.speed, utterances, presses, updates).await;
            conversation.tell(json!({"t": "closed"}));
            conversation.end();
            let mut open = app.voice.live.open.lock().unwrap();
            if open.get(&owned).is_some_and(|current| Arc::ptr_eq(current, &conversation)) {
                open.remove(&owned);
            }
        });
        Ok(json!({"id": id}))
    }
    .await;
    finish(res, result);
}

/// The conversation a request names. It has to be made with the sign-in
/// the conversation was opened with.
fn conversation(req: &Request) -> Result<Arc<Conversation>, ApiError> {
    let id = param(req, "id")?;
    let gone = || ApiError::not_found("that voice conversation has ended");
    let conversation = app().voice.live.open.lock().unwrap().get(&id).cloned().ok_or_else(gone)?;
    if app().auth.stream_login(req) != Some(conversation.login) || *conversation.over.borrow() {
        return Err(gone());
    }
    Ok(conversation)
}

/// `GET /api/voice/live/{id}/events?after=N` — what happens in the
/// conversation, from event `N` on.
#[handler]
pub async fn events_handler(req: &mut Request, res: &mut Response) {
    let conversation = match conversation(req) {
        Ok(conversation) => conversation,
        Err(error) => return finish(res, Err(error)),
    };
    let mut sent = req.query::<u64>("after").unwrap_or(0);
    let _ = res.add_header(CONTENT_TYPE, "text/event-stream", true);
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    let _ = res.add_header("x-accel-buffering", "no", true);
    let mut out = res.channel();
    conversation.listeners.lock().unwrap().0 += 1;
    tokio::spawn(async move {
        let mut latest = conversation.latest.subscribe();
        let mut over = conversation.over.subscribe();
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        'stream: loop {
            let (events, missed) = conversation.outbox.lock().unwrap().since(sent);
            if missed && out.send_data(frame(r#"{"t":"reset"}"#)).await.is_err() {
                break;
            }
            for (number, event) in events {
                if out.send_data(frame(&event)).await.is_err() {
                    break 'stream;
                }
                sent = number;
            }
            if *over.borrow() {
                break;
            }
            tokio::select! {
                changed = latest.changed() => if changed.is_err() { break },
                // Once more around, for the last events.
                _ = over.changed() => {}
                // Keeps the stream open through proxies and notices a browser that went away.
                _ = keepalive.tick() => if out.send_data(frame(r#"{"t":"ping"}"#)).await.is_err() { break },
            }
        }
        let mut listeners = conversation.listeners.lock().unwrap();
        listeners.0 -= 1;
        listeners.1 = Instant::now();
    });
}

fn position(req: &Request) -> Position {
    Position {
        epoch: req.query("epoch").unwrap_or(0),
        played: req.query("played").unwrap_or(0),
        part: req.query::<f32>("part").filter(|part| part.is_finite()).unwrap_or(0.0),
        speaking: req.query::<String>("speaking").is_some_and(|value| value == "1" || value == "true"),
    }
}

/// `POST /api/voice/live/{id}/utterance?n=…&epoch=…&played=…&part=…&speaking=…`
/// — what the person just said: raw PCM, mono, 16 kHz, 16-bit little endian;
/// and where playback stood when they began. What was heard, and the reply,
/// arrive on the event stream.
async fn utterance(req: &mut Request) -> Api {
    let conversation = conversation(req)?;
    let limit = INPUT_RATE * 2 * MAX_UTTERANCE_SECS;
    let bytes = req.payload_with_max_size(limit).await.map_err(|e| ApiError::bad(format!("audio rejected: {e}")))?.to_vec();
    let number = req.query::<u64>("n").unwrap_or(0);
    conversation.hear.try_send((number, bytes, position(req))).map_err(|error| match error {
        mpsc::error::TrySendError::Full(_) => ApiError::too_many("still working on what was said before"),
        mpsc::error::TrySendError::Closed(_) => ApiError::not_found("that voice conversation has ended"),
    })?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(utterance_handler => utterance);

/// `POST /api/voice/live/{id}/interrupt` — stop reading: the button, for
/// when speaking over it is not possible or not heard.
async fn interrupt(req: &mut Request) -> Api {
    let conversation = conversation(req)?;
    let at: Position = body(req).await?;
    let _ = conversation.press.try_send(Position { part: if at.part.is_finite() { at.part } else { 0.0 }, ..at });
    Ok(json!({"ok": true}))
}
crate::endpoint!(interrupt_handler => interrupt);

/// `GET /api/voice/live/{id}/audio/{clip}` — one spoken sentence.
#[handler]
pub async fn audio_handler(req: &mut Request, res: &mut Response) {
    let clip = conversation(req).and_then(|conversation| {
        let wanted = req.param::<u64>("clip").unwrap_or(0);
        let wav = conversation.clips.lock().unwrap().fetch(wanted).ok_or_else(|| ApiError::not_found("that sentence is no longer available"))?;
        conversation.fetched.notify_one();
        Ok(wav)
    });
    match clip {
        Ok(bytes) => {
            let _ = res.add_header(CONTENT_TYPE, "audio/wav", true);
            let _ = res.add_header(CACHE_CONTROL, "no-store", true);
            let _ = res.write_body(bytes.as_ref().clone());
        }
        Err(error) => finish(res, Err(error)),
    }
}

/// `DELETE /api/voice/live/{id}` — end the conversation. One that is gone
/// already is ended just as well.
async fn close(req: &mut Request) -> Api {
    if let Ok(conversation) = conversation(req) {
        conversation.end();
    }
    Ok(json!({"ok": true}))
}
crate::endpoint!(close_handler => close);

enum Produced {
    Transcript { utterance: u64, text: Result<String, String>, at: Position },
    Audio { epoch: u64, seq: u64, wav: Result<Vec<u8>, String> },
}

/// Read the events of a session after `last_seq` from the store and take
/// them in: what was missed on the way here.
async fn catch_up(dialogue: &mut Dialogue, session_id: &str, last_seq: &mut u64) -> Vec<Effect> {
    let hub = &app().hub;
    // What was announced is being written: wait for that.
    hub.db.flush().await;
    let mut effects = Vec::new();
    const PAGE: u32 = 500;
    for _ in 0..8 {
        let Ok(events) = hub.events_after(session_id, *last_seq, PAGE).await else { break };
        let Some(last) = events.last().map(|event| event.seq) else { break };
        for event in events.iter().filter(|event| event.seq > *last_seq) {
            effects.extend(dialogue.event(event));
        }
        *last_seq = (*last_seq).max(last);
        if events.len() < PAGE as usize {
            break;
        }
    }
    effects
}

/// Make speech of sentences, in order, never far ahead of the browser.
async fn synthesise(
    conversation: Arc<Conversation>,
    floor: Arc<AtomicU64>,
    mut sentences: mpsc::UnboundedReceiver<(u64, u64, String)>,
    out: mpsc::UnboundedSender<Produced>,
    voice: String,
    speed: f32,
) {
    while let Some((epoch, seq, text)) = sentences.recv().await {
        // Wait until the browser has room; a floor that is gone needs no speech.
        loop {
            let fetched = conversation.fetched.notified();
            if floor.load(Ordering::SeqCst) != epoch || conversation.clips.lock().unwrap().waiting() < MAX_AHEAD {
                break;
            }
            tokio::select! {
                _ = fetched => {}
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            if *conversation.over.borrow() {
                return;
            }
        }
        if floor.load(Ordering::SeqCst) != epoch {
            continue;
        }
        let wav = app().voice.synthesize(text, voice.clone(), speed).await.map(|speech| wav(&speech)).map_err(|e| e.message);
        if out.send(Produced::Audio { epoch, seq, wav }).is_err() {
            break;
        }
    }
}

/// Run one conversation until it ends: the person ends it, nobody listens
/// any more, its session goes away, or its sign-in ends.
async fn converse(
    conversation: &Arc<Conversation>,
    session_id: String,
    voice: String,
    speed: f32,
    mut utterances: mpsc::Receiver<(u64, Vec<u8>, Position)>,
    mut presses: mpsc::Receiver<Position>,
    mut updates: broadcast::Receiver<UiMsg>,
) {
    let app = app();
    let is_active = |state: &str| SessionState::parse(state).is_some_and(SessionState::is_active);
    let Some(session) = app.hub.session(&session_id) else { return };
    // Events are told apart by their number: what the session had when the
    // conversation began is not news.
    let mut last_seq = session.last_seq;
    let mut dialogue = Dialogue::new(is_active(&session.state));
    let floor = Arc::new(AtomicU64::new(dialogue.epoch()));
    let (produced_tx, mut produced) = mpsc::unbounded_channel::<Produced>();
    let (speak, sentences) = mpsc::unbounded_channel::<(u64, u64, String)>();
    tokio::spawn(synthesise(conversation.clone(), floor.clone(), sentences, produced_tx.clone(), voice, speed));
    // Utterances are recognised one after the other, so that what was said
    // first is heard first.
    let heard = produced_tx.clone();
    tokio::spawn(async move {
        while let Some((utterance, pcm, at)) = utterances.recv().await {
            // Under 100 ms: nothing was said.
            let text = if pcm.len() < INPUT_RATE / 5 { Ok(String::new()) } else { app.voice.transcribe(pcm16_to_f32(&pcm)).await.map_err(|e| e.message) };
            if heard.send(Produced::Transcript { utterance, text, at }).is_err() {
                break;
            }
        }
    });

    conversation.tell(dialogue.hello());
    // What the dialogue asks for is done here.
    let carry_out = |effects: Vec<Effect>| {
        for effect in effects {
            match effect {
                Effect::Tell(event) => conversation.tell(event),
                Effect::Speak { epoch, seq, text } => {
                    let _ = speak.send((epoch, seq, text));
                }
                Effect::Forget { before } => {
                    floor.store(before, Ordering::SeqCst);
                    conversation.clips.lock().unwrap().forget(before);
                    conversation.fetched.notify_one();
                }
                Effect::Send { text, heard, answers } => {
                    // Talking to a busy agent redirects it rather than queueing behind it.
                    let busy = app.hub.session(&session_id).is_some_and(|s| is_active(&s.state));
                    let mode = if busy { Delivery::Steer } else { Delivery::Enqueue };
                    let sent = match answers {
                        // The answer to the question that was read out.
                        Some(question) => app.hub.answer(&session_id, &question, &text, "voice"),
                        None => app.hub.send_spoken(&session_id, &text, mode, heard),
                    };
                    if let Err(message) = sent {
                        conversation.tell(json!({"t": "error", "message": message}));
                    }
                }
            }
        }
    };
    // A session that waits for an answer says what it asked: nobody can
    // answer by voice a question they were not read.
    if session.state == SessionState::Waiting.as_str()
        && let Ok(events) = app.hub.events_before(&session_id, u64::MAX >> 1, 60).await
        && let Some(question) = crate::hub::open_requests(&events, kind::QUESTION).last()
    {
        carry_out(dialogue.waiting_on(question));
    }
    let mut over = conversation.over.subscribe();
    let mut look = tokio::time::interval(Duration::from_secs(5));
    loop {
        let effects = tokio::select! {
            press = presses.recv() => match press {
                Some(at) => dialogue.interrupt(at),
                None => break,
            },
            update = updates.recv() => match update {
                Ok(message) if message.session.as_deref() == Some(session_id.as_str()) => match message.detail.as_deref() {
                    Some(Detail::Live { kind: live, data }) if live == kind::ASSISTANT_DELTA => {
                        let field = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
                        dialogue.delta(field("id"), field("text"))
                    }
                    Some(Detail::Events(events)) => {
                        let mut effects = Vec::new();
                        // A batch that does not follow on the last one: some were missed.
                        if events.first().is_some_and(|first| first.seq > last_seq + 1) {
                            dialogue.lost();
                            effects.extend(catch_up(&mut dialogue, &session_id, &mut last_seq).await);
                        }
                        for event in events.iter().filter(|event| event.seq > last_seq) {
                            effects.extend(dialogue.event(event));
                        }
                        last_seq = last_seq.max(events.last().map_or(0, |last| last.seq));
                        effects
                    }
                    _ => continue,
                },
                Ok(_) => continue,
                // Too much happened at once to keep up with: the pieces of
                // what is being written cannot be trusted any more.
                Err(RecvError::Lagged(_)) => {
                    dialogue.lost();
                    catch_up(&mut dialogue, &session_id, &mut last_seq).await
                }
                Err(RecvError::Closed) => break,
            },
            Some(item) = produced.recv() => match item {
                Produced::Transcript { utterance, text, at } => dialogue.transcript(utterance, text, at),
                Produced::Audio { epoch, seq, wav } => {
                    // Speech for a floor that is gone is not kept.
                    let clip = match wav {
                        Ok(bytes) if epoch == dialogue.epoch() => Ok(conversation.clips.lock().unwrap().add(epoch, bytes)),
                        Ok(_) => continue,
                        Err(message) => Err(message),
                    };
                    dialogue.spoken(epoch, seq, clip)
                }
            },
            _ = look.tick() => {
                let session_gone = app.hub.session(&session_id).is_none_or(|s| s.archived_at.is_some());
                if session_gone || conversation.unheard_for() > GRACE {
                    break;
                }
                continue;
            }
            _ = over.changed() => break,
            // The conversation ends with the sign-in it was opened with.
            _ = app.auth.ended(conversation.login) => break,
        };
        carry_out(effects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_numbered_and_the_latest_kept() {
        let mut outbox = Outbox::default();
        assert_eq!(outbox.push(json!({"t": "ready"})), 1);
        assert_eq!(outbox.push(json!({"t": "busy"})), 2);
        // A stream gets what it has not had yet, each event with its number.
        let (events, missed) = outbox.since(0);
        assert!(!missed);
        assert_eq!(
            events.iter().map(|(n, json)| (*n, json.to_string())).collect::<Vec<_>>(),
            [(1, r#"{"n":1,"t":"ready"}"#.to_owned()), (2, r#"{"n":2,"t":"busy"}"#.to_owned())]
        );
        assert_eq!(outbox.since(1).0.len(), 1);
        assert_eq!(outbox.since(2), (Vec::new(), false));
        // A stream that was away for too long is told that it missed some.
        for _ in 0..EVENTS_KEPT + 10 {
            outbox.push(json!({"t": "say"}));
        }
        let (events, missed) = outbox.since(2);
        assert!(missed && events.len() == EVENTS_KEPT);
        let (events, missed) = outbox.since(outbox.next - 3);
        assert!(!missed && events.len() == 3);
    }

    #[test]
    fn spoken_sentences_are_kept_until_they_were_fetched() {
        let mut clips = Clips::default();
        let first = clips.add(1, vec![1]);
        let second = clips.add(1, vec![2]);
        assert_eq!(clips.waiting(), 2);
        assert_eq!(clips.fetch(second).as_deref(), Some(&vec![2]));
        assert_eq!(clips.fetch(second).as_deref(), Some(&vec![2]), "a download that failed can be tried again");
        assert_eq!(clips.waiting(), 1);
        assert_eq!(clips.fetch(99), None);
        // Fetched ones go once a few newer ones were fetched; unfetched ones stay.
        let later: Vec<u64> = (0..CLIPS_KEPT as u8 + 1).map(|i| clips.add(1, vec![i])).collect();
        for id in &later {
            clips.fetch(*id);
        }
        assert_eq!(clips.fetch(second), None, "the oldest fetched one made room");
        assert_eq!(clips.fetch(first).as_deref(), Some(&vec![1]), "what was never fetched is still there");
        // A new floor drops what belongs to the one before.
        let old = clips.add(1, vec![7]);
        let new = clips.add(2, vec![8]);
        clips.forget(2);
        assert_eq!((clips.fetch(old), clips.fetch(new).as_deref()), (None, Some(&vec![8])));
        assert_eq!(clips.waiting(), 0);
    }
}
