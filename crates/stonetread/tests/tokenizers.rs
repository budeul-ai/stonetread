//! Per-model accounting, snapshot pinning and the context filter on real Runtime calls.

use stonetread::prelude::*;
use stonetread::store::MessageQuery;
use stonetread::testing::ScriptedProvider;
use stonetread::{Compaction, ContextPolicy, ErrorCode, Outcome, RunStatus};
use stonetread::{Store, TokenCounter};
#[cfg(any(feature = "tiktoken", feature = "huggingface"))]
use stonetread::{Usage, testing::Reply};

async fn context_filter(store: impl Store + Clone) -> anyhow::Result<()> {
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(ScriptedProvider::new())
        .agent(Agent::builder("a").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::generate();
    rt.append(
        &thread,
        [
            Message::user("other").for_agent("b").visible(false),
            Message::assistant("partial").incomplete(true),
            Message::user("private").for_agent("a").visible(false),
            Message::user("hidden").in_context(false),
            Message::user("visible"),
        ],
    )
    .await?;
    let query = MessageQuery::new(&thread).context_for("a");
    let messages = store.messages(&query).await?;
    assert_eq!(
        messages.iter().map(|m| m.text()).collect::<Vec<_>>(),
        ["private", "visible"]
    );
    assert_eq!(
        store.messages(&query.clone().limit(1)).await?[0].text(),
        "private"
    );
    assert_eq!(
        store.messages(&query.visible_only().limit(1)).await?[0].text(),
        "visible"
    );
    assert_eq!(rt.stored_messages(&thread).await?.len(), 5);
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn context_filter_runs_before_the_limit() -> anyhow::Result<()> {
    context_filter(MemoryStore::new()).await
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_context_filter_runs_before_the_limit() -> anyhow::Result<()> {
    if let Some(db) = stonetread_store::testing::TestDatabase::create("st_token_filter").await {
        context_filter(db.store()).await?;
    }
    Ok(())
}

#[test]
fn default_counts_utf8_bytes_in_thirds() {
    let counter = TokenCounter::default();
    assert_eq!(counter.count(""), 0);
    assert_eq!(counter.count("가a"), 2);
}

#[cfg(any(feature = "huggingface", feature = "tiktoken"))]
async fn registered_counter(
    counter: TokenCounter,
    text: &str,
    expected: u64,
) -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let reported = Usage::new(33, 7).reasoning_tokens(1);
    let model = ScriptedProvider::new().script(
        "chat",
        [
            Reply::text(text).reasoning(text).without_usage(),
            Reply::text(text).usage(reported),
        ],
    );
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .agent(Agent::builder("a").model("scripted:chat").build()?)
        .tokenizer("chat", TokenCounter::default())
        .tokenizer("scripted:chat", counter.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let first = rt
        .run(RunRequest::new(&thread, "a").message(Message::user("hi")))
        .await?;
    let result = first.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.usage.output_tokens, expected * 2);
    assert_eq!(result.usage.reasoning_tokens, expected);
    let snapshot = store
        .run(&first.run_ref())
        .await?
        .expect("first")
        .agent_snapshot
        .expect("snapshot");
    assert_eq!(
        snapshot.context_policy.tokenizers["scripted:chat"],
        counter.identity()
    );
    let estimated = store.model_calls(&first.run_ref()).await?;
    assert!(estimated[0].usage_estimated);
    let first_request = &model.requests()[0].request;
    let input = 3 + first_request
        .messages
        .iter()
        .map(|message| 4 + counter.count(message.text()))
        .sum::<u64>();
    assert_eq!(result.usage.input_tokens, input);
    let second = rt
        .run(RunRequest::new(&thread, "a").message(Message::user("again")))
        .await?;
    assert_eq!(second.wait().await?.usage, reported);
    assert!(!store.model_calls(&second.run_ref()).await?[0].usage_estimated);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[cfg(feature = "tiktoken")]
#[tokio::test]
async fn tiktoken_estimates_missing_usage_only() -> anyhow::Result<()> {
    let text = "지난주 회의록을 찾아서 세 줄로 요약해 주세요.";
    assert_eq!(TokenCounter::cl100k_base().count(text), 24);
    registered_counter(TokenCounter::o200k_base(), text, 16).await
}

#[cfg(feature = "huggingface")]
fn word_level() -> stonetread::Result<TokenCounter> {
    TokenCounter::hugging_face(br#"{
        "version":"1.0",
        "truncation":{"direction":"Right","max_length":1,"strategy":"LongestFirst","stride":0},
        "padding":{"strategy":{"Fixed":6},"direction":"Right","pad_to_multiple_of":null,"pad_id":0,"pad_type_id":0,"pad_token":"?" },
        "pre_tokenizer":{"type":"Whitespace"},
        "model":{"type":"WordLevel","vocab":{"?":0,"hello":1,"world":2},"unk_token":"?"}
    }"#)
}

#[cfg(feature = "huggingface")]
#[tokio::test]
async fn local_tokenizer_disables_truncation_and_padding() -> anyhow::Result<()> {
    assert!(TokenCounter::hugging_face(b"invalid").is_err());
    let random_bpe =
        br#"{"version":"1.0","model":{"type":"BPE","dropout":0.5,"vocab":{"a":0},"merges":[]}}"#;
    let error = TokenCounter::hugging_face(random_bpe).expect_err("dropout");
    assert!(error.message().contains("dropout"), "{error}");
    registered_counter(word_level()?, "hello world", 2).await
}

#[cfg(feature = "huggingface")]
#[tokio::test]
async fn summary_model_uses_its_own_counter() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .spec(stonetread::ModelSpec::new().context_window(50))
        .script("summarize", [Reply::text("hello world").without_usage()])
        .script("chat", [Reply::text("hello world").without_usage()]);
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .agent(Agent::builder("a").model("scripted:chat").build()?)
        .context_policy(
            ContextPolicy::new().compaction(
                Compaction::auto()
                    .keep_recent(2)
                    .summary_model("scripted:summarize"),
            ),
        )
        .tokenizer("summarize", word_level()?)
        .build()
        .await?;
    let thread = ThreadId::generate();
    rt.append(&thread, (0..10).map(|_| Message::user("hello world")))
        .await?;
    let run = rt.run(RunRequest::new(&thread, "a")).await?;
    assert_eq!(run.wait().await?.outcome, Outcome::Succeeded);
    let calls = store.model_calls(&run.run_ref()).await?;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].usage.output_tokens, 4);
    assert_eq!(calls[1].usage.output_tokens, 2);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[cfg(feature = "huggingface")]
#[tokio::test]
async fn takeover_counts_only_published_text_with_the_same_tokenizer() -> anyhow::Result<()> {
    takeover_after_partial_text(true).await
}

#[cfg(feature = "huggingface")]
#[tokio::test]
async fn a_missing_tokenizer_repairs_then_fails_without_repeated_takeovers() -> anyhow::Result<()> {
    takeover_after_partial_text(false).await
}

#[cfg(feature = "huggingface")]
async fn takeover_after_partial_text(same_tokenizer: bool) -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::{ClockOffset, testing::Pause};
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("hello world").pause_after(1, paused.clone()))
        .then(Reply::text("world").without_usage());
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let build = || -> stonetread::Result<_> {
        Ok(Runtime::builder()
            .store(store.clone())
            .agent(Agent::builder("a").model("scripted").build()?)
            .model_provider(model.clone())
            .clock(clock.clone())
            .manual_ticks())
    };
    let first = build()?
        .tokenizer("scripted:scripted", word_level()?)
        .build()
        .await?;
    let mut next = build()?;
    if same_tokenizer {
        next = next.tokenizer("scripted:scripted", word_level()?);
    }
    let second = next.build().await?;
    second.test_control().tick_sweep().await;
    let thread = ThreadId::generate();
    let run = first
        .run(RunRequest::new(&thread, "a").message(Message::user("work")))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), paused.entered()).await?;
    first.test_control().tick_flush().await;
    first.test_control().kill().await;
    paused.release();
    clock.advance(Duration::from_secs(17));
    second.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), run.wait()).await??;
    let calls = store.model_calls(&run.run_ref()).await?;
    let transcript = second.stored_messages(&thread).await?;
    assert!(
        transcript
            .iter()
            .any(|m| m.incomplete && m.text() == "hello world")
    );
    assert!(calls[0].usage_estimated && calls[0].finished_at.is_some());
    if !same_tokenizer {
        assert!(matches!(result.outcome, Outcome::Failed(ref error)
            if error.code() == ErrorCode::InvalidArgument && error.message().contains("tokenizer")));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].usage.output_tokens, 4);
        assert_eq!(store.run(&run.run_ref()).await?.expect("run").attempt, 2);
        assert_eq!(model.requests().len(), 1);
        second.shutdown().await;
        return Ok(());
    }
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(calls.len(), 2);
    assert!(calls[1].usage_estimated);
    assert_eq!(calls[0].usage.output_tokens, 2);
    assert_eq!(calls[1].usage.output_tokens, 1);
    let readable = store
        .messages(&MessageQuery::new(&thread).context_for("a"))
        .await?;
    assert!(readable.iter().all(|message| !message.incomplete));
    assert_eq!(model.requests()[0].request, model.requests()[1].request);
    model.assert_done();
    second.shutdown().await;
    Ok(())
}

