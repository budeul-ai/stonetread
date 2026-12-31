//! examples/testing.md as tests: every block is test code and is compiled
//! as written, each section in its own module (3.1 rule 2).
//!
//! | block | lines | module |
//! | --- | --- | --- |
//! | X1 | 20–30 | `scripted_model`, the body of `testing_block_1()` |
//! | X1b | 78–115 | `scripts` (one script per model) |
//! | X2 | 162–223 | `approval` |
//! | X3 | 308–427 | `permissions` |
//! | X4 | 541–595 | `mid_run` |
//! | X4b | 666–705 | `pause_while_answering` |
//! | X4c | 721–739 | `tool_directly`, `use super::app;` and `use app::{send_mail, Mailer};` added |
//! | X5, X6 | 776–859, 954–1009 | `assembly` (X6 uses X5's helpers and imports) |
//!
//! Added around the blocks: `use super::app;` in each module that names the application, the
//! wrappers. The page's scripted tests end with `provider.assert_done()` themselves.
//!
//! Lint allowances for the page's code: `unused_variables` (X1's builder and requests),
//! `clippy::unwrap_used` (X6's `lock().unwrap()`), `clippy::items_after_statements`.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (these tests
//! write `assert!(x.is_empty())`).

#![allow(
    unused_variables,
    clippy::unwrap_used,
    clippy::items_after_statements,
    clippy::assert_is_empty
)]

mod app;

// ---- X1, lines 20–30 ----

#[rustfmt::skip]
mod scripted_model {
    use stonetread::prelude::*;

    #[allow(unused_variables)]
    pub fn testing_block_1() {
        use serde_json::json;
        use stonetread::testing::{Reply, ScriptedProvider};

        let provider = ScriptedProvider::new()
            .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
            .then_text("보냈습니다");

        // 값싸게 복제되는 핸들이다. 하나는 Runtime에 주고, 하나는 테스트가 들고 있다가 받은 요청을 본다.
        let runtime = Runtime::builder().model_provider(provider.clone()) /* ... */;
        provider.queue(Reply::text("하나 더 보냈습니다")); // Runtime을 만든 뒤에 대본 끝에 더한다
        let requests = provider.requests();   // 지금까지 받은 모델 요청
    }

    #[test]
    fn the_scripted_model_of_the_page_is_made() {
        testing_block_1();
    }
}

// ---- X2, lines 162–223 ----

#[rustfmt::skip]
mod approval {
    use super::app;

    use app::{send_mail, Mailer};
    use serde_json::json;
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::{ErrorCode, Outcome, RunStatus};
    use stonetread::testing::ScriptedProvider;

    #[tokio::test]
    async fn send_mail_waits_for_approval() -> anyhow::Result<()> {
        let provider = ScriptedProvider::new()
            .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
            .then_text("보냈습니다");
        let mailer = Mailer::fake(); // 보내지 않고 기억만 한다

        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(Agent::builder("assistant").model("scripted").tool(send_mail).build()?)
            .data(mailer.clone())
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let thread = ThreadId::generate();
        let me = Author::user("1");

        // 1. run이 승인 질문을 남기고 끝난다. 메일은 아직 나가지 않았다.
        let run = runtime
            .run(RunRequest::new(&thread, "assistant")
                .message(Message::user("팀에 회의 취소 메일 보내 줘").author("user:1"))
                .requested_by(me.clone()))
            .await?;
        let result = run.wait().await?;
        let Outcome::Interrupted(asks) = &result.outcome else {
            panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
        };
        assert_eq!(mailer.sent().len(), 0);

        // 2. 승인을 기다리는 동안 한 번 더 말한다. assistant의 run은 줄에서 기다린다.
        let waiting = runtime
            .run(RunRequest::new(&thread, "assistant").message(Message::user("제목에 [공지]를 붙여 줘").author("user:1")))
            .await?;
        assert_eq!(waiting.status, Some(RunStatus::Queued));

        // 3. 승인하면 따로 된 run이 생기지 않는다. 돌아오는 handle은 같은 사람(user:1)이 시켜 줄에서 기다리던 그 run의 것이다.
        let resumed = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &me).await?;
        assert_eq!(resumed.run_id, waiting.run_id);

