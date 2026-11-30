//! Serves the web UI: embedded in the binary, or from a directory when
//! `SHEPHERD_WEB_DIR` is set (handy while working on the frontend).

use salvo::http::StatusCode;
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use salvo::prelude::*;
use std::borrow::Cow;

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

const NOT_BUILT: &str = "<!doctype html><meta charset=utf-8><title>Coding Shepherd</title>\
<body style='font:16px system-ui;max-width:40em;margin:4em auto;padding:0 1em'>\
<h1>The web UI is not built</h1><p>Run <code>npm install &amp;&amp; npm run build</code> in <code>web/</code>, \
then rebuild the server (or set <code>SHEPHERD_WEB_DIR</code> to the <code>web/dist</code> directory).</p>";

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

fn load(path: &str) -> Option<Cow<'static, [u8]>> {
    if let Ok(dir) = std::env::var("SHEPHERD_WEB_DIR") {
        // `path` is never trusted to stay inside the directory.
        if path.split('/').any(|part| part == ".." || part.starts_with('.')) {
            return None;
        }
        return std::fs::read(std::path::Path::new(&dir).join(path)).ok().map(Cow::Owned);
    }
    FILES.iter().find(|(name, _)| *name == path).map(|(_, bytes)| Cow::Borrowed(*bytes))
}

#[handler]
pub async fn handler(req: &mut Request, res: &mut Response) {
    let requested = req.uri().path().trim_start_matches('/').to_owned();
    let looks_like_file = requested.rsplit('/').next().is_some_and(|last| last.contains('.'));
    // Client-side routes all resolve to the app shell.
    let path = if requested.is_empty() || !looks_like_file { "index.html".to_owned() } else { requested };
    match load(&path) {
        Some(bytes) => {
            // Vite fingerprints everything under assets/, so it can be cached
            // forever; the shell must always be revalidated.
            let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
            let _ = res.add_header(CONTENT_TYPE, content_type(&path), true);
            let _ = res.add_header(CACHE_CONTROL, cache, true);
            let _ = res.write_body(bytes.into_owned());
        }
        None if path == "index.html" => res.render(Text::Html(NOT_BUILT)),
        None => {
            res.status_code(StatusCode::NOT_FOUND);
            res.render(Text::Plain("not found"));
        }
    }
}
