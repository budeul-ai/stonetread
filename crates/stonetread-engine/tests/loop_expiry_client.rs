//! Groups 4.10 (expiry), 4.11 (client tools and their clock) and 4.12 (what the model is told).

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, Author, ClientToolResult, ErrorCode, Gate, Message, Outcome, QuestionId, QuestionKind,
    QuestionStatus, RunStatus, ThreadId, Tool, ToolCallStatus, ToolError, ToolSpec,
    tools::ask_user,
};
use stonetread_engine::Incoming;
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{counting, held, posting, schema, send_mail, transfer};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

fn minsu() -> Author {
    person("minsu")
}

fn mine(text: &str) -> Message {
    Message::user(text).author(minsu())
}

fn result_for(
    request: &stonetread_model_provider::scripted::ScriptedRequest,
    call: &stonetread_core::ToolCallId,
) -> String {
    results(request)
        .into_iter()
        .find(|(id, _)| id == call.as_str())
        .map_or_else(|| panic!("no result for {call}"), |(_, content)| content)
}

async fn ended(
    h: &Harness,
    _thread: &ThreadId,
    _agent: &str,
    request: stonetread_core::RunRequest,
) -> stonetread_core::RunResult {
    h.a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

// ---- 4.10 ----

#[tokio::test]
async fn an_expired_approval_tells_the_model_and_the_agent_carries_on() {
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then_call("transfer", json!({"to": "kim", "amount": 500_000}))
        .then_text("보내지 않았습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(money).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("보내 줘"))).await);
    h.advance(Duration::from_mins(61));
    h.a().tick_sweep().await;
    assert_eq!(
        h.question(&t, &asks[0].id).await.status,
        QuestionStatus::Expired
    );
    let call = calls_named(&h, &t, "transfer").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Expired);
    wait_until("the carrying run", || {
        let h = &h;
        let t = t.clone();
        async move {
            h.runs(&t)
                .await
                .iter()
                .filter(|run| run.status == RunStatus::Succeeded)
                .count()
                == 1
        }
    })
    .await;
    assert_eq!(
        result_for(&model.requests()[1], &call.tool_call_id),
        "Not run: the approval this call needed expired before anyone answered."
    );
    assert_eq!(moved.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_expired_gate_input_tells_the_model_and_the_agent_carries_on() {
    let (tool, ran) = counting("deploy");
    let tool = tool.gate(|_args, _cx| {
        Gate::input("어느 저장소?", json!({"type": "string"})).expires_in(Duration::from_secs(3600))
    });
    let model = ScriptedProvider::new()
        .then_call("deploy", json!({}))
        .then_text("하지 않았습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("배포해 줘"))).await);
    h.advance(Duration::from_mins(61));
    h.a().tick_sweep().await;
    let call = calls_named(&h, &t, "deploy").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Expired);
    wait_until("the carrying run", || {
        let model = model.clone();
        async move { model.requests().len() == 2 }
    })
    .await;
    wait_until("the carrying run to end", || {
        let h = &h;
        let t = t.clone();
        async move { h.runs(&t).await.iter().all(|run| run.status.is_finished()) }
    })
    .await;
    assert_eq!(
        result_for(&model.requests()[1], &call.tool_call_id),
        "Not run: the input this call asked for was not given before it expired."
    );
    assert_eq!(ran.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_expired_retry_question_says_nobody_answered() {
    let hold = support::Hold::new();
    let (tool, _) = held("t", &hold);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("아무도 답하지 않았습니다");
    let h = Setup::new(2)
        .settings(|settings| settings.question_timeout = Some(Duration::from_secs(600)))
        .agents(Parts::new(&model).agent(agent("a").tool(tool.approval()).build().unwrap()))
        .memory()
        .await;
    let t = thread("t");
    let asks = interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("해 줘"))).await);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let retry = interrupts(&carrier.wait().await.unwrap()).remove(0);
    assert_eq!(retry.kind, QuestionKind::Retry);
    h.advance(Duration::from_secs(601));
    h.b().tick_sweep().await;
    wait_until("the next carrying run", || {
        let model = model.clone();
        async move { model.requests().len() == 2 }
    })
    .await;
    let call = calls_named(&h, &t, "t").await.remove(0);
    wait_until("its end", || {
        let h = &h;
        let t = t.clone();
        async move { h.runs(&t).await.iter().all(|run| run.status.is_finished()) }
    })
    .await;
    assert_eq!(
        result_for(&model.requests()[1], &call.tool_call_id),
        "The result of this call is unknown: it was started, but no result came back. Nobody answered whether to run it again, so it was not run again."
    );
    assert_eq!(model.remaining(), 0);
}

async fn approval_with_timeout(
    question_timeout: Option<Duration>,
    reply: Reply,
    tool: Tool,
) -> (Harness, ThreadId, QuestionId, ScriptedProvider) {
    let model = ScriptedProvider::new().then(reply);
    let h = Setup::new(1)
        .settings(move |settings| settings.question_timeout = question_timeout)
        .agents(Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()))
        .memory()
        .await;
    let t = thread("t");
    let asks = interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("해 줘"))).await);
    assert_eq!(model.remaining(), 0);
    (h, t, asks[0].id.clone(), model)
}

