//! Small helpers shared by the HTTP handlers.

use salvo::http::StatusCode;
use salvo::prelude::*;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// JSON request bodies are small; anything bigger is refused early.
const MAX_JSON_BODY: usize = 512 * 1024;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn bad(message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, message: message.into() }
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self { status: StatusCode::NOT_FOUND, message: message.into() }
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self { status: StatusCode::UNAUTHORIZED, message: message.into() }
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self { status: StatusCode::FORBIDDEN, message: message.into() }
    }
    pub fn too_many(message: impl Into<String>) -> Self {
        Self { status: StatusCode::TOO_MANY_REQUESTS, message: message.into() }
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self { status: StatusCode::SERVICE_UNAVAILABLE, message: message.into() }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self { status: StatusCode::INTERNAL_SERVER_ERROR, message: message.into() }
    }
}

/// Domain errors are plain strings; they are the caller's fault unless
/// stated otherwise.
impl From<String> for ApiError {
    fn from(message: String) -> Self {
        ApiError::bad(message)
    }
}

impl From<&str> for ApiError {
    fn from(message: &str) -> Self {
        ApiError::bad(message)
    }
}

pub type Api = Result<Value, ApiError>;

/// Write a handler's result as JSON (`{"error": …}` on failure).
pub fn finish(res: &mut Response, result: Api) {
    // Transcripts and settings do not belong in a browser's or a proxy's cache.
    let _ = res.add_header(salvo::http::header::CACHE_CONTROL, "no-store", true);
    match result {
        Ok(value) => res.render(Json(value)),
        Err(error) => {
            res.status_code(error.status);
            res.render(Json(json!({"error": error.message})));
        }
    }
}

pub async fn body<T: DeserializeOwned>(req: &mut Request) -> Result<T, ApiError> {
    req.parse_json_with_max_size(MAX_JSON_BODY).await.map_err(|e| ApiError::bad(format!("invalid request body: {e}")))
}

pub fn param(req: &Request, name: &str) -> Result<String, ApiError> {
    req.param::<String>(name).ok_or_else(|| ApiError::bad(format!("missing {name}")))
}

pub fn to_json<T: serde::Serialize>(value: &T) -> Api {
    serde_json::to_value(value).map_err(|e| ApiError::internal(e.to_string()))
}

/// Declare a Salvo handler that runs an `async fn(&mut Request) -> Api`.
#[macro_export]
macro_rules! endpoint {
    ($name:ident => $inner:path) => {
        #[salvo::handler]
        pub async fn $name(req: &mut salvo::Request, res: &mut salvo::Response) {
            $crate::http::finish(res, $inner(req).await);
        }
    };
}
