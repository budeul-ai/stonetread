//! A hand-written HTTP/1.1 server on a raw socket. Unlike an rmcp server it can answer the way
//! other SDKs do, or misbehave on purpose: never answer, close the connection after reading
//! the request, send half a body, or an SSE stream that ends before its result.

// Test setup: a failure here is a broken test, and the panic says where.
#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

/// One request as the raw server read it.
#[derive(Clone, Debug)]
pub struct RawRequest {
    pub http_method: String,
    pub path: String,
    pub rpc_method: String,
    pub id: Value,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl RawRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// What the raw server does with one request.
pub enum Raw {
    /// Answer with this status, these extra headers and this body.
    Respond(u16, Vec<(&'static str, String)>, String),
    /// Read the request and never answer; keep the connection open.
    Hang,
    /// Read the request and close the connection without a byte of answer.
    Close,
    /// Send the status line and half of a body, then close.
    PartialThenClose,
    /// Send headers and a partial JSON body, then either hang or disconnect.
    PartialBody {
        headers: Vec<(&'static str, String)>,
        hang: bool,
    },
    /// Answer `200 text/event-stream`, write these frames, then close the connection.
    SseThenClose(Vec<String>),
    /// Wait this long, then answer as the inner one says.
    Later(std::time::Duration, Box<Raw>),
    /// Hold a response until the test releases it, independently of wall time.
    After(Arc<tokio::sync::Notify>, Box<Raw>),
}

impl Raw {
    pub fn json(status: u16, body: &Value) -> Self {
        Self::Respond(
            status,
            vec![("content-type", "application/json".into())],
            body.to_string(),
        )
    }

    pub fn result(id: &Value, result: &Value) -> Self {
        Self::json(200, &json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    pub fn rpc_error(status: u16, id: &Value, code: i32, message: &str) -> Self {
        Self::json(
            status,
            &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        )
    }

    /// A 2026-07-28 `server/discover` result.
    pub fn discover(id: &Value) -> Self {
        Self::result(
            id,
            &json!({
                "resultType": "complete",
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}},
                "ttlMs": 0,
                "cacheScope": "private",
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "raw", "version": "1"}}
            }),
        )
    }

    pub fn tool_text(id: &Value, text: &str) -> Self {
        Self::result(
            id,
            &json!({"resultType": "complete", "content": [{"type": "text", "text": text}]}),
        )
    }

    /// `202 Accepted` with no body: the answer to a notification.
    pub fn accepted() -> Self {
        Self::Respond(202, vec![], String::new())
    }

    /// One SSE frame carrying a JSON-RPC message, with an event id when one is given.
    pub fn sse_frame(id: Option<&str>, message: &Value) -> String {
        match id {
            Some(id) => format!("id: {id}\ndata: {message}\n\n"),
            None => format!("data: {message}\n\n"),
        }
    }
}

/// A running raw server. Stops when dropped.
pub struct RawServer {
    pub url: String,
    pub seen: Arc<Mutex<Vec<RawRequest>>>,
    ct: CancellationToken,
}

impl RawServer {
    pub fn count(&self, rpc_method: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.rpc_method == rpc_method)
            .count()
    }

    pub fn requests(&self) -> Vec<RawRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for RawServer {
    fn drop(&mut self) {
        self.ct.cancel();
    }
}

type Script = Arc<dyn Fn(&RawRequest) -> Raw + Send + Sync>;

pub async fn raw_server(script: impl Fn(&RawRequest) -> Raw + Send + Sync + 'static) -> RawServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let ct = CancellationToken::new();
    let script: Script = Arc::new(script);
    let path: Arc<str> = format!("/mcp/{}", super::next_path()).into();
    tokio::spawn({
        let (seen, ct, path) = (seen.clone(), ct.clone(), path.clone());
        async move {
            loop {
                let stream = tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => stream,
                        Err(_) => break,
                    },
                    () = ct.cancelled() => break,
                };
                tokio::spawn(serve(
                    stream,
                    script.clone(),
                    seen.clone(),
                    ct.clone(),
                    path.clone(),
                ));
            }
        }
    });
    RawServer {
        url: format!("http://{addr}{path}"),
        seen,
        ct,
    }
}

async fn read_request(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<RawRequest> {
    let head_end = loop {
        if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or("").split(' ');
    let http_method = request_line.next().unwrap_or("").to_owned();
    let path = request_line.next().unwrap_or("").to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    while buffer.len() < head_end + length {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    }
    let body: Value =
        serde_json::from_slice(&buffer[head_end..head_end + length]).unwrap_or(Value::Null);
    buffer.drain(..head_end + length);
    Some(RawRequest {
        http_method,
        path,
        rpc_method: body
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        id: body.get("id").cloned().unwrap_or(Value::Null),
        headers,
        body,
    })
}

async fn serve(
    mut stream: TcpStream,
    script: Script,
    seen: Arc<Mutex<Vec<RawRequest>>>,
    ct: CancellationToken,
    path: Arc<str>,
) {
    let mut buffer = Vec::new();
    while let Some(request) = read_request(&mut stream, &mut buffer).await {
        // A client of another test that sends to a port this server took over.
        if request.path != *path {
            return;
        }
        seen.lock().unwrap().push(request.clone());
        let mut answer = script(&request);
        loop {
            match answer {
                Raw::Later(wait, then) => tokio::select! {
                    () = tokio::time::sleep(wait) => answer = *then,
                    () = ct.cancelled() => return,
                },
                Raw::After(release, then) => tokio::select! {
                    () = release.notified() => answer = *then,
                    () = ct.cancelled() => return,
                },
                _ => break,
            }
        }
        match answer {
            Raw::Respond(status, headers, body) => {
                let mut response =
                    format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n", body.len());
                for (name, value) in headers {
                    let _ = write!(response, "{name}: {value}\r\n");
                }
                response.push_str("\r\n");
                response.push_str(&body);
                if stream.write_all(response.as_bytes()).await.is_err() {
                    return;
                }
            }
            Raw::Hang => {
                ct.cancelled().await;
                return;
            }
            Raw::Close => return,
            Raw::PartialBody { headers, hang } => {
                let mut head = String::from(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 500\r\n",
                );
                for (name, value) in headers {
                    let _ = write!(head, "{name}: {value}\r\n");
                }
                head.push_str("\r\n{");
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.flush().await;
                if hang {
                    ct.cancelled().await;
                }
                return;
            }
            Raw::PartialThenClose => {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 500\r\n\r\n{\"jsonrpc\":\"2.0\",")
                    .await;
                let _ = stream.flush().await;
                return;
            }
            Raw::SseThenClose(frames) => {
                // No content-length: the body ends when the connection closes (HTTP/1.1).
                let mut response = String::from(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n",
                );
                for frame in frames {
                    response.push_str(&frame);
                }
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
                return;
            }
            Raw::Later(..) | Raw::After(..) => unreachable!("waited for above"),
        }
    }
}
