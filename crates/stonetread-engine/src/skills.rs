//! The skill tools `read_skill` and `read_skill_file` (skills-and-toolsets.md "필요할
//! 때 읽는다"; api.md "스킬"). Only an agent with skills gets them.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use stonetread_core::{Skill, SkillSnapshot, ToolSpec};

use crate::run_loop::Shared;
use crate::sentences::{STOP_LOOKING, skill_file_not_found, skill_not_found};

pub(crate) const READ_SKILL: &str = "read_skill";
pub(crate) const FINGERPRINT_METADATA: &str = "stonetread.skill_fingerprint";

pub(crate) const READ_SKILL_FILE: &str = "read_skill_file";

/// What the model is told about the two tools.
pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::builder(READ_SKILL).description("Read a skill: its instructions, and the paths of its files you can read with read_skill_file.").parameters(json!({
                "type": "object",
                "properties": { "name": { "type": "string", "description": "The skill's name." } },
                "required": ["name"],
            })).build(),
        ToolSpec::builder(READ_SKILL_FILE).description("Read one file of a skill, by a path read_skill listed.").parameters(json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "The skill's name." },
                    "path": { "type": "string", "description": "The file's path, as read_skill listed it." },
                },
                "required": ["name", "path"],
            })).build(),
    ]
}

/// What a skill tool came back with: its result, and whether it found what was asked.
pub(crate) struct Read {
    pub(crate) found: bool,
    pub(crate) content: String,
}

/// What the skill tools read from: the agent's skills, the snapshot's, and the run's misses.
#[derive(Clone)]
pub(crate) struct SkillShelf {
    pub(crate) skills: Vec<Skill>,
    pub(crate) snapshots: Vec<SkillSnapshot>,
    pub(crate) shared: Arc<Mutex<Shared>>,
}

impl SkillShelf {
    fn miss(&self, first: String) -> Read {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        shared.skill_misses += 1;
        let content = if shared.skill_misses == 1 {
            first
        } else {
            STOP_LOOKING.to_owned()
        };
        Read {
            found: false,
            content,
        }
    }

    fn names(&self) -> Vec<&str> {
        self.snapshots
            .iter()
            .map(|snapshot| snapshot.name.as_str())
            .collect()
    }

    fn skill(&self, name: &str) -> Option<&Skill> {
        self.snapshots
            .iter()
            .find(|snapshot| snapshot.name == name)?;
        self.skills.iter().find(|skill| skill.name() == name)
    }

    /// `read_skill({"name"})`.
    pub(crate) async fn read_skill(&self, arguments: &Value) -> Read {
        let name = arguments["name"].as_str().unwrap_or_default();
        let Some(skill) = self.skill(name) else {
            return self.miss(skill_not_found(name, &self.names()));
        };
        match skill.load().await {
            Ok(content) => {
                let mut result = json!({
                    "name": name,
                    "body": content.body,
                    "files": content.files,
                    "fingerprint": content.fingerprint,
                });
                let mut found = true;
                if let Some(pinned) = self.snapshots.iter().find(|snapshot| snapshot.name == name)
                    && pinned
                        .fingerprint
                        .as_deref()
                        .is_some_and(|fp| fp != content.fingerprint)
                {
                    result["changed_since_start"] = Value::Bool(true);
                    if !pinned.tools.is_empty() || !pinned.toolsets.is_empty() {
                        // A failed read cannot become a durable activation on this or a later worker.
                        found = false;
                        result["error"] = Value::String("This skill changed since the run started; its tool bindings could not be activated.".to_owned());
                    }
                }
                Read {
                    found,
                    content: result.to_string(),
                }
            }
            Err(error) => {
                tracing::warn!(skill = name, %error, "a skill could not be loaded");
                self.miss(skill_not_found(name, &self.names()))
            }
        }
    }

    /// `read_skill_file({"name", "path"})`.
    pub(crate) fn read_skill_file(&self, arguments: &Value) -> Read {
        let name = arguments["name"].as_str().unwrap_or_default();
        let path = arguments["path"].as_str().unwrap_or_default();
        let Some(skill) = self.skill(name) else {
            return self.miss(skill_not_found(name, &self.names()));
        };
        match skill.file(path) {
            Some(file) => Read {
                found: true,
                content: file.text.clone(),
            },
            None => self.miss(skill_file_not_found(name, path)),
        }
    }
}
