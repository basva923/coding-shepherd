//! REST API for the web UI. Everything here requires a signed-in user and a
//! same-origin request (enforced by the router's middleware).

use crate::app::app;
use crate::http::{Api, ApiError, body, param, to_json};
use crate::hub::{LOCAL_WORKER, NewSession};
use crate::store;
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use shepherd_protocol::{Delivery, DiffMode, PatchRequest, PermissionMode, SessionKind, SessionSpec, WorktreeSpec, now_ms};

/// Everything the UI needs to draw its first frame, in one round trip.
async fn bootstrap(_req: &mut Request) -> Api {
    let app = app();
    let owner = app.hub.db.read(store::owner).await.map_err(ApiError::internal)?;
    let settings = app.settings.get();
    Ok(json!({
        "user": owner,
        "defaults": {
            "shepherd_agent": settings.shepherd_agent,
            "session_agent": settings.session_agent,
            "shepherd_model": settings.shepherd_model,
            "shepherd_effort": settings.shepherd_effort,
            "shepherd_context_tier": settings.shepherd_context_tier,
            "session_model": settings.session_model,
            "session_effort": settings.session_effort,
            "session_context_tier": settings.session_context_tier,
        },
        "workers": app.hub.workers(),
        "projects": app.hub.projects(),
        "routines": app.routines.views(),
        "forwarding": app.forwards.snapshot(),
        "vault": app.vault.view(),
        "timezone": crate::routines::zone_name(),
        "sessions": app.hub.sessions(),
        "voice": app.voice.status(),
        "version": env!("CARGO_PKG_VERSION"),
        "public_url": app.config.public_url,
        "local_worker": LOCAL_WORKER,
        // Why nothing can be stored right now, when nothing can.
        "storage_error": app.hub.storage_failure(),
        "now": now_ms(),
    }))
}
crate::endpoint!(bootstrap_handler => bootstrap);

// ---- sessions -----------------------------------------------------------------

#[derive(Deserialize)]
struct CreateSession {
    #[serde(default)]
    kind: SessionKind,
    /// The project a coding session works in.
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    backend: String,
    model: Option<String>,
    effort: Option<String>,
    context_tier: Option<String>,
    #[serde(default)]
    permission_mode: PermissionMode,
    /// Isolate the session in its own git worktree.
    #[serde(default)]
    worktree: bool,
    branch: Option<String>,
    prompt: Option<String>,
    title: Option<String>,
    #[serde(default)]
    source: String,
    /// False when the caller already showed its user the model and effort
    /// and sends what they chose; otherwise the owner's defaults fill in
    /// whatever is left out.
    #[serde(default = "yes")]
    defaults: bool,
    /// Shepherd only: a new conversation, archiving the one that is open.
    /// Without it, asking for Shepherd answers with the open conversation.
    #[serde(default)]
    fresh: bool,
}

fn yes() -> bool {
    true
}

