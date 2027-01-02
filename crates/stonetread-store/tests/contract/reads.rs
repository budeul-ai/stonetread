//! RD1 to RD6 (the order of reads), and the reads and sweeps that have no statement of their
//! own: the engine and the output part build on them, so every store must answer them the
//! same way.

use std::time::Duration;

use stonetread_core::{
    Answer, ErrorCode, GrantId, GrantQuery, Message, MessageQuery, NewCompaction, NewGrant,
    QuestionQuery, QuestionStatus, Role, RunQuery, RunStatus, RunSummaryQuery, RunsOn, ThreadHead,
    ThreadId, ToolCallStatus,
};

use super::Harness;
use super::build::{
    AGENT, KIM, LEASE, LEE, OTHER_AGENT, POD_1, all_messages, answering, approval, calls_query,
    draft, ending_on, finish, input, new_run, none, posted, purge_all, quiet, result, run_ref,
    running, said, step_with_calls, thread,
};

/// RD1: `messages` returns rows in `seq` order, after a sequence number, through one, of one
/// run, the visible ones only and at most so many; an assistant message carries its calls
/// back.
pub async fn rd1_messages_come_in_seq_order_by_their_filters(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![said("m-z", "하나"), said("m-a", "둘")];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    writer
        .prepare(&*h.store, vec![said("h-1", "숨은 맥락")])
        .await;
    writer
        .write_step(
            &*h.store,
            step_with_calls("a-1", &["call-1"], RunsOn::Toolset),
        )
        .await;
    let read = async |query: MessageQuery| -> Vec<u64> {
        h.store
            .messages(&query)
            .await
            .unwrap()
            .iter()
            .map(|message| message.seq)
            .collect()
    };

    assert_eq!(read(all_messages("t-1")).await, [1, 2, 3, 4]);
    let ids: Vec<String> = h
        .store
        .messages(&all_messages("t-1"))
        .await
        .unwrap()
        .iter()
        .map(|message| message.id.to_string())
        .collect();
    assert_eq!(ids, ["m-z", "m-a", "h-1", "a-1"]);
    let range = all_messages("t-1").after_seq(1).through_seq(3);
    assert_eq!(read(range).await, [2, 3]);
    let of_run = all_messages("t-1").run("r-1");
    assert_eq!(read(of_run).await, [3, 4]);
    let visible = all_messages("t-1").visible_only();
    assert_eq!(read(visible).await, [1, 2, 4]);
    let limited = all_messages("t-1").limit(2);
    assert_eq!(read(limited).await, [1, 2]);
    let assistant = h
        .store
        .messages(&all_messages("t-1"))
        .await
        .unwrap()
        .remove(3);
    let call = &assistant.tool_calls[0];
    assert_eq!(
        (call.id.as_str(), call.runs_on),
        ("call-1", RunsOn::Toolset)
    );
    assert_eq!(call.arguments, r#"{"to":"team@example.com"}"#);
}

/// Preserve source positions for hidden turns. Standalone journals are never conversations.
pub async fn rd1_tails_match_exact_scope_and_last_source_position(h: &Harness) {
    let mut private = new_run("shared", "shared", AGENT, Some(KIM));
    private.scope = stonetread_core::ExecutionScope::standalone(&private.run_id);
    private.messages.push(said("note", "standalone"));
    h.store.request_run(private, &quiet).await.unwrap();
    for (room, message) in [
        ("shared", said("note", "visible")),
        ("target", said("note", "private").for_agent(AGENT)),
        ("hidden", said("note", "hidden").visible(false)),
    ] {
        let mut run = new_run(room, "run", AGENT, Some(KIM));
        run.messages = vec![said("older", "older"), message];
        h.store.request_run(run, &quiet).await.unwrap();
    }
    let keys = ["target", "shared", "missing", "hidden", "shared"].map(ThreadId::from);
    let rows = h.second.message_tails(&keys).await.unwrap();
    assert!(rows.iter().map(|r| &r.thread).eq(keys.iter()));
    assert_eq!(
        rows.iter().map(|r| r.head).collect::<Vec<_>>(),
        [2, 2, 0, 2, 2]
    );
    assert_eq!(rows[1].message.as_ref().unwrap().content, "visible");
    assert_eq!(rows[1], rows[4]);
    for n in [0, 2, 3] {
        assert!(rows[n].message.is_none());
    }
    assert_eq!(
        h.store
            .message_tails(&[ThreadId::from(" shared")])
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidId
    );
    assert_eq!(
        h.store
            .message_tails(&vec![keys[0].clone(); 101])
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
}

/// Both built-in stores implement the exact-key hint before applying a page limit.
pub async fn rd1_public_id_seeks_within_one_scope_and_preserves_projection(h: &Harness) {
    assert!(h.store.supports_public_id_hint());
    let mut private = new_run("room", "room", AGENT, Some(KIM));
    private.scope = stonetread_core::ExecutionScope::standalone(&private.run_id);
    private.messages.push(said("notice", "private journal"));
    h.store.request_run(private, &quiet).await.unwrap();
    let mut request = new_run("room", "public", AGENT, Some(KIM));
    request.messages = vec![
        said("notice", "only for one agent").for_agent(AGENT),
        said("hidden", "unlisted").visible(false),
        said("Notice", "different case"),
        said("notice", "original")
            .author(KIM)
            .metadata("edition", 4),
        said("only-targeted", "agent").for_agent(OTHER_AGENT),
    ];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "room", "public").await;
    writer.call(&*h.store, "first", &["earlier"]).await;
    writer.call(&*h.store, "second", &["a", "b"]).await;

    let seek = |id: &str| {
        let mut query = MessageQuery::new("room").visible_only().limit(1);
        query.public_id_hint = Some(id.into());
        query
    };
    let rows = h.store.messages(&all_messages("room")).await.unwrap();
    assert_eq!(rows.len(), 7);
    assert_eq!(
        h.second.messages(&seek("notice")).await.unwrap(),
        rows[3..4]
    );
    assert_eq!(rows[3].content, "original");
    let agent = seek("second").run("public").roles([Role::Assistant]);
    assert_eq!(h.second.messages(&agent).await.unwrap(), rows[6..]);
    assert_eq!(rows[6].tool_calls.len(), 2);
    let keys: Vec<_> = [
        "second",
        "notice",
        "Notice",
        "hidden",
        "only-targeted",
        "missing",
        "second",
    ]
    .into_iter()
    .map(|key| (ThreadId::from("room"), key.into()))
    .collect();
    assert_eq!(
        h.second.public_messages(&keys).await.unwrap(),
        [
            Some(rows[6].clone()),
            Some(rows[3].clone()),
            Some(rows[2].clone()),
            None,
            None,
            None,
            Some(rows[6].clone())
        ]
    );
    for query in [
        seek("missing"),
        seek("hidden"),
        seek("only-targeted"),
        seek("NOTICE"),
        seek("notice").after_seq(4),
        seek("notice").through_seq(3),
        seek("notice").roles([Role::Assistant]),
        seek("notice").limit(0),
        seek("second").run("other"),
    ] {
        assert!(
            h.store.messages(&query).await.unwrap().is_empty(),
            "{query:?}"
        );
    }
    assert_eq!(
        h.store.messages(&seek("bad id")).await.unwrap_err().code(),
        ErrorCode::InvalidId
    );
    assert_eq!(h.store.messages(&all_messages("room")).await.unwrap(), rows);
}

/// RD1: skip calls before the page and those on a message hidden inside the page.
pub async fn rd1_paged_messages_keep_only_their_own_calls_in_order(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "before", &["old"]).await;
    writer.call(&*h.store, "first", &["z", "a"]).await;
    let mut hidden = step_with_calls("hidden", &["private"], RunsOn::Server);
    hidden.messages[0].visible = false;
    writer.write_step(&*h.store, hidden).await;
    writer.call(&*h.store, "last", &["b"]).await;
    writer.call(&*h.store, "after", &["later"]).await;

    let page = all_messages("t-1").after_seq(1).visible_only().limit(2);
    let rows = h.store.messages(&page).await.unwrap();
    let calls: Vec<_> = rows
        .iter()
        .flat_map(|row| {
            row.tool_calls
                .iter()
                .map(|call| (row.seq, call.id.as_str()))
        })
        .collect();
    assert_eq!(calls, [(2, "z"), (2, "a"), (4, "b")]);
}

