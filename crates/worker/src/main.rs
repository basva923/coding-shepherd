//! `shepherd-worker` — runs coding-agent sessions on this machine for a
//! Coding Shepherd server.

use shepherd_protocol::proxy::{self, ProxyConfig};
use shepherd_protocol::sign::Identity;
use shepherd_worker::config::{Config, Paths};
use shepherd_worker::{Worker, WorkerOptions, install, link, update};
use std::path::PathBuf;

const USAGE: &str = "\
shepherd-worker — run coding-agent sessions on this machine for a Coding Shepherd server

A machine has one worker: it runs as a service of this user, and the server's
projects say in which folders its agents work. Projects are added in the
server's UI (or with --project when joining).

USAGE
  shepherd-worker join --url <server-url> [options]
      Register this machine with the server and keep its worker running.
      Safe to run again (for example every time a dev container starts): a
      machine that already joined just makes sure its worker runs.
        --code <code>    a one-time code or a join key from the server's UI;
                         may also be given as SHEPHERD_JOIN_KEY
        --env-file <f>   take SHEPHERD_JOIN_KEY (and the agents' tokens and
                         the proxy settings) from this KEY=VALUE file when
                         they are not in the environment. Keep the file out
                         of version control
        --name <name>    name to show for this worker [default: the host name]
        --project <dir>  add this folder as a project when the machine joins.
                         Repeat for more. Never / or a home directory
        --root <path>    only allow projects inside this folder. Repeat for
                         more [default: anywhere but / and a home directory]
        --proxy <url>    reach the server and the agent's models through this
                         HTTP proxy [default: HTTPS_PROXY / HTTP_PROXY]
        --no-proxy <l>   hosts to reach directly, comma separated [default: NO_PROXY]
        --insecure       accept a server address that is not https. Everything the
                         worker and the server say to each other can then be
                         read and changed by whoever is on the network between them
        --mock           also offer the scripted test agent (spends no credits)
        --no-service     do not install or start a service
        --no-auto-update do not follow the server's version
        --dir <path>     keep this worker's identity and state in <path>, apart
                         from the machine's own worker (a second server, tests)
  shepherd-worker run [--dir <path>] [--mock]
      Connect and serve sessions in the foreground (what the service runs).
  shepherd-worker status [--dir <path>]
      Show the worker and whether it runs.
  shepherd-worker update [--dir <path>]
      Install the server's worker build now, if it is newer.
  shepherd-worker uninstall [--dir <path>]
      Remove the worker from this machine and from its server: the service,
      its identity and its session records. Worktrees of its sessions are
      kept. Removing the worker in the server's UI does the same from there.
  shepherd-worker version

ENVIRONMENT
  SHEPHERD_JOIN_KEY     same as --code
  SHEPHERD_WORKER_DIR   same as --dir
  HTTPS_PROXY, HTTP_PROXY, NO_PROXY
                        proxy settings; `join` stores them with the worker,
                        because the service does not see this environment
  SHEPHERD_LOG          error | warn | info (default) | debug
  COPILOT_CLI_PATH      path of the GitHub Copilot CLI if it is not on PATH
  COPILOT_GITHUB_TOKEN  a token for the Copilot CLI, instead of signing in
  CLAUDE_CLI_PATH       path of the Claude Code CLI if it is not on PATH
  CLAUDE_CODE_OAUTH_TOKEN, ANTHROPIC_API_KEY
                        a token for Claude Code (`claude setup-token`) or an
                        API key, instead of signing in with `claude auth login`
";

struct Args {
    flags: std::collections::HashMap<String, String>,
    /// Every `--root` and every `--project`, in order (the options that may repeat).
    roots: Vec<String>,
    projects: Vec<String>,
}

