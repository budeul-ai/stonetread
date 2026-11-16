//! Every extension trait the facade exports, implemented with `stonetread` alone (review F4).
//! The imports below are the only ones: nothing from `stonetread_core` or another crate of the
//! framework. `ModelProvider` and `RunObserver` are implemented in tests/runtime.rs (`Echo`) and
//! tests/observer.rs.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty`.

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;
use stonetread::chrono::{DateTime, Utc};
use stonetread::event::{
    EventDraft, EventPlan, EventTranslator, ReadBackBase, RunEvent, RunScope, StoredEvent,
    ThreadMoment,
};
use stonetread::prelude::*;
use stonetread::store::{
    CancelOutcome, CancelTarget, CompactionRecord, EventBatch, EventRange, ExpiredQuestion, Fence,
    Fenced, InputOutcome, LeaseState, MessageQuery, ModelCallFinish, ModelCallRecord,
    ModelCallStart, NewCompaction, NewRun, ObserverRow, PostQuestion, Prepared, PruneOutcome,
    QuestionQuery, QuestionRecord, Release, RunFinish, RunFinished, RunPreparation, RunQuery,
    RunRecord, RunRequested, RunStartWrite, StartOutcome, StepInput, StepStart, StepWrite,
    StepWritten, StoreFuture, StoredConversation, ThreadActivity, ThreadHead, ThreadInput,
    ThreadRecord, ToolCallQuery, ToolCallRecord, ToolCallStart, ToolCallStarted, ToolCallUpdate,
};
use stonetread::testing::ScriptedProvider;
use stonetread::{
    CompactionInput, CompactionOutput, CustomCompaction, CustomSummary, GateOutput, GrantId,
    GrantLookup, IntoTool, MayAnswerOutput, NewGrant, PostedQuestion, RunRef, RunSummary,
    RunSummaryQuery, Store, SummaryInput, SummaryOutput, ToolContextParts, ToolHost, ToolOutput,
    Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetTool,
};
use support::scripted_agent;

// ---- Store ----

/// A store that counts its calls and hands them to a `MemoryStore`.
#[derive(Clone, Default)]
struct Counted {
    inner: MemoryStore,
    calls: Arc<AtomicUsize>,
}

impl Counted {
    fn count(&self) {
        self.calls.fetch_add(1, Ordering::Relaxed);
    }
}

