//! Sorting what rmcp reports into the toolset's outcomes (skills-and-toolsets.md "`Toolset`
//! trait", the table of calls without a result; the lead's rulings in the phase 8 brief).
//!
//! rmcp does not say whether a request went out. The rules here derive it: a connection that
//! was never made, a start that failed, a refusal before anything ran are "not sent"; anything
//! that may have reached the server and gave no usable answer is "unknown". The messages are
//! shown to the model and to people, so they carry no address, header or credential; the detail
//! goes to the log.

use rmcp::service::ClientInitializeError;
use rmcp::transport::DynamicTransportError;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use stonetread_core::ToolsetCallError;

use crate::connect::not_followed;

/// How a failed step came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Nothing ran on the server: the call did not happen. `TOOLSET_UNAVAILABLE`.
    NotSent(String),
    /// Not sent either, because the server did not answer: no connection, a start that timed
    /// out, 429, 503. `TOOLSET_UNAVAILABLE`. Only this and `Unknown` let a listing fall back on
    /// the last list ("규칙", "서버가 답이 없어도 run은 시작한다"; review F1).
    NoAnswer(String),
    /// It may have reached the server, and no usable answer came. The call becomes `unknown`.
    Unknown(String),
    /// The server refused the credentials. `ask_again`: a 401, after which the application is
    /// asked once more; a 403 is final (the account lacks the permission).
    Unauthorized { message: String, ask_again: bool },
    /// The server does not have the tool any more. `TOOLSET_TOOL_CHANGED`.
    ToolGone(String),
}

impl Failure {
    /// The server gave no answer: a listing may use the last list this credential read.
    pub(crate) fn server_did_not_answer(&self) -> bool {
        matches!(self, Self::NoAnswer(_) | Self::Unknown(_))
    }

    pub(crate) fn into_error(self) -> ToolsetCallError {
        match self {
            Self::NotSent(message) | Self::NoAnswer(message) => ToolsetCallError::NotSent(message),
            Self::Unknown(message) => ToolsetCallError::Unknown(message),
            Self::Unauthorized { message, .. } => ToolsetCallError::Unauthorized(message),
            Self::ToolGone(message) => ToolsetCallError::ToolChanged(message),
        }
    }
}

const REFUSED_401: &str = "the tool server refused the credentials (HTTP 401)";
const REFUSED_403: &str =
    "the tool server refused the request: the account lacks the permission (HTTP 403)";

/// The error rmcp's reqwest backend reports, if it is one.
fn http_error(error: &DynamicTransportError) -> Option<&StreamableHttpError<reqwest::Error>> {
    error
        .error
        .downcast_ref::<StreamableHttpError<reqwest::Error>>()
}

/// rmcp's limit on a success answer's body (rmcp 3.10.0, `MAX_JSON_RESPONSE_SIZE`) and on one
/// SSE event (`DEFAULT_MAX_SSE_EVENT_SIZE`). A refusal's body is cut off at 64 KiB instead.
pub(crate) const SUCCESS_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// Whether a success answer was larger than rmcp's 16 MiB limit: the tool ran and its result
/// cannot be read (ruling 4). A refusal whose body is over rmcp's 64 KiB limit for error bodies
/// is not this (review F2).
pub(crate) fn is_too_large(error: &DynamicTransportError) -> bool {
    matches!(
        http_error(error),
        Some(StreamableHttpError::ResponseBodyTooLarge { max_size }) if *max_size >= SUCCESS_BODY_LIMIT
    )
}

/// Which request an error belongs to: a tool call, or a listing or a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Call,
    Other,
}

