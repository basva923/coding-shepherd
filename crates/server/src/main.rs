//! `shepherd` — the Coding Shepherd server.

mod api;
mod app;
mod assets;
mod auth;
mod brief;
mod cbor;
mod cron;
mod db;
mod files;
mod forward;
mod guard;
mod http;
mod hub;
mod images;
mod install;
mod live;
mod orchestrator;
mod routines;
mod settings;
mod skills;
mod spend;
mod store;
mod terminal;
mod tz;
mod update;
mod vault;
mod voice;
mod webauthn;
mod ws;

use app::{App, Config, app};
use salvo::http::StatusCode;
use salvo::prelude::*;
use shepherd_protocol::sign::Identity;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

const USAGE: &str = "\
shepherd — Coding Shepherd

USAGE
  shepherd [serve] [options]     Run the server
  shepherd token [options]       Print a new registration token (valid 15 minutes),
                             to add a passkey on a new device or after losing one
  shepherd enroll [options]      Print a one-time command that adds a machine as a
                             worker (valid 15 minutes)
  shepherd join-key [options]    Print a new reusable join key, for machines that
                             come and go such as dev containers
  shepherd update [--check]      Install the newest release (--check only looks);
                             --from <dir> installs release files from a directory
  shepherd version

OPTIONS
  --listen <addr:port>       Address to listen on            [default 127.0.0.1:7700]
  --public-url <url>         Address people and workers use to reach the server.
                             Passkeys are bound to its host name, so set it before
                             you register and do not change it afterwards.
                                                             [default http://localhost:<port>]
  --data-dir <path>          Database, keys and voice models [default ~/.local/share/coding-shepherd]
  --mock                     Also offer a scripted test agent that spends no credits
  --name <name>              (enroll, join-key) Name for the new worker or key

ENVIRONMENT
  SHEPHERD_LISTEN, SHEPHERD_PUBLIC_URL, SHEPHERD_DATA_DIR, SHEPHERD_MOCK=1   same as the options
  SHEPHERD_LOG               error | warn | info (default) | debug
  SHEPHERD_WEB_DIR           serve the web UI from this directory instead of the built-in copy
  SHEPHERD_UPDATE_URL        release feed to update from, or `off` to never check
  SHEPHERD_ROUTINE_MIN_MINUTES
                             shortest time between two runs of a routine [default 5]
  HTTPS_PROXY, HTTP_PROXY, NO_PROXY
                             proxy for the server's own connections (updates, voice
                             models) and for the agents of its built-in worker.
                             Settings in the web UI take precedence
  COPILOT_GITHUB_TOKEN       a token for the GitHub Copilot CLI, instead of signing in
  CLAUDE_CODE_OAUTH_TOKEN    a token for Claude Code (`claude setup-token`), instead of
                             signing in with `claude auth login`; or ANTHROPIC_API_KEY

FILES
  ~/.config/coding-shepherd/shepherd.env
                             KEY=VALUE lines with the settings above, used when neither
                             the option nor the environment variable is given. The
                             installer writes it, so `shepherd token` and `shepherd enroll` use
                             the same settings as the service.

Passkeys need HTTPS unless you use http://localhost. To reach the server from
other devices, put it behind a TLS-terminating reverse proxy (Caddy, nginx,
Tailscale Serve, Cloudflare Tunnel) and pass that address as --public-url.
";

fn parse_args(raw: &[String]) -> Result<(String, HashMap<String, String>), String> {
    let mut command = "serve".to_owned();
    let mut options = HashMap::new();
    let mut iter = raw.iter().peekable();
    if let Some(first) = iter.peek()
        && !first.starts_with('-')
    {
        command = iter.next().unwrap().clone();
    }
    while let Some(arg) = iter.next() {
        let Some(name) = arg.strip_prefix("--") else { return Err(format!("unexpected argument {arg:?}")) };
        if let Some((name, value)) = name.split_once('=') {
            options.insert(name.to_owned(), value.to_owned());
        } else if matches!(name, "mock" | "help" | "check") {
            options.insert(name.to_owned(), "1".to_owned());
        } else {
            let value = iter.next().ok_or_else(|| format!("--{name} needs a value"))?;
            options.insert(name.to_owned(), value.clone());
        }
    }
    Ok((command, options))
}

