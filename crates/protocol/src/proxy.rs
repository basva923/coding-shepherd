//! Outbound proxy settings, in the form every tool already understands:
//! `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY`.
//!
//! This module only holds the rules (which proxy serves a target, which
//! hosts bypass it, what a `CONNECT` request looks like). Opening the tunnel
//! is done by whoever owns the socket (`shepherd_worker::net`); child
//! processes — the agent CLIs, `curl`, `git` — get the same settings through
//! their environment ([`ProxyConfig::env_vars`]).
//!
//! Supported: plain `http://` proxies, optionally with `user:password@`.
//! Connections are tunnelled with `CONNECT`, so the proxy sees the host name
//! and port it connects to and nothing of the content. TLS-to-the-proxy and
//! SOCKS proxies are rejected with a clear message rather than half
//! supported.

use crate::enc;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::sync::RwLock;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    /// Proxy for `https://` (and `wss://`) targets — `HTTPS_PROXY`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub https: String,
    /// Proxy for `http://` (and `ws://`) targets — `HTTP_PROXY`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub http: String,
    /// Hosts that are reached directly, comma separated — `NO_PROXY`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub no_proxy: String,
}

/// A proxy to tunnel through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyServer {
    pub host: String,
    pub port: u16,
    /// Value of the `Proxy-Authorization` header, when the URL has credentials.
    pub authorization: Option<String>,
}

impl ProxyConfig {
    /// The settings of this process's environment. Upper-case names win over
    /// lower-case ones; `ALL_PROXY` fills in for a missing specific one.
    pub fn from_env() -> ProxyConfig {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> ProxyConfig {
        let first = |names: &[&str]| names.iter().find_map(|name| get(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())).unwrap_or_default();
        let all = first(&["ALL_PROXY", "all_proxy"]);
        let or_all = |value: String| if value.is_empty() { all.clone() } else { value };
        ProxyConfig {
            https: or_all(first(&["HTTPS_PROXY", "https_proxy"])),
            http: or_all(first(&["HTTP_PROXY", "http_proxy"])),
            no_proxy: first(&["NO_PROXY", "no_proxy"]),
        }
    }

    /// No proxy is configured (a `NO_PROXY` list alone changes nothing).
    pub fn is_empty(&self) -> bool {
        self.https.trim().is_empty() && self.http.trim().is_empty()
    }

    /// Nothing at all is set.
    pub fn is_unset(&self) -> bool {
        self.is_empty() && self.no_proxy.trim().is_empty()
    }

    /// Each field of `self` that is set, the rest from `fallback`.
    pub fn or(&self, fallback: &ProxyConfig) -> ProxyConfig {
        let pick = |own: &str, other: &str| if own.trim().is_empty() { other.trim().to_owned() } else { own.trim().to_owned() };
        ProxyConfig { https: pick(&self.https, &fallback.https), http: pick(&self.http, &fallback.http), no_proxy: pick(&self.no_proxy, &fallback.no_proxy) }
    }

    /// Check that the proxies can be used, before they are stored.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [("HTTPS proxy", &self.https), ("HTTP proxy", &self.http)] {
            if !value.trim().is_empty() {
                parse_proxy(value).map_err(|e| format!("{name}: {e}"))?;
            }
        }
        if self.no_proxy.len() > 4096 || self.no_proxy.contains(['\n', '\r', '\0']) {
            return Err("the list of hosts without a proxy is not valid".into());
        }
        Ok(())
    }

    /// The proxy to use for a connection to `host:port`, if any.
    pub fn server_for(&self, tls: bool, host: &str, port: u16) -> Result<Option<ProxyServer>, String> {
        let proxy = if tls { &self.https } else { &self.http };
        if proxy.trim().is_empty() || bypassed(&self.no_proxy, host, port) {
            return Ok(None);
        }
        parse_proxy(proxy).map(Some)
    }

    /// The settings as environment variables for a child process, in both
    /// spellings because tools disagree on which one they read. Unset fields
    /// are left out, so the child keeps whatever it inherits.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let mut vars = Vec::new();
        for (names, value) in
            [(["HTTPS_PROXY", "https_proxy"], &self.https), (["HTTP_PROXY", "http_proxy"], &self.http), (["NO_PROXY", "no_proxy"], &self.no_proxy)]
        {
            if !value.trim().is_empty() {
                vars.extend(names.iter().map(|name| (name.to_string(), value.trim().to_owned())));
            }
        }
        vars
    }

    /// The same settings with any password removed, for logs and messages.
    pub fn redacted(&self) -> ProxyConfig {
        ProxyConfig { https: redact(&self.https), http: redact(&self.http), no_proxy: self.no_proxy.clone() }
    }
}