/// RD2: `tool_calls` returns rows in `(message_seq, ordinal)` order, by ids, run, agent,
/// statuses and "without a result".
pub async fn rd2_tool_calls_come_in_message_and_ordinal_order_by_their_filters(h: &Harness) {
    let mut first = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    first
        .call(&*h.store, "a-1", &["call-9", "call-1", "call-2"])
        .await;
    first
        .update_calls(
            &*h.store,
            vec![result(
                "call-9",
                &[ToolCallStatus::Pending],
                ToolCallStatus::Succeeded,
            )],
        )
        .await;
    first
        .update_calls(
            &*h.store,
            vec![result(
                "call-1",
                &[ToolCallStatus::Pending],
                ToolCallStatus::Succeeded,
            )],
        )
        .await;
    first.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut second = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    second.call(&*h.store, "a-2", &["call-3"]).await;
    let ids = async |query| -> Vec<String> {
        h.store
            .tool_calls(&query)
            .await
            .unwrap()
            .into_iter()
            .map(|call| call.tool_call_id.to_string())
            .collect()
    };

    assert_eq!(
        ids(stonetread_core::ToolCallQuery::new("t-1")).await,
        ["call-9", "call-1", "call-2", "call-3"]
    );
    assert_eq!(
        ids(calls_query("t-1", &["call-2", "call-3"])).await,
        ["call-2", "call-3"]
    );
    let of_run = stonetread_core::ToolCallQuery::new("t-1").run("r-2");
    assert_eq!(ids(of_run).await, ["call-3"]);
    let of_agent = stonetread_core::ToolCallQuery::new("t-1").agent(AGENT);
    assert_eq!(ids(of_agent).await, ["call-9", "call-1", "call-2"]);
    let pending = stonetread_core::ToolCallQuery::new("t-1").statuses([ToolCallStatus::Pending]);
    assert_eq!(ids(pending).await, ["call-2", "call-3"]);
    let without_result = stonetread_core::ToolCallQuery::new("t-1").without_result();
    assert_eq!(ids(without_result).await, ["call-2", "call-3"]);
}

