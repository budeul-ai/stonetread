//! Server-sent events framing.
//!
//! Each event goes out as `id: <seq>` and `data: <the AG-UI event as JSON>`. The `id` is
//! what makes reconnecting exact: a browser's `EventSource` sends the last id it received
//! as `Last-Event-ID`, and the server continues from [`Cursor::After`] of it.
//!
//! [`Cursor::After`]: crate::Cursor::After

use crate::hub::Sequenced;

/// The media type of the stream.
pub const MEDIA_TYPE: &str = "text/event-stream";

/// A comment frame. Sent on an idle stream so that proxies keep the connection open.
pub const KEEP_ALIVE: &str = ": keep-alive\n\n";

/// One event as a frame.
#[must_use]
pub fn frame(event: &Sequenced) -> String {
    // JSON written by serde_json has no raw line breaks, so the payload is one `data:` line.
    let data = serde_json::to_string(&event.event).unwrap_or_else(|error| {
        tracing::error!(seq = event.seq, %error, "an event could not be written as JSON");
        "{}".to_owned()
    });
    format!("id: {}\ndata: {data}\n\n", event.seq)
}

/// The seq in a `Last-Event-ID` header, when it holds one.
#[must_use]
pub fn last_event_id(header: Option<&str>) -> Option<u64> {
    header?.trim().parse().ok()
}

#[cfg(feature = "axum")]
mod response {
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{HeaderValue, header};
    use axum::response::Response;
    use futures::{Stream, StreamExt};

    use super::{KEEP_ALIVE, MEDIA_TYPE, frame};
    use crate::hub::Sequenced;

    /// An HTTP response that streams events as they come, with a comment every
    /// `keep_alive` while nothing else is sent. The response ends when the stream does.
    ///
    /// Dropping the response only ends this client's subscription. A run goes on without
    /// it; stopping a run is a request of its own.
    pub fn response<S>(events: S, keep_alive: Duration) -> Response
    where
        S: Stream<Item = Arc<Sequenced>> + Send + 'static,
    {
        let frames = async_stream::stream! {
            let mut events = std::pin::pin!(events);
            loop {
                tokio::select! {
                    event = events.next() => match event {
                        Some(event) => yield Ok::<_, Infallible>(frame(&event)),
                        None => break,
                    },
                    () = tokio::time::sleep(keep_alive) => yield Ok(KEEP_ALIVE.to_owned()),
                }
            }
        };
        let mut response = Response::new(Body::from_stream(frames));
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(MEDIA_TYPE));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store, no-transform"));
        // Tells nginx-style proxies not to hold the stream back to fill a buffer.
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        response
    }
}

#[cfg(feature = "axum")]
pub use response::response;

#[cfg(test)]
mod tests {
    use ag_ui::Event;

    use super::*;

    #[test]
    fn a_frame_carries_the_seq_and_one_line_of_json() {
        let event = Sequenced {
            seq: 42,
            run: None,
            event: Event::text_message_content("m-1", "첫 줄\n둘째 줄"),
        };
        assert_eq!(
            frame(&event),
            "id: 42\ndata: {\"type\":\"TEXT_MESSAGE_CONTENT\",\"messageId\":\"m-1\",\"delta\":\"첫 줄\\n둘째 줄\"}\n\n"
        );
    }

    #[test]
    fn reads_the_last_event_id() {
        assert_eq!(last_event_id(Some(" 17 ")), Some(17));
        assert_eq!(last_event_id(Some("abc")), None);
        assert_eq!(last_event_id(None), None);
    }
}
