//! Routines: a prompt the owner keeps. With a schedule it starts a coding
//! session in a project by itself — every weekday at nine, every hour, every
//! first of the month. Without one it waits to be used: a slash and its name
//! puts the prompt in a message box, and "run now" starts a session with it.
//!
//! One kind of thing, not two. A prompt worth scheduling is worth typing
//! `/` for, and a prompt typed often enough gets a schedule; a second list
//! of "saved prompts" next to this one would hold the same texts twice.
//!
//! A routine is a row, and a run of it is an ordinary session that names
//! the routine: one in each of its projects, which are otherwise nothing to
//! each other. So there is no second kind of history: what a routine did is
//! the sessions it started, with their traces, and everything that works on
//! sessions (the lists, Shepherd, archiving) works on runs.
//!
//! Three rules keep a schedule from doing what nobody meant:
//!
//! - **One run at a time.** A routine does not start in a project while its
//!   previous run there is still at work; that run is skipped, and says so.
//! - **Not too often.** Every run is a session that costs something and
//!   stays in the lists, so a schedule that runs more often than every few
//!   minutes is refused when it is saved.
//! - **Late is not never, very late is.** The scheduler does not remember
//!   what it was about to do: a routine is due when a run of it lies between
//!   the last time it came up and now. A restart at the wrong moment
//!   therefore loses nothing — and a run the server was away for longer than
//!   a quarter of an hour is not made up for, because a night's worth of
//!   work starting at breakfast is a surprise, not a service.
//!
//! Schedules are in the owner's time zone (a setting), not the server's:
//! see [`crate::tz`].

use crate::app::app;
use crate::cron::{Schedule, local_time};
use crate::http::{Api, ApiError, body, param, to_json};
use crate::hub::{NewSession, check_choice, check_offered};
use crate::store::{self, RoutineRow, SessionRow};
use crate::tz::Zone;
use salvo::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use shepherd_protocol::{PermissionMode, SessionKind, SessionSpec, WorktreeSpec, enc, now_ms};
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Duration;
use tokio::sync::Notify;

/// One person's routines; beyond this something is generating them.
const MAX_ROUTINES: usize = 200;
const MAX_PROMPT: usize = 20_000;
/// A run is a session in every project of a routine, all at once.
const MAX_PROJECTS: usize = 50;
/// A run that is later than this is skipped.
const LATE: i64 = 15 * 60 * 1000;
/// The scheduler looks at the clock at least this often: the clock can
/// jump (a suspended machine, a corrected time), and a timer cannot tell.
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// The shortest time between two runs of a routine, unless the server is
/// told otherwise (`SHEPHERD_ROUTINE_MIN_MINUTES`).
const MIN_MINUTES: i64 = 5;

pub struct Routines {
    list: RwLock<HashMap<String, RoutineRow>>,
    /// Woken when a routine, or the time zone, changes.
    changed: Notify,
    /// The shortest time between two runs, in milliseconds.
    min_gap: i64,
}

/// A routine as the UI and Shepherd see it: with when it runs next, and
/// what to type to get its prompt.
#[derive(Serialize)]
pub struct RoutineView {
    #[serde(flatten)]
    pub row: RoutineRow,
    /// `None` when it is switched off, or has no schedule.
    pub next_run_at: Option<i64>,
    /// Its name as the word that is typed after a slash (see [`slash_name`]);
    /// empty when its name has no such word.
    pub slash: String,
}

/// Where what is typed after a routine's name goes in its prompt, as in the
/// agents' own command files. Such a prompt is filled in by a person, so it
/// cannot run by itself.
pub const ARGUMENTS: &str = "$ARGUMENTS";
/// The longest word a name is typed as.
const MAX_SLASH: usize = 48;

/// A routine's name as it is typed after a slash: one word of lower-case
/// letters, digits, `-` and `_` that starts with a letter. "Review PR" is
/// `review-pr`. Empty when nothing of the name can be typed that way. This
/// is the one place that decides it; the UI is told the result.
pub fn slash_name(name: &str) -> String {
    let mut word = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            word.push(c);
        } else if !word.is_empty() && !word.ends_with('-') {
            word.push('-');
        }
    }
    let word = word.trim_start_matches(|c: char| !c.is_ascii_lowercase());
    word.chars().take(MAX_SLASH).collect::<String>().trim_end_matches('-').to_owned()
}