/// Settings from `$XDG_CONFIG_HOME/coding-shepherd/shepherd.env`, if present.
fn config_file() -> &'static HashMap<String, String> {
    static CONFIG: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        let config = std::env::var("XDG_CONFIG_HOME").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        std::fs::read_to_string(config.join("coding-shepherd/shepherd.env"))
            .map(|text| shepherd_protocol::parse_env_file(&text).into_iter().collect())
            .unwrap_or_default()
    })
}

/// A setting from the environment, else from the config file.
pub fn setting(env: &str) -> Option<String> {
    std::env::var(env).ok().filter(|v| !v.is_empty()).or_else(|| config_file().get(env).cloned().filter(|v| !v.is_empty()))
}

/// An option from the command line, else the environment, else the config file.
fn option(options: &HashMap<String, String>, name: &str, env: &str) -> Option<String> {
    options.get(name).cloned().filter(|v| !v.is_empty()).or_else(|| setting(env))
}

fn listen_addr(options: &HashMap<String, String>) -> Result<std::net::SocketAddr, String> {
    option(options, "listen", "SHEPHERD_LISTEN").unwrap_or_else(|| "127.0.0.1:7700".into()).parse().map_err(|e| format!("invalid --listen address: {e}"))
}

/// The public URL; without one, the server is reached on localhost.
fn public_url(options: &HashMap<String, String>, listen: std::net::SocketAddr) -> String {
    option(options, "public-url", "SHEPHERD_PUBLIC_URL").unwrap_or_else(|| format!("http://localhost:{}", listen.port())).trim_end_matches('/').to_owned()
}

fn data_dir(options: &HashMap<String, String>) -> Result<PathBuf, String> {
    let dir = option(options, "data-dir", "SHEPHERD_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        std::env::var("XDG_DATA_HOME").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".local/share")).join("coding-shepherd")
    });
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    // Keys and transcripts live here: owner only.
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    dir.canonicalize().map_err(|e| e.to_string())
}

/// Headers that harden every response, API and UI alike.
#[handler]
async fn security_headers(res: &mut Response) {
    // Served over HTTPS: tell browsers never to fall back to plain HTTP.
    if app().config.is_https() {
        let _ = res.add_header("strict-transport-security", "max-age=31536000", true);
    }
    let headers = [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        ("permissions-policy", "microphone=(self), camera=(), geolocation=()"),
        (
            "content-security-policy",
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; \
             connect-src 'self'; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    ];
    for (name, value) in headers {
        let _ = res.add_header(name, value, true);
    }
}

#[handler]
async fn api_not_found(res: &mut Response) {
    http::finish(res, Err(http::ApiError { status: StatusCode::NOT_FOUND, message: "no such endpoint".into() }));
}

/// While the database cannot be written, what would change something is
/// refused, with the reason: it is not answered as if it had happened. What
/// only stops something (a turn, a command, the reading) needs no storage
/// and goes through — it may be the very thing that is filling the disk. So
/// does a terminal that is open: it is where room is made.
#[handler]
async fn require_storage(req: &mut Request, res: &mut Response, ctrl: &mut FlowCtrl) {
    use salvo::http::Method;
    let method = req.method();
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return;
    }
    let path = req.uri().path();
    let stops = ["/abort", "/interrupt", "/watch"].iter().any(|end| path.ends_with(end))
        || (*method == Method::DELETE && (path.contains("/shell/") || path.contains("/voice/live/")))
        || path == "/api/vault/lock"
        || path.starts_with("/api/terminals/");
    if stops {
        return;
    }
    if let Some(reason) = app().hub.storage_failure() {
        http::finish(res, Err(http::ApiError { status: StatusCode::INSUFFICIENT_STORAGE, message: reason }));
        ctrl.skip_rest();
    }
}

