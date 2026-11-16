//! A terminal "screen" for deskhand: sends what a browser would send (AG-UI `RunAgentInput`
//! bodies) and prints what a screen would see, one line per event.
//!
//! ```text
//! deskhand-cli [--base URL[,URL2]] send    THREAD USER TEXT... [--after N] [--tools]
//! deskhand-cli [--base URL]         post    THREAD USER TEXT...
//! deskhand-cli [--base URL[,URL2]] watch   THREAD USER [--after N] [--reconnect K]
//! deskhand-cli [--base URL]         resume  THREAD USER QUESTION approve|thread|always|reject [--reason R] [--after N]
//! deskhand-cli [--base URL]         answer  THREAD USER QUESTION once|thread|always|reject [--reason R]
//! deskhand-cli [--base URL]         result  THREAD USER TOOL_CALL_ID TEXT... [--after N]
//! deskhand-cli [--base URL]         history THREAD USER
//! deskhand-cli [--base URL]         stop    THREAD USER
//! ```
//!
//! Every event line is `#SEQ TYPE details`; a catch-up event has no sequence number (`#-`).
//! The last line is `END last_seq=N reason=...`.

use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::{Value, json};

struct Opts {
    bases: Vec<String>,
    after: Option<u64>,
    tools: bool,
    reconnect: u32,
    reason: Option<String>,
    raw: bool,
    follow: bool,
    name: Option<String>,
    rest: Vec<String>,
}

fn opts() -> Opts {
    let mut o = Opts {
        bases: vec!["http://127.0.0.1:18081".into()],
        after: None,
        tools: false,
        reconnect: 0,
        reason: None,
        raw: false,
        follow: false,
        name: None,
        rest: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--base" => {
                o.bases = it
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .map(str::to_owned)
                    .collect()
            }
            "--after" => o.after = it.next().and_then(|v| v.parse().ok()),
            "--tools" => o.tools = true,
            "--raw" => o.raw = true,
            "--follow" => o.follow = true,
            "--name" => o.name = it.next(),
            "--reconnect" => o.reconnect = it.next().and_then(|v| v.parse().ok()).unwrap_or(3),
            "--reason" => o.reason = it.next(),
            _ => o.rest.push(a),
        }
    }
    o
}

fn new_id(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{n:x}")
}

fn confirm_address() -> Value {
    json!({
        "name": "confirm_address",
        "description": "Shows the customer the shipping address of an order and asks them to confirm or correct it.",
        "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}, "address": {"type": "string"}}, "required": ["order_id", "address"]}
    })
}

fn body(thread: &str, messages: Vec<Value>, tools: bool, resume: Option<Value>) -> Value {
    let mut b = json!({
        "threadId": thread,
        "runId": new_id("client-run"),
        "messages": messages,
        "tools": if tools { vec![confirm_address()] } else { vec![] },
        "context": [],
        "state": {},
        "forwardedProps": {}
    });
    if let Some(r) = resume {
        b["resume"] = r;
    }
    b
}

fn short(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.len() < s.len() {
        format!("{t}...(+{} bytes)", s.len() - t.len())
    } else {
        t
    }
}

/// One event as a line a person can read.
fn describe(e: &Value) -> String {
    let t = e["type"].as_str().unwrap_or("?");
    let mut d = match t {
        "RUN_STARTED" => format!("run={}", e["runId"].as_str().unwrap_or("")),
        "RUN_FINISHED" => {
            let outcome = &e["outcome"];
            let mut s = format!(
                "run={} outcome={}",
                e["runId"].as_str().unwrap_or(""),
                outcome["type"].as_str().unwrap_or("success")
            );
            if let Some(list) = outcome["interrupts"]
                .as_array()
                .or_else(|| e["interrupts"].as_array())
            {
                for i in list {
                    s.push_str(&format!(
                        " | interrupt id={} reason={} message={:?}",
                        i["id"].as_str().unwrap_or(""),
                        i["reason"].as_str().unwrap_or(""),
                        i["message"].as_str().unwrap_or("")
                    ));
                }
            }
            s
        }
        "RUN_ERROR" => format!(
            "code={} message={:?}",
            e["code"].as_str().unwrap_or(""),
            e["message"].as_str().unwrap_or("")
        ),
        "TEXT_MESSAGE_START" => format!(
            "msg={} role={}",
            e["messageId"].as_str().unwrap_or(""),
            e["role"].as_str().unwrap_or("")
        ),
        "TEXT_MESSAGE_CONTENT" => format!(
            "msg={} {:?}",
            e["messageId"].as_str().unwrap_or(""),
            e["delta"].as_str().unwrap_or("")
        ),
        "TEXT_MESSAGE_END" => format!("msg={}", e["messageId"].as_str().unwrap_or("")),
        "TOOL_CALL_START" => format!(
            "call={} name={}",
            e["toolCallId"].as_str().unwrap_or(""),
            e["toolCallName"].as_str().unwrap_or("")
        ),
        "TOOL_CALL_ARGS" => format!(
            "call={} {}",
            e["toolCallId"].as_str().unwrap_or(""),
            e["delta"].as_str().unwrap_or("")
        ),
        "TOOL_CALL_END" => format!("call={}", e["toolCallId"].as_str().unwrap_or("")),
        "TOOL_CALL_RESULT" => format!(
            "call={} {:?}",
            e["toolCallId"].as_str().unwrap_or(""),
            short(e["content"].as_str().unwrap_or(""), 200)
        ),
        "MESSAGES_SNAPSHOT" => format!("messages={}", e["messages"].as_array().map_or(0, Vec::len)),
        "CUSTOM" => format!(
            "name={} value={}",
            e["name"].as_str().unwrap_or(""),
            short(&e["value"].to_string(), 300)
        ),
        _ => short(&e.to_string(), 300),
    };
    if let Some(m) = e.get("metadata").filter(|m| !m.is_null()) {
        d.push_str(&format!(" metadata={}", short(&m.to_string(), 200)));
    }
    format!("{t} {d}")
}

