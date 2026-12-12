//! The test translator: one draft per event, the event's serde form with the
//! scope's author, `State` written as a patch of the top-level keys that changed, and news as a
//! `CUSTOM` inside the running run or a wrapping run.

use std::sync::Mutex;

use serde_json::{Map, Value, json};
use stonetread_core::{
    EventDraft, EventTranslator, JsonObject, MessageId, ReadBackBase, RunEvent, RunScope,
    StoredEvent, ThreadMoment, ThreadNews,
};

#[derive(Default)]
pub struct TestTranslator {
    bases: Mutex<Vec<ReadBackBase>>,
    /// Every `State` event's value and the value before it, in the order translated.
    states: Mutex<Vec<(Value, Option<Value>)>>,
}

impl TestTranslator {
    /// Every base `read_back` was given, in order.
    pub fn bases(&self) -> Vec<ReadBackBase> {
        self.bases.lock().unwrap().clone()
    }

    /// Every `State` event translated: (state, previous).
    pub fn states(&self) -> Vec<(Value, Option<Value>)> {
        self.states.lock().unwrap().clone()
    }
}

fn draft(event_type: &str, payload: Value) -> EventDraft {
    EventDraft::new(event_type, payload)
}

impl EventTranslator for TestTranslator {
    fn run_event(&self, scope: &RunScope<'_>, event: &RunEvent) -> Vec<EventDraft> {
        let author = json!({ "id": scope.author.id(), "name": scope.author.display_name() });
        let mut payload = serde_json::to_value(event).unwrap();
        let mut event_type = payload["type"].as_str().unwrap().to_uppercase();
        if let RunEvent::State { state, previous } = event {
            self.states
                .lock()
                .unwrap()
                .push((state.clone(), previous.clone()));
            let mut patch = Map::new();
            match (state, previous) {
                (Value::Object(now), Some(Value::Object(before))) => {
                    for (key, value) in now {
                        if before.get(key) != Some(value) {
                            patch.insert(key.clone(), value.clone());
                        }
                    }
                }
                (Value::Object(now), _) => patch.clone_from(now),
                _ => {}
            }
            "STATE_PATCH".clone_into(&mut event_type);
            payload = json!({ "type": "state_patch", "patch": patch });
        }
        payload["author"] = author;
        vec![draft(&event_type, payload)]
    }

    fn news(&self, at: &ThreadMoment) -> Vec<EventDraft> {
        let items: Vec<Value> = at.news.iter().map(describe).collect();
        if let Some(run) = &at.running_run {
            items
                .into_iter()
                .map(|mut item| {
                    item["type"] = json!("custom");
                    item["name"] = json!("test.news");
                    item["run"] = json!(run);
                    draft("CUSTOM", item)
                })
                .collect()
        } else {
            let interrupts: Vec<Value> = at
                .open_interrupts
                .iter()
                .map(|interrupt| json!(interrupt.id))
                .collect();
            vec![
                draft(
                    "RUN_STARTED",
                    json!({ "type": "run_started", "wrap": true, "news": items }),
                ),
                draft(
                    "RUN_FINISHED",
                    json!({ "type": "run_finished", "wrap": true, "interrupts": interrupts }),
                ),
            ]
        }
    }

    fn read_back(&self, events: &[StoredEvent], base: &ReadBackBase) -> Vec<RunEvent> {
        self.bases.lock().unwrap().push(base.clone());
        let mut state = base.state.clone();
        let mut activities: Vec<(MessageId, JsonObject)> = base.activities.clone();
        let mut out = Vec::new();
        for event in events {
            match event.event_type.as_str() {
                "STATE_PATCH" => {
                    let previous = state.clone();
                    let mut now = match &state {
                        Some(Value::Object(object)) => object.clone(),
                        _ => Map::new(),
                    };
                    if let Some(Value::Object(patch)) = event.payload.get("patch") {
                        for (key, value) in patch {
                            now.insert(key.clone(), value.clone());
                        }
                    }
                    state = Some(Value::Object(now));
                    out.push(RunEvent::State {
                        state: state.clone().unwrap(),
                        previous,
                    });
                }
                "ACTIVITY_PATCH" => {
                    let message: MessageId =
                        serde_json::from_value(event.payload["message"].clone()).unwrap();
                    let kind = event.payload["kind"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let index =
                        if let Some(index) = activities.iter().position(|(id, _)| id == &message) {
                            index
                        } else {
                            activities.push((message.clone(), Map::new()));
                            activities.len() - 1
                        };
                    for op in event.payload["patch"].as_array().into_iter().flatten() {
                        let path = op["path"].as_str().unwrap_or_default();
                        let key = path.trim_start_matches('/').to_owned();
                        if matches!(op["op"].as_str(), Some("add" | "replace")) {
                            activities[index].1.insert(key, op["value"].clone());
                        }
                    }
                    out.push(RunEvent::Activity {
                        message,
                        kind,
                        content: activities[index].1.clone(),
                    });
                }
                _ => {
                    let mut payload = event.payload.clone();
                    if let Some(object) = payload.as_object_mut() {
                        object.remove("author");
                    }
                    if let Ok(event) = serde_json::from_value::<RunEvent>(payload) {
                        if let RunEvent::Activity {
                            message, content, ..
                        } = &event
                        {
                            match activities.iter_mut().find(|(id, _)| id == message) {
                                Some(entry) => entry.1.clone_from(content),
                                None => activities.push((message.clone(), content.clone())),
                            }
                        }
                        out.push(event);
                    }
                }
            }
        }
        out
    }
}

fn describe(news: &ThreadNews) -> Value {
    match news {
        ThreadNews::TaskChanged {
            id,
            root_id,
            status,
            agent,
        } => json!({
            "kind": "task_changed",
            "id": id,
            "root_id": root_id,
            "agent": agent,
            "status": status,
        }),
        ThreadNews::Messages { messages } => json!({
            "kind": "messages",
            "messages": messages.iter().map(|m| json!(m.message.id)).collect::<Vec<_>>(),
        }),
        ThreadNews::Answered {
            question,
            answer_message,
        } => json!({
            "kind": "answered",
            "question": question.id,
            "message": answer_message.as_ref().map(|m| json!(m.message.id)),
        }),
        ThreadNews::ClientToolResult { call, .. } => json!({
            "kind": "client_tool_result",
            "call": call,
        }),
        ThreadNews::Closed { question, status } => json!({
            "kind": "closed",
            "question": question.id,
            "status": status,
        }),
    }
}