fn router() -> Router {
    let private = Router::new()
        .hoop(auth::require_login)
        .hoop(require_storage)
        .push(Router::with_path("bootstrap").get(api::bootstrap_handler))
        .push(Router::with_path("live").get(live::stream_handler))
        .push(Router::with_path("live/{stream}/watch").post(live::watch_handler))
        .push(Router::with_path("sessions").get(api::list_sessions_handler).post(api::create_session_handler))
        .push(Router::with_path("sessions/archive").post(api::archive_sessions_handler))
        .push(Router::with_path("sessions/read").post(api::read_sessions_handler))
        .push(
            Router::with_path("sessions/{id}")
                .patch(api::patch_session_handler)
                .delete(api::delete_session_handler)
                .push(Router::with_path("events").get(api::events_handler))
                .push(Router::with_path("messages").post(api::send_message_handler))
                .push(Router::with_path("pictures").post(images::upload_handler))
                .push(Router::with_path("fork").post(api::fork_handler))
                .push(Router::with_path("shell").post(api::shell_handler))
                .push(Router::with_path("shell/{shell}").delete(api::shell_stop_handler))
                .push(Router::with_path("commands").get(api::commands_handler))
                .push(Router::with_path("command").post(api::command_handler))
                .push(Router::with_path("aside").post(api::aside_handler))
                .push(Router::with_path("files").get(files::list_handler).delete(files::delete_handler))
                .push(Router::with_path("files/text").get(files::read_text_handler).put(files::write_text_handler))
                .push(Router::with_path("files/raw").get(files::download_handler).post(files::upload_handler))
                .push(Router::with_path("files/folder").post(files::mkdir_handler))
                .push(Router::with_path("files/move").post(files::rename_handler))
                .push(Router::with_path("files/copy").post(files::copy_handler))
                .push(Router::with_path("terminal").get(terminal::find_handler).post(terminal::open_handler))
                .push(Router::with_path("abort").post(api::abort_handler))
                .push(Router::with_path("config").post(api::configure_handler))
                .push(Router::with_path("permission").post(api::permission_handler))
                .push(Router::with_path("answer").post(api::answer_handler))
                .push(Router::with_path("worktrees").get(files::worktrees_handler))
                .push(Router::with_path("diff").get(api::diff_handler))
                .push(Router::with_path("diff/patches").post(api::diff_patches_handler))
                .push(Router::with_path("diff/blob").get(files::diff_blob_handler))
                .push(Router::with_path("images/{image}").get(images::handler)),
        )
        .push(
            Router::with_path("terminals/{terminal}")
                .delete(terminal::close_handler)
                .push(Router::with_path("output").get(terminal::output_handler))
                .push(Router::with_path("input").post(terminal::input_handler))
                .push(Router::with_path("size").post(terminal::size_handler)),
        )
        .push(Router::with_path("search").get(api::search_handler))
        .push(Router::with_path("spend").get(spend::read_handler))
        .push(Router::with_path("settings").get(settings::read_handler).put(settings::write_handler))
        .push(Router::with_path("skills").get(skills::list_handler))
        .push(Router::with_path("skills/{name}").put(skills::save_handler).delete(skills::remove_handler))
        .push(Router::with_path("projects").get(api::list_projects_handler).post(api::create_project_handler))
        .push(Router::with_path("projects/{id}").patch(api::rename_project_handler).delete(api::remove_project_handler))
        .push(Router::with_path("routines").get(routines::list_handler).post(routines::create_handler))
        .push(Router::with_path("routines/preview").post(routines::preview_handler))
        .push(Router::with_path("routines/{id}").patch(routines::update_handler).delete(routines::remove_handler))
        .push(Router::with_path("routines/{id}/run").post(routines::run_handler))
        .push(Router::with_path("workers").get(api::list_workers_handler))
        .push(Router::with_path("workers/enroll").post(api::enroll_handler))
        .push(Router::with_path("join-keys").get(api::join_keys_handler).post(api::create_join_key_handler))
        .push(Router::with_path("join-keys/{id}").delete(api::revoke_join_key_handler))
        .push(Router::with_path("forwards").get(forward::list_handler).post(forward::create_handler))
        .push(Router::with_path("forwards/{id}").delete(forward::remove_handler))
        .push(Router::with_path("forwarders").post(forward::add_forwarder_handler))
        .push(Router::with_path("forwarders/{id}").delete(forward::remove_forwarder_handler))
        .push(Router::with_path("vault").post(vault::create_handler).patch(vault::change_handler).delete(vault::destroy_handler))
        .push(Router::with_path("vault/unlock").post(vault::unlock_handler))
        .push(Router::with_path("vault/lock").post(vault::lock_handler))
        .push(Router::with_path("vault/passkeys").post(vault::add_passkey_handler))
        .push(Router::with_path("vault/recovery").post(vault::renew_recovery_handler))
        .push(Router::with_path("vault/import").post(vault::import_handler))
        .push(Router::with_path("vault/secrets").post(vault::add_handler))
        .push(
            Router::with_path("vault/secrets/{id}")
                .patch(vault::edit_handler)
                .delete(vault::remove_handler)
                .push(Router::with_path("value").post(vault::read_handler)),
        )
        .push(Router::with_path("update").get(update::status_handler))
        .push(Router::with_path("update/check").post(update::check_handler))
        .push(Router::with_path("update/install").post(update::install_handler))
        .push(
            Router::with_path("workers/{id}")
                .patch(api::rename_worker_handler)
                .delete(api::remove_worker_handler)
                .push(Router::with_path("dirs").get(api::list_dir_handler))
                .push(Router::with_path("login").post(api::login_handler).delete(api::login_cancel_handler))
                .push(Router::with_path("update-agent").post(api::update_agent_handler))
                .push(Router::with_path("refresh").post(api::refresh_worker_handler)),
        )
        .push(Router::with_path("auth/passkeys").get(auth::passkeys_handler))
        .push(Router::with_path("auth/passkeys/start").post(auth::passkey_add_start_handler))
        .push(Router::with_path("auth/passkeys/finish").post(auth::passkey_add_finish_handler))
        .push(Router::with_path("auth/passkeys/{id}").delete(auth::passkey_delete_handler))
        .push(Router::with_path("auth/logout-others").post(auth::logout_others_handler))
        .push(Router::with_path("audit").get(auth::audit_handler))
        .push(Router::with_path("voice/status").get(voice::status_handler))
        .push(Router::with_path("voice/enable").post(voice::enable_handler))
        .push(Router::with_path("voice/stt").post(voice::stt_handler))
        .push(Router::with_path("voice/tts").post(voice::tts_handler))
        .push(Router::with_path("voice/live").post(voice::live::open_handler))
        .push(
            Router::with_path("voice/live/{id}")
                .delete(voice::live::close_handler)
                .push(Router::with_path("events").get(voice::live::events_handler))
                .push(Router::with_path("utterance").post(voice::live::utterance_handler))
                .push(Router::with_path("interrupt").post(voice::live::interrupt_handler))
                .push(Router::with_path("audio/{clip}").get(voice::live::audio_handler)),
        );

    let api = Router::with_path("api")
        .hoop(auth::same_origin)
        // Public: sign-in ceremonies and the worker link (which authenticates itself).
        .push(Router::with_path("auth/state").get(auth::state_handler))
        .push(Router::with_path("auth/register/start").post(auth::register_start_handler))
        .push(Router::with_path("auth/register/finish").post(auth::register_finish_handler))
        .push(Router::with_path("auth/login/start").post(auth::login_start_handler))
        .push(Router::with_path("auth/login/finish").post(auth::login_finish_handler))
        .push(Router::with_path("auth/logout").post(auth::logout_handler))
        .push(Router::with_path("worker/ws").goal(ws::worker_handler))
        .push(private)
        .push(Router::with_path("{**rest}").goal(api_not_found));

    Router::new()
        .hoop(security_headers)
        .push(api)
        .push(Router::with_path("join.sh").get(install::join_script_handler))
        // The forwarding script and its link: a program, not a page, which
        // proves itself with a code or a token (see `forward.rs`).
        .push(Router::with_path("forward.py").get(forward::script_handler))
        .push(Router::with_path("forward/enroll").post(forward::enroll_handler))
        .push(Router::with_path("forward/ws").goal(forward::socket_handler))
        .push(Router::with_path("dl/worker/{target}").get(install::download_handler).push(Router::with_path("manifest").get(install::manifest_handler)))
        .push(Router::with_path("{**path}").get(assets::handler))
}

