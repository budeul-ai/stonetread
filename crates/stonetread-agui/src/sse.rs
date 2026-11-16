//! Server-sent events (output.md "이벤트 기록": "SSE의 `id:`가 이 이벤트 순번이다"; api.md
//! `agui::sse(subscription)`; phase 5 review §5 and §8 item 3).
//!
//! The stored text is sent as it is, so a later library that decodes differently cannot change
//! what goes out; the library writes no `id:`, so this module does.

use std::convert::Infallible;
use std::pin::Pin;

use ag_ui::encode::sse;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use futures::{Stream, StreamExt};

use crate::KEEP_ALIVE;
use crate::subscribe::{Frame, Subscription};

/// One frame as SSE text: `id: <seq>\n` when the frame has a sequence number, then
/// `encode::sse::frame(<text>)`, where the text is the stored payload as compact JSON for a
/// stored event and the event as compact JSON for a catch-up event.
#[must_use]
pub fn frame(frame: &Frame) -> String {
    let text = match frame.payload() {
        Some(payload) => payload.to_string(),
        None => crate::wire::text(&frame.event),
    };
    let data = sse::frame(&text);
    match frame.seq {
        Some(seq) => format!("id: {seq}\n{data}"),
        None => data,
    }
}

/// An axum response streaming a subscription; `encode::sse::comment("keep-alive")` every 15 s
/// of silence keeps proxies from closing it. It ends when the subscription ends; an `Err` item
/// ends it too (logged). Dropping it ends only this subscriber; the runs go on (output.md "웹이
/// 할 일" 4).
#[must_use]
pub fn sse(subscription: Subscription) -> Sse {
    let thread_id = subscription.thread_id().clone();
    let body = async_stream::stream! {
        let mut subscription = subscription;
        loop {
            tokio::select! {
                next = subscription.next() => match next {
                    Some(Ok(next)) => yield Ok::<String, Infallible>(frame(&next)),
                    Some(Err(error)) => {
                        tracing::warn!(thread = %thread_id, %error, "a subscription failed; its SSE response ends");
                        break;
                    }
                    None => break,
                },
                () = tokio::time::sleep(KEEP_ALIVE) => yield Ok(sse::comment("keep-alive")),
            }
        }
    };
    Sse {
        body: Box::pin(body),
    }
}

/// An SSE response of one subscription; see [`sse()`].
pub struct Sse {
    body: Pin<Box<dyn Stream<Item = Result<String, Infallible>> + Send>>,
}

impl std::fmt::Debug for Sse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sse").finish_non_exhaustive()
    }
}

impl IntoResponse for Sse {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::from_stream(
            self.body.map(|text| text.map(String::into_bytes)),
        ));
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(ag_ui::SSE_MEDIA_TYPE),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store, no-transform"),
        );
        // Tells nginx-style proxies not to hold the stream back to fill a buffer.
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        response
    }
}

/// The position a reconnecting client asks for in its `Last-Event-ID` header, so a handler
/// turns a reconnect into `Subscribe::after(n)` in one line. The first `Last-Event-ID` value,
/// surrounding spaces trimmed, read as a decimal `u64`; `None` when the header is absent, not
/// visible ASCII, empty, or not such a number.
#[must_use]
pub fn last_event_id(headers: &HeaderMap) -> Option<u64> {
    let value = headers.get("last-event-id")?.to_str().ok()?.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}
