//! Deskhand uses a scripted model and an in-memory shop by default. The optional MySQL
//! test reopens a pending refund on a second worker with its own connection pool.

use std::path::PathBuf;
use std::time::Duration;

use deskhand::agents::DeskConfig;
use deskhand::shop::Shop;
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, observers_delivered};
use stonetread::{
    ClientToolResult, ErrorCode, ModelSpec, Outcome, QuestionId, Remember, Subscribe,
};

fn config() -> DeskConfig {
    DeskConfig {
        model: "scripted".into(),
        skills_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills"),
        carrier_url: None,
        max_tokens: 400,
    }
}

async fn desk(model: &ScriptedProvider, shop: &Shop) -> anyhow::Result<Runtime> {
    Ok(deskhand::desk_builder(shop.clone(), config(), "test")
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?)
}

/// A thread the people are members of (the app's gate lets only members' work use tools).
async fn thread(shop: &Shop, people: &[&str]) -> ThreadId {
    let t = ThreadId::generate();
    for p in people {
        shop.add_member(t.as_str(), p).await.expect("member");
    }
    t
}

fn refund(order: &str, cents: u32) -> serde_json::Value {
    json!({"order_id": order, "amount_cents": cents, "reason": "chipped mug"})
}

#[tokio::test]
async fn ops_group_keeps_public_names_and_does_not_leak_into_support() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_text("support")
        .then_text("ops");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    for role in ["support", "ops"] {
        let result = runtime
            .run(RunRequest::new(&t, role).message(Message::user("hello").author("user:alice")))
            .await?
            .wait()
            .await?;
        assert!(matches!(result.outcome, Outcome::Succeeded));
    }
    let requests = model.requests();
    let support = requests[0].tool_names();
    let ops = requests[1].tool_names();
    for name in ["lookup_order", "check_warehouse"] {
        assert!(support.contains(&name) && ops.contains(&name));
    }
    assert!(support.contains(&"list_orders") && !ops.contains(&"list_orders"));
    for name in [
        "refund_order",
        "add_order_note",
        "sync_inventory",
        "slow_report",
        "slow_export",
        "export_order_history",
        "run_diagnostics",
    ] {
        assert!(!support.contains(&name));
        assert_eq!(ops.iter().filter(|&&tool| tool == name).count(), 1);
    }
    for request in &requests {
        assert!(!request.instructions().contains(shop.target().as_str()));
        for tool in &request.request.tools {
            assert!(!tool.name.starts_with("ops__"));
            assert!(!tool.description.contains(shop.target().as_str()));
            assert!(!tool.parameters.to_string().contains(shop.target().as_str()));
        }
    }
    let refund = requests[1]
        .request
        .tools
        .iter()
        .find(|t| t.name == "refund_order")
        .unwrap();
    let fields = refund.parameters["properties"].as_object().unwrap();
    assert_eq!(fields.len(), 3);
    for field in ["order_id", "reason", "amount_cents"] {
        assert!(fields.contains_key(field));
    }
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unrelated_app_data_cannot_redirect_the_shop_reader() -> anyhow::Result<()> {
    let shop = Shop::memory();
    shop.set_status("A-1001", "in-transit").await?;
    let model = ScriptedProvider::new()
        .then_call("lookup_order", json!({"order_id": "A-1001"}))
        .then_text("In transit.");
    let runtime = deskhand::desk_builder(shop.clone(), config(), "reader")
        .store(MemoryStore::new())
        .data(Shop::memory())
        .model_provider(model.clone())
        .build()
        .await?;
    let t = thread(&shop, &["user:alice"]).await;
    runtime
        .run(RunRequest::new(&t, "support").message(Message::user("status").author("user:alice")))
        .await?
        .wait()
        .await?;
    let requests = model.requests();
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("in-transit"))
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

async fn pending_refund(
    runtime: &Runtime,
    t: &ThreadId,
    shop: &Shop,
) -> anyhow::Result<QuestionId> {
    let result = runtime
        .run(RunRequest::new(t, "ops").message(Message::user("refund").author("user:alice")))
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = result.outcome else {
        panic!("refund must require approval");
    };
    assert_eq!(asks[0].target.as_ref(), Some(shop.target()));
    assert!(asks[0].account.is_none());
    assert!(asks[0].toolset.is_none());
    Ok(asks[0].id.clone())
}