#[cfg(feature = "huggingface")]
#[tokio::test]
async fn a_missing_summary_tokenizer_skips_compaction_on_takeover() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::{ClockOffset, testing::Pause};
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .spec(stonetread::ModelSpec::new().context_window(50))
        .script(
            "summarize",
            [Reply::text("hello world").pause_after(1, paused.clone())],
        )
        .script("chat", [Reply::text("actual step")]);
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let build = || -> stonetread::Result<_> {
        Ok(Runtime::builder()
            .store(store.clone())
            .agent(Agent::builder("a").model("scripted:chat").build()?)
            .model_provider(model.clone())
            .context_policy(
                ContextPolicy::new().compaction(
                    Compaction::auto()
                        .keep_recent(2)
                        .summary_model("scripted:summarize"),
                ),
            )
            .clock(clock.clone())
            .manual_ticks())
    };
    let first = build()?
        .tokenizer("summarize", word_level()?)
        .build()
        .await?;
    let second = build()?.build().await?;
    second.test_control().tick_sweep().await;
    let thread = ThreadId::generate();
    first
        .append(&thread, (0..10).map(|_| Message::user("hello world")))
        .await?;
    let run = first.run(RunRequest::new(&thread, "a")).await?;
    tokio::time::timeout(Duration::from_secs(10), paused.entered()).await?;
    first.test_control().tick_flush().await;
    first.test_control().kill().await;
    paused.release();
    clock.advance(Duration::from_secs(17));
    second.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), run.wait()).await??;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].request.model, "chat");
    assert_eq!(
        requests[1]
            .messages()
            .iter()
            .filter(|message| message.text().contains("hello world"))
            .count(),
        10
    );
    assert!(
        store
            .model_calls(&run.run_ref())
            .await?
            .iter()
            .all(|call| call.finished_at.is_some())
    );
    model.assert_done();
    second.shutdown().await;
    Ok(())
}