/// RD10: a list of ids is a scope. `None` reads any call or question of the thread,
/// `Some(list)` only those, and an empty list matches nothing, whatever else the query asks.
pub async fn rd10_an_empty_id_list_reads_no_call_and_no_question(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("call-1")]))
        .await;
    let calls = async |query: stonetread_core::ToolCallQuery| -> Vec<String> {
        let found = h.store.tool_calls(&query).await.unwrap();
        found.iter().map(|c| c.tool_call_id.to_string()).collect()
    };
    let asked = async |query: QuestionQuery| -> Vec<String> {
        let found = h.store.questions(&query).await.unwrap();
        found.iter().map(|q| q.question_id.to_string()).collect()
    };

    let any_call = stonetread_core::ToolCallQuery::new("t-1");
    assert_eq!(any_call.ids, None);
    assert_eq!(calls(any_call.clone()).await, ["call-1", "call-2"]);
    assert_eq!(
        calls(calls_query("t-1", &["call-2", "call-9"])).await,
        ["call-2"]
    );
    none(&calls(calls_query("t-1", &[])).await);
    let no_pending = any_call
        .ids(Vec::<&str>::new())
        .agent(AGENT)
        .statuses([ToolCallStatus::Pending]);
    none(&calls(no_pending).await);

    let any_question = QuestionQuery::new("t-1");
    assert_eq!(any_question.ids, None);
    assert_eq!(asked(any_question.clone()).await, ["call-1"]);
    let by_id = any_question.clone().ids(["call-1", "call-9"]);
    assert_eq!(asked(by_id).await, ["call-1"]);
    let no_ids = any_question.clone().ids(Vec::<&str>::new());
    none(&asked(no_ids).await);
    let no_pending_of_agent = any_question
        .ids(Vec::<&str>::new())
        .status(QuestionStatus::Pending)
        .agent(AGENT);
    none(&asked(no_pending_of_agent).await);
}

/// RD3: `questions` returns rows in the order they were made, by ids, status, agent, call and
/// blocking.
pub async fn rd3_questions_come_in_the_order_they_were_made(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer.post(&*h.store, posted("call-2", 1)).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("call-1")]))
        .await;
    let all = || QuestionQuery::new("t-1");
    let ids = async |query| -> Vec<String> {
        h.store
            .questions(&query)
            .await
            .unwrap()
            .into_iter()
            .map(|question| question.question_id.to_string())
            .collect()
    };

    assert_eq!(ids(all()).await, ["call-2:q1", "call-1"]);
    let blocking = all().blocking(true);
    assert_eq!(ids(blocking).await, ["call-1"]);
    let of_call = all().tool_call("call-2");
    assert_eq!(ids(of_call).await, ["call-2:q1"]);
    let pending_of_agent = all().status(QuestionStatus::Pending).agent(AGENT);
    assert_eq!(ids(pending_of_agent).await, ["call-2:q1", "call-1"]);
    let other_agent = all().agent(OTHER_AGENT);
    none(&ids(other_agent).await);
    let by_id = all().ids(["call-1"]);
    assert_eq!(ids(by_id).await, ["call-1"]);
}

