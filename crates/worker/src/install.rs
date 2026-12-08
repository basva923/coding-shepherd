//! Keeps the worker running, and removes it again: a systemd user service
//! where available, a detached background process otherwise.
//!
//! A user's worker runs as `shepherd-worker.service`. A worker kept in a
//! directory of its own (`--dir`, see [`crate::config`]) gets a unit named
//! after that directory (`/srv/second` → `shepherd-worker-second.service`),
//! so it runs next to the first.

use crate::config::{self, Paths};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `name` in lower case letters, digits and single dashes.
pub fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_owned()
}

/// The systemd unit for the worker that lives in `dir` (`None` = the user's worker).
pub fn unit_name(dir: Option<&str>) -> String {
    let Some(dir) = dir else { return "shepherd-worker.service".into() };
    let base = Path::new(dir.trim_end_matches('/')).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let slug = slug(&base);
    if slug.is_empty() {
        let hash = shepherd_protocol::enc::hex(&shepherd_protocol::enc::sha256(dir.as_bytes()));
        format!("shepherd-worker-{}.service", &hash[..8])
    } else {
        format!("shepherd-worker-{slug}.service")
    }
}

fn unit_path(unit: &str) -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
    let config = std::env::var("XDG_CONFIG_HOME").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    config.join("systemd/user").join(unit)
}

/// Whether any worker service of this user still runs `exe`.
pub fn units_use(exe: &Path) -> bool {
    let Some(dir) = unit_path("x").parent().map(Path::to_owned) else { return false };
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    let wanted = quote(&exe.to_string_lossy());
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        name.starts_with("shepherd-worker") && name.ends_with(".service") && std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(&wanted))
    })
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Take the lock that marks a worker directory as being served. `None` when
/// another process holds it. The lock lasts as long as the returned file,
/// which holds the process id (see [`holder`]).
pub fn run_lock(state_dir: &Path) -> Option<std::fs::File> {
    use std::io::Write;
    let _ = std::fs::create_dir_all(state_dir);
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(state_dir.join("worker.lock")).ok()?;
    file.try_lock().ok()?;
    let _ = file.set_len(0).and_then(|_| write!(file, "{}", std::process::id()));
    Some(file)
}

/// The process serving the worker directory whose state is in `state_dir`,
/// when one does.
pub fn holder(state_dir: &Path) -> Option<u32> {
    let path = state_dir.join("worker.lock");
    if !path.exists() || run_lock(state_dir).is_some() {
        return None;
    }
    std::fs::read_to_string(path).ok()?.trim().parse().ok().filter(|pid| *pid > 1)
}

/// systemd quoting for one `ExecStart` argument.
fn quote(arg: &str) -> String {
    format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%").replace('$', "$$"))
}

fn unit_text(exe: &Path, dir: Option<&str>) -> String {
    let mut command = format!("{} run", quote(&exe.to_string_lossy()));
    if let Some(dir) = dir {
        command.push_str(&format!(" --dir {}", quote(dir)));
    }
    // The agent CLIs live in per-user bin directories that a service's
    // default PATH does not include, so carry the installing shell's PATH.
    let path = std::env::var("PATH").unwrap_or_default().replace('%', "%%");
    format!(
        "[Unit]\nDescription=Coding Shepherd worker\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart={command}\nRestart=always\nRestartSec=3\nEnvironment=\"PATH={path}\"\n\n\
         [Install]\nWantedBy=default.target\n"
    )
}