async fn serve(options: HashMap<String, String>) -> Result<(), String> {
    let listen = listen_addr(&options)?;
    let public_url = public_url(&options, listen);
    let rp = app::relying_party(&public_url)?;
    let data_dir = data_dir(&options)?;
    let mock = options.contains_key("mock") || std::env::var("SHEPHERD_MOCK").is_ok_and(|v| v == "1");

    let db = db::Db::open(&data_dir.join("shepherd.db"))?;

    // The server's own signing identity, which workers pin at enrollment.
    let stored = db.read(|c| store::meta_get(c, "server_identity")).await?;
    let identity = match stored.as_deref().and_then(Identity::from_pkcs8) {
        Some(identity) => identity,
        None => {
            let identity = Identity::generate();
            let bytes = identity.pkcs8().to_vec();
            db.write(move |c| store::meta_set(c, "server_identity", &bytes)).await?;
            identity
        }
    };

    // No account yet: print the token that authorises the first sign-up.
    let registration_token = db.write(|c| if store::owner(c)?.is_none() { auth::issue_token(c, None).map(Some) } else { Ok(None) }).await?;
    let logins = db
        .write(|c| {
            store::audit_prune(c, store::AUDIT_KEEP)?;
            store::login_all(c, auth::LOGIN_TTL_MS)
        })
        .await?;
    let (stored_settings, stored_skills, stored_routines) = db.read(|c| Ok((settings::load(c)?, store::skill_all(c)?, store::routine_all(c)?))).await?;
    let stored_vault = db.read(vault::load).await?;
    let (stored_forwards, stored_forwarders) = db.read(|c| Ok((store::forward_all(c)?, store::forwarder_all(c)?))).await?;
    // Also makes the stored proxy settings those of this process.
    let settings = settings::SettingsStore::new(stored_settings);

    let hub = hub::Hub::open(db, identity).await?;
    hub.set_compact_limit(settings.get().shepherd_context_limit);
    let config = Config { data_dir: data_dir.clone(), public_url: public_url.clone() };
    let secure = config.is_https();
    app::init(App {
        config,
        hub: hub.clone(),
        auth: auth::Auth::new(rp, secure, logins),
        voice: voice::VoiceService::new(data_dir.join("voice")),
        live: Default::default(),
        updates: Default::default(),
        settings,
        skills: skills::Skills::new(stored_skills),
        routines: routines::Routines::new(stored_routines),
        forwards: forward::Forwards::new(stored_forwards, stored_forwarders),
        terminals: Default::default(),
        vault: vault::Vault::new(stored_vault),
    });

    orchestrator::start_local_worker(&hub, data_dir.join("worker"), mock);
    app().voice.autostart();
    app().updates.watch();
    app().routines.watch();
    app().vault.watch();

    let acceptor = TcpListener::new(listen).try_bind().await.map_err(|e| format!("cannot listen on {listen}: {e}"))?;
    println!();
    println!("  Coding Shepherd {}", env!("CARGO_PKG_VERSION"));
    println!("  Open       {public_url}");
    println!("  Listening  {listen}");
    println!("  Data       {}", data_dir.display());
    if let Some(token) = registration_token {
        println!();
        println!("  No account exists yet. Open the address above and register with this token:");
        println!();
        println!("      {token}");
        println!();
        println!("  It can be used once. Restarting the server prints a new one.");
    }
    println!();

    // Deadlines for every connection and a bound on how many there are.
    let server = Server::new(acceptor).fuse_config(guard::connection_timeouts()).max_connections(guard::max_connections());
    let handle = server.handle();
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("signal handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        shepherd_protocol::info!("shutting down");
        handle.stop_graceful(std::time::Duration::from_secs(3));
    });
    server.serve(router()).await;
    // Make sure nothing queued is lost.
    hub.db.flush().await;
    Ok(())
}

