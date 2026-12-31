//! examples/multi-agent.md as tests.
//!
//! | block | lines | placed |
//! | --- | --- | --- |
//! | MA1 | 22–42 | `tests/app/db.rs`, verbatim |
//! | MA2 | 104–111 | `multi_agent_block_2(start, inst)`, each expression as `let _ =..;` (a fragment) |
//! | MA3 | 146–162 | `multi_agent_block_3(runtime, thread)` |
//! | MA4 | 214–271 | lines 214–258 in `tests/app/handoff.rs`; lines 260–271 `multi_agent_block_4_main(url, db)`, not run (MySQL, Qwen; 7.L4) |
//! | MA5 | 351–353 | `multi_agent_block_5(app, thread, me)` |
//!
//! Lint allowances for the page's code: `unused_variables` (MA3's `more`, MA4's `runtime`, on
//! their helpers), `dead_code` (MA4's statements are not run); for the tests:
//! `clippy::unwrap_used`, `clippy::assert_is_empty`.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(dead_code, clippy::unwrap_used, clippy::assert_is_empty)]

mod app;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;
use stonetread::agui;

use serde_json::json;
use stonetread::agui::Event;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider, observers_delivered};
use stonetread::{
    FinishedRun, ObserverError, Outcome, RunObserver, RunStart, RunStatus, agui::Subscribe,
    callbacks::BoxFuture, store::MysqlStore,
};
use support::{runs, wait_until, within};

use app::{Db, Feed, Handoff, Instance, Instances};

// ---- MA2, lines 104–111 ----

#[rustfmt::skip]
fn multi_agent_block_2(start: &RunStart, inst: &Instance) {
    // 사람의 이름은 글쓴이에 있다. 서버의 me.author()가 이것을 만든다.
    let jiyoung = Author::new("user:jiyoung").name("지영");
    let _ = Message::user("@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘").author(jiyoung); // changed: `let _ =` (a fragment, 7.L3)

    // agent의 이름은 Instances::assemble에서 준다. 이 agent가 쓴 메시지에 붙는다.
    let _ = Agent::builder(start.agent().clone())   // "instance:search" -- changed: `let _ =` (a fragment, 7.L3)
        .name(&inst.name)                   // "검색봇"
        // ... 지침, 도구
        ; // changed: the fragment ends here (7.L3)
}

// ---- MA3, lines 146–162 ----

#[rustfmt::skip]
#[allow(unused_variables)]
async fn multi_agent_block_3(runtime: &Runtime, thread: ThreadId) -> stonetread::Result<()> {
    // 지영의 메시지. 지영이 시킨 검색봇의 run이 돌고 있다. 이 run은 줄에 섰다가, 도는 run이 다음 단계에서
    // 메시지를 읽을 때 Merged가 된다. 시작하지 않고, wait()는 합친 run이 끝날 때 함께 끝난다.
    let more = runtime
        .run(RunRequest::new(&thread, "instance:search").requested_by(Author::user("jiyoung")))
        .await?;

    // 민수의 메시지. 시킨 사람이 다르니 합치지 않는다. 지영의 run이 끝난 뒤에 차례가 온다.
    let waiting = runtime
        .run(RunRequest::new(&thread, "instance:search").requested_by(Author::user("minsu")))
        .await?;
    assert_eq!(waiting.status, Some(RunStatus::Queued));

    // 민수의 두 번째 메시지. 민수가 시킨 검색봇의 run이 이미 줄 서 있으니 그 handle이 돌아온다.
    let again = runtime
        .run(RunRequest::new(&thread, "instance:search").requested_by(Author::user("minsu")))
        .await?;
    assert_eq!(again.run_id, waiting.run_id);
    Ok(())
}

// ---- MA4, lines 260–271: the statements of the block (7.L4); not run ----

#[rustfmt::skip]
#[allow(unused_variables)] // the block ends with `let runtime = ..;`
async fn multi_agent_block_4_main(url: String, db: Db) -> anyhow::Result<()> {
    // main에서. connect는 스키마를 올리지 않는다. migrate는 아직 올리지 않은 것만 올린다.
    let store = MysqlStore::connect(&url).await?;
    store.migrate().await?;
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(qwen_cloud()?)
        .agent_resolver(Instances::new(db.clone()))
        .observer("feed", Feed::new(db.clone()))
        .observer("handoff", Handoff::new(db.clone()))
        .data(db.clone())
        .build()
        .await?;
    Ok(())
}

