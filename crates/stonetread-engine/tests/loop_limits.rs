//! Checks that the agent loop sends the store only values within the shared limits.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;
#[path = "loop_limits/tasks.rs"]
mod tasks;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::limits::{MAX_DURATION, MAX_PAYLOAD_BYTES};
use stonetread_core::{
    Answer, Compaction, CompactionOutput, ContextPolicy, ErrorCode, ModelError, ModelProvider,
    ModelRequest, ModelSpec, ModelStream, PermissionDecision, Question, Remember, SummaryPolicy,
    Tool, ToolCallStatus, ToolError, ToolEvent,
};
use stonetread_engine::Engine;
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::policies::{Compacts, FakeCompaction};
use support::tools::{counting, schema, stateful};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

/// A scripted provider under another name.
struct Named(String, ScriptedProvider);

impl ModelProvider for Named {
    fn name(&self) -> &str {
        &self.0
    }
    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.1.stream(request)
    }
    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.1.model_spec(model)
    }
}

fn one(model: &ScriptedProvider, agent: stonetread_core::Agent) -> Parts {
    Parts::new(model).agent(agent)
}

/// `n` levels of arrays around a number.
fn nested(n: usize) -> Value {
    (0..n).fold(json!(1), |inner, _| Value::Array(vec![inner]))
}

