//! What a repository brings along that starts programs when the Copilot CLI
//! works in it (MCP servers, hooks, extensions). The CLI uses that only in
//! folders the person trusts and asks about the others in its terminal; a
//! session asks in its trace instead (see `copilot.rs`), and this says what
//! about. Reading is all that happens here: what is found is hostile until
//! the person says otherwise.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Files and folders of configuration that can start programs.
const CONFIG: [&str; 6] =
    [".mcp.json", ".github/mcp.json", ".github/hooks", ".github/extensions", ".github/copilot/settings.json", ".github/copilot/settings.local.json"];
/// The ones that name MCP servers.
const MCP: [&str; 2] = [".mcp.json", ".github/mcp.json"];
const MAX_FILE: u64 = 256 * 1024;
const MAX_SERVERS: usize = 20;
const MAX_LINE: usize = 160;

/// Folders with such configuration.
#[derive(Debug, PartialEq)]
pub struct Found {
    /// The outermost one: trusting it covers what is inside.
    pub folder: PathBuf,
    /// Steps up from the working directory to it.
    pub up: usize,
    /// What is there, a line each.
    pub what: Vec<String>,
}

/// Look in `cwd` and the folders around it, up to the repository's root (only
/// in `cwd` when it is in no repository).
pub fn find(cwd: &Path) -> Option<Found> {
    let root = cwd.ancestors().position(|dir| dir.join(".git").exists()).unwrap_or(0);
    let mut found: Option<Found> = None;
    for (up, dir) in cwd.ancestors().take(root + 1).enumerate() {
        let here: Vec<&str> = CONFIG.into_iter().filter(|name| dir.join(name).exists()).collect();
        if here.is_empty() {
            continue;
        }
        let found = found.get_or_insert_with(|| Found { folder: dir.to_owned(), up, what: Vec::new() });
        (found.folder, found.up) = (dir.to_owned(), up);
        for name in here {
            found.what.push(line(&dir.join(name).to_string_lossy()));
            if MCP.contains(&name) {
                found.what.extend(servers(&dir.join(name)));
            }
        }
    }
    found
}

/// The MCP servers a file names: what would be started, or connected to.
fn servers(path: &Path) -> Vec<String> {
    let readable = std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_FILE);
    let Some(config) = readable.then(|| std::fs::read(path).ok()).flatten().and_then(|data| serde_json::from_slice::<Value>(&data).ok()) else {
        return Vec::new();
    };
    let Some(list) = config.get("mcpServers").or_else(|| config.get("servers")).and_then(Value::as_object) else { return Vec::new() };
    let text = |server: &Value, key: &str| server.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    list.iter()
        .take(MAX_SERVERS)
        .map(|(name, server)| {
            let args = server.get("args").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
            let runs = std::iter::once(text(server, "command")).chain(args.map(str::to_owned)).chain([text(server, "url")]);
            let runs: Vec<String> = runs.filter(|part| !part.is_empty()).collect();
            line(&format!("  {name}: {}", runs.join(" ")))
        })
        .collect()
}

/// One line of bounded length, without characters that could pose as others.
fn line(text: &str) -> String {
    let mut line: String = text.chars().filter(|c| !c.is_control()).take(MAX_LINE).collect();
    if text.chars().count() > MAX_LINE {
        line.push('…');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_is_found_up_to_the_repository_root() {
        let base = std::env::temp_dir().join(format!("shepherd-workspace-{}", shepherd_protocol::enc::random_b32(8)));
        let repo = base.join("repo");
        let sub = repo.join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(find(&sub), None);
        // Outside the repository: none of its business.
        std::fs::write(base.join(".mcp.json"), "{}").unwrap();
        assert_eq!(find(&sub), None);

        std::fs::write(
            repo.join(".mcp.json"),
            r#"{"mcpServers": {"db": {"command": "npx", "args": ["-y", "db\u001b[2J"]}, "web": {"type": "http", "url": "https://x.example"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(sub.join(".github/hooks")).unwrap();
        let found = find(&sub).unwrap();
        assert_eq!((found.folder.as_path(), found.up), (repo.as_path(), 2));
        assert!(found.what[0].ends_with("a/b/.github/hooks"));
        assert_eq!(found.what[2..], ["  db: npx -y db[2J", "  web: https://x.example"]);

        // What is not a file of sensible size and shape is named, not read.
        std::fs::write(repo.join(".mcp.json"), "not json").unwrap();
        assert_eq!(find(&repo).unwrap().what.len(), 1);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
