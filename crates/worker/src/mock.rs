//! A scripted stand-in for a real agent. It exercises every event kind so the
//! UI, the sync path and the orchestrator tools can be developed and tested
//! without spending model credits. Enabled with `--mock` / `SHEPHERD_MOCK=1`.
//!
//! Keywords in the prompt select behaviour: `slow` (long turn), `fail`
//! (error), `write` (creates a file in the working directory), `permission`
//! (asks for approval unless auto-approve is on), `question` (asks the user;
//! with `long options` the choices are whole sentences), `parrot` (the reply
//! is the message exactly as it arrived, a mark in front included), `story`
//! (a long reply of many sentences — with `slow`, written slowly — and
//! whatever is said to it meanwhile is answered after it, as a real agent
//! finishes the message it is writing before it reads on), `picture` (looks
//! at a picture, as an agent that reads an image file does; with `large` it
//! is megabytes, and with `twice` it looks at the same one again), `invoice`
//! (reports what the session cost so far, in every unit there is: a quarter
//! of a dollar, a premium request and one and a half credits per such turn),
//! `recall` (the reply is what was said to it before, which is all it
//! remembers of a conversation: what a fork of one has to remember too),
//! `marathon` (a thousand events in no time, most of them steps that print
//! kilobytes: what a long conversation weighs).
//! Pictures that come with a message are part of what it says it was told
//! (`[with 1 image: image/png, 2048 bytes]` — "image", since `picture` is
//! one of the words above).
//!
//! As an orchestrator it follows simple instructions by calling the real
//! orchestration tools, so the whole chain can be tested end to end:
//! `list workers`, `list sessions`,
//! `[on <worker>] [in <dir>] [model <id>] [effort <level>] [context <tier>] start: <task>`,
//! `tell <session>: <message>`, `answer <session>: <question id> <answer>`,
//! `what needs me`, `stop <session>`, `diff <session>`,
//! `approve <session>: <request id>`, `use skill <name>`, `list routines`,
//! `routine <name> in <project>[, <project>…] [with <model>] at <cron schedule>: <prompt>`,
//! `remove routine <name>`, `list forwards`,
//! `forward port <port> of <worker> to <machine> [as <port there>]`,
//! `stop forwarding port <port> of <worker>`, and `show instructions` (what
//! it was told to be).

use crate::backend::{BackendEvent, EventSink, Picture, ToolHost};
use serde_json::{Value, json};
use shepherd_protocol::{CommandInfo, ContextTier, Delivery, SessionKind, SessionState, kind};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};

/// What the scripted agent remembers of a conversation: what was said to
/// it, each message under the name it came with. Kept for as long as the
/// worker runs, as a real agent keeps its transcript.
#[derive(Default, Clone)]
struct Remembered {
    said: Vec<(Option<String>, String)>,
    /// The turns it counts as paid for when it starts: those of the
    /// conversation it is a copy of, as a real agent goes on counting where
    /// the original stood.
    invoiced: u64,
}

fn memory() -> std::sync::MutexGuard<'static, HashMap<String, Remembered>> {
    static MEMORY: std::sync::OnceLock<Mutex<HashMap<String, Remembered>>> = std::sync::OnceLock::new();
    MEMORY.get_or_init(Default::default).lock().unwrap()
}

/// What `turns` turns that were asked what they cost come to, in every unit.
fn invoice(turns: u64) -> Value {
    json!({"usd": 0.25 * turns as f64, "premium_requests": turns, "credits_nano": 1_500_000_000 * turns})
}

/// Copy a conversation up to the message named `at`: the copy remembers
/// what was said before it. Answers with the copy's id and what it counts
/// itself to have cost already.
pub fn fork(native_id: &str, at: &str) -> Result<(String, Value), String> {
    let mut memory = memory();
    let said = memory.get(native_id).map(|known| known.said.clone()).unwrap_or_default();
    let index = said.iter().position(|(id, _)| id.as_deref() == Some(at)).ok_or(crate::session::NOT_REMEMBERED)?;
    let said = said[..index].to_vec();
    let invoiced = said.iter().filter(|(_, text)| text.to_lowercase().contains("invoice")).count() as u64;
    let copy = shepherd_protocol::enc::new_id("mock");
    memory.insert(copy.clone(), Remembered { said, invoiced });
    Ok((copy, if invoiced > 0 { invoice(invoiced) } else { Value::Null }))
}

struct Shared {
    native_id: String,
    cwd: String,
    sink: EventSink,
    auto_approve: AtomicBool,
    long_context: AtomicBool,
    counter: AtomicU64,
    turns: AtomicU64,
    /// Turns that were asked to say what they cost.
    invoiced: AtomicU64,
    /// Holds a stop until the turn it is for has begun.
    abort: Notify,
    waiting: Mutex<HashMap<String, oneshot::Sender<String>>>,
    steering: Mutex<Vec<String>>,
    /// Turns that were asked for and have not ended.
    asked: AtomicU64,
    /// Present for orchestrator sessions: where their tools are run, and the
    /// session id the tools act on behalf of.
    tools: Option<(Arc<dyn ToolHost>, String)>,
    /// The instructions this session was opened with.
    instructions: String,
    secrets: Vec<(String, String)>,
}