/// RD3: `runs` returns a thread's runs in the order they were made, by agent and statuses.
pub async fn rd3_runs_come_in_the_order_they_were_made(h: &Harness) {
    let mut writer = running(h, "t-1", "r-3", AGENT, Some(KIM)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    super::build::queued(h, "t-1", "r-1", OTHER_AGENT, Some(KIM)).await;
    super::build::queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    let ids = async |query: RunQuery| -> Vec<String> {
        h.store
            .runs(&query)
            .await
            .unwrap()
            .into_iter()
            .map(|run| run.run_id.to_string())
            .collect()
    };
    let all = || RunQuery::new("t-1");

    assert_eq!(ids(all()).await, ["r-3", "r-1", "r-2"]);
    let of_agent = all().agent(AGENT);
    assert_eq!(ids(of_agent).await, ["r-3", "r-2"]);
    let queued = all().statuses([RunStatus::Queued]).limit(1);
    assert_eq!(ids(queued).await, ["r-1"]);
}

/// RD3: two replies to one run can produce two readers. A later reader must never
/// take the first reader's place when replaying results from a finished run.
pub async fn rd3_first_continuation_ignores_later_readers(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call"]).await;
    writer.post(&*h.store, posted("call", 1)).await;
    writer.post(&*h.store, posted("call", 2)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;

    let reply = async |id: &str, question: &str| {
        let mut sent = input("t-1", KIM);
        sent.messages
            .push(super::build::answer_message(id, question, "yes"));
        let outcome = h.store.record_input(sent, &quiet).await.unwrap();
        assert_eq!(outcome.continued.len(), 1);
        let reader = &outcome.continued[0];
        assert_eq!(reader.continues, Some("r-1".into()));
        reader.run_id.clone()
    };
    let first = reply("m-a", "call:q1").await;
    let mut reader = super::build::start(h, "t-1", first.as_str()).await;
    reader.prepare(&*h.store, Vec::new()).await;
    reader.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let later = reply("m-b", "call:q2").await;
    assert_ne!(first, later);

    let lookup = async |scope: &str, agent: &str, asking: &str| {
        h.second
            .first_continuation(&thread(scope), &agent.into(), &asking.into())
            .await
            .unwrap()
    };
    assert_eq!(lookup("t-1", AGENT, "r-1").await, Some(first));
    assert_eq!(lookup("t-2", AGENT, "r-1").await, None);
    assert_eq!(lookup("t-1", OTHER_AGENT, "r-1").await, None);
    assert_eq!(lookup("t-1", AGENT, later.as_str()).await, None);
}

/// RD3: `created_before` keeps the runs made strictly before its time, and with
/// `highest_input_first` the rows come by `input_through_seq` from the highest, not in made
/// order: a run made first that started later (after more messages) comes first, and `limit`
/// takes the first of that order. Without the flag the order is still made order.
pub async fn rd3_runs_by_the_highest_input_first_made_before_a_time(h: &Harness) {
    super::build::queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.advance(Duration::from_secs(1));
    super::build::queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    let mut second = super::build::start(h, "t-1", "r-2").await;
    second.prepare(&*h.store, Vec::new()).await;
    second.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut sent = input("t-1", KIM);
    sent.messages.push(said("m-1", "하나 더"));
    h.store.record_input(sent, &quiet).await.unwrap();
    let mut first = super::build::start(h, "t-1", "r-1").await;
    first.prepare(&*h.store, Vec::new()).await;
    first.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    h.advance(Duration::from_secs(1));
    let third = super::build::queued(h, "t-1", "r-3", AGENT, Some(KIM)).await;
    let ids = async |query: RunQuery| -> Vec<String> {
        let found = h.store.runs(&query).await.unwrap();
        found.iter().map(|run| run.run_id.to_string()).collect()
    };
    let r1 = super::build::run(h, "t-1", "r-1").await;
    let r2 = super::build::run(h, "t-1", "r-2").await;
    assert!(r1.created_at < r2.created_at);
    assert!(r1.input_through_seq > r2.input_through_seq);

    let before_third = RunQuery::new("t-1")
        .agent(AGENT)
        .created_before(third.created_at);
    assert_eq!(ids(before_third.clone()).await, ["r-1", "r-2"]);
    assert_eq!(
        ids(before_third.clone().highest_input_first()).await,
        ["r-1", "r-2"]
    );
    assert_eq!(
        ids(before_third.clone().highest_input_first().limit(1)).await,
        ["r-1"]
    );
    assert_eq!(
        ids(RunQuery::new("t-1").created_before(r2.created_at)).await,
        ["r-1"]
    );
    none(&ids(RunQuery::new("t-1").created_before(r1.created_at)).await);
    // Equal inputs, the newer made first: r-2 started before any message and r-3 is queued,
    // so both have read nothing.
    assert_eq!((r2.input_through_seq, third.input_through_seq), (0, 0));
    assert_eq!(
        ids(RunQuery::new("t-1").highest_input_first()).await,
        ["r-1", "r-3", "r-2"]
    );
}

/// Two threads of `AGENT` with a summary each (`t-1`, then `t-2`), and one of `OTHER_AGENT`.
async fn three_summaries(h: &Harness) {
    for (scope, agent) in [("t-1", AGENT), ("t-2", AGENT), ("t-3", OTHER_AGENT)] {
        let mut writer = running(h, scope, "r-1", agent, Some(KIM)).await;
        let done = stonetread_core::RunFinish {
            summary: Some((format!("{scope}의 물음"), format!("{scope}의 답"))),
            ..finish(RunStatus::Succeeded)
        };
        writer.finish(&*h.store, done).await;
        h.advance(Duration::from_secs(1));
    }
}

fn summary_threads(summaries: &[stonetread_core::RunSummary]) -> Vec<&str> {
    summaries
        .iter()
        .map(|s| s.scope.conversation_id().unwrap().as_str())
        .collect()
}

/// A query with no list of threads (`None`, as `new()` makes it) reads the runs of any
/// thread.
pub async fn reads_run_summaries_without_a_thread_list_read_every_thread(h: &Harness) {
    three_summaries(h).await;
    let query = RunSummaryQuery::new().agent(AGENT);
    assert_eq!(query.threads, None);
    let summaries = h.store.run_summaries(&query).await.unwrap();
    assert_eq!(summary_threads(&summaries), ["t-2", "t-1"]);

    let every = h
        .store
        .run_summaries(&RunSummaryQuery::new())
        .await
        .unwrap();
    assert_eq!(summary_threads(&every), ["t-3", "t-2", "t-1"]);
}

/// A list of threads is a scope: only runs of those threads, whatever else the agent has.
pub async fn reads_run_summaries_with_a_thread_list_read_only_those_threads(h: &Harness) {
    three_summaries(h).await;
    let query = RunSummaryQuery::new()
        .agent(AGENT)
        .threads(["t-2", "t-3", "t-9"]);
    let summaries = h.store.run_summaries(&query).await.unwrap();
    assert_eq!(summary_threads(&summaries), ["t-2"]);
    assert_eq!(summaries[0].response, "t-2의 답");
}

/// D1: an empty list of threads matches nothing, even when the agent has summaries in other
/// threads (an empty scope never widens to "every thread"), with or without an agent.
pub async fn reads_run_summaries_with_an_empty_thread_list_read_nothing(h: &Harness) {
    three_summaries(h).await;
    let of_agent = RunSummaryQuery::new()
        .agent(AGENT)
        .threads(Vec::<ThreadId>::new());
    assert_eq!(of_agent.threads, Some(Vec::new()));
    let read = h.store.run_summaries(&of_agent).await.unwrap();
    assert_eq!(summary_threads(&read), Vec::<&str>::new());
    let any_agent = RunSummaryQuery::new().threads(Vec::<ThreadId>::new());
    let read = h.store.run_summaries(&any_agent).await.unwrap();
    assert_eq!(summary_threads(&read), Vec::<&str>::new());
    let limited = of_agent.limit(10);
    let read = h.store.run_summaries(&limited).await.unwrap();
    assert_eq!(summary_threads(&read), Vec::<&str>::new());
}

/// `run_summaries` gives the summaries of an agent's succeeded runs in the given threads,
/// newest first.
pub async fn reads_run_summaries_newest_first(h: &Harness) {
    for (scope, agent, status) in [
        ("t-1", AGENT, RunStatus::Succeeded),
        ("t-2", AGENT, RunStatus::Succeeded),
        ("t-3", AGENT, RunStatus::Succeeded),
        ("t-4", AGENT, RunStatus::Failed),
        ("t-5", OTHER_AGENT, RunStatus::Succeeded),
    ] {
        let mut writer = running(h, scope, "r-1", agent, Some(KIM)).await;
        let done = stonetread_core::RunFinish {
            summary: Some((format!("{scope}에서 물음"), format!("{scope}에서 답"))),
            ..finish(status)
        };
        writer.finish(&*h.store, done).await;
        h.advance(Duration::from_secs(1));
    }
    let query = RunSummaryQuery::new()
        .agent(AGENT)
        .threads(["t-1", "t-3", "t-4", "t-5"]);
    let summaries = h.store.run_summaries(&query).await.unwrap();

    let threads: Vec<&str> = summaries
        .iter()
        .map(|s| s.scope.conversation_id().unwrap().as_str())
        .collect();
    assert_eq!(threads, ["t-3", "t-1"]);
    assert_eq!(summaries[0].response, "t-3에서 답");
    assert_eq!(summaries[0].agent, AGENT);
    let limited = h
        .store
        .run_summaries(&RunSummaryQuery::new().agent(AGENT).limit(1))
        .await
        .unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].scope, thread("t-3"));
}

