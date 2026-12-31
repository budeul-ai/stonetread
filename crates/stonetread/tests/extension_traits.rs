//! Every extension trait the facade exports, implemented with `stonetread` alone.
//! The imports below are the only ones: nothing from `stonetread_core` or another crate of the
//! framework. `ModelProvider` and `RunObserver` are implemented in tests/runtime.rs (`Echo`) and
//! tests/observer.rs.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty`.

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use stonetread::agui;

use serde_json::json;
use stonetread::event::{
    EventDraft, EventTranslator, ReadBackBase, RunEvent, RunScope, StoredEvent, ThreadMoment,
};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{
    AgentResolver, Compaction, ContextAddition, ContextError, ContextPolicy, ContextSource,
    ErrorCode, GateError, Instruction, Question, ResolveError, RunStart, SummaryPolicy, ToolEvent,
    callbacks::BoxFuture,
};
use stonetread::{
    CompactionInput, CompactionOutput, CustomCompaction, CustomSummary, GateOutput, IntoTool,
    MayAnswerOutput, PostedQuestion, RunSummaryQuery, Store, SummaryInput, SummaryOutput,
    ToolContextParts, ToolHost, ToolOutput, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing,
    ToolsetOutput, ToolsetTool,
};
use support::scripted_agent;

// ---- Store ----

/// Count exact run reads while forwarding every operation to a `MemoryStore`.
#[derive(Clone, Default)]
struct Counted {
    inner: MemoryStore,
    run_reads: Arc<AtomicUsize>,
}

impl Counted {
    fn count(&self, method: &str) {
        if method == "run" {
            self.run_reads.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Store for Counted {
    stonetread::forward_store_methods!((inner, count);
        event_writes, run_state, sweeps, observers, grants, thread_admin, reads
    );
}

#[tokio::test]
async fn a_store_is_implemented_with_stonetread_alone() -> stonetread::Result<()> {
    let store = Counted::default();
    let provider = ScriptedProvider::new()
        .then_text("셌다")
        .then_text("답변 완료")
        .then_text("독립 작업 완료");
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .store(store.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let result = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("세어 봐").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "셌다");
    assert!(store.run_reads.load(Ordering::Relaxed) > 0);
    let thread = ThreadId::generate();
    let input = support::request(
        &thread,
        serde_json::json!([{"id":"m","role":"user","content":"hi"}]),
        serde_json::json!([]),
        serde_json::json!([]),
    );
    let mut stream = agui::respond(
        &runtime,
        &thread,
        "assistant",
        &input,
        &Author::user("1"),
        None,
    )
    .await?;
    while let Some(frame) = stream.next().await {
        frame?;
    }
    let stored = runtime.stored_messages(&thread).await?;
    assert_eq!(
        stored
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["hi", "답변 완료"]
    );
    let by = Author::user("1");
    let independent = runtime
        .run(RunRequest::threadless("assistant").requested_by(&by))
        .await?;
    assert!(independent.conversation_id().is_none());
    assert_eq!(independent.wait().await?.text(), "독립 작업 완료");
    let original = independent.run_ref();
    drop(independent);
    runtime.shutdown().await;
    // No worker can contribute background reads. Reconnect and read progress
    // through the public facade, then check a different caller on the same handle.
    store.run_reads.store(0, Ordering::Relaxed);
    let run = runtime.run_handle(&original);
    assert_eq!(run.status, None);
    assert_eq!(store.run_reads.load(Ordering::Relaxed), 0);
    assert_eq!(run.progress(&by).await?.origin, original);
    assert_eq!(store.run_reads.load(Ordering::Relaxed), 1);
    assert_eq!(
        run.progress(&Author::user("2")).await.unwrap_err().code(),
        ErrorCode::RunNotFound
    );
    assert_eq!(store.run_reads.load(Ordering::Relaxed), 2);
    provider.assert_done();
    Ok(())
}

/// A wrapper may forward event writes but implement its own reads. It must
/// explicitly advertise delegated support only when both paths are ready.
#[tokio::test]
async fn a_store_wrapper_opts_into_delegated_approvals_explicitly() -> stonetread::Result<()> {
    let store = Counted::default();
    assert!(store.inner.supports_delegated_approvals());
    assert!(!store.supports_delegated_approvals());
    let model = ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("sent");
    let builder = || {
        Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
            .agent(scripted_agent(
                "assistant",
                vec![support::approval_tool("send")],
            ))
    };
    let error = builder()
        .delegated_approvals(true)
        .build()
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);

    let runtime = builder().build().await?;
    let thread = ThreadId::generate();
    let by = Author::user("sam");
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("Send").author(&by)))
        .await?;
    let result = run.wait().await?;
    let pending = runtime.questions_for(&by).thread(&thread).await?.items;
    assert_eq!(pending.len(), 1);
    assert_eq!(result.pending_questions, pending);
    let resumed = runtime
        .answer(&thread, [Answer::approve(&pending[0].id)], &by)
        .await?;
    assert_eq!(resumed.wait().await?.text(), "sent");
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

/// An exact private run reference cannot bypass the capability check, even
/// when a second worker created the approval using a fully capable store.
#[tokio::test]
async fn exact_answer_requires_a_capable_store_for_a_delegated_run() -> stonetread::Result<()> {
    let store = Counted::default();
    let model = ScriptedProvider::new().then_call("send", json!({}));
    let mail = Agent::builder("mail")
        .model("scripted")
        .collaboration(Collaboration::new())
        .tool(support::approval_tool("send"))
        .build()?;
    let writer = support::builder(&store.inner, &model)
        .delegated_approvals(true)
        .agent(mail)
        .build()
        .await?;
    let reader = Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(scripted_agent("mail", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let by = Author::user("sam");
    let task = writer
        .start_task(TaskRequest::new(&thread, "mail", &by, "one", "Send"))
        .await?;
    let questions = support::within("approval", task.wait_for_questions(&by))
        .await?
        .unwrap();
    let q = &questions[0];
    let request = RunRef::standalone_child(task.snapshot().await?.instance_id, &q.run_id);
    let error = reader
        .run_handle(&request)
        .answer([Answer::approve(&q.id)], &by)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        writer.questions_for(&by).thread(&thread).await?.items,
        questions
    );
    task.cancel().await?;
    reader.shutdown().await;
    writer.shutdown().await;
    model.assert_done();
    Ok(())
}

// ---- Toolset ----

/// A toolset of one tool that echoes its arguments.
struct Echoes;

impl Toolset for Echoes {
    fn name(&self) -> &'static str {
        "echoes"
    }

    fn list_tools<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            Ok(ToolsetListing::new([ToolsetTool::builder("echo")
                .description("Echoes.")
                .input_schema(json!({ "type": "object" }))
                .build()]))
        })
    }

    fn gate(
        &self,
        _tool: &ToolsetTool,
        _arguments: &serde_json::Value,
        _cx: &ToolContext,
    ) -> PermissionDecision {
        PermissionDecision::Open
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        _cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move { Ok(ToolsetOutput::new(format!("echo: {}", call.arguments))) })
    }
}

