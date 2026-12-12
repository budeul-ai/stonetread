//! Repeatable end-to-end timings with the real HTTP transport.
//! Run with `cargo test -p stonetread-mcp --release --test cache_performance -- --ignored --nocapture`.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Instant;

use futures::future::join_all;
use rmcp::model::CacheScope;
use stonetread_core::Toolset;
use support::{run_start, server, toolset};

#[ignore = "local cache performance comparison over loopback HTTP"]
#[tokio::test]
async fn listing_cost() {
    let start = run_start("alice");
    for round in 0..7 {
        let server = server().await;
        *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
        *server.state.list_cache_scope.lock().unwrap() = Some(CacheScope::Public);
        let set = toolset(&server.url).build().unwrap();
        let then = Instant::now();
        let batch = join_all((0..32).map(|_| set.list_tools(&start))).await;
        let cold_us = then.elapsed().as_micros();
        let calls = server.state.list_calls();
        for r in batch {
            assert_eq!(r.unwrap().tools.len(), 5);
        }
        let then = Instant::now();
        for _ in 0..10_000 {
            assert_eq!(set.list_tools(&start).await.unwrap().tools.len(), 5);
        }
        let hot_us = then.elapsed().as_micros();
        let accounts: Vec<_> = (0..2_000)
            .map(|i| {
                toolset(&server.url)
                    .account(format!("a-{i}"))
                    .build()
                    .unwrap()
            })
            .collect();
        let then = Instant::now();
        for account in accounts.iter().cycle().take(10_000) {
            assert_eq!(account.list_tools(&start).await.unwrap().tools.len(), 5);
        }
        let churn_us = then.elapsed().as_micros();
        assert_eq!(server.state.list_calls(), calls);
        println!(
            "round={round} calls={calls} cold32_us={cold_us} hot10000_us={hot_us} churn10000_us={churn_us}"
        );
        server.stop().await;
    }
}