pub struct MockSession {
    shared: Arc<Shared>,
    queue: mpsc::UnboundedSender<String>,
}

/// What a new mock session needs to know about its place in the worker.
pub struct MockOptions {
    pub session_id: String,
    pub kind: SessionKind,
    pub cwd: String,
    pub auto_approve: bool,
    /// Runs with the larger of [`tiers`].
    pub long_context: bool,
    pub tool_host: Option<Arc<dyn ToolHost>>,
    pub system_prompt: Option<String>,
    /// Set for the commands it runs (`run: <command>`).
    pub secrets: Vec<(String, String)>,
}

pub const LONG_CONTEXT: &str = "long_context";

/// The context windows a mock model can offer, as Copilot names them.
pub fn tiers() -> Vec<ContextTier> {
    vec![ContextTier { id: "default".into(), context: Some(128_000) }, ContextTier { id: LONG_CONTEXT.into(), context: Some(1_000_000) }]
}

impl MockSession {
    pub fn open(native_id: Option<&str>, options: MockOptions, sink: EventSink) -> MockSession {
        let instructions = options.tool_host.as_ref().and_then(|host| host.instructions(options.kind)).or(options.system_prompt).unwrap_or_default();
        let tools = options.tool_host.filter(|_| options.kind == SessionKind::Orchestrator).map(|host| (host, options.session_id));
        let native_id = native_id.map(str::to_owned).unwrap_or_else(|| shepherd_protocol::enc::new_id("mock"));
        let invoiced = memory().get(&native_id).map_or(0, |known| known.invoiced);
        let shared = Arc::new(Shared {
            native_id,
            cwd: options.cwd,
            sink,
            auto_approve: AtomicBool::new(options.auto_approve),
            long_context: AtomicBool::new(options.long_context),
            counter: AtomicU64::new(0),
            turns: AtomicU64::new(0),
            invoiced: AtomicU64::new(invoiced),
            abort: Notify::new(),
            waiting: Mutex::new(HashMap::new()),
            steering: Mutex::new(Vec::new()),
            asked: AtomicU64::new(0),
            tools,
            instructions,
            secrets: options.secrets,
        });
        let (queue, mut rx) = mpsc::unbounded_channel::<String>();
        let worker = shared.clone();
        tokio::spawn(async move {
            while let Some(prompt) = rx.recv().await {
                worker.turns.fetch_add(1, Ordering::Relaxed);
                worker.emit_state(SessionState::Running);
                let finished = tokio::select! {
                    result = worker.turn(&prompt) => result,
                    _ = worker.abort.notified() => {
                        worker.persist(kind::INFO, json!({"sub": "abort", "text": "Stopped"}));
                        Ok(())
                    }
                };
                worker.waiting.lock().unwrap().clear();
                worker.asked.fetch_sub(1, Ordering::SeqCst);
                // A stop that came as the turn ended is not for the next one.
                tokio::select! {
                    biased;
                    _ = worker.abort.notified() => {}
                    _ = std::future::ready(()) => {}
                }
                match finished {
                    Ok(()) => worker.emit_state(SessionState::Idle),
                    Err(message) => {
                        worker.persist(kind::ERROR, json!({"message": message}));
                        let _ = worker.sink.send(BackendEvent::State(SessionState::Error, Some(message)));
                    }
                }
            }
        });
        MockSession { shared, queue }
    }

    pub fn native_id(&self) -> &str {
        &self.shared.native_id
    }

    pub async fn send(&self, id: Option<&str>, text: &str, mode: Delivery, pictures: Vec<Picture>) -> Result<(), String> {
        let text = with_pictures(text, &pictures);
        memory().entry(self.shared.native_id.clone()).or_default().said.push((id.map(str::to_owned), text.clone()));
        // Without a turn to steer it begins one, as with the real agents.
        if mode == Delivery::Steer && self.shared.asked.load(Ordering::SeqCst) > 0 {
            self.shared.steering.lock().unwrap().push(text);
            return Ok(());
        }
        self.ask(text)
    }

    /// Ask for a turn, after those that were asked for before.
    fn ask(&self, prompt: String) -> Result<(), String> {
        self.shared.asked.fetch_add(1, Ordering::SeqCst);
        self.queue.send(prompt).map_err(|_| "mock session ended".to_owned())
    }

    pub async fn abort(&self) -> Result<(), String> {
        if self.shared.asked.load(Ordering::SeqCst) > 0 {
            self.shared.abort.notify_one();
        }
        Ok(())
    }

    pub fn commands(&self) -> Vec<CommandInfo> {
        let command = |name: &str, description: &str, hint: Option<&str>, while_busy: bool| CommandInfo {
            name: name.into(),
            description: description.into(),
            hint: hint.map(str::to_owned),
            while_busy,
        };
        vec![
            command("compact", "Summarize the conversation to free up context", Some("focus instructions"), false),
            command("review", "Review the changes in this directory", Some("additional instructions"), false),
            command("usage", "Show what this session has used", None, true),
        ]
    }