/// `http://user:secret@host:3128` → `http://user:***@host:3128`. A lone
/// credential (`http://token@host`) is a secret as a whole.
pub fn redact(url: &str) -> String {
    let Some((head, tail)) = url.rsplit_once('@') else { return url.to_owned() };
    let (scheme, userinfo) = head.split_once("://").map(|(s, u)| (format!("{s}://"), u)).unwrap_or((String::new(), head));
    match userinfo.split_once(':') {
        Some((user, _)) => format!("{scheme}{user}:***@{tail}"),
        None => format!("{scheme}***@{tail}"),
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let decoded = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3).and_then(enc::unhex)).flatten();
        match decoded {
            Some(byte) => {
                out.extend(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `http://[user[:password]@]host[:port]` (the scheme may be left out).
pub fn parse_proxy(url: &str) -> Result<ProxyServer, String> {
    let url = url.trim();
    let rest = match url.split_once("://") {
        Some(("http", rest)) => rest,
        Some((scheme, _)) => return Err(format!("{scheme}:// proxies are not supported; use an http:// proxy")),
        None => url,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, authority),
    };
    // [::1]:3128, host:3128 or host.
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or("the proxy address is not valid")?;
        (host, after.strip_prefix(':'))
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (hostport, None),
        }
    };
    let port = match port {
        Some(port) => port.parse::<u16>().ok().filter(|p| *p != 0).ok_or("the proxy port is not valid")?,
        None => 80,
    };
    let valid_host = !host.is_empty() && host.len() <= 253 && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'));
    if !valid_host {
        return Err("the proxy address has no valid host name".into());
    }
    let authorization = userinfo.filter(|u| !u.is_empty()).map(|userinfo| {
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        format!("Basic {}", enc::b64_std(format!("{}:{}", percent_decode(user), percent_decode(password)).as_bytes()))
    });
    Ok(ProxyServer { host: host.to_ascii_lowercase(), port, authorization })
}

impl ProxyServer {
    /// The request that asks the proxy for a tunnel to `host:port`.
    pub fn connect_request(&self, host: &str, port: u16) -> String {
        let target = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Connection: keep-alive\r\n");
        if let Some(authorization) = &self.authorization {
            request.push_str(&format!("Proxy-Authorization: {authorization}\r\n"));
        }
        request.push_str("\r\n");
        request
    }
}

/// The status code of a proxy's answer to `CONNECT`, once its header is
/// complete. `None` while more bytes are needed.
pub fn connect_status(head: &[u8]) -> Option<Result<(), String>> {
    let end = head.windows(4).position(|w| w == b"\r\n\r\n")?;
    let line = String::from_utf8_lossy(&head[..end]).lines().next().unwrap_or_default().to_owned();
    let code = line.split_whitespace().nth(1).unwrap_or_default();
    Some(match code {
        "200" => Ok(()),
        "407" => Err("the proxy asks for a user name and password (put them in the proxy address: http://user:password@host:port)".into()),
        _ => Err(format!("the proxy refused the connection: {}", if line.is_empty() { "no answer" } else { line.as_str() })),
    })
}

fn in_network(ip: IpAddr, network: &str) -> bool {
    let Some((base, bits)) = network.split_once('/') else { return false };
    let (Ok(base), Ok(bits)) = (base.parse::<IpAddr>(), bits.parse::<u32>()) else { return false };
    match (ip, base) {
        (IpAddr::V4(ip), IpAddr::V4(base)) if bits <= 32 => {
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            u32::from(ip) & mask == u32::from(base) & mask
        }
        (IpAddr::V6(ip), IpAddr::V6(base)) if bits <= 128 => {
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
            u128::from(ip) & mask == u128::from(base) & mask
        }
        _ => false,
    }
}