impl Args {
    /// `--name value` pairs and bare `--switch`es after the subcommand.
    fn parse(raw: &[String]) -> Result<Args, String> {
        const SWITCHES: [&str; 4] = ["--no-service", "--mock", "--no-auto-update", "--insecure"];
        let mut flags = std::collections::HashMap::new();
        let (mut roots, mut projects) = (Vec::new(), Vec::new());
        let mut iter = raw.iter();
        while let Some(arg) = iter.next() {
            if !arg.starts_with("--") {
                return Err(format!("unexpected argument {arg:?}"));
            }
            let (name, value) = if let Some((name, value)) = arg.split_once('=') {
                (name.to_owned(), value.to_owned())
            } else if SWITCHES.contains(&arg.as_str()) {
                (arg.clone(), "1".into())
            } else {
                (arg.clone(), iter.next().ok_or_else(|| format!("{arg} needs a value"))?.clone())
            };
            match name.as_str() {
                "--root" => roots.push(value.clone()),
                "--project" => projects.push(value.clone()),
                _ => {}
            }
            flags.insert(name, value);
        }
        Ok(Args { flags, roots, projects })
    }

    /// The worker directory (`--dir` or `SHEPHERD_WORKER_DIR`) as an absolute
    /// path, because it ends up in a service definition.
    fn dir(&self) -> Result<Option<String>, String> {
        let Some(dir) = self.get("--dir").map(str::to_owned).or_else(|| std::env::var("SHEPHERD_WORKER_DIR").ok()).filter(|d| !d.is_empty()) else {
            return Ok(None);
        };
        std::fs::create_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))?;
        let dir = std::fs::canonicalize(&dir).map_err(|e| format!("{dir}: {e}"))?;
        Ok(Some(dir.to_string_lossy().into_owned()))
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }

    fn has(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }

    fn require(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or_else(|| format!("missing {name}"))
    }

    fn roots(&self) -> Result<Vec<PathBuf>, String> {
        self.roots.iter().map(|root| std::fs::canonicalize(root).map_err(|e| format!("--root {root}: {e}"))).collect()
    }

    /// Every `--project`, resolved and checked: a folder inside `roots` that
    /// is not a whole home directory.
    fn projects(&self, roots: &[PathBuf]) -> Result<Vec<String>, String> {
        let home = std::env::var("HOME").ok().and_then(|h| std::fs::canonicalize(h).ok()).unwrap_or_else(|| PathBuf::from("/"));
        let mut projects = Vec::new();
        for given in &self.projects {
            let dir = std::fs::canonicalize(given).map_err(|e| format!("--project {given}: {e}"))?;
            if !dir.is_dir() {
                return Err(format!("--project {given}: not a folder"));
            }
            shepherd_worker::check_project_folder(&dir, roots, &home).map_err(|e| format!("--project: {e}"))?;
            projects.push(dir.to_string_lossy().into_owned());
        }
        Ok(projects)
    }
}

/// What an env file may provide: the secrets and network settings a worker
/// needs, nothing that changes how the program itself behaves.
const ENV_FILE_NAMES: [&str; 12] = [
    "SHEPHERD_JOIN_KEY",
    "COPILOT_GITHUB_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Whether git would commit this file. `None` when that cannot be told
/// (no git, or not inside a repository).
fn tracked_by_git(file: &std::path::Path) -> Option<bool> {
    let dir = file.parent()?;
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["check-ignore", "-q", "--"])
        .arg(file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}

/// Take the variables of `--env-file` that the environment does not have.
/// Must run before any thread exists: only then may the environment change.
fn load_env_file(args: &Args) -> Result<(), String> {
    let Some(path) = args.get("--env-file") else { return Ok(()) };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        // A project without the file simply provides nothing.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("note: {path} does not exist, so nothing was read from it");
            return Ok(());
        }
        Err(e) => return Err(format!("--env-file {path}: {e}")),
    };
    let mut taken = Vec::new();
    for (name, value) in shepherd_protocol::parse_env_file(&text) {
        let wanted = ENV_FILE_NAMES.contains(&name.as_str()) && !value.is_empty() && std::env::var_os(&name).is_none_or(|v| v.is_empty());
        if wanted {
            // SAFETY: called from `main` before the runtime (and with it any
            // other thread) is started.
            unsafe { std::env::set_var(&name, &value) };
            taken.push(name);
        }
    }
    if !taken.is_empty() {
        println!("Read {} from {path}.", taken.join(", "));
        let file = std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
        if tracked_by_git(&file) == Some(true) {
            eprintln!("warning: {path} holds secrets but is not ignored by git. Add it to .gitignore so it is never committed.");
        }
    }
    Ok(())
}