fn mail_call() -> Reply {
    Reply::call(
        "send_mail",
        json!({"to": "t@x", "subject": "s", "body": "b"}),
    )
}

#[tokio::test]
async fn question_timeout_is_the_expiry_when_the_code_gives_none() {
    let (h, t, id, _) =
        approval_with_timeout(Some(Duration::from_secs(300)), mail_call(), send_mail().0).await;
    let question = h.question(&t, &id).await;
    assert_eq!(
        question.expires_at.unwrap() - question.created_at,
        chrono::Duration::seconds(300)
    );
}

#[tokio::test]
async fn the_askers_expiry_wins_over_question_timeout() {
    let (h, t, id, _) = approval_with_timeout(
        Some(Duration::from_secs(300)),
        Reply::call("transfer", json!({"to": "kim", "amount": 500_000})),
        transfer().0,
    )
    .await;
    h.advance(Duration::from_secs(360));
    h.a().tick_sweep().await;
    assert_eq!(h.question(&t, &id).await.status, QuestionStatus::Pending);
}

#[tokio::test]
async fn without_either_a_question_never_expires() {
    let (h, t, id, _) = approval_with_timeout(None, mail_call(), send_mail().0).await;
    h.advance(Duration::from_hours(30 * 24));
    h.a().tick_sweep().await;
    assert_eq!(h.question(&t, &id).await.status, QuestionStatus::Pending);
    assert_eq!(h.question(&t, &id).await.expires_at, None);
}

#[tokio::test]
async fn an_expired_waiting_ask_user_is_read_by_the_agents_next_run() {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "언제?", "wait": true}))
        .then_text("답이 없었네요");
    let h = Setup::new(1)
        .settings(|settings| settings.question_timeout = Some(Duration::from_secs(60)))
        .agents(Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()))
        .memory()
        .await;
    let t = thread("t");
    interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("정해 줘"))).await);
    h.advance(Duration::from_secs(61));
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), 1, "no run is queued");
    ended(&h, &t, "a", ask(&t, "a").message(mine("그래서?"))).await;
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    assert_eq!(
        result_for(&model.requests()[1], &call.tool_call_id),
        "No answer: nobody answered the question before it expired."
    );
    assert_eq!(model.remaining(), 0);
}

fn open_page() -> ToolSpec {
    ToolSpec::new(
        "open_page",
        "앱의 화면을 연다",
        json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
    )
}

fn page_call() -> Reply {
    Reply::call("open_page", json!({"path": "/nodeul/projects/p-spring"}))
}