async fn token(options: HashMap<String, String>) -> Result<(), String> {
    let dir = data_dir(&options)?;
    let db = db::Db::open(&dir.join("shepherd.db"))?;
    let token = db.write(|c| auth::issue_token(c, Some(15 * 60 * 1000))).await?;
    println!("Registration token (valid for 15 minutes, single use):\n\n    {token}\n");
    println!("Open the orchestrator, choose \"Use a registration token\" and create a passkey.");
    Ok(())
}

async fn enroll(options: HashMap<String, String>) -> Result<(), String> {
    let public_url = public_url(&options, listen_addr(&options)?);
    app::relying_party(&public_url)?;
    let dir = data_dir(&options)?;
    let db = db::Db::open(&dir.join("shepherd.db"))?;
    let name = options.get("name").cloned().unwrap_or_default();
    let (code, _) = db.write(move |c| install::create_enrollment(c, &name, "cli")).await?;
    println!("Run this on the machine, as the user the agents should work as (valid for 15 minutes,");
    println!("single use):\n");
    println!("    {}\n", install::command(public_url.trim_end_matches('/'), &code));
    println!("A machine needs one worker. The folders its agents work in are its projects: add them in");
    println!("the UI under Projects, or append `--project <folder>` (repeatable) to add them right away.");
    Ok(())
}