/// Sorts an error of the Streamable HTTP transport.
pub(crate) fn sort_transport(error: &DynamicTransportError, step: Step) -> Failure {
    tracing::debug!(error = %error, "MCP transport error");
    let Some(http) = http_error(error) else {
        return Failure::Unknown("the connection to the tool server failed".into());
    };
    match http {
        StreamableHttpError::AuthRequired(_) => Failure::Unauthorized {
            message: REFUSED_401.into(),
            ask_again: true,
        },
        StreamableHttpError::InsufficientScope(_) => Failure::Unauthorized {
            message: REFUSED_403.into(),
            ask_again: false,
        },
        // Only when rmcp's own reopen-and-send-again failed: the server never ran the request
        // (skills-and-toolsets.md "MCP에서 쓰는 것", "세션").
        StreamableHttpError::SessionExpired | StreamableHttpError::ReinitializationFailed(_) => {
            Failure::NotSent(
                "the tool server lost the session and a new one could not be opened".into(),
            )
        }
        // rmcp: "the server may have processed the POST".
        StreamableHttpError::SessionRecoveryTimeout => {
            Failure::Unknown("the tool server's session was replaced while the call was out".into())
        }
        // Ruling 2: 429 says the server did not take the request. Review Q1: a 503 answer to a
        // call may come from a proxy that already passed the call on, so it is unknown unless
        // it says when to try again; at a listing or a start a 503 is a server that did not
        // answer. For 500, 502 and 504 a proxy may have passed it on or the server failed part
        // way.
        StreamableHttpError::HttpStatus(status)
            if status.status == 429
                || (status.status == 503
                    && (step == Step::Other || status.retry_after.is_some())) =>
        {
            Failure::NoAnswer(format!(
                "the tool server is busy or unavailable (HTTP {})",
                status.status
            ))
        }
        StreamableHttpError::HttpStatus(status) if status.status == 503 => Failure::Unknown(
            "the tool server answered HTTP 503, and a proxy in front of it may have passed the call on"
                .into(),
        ),
        StreamableHttpError::HttpStatus(status) => Failure::Unknown(format!(
            "the tool server failed (HTTP {}) and may have run the call",
            status.status
        )),
        // The TCP or TLS connection was never made, so no byte of the request went out.
        StreamableHttpError::Client(error) if error.is_connect() => {
            Failure::NoAnswer("could not connect to the tool server".into())
        }
        // The server answered with a redirect the client does not follow; nothing ran there.
        StreamableHttpError::Client(error) if error.is_redirect() => {
            Failure::NotSent(not_followed(error).map_or_else(
                || "the tool server answered with a redirect that is not followed; use the final address".to_owned(),
                |reason| reason.to_string(),
            ))
        }
        StreamableHttpError::Client(_) => {
            Failure::Unknown("the connection to the tool server broke before its answer".into())
        }
        StreamableHttpError::ReservedHeaderConflict(_)
        | StreamableHttpError::TransportChannelClosed => {
            Failure::NotSent("the request to the tool server could not be made".into())
        }
        StreamableHttpError::UnexpectedServerResponse(text) => sort_status_text(text),
        // Review F2: rmcp reads at most 64 KiB of a refusal (a 3xx or a 4xx without a usable
        // body; 429 and 5xx keep their status) and then gives no status. A refusal ran
        // nothing, so it is not sent. The gap rmcp leaves: a 401 or 403 without a challenge and
        // with a body over 64 KiB is not sent rather than asked again; the next call asks the
        // application anyway.
        StreamableHttpError::ResponseBodyTooLarge { max_size } if *max_size < SUCCESS_BODY_LIMIT => {
            Failure::NotSent(
                "the tool server refused the request, and its error page was too large to read"
                    .into(),
            )
        }
        _ => Failure::Unknown("the tool server's answer could not be read".into()),
    }
}

/// rmcp reports a 4xx without a JSON-RPC body as the text "HTTP {status} {reason}: {body}".
fn sort_status_text(text: &str) -> Failure {
    let status = text
        .strip_prefix("HTTP ")
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse::<u16>().ok());
    match status {
        Some(401) => Failure::Unauthorized {
            message: REFUSED_401.into(),
            ask_again: true,
        },
        Some(403) => Failure::Unauthorized {
            message: REFUSED_403.into(),
            ask_again: false,
        },
        // Refused before anything ran.
        Some(status) if (400..500).contains(&status) => Failure::NotSent(format!(
            "the tool server refused the request (HTTP {status})"
        )),
        // A redirect the client does not follow: another origin, or not 307/308 (connect.rs).
        // Nothing ran there (review F2, F11).
        Some(status) if (300..400).contains(&status) => Failure::NotSent(format!(
            "the tool server answered with a redirect (HTTP {status}) that is not followed; use the final address"
        )),
        // A success status with a body that is not JSON-RPC: the server may have run the call.
        _ => Failure::Unknown("the tool server's answer could not be read".into()),
    }
}

/// Sorts a failed start. A start sends no tool call, so nothing is "unknown" here: what would
/// be unknown for a call is a server that did not answer the start.
pub(crate) fn sort_start(error: &ClientInitializeError) -> Failure {
    match error {
        ClientInitializeError::TransportError { error, .. } => {
            match sort_transport(error, Step::Other) {
                Failure::Unknown(_) => {
                    Failure::NoAnswer("the tool server did not complete the MCP start".into())
                }
                other => other,
            }
        }
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => sort_start(fallback),
        ClientInitializeError::ConnectionClosed(_) => {
            Failure::NoAnswer("the tool server did not complete the MCP start".into())
        }
        other => {
            tracing::debug!(error = %other, "MCP start failed");
            Failure::NotSent("the tool server did not complete the MCP start".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_401_without_a_challenge_asks_the_application_again() {
        assert_eq!(
            sort_status_text("HTTP 401 Unauthorized: no"),
            Failure::Unauthorized {
                message: REFUSED_401.into(),
                ask_again: true
            }
        );
    }

    #[test]
    fn a_403_without_a_challenge_is_final() {
        assert!(matches!(
            sort_status_text("HTTP 403 Forbidden: no"),
            Failure::Unauthorized {
                ask_again: false,
                ..
            }
        ));
    }

    #[test]
    fn another_4xx_is_not_sent() {
        assert_eq!(
            sort_status_text("HTTP 404 Not Found: <html>"),
            Failure::NotSent("the tool server refused the request (HTTP 404)".into())
        );
    }

    #[test]
    fn an_unreadable_success_is_unknown() {
        assert!(matches!(
            sort_status_text("could not parse JSON response"),
            Failure::Unknown(_)
        ));
    }

    #[test]
    fn unauthorized_becomes_toolset_unauthorized() {
        let error = Failure::Unauthorized {
            message: REFUSED_403.into(),
            ask_again: false,
        }
        .into_error();
        assert_eq!(
            error.code(),
            Some(stonetread_core::ErrorCode::ToolsetUnauthorized)
        );
    }
}