#[tokio::test]
async fn a_provider_name_beyond_its_limit_is_refused_at_build() {
    let model = ScriptedProvider::new();
    let long = Arc::new(Named("p".repeat(65), model.clone()));
    let built = Parts::new(&model)
        .agent(agent("a").build().unwrap())
        .provider(long)
        .apply(Engine::builder())
        .store(Arc::new(stonetread_store::MemoryStore::new()))
        .translator(Arc::new(TestTranslator::default()))
        .manual_ticks()
        .start()
        .await;
    assert_eq!(built.err().unwrap().code(), ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn a_canonical_model_name_too_long_fails_the_run_at_assembly() {
    let model = ScriptedProvider::new();
    let provider = "p".repeat(64);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .provider(Arc::new(Named(provider.clone(), model.clone())))
            .agent(
                // Core's builder takes up to 128 characters; the provider's name alone (64)
                // resolves to `{provider}:{provider}`, 129 (`ModelRegistry::resolve`).
                stonetread_core::Agent::builder("a")
                    .model(provider.clone())
                    .build()
                    .unwrap(),
            ),
    )
    .await;
    let t = thread("t");
    let error = failure(&ran(&h, ask(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::AgentSetupFailed);
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_toolset_tool_whose_full_name_does_not_fit_is_left_out() {
    let set = TestToolset::new(
        "t",
        vec![
            toolset_tool(&"x".repeat(130), &[]),
            toolset_tool("short", &[]),
        ],
    );
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(1, one(&model, agent("a").toolset(set).build().unwrap())).await;
    let t = thread("t");
    let result = ran(&h, ask(&t, "a")).await;
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    assert_eq!(model.requests()[0].tool_names(), ["t__short"]);
    let run = h.runs(&t).await.remove(0);
    let listed: Vec<_> = run.agent_snapshot.unwrap().toolsets[0]
        .tools
        .iter()
        .map(|tool| tool.name().to_owned())
        .collect();
    assert_eq!(listed, ["short"]);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_account_label_too_long_fails_at_assembly_and_refuses_later() {
    Box::pin(invalid_toolset_account(&"a".repeat(256))).await;
}

#[tokio::test]
async fn a_blank_connection_must_not_share_unbound_grants() {
    Box::pin(invalid_toolset_account("")).await;
    Box::pin(invalid_toolset_account("  ")).await;
}

#[tokio::test]
async fn remote_tools_cannot_reuse_a_local_target_label() {
    Box::pin(invalid_toolset_account("local:v1:github:org-7/repo-42")).await;
}

async fn invalid_toolset_account(label: &str) {
    // At the start: the run cannot be set up.
    let set = TestToolset::new("n", vec![toolset_tool("w", &[])]).account(label);
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, one(&model, agent("a").toolset(set).build().unwrap())).await;
    let t = thread("t");
    let error = failure(&ran(&h, ask(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::AgentSetupFailed);
    assert!(error.message().contains("`n`"), "{}", error.message());

    // An invalid account between assembly and the gate also refuses the call.
    let pause = Pause::new();
    let set = TestToolset::new("n", vec![toolset_tool("w", &[])]).account("ok@acme");
    let model = ScriptedProvider::new()
        .then(Reply::call("n__w", json!({})).pause_after(0, pause.clone()))
        .then_text("안 됐네요");
    let h = Harness::agents(
        1,
        one(&model, agent("a").toolset(set.clone()).build().unwrap()),
    )
    .await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    set.set_account(Some(label));
    pause.release();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "n__w").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        call.error.as_deref(),
        Some(stonetread_engine::sentences::PERMISSION_NOT_CHECKED)
    );
    assert_empty(&set.calls());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_expiry_beyond_the_maximum_is_taken_as_the_maximum() {
    let asking = counting("ask").0.gate(|_args, _cx| {
        PermissionDecision::approval("해도 될까요?")
            .remember("ask:all")
            .remember_expires_in(Duration::MAX)
            .expires_in(Duration::MAX)
    });
    let posting = Tool::builder("post")
        .description("Posts.")
        .input_schema(schema(&[]))
        .function(|cx, _args| async move {
            cx.post_question(Question::new("또?").expires_in(Duration::MAX))
                .await?;
            Ok::<_, ToolError>("posted")
        });
    let model = ScriptedProvider::new()
        .then_call("post", json!({}))
        .then_call("ask", json!({}))
        .then_text("했습니다");
    let h = Harness::agents(
        1,
        one(
            &model,
            agent("a").tool(asking).tool(posting).build().unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let before = h.base.now().await.unwrap();
    let asks = interrupts(&ran(&h, ask(&t, "a").requested_by(person("minsu"))).await);
    let questions = h.questions(&t).await;
    assert_eq!(questions.len(), 2);
    let max = time::Duration::try_from(MAX_DURATION).unwrap();
    for question in &questions {
        let expires = question.expires_at.expect("an expiry");
        assert!(expires >= before + max, "{expires}");
    }
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &person("minsu"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let grants = h
        .a()
        .engine
        .grants(&stonetread_core::GrantQuery::default())
        .await
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert!(grants[0].expires_at.unwrap() >= before + max);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_result_too_long_is_cut_with_a_marker() {
    let big = "다".repeat(1024 * 1024);
    let long = big.clone();
    let tool = Tool::builder("big")
        .description("Big.")
        .input_schema(schema(&[]))
        .function(move |_cx, _args| {
            let long = long.clone();
            async move { Ok::<_, ToolError>(long) }
        });
    let model = ScriptedProvider::new()
        .then_call("big", json!({}))
        .then_text("길군요");
    let h = Harness::agents(1, one(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let call = calls_named(&h, &t, "big").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let stored = h
        .messages(&t)
        .await
        .into_iter()
        .find(|message| Some(message.seq) == call.result_seq)
        .unwrap()
        .message
        .content;
    assert!(stored.len() <= 1024 * 1024);
    assert!(
        stored.ends_with("bytes are kept.]")
            && stored.contains(&format!("[Cut: the result was {} bytes;", big.len())),
        "{}",
        &stored[stored.len() - 100..]
    );
    let read = results(&model.requests()[1]).remove(0).1;
    assert_eq!(read, stored);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn arguments_nested_too_deep_are_an_invalid_arguments_result() {
    let (tool, count) = counting("deep");
    let model = ScriptedProvider::new()
        .then_call("deep", json!({ "a": nested(101) }))
        .then_text("다시 할게요");
    let h = Harness::agents(1, one(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    let result = ran(&h, ask(&t, "a")).await;
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    let call = calls_named(&h, &t, "deep").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert!(serde_json::from_str::<Value>(&call.arguments).is_err());
    assert_eq!(count.get(), 0);
    assert_eq!(
        results(&model.requests()[1]).remove(0).1,
        "The arguments are not valid JSON (nested deeper than 100 levels). Call the tool again \
         with valid JSON arguments."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn hook_timeout_preserves_run_data_in_a_synchronous_tool_gate() {
    let (tool, count) = counting("work");
    let tool = tool.gate(|_, _| {
        let data = stonetread_engine::current_run_data().expect("the gate runs in the active run");
        assert_eq!(data.get::<u32>(), Some(&42));
        PermissionDecision::Open
    });
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done");
    let parts = one(&model, agent("a").tool(tool).build().unwrap())
        .data(stonetread_core::DataMap::new().with(42_u32));
    let h = Setup::new(1)
        .settings(|s| s.limits.hook_timeout = Some(Duration::from_secs(5)))
        .agents(parts)
        .memory()
        .await;
    ran(&h, ask(&thread("t"), "a")).await;
    assert_eq!(count.get(), 1);
    model.assert_done();
}

#[tokio::test]
async fn a_tool_timeout_remains_unknown_and_the_parallel_limit_bounds_actual_starts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let report = peak.clone();
    let tool = Tool::builder("work").function(move |_, _| {
        let active = active.clone();
        let report = report.clone();
        async move {
            let count = active.fetch_add(1, Ordering::SeqCst) + 1;
            report.fetch_max(count, Ordering::SeqCst);
            tokio::task::yield_now().await;
            active.fetch_sub(1, Ordering::SeqCst);
            Ok::<_, ToolError>("done")
        }
    });
    let hangs =
        Tool::builder("hangs").function(|_, _| std::future::pending::<Result<String, ToolError>>());
    let model = ScriptedProvider::new()
        .then(
            Reply::call("work", json!({}))
                .and_call("work", json!({}))
                .and_call("hangs", json!({})),
        )
        .then_text("finished");
    let h = Setup::new(1)
        .settings(|s| {
            s.limits.max_parallel_tools = Some(1);
            s.limits.tool_timeout = Some(Duration::from_millis(100));
        })
        .agents(one(
            &model,
            agent("a").tool(tool).tool(hangs).build().unwrap(),
        ))
        .memory()
        .await;
    let t = thread("limited");
    assert_eq!(
        ran(&h, ask(&t, "a")).await.outcome,
        stonetread_core::Outcome::Succeeded
    );
    assert_eq!(peak.load(Ordering::SeqCst), 1);
    let lost = calls_named(&h, &t, "hangs").await.remove(0);
    assert_eq!(lost.status, ToolCallStatus::Unknown);
    assert_eq!(lost.retries, 0);
    model.assert_done();
}

#[tokio::test]
async fn invalid_raw_tool_arguments_are_refused_before_either_gate_or_body() {
    let (tool, executed) = counting("work");
    let gated = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let called = gated.clone();
    let model = ScriptedProvider::new()
        .then_call("work", json!(["not an object"]))
        .then_text("fixed");
    let h = Harness::agents(
        1,
        one(&model, agent("a").tool(tool).build().unwrap()).gate(move |_, _| {
            called.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(PermissionDecision::Open)
        }),
    )
    .await;
    let t = thread("schema");
    assert_eq!(
        ran(&h, ask(&t, "a")).await.outcome,
        stonetread_core::Outcome::Succeeded
    );
    assert_eq!(executed.get(), 0);
    assert_eq!(gated.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(h.calls(&t).await[0].status, ToolCallStatus::Failed);
}

#[tokio::test]
async fn oversized_tool_names_end_as_model_failures() {
    let model =
        ScriptedProvider::new().then(Reply::call("a".repeat(129), json!({})).allow_unoffered());
    let h = Harness::agents(1, one(&model, agent("a").build().unwrap())).await;
    let t = thread("name-limit");
    assert_eq!(
        failure(&ran(&h, ask(&t, "a")).await).code(),
        ErrorCode::ModelFailed
    );
    assert_empty(&h.calls(&t).await);
    model.assert_done();
}

#[tokio::test]
async fn incomplete_provider_answers_keep_usage_without_executing_the_partial_call() {
    use stonetread_core::{FinishReason, Usage};
    for reason in [FinishReason::Length, FinishReason::ContentFilter] {
        let (tool, count) = counting("work");
        let model = ScriptedProvider::new().then(
            Reply::text("partial")
                .and_call("work", json!({}))
                .usage(Usage::new(12, 7))
                .finish_reason(reason),
        );
        let h = Harness::agents(1, one(&model, agent("a").tool(tool).build().unwrap())).await;
        let t = thread("partial");
        let result = ran(&h, ask(&t, "a")).await;
        assert_eq!(failure(&result).code(), ErrorCode::ModelFailed);
        assert_eq!(result.usage, Usage::new(12, 7));
        assert_eq!(count.get(), 0);
        assert!(
            h.messages(&t)
                .await
                .iter()
                .any(|m| m.message.content == "partial" && m.message.incomplete)
        );
        model.assert_done();
    }
}

#[tokio::test]
async fn a_model_answer_beyond_the_payload_limit_fails_the_run() {
    let model = ScriptedProvider::new()
        .then(Reply::text("가".repeat(17 * 1024 * 1024 / 3)).in_pieces(1024 * 1024));
    let h = Harness::agents(1, one(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    let error = failure(&ran(&h, ask(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::ModelFailed);
    assert_eq!(error.message(), "the model's answer is larger than 16 MiB");
    let stored = h.messages(&t).await.pop().unwrap();
    assert!(stored.message.incomplete);
    assert!(stored.message.content.len() <= MAX_PAYLOAD_BYTES);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_state_too_deep_is_not_applied() {
    let tool = stateful(
        "work",
        vec![
            ToolEvent::State(json!({ "deep": nested(101) })),
            ToolEvent::State(json!({ "step": 2 })),
        ],
    );
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done");
    let h = Harness::agents(1, one(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let states = payloads(&h.events(&t).await, "STATE_PATCH");
    assert_eq!(states.len(), 1, "{states:?}");
    assert_eq!(
        h.base.thread(&t).await.unwrap().unwrap().state,
        Some(json!({ "step": 2 }))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_posted_question_too_large_is_a_tool_error() {
    let tool = Tool::builder("post")
        .description("Posts.")
        .input_schema(schema(&[]))
        .function(|cx, _args| async move {
            let posted = cx
                .post_question(Question::new("?".repeat(17 * 1024 * 1024)))
                .await;
            match posted {
                Ok(_) => Ok::<_, ToolError>("posted".to_owned()),
                Err(error) => Ok(format!("refused: {}", error.message())),
            }
        });
    let model = ScriptedProvider::new()
        .then_call("post", json!({}))
        .then_text("못 물었네요");
    let h = Harness::agents(1, one(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    assert_empty(&h.questions(&t).await);
    assert_eq!(
        results(&model.requests()[1]).remove(0).1,
        "refused: the question is larger than the store can hold"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_compaction_summary_too_large_is_skipped() {
    let trim = FakeCompaction::new([Compacts::At(CompactionOutput::new(
        4,
        "S".repeat(17 * 1024 * 1024),
    ))]);
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(8_000))
        .then_text("done");
    let h = Harness::agents(
        1,
        one(
            &model,
            agent("a")
                .context_policy(
                    ContextPolicy::new()
                        .compaction(Compaction::custom("trim", trim.clone()))
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    thread_of(&h, &t, 8).await;
    let result = ran(&h, ask(&t, "a")).await;
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    assert_eq!(trim.inputs().len(), 1);
    assert!(
        h.base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(model.remaining(), 0);
}

// ---- the review of the MCP toolset (F5, F6): what a toolset's listing may put into a run ----

/// The tool names a run offers the model, and how the run ended, for a toolset `ext` listing
/// these tools besides `fine` (whose call the model makes).
async fn offered_with(
    tools: Vec<stonetread_core::ToolsetTool>,
) -> (Vec<String>, stonetread_core::Outcome, ScriptedProvider) {
    let mut listed = tools;
    listed.push(toolset_tool("fine", &[]));
    let ext = TestToolset::new("ext", listed).gate(|_tool, _args, _cx| PermissionDecision::Open);
    let model = ScriptedProvider::new()
        .then_call("ext__fine", json!({}))
        .then_text("끝났습니다");
    let h = Harness::agents(1, one(&model, agent("a").toolset(ext).build().unwrap())).await;
    let t = thread("t");
    let outcome = ran(&h, ask(&t, "a")).await.outcome;
    let offered = model.requests()[0]
        .tool_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    (offered, outcome, model)
}

fn bare(name: &str, schema: Value) -> stonetread_core::ToolsetTool {
    stonetread_core::ToolsetTool::builder(name)
        .description("A tool.")
        .input_schema(schema)
        .build()
}

#[tokio::test]
async fn a_toolset_tool_whose_name_a_model_cannot_take_is_left_out() {
    let (offered, outcome, model) = offered_with(vec![
        bare("files.read", json!({"type": "object"})),
        bare("search pages", json!({"type": "object"})),
        bare(&"l".repeat(70), json!({"type": "object"})),
        bare("fine_name", json!({"type": "object"})),
    ])
    .await;
    assert_eq!(offered, ["ext__fine_name", "ext__fine"]);
    assert_eq!(
        outcome,
        stonetread_core::Outcome::Succeeded,
        "the run goes on with the others"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_toolset_tool_whose_schema_is_not_an_object_schema_is_left_out() {
    let (offered, outcome, _) = offered_with(vec![
        bare("stringly", json!({"type": "string"})),
        bare("untyped", json!({"properties": {}})),
    ])
    .await;
    assert_eq!(offered, ["ext__fine"]);
    assert_eq!(outcome, stonetread_core::Outcome::Succeeded);
}

#[tokio::test]
async fn a_toolset_tool_whose_schema_is_too_deep_or_too_large_is_left_out() {
    let deep = json!({"type": "object", "properties": {"a": nested(40)}});
    let large = json!({"type": "object", "description": "x".repeat(70 * 1024)});
    let at_the_limit = json!({"type": "object", "properties": {"a": nested(30)}});
    let (offered, outcome, _) = offered_with(vec![
        bare("deep", deep),
        bare("large", large),
        bare("just_fits", at_the_limit),
    ])
    .await;
    assert_eq!(offered, ["ext__just_fits", "ext__fine"]);
    assert_eq!(outcome, stonetread_core::Outcome::Succeeded);
}

#[tokio::test]
async fn a_long_toolset_tool_description_is_cut_with_a_marker() {
    let chatty = stonetread_core::ToolsetTool::builder("chatty")
        .description("가".repeat(1024 * 1024))
        .input_schema(json!({"type": "object"}))
        .build();
    let (_, outcome, model) = offered_with(vec![chatty]).await;
    assert_eq!(outcome, stonetread_core::Outcome::Succeeded);
    let spec = model.requests()[0]
        .request
        .tools
        .iter()
        .find(|spec| spec.name == "ext__chatty")
        .cloned()
        .unwrap();
    assert!(spec.description.len() <= stonetread_core::limits::MAX_TOOLSET_DESCRIPTION_BYTES);
    assert!(
        spec.description.ends_with(&format!(
            " [Cut: the description was {} bytes.]",
            3 * 1024 * 1024
        )),
        "{}",
        &spec.description[spec.description.len() - 60..]
    );
    assert!(spec.description.starts_with("가가가"));
}

#[tokio::test]
async fn a_left_out_tool_is_warned_once_per_listing_and_tool() {
    let (log, _guard) = capture();
    let (offered, _, _) = offered_with(vec![
        bare("files.read", json!({"type": "object"})),
        bare("stringly", json!({"type": "string"})),
    ])
    .await;
    assert_eq!(offered, ["ext__fine"]);
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    let warnings: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("a toolset tool is left out of the run"))
        .collect();
    assert_eq!(warnings.len(), 2, "{text}");
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("toolset=\"ext\"") || line.contains("toolset=ext")),
        "{text}"
    );
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("files.read") && line.contains("full name"))
    );
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("stringly") && line.contains("object schema"))
    );
}

// ---- the tool result limit is the agent's ----

/// A 300 KiB result: cut at the default 128 KiB, and kept whole under an agent's 1 MiB.
#[tokio::test]
async fn a_tool_result_is_cut_at_the_agents_limit() {
    let big = "x".repeat(300 * 1024);
    for (policy, kept_whole) in [
        (None, false),
        (Some(ContextPolicy::new().tool_result_limit(1 << 20)), true),
    ] {
        let model = ScriptedProvider::new()
            .then_call("big", json!({}))
            .then_text("받았습니다");
        let mut built = agent("a").tool(support::tools::answering("big", &big));
        if let Some(policy) = policy {
            built = built.context_policy(policy);
        }
        let h = Harness::agents(1, Parts::new(&model).agent(built.build().unwrap())).await;
        let t = thread("t");
        h.a()
            .engine
            .run(ask(&t, "a"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let stored = h
            .messages(&t)
            .await
            .into_iter()
            .find(|m| m.message.role == stonetread_core::Role::Tool)
            .unwrap()
            .message
            .content;
        let read = results(&model.requests()[1]).remove(0).1;
        assert_eq!(read, stored, "the model reads what is stored");
        if kept_whole {
            assert_eq!(stored, big);
        } else {
            assert!(stored.len() <= 128 * 1024, "{}", stored.len());
            assert!(big.starts_with(stored.rsplit_once('\n').unwrap().0));
            assert!(stored.ends_with("bytes are kept.]"), "the marker");
        }
        assert_eq!(model.remaining(), 0);
    }
    // Outside 1 KiB to 1 MiB, the agent is refused when it is built.
    for limit in [512, 2 << 20] {
        let refused = agent("a")
            .context_policy(ContextPolicy::new().tool_result_limit(limit))
            .build()
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{limit}");
    }
}

/// D14: an approved call's result is cut to the agent's limit exactly as any other: it is the
/// tool's own output, with no wrapper added after the cut.
#[tokio::test]
async fn an_approved_calls_result_is_cut_to_the_agents_limit_like_any_other() {
    let big = "가".repeat(4 * 1024 / 3 + 1);
    let mut stored = Vec::new();
    for approved in [false, true] {
        let mut tool = support::tools::answering("big", &big);
        if approved {
            tool = tool.approval();
        }
        let model = ScriptedProvider::new()
            .then_call("big", json!({}))
            .then_text("받았습니다");
        let built = agent("a")
            .tool(tool)
            .context_policy(ContextPolicy::new().tool_result_limit(1024));
        let h = Harness::agents(1, Parts::new(&model).agent(built.build().unwrap())).await;
        let t = thread("t");
        let me = person("minsu");
        let result = h
            .a()
            .engine
            .run(ask(&t, "a").requested_by(me.clone()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        if approved {
            let asks = interrupts(&result);
            h.a()
                .engine
                .answer(
                    &t,
                    vec![stonetread_core::Answer::approve(asks[0].id.clone())],
                    &me,
                )
                .await
                .unwrap()
                .wait()
                .await
                .unwrap();
        }
        let message = h
            .messages(&t)
            .await
            .into_iter()
            .find(|m| m.message.role == stonetread_core::Role::Tool)
            .unwrap()
            .message;
        assert!(message.content.len() <= 1024, "{}", message.content.len());
        stored.push(message.content);
        assert_eq!(model.remaining(), 0);
    }
    assert_eq!(stored[0], stored[1], "the same bytes, approved or not");
}

#[tokio::test]
async fn a_named_limit_distinguishes_toolsets_and_skips_excess_gates() {
    let search = |name: &str| {
        TestToolset::new(name, vec![toolset_tool("search", &[])])
            .gate(|_, _, _| PermissionDecision::Open)
    };
    let local = search("local");
    let remote = search("remote");
    let a = agent("a")
        .toolset(local.clone())
        .toolset(remote.clone())
        .tool_call_limit("remote__search", 1)
        .build()
        .unwrap();
    let model = ScriptedProvider::new()
        .then_call("remote__search", json!({}))
        .then(Reply::call("remote__search", json!({})).and_call("local__search", json!({})))
        .then_text("done");
    let h = Harness::agents(1, one(&model, a)).await;
    let t = thread("toolsets");
    assert_eq!(ran(&h, ask(&t, "a")).await.text(), "done");
    assert_eq!((local.calls().len(), remote.calls().len()), (1, 1));
    assert_eq!(
        calls_named(&h, &t, "remote__search").await[1].status,
        ToolCallStatus::Denied
    );
    model.assert_done();
}

#[test]
fn agent_tool_limits_validate_names_and_positive_counts() {
    assert!(agent("a").max_tool_calls(0).build().is_err());
    assert!(agent("a").tool_call_limit("search", 0).build().is_err());
    assert!(agent("a").tool_call_limit("not valid", 1).build().is_err());
    let configured = agent("a")
        .max_tool_calls(5)
        .tool_call_limit("kb__search", 2)
        .build()
        .unwrap();
    assert_eq!(configured.max_tool_calls(), Some(5));
    assert_eq!(configured.tool_call_limits()["kb__search"], 2);
}

crate::both!(tool_limits_follow_model_order_across_parallel_calls);
async fn tool_limits_follow_model_order_across_parallel_calls(backend: Backend) {
    use ToolCallStatus::{Denied, Succeeded};
    let (search, searches) = counting("search");
    let (read, reads) = counting("read");
    let model = ScriptedProvider::new()
        .then(
            Reply::call("search", json!({}))
                .and_call("search", json!({}))
                .and_call("read", json!({}))
                .and_call("read", json!({})),
        )
        .then_text("summary")
        .then_call("search", json!({}))
        .then_text("new request");
    let agent = agent("a")
        .tools([search, read])
        .max_tool_calls(3)
        .tool_call_limit("search", 1)
        .build()
        .unwrap();
    let Some(h) = Harness::agents_on(backend, 1, Parts::new(&model).agent(agent)).await else {
        return;
    };
    let t = thread("parallel-limits");
    assert_eq!(ran(&h, ask(&t, "a")).await.text(), "summary");
    assert_eq!((searches.get(), reads.get()), (1, 1));
    let calls = h.calls(&t).await;
    assert_eq!(
        calls.iter().map(|c| c.status).collect::<Vec<_>>(),
        [Succeeded, Denied, Succeeded, Denied]
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.status == Denied)
            .all(|c| c.started_at.is_none() && c.allowed_by.is_none())
    );
    assert_eq!(
        results(&model.requests()[1])
            .iter()
            .filter(|(_, result)| result.contains("Tool call limit"))
            .count(),
        2
    );
    assert_eq!(ran(&h, ask(&t, "a")).await.text(), "new request");
    assert_eq!(searches.get(), 2);
    model.assert_done();
}

crate::both!(tool_limits_count_approval_once_and_do_not_reopen_a_question);
async fn tool_limits_count_approval_once_and_do_not_reopen_a_question(backend: Backend) {
    let (save, saves) = counting("save");
    let (read, reads) = counting("read");
    let model = ScriptedProvider::new()
        .then_call("save", json!({}))
        .then(Reply::call("read", json!({})).and_call("save", json!({})))
        .then_text("finished");
    let a = agent("a")
        .tool(save.approval())
        .tool(read)
        .tool_call_limit("save", 1)
        .max_tool_calls(2)
        .build()
        .unwrap();
    let Some(h) = Harness::agents_on(backend, 1, Parts::new(&model).agent(a)).await else {
        return;
    };
    let t = thread("approved-limits");
    let me = person("requester");
    let first = ran(&h, ask(&t, "a").requested_by(me.clone())).await;
    let next = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(first.pending_questions[0].id.clone())],
            &me,
        )
        .await
        .unwrap();
    assert_eq!(next.wait().await.unwrap().text(), "finished");
    assert_eq!((saves.get(), reads.get()), (1, 1));
    assert_eq!(
        calls_named(&h, &t, "save").await[1].status,
        ToolCallStatus::Denied
    );
    model.assert_done();
}

#[tokio::test]
async fn an_approved_continuation_uses_the_operations_remaining_model_calls() {
    let (tool, _) = counting("count");
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("separate task");
    let h = Setup::new(1)
        .auto()
        .agents(one(
            &model,
            agent("a").tool(tool.approval()).build().unwrap(),
        ))
        .settings(|settings| settings.limits.operation_max_model_calls = Some(1))
        .memory()
        .await;
    let t = thread("limits");
    let me = person("requester");
    let first = ran(
        &h,
        ask(&t, "a")
            .message(said("requester", "start"))
            .requested_by(me.clone()),
    )
    .await;
    let question = &first.pending_questions[0];
    let resumed = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(question.id.clone())], &me)
        .await
        .unwrap();
    resumed.wait().await.unwrap();
    assert_eq!(
        h.run(&resumed.run_ref()).await.error.unwrap().code(),
        ErrorCode::BudgetExceeded
    );
    let second = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("requester", "new work")))
        .await
        .unwrap();
    second.wait().await.unwrap();
    assert_eq!(
        h.run(&second.run_ref()).await.status,
        stonetread_core::RunStatus::Succeeded
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_operation_time_budget_stops_a_paused_model() {
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("partial").pause_after(0, pause));
    let h = Setup::new(1)
        .auto()
        .agents(one(&model, agent("a").build().unwrap()))
        .settings(|settings| settings.limits.operation_timeout = Some(Duration::from_millis(100)))
        .memory()
        .await;
    let run = h.a().engine.run(ask(&thread("t"), "a")).await.unwrap();
    run.wait().await.unwrap();
    assert_eq!(
        h.run(&run.run_ref()).await.error.unwrap().code(),
        ErrorCode::BudgetExceeded
    );
}