/// RD8: `conversation` gives the thread row, its visible messages as `messages` gives them,
/// and its pending questions and those that do not wait, in any status; not a blocking
/// question that is closed. Unknown thread: `THREAD_NOT_FOUND`; deleted: `THREAD_DELETED`.
pub async fn rd8_conversation_reads_what_a_joining_screen_needs(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![said("m-1", "하나")];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    writer
        .prepare(&*h.store, vec![said("h-1", "숨은 맥락")])
        .await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    writer.post(&*h.store, posted("call-1", 2)).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![approval("call-2"), approval("call-1")]),
        )
        .await;
    // One blocking question closed, one pending; one posted question answered, one not.
    let mut sent = answering("t-1", KIM, vec![Answer::approve("call-2")]);
    sent.messages
        .push(super::build::answer_message("m-a", "call-1:q1", "네"));
    h.store.record_input(sent, &quiet).await.unwrap();
    let read = h.store.conversation(&thread("t-1")).await.unwrap();

    assert_eq!(
        Some(read.thread),
        h.store.thread(&thread("t-1")).await.unwrap()
    );
    let visible = all_messages("t-1").visible_only();
    assert_eq!(read.messages, h.store.messages(&visible).await.unwrap());
    assert!(
        read.messages
            .iter()
            .all(|message| message.message.id != "h-1")
    );
    let questions: Vec<(&str, QuestionStatus)> = read
        .questions
        .iter()
        .map(|question| (question.question_id.as_str(), question.status))
        .collect();
    assert_eq!(
        questions,
        [
            ("call-1:q1", QuestionStatus::Answered),
            ("call-1:q2", QuestionStatus::Pending),
            ("call-1", QuestionStatus::Pending),
        ]
    );
    let unknown = h.store.conversation(&thread("t-9")).await.unwrap_err();
    assert_eq!(unknown.code(), ErrorCode::ThreadNotFound);
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    let deleted = h.store.conversation(&thread("t-1")).await.unwrap_err();
    assert_eq!(deleted.code(), ErrorCode::ThreadDeleted);
}