#[tokio::test]
async fn an_expired_client_call_is_told_as_the_screen_did_not_answer() {
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("화면이 답하지 않았네요");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("nodeul").build().unwrap()),
    )
    .await;
    let t = thread("t");
    ended(
        &h,
        &t,
        "nodeul",
        ask(&t, "nodeul")
            .message(mine("열어 줘"))
            .client_tools([open_page()]),
    )
    .await;
    h.advance(Duration::from_secs(61));
    h.a().tick_sweep().await;
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), 1, "no run is queued");
    ended(&h, &t, "nodeul", ask(&t, "nodeul").message(mine("열렸어?"))).await;
    let call = calls_named(&h, &t, "open_page").await.remove(0);
    assert_eq!(
        result_for(&model.requests()[1], &call.tool_call_id),
        "No result: the person's screen sent no result in time, and it is not known whether it ran the call."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_question_that_does_not_wait_expires_and_its_card_closes() {
    let (tool, _) = posting("plan", 1, None);
    let model = ScriptedProvider::new()
        .then_call("plan", json!({}))
        .then_text("물어 두었습니다");
    let h = Setup::new(1)
        .settings(|settings| settings.question_timeout = Some(Duration::from_secs(60)))
        .agents(Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()))
        .memory()
        .await;
    let t = thread("t");
    ended(&h, &t, "a", ask(&t, "a").message(mine("계획해 줘"))).await;
    h.advance(Duration::from_secs(61));
    h.a().tick_sweep().await;
    let call = calls_named(&h, &t, "plan").await.remove(0);
    let question = h
        .question(&t, &QuestionId::posted(&call.tool_call_id, 1))
        .await;
    assert_eq!(question.status, QuestionStatus::Expired);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(h.runs(&t).await.len(), 1, "no run is queued");
    // The news of the closed card (no run in progress: a wrapping run carries it).
    let closed = h
        .events(&t)
        .await
        .into_iter()
        .filter(|event| {
            event.payload["news"]
                .as_array()
                .is_some_and(|news| news.iter().any(|item| item["kind"] == "closed"))
        })
        .count();
    assert_eq!(closed, 1);
    assert_eq!(model.remaining(), 0);
}

// ---- 4.11 ----

