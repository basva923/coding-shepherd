//! Live updates for browsers, as a server-sent event stream.
//!
//! A stream is an ordinary long response, so it travels over the connection
//! the page already has (HTTP/2 multiplexes it) and through any proxy. A
//! separate WebSocket would need a connection of its own, which is exactly
//! what fails first on a flaky network or a strict proxy, leaving a page
//! that loads but never updates.
//!
//! List-level updates (session summaries, workers, notices) flow to every
//! stream. Trace events only flow for the sessions a stream watches; the
//! page changes that set with `POST /api/live/{stream}/watch`.
//!
//! A stream belongs to the sign-in it was opened with and ends with it:
//! signing a browser out (from anywhere) also stops what it was receiving.

use crate::app::app;
use crate::http::{Api, ApiError, body, finish, param};
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::json;
use shepherd_protocol::enc;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

/// A ping this often keeps idle streams open through proxies and lets the
/// page notice a dead connection.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// Sessions one stream may watch at a time.
const MAX_WATCHED: usize = 64;
/// One person, a handful of tabs: anything beyond this is a runaway client.
const MAX_STREAMS: usize = 64;

/// `(session id, watch or stop watching)`.
type Watch = (String, bool);

/// The open streams, by id.
#[derive(Default)]
pub struct Streams {
    open: Mutex<HashMap<String, mpsc::UnboundedSender<Watch>>>,
}

pub(crate) fn frame(json: &str) -> String {
    // JSON never contains a raw line break, so one `data:` line is enough.
    format!("data: {json}\n\n")
}

/// `GET /api/live`
#[handler]
pub async fn stream_handler(req: &mut Request, res: &mut Response) {
    let Some(login) = app().auth.stream_login(req) else {
        return finish(res, Err(ApiError::unauthorized("sign in required")));
    };
    let streams = &app().live;
    let id = enc::random_b32(20);
    let (watch, mut watches) = mpsc::unbounded_channel::<Watch>();
    {
        let mut open = streams.open.lock().unwrap();
        if open.len() >= MAX_STREAMS {
            drop(open);
            return finish(res, Err(ApiError::too_many("too many live connections; close some tabs")));
        }
        open.insert(id.clone(), watch);
    }
    let _ = res.add_header(CONTENT_TYPE, "text/event-stream", true);
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    // Ask buffering proxies (nginx) to pass events through as they come.
    let _ = res.add_header("x-accel-buffering", "no", true);
    let mut out = res.channel();
    // Subscribe before answering, so nothing published in between is missed.
    let mut updates = app().hub.subscribe();

    tokio::spawn(async move {
        let mut watched: HashSet<String> = HashSet::new();
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        let signed_out = app().auth.ended(login);
        tokio::pin!(signed_out);
        let mut alive = out.send_data(frame(&json!({"t": "hello", "stream": id}).to_string())).await.is_ok();
        while alive {
            alive = tokio::select! {
                update = updates.recv() => match update {
                    Ok(message) => {
                        let wanted = message.session.as_deref().is_none_or(|session| watched.contains(session));
                        !wanted || out.send_data(frame(&message.json)).await.is_ok()
                    }
                    // This client fell too far behind: have it reload its
                    // state rather than silently miss updates.
                    Err(RecvError::Lagged(_)) => out.send_data(frame(r#"{"t":"resync"}"#)).await.is_ok(),
                    Err(RecvError::Closed) => false,
                },
                change = watches.recv() => match change {
                    Some((session, true)) => {
                        if watched.len() < MAX_WATCHED {
                            watched.insert(session);
                        }
                        true
                    }
                    Some((session, false)) => {
                        watched.remove(&session);
                        true
                    }
                    None => false,
                },
                _ = keepalive.tick() => out.send_data(frame(r#"{"t":"ping"}"#)).await.is_ok(),
                _ = &mut signed_out => false,
            };
        }
        app().live.open.lock().unwrap().remove(&id);
    });
}

#[derive(Deserialize)]
struct WatchRequest {
    session_id: String,
    on: bool,
}

/// `POST /api/live/{stream}/watch`
async fn watch(req: &mut Request) -> Api {
    let stream = param(req, "stream")?;
    let input: WatchRequest = body(req).await?;
    let sender = app().live.open.lock().unwrap().get(&stream).cloned();
    // An unknown stream has ended; the page opens a new one and asks again.
    let sender = sender.ok_or_else(|| ApiError::not_found("that live connection has ended"))?;
    sender.send((input.session_id, input.on)).map_err(|_| ApiError::not_found("that live connection has ended"))?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(watch_handler => watch);