/// What may be given when a routine is made or changed.
#[derive(Deserialize, Default)]
pub struct Change {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub schedule: Option<String>,
    /// The projects it runs in, instead of the ones it had.
    pub project_ids: Option<Vec<String>>,
    /// These four: empty for the owner's default.
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context_tier: Option<String>,
    pub worktree: Option<bool>,
    pub enabled: Option<bool>,
}

/// The run of `routine` that is due at `now`, if one is: the first one
/// since it last came up (or was made, changed or switched on), unless that
/// was too long ago.
fn due(routine: &RoutineRow, schedule: &Schedule, zone: &Zone, now: i64) -> Option<i64> {
    if !routine.enabled {
        return None;
    }
    let from = routine.since.max(routine.last_run_at.unwrap_or(0)).max(now - LATE);
    schedule.next_after(from, zone).filter(|run| *run <= now)
}

/// A choice, or none: the owner's default.
fn chosen(value: &str) -> Option<String> {
    Some(value.to_owned()).filter(|v| !v.is_empty())
}

/// Change what the runs of a routine work with. A model is an agent's, and
/// levels and windows are a model's: what belonged to the one before goes,
/// unless it is chosen anew. They are nothing without projects to run in.
fn choose(row: &mut RoutineRow, agent: Option<String>, model: Option<String>, effort: Option<String>, context_tier: Option<String>) {
    let tidy = |value: String| value.trim().to_owned();
    let (agent, model) = (agent.map(tidy), model.map(tidy));
    let other_agent = agent.as_ref().is_some_and(|a| *a != row.agent);
    let other_model = other_agent || model.as_ref().is_some_and(|m| *m != row.model);
    let kept = |before: &str, changed: bool| if changed { String::new() } else { before.to_owned() };
    row.model = model.unwrap_or_else(|| kept(&row.model, other_agent));
    row.effort = effort.map(tidy).unwrap_or_else(|| kept(&row.effort, other_model));
    row.context_tier = context_tier.map(tidy).unwrap_or_else(|| kept(&row.context_tier, other_model));
    row.agent = agent.unwrap_or_else(|| row.agent.clone());
    if row.project_ids.is_empty() {
        for value in [&mut row.agent, &mut row.model, &mut row.effort, &mut row.context_tier] {
            value.clear();
        }
    }
}

/// What the runs of a routine work with, for people; empty when all of it
/// is the owner's default.
fn works_with(row: &RoutineRow) -> String {
    let said = [("agent", &row.agent), ("model", &row.model), ("effort", &row.effort), ("context tier", &row.context_tier)];
    said.iter().filter(|(_, value)| !value.is_empty()).map(|(what, value)| format!(", {what} {value}")).collect()
}

/// What came of a run: a session in each project it started in, and why it
/// did not in the others.
#[derive(Serialize)]
pub struct Run {
    pub sessions: Vec<SessionRow>,
    pub missed: Vec<Missed>,
}

/// A project a routine did not start in.
#[derive(Serialize)]
pub struct Missed {
    pub project_id: String,
    pub project: String,
    pub reason: String,
}

/// Where a run did not start and why, to follow "not started" or "did not
/// start". Which project it was goes without saying when there is only one.
fn why_not(missed: &[Missed], projects: usize) -> String {
    match missed {
        [only] if projects == 1 => format!(": {}", only.reason),
        _ => missed.iter().map(|m| format!(" in {}: {}", m.project, m.reason)).collect::<Vec<_>>().join(";"),
    }
}

/// The start of a text that may be long.
fn clipped(text: &str) -> String {
    text.chars().take(300).collect()
}

/// A name on one line, without control characters.
fn plain_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(80).collect()
}

impl Routines {
    pub fn new(stored: Vec<RoutineRow>) -> Routines {
        let minutes =
            crate::setting("SHEPHERD_ROUTINE_MIN_MINUTES").and_then(|v| v.parse::<i64>().ok()).filter(|m| (1..=24 * 60).contains(m)).unwrap_or(MIN_MINUTES);
        Routines { list: RwLock::new(stored.into_iter().map(|r| (r.id.clone(), r)).collect()), changed: Notify::new(), min_gap: minutes * 60_000 }
    }