enum End {
    Clean,
    Broken(String),
    /// The stream ended without an error, but inside a run (RUN_STARTED without its end):
    /// the server let go of the stream (shutdown), not the thread being idle.
    CutInsideRun,
}

/// Reads one SSE response to its end, printing each event. Returns how it ended and the
/// last sequence number it saw.
async fn read_sse(resp: reqwest::Response, last: &mut Option<u64>, raw: bool, t0: Instant) -> End {
    let mut open_run: Option<String> = None;
    let mut buf = String::new();
    let mut stream = resp.bytes_stream();
    let mut id: Option<u64> = None;
    let mut data = String::new();
    loop {
        match stream.next().await {
            None if open_run.is_some() => return End::CutInsideRun,
            None => return End::Clean,
            Some(Err(e)) => return End::Broken(e.to_string()),
            Some(Ok(chunk)) => {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(nl) = buf.find('\n') {
                    let line = buf[..nl].trim_end_matches('\r').to_owned();
                    buf.drain(..=nl);
                    if raw {
                        println!("RAW {line}");
                    }
                    if line.is_empty() {
                        if !data.is_empty() {
                            let ms = t0.elapsed().as_millis();
                            let seq = id.map_or_else(|| "-".to_owned(), |s| s.to_string());
                            match serde_json::from_str::<Value>(&data) {
                                Ok(e) => {
                                    match e["type"].as_str() {
                                        Some("RUN_STARTED") => {
                                            open_run = e["runId"].as_str().map(str::to_owned)
                                        }
                                        Some("RUN_FINISHED" | "RUN_ERROR") => open_run = None,
                                        _ => {}
                                    }
                                    println!("#{seq} +{ms}ms {}", describe(&e));
                                }
                                Err(_) => println!("#{seq} +{ms}ms UNPARSED {}", short(&data, 200)),
                            }
                            if let Some(s) = id {
                                *last = Some(s);
                            }
                        }
                        id = None;
                        data.clear();
                    } else if let Some(v) = line.strip_prefix("id:") {
                        id = v.trim().parse().ok();
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data.push_str(v.strip_prefix(' ').unwrap_or(v));
                    }
                }
            }
        }
    }
}

fn follow_q(follow: bool, has_query: bool) -> &'static str {
    match (follow, has_query) {
        (false, _) => "",
        (true, true) => "&follow=1",
        (true, false) => "?follow=1",
    }
}