async fn create_session(req: &mut Request) -> Api {
    let input: CreateSession = body(req).await?;
    let source = if input.source == "voice" { "voice" } else { "user" }.to_owned();
    let worker_id = match input.kind {
        SessionKind::Orchestrator => LOCAL_WORKER.to_owned(),
        SessionKind::Coding if input.project_id.is_empty() => return Err(ApiError::bad("a coding session needs a project")),
        SessionKind::Coding => app().hub.project(&input.project_id).ok_or_else(|| ApiError::not_found("unknown project"))?.worker_id,
    };
    let backend = if input.backend.is_empty() { app().hub.default_backend(&worker_id, app().settings.get().agent(input.kind)) } else { input.backend };
    let mut new = match input.kind {
        SessionKind::Orchestrator => crate::orchestrator::new_orchestrator_session(
            &backend,
            crate::orchestrator::Choice { model: input.model, effort: input.effort, context_tier: input.context_tier },
            input.title,
            input.prompt,
            &source,
        )?,
        SessionKind::Coding => NewSession {
            project_id: Some(input.project_id),
            worker_id,
            spec: SessionSpec {
                kind: SessionKind::Coding,
                backend,
                // Where its project is: filled in by the hub.
                cwd: String::new(),
                model: input.model.filter(|m| !m.is_empty()),
                effort: input.effort.filter(|e| !e.is_empty()),
                context_tier: input.context_tier.filter(|t| !t.is_empty()),
                permission_mode: input.permission_mode,
                worktree: input.worktree.then(|| WorktreeSpec { branch: input.branch.filter(|b| !b.trim().is_empty()), base: None }),
                system_prompt: None,
                title: input.title.filter(|t| !t.trim().is_empty()),
                resume: None,
            },
            prompt: input.prompt.filter(|p| !p.trim().is_empty()),
            parent_id: None,
            source,
            fresh: false,
            routine_id: None,
        },
    };
    new.fresh = input.fresh;
    if input.defaults {
        let offered = app().hub.worker(&new.worker_id).and_then(|w| w.info.backends.into_iter().find(|b| b.name == new.spec.backend));
        app().settings.get().apply_defaults(&mut new.spec, offered.as_ref());
    }
    to_json(&app().hub.create_session(new)?)
}
crate::endpoint!(create_session_handler => create_session);

async fn list_sessions(_req: &mut Request) -> Api {
    Ok(json!({"sessions": app().hub.sessions()}))
}
crate::endpoint!(list_sessions_handler => list_sessions);

fn known_session(req: &Request) -> Result<String, ApiError> {
    let id = param(req, "id")?;
    if app().hub.session(&id).is_none() {
        return Err(ApiError::not_found("unknown session"));
    }
    Ok(id)
}

/// A page of the trace. `after=N` reads forward from N; `before=N` reads the
/// page that precedes N; with neither, the newest page is returned. With
/// `brief=true` the long texts of its steps are cut (see `brief.rs`).
async fn events(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let limit = req.query::<u32>("limit").unwrap_or(300).clamp(1, 2000);
    let hub = &app().hub;
    let events = match (req.query::<u64>("after"), req.query::<u64>("before")) {
        (Some(after), _) => hub.events_after(&id, after, limit).await,
        (None, before) => hub.events_before(&id, before.unwrap_or(u64::MAX >> 1), limit).await,
    }
    .map_err(ApiError::internal)?;
    let session = hub.session(&id);
    if req.query::<bool>("brief").unwrap_or(false) {
        return Ok(json!({"events": crate::brief::brief_all(&events), "session": session}));
    }
    Ok(json!({"events": events, "session": session}))
}
crate::endpoint!(events_handler => events);

#[derive(Deserialize)]
struct Message {
    text: String,
    #[serde(default)]
    mode: Delivery,
    #[serde(default)]
    source: String,
    /// Pictures that go with it: the ids `POST …/pictures` answered with.
    #[serde(default)]
    images: Vec<String>,
}

