//! File inputs and pending tool results stay pinned only for the active request.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use stonetread_core::{
    Answer, Compaction, CompactionOutput, ContentPart, ContextPolicy, DataMap, FileRef, ModelSpec,
    Outcome, Result, Tool, ToolOutput,
    files::{FileContext, FileStore},
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider, ScriptedRequest};
use support::policies::{Compacts, FakeCompaction};
use support::*;

fn file(name: &str) -> FileRef {
    FileRef::new(name, 2, format!("{name}.png"), "image/png", 1).unwrap()
}

struct Files;
impl FileStore for Files {
    fn authorize<'a>(&'a self, _: &'a FileContext, _: &'a FileRef) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn read<'a>(&'a self, _: &'a FileContext, _: &'a FileRef) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async { Ok(vec![1]) })
    }
}

fn input_files(request: &ScriptedRequest) -> Vec<&FileRef> {
    request
        .parts
        .values()
        .flatten()
        .filter_map(ContentPart::as_file)
        .collect()
}

fn parts(model: &ScriptedProvider, policy: Compaction, tools: Vec<Tool>) -> Parts {
    let mut builder = agent("a").context_policy(ContextPolicy::new().compaction(policy));
    for tool in tools {
        builder = builder.tool(tool);
    }
    Parts::new(model)
        .agent(builder.build().unwrap())
        .data(DataMap::new().with(Arc::new(Files) as Arc<dyn FileStore>))
}

fn auto() -> Compaction {
    Compaction::auto()
        .keep_recent(0)
        .summary_model("scripted:summary")
}

fn at(through: u64) -> Compacts {
    Compacts::At(CompactionOutput::new(through, "summary"))
}

fn no_refs(custom: &FakeCompaction) {
    for input in custom.inputs() {
        assert!(
            input
                .messages
                .iter()
                .all(|row| { row.attachments().next().is_none() && row.deliverables.is_empty() })
        );
    }
}

both!(file_questions_leave_the_old_prefix_compactable);
async fn file_questions_leave_the_old_prefix_compactable(backend: Backend) {
    let custom = FakeCompaction::new([at(7), at(8)]);
    for policy in [auto(), Compaction::custom("trim", custom.clone())] {
        let automatic = matches!(policy, Compaction::Auto { .. });
        let model = ScriptedProvider::new()
            .spec(ModelSpec::new().context_window(50))
            .then_text("read")
            .then_text("next");
        if automatic {
            model.queue_for("summary", Reply::text("old"));
            model.queue_for("summary", Reply::text("later"));
        }
        let Some(h) = Harness::agents_on(backend, 1, parts(&model, policy, vec![])).await else {
            return;
        };
        let t = thread("pinned");
        thread_of(&h, &t, 4).await;
        let first = ran(
            &h,
            ask(&t, "a")
                .requested_by(person("minsu"))
                .message(said("minsu", "first").attachment(file("left")))
                .message(said("minsu", "").attachment(file("right")))
                .message(said("minsu", "compare")),
        )
        .await;
        assert_eq!(first.outcome, Outcome::Succeeded);
        let through = h
            .base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .map(|c| c.through_seq);
        assert_eq!(through, automatic.then_some(4));
        let requests = model.requests();
        assert_eq!(
            input_files(requests.last().unwrap()),
            [&file("left"), &file("right")]
        );
        if automatic {
            assert!(requests[0].parts.is_empty());
            assert!(!mentions(&requests[0], "first"));
        }
        let next = ran(&h, ask(&t, "a").message(said("minsu", "new topic"))).await;
        assert_eq!(next.text(), "next");
        let saved = h
            .base
            .latest_compaction(&t, &"a".into())
            .await
            .unwrap()
            .unwrap();
        assert!(saved.through_seq >= 8);
        assert!(
            model.requests()[requests.len()..]
                .iter()
                .all(|r| r.parts.is_empty())
        );
    }
    assert_eq!(custom.inputs().len(), 2);
    no_refs(&custom);
}

