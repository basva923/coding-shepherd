//! The owner's settings that live on the server (as opposed to the look and
//! feel of one browser, which stays in that browser): which model and
//! reasoning effort new conversations start with, how Shepherd is told to
//! behave, and how the server reaches the internet.

use crate::app::app;
use crate::http::{Api, ApiError, body};
use crate::store;
use salvo::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use shepherd_protocol::proxy::{self, ProxyConfig};
use shepherd_protocol::{BackendInfo, SessionKind, SessionSpec};
use std::sync::RwLock;

const KEY: &str = "settings";
const MAX_INSTRUCTIONS: usize = 20_000;
/// Compacting below this would throw away what Shepherd has just learned.
const MIN_CONTEXT_LIMIT: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The agent new Shepherd conversations and new coding sessions run on
    /// ("copilot", "claude"); empty picks the first one that is ready.
    pub shepherd_agent: String,
    pub session_agent: String,
    /// Model, reasoning effort and context tier for new Shepherd
    /// conversations; empty means the agent's own default.
    pub shepherd_model: String,
    pub shepherd_effort: String,
    pub shepherd_context_tier: String,
    /// The same for new coding sessions, wherever their agent offers them.
    pub session_model: String,
    pub session_effort: String,
    pub session_context_tier: String,
    /// Always part of Shepherd's instructions.
    pub shepherd_instructions: String,
    /// A Shepherd conversation is compacted when its context grows beyond
    /// this many tokens. Zero leaves it to the agent.
    pub shepherd_context_limit: u64,
    /// Shepherd may approve the tool requests of sessions that ask before
    /// they act. Off by default: Shepherd reads what those very sessions
    /// write, so letting it approve their requests is the owner's call.
    pub shepherd_may_approve: bool,
    /// Proxy for the server's own connections and its built-in worker.
    /// Fields left empty come from the server's environment.
    pub proxy: ProxyConfig,
    /// The owner's time zone, as the time zone database names it
    /// ("Europe/Brussels"): the one the schedules of routines are in.
    /// Empty until one is chosen, which means UTC.
    pub timezone: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            shepherd_agent: String::new(),
            session_agent: String::new(),
            shepherd_model: String::new(),
            shepherd_effort: String::new(),
            shepherd_context_tier: String::new(),
            session_model: String::new(),
            session_effort: String::new(),
            session_context_tier: String::new(),
            shepherd_instructions: String::new(),
            shepherd_context_limit: 60_000,
            shepherd_may_approve: false,
            proxy: ProxyConfig::default(),
            timezone: String::new(),
        }
    }
}

fn short(value: &str, what: &str) -> Result<String, String> {
    let value = value.trim();
    if value.len() > 100 || value.chars().any(char::is_control) {
        return Err(format!("the {what} is not valid"));
    }
    Ok(value.to_owned())
}

impl Settings {
    fn checked(mut self) -> Result<Settings, String> {
        self.shepherd_agent = short(&self.shepherd_agent, "agent")?;
        self.session_agent = short(&self.session_agent, "agent")?;
        self.shepherd_model = short(&self.shepherd_model, "model")?;
        self.shepherd_effort = short(&self.shepherd_effort, "reasoning effort")?;
        self.session_model = short(&self.session_model, "model")?;
        self.session_effort = short(&self.session_effort, "reasoning effort")?;
        self.shepherd_context_tier = short(&self.shepherd_context_tier, "context window")?;
        self.session_context_tier = short(&self.session_context_tier, "context window")?;
        self.shepherd_instructions = self.shepherd_instructions.replace("\r\n", "\n").trim().to_owned();
        if self.shepherd_instructions.len() > MAX_INSTRUCTIONS {
            return Err(format!("the instructions for Shepherd are longer than {} kB; move parts into skills", MAX_INSTRUCTIONS / 1000));
        }
        if self.shepherd_context_limit != 0 && self.shepherd_context_limit < MIN_CONTEXT_LIMIT {
            return Err(format!("a context limit below {MIN_CONTEXT_LIMIT} tokens leaves Shepherd nothing to work with; use 0 to turn compaction off"));
        }
        self.proxy = ProxyConfig { https: self.proxy.https.trim().into(), http: self.proxy.http.trim().into(), no_proxy: self.proxy.no_proxy.trim().into() };
        self.proxy.validate()?;
        self.timezone = self.timezone.trim().to_owned();
        // Also says so when this server has no data for the zone.
        crate::tz::Zone::load(&self.timezone)?;
        Ok(self)
    }

    /// The agent the owner prefers for sessions of this kind ("" = any).
    pub fn agent(&self, kind: SessionKind) -> &str {
        match kind {
            SessionKind::Orchestrator => &self.shepherd_agent,
            SessionKind::Coding => &self.session_agent,
        }
    }

