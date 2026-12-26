//! A bounded reader for the one-JSON-per-data-line dialect used by model APIs.

use futures::{Stream, StreamExt, TryStreamExt, future};
use stonetread_core::{limits::MAX_PAYLOAD_BYTES, model::ModelError};
use tokio::io::AsyncRead;
use tokio_util::codec::{FramedRead, LinesCodec, LinesCodecError};
use tokio_util::io::StreamReader;

#[derive(Debug, PartialEq)]
pub(crate) struct Payload {
    pub(crate) data: String,
    pub(crate) error_event: bool,
}

/// A final Responses event can repeat the entire output. Allow up to the framework's
/// maximum payload size per line, without buffering an entire response or HTTP chunk.
pub(crate) fn payloads(
    response: reqwest::Response,
    mut remaining: Option<usize>,
) -> impl Stream<Item = Result<Payload, ModelError>> {
    let bytes = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .and_then(move |chunk| {
            // Debit before parsing. Empty lines, comments and keepalives also consume bandwidth.
            let result = match &mut remaining {
                Some(left) if chunk.len() > *left => Err(std::io::ErrorKind::FileTooLarge.into()),
                Some(left) => {
                    *left -= chunk.len();
                    Ok(chunk)
                }
                None => Ok(chunk),
            };
            future::ready(result)
        });
    data_lines(StreamReader::new(bytes), MAX_PAYLOAD_BYTES)
}

fn data_lines(
    input: impl AsyncRead,
    limit: usize,
) -> impl Stream<Item = Result<Payload, ModelError>> {
    let mut event = Event::Data;
    FramedRead::new(input, LinesCodec::new_with_max_length(limit)).filter_map(move |line| {
        future::ready(match line {
            Ok(line) => payload_of(line, &mut event).map(Ok),
            Err(LinesCodecError::MaxLineLengthExceeded) => Some(Err(ModelError::Protocol(
                format!("an SSE line exceeded {limit} bytes"),
            ))),
            Err(LinesCodecError::Io(error)) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                Some(Err(ModelError::Protocol("SSE response too large".into())))
            }
            Err(LinesCodecError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidData => {
                Some(Err(ModelError::Protocol(
                    "an SSE line was not UTF-8".into(),
                )))
            }
            Err(LinesCodecError::Io(error)) => Some(Err(ModelError::Transport(error.to_string()))),
        })
    })
}

enum Event {
    Data,
    Error,
    Keepalive,
}

fn payload_of(mut line: String, event: &mut Event) -> Option<Payload> {
    if line.is_empty() {
        *event = Event::Data;
    } else if let Some(name) = line.strip_prefix("event:") {
        *event = match name.trim() {
            "error" => Event::Error,
            "keepalive" => Event::Keepalive,
            _ => Event::Data,
        };
    } else if !matches!(event, Event::Keepalive)
        && let Some(data) = line.strip_prefix("data:")
    {
        let start = 5 + usize::from(data.starts_with(' '));
        if line.len() > start {
            line.drain(..start);
            return Some(Payload {
                data: line,
                error_event: matches!(event, Event::Error),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fragmented_utf8_adjacent_data_and_unterminated_last_line() {
        let bytes = ":keepalive\r\nevent: error\r\ndata: 서울\r\n\r\ndata:\ndata:{}\ndata: [DONE]";
        let chunks = futures::stream::iter(bytes.as_bytes().chunks(1).map(Ok::<_, std::io::Error>));
        let received = data_lines(StreamReader::new(chunks), 32)
            .map_ok(|p| (p.data, p.error_event))
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            received,
            [
                ("서울".into(), true),
                ("{}".into(), false),
                ("[DONE]".into(), false)
            ]
        );
    }

    #[tokio::test]
    async fn an_oversized_or_malformed_line_is_a_protocol_error() {
        let exact = data_lines(&b"data: ok\n"[..], 8)
            .next()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exact.data, "ok");
        for input in [&b"data: abc"[..], b":12345678\n", b"data:\xff\n"] {
            let err = data_lines(input, 8).next().await.unwrap().unwrap_err();
            assert!(matches!(err, ModelError::Protocol(_)));
        }
    }
}