#[tokio::test]
async fn a_toolset_is_implemented_with_stonetread_alone() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_call("echoes__echo", json!({ "word": "안녕" }))
        .then_text("되울렸다");
    let agent = Agent::builder("assistant")
        .model("scripted")
        .toolset(Echoes)
        .build()?;
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .agent(agent)
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("되울려").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert!(support::request_text(&provider, 1).contains(r#"echo: {"word":"안녕"}"#));
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- CustomSummary, CustomCompaction ----

struct FirstWords;

impl CustomSummary for FirstWords {
    fn summarize(&self, input: &SummaryInput) -> Option<SummaryOutput> {
        Some(SummaryOutput::new(
            input
                .request
                .first()
                .map_or_else(String::new, |m| m.text().to_owned()),
            input.response.chars().take(4).collect::<String>(),
        ))
    }
}

struct KeepAll;

impl CustomCompaction for KeepAll {
    fn compact<'a>(
        &'a self,
        _input: &'a CompactionInput,
    ) -> BoxFuture<'a, Result<Option<CompactionOutput>, ContextError>> {
        Box::pin(async { Ok(None) })
    }
}

#[tokio::test]
async fn a_custom_summary_and_compaction_are_implemented_with_stonetread_alone()
-> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("길고 긴 답이다");
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::custom("keep-all", KeepAll))
                .run_summary(SummaryPolicy::custom("first-words", FirstWords)),
        )
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("요약해 봐").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let summaries = runtime
        .run_summaries(RunSummaryQuery::new().threads([thread]))
        .await?;
    assert_eq!(
        (
            summaries[0].request.as_str(),
            summaries[0].response.as_str()
        ),
        ("요약해 봐", "길고 긴")
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- AgentResolver, ContextSource ----

struct OneAgent;

impl AgentResolver for OneAgent {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(async move {
            Ok(Agent::builder(start.agent().clone())
                .model("scripted")
                .context_source(Briefing)
                .build()?)
        })
    }
}

