//! Putting the agent together for a run (brief 2.3): the resolver or the fixed agent, the model,
//! the context sources with the built-in `RecentRuns`, skills, toolset listings, name conflicts,
//! the agent snapshot; and, at a takeover with a snapshot, the tools' code only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use sha2::{Digest, Sha256};
use stonetread_core::{
    Agent, AgentSnapshot, Author, BuiltinContextSource, Compaction, ContextPolicy, ContextSource,
    Error, ErrorCode, Instruction, Message, MessageQuery, ModelCallPurpose, RESERVED_TOOL_NAMES,
    Role, RunRef, RunStart, RunSummaryQuery, RunsOn, SkillSnapshot, SummaryPolicy, Tool, ToolSpec,
    Toolset, ToolsetSnapshot, ToolsetTool,
};

use crate::body::{OwnedRun, Ownership};
use crate::run_loop::{
    ActivitySoFar, CompactionMode, Exit, Live, LoopParts, Shared, SummaryMode, hooked, read,
};
use crate::sentences::recent_run;
use crate::skills;

/// What a tool name stands for in this run (brief 2.6).
#[derive(Clone)]
pub(crate) enum CallKind {
    Server(Tool),
    Toolset {
        toolset: Arc<dyn Toolset>,
        tool: ToolsetTool,
    },
    Client,
    AskUser {
        wait: Option<bool>,
    },
    ReadSkill,
    ReadSkillFile,
    Missing,
}

impl CallKind {
    /// May be run again once on its own when its result is unknown (7A.30).
    pub(crate) fn is_idempotent(&self) -> bool {
        match self {
            Self::Server(tool) => tool.is_idempotent(),
            Self::Toolset { tool, .. } => tool.is_idempotent(),
            Self::AskUser { .. } | Self::ReadSkill | Self::ReadSkillFile => true,
            Self::Client | Self::Missing => false,
        }
    }
}

/// Name -> what it is, the tools offered, and the approval line (brief 2.4 rules 10 and 11).
pub(crate) struct ToolTable {
    kinds: HashMap<String, CallKind>,
    offered: Vec<ToolSpec>,
    runs_on: HashMap<String, (RunsOn, Option<String>)>,
    approval_line: bool,
    /// The agent's toolsets by name, for calling and gating.
    toolsets: HashMap<String, Arc<dyn Toolset>>,
    /// This run's listing of each toolset, from the snapshot.
    listings: HashMap<String, ToolsetSnapshot>,
}

impl ToolTable {
    pub(crate) fn kind(&self, name: &str) -> CallKind {
        self.kinds.get(name).cloned().unwrap_or(CallKind::Missing)
    }

    pub(crate) fn offered(&self) -> &[ToolSpec] {
        &self.offered
    }

    pub(crate) fn approval_line(&self) -> bool {
        self.approval_line
    }

    /// Where a call of `name` runs (brief 2.2.1 "`runs_on`").
    pub(crate) fn runs_on(&self, name: &str) -> (RunsOn, Option<String>) {
        self.runs_on
            .get(name)
            .cloned()
            .unwrap_or((RunsOn::Server, None))
    }

    pub(crate) fn toolset(&self, name: &str) -> Option<&Arc<dyn Toolset>> {
        self.toolsets.get(name)
    }

    pub(crate) fn listing(&self, name: &str) -> Option<&ToolsetSnapshot> {
        self.listings.get(name)
    }
}

fn conflict(message: String) -> Exit {
    Exit::Failed(Error::new(ErrorCode::ToolNameConflict, message))
}