    /// The owner's time zone; UTC until one is chosen, and when the server
    /// has lost the data for the one that was.
    pub fn zone(&self) -> Zone {
        Zone::load(&app().settings.get().timezone).unwrap_or_else(|_| Zone::utc())
    }

    /// The time zone changed: every "next run" is another moment now.
    pub fn zone_changed(&self) {
        self.changed.notify_one();
        for view in self.views() {
            app().hub.announce(json!({"t": "routine", "routine": view}));
        }
    }

    fn view(&self, row: RoutineRow, zone: &Zone, now: i64) -> RoutineView {
        let scheduled = row.enabled && !row.schedule.is_empty();
        let next_run_at = scheduled.then(|| Schedule::parse(&row.schedule).ok()?.next_after(now, zone)).flatten();
        RoutineView { slash: slash_name(&row.name), row, next_run_at }
    }

    pub fn views(&self) -> Vec<RoutineView> {
        let (zone, now) = (self.zone(), now_ms());
        let mut list: Vec<RoutineRow> = self.list.read().unwrap().values().cloned().collect();
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.created_at.cmp(&b.created_at)));
        list.into_iter().map(|row| self.view(row, &zone, now)).collect()
    }

    pub fn get(&self, id: &str) -> Option<RoutineRow> {
        self.list.read().unwrap().get(id).cloned()
    }

    /// Find a routine by id or by name.
    pub fn resolve(&self, reference: &str) -> Option<RoutineRow> {
        let reference = reference.trim();
        let list = self.list.read().unwrap();
        list.get(reference).or_else(|| list.values().find(|r| r.name.eq_ignore_ascii_case(reference))).cloned()
    }

    /// Check a schedule: that it is one, that it ever runs, and that it
    /// does not run too often. Answers with its next runs.
    pub fn check_schedule(&self, text: &str, zone: &Zone, count: usize) -> Result<Vec<i64>, String> {
        if text.len() > 100 {
            return Err("that is too long to be a schedule".into());
        }
        let schedule = Schedule::parse(text)?;
        let now = now_ms();
        let gap = schedule.shortest_gap(now, zone).ok_or("this schedule never runs: it names a date that does not exist")?;
        if gap < self.min_gap {
            let every = self.min_gap / 60_000;
            return Err(format!(
                "this schedule runs more often than every {every} minute{}: every run is a session of its own, and that many is rarely what is wanted",
                if every == 1 { "" } else { "s" }
            ));
        }
        let mut runs = Vec::with_capacity(count);
        let mut at = now;
        while runs.len() < count
            && let Some(next) = schedule.next_after(at, zone)
        {
            runs.push(next);
            at = next;
        }
        Ok(runs)
    }

    /// Store a routine that was made or changed, and tell everyone.
    fn put(&self, row: RoutineRow) -> RoutineView {
        self.list.write().unwrap().insert(row.id.clone(), row.clone());
        let stored = row.clone();
        app().hub.db.write_behind(move |c| store::routine_upsert(c, &stored), |_| {});
        self.changed.notify_one();
        let view = self.view(row, &self.zone(), now_ms());
        app().hub.announce(json!({"t": "routine", "routine": view}));
        view
    }

    /// Make a routine (`id` empty) or change one. Everything is checked
    /// before anything is stored.
    pub fn save(&self, id: &str, change: Change) -> Result<RoutineView, String> {
        let now = now_ms();
        let existing = if id.is_empty() { None } else { Some(self.get(id).ok_or("unknown routine")?) };
        let mut row = existing.clone().unwrap_or_else(|| RoutineRow {
            id: enc::new_id("rtn"),
            name: String::new(),
            prompt: String::new(),
            schedule: String::new(),
            project_ids: Vec::new(),
            agent: String::new(),
            model: String::new(),
            effort: String::new(),
            context_tier: String::new(),
            worktree: false,
            enabled: true,
            created_at: now,
            since: now,
            last_run_at: None,
            last_result: None,
            last_session_id: None,
        });
        if let Some(prompt) = change.prompt {
            row.prompt = prompt.replace("\r\n", "\n").trim().to_owned();
        }
        if row.prompt.is_empty() {
            return Err("a routine needs a prompt: what the agent is asked to do".into());
        }
        if row.prompt.len() > MAX_PROMPT {
            return Err(format!("the prompt is longer than {} kB", MAX_PROMPT / 1000));
        }
        if let Some(name) = change.name {
            row.name = plain_name(&name);
        }
        if row.name.is_empty() {
            // Named after what it does, like a session.
            row.name = plain_name(row.prompt.lines().next().unwrap_or_default());
        }
        if let Some(schedule) = change.schedule {
            row.schedule = schedule.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        // Without a schedule it does not run by itself: it is used by hand.
        let scheduled = !row.schedule.is_empty();
        if scheduled && existing.as_ref().is_none_or(|before| before.schedule != row.schedule) {
            self.check_schedule(&row.schedule, &self.zone(), 0)?;
        }
        if let Some(projects) = change.project_ids {
            if projects.len() > MAX_PROJECTS {
                return Err(format!("a routine runs in at most {MAX_PROJECTS} projects"));
            }
            row.project_ids.clear();
            for id in projects {
                if app().hub.project(&id).is_none() {
                    return Err("unknown project".into());
                }
                if !row.project_ids.contains(&id) {
                    row.project_ids.push(id);
                }
            }
        }
        if scheduled && row.project_ids.is_empty() {
            return Err("a routine with a schedule needs a project to run in".into());
        }
        if scheduled && row.prompt.contains(ARGUMENTS) {
            return Err(format!(
                "this prompt has a place for what you type after its name ({ARGUMENTS}), so it cannot run by itself: take the schedule off, or that place out"
            ));
        }
        choose(&mut row, change.agent, change.model, change.effort, change.context_tier);
        check_choice([&chosen(&row.model), &chosen(&row.effort), &chosen(&row.context_tier)])?;
        check_choice([&chosen(&row.agent), &None, &None])?;
        // What cannot run is better said now than at three at night. Only of
        // what is changed: a routine whose model is gone can still be renamed,
        // or given another project.
        let work = |r: &RoutineRow| [&r.agent, &r.model, &r.effort, &r.context_tier].map(String::clone);
        let unchecked = |id: &String| existing.as_ref().is_none_or(|before| work(before) != work(&row) || !before.project_ids.contains(id));
        for project in row.project_ids.iter().filter(|id| unchecked(id)).filter_map(|id| app().hub.project(id)) {
            if app().hub.worker(&project.worker_id).is_some_and(|w| w.online) {
                let there = if row.project_ids.len() > 1 { format!("in {}: ", project.name) } else { String::new() };
                self.spec(&row, &project.worker_id).map_err(|reason| format!("{there}{reason}"))?;
            }
        }
        row.worktree = change.worktree.unwrap_or(row.worktree);
        row.enabled = change.enabled.unwrap_or(row.enabled);
        // A changed schedule, or a routine switched on again, counts from
        // now: what would have run in the meantime is not made up for.
        if existing.as_ref().is_some_and(|before| before.schedule != row.schedule || (row.enabled && !before.enabled)) {
            row.since = now;
        }
        {
            let list = self.list.read().unwrap();
            if existing.is_none() && list.len() >= MAX_ROUTINES {
                return Err(format!("there are {MAX_ROUTINES} routines already; remove one first"));
            }
            // A name says which routine is meant, also to Shepherd.
            if list.values().any(|other| other.id != row.id && other.name.eq_ignore_ascii_case(&row.name)) {
                return Err(format!("there is a routine called \"{}\" already", row.name));
            }
            // And so does what is typed after a slash.
            let slash = slash_name(&row.name);
            if let Some(other) = list.values().find(|other| other.id != row.id && !slash.is_empty() && slash_name(&other.name) == slash) {
                return Err(format!("\"{}\" is typed as /{slash} too; give this one a name that differs in more than capitals and punctuation", other.name));
            }
        }
        if existing.as_ref() == Some(&row) {
            return Ok(self.view(row, &self.zone(), now));
        }
        Ok(self.put(row))
    }

    pub async fn remove(&self, id: &str) -> Result<(), String> {
        self.list.write().unwrap().remove(id).ok_or("unknown routine")?;
        let owned = id.to_owned();
        app().hub.db.write(move |c| store::routine_delete(c, &owned)).await?;
        self.changed.notify_one();
        app().hub.announce(json!({"t": "routine_removed", "id": id}));
        Ok(())
    }

    /// A project is gone, and routines no longer run in it. One with a
    /// schedule and no other project has nowhere to run and goes with it; one
    /// without a schedule is a prompt that was kept, and stays. Returns how
    /// many were removed.
    pub async fn project_removed(&self, project_id: &str) -> usize {
        let there: Vec<RoutineRow> = self.list.read().unwrap().values().filter(|r| r.project_ids.iter().any(|id| id == project_id)).cloned().collect();
        let mut removed = 0;
        for mut routine in there {
            routine.project_ids.retain(|id| id != project_id);
            if routine.schedule.is_empty() || !routine.project_ids.is_empty() {
                choose(&mut routine, None, None, None, None);
                self.put(routine);
            } else if self.remove(&routine.id).await.is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// What a run of `routine` on this worker works with: what was chosen
    /// for it, and the owner's defaults for the rest. An error when the
    /// worker's agent does not offer what was chosen: nobody is there to see
    /// that something else, and maybe something dearer, ran instead.
    fn spec(&self, routine: &RoutineRow, worker_id: &str) -> Result<SessionSpec, String> {
        let app = app();
        let settings = app.settings.get();
        let backend = chosen(&routine.agent).unwrap_or_else(|| app.hub.default_backend(worker_id, settings.agent(SessionKind::Coding)));
        let mut spec = SessionSpec {
            kind: SessionKind::Coding,
            backend,
            // Where the project is: filled in by the hub.
            cwd: String::new(),
            model: chosen(&routine.model),
            effort: chosen(&routine.effort),
            context_tier: chosen(&routine.context_tier),
            // Nobody is there to approve: a routine works unattended.
            permission_mode: PermissionMode::Auto,
            worktree: routine.worktree.then(WorktreeSpec::default),
            system_prompt: None,
            // Runs are told apart by when they ran.
            title: Some(routine.name.clone()),
            resume: None,
        };
        let worker = app.hub.worker(worker_id);
        let offered = worker.as_ref().and_then(|w| w.info.backends.iter().find(|b| b.name == spec.backend));
        if let (Some(worker), None, false) = (&worker, offered, routine.agent.is_empty()) {
            return Err(format!("worker \"{}\" has no \"{}\" agent", worker.name, routine.agent));
        }
        settings.apply_defaults(&mut spec, offered);
        if let Some(offered) = offered {
            let asked = [&routine.model, &routine.effort, &routine.context_tier].map(|v| Some(v.as_str()).filter(|v| !v.is_empty()));
            check_offered(offered, asked[0], asked[1], asked[2], spec.model.as_deref())?;
        }
        Ok(spec)
    }

    /// Start a run: a session in each of the routine's projects, with its
    /// prompt. One project where it cannot start does not keep it from the
    /// others. An error when it can start nowhere, whatever the project.
    fn start(&self, routine: &RoutineRow) -> Result<Run, String> {
        if routine.project_ids.is_empty() {
            return Err("it has no project to run in: give it one, or use it from a message box".into());
        }
        if routine.prompt.contains(ARGUMENTS) {
            return Err(format!("its prompt has a place to fill in ({ARGUMENTS}): use it from a message box"));
        }
        let mut run = Run { sessions: Vec::new(), missed: Vec::new() };
        for id in &routine.project_ids {
            match self.start_in(routine, id) {
                Ok(session) => run.sessions.push(session),
                Err(reason) => {
                    let project = app().hub.project(id).map_or_else(|| "a removed project".into(), |p| p.name);
                    run.missed.push(Missed { project_id: id.clone(), project, reason });
                }
            }
        }
        Ok(run)
    }

    fn start_in(&self, routine: &RoutineRow, project_id: &str) -> Result<SessionRow, String> {
        let app = app();
        let project = app.hub.project(project_id).ok_or("its project was removed")?;
        if app.hub.routine_busy(&routine.id, project_id) {
            return Err("its previous run is still working".into());
        }
        app.hub.create_session(NewSession {
            spec: self.spec(routine, &project.worker_id)?,
            project_id: Some(project.id),
            worker_id: project.worker_id,
            prompt: Some(routine.prompt.clone()),
            parent_id: None,
            source: "routine".into(),
            fresh: false,
            routine_id: Some(routine.id.clone()),
        })
    }

    /// Run a routine and record what came of it. `scheduled`: because its
    /// time came, not because someone asked. An error, to follow "did not
    /// start", when it started in no project at all.
    pub fn run(&self, id: &str, scheduled: bool) -> Result<Run, String> {
        let routine = self.get(id).ok_or(": unknown routine")?;
        let projects = routine.project_ids.len();
        let (outcome, missed) = match self.start(&routine) {
            Ok(run) => {
                let missed = (!run.missed.is_empty()).then(|| why_not(&run.missed, projects));
                (if run.sessions.is_empty() { Err(why_not(&run.missed, projects)) } else { Ok(run) }, missed)
            }
            Err(reason) => (Err(format!(": {reason}")), Some(format!(": {reason}"))),
        };
        let recorded = {
            let mut list = self.list.write().unwrap();
            let Some(row) = list.get_mut(id) else { return outcome };
            // A run someone asked for that did not start changes nothing:
            // they are told why, right there.
            if scheduled || outcome.is_ok() {
                row.last_run_at = Some(now_ms());
                row.last_result = Some(missed.as_ref().map_or_else(|| "started".into(), |why| format!("not started{}", clipped(why))));
                if let Some(session) = outcome.as_ref().ok().and_then(|run| run.sessions.last()) {
                    row.last_session_id = Some(session.id.clone());
                }
            }
            row.clone()
        };
        if scheduled && let Some(why) = &missed {
            shepherd_protocol::warn!("routine \"{}\" did not start{why}", routine.name);
            app().hub.notice(None, "warn", &format!("The routine \"{}\" did not start{}.", routine.name, clipped(why)));
        }
        self.put(recorded);
        outcome
    }

    /// Run what is due, for as long as the server runs.
    pub fn watch(&'static self) {
        tokio::spawn(async move {
            loop {
                let (zone, now) = (self.zone(), now_ms());
                let routines: Vec<RoutineRow> = self.list.read().unwrap().values().filter(|r| r.enabled).cloned().collect();
                let mut next = now + LOOK_EVERY.as_millis() as i64;
                for routine in routines {
                    let Ok(schedule) = Schedule::parse(&routine.schedule) else { continue };
                    if due(&routine, &schedule, &zone, now).is_some() {
                        let _ = self.run(&routine.id, true);
                    }
                    if let Some(run) = schedule.next_after(now, &zone) {
                        next = next.min(run);
                    }
                }
                let wait = Duration::from_millis((next - now_ms()).clamp(50, LOOK_EVERY.as_millis() as i64) as u64);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.changed.notified() => {}
                }
            }
        });
    }

    /// The routines in a few lines, for Shepherd.
    pub fn describe(&self) -> String {
        let zone = self.zone();
        let lines: Vec<String> = self
            .views()
            .iter()
            .map(|view| {
                let r = &view.row;
                if r.schedule.is_empty() {
                    // Kept to be used by hand: there is nothing to say about when.
                    return format!("- \"{}\" — no schedule: the user uses it themselves", r.name);
                }
                let when = match view.next_run_at {
                    Some(next) => format!("next run {}", local_time(next, &zone)),
                    None => "switched off".into(),
                };
                let last = match (r.last_run_at, r.last_result.as_deref()) {
                    (Some(at), Some(result)) => format!("; last {} ({result})", local_time(at, &zone)),
                    _ => String::new(),
                };
                let (works_with, own) = (works_with(r), if r.worktree { ", own worktree" } else { "" });
                format!("- \"{}\" — {} in {}{works_with}{own}, {when}{last}", r.name, r.schedule, project_names(r))
            })
            .collect();
        if lines.is_empty() {
            return "There are no routines. A routine is a prompt the user keeps; with a schedule it starts a session in a project by itself. save_routine makes one.".into();
        }
        format!("Routines (times in {}):\n{}", zone_name(), lines.join("\n"))
    }
}

/// The projects a routine runs in, for people.
pub fn project_names(routine: &RoutineRow) -> String {
    let name = |id: &String| app().hub.project(id).map_or_else(|| "a removed project".into(), |p| p.name);
    routine.project_ids.iter().map(name).collect::<Vec<String>>().join(", ")
}

/// The name of the owner's time zone, for people.
pub fn zone_name() -> String {
    let name = app().settings.get().timezone;
    if name.is_empty() { "UTC".into() } else { name }
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

async fn list(_req: &mut Request) -> Api {
    Ok(json!({"routines": app().routines.views(), "timezone": zone_name()}))
}
crate::endpoint!(list_handler => list);

async fn create(req: &mut Request) -> Api {
    let change: Change = body(req).await?;
    let view = app().routines.save("", change)?;
    let detail = format!("{} ({})", view.row.name, view.row.schedule);
    app().hub.db.write_behind(move |c| store::audit(c, "owner", "routine.created", &detail), |_| {});
    to_json(&view)
}
crate::endpoint!(create_handler => create);

fn known(req: &Request) -> Result<String, ApiError> {
    let id = param(req, "id")?;
    if app().routines.get(&id).is_none() {
        return Err(ApiError::not_found("unknown routine"));
    }
    Ok(id)
}

async fn update(req: &mut Request) -> Api {
    let id = known(req)?;
    let change: Change = body(req).await?;
    to_json(&app().routines.save(&id, change)?)
}
crate::endpoint!(update_handler => update);

async fn remove(req: &mut Request) -> Api {
    let id = known(req)?;
    app().routines.remove(&id).await?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(remove_handler => remove);

/// `POST /api/routines/{id}/run` — run it now, whatever its schedule says.
/// Answers with the sessions it started, one in each project, and where it
/// did not start.
async fn run(req: &mut Request) -> Api {
    let id = known(req)?;
    let run = app().routines.run(&id, false).map_err(|why| ApiError::unavailable(format!("the routine did not start{why}")))?;
    to_json(&run)
}
crate::endpoint!(run_handler => run);

#[derive(Deserialize)]
struct Preview {
    schedule: String,
}

/// `POST /api/routines/preview` — whether a schedule is one, and when it
/// would run: the answer to "did I write that right?".
async fn preview(req: &mut Request) -> Api {
    let input: Preview = body(req).await?;
    let routines = &app().routines;
    let next = routines.check_schedule(&input.schedule, &routines.zone(), 3)?;
    Ok(json!({"next": next, "timezone": zone_name()}))
}
crate::endpoint!(preview_handler => preview);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tz::days_from_civil;

    fn at(day: u32, hour: i64, minute: i64) -> i64 {
        (days_from_civil(2026, 12, day) * 86_400 + hour * 3600 + minute * 60) * 1000
    }

    fn routine(since: i64, last_run_at: Option<i64>) -> RoutineRow {
        RoutineRow {
            id: "rtn_1".into(),
            name: "Nightly".into(),
            prompt: "Update the dependencies".into(),
            schedule: "0 9 * * *".into(),
            project_ids: vec!["prj_1".into()],
            agent: String::new(),
            model: String::new(),
            effort: String::new(),
            context_tier: String::new(),
            worktree: false,
            enabled: true,
            created_at: since,
            since,
            last_run_at,
            last_result: None,
            last_session_id: None,
        }
    }

    #[test]
    fn a_routine_is_due_when_a_run_lies_behind_it() {
        let (schedule, zone) = (Schedule::parse("0 9 * * *").unwrap(), Zone::utc());
        let made = at(1, 8, 0);
        let fresh = routine(made, None);
        assert_eq!(due(&fresh, &schedule, &zone, at(1, 8, 59)), None, "not yet");
        assert_eq!(due(&fresh, &schedule, &zone, at(1, 9, 0)), Some(at(1, 9, 0)));
        assert_eq!(due(&fresh, &schedule, &zone, at(1, 9, 10)), Some(at(1, 9, 0)), "a restart at nine loses nothing");
        assert_eq!(due(&fresh, &schedule, &zone, at(1, 9, 16)), None, "but a morning away does");
        // Once it came up, it is not due again until the next time.
        let ran = routine(made, Some(at(1, 9, 0)));
        assert_eq!(due(&ran, &schedule, &zone, at(1, 9, 1)), None);
        assert_eq!(due(&ran, &schedule, &zone, at(2, 9, 0)), Some(at(2, 9, 0)));
        // Made, changed or switched on after nine: today's run is not made up for.
        let late = routine(at(1, 9, 5), None);
        assert_eq!(due(&late, &schedule, &zone, at(1, 9, 6)), None);
        // Switched off: never.
        let off = RoutineRow { enabled: false, ..routine(made, None) };
        assert_eq!(due(&off, &schedule, &zone, at(1, 9, 0)), None);
        // Several runs behind (a frequent schedule): one run, not one each.
        let frequent = Schedule::parse("*/5 * * * *").unwrap();
        let behind = routine(made, Some(at(1, 9, 0)));
        assert_eq!(due(&behind, &frequent, &zone, at(1, 9, 12)), Some(at(1, 9, 5)));
        let caught_up = routine(made, Some(at(1, 9, 12)));
        assert_eq!(due(&caught_up, &frequent, &zone, at(1, 9, 13)), None);
    }

    #[test]
    fn a_name_is_typed_after_a_slash_as_one_word() {
        for (name, typed) in [
            ("Review PR", "review-pr"),
            ("review-pr", "review-pr"),
            ("  Nightly: update the dependencies!  ", "nightly-update-the-dependencies"),
            ("fix_it 2", "fix_it-2"),
            ("2nd pass", "nd-pass"),
            ("Étude in C", "tude-in-c"),
            ("日本語", ""),
            ("---", ""),
            ("42", ""),
        ] {
            assert_eq!(slash_name(name), typed, "{name}");
        }
        let long = slash_name(&"word ".repeat(30));
        assert!(long.len() <= MAX_SLASH && !long.ends_with('-') && long.starts_with("word-word"), "{long}");
        // What the page takes for a command is what this makes: a letter, then letters, digits, - and _.
        assert!(long.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));
    }

    #[test]
    fn what_a_routine_works_with_goes_together() {
        let mut row = routine(0, None);
        let now = |r: &RoutineRow| [&r.agent, &r.model, &r.effort, &r.context_tier].map(|v| v.clone()).join("/");
        let some = |v: &str| Some(v.to_owned());
        assert_eq!(works_with(&row), "");
        choose(&mut row, some("claude"), some(" large "), some("high"), some("long_context"));
        assert_eq!(now(&row), "claude/large/high/long_context");
        assert_eq!(works_with(&row), ", agent claude, model large, effort high, context tier long_context");
        // What is not mentioned, or is the same, changes nothing.
        choose(&mut row, None, some("large"), None, None);
        assert_eq!(now(&row), "claude/large/high/long_context");
        choose(&mut row, None, None, some("low"), None);
        assert_eq!(now(&row), "claude/large/low/long_context");
        // Another model has its own levels and windows, another agent its own models.
        choose(&mut row, None, some("small"), None, some("default"));
        assert_eq!(now(&row), "claude/small//default");
        choose(&mut row, some("copilot"), None, None, None);
        assert_eq!(now(&row), "copilot///");
        // Without projects nothing runs.
        choose(&mut row, None, some("large"), None, None);
        row.project_ids.clear();
        choose(&mut row, None, None, None, None);
        assert_eq!(now(&row), "///");
    }

    #[test]
    fn a_run_says_where_it_did_not_start() {
        let missed = |project: &str, reason: &str| Missed { project_id: "prj".into(), project: project.into(), reason: reason.into() };
        assert_eq!(why_not(&[missed("Shop", "it is busy")], 1), ": it is busy", "there is one project: no need to name it");
        assert_eq!(why_not(&[missed("Shop", "it is busy")], 2), " in Shop: it is busy");
        assert_eq!(why_not(&[missed("Shop", "it is busy"), missed("API", "offline")], 3), " in Shop: it is busy; in API: offline");
    }

    #[test]
    fn a_name_is_one_plain_line() {
        assert_eq!(plain_name("  Nightly\n\tupdate\u{1b}[31m "), "Nightly update[31m");
        assert_eq!(plain_name(&"x".repeat(200)).len(), 80);
    }
}