/// RD4: `thread_heads` gives the head of each known thread asked for, in no promised order,
/// and leaves unknown ones out; a deleted thread is there with `deleted_at`, also after its
/// purge. `events` reads a range in order, at most so many.
pub async fn rd4_thread_heads_leave_unknown_threads_out(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .flush(&*h.store, vec![draft("A"), draft("B"), draft("C")])
        .await;
    for id in ["t-2", "t-3"] {
        let mut sent = input(id, KIM);
        sent.messages.push(said("m-1", "안녕"));
        h.store.record_input(sent, &quiet).await.unwrap();
    }
    h.store.delete_thread(&thread("t-3"), &quiet).await.unwrap();
    let asked = [thread("t-2"), thread("t-9"), thread("t-1"), thread("t-3")];
    let mut heads = h.store.thread_heads(&asked).await.unwrap();
    heads.sort_by(|a, b| a.scope.cmp(&b.scope));

    assert_eq!(heads.len(), 3);
    assert_eq!(
        heads[..2],
        [
            ThreadHead {
                scope: thread("t-1"),
                last_event_seq: 4,
                last_pruned_event_seq: 0,
                running_run: Some("r-1".into()),
                deleted_at: None,
            },
            ThreadHead {
                scope: thread("t-2"),
                last_event_seq: 0,
                last_pruned_event_seq: 0,
                running_run: None,
                deleted_at: None,
            },
        ]
    );
    assert_eq!(heads[2].scope, thread("t-3"));
    assert!(heads[2].deleted_at.is_some());
    purge_all(h, "t-3", 100).await;
    let purged = h.store.thread_heads(&[thread("t-3")]).await.unwrap();
    assert_eq!(purged.len(), 1);
    assert!(purged[0].deleted_at.is_some());
    let some = h
        .store
        .events(&thread("t-1"), 1, Some(3), 10)
        .await
        .unwrap();
    let types: Vec<&str> = some.iter().map(|event| event.event_type.as_str()).collect();
    assert_eq!(types, ["A", "B"]);
    let limited = h.store.events(&thread("t-1"), 0, None, 2).await.unwrap();
    assert_eq!(limited.len(), 2);
    assert_eq!(limited[1].seq, 2);
}