/// The table of a snapshot, with the code of `agent` (brief 2.3 step 8; at a takeover, "not
/// attached" for what the agent no longer has). The client tools are the snapshot's, resolved
/// at the run's start (step 7b).
pub(crate) fn build_table(
    agent: &Agent,
    snapshot: &AgentSnapshot,
    app_gate: bool,
) -> Result<ToolTable, Exit> {
    let client_tools = &snapshot.client_tools;
    let mut kinds: HashMap<String, CallKind> = HashMap::new();
    let mut runs_on = HashMap::new();
    let has_skills = !snapshot.skills.is_empty();
    let code: HashMap<&str, &Tool> = agent
        .tools()
        .iter()
        .map(|tool| (tool.name(), tool))
        .collect();
    for spec in &snapshot.tools {
        let kind = match spec.name.as_str() {
            skills::READ_SKILL if has_skills => CallKind::ReadSkill,
            skills::READ_SKILL_FILE if has_skills => CallKind::ReadSkillFile,
            name => match code.get(name) {
                Some(tool) => match tool.ask_user_wait() {
                    Some(wait) => CallKind::AskUser { wait },
                    None => CallKind::Server((*tool).clone()),
                },
                None => CallKind::Missing,
            },
        };
        kinds.insert(spec.name.clone(), kind);
    }
    let mut offered = snapshot.tools.clone();
    let toolsets: HashMap<String, Arc<dyn Toolset>> = agent
        .toolsets()
        .iter()
        .map(|toolset| (toolset.name().to_owned(), toolset.clone()))
        .collect();
    let client_names: HashSet<&str> = client_tools.iter().map(|spec| spec.name.as_str()).collect();
    let mut listings = HashMap::new();
    for listing in &snapshot.toolsets {
        for tool in &listing.tools {
            let full = format!("{}__{}", listing.name, tool.name());
            if RESERVED_TOOL_NAMES.contains(&tool.name()) {
                return Err(conflict(format!(
                    "the toolset `{}` has a tool named `{}`, a name kept for skills",
                    listing.name,
                    tool.name()
                )));
            }
            if kinds.contains_key(&full) || client_names.contains(full.as_str()) {
                return Err(conflict(format!(
                    "the toolset tool `{full}` has the name of another tool"
                )));
            }
            let kind = match toolsets.get(&listing.name) {
                Some(toolset) => CallKind::Toolset {
                    toolset: toolset.clone(),
                    tool: tool.clone(),
                },
                None => CallKind::Missing,
            };
            kinds.insert(full.clone(), kind);
            runs_on.insert(full.clone(), (RunsOn::Toolset, Some(listing.name.clone())));
            offered.push(
                ToolSpec::builder(full)
                    .description(tool.description())
                    .parameters(tool.input_schema().clone())
                    .build(),
            );
        }
        listings.insert(listing.name.clone(), listing.clone());
    }
    for spec in client_tools {
        if RESERVED_TOOL_NAMES.contains(&spec.name.as_str()) {
            return Err(conflict(format!(
                "a client tool is named `{}`, a name kept for skills",
                spec.name
            )));
        }
        // runtime.md "클라이언트 도구": a server tool of the same name is used.
        if spec.name == "ask_user" || kinds.contains_key(&spec.name) {
            continue;
        }
        kinds.insert(spec.name.clone(), CallKind::Client);
        runs_on.insert(spec.name.clone(), (RunsOn::Client, None));
        offered.push(spec.clone());
    }
    let server_tools: Vec<&Tool> = kinds
        .values()
        .filter_map(|kind| match kind {
            CallKind::Server(tool) => Some(tool),
            _ => None,
        })
        .collect();
    let toolset_tools = snapshot
        .toolsets
        .iter()
        .any(|listing| !listing.tools.is_empty());
    // 7A.20: some tool can ask.
    let approval_line = server_tools.iter().any(|tool| tool.has_gate())
        || toolset_tools
        || (app_gate && !server_tools.is_empty());
    Ok(ToolTable {
        kinds,
        offered,
        runs_on,
        approval_line,
        toolsets,
        listings,
    })
}