#[tokio::test]
async fn a_new_interrupt_stops_the_clock_and_the_last_one_closing_starts_it_again() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new().script("a", [page_call()]).script(
        "b",
        [
            Reply::call("send_mail", json!({"to": "t", "subject": "s", "body": "b"})),
            Reply::text("보냈습니다"),
        ],
    );
    let h = Setup::new(1)
        .settings(|settings| settings.client_tool_timeout = Duration::from_secs(60))
        .agents(
            Parts::new(&model)
                .agent(agent_own("a").build().unwrap())
                .agent(agent_own("b").tool(mail).build().unwrap()),
        )
        .memory()
        .await;
    let t = thread("t");
    let client = ended(
        &h,
        &t,
        "a",
        ask(&t, "a")
            .message(mine("열어 줘"))
            .client_tools([open_page()])
            .requested_by(minsu()),
    )
    .await;
    let call = client.client_tool_calls[0].id.clone();
    let clock = QuestionId::for_call(&call);
    assert!(
        h.question(&t, &clock).await.expires_at.is_some(),
        "the clock runs"
    );
    // b's approval opens: the client call's clock stops.
    let asks = interrupts(
        &ended(
            &h,
            &t,
            "b",
            ask(&t, "b").message(mine("보내 줘")).requested_by(minsu()),
        )
        .await,
    );
    assert!(
        h.question(&t, &clock).await.expires_at.is_none(),
        "stopped while b's is open"
    );
    h.advance(Duration::from_secs(30));
    let answered_at = h.base.now().await.unwrap();
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    // The last interrupt closed: the clock starts again from the answer.
    let restarted = h.question(&t, &clock).await.expires_at.unwrap();
    let from_answer = restarted - answered_at;
    assert!(
        from_answer >= chrono::Duration::seconds(59)
            && from_answer <= chrono::Duration::seconds(61),
        "{from_answer:?}"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_client_tool_call_ends_the_run_succeeded_with_the_call_open() {
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("봄 행사 프로젝트를 열었습니다.");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("instance:nodeul").build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "instance:nodeul",
        ask(&t, "instance:nodeul")
            .message(Message::user("봄 행사 프로젝트 열어 줘").author("user:1"))
            .client_tools([open_page()])
            .requested_by(Author::user("1")),
    )
    .await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let call = result.client_tool_calls[0].clone();
    assert_eq!(call.name, "open_page");
    let next = h
        .a()
        .engine
        .submit_tool_results(
            &t,
            vec![ClientToolResult::new(
                call.id.clone(),
                "봄 행사 프로젝트 화면을 열었다",
            )],
        )
        .await
        .unwrap();
    let result = next[0].wait().await.unwrap();
    assert_eq!(result.text(), "봄 행사 프로젝트를 열었습니다.");
    let request = &model.requests()[1];
    let messages = request.messages();
    let at = messages
        .iter()
        .position(|message| matches!(message, stonetread_core::ChatMessage::Assistant { .. }))
        .unwrap();
    assert_eq!(
        messages[at + 1],
        stonetread_core::ChatMessage::tool(call.id.to_string(), "봄 행사 프로젝트 화면을 열었다")
    );
    let stored = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| stored.message.tool_call_id.as_ref() == Some(&call.id))
        .unwrap();
    assert_eq!(stored.message.author, None);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_run_that_carries_on_has_the_asking_runs_client_tools() {
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("열었습니다");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a")
            .message(mine("열어 줘"))
            .client_tools([open_page()]),
    )
    .await;
    let next = h
        .a()
        .engine
        .submit_tool_results(
            &t,
            vec![ClientToolResult::new(
                result.client_tool_calls[0].id.clone(),
                "ok",
            )],
        )
        .await
        .unwrap();
    next[0].wait().await.unwrap();
    let record = h.run(&next[0].run_ref()).await;
    assert_eq!(record.request.client_tools, None, "the store made it");
    assert_eq!(kept_client_tools(&record), ["open_page"]);
    assert_eq!(model.requests()[1].tool_names(), ["open_page"]);
    assert_eq!(model.remaining(), 0);
}

/// The client tools a run resolved at its start and kept in its snapshot (D1b).
fn kept_client_tools(record: &stonetread_core::RunRecord) -> Vec<String> {
    record
        .agent_snapshot
        .as_ref()
        .unwrap()
        .client_tools
        .iter()
        .map(|spec| spec.name.clone())
        .collect()
}

fn close_page() -> ToolSpec {
    ToolSpec::new(
        "close_page",
        "앱의 화면을 닫는다",
        json!({"type": "object"}),
    )
}

fn transfer_call() -> Reply {
    Reply::call("transfer", json!({"to": "kim", "amount": 500_000}))
}

/// Minsu's run that offered `open_page` and ended `Interrupted` on a transfer's approval; the
/// approval's id.
async fn interrupted_with_page(h: &Harness, t: &ThreadId) -> QuestionId {
    let result = ended(
        h,
        t,
        "a",
        ask(t, "a")
            .message(mine("보내 줘"))
            .requested_by(minsu())
            .client_tools([open_page()]),
    )
    .await;
    interrupts(&result).remove(0).id
}