/// Run bounds are per physical run. A later run advances the same head but
/// must not extend an earlier run's final sequence or give another caller access.
pub async fn run_event_range_tracks_only_the_requested_foreground_run(h: &Harness) {
    use stonetread_core::{Author, store::RunEventRange};
    let by = Author::new(KIM).name("Kim");
    let run = run_ref("t-1", "r-1");
    let read = async || h.second.run_event_range(&run, &by).await.unwrap();
    assert_eq!(read().await, None);
    super::build::queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let queued = read().await.unwrap();
    assert_eq!(queued.status, RunStatus::Queued);
    assert_eq!(queued.first_event_seq, None);
    assert_eq!(queued.last_event_seq, None);
    assert_eq!(
        h.second.run_event_range(&run, &LEE.into()).await.unwrap(),
        None
    );
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    writer.flush(&*h.store, vec![draft("A")]).await;
    let active = read().await.unwrap();
    assert_eq!(active.status, RunStatus::Running);
    assert_eq!(active.first_event_seq, Some(1));
    assert_eq!(active.head.last_event_seq, 2);
    let finished = writer
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await
        .run;
    let mut later = running(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    let head = h
        .store
        .thread_heads(&[thread("t-1")])
        .await
        .unwrap()
        .remove(0);
    assert!(head.last_event_seq > finished.last_event_seq.unwrap());
    assert_eq!(
        read().await,
        Some(RunEventRange {
            head,
            status: finished.status,
            first_event_seq: finished.first_event_seq,
            last_event_seq: finished.last_event_seq,
        })
    );
    assert_eq!(
        h.second.run_event_range(&later.run, &by).await.unwrap(),
        None
    );
    later.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    assert_eq!(read().await, None);
}

/// RD5: `revoke_grant` is false when there is no live row with that id: unknown, or already
/// revoked.
pub async fn rd5_revoking_what_is_not_live_is_false(h: &Harness) {
    super::build::queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let grant = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM),
        )
        .await
        .unwrap();
    assert!(
        !h.store
            .revoke_grant(GrantId(grant.id.0 + 1000), &KIM.into())
            .await
            .unwrap()
    );
    assert!(h.store.revoke_grant(grant.id, &KIM.into()).await.unwrap());
    assert!(!h.store.revoke_grant(grant.id, &LEE.into()).await.unwrap());
    let kept = h
        .store
        .grants(&GrantQuery::new().include_revoked())
        .await
        .unwrap();
    assert_eq!(
        kept[0].revoked_by.as_ref().map(stonetread_core::Author::id),
        Some(KIM)
    );
}

/// RD6: `latest_compaction` is the agent's summary with the highest `through_seq`, whatever
/// the order they were saved in.
pub async fn rd6_the_latest_compaction_has_the_highest_through_seq(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    for (through_seq, summary) in [(20, "멀리"), (10, "가까이")] {
        let compaction = NewCompaction {
            agent: AGENT.into(),
            through_seq,
            summary: summary.into(),
            detail: serde_json::json!({}),
            model_call: None,
        };
        let saved = h
            .store
            .save_compaction(&writer.run, writer.fence, compaction)
            .await
            .unwrap();
        assert_eq!(saved, stonetread_core::Fenced::Applied(()));
        writer.fence = writer.fence.next();
    }
    let latest = h
        .store
        .latest_compaction(&thread("t-1"), &AGENT.into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((latest.through_seq, latest.summary.as_str()), (20, "멀리"));
    assert_eq!(
        h.store
            .latest_compaction(&thread("t-1"), &OTHER_AGENT.into())
            .await
            .unwrap(),
        None
    );
}

/// `expired_leases` lists running runs whose lease passed more than `grace` ago.
pub async fn sweeps_list_runs_whose_lease_passed_more_than_grace_ago(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let renewed = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    // The lease passed 1 s ago, well within `grace`, whatever real time is spent meanwhile.
    let grace = Duration::from_secs(10);
    h.advance(LEASE + Duration::from_secs(1));
    none(&h.store.expired_leases(grace, 10).await.unwrap());
    h.store
        .renew_leases(POD_1, &[(renewed.run.clone(), 1)], LEASE)
        .await
        .unwrap();
    h.advance(grace);

    assert_eq!(
        h.store.expired_leases(grace, 10).await.unwrap(),
        [run_ref("t-1", "r-1")]
    );
    writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    none(&h.store.expired_leases(grace, 10).await.unwrap());
}

/// RD7: with roles given, `messages` returns only messages of those roles, still in `seq`
/// order.
pub async fn rd7_messages_of_the_roles_asked_for(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![said("m-1", "하나")];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    let mut step = step_with_calls("a-1", &["call-1"], RunsOn::Server);
    step.messages
        .insert(0, Message::reasoning("생각").id("think-1"));
    writer.write_step(&*h.store, step).await;
    let mut sent = input("t-1", KIM);
    sent.messages.push(said("m-2", "둘"));
    h.store.record_input(sent, &quiet).await.unwrap();
    let of = async |roles: Vec<Role>| -> Vec<String> {
        let query = MessageQuery::new("t-1").roles(roles);
        h.store
            .messages(&query)
            .await
            .unwrap()
            .iter()
            .map(|message| message.id.to_string())
            .collect()
    };

    assert_eq!(of(vec![Role::User]).await, ["m-1", "m-2"]);
    assert_eq!(
        of(vec![Role::Assistant, Role::Reasoning]).await,
        ["think-1", "a-1"]
    );
    assert_eq!(of(Vec::new()).await, ["m-1", "think-1", "a-1", "m-2"]);
}

/// RD1: a toolset tool's call read back with its message says its toolset, taken from its
/// name.
pub async fn rd1_a_toolset_call_reads_back_with_its_toolset(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut step = step_with_calls("a-1", &["call-1", "call-2"], RunsOn::Toolset);
    step.tool_calls[0].name = "notion__create_page".into();
    step.tool_calls[1].runs_on = RunsOn::Server;
    step.tool_calls[1].name = "search".into();
    writer.write_step(&*h.store, step).await;

    let message = h
        .store
        .messages(&MessageQuery::new("t-1"))
        .await
        .unwrap()
        .remove(0);
    let calls: Vec<(&str, Option<&str>)> = message
        .tool_calls
        .iter()
        .map(|call| (call.id.as_str(), call.toolset.as_deref()))
        .collect();
    assert_eq!(calls, [("call-1", Some("notion")), ("call-2", None)]);
    assert!(
        message
            .tool_calls
            .iter()
            .all(|call| call.account_owner.is_none())
    );
}

pub async fn parity_deleted_summaries_are_filtered_before_limit(h: &Harness) {
    three_summaries(h).await;
    h.store
        .archive_thread(&thread("t-2"), &quiet)
        .await
        .unwrap();
    h.store.delete_thread(&thread("t-3"), &quiet).await.unwrap();
    // The summary row still exists until a purge removes the run.
    assert!(super::build::run(h, "t-3", "r-1").await.summary.is_some());
    let query = RunSummaryQuery::new().limit(1);
    let latest = h.second.run_summaries(&query).await.unwrap();
    assert_eq!(summary_threads(&latest), ["t-2"]);
    let deleted = RunSummaryQuery::new().threads(["t-3"]);
    none(&h.second.run_summaries(&deleted).await.unwrap());
    purge_all(h, "t-3", 1).await;
    assert_eq!(h.store.run_summaries(&query).await.unwrap(), latest);
}

pub async fn parity_repeated_scopes_have_one_head_each(h: &Harness) {
    super::build::queued(h, "known", "r", AGENT, Some(KIM)).await;
    for n in [2, 1025] {
        let mut scopes = vec![thread("known"); n];
        scopes.push(thread("missing"));
        let heads = h.second.thread_heads(&scopes).await.unwrap();
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].scope, thread("known"));
    }
}