async fn send_message(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Message = body(req).await?;
    let source = if input.source == "voice" { "voice" } else { "user" };
    app().hub.send_pictured(&id, &input.text, input.mode, source, input.images)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(send_message_handler => send_message);

#[derive(Deserialize)]
struct Fork {
    /// The message to fork above: its place in the trace.
    seq: u64,
}

/// `POST /api/sessions/{id}/fork` — a new session that continues this one's
/// conversation from above one of its messages. Answers with that session.
/// (To change a message that was sent: fork above it, and send the fork
/// the message as it should have been.)
async fn fork(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Fork = body(req).await?;
    let session = app().hub.fork_session(&id, input.seq).await.map_err(|message| {
        if message.contains("offline") || message.contains("in time") || message.contains("disconnected") {
            ApiError::unavailable(message)
        } else {
            ApiError::bad(message)
        }
    })?;
    Ok(json!({"session": session}))
}
crate::endpoint!(fork_handler => fork);

#[derive(Deserialize)]
struct Shell {
    command: String,
}

/// `POST /api/sessions/{id}/shell` — run a command in the session's folder,
/// as the user: what a line starting with `!` does. Answers with the id of
/// its step in the trace; what it prints arrives there.
async fn shell(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Shell = body(req).await?;
    let step = app()
        .hub
        .shell(&id, &input.command)
        .map_err(|message| if message.contains("offline") { ApiError::unavailable(message) } else { ApiError::bad(message) })?;
    Ok(json!({"id": step}))
}
crate::endpoint!(shell_handler => shell);

/// `DELETE /api/sessions/{id}/shell/{shell}` — stop such a command, with
/// what it started.
async fn shell_stop(req: &mut Request) -> Api {
    let id = known_session(req)?;
    app().hub.shell_stop(&id, &param(req, "shell")?).map_err(ApiError::unavailable)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(shell_stop_handler => shell_stop);

#[derive(Deserialize)]
struct Command {
    name: String,
    #[serde(default)]
    input: String,
    #[serde(default)]
    source: String,
}

/// Run one of the agent's own slash commands.
async fn command(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Command = body(req).await?;
    let source = if input.source == "voice" { "voice" } else { "user" };
    app().hub.send_command(&id, &input.name, &input.input, source)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(command_handler => command);

/// The slash commands the session's agent offers.
async fn commands(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let commands = app().hub.commands(&id).await.map_err(ApiError::unavailable)?;
    Ok(json!({"commands": commands}))
}
crate::endpoint!(commands_handler => commands);

#[derive(Deserialize)]
struct Aside {
    question: String,
}

/// Ask a side question: answered from a copy of the conversation, so it
/// does not become part of what the agent remembers.
async fn aside(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Aside = body(req).await?;
    let aside = app().hub.aside(&id, &input.question).map_err(ApiError::unavailable)?;
    Ok(json!({"id": aside}))
}
crate::endpoint!(aside_handler => aside);

async fn abort(req: &mut Request) -> Api {
    app().hub.abort(&known_session(req)?)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(abort_handler => abort);

#[derive(Deserialize)]
struct Configure {
    model: Option<String>,
    effort: Option<String>,
    context_tier: Option<String>,
    permission_mode: Option<PermissionMode>,
}

async fn configure(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Configure = body(req).await?;
    app().hub.configure(&id, input.model, input.effort, input.context_tier, input.permission_mode)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(configure_handler => configure);

#[derive(Deserialize)]
struct Decision {
    request_id: String,
    allow: bool,
}

async fn permission(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Decision = body(req).await?;
    app().hub.decide_permission(&id, &input.request_id, input.allow, "user")?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(permission_handler => permission);

#[derive(Deserialize)]
struct Answer {
    request_id: String,
    answer: String,
}

async fn answer(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Answer = body(req).await?;
    app().hub.answer(&id, &input.request_id, &input.answer, "user")?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(answer_handler => answer);

#[derive(Deserialize)]
struct Patch {
    title: Option<String>,
    archived: Option<bool>,
}

async fn patch_session(req: &mut Request) -> Api {
    let id = known_session(req)?;
    let input: Patch = body(req).await?;
    if let Some(title) = input.title {
        app().hub.rename(&id, &title)?;
    }
    if let Some(archived) = input.archived {
        app().hub.set_archived(&id, archived)?;
    }
    to_json(&app().hub.session(&id))
}
crate::endpoint!(patch_session_handler => patch_session);

#[derive(Deserialize)]
struct Archive {
    /// The sessions to archive or restore; at most [`MAX_ARCHIVE`].
    #[serde(default)]
    ids: Vec<String>,
    /// Instead of `ids`: every coding session that is done.
    #[serde(default)]
    done: bool,
    #[serde(default = "yes")]
    archived: bool,
}

const MAX_ARCHIVE: usize = 1000;

/// `POST /api/sessions/archive` — archive or restore several sessions; busy
/// sessions are skipped. Answers with the ids that changed, so the UI can
/// offer to undo exactly that.
async fn archive_sessions(req: &mut Request) -> Api {
    let input: Archive = body(req).await?;
    if input.ids.len() > MAX_ARCHIVE {
        return Err(ApiError::bad(format!("at most {MAX_ARCHIVE} sessions at a time")));
    }
    let ids = if input.done { app().hub.done_sessions().into_iter().map(|s| s.id).collect() } else { input.ids };
    let changed = app().hub.archive_many(&ids, input.archived);
    Ok(json!({"ids": changed}))
}
crate::endpoint!(archive_sessions_handler => archive_sessions);

#[derive(Deserialize)]
struct Read {
    /// At most [`MAX_ARCHIVE`] sessions.
    ids: Vec<String>,
    /// False marks them unread again, to come back to.
    #[serde(default = "yes")]
    read: bool,
    /// How far a page showed the conversation: what arrived after that
    /// stays unread. Left out: all there is.
    upto: Option<u64>,
}

/// `POST /api/sessions/read` — record that the owner read these sessions
/// (a page does so for the conversation it shows), or mark them unread.
/// Answers with the sessions that changed, as they are now.
async fn read_sessions(req: &mut Request) -> Api {
    let input: Read = body(req).await?;
    if input.ids.len() > MAX_ARCHIVE {
        return Err(ApiError::bad(format!("at most {MAX_ARCHIVE} sessions at a time")));
    }
    Ok(json!({"sessions": app().hub.mark_read(&input.ids, input.read, input.upto)}))
}
crate::endpoint!(read_sessions_handler => read_sessions);

async fn delete_session(req: &mut Request) -> Api {
    let id = known_session(req)?;
    app().hub.delete_session(&id).await?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(delete_session_handler => delete_session);

/// `GET /api/sessions/{id}/diff?mode=&commit=&worktree=` — the files that
/// changed in the session's working copy, or in another worktree of its
/// repository: in all, or in one of the commits.
async fn diff(req: &mut Request) -> Api {
    let place = crate::files::Place::of(req)?;
    let mode = match req.query::<String>("mode").as_deref() {
        Some("session") => DiffMode::Session,
        Some("branch") => DiffMode::Branch,
        _ => DiffMode::Worktree,
    };
    // An offline worker is a temporary condition, not a bad request.
    to_json(&app().hub.diff(place.tree(), mode, req.query::<String>("commit").filter(|commit| !commit.is_empty())).await.map_err(crate::files::worker_error)?)
}
crate::endpoint!(diff_handler => diff);

#[derive(Deserialize)]
struct DiffPatches {
    /// `base_id` of the list the files are from.
    base: String,
    /// Its `commit`, when it is the diff of one.
    #[serde(default)]
    commit: Option<String>,
    files: Vec<PatchRequest>,
}

/// `POST /api/sessions/{id}/diff/patches?worktree=` — the changes in some of
/// the files of a diff: as many of them as fit one answer.
async fn diff_patches(req: &mut Request) -> Api {
    let place = crate::files::Place::of(req)?;
    let input: DiffPatches = body(req).await?;
    Ok(json!({"files": app().hub.diff_patches(place.tree(), &input.base, input.commit, input.files).await.map_err(crate::files::worker_error)?}))
}
crate::endpoint!(diff_patches_handler => diff_patches);

async fn search(req: &mut Request) -> Api {
    let query = req.query::<String>("q").unwrap_or_default();
    let session = req.query::<String>("session").filter(|s| !s.is_empty());
    let hits = app().hub.search(&query, session, 60).await.map_err(ApiError::internal)?;
    Ok(json!({"hits": hits}))
}
crate::endpoint!(search_handler => search);

// ---- projects ------------------------------------------------------------------

async fn list_projects(_req: &mut Request) -> Api {
    Ok(json!({"projects": app().hub.projects()}))
}
crate::endpoint!(list_projects_handler => list_projects);

#[derive(Deserialize)]
struct CreateProject {
    worker_id: String,
    /// The folder on that worker.
    dir: String,
    /// Its folder's name when left out.
    #[serde(default)]
    name: String,
}

/// Make a folder on a worker a project. A folder that is one already
/// answers with that project.
async fn create_project(req: &mut Request) -> Api {
    let input: CreateProject = body(req).await?;
    if app().hub.worker(&input.worker_id).is_none() {
        return Err(ApiError::not_found("unknown worker"));
    }
    to_json(&app().hub.create_project(&input.worker_id, &input.dir, &input.name).await?)
}
crate::endpoint!(create_project_handler => create_project);

fn known_project(req: &Request) -> Result<String, ApiError> {
    let id = param(req, "id")?;
    if app().hub.project(&id).is_none() {
        return Err(ApiError::not_found("unknown project"));
    }
    Ok(id)
}

async fn rename_project(req: &mut Request) -> Api {
    let id = known_project(req)?;
    let input: Rename = body(req).await?;
    to_json(&app().hub.rename_project(&id, &input.name)?)
}
crate::endpoint!(rename_project_handler => rename_project);

/// Remove a project; its sessions are archived, and the routines that ran
/// only there go with it. Nothing on the worker changes.
async fn remove_project(req: &mut Request) -> Api {
    let id = known_project(req)?;
    app().hub.remove_project(&id).await?;
    let _ = app().vault.reload().await;
    let routines = app().routines.project_removed(&id).await;
    Ok(json!({"ok": true, "routines_removed": routines}))
}
crate::endpoint!(remove_project_handler => remove_project);

// ---- workers -------------------------------------------------------------------

async fn list_workers(_req: &mut Request) -> Api {
    Ok(json!({"workers": app().hub.workers()}))
}
crate::endpoint!(list_workers_handler => list_workers);

#[derive(Deserialize)]
struct Enroll {
    #[serde(default)]
    name: String,
}

/// Create a one-time install command for a new worker.
async fn enroll(req: &mut Request) -> Api {
    let app = app();
    let input: Enroll = body(req).await?;
    let (code, expires_at) = app.hub.db.write(move |c| crate::install::create_enrollment(c, &input.name, "owner")).await.map_err(ApiError::internal)?;
    Ok(json!({
        "command": crate::install::command(&app.config.public_url, &code),
        "expires_at": expires_at,
        "targets": crate::install::available_targets(),
    }))
}
crate::endpoint!(enroll_handler => enroll);

// ---- join keys ------------------------------------------------------------------

async fn join_keys(_req: &mut Request) -> Api {
    let app = app();
    let keys = app.hub.db.read(store::join_key_list).await.map_err(ApiError::internal)?;
    Ok(json!({"keys": keys, "command": crate::install::join_command(&app.config.public_url), "targets": crate::install::available_targets()}))
}
crate::endpoint!(join_keys_handler => join_keys);

/// Create a reusable join key. The key itself is only in this answer.
async fn create_join_key(req: &mut Request) -> Api {
    let app = app();
    let input: Enroll = body(req).await?;
    let (id, key) = app.hub.db.write(move |c| crate::install::create_join_key(c, &input.name, "owner")).await.map_err(ApiError::internal)?;
    Ok(json!({"id": id, "key": key, "command": crate::install::join_command(&app.config.public_url)}))
}
crate::endpoint!(create_join_key_handler => create_join_key);

async fn revoke_join_key(req: &mut Request) -> Api {
    let id = param(req, "id")?;
    let revoked = app()
        .hub
        .db
        .write(move |c| {
            let revoked = store::join_key_revoke(c, &id)?;
            if revoked {
                store::audit(c, "owner", "join_key.revoked", &id)?;
            }
            Ok(revoked)
        })
        .await
        .map_err(ApiError::internal)?;
    if !revoked {
        return Err(ApiError::not_found("unknown join key"));
    }
    Ok(json!({"ok": true}))
}
crate::endpoint!(revoke_join_key_handler => revoke_join_key);

fn known_worker(req: &Request) -> Result<String, ApiError> {
    let id = param(req, "id")?;
    if app().hub.worker(&id).is_none() {
        return Err(ApiError::not_found("unknown worker"));
    }
    Ok(id)
}

#[derive(Deserialize)]
struct Rename {
    name: String,
}

async fn rename_worker(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let input: Rename = body(req).await?;
    if input.name.trim().is_empty() {
        return Err(ApiError::bad("the name is empty"));
    }
    app().hub.rename_worker(&id, &input.name).await?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(rename_worker_handler => rename_worker);

/// Remove a worker, and uninstall it from its machine: now when it is
/// connected (`uninstalling`), otherwise as soon as it connects again.
async fn remove_worker(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let hub = &app().hub;
    let uninstalling = hub.remove_worker(&id, true).await?;
    let _ = app().vault.reload().await;
    app().forwards.worker_removed(&id).await;
    app().terminals.worker_gone(&id);
    let detail = format!("{id}{}", if uninstalling { " (uninstalling)" } else { " (offline: uninstalls when it connects)" });
    hub.db.write_behind(move |c| store::audit(c, "owner", "worker.removed", &detail), |_| {});
    Ok(json!({"ok": true, "uninstalling": uninstalling}))
}
crate::endpoint!(remove_worker_handler => remove_worker);

async fn list_dir(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let path = req.query::<String>("path").unwrap_or_default();
    to_json(&app().hub.list_dir(&id, &path).await?)
}
crate::endpoint!(list_dir_handler => list_dir);

/// Names one of a worker's agents.
#[derive(Deserialize)]
struct Agent {
    backend: String,
}

/// Start signing an agent in on a worker. Answers with the code the owner
/// enters at the agent provider; the worker reports back when it is done.
async fn login(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let input: Agent = body(req).await?;
    let prompt = app().hub.login(&id, &input.backend).await.map_err(ApiError::unavailable)?;
    // The address comes from the worker and is opened by the owner: it has
    // to be a web page, and the UI shows which host it is on.
    if !prompt.verification_uri.starts_with("https://")
        || prompt.verification_uri.chars().any(|c| c.is_whitespace() || c.is_control())
        || prompt.user_code.len() > 40
    {
        return Err(ApiError::unavailable("the worker answered with a sign-in page that is not an https address"));
    }
    let detail = format!("{} on {id}", input.backend);
    app().hub.db.write_behind(move |c| store::audit(c, "owner", "agent.login_started", &detail), |_| {});
    to_json(&prompt)
}
crate::endpoint!(login_handler => login);

async fn login_cancel(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let backend = req.query::<String>("backend").unwrap_or_default();
    app().hub.login_cancel(&id, &backend).await.map_err(ApiError::unavailable)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(login_cancel_handler => login_cancel);

/// Have an agent's CLI on a worker update itself. Answers once that has
/// begun; the worker's description says when it is over.
async fn update_agent(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let input: Agent = body(req).await?;
    app().hub.update_agent(&id, &input.backend).await.map_err(ApiError::unavailable)?;
    let detail = format!("{} on {id}", input.backend);
    app().hub.db.write_behind(move |c| store::audit(c, "owner", "agent.update_started", &detail), |_| {});
    Ok(json!({"ok": true}))
}
crate::endpoint!(update_agent_handler => update_agent);

/// Ask a worker to re-detect its agents and models.
async fn refresh_worker(req: &mut Request) -> Api {
    let id = known_worker(req)?;
    let info: Value = app().hub.request(&id, shepherd_protocol::Request::Refresh, std::time::Duration::from_secs(45)).await.map_err(ApiError::unavailable)?;
    Ok(json!({"info": info}))
}
crate::endpoint!(refresh_worker_handler => refresh_worker);