    /// Fill in the owner's default model, reasoning effort and context
    /// tier where the caller chose none — but only what this agent actually
    /// offers, so a default never makes a session fail to start.
    pub fn apply_defaults(&self, spec: &mut SessionSpec, backend: Option<&BackendInfo>) {
        let (model, effort, tier) = match spec.kind {
            SessionKind::Orchestrator => (&self.shepherd_model, &self.shepherd_effort, &self.shepherd_context_tier),
            SessionKind::Coding => (&self.session_model, &self.session_effort, &self.session_context_tier),
        };
        let models = backend.map(|b| b.models.as_slice()).unwrap_or_default();
        if spec.model.is_none() && models.iter().any(|m| &m.id == model) {
            spec.model = Some(model.clone());
        }
        let serving = spec.model.as_deref().and_then(|id| models.iter().find(|m| m.id == id)).or(models.first());
        if spec.effort.is_none() && serving.is_some_and(|m| m.efforts.iter().any(|e| e == effort)) {
            spec.effort = Some(effort.clone());
        }
        if spec.context_tier.is_none() && serving.is_some_and(|m| m.tiers.iter().any(|t| &t.id == tier)) {
            spec.context_tier = Some(tier.clone());
        }
    }

    /// The names of the settings that differ, for the security log.
    fn changes(&self, other: &Settings) -> Vec<&'static str> {
        let mut names = Vec::new();
        if (&self.shepherd_agent, &self.session_agent) != (&other.shepherd_agent, &other.session_agent) {
            names.push("default agents");
        }
        if (&self.shepherd_model, &self.shepherd_effort, &self.shepherd_context_tier)
            != (&other.shepherd_model, &other.shepherd_effort, &other.shepherd_context_tier)
        {
            names.push("shepherd model");
        }
        if (&self.session_model, &self.session_effort, &self.session_context_tier) != (&other.session_model, &other.session_effort, &other.session_context_tier)
        {
            names.push("session model");
        }
        if self.shepherd_instructions != other.shepherd_instructions {
            names.push("shepherd instructions");
        }
        if self.shepherd_context_limit != other.shepherd_context_limit {
            names.push("shepherd context limit");
        }
        if self.shepherd_may_approve != other.shepherd_may_approve {
            names.push(if self.shepherd_may_approve { "shepherd may approve requests" } else { "shepherd may no longer approve requests" });
        }
        if self.proxy != other.proxy {
            names.push("proxy");
        }
        if self.timezone != other.timezone {
            names.push("time zone");
        }
        names
    }
}

pub struct SettingsStore {
    current: RwLock<Settings>,
    /// The proxy settings the server was started with.
    environment: ProxyConfig,
}

impl SettingsStore {
    pub fn new(stored: Option<Vec<u8>>) -> SettingsStore {
        let current = stored.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let store = SettingsStore { current: RwLock::new(current), environment: ProxyConfig::from_env() };
        proxy::set(store.proxy());
        store
    }

    pub fn get(&self) -> Settings {
        self.current.read().unwrap().clone()
    }

    /// What applies: the stored settings, the environment for the rest.
    fn proxy(&self) -> ProxyConfig {
        self.current.read().unwrap().proxy.or(&self.environment)
    }
}

async fn read(_req: &mut Request) -> Api {
    let store = &app().settings;
    // The environment's proxy is shown as what applies when a field is left
    // empty; a password in it is not sent to the browser.
    Ok(json!({"settings": store.get(), "proxy_environment": store.environment.redacted()}))
}
crate::endpoint!(read_handler => read);

async fn write(req: &mut Request) -> Api {
    let app = app();
    let wanted: Settings = body::<Settings>(req).await?.checked()?;
    let before = app.settings.get();
    let changed = wanted.changes(&before);
    if changed.is_empty() {
        return Ok(json!({"settings": before, "proxy_environment": app.settings.environment.redacted()}));
    }
    let bytes = serde_json::to_vec(&wanted).map_err(|e| ApiError::internal(e.to_string()))?;
    let detail = changed.join(", ");
    app.hub
        .db
        .write(move |c| {
            store::meta_set(c, KEY, &bytes)?;
            store::audit(c, "owner", "settings.changed", &detail)
        })
        .await
        .map_err(ApiError::internal)?;
    *app.settings.current.write().unwrap() = wanted.clone();

    app.hub.set_compact_limit(wanted.shepherd_context_limit);
    if changed.contains(&"shepherd instructions") {
        app.hub.refresh_orchestrators();
    }
    if changed.contains(&"proxy") {
        proxy::set(app.settings.proxy());
        crate::orchestrator::proxy_changed().await;
    }
    if changed.contains(&"time zone") {
        app.routines.zone_changed();
    }
    Ok(json!({"settings": wanted, "proxy_environment": app.settings.environment.redacted()}))
}
crate::endpoint!(write_handler => write);