pub async fn parity_created_before_preserves_submicrosecond_cutoffs(h: &Harness) {
    let run = super::build::queued(h, "known", "r", AGENT, Some(KIM)).await;
    for query in [
        RunQuery::new("known"),
        RunQuery::new("known").highest_input_first().limit(1),
    ] {
        for (nanos, count) in [(-1, 0), (0, 0), (1, 1), (999, 1), (1000, 1)] {
            let before = run.created_at + time::Duration::nanoseconds(nanos);
            let rows = h
                .second
                .runs(&query.clone().created_before(before))
                .await
                .unwrap();
            assert_eq!(rows.len(), count, "offset {nanos}ns");
        }
    }
}

/// Host preflight uses the exact pair before consulting the immutable role binding.
pub async fn run_admission_separates_existing_first_and_vacant(h: &Harness) {
    use stonetread_core::{Author, store::RunAdmission};

    let read = async |id: &str, agent: &str| {
        h.store
            .run_admission(&run_ref("t-1", id), &agent.into())
            .await
            .unwrap()
    };
    assert_eq!(read("first", AGENT).await, RunAdmission::Vacant);
    h.store
        .request_run(new_run("t-1", "first", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    // A different role cannot treat this ID as a new run.
    assert_eq!(
        read("first", OTHER_AGENT).await,
        RunAdmission::Existing {
            agent: AGENT.into(),
            requested_by: Some(Author::new(KIM)),
        }
    );
    assert_eq!(read("next", OTHER_AGENT).await, RunAdmission::Vacant);
    assert_eq!(
        read("next", AGENT).await,
        RunAdmission::First {
            requested_by: Some(Author::new(KIM)),
            agent_instance: None,
        }
    );
    let mut next = new_run("t-1", "next", OTHER_AGENT, Some(LEE));
    next.request.agent_instance = Some("ranger-02".into());
    h.store.request_run(next, &quiet).await.unwrap();
    assert_eq!(
        read("later", OTHER_AGENT).await,
        RunAdmission::First {
            requested_by: Some(Author::new(LEE)),
            agent_instance: Some("ranger-02".into()),
        }
    );
    assert_eq!(
        read("next", AGENT).await,
        RunAdmission::Existing {
            agent: OTHER_AGENT.into(),
            requested_by: Some(Author::new(LEE)),
        }
    );
    assert_eq!(
        h.store
            .run_admission(&run_ref("t-2", "first"), &AGENT.into())
            .await
            .unwrap(),
        RunAdmission::Vacant
    );
}