#[tokio::test]
async fn a_queued_run_not_given_client_tools_takes_the_asking_runs() {
    let cases: [(Option<Vec<ToolSpec>>, Vec<&str>); 3] = [
        (None, vec!["open_page", "close_page"]),
        (Some(vec![close_page()]), vec!["close_page"]),
        (Some(Vec::new()), vec![]),
    ];
    for (given, offers) in cases {
        let model = ScriptedProvider::new()
            .then(page_call())
            .then_text("열었습니다");
        let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
        let t = thread("t");
        let result = ended(
            &h,
            &t,
            "a",
            ask(&t, "a")
                .message(mine("열어 줘"))
                .client_tools([open_page(), close_page()]),
        )
        .await;
        let mut request = ask(&t, "a").message(mine("그리고")).requested_by(minsu());
        if let Some(tools) = given.clone() {
            request = request.client_tools(tools);
        }
        let queued = h.a().engine.run(request).await.unwrap();
        assert_eq!(h.run(&queued.run_ref()).await.status, RunStatus::Queued);
        let next = h
            .a()
            .engine
            .submit_tool_results(
                &t,
                vec![ClientToolResult::new(
                    result.client_tool_calls[0].id.clone(),
                    "ok",
                )],
            )
            .await
            .unwrap();
        assert_eq!(next[0].run_ref().run_id, queued.run_ref().run_id);
        next[0].wait().await.unwrap();
        assert_eq!(model.requests()[1].tool_names(), offers, "given {given:?}");
        assert_eq!(kept_client_tools(&h.run(&queued.run_ref()).await), offers);
        assert_eq!(model.remaining(), 0);
    }
}