#[rustfmt::skip]
impl Store for Counted {
    fn now(&self) -> StoreFuture<'_, DateTime<Utc>> {
        self.count();
        self.inner.now()
    }

    fn request_run<'a>(&'a self, request: NewRun, plan: EventPlan<'a>,) -> StoreFuture<'a, RunRequested> {
        self.count();
        self.inner.request_run(request, plan)
    }

    fn record_input<'a>(&'a self, input: ThreadInput, plan: EventPlan<'a>,) -> StoreFuture<'a, InputOutcome> {
        self.count();
        self.inner.record_input(input, plan)
    }

    fn cancel<'a>(&'a self, target: CancelTarget, client_tool_timeout: Duration, plan: EventPlan<'a>,) -> StoreFuture<'a, CancelOutcome> {
        self.count();
        self.inner.cancel(target, client_tool_timeout, plan)
    }

    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        self.count();
        self.inner.cancel_requests(runs)
    }

    fn expire_question<'a>(&'a self, thread_id: &'a ThreadId, question_id: &'a QuestionId, client_tool_timeout: Duration, plan: EventPlan<'a>,) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        self.count();
        self.inner.expire_question(thread_id, question_id, client_tool_timeout, plan)
    }

    fn queue_continuations(&self, limit: u32) -> StoreFuture<'_, Vec<RunRecord>> {
        self.count();
        self.inner.queue_continuations(limit)
    }

    fn start_run<'a>(&'a self, run: &'a RunRef, start: RunStartWrite,) -> StoreFuture<'a, StartOutcome> {
        self.count();
        self.inner.start_run(run, start)
    }

    fn take_over<'a>(&'a self, run: &'a RunRef, lease_owner: &'a str, lease_duration: Duration,) -> StoreFuture<'a, Option<RunRecord>> {
        self.count();
        self.inner.take_over(run, lease_owner, lease_duration)
    }

    fn renew_leases<'a>(&'a self, lease_owner: &'a str, runs: &'a [(RunRef, u32)], lease_duration: Duration,) -> StoreFuture<'a, Vec<LeaseState>> {
        self.count();
        self.inner.renew_leases(lease_owner, runs, lease_duration)
    }

    fn release_run<'a>(&'a self, run: &'a RunRef, lease_owner: &'a str, attempt: u32, how: Release,) -> StoreFuture<'a, ()> {
        self.count();
        self.inner.release_run(run, lease_owner, attempt, how)
    }

    fn prepare_run<'a>(&'a self, run: &'a RunRef, fence: Fence, preparation: RunPreparation,) -> StoreFuture<'a, Fenced<Prepared>> {
        self.count();
        self.inner.prepare_run(run, fence, preparation)
    }

    fn begin_step<'a>(&'a self, run: &'a RunRef, fence: Fence, step: StepStart,) -> StoreFuture<'a, Fenced<StepInput>> {
        self.count();
        self.inner.begin_step(run, fence, step)
    }

    fn write_step<'a>(&'a self, run: &'a RunRef, fence: Fence, step: StepWrite,) -> StoreFuture<'a, Fenced<StepWritten>> {
        self.count();
        self.inner.write_step(run, fence, step)
    }

    fn start_tool_calls<'a>(&'a self, run: &'a RunRef, fence: Fence, calls: Vec<ToolCallStart>,) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        self.count();
        self.inner.start_tool_calls(run, fence, calls)
    }

    fn update_tool_calls<'a>(&'a self, run: &'a RunRef, fence: Fence, updates: Vec<ToolCallUpdate>, events: Vec<EventDraft>,) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        self.count();
        self.inner.update_tool_calls(run, fence, updates, events)
    }

    fn post_question<'a>(&'a self, run: &'a RunRef, fence: Fence, post: PostQuestion,) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        self.count();
        self.inner.post_question(run, fence, post)
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        self.count();
        self.inner.flush_events(batches)
    }

    fn save_compaction<'a>(&'a self, run: &'a RunRef, fence: Fence, compaction: NewCompaction,) -> StoreFuture<'a, Fenced<()>> {
        self.count();
        self.inner.save_compaction(run, fence, compaction)
    }

    fn start_model_call<'a>(&'a self, run: &'a RunRef, fence: Fence, call: ModelCallStart,) -> StoreFuture<'a, Fenced<u64>> {
        self.count();
        self.inner.start_model_call(run, fence, call)
    }

    fn finish_model_call<'a>(&'a self, run: &'a RunRef, fence: Fence, finish: ModelCallFinish,) -> StoreFuture<'a, Fenced<()>> {
        self.count();
        self.inner.finish_model_call(run, fence, finish)
    }

    fn finish_run<'a>(&'a self, run: &'a RunRef, fence: Fence, finish: RunFinish, plan: EventPlan<'a>,) -> StoreFuture<'a, Fenced<RunFinished>> {
        self.count();
        self.inner.finish_run(run, fence, finish, plan)
    }

    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        self.count();
        self.inner.startable_runs(limit)
    }

    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        self.count();
        self.inner.expired_leases(grace, limit)
    }

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ThreadId, QuestionId)>> {
        self.count();
        self.inner.expired_questions(limit)
    }

    fn threads_to_prune(&self, older_than: Duration, limit: u32) -> StoreFuture<'_, Vec<ThreadId>> {
        self.count();
        self.inner.threads_to_prune(older_than, limit)
    }

    fn prune_events<'a>(&'a self, thread_id: &'a ThreadId, older_than: Duration, max_rows: u32,) -> StoreFuture<'a, PruneOutcome> {
        self.count();
        self.inner.prune_events(thread_id, older_than, max_rows)
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        self.count();
        self.inner.due_observers(limit)
    }

    fn claim_observer<'a>(&'a self, run: &'a RunRef, observer: &'a str, hold_for: Duration,) -> StoreFuture<'a, bool> {
        self.count();
        self.inner.claim_observer(run, observer, hold_for)
    }

    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        self.count();
        self.inner.observer_delivered(run, observer)
    }

    fn observer_failed<'a>(&'a self, run: &'a RunRef, observer: &'a str, error: &'a str, retry_in: Option<Duration>,) -> StoreFuture<'a, ()> {
        self.count();
        self.inner.observer_failed(run, observer, error, retry_in)
    }

    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        self.count();
        self.inner.undelivered_observers()
    }

    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        self.count();
        self.inner.find_grant(lookup)
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        self.count();
        self.inner.grants(query)
    }

    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        self.count();
        self.inner.put_grant(grant)
    }

    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        self.count();
        self.inner.revoke_grant(grant_id, by)
    }

    fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        self.count();
        self.inner.thread(thread_id)
    }

    fn thread_heads<'a>(&'a self, thread_ids: &'a [ThreadId]) -> StoreFuture<'a, Vec<ThreadHead>> {
        self.count();
        self.inner.thread_heads(thread_ids)
    }

    fn thread_activity<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ThreadActivity> {
        self.count();
        self.inner.thread_activity(thread_id)
    }

    fn archive_thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ()> {
        self.count();
        self.inner.archive_thread(thread_id)
    }

    fn delete_thread<'a>(&'a self, thread_id: &'a ThreadId, plan: EventPlan<'a>,) -> StoreFuture<'a, CancelOutcome> {
        self.count();
        self.inner.delete_thread(thread_id, plan)
    }

    fn purge_thread<'a>(&'a self, thread_id: &'a ThreadId, max_rows: u32) -> StoreFuture<'a, bool> {
        self.count();
        self.inner.purge_thread(thread_id, max_rows)
    }

    fn conversation<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, StoredConversation> {
        self.count();
        self.inner.conversation(thread_id)
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        self.count();
        self.inner.run(run)
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        self.count();
        self.inner.runs(query)
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        self.count();
        self.inner.messages(query)
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        self.count();
        self.inner.tool_calls(query)
    }

    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        self.count();
        self.inner.questions(query)
    }

    fn latest_compaction<'a>(&'a self, thread_id: &'a ThreadId, agent: &'a AgentKey,) -> StoreFuture<'a, Option<CompactionRecord>> {
        self.count();
        self.inner.latest_compaction(thread_id, agent)
    }

    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        self.count();
        self.inner.model_calls(run)
    }

    fn events<'a>(&'a self, thread_id: &'a ThreadId, after_seq: u64, through_seq: Option<u64>, limit: u32,) -> StoreFuture<'a, Vec<StoredEvent>> {
        self.count();
        self.inner.events(thread_id, after_seq, through_seq, limit)
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        self.count();
        self.inner.run_summaries(query)
    }
}