// ---- MA5, lines 351–353 ----

#[rustfmt::skip]
async fn multi_agent_block_5(app: &app::App, thread: ThreadId, me: &app::User) -> stonetread::Result<()> {
    // 서버의 responders 순서대로. 정리봇은 검색봇의 일이 끝난 뒤에 시작한다.
    let search = app.runtime.run(RunRequest::new(&thread, "instance:search").requested_by(me.author())).await?;
    app.runtime.run(RunRequest::new(&thread, "instance:summary").requested_by(me.author()).starts_after(&search.run_id)).await?;
    Ok(())
}

// ---- tests ----

/// The "회의록" thread of project "봄 행사": 지영, 민수, 검색봇 (script `search`), 정리봇
/// (script `summary`).
async fn notes_thread() -> Db {
    let db = Db::memory();
    db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
        .await;
    db.add_instance("search", "검색봇", "scripted:search", "회의록을 찾는다.")
        .await;
    db.add_instance(
        "summary",
        "정리봇",
        "scripted:summary",
        "회의록을 세 줄로 정리한다.",
    )
    .await;
    db.add_thread(
        "t-notes",
        "p1",
        [
            "user:jiyoung",
            "user:minsu",
            "instance:search",
            "instance:summary",
        ],
    )
    .await;
    db
}

/// The finished runs an observer was told about.
#[derive(Clone, Default)]
struct Seen {
    runs: Arc<Mutex<Vec<FinishedRun>>>,
}

impl RunObserver for Seen {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            self.runs.lock().unwrap().push(run.clone());
            Ok(())
        })
    }
}

/// The page's Runtime on memory (MA4's lines 263–271, with `MemoryStore` and the scripted model),
/// with `Seen` besides.
async fn runtime(db: &Db, model: &ScriptedProvider, seen: &Seen) -> Runtime {
    runtime_on(&MemoryStore::new(), db, model, seen).await
}