/// What the engine logs, while the guard lives (a current-thread test: the engine's tasks run on
/// this thread and log to it).
fn capture() -> (
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    tracing::subscriber::DefaultGuard,
) {
    #[derive(Clone)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Sink(log.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

/// The asking run offered `open_page` and `close_page` and ended on its `open_page` call; the
/// run that carries it on was given `close_page` with another description, and `copy_page`.
/// It offers `close_page` only, as the asking run defined it, and says nothing of the rest.
async fn narrows(through_receive: bool) {
    let (log, _guard) = capture();
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("닫을 수 있습니다");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a")
            .message(mine("열어 줘"))
            .requested_by(minsu())
            .client_tools([open_page(), close_page()]),
    )
    .await;
    let given = vec![
        ToolSpec::new("close_page", "다른 설명", json!({"type": "object"})),
        ToolSpec::new(
            "copy_page",
            "앱의 화면을 복사한다",
            json!({"type": "object"}),
        ),
    ];
    let opened = ClientToolResult::new(result.client_tool_calls[0].id.clone(), "ok");
    let carrier = if through_receive {
        let incoming = Incoming {
            tool_results: vec![opened],
            client_tools: given,
            ..Incoming::default()
        };
        h.a()
            .engine
            .receive(&t, incoming, &minsu())
            .await
            .unwrap()
            .continued
            .remove(0)
    } else {
        let queued = h
            .a()
            .engine
            .run(ask(&t, "a").message(mine("그리고")).requested_by(minsu()))
            .await
            .unwrap();
        let absorbed = h
            .a()
            .engine
            .run(
                ask(&t, "a")
                    .message(mine("닫아도 돼?"))
                    .requested_by(minsu())
                    .client_tools(given),
            )
            .await
            .unwrap();
        assert_eq!(absorbed.run_id, queued.run_id, "absorbed (R3)");
        let next = h
            .a()
            .engine
            .submit_tool_results(&t, vec![opened])
            .await
            .unwrap();
        assert_eq!(next[0].run_ref().run_id, queued.run_ref().run_id);
        queued
    };
    carrier.wait().await.unwrap();
    let tools = &model.requests()[1].request.tools;
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert_eq!(
        (tools[0].name.as_str(), tools[0].description.as_str()),
        ("close_page", "앱의 화면을 닫는다"),
        "the asking run's definition"
    );
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(!text.contains("WARN"), "{text}");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_carriers_list_only_narrows_the_asking_runs_tools() {
    narrows(false).await;
}

#[tokio::test]
#[ignore = "until the stores give `ThreadInput::client_tools` to the runs they pick or make (C1, C3)"]
async fn a_carriers_list_only_narrows_the_asking_runs_tools_through_receive() {
    narrows(true).await;
}

#[tokio::test]
async fn a_carrier_whose_asking_run_offered_none_offers_none() {
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then(transfer_call())
        .then(Reply::call("copy_page", json!({})).allow_unoffered())
        .then_text("복사하지 못했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(money).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a").message(mine("보내 줘")).requested_by(minsu()),
    )
    .await;
    let approval = interrupts(&result).remove(0).id;
    let queued = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(mine("그리고"))
                .requested_by(minsu())
                .client_tools([ToolSpec::new(
                    "copy_page",
                    "앱의 화면을 복사한다",
                    json!({"type": "object"}),
                )]),
        )
        .await
        .unwrap();
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(approval)], &minsu())
        .await
        .unwrap();
    assert_eq!(carrier.run_ref().run_id, queued.run_ref().run_id);
    carrier.wait().await.unwrap();
    assert_eq!(moved.get(), 1);
    assert_eq!(model.requests()[1].tool_names(), ["transfer"]);
    let call = calls_named(&h, &t, "copy_page").await.remove(0);
    assert_eq!(
        result_for(&model.requests()[2], &call.tool_call_id),
        "There is no tool named `copy_page`."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_continuing_run_given_no_client_tools_offers_none() {
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then(transfer_call())
        .then(page_call().allow_unoffered())
        .then_text("화면은 열지 못했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(money).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let approval = interrupted_with_page(&h, &t).await;
    let queued = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(mine("그리고"))
                .requested_by(minsu())
                .client_tools(Vec::<ToolSpec>::new()),
        )
        .await
        .unwrap();
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(approval)], &minsu())
        .await
        .unwrap();
    assert_eq!(carrier.run_ref().run_id, queued.run_ref().run_id);
    carrier.wait().await.unwrap();
    assert_eq!(moved.get(), 1);
    assert_eq!(model.requests()[1].tool_names(), ["transfer"]);
    let call = calls_named(&h, &t, "open_page").await.remove(0);
    assert_eq!(
        result_for(&model.requests()[2], &call.tool_call_id),
        "There is no tool named `open_page`."
    );
    assert!(
        h.questions(&t)
            .await
            .iter()
            .all(|question| question.kind != QuestionKind::ClientTool)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_run_not_given_client_tools_still_inherits() {
    // The carrier `answer()` makes, then a queued run requested without `.client_tools(..)`.
    for queue_one in [false, true] {
        let (money, _) = transfer();
        let model = ScriptedProvider::new()
            .then(transfer_call())
            .then_text("보냈습니다");
        let h = Harness::agents(
            1,
            Parts::new(&model).agent(agent("a").tool(money).build().unwrap()),
        )
        .await;
        let t = thread("t");
        let approval = interrupted_with_page(&h, &t).await;
        let queued = if queue_one {
            let request = ask(&t, "a").message(mine("그리고")).requested_by(minsu());
            Some(h.a().engine.run(request).await.unwrap())
        } else {
            None
        };
        let carrier = h
            .a()
            .engine
            .answer(&t, vec![Answer::approve(approval)], &minsu())
            .await
            .unwrap();
        if let Some(queued) = &queued {
            assert_eq!(carrier.run_ref().run_id, queued.run_ref().run_id);
        }
        carrier.wait().await.unwrap();
        assert_eq!(
            model.requests()[1].tool_names(),
            ["transfer", "open_page"],
            "queued: {queue_one}"
        );
        let record = h.run(&carrier.run_ref()).await;
        assert_eq!(record.request.client_tools, None);
        assert_eq!(kept_client_tools(&record), ["open_page"]);
        assert_eq!(model.remaining(), 0);
    }
}

#[tokio::test]
async fn an_absorbed_request_with_client_tools_replaces_the_queued_runs() {
    let cases: [(Option<Vec<ToolSpec>>, Vec<&str>); 2] =
        [(Some(Vec::new()), vec![]), (None, vec!["open_page"])];
    for (absorbed, offers) in cases {
        // Agent b's run holds the thread, so a's run is queued (and, of another agent, is not
        // merged into it).
        let hold = Hold::new();
        let (work, _) = held("work", &hold);
        let model = ScriptedProvider::new()
            .then_call("work", json!({}))
            .then_text("b가 끝냈습니다")
            .then_text("a가 끝냈습니다");
        let h = Harness::agents(
            1,
            Parts::new(&model)
                .agent(agent("a").build().unwrap())
                .agent(agent("b").tool(work).build().unwrap()),
        )
        .await;
        let t = thread("t");
        let first = h
            .a()
            .engine
            .run(ask(&t, "b").message(mine("일해")))
            .await
            .unwrap();
        hold.entered().await;
        let queued = h
            .a()
            .engine
            .run(
                ask(&t, "a")
                    .message(mine("다음"))
                    .requested_by(minsu())
                    .client_tools([open_page()]),
            )
            .await
            .unwrap();
        assert_eq!(queued.status, RunStatus::Queued);
        let mut again = ask(&t, "a").message(mine("그리고")).requested_by(minsu());
        if let Some(tools) = absorbed.clone() {
            again = again.client_tools(tools);
        }
        let taken = h.a().engine.run(again).await.unwrap();
        assert_eq!(taken.run_id, queued.run_id, "absorbed (R3)");
        hold.release();
        first.wait().await.unwrap();
        queued.wait().await.unwrap();
        assert_eq!(
            model.requests()[2].tool_names(),
            offers,
            "absorbed {absorbed:?}"
        );
        assert_eq!(model.remaining(), 0);
    }
}

#[tokio::test]
#[ignore = "until the stores give `ThreadInput::client_tools` to the runs they pick or make (C1, C3)"]
async fn an_answer_received_with_no_client_tools_carries_on_with_none() {
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then(transfer_call())
        .then(page_call().allow_unoffered())
        .then_text("화면은 열지 못했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(money).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let approval = interrupted_with_page(&h, &t).await;
    let incoming = Incoming {
        answers: vec![Answer::approve(approval)],
        client_tools: Vec::new(),
        ..Incoming::default()
    };
    let mut received = h.a().engine.receive(&t, incoming, &minsu()).await.unwrap();
    let carrier = received.continued.remove(0);
    carrier.wait().await.unwrap();
    assert_eq!(moved.get(), 1);
    assert_eq!(model.requests()[1].tool_names(), ["transfer"]);
    let call = calls_named(&h, &t, "open_page").await.remove(0);
    assert_eq!(
        result_for(&model.requests()[2], &call.tool_call_id),
        "There is no tool named `open_page`."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_clock_does_not_run_while_an_interrupt_is_open() {
    let (mail, sent) = send_mail();
    let model =
        ScriptedProvider::new().then(mail_call().and_call("open_page", json!({"path": "/x"})));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a")
            .message(mine("보내고 열어 줘"))
            .client_tools([open_page()])
            .requested_by(minsu()),
    )
    .await;
    let page = calls_named(&h, &t, "open_page").await.remove(0);
    let client = QuestionId::for_call(&page.tool_call_id);
    assert_eq!(h.question(&t, &client).await.expires_at, None);
    let asks = interrupts(&result);
    let approval = asks
        .iter()
        .find(|asked| asked.kind == QuestionKind::Approval)
        .unwrap();
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(approval.id.clone())], &minsu())
        .await
        .unwrap();
    assert!(h.question(&t, &client).await.expires_at.is_some());
    // The carrying run waits for the screen's result (O3): no model request yet.
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn approval_and_client_call_in_one_step_carry_on_in_one_run() {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then(mail_call().and_call("open_page", json!({"path": "/x"})))
        .then_text("보냈고 열었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a")
            .message(mine("보내고 열어 줘"))
            .client_tools([open_page()])
            .requested_by(minsu()),
    )
    .await;
    let asks = interrupts(&result);
    let approval = asks
        .iter()
        .find(|asked| asked.kind == QuestionKind::Approval)
        .unwrap();
    let page = calls_named(&h, &t, "open_page").await.remove(0);
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![Answer::approve(approval.id.clone())],
                tool_results: vec![ClientToolResult::new(page.tool_call_id.clone(), "열었다")],
                ..Incoming::default()
            },
            &minsu(),
        )
        .await
        .unwrap();
    assert_eq!(received.continued.len(), 1);
    received.continued[0].wait().await.unwrap();
    assert_eq!(sent.get(), 1);
    let request = &model.requests()[1];
    assert_eq!(result_for(request, &page.tool_call_id), "열었다");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_server_tool_wins_over_a_client_tool_of_the_same_name() {
    let (server, ran) = counting("open_page");
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("서버가 열었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(server).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a")
            .message(mine("열어 줘"))
            .client_tools([open_page()]),
    )
    .await;
    assert_eq!(ran.get(), 1);
    assert_empty(&result.client_tool_calls);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_client_tool_named_like_a_toolset_tool_fails_the_run() {
    let notion = support::toolset::TestToolset::new(
        "notion",
        vec![support::toolset::toolset_tool("search", &["q"])],
    );
    let model = ScriptedProvider::new();
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(notion).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ended(
        &h,
        &t,
        "a",
        ask(&t, "a").client_tools([ToolSpec::new(
            "notion__search",
            "s",
            json!({"type": "object"}),
        )]),
    )
    .await;
    assert_eq!(failure(&result).code(), ErrorCode::ToolNameConflict);
    assert_empty(&model.requests());
}