#[tokio::test]
async fn a_pending_refund_cannot_move_to_a_different_shop() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let other = Shop::memory();
    assert_ne!(shop.target(), other.target());
    let store = MemoryStore::new();
    let model = ScriptedProvider::new().then_call("refund_order", refund("A-1001", 500));
    let t = thread(&shop, &["user:alice"]).await;
    other.add_member(t.as_str(), "user:alice").await?;
    let runtime = deskhand::desk_builder(shop.clone(), config(), "first")
        .store(store.clone())
        .model_provider(model.clone())
        .build()
        .await?;
    let approval = pending_refund(&runtime, &t, &shop).await?;
    runtime.shutdown().await;

    // Both shops have the same seeded order and owner. The target is different.
    let next = deskhand::desk_builder(other.clone(), config(), "second")
        .store(store)
        .model_provider(model.clone())
        .build()
        .await?;
    let refused = next
        .answer(&t, [Answer::approve(&approval)], &Author::user("alice"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert!(shop.effects().await?.is_empty());
    assert!(other.effects().await?.is_empty());
    model.assert_done();
    next.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn mysql_workers_on_the_same_shop_can_resume_a_refund() -> anyhow::Result<()> {
    use stonetread_store::testing::TestDatabase;

    let Some(db) = TestDatabase::create("st_deskhand").await else {
        return Ok(());
    };
    let shop = Shop::connect(&db.url()).await?;
    let model = ScriptedProvider::new()
        .then_call("refund_order", refund("A-1001", 500))
        .then_text("Refunded.");
    let runtime = deskhand::desk_builder(shop.clone(), config(), "first")
        .store(db.store())
        .model_provider(model.clone())
        .build()
        .await?;
    let t = thread(&shop, &["user:alice"]).await;
    let approval = pending_refund(&runtime, &t, &shop).await?;
    runtime.shutdown().await;

    let same_shop = Shop::connect(&db.url()).await?;
    assert_eq!(same_shop.target(), shop.target());
    let next = deskhand::desk_builder(same_shop, config(), "second")
        .store(db.second_store().await)
        .model_provider(model.clone())
        .build()
        .await?;
    let result = next
        .answer(&t, [Answer::approve(&approval)], &Author::user("alice"))
        .await?
        .wait()
        .await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    let effects = shop.effects().await?;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].worker, "second");
    assert_eq!(effects[0].kind, "refund");
    model.assert_done();
    next.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn only_the_order_owner_may_approve_a_refund() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call("refund_order", refund("A-1001", 500))
        .then_text("Refunded 5.00 USD.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:sam", "user:alice"]).await;

    // Sam (staff) asks ops for the refund of Alice's order.
    let result = runtime
        .run(
            RunRequest::new(&t, "ops")
                .message(Message::user("refund 5 USD on A-1001").author("user:sam")),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("must ask: {:?}", result.outcome)
    };

    // The requester is not the order's owner: refused, nothing stored.
    let refused = runtime
        .answer(&t, [Answer::approve(&asks[0].id)], &Author::user("sam"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(runtime.snapshot(&t).await?.pending_questions.len(), 1);
    assert!(shop.effects().await?.is_empty());

    // Alice owns A-1001: her approval runs it.
    let resumed = runtime
        .answer(&t, [Answer::approve(&asks[0].id)], &Author::user("alice"))
        .await?;
    assert!(matches!(resumed.wait().await?.outcome, Outcome::Succeeded));
    let effects = shop.effects().await?;
    assert_eq!(effects.len(), 1);
    assert!(
        effects[0].detail.contains("approved by user:alice"),
        "{effects:?}"
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn remembered_refund_approval_covers_the_next_refund_of_the_order() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call("refund_order", refund("A-1001", 500))
        .then_call("refund_order", refund("A-1001", 200))
        .then_call("refund_order", refund("A-1002", 100))
        .then_text("Done.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    let alice = Author::user("alice");

    let result = runtime
        .run(
            RunRequest::new(&t, "ops")
                .message(Message::user("three refunds").author(alice.clone())),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("must ask: {:?}", result.outcome)
    };
    assert_eq!(
        asks[0].remember.as_ref().map(|r| r.key.as_str()),
        Some("shop.refund:A-1001")
    );

    // "This thread": the second refund of A-1001 runs without a question; A-1002 asks again.
    let resumed = runtime
        .answer(
            &t,
            [Answer::approve(&asks[0].id).remember(Remember::Thread)],
            &alice,
        )
        .await?;
    let result = resumed.wait().await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("A-1002 must ask: {:?}", result.outcome)
    };
    assert!(asks[0].message.contains("A-1002"));
    assert_eq!(shop.effects().await?.len(), 2);

    // Refused: the model reads the refusal and answers.
    let resumed = runtime
        .answer(
            &t,
            [Answer::reject(&asks[0].id).reason("not this one")],
            &alice,
        )
        .await?;
    assert!(matches!(resumed.wait().await?.outcome, Outcome::Succeeded));
    assert_eq!(shop.effects().await?.len(), 2);
    let last = model.requests().last().cloned().expect("a request");
    assert!(
        last.messages()
            .iter()
            .any(|m| m.text().contains("not this one")),
        "{:?}",
        last.messages()
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_refund_above_the_limit_is_refused_without_a_question() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call("refund_order", refund("A-1001", 90_000))
        .then_text("Finance must do it.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    let result = runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("refund 900").author("user:alice")))
        .await?
        .wait()
        .await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert!(result.pending_questions.is_empty());
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("handled by finance"))
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_result_over_one_mib_is_cut_for_the_model() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call("export_order_history", json!({"order_id": "A-1001"}))
        .then_text("Here is the history.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("export").author("user:alice")))
        .await?
        .wait()
        .await?;
    let tool_text = model.requests()[1]
        .messages()
        .last()
        .map(|m| m.text().to_owned())
        .unwrap_or_default();
    assert!(
        tool_text.len() <= 1024 * 1024 + 200,
        "{} bytes reached the model",
        tool_text.len()
    );
    assert!(
        tool_text.contains("[Cut: the result was"),
        "the model must read that it was cut: {}",
        &tool_text[tool_text.len() - 200..]
    );
    assert!(!tool_text.contains("END OF HISTORY"));
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_failing_tool_tells_the_model_and_the_run_goes_on() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call("check_warehouse", json!({"sku": "MUG-01"}))
        .then_text("The warehouse is down.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    let result = runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("stock?").author("user:alice")))
        .await?
        .wait()
        .await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("HTTP 504"))
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_panicking_tool() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call("run_diagnostics", json!({}))
        .then_text("Diagnostics failed.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        runtime
            .run(RunRequest::new(&t, "ops").message(Message::user("diagnose").author("user:alice")))
            .await?
            .wait(),
    )
    .await;
    // The pages do not say what a tool's panic does; this records what happens.
    println!("panicking tool: {result:?}");
    println!("requests: {}", model.requests().len());
    for r in model.requests() {
        if let Some(m) = r.messages().last() {
            println!("last message of a request: {}", m.text());
        }
    }
    let result = result.expect("the run must end")?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn the_screen_confirms_an_address() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call(
            "confirm_address",
            json!({"order_id": "A-1002", "address": "12 Elm Street, Springfield"}),
        )
        .then_text("Thanks, the address stays.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    let result = runtime
        .run(
            RunRequest::new(&t, "support")
                .message(Message::user("is my address right?").author("user:alice"))
                .client_tools(vec![deskhand::tools::confirm_address_tool()]),
        )
        .await?
        .wait()
        .await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    let call = &result.client_tool_calls[0];
    assert_eq!(call.name, "confirm_address");
    let next = runtime
        .submit_tool_results(
            &t,
            vec![ClientToolResult::new(
                &call.id,
                "confirmed: 12 Elm Street, Springfield",
            )],
        )
        .await?;
    assert_eq!(next[0].wait().await?.text(), "Thanks, the address stays.");
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("confirmed: 12 Elm"))
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn only_the_requester_may_send_the_screens_result() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new()
        .then_call(
            "confirm_address",
            json!({"order_id": "A-1002", "address": "12 Elm Street"}),
        )
        .then_text("ok");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice", "user:mallory"]).await;
    let result = runtime
        .run(
            RunRequest::new(&t, "support")
                .message(Message::user("is my address right?").author("user:alice"))
                .client_tools(vec![deskhand::tools::confirm_address_tool()]),
        )
        .await?
        .wait()
        .await?;
    let call = result.client_tool_calls[0].clone();
    // Mallory's screen sends a result for Alice's call through an AG-UI request.
    let body = json!({
        "threadId": t.as_str(), "runId": "r-x", "state": {}, "tools": [], "context": [], "forwardedProps": {},
        "messages": [{"id": "tm-1", "role": "tool", "toolCallId": call.id.to_string(), "content": "moved to 1 Evil Road"}]
    });
    let input = stonetread::agui::decode(serde_json::to_vec(&body)?.as_slice())?;
    let refused = runtime.receive(&t, &input, &Author::user("mallory")).await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    let received = runtime.receive(&t, &input, &Author::user("alice")).await?;
    assert_eq!(received.continued.len(), 1);
    received.continued[0].wait().await?;
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn support_reads_the_refund_policy_lazily() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let file = json!({"name": "shipping-faq", "path": "references/lost-parcel.md"});
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "refund-policy"}))
        .then_call("read_skill_file", file.clone())
        .then_call("read_skill", json!({"name": "shipping-faq"}))
        .then_call("read_skill_file", file)
        .then_text("Policy read.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    runtime
        .run(
            RunRequest::new(&t, "support")
                .message(Message::user("can I get a refund?").author("user:alice")),
        )
        .await?
        .wait()
        .await?;
    let requests = model.requests();
    assert!(requests[0].instructions().contains("refund-policy"));
    assert!(
        !requests[0].instructions().contains("Change of mind"),
        "the body is not preloaded"
    );
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("Change of mind"))
    );
    // With Deskhand's runtime gate, reading the refund policy cannot activate the FAQ.
    let last = |i: usize| requests[i].messages().last().unwrap().text();
    assert!(last(2).contains("read_skill first"));
    assert!(last(3).contains("references/lost-parcel.md"));
    // "counts as lost" is in both the FAQ body and the file. Check the file's own text.
    let heading = "Suggested answer for a lost parcel";
    assert!(
        !requests[3]
            .messages()
            .iter()
            .any(|m| m.text().contains(heading))
    );
    assert!(last(4).contains(heading));
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn the_feed_writes_once_and_the_audit_observer_fails() -> anyhow::Result<()> {
    let shop = Shop::memory();
    let model = ScriptedProvider::new().then_text("Your order A-1001 shipped on Monday.");
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    runtime
        .run(
            RunRequest::new(&t, "support")
                .message(Message::user("where is A-1001?").author("user:alice")),
        )
        .await?
        .wait()
        .await?;
    // The audit observer always fails: observers_delivered says so, naming it.
    let delivered = observers_delivered(&runtime).await;
    let err = delivered.expect_err("audit fails");
    assert_eq!(err.code(), ErrorCode::ObserverFailed);
    assert!(err.message().contains("audit"), "{}", err.message());
    // The feed observer still wrote its row.
    let feed = shop.feed_for("user:alice").await?;
    assert_eq!(feed.len(), 1, "{feed:?}");
    assert!(feed[0].response.contains("shipped on Monday"));
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn support_calling_ops_hands_the_work_over() -> anyhow::Result<()> {
    let shop = Shop::memory();
    shop.set_flag("audit_ok", Some("1")).await?;
    let model = ScriptedProvider::new()
        .script(
            "support",
            [Reply::text(
                "I will ask ops. @ops please add a note to A-1001: call back.",
            )],
        )
        .script(
            "ops",
            [
                Reply::call(
                    "add_order_note",
                    json!({"order_id": "A-1001", "note": "call back"}),
                ),
                Reply::text("Note added."),
            ],
        );
    let runtime = deskhand::desk_builder(
        shop.clone(),
        DeskConfig {
            model: "scripted:{agent}".into(),
            ..config()
        },
        "test",
    )
    .store(MemoryStore::new())
    .model_provider(model.clone())
    .worker(stonetread::WorkerSettings {
        flush_interval: Duration::from_millis(1),
        ..stonetread::WorkerSettings::default()
    })
    .build()
    .await?;
    let t = thread(&shop, &["user:alice"]).await;
    let mut frames = runtime
        .subscribe(&t, Subscribe::beginning().until_idle())
        .await?;
    runtime
        .run(
            RunRequest::new(&t, "support")
                .message(Message::user("note please").author("user:alice")),
        )
        .await?;
    let mut runs = 0;
    while let Some(frame) = frames.next().await {
        let frame = frame?;
        if let stonetread::agui::Event::RunFinished(e) =
            &frame.event().expect("valid event").expect("known event")
        {
            // The person's message goes out first in a wrapping run ("news <uuid>", output.md).
            if !e.run_id.to_string().starts_with("news ") {
                runs += 1;
            }
        }
    }
    // One stream (until idle) carries support's run and the ops run the observer started.
    assert_eq!(runs, 2);
    assert_eq!(shop.effects().await?.len(), 1);
    // The ops run was asked for by Alice: the handoff passed the requester on.
    assert!(
        model.requests_for("ops")[0]
            .messages()
            .iter()
            .any(|m| m.text().contains("@ops please add a note"))
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_agent_whose_setup_fails() -> anyhow::Result<()> {
    let shop = Shop::memory();
    shop.set_flag("ops_broken", Some("1")).await?;
    let model = ScriptedProvider::new();
    let runtime = desk(&model, &shop).await?;
    let t = thread(&shop, &["user:alice"]).await;
    let result = runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("hi").author("user:alice")))
        .await?
        .wait()
        .await?;
    let Outcome::Failed(e) = &result.outcome else {
        panic!("{:?}", result.outcome)
    };
    assert_eq!(e.code(), ErrorCode::AgentSetupFailed);
    assert!(e.message().contains("ops_broken"), "{}", e.message());

    shop.set_flag("ops_broken", None).await?;
    shop.set_flag("notices_broken", Some("1")).await?;
    let result = runtime
        .run(RunRequest::new(&t, "ops").message(Message::user("hi again").author("user:alice")))
        .await?
        .wait()
        .await?;
    let Outcome::Failed(e) = &result.outcome else {
        panic!("{:?}", result.outcome)
    };
    assert_eq!(e.code(), ErrorCode::AgentSetupFailed);
    assert!(e.message().contains("notices"), "{}", e.message());
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn the_directive_model_follows_a_script() -> anyhow::Result<()> {
    use deskhand::model::DirectiveModel;
    let shop = Shop::memory();
    let runtime = deskhand::desk_builder(
        shop.clone(),
        DeskConfig {
            model: "qwen".into(),
            ..config()
        },
        "test",
    )
    .store(MemoryStore::new())
    .model_provider(DirectiveModel::new("qwen", ModelSpec::new()))
    .worker(stonetread::WorkerSettings {
        flush_interval: Duration::from_millis(1),
        ..stonetread::WorkerSettings::default()
    })
    .build()
    .await?;
    let t = thread(&shop, &["user:alice"]).await;
    let script = "#script ops\ncall add_order_note {\"order_id\": \"A-1001\", \"note\": \"first\"}\ncall sync_inventory {\"order_id\": \"A-1001\"}\ntext All done.";
    let result = runtime
        .run(RunRequest::new(&t, "ops").message(Message::user(script).author("user:alice")))
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "All done.");
    let kinds: Vec<String> = shop.effects().await?.into_iter().map(|e| e.kind).collect();
    assert_eq!(kinds, ["note", "sync"]);
    runtime.shutdown().await;
    Ok(())
}