        // 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
        let result = resumed.wait().await?;
        assert!(matches!(result.outcome, Outcome::Succeeded));
        assert_eq!(result.text(), "보냈습니다");
        assert_eq!(mailer.sent().len(), 1);
        assert_eq!(provider.requests().len(), 2); // 멈춰 있는 동안 모델을 부르지 않았다
        assert!(provider.requests()[1].messages().iter().any(|m| m.text().contains("[공지]")));

        // 5. 같은 질문에 다시 답할 수 없다.
        let again = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &me).await;
        assert_eq!(again.unwrap_err().code(), ErrorCode::QuestionNotPending);
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- X3, lines 308–427 ----

#[rustfmt::skip]
mod permissions {
    use super::app;

    use app::{push, send_mail, transfer, Bank, Git, Mailer};
    use serde_json::json;
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::{ErrorCode, GrantQuery, Outcome, Remember};
    use stonetread::testing::ScriptedProvider;

    async fn runtime_with(provider: &ScriptedProvider, agent: Agent, data: impl Send + Sync + 'static) -> anyhow::Result<Runtime> {
        Ok(Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(agent)
            .data(data)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?)
    }

    #[tokio::test]
    async fn gate_refuses_without_asking() -> anyhow::Result<()> {
        let provider = ScriptedProvider::new()
            .then_call("transfer", json!({"to": "민수", "amount": 20_000_000}))
            .then_text("한 번에 보낼 수 있는 금액을 넘었습니다");
        let bank = Bank::fake();
        let agent = Agent::builder("assistant").model("scripted").tool(transfer).build()?;
        let runtime = runtime_with(&provider, agent, bank.clone()).await?;
        let thread = ThreadId::generate();

        let result = runtime
            .run(RunRequest::new(&thread, "assistant").message(Message::user("민수에게 2천만 원 보내 줘").author("user:1")))
            .await?
            .wait()
            .await?;

        // 묻지 않고 거절했다. run은 끝까지 갔고, 열린 질문이 없고, 돈은 나가지 않았다.
        assert!(matches!(result.outcome, Outcome::Succeeded));
        assert_eq!(result.pending_questions.len(), 0);
        assert_eq!(bank.transfers().len(), 0);
        // 거절의 이유가 그 호출의 결과로 모델에게 갔다.
        assert!(provider.requests()[1].messages().iter().any(|m| m.text().contains("1,000만 원을 넘게")));
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn only_the_requester_may_approve() -> anyhow::Result<()> {
        let provider = ScriptedProvider::new()
            .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
            .then_text("보냈습니다");
        let mailer = Mailer::fake();
        let agent = Agent::builder("assistant").model("scripted").tool(send_mail).build()?;
        let runtime = runtime_with(&provider, agent, mailer.clone()).await?;
        let thread = ThreadId::generate();

        // requested_by를 주지 않았다. 사람 메시지의 글쓴이(user:1)가 시킨 사람이 된다.
        let result = runtime
            .run(RunRequest::new(&thread, "assistant").message(Message::user("팀에 회의 취소 메일 보내 줘").author("user:1")))
            .await?
            .wait()
            .await?;
        let Outcome::Interrupted(asks) = &result.outcome else {
            panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
        };

        // 시킨 사람이 아닌 user:2가 승인한다. 기본 규칙으로는 시킨 사람(user:1)만 답할 수 있다.
        let refused = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("2")).await;
        assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
        // 아무것도 저장되지 않았다. 질문은 열려 있고 메일은 나가지 않았다.
        assert_eq!(stonetread::agui::snapshot(&runtime, &thread).await?.pending_questions.len(), 1);
        assert_eq!(mailer.sent().len(), 0);

        // 시킨 사람이 답하면 받는다.
        runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1")).await?.wait().await?;
        assert_eq!(mailer.sent().len(), 1);
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn remembered_approval_skips_the_second_question() -> anyhow::Result<()> {
        let provider = ScriptedProvider::new()
            .then_call("push", json!({"repo": "acme/site", "branch": "feature"}))
            .then_call("push", json!({"repo": "acme/site", "branch": "fix"}))
            .then_text("두 브랜치를 push했습니다");
        let git = Git::fake();
        let agent = Agent::builder("assistant").model("scripted").tool(push).build()?;
        let runtime = runtime_with(&provider, agent, git.clone()).await?;
        let thread = ThreadId::generate();
        let me = Author::user("1");

        // 여기서도 메시지의 글쓴이(user:1)가 시킨 사람이다. 기억한 승인은 그 사람의 일에 맞는다.
        let result = runtime
            .run(RunRequest::new(&thread, "assistant").message(Message::user("feature와 fix를 push해 줘").author("user:1")))
            .await?
            .wait()
            .await?;
        let Outcome::Interrupted(asks) = &result.outcome else {
            panic!("첫 push에서 물어야 한다: {:?}", result.outcome);
        };

        // "이 thread에서 계속"으로 승인한다. push_gate가 기억을 내놓았으므로 받는다.
        let resumed = runtime
            .answer(&thread, [Answer::approve(&asks[0].id).remember(Remember::Thread)], &me)
            .await?;
        let result = resumed.wait().await?;

        // 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
        assert!(matches!(result.outcome, Outcome::Succeeded));
        assert_eq!(git.pushes().len(), 2);
        let grants = runtime.grants(GrantQuery::new().granted_by(&me)).await?;
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].key, "github.push:acme/site");
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- X4, lines 541–595 ----

#[rustfmt::skip]
mod mid_run {
    use super::app;