/// The agent for this run: the fixed one with its key, else the resolver's (7A.1, 7A.2).
async fn resolve(parts: &LoopParts, start: &RunStart) -> Result<Agent, Exit> {
    let key = start.agent();
    if let Some(agent) = parts.agents.get(key) {
        return Ok(agent.clone());
    }
    let Some(resolver) = &parts.resolver else {
        return Err(Exit::Failed(Error::new(
            ErrorCode::AgentNotFound,
            format!("no agent `{key}` was found"),
        )));
    };
    match AssertUnwindSafe(resolver.resolve(start))
        .catch_unwind()
        .await
    {
        Ok(Ok(agent)) => Ok(agent),
        Ok(Err(error)) if error.is_not_found() => Err(Exit::Failed(Error::new(
            ErrorCode::AgentNotFound,
            error.message(),
        ))),
        Ok(Err(error)) => Err(Exit::Failed(Error::agent_setup_failed(
            key,
            error.message(),
        ))),
        Err(_) => Err(Exit::Failed(Error::agent_setup_failed(
            key,
            "the resolver panicked",
        ))),
    }
}

/// The name a resolved model is stored under: `provider:model`, which the registry resolves
/// back to the same provider and model at a takeover.
fn stored_model(model: &stonetread_core::ResolvedModel) -> String {
    format!("{}:{}", model.provider.name(), model.model)
}

/// What the store must be able to hold of the snapshot (2.12, 7A.85, 7A.86): its canonical model
/// name and the snapshot as JSON.
fn check_snapshot(snapshot: &AgentSnapshot) -> Result<(), Exit> {
    if let Err(error) = stonetread_core::limits::check_model_name(&snapshot.model) {
        return Err(setup_failed(format!(
            "the model `{}` cannot be stored: {error}",
            snapshot.model
        )));
    }
    let as_json = serde_json::to_value(snapshot)
        .map_err(|error| setup_failed(format!("the agent's snapshot cannot be stored: {error}")))?;
    if stonetread_core::limits::check_json("snapshot", &as_json).is_err() {
        return Err(setup_failed("the agent's snapshot is too large".to_owned()));
    }
    Ok(())
}

/// Step 7b, the run's client tools (dogfooding D1b, 7A.119), resolved at the start:
/// - A run that carries a step on (`continues`) offers a client tool only if the run it
///   continues offered it, with that run's definition: not given (`None`) keeps that run's
///   list; given a list keeps those of that run's tools whose names are in it (empty: none).
///   A name that run did not offer is dropped without a word.
/// - Any other run offers the list it was given, and none when it was given none.
///
/// Kept in this run's snapshot, so a takeover and a later carrier read them from there and
/// never walk a chain.
async fn client_tools(
    store: &crate::body::StoreReads,
    record: &stonetread_core::RunRecord,
) -> Result<Vec<ToolSpec>, Exit> {
    let given = record.request.client_tools.as_ref();
    let Some(continues) = &record.continues else {
        return Ok(given.cloned().unwrap_or_default());
    };
    // Given an empty list, nothing is read: the run offers none.
    if given.is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let asking = RunRef {
        thread_id: record.thread_id.clone(),
        run_id: continues.clone(),
    };
    let found = read(|| store.run(&asking)).await?;
    let base = found
        .and_then(|run| run.agent_snapshot)
        .map_or_else(Vec::new, |snapshot| snapshot.client_tools);
    Ok(match given {
        None => base,
        Some(list) => base
            .into_iter()
            .filter(|tool| list.iter().any(|named| named.name == tool.name))
            .collect(),
    })
}

/// The id of `RecentRuns`' message for one summary (7A.3).
fn recent_run_id(thread: &str, run: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(thread.as_bytes());
    hash.update([0u8]);
    hash.update(run.as_bytes());
    let hex = hash.finalize().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    format!("rs-{}", &hex[..40])
}