/// Install and start the service. Returns a human-readable description of
/// how the worker is now being kept alive.
pub fn start(exe: &Path, dir: Option<&str>, log_dir: &Path) -> Result<String, String> {
    if systemctl(&["show-environment"]) {
        let unit = unit_name(dir);
        let path = unit_path(&unit);
        let text = unit_text(exe, dir);
        // Two worker directories with the same name would share a unit.
        if let Ok(existing) = std::fs::read_to_string(&path)
            && existing.lines().find(|l| l.starts_with("ExecStart=")) != text.lines().find(|l| l.starts_with("ExecStart="))
        {
            return Err(format!("{} already runs another worker; give this worker a directory with a different name", path.display()));
        }
        std::fs::create_dir_all(path.parent().expect("unit path has a parent")).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        let unit = unit.as_str();
        if systemctl(&["daemon-reload"]) && systemctl(&["enable", unit]) && systemctl(&["restart", unit]) {
            // Lets the service keep running after logout; may need privileges, so best effort.
            let user = std::env::var("USER").unwrap_or_default();
            let lingering = Command::new("loginctl")
                .args(["enable-linger", &user])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            let note = if lingering { "" } else { " (run `loginctl enable-linger` to keep it running after you log out)" };
            return Ok(format!("systemd user service {unit} is running{note}; logs: journalctl --user -u {unit}"));
        }
    }
    // No usable systemd (a container, typically): run detached. Running
    // `join` again at every start of the machine brings it back.
    std::fs::create_dir_all(log_dir).map_err(|e| e.to_string())?;
    let log_path = log_dir.join("worker.log");
    if run_lock(log_dir).is_none() {
        return Ok(format!("the worker is already running in the background (logs: {})", log_path.display()));
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).map_err(|e| e.to_string())?;
    // Nothing starts it again here when it falls over, so it gets a keeper
    // of its own (see `keep` in main.rs).
    let mut command = Command::new("setsid");
    command.arg(exe).arg("keep");
    if let Some(dir) = dir {
        command.args(["--dir", dir]);
    }
    command
        // The worker has joined: nothing it starts needs the join key.
        .env_remove(crate::JOIN_KEY_VAR)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("could not start the worker in the background: {e}"))?;
    Ok(format!(
        "running in the background without a service manager (logs: {}); run `{} join` again whenever this machine starts, for example from a dev container's postStartCommand",
        log_path.display(),
        exe.display()
    ))
}

/// Restart the service so an updated executable takes effect.
pub fn restart(dir: Option<&str>) -> String {
    let unit = unit_name(dir);
    if unit_path(&unit).exists() && systemctl(&["restart", &unit]) { format!("{unit} restarted") } else { "restart the worker to use the new version".into() }
}