/// The stored settings, read before the application state exists.
pub fn load(conn: &rusqlite::Connection) -> rusqlite::Result<Option<Vec<u8>>> {
    store::meta_get(conn, KEY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shepherd_protocol::{ContextTier, ModelInfo};

    fn backend() -> BackendInfo {
        let model = |id: &str, efforts: &[&str]| ModelInfo {
            id: id.into(),
            name: id.into(),
            efforts: efforts.iter().map(|e| e.to_string()).collect(),
            tiers: if efforts.is_empty() { Vec::new() } else { ["default", "long_context"].map(|id| ContextTier { id: id.into(), context: None }).to_vec() },
            ..Default::default()
        };
        BackendInfo { name: "copilot".into(), ready: true, models: vec![model("small", &[]), model("large", &["low", "high"])], ..Default::default() }
    }

    #[test]
    fn defaults_fill_in_only_what_the_agent_offers() {
        let settings = Settings {
            session_model: "large".into(),
            session_effort: "high".into(),
            session_context_tier: "long_context".into(),
            shepherd_model: "small".into(),
            shepherd_effort: "high".into(),
            shepherd_context_tier: "long_context".into(),
            ..Default::default()
        };
        let backend = backend();

        let mut spec = SessionSpec::default();
        settings.apply_defaults(&mut spec, Some(&backend));
        assert_eq!((spec.model.as_deref(), spec.effort.as_deref(), spec.context_tier.as_deref()), (Some("large"), Some("high"), Some("long_context")));

        // What the caller chose is kept; an effort or window its model lacks is not forced on it.
        let mut spec = SessionSpec { model: Some("small".into()), ..Default::default() };
        settings.apply_defaults(&mut spec, Some(&backend));
        assert_eq!((spec.model.as_deref(), spec.effort.as_deref(), spec.context_tier.as_deref()), (Some("small"), None, None));
        let mut spec = SessionSpec { context_tier: Some("default".into()), ..Default::default() };
        settings.apply_defaults(&mut spec, Some(&backend));
        assert_eq!(spec.context_tier.as_deref(), Some("default"));
        let mut spec = SessionSpec { effort: Some("low".into()), ..Default::default() };
        settings.apply_defaults(&mut spec, Some(&backend));
        assert_eq!((spec.model.as_deref(), spec.effort.as_deref()), (Some("large"), Some("low")));

        // Shepherd has its own pair: `small` has no effort levels.
        let mut spec = SessionSpec { kind: SessionKind::Orchestrator, ..Default::default() };
        settings.apply_defaults(&mut spec, Some(&backend));
        assert_eq!((spec.model.as_deref(), spec.effort.as_deref()), (Some("small"), None));

        // An agent that does not know the model starts with its own default.
        let mut spec = SessionSpec::default();
        settings.apply_defaults(&mut spec, Some(&BackendInfo { name: "mock".into(), ..Default::default() }));
        assert_eq!((spec.model, spec.effort), (None, None));
        let mut spec = SessionSpec::default();
        settings.apply_defaults(&mut spec, None);
        assert_eq!(spec.model, None);
    }

    #[test]
    fn settings_are_checked_before_they_are_stored() {
        let ok = Settings { shepherd_instructions: "  Answer in Dutch.\r\n".into(), session_model: " large ".into(), ..Default::default() }.checked().unwrap();
        assert_eq!((ok.shepherd_instructions.as_str(), ok.session_model.as_str()), ("Answer in Dutch.", "large"));
        assert!(Settings { shepherd_context_limit: 500, ..Default::default() }.checked().is_err());
        assert!(Settings { shepherd_context_limit: 0, ..Default::default() }.checked().is_ok());
        assert!(Settings { session_model: "x".repeat(101), ..Default::default() }.checked().is_err());
        assert!(Settings { proxy: ProxyConfig { https: "socks5://p:1".into(), ..Default::default() }, ..Default::default() }.checked().is_err());
        assert!(Settings { shepherd_instructions: "x".repeat(MAX_INSTRUCTIONS + 1), ..Default::default() }.checked().is_err());
        // Old stored settings without newer fields still load.
        let old: Settings = serde_json::from_str(r#"{"session_model":"large"}"#).unwrap();
        assert_eq!((old.session_model.as_str(), old.shepherd_context_limit), ("large", 60_000));
        let before = Settings::default();
        let after = Settings { session_effort: "high".into(), proxy: ProxyConfig { no_proxy: ".lan".into(), ..Default::default() }, ..Default::default() };
        assert_eq!(after.changes(&before), ["session model", "proxy"]);
        // A time zone is a name from the time zone database, never a path.
        assert!(Settings { timezone: " UTC ".into(), ..Default::default() }.checked().is_ok());
        assert!(Settings { timezone: "../../etc/passwd".into(), ..Default::default() }.checked().is_err());
        assert!(Settings { timezone: "Mars/Olympus_Mons".into(), ..Default::default() }.checked().unwrap_err().contains("time zone"));
        assert_eq!(Settings { timezone: "UTC".into(), ..Default::default() }.changes(&before), ["time zone"]);
    }
}