struct Briefing;

impl ContextSource for Briefing {
    fn before_run<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ContextAddition, ContextError>> {
        Box::pin(async {
            Ok(ContextAddition::new()
                .instructions([Instruction::new("briefing", "오늘은 휴일이다.")]))
        })
    }
}

#[tokio::test]
async fn a_resolver_and_a_context_source_are_implemented_with_stonetread_alone()
-> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("쉬세요");
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .agent_resolver(OneAgent)
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "anyone")
                .message(Message::user("뭐 해?").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert!(
        provider.requests()[0]
            .instructions()
            .contains("오늘은 휴일이다.")
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- IntoTool, GateOutput, MayAnswerOutput ----

/// An application type that is a tool.
struct Clock;

impl IntoTool for Clock {
    fn into_tool(self) -> Tool {
        Tool::builder("clock")
            .description("Tells the time.")
            .input_schema(json!({ "type": "object" }))
            .function(|_cx, _| async { Ok::<_, ToolError>("정오") })
    }
}

/// An application's own decision, which the gate and `may_answer` read.
struct Decision(bool);

impl GateOutput for Decision {
    fn into_gate(self) -> Result<PermissionDecision, GateError> {
        Ok(if self.0 {
            PermissionDecision::Open
        } else {
            PermissionDecision::deny("the policy says no")
        })
    }
}

impl MayAnswerOutput for Decision {
    fn into_allowed(self) -> Result<bool, GateError> {
        Ok(self.0)
    }
}

#[tokio::test]
async fn a_tool_type_and_the_hooks_outputs_are_implemented_with_stonetread_alone()
-> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_call("clock", json!({}))
        .then_text("거절됐다");
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(Clock)
                .build()?,
        )
        .gate(|_call, _cx| async { Decision(false) })
        .may_answer(|_question, _answer, _by| async { Decision(true) })
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("몇 시야?").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert!(support::request_text(&provider, 1).contains("the policy says no"));
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- ToolHost ----

/// What a test gives a tool for `post_question` and `emit`.
#[derive(Default)]
struct Host {
    posted: std::sync::Mutex<Vec<String>>,
}

impl ToolHost for Host {
    fn post_question<'a>(
        &'a self,
        cx: &'a ToolContext,
        question: Question,
    ) -> BoxFuture<'a, ToolResult<PostedQuestion>> {
        Box::pin(async move {
            self.posted.lock().unwrap().push(question.message.clone());
            Ok(PostedQuestion {
                id: stonetread::QuestionId::posted(cx.tool_call_id(), 1),
            })
        })
    }

    fn emit(&self, _cx: &ToolContext, _event: ToolEvent) {}
}

/// 묻고 간다.
#[tool]
async fn ask_later(cx: &ToolContext) -> ToolResult<String> {
    let posted = cx.post_question(Question::new("나중에 볼까요?")).await?;
    Ok(posted.id.to_string())
}

#[tokio::test]
async fn a_tool_host_is_implemented_with_stonetread_alone() {
    let host = Arc::new(Host::default());
    let mut parts =
        ToolContextParts::new("t-1".into(), "r-1".into(), "assistant".into(), "c-1".into());
    parts.host = Some(host.clone());
    let output: ToolOutput = ask_later()
        .call(ToolContext::new(parts), json!({}))
        .await
        .expect("the tool runs");
    assert_eq!(output.content, "c-1:q1");
    assert_eq!(host.posted.lock().unwrap().as_slice(), ["나중에 볼까요?"]);
}

// ---- EventTranslator: the output part's; implemented here only to show it can be ----

struct Silent;

impl EventTranslator for Silent {
    fn run_event(&self, _run: &RunScope<'_>, _event: &RunEvent) -> Vec<EventDraft> {
        Vec::new()
    }

    fn news(&self, _at: &ThreadMoment) -> Vec<EventDraft> {
        Vec::new()
    }

    fn read_back(&self, _events: &[StoredEvent], _base: &ReadBackBase) -> Vec<RunEvent> {
        Vec::new()
    }
}

#[test]
fn an_event_translator_is_implemented_with_stonetread_alone() {
    let translator: Arc<dyn EventTranslator> = Arc::new(Silent);
    assert!(
        translator
            .read_back(&[], &ReadBackBase::default())
            .is_empty()
    );
}
