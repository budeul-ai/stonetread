//! Endpoint-local capabilities and per-request selection rules shared by Chat and Responses.

use std::collections::HashSet;

use serde_json::{Map, Value};
use stonetread_core::model::{ChatMessage, ModelError, ModelRequest, ModelToolContext};

/// How to advertise groups to this model.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ToolEncoding {
    /// Use namespaces only on an explicitly supported Responses endpoint.
    #[default]
    Auto,
    /// Use the registered names for every function.
    Flat,
    /// Require native namespaces, failing before the request if unavailable.
    Namespace,
}

/// Whether marked functions can be loaded on demand.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ToolLoading {
    /// All functions are available immediately.
    #[default]
    Eager,
    /// Use server search where supported, otherwise load eagerly.
    Auto,
    /// Require server search support for deferred functions.
    Deferred,
}

/// Features verified for a specific endpoint and model. Unknown endpoints default to flat tools.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ToolCapabilities {
    namespaces: bool,
    search: bool,
}

impl ToolCapabilities {
    /// The model accepts native function namespaces.
    #[must_use]
    pub const fn namespace() -> Self {
        Self {
            namespaces: true,
            search: false,
        }
    }

    /// The model also supports server-side search within namespaces.
    #[must_use]
    pub const fn namespace_with_server_search() -> Self {
        Self {
            namespaces: true,
            search: true,
        }
    }
}

/// How an OpenAI-compatible endpoint publishes tools for one model.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolPolicy {
    encoding: ToolEncoding,
    loading: ToolLoading,
    capabilities: ToolCapabilities,
    pub(super) strict: bool,
}

impl ToolPolicy {
    /// Automatic encoding, eager loading and the existing non-strict schemas.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the native or flat representation.
    #[must_use]
    pub fn encoding(mut self, encoding: ToolEncoding) -> Self {
        self.encoding = encoding;
        self
    }

    /// Choose how to handle functions marked for deferred loading.
    #[must_use]
    pub fn loading(mut self, loading: ToolLoading) -> Self {
        self.loading = loading;
        self
    }

    /// Declare support for this provider and model only.
    #[must_use]
    pub fn capabilities(mut self, capabilities: ToolCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Enable strict function schemas. Optional properties are rejected, never rewritten.
    #[must_use]
    pub fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }
}

/// Keep the server's choice within the set sent by the runtime.
#[derive(Clone, Debug, Default)]
pub(super) struct Scope {
    allowed: Option<HashSet<String>>,
    single: bool,
}

impl Scope {
    pub(super) fn check(&self, name: &str, previous: usize) -> Result<(), ModelError> {
        if self.allowed.as_ref().is_some_and(|set| !set.contains(name)) {
            return Err(ModelError::Protocol(
                "tool call outside the request's allowed set".into(),
            ));
        }
        if self.single && previous != 0 {
            return Err(ModelError::Protocol(
                "multiple tool calls with parallel_tool_calls disabled".into(),
            ));
        }
        Ok(())
    }
}

pub(super) struct Selection {
    pub(super) scope: Scope,
    #[cfg(feature = "openai-responses")]
    pub(super) namespace: bool,
    #[cfg(feature = "openai-responses")]
    pub(super) search: bool,
    #[cfg(feature = "openai-responses")]
    pub(super) images: bool,
}

fn invalid_choice() -> ModelError {
    ModelError::Config("tool_choice must refer to visible functions in this API's format".into())
}

