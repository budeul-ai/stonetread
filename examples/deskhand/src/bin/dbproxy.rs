//! A TCP proxy between deskhand and MySQL that can make the database slow, for scenario S8.
//! It never touches the database itself: it only holds bytes back.
//!
//! ```text
//! dbproxy [--listen 127.0.0.1:18090] [--to 127.0.0.1:3316] [--control 127.0.0.1:18091]
//! curl -X POST 'http://127.0.0.1:18091/stall?ms=5000'   # hold all traffic for 5 s from now
//! curl -X POST 'http://127.0.0.1:18091/delay?ms=200'    # delay every chunk by 200 ms
//! curl -X POST 'http://127.0.0.1:18091/clear'
//! curl 'http://127.0.0.1:18091/stats'
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Default)]
struct Ctl {
    stall_until_ms: AtomicU64,
    delay_ms: AtomicU64,
    connections: AtomicU64,
    bytes: AtomicU64,
    held_chunks: AtomicU64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn hold(ctl: &Ctl) {
    let mut held = false;
    loop {
        let until = ctl.stall_until_ms.load(Ordering::Relaxed);
        let now = now_ms();
        if until <= now {
            break;
        }
        if !held {
            ctl.held_chunks.fetch_add(1, Ordering::Relaxed);
            held = true;
        }
        tokio::time::sleep(Duration::from_millis((until - now).min(50))).await;
    }
    let d = ctl.delay_ms.load(Ordering::Relaxed);
    if d > 0 {
        tokio::time::sleep(Duration::from_millis(d)).await;
    }
}

async fn pipe(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    ctl: Arc<Ctl>,
) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        hold(&ctl).await;
        if to.write_all(&buf[..n]).await.is_err() {
            break;
        }
        ctl.bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    let _ = to.shutdown().await;
}

#[derive(serde::Deserialize)]
struct Ms {
    ms: Option<u64>,
}

async fn stall(State(ctl): State<Arc<Ctl>>, Query(q): Query<Ms>) -> &'static str {
    ctl.stall_until_ms
        .store(now_ms() + q.ms.unwrap_or(5000), Ordering::Relaxed);
    "stalled\n"
}

async fn delay(State(ctl): State<Arc<Ctl>>, Query(q): Query<Ms>) -> &'static str {
    ctl.delay_ms.store(q.ms.unwrap_or(0), Ordering::Relaxed);
    "delayed\n"
}

async fn clear(State(ctl): State<Arc<Ctl>>) -> &'static str {
    ctl.stall_until_ms.store(0, Ordering::Relaxed);
    ctl.delay_ms.store(0, Ordering::Relaxed);
    "cleared\n"
}

async fn stats(State(ctl): State<Arc<Ctl>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "connections": ctl.connections.load(Ordering::Relaxed),
        "bytes": ctl.bytes.load(Ordering::Relaxed),
        "held_chunks": ctl.held_chunks.load(Ordering::Relaxed),
        "stalled_for_ms": ctl.stall_until_ms.load(Ordering::Relaxed).saturating_sub(now_ms()),
        "delay_ms": ctl.delay_ms.load(Ordering::Relaxed),
    }))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (mut listen, mut to, mut control) = (
        "127.0.0.1:18090".to_owned(),
        "127.0.0.1:3316".to_owned(),
        "127.0.0.1:18091".to_owned(),
    );
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--listen" => listen = it.next().unwrap_or(listen),
            "--to" => to = it.next().unwrap_or(to),
            "--control" => control = it.next().unwrap_or(control),
            _ => {}
        }
    }
    let ctl = Arc::new(Ctl::default());
    let app = Router::new()
        .route("/stall", post(stall))
        .route("/delay", post(delay))
        .route("/clear", post(clear))
        .route("/stats", get(stats))
        .with_state(ctl.clone());
    let control_listener = TcpListener::bind(&control).await?;
    tokio::spawn(async move {
        let _ = axum::serve(control_listener, app).await;
    });
    let listener = TcpListener::bind(&listen).await?;
    eprintln!("dbproxy {listen} -> {to}, control on {control}");
    loop {
        let (client, _) = listener.accept().await?;
        let ctl = ctl.clone();
        let to = to.clone();
        tokio::spawn(async move {
            let Ok(server) = TcpStream::connect(&to).await else {
                return;
            };
            ctl.connections.fetch_add(1, Ordering::Relaxed);
            let _ = client.set_nodelay(true);
            let _ = server.set_nodelay(true);
            let (cr, cw) = client.into_split();
            let (sr, sw) = server.into_split();
            let a = tokio::spawn(pipe(cr, sw, ctl.clone()));
            let b = tokio::spawn(pipe(sr, cw, ctl));
            let _ = tokio::join!(a, b);
        });
    }
}