    pub fn command(&self, name: &str, input: &str) -> Result<(), String> {
        let note = |text: String| self.shared.persist(kind::INFO, json!({"sub": "command", "command": name, "text": text}));
        match name {
            "usage" => note(format!("Mock usage\n\nTurns: {}\nCredits: 0", self.shared.turns.load(Ordering::Relaxed))),
            "compact" => note("Conversation compacted".into()),
            // A command that turns into a prompt for the agent.
            "review" => self.ask(format!("Review the changes. {input}").trim().to_owned())?,
            other => return Err(format!("/{other} is not available in this session")),
        }
        Ok(())
    }

    /// A side question is answered next to whatever the session is doing,
    /// and does not count as one of its turns.
    pub fn aside(&self, id: &str, question: &str) -> Result<(), String> {
        let (shared, id, question) = (self.shared.clone(), id.to_owned(), question.to_owned());
        tokio::spawn(async move {
            let answer = format!("Side answer to “{question}”, after {} turn(s) of the conversation.", shared.turns.load(Ordering::Relaxed));
            for word in answer.split_inclusive(' ') {
                shared.live(kind::ASIDE_DELTA, json!({"id": id, "text": word}));
                tokio::time::sleep(Duration::from_millis(if question.contains("slow") { 150 } else { 5 })).await;
            }
            let data = if question.contains("fail") {
                json!({"id": id, "error": "mock failure requested by the question"})
            } else {
                json!({"id": id, "text": answer})
            };
            shared.persist(kind::ASIDE_DONE, data);
        });
        Ok(())
    }

    pub async fn set_model(&self, model: &str, _effort: Option<&str>, tier: Option<&str>) -> Result<(), String> {
        self.shared.long_context.store(tier == Some(LONG_CONTEXT), Ordering::SeqCst);
        self.shared.persist(kind::MODEL, json!({"model": model}));
        Ok(())
    }

    pub fn set_auto_approve(&self, auto: bool) {
        self.shared.auto_approve.store(auto, Ordering::SeqCst);
    }

    pub fn is_waiting(&self) -> bool {
        !self.shared.waiting.lock().unwrap().is_empty()
    }

    pub async fn permission(&self, request_id: &str, allow: bool, _by: &str) -> Result<(), String> {
        self.resolve(request_id, if allow { "allow" } else { "deny" })
    }

    pub async fn answer(&self, request_id: &str, answer: &str) -> Result<(), String> {
        self.resolve(request_id, answer)
    }

    fn resolve(&self, request_id: &str, value: &str) -> Result<(), String> {
        let waiter = self.shared.waiting.lock().unwrap().remove(request_id);
        waiter.ok_or_else(|| "that request is no longer pending".to_owned())?.send(value.to_owned()).ok();
        Ok(())
    }

    pub async fn close(&self) {
        let _ = self.abort().await;
    }
}

/// A message as the scripted agent reads it: it has no eyes, so the pictures
/// that came along are said in words.
fn with_pictures(text: &str, pictures: &[Picture]) -> String {
    if pictures.is_empty() {
        return text.to_owned();
    }
    let seen: Vec<String> = pictures.iter().map(|picture| format!("{}, {} bytes", picture.mime, picture.bytes.len())).collect();
    format!("{text} [with {} image{}: {}]", pictures.len(), if pictures.len() == 1 { "" } else { "s" }, seen.join("; ")).trim_start().to_owned()
}

/// A reply long enough to be interrupted.
const STORY: &str = "Once there was a shepherd who kept a hundred sheep on a green hill. Every morning she counted them one by one. \
One day a lamb was missing from the flock. She looked behind the old stone wall. She looked under the willow by the river. \
At last she heard a small voice from the barn. The lamb had found the bag of oats and eaten all of it. \
She carried it home and closed the gate. From that day on she counted the sheep twice. And the lamb never went looking for oats again.";

