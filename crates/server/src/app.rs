//! Process-wide state.

use crate::auth::Auth;
use crate::hub::Hub;
use crate::voice::VoiceService;
use crate::webauthn::RelyingParty;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

pub struct Config {
    pub data_dir: PathBuf,
    /// The address people (and workers) use to reach the server, without a
    /// trailing slash. Passkeys are bound to its host.
    pub public_url: String,
}

impl Config {
    pub fn is_https(&self) -> bool {
        self.public_url.starts_with("https://")
    }
}

pub struct App {
    pub config: Config,
    pub hub: Arc<Hub>,
    pub auth: Auth,
    pub voice: VoiceService,
    pub live: crate::live::Streams,
    pub updates: crate::update::Updates,
    pub settings: crate::settings::SettingsStore,
    pub skills: crate::skills::Skills,
    pub routines: crate::routines::Routines,
    pub forwards: crate::forward::Forwards,
    pub terminals: crate::terminal::Terminals,
    pub vault: crate::vault::Vault,
}

static APP: OnceLock<App> = OnceLock::new();

pub fn init(app: App) {
    if APP.set(app).is_err() {
        panic!("application state initialised twice");
    }
}

pub fn app() -> &'static App {
    APP.get().expect("application state not initialised")
}

/// Split a public URL into the WebAuthn relying party id and origin.
pub fn relying_party(public_url: &str) -> Result<RelyingParty, String> {
    let (scheme, rest) = public_url.split_once("://").ok_or("the public URL must start with http:// or https://")?;
    if scheme != "http" && scheme != "https" {
        return Err("the public URL must start with http:// or https://".into());
    }
    // The address is written into install commands and scripts: allow only
    // what an address is made of, so it can never be more than an address.
    if !public_url.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~:/[]%".contains(&b)) {
        return Err("the public URL contains characters that do not belong in an address".into());
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("the public URL has no host".into());
    }
    // [::1]:7700 → ::1 ; host:7700 → host
    let host = if let Some(end) = authority.find(']') { &authority[1..end] } else { authority.split(':').next().unwrap_or_default() };
    let port = authority.rsplit_once(':').map(|(_, p)| p).filter(|p| !p.contains(']') && !p.is_empty());
    let default_port = if scheme == "https" { "443" } else { "80" };
    // Browsers omit default ports from the origin.
    let origin = match port {
        Some(port) if port != default_port => format!("{scheme}://{}:{port}", authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority)),
        Some(_) => format!("{scheme}://{}", authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority)),
        None => format!("{scheme}://{authority}"),
    };
    let local = host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "::1";
    if scheme == "http" && !local {
        return Err(format!("passkeys only work over HTTPS (or on localhost). Put {host} behind a TLS-terminating proxy and pass --public-url https://{host}"));
    }
    Ok(RelyingParty { id: host.to_ascii_lowercase(), origin: origin.to_ascii_lowercase() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relying_party_from_url() {
        let rp = relying_party("http://localhost:7700").unwrap();
        assert_eq!((rp.id.as_str(), rp.origin.as_str()), ("localhost", "http://localhost:7700"));
        let rp = relying_party("https://Shepherd.Example.com").unwrap();
        assert_eq!((rp.id.as_str(), rp.origin.as_str()), ("shepherd.example.com", "https://shepherd.example.com"));
        let rp = relying_party("https://shepherd.example.com:443/base").unwrap();
        assert_eq!(rp.origin, "https://shepherd.example.com");
        let rp = relying_party("https://shepherd.example.com:8443").unwrap();
        assert_eq!(rp.origin, "https://shepherd.example.com:8443");
        assert!(relying_party("http://192.168.1.5:7700").unwrap_err().contains("HTTPS"));
        assert!(relying_party("shepherd.example.com").is_err());
        for hostile in ["https://x.example/'; rm -rf ~ #", "https://x.example/$(id)", "https://x.example/a b", "https://x.example/\"x\""] {
            assert!(relying_party(hostile).unwrap_err().contains("characters"), "{hostile}");
        }
    }
}
