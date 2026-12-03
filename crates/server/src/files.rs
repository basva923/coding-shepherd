//! The file browser and editor: listing, reading, saving, uploading,
//! downloading and deleting files of a session's working copy.
//!
//! The files live on the worker; the worker confines every path to the
//! session's directory (see `shepherd_worker::fs`). File content crosses the
//! worker link in parts, so a download streams with bounded memory and never
//! holds up session events for long.
//!
//! Downloads are always served as opaque attachments under a `sandbox`
//! policy: a file from a repository must never run as a page of this site.

use crate::app::app;
use crate::http::{Api, ApiError, param, to_json};
use salvo::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::json;
use shepherd_protocol::enc;

/// Largest file the editor opens. Bigger ones can still be downloaded.
const MAX_EDIT: u64 = 1024 * 1024;
/// Largest upload accepted.
const MAX_UPLOAD: usize = 64 * 1024 * 1024;
/// Size of the parts files travel in between server and worker.
const PART: usize = 512 * 1024;

fn session_and_path(req: &Request) -> Result<(String, String), ApiError> {
    let id = param(req, "id")?;
    if app().hub.session(&id).is_none() {
        return Err(ApiError::not_found("unknown session"));
    }
    Ok((id, req.query::<String>("path").unwrap_or_default()))
}

/// Worker-side refusals are the caller's problem; an unreachable worker is
/// a temporary condition.
pub(crate) fn worker_error(message: String) -> ApiError {
    if message.contains("offline") || message.contains("did not answer") || message.contains("disconnected") {
        ApiError::unavailable(message)
    } else if message.contains("No such file") || message.contains("is not in the commit") {
        ApiError::not_found(message)
    } else {
        ApiError::bad(message)
    }
}

/// `GET /api/sessions/{id}/files?path=` — one directory.
async fn list(req: &mut Request) -> Api {
    let (id, path) = session_and_path(req)?;
    to_json(&app().hub.fs_list(&id, &path).await.map_err(worker_error)?)
}
crate::endpoint!(list_handler => list);

/// `GET /api/sessions/{id}/files/text?path=` — a file for the editor. Big
/// and binary files are refused; the UI offers to download those instead.
async fn read_text(req: &mut Request) -> Api {
    let (id, path) = session_and_path(req)?;
    let chunk = app().hub.fs_read(&id, &path, 0, MAX_EDIT as u32).await.map_err(worker_error)?;
    if chunk.size > MAX_EDIT {
        return Err(ApiError { status: StatusCode::PAYLOAD_TOO_LARGE, message: format!("this file is too large to open here ({} bytes)", chunk.size) });
    }
    let bytes = enc::unb64(&chunk.data).ok_or_else(|| ApiError::internal("malformed data from the worker"))?;
    let binary = || ApiError { status: StatusCode::UNSUPPORTED_MEDIA_TYPE, message: "this is not a text file".into() };
    if bytes.contains(&0) {
        return Err(binary());
    }
    let text = String::from_utf8(bytes).map_err(|_| binary())?;
    Ok(json!({"text": text, "size": chunk.size, "mtime": chunk.mtime}))
}
crate::endpoint!(read_text_handler => read_text);

#[derive(Deserialize)]
struct Save {
    text: String,
    /// Modification time of the version that was edited; saving is refused
    /// when the file changed since (the agent may be editing it too).
    mtime: Option<i64>,
}

/// `PUT /api/sessions/{id}/files/text?path=` — save from the editor.
async fn write_text(req: &mut Request) -> Api {
    let (id, path) = session_and_path(req)?;
    // JSON escaping can inflate text; allow for it.
    let input: Save = req.parse_json_with_max_size(MAX_EDIT as usize * 3).await.map_err(|e| ApiError::bad(format!("invalid request body: {e}")))?;
    if input.text.len() as u64 > MAX_EDIT {
        return Err(ApiError::bad("the text is too large to save from the editor"));
    }
    let written = store(&id, &path, input.text.as_bytes(), input.mtime).await?;
    to_json(&written)
}
crate::endpoint!(write_text_handler => write_text);

/// Send a whole file to the worker in parts.
async fn store(session_id: &str, path: &str, bytes: &[u8], expect_mtime: Option<i64>) -> Result<shepherd_protocol::FsWritten, ApiError> {
    let hub = &app().hub;
    let upload_id = enc::random_b32(20);
    let mut offset = 0;
    loop {
        let end = (offset + PART).min(bytes.len());
        let done = end == bytes.len();
        let written = hub
            .fs_write(session_id, path, &upload_id, offset as u64, &bytes[offset..end], done, expect_mtime)
            .await
            .map_err(|message| if message.contains("changed on disk") { ApiError { status: StatusCode::CONFLICT, message } } else { worker_error(message) })?;
        if done {
            return Ok(written);
        }
        offset = end;
    }
}