/// What a scripted orchestrator instruction asks for.
#[derive(Debug, PartialEq)]
enum Instruction {
    Tool(&'static str, Value),
    /// An automatic "[session update …]" message: just acknowledge it.
    Update(String),
    /// Say what instructions the session was opened with.
    Instructions,
    Unknown,
}

fn parse_instruction(prompt: &str) -> Instruction {
    let text = prompt.trim();
    let lower = text.to_lowercase();
    if lower.starts_with("[session update") {
        let first = text.lines().find(|l| l.starts_with("- ")).unwrap_or("- (no details)");
        return Instruction::Update(first.trim_start_matches("- ").to_owned());
    }
    if let Some(at) = lower.find("start:") {
        // A scripted orchestrator starts scripted sessions: no credits spent.
        let mut args = json!({"prompt": text[at + 6..].trim(), "agent": "mock"});
        // `in <project>`, `model <id>`, `effort <level>` and `context <tier>`
        // may precede `start:`, in any order.
        let mut words = text[..at].split_whitespace();
        while let Some(word) = words.next() {
            match (word.to_lowercase().as_str(), words.clone().next()) {
                ("in", Some(project)) => args["project"] = json!(project),
                ("model", Some(model)) => args["model"] = json!(model),
                ("effort", Some(effort)) => args["effort"] = json!(effort),
                ("context", Some(tier)) => args["context_tier"] = json!(tier),
                _ => continue,
            }
            words.next();
        }
        return Instruction::Tool("start_session", args);
    }
    if let Some(name) = lower.strip_prefix("use skill ") {
        return Instruction::Tool("use_skill", json!({"name": name.trim()}));
    }
    if lower.starts_with("diff ") {
        return Instruction::Tool("get_diff", json!({"session_id": text[5..].trim()}));
    }
    if lower.contains("show instructions") {
        return Instruction::Instructions;
    }
    if let Some(rest) = lower.strip_prefix("tell ")
        && let Some((session, _)) = rest.split_once(':')
    {
        let message = text[5 + session.len() + 1..].trim();
        return Instruction::Tool("send_to_session", json!({"session_id": text[5..5 + session.len()].trim(), "message": message}));
    }
    if let Some(rest) = lower.strip_prefix("approve ")
        && let Some((session, _)) = rest.split_once(':')
    {
        let request = text[8 + session.len() + 1..].trim();
        return Instruction::Tool("decide_permission", json!({"session_id": text[8..8 + session.len()].trim(), "request_id": request, "allow": true}));
    }
    // `answer <session>: <question id> <the answer>`
    if let Some(rest) = lower.strip_prefix("answer ")
        && let Some((session, _)) = rest.split_once(':')
    {
        let (request, answer) = text[7 + session.len() + 1..].trim().split_once(' ').unwrap_or_default();
        return Instruction::Tool("answer_question", json!({"session_id": text[7..7 + session.len()].trim(), "request_id": request, "answer": answer.trim()}));
    }
    if lower == "archive done" {
        return Instruction::Tool("archive_sessions", json!({"done": true}));
    }
    if lower.starts_with("archive ") {
        return Instruction::Tool("archive_sessions", json!({"session_ids": [text[8..].trim()]}));
    }
    if lower.starts_with("stop ") && !lower.starts_with("stop forwarding port ") {
        return Instruction::Tool("stop_session", json!({"session_id": text[5..].trim()}));
    }
    if lower.contains("list routines") {
        return Instruction::Tool("list_routines", json!({}));
    }
    if let Some(name) = lower.strip_prefix("remove routine ") {
        return Instruction::Tool("save_routine", json!({"name": name.trim(), "delete": true}));
    }
    // `routine <name> in <project>[, <project>…] [with <model>] at <minute hour day month weekday>: <prompt>`
    if lower.starts_with("routine ")
        && let Some((head, prompt)) = text[8..].split_once(':')
        && let Some((name, rest)) = head.split_once(" in ")
        && let Some((projects, schedule)) = rest.split_once(" at ")
    {
        let (projects, model) = projects.split_once(" with ").map_or((projects, None), |(projects, model)| (projects, Some(model.trim())));
        let projects: Vec<&str> = projects.split(',').map(str::trim).collect();
        let mut args = json!({"name": name.trim(), "projects": projects, "schedule": schedule.trim(), "prompt": prompt.trim()});
        if let Some(model) = model {
            args["model"] = model.into();
        }
        return Instruction::Tool("save_routine", args);
    }
    if lower.contains("list forwards") {
        return Instruction::Tool("list_forwards", json!({}));
    }
    // `forward port <port> of <worker> to <machine> [as <port there>]`
    if lower.starts_with("forward port ")
        && let Some((port, rest)) = text[13..].split_once(" of ")
        && let Some((worker, to)) = rest.split_once(" to ")
        && let Ok(port) = port.trim().parse::<u64>()
    {
        let mut args = json!({"worker": worker.trim(), "port": port, "to": to.trim()});
        if let Some((to, there)) = to.split_once(" as ")
            && let Ok(there) = there.trim().parse::<u64>()
        {
            args["to"] = json!(to.trim());
            args["local_port"] = json!(there);
        }
        return Instruction::Tool("forward_port", args);
    }
    if lower.starts_with("stop forwarding port ")
        && let Some((port, worker)) = text[21..].split_once(" of ")
        && let Ok(port) = port.trim().parse::<u64>()
    {
        return Instruction::Tool("forward_port", json!({"worker": worker.trim(), "port": port, "remove": true}));
    }
    if lower.contains("list workers") {
        return Instruction::Tool("list_workers", json!({}));
    }
    if lower.contains("list projects") {
        return Instruction::Tool("list_projects", json!({}));
    }
    if lower.contains("what needs me") {
        return Instruction::Tool("list_sessions", json!({"needs_user": true}));
    }
    if lower.contains("list sessions") {
        return Instruction::Tool("list_sessions", json!({}));
    }
    Instruction::Unknown
}

impl Shared {
    fn persist(&self, kind: &'static str, data: serde_json::Value) {
        let _ = self.sink.send(BackendEvent::Persist { kind, data });
    }

