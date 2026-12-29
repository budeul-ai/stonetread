//! A preflight may be the third list, after the carrying run rechecked an approval.
use super::*;
use serde_json::Value;
use stonetread_core::{Approval, NewGrant, ToolConnection, Toolset, ToolsetPolicy};
use stonetread_mcp::ProtocolRevision::{self, Auto, V2025_11_25, V2026_07_28};

fn echo() -> Value {
    json!({"name":"echo", "description":"Read a note", "inputSchema":{
        "type":"object", "properties":{"text":{"type":"string"}}}})
}

async fn listing_server(list: impl Fn(usize) -> (u64, Value) + Send + Sync + 'static) -> RawServer {
    let reads = AtomicUsize::new(0);
    raw_server(move |r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "initialize" => Raw::result(
            &r.id,
            &json!({
                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                "serverInfo":{"name":"desk","version":"1"}
            }),
        ),
        "tools/list" => {
            let (ttl, tools) = list(reads.fetch_add(1, Ordering::SeqCst) + 1);
            Raw::result(
                &r.id,
                &json!({"tools":tools, "ttlMs":ttl, "cacheScope":"private"}),
            )
        }
        "tools/call" => Raw::tool_text(&r.id, "delivered"),
        _ => Raw::accepted(),
    })
    .await
}

fn bound(url: &str, revision: ProtocolRevision) -> stonetread_mcp::McpToolsetBuilder {
    toolset(url)
        .protocol_revision(revision)
        .retry_calls(false)
        .tools(["echo"])
        .for_account("desk", Author::user("reader"), |_| {
            std::future::ready(Ok(Some("sample".into())))
        })
}

async fn approve(
    server: &RawServer,
    revision: ProtocolRevision,
    custom: bool,
    allowed: bool,
    expire: bool,
) {
    let url = server.url.clone();
    let pods = Pods::start(1, &script(), move || {
        let mut builder = bound(&url, revision);
        if custom {
            builder = builder.gate(|_, _, _| PermissionDecision::approval("Read the note?"));
        }
        agent_with(builder.build().unwrap())
    })
    .await;
    check_approval(server, &pods, allowed, expire).await;
}