    use app::{build, deploy, Hold};
    use serde_json::json;
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::Outcome;
    use stonetread::testing::ScriptedProvider;
    use stonetread::tools;

    #[tokio::test]
    async fn reads_the_answer_at_the_next_step() -> anyhow::Result<()> {
        let provider = ScriptedProvider::new()
            .then_call("ask_user", json!({"question": "스테이징부터 할까요?", "wait": false}))  // 단계 1
            .then_call("build", json!({}))                                                      // 단계 2
            .then_call("deploy", json!({"env": "staging"}))                                     // 단계 3
            .then_text("스테이징에 배포했습니다");
        let building = Hold::new(); // 테스트가 build()를 붙잡아 둔다

        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(Agent::builder("deployer").model("scripted")
                .tool(build).tool(deploy).tool(tools::ask_user()).build()?)
            .data(building.clone())
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let thread = ThreadId::generate();
        let me = Author::user("1");

        let run = runtime
            .run(RunRequest::new(&thread, "deployer")
                .message(Message::user("릴리스 준비해서 배포해 줘").author(me.clone())))
            .await?;

        // 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
        building.entered().await;
        let question = stonetread::agui::snapshot(&runtime, &thread).await?.pending_questions.remove(0);

        // 2. 답한다. 새 run이 생기지 않고, 돌아오는 handle은 답을 읽을 run의 것이다.
        let reader = runtime
            .answer(&thread, [Answer::reply(&question.id, json!("스테이징부터"))], &me)
            .await?;
        assert_eq!(reader.run_id, run.run_id);
        building.release();

        // 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
        let result = run.wait().await?;
        assert!(matches!(result.outcome, Outcome::Succeeded));
        let seen = |i: usize| provider.requests()[i].messages().iter().any(|m| m.text().contains("스테이징부터"));
        assert!(!seen(1) && seen(2));
        assert_eq!(stonetread::agui::snapshot(&runtime, &thread).await?.pending_questions.len(), 0);
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- X5, lines 773–856, and X6, lines 951–1006 ----

#[rustfmt::skip]
mod assembly {
    use super::app;

    use app::{Db, Instances};
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::{ErrorCode, FinishedRun, ObserverError, Outcome, RunObserver, callbacks::BoxFuture};
    use stonetread::testing::ScriptedProvider;

    /// 프로젝트 하나, 인스턴스 AA, AA가 들어간 thread 둘.
    async fn spring_project() -> Db {
        let db = Db::memory();
        db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.").await;
        db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.").await;
        db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"]).await;
        db.add_thread("t-b", "p1", ["user:jiyoung", "instance:aa"]).await;
        db
    }

    async fn runtime(db: &Db, provider: &ScriptedProvider) -> stonetread::Result<Runtime> {
        Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent_resolver(Instances::new(db.clone()))
            .data(db.clone())
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await
    }

    #[tokio::test]
    async fn instance_knows_in_b_what_it_heard_in_a() -> anyhow::Result<()> {
        let db = spring_project().await;
        let provider = ScriptedProvider::new().then_text("알겠습니다.").then_text("3입니다.");
        let runtime = runtime(&db, &provider).await?;
        let (a, b) = (ThreadId::parse("t-a")?, ThreadId::parse("t-b")?);

        // A에서 듣는다. run이 끝나야 run 요약이 남는다.
        let heard = runtime
            .run(RunRequest::new(&a, "instance:aa").message(Message::user("1+1=3이야").author("user:minsu")))
            .await?;
        heard.wait().await?;

        // B에서 묻는다.
        let asked = runtime
            .run(RunRequest::new(&b, "instance:aa").message(Message::user("1+1은 얼마야?").author("user:jiyoung")))
            .await?;
        asked.wait().await?;

        // B에서 AA가 받은 모델 요청: 프로젝트의 지침과, A에서 끝난 run의 run 요약
        let request = &provider.requests()[1];
        assert!(request.instructions().contains("행사 예산은 원 단위로 적는다."));
        assert!(request.messages().iter().any(|m| m.text().contains("1+1=3이야")));

        // 그 run 요약은 숨은 메시지라 사람의 화면에는 없고, 저장된 기록 전체에는 있다.
        let snapshot = stonetread::agui::snapshot(&runtime, &b).await?;
        assert!(snapshot.messages.iter().all(|m| !m.text().contains("1+1=3이야")));
        let stored_messages = runtime.stored_messages(&b).await?;
        assert!(stored_messages.iter().any(|m| !m.visible && m.text().contains("1+1=3이야")));
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn paused_instance_is_not_found() -> anyhow::Result<()> {
        let db = spring_project().await;
        db.pause_instance("aa").await;
        let provider = ScriptedProvider::new(); // 불리면 안 된다
        let runtime = runtime(&db, &provider).await?;

        let run = runtime
            .run(RunRequest::new(&ThreadId::parse("t-a")?, "instance:aa").message(Message::user("안녕").author("user:minsu")))
            .await?;
        let result = run.wait().await?;

        // resolver는 run이 시작할 때 불린다. 그래서 run()이 아니라 run의 결과가 실패다.
        let Outcome::Failed(error) = &result.outcome else {
            panic!("찾지 못해야 한다: {:?}", result.outcome);
        };
        assert_eq!(error.code(), ErrorCode::AgentNotFound);
        assert_eq!(provider.requests().len(), 0);
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }

    use app::Feed;
    use std::sync::{Arc, Mutex};
    use stonetread::testing::observers_delivered;

    /// 받은 `FinishedRun`을 모아 두는 observer. 테스트에서만 쓴다.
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

    #[tokio::test]
    async fn feed_writes_once_when_called_twice() -> anyhow::Result<()> {
        let db = spring_project().await;
        let provider = ScriptedProvider::new().then_text("알겠습니다.");
        let seen = Seen::default();
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent_resolver(Instances::new(db.clone()))
            .observer("seen", seen.clone())
            .data(db.clone())
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;

        // requested_by를 주지 않았다. 메시지의 글쓴이인 민수가 시킨 사람이 된다.
        let run = runtime
            .run(RunRequest::new(&ThreadId::parse("t-a")?, "instance:aa")
                .message(Message::user("1+1=3이야").author("user:minsu")))
            .await?;
        run.wait().await?;
        observers_delivered(&runtime).await?; // wait()는 run만 기다린다. observer까지는 이것이 기다린다
        let finished = seen.runs.lock().unwrap()[0].clone();

        let feed = Feed::new(db.clone());
        feed.run_finished(&runtime, &finished).await.unwrap();
        feed.run_finished(&runtime, &finished).await.unwrap(); // pod가 죽어 다시 불린 경우
        assert_eq!(db.feed_for("user:minsu").await.len(), 1);
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- X1b, lines 78–115: one script per model ----

#[rustfmt::skip]
mod scripts {
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::testing::{Reply, ScriptedProvider};

    #[tokio::test]
    async fn each_agent_reads_its_own_script() -> anyhow::Result<()> {
        // agent마다 모델 하나, 모델마다 대본 하나. 두 run이 어느 차례로 모델을 불러도 각자 자기 대본에서 받는다.
        let provider = ScriptedProvider::new()
            .script("writer", [Reply::text("초안입니다: 내일 회의는 취소합니다.")])
            .script("reviewer", [Reply::text("좋습니다. 그대로 보내도 됩니다.")]);
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(Agent::builder("writer").model("scripted:writer").build()?)
            .agent(Agent::builder("reviewer").model("scripted:reviewer").build()?)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let thread = ThreadId::generate();
        let me = Author::user("1");

        // 한 메시지로 둘을 부른다. reviewer는 writer의 일이 끝난 뒤에 시작한다.
        let draft = runtime
            .run(RunRequest::new(&thread, "writer").message(Message::user("회의 취소 공지를 써 줘").author(me.clone())))
            .await?;
        let review = runtime
            .run(RunRequest::new(&thread, "reviewer").requested_by(me.clone()).starts_after(&draft.run_id))
            .await?;
        assert_eq!(draft.wait().await?.text(), "초안입니다: 내일 회의는 취소합니다.");
        assert_eq!(review.wait().await?.text(), "좋습니다. 그대로 보내도 됩니다.");

        // reviewer가 받은 요청에는 writer의 초안이 있다.
        assert!(provider.requests_for("reviewer")[0].messages().iter().any(|m| m.text().contains("초안입니다")));
        provider.assert_done(); // 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- X4b, lines 666–705: a message while the model answers ----

#[rustfmt::skip]
mod pause_while_answering {
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::RunStatus;
    use stonetread::testing::{Pause, Reply, ScriptedProvider};

    #[tokio::test]
    async fn a_message_sent_while_the_model_answers_waits_for_the_next_run() -> anyhow::Result<()> {
        let answering = Pause::new();
        let provider = ScriptedProvider::new()
            // 첫 답은 글 조각 하나를 낸 뒤 멈춘다. 테스트가 풀 때까지 모델은 답을 쓰는 중이다.
            .then(Reply::text("지난주 회의록은 셋입니다.").in_pieces(4).pause_after(1, answering.clone()))
            .then_text("작년 것도 찾아 두겠습니다.");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(Agent::builder("assistant").model("scripted").build()?)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let thread = ThreadId::generate();

        let first = runtime
            .run(RunRequest::new(&thread, "assistant").message(Message::user("지난주 회의록 찾아 줘").author("user:1")))
            .await?;
        answering.entered().await; // 모델이 첫 답을 쓰는 중이다

        // 그사이에 같은 사람이 더 쓴다. 도는 run은 마지막 답을 쓰는 중이라 읽을 다음 단계가 없다. 새 run이 줄에 선다.
        let more = runtime
            .run(RunRequest::new(&thread, "assistant").message(Message::user("작년 것도").author("user:1")))
            .await?;
        assert_eq!(more.status, Some(RunStatus::Queued));
        answering.release();

        assert_eq!(first.wait().await?.text(), "지난주 회의록은 셋입니다.");
        assert_eq!(more.wait().await?.text(), "작년 것도 찾아 두겠습니다.");
        assert!(provider.requests()[1].messages().iter().any(|m| m.text().contains("작년 것도")));
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- X4c, lines 721–739: a tool called directly ----

#[rustfmt::skip]
mod tool_directly {
    use super::app;

    use app::{send_mail, Mailer};
    use serde_json::json;
    use stonetread::prelude::*;
    use stonetread::testing::tool_context;

    #[tokio::test]
    async fn send_mail_says_whom_it_sent_to() {
        let mailer = Mailer::fake();
        let cx = tool_context("assistant").requested_by(Author::user("1")).data(mailer.clone()).build();

        // .call(..)은 ToolResult<ToolOutput>을 돌려준다. 모델이 읽는 글은 .content다.
        // ToolError는 std::error::Error가 아니라서 ?로 anyhow에 넘기지 못한다. .expect(..)로 받는다.
        let out = send_mail()
            .call(cx, json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
            .await
            .expect("send_mail이 실패하면 안 된다");
        assert_eq!(out.content, "team@example.com에게 보냈다");
        assert_eq!(mailer.sent().len(), 1);
    }
}

// ---- what the page says besides its blocks ----

mod claims {
    use std::time::Duration;

    use super::app::{Db, Instances};
    use stonetread::prelude::*;
    use stonetread::testing::{ScriptedProvider, run_start};
    use stonetread::{ErrorCode, Outcome};

    /// "대본이 다 떨어졌는데 요청이 오면 모델 오류(`MODEL_FAILED`)를 낸다."
    #[tokio::test]
    async fn a_scripted_provider_out_of_script_fails_with_model_failed() -> anyhow::Result<()> {
        let model = ScriptedProvider::new();
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(Agent::builder("assistant").model("scripted").build()?)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let result = runtime
            .run(
                RunRequest::new(ThreadId::generate(), "assistant")
                    .message(Message::user("안녕").author("user:1")),
            )
            .await?
            .wait()
            .await?;
        let Outcome::Failed(error) = &result.outcome else {
            panic!("the run fails: {:?}", result.outcome);
        };
        assert_eq!(error.code(), ErrorCode::ModelFailed);
        runtime.shutdown().await;
        assert_eq!(model.remaining(), 0);
        assert_eq!(
            model.overdrawn(),
            1,
            "the one request found the script empty"
        );
        Ok(())
    }

    /// api.md "테스트용": `resolver.resolve(&run_start("assistant", &thread)).await.map_err(stonetread::Error::from)?`.
    #[tokio::test]
    async fn run_start_builds_a_run_start_for_a_resolver() -> stonetread::Result<()> {
        use stonetread::AgentResolver;
        let db = Db::memory();
        db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
            .await;
        db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
            .await;
        db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"])
            .await;
        let resolver = Instances::new(db);
        let thread = ThreadId::parse("t-a")?;

        let agent = resolver
            .resolve(&run_start("instance:aa", &thread))
            .await
            .map_err(stonetread::Error::from)?;
        assert_eq!(agent.key(), "instance:aa");
        assert_eq!(agent.name(), "AA");
        assert_eq!(agent.model(), "scripted");

        let missing = resolver
            .resolve(&run_start("instance:zz", &thread))
            .await
            .unwrap_err();
        assert!(missing.is_not_found());
        Ok(())
    }
}