/// Steps 4 and 5: the sources' instructions and hidden messages.
async fn call_sources(
    live_store: &crate::body::StoreReads,
    agent: &Agent,
    start: &RunStart,
) -> Result<(Vec<Instruction>, Vec<Message>), Exit> {
    let key = agent.key();
    let mut instructions = Vec::new();
    let mut messages = Vec::new();
    for (position, source) in agent.context_sources().iter().enumerate() {
        let source: &dyn ContextSource = &**source;
        if let Some(BuiltinContextSource::RecentRuns { threads, limit }) = source.builtin() {
            // Other threads only: this thread's own runs are in the context already (review L7,
            // 7A.100). A list that is empty, or names this thread only, adds nothing and asks
            // the store nothing: a scope never widens when it is empty (dogfooding D1). So
            // does a limit of 0.
            let here = start.thread_id();
            let threads: Vec<_> = threads.into_iter().filter(|t| t != here).collect();
            if threads.is_empty() || limit == 0 {
                continue;
            }
            let query = RunSummaryQuery::new()
                .agent(key.clone())
                .threads(threads)
                .limit(limit);
            let summaries = read(|| live_store.run_summaries(&query)).await?;
            for summary in summaries.into_iter().filter(|s| &s.thread_id != here) {
                let text = recent_run(
                    &summary.thread_id,
                    summary.finished_at,
                    &summary.request,
                    &summary.response,
                );
                messages.push(Message::user(text).id(recent_run_id(
                    summary.thread_id.as_str(),
                    summary.run_id.as_str(),
                )));
            }
            continue;
        }
        match AssertUnwindSafe(source.before_run(start))
            .catch_unwind()
            .await
        {
            Ok(Ok(addition)) => {
                instructions.extend(addition.instructions);
                messages.extend(addition.messages);
            }
            Ok(Err(error)) => {
                return Err(Exit::Failed(Error::agent_setup_failed(
                    key,
                    format!(
                        "context source {} failed: {}",
                        position + 1,
                        error.message()
                    ),
                )));
            }
            Err(_) => {
                return Err(Exit::Failed(Error::agent_setup_failed(
                    key,
                    format!("context source {} panicked", position + 1),
                )));
            }
        }
    }
    for message in &mut messages {
        message.visible = false;
        message.for_agent = Some(key.clone());
        message.in_context = true;
    }
    Ok((instructions, messages))
}

fn skill_not_found(message: String) -> Exit {
    Exit::Failed(Error::new(ErrorCode::SkillNotFound, message))
}

/// Step 6: the skills' snapshots, the preloaded bodies and the picked ones.
async fn skill_parts(
    agent: &Agent,
    picked: &[String],
) -> Result<(Vec<SkillSnapshot>, Vec<Instruction>, Vec<Instruction>), Exit> {
    let mut snapshots = Vec::new();
    let mut preloaded = Vec::new();
    for skill in agent.skills() {
        snapshots.push(SkillSnapshot {
            name: skill.name().to_owned(),
            description: skill.description().to_owned(),
            fingerprint: skill.fingerprint().map(str::to_owned),
            preloaded: skill.is_preloaded(),
        });
        if skill.is_preloaded() {
            let content = skill.load().await.map_err(|error| {
                skill_not_found(format!(
                    "the skill `{}` could not be loaded: {error}",
                    skill.name()
                ))
            })?;
            preloaded.push(Instruction::new(skill.name(), content.body));
        }
    }
    let mut bodies = Vec::new();
    for name in picked {
        let Some(skill) = agent.skills().iter().find(|skill| skill.name() == name) else {
            return Err(skill_not_found(format!(
                "the agent `{}` has no skill `{name}`",
                agent.key()
            )));
        };
        if skill.is_preloaded() || bodies.iter().any(|body: &Instruction| &body.source == name) {
            continue;
        }
        let content = skill.load().await.map_err(|error| {
            skill_not_found(format!("the skill `{name}` could not be loaded: {error}"))
        })?;
        bodies.push(Instruction::new(name.clone(), content.body));
    }
    Ok((snapshots, preloaded, bodies))
}