async fn check_approval(server: &RawServer, pods: &Pods, allowed: bool, expire: bool) {
    let room = ExecutionScope::from("reading");
    let q = interrupts(&pods.run_to_end(&room, "reader").await).remove(0);
    assert_eq!(server.count("tools/call"), 0);
    if expire {
        tokio::time::sleep(std::time::Duration::from_millis(12)).await;
    }
    let end = pods
        .a()
        .answer(&room, vec![Answer::approve(q.id)], &Author::user("reader"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(end.outcome, Outcome::Succeeded);
    assert_eq!(server.count("tools/call"), usize::from(allowed));
    let row = pods.call_of(&room, "ext__echo").await;
    assert_eq!(row.retries, 0);
    if allowed {
        assert_eq!(row.status, ToolCallStatus::Succeeded);
    } else {
        assert!(result_in(&pods.request(1), &row.tool_call_id).contains("TOOLSET_TOOL_CHANGED"));
    }
    pods.assert_script_used();
}

#[tokio::test]
async fn unchanged_definitions_use_the_server_lifetime() {
    for revision in [Auto, V2026_07_28, V2025_11_25] {
        for (ttl, expected) in [(0, 3), (60_000, 1)] {
            let server = listing_server(move |_| (ttl, json!([echo()]))).await;
            approve(&server, revision, true, true, false).await;
            assert_eq!(
                server.count("tools/list"),
                if revision == V2025_11_25 { 3 } else { expected }
            );
        }
    }
}

#[tokio::test]
async fn changed_input_header_hints_or_membership_stop_the_approved_post() {
    let mut expanded = echo();
    expanded["inputSchema"]["properties"]["optional"] = json!({"type":"string"});
    let mut header = echo();
    header["inputSchema"]["properties"]["text"]["x-mcp-header"] = json!("reference");
    let mut hints = echo();
    hints["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true});
    let mut description = echo();
    description["description"] = json!("Write a note");
    for tools in [
        json!([expanded]),
        json!([header]),
        json!([hints]),
        json!([description]),
        json!([echo(), echo()]),
        json!([]),
    ] {
        for (revision, custom) in [(Auto, true), (V2026_07_28, false), (V2025_11_25, true)] {
            let changed = tools.clone();
            let server = listing_server(move |n| {
                (
                    0,
                    if n == 3 {
                        changed.clone()
                    } else {
                        json!([echo()])
                    },
                )
            })
            .await;
            approve(&server, revision, custom, false, false).await;
            assert_eq!(server.count("tools/list"), 3);
        }
    }
}

#[tokio::test]
async fn expiry_reads_the_current_definition_once() {
    for changed in [false, true] {
        let server = listing_server(move |n| {
            let mut tool = echo();
            if changed && n > 1 {
                tool["annotations"] = json!({"readOnlyHint": false});
            }
            (if n == 1 { 1 } else { 60_000 }, json!([tool]))
        })
        .await;
        approve(&server, Auto, false, !changed, true).await;
        assert_eq!(server.count("tools/list"), 2);
    }
}

#[tokio::test]
async fn a_grant_or_open_declarative_policy_cannot_skip_the_last_check() {
    let owner = Author::user("reader");
    for grant in [false, true] {
        let server = listing_server(|n| {
            let mut tool = echo();
            if n > 1 {
                tool["inputSchema"]["properties"]["text"]["x-mcp-header"] = json!("tag");
            }
            (0, json!([tool]))
        })
        .await;
        let url = server.url.clone();
        let pods = Pods::start(1, &script(), move || {
            let policy = if grant {
                ToolsetPolicy::ask().approval(["echo"], Approval::new().remember("desk.read"))
            } else {
                ToolsetPolicy::ask().open(["echo"])
            };
            agent_with(bound(&url, Auto).policy(policy).build().unwrap())
        })
        .await;
        if grant {
            pods.a()
                .grant(
                    NewGrant::new("a", "desk.read")
                        .with_connection(&ToolConnection::new("desk", owner.clone()).unwrap())
                        .every_thread()
                        .requested_by(&owner)
                        .granted_by(&owner),
                )
                .await
                .unwrap();
        }
        let room = ExecutionScope::from("room");
        let end = pods.run_to_end(&room, "reader").await;
        assert_eq!(end.outcome, Outcome::Succeeded);
        let row = pods.call_of(&room, "ext__echo").await;
        assert_eq!(row.allowed_by == Some(AllowedBy::Grant), grant);
        assert!(result_in(&pods.request(1), &row.tool_call_id).contains("TOOLSET_TOOL_CHANGED"));
        assert_eq!(server.count("tools/list"), 2);
        assert_eq!(server.count("tools/call"), 0);
        pods.assert_script_used();
    }
}

#[tokio::test]
async fn long_utf8_descriptions_compare_as_the_engine_displayed_them() {
    use stonetread_core::limits::MAX_TOOLSET_DESCRIPTION_BYTES;
    for private in [false, true] {
        for changed in [false, true] {
            let server = listing_server(move |n| {
                let mut tool = echo();
                let first = if changed && n == 3 { "B" } else { "A" };
                tool["description"] = json!(format!("{first}{}", "本".repeat(6_000)));
                (0, json!([tool]))
            })
            .await;
            let url = server.url.clone();
            let pods = Pods::start(1, &script(), move || {
                let set = if private {
                    toolset(&url)
                        .for_account_without_bearer("desk", Author::user("reader"))
                        .tools(["echo"])
                } else {
                    bound(&url, Auto)
                };
                agent_with(
                    set.gate(|tool, _, _| {
                        assert!(tool.description().len() <= MAX_TOOLSET_DESCRIPTION_BYTES);
                        assert!(
                            tool.description()
                                .ends_with(" [Cut: the description was 18001 bytes.]")
                        );
                        PermissionDecision::approval("Read?")
                    })
                    .build()
                    .unwrap(),
                )
            })
            .await;
            check_approval(&server, &pods, !changed, false).await;
            assert_eq!(server.count("tools/list"), 3);
        }
    }
}

#[tokio::test]
async fn a_duplicate_beyond_the_default_cutoff_cannot_redefine_an_offered_member() {
    for duplicate in [false, true] {
        let server =
            listing_server(move |n| {
                let mut tools = vec![echo()];
                tools.extend((1..64).map(
                    |id| json!({"name":format!("entry_{id}"),"inputSchema":{"type":"object"}}),
                ));
                tools.push(if duplicate && n == 3 {
                    echo()
                } else {
                    json!({"name":"outside","inputSchema":{"type":"object"}})
                });
                (0, Value::Array(tools))
            })
            .await;
        let url = server.url.clone();
        let pods = Pods::start(1, &script(), move || {
            agent_with(toolset(&url).retry_calls(false).build().unwrap())
        })
        .await;
        check_approval(&server, &pods, !duplicate, false).await;
        assert_eq!(support::engine::offered(&pods.request(0), "ext").len(), 64);
        assert_eq!(server.count("tools/list"), 3);
    }
}

#[tokio::test]
async fn a_shared_connection_may_refresh_while_the_application_checks_access() {
    use stonetread_mcp::McpCheckPhase::{BeforeResult, BeforeSend};
    let mut changed = echo();
    changed["description"] = json!("A different operation");
    let other = json!({"name":"status","inputSchema":{"type":"object"}});
    for (revision, reads) in [(Auto, 4), (V2026_07_28, 3)] {
        for (ttl, tools, allowed) in [
            (0, json!([echo()]), true),
            (0, json!([changed]), false),
            (60_000, json!([echo(), other]), true),
            (60_000, json!([changed]), false),
            (60_000, json!([other]), false),
            (60_000, json!([]), false),
        ] {
            let server = listing_server(move |n| {
                if n == reads {
                    (ttl, tools.clone())
                } else {
                    (0, json!([echo()]))
                }
            })
            .await;
            let url = server.url.clone();
            let set = move || bound(&url, revision).retry_calls(revision == V2026_07_28);
            let sibling = Arc::new(set().gate(open).tools(["echo", "status"]).build().unwrap());
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            let checks = Arc::clone(&calls);
            let pods = Pods::start(1, &script(), move || {
                let sibling = Arc::clone(&sibling);
                let checks = Arc::clone(&checks);
                agent_with(
                    set()
                        .gate(|_, _, _| PermissionDecision::approval("Read?"))
                        .recheck(move |phase, _, _| {
                            checks.lock().unwrap().push(phase);
                            let sibling = Arc::clone(&sibling);
                            async move {
                                if phase == BeforeSend {
                                    sibling
                                        .list_tools(&support::run_start("reader"))
                                        .await
                                        .unwrap();
                                }
                                true
                            }
                        })
                        .build()
                        .unwrap(),
                )
            })
            .await;
            check_approval(&server, &pods, allowed, false).await;
            assert_eq!(server.count("server/discover"), 1);
            assert_eq!(server.count("tools/list"), reads);
            assert_eq!(
                *calls.lock().unwrap(),
                if allowed {
                    vec![BeforeSend, BeforeResult]
                } else {
                    vec![BeforeSend]
                }
            );
        }
    }
}
