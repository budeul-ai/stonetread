//! The skill tools `read_skill` and `read_skill_file` (skills-and-toolsets.md "필요할
//! 때 읽는다"; api.md "스킬"). Only an agent with skills gets them.

use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};
use stonetread_core::{Skill, SkillSnapshot, ToolSpec};

use crate::assemble::CallKind;
use crate::run_loop::{Live, Shared};
use crate::sentences::{STOP_LOOKING, skill_file_not_found, skill_not_found, tool_error};
use crate::tools::Exec;

pub(crate) const READ_SKILL: &str = "read_skill";
pub(crate) const FINGERPRINT_METADATA: &str = "stonetread.skill_fingerprint";

pub(crate) const READ_SKILL_FILE: &str = "read_skill_file";

/// Decide only for a fresh snapshot. A takeover uses the stored tool declarations.
pub(crate) fn read_specs(skills: &[Skill]) -> impl Iterator<Item = ToolSpec> {
    let read = ToolSpec::builder(READ_SKILL).description("Activate a skill for this run. This loads its instructions and file paths and enables its tools on the next step, even if they are absent now.").parameters(json!({
                "type": "object",
                "properties": { "name": { "type": "string", "description": "The skill's name." } },
                "required": ["name"],
                "additionalProperties": false,
            })).build();
    let file = skills.iter().any(Skill::has_files).then(|| {
        ToolSpec::builder(READ_SKILL_FILE).description("Read one file of a skill, by a path read_skill listed.").parameters(json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "The skill's name." },
                    "path": { "type": "string", "description": "The file's path, as read_skill listed it." },
                },
                "required": ["name", "path"],
                "additionalProperties": false,
            })).build()
    });
    std::iter::once(read).chain(file)
}

const CHANGED: &str = "The skill changed since it was selected. Request a new read.";

fn miss(shared: &Mutex<Shared>, first: String) -> String {
    let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
    shared.skill_misses += 1;
    if shared.skill_misses == 1 {
        first
    } else {
        STOP_LOOKING.to_owned()
    }
}

/// Both built-ins share one tool name across skills. Resolve the actual target
/// before a gate, again on a carried call, and just before spawning the read.
pub(crate) struct Target<'a> {
    pub(crate) skill: &'a Skill,
    pub(crate) pinned: &'a SkillSnapshot,
    pub(crate) active: bool,
    path: Option<&'a str>,
}

pub(crate) fn resolve<'a>(live: &'a Live, exec: &'a Exec) -> Result<Target<'a>, String> {
    let name = exec.args["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| tool_error("a skill read needs a non-empty `name`"))?;
    let path = if matches!(exec.kind, CallKind::ReadSkillFile) {
        Some(
            exec.args["path"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| tool_error("read_skill_file needs a non-empty `path`"))?,
        )
    } else {
        None
    };
    // The required fields above are present. Reject any others even when
    // the provider doesn't enforce the published schema.
    if exec
        .args
        .as_object()
        .is_none_or(|args| args.len() != 1 + usize::from(path.is_some()))
    {
        return Err(tool_error("unexpected argument in skill read"));
    }
    let skill = live.agent.skills().iter().find(|s| s.name() == name);
    let pinned = live.snapshot.skills.iter().find(|s| s.name == name);
    let (Some(skill), Some(pinned)) = (skill, pinned) else {
        return Err(not_found(live, name));
    };
    if live.table.skill_blocked(name) {
        return Err(tool_error(CHANGED));
    }
    let active = live.table.skill_active(name, exec.message_seq);
    if let Some(path) = path {
        if pinned.guarded() && !active {
            return Err(tool_error("Call read_skill first to activate this skill."));
        }
        if skill.file(path).is_none() {
            return Err(miss(&live.shared, skill_file_not_found(name, path)));
        }
    }
    Ok(Target {
        skill,
        pinned,
        active,
        path,
    })
}

fn not_found(live: &Live, name: &str) -> String {
    let names: Vec<_> = live
        .snapshot
        .skills
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    miss(&live.shared, skill_not_found(name, &names))
}

/// Clone a single target for the tool task. No loader runs during resolution.
pub(crate) fn read(
    live: &Live,
    exec: &Exec,
) -> impl Future<Output = Result<String, String>> + use<> {
    let target = resolve(live, exec).map(|target| {
        (
            target.skill.clone(),
            target.pinned.clone(),
            target.path.map(str::to_owned),
        )
    });
    let shared = live.shared.clone();
    let names: Vec<_> = live
        .snapshot
        .skills
        .iter()
        .map(|s| s.name.clone())
        .collect();
    async move {
        let (skill, pinned, path) = target?;
        let name = skill.name();
        if let Some(path) = path {
            return skill
                .file(&path)
                .map(|file| file.text.clone())
                .ok_or_else(|| skill_file_not_found(name, &path));
        }
        let content = skill.load().await.map_err(|error| {
            tracing::warn!(skill = name, %error, "a skill could not be loaded");
            let names: Vec<_> = names.iter().map(String::as_str).collect();
            miss(&shared, skill_not_found(name, &names))
        })?;
        let changed = pinned
            .fingerprint
            .as_deref()
            .is_some_and(|fp| fp != content.fingerprint);
        if pinned.guarded() {
            if changed {
                return Err(tool_error(CHANGED));
            }
            if pinned.lazy {
                let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
                let first = shared
                    .skill_versions
                    .entry(name.to_owned())
                    .or_insert_with(|| content.fingerprint.clone());
                if first != &content.fingerprint {
                    return Err(tool_error(CHANGED));
                }
            }
        }
        let mut result = json!({
            "name": name,
            "body": content.body,
            "files": content.files,
            "fingerprint": content.fingerprint,
        });
        if changed {
            result["changed_since_start"] = Value::Bool(true);
            if !pinned.tools.is_empty() || !pinned.toolsets.is_empty() {
                // An unprotected changed read can report its body without activating tools.
                result["error"] = Value::String("This skill changed since the run started; its tool bindings could not be activated.".to_owned());
                return Err(result.to_string());
            }
        }
        Ok(result.to_string())
    }
}