/// Owner output can be newer than a still-unread incoming message. Advancing a history
/// cursor past that gap would silently lose the message when a later request merges.
#[tokio::test]
async fn a_later_merge_fills_a_gap_before_the_runs_own_messages() -> anyhow::Result<()> {
    use serde_json::json;
    use std::time::Duration;
    use stonetread::testing::{Pause, Reply};
    let first = Pause::new();
    let second = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("lookup", json!({})).pause_after(0, first.clone()))
        .then(Reply::call("lookup", json!({})).pause_after(0, second.clone()))
        .then_text("done");
    let lookup = Tool::builder("lookup")
        .description("Lookup.")
        .input_schema(json!({"type":"object"}))
        .function(|_, _| async { Ok::<_, ToolError>("found") });
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(Agent::builder("a").model("scripted").tool(lookup).build()?)
        .model_provider(model.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let ask =
        |text: &str| RunRequest::new(&thread, "a").message(Message::user(text).author("user:sam"));
    let run = rt.run(ask("start")).await?;
    tokio::time::timeout(Duration::from_secs(10), first.entered()).await?;
    rt.append(&thread, [Message::user("gap").author("user:other")])
        .await?;
    first.release();
    tokio::time::timeout(Duration::from_secs(10), second.entered()).await?;
    let extra = rt.run(ask("merge")).await?;
    second.release();
    assert_eq!(run.wait().await?.outcome, Outcome::Succeeded);
    assert_eq!(extra.current_status().await?, RunStatus::Merged);
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        !requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("gap"))
    );
    let last = requests[2].messages();
    for text in ["gap", "merge"] {
        assert_eq!(last.iter().filter(|m| m.text().contains(text)).count(), 1);
    }
    assert_eq!(last.iter().filter(|m| m.text() == "found").count(), 2);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[cfg(feature = "huggingface")]
#[tokio::test]
async fn partial_stream_without_preflight_counts_the_request_and_cut_text() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let counter = word_level()?;
    let model = ScriptedProvider::new().then(Reply::text("hello world").ends_early(1));
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .agent(Agent::builder("a").model("scripted").build()?)
        .tokenizer("scripted", counter.clone())
        .context_policy(ContextPolicy::new().compaction(Compaction::Off))
        .build()
        .await?;
    let run = rt
        .run(RunRequest::new("t", "a").message(Message::user("hello world")))
        .await?;
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Failed(_)));
    // Include framework messages, just like the actual provider request.
    let input = 3 + model.requests()[0]
        .request
        .messages
        .iter()
        .map(|message| 4 + counter.count(message.text()))
        .sum::<u64>();
    let calls = store.model_calls(&run.run_ref()).await?;
    assert!(calls[0].usage_estimated);
    assert_eq!(calls[0].usage, Usage::new(input, 2).estimated());
    assert_eq!(result.usage, calls[0].usage);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn usage_reported_before_a_missing_finish_is_preserved() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let usage = stonetread::Usage::new(123, 45);
    let model = ScriptedProvider::new().then(
        stonetread::testing::Reply::text("partial")
            .usage(usage)
            .ends_early(2),
    );
    let rt = Runtime::builder()
        .store(store.clone())
        .agent(Agent::builder("a").model("scripted").build()?)
        .model_provider(model.clone())
        .build()
        .await?;
    let run = rt
        .run(RunRequest::new("t", "a").message(Message::user("work")))
        .await?;
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Failed(_)));
    assert_eq!(result.usage, usage);
    let calls = store.model_calls(&run.run_ref()).await?;
    assert!(!calls[0].usage_estimated);
    assert_eq!(calls[0].usage, usage);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
