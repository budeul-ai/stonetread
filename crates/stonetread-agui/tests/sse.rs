//! Group H, and a11: SSE frames, the response, `Last-Event-ID`.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::IntoResponse;
use futures::StreamExt;
use stonetread_agui::{frame, last_event_id, sse};
use stonetread_core::{RunStatus, Subscribe};
use support::{Log, subscriptions, text, until};

/// One finished run whose text holds a line break.
async fn one_run(log: &Log) {
    log.person("u1", "hi", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(&mut run, &text("m1", &["첫 줄\n둘째 줄"])).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
}

#[tokio::test]
async fn a11_sse_frames_carry_the_event_seq_as_id() {
    let log = Log::new();
    one_run(&log).await;
    let head = log.head().await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut stored = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    let frames = until(&mut stored, head).await;
    let first = frame(&frames[0]);
    assert!(first.starts_with("id: 1\ndata: {"), "{first}");
    assert!(first.contains(r#""type":"RUN_STARTED""#), "{first}");
    assert!(first.ends_with("}\n\n"), "{first}");

    let mut joined = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let catch_up = until(&mut joined, head).await;
    assert!(
        frame(&catch_up[0]).starts_with("data: "),
        "no id: inside a catch-up"
    );
    assert!(
        frame(&catch_up[3]).starts_with(&format!("id: {head}\ndata: ")),
        "the last carries the position"
    );
}

#[tokio::test]
async fn h1_a_frame_is_an_id_line_and_the_librarys_data_frame() {
    let log = Log::new();
    one_run(&log).await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    let frames = until(&mut subscription, log.head().await).await;
    let content = frames
        .iter()
        .find(|frame| frame.known_event().event_type().as_str() == "TEXT_MESSAGE_CONTENT")
        .unwrap();
    let seq = content.seq.unwrap();
    let stored = log
        .store
        .events(&log.thread, seq - 1, Some(seq), 1)
        .await
        .unwrap();
    let compact = stored[0].payload.to_string();
    assert!(compact.contains(r"첫 줄\n둘째 줄"));
    assert_eq!(
        frame(content),
        format!("id: {seq}\n{}", ag_ui::encode::sse::frame(&compact))
    );
}

#[tokio::test]
async fn h2_the_response_has_the_sse_headers() {
    let log = Log::new();
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let response = sse(subscription).into_response();
    let headers = response.headers();
    assert_eq!(headers[header::CONTENT_TYPE], "text/event-stream");
    assert_eq!(
        headers[header::CACHE_CONTROL],
        "no-cache, no-store, no-transform"
    );
    assert_eq!(headers["x-accel-buffering"], "no");
}

#[tokio::test(start_paused = true)]
async fn h3_silence_sends_a_keep_alive_comment() {
    let log = Log::new();
    one_run(&log).await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let mut body = sse(subscription)
        .into_response()
        .into_body()
        .into_data_stream();
    for _ in 0..4 {
        let chunk = body.next().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&chunk).contains("data: "));
    }
    let started = tokio::time::Instant::now();
    let chunk = body.next().await.unwrap().unwrap();
    assert_eq!(chunk, ag_ui::encode::sse::comment("keep-alive").as_bytes());
    assert!(started.elapsed() >= Duration::from_secs(15));
}

async fn serve(
    subscriptions: stonetread_agui::Subscriptions,
    thread: stonetread_core::ExecutionScope,
    until_idle: bool,
) -> String {
    let app = axum::Router::new().route(
        "/events",
        axum::routing::get(move || {
            let subscriptions = subscriptions.clone();
            let thread = thread.clone();
            async move {
                let at = if until_idle {
                    Subscribe::join().until_idle()
                } else {
                    Subscribe::join()
                };
                sse(subscriptions.subscribe(&thread, at).await.unwrap())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/events")
}

/// The `(id, data)` pairs of an SSE body.
fn sse_lines(body: &str) -> Vec<(Option<u64>, String)> {
    body.split("\n\n")
        .filter(|block| !block.is_empty())
        .map(|block| {
            let mut id = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("id: ") {
                    id = value.parse().ok();
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data.push_str(value);
                }
            }
            (id, data)
        })
        .collect()
}

#[tokio::test]
async fn h4_the_response_ends_with_the_subscription() {
    let log = Log::new();
    one_run(&log).await;
    let head = log.head().await;
    let (_tailer, subscriptions) = support::fast_subscriptions(&log.store);
    let url = serve(subscriptions, log.thread.clone(), true).await;
    let body = tokio::time::timeout(Duration::from_secs(5), async {
        reqwest::get(&url).await.unwrap().text().await.unwrap()
    })
    .await
    .expect("the body ends");
    let lines = sse_lines(&body);
    assert_eq!(
        lines.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [None, None, None, Some(head)]
    );
    assert!(lines[0].1.contains("RUN_STARTED"));
}

#[tokio::test]
async fn h5_close_ends_open_responses() {
    let log = Log::new();
    one_run(&log).await;
    let (_tailer, subscriptions) = support::fast_subscriptions(&log.store);
    let url = serve(subscriptions.clone(), log.thread.clone(), false).await;
    let response = reqwest::get(&url).await.unwrap();
    let mut body = response.bytes_stream();
    let first = body.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("RUN_STARTED"));
    subscriptions.close();
    let rest = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(chunk) = body.next().await {
            chunk.unwrap();
        }
    })
    .await;
    assert!(rest.is_ok(), "the body ended");
}

#[test]
fn h6_last_event_id_reads_the_header_into_a_position() {
    let read = |values: &[&[u8]]| {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("last-event-id", HeaderValue::from_bytes(value).unwrap());
        }
        last_event_id(&headers)
    };
    assert_eq!(read(&[b"42"]), Some(42));
    assert_eq!(read(&[b" 42 "]), Some(42));
    assert_eq!(read(&[]), None);
    assert_eq!(read(&[b""]), None);
    assert_eq!(read(&[b"abc"]), None);
    assert_eq!(read(&[b"-1"]), None);
    assert_eq!(read(&[b"4.2"]), None);
    assert_eq!(read(&["사십이".as_bytes()]), None);
    assert_eq!(read(&[b"+42"]), None);
    assert_eq!(read(&[b"7", b"9"]), Some(7));
}