#[tokio::test]
async fn a_store_is_implemented_with_stonetread_alone() -> stonetread::Result<()> {
    let store = Counted::default();
    let provider = ScriptedProvider::new().then_text("셌다");
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .store(store.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let result = runtime
        .run(
            RunRequest::new(&ThreadId::generate(), "assistant")
                .message(Message::user("세어 봐").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "셌다");
    assert!(store.calls.load(Ordering::Relaxed) > 0);
    runtime.shutdown().await;
    provider.assert_done();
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
            Ok(ToolsetListing {
                tools: vec![ToolsetTool::new(
                    "echo",
                    "Echoes.",
                    json!({ "type": "object" }),
                )],
                revision: None,
                stale: false,
            })
        })
    }

    fn gate(&self, _tool: &ToolsetTool, _cx: &ToolContext) -> Gate {
        Gate::Open
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        _cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            Ok(ToolsetOutput {
                content: format!("echo: {}", call.arguments),
                is_error: false,
            })
        })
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
            RunRequest::new(&ThreadId::generate(), "assistant")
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
        Some(SummaryOutput {
            request: input
                .request
                .first()
                .map_or_else(String::new, |m| m.text().to_owned()),
            response: input.response.chars().take(4).collect(),
        })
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
            Ok(ContextAddition {
                instructions: vec![Instruction::new("briefing", "오늘은 휴일이다.")],
                messages: vec![],
            })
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
            RunRequest::new(&ThreadId::generate(), "anyone")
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
        Tool::function(
            "clock",
            "Tells the time.",
            json!({ "type": "object" }),
            |_cx, _| async { Ok::<_, ToolError>("정오") },
        )
    }
}

/// An application's own decision, which the gate and `may_answer` read.
struct Decision(bool);

impl GateOutput for Decision {
    fn into_gate(self) -> Result<Gate, GateError> {
        Ok(if self.0 {
            Gate::Open
        } else {
            Gate::deny("the policy says no")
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
            RunRequest::new(&ThreadId::generate(), "assistant")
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