/// Whether `url` is safe to talk to: https, or a server on this very
/// machine. The signed handshake proves who the server is, but only TLS
/// keeps the conversation that follows — prompts, files, commands — from
/// being read or rewritten on the way.
fn check_transport(url: &str, insecure: bool) -> Result<(), String> {
    let Some(rest) = url.strip_prefix("http://") else { return Ok(()) };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.rsplit_once(':').map(|(host, _)| host).unwrap_or(authority),
    };
    let local = host == "localhost" || host.ends_with(".localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if local || insecure {
        return Ok(());
    }
    Err(format!(
        "{url} is not an https address. Over plain http anyone on the network between this machine and the server can read the sessions and send this worker commands. Use the server's https address, or pass --insecure if you accept that."
    ))
}

/// The proxy asked for on the command line or in the environment.
fn requested_proxy(args: &Args) -> Result<ProxyConfig, String> {
    let flag = |name: &str| args.get(name).map(str::trim).unwrap_or_default().to_owned();
    let given = ProxyConfig { https: flag("--proxy"), http: flag("--proxy"), no_proxy: flag("--no-proxy") };
    let proxy = given.or(&ProxyConfig::from_env());
    proxy.validate()?;
    Ok(proxy)
}

/// Use the proxy stored with the worker; the environment fills the gaps.
fn apply_proxy(config: &Config) {
    proxy::set(config.proxy.or(&ProxyConfig::from_env()));
}

fn options(paths: &Paths, config: &Config, mock: bool) -> WorkerOptions {
    WorkerOptions {
        state_dir: paths.state_dir.clone(),
        tool_host: None,
        enable_mock: mock || config.enable_mock || std::env::var("SHEPHERD_MOCK").is_ok_and(|v| v == "1"),
        copilot_path: config.copilot_path.clone(),
        allowed_roots: config.allowed_roots.clone(),
    }
}