async fn join_key(options: HashMap<String, String>) -> Result<(), String> {
    let public_url = public_url(&options, listen_addr(&options)?);
    let dir = data_dir(&options)?;
    let db = db::Db::open(&dir.join("shepherd.db"))?;
    let name = options.get("name").cloned().unwrap_or_default();
    let (_, key) = db.write(move |c| install::create_join_key(c, &name, "cli")).await?;
    println!("Join key (reusable until you revoke it under Workers; shown only now):\n");
    println!("    {key}\n");
    println!("A machine joins by running this with the key in SHEPHERD_JOIN_KEY — in its environment,");
    println!("or in a file named with --env-file (keep that file out of version control):\n");
    println!("    {} -s -- --name <name> --project <folder>\n", install::join_command(public_url.trim_end_matches('/')));
    println!("Safe to run at every start of the machine (a dev container's postStartCommand).");
    Ok(())
}

#[tokio::main]
async fn main() {
    shepherd_protocol::init_process();
    shepherd_protocol::exit_on_panic();
    shepherd_protocol::log::init();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let result = match parse_args(&raw) {
        Err(e) => Err(e),
        Ok((_, options)) if options.contains_key("help") => {
            print!("{USAGE}");
            Ok(())
        }
        Ok((command, options)) => match command.as_str() {
            "serve" => serve(options).await,
            "token" => token(options).await,
            "enroll" => enroll(options).await,
            "join-key" => join_key(options).await,
            "update" => update::command(&options).await,
            "version" => {
                println!("shepherd {}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
            "help" => {
                print!("{USAGE}");
                Ok(())
            }
            other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
        },
    };
    if let Err(message) = result {
        eprintln!("error: {message}");
        std::process::exit(1);
    }
}
