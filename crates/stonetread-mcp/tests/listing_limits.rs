//! What one listing may cost and what is kept of it, and the warnings about names
//! the application chose (review, usability).

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use stonetread_core::{Toolset, ToolsetCallError};
use support::raw::{Raw, RawRequest, raw_server};
use support::{always, call, capture, cx, run_start, toolset};

fn tool(name: &str, description: &str) -> Value {
    json!({"name": name, "description": description, "inputSchema": {"type": "object"}})
}

/// A server that lists `count` tools named `t-0`, `t-1`, ... in pages of `page`, each with a
/// description of `description` bytes.
fn paged(
    count: usize,
    page: usize,
    description: usize,
) -> impl Fn(&RawRequest) -> Raw + Send + Sync {
    let text = "d".repeat(description);
    move |r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => {
            let start: usize = r.body["params"]["cursor"]
                .as_str()
                .map_or(0, |cursor| cursor.parse().unwrap());
            let end = (start + page).min(count);
            let tools: Vec<Value> = (start..end)
                .map(|i| tool(&format!("t-{i}"), &text))
                .collect();
            let mut result = json!({"tools": tools, "ttlMs": 0, "cacheScope": "private"});
            if end < count {
                result["nextCursor"] = json!(end.to_string());
            }
            Raw::result(&r.id, &result)
        }
        _ => Raw::accepted(),
    }
}

fn names(listing: &stonetread_core::ToolsetListing) -> Vec<String> {
    listing
        .tools
        .iter()
        .map(|tool| tool.name().to_owned())
        .collect()
}

#[tokio::test]
async fn catalog_limits_apply_across_pages_even_with_one_selected_tool() {
    for (count, per_page, description) in [(1001, 500, 0), (3, 1, 3 * 1024 * 1024), (101, 1, 0)] {
        let server = raw_server(paged(count, per_page, description)).await;
        let error = toolset(&server.url)
            .tools(["t-0"])
            .build()
            .unwrap()
            .discover(&"assistant".into(), &stonetread_core::Author::user("alice"))
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)), "{error:?}");
        assert_eq!(server.count("tools/call"), 0);
    }
}

#[tokio::test]
async fn a_listing_of_more_than_1000_tools_is_unreadable() {
    let server = raw_server(paged(1200, 300, 0)).await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap_err();
    assert!(matches!(error, ToolsetCallError::NotSent(_)), "{error:?}");
    assert_eq!(
        error.message(),
        "the tool server lists more than 1000 tools, more than this client reads"
    );
}

#[tokio::test]
async fn a_listing_over_8_mib_in_all_is_unreadable() {
    // Four pages of 3 MiB: each well inside rmcp's 16 MiB, 12 MiB in all.
    let server = raw_server(paged(4, 1, 3 * 1024 * 1024)).await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap_err();
    assert!(matches!(error, ToolsetCallError::NotSent(_)), "{error:?}");
    assert_eq!(
        error.message(),
        "the tool server's tool list is larger than 8 MiB, more than this client reads"
    );
}

#[tokio::test]
async fn a_long_list_inside_the_limits_is_read_over_its_pages() {
    let server = raw_server(paged(900, 300, 0)).await;
    let all = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    assert_eq!(all.tools.len(), 64);
    assert_eq!(all.tools[63].name(), "t-63");
    let chosen = toolset(&server.url)
        .tools(["t-850", "t-3"])
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    // In the server's order.
    assert_eq!(names(&chosen), ["t-3", "t-850"]);
}

/// Only what one toolset offers is kept, so two toolsets of one account that choose
/// differently each get their own choice, also from the cache.
#[tokio::test]
async fn toolsets_that_choose_differently_each_get_their_choice() {
    let server = raw_server(paged(100, 100, 0)).await;
    let first = toolset(&server.url)
        .account("acct")
        .credentials(always("tok"))
        .tools(["t-1"])
        .build()
        .unwrap();
    let second = toolset(&server.url)
        .account("acct")
        .credentials(always("tok"))
        .tools(["t-99"])
        .build()
        .unwrap();
    let everything = toolset(&server.url)
        .account("acct")
        .credentials(always("tok"))
        .build()
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            names(&first.list_tools(&run_start("a")).await.unwrap()),
            ["t-1"]
        );
        assert_eq!(
            names(&second.list_tools(&run_start("a")).await.unwrap()),
            ["t-99"]
        );
        assert_eq!(
            everything
                .list_tools(&run_start("a"))
                .await
                .unwrap()
                .tools
                .len(),
            64
        );
    }
}