/// Step 7: each toolset's listing for this run. A tool whose full name the store cannot hold is
/// left out, with one warning (2.12, 7A.79); an account label it cannot hold fails the run
/// (7A.80).
async fn listings(agent: &Agent, start: &RunStart) -> Result<Vec<ToolsetSnapshot>, Exit> {
    let mut snapshots = Vec::new();
    for toolset in agent.toolsets() {
        if let Some(label) = toolset.account()
            && let Err(error) = stonetread_core::limits::check_account(label)
        {
            return Err(setup_failed(format!(
                "the toolset `{}` has an account label the store cannot hold: {error}",
                toolset.name()
            )));
        }
        let listed = AssertUnwindSafe(toolset.list_tools(start))
            .catch_unwind()
            .await;
        snapshots.push(match listed {
            Ok(Ok(listing)) => ToolsetSnapshot {
                name: toolset.name().to_owned(),
                account: toolset.account().map(str::to_owned),
                revision: listing.revision,
                tools: fitting(toolset.name(), listing.tools),
                unavailable: false,
            },
            failed => {
                let reason = match failed {
                    Ok(Err(error)) => error.message().to_owned(),
                    _ => "listing panicked".to_owned(),
                };
                tracing::warn!(toolset = toolset.name(), %reason, "a toolset could not be listed; the run starts without it");
                ToolsetSnapshot {
                    name: toolset.name().to_owned(),
                    account: toolset.account().map(str::to_owned),
                    revision: None,
                    tools: Vec::new(),
                    unavailable: true,
                }
            }
        });
    }
    Ok(snapshots)
}

/// What a toolset's listing may put into a run (review of the MCP toolset, F5 and F6): the first
/// of each name (a listing that names a tool twice keeps the first, one warning; review L13); a
/// tool is left out, with one warning naming the toolset, the tool and why, when its full name
/// `{toolset}__{tool}` is not one a model can take, or its input schema is not an object schema,
/// is nested deeper than `MAX_TOOLSET_SCHEMA_DEPTH`, or is larger than
/// `MAX_TOOLSET_SCHEMA_BYTES`; a description longer than `MAX_TOOLSET_DESCRIPTION_BYTES` is cut
/// with a marker. The run goes on with the tools that remain.
fn fitting(
    toolset: &str,
    tools: Vec<stonetread_core::ToolsetTool>,
) -> Vec<stonetread_core::ToolsetTool> {
    let mut seen = HashSet::new();
    let mut doubled = 0usize;
    let kept: Vec<_> = tools
        .into_iter()
        .filter(|tool| {
            let first = seen.insert(tool.name().to_owned());
            if !first {
                doubled += 1;
            }
            first
        })
        .collect();
    if doubled > 0 {
        tracing::warn!(
            toolset,
            doubled,
            "a toolset listed a tool more than once; the first is kept"
        );
    }
    kept.into_iter()
        .filter_map(|tool| match left_out(toolset, &tool) {
            Some(reason) => {
                tracing::warn!(
                    toolset,
                    tool = tool.name(),
                    %reason,
                    "a toolset tool is left out of the run"
                );
                None
            }
            None => Some(with_description_cut(tool)),
        })
        .collect()
}

/// Why a listed tool cannot be offered to a model, if it cannot.
fn left_out(toolset: &str, tool: &stonetread_core::ToolsetTool) -> Option<String> {
    use stonetread_core::limits::{
        MAX_MODEL_TOOL_NAME_LEN, MAX_TOOLSET_SCHEMA_BYTES, MAX_TOOLSET_SCHEMA_DEPTH,
        is_model_tool_name, json_depth,
    };
    let full = format!("{toolset}__{}", tool.name());
    if !is_model_tool_name(&full) {
        return Some(format!(
            "its full name `{}` is not one a model can take (1 to {MAX_MODEL_TOOL_NAME_LEN} characters of A-Z, a-z, 0-9, `_` and `-`, the first one a letter or `_`)",
            full.chars().take(80).collect::<String>()
        ));
    }
    let schema = tool.input_schema();
    if schema.get("type").and_then(serde_json::Value::as_str) != Some("object") {
        return Some(
            "its input schema is not an object schema (`\"type\": \"object\"`)".to_owned(),
        );
    }
    let depth = json_depth(schema);
    if depth > MAX_TOOLSET_SCHEMA_DEPTH {
        return Some(format!(
            "its input schema is nested {depth} deep, more than {MAX_TOOLSET_SCHEMA_DEPTH}"
        ));
    }
    let size = serde_json::to_vec(schema).map_or(usize::MAX, |bytes| bytes.len());
    if size > MAX_TOOLSET_SCHEMA_BYTES {
        return Some(format!(
            "its input schema is {size} bytes as JSON, more than {MAX_TOOLSET_SCHEMA_BYTES}"
        ));
    }
    None
}

