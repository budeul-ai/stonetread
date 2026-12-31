//! Durable media admission and disclosure boundaries on both stores.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_agui::{
    Frame, RunAgentInput, Translator, decode, frame, read_for_admission, read_tracked,
    run_snapshot, snapshot,
};
use stonetread_core::{
    ContentPart, Error, ErrorCode, EventTranslator, FileRef, Message, Result, RunEvent, RunStatus,
    Subscribe, ThreadInput,
};
use support::{Backend, check, events, subscriptions, to_end, until, watched};

fn input(messages: Value) -> RunAgentInput {
    decode(
        &serde_json::to_vec(&json!({
            "threadId":"t-1", "runId":"req", "protocolVersion":"1.0", "messages":messages
        }))
        .unwrap(),
    )
    .unwrap()
}

fn file(id: &str, revision: u32) -> FileRef {
    FileRef::new(id, revision, "private.pdf", "application/pdf", 123).unwrap()
}

fn resolve(id: &str) -> BoxFuture<'_, Result<FileRef>> {
    Box::pin(async move {
        match id {
            "upload-1" => Ok(file("private-1", 4)),
            "upload-2" => Ok(file("private-2", 2)),
            _ => Err(Error::invalid_argument("access denied")),
        }
    })
}

fn user() -> Value {
    json!({
        "id":"u1","role":"user","content":[
            {"type":"text","text":"before"},
            {"type":"document","source":{"type":"file","value":"upload-1","mimeType":"text/plain"},
             "metadata":{"revision":999,"name":"forged.pdf"}},
            {"type":"text","text":"after"},
            {"type":"document","source":{"type":"file","value":"upload-2"}}
        ]
    })
}

async fn pinned_parts_and_file_only_retries(backend: Backend) {
    let log = backend.log().await;
    let request = input(json!([user(), {
        "id":"u2","role":"user","content":[
            {"type":"document","source":{"type":"file","value":"upload-1"}}
        ]
    }]));
    let (read, submission, delegated) =
        read_tracked(log.store.as_ref(), &log.thread, &request, Some(&resolve))
            .await
            .unwrap();
    assert!(!delegated);
    assert_eq!(submission.user_ids, ["u1", "u2"]);
    assert_eq!(
        read.messages[0].parts,
        [
            ContentPart::Text("before".into()),
            ContentPart::File(file("private-1", 4)),
            ContentPart::Text("after".into()),
            ContentPart::File(file("private-2", 2)),
        ]
    );
    assert_eq!(read.messages[1].content, "");
    assert_eq!(
        read.messages[1].parts,
        [ContentPart::File(file("private-1", 4))]
    );
    let (ordinary, _) =
        read_for_admission(log.store.as_ref(), &log.thread, &request, Some(&resolve))
            .await
            .unwrap();
    assert_eq!(ordinary, read);
    let mut batch = ThreadInput::new(&log.thread)
        .by("user:1")
        .client_tools(read.client_tools)
        .messages(
            read.messages
                .into_iter()
                .map(|message| message.author("user:1")),
        );
    batch.submission = Some(submission);
    let translator = Translator::new();
    let plan = |moment: &stonetread_core::ThreadMoment| translator.news(moment);
    let first = log
        .store
        .record_response(batch.clone(), "agent".into(), "req".into(), &plan)
        .await
        .unwrap();
    let replay = log
        .second
        .record_response(batch.clone(), "agent".into(), "req".into(), &plan)
        .await
        .unwrap();
    assert_eq!(first.input.messages.len(), 2);
    assert_eq!(replay.input.messages, []);
    assert_eq!(first.request_runs, replay.request_runs);
    for change in ["order", "revision", "object", "remove"] {
        let mut changed = batch.clone();
        match change {
            "order" => changed.messages[0].parts.swap(1, 3),
            "revision" => changed.messages[1].parts[0] = ContentPart::File(file("private-1", 5)),
            "object" => changed.messages[1].parts[0] = ContentPart::File(file("new-object", 4)),
            _ => changed.messages[0].parts.clear(),
        }
        let error = log
            .second
            .record_response(changed, "agent".into(), "req".into(), &plan)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{change}");
    }
}

