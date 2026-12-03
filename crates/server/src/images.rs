//! The pictures of a trace: what an agent was shown when it read an image
//! file or a tool answered with one (see `shepherd_protocol::image`).
//!
//! A worker sends a picture as events, in parts. The bytes are taken out of
//! those events here, before anything else sees them, and kept beside the
//! trace (`store::image_*`): the trace that is stored, searched and pushed
//! to browsers stays text, and a page fetches a picture when it shows it.
//!
//! Everything about a picture comes from a worker, so nothing of it is
//! taken on trust: ids, sizes and types are checked as they arrive, and a
//! picture is only ever handed out as an opaque download — the page makes
//! the preview, as it does for files of a repository.

use crate::app::app;
use crate::http::{ApiError, finish, param};
use salvo::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use salvo::prelude::*;
use serde_json::{Value, json};
use shepherd_protocol::{Event, enc, image};

/// The bytes of one part of a picture, to be stored.
#[derive(Debug, PartialEq)]
pub struct Part {
    pub id: String,
    /// Where in the picture these bytes are.
    pub offset: u64,
    /// The size of the whole picture.
    pub size: u64,
    pub data: Vec<u8>,
}

/// Take the bytes out of an `image` event. The event is left as what the
/// trace keeps of it — that this part arrived — and the bytes are returned
/// when they are sound: a part of a picture of a known kind, where the
/// event says it is. Whatever was sent, no bytes stay in the event.
pub fn detach(event: &mut Event) -> Option<Part> {
    let data = &event.data;
    let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
    let number = |key: &str| data.get(key).and_then(Value::as_u64);
    let (id, mime) = (text("id").to_owned(), text("mime").to_owned());
    let bytes = Some(text("data")).filter(|encoded| encoded.len() <= image::PART / 3 * 4 + 4).and_then(enc::unb64).filter(|bytes| !bytes.is_empty());
    let part = match (number("size"), number("offset"), bytes) {
        (Some(size), Some(offset), Some(bytes))
            if image::valid_id(&id)
                && image::known_mime(&mime)
                && size <= image::MAX_BYTES as u64
                && offset.is_multiple_of(image::PART as u64)
                && offset + bytes.len() as u64 <= size
                // Every part but the last is a whole one.
                && (bytes.len() == image::PART || offset + bytes.len() as u64 == size) =>
        {
            Some(Part { id, offset, size, data: bytes })
        }
        _ => None,
    };
    event.data = match &part {
        Some(part) => json!({"id": part.id, "mime": mime, "size": part.size, "offset": part.offset, "bytes": part.data.len()}),
        None => json!({"refused": true}),
    };
    part
}

/// Bring the pictures an event names (`images`) down to what a page needs,
/// and to names that can be pictures: `[{id, mime, size}]`, a few of them.
pub fn check_named(event: &mut Event) {
    let Some(fields) = event.data.as_object_mut() else { return };
    let Some(named) = fields.remove("images") else { return };
    let sound: Vec<Value> = named
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry.get("id").and_then(Value::as_str).filter(|id| image::valid_id(id))?;
            let mime = entry.get("mime").and_then(Value::as_str).filter(|mime| image::known_mime(mime))?;
            let size = entry.get("size").and_then(Value::as_u64).filter(|size| *size <= image::MAX_BYTES as u64)?;
            Some(json!({"id": id, "mime": mime, "size": size}))
        })
        .take(image::MAX_PER_EVENT)
        .collect();
    if !sound.is_empty() {
        fields.insert("images".into(), sound.into());
    }
}

/// `GET /api/sessions/{id}/images/{image}` — a picture of a session's
/// trace, as an opaque download: the page that shows it makes the preview.
#[handler]
pub async fn handler(req: &mut Request, res: &mut Response) {
    let found = async {
        let (session, id) = (param(req, "id")?, param(req, "image")?);
        if app().hub.session(&session).is_none() || !image::valid_id(&id) {
            return Err(ApiError::not_found("unknown picture"));
        }
        // A picture that is still arriving is not there yet, as is one a worker never finished.
        app().hub.image(&session, &id).await.map_err(ApiError::internal)?.ok_or_else(|| ApiError::not_found("this picture is not available"))
    };
    match found.await {
        Ok(bytes) => {
            let _ = res.add_header(CONTENT_TYPE, "application/octet-stream", true);
            let _ = res.add_header(CONTENT_DISPOSITION, "attachment; filename=\"picture\"", true);
            let _ = res.add_header(CACHE_CONTROL, "no-store", true);
            let _ = res.add_header("content-security-policy", "sandbox; default-src 'none'", true);
            let _ = res.write_body(bytes);
        }
        Err(error) => finish(res, Err(error)),
    }
}