/// The tool, its description cut to `MAX_TOOLSET_DESCRIPTION_BYTES` at a character boundary,
/// ending with a marker that says so, when it is longer.
fn with_description_cut(tool: stonetread_core::ToolsetTool) -> stonetread_core::ToolsetTool {
    use stonetread_core::limits::MAX_TOOLSET_DESCRIPTION_BYTES;
    let description = tool.description();
    if description.len() <= MAX_TOOLSET_DESCRIPTION_BYTES {
        return tool;
    }
    let marker = format!(" [Cut: the description was {} bytes.]", description.len());
    let mut end = MAX_TOOLSET_DESCRIPTION_BYTES - marker.len();
    while !description.is_char_boundary(end) {
        end -= 1;
    }
    let cut = format!("{}{marker}", &description[..end]);
    stonetread_core::ToolsetTool::builder(tool.name())
        .description(cut)
        .input_schema(tool.input_schema().clone())
        .build()
        .annotations(*tool.hints())
        .idempotent(tool.is_idempotent())
}

/// `AGENT_SETUP_FAILED` with this message.
fn setup_failed(message: String) -> Exit {
    Exit::Failed(Error::new(ErrorCode::AgentSetupFailed, message))
}

/// The specs of the server tools, with the skill tools when the agent has skills.
fn tool_specs(agent: &Agent) -> Vec<ToolSpec> {
    let mut specs: Vec<ToolSpec> = agent.tools().iter().map(Tool::spec).collect();
    if !agent.skills().is_empty() {
        specs.extend(skills::specs());
    }
    specs
}

/// How the run compacts, with the code (2.11.2): the run's policy, and for a custom one the code
/// of the policy the resolved agent would get (`code_from`) when it has the same name.
fn compaction_mode(run: &Compaction, code_from: &Compaction, who: &str) -> CompactionMode {
    match run {
        Compaction::Auto {
            trigger_at,
            keep_recent,
            summary_model,
        } => CompactionMode::Auto {
            trigger_at: *trigger_at,
            keep_recent: *keep_recent,
            summary_model: summary_model.clone(),
        },
        Compaction::Custom(policy) => {
            // Always the resolved agent's code: a snapshot read back at a takeover carries the
            // name only, whatever a store keeps in memory (2.11.2).
            let code = match code_from {
                Compaction::Custom(other) if other.name() == policy.name() => other.code().cloned(),
                _ => None,
            };
            if let Some(code) = code {
                CompactionMode::Custom {
                    name: policy.name().to_owned(),
                    code,
                }
            } else {
                tracing::warn!(
                    run = who,
                    kind = "compaction",
                    name = policy.name(),
                    "the custom compaction is not on the agent resolved here; compaction is skipped for the rest of the run"
                );
                CompactionMode::Off
            }
        }
        // Off, and a mode this engine does not know.
        _ => CompactionMode::Off,
    }
}

/// The same for the run summary; a missing custom one falls back to `cut()`'s defaults.
fn summary_mode(run: &SummaryPolicy, code_from: &SummaryPolicy, who: &str) -> SummaryMode {
    let cut = |request_chars: u32, response_chars: u32| SummaryMode::Cut {
        request_chars,
        response_chars,
    };
    match run {
        SummaryPolicy::Cut {
            request_chars,
            response_chars,
        } => cut(*request_chars, *response_chars),
        SummaryPolicy::Custom(policy) => {
            let code = match code_from {
                SummaryPolicy::Custom(other) if other.name() == policy.name() => {
                    other.code().cloned()
                }
                _ => None,
            };
            if let Some(code) = code {
                SummaryMode::Custom {
                    name: policy.name().to_owned(),
                    code,
                }
            } else {
                tracing::warn!(
                    run = who,
                    kind = "summary",
                    name = policy.name(),
                    "the custom run summary is not on the agent resolved here; the summary is cut instead"
                );
                cut(400, 800)
            }
        }
        // Off, and a mode this engine does not know.
        _ => SummaryMode::Off,
    }
}