// ---- 4.12 ----

#[tokio::test]
async fn a_gate_refusal_and_a_persons_rejection_are_different_sentences() {
    let refusing = Tool::function(
        "refusing",
        "Refused.",
        schema(&[]),
        |_cx, _args| async move { Ok::<_, ToolError>("never") },
    )
    .gate(|_args, _cx| Gate::deny("규칙"));
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("refusing", json!({}))
                .and_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"})),
        )
        .then_text("둘 다 안 됐습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(refusing).tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("해 줘"))).await);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reject(asks[0].id.clone()).reason("규칙")],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let contents: Vec<String> = results(&model.requests()[1])
        .into_iter()
        .map(|(_, c)| c)
        .collect();
    assert_eq!(
        contents,
        [
            "Not allowed: 규칙. A rule refused this call; no person decided it. Do not try to do the same thing in another way.",
            "A person declined this call: 규칙. Do not try to do the same thing again unless that person asks for it again."
        ]
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_rejection_without_a_reason_says_so_without_a_colon() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("안 보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("보내 줘"))).await);
    h.a()
        .engine
        .answer(&t, vec![Answer::reject(asks[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let contents: Vec<String> = results(&model.requests()[1])
        .into_iter()
        .map(|(_, c)| c)
        .collect();
    assert_eq!(
        contents,
        [
            "A person declined this call. Do not try to do the same thing again unless that person asks for it again."
        ]
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_approval_line_ends_the_instructions() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .instructions("짧게 답한다.")
                .tool(mail)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    ended(&h, &t, "a", ask(&t, "a")).await;
    assert!(model.requests()[0].instructions().ends_with(
        "Some of your tools need a person's approval. When you need one of them, call it: the system asks the person and tells you the answer. Do not ask for permission in your reply first, or the person has to answer twice."
    ));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_approved_call_that_ran_is_read_as_approved_with_its_result() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ended(&h, &t, "a", ask(&t, "a").message(mine("보내 줘"))).await);
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(
        result_for(&model.requests()[1], &call.tool_call_id),
        r#"{"approved":true,"result":"t@x에게 보냈다"}"#
    );
    assert_eq!(model.remaining(), 0);
}
