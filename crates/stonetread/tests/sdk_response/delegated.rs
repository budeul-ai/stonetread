//! Verify the protocol from the public consumer side, including retransmission.
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use stonetread::TaskStatus;
use stonetread::agui;

fn mail(counter: Arc<AtomicUsize>) -> Tool {
    Tool::builder("send_mail")
        .description("Simulate sending the approved message.")
        .input_schema(json!({"type":"object"}))
        .function(move |cx, args| {
            let count = counter.clone();
            async move {
                assert!(cx.origin().is_delegated());
                assert_eq!(args["to"], "sam");
                count.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ToolError>("sent")
            }
        })
        .approval()
}

async fn server(
    parallel: bool,
) -> (
    Runtime,
    String,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
) {
    let count = Arc::new(AtomicUsize::new(0));
    let mut delegate = Reply::call(
        "delegate_task",
        json!({"agent":"mailer","task":"Send the message"}),
    );
    if parallel {
        delegate = delegate.and_call(
            "delegate_task",
            json!({"agent":"second","task":"Send the second message"}),
        );
    }
    let replies = || {
        [
            Reply::call("send_mail", json!({"to":"sam"})),
            Reply::text("Sent."),
        ]
    };
    let mut model = ScriptedProvider::new()
        .script("assistant", [delegate, Reply::text("Sent once.")])
        .script("mailer", replies());
    if parallel {
        model = model.script("second", replies());
    }
    let rt = builder(&MemoryStore::new(), &model)
        .delegated_approvals(true)
        .agent(
            Agent::builder("assistant")
                .model("scripted:assistant")
                .subagent(Subagent::new("mailer").description("Handles mail"))
                .subagent(Subagent::new("second").description("Second mailbox"))
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("second")
                .model("scripted:second")
                .tool(mail(count.clone()))
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("mailer")
                .model("scripted:mailer")
                .tool(mail(count.clone()))
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/runs", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/runs", post(post_run))
        .with_state(rt.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (rt, url, task, count)
}

async fn request_card(url: &str) -> (Thread<HttpTransport>, ag_ui::Interrupt) {
    let mut client = Thread::new(HttpTransport::new(url).unwrap(), "mail");
    client.set_next_run_id("ask");
    let report = within(
        "delegated HTTP request",
        client
            .send_message(agui::Message::user("m1", "Send the message"))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(report.diagnostics.is_empty(), "{report:?}");
    let RunEnd::Interrupted { mut interrupts } = report.end else {
        panic!("missing card: {report:?}")
    };
    assert_eq!(interrupts.len(), 1);
    let card = interrupts.pop().unwrap();
    assert!(card.subagent_run_id.is_some());
    assert_eq!(
        card.metadata.as_ref().unwrap()["stonetread"]["tool"],
        "send_mail"
    );
    (client, card)
}

#[tokio::test]
async fn suspend_resume_and_replay_over_http() {
    let (rt, url, server, count) = server(false).await;
    let (mut client, card) = request_card(&url).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let thread = ThreadId::from("mail");
    let by = Author::user("sam");
    let open = rt.questions_for(&by).thread(&thread).await.unwrap().items;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id.as_str(), card.id);
    assert_eq!(
        agui::snapshot(&rt, &thread)
            .await
            .unwrap()
            .pending_questions
            .iter()
            .filter(|q| q.origin.is_delegated())
            .count(),
        0
    );
    client.set_next_run_id("resume");
    let report = within(
        "resume from the Rust client",
        client
            .resume(&card, json!({"approved":true}))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(matches!(report.end, RunEnd::Success { .. }), "{report:?}");
    assert!(report.diagnostics.is_empty(), "{report:?}");
    assert!(client.messages().iter().any(
        |m| matches!(m,agui::Message::Assistant(a) if a.content.as_deref()==Some("Sent once."))
    ));
    assert_eq!(
        rt.questions_for(&by).thread(&thread).await.unwrap().items,
        []
    );
    let (mut another, replayed) = request_card(&url).await;
    assert_eq!(replayed, card);
    another.set_next_run_id("resume");
    let repeated = within(
        "replayed resume",
        another
            .resume(&replayed, json!({"approved":true}))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(
        matches!(repeated.end, RunEnd::Success { .. }),
        "{repeated:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
    rt.shutdown().await;
}

#[tokio::test]
async fn two_suspended_children_can_be_answered_in_sequence() {
    let (rt, url, server, count) = server(true).await;
    let (mut client, first) = request_card(&url).await;
    client.set_next_run_id("first");
    let report = within(
        "answer the first child",
        client
            .resume(&first, json!({"approved":true}))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(report.diagnostics.is_empty(), "{report:?}");
    let RunEnd::Interrupted { interrupts } = report.end else {
        panic!("missing second card: {report:?}");
    };
    assert_eq!(interrupts.len(), 1);
    let second = &interrupts[0];
    assert_ne!(first.subagent_run_id, second.subagent_run_id);
    assert_ne!(first.id, second.id);
    client.set_next_run_id("second");
    let report = within(
        "answer the second child",
        client
            .resume(second, json!({"approved":false}))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(matches!(report.end, RunEnd::Success { .. }), "{report:?}");
    assert!(report.diagnostics.is_empty(), "{report:?}");
    assert_eq!(client.unanswered_tool_calls(), [] as [ag_ui::ToolCallId; 0]);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
    rt.shutdown().await;
}

#[tokio::test]
async fn task_question_stays_out_of_the_conversation_resume() {
    let (rt, url, server, count) = server(false).await;
    let thread = ThreadId::from("task");
    let by = Author::user("sam");
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "mailer", &by, "task-1", "Send",
        ))
        .await
        .unwrap();
    let open = within("task question", task.wait_for_questions(&by))
        .await
        .unwrap()
        .unwrap();
    let response = reqwest::Client::new().post(&url).json(&json!({
        "protocolVersion":"1.0","threadId":"task","runId":"answer","messages":[],
        "tools":[],"context":[],"state":{},"forwardedProps":{},
        "resume":[{"interruptId":open[0].id.as_str(),"status":"resolved","payload":{"approved":true}}]
    })).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(
        rt.questions_for(&by).thread(&thread).await.unwrap().items,
        open
    );
    rt.answer(&thread, [Answer::approve(&open[0].id)], &by)
        .await
        .unwrap();
    assert_eq!(
        within("task result", task.wait()).await.unwrap().status,
        TaskStatus::Completed
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
    rt.shutdown().await;
}

/// The JS dependencies are installed by the AG-UI job. The Rust test above is unconditional.
#[tokio::test]
async fn installed_javascript_client() {
    if std::env::var_os("STONETREAD_TEST_AGUI_JS").is_none() {
        eprintln!("SKIPPED JavaScript client (requires STONETREAD_TEST_AGUI_JS)");
        return;
    }
    let (rt, url, server, count) = server(false).await;
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .current_dir(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../stonetread-agui/tests/js"
            ))
            .args(["delegated-approval.mjs", &url])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
    rt.shutdown().await;
}