/// Assembles the agent and returns the run ready to carry on (brief 2.2 step 1, 2.3).
// The brief's ten steps in order.
#[allow(clippy::too_many_lines)]
pub(crate) async fn assemble(parts: Arc<LoopParts>, owned: OwnedRun) -> Result<Live, Exit> {
    let record = &owned.record;
    let key = record.agent.clone();
    let start = RunStart::new(
        record.thread_id.clone(),
        record.run_id.clone(),
        key.clone(),
        record.requested_by.clone(),
        record.attempt,
    );
    // The application's hooks here cannot hold a stop (review F2, 7A.115): nothing is
    // prepared when one is cut.
    let agent = hooked(&owned.signals, resolve(&parts, &start)).await??;
    let who = format!("{}/{}", record.thread_id, record.run_id);
    let engine_policy: ContextPolicy = agent
        .context_policy()
        .cloned()
        .unwrap_or_else(|| parts.policy.clone());
    let kept = match &owned.ownership {
        Ownership::TakenOver(_) => record.agent_snapshot.clone(),
        Ownership::Started => None,
    };
    let (snapshot, model, table, boundary) = if let Some(snapshot) = kept {
        // At a takeover with a snapshot: the code only (runtime.md "인계는 저장된 것에서 시작한다").
        let model = parts
            .models
            .resolve(&snapshot.model)
            .map_err(|error| Exit::Failed(Error::new(ErrorCode::ModelFailed, error.to_string())))?;
        let table = build_table(&agent, &snapshot, parts.gate.is_some())?;
        (snapshot, model, table, record.input_through_seq)
    } else {
        let model = parts
            .models
            .resolve(agent.model())
            .map_err(|error| Exit::Failed(Error::new(ErrorCode::ModelFailed, error.to_string())))?;
        // A fixed agent's spec was checked when the engine was built; a resolver's agent is
        // first seen here (the lead's ruling on the simplification review).
        model.spec.validate().map_err(|error| {
            setup_failed(format!(
                "the model `{}` of agent `{key}`: {}",
                agent.model(),
                error.message()
            ))
        })?;
        let store = owned.store.clone();
        let (extra, hidden) =
            hooked(&owned.signals, call_sources(&store, &agent, &start)).await??;
        let (skills, preloaded, picked) =
            hooked(&owned.signals, skill_parts(&agent, &record.request.skills)).await??;
        let toolsets = hooked(&owned.signals, listings(&agent, &start)).await??;
        // Boxed: one more read would make every caller's future large.
        let client_tools = Box::pin(client_tools(&store, record)).await?;
        for message in &hidden {
            if let Err(error) =
                stonetread_core::limits::check_payload_text("a hidden message", &message.content)
            {
                return Err(setup_failed(format!(
                    "a context source gave a message the store cannot hold: {error}"
                )));
            }
        }
        let output_speed = record
            .request
            .output_speed
            .or(agent.output_speed())
            .or(model.spec.output_speed)
            .unwrap_or(parts.speed);
        let mut instructions = agent.instructions().to_vec();
        instructions.extend(extra);
        let snapshot = AgentSnapshot {
            key: key.clone(),
            name: agent.name().to_owned(),
            model: stored_model(&model),
            params: agent.params().clone(),
            instructions,
            tools: tool_specs(&agent),
            skills,
            preloaded_skill_bodies: preloaded,
            picked_skill_bodies: picked,
            toolsets,
            context_policy: engine_policy.clone(),
            output_speed,
            max_steps: agent.max_steps(),
            read_messages_while_running: agent.read_messages_while_running(),
            client_tools,
        };
        check_snapshot(&snapshot)?;
        let table = build_table(&agent, &snapshot, parts.gate.is_some())?;
        let prepared = owned
            .port
            .prepare(stonetread_core::RunPreparation {
                model: snapshot.model.clone(),
                agent_snapshot: snapshot.clone(),
                hidden_messages: hidden,
            })
            .await?;
        (snapshot, model, table, prepared.input_through_seq)
    };
    let author = Author::new(key.as_str()).name(snapshot.name.clone());
    owned.port.set_author(author.clone());
    owned.port.set_output_speed(snapshot.output_speed);
    let compaction = compaction_mode(
        &snapshot.context_policy.compaction,
        &engine_policy.compaction,
        &who,
    );
    let summary = summary_mode(
        &snapshot.context_policy.run_summary,
        &engine_policy.run_summary,
        &who,
    );
    let shared = starting_output(&owned).await?;
    let mut live = Live {
        boundary,
        owned,
        parts,
        agent,
        snapshot,
        compaction,
        summary,
        model,
        author,
        table,
        steps: 0,
        usage: stonetread_core::Usage::default(),
        last_input_tokens: None,
        shared: Arc::new(Mutex::new(shared)),
        finish_questions: Vec::new(),
        cut_short: Vec::new(),
        open_model_call: None,
        unfinished_calls: Vec::new(),
    };
    // The live record says what the store now says: the run is prepared with this snapshot and
    // reads up to this boundary. Whatever reads the run's own record during the run (the
    // re-check of an in-run retry compares with the snapshot of the run that made the call)
    // reads these, not the row as it was before the preparation.
    live.owned.record.agent_snapshot = Some(live.snapshot.clone());
    if matches!(live.owned.ownership, Ownership::TakenOver(_)) {
        count_earlier_attempts(&mut live).await?;
    }
    Ok(live)
}

