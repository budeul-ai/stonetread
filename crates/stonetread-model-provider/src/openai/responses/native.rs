//! Request-local routing table, server search validation and stateless turn replay.
//! Only the runtime's visible specs can supply definitions. The server selects names.

use std::collections::{HashMap, HashSet, VecDeque};

use async_openai::types::responses::{
    FunctionCallOutputStatusEnum, FunctionCallStatus, FunctionToolCall, FunctionToolParam,
    InputItem, NamespaceToolParam, NamespaceToolParamTool, OutputItem, OutputStatus, Tool,
    ToolSearchExecutionType, ToolSearchToolParam,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stonetread_core::model::{ModelError, ModelRequest, ModelToolContext, ToolCallRequest};

#[derive(Serialize, Deserialize)]
struct Replay {
    version: u8,
    provider: String,
    endpoint: String,
    model: String,
    response_id: String,
    visible: Vec<String>,
    // ToolCallStart order can differ from output_index order.
    order: Vec<String>,
    output: Vec<OutputItem>,
}

pub(super) struct Native {
    provider: String,
    endpoint: String,
    model: String,
    context: ModelToolContext,
    visible: Vec<String>,
    groups: HashMap<String, NamespaceToolParam>,
    names: HashMap<String, HashMap<String, String>>,
    flat: HashSet<String>,
    deferred: HashSet<String>,
    loaded: HashSet<String>,
}

fn invalid() -> ModelError {
    ModelError::Protocol("unmatched or invalid Responses tool item".into())
}

impl Native {
    pub(super) fn build(
        provider: &super::super::OpenAiCompatible,
        request: &ModelRequest,
        context: ModelToolContext,
        search: bool,
        strict: bool,
    ) -> Result<(Vec<Tool>, Self), ModelError> {
        // A provider name can point to a different backend after a restart.
        // Never persist a raw endpoint, whose path or query could include credentials.
        let url = reqwest::Url::parse(&format!("{}/responses", provider.base_url))
            .map_err(|_| ModelError::Config("invalid Responses endpoint".into()))?;
        let mut catalog = Self {
            provider: provider.name.clone(),
            endpoint: hex::encode(Sha256::digest(url.as_str().as_bytes())),
            model: request.model.clone(),
            context,
            visible: request.tools.iter().map(|t| t.name.clone()).collect(),
            groups: HashMap::new(),
            names: HashMap::new(),
            flat: HashSet::new(),
            deferred: HashSet::new(),
            loaded: HashSet::new(),
        };
        let mut tools = Vec::new();
        let mut positions = HashMap::<String, usize>::new();
        for tool in &request.tools {
            let Some(member) = catalog.context.members.get(&tool.name) else {
                if !catalog.flat.insert(tool.name.clone()) {
                    return Err(ModelError::Config("duplicate function name".into()));
                }
                tools.push(super::flat(tool, strict));
                continue;
            };
            let index = *positions
                .entry(member.namespace.clone())
                .or_insert_with(|| {
                    tools.push(Tool::Namespace(NamespaceToolParam {
                        name: member.namespace.clone(),
                        description: member.description.clone(),
                        tools: Vec::new(),
                    }));
                    tools.len() - 1
                });
            let Tool::Namespace(group) = &mut tools[index] else {
                unreachable!()
            };
            let names = catalog.names.entry(member.namespace.clone()).or_default();
            if member.description != group.description
                || names
                    .insert(member.name.clone(), tool.name.clone())
                    .is_some()
            {
                return Err(ModelError::Config("ambiguous tool namespace".into()));
            }
            let deferred = search && member.deferred;
            if deferred {
                catalog.deferred.insert(tool.name.clone());
            }
            group
                .tools
                .push(NamespaceToolParamTool::Function(FunctionToolParam {
                    name: member.name.clone(),
                    description: Some(tool.description.clone()),
                    parameters: Some(tool.parameters.clone()),
                    strict: Some(strict),
                    defer_loading: deferred.then_some(true),
                    ..FunctionToolParam::default()
                }));
        }
        if catalog.flat.iter().any(|name| positions.contains_key(name)) {
            return Err(ModelError::Config(
                "namespace collides with a function".into(),
            ));
        }
        for tool in &tools {
            if let Tool::Namespace(group) = tool {
                catalog.groups.insert(group.name.clone(), group.clone());
            }
        }
        if catalog.has_search() {
            tools.push(Tool::ToolSearch(ToolSearchToolParam::default()));
        }
        Ok((tools, catalog))
    }

    pub(super) fn has_search(&self) -> bool {
        !self.deferred.is_empty()
    }

    pub(super) fn resolve(&self, call: &FunctionToolCall) -> Result<String, ModelError> {
        match &call.namespace {
            Some(namespace) => self
                .names
                .get(namespace)
                .and_then(|names| names.get(&call.name))
                .cloned()
                .ok_or_else(invalid),
            None if self.flat.contains(&call.name) => Ok(call.name.clone()),
            None => Err(invalid()),
        }
    }

    fn load(&self, tools: &mut [Tool], loaded: &mut HashSet<String>) -> Result<(), ModelError> {
        // A single result can only select each definition once. Check before
        // expanding small name references into the locally registered schemas.
        let mut groups = HashSet::new();
        let mut selected = HashSet::new();
        for tool in tools {
            let Tool::Namespace(found) = tool else {
                return Err(invalid());
            };
            let original = self.groups.get(&found.name).ok_or_else(invalid)?;
            if !groups.insert(&original.name) {
                return Err(invalid());
            }
            found.description.clone_from(&original.description);
            for child in &mut found.tools {
                let NamespaceToolParamTool::Function(function) = child else {
                    return Err(invalid());
                };
                let registered = self.names[&found.name]
                    .get(&function.name)
                    .ok_or_else(invalid)?;
                if !selected.insert(registered) {
                    return Err(invalid());
                }
                loaded.insert(registered.clone());
                // Never reuse a schema or description supplied by the server.
                let definition = original.tools.iter().find(|member|
                    matches!(member, NamespaceToolParamTool::Function(f) if f.name == function.name)
                ).ok_or_else(invalid)?;
                child.clone_from(definition);
            }
        }
        Ok(())
    }

    /// Only a completed preceding server search may make a deferred member callable.
    /// Validate the ordered terminal snapshot, even when SSE delivered the items out of order.
    fn validate(
        &self,
        output: &mut [OutputItem],
        loaded: &mut HashSet<String>,
    ) -> Result<HashMap<String, String>, ModelError> {
        let mut calls = HashMap::new();
        let mut ids = HashSet::new();
        let mut pending = VecDeque::new();
        for item in output {
            let id = match item {
                OutputItem::ToolSearchCall(c)
                    if self.has_search()
                        && c.execution == ToolSearchExecutionType::Server
                        && c.status == FunctionCallStatus::Completed =>
                {
                    pending.push_back(c.call_id.clone());
                    Some(&c.id)
                }
                OutputItem::ToolSearchOutput(o)
                    if self.has_search()
                        && o.execution == ToolSearchExecutionType::Server
                        && o.status == FunctionCallOutputStatusEnum::Completed =>
                {
                    if pending.pop_front().as_ref() != Some(&o.call_id) {
                        return Err(invalid());
                    }
                    self.load(&mut o.tools, loaded)?;
                    Some(&o.id)
                }
                OutputItem::FunctionCall(call) => {
                    let name = self.resolve(call)?;
                    if call.call_id.is_empty()
                        || call
                            .status
                            .is_some_and(|status| status != OutputStatus::Completed)
                        || (self.deferred.contains(&name) && !loaded.contains(&name))
                        || calls.insert(call.call_id.clone(), name).is_some()
                    {
                        return Err(invalid());
                    }
                    call.id.as_ref()
                }
                OutputItem::Reasoning(reasoning) => {
                    reasoning.content = None;
                    reasoning.id.as_ref()
                }
                OutputItem::Message(msg) => Some(&msg.id),
                _ => return Err(invalid()),
            };
            if id.is_some_and(|id| id.is_empty() || !ids.insert(id.clone())) {
                return Err(invalid());
            }
        }
        if !pending.is_empty() {
            return Err(invalid());
        }
        Ok(calls)
    }

    pub(super) fn record(
        &self,
        response_id: &str,
        order: &[String],
        mut output: Vec<OutputItem>,
    ) -> Result<(), ModelError> {
        let calls = self.validate(&mut output, &mut self.loaded.clone())?;
        if calls.len() != order.len() || !order.iter().all(|id| calls.contains_key(id)) {
            return Err(invalid());
        }
        if calls.is_empty() {
            return Ok(());
        }
        let replay = Replay {
            version: 1,
            provider: self.provider.clone(),
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            response_id: response_id.into(),
            visible: self.visible.clone(),
            order: order.to_vec(),
            output,
        };
        self.context
            .record(serde_json::to_value(replay).map_err(|_| invalid())?)
    }

    /// A replay is optional. A stale model, missing tool or revoked skill falls back
    /// to just the visible public conversation, without earlier search definitions.
    pub(super) fn replay(
        &mut self,
        calls: &[ToolCallRequest],
        ids: &mut HashMap<String, String>,
        items: &mut Vec<InputItem>,
    ) -> bool {
        let Some(value) = calls
            .first()
            .and_then(|c| self.context.history.remove(&c.id))
        else {
            return false;
        };
        let Ok(mut past) = serde_json::from_value::<Replay>(value) else {
            return false;
        };
        if past.version != 1
            || past.model != self.model
            || past.provider != self.provider
            || past.endpoint != self.endpoint
            || past.visible != self.visible
            || past.order.len() != calls.len()
        {
            return false;
        }
        let mut loaded = self.loaded.clone();
        let Ok(names) = self.validate(&mut past.output, &mut loaded) else {
            return false;
        };
        if names.len() != calls.len()
            || past
                .order
                .iter()
                .zip(calls)
                .any(|(id, call)| names.get(id) != Some(&call.name))
        {
            return false;
        }
        let arguments: HashMap<_, _> = past
            .output
            .iter()
            .filter_map(|item| match item {
                OutputItem::FunctionCall(call) => Some((&call.call_id, &call.arguments)),
                _ => None,
            })
            .collect();
        if past
            .order
            .iter()
            .zip(calls)
            .any(|(id, call)| arguments.get(id).copied() != Some(&call.arguments))
        {
            return false;
        }
        self.loaded = loaded;
        ids.extend(calls.iter().map(|call| call.id.clone()).zip(past.order));
        items.extend(past.output.into_iter().map(InputItem::from));
        true
    }
}