async fn runtime_on(
    store: &MemoryStore,
    db: &Db,
    model: &ScriptedProvider,
    seen: &Seen,
) -> Runtime {
    Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .agent_resolver(Instances::new(db.clone()))
        .observer("feed", Feed::new(db.clone()))
        .observer("handoff", Handoff::new(db.clone()))
        .observer("seen", seen.clone())
        .data(db.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await
        .unwrap()
}

fn thread() -> ThreadId {
    ThreadId::from("t-notes")
}

fn jiyoung() -> Author {
    Author::new("user:jiyoung").name("지영")
}

/// What the server's run handler does with one person's message (server.md lines 190–199).
async fn message(runtime: &Runtime, db: &Db, text: &str, by: &Author) -> Vec<RunHandle> {
    runtime
        .append(&thread(), [Message::user(text).author(by)])
        .await
        .unwrap();
    let mut handles = Vec::new();
    for agent in db
        .responders(&thread(), &[Message::user(text)])
        .await
        .unwrap()
    {
        handles.push(
            runtime
                .run(RunRequest::new(thread(), agent).requested_by(by))
                .await
                .unwrap(),
        );
    }
    handles
}

fn end(model: &ScriptedProvider) {
    model.assert_done();
}

/// The assistants' text as the screen shows it (live, or from a catch-up's snapshot).
fn texts(events: &[Event]) -> String {
    support::sse::shown_text(events)
}

async fn until_idle(runtime: &Runtime) -> stonetread::agui::Subscription {
    agui::subscribe(runtime, &thread(), Subscribe::join().until_idle())
        .await
        .unwrap()
}

async fn all(mut subscription: stonetread::agui::Subscription) -> Vec<Event> {
    within("the stream to end", async {
        let mut events = Vec::new();
        while let Some(frame) = subscription.next().await {
            events.push(frame.unwrap().known_event());
        }
        events
    })
    .await
}

#[test]
fn the_fragments_of_the_page_build() {
    let start = stonetread::testing::run_start("instance:search", &thread());
    let inst = Instance {
        id: "search".into(),
        agent_id: "assistant".into(),
        name: "검색봇".into(),
        model: None,
        instructions: String::new(),
        paused: false,
    };
    multi_agent_block_2(&start, &inst);
}

#[tokio::test]
async fn one_message_calling_two_agents_runs_them_in_turn_in_one_stream() {
    let db = notes_thread().await;
    let search = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "search",
            [Reply::text("회의록은 세 건입니다.").pause_after(0, search.clone())],
        )
        .script("summary", [Reply::text("하나, 둘, 셋.")]);
    let runtime = runtime(&db, &model, &Seen::default()).await;
    let handles = message(
        &runtime,
        &db,
        "@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘",
        &jiyoung(),
    )
    .await;
    within("search holds the thread", search.entered()).await;
    assert_eq!(handles.len(), 2);
    assert_eq!(handles[1].status, Some(RunStatus::Queued));
    search.release();
    let events = all(until_idle(&runtime).await).await;
    let text = texts(&events);
    let (first, second) = (
        text.find("회의록은 세 건").unwrap(),
        text.find("하나, 둘, 셋.").unwrap(),
    );
    assert!(first < second, "{text}");
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn the_second_agent_reads_the_firsts_answer_as_a_named_user_message() {
    let db = notes_thread().await;
    let model = ScriptedProvider::new()
        .script(
            "search",
            [
                Reply::call("memory_read", json!({ "path": "notes.md" })),
                Reply::text("회의록은 세 건입니다."),
            ],
        )
        .script("summary", [Reply::text("하나, 둘, 셋.")]);
    let runtime = runtime(&db, &model, &Seen::default()).await;
    let handles = message(
        &runtime,
        &db,
        "@검색봇 @정리봇 지난주 회의록 정리해 줘",
        &jiyoung(),
    )
    .await;
    handles[1].wait().await.unwrap();

    let request = &model.requests_for("summary")[0];
    let texts: Vec<&str> = request
        .messages()
        .iter()
        .map(stonetread::model::ChatMessage::text)
        .collect();
    assert!(
        texts.contains(&"[지영] @검색봇 @정리봇 지난주 회의록 정리해 줘"),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"[검색봇] 회의록은 세 건입니다."),
        "{texts:?}"
    );
    assert!(
        texts.iter().all(|t| !t.contains("notes.md")),
        "no tool call of the first: {texts:?}"
    );
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn a_running_agent_merges_the_same_persons_message() -> stonetread::Result<()> {
    let db = notes_thread().await;
    let step_1 = Pause::new();
    let model = ScriptedProvider::new().script(
        "search",
        [
            Reply::call("memory_read", json!({ "path": "notes.md" }))
                .pause_after(0, step_1.clone()),
            Reply::text("지영 님, 찾았습니다."),
            Reply::text("민수 님, 찾았습니다."),
        ],
    );
    let store = MemoryStore::new();
    let runtime = runtime_on(&store, &db, &model, &Seen::default()).await;
    let running = runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 회의록").author(jiyoung())),
        )
        .await?;
    within("step 1", step_1.entered()).await;

    multi_agent_block_3(&runtime, thread()).await?;
    step_1.release();
    running.wait().await?;
    wait_until("민수's run", || async { model.remaining() == 0 }).await;
    support::wait_idle(&store, &thread()).await;
    let store_runs = runs(&store, &thread()).await;
    let merged: Vec<_> = store_runs
        .iter()
        .filter(|run| run.status == RunStatus::Merged)
        .collect();
    assert_eq!(merged.len(), 1, "{store_runs:?}");
    assert_eq!(merged[0].merged_into.as_ref(), Some(&running.run_id));
    assert_eq!(
        merged[0].requested_by.as_ref().map(Author::id),
        Some("user:jiyoung")
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn another_persons_request_waits_its_turn() -> stonetread::Result<()> {
    let db = notes_thread().await;
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "search",
        [
            Reply::text("지영 님께").pause_after(0, pause.clone()),
            Reply::text("민수 님께"),
        ],
    );
    let runtime = runtime(&db, &model, &Seen::default()).await;
    let first = runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 하나").author(jiyoung())),
        )
        .await?;
    within("the first run's model", pause.entered()).await;
    let second = runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 둘").author("user:minsu")),
        )
        .await?;
    assert_eq!(second.status, Some(RunStatus::Queued));
    pause.release();
    assert_eq!(first.wait().await?.text(), "지영 님께");
    assert_eq!(second.wait().await?.text(), "민수 님께");
    assert_ne!(first.run_id, second.run_id);
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn handoff_starts_the_called_instance_once_even_if_told_twice() -> stonetread::Result<()> {
    let db = notes_thread().await;
    let model = ScriptedProvider::new()
        .script(
            "search",
            [Reply::text("세 건입니다. @정리봇 정리해 주세요.")],
        )
        .script("summary", [Reply::text("하나, 둘, 셋.")]);
    let seen = Seen::default();
    let runtime = runtime(&db, &model, &seen).await;
    runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 찾아 줘").author(jiyoung())),
        )
        .await?
        .wait()
        .await?;
    wait_until("the summary run", || async { model.remaining() == 0 }).await;
    observers_delivered(&runtime).await?;
    let searched = seen
        .runs
        .lock()
        .unwrap()
        .iter()
        .find(|run| run.agent == "instance:search")
        .cloned()
        .unwrap();

    // Told again, as after a pod died: the same run id, so no second run.
    Handoff::new(db.clone())
        .run_finished(&runtime, &searched)
        .await
        .unwrap();
    observers_delivered(&runtime).await?;
    let summary = seen
        .runs
        .lock()
        .unwrap()
        .iter()
        .filter(|run| run.agent == "instance:summary")
        .count();
    assert_eq!(summary, 1);
    assert_eq!(model.requests_for("summary").len(), 1);
    let handed = seen
        .runs
        .lock()
        .unwrap()
        .iter()
        .find(|run| run.agent == "instance:summary")
        .cloned()
        .unwrap();
    assert_eq!(
        handed.run_id,
        format!("{}-instance:summary", searched.run_id).as_str()
    );
    assert_eq!(
        handed.requested_by.as_ref().map(Author::id),
        Some("user:jiyoung")
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn the_run_request_stream_includes_the_run_a_handoff_started() -> stonetread::Result<()> {
    let db = notes_thread().await;
    let model = ScriptedProvider::new()
        .script(
            "search",
            [Reply::text("세 건입니다. @정리봇 정리해 주세요.")],
        )
        .script("summary", [Reply::text("하나, 둘, 셋.")]);
    let runtime = runtime(&db, &model, &Seen::default()).await;
    let stream = until_idle(&runtime).await;
    runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 찾아 줘").author(jiyoung())),
        )
        .await?;
    let events = all(stream).await;
    let text = texts(&events);
    assert!(
        text.contains("세 건입니다") && text.contains("하나, 둘, 셋."),
        "{text}"
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn starts_after_lets_the_summary_wait_for_the_search_and_its_approval()
-> stonetread::Result<()> {
    let db = notes_thread().await;
    let model = ScriptedProvider::new()
        .script(
            "search",
            [
                Reply::call("publish", json!({})),
                Reply::text("회의록을 올렸습니다."),
            ],
        )
        .script("summary", [Reply::text("올린 회의록을 정리했습니다.")]);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("instance:search")
                .name("검색봇")
                .model("scripted:search")
                .tool(support::approval_tool("publish"))
                .build()?,
        )
        .agent(
            Agent::builder("instance:summary")
                .name("정리봇")
                .model("scripted:summary")
                .build()?,
        )
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let app = app::App {
        runtime: runtime.clone(),
        db: db.clone(),
    };
    let me = app::User {
        id: "user:jiyoung".into(),
        name: Some("지영".into()),
    };
    let t = thread();

    multi_agent_block_5(&app, t.clone(), &me).await?;

    // The search asks for approval; the summary does not start meanwhile.
    wait_until("the approval", || async {
        !agui::snapshot(&runtime, &t)
            .await
            .unwrap()
            .pending_questions
            .is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(model.requests_for("summary").is_empty());

    let ask = agui::snapshot(&runtime, &t)
        .await?
        .pending_questions
        .remove(0);
    runtime
        .answer(&t, [Answer::approve(&ask.id)], &me.author())
        .await?
        .wait()
        .await?;
    wait_until("the summary", || async {
        model.requests_for("summary").len() == 1
    })
    .await;
    let read = model.requests_for("summary")[0]
        .messages()
        .iter()
        .any(|m| m.text().contains("회의록을 올렸습니다."));
    assert!(read, "the summary read the search's last answer");
    wait_until("the summary to end", || async { model.remaining() == 0 }).await;
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn cancel_thread_stops_running_and_queued_runs() -> stonetread::Result<()> {
    let db = notes_thread().await;
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "search",
        [Reply::text("부분 답입니다. 나머지는 나오지 않는다")
            .in_pieces(4)
            .pause_after(2, pause.clone())],
    );
    let seen = Seen::default();
    let runtime = runtime(&db, &model, &seen).await;
    let mut watching = agui::subscribe(&runtime, &thread(), Subscribe::beginning()).await?;
    let running = runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 찾아 줘").author(jiyoung())),
        )
        .await?;
    let queued = runtime
        .run(RunRequest::new(thread(), "instance:summary").requested_by(jiyoung()))
        .await?;
    // The first pieces are out before the stop.
    within("the partial answer", async {
        while let Some(frame) = watching.next().await {
            if matches!(frame.unwrap().known_event(), Event::TextMessageContent(_)) {
                break;
            }
        }
    })
    .await;

    runtime.cancel_thread(&thread()).await?;
    pause.release();
    assert!(matches!(running.wait().await?.outcome, Outcome::Cancelled));
    assert!(matches!(queued.wait().await?.outcome, Outcome::Cancelled));
    assert!(
        model.requests_for("summary").is_empty(),
        "the queued run never started"
    );

    let stored = runtime.stored_messages(&thread()).await?;
    let partial = stored
        .iter()
        .find(|m| m.text().starts_with("부분"))
        .expect("the partial answer is kept");
    assert!(partial.incomplete);
    observers_delivered(&runtime).await?;
    let told: Vec<_> = seen
        .runs
        .lock()
        .unwrap()
        .iter()
        .map(|run| (run.agent.clone(), matches!(run.outcome, Outcome::Cancelled)))
        .collect();
    assert_eq!(
        told,
        [(stonetread::AgentKey::from("instance:search"), true)]
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn a_message_without_a_run_reaches_another_screen_in_a_wrapping_run() -> stonetread::Result<()>
{
    let db = notes_thread().await;
    let model = ScriptedProvider::new();
    let runtime = runtime(&db, &model, &Seen::default()).await;
    let mut screen = agui::subscribe(&runtime, &thread(), Subscribe::join()).await?;
    runtime
        .append(
            &thread(),
            [Message::user("내일은 쉽니다").author("user:minsu")],
        )
        .await?;
    let events = within("the wrapping run", async {
        let mut events = Vec::new();
        // The `join` catch-up first (frames without a sequence number, but its last), then the
        // stored events of the wrapping run.
        let mut caught_up = false;
        while let Some(frame) = screen.next().await {
            let frame = frame.unwrap();
            if !caught_up {
                caught_up = frame.seq.is_some();
                continue;
            }
            let done = matches!(frame.known_event(), Event::RunFinished(_));
            events.push(frame.known_event());
            if done {
                break;
            }
        }
        events
    })
    .await;
    let json = serde_json::to_string(&events).unwrap();
    assert!(json.contains("내일은 쉽니다"), "{json}");
    assert!(
        matches!(events.first(), Some(Event::RunStarted(_))),
        "{json}"
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn a_message_during_a_run_reaches_another_screen_as_custom_stonetread_message()
-> stonetread::Result<()> {
    let db = notes_thread().await;
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "search",
        [Reply::text("찾는 중").pause_after(0, pause.clone())],
    );
    let runtime = runtime(&db, &model, &Seen::default()).await;
    let running = runtime
        .run(
            RunRequest::new(thread(), "instance:search")
                .message(Message::user("@검색봇 찾아 줘").author(jiyoung())),
        )
        .await?;
    within("the model", pause.entered()).await;
    let mut screen = agui::subscribe(&runtime, &thread(), Subscribe::join()).await?;
    runtime
        .append(
            &thread(),
            [Message::user("저도 궁금해요").author("user:minsu")],
        )
        .await?;
    let news = within("the message news", async {
        while let Some(frame) = screen.next().await {
            if let Event::Custom(custom) = frame.unwrap().known_event()
                && custom.name == "stonetread.message"
            {
                return custom;
            }
        }
        panic!("the stream ended");
    })
    .await;
    assert!(
        serde_json::to_string(&news)
            .unwrap()
            .contains("저도 궁금해요")
    );
    pause.release();
    running.wait().await?;
    runtime.shutdown().await;
    end(&model);
    Ok(())
}