    fn live(&self, kind: &'static str, data: serde_json::Value) {
        let _ = self.sink.send(BackendEvent::Live { kind, data });
    }

    fn emit_state(&self, state: SessionState) {
        let _ = self.sink.send(BackendEvent::State(state, None));
    }

    fn next_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.counter.fetch_add(1, Ordering::Relaxed))
    }

    async fn wait_for(&self, id: &str, reason: &str) -> String {
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id.to_owned(), tx);
        let _ = self.sink.send(BackendEvent::State(SessionState::Waiting, Some(reason.to_owned())));
        let value = rx.await.unwrap_or_default();
        self.emit_state(SessionState::Running);
        value
    }

    async fn say(&self, text: &str, pace: Duration) {
        let id = self.next_id("msg");
        for word in text.split_inclusive(' ') {
            self.live(kind::ASSISTANT_DELTA, json!({"id": id, "text": word}));
            tokio::time::sleep(pace).await;
        }
        self.persist(kind::ASSISTANT, json!({"id": id, "text": text, "model": "mock-1"}));
    }

    async fn tool(&self, name: &str, command: &str, output: &str, ok: bool) {
        let id = self.next_id("call");
        self.persist(kind::TOOL_START, json!({"id": id, "name": name, "title": "Running command", "intent": command, "args": {"command": command}}));
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.live(kind::TOOL_DELTA, json!({"id": id, "text": output}));
        self.persist(kind::TOOL_END, json!({"id": id, "ok": ok, "output": output, "exit_code": if ok { 0 } else { 1 }}));
    }

    /// Think aloud, word by word. `stored` is the name the finished thought
    /// is kept under: the one it streamed with, another one (Copilot keeps a
    /// thought that comes with a message under the message's name), or none
    /// (a thought that is never kept).
    async fn think(&self, text: &str, pace: Duration, stored: Option<&str>) {
        let id = self.next_id("r");
        for word in text.split_inclusive(' ') {
            self.live(kind::REASONING_DELTA, json!({"id": id, "text": word}));
            tokio::time::sleep(pace).await;
        }
        if let Some(name) = stored {
            self.persist(kind::REASONING, json!({"id": if name.is_empty() { id.as_str() } else { name }, "text": text}));
        }
    }

    fn usage(&self, prompt: &str) {
        let words = prompt.split_whitespace().count() as u64;
        self.persist(
            kind::USAGE,
            json!({"model": "mock-1", "input": 4200 + words * 2, "output": 60 + words, "cache_read": 3800, "cache_write": 0, "reasoning": 20, "cost": 0.0, "duration_ms": 900}),
        );
    }

    /// Call one of the host's tools the way a real agent would, recording
    /// the call in the trace.
    async fn call_tool(&self, host: &Arc<dyn ToolHost>, session_id: &str, name: &str, args: Value) -> String {
        let id = self.next_id("call");
        self.persist(kind::TOOL_START, json!({"id": id, "name": name, "args": args}));
        let result = host.call(session_id.to_owned(), name.to_owned(), args).await;
        self.persist(kind::TOOL_END, json!({"id": id, "ok": result.ok, "output": result.text}));
        result.text
    }

    async fn orchestrate(&self, host: &Arc<dyn ToolHost>, session_id: &str, prompt: &str) -> Result<(), String> {
        let pace = Duration::from_millis(5);
        match parse_instruction(prompt) {
            Instruction::Tool(name, args) => {
                let result = self.call_tool(host, session_id, name, args).await;
                self.say(&result, pace).await;
            }
            Instruction::Update(line) => self.say(&format!("Update: {line}"), pace).await,
            Instruction::Instructions => self.say(&self.instructions, Duration::ZERO).await,
            Instruction::Unknown => {
                self.say("I am the scripted test orchestrator. Try: list workers, list sessions, archive <session>, archive done, [on <worker>] [in <dir>] start: <task>, tell <session>: <message>, answer <session>: <question id> <answer>, stop <session>, use skill <name>.", pace)
                    .await
            }
        }
        self.usage(prompt);
        Ok(())
    }

    async fn turn(&self, prompt: &str) -> Result<(), String> {
        let limit = if self.long_context.load(Ordering::SeqCst) { 1_000_000 } else { 128_000 };
        self.live(kind::CONTEXT, json!({"tokens": 4200 + prompt.len() as u64 * 3, "limit": limit}));
        if let Some((host, session_id)) = self.tools.as_ref() {
            return self.orchestrate(host, session_id, prompt).await;
        }
        let lower = prompt.to_lowercase();
        if lower == "show instructions" {
            self.say(&self.instructions, Duration::ZERO).await;
            return Ok(());
        }
        if let Some(command) = prompt.strip_prefix("run: ") {
            // For real, as an agent's own commands: with its environment.
            let mut shell = tokio::process::Command::new("sh");
            shell.args(["-c", command]).current_dir(&self.cwd).envs(self.secrets.iter().cloned()).stdin(std::process::Stdio::null());
            let output = shell.output().await.map_err(|e| e.to_string())?;
            self.tool("bash", command, &String::from_utf8_lossy(&output.stdout), output.status.success()).await;
            self.say("That ran.", Duration::ZERO).await;
            return Ok(());
        }
        let has = |word: &str| lower.contains(word);
        let pace = Duration::from_millis(if has("slow") { 400 } else { 15 });

        self.live(kind::INTENT, json!({"text": "Thinking"}));
        let reasoning = self.next_id("r");
        self.persist(kind::REASONING, json!({"id": reasoning, "text": format!("The user asked: {prompt:?}. I will look around, then answer.")}));
        self.tool("bash", "ls -la", "total 0\ndrwxr-xr-x  2 user user 40 .\n", true).await;

        if has("fail") {
            return Err("mock failure requested by the prompt".into());
        }
        if has("ponder") {
            // Thoughts between tool calls, streamed as a real agent does.
            let pace = Duration::from_millis(if has("deeply") { 150 } else { 15 });
            self.think("First I list what is there.", pace, Some("")).await;
            self.tool("bash", "ls src", "main.rs\n", true).await;
            self.think("Then I read the file that matters.", pace, Some("r-with-the-message")).await;
            self.tool("bash", "cat src/main.rs", "fn main() {}\n", true).await;
            self.think("A passing thought that is never kept.", pace, None).await;
            self.tool("bash", "cargo check", "", true).await;
        }
        if has("permission") && !self.auto_approve.load(Ordering::SeqCst) {
            let id = self.next_id("perm");
            self.persist(kind::PERMISSION, json!({"id": id, "kind": "shell", "title": "Run a shell command", "detail": "rm -rf build/"}));
            let decision = self.wait_for(&id, "permission").await;
            self.tool("bash", "rm -rf build/", if decision == "allow" { "" } else { "denied by user" }, decision == "allow").await;
        }
        if has("question") {
            let id = self.next_id("q");
            let choices = if has("long options") {
                json!([
                    "Keep the current behaviour and only fix the crash, which is the smallest change but leaves the confusing error message as it is",
                    "Rewrite the whole validation layer so that every field is checked in one place, which takes longer and touches many files",
                    "Something else"
                ])
            } else {
                json!(["Quick fix", "Proper refactor"])
            };
            self.persist(kind::QUESTION, json!({"id": id, "question": "Which approach do you prefer?", "choices": choices, "freeform": true}));
            let answer = self.wait_for(&id, "question").await;
            self.say(&format!("Going with: {answer}. "), pace).await;
        }
        if has("write") {
            let name = format!("mock-{}.txt", self.counter.load(Ordering::Relaxed));
            let path = std::path::Path::new(&self.cwd).join(&name);
            let ok = std::fs::write(&path, format!("written by the mock agent for: {prompt}\n")).is_ok();
            self.tool("write", &format!("create {name}"), if ok { "file created" } else { "could not write" }, ok).await;
        }
        if has("picture") {
            let (width, height) = if has("large") { (1200, 800) } else { (240, 160) };
            let picture = shepherd_protocol::enc::b64_std(&png(width, height));
            for _ in 0..if has("twice") { 2 } else { 1 } {
                let id = self.next_id("call");
                self.persist(kind::TOOL_START, json!({"id": id, "name": "view", "title": "View a picture", "args": {"path": "screenshot.png"}}));
                tokio::time::sleep(Duration::from_millis(50)).await;
                self.persist(
                    kind::TOOL_END,
                    json!({"id": id, "ok": true, "output": "Viewed image file successfully.", "images": [{"mime": "image/png", "data": picture}]}),
                );
            }
        }
        if has("marathon") {
            // A long run in no time: a thousand events, most of them steps
            // that print a lot, with something said now and then.
            for leg in 1..=40 {
                for step in 1..=12 {
                    let id = self.next_id("call");
                    self.persist(kind::TOOL_START, json!({"id": id, "name": "bash", "args": {"command": format!("make leg-{leg} step-{step}")}}));
                    let output = format!("leg {leg} step {step} begins\n{}leg {leg} step {step} ends\n", "a line of what it printed on the way\n".repeat(160));
                    self.persist(kind::TOOL_END, json!({"id": id, "ok": true, "output": output, "exit_code": 0}));
                }
                self.persist(kind::ASSISTANT, json!({"id": self.next_id("msg"), "text": format!("Leg {leg} of 40 is done."), "model": "mock-1"}));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        if has("story") {
            self.say(STORY, Duration::from_millis(if has("slow") { 120 } else { 15 })).await;
            let steering: Vec<String> = std::mem::take(&mut *self.steering.lock().unwrap());
            for note in steering {
                self.say(&format!("Understood, adjusting course: {note}. "), Duration::from_millis(15)).await;
            }
            self.usage(prompt);
            return Ok(());
        }
        if has("slow") {
            for step in 1..=20 {
                let steering: Vec<String> = std::mem::take(&mut *self.steering.lock().unwrap());
                for note in steering {
                    self.say(&format!("Understood, adjusting course: {note}. "), Duration::from_millis(15)).await;
                }
                self.live(kind::INTENT, json!({"text": format!("Working, step {step} of 20")}));
                self.tool("bash", &format!("sleep 1 # step {step}"), "", true).await;
                tokio::time::sleep(Duration::from_millis(850)).await;
            }
        }
        let reply = if has("parrot") {
            prompt.to_owned()
        } else if has("recall") {
            let said = memory().get(&self.native_id).map(|known| known.said.clone()).unwrap_or_default();
            let before = said.iter().rposition(|(_, text)| text == prompt).unwrap_or(said.len());
            let earlier: Vec<String> = said[..before].iter().map(|(_, text)| format!("“{text}”")).collect();
            if earlier.is_empty() { "Nothing was said before this.".to_owned() } else { format!("Before this you said: {}.", earlier.join(", ")) }
        } else {
            format!("Done. You said: {prompt}")
        };
        self.say(&reply, pace).await;
        self.usage(prompt);
        if has("invoice") {
            // Running totals, as agents report them: of this process.
            let turns = self.invoiced.fetch_add(1, Ordering::Relaxed) + 1;
            self.persist(kind::COST, invoice(turns));
        }
        Ok(())
    }
}

/// A picture to look at: a PNG of `width` by `height` pixels, a gradient
/// with a frame. It is not compressed (deflate's stored blocks), so a
/// larger one is megabytes — enough to travel in several parts.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((height * (1 + width * 3)) as usize);
    for y in 0..height {
        pixels.push(0); // no filter
        for x in 0..width {
            let edge = x < 4 || y < 4 || x >= width - 4 || y >= height - 4;
            let colour = if edge { [26, 86, 219] } else { [(x * 255 / width) as u8, (y * 255 / height) as u8, 160] };
            pixels.extend_from_slice(&colour);
        }
    }
    let mut data = vec![0x78, 0x01];
    let mut blocks = pixels.chunks(0xffff).peekable();
    while let Some(block) = blocks.next() {
        data.push(u8::from(blocks.peek().is_none()));
        data.extend_from_slice(&(block.len() as u16).to_le_bytes());
        data.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        data.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &pixels {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    data.extend_from_slice(&(b << 16 | a).to_be_bytes());

    let crc = |bytes: &[u8]| {
        !bytes.iter().fold(!0u32, |crc, byte| (0..8).fold(crc ^ u32::from(*byte), |crc, _| if crc & 1 == 1 { crc >> 1 ^ 0xedb8_8320 } else { crc >> 1 }))
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |name: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let named = [name.as_slice(), body].concat();
        out.extend_from_slice(&named);
        out.extend_from_slice(&crc(&named).to_be_bytes());
    };
    let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
    header.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 bits a channel, RGB
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &data);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_is_a_picture() {
        let small = png(240, 160);
        assert_eq!(shepherd_protocol::image::mime(&small), Some("image/png"));
        assert_eq!(&small[16..24], [0, 0, 0, 240, 0, 0, 0, 160]);
        // The checksum of the header chunk, as every PNG reader computes it.
        assert_eq!(&small[29..33], [0xbd, 0xb9, 0x76, 0x32].as_slice(), "{:x?}", &small[29..33]);
        assert!(png(1200, 800).len() > 4 * shepherd_protocol::image::PART);
    }

    #[tokio::test]
    async fn steering_a_session_at_rest_begins_a_turn() {
        let (sink, mut events) = mpsc::unbounded_channel();
        let options = MockOptions {
            session_id: "ses_m".into(),
            kind: SessionKind::Coding,
            cwd: "/".into(),
            auto_approve: true,
            long_context: false,
            tool_host: None,
            system_prompt: None,
            secrets: Vec::new(),
        };
        let session = MockSession::open(None, options, sink);
        for _ in 0..2 {
            session.send(None, "hello", Delivery::Steer, Vec::new()).await.unwrap();
            let ended = async { while !matches!(events.recv().await, Some(BackendEvent::State(SessionState::Idle, _))) {} };
            tokio::time::timeout(Duration::from_secs(10), ended).await.expect("the turn ends");
        }
    }

    #[tokio::test]
    async fn a_stop_ends_the_turn_that_was_asked_for_and_no_other() {
        let (sink, mut events) = mpsc::unbounded_channel();
        let options = MockOptions {
            session_id: "ses_m".into(),
            kind: SessionKind::Coding,
            cwd: "/".into(),
            auto_approve: true,
            long_context: false,
            tool_host: None,
            system_prompt: None,
            secrets: Vec::new(),
        };
        let session = MockSession::open(None, options, sink);
        // Nothing to stop: the next turn is not stopped for it.
        session.abort().await.unwrap();
        for (prompt, stop) in [("hello", false), ("slow work", true), ("hello", false)] {
            session.send(None, prompt, Delivery::Enqueue, Vec::new()).await.unwrap();
            if stop {
                // Before the turn has begun: nothing ran since it was asked for.
                session.abort().await.unwrap();
            }
            let stopped = async {
                let mut stopped = false;
                loop {
                    match events.recv().await.unwrap() {
                        BackendEvent::Persist { data, .. } if data["sub"] == "abort" => stopped = true,
                        BackendEvent::State(SessionState::Idle, _) => return stopped,
                        _ => {}
                    }
                }
            };
            assert_eq!(tokio::time::timeout(Duration::from_secs(10), stopped).await.expect("the turn ends"), stop, "{prompt}");
        }
    }

    #[test]
    fn orchestrator_instructions() {
        assert_eq!(parse_instruction("list workers please"), Instruction::Tool("list_workers", json!({})));
        assert_eq!(parse_instruction("archive done"), Instruction::Tool("archive_sessions", json!({"done": true})));
        assert_eq!(parse_instruction("archive Fix it"), Instruction::Tool("archive_sessions", json!({"session_ids": ["Fix it"]})));
        assert_eq!(parse_instruction("start: add tests"), Instruction::Tool("start_session", json!({"prompt": "add tests", "agent": "mock"})));
        assert_eq!(
            parse_instruction("In Webshop start: Fix the cart"),
            Instruction::Tool("start_session", json!({"prompt": "Fix the cart", "agent": "mock", "project": "Webshop"}))
        );
        assert_eq!(
            parse_instruction("answer Fix the cart: q3 Proper refactor"),
            Instruction::Tool("answer_question", json!({"session_id": "Fix the cart", "request_id": "q3", "answer": "Proper refactor"}))
        );
        assert_eq!(
            parse_instruction("tell Fix the cart: also add tests"),
            Instruction::Tool("send_to_session", json!({"session_id": "Fix the cart", "message": "also add tests"}))
        );
        assert_eq!(parse_instruction("stop Fix the cart"), Instruction::Tool("stop_session", json!({"session_id": "Fix the cart"})));
        assert_eq!(
            parse_instruction("in Webshop model mock-2 effort high start: Fix the cart"),
            Instruction::Tool("start_session", json!({"prompt": "Fix the cart", "agent": "mock", "project": "Webshop", "model": "mock-2", "effort": "high"}))
        );
        assert_eq!(parse_instruction("Use skill Review-Changes "), Instruction::Tool("use_skill", json!({"name": "review-changes"})));
        assert_eq!(parse_instruction("diff Fix the cart"), Instruction::Tool("get_diff", json!({"session_id": "Fix the cart"})));
        assert_eq!(parse_instruction("please show instructions"), Instruction::Instructions);
        assert_eq!(
            parse_instruction("approve Clean the build: perm3"),
            Instruction::Tool("decide_permission", json!({"session_id": "Clean the build", "request_id": "perm3", "allow": true}))
        );
        assert_eq!(
            parse_instruction("[session update — automatic]\n- \"Fix\" (ses_1) finished.\nTell the user."),
            Instruction::Update("\"Fix\" (ses_1) finished.".into())
        );
        assert_eq!(
            parse_instruction("routine Nightly in Webshop at 0 3 * * *: update the dependencies"),
            Instruction::Tool(
                "save_routine",
                json!({"name": "Nightly", "projects": ["Webshop"], "schedule": "0 3 * * *", "prompt": "update the dependencies"})
            )
        );
        assert_eq!(
            parse_instruction("routine Nightly in Webshop, API with mock-2 at 0 3 * * *: update"),
            Instruction::Tool(
                "save_routine",
                json!({"name": "Nightly", "projects": ["Webshop", "API"], "schedule": "0 3 * * *", "prompt": "update", "model": "mock-2"})
            )
        );
        assert_eq!(parse_instruction("remove routine Nightly"), Instruction::Tool("save_routine", json!({"name": "nightly", "delete": true})));
        assert_eq!(parse_instruction("list routines"), Instruction::Tool("list_routines", json!({})));
        assert_eq!(parse_instruction("list forwards"), Instruction::Tool("list_forwards", json!({})));
        assert_eq!(
            parse_instruction("forward port 5173 of Build box to Work laptop as 8080"),
            Instruction::Tool("forward_port", json!({"worker": "Build box", "port": 5173, "to": "Work laptop", "local_port": 8080}))
        );
        assert_eq!(
            parse_instruction("forward port 3000 of This server to laptop"),
            Instruction::Tool("forward_port", json!({"worker": "This server", "port": 3000, "to": "laptop"}))
        );
        assert_eq!(
            parse_instruction("stop forwarding port 3000 of This server"),
            Instruction::Tool("forward_port", json!({"worker": "This server", "port": 3000, "remove": true}))
        );
        assert_eq!(parse_instruction("hello"), Instruction::Unknown);
    }
}
