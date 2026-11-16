//! The application's web side as examples/server.md assumes it: the signed-in person, the
//! handlers' error, and the test's SIGTERM that stops the server.

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use stonetread::{Author, ErrorCode};

use super::db::DbError;

/// The person a request comes from, as the application's authentication checked them: the
/// header `x-user` (an id such as `user:1`), and `x-user-name` for the display name.
#[derive(Debug, Clone)]
pub struct User {
    pub id: String,
    pub name: Option<String>,
}

impl User {
    /// The checked person as a message's author: id and name.
    pub fn author(&self) -> Author {
        let author = Author::new(&self.id);
        match &self.name {
            Some(name) => author.name(name),
            None => author,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for User {
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let id = parts
            .headers
            .get("x-user")
            .and_then(|value| value.to_str().ok())
            .ok_or((StatusCode::UNAUTHORIZED, "sign in first"))?
            .to_owned();
        let name = parts
            .headers
            .get("x-user-name")
            .and_then(|value| String::from_utf8(value.as_bytes().to_vec()).ok());
        Ok(Self { id, name })
    }
}

/// A handler's error, as the HTTP status it is answered with (examples/server.md "오류를 HTTP
/// 상태로": the page's table of the codes that are the client's fault).
#[derive(Debug)]
pub enum ApiError {
    Forbidden(&'static str),
    BadRequest(&'static str),
    NotFound(String),
    Invalid(String),
    /// 409.
    Conflict(String),
    /// 410.
    Gone(String),
    /// 503: this process has shut down; the client sends the request to another one.
    Unavailable(String),
    Internal(String),
}

impl From<stonetread::Error> for ApiError {
    fn from(error: stonetread::Error) -> Self {
        let message = error.message().to_owned();
        match error.code() {
            ErrorCode::InvalidId | ErrorCode::InvalidArgument | ErrorCode::RememberNotOffered => {
                Self::Invalid(message)
            }
            ErrorCode::AnswerNotAllowed => Self::Forbidden("이 질문에 답할 수 없습니다"),
            ErrorCode::ThreadNotFound | ErrorCode::RunNotFound => Self::NotFound(message),
            ErrorCode::QuestionNotPending | ErrorCode::ThreadArchived => Self::Conflict(message),
            ErrorCode::ThreadDeleted => Self::Gone(message),
            ErrorCode::ShutDown => Self::Unavailable(message),
            _ => Self::Internal(error.to_string()),
        }
    }
}

impl From<DbError> for ApiError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::NotMember => Self::Forbidden("이 thread의 참여자가 아닙니다"),
            DbError::NotFound(what) => Self::NotFound(what),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Forbidden(text) => (StatusCode::FORBIDDEN, text).into_response(),
            Self::BadRequest(text) => (StatusCode::BAD_REQUEST, text).into_response(),
            Self::NotFound(text) => (StatusCode::NOT_FOUND, text).into_response(),
            Self::Invalid(text) => (StatusCode::BAD_REQUEST, text).into_response(),
            Self::Conflict(text) => (StatusCode::CONFLICT, text).into_response(),
            Self::Gone(text) => (StatusCode::GONE, text).into_response(),
            Self::Unavailable(text) => (StatusCode::SERVICE_UNAVAILABLE, text).into_response(),
            Self::Internal(text) => (StatusCode::INTERNAL_SERVER_ERROR, text).into_response(),
        }
    }
}

/// From now on this process listens for SIGTERM, so the test's SIGTERM ([`stop_server`]) never
/// ends the process: tokio keeps its handler for the rest of the process. Called before a
/// server starts.
pub fn listen_for_sigterm() {
    drop(
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM can be listened to"),
    );
}

/// The test's SIGTERM. The page's server waits for the prelude's `stonetread::shutdown_signal()`
/// (examples/server.md, operations.md "내릴 때"), so the test sends this process a real SIGTERM.
/// It is sent again every 20 ms, for up to 5 s, until each server's task has ended: a server
/// whose signal future has not been polled yet would miss a single one. It returns when no
/// signal of its own is in flight any more, so the next test's server (tests that serve take
/// `support::server_turn()` first) never meets one.
pub async fn stop_server(servers: Vec<tokio::task::AbortHandle>) {
    for _ in 0..250 {
        if servers.iter().all(tokio::task::AbortHandle::is_finished) {
            return;
        }
        tokio::task::spawn_blocking(|| {
            std::process::Command::new("kill")
                .args(["-TERM", &std::process::id().to_string()])
                .status()
                .expect("kill can be run")
        })
        .await
        .expect("kill ran");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