/// A -32602 makes the toolset read the list again to tell "gone" from "invalid arguments". A
/// tool still on the server is not gone, also when it is no longer among the first 64.
#[tokio::test]
async fn a_tool_that_moved_past_the_first_64_is_not_gone() {
    let reversed = Arc::new(AtomicBool::new(false));
    let server = raw_server({
        let reversed = reversed.clone();
        move |r| match r.rpc_method.as_str() {
            "server/discover" => Raw::discover(&r.id),
            "tools/list" => {
                let mut order: Vec<usize> = (0..100).collect();
                if reversed.load(Ordering::SeqCst) {
                    order.reverse();
                }
                let tools: Vec<Value> = order.iter().map(|i| tool(&format!("t-{i}"), "")).collect();
                Raw::result(
                    &r.id,
                    &json!({"tools": tools, "ttlMs": 0, "cacheScope": "private"}),
                )
            }
            "tools/call" => {
                reversed.store(true, Ordering::SeqCst);
                Raw::rpc_error(200, &r.id, -32602, "invalid arguments: query is required")
            }
            _ => Raw::accepted(),
        }
    })
    .await;
    let set = toolset(&server.url).build().unwrap();
    let listed = set.list_tools(&run_start("alice")).await.unwrap();
    assert!(names(&listed).contains(&"t-10".to_owned()));
    let out = set
        .call(call("t-10", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert!(out.is_error);
    assert_eq!(
        out.content,
        "The tool server answered with an error (-32602): invalid arguments: query is required"
    );
}

#[test]
fn a_time_limit_of_zero_is_refused() {
    let error = toolset("http://127.0.0.1:1/mcp")
        .timeout(std::time::Duration::ZERO)
        .build()
        .err()
        .unwrap();
    assert_eq!(error.code(), stonetread_core::ErrorCode::InvalidArgument);
    assert!(
        error.message().contains(".timeout(d)"),
        "{}",
        error.message()
    );
}

#[tokio::test]
async fn an_empty_choice_offers_nothing() {
    let server = raw_server(paged(5, 5, 0)).await;
    let listed = toolset(&server.url)
        .tools(Vec::<String>::new())
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    assert_eq!(names(&listed), Vec::<String>::new());
}

/// One warning per listing names what `.tools([..])` and `.idempotent([..])` name in vain.
#[tokio::test(flavor = "current_thread")]
async fn one_warning_names_the_chosen_names_that_are_not_offered() {
    let (log, _guard) = capture();
    let server = raw_server(paged(5, 5, 0)).await;
    let set = toolset(&server.url)
        .tools(["t-1", "serach", "t-2"])
        .idempotent(["t-1", "fetch"])
        .build()
        .unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    let warnings: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("are not among the tools offered"))
        .collect();
    assert_eq!(warnings.len(), 2, "one per listing: {text}");
    assert!(warnings[0].contains("serach"), "{}", warnings[0]);
    assert!(warnings[0].contains("fetch"), "{}", warnings[0]);
    assert!(!warnings[0].contains("t-1"), "{}", warnings[0]);
}

#[tokio::test(flavor = "current_thread")]
async fn no_warning_when_every_chosen_name_is_offered() {
    let (log, _guard) = capture();
    let server = raw_server(paged(5, 5, 0)).await;
    toolset(&server.url)
        .tools(["t-1"])
        .idempotent(["t-1"])
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(!text.contains("are not among the tools offered"), "{text}");
}

#[tokio::test(flavor = "current_thread")]
async fn unfiltered_policy_warns_once_for_missing_names() {
    let (log, _guard) = capture();
    let server = raw_server(paged(5, 5, 0)).await;
    let set = toolset(&server.url)
        .policy(stonetread_core::ToolsetPolicy::ask().open(["t-1", "missing"]))
        .build()
        .unwrap();
    for _ in 0..2 {
        set.list_tools(&run_start("alice")).await.unwrap();
    }
    let lines = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    let warnings: Vec<_> = lines
        .lines()
        .filter(|line| line.contains("policy_not_listed"))
        .collect();
    assert_eq!(warnings.len(), 1, "{lines}");
    assert!(warnings[0].contains("missing"));
    assert!(!warnings[0].contains("t-1"));
}
