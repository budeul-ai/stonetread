use super::*;
use std::time::Duration;
use stonetread_model_provider::scripted::Pause;

async fn endpoint(stream: bool) -> RawServer {
    answering(move |n, r| {
        if n != 0 {
            return Raw::tool_text(&r.id, "replayed");
        }
        let data =
            r#"{"resultType":"complete","content":[],"structuredContent":{"x":1,"\u0078":2}}"#;
        let body = format!(r#"{{"jsonrpc":"2.0","id":{},"result":{data}}}"#, r.id);
        if stream {
            Raw::SseThenClose(vec![format!("data: {body}\n\n")])
        } else {
            Raw::Respond(200, vec![("content-type", "application/json".into())], body)
        }
    })
    .await
}

async fn check(stream: bool, approval: bool) {
    let server = endpoint(stream).await;
    let url = server.url.clone();
    let model = script();
    let pods = Pods::start(1, &model, move || {
        let set = toolset(&url);
        let set = if approval {
            set
        } else {
            set.gate(open).idempotent(["echo"])
        };
        agent_with(set.build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    let mut result = pods.run_to_end(&t, "minsu").await;
    if approval {
        let q = interrupts(&result).remove(0);
        assert_eq!(q.kind, QuestionKind::Approval);
        result = pods
            .a()
            .answer(&t, vec![Answer::approve(q.id)], &Author::user("minsu"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert!(call.result_seq.is_some());
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result_in(&pods.request(1), &call.tool_call_id), UNKNOWN);
    assert_eq!(pods.questions(&t).await.len(), usize::from(approval));
    assert_eq!(server.count("tools/call"), 1);
    pods.assert_script_used();
}

#[tokio::test]
async fn duplicate_keys_never_replay_an_idempotent_operation() {
    for stream in [true, false] {
        check(stream, false).await;
    }
}

#[tokio::test]
async fn duplicate_keys_never_open_a_retry_question() {
    for stream in [true, false] {
        check(stream, true).await;
    }
}

#[tokio::test]
async fn a_worker_taking_over_after_the_final_unknown_reads_the_same_recorded_result() {
    for approval in [true, false] {
        let server = endpoint(false).await;
        let url = server.url.clone();
        let pause = Pause::new();
        let model = ScriptedProvider::new()
            .then_call("ext__echo", json!({"text":"hi"}))
            .then(Reply::text("in progress").pause_after(0, pause.clone()))
            .then_text("restored");
        let pods = Pods::start(2, &model, move || {
            let set = toolset(&url);
            let set = if approval {
                set
            } else {
                set.gate(open).idempotent(["echo"])
            };
            agent_with(set.build().unwrap())
        })
        .await;
        let thread = ExecutionScope::from("takeover");
        let mut run = pods.run(&thread, "minsu").await;
        if approval {
            let q = interrupts(&run.wait().await.unwrap()).remove(0);
            run = pods
                .a()
                .answer(&thread, vec![Answer::approve(q.id)], &Author::user("minsu"))
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), pause.entered())
            .await
            .unwrap();
        let before = pods.call_of(&thread, "ext__echo").await;
        assert_eq!(before.status, ToolCallStatus::Unknown);
        assert!(before.result_seq.is_some());
        pods.take_over().await;
        let result = tokio::time::timeout(Duration::from_secs(5), run.wait())
            .await
            .unwrap()
            .unwrap();
        pause.release();
        assert_eq!(result.outcome, Outcome::Succeeded);
        let after = pods.call_of(&thread, "ext__echo").await;
        assert_eq!(after.tool_call_id, before.tool_call_id);
        assert_eq!(after.result_seq, before.result_seq);
        assert_eq!(after.status, ToolCallStatus::Unknown);
        assert_eq!(after.retries, 0);
        assert_eq!(result_in(&pods.request(2), &after.tool_call_id), UNKNOWN);
        assert_eq!(pods.questions(&thread).await.len(), usize::from(approval));
        assert_eq!(server.count("tools/call"), 1);
        pods.assert_script_used();
    }
}