fn chosen_name(value: &Value, chat: bool) -> Result<String, ModelError> {
    if value["type"] != "function" || value.get("namespace").is_some() {
        return Err(invalid_choice());
    }
    let function = if chat { &value["function"] } else { value };
    if function.get("namespace").is_some() {
        return Err(invalid_choice());
    }
    function["name"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(invalid_choice)
}

fn chosen_names(choice: &Value, chat: bool) -> Result<HashSet<String>, ModelError> {
    if choice["type"] == "function" {
        return Ok(HashSet::from([chosen_name(choice, chat)?]));
    }
    if choice["type"] != "allowed_tools" {
        return Err(invalid_choice());
    }
    let allowed = if chat {
        &choice["allowed_tools"]
    } else {
        choice
    };
    if !matches!(allowed["mode"].as_str(), Some("auto" | "required")) {
        return Err(invalid_choice());
    }
    let tools = allowed["tools"].as_array().ok_or_else(invalid_choice)?;
    let names = tools
        .iter()
        .map(|tool| chosen_name(tool, chat))
        .collect::<Result<HashSet<_>, _>>()?;
    if names.is_empty() || names.len() != tools.len() {
        return Err(invalid_choice());
    }
    Ok(names)
}

impl ToolPolicy {
    pub(super) fn can_use_namespaces(self) -> bool {
        self.capabilities.namespaces && self.encoding != ToolEncoding::Flat
    }

    pub(super) fn select(
        self,
        request: &ModelRequest,
        context: &ModelToolContext,
        extra: &Map<String, Value>,
        chat: bool,
        images: bool,
    ) -> Result<Selection, ModelError> {
        if ["allowed_tools", "defer_loading", "tool_search", "strict"]
            .iter()
            .any(|k| extra.contains_key(*k))
        {
            return Err(ModelError::Config(
                "misplaced tool option in model parameters".into(),
            ));
        }
        if self.strict {
            for tool in &request.tools {
                if tool.parameters["type"] != "object" || !strict_schema(&tool.parameters) {
                    return Err(ModelError::Config(format!(
                        "incompatible strict schema for {}",
                        tool.name
                    )));
                }
            }
        }
        let visible: HashSet<_> = request.tools.iter().map(|t| t.name.clone()).collect();
        let choice = extra.get("tool_choice");
        let forces_flat = choice.is_some_and(Value::is_object);
        let allowed = match choice {
            None => None,
            Some(v) if v == "none" => Some(HashSet::new()),
            Some(v) if v == "auto" || (v == "required" && (!visible.is_empty() || images)) => None,
            Some(v) => {
                let names = chosen_names(v, chat)?;
                if !names.is_subset(&visible) {
                    return Err(invalid_choice());
                }
                Some(names)
            }
        };
        let single = match extra.get("parallel_tool_calls") {
            None => false,
            Some(Value::Bool(enabled)) => !enabled,
            _ => {
                return Err(ModelError::Config(
                    "parallel_tool_calls must be boolean".into(),
                ));
            }
        };
        // The SDK's named choice cannot distinguish two namespaces. Fall back as a unit.
        let namespace = !chat && !forces_flat && self.can_use_namespaces();
        if !namespace && self.encoding == ToolEncoding::Namespace {
            return Err(ModelError::Config(
                "namespace encoding unavailable for this API, model or tool_choice".into(),
            ));
        }
        let search = namespace && self.capabilities.search && self.loading != ToolLoading::Eager;
        if !search && self.loading == ToolLoading::Deferred {
            return Err(ModelError::Config(
                "deferred loading requires Responses namespaces and server search".into(),
            ));
        }
        #[cfg(feature = "openai-responses")]
        let search = search
            && !choice.is_some_and(|v| v == "none")
            && !(choice.is_some_and(|v| v == "required")
                && visible
                    .iter()
                    .all(|name| context.members.get(name).is_some_and(|m| m.deferred)));
        Ok(Selection {
            #[cfg(feature = "openai-responses")]
            images: images && allowed.is_none(),
            scope: Scope {
                allowed: allowed.or_else(|| (!context.members.is_empty()).then_some(visible)),
                single,
            },
            #[cfg(feature = "openai-responses")]
            namespace,
            #[cfg(feature = "openai-responses")]
            search,
        })
    }
}

fn strict_schema(schema: &Value) -> bool {
    let kind = &schema["type"];
    if kind == "object"
        || kind
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "object"))
        || schema.get("properties").is_some()
    {
        if schema["additionalProperties"] != false {
            return false;
        }
        let Some(props) = schema["properties"].as_object() else {
            return false;
        };
        let required = schema["required"].as_array().map_or(&[][..], Vec::as_slice);
        if required.len() != props.len() || !props.keys().all(|k| required.iter().any(|v| v == k)) {
            return false;
        }
    }
    ["properties", "$defs", "definitions"]
        .iter()
        .filter_map(|key| schema[*key].as_object())
        .flat_map(Map::values)
        .all(strict_schema)
        && schema.get("items").is_none_or(strict_schema)
        && ["anyOf", "oneOf", "allOf"]
            .iter()
            .filter_map(|key| schema[*key].as_array())
            .flatten()
            .all(strict_schema)
}

/// A revoked group or skill must not survive through an old assistant call or its result.
pub(super) fn filter_history(request: &mut ModelRequest, context: &mut ModelToolContext) {
    let visible: HashSet<_> = request.tools.iter().map(|t| t.name.as_str()).collect();
    let mut hidden = HashSet::new();
    // Project both sequences in one pass. A hidden tool result is dropped
    // before its files are read. Repeated user text is not an identity.
    let mut parts = std::mem::take(&mut context.parts);
    let (mut original, mut retained) = (0, 0);
    request.messages.retain_mut(|message| {
        let keep = match message {
            ChatMessage::Assistant {
                content,
                tool_calls,
            } if !tool_calls.is_empty() => {
                tool_calls.retain(|call| {
                    if visible.contains(call.name.as_str()) {
                        return true;
                    }
                    hidden.insert(call.id.clone());
                    false
                });
                !content.is_empty() || !tool_calls.is_empty()
            }
            ChatMessage::Tool { tool_call_id, .. } => !hidden.contains(tool_call_id),
            _ => true,
        };
        if keep {
            if let Some(selected) = parts.remove(&original) {
                context.parts.insert(retained, selected);
            }
            retained += 1;
        }
        original += 1;
        keep
    });
}