async fn print_error(resp: reqwest::Response) -> ! {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    println!("HTTP {status} {text}");
    std::process::exit(2)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let o = opts();
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(n) = &o.name {
        headers.insert("x-user-name", reqwest::header::HeaderValue::from_str(n)?);
    }
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .build()?;
    let t0 = Instant::now();
    let base = o.bases[0].clone();
    let rest = &o.rest;
    let cmd = rest.first().map(String::as_str).unwrap_or("");
    let thread = rest.get(1).cloned().unwrap_or_default();
    let user = rest.get(2).cloned().unwrap_or_default();
    let at = |after: Option<u64>| after.map(|a| format!("?after={a}")).unwrap_or_default();
    let mut last: Option<u64> = o.after;

    let sse_post = |url: String, b: Value| {
        let http = http.clone();
        let user = user.clone();
        async move {
            http.post(url)
                .header("x-user", user)
                .header("accept", "text/event-stream")
                .json(&b)
                .send()
                .await
        }
    };

    let resp = match cmd {
        "send" => {
            let text = rest[3..].join(" ");
            let msg = json!({"id": new_id("msg"), "role": "user", "content": text});
            Some(
                sse_post(
                    format!("{base}/threads/{thread}/runs{}", at(o.after)),
                    body(&thread, vec![msg], o.tools, None),
                )
                .await?,
            )
        }
        "resume" => {
            let q = rest.get(3).cloned().unwrap_or_default();
            let choice = rest.get(4).map(String::as_str).unwrap_or("approve");
            let payload = match choice {
                "approve" => json!({"approved": true}),
                "thread" | "always" => json!({"approved": true, "remember": choice}),
                _ => json!({"approved": false, "reason": o.reason.clone().unwrap_or_default()}),
            };
            let resume = json!([{"interruptId": q, "status": "resolved", "payload": payload}]);
            Some(
                sse_post(
                    format!("{base}/threads/{thread}/runs{}", at(o.after)),
                    body(&thread, vec![], false, Some(resume)),
                )
                .await?,
            )
        }
        "result" => {
            let call = rest.get(3).cloned().unwrap_or_default();
            let text = rest[4..].join(" ");
            let msg = json!({"id": new_id("toolmsg"), "role": "tool", "toolCallId": call, "content": text});
            Some(
                sse_post(
                    format!("{base}/threads/{thread}/runs{}", at(o.after)),
                    body(&thread, vec![msg], true, None),
                )
                .await?,
            )
        }
        "watch" => Some(
            http.get(format!(
                "{base}/threads/{thread}/events{}{}",
                at(o.after),
                follow_q(o.follow, o.after.is_some())
            ))
            .header("x-user", &user)
            .header("accept", "text/event-stream")
            .send()
            .await?,
        ),
        "post" => {
            let text = rest[3..].join(" ");
            let msg = json!({"id": new_id("msg"), "role": "user", "content": text});
            let r = http
                .post(format!("{base}/threads/{thread}/messages"))
                .header("x-user", &user)
                .json(&body(&thread, vec![msg], o.tools, None))
                .send()
                .await?;
            println!("HTTP {} {}", r.status(), r.text().await.unwrap_or_default());
            None
        }
        "answer" => {
            let q = rest.get(3).cloned().unwrap_or_default();
            let choice = rest.get(4).cloned().unwrap_or_else(|| "once".into());
            let r = http
                .post(format!("{base}/threads/{thread}/questions/{q}/answer"))
                .header("x-user", &user)
                .json(&json!({"choice": choice, "reason": o.reason}))
                .send()
                .await?;
            println!("HTTP {} {}", r.status(), r.text().await.unwrap_or_default());
            None
        }
        "history" => {
            let r = http
                .get(format!("{base}/threads/{thread}"))
                .header("x-user", &user)
                .send()
                .await?;
            println!("HTTP {}", r.status());
            println!("{}", r.text().await.unwrap_or_default());
            None
        }
        "stop" => {
            let r = http
                .post(format!("{base}/threads/{thread}/stop"))
                .header("x-user", &user)
                .send()
                .await?;
            println!("HTTP {} {}", r.status(), r.text().await.unwrap_or_default());
            None
        }
        _ => {
            eprintln!("usage: see the top of src/bin/deskhand-cli.rs");
            std::process::exit(64);
        }
    };
    let Some(mut resp) = resp else { return Ok(()) };
    let mut tries = 0u32;
    loop {
        if !resp.status().is_success() {
            print_error(resp).await;
        }
        let end = read_sse(resp, &mut last, o.raw, t0).await;
        let end_text = match &end {
            End::Broken(e) => Some(e.clone()),
            _ => None,
        };
        match end {
            End::Clean => {
                println!(
                    "END last_seq={} reason=clean +{}ms",
                    last.map_or(-1, |s| s as i64),
                    t0.elapsed().as_millis()
                );
                return Ok(());
            }
            End::CutInsideRun | End::Broken(_) => {
                match end_text {
                    Some(e) => println!(
                        "BROKEN {e} last_seq={} +{}ms",
                        last.map_or(-1, |s| s as i64),
                        t0.elapsed().as_millis()
                    ),
                    None => println!(
                        "CUT the stream ended cleanly inside a run last_seq={} +{}ms",
                        last.map_or(-1, |s| s as i64),
                        t0.elapsed().as_millis()
                    ),
                }
                if tries >= o.reconnect {
                    println!(
                        "END last_seq={} reason=broken +{}ms",
                        last.map_or(-1, |s| s as i64),
                        t0.elapsed().as_millis()
                    );
                    return Ok(());
                }
            }
        }
        // Reconnect as an EventSource does: GET /events with Last-Event-ID, to the next base.
        loop {
            tries += 1;
            let b = &o.bases[(tries as usize) % o.bases.len()];
            tokio::time::sleep(Duration::from_millis(500)).await;
            let mut req = http
                .get(format!(
                    "{b}/threads/{thread}/events{}",
                    follow_q(o.follow, false)
                ))
                .header("x-user", &user);
            if let Some(s) = last {
                req = req.header("last-event-id", s.to_string());
            }
            println!(
                "RECONNECT to {b} last-event-id={} +{}ms",
                last.map_or(-1, |s| s as i64),
                t0.elapsed().as_millis()
            );
            match req.send().await {
                Ok(r) => {
                    resp = r;
                    break;
                }
                Err(e) => {
                    println!("RECONNECT failed: {e}");
                    if tries >= o.reconnect + 5 {
                        println!(
                            "END last_seq={} reason=gave-up",
                            last.map_or(-1, |s| s as i64)
                        );
                        return Ok(());
                    }
                }
            }
        }
    }
}