/// Whether `host:port` is reached directly. This machine itself always is;
/// otherwise the `NO_PROXY` list decides: `*`, host names (which also cover
/// their sub-domains), `.suffix`, addresses, `network/bits`, each optionally
/// with `:port`.
pub fn bypassed(no_proxy: &str, host: &str, port: u16) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    let ip = host.parse::<IpAddr>().ok();
    if host == "localhost" || host.ends_with(".localhost") || ip.is_some_and(|ip| ip.is_loopback()) {
        return true;
    }
    no_proxy.split([',', ' ', ';']).map(|entry| entry.trim().to_ascii_lowercase()).filter(|entry| !entry.is_empty()).any(|entry| {
        if entry == "*" {
            return true;
        }
        if entry.contains('/') {
            return ip.is_some_and(|ip| in_network(ip, &entry));
        }
        // An optional port: `host:8080`, `[::1]:8080`; a bare IPv6 address has several colons.
        let (name, entry_port) = match entry.rsplit_once(':') {
            Some((name, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && (!name.contains(':') || name.ends_with(']')) => {
                (name.to_owned(), digits.parse::<u16>().ok())
            }
            _ => (entry.clone(), None),
        };
        if entry_port.is_some_and(|p| p != port) {
            return false;
        }
        let name = name.trim_matches(['[', ']']).trim_start_matches("*.").trim_start_matches('.').trim_end_matches('.');
        !name.is_empty() && (host == name || (ip.is_none() && host.ends_with(&format!(".{name}"))))
    })
}

static CURRENT: RwLock<Option<ProxyConfig>> = RwLock::new(None);

/// Set the proxy settings of this process (they start as the environment's).
pub fn set(config: ProxyConfig) {
    *CURRENT.write().unwrap() = Some(config);
}

/// The proxy settings this process uses for its own connections and hands
/// to the programs it starts.
pub fn current() -> ProxyConfig {
    if let Some(config) = CURRENT.read().unwrap().as_ref() {
        return config.clone();
    }
    let config = ProxyConfig::from_env();
    CURRENT.write().unwrap().get_or_insert(config).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(https: &str, http: &str, no_proxy: &str) -> ProxyConfig {
        ProxyConfig { https: https.into(), http: http.into(), no_proxy: no_proxy.into() }
    }

    #[test]
    fn the_environment_is_read_in_both_spellings() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
        assert_eq!(ProxyConfig::from_lookup(env(&[("https_proxy", "http://p:1"), ("NO_PROXY", " .lan ")])), config("http://p:1", "", ".lan"));
        assert_eq!(ProxyConfig::from_lookup(env(&[("HTTPS_PROXY", "http://upper:1"), ("https_proxy", "http://lower:1")])).https, "http://upper:1");
        assert_eq!(
            ProxyConfig::from_lookup(env(&[("ALL_PROXY", "http://all:1"), ("HTTP_PROXY", "http://plain:1")])),
            config("http://all:1", "http://plain:1", "")
        );
        assert!(ProxyConfig::from_lookup(env(&[("HTTPS_PROXY", "  ")])).is_empty());
    }

    #[test]
    fn proxy_addresses() {
        assert_eq!(parse_proxy("http://proxy.corp:3128/").unwrap(), ProxyServer { host: "proxy.corp".into(), port: 3128, authorization: None });
        assert_eq!(parse_proxy("Proxy.Corp:8080").unwrap().host, "proxy.corp");
        assert_eq!(parse_proxy("http://proxy").unwrap().port, 80);
        assert_eq!(parse_proxy("http://[::1]:3128").unwrap(), ProxyServer { host: "::1".into(), port: 3128, authorization: None });
        // `user:p@ss word` with the reserved characters escaped.
        assert_eq!(parse_proxy("http://user:p%40ss%20word@proxy:3128").unwrap().authorization.as_deref(), Some("Basic dXNlcjpwQHNzIHdvcmQ="));
        assert!(parse_proxy("https://proxy:3128").unwrap_err().contains("not supported"));
        assert!(parse_proxy("socks5://proxy:1080").unwrap_err().contains("not supported"));
        for bad in ["http://", "http://proxy:0", "http://proxy:port", "http://pro xy:1", "http://[::1"] {
            assert!(parse_proxy(bad).is_err(), "{bad}");
        }
        assert!(config("http://ok:1", "nonsense://x", "").validate().unwrap_err().starts_with("HTTP proxy"));
    }

    #[test]
    fn which_targets_go_through_the_proxy() {
        let proxy = config("http://secure:1", "http://plain:2", "internal.example, .lan,10.0.0.0/8,build:8443,fd00::/8");
        let via = |tls: bool, host: &str, port: u16| proxy.server_for(tls, host, port).unwrap().map(|p| p.host);
        assert_eq!(via(true, "github.com", 443).as_deref(), Some("secure"));
        assert_eq!(via(false, "github.com", 80).as_deref(), Some("plain"));
        // This machine is never reached through a proxy.
        for local in ["localhost", "app.localhost", "127.0.0.1", "127.8.8.8", "::1", "[::1]"] {
            assert_eq!(via(true, local, 443), None, "{local}");
        }
        assert_eq!(via(true, "internal.example", 443), None);
        assert_eq!(via(true, "api.internal.example", 443), None, "sub-domains are covered");
        assert_eq!(via(true, "notinternal.example", 443).as_deref(), Some("secure"), "but not look-alikes");
        assert_eq!(via(true, "shepherd.LAN.", 443), None);
        assert_eq!(via(true, "10.20.30.40", 443), None);
        assert_eq!(via(true, "11.0.0.1", 443).as_deref(), Some("secure"));
        assert_eq!(via(true, "fd12::1", 443), None);
        assert_eq!(via(true, "build", 8443), None);
        assert_eq!(via(true, "build", 443).as_deref(), Some("secure"), "the port must match when one is given");
        assert_eq!(config("http://p:1", "", "*").server_for(true, "github.com", 443).unwrap(), None);
        // No proxy for a scheme means a direct connection.
        assert_eq!(config("", "http://plain:2", "").server_for(true, "github.com", 443).unwrap(), None);
        assert!(config("ftp://x", "", "").server_for(true, "github.com", 443).is_err());
    }

    #[test]
    fn the_tunnel_request_and_its_answer() {
        let proxy = parse_proxy("http://user:pw@proxy:3128").unwrap();
        assert_eq!(
            proxy.connect_request("shepherd.example.com", 443),
            "CONNECT shepherd.example.com:443 HTTP/1.1\r\nHost: shepherd.example.com:443\r\nProxy-Connection: keep-alive\r\nProxy-Authorization: Basic dXNlcjpwdw==\r\n\r\n"
        );
        assert!(parse_proxy("proxy:1").unwrap().connect_request("::1", 80).starts_with("CONNECT [::1]:80 HTTP/1.1\r\n"));
        assert_eq!(connect_status(b"HTTP/1.1 200 Connection established\r\n"), None, "header not complete yet");
        assert_eq!(connect_status(b"HTTP/1.1 200 Connection established\r\nVia: x\r\n\r\n"), Some(Ok(())));
        assert!(connect_status(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").unwrap().unwrap_err().contains("user name"));
        assert!(connect_status(b"HTTP/1.1 403 Forbidden\r\n\r\n").unwrap().unwrap_err().contains("403"));
    }

    #[test]
    fn children_get_both_spellings_and_logs_get_no_password() {
        let proxy = config("http://user:secret@proxy:3128", "", "localhost,.lan");
        let vars = proxy.env_vars();
        assert_eq!(vars.len(), 4);
        assert!(vars.contains(&("https_proxy".into(), "http://user:secret@proxy:3128".into())) && vars.contains(&("NO_PROXY".into(), "localhost,.lan".into())));
        assert_eq!(proxy.redacted().https, "http://user:***@proxy:3128");
        assert_eq!(redact("http://proxy:3128"), "http://proxy:3128");
        assert_eq!(redact("user:pw@proxy:1"), "user:***@proxy:1");
        assert_eq!(redact("http://token@proxy:1"), "http://***@proxy:1");
        let merged = config("", "http://own:1", "").or(&config("http://env:1", "http://env:2", "x"));
        assert_eq!(merged, config("http://env:1", "http://own:1", "x"));
    }
}