/// The shared state and activities the run starts from (2.2, 2.2.2; 7A.56, 7A.59).
async fn starting_output(owned: &OwnedRun) -> Result<Shared, Exit> {
    let mut shared = Shared::default();
    let thread = &owned.record.thread_id;
    let so_far = match &owned.ownership {
        Ownership::TakenOver(so_far) => Some(so_far),
        Ownership::Started => None,
    };
    if let Some(state) = so_far.and_then(|so_far| so_far.state.clone()) {
        shared.state = Some(state);
        shared.state_changed = true;
    } else {
        shared.state = read(|| owned.store.thread(thread))
            .await?
            .and_then(|thread| thread.state);
    }
    let activities = so_far.map_or(&[][..], |so_far| so_far.activities.as_slice());
    if !activities.is_empty() {
        let query = MessageQuery::new(thread).roles([Role::Activity]);
        let stored: HashSet<_> = read(|| owned.store.messages(&query))
            .await?
            .into_iter()
            .map(|stored| stored.message.id)
            .collect();
        shared.activities = activities
            .iter()
            .map(|(id, kind, content)| {
                (
                    id.clone(),
                    ActivitySoFar {
                        kind: kind.clone(),
                        content: Some(content.clone()),
                        pending_patches: Vec::new(),
                        made_here: !stored.contains(id),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
    }
    Ok(shared)
}

/// After a takeover: the steps, usage and last count of the earlier attempts, from the run's
/// model calls (7A.49; brief 2.5).
async fn count_earlier_attempts(live: &mut Live) -> Result<(), Exit> {
    let run = live.owned.record.run_ref();
    let calls = read(|| live.owned.store.model_calls(&run)).await?;
    for call in &calls {
        live.usage.add(call.usage);
        if call.purpose == ModelCallPurpose::Step {
            live.steps += 1;
        }
    }
    // The latest finished step only, and only when the provider reported it (review L14).
    live.last_input_tokens = calls
        .iter()
        .rev()
        .find(|call| call.purpose == ModelCallPurpose::Step && call.finished_at.is_some())
        .filter(|call| !call.usage_estimated)
        .map(|call| call.usage.input_tokens);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recent_run_id_is_rs_and_40_hex_digits() {
        let id = recent_run_id("t", "r");
        assert_eq!(id.len(), 43);
        assert!(id.starts_with("rs-"));
        assert_eq!(id, recent_run_id("t", "r"));
        assert_ne!(id, recent_run_id("tr", ""));
    }
}