/// Stop and remove the service, and stop a worker that runs without one.
pub fn stop(dir: Option<&str>, state_dir: &Path) -> String {
    let unit = unit_name(dir);
    let path = unit_path(&unit);
    let mut done = if path.exists() {
        systemctl(&["disable", "--now", &unit]);
        let _ = std::fs::remove_file(&path);
        systemctl(&["daemon-reload"]);
        format!("service {unit} stopped and removed")
    } else {
        "no service was installed".to_owned()
    };
    // Running in the background (a container) or by hand.
    if let Some(pid) = holder(state_dir) {
        let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        for _ in 0..50 {
            if holder(state_dir).is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        done.push_str(&format!("; stopped the worker process {pid}"));
    }
    done
}

pub fn status(dir: Option<&str>, state_dir: &Path) -> String {
    let unit = unit_name(dir);
    if !unit_path(&unit).exists() {
        return if run_lock(state_dir).is_none() { "running in the background (no systemd service)" } else { "not running (no systemd service installed)" }
            .into();
    }
    if systemctl(&["is-active", "--quiet", &unit]) { format!("{unit} is running") } else { format!("{unit} is installed but not running") }
}

/// Take the service out of systemd without stopping it: for a worker that
/// removes itself and so is the process the service runs. Returns the unit
/// when there was one.
fn forget_service(dir: Option<&str>) -> Option<String> {
    let unit = unit_name(dir);
    let path = unit_path(&unit);
    if !path.exists() {
        return None;
    }
    systemctl(&["disable", &unit]);
    let _ = std::fs::remove_file(&path);
    systemctl(&["daemon-reload"]);
    Some(unit)
}

/// Delete what a worker keeps on this machine: its identity and its session
/// records, and the program when no other worker uses it. Worktrees are
/// kept, because they may hold work nobody committed. The worker must not be
/// running any more, or be this process. Returns what was done, a line each.
pub fn remove_files(dir: Option<&str>, paths: &Paths) -> Vec<String> {
    let mut done = Vec::new();
    if paths.config_dir.exists() {
        match std::fs::remove_dir_all(&paths.config_dir) {
            Ok(()) => done.push(format!("removed its identity ({})", paths.config_dir.display())),
            Err(e) => done.push(format!("could not remove {}: {e}", paths.config_dir.display())),
        }
    }
    let worktrees = paths.state_dir.join("worktrees");
    let kept = std::fs::read_dir(&worktrees).map(|mut entries| entries.next().is_some()).unwrap_or(false);
    if let Ok(entries) = std::fs::read_dir(&paths.state_dir) {
        for entry in entries.flatten().filter(|e| e.path() != worktrees) {
            let path = entry.path();
            let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
    // Only goes when empty.
    let _ = std::fs::remove_dir(&worktrees);
    let _ = std::fs::remove_dir(&paths.state_dir);
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir(dir);
    }
    if kept {
        done.push(format!("kept the worktrees in {}: they may hold uncommitted work. Remove each with `git worktree remove <path>`", worktrees.display()));
    }
    if let Some(program) = remove_program_if_unused() {
        done.push(format!("removed the program ({})", program.display()));
    }
    done
}

/// Uninstall the worker this process is, because its server said so (the
/// owner removed it there). The service is taken out of systemd first and
/// stopped last, by systemd — which ends this process without starting it
/// again. The caller only has to exit.
pub fn uninstall_self(dir: Option<&str>, paths: &Paths) -> Vec<String> {
    let unit = forget_service(dir);
    let mut done: Vec<String> = unit.iter().map(|unit| format!("service {unit} removed")).collect();
    done.extend(remove_files(dir, paths));
    if let Some(unit) = unit {
        // Not waited for: it stops this very process.
        systemctl(&["--no-block", "stop", &unit]);
    }
    done
}

/// Delete the program the installer put in place, when this process runs it
/// and no worker is left that uses it. Returns its path when it went.
fn remove_program_if_unused() -> Option<PathBuf> {
    let installed = config::data_dir().join("shepherd-worker");
    let running = std::fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    if Some(running) != std::fs::canonicalize(&installed).ok() || Paths::resolve(None).load_config().is_ok() || units_use(&installed) {
        return None;
    }
    std::fs::remove_file(&installed).ok()?;
    let _ = std::fs::remove_dir(config::data_dir());
    Some(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstalling_removes_identity_and_records_but_keeps_worktrees() {
        let dir = std::env::temp_dir().join(format!("shepherd-uninstall-test-{}", shepherd_protocol::enc::random_b32(8)));
        let dir_text = dir.to_string_lossy().into_owned();
        let paths = Paths::resolve(Some(&dir_text));
        paths.save_config(&config::Config { url: "http://x".into(), worker_id: "wrk_1".into(), ..Default::default() }).unwrap();
        std::fs::create_dir_all(paths.state_dir.join("sessions/ses_1")).unwrap();
        std::fs::write(paths.state_dir.join("sessions/ses_1/meta.json"), "{}").unwrap();
        std::fs::write(paths.state_dir.join("forgotten"), "x\n").unwrap();
        // No unit of this name exists, so systemd is not touched.
        let done = uninstall_self(Some(&dir_text), &paths);
        assert!(done.iter().any(|line| line.contains("removed its identity")), "{done:?}");
        assert!(!dir.exists(), "nothing is left of a worker without worktrees");

        paths.save_config(&config::Config::default()).unwrap();
        std::fs::create_dir_all(paths.state_dir.join("worktrees/shop-1a2b")).unwrap();
        std::fs::create_dir_all(paths.state_dir.join("sessions")).unwrap();
        let done = uninstall_self(Some(&dir_text), &paths);
        assert!(done.iter().any(|line| line.contains("kept the worktrees")), "{done:?}");
        assert!(paths.state_dir.join("worktrees/shop-1a2b").is_dir() && !paths.config_dir.exists() && !paths.state_dir.join("sessions").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unit_quotes_paths() {
        let text = unit_text(Path::new("/home/a b/shepherd-worker"), Some("/tmp/w 100%"));
        assert!(text.contains("ExecStart=\"/home/a b/shepherd-worker\" run --dir \"/tmp/w 100%%\""), "{text}");
        assert!(text.contains("Restart=always"));
        assert!(unit_text(Path::new("/opt/$HOME/w"), None).contains("ExecStart=\"/opt/$$HOME/w\" run"));
    }

    #[test]
    fn the_lock_names_the_process_that_holds_it() {
        let dir = std::env::temp_dir().join(format!("shepherd-lock-test-{}", shepherd_protocol::enc::random_b32(8)));
        assert_eq!(holder(&dir), None);
        let lock = run_lock(&dir).unwrap();
        assert!(run_lock(&dir).is_none(), "one process per worker directory");
        assert_eq!(std::fs::read_to_string(dir.join("worker.lock")).unwrap(), std::process::id().to_string());
        drop(lock);
        // A child another test is just starting has a copy of the lock until
        // it becomes its own program.
        let released = (0..100).any(|_| {
            holder(&dir).is_none() || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        assert!(released, "a released lock names nobody");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_worker_directory_gets_its_own_unit() {
        assert_eq!(slug(" Shop API_v2 "), "shop-api-v2");
        assert_eq!(unit_name(None), "shepherd-worker.service");
        assert_eq!(unit_name(Some("/home/u/second/Shop API/")), "shepherd-worker-shop-api.service");
        assert_eq!(unit_name(Some("/srv/w_2")), "shepherd-worker-w-2.service");
        let odd = unit_name(Some("/"));
        assert!(odd.starts_with("shepherd-worker-") && odd.len() == "shepherd-worker-12345678.service".len(), "{odd}");
    }
}