fn keep_running(args: &Args, dir: Option<&str>, paths: &Paths) -> Result<(), String> {
    if args.has("--no-service") {
        println!("Start it with: shepherd-worker run{}", dir.map(|d| format!(" --dir {d}")).unwrap_or_default());
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    println!("{}", install::start(&exe, dir, &paths.state_dir)?);
    Ok(())
}

async fn join(args: &Args) -> Result<(), String> {
    let url = args.require("--url")?.trim_end_matches('/').to_owned();
    check_transport(&url, args.has("--insecure"))?;
    let roots = args.roots()?;
    let dir = args.dir()?;
    let paths = Paths::resolve(dir.as_deref());
    let mock = args.has("--mock");
    let wanted_proxy = requested_proxy(args)?;

    // Joined before: apply any changed options and make sure it is running.
    if let Ok(mut config) = paths.load_config() {
        if config.url != url {
            return Err(format!(
                "this machine's worker already belongs to {} (config in {}). Run `shepherd-worker uninstall` first, or keep a second worker apart with --dir.",
                config.url,
                paths.config_dir.display()
            ));
        }
        let wanted = Config {
            allowed_roots: if roots.is_empty() { config.allowed_roots.clone() } else { roots },
            enable_mock: config.enable_mock || mock,
            auto_update: config.auto_update && !args.has("--no-auto-update"),
            // New proxy settings replace the stored ones; none given keeps them.
            proxy: wanted_proxy.or(&config.proxy),
            ..config.clone()
        };
        let changed = wanted.allowed_roots != config.allowed_roots
            || wanted.enable_mock != config.enable_mock
            || wanted.auto_update != config.auto_update
            || wanted.proxy != config.proxy;
        if changed {
            paths.save_config(&wanted)?;
            config = wanted;
        }
        println!("Already joined {} as {}.", config.url, config.worker_id);
        if !args.projects.is_empty() {
            println!("  --project only applies when a machine joins; add projects to this worker in the server's UI.");
        }
        return keep_running(args, dir.as_deref(), &paths);
    }

    let code = args.get("--code").map(str::to_owned).or_else(|| std::env::var("SHEPHERD_JOIN_KEY").ok()).filter(|c| !c.trim().is_empty());
    let code = code.ok_or("missing --code (or SHEPHERD_JOIN_KEY): create a code or a join key under Workers in the server's UI")?;
    let projects = args.projects(&roots)?;
    let identity = Identity::generate();
    if !wanted_proxy.is_empty() {
        println!(
            "  proxy: {}",
            [&wanted_proxy.redacted().https, &wanted_proxy.redacted().http].iter().find(|p| !p.is_empty()).map(|p| p.as_str()).unwrap_or_default()
        );
    }
    proxy::set(wanted_proxy.clone());
    // Describe the machine before registering so the UI shows it right away.
    let config = Config {
        url: url.clone(),
        allowed_roots: roots,
        enable_mock: mock,
        auto_update: !args.has("--no-auto-update"),
        proxy: wanted_proxy,
        ..Default::default()
    };
    let (probe, _rx) = Worker::new(options(&paths, &config, false));
    let info = probe.info().await;
    for backend in &info.backends {
        let state = if backend.ready { "ready" } else { "NOT ready" };
        println!("  agent {}: {state}{}", backend.name, backend.detail.as_deref().map(|d| format!(" — {d}")).unwrap_or_default());
    }

    let name = args.get("--name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    let (worker_id, server_key) = link::enroll(&url, code.trim(), name, &identity, info, projects.clone()).await?;
    paths.save_identity(&identity)?;
    paths.save_config(&Config { worker_id: worker_id.clone(), server_key, ..config.clone() })?;
    println!("Joined {url} as {worker_id}");
    for project in &projects {
        println!("  project {project}");
    }
    for root in &config.allowed_roots {
        println!("  projects limited to {}", root.display());
    }
    if projects.is_empty() {
        println!("  Add the folders its agents work in under Projects in the server's UI.");
    }
    keep_running(args, dir.as_deref(), &paths)
}

async fn run(args: &Args) -> Result<(), String> {
    let dir = args.dir()?;
    let paths = Paths::resolve(dir.as_deref());
    let config = paths.load_config()?;
    let identity = paths.load_identity()?;
    apply_proxy(&config);
    std::fs::create_dir_all(&paths.state_dir).map_err(|e| e.to_string())?;
    // Two processes with one identity would keep throwing each other off the
    // server, so only one may run per worker.
    let Some(_lock) = install::run_lock(&paths.state_dir) else {
        println!("This worker is already running.");
        return Ok(());
    };
    let (worker, out) = Worker::new(options(&paths, &config, args.has("--mock")));
    shepherd_protocol::info!("shepherd-worker {} starting as {} for {}", env!("CARGO_PKG_VERSION"), config.worker_id, config.url);
    let server = config.url.clone();
    tokio::select! {
        _ = link::run(config, identity, worker, out) => {
            // The link only ends when the server says this worker was removed.
            shepherd_protocol::info!("removed on {server}: uninstalling from this machine");
            for line in install::uninstall_self(dir.as_deref(), &paths) {
                shepherd_protocol::info!("{line}");
            }
        }
        _ = shutdown_signal() => shepherd_protocol::info!("shutting down"),
    }
    Ok(())
}

/// Keep the worker running where no service manager does (a container):
/// run it, and run it again whenever it ends without having been told to
/// (it crashed, or was killed for the memory it used). A worker that ends
/// on purpose (stopped, removed on the server, or already running) says so
/// with its exit status, and is left alone.
///
/// Not for use by hand: `join` starts it when there is no systemd.
fn keep(args: &Args) -> Result<(), String> {
    use std::time::{Duration, Instant};
    const SOON: Duration = Duration::from_secs(3);
    const LATE: Duration = Duration::from_secs(60);
    let dir = args.dir()?;
    let paths = Paths::resolve(dir.as_deref());
    let mut pause = SOON;
    loop {
        // A worker that was uninstalled meanwhile has nothing to run as.
        if paths.load_config().is_err() {
            return Ok(());
        }
        // Asked every time: an update replaces the program.
        let exe = shepherd_worker::update::executable()?;
        let mut worker = std::process::Command::new(&exe);
        worker.arg("run");
        if let Some(dir) = &dir {
            worker.args(["--dir", dir]);
        }
        if args.has("--mock") {
            worker.arg("--mock");
        }
        let started = Instant::now();
        let how = match worker.status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => status.to_string(),
            Err(e) => format!("could not start: {e}"),
        };
        // One that ran for a while is started again at once; one that keeps
        // falling over is given more and more time.
        if started.elapsed() > LATE {
            pause = SOON;
        }
        shepherd_protocol::error!("the worker ended ({how}); starting it again in {} seconds", pause.as_secs());
        std::thread::sleep(pause);
        pause = (pause * 2).min(LATE);
    }
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

fn status(args: &Args) -> Result<(), String> {
    describe(args.dir()?.as_deref())
}

fn describe(dir: Option<&str>) -> Result<(), String> {
    let paths = Paths::resolve(dir);
    let config = paths.load_config()?;
    println!("worker id:    {}", config.worker_id);
    println!("version:      {}", env!("CARGO_PKG_VERSION"));
    println!("server:       {}", config.url);
    println!("config:       {}", paths.config_dir.display());
    println!("state:        {}", paths.state_dir.display());
    if !config.allowed_roots.is_empty() {
        let roots: Vec<String> = config.allowed_roots.iter().map(|r| r.display().to_string()).collect();
        println!("projects in:  {}", roots.join(", "));
    }
    println!("auto-update:  {}", if config.auto_update { "follows the server" } else { "off" });
    let proxy = config.proxy.or(&ProxyConfig::from_env()).redacted();
    if !proxy.is_empty() {
        let no_proxy = if proxy.no_proxy.is_empty() { String::new() } else { format!(" (not for {})", proxy.no_proxy) };
        println!("proxy:        {}{no_proxy}", if proxy.https.is_empty() { &proxy.http } else { &proxy.https });
    }
    println!("service:      {}", install::status(dir, &paths.state_dir));
    Ok(())
}

async fn update_now(args: &Args) -> Result<(), String> {
    let dir = args.dir()?;
    let paths = Paths::resolve(dir.as_deref());
    let mut config = paths.load_config()?;
    apply_proxy(&config);
    match update::fetch_and_install(&mut config).await? {
        Some((version, _)) => {
            println!("Installed shepherd-worker {version}.");
            println!("{}", install::restart(dir.as_deref()));
        }
        None => println!("shepherd-worker {} is up to date with {}.", env!("CARGO_PKG_VERSION"), config.url),
    }
    Ok(())
}

async fn uninstall(args: &Args) -> Result<(), String> {
    let dir = args.dir()?;
    let paths = Paths::resolve(dir.as_deref());
    println!("{}", install::stop(dir.as_deref(), &paths.state_dir));
    // While it still has its identity: have the server forget it too.
    if let (Ok(config), Ok(identity)) = (paths.load_config(), paths.load_identity()) {
        apply_proxy(&config);
        match link::leave(&config, &identity).await {
            Ok(()) => println!("removed from {}", config.url),
            Err(e) => println!("could not tell {} ({e}): remove the worker there as well, if it is still listed", config.url),
        }
    }
    for line in install::remove_files(dir.as_deref(), &paths) {
        println!("{line}");
    }
    Ok(())
}

async fn dispatch(command: &str, args: &Args) -> Result<(), String> {
    match command {
        "join" => join(args).await,
        "run" => run(args).await,
        "keep" => keep(args),
        "status" => status(args),
        "update" => update_now(args).await,
        "uninstall" => uninstall(args).await,
        "version" | "--version" | "-V" => {
            println!("shepherd-worker {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    }
}

fn main() {
    shepherd_protocol::init_process();
    shepherd_protocol::exit_on_panic();
    shepherd_protocol::log::init();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let command = raw.first().map(String::as_str).unwrap_or("help");
    let result = Args::parse(raw.get(1..).unwrap_or(&[])).and_then(|args| {
        // First, while this is still the only thread.
        load_env_file(&args)?;
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| format!("cannot start: {e}"))?;
        runtime.block_on(dispatch(command, &args))
    });
    if let Err(message) = result {
        eprintln!("error: {message}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Args {
        Args::parse(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn options_and_switches() {
        let parsed = args(&["--url", "https://s.example", "--root=/a", "--root", "/b", "--project", "/a/shop", "--no-service", "--env-file", ".env"]);
        assert_eq!(parsed.get("--url"), Some("https://s.example"));
        assert_eq!(parsed.roots, ["/a", "/b"]);
        assert_eq!(parsed.projects, ["/a/shop"]);
        assert!(parsed.has("--no-service") && !parsed.has("--mock"));
        assert_eq!(parsed.get("--env-file"), Some(".env"));
        assert!(Args::parse(&["stray".to_string()]).is_err());
        assert!(Args::parse(&["--url".to_string()]).is_err());
    }

    #[test]
    fn a_project_given_when_joining_is_a_real_folder_inside_the_roots() {
        let dir = std::env::temp_dir().join(format!("shepherd-join-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(dir.join("code/shop")).unwrap();
        let real = std::fs::canonicalize(&dir).unwrap();
        let shop = dir.join("code/shop").to_string_lossy().into_owned();
        let parsed = args(&["--project", &shop]);
        assert_eq!(parsed.projects(&[]).unwrap(), [real.join("code/shop").to_string_lossy()]);
        assert!(parsed.projects(&[real.join("elsewhere")]).unwrap_err().contains("limited to"));
        assert!(args(&["--project", "/"]).projects(&[]).unwrap_err().contains("not a project folder"));
        assert!(args(&["--project", &dir.join("missing").to_string_lossy()]).projects(&[]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_proxy_on_the_command_line_wins_and_is_checked() {
        let proxy = requested_proxy(&args(&["--proxy", "http://proxy.corp:3128", "--no-proxy", ".corp"])).unwrap();
        assert_eq!((proxy.https.as_str(), proxy.http.as_str(), proxy.no_proxy.as_str()), ("http://proxy.corp:3128", "http://proxy.corp:3128", ".corp"));
        assert!(requested_proxy(&args(&["--proxy", "socks5://proxy:1080"])).unwrap_err().contains("not supported"));
    }

    #[test]
    fn plain_http_is_only_for_this_machine() {
        for fine in ["https://shepherd.example.com", "http://localhost:7700", "http://127.0.0.1:7700", "http://[::1]:7700", "http://dev.localhost"] {
            assert!(check_transport(fine, false).is_ok(), "{fine}");
        }
        for risky in ["http://shepherd.example.com", "http://192.168.1.5:7700", "http://host.docker.internal:7700", "http://localhost.evil.example"] {
            assert!(check_transport(risky, false).unwrap_err().contains("--insecure"), "{risky}");
            assert!(check_transport(risky, true).is_ok(), "{risky}");
        }
    }

    #[test]
    fn an_env_file_only_provides_what_a_worker_needs() {
        assert!(ENV_FILE_NAMES.contains(&"SHEPHERD_JOIN_KEY") && ENV_FILE_NAMES.contains(&"COPILOT_GITHUB_TOKEN"));
        // Nothing that would change which programs run or where things are kept.
        for name in ["PATH", "HOME", "LD_PRELOAD", "COPILOT_CLI_PATH", "SHEPHERD_WORKER_DIR"] {
            assert!(!ENV_FILE_NAMES.contains(&name), "{name}");
        }
    }
}
