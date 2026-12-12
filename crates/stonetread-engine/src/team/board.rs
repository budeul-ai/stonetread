//! A team's shared work list. The caller commits the whole board under the team revision.
//! Time comes from the store. A lease expires at its deadline without a background sweep.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stonetread_core::{Error, Result, ToolSpec, limits::check_schema_value};

const MAX_ITEMS: usize = 64;
const PAGE_SIZE: usize = 8;
const MAX_DEPENDENCIES: usize = 8;
const DEFAULT_LEASE_SECONDS: i64 = 300;
const MAX_LEASE_SECONDS: i64 = 3_600;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Board {
    items: BTreeMap<String, Work>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Work {
    description: String,
    depends_on: Vec<String>,
    // Never reset, even when the same task returns to the same work.
    generation: u64,
    state: State,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum State {
    Open,
    Claimed { owner: String, expires_at_ms: i64 },
    Completed { owner: String, result: String },
}

impl Work {
    // A fencing token, not an authorization credential. The caller supplies the actor
    // from the run's task binding, never from the tool arguments.
    fn token(&self, id: &str) -> String {
        format!("{id}:{}", self.generation)
    }

    fn active(&self, now_ms: i64) -> Option<(&str, i64)> {
        match &self.state {
            State::Claimed {
                owner,
                expires_at_ms,
            } if now_ms < *expires_at_ms => Some((owner, *expires_at_ms)),
            _ => None,
        }
    }

    fn ready(&self, board: &Board) -> bool {
        self.depends_on.iter().all(|id| {
            board
                .items
                .get(id)
                .is_some_and(|item| matches!(item.state, State::Completed { .. }))
        })
    }

    fn view(&self, id: &str, actor: &str, board: &Board, now_ms: i64) -> Value {
        let mut entry = json!({
            "id": id,
            "description": self.description,
            "depends_on": self.depends_on,
        });
        if let State::Completed { owner, result } = &self.state {
            entry["status"] = json!("completed");
            entry["owner"] = json!(owner);
            entry["result"] = json!(result);
        } else if let Some((owner, expires)) = self.active(now_ms) {
            entry["status"] = json!("claimed");
            entry["owner"] = json!(owner);
            entry["expires_at_ms"] = json!(expires);
            if owner == actor {
                entry["lease_token"] = json!(self.token(id));
            }
        } else {
            entry["status"] = json!(if self.ready(board) {
                "ready"
            } else {
                "blocked"
            });
        }
        entry
    }
}

impl Board {
    pub(super) fn execute(
        &mut self,
        actor: &str,
        name: &str,
        args: &Value,
        now_ms: i64,
    ) -> Result<Value> {
        let spec = specs()
            .into_iter()
            .find(|tool| tool.name == name)
            .ok_or_else(|| Error::invalid_argument("unknown shared work tool"))?;
        check_schema_value(&spec.parameters, args)?;
        if actor.trim().is_empty() {
            return Err(Error::invalid_argument("work needs an assigned task"));
        }
        if name == "list_work" {
            let page = |key: &str, default| -> Result<usize> {
                match args.get(key) {
                    None => Ok(default),
                    Some(value) => value
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| {
                            Error::invalid_argument("page values must be whole numbers")
                        }),
                }
            };
            let offset = page("offset", 0)?;
            let limit = page("limit", PAGE_SIZE)?;
            let mut selected = self
                .items
                .iter()
                .filter(|(id, _)| args["id"].as_str().is_none_or(|selected| selected == *id))
                .skip(offset);
            let items: Vec<_> = selected
                .by_ref()
                .take(limit)
                .map(|(id, item)| item.view(id, actor, self, now_ms))
                .collect();
            let next = selected.next().map(|_| offset + limit);
            return Ok(json!({"items": items, "next_offset": next}));
        }

        let id = text(args, "id")?;
        if name == "create_work" {
            self.create(id, args)?;
        } else {
            let item = self
                .items
                .get(id)
                .ok_or_else(|| Error::invalid_argument("unknown work id"))?;
            if name == "claim_work" && !item.ready(self) {
                return Err(Error::invalid_argument("work has incomplete dependencies"));
            }
            let item = self
                .items
                .get_mut(id)
                .ok_or_else(|| Error::internal("work disappeared during a transition"))?;
            match name {
                "claim_work" => item.claim(actor, args, now_ms)?,
                "release_work" | "complete_work" => {
                    item.finish(actor, id, args, name == "complete_work", now_ms)?;
                }
                _ => return Err(Error::invalid_argument("unknown shared work tool")),
            }
        }
        Ok(self.items[id].view(id, actor, self, now_ms))
    }

    fn create(&mut self, id: &str, args: &Value) -> Result<()> {
        let description = text(args, "description")?;
        let mut depends_on: Vec<String> = args["depends_on"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        depends_on.sort();
        // Dependencies are immutable and must already exist, so cycles cannot form.
        if depends_on
            .iter()
            .any(|other| other == id || !self.items.contains_key(other))
        {
            return Err(Error::invalid_argument(
                "dependencies must name other existing work",
            ));
        }
        if let Some(existing) = self.items.get(id) {
            if existing.description == description && existing.depends_on == depends_on {
                return Ok(());
            }
            return Err(Error::invalid_argument(
                "work id already has a different definition",
            ));
        }
        if self.items.len() >= MAX_ITEMS {
            return Err(Error::invalid_argument("the shared work list is full"));
        }
        self.items.insert(
            id.to_owned(),
            Work {
                description: description.to_owned(),
                depends_on,
                generation: 0,
                state: State::Open,
            },
        );
        Ok(())
    }
}

impl Work {
    fn claim(&mut self, actor: &str, args: &Value, now_ms: i64) -> Result<()> {
        if matches!(self.state, State::Completed { .. }) {
            return Err(Error::invalid_argument("work is already complete"));
        }
        if let Some((owner, _)) = self.active(now_ms) {
            if owner != actor {
                return Err(Error::invalid_argument("another task holds this work"));
            }
            // Replaying a successful claim returns the same token and deadline.
            return Ok(());
        }
        let seconds = match args.get("lease_seconds") {
            None => DEFAULT_LEASE_SECONDS,
            Some(value) => value
                .as_i64()
                .ok_or_else(|| Error::invalid_argument("lease_seconds must be a whole number"))?,
        };
        let expires_at_ms = now_ms
            .checked_add(seconds * 1_000)
            .ok_or_else(|| Error::invalid_argument("work deadline out of range"))?;
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| Error::invalid_argument("work lease counter exhausted"))?;
        self.state = State::Claimed {
            owner: actor.to_owned(),
            expires_at_ms,
        };
        Ok(())
    }

    fn finish(
        &mut self,
        actor: &str,
        id: &str,
        args: &Value,
        complete: bool,
        now_ms: i64,
    ) -> Result<()> {
        if text(args, "lease_token")? != self.token(id) {
            return Err(Error::invalid_argument("stale work lease"));
        }
        if complete
            && let State::Completed { owner, result } = &self.state
            && owner == actor
            && result == text(args, "result")?
        {
            return Ok(());
        }
        if self.active(now_ms).is_none_or(|(owner, _)| owner != actor) {
            return Err(Error::invalid_argument(
                "the task does not own a live lease",
            ));
        }
        self.state = if complete {
            State::Completed {
                owner: actor.to_owned(),
                result: text(args, "result")?.to_owned(),
            }
        } else {
            State::Open
        };
        Ok(())
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::invalid_argument(format!("{key} must not be blank")))
}

pub(super) fn specs() -> Vec<ToolSpec> {
    let id = json!({"type":"string","pattern":"^[a-zA-Z0-9_-]+$","minLength":1,"maxLength":48});
    let token = json!({"type":"string","minLength":1,"maxLength":70});
    let spec = |name: &str, description: &str, properties: Value, required: &[&str]| {
        ToolSpec::builder(name)
            .description(description)
            .parameters(json!({
                "type":"object","properties":properties,
                "required":required,"additionalProperties":false
            }))
            .build()
    };
    vec![
        spec(
            "create_work",
            "Add work using a stable ID. Dependencies must already exist. The team can see descriptions and results.",
            json!({
                "id":id, "description":{"type":"string","minLength":1,"maxLength":1024},
                "depends_on":{"type":"array","items":id,"uniqueItems":true,"maxItems":MAX_DEPENDENCIES}
            }),
            &["id", "description"],
        ),
        spec(
            "list_work",
            "List team work by ID. To read the next page, pass next_offset as offset. Only ready items can be claimed.",
            json!({
                "id":id,
                "offset":{"type":"integer","minimum":0,"maximum":MAX_ITEMS},
                "limit":{"type":"integer","minimum":1,"maximum":PAGE_SIZE}
            }),
            &[],
        ),
        spec(
            "claim_work",
            "Claim ready work exclusively. Save the lease_token to release or complete it before expires_at_ms.",
            json!({"id":id,"lease_seconds":{"type":"integer","minimum":1,"maximum":MAX_LEASE_SECONDS,"default":DEFAULT_LEASE_SECONDS}}),
            &["id"],
        ),
        spec(
            "release_work",
            "Return work to the team using the current lease token.",
            json!({"id":id,"lease_token":token}),
            &["id", "lease_token"],
        ),
        spec(
            "complete_work",
            "Publish the result of your claimed work and unblock dependent items.",
            json!({"id":id,"lease_token":token,"result":{"type":"string","minLength":1,"maxLength":2048}}),
            &["id", "lease_token", "result"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(board: &mut Board, id: &str, deps: &[&str]) -> Result<Value> {
        board.execute(
            "root",
            "create_work",
            &json!({"id":id,"description":"Read the report.","depends_on":deps}),
            0,
        )
    }

    #[test]
    fn only_the_live_owner_can_finish_even_after_a_reload() -> Result<()> {
        let mut board = Board::default();
        create(&mut board, "read", &[])?;
        let claim = json!({"id":"read","lease_seconds":1});
        let first = board.execute("one", "claim_work", &claim, 100)?;
        assert_eq!(first["expires_at_ms"], 1_100);
        let mut board: Board = serde_json::from_value(serde_json::to_value(board).expect("encode"))
            .expect("reload a persisted board");
        assert_eq!(first, board.execute("one", "claim_work", &claim, 150)?);
        assert!(board.execute("two", "claim_work", &claim, 1_099).is_err());
        let listed = board.execute("two", "list_work", &json!({}), 300)?;
        assert!(listed["items"][0].get("lease_token").is_none());
        let old = json!({"id":"read","lease_token":first["lease_token"],"result":"Too late."});
        assert!(board.execute("two", "complete_work", &old, 900).is_err());
        assert!(board.execute("one", "complete_work", &old, 1_100).is_err());
        let listed = board.execute("two", "list_work", &json!({}), 1_100)?;
        assert_eq!(listed["items"][0]["status"], "ready");
        let second = board.execute("two", "claim_work", &claim, 1_100)?;
        assert_ne!(first["lease_token"], second["lease_token"]);
        assert!(board.execute("one", "complete_work", &old, 1_101).is_err());
        let release = json!({"id":"read","lease_token":second["lease_token"]});
        assert!(
            board
                .execute("one", "release_work", &release, 1_102)
                .is_err()
        );
        assert_eq!(
            board.execute("two", "release_work", &release, 1_102)?["status"],
            "ready"
        );
        let third = board.execute("two", "claim_work", &claim, 1_103)?;
        assert_ne!(second["lease_token"], third["lease_token"]);
        assert!(
            board
                .execute("two", "release_work", &release, 1_104)
                .is_err()
        );
        let done = json!({"id":"read","lease_token":third["lease_token"],"result":"Read."});
        let completed = board.execute("two", "complete_work", &done, 1_104)?;
        assert_eq!(completed["status"], "completed");
        assert_eq!(
            completed,
            board.execute("two", "complete_work", &done, 1_105)?
        );
        assert!(board.execute("one", "claim_work", &claim, 3_000).is_err());
        Ok(())
    }

    #[test]
    fn dependencies_are_immutable_and_require_every_result() -> Result<()> {
        let mut board = Board::default();
        assert!(create(&mut board, "summary", &["mail"]).is_err());
        assert!(create(&mut board, "mail", &["mail"]).is_err());
        let mail = create(&mut board, "mail", &[])?;
        assert_eq!(mail, create(&mut board, "mail", &[])?);
        create(&mut board, "chat", &[])?;
        assert!(create(&mut board, "summary", &["mail", "mail"]).is_err());
        assert_eq!(
            create(&mut board, "summary", &["chat", "mail"])?["status"],
            "blocked"
        );
        assert!(create(&mut board, "mail", &["summary"]).is_err());
        let summary = json!({"id":"summary"});
        for id in ["mail", "chat"] {
            assert!(board.execute("writer", "claim_work", &summary, 0).is_err());
            let claim = board.execute(id, "claim_work", &json!({"id":id}), 0)?;
            let done = json!({"id":id,"lease_token":claim["lease_token"],"result":"ok"});
            board.execute(id, "complete_work", &done, 1)?;
        }
        let claimed = board.execute("writer", "claim_work", &summary, 2)?;
        assert_eq!(claimed["owner"], "writer");
        assert_eq!(claimed["expires_at_ms"], 300_002);
        Ok(())
    }

    #[test]
    fn invalid_requests_and_limits_do_not_consume_work_or_leases() -> Result<()> {
        let mut board = Board::default();
        assert!(create(&mut board, " ", &[]).is_err());
        for i in 0..MAX_ITEMS {
            create(&mut board, &format!("item{i}"), &[])?;
        }
        let page = board.execute("one", "list_work", &json!({}), 0)?;
        assert_eq!(page["items"].as_array().expect("page").len(), PAGE_SIZE);
        assert_eq!(page["next_offset"], PAGE_SIZE);
        let end = board.execute("one", "list_work", &json!({"offset":MAX_ITEMS-1}), 0)?;
        assert_eq!(end["items"].as_array().expect("last page").len(), 1);
        assert!(end["next_offset"].is_null());
        assert!(create(&mut board, "extra", &[]).is_err());
        assert!(create(&mut board, "item0", &[]).is_ok());
        for args in [
            json!({"id":"item0","owner":"other"}),
            json!({"id":"item0","lease_seconds":0}),
            json!({"id":"item0","lease_seconds":3601}),
        ] {
            assert!(board.execute("one", "claim_work", &args, 0).is_err());
        }
        let args = json!({"id":"item0"});
        assert!(board.execute("one", "claim_work", &args, i64::MAX).is_err());
        let claimed = board.execute("two", "claim_work", &args, 1)?;
        let invalid = json!({"id":"item0","lease_token":claimed["lease_token"],"result":"   "});
        assert!(board.execute("two", "complete_work", &invalid, 2).is_err());
        assert_eq!(claimed, board.execute("two", "claim_work", &args, 3)?);
        Ok(())
    }
}
