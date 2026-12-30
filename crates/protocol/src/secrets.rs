//! Secrets of a project: what a worker is told of them, and how it asks for
//! their values.
//!
//! The server keeps the values encrypted and can only read them while the
//! owner has the vault open. A worker always knows the *names* (so that an
//! agent can be told what there is). It asks for the values when it starts
//! something that is to have them in its environment
//! ([`crate::ToServer::Secrets`]), and keeps no copy of its own.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The value of a secret. It cannot be printed by accident: messages are
/// logged with `{:?}` when something is wrong with them.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct Value(pub String);

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[secret]")
    }
}

/// Environment variables and their values.
pub type Values = BTreeMap<String, Value>;

/// A secret without its value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Named {
    /// The environment variable it is given in.
    pub name: String,
    /// What the owner wrote about it, for the agent to read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The secrets shared with the project in `dir`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OfProject {
    pub dir: String,
    pub secrets: Vec<Named>,
    /// Another number whenever a value changed, for what runs with the old
    /// one to be started anew.
    #[serde(default)]
    pub revision: i64,
}

/// Why there are no values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Refusal {
    pub message: String,
    /// The vault is locked: opening it is all it takes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

impl Refusal {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), locked: false }
    }
}

/// Whether text can be the name of an environment variable.
pub fn valid_name(name: &str) -> bool {
    name.len() <= 128 && !name.starts_with(|c: char| c.is_ascii_digit()) && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Whether a variable of this name means something to the agents or to the
/// system itself. Secrets are set for the agent's own process, so one called
/// `ANTHROPIC_API_KEY` would not be the project's key but the one Claude Code
/// is paid with, and `PATH` would decide which programs run.
pub fn reserved_name(name: &str) -> bool {
    const PREFIXES: [&str; 11] = ["ANTHROPIC_", "CLAUDE_", "CLAUDECODE", "COPILOT_", "GITHUB_COPILOT_", "SHEPHERD_", "LD_", "DYLD_", "GIT_", "XDG_", "BASH_"];
    const NAMES: [&str; 24] = [
        "GITHUB_TOKEN",
        "GH_TOKEN",
        // Where the Copilot CLI signs in.
        "GH_HOST",
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "PWD",
        "TMPDIR",
        "IFS",
        "ENV",
        "SHELLOPTS",
        "PROMPT_COMMAND",
        "NODE_OPTIONS",
        "NODE_PATH",
        // Whom the agents trust to be their model.
        "NODE_EXTRA_CA_CERTS",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "NODE_TLS_REJECT_UNAUTHORIZED",
    ];
    let upper = name.to_ascii_uppercase();
    NAMES.contains(&upper.as_str()) || PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_never_printed() {
        let message = crate::ToWorker::Secrets { id: 1, values: Values::from([("KEY".into(), Value("hunter2".into()))]), refusal: None };
        assert!(!format!("{message:?}").contains("hunter2"));
        // On the wire it is there, and comes back.
        let text = serde_json::to_string(&message).unwrap();
        let crate::ToWorker::Secrets { values, .. } = serde_json::from_str(&text).unwrap() else { panic!("{text}") };
        assert_eq!(values["KEY"].0, "hunter2");
    }

    #[test]
    fn names_are_environment_variables() {
        for good in ["STRIPE_KEY", "_x", "a1"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "1A", "A-B", "A B", "A=B", "É", "A\n", &"x".repeat(129)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        for taken in
            ["PATH", "https_proxy", "ANTHROPIC_API_KEY", "GITHUB_TOKEN", "LD_PRELOAD", "CLAUDE_CONFIG_DIR", "GH_HOST", "BASH_ENV", "NODE_EXTRA_CA_CERTS"]
        {
            assert!(reserved_name(taken), "{taken}");
        }
        for free in ["DATABASE_URL", "OPENAI_API_KEY", "MY_GITHUB_TOKEN", "APP_ANTHROPIC_API_KEY", "HOMEPAGE", "GITHUB_APP_KEY", "NODE_ENV"] {
            assert!(!reserved_name(free), "{free}");
        }
    }
}