#[tokio::test]
async fn media_must_resolve_without_inline_data_or_remote_fetches() {
    let log = Backend::Memory.log().await;
    for source in [
        json!({"type":"data","value":"private","mimeType":"application/pdf"}),
        json!({"type":"url","value":"https://example.org/?private"}),
        json!({"type":"file","value":"https://example.org/?private"}),
        json!({"type":"file","value":"revoked"}),
    ] {
        let request = input(json!([user(), {
            "id":"u2","role":"user","content":[{"type":"document","source":source}]
        }]));
        let error = read_for_admission(log.store.as_ref(), &log.thread, &request, Some(&resolve))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(!error.message().contains("private"));
    }
}

fn safe_stream(frames: &[Frame]) -> String {
    let sse = frames.iter().map(frame).collect::<String>();
    for private in [
        "private",
        "application/pdf",
        "upload-",
        "forged",
        "signed",
        "base64",
    ] {
        assert!(!sse.contains(private), "{private}");
    }
    sse
}

async fn b43_committed_files_signal_only_the_message_on_reconnect(backend: Backend) {
    let log = backend.log().await;
    let thread = log.thread.validate_conversation().unwrap();
    log.person_message(
        Message::user("question")
            .id("u1")
            .attachment(file("private-1", 4)),
        "user:1",
    )
    .await;
    let mut run = log.start("r1", "agent").await;
    let before = log.head().await;
    let answer = Message::assistant("")
        .id("a1")
        .attachment(file("private-2", 2));
    let signal = RunEvent::Custom {
        name: "stonetread.attachments".into(),
        value: json!({"messageId":"a1"}),
    };
    log.step(&mut run, vec![answer], vec![], &[signal]).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let full = watched(&log).await;
    let sse = safe_stream(&full);
    assert!(sse.contains("hasAttachments"));
    assert_eq!(sse.matches("stonetread.attachments").count(), 1);
    check(&[], &events(&full), false);
    let (_tailer, subscriptions) = subscriptions(&log.second);
    let head = log.head().await;
    let mut resume = subscriptions
        .subscribe(&log.thread, Subscribe::after(before))
        .await
        .unwrap();
    let resumed = until(&mut resume, head).await;
    drop(resume);
    check(&[], &events(&resumed), false);
    assert_eq!(
        safe_stream(&resumed)
            .matches("stonetread.attachments")
            .count(),
        1
    );
    let view = run_snapshot(log.second.as_ref(), thread, &"r1".into())
        .await
        .unwrap();
    assert_eq!(view.text, "");
    assert_eq!(json!(view)["attachmentsMessageId"], "a1");
    assert!(!json!(view).to_string().contains("private"));

    assert_eq!(log.prune().await, head);
    let view = json!(snapshot(log.second.as_ref(), &log.thread).await.unwrap());
    assert!(!view.to_string().contains("private"));
    for message in view["messages"].as_array().unwrap() {
        assert_eq!(message["metadata"]["stonetread"]["hasAttachments"], true);
    }
    let echo = input(json!([view["messages"][0], {"role":"user","id":"next","content":"next"}]));
    let (read, submission, _) =
        read_tracked(log.second.as_ref(), &log.thread, &echo, Some(&resolve))
            .await
            .unwrap();
    assert_eq!(submission.user_ids, ["next"]);
    assert_eq!(read.messages.len(), 1);
    let mut join = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let joined = until(&mut join, head).await;
    assert_eq!(safe_stream(&joined).matches("hasAttachments").count(), 2);
    check(&[], &events(&joined), false);

    // A pruned POST response also restores client history. That history must
    // never reintroduce the original upload handles, media metadata or bytes.
    let history = input(json!([user(), {
        "id":"legacy","role":"tool","toolCallId":"c1","content":[
            {"type":"image","source":{"type":"url","value":"https://example.org/signed"}},
            {"type":"image","source":{"type":"data","value":"base64","mimeType":"image/png"}}
        ]
    }]));
    let mut replay = subscriptions
        .response(thread, "req".into(), vec!["r1".into()], history.messages)
        .unwrap();
    let restored = to_end(&mut replay).await;
    let sse = safe_stream(&restored);
    assert!(sse.contains("beforeafter"));
    assert_eq!(sse.matches("hasAttachments").count(), 2);
}

on_both_stores!(
    pinned_parts_and_file_only_retries,
    b43_committed_files_signal_only_the_message_on_reconnect,
);