both!(an_approved_file_result_protects_the_entire_tool_block);
async fn an_approved_file_result_protects_the_entire_tool_block(backend: Backend) {
    let custom = FakeCompaction::new([Compacts::Not, at(5), at(6)]);
    for policy in [auto(), Compaction::custom("trim", custom.clone())] {
        let model = ScriptedProvider::new()
            .spec(ModelSpec::new().context_window(50))
            .then_call("plot", json!({}))
            .then_text("ready")
            .then_text("next");
        if matches!(policy, Compaction::Auto { .. }) {
            model.queue_for("summary", Reply::text("later"));
        }
        let tool = Tool::builder("plot")
            .description("Create a chart")
            .function(|_, _| async {
                Ok(ToolOutput::new("plotted")
                    .attachment(file("report"))
                    .model_file(file("preview")))
            })
            .approval();
        let Some(h) = Harness::agents_on(backend, 1, parts(&model, policy, vec![tool])).await
        else {
            return;
        };
        let t = thread("tool");
        thread_of(&h, &t, 3).await;
        let owner = person("minsu");
        let first = ran(&h, ask(&t, "a").requested_by(&owner)).await;
        let question = interrupts(&first).remove(0);
        let result = h
            .a()
            .engine
            .answer(&t, vec![Answer::approve(question.id)], &owner)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.outcome, Outcome::Succeeded);
        assert!(result.attachments().eq([&file("report")]));
        assert_eq!(input_files(&model.requests()[1]), [&file("preview")]);
        assert!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .is_none()
        );
        let later = ran(
            &h,
            ask(&t, "a")
                .requested_by(&owner)
                .message(said("minsu", "again")),
        )
        .await;
        assert_eq!(later.text(), "next");
        assert!(later.attachments().next().is_none());
        assert!(model.requests()[2..].iter().all(|r| r.parts.is_empty()));
        assert!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .unwrap()
                .through_seq
                >= 6
        );
    }
    assert_eq!(custom.inputs().len(), 3);
    no_refs(&custom);
}

both!(a_queued_request_restores_only_its_selected_inputs_from_under_a_summary);
async fn a_queued_request_restores_only_its_selected_inputs_from_under_a_summary(backend: Backend) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "blocker",
            [Reply::text("finished").pause_after(0, pause.clone())],
        )
        .then_text("another turn")
        .then_text("files read");
    let custom = FakeCompaction::new([at(4), Compacts::Not]);
    let configured = parts(&model, Compaction::custom("trim", custom.clone()), vec![])
        .agent(agent_own("blocker").build().unwrap());
    let Some(h) = Harness::agents_on(backend, 1, configured).await else {
        return;
    };
    let t = thread("queued");
    let blocker = h.a().engine.run(ask(&t, "blocker")).await.unwrap();
    pause.entered().await;
    let other = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .requested_by(person("kim"))
                .message(said("kim", "other")),
        )
        .await
        .unwrap();
    let selected = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .requested_by(person("minsu"))
                .message(said("minsu", "left question").attachment(file("left")))
                .message(said("minsu", "right question").attachment(file("right")))
                .message(said("minsu", "latest text")),
        )
        .await
        .unwrap();
    pause.release();
    blocker.wait().await.unwrap();
    assert_eq!(other.wait().await.unwrap().text(), "another turn");
    let answer = selected.wait().await.unwrap();
    assert_eq!(answer.outcome, Outcome::Succeeded);
    let requests = model.requests();
    assert!(requests[1].parts.is_empty());
    assert_eq!(input_files(&requests[2]), [&file("left"), &file("right")]);
    assert!(!mentions(&requests[2], "[user:kim] other"));
    assert!(mentions(&requests[2], "latest text"));
    assert_eq!(custom.inputs()[1].previous_through_seq, 4);
    no_refs(&custom);
}