/// `POST /api/sessions/{id}/files/raw?path=` — upload; the body is the file.
async fn upload(req: &mut Request) -> Api {
    let (id, path) = session_and_path(req)?;
    let bytes = req
        .payload_with_max_size(MAX_UPLOAD)
        .await
        .map_err(|_| ApiError { status: StatusCode::PAYLOAD_TOO_LARGE, message: format!("uploads are limited to {} MB", MAX_UPLOAD / (1024 * 1024)) })?
        .clone();
    to_json(&store(&id, &path, &bytes, None).await?)
}
crate::endpoint!(upload_handler => upload);

/// `DELETE /api/sessions/{id}/files?path=`
async fn delete(req: &mut Request) -> Api {
    let (id, path) = session_and_path(req)?;
    app().hub.fs_delete(&id, &path).await.map_err(worker_error)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(delete_handler => delete);

/// A file name that is safe inside a quoted header value.
fn attachment(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("download");
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "._- ()".contains(c) { c } else { '_' }).collect();
    let encoded: String =
        name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"._-".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// How the parts of a file are fetched from its worker: the part at an offset.
type Parts = Box<dyn Fn(u64) -> std::pin::Pin<Box<dyn Future<Output = Result<shepherd_protocol::FsChunk, String>> + Send>> + Send + Sync>;

/// Answer with a file of a worker as an opaque download, a part at a time:
/// whatever its size, it takes the memory of one part.
async fn send(res: &mut Response, name: &str, parts: Parts) {
    // The first part decides between an error page and a download.
    let first = match parts(0).await {
        Ok(chunk) => chunk,
        Err(message) => return crate::http::finish(res, Err(worker_error(message))),
    };
    let _ = res.add_header(CONTENT_TYPE, "application/octet-stream", true);
    let _ = res.add_header(CONTENT_DISPOSITION, attachment(name), true);
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    let _ = res.add_header("content-security-policy", "sandbox; default-src 'none'", true);
    let mut out = res.channel();
    tokio::spawn(async move {
        let mut chunk = first;
        let mut offset = 0u64;
        while let Some(bytes) = enc::unb64(&chunk.data) {
            offset += bytes.len() as u64;
            // An empty part that is not the last would never end.
            if out.send_data(bytes).await.is_err() || chunk.eof || chunk.data.is_empty() {
                break; // finished, or the browser went away
            }
            chunk = match parts(offset).await {
                Ok(next) => next,
                Err(message) => {
                    // Cut the response short so the browser reports a failed
                    // download instead of saving a truncated file.
                    out.send_error(std::io::Error::other(message));
                    break;
                }
            };
        }
    });
}

/// `GET /api/sessions/{id}/files/raw?path=` — download, any size.
#[handler]
pub async fn download_handler(req: &mut Request, res: &mut Response) {
    let (id, path) = match session_and_path(req) {
        Ok(found) => found,
        Err(error) => return crate::http::finish(res, Err(error)),
    };
    let name = path.clone();
    send(
        res,
        &name,
        Box::new(move |offset| {
            let (id, path) = (id.clone(), path.clone());
            Box::pin(async move { app().hub.fs_read(&id, &path, offset, PART as u32).await })
        }),
    )
    .await;
}

/// `GET /api/sessions/{id}/diff/blob?path=&side=old|new&base=` — a file as
/// it is on one side of the session's diff: in the commit compared with, or
/// in the working copy. For the pictures in a diff; an opaque download like
/// any other file, of which the page makes the preview.
#[handler]
pub async fn diff_blob_handler(req: &mut Request, res: &mut Response) {
    let (id, path) = match session_and_path(req) {
        Ok(found) => found,
        Err(error) => return crate::http::finish(res, Err(error)),
    };
    let old = req.query::<String>("side").as_deref() == Some("old");
    let base = req.query::<String>("base").unwrap_or_default();
    let name = path.clone();
    send(
        res,
        &name,
        Box::new(move |offset| {
            let (id, path, base) = (id.clone(), path.clone(), base.clone());
            Box::pin(async move { app().hub.diff_blob(&id, &base, &path, old, offset, PART as u32).await })
        }),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_cannot_break_out_of_the_header() {
        assert_eq!(attachment("src/main.rs"), "attachment; filename=\"main.rs\"; filename*=UTF-8''main.rs");
        let odd = attachment("a/ev\"il\r\nx: y é.txt");
        assert!(!odd.contains('\r') && !odd.contains('\n') && odd.matches('"').count() == 2, "{odd}");
        assert!(odd.contains("%C3%A9"));
    }
}