/// `POST /api/sessions/{id}/pictures` — a picture to go with the next
/// message to a session (a screenshot pasted into the message box); the body
/// is the picture. It is sent on to the session's worker, where it waits for
/// that message, and answered with its name: `{id, mime, size}`.
async fn upload(req: &mut Request) -> crate::http::Api {
    let session = param(req, "id")?;
    if app().hub.session(&session).is_none() {
        return Err(ApiError::not_found("unknown session"));
    }
    let too_large = || ApiError { status: StatusCode::PAYLOAD_TOO_LARGE, message: format!("a picture is at most {} MB", image::MAX_BYTES / (1024 * 1024)) };
    let bytes = req.payload_with_max_size(image::MAX_BYTES).await.map_err(|_| too_large())?.clone();
    app().hub.stage_picture(&session, &bytes).await.map_err(crate::files::worker_error)
}
crate::endpoint!(upload_handler => upload);

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, data: Value) -> Event {
        Event { seq: 1, ts: 1, kind: kind.into(), data }
    }

    #[test]
    fn the_bytes_of_a_picture_leave_the_trace() {
        let picture: Vec<u8> = (0..image::PART + 10).map(|n| n as u8).collect();
        let id = image::id(&picture);
        let part = |offset: usize, bytes: &[u8]| json!({"id": id, "mime": "image/png", "size": picture.len(), "offset": offset, "data": enc::b64(bytes)});

        let mut first = event("image", part(0, &picture[..image::PART]));
        let taken = detach(&mut first).unwrap();
        assert_eq!((taken.offset, taken.size, taken.data.len()), (0, picture.len() as u64, image::PART));
        assert_eq!(first.data, json!({"id": id, "mime": "image/png", "size": picture.len(), "offset": 0, "bytes": image::PART}));
        let mut last = event("image", part(image::PART, &picture[image::PART..]));
        assert_eq!(detach(&mut last).unwrap().data, &picture[image::PART..]);

        // What is not a part of a picture is refused, and never kept in the trace either.
        let mut wrong = vec![
            part(0, &picture[..100]),           // a part that is not whole, and not the last
            part(7, &picture[..image::PART]),   // not where a part starts
            part(image::PART, &picture[..200]), // beyond the end
            part(0, &[]),
        ];
        wrong.push(json!({"id": "../../etc/passwd", "mime": "image/png", "size": 4, "offset": 0, "data": "AAAA"}));
        wrong.push(json!({"id": id, "mime": "text/html", "size": 3, "offset": 0, "data": "AAAA"}));
        wrong.push(json!({"id": id, "mime": "image/png", "size": image::MAX_BYTES + 1, "offset": 0, "data": enc::b64(&picture[..image::PART])}));
        wrong.push(json!({"id": id, "mime": "image/png", "size": 3, "offset": 0, "data": "A".repeat(image::PART * 2)}));
        wrong.push(json!("nothing"));
        for data in wrong {
            let mut refused = event("image", data.clone());
            assert_eq!(detach(&mut refused), None, "{}", &data.to_string()[..data.to_string().len().min(120)]);
            assert_eq!(refused.data, json!({"refused": true}));
        }
    }

    #[test]
    fn an_event_names_pictures_and_nothing_else() {
        let id = image::id(b"x");
        let mut end = event(
            "tool_end",
            json!({"id": "c1", "ok": true, "images": [
                {"id": id, "mime": "image/jpeg", "size": 10, "data": "AAAA", "onload": "x"},
                {"id": "nope", "mime": "image/png", "size": 1},
                {"id": id, "mime": "image/svg+xml", "size": 1},
                {"id": id, "mime": "image/png", "size": -1},
                "text",
            ]}),
        );
        check_named(&mut end);
        assert_eq!(end.data, json!({"id": "c1", "ok": true, "images": [{"id": id, "mime": "image/jpeg", "size": 10}]}));
        let mut none = event("tool_end", json!({"id": "c2", "images": {"id": id}}));
        check_named(&mut none);
        assert_eq!(none.data, json!({"id": "c2"}));
        let mut many = event("user", json!({"images": vec![json!({"id": id, "mime": "image/png", "size": 1}); 40]}));
        check_named(&mut many);
        assert_eq!(many.data["images"].as_array().unwrap().len(), image::MAX_PER_EVENT);
    }
}
