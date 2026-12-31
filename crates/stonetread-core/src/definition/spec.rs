use crate::{AgentKey, JsonObject, ModelParams, SubagentContext};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    time::Duration,
};
use yaml_rust2::{
    Yaml, YamlLoader,
    parser::{Event, Parser},
};

pub const MAX_DEFINITION_BYTES: usize = 256 * 1024;
pub type SpecResult<T> = Result<T, AgentSpecError>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentIssue {
    pub path: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSpecError {
    pub issues: Vec<AgentIssue>,
}

impl fmt::Display for AgentSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, issue) in self.issues.iter().enumerate() {
            if i != 0 {
                write!(f, ", ")?;
            }
            write!(f, "{} ({}): {}", issue.path, issue.code, issue.message)?;
        }
        Ok(())
    }
}
impl std::error::Error for AgentSpecError {}
impl AgentSpecError {
    pub fn one(path: impl Into<String>, code: &str, message: impl fmt::Display) -> Self {
        Self {
            issues: vec![AgentIssue {
                path: path.into(),
                code: code.into(),
                message: format!("{message}"),
            }],
        }
    }
    pub fn invalid(message: impl fmt::Display) -> Self {
        Self::one("$", "INVALID_ARGUMENT", message)
    }
}
impl From<AgentSpecError> for crate::Error {
    fn from(value: AgentSpecError) -> Self {
        Self::invalid_argument(value.to_string()).with_source(value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ModelRef {
    Alias(String),
    Named { provider: String, name: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reference<T> {
    Name(String),
    Options(T),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRef {
    #[serde(rename = "use")]
    pub name: String,
    #[serde(default)]
    pub approval: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsetRef {
    #[serde(rename = "use")]
    pub name: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub account: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub approval: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillRef {
    #[serde(rename = "use")]
    pub name: String,
    #[serde(default)]
    pub preload: bool,
}

// Omitting a selector means "use the default". An explicit null must never
// silently select every member or a different account after a form edit.
fn present<'de, D: de::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

macro_rules! reference {
    ($ty:ident) => {
        impl Reference<$ty> {
            #[must_use]
            pub fn name(&self) -> &str {
                match self {
                    Self::Name(s) => s,
                    Self::Options(v) => &v.name,
                }
            }
            #[must_use]
            pub fn options(&self) -> Option<&$ty> {
                match self {
                    Self::Name(_) => None,
                    Self::Options(v) => Some(v),
                }
            }
        }
    };
}
reference!(ToolRef);
reference!(ToolsetRef);
reference!(SkillRef);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentRef {
    pub key: AgentKey,
    pub description: Option<String>,
    pub timeout: Option<String>,
    #[serde(default)]
    pub context: SubagentContext,
}
impl SubagentRef {
    pub fn duration(&self) -> SpecResult<Option<Duration>> {
        let Some(raw) = &self.timeout else {
            return Ok(None);
        };
        let seconds = [('s', 1), ('m', 60), ('h', 3600)]
            .into_iter()
            .find_map(|(unit, factor)| {
                raw.strip_suffix(unit)?
                    .parse::<u64>()
                    .ok()?
                    .checked_mul(factor)
            })
            .filter(|n| (1..=86400).contains(n))
            .ok_or_else(|| AgentSpecError::invalid("timeout must be 1s to 24h"))?;
        Ok(Some(Duration::from_secs(seconds)))
    }
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecParams {
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub max_tokens: Option<u32>,
    pub thinking: Option<bool>,
}
impl From<&SpecParams> for ModelParams {
    fn from(p: &SpecParams) -> Self {
        Self {
            temperature: p.temperature,
            top_p: p.top_p,
            max_tokens: p.max_tokens,
            thinking: p.thinking,
            ..Self::default()
        }
    }
}

/// File references are resolved only by `AgentDir`, before this value is constructed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    pub key: AgentKey,
    pub name: Option<String>,
    pub description: Option<String>,
    pub model: ModelRef,
    pub instructions: String,
    #[serde(default)]
    pub params: SpecParams,
    #[serde(default)]
    pub tools: Vec<Reference<ToolRef>>,
    #[serde(default)]
    pub toolsets: Vec<Reference<ToolsetRef>>,
    #[serde(default)]
    pub skills: Vec<Reference<SkillRef>>,
    #[serde(default)]
    pub subagents: Vec<SubagentRef>,
    /// Registered logical lead for opt-in task tools on conversation turns.
    /// The host authorizes each use separately.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_agent: Option<AgentKey>,
    pub max_steps: Option<u32>,
    pub max_tool_calls: Option<u32>,
    #[serde(default)]
    pub tool_call_limits: BTreeMap<String, u32>,
    #[serde(default)]
    pub metadata: JsonObject,
}

/// A present toolset either selects all registered members or an explicit subset.
/// Missing toolsets have no entry in [`AgentResources::members`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "members",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ToolsetSelection {
    All,
    /// An empty set selects no members.
    Selected(BTreeSet<String>),
}

impl ToolsetSelection {
    /// Check every explicit member. A wildcard cannot prove a restricted allowlist.
    pub fn allows_only(&self, mut allowed: impl FnMut(&str) -> bool) -> bool {
        matches!(self, Self::Selected(names) if names.iter().all(|name| allowed(name)))
    }

    /// Merge one requirement. A wildcard already includes every member.
    pub fn select(&mut self, member: &str) {
        if let Self::Selected(names) = self {
            names.insert(member.into());
        }
    }
}

/// Resources declared by a spec, resolved by a catalog, or observed by an
/// execution policy. This summary neither grants access nor records actual calls.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentResources {
    /// Absent only for model-free execution.
    pub model: Option<ModelRef>,
    /// Exact names, including explicitly selected toolset members after resolution.
    pub tools: BTreeSet<String>,
    /// Declared account hints by toolset. Never use these to authorize a connection.
    pub selectors: BTreeMap<String, String>,
    /// Stable non-secret connection IDs confirmed by the host, keyed by toolset.
    pub connections: BTreeMap<String, String>,
    /// Confirmed connection IDs of bound local tools, keyed by exact tool name.
    pub local_connections: BTreeMap<String, String>,
    /// Names requiring approval by declaration or implementation.
    pub approval_required: BTreeSet<String>,
    pub members: BTreeMap<String, ToolsetSelection>,
    pub preloaded_skills: BTreeSet<String>,
    pub skills: BTreeSet<String>,
    pub subagents: BTreeSet<AgentKey>,
    /// Declared or host-bound lead, independent of synchronous delegation.
    pub background_agent: Option<AgentKey>,
}

impl AgentResources {
    /// Selected toolsets, including those with no selected members.
    pub fn toolsets(&self) -> impl Iterator<Item = &str> {
        self.members.keys().map(String::as_str)
    }

    /// Distinct host-confirmed connections. Declared selectors are excluded.
    #[must_use]
    pub fn connection_ids(&self) -> BTreeSet<&str> {
        self.connections
            .values()
            .chain(self.local_connections.values())
            .map(String::as_str)
            .collect()
    }

    /// Exact names excluding confirmed member references. Local group and tool
    /// names may contain a double underscore even without a toolset.
    pub fn local_tools(&self) -> impl Iterator<Item = &str> {
        self.tools.iter().map(String::as_str).filter(|name| {
            !crate::split_toolset_tool(name).is_some_and(|(set, member)| {
                matches!(self.members.get(set), Some(ToolsetSelection::Selected(names)) if names.contains(member))
            })
        })
    }
}

impl AgentSpec {
    pub fn from_json(input: impl AsRef<[u8]>) -> SpecResult<Self> {
        Self::from_value(parse_value(input.as_ref(), false)?)
    }
    pub fn from_yaml(input: impl AsRef<[u8]>) -> SpecResult<Self> {
        Self::from_value(parse_value(input.as_ref(), true)?)
    }
    pub fn from_value(input: Value) -> SpecResult<Self> {
        let spec: Self = serde_path_to_error::deserialize(input).map_err(|err| {
            AgentSpecError::one(err.path().to_string(), "INVALID_ARGUMENT", err.inner())
        })?;
        spec.validate()?;
        Ok(spec)
    }
    /// Only the names and selectors present in this definition, before catalog resolution.
    #[must_use]
    pub fn declared_resources(&self) -> AgentResources {
        AgentResources {
            model: Some(self.model.clone()),
            connections: BTreeMap::new(),
            local_connections: BTreeMap::new(),
            selectors: self
                .toolsets
                .iter()
                .filter_map(|r| Some((r.name().into(), r.options()?.account.clone()?)))
                .collect(),
            approval_required: self
                .tools
                .iter()
                .filter(|r| r.options().is_some_and(|o| o.approval))
                .map(|r| r.name().into())
                .chain(
                    self.toolsets
                        .iter()
                        .filter(|r| r.options().is_some_and(|o| o.approval))
                        .map(|r| format!("{}__*", r.name())),
                )
                .collect(),
            members: self
                .toolsets
                .iter()
                .map(|r| {
                    (
                        r.name().to_owned(),
                        r.options()
                            .and_then(|o| o.tools.as_ref())
                            .map_or(ToolsetSelection::All, |m| {
                                ToolsetSelection::Selected(m.iter().cloned().collect())
                            }),
                    )
                })
                .collect(),
            preloaded_skills: self
                .skills
                .iter()
                .filter(|r| r.options().is_some_and(|o| o.preload))
                .map(|r| r.name().to_owned())
                .collect(),
            tools: self.tools.iter().map(|v| v.name().to_owned()).collect(),
            skills: self.skills.iter().map(|v| v.name().to_owned()).collect(),
            subagents: self.subagents.iter().map(|v| v.key.clone()).collect(),
            background_agent: self.background_agent.clone(),
        }
    }
    fn check_references(&self, check: &mut impl FnMut(bool, &str, &str)) {
        for (name, limit) in &self.tool_call_limits {
            check(
                *limit > 0 && crate::limits::check_tool_name(name).is_ok(),
                &format!("tool_call_limits.{name}"),
                "invalid name or limit",
            );
        }
        if let Some(lead) = &self.background_agent {
            check(
                lead.validate().is_ok(),
                "background_agent",
                "invalid lead key",
            );
        }
        for (i, s) in self.subagents.iter().enumerate() {
            check(
                s.key.validate().is_ok() && s.key != self.key,
                &format!("subagents[{i}].key"),
                "invalid or recursive target",
            );
            check(
                s.duration().is_ok(),
                &format!("subagents[{i}].timeout"),
                "use 1s to 24h",
            );
        }
        for (i, s) in self.toolsets.iter().enumerate() {
            if let Some(opts) = s.options() {
                if let Some(id) = &opts.account {
                    check(
                        !id.trim().is_empty() && crate::limits::check_toolset_account(id).is_ok(),
                        &format!("toolsets[{i}].account"),
                        "invalid connection ID",
                    );
                }
                if let Some(names) = &opts.tools {
                    let mut seen = BTreeSet::new();
                    for (j, name) in names.iter().enumerate() {
                        check(
                            !name.is_empty()
                                && seen.insert(name)
                                && crate::limits::check_tool_name(&format!("{}__{name}", s.name()))
                                    .is_ok(),
                            &format!("toolsets[{i}].tools[{j}]"),
                            "invalid or duplicate member",
                        );
                    }
                }
            }
        }
    }

    pub fn validate(&self) -> SpecResult<()> {
        let mut issues = vec![];
        let mut check = |valid: bool, path: &str, message: &str| {
            if !valid {
                issues.push(AgentIssue {
                    path: path.into(),
                    code: "INVALID_ARGUMENT".into(),
                    message: message.into(),
                });
            }
        };
        check(self.key.validate().is_ok(), "key", "invalid agent key");
        check(
            self.name.as_ref().is_none_or(|s| !s.trim().is_empty()),
            "name",
            "empty display name",
        );
        check(
            self.description
                .as_ref()
                .is_none_or(|s| s.chars().count() <= 1024),
            "description",
            "maximum 1024 characters",
        );
        check(
            !self.instructions.trim().is_empty(),
            "instructions",
            "empty instructions",
        );
        match &self.model {
            ModelRef::Alias(s) => check(
                !s.trim().is_empty() && !s.contains(':'),
                "model",
                "use an alias or {provider, name}",
            ),
            ModelRef::Named { provider, name } => {
                check(
                    !provider.trim().is_empty()
                        && crate::limits::check_provider_name(provider).is_ok(),
                    "model.provider",
                    "invalid provider",
                );
                check(
                    !name.trim().is_empty()
                        && crate::limits::check_model_name(&format!("{provider}:{name}")).is_ok(),
                    "model.name",
                    "invalid model name",
                );
            }
        }
        check(self.max_steps != Some(0), "max_steps", "must be positive");
        check(
            self.max_tool_calls != Some(0),
            "max_tool_calls",
            "must be positive",
        );
        check(
            self.params.max_tokens != Some(0),
            "params.max_tokens",
            "must be positive",
        );
        check(
            self.params
                .temperature
                .is_none_or(|n| n.is_finite() && n >= 0.),
            "params.temperature",
            "must be finite and nonnegative",
        );
        check(
            self.params.top_p.is_none_or(|n| (0.0..=1.0).contains(&n)),
            "params.top_p",
            "must be in [0,1]",
        );
        self.check_references(&mut check);
        check(
            serde_json::to_vec(&self.metadata).is_ok_and(|v| v.len() <= 16 * 1024),
            "metadata",
            "maximum 16 KiB",
        );
        check(
            serde_json::to_vec(self).is_ok_and(|v| v.len() <= MAX_DEFINITION_BYTES),
            "$",
            "maximum 256 KiB",
        );
        if issues.is_empty() {
            Ok(())
        } else {
            Err(AgentSpecError { issues })
        }
    }
}

/// Parse raw input before converting to a map, including nested duplicate keys.
#[doc(hidden)]
pub fn parse_value(input: &[u8], yaml: bool) -> SpecResult<Value> {
    if input.len() > MAX_DEFINITION_BYTES {
        return Err(AgentSpecError::invalid("maximum 256 KiB"));
    }
    if !yaml {
        return serde_json::from_slice::<Unique>(input)
            .map(|v| v.0)
            .map_err(AgentSpecError::invalid);
    }
    let text = std::str::from_utf8(input).map_err(AgentSpecError::invalid)?;
    let mut parser = Parser::new_from_str(text);
    let mut depth = 0usize;
    loop {
        match parser.next_token().map_err(AgentSpecError::invalid)?.0 {
            Event::StreamEnd => break,
            Event::MappingStart(0, None) | Event::SequenceStart(0, None) => {
                depth += 1;
                if depth > 64 {
                    return Err(AgentSpecError::invalid("maximum YAML depth 64"));
                }
            }
            Event::SequenceEnd | Event::MappingEnd => depth = depth.saturating_sub(1),
            Event::Scalar(_, _, 0, None) => (),
            Event::Alias(_)
            | Event::MappingStart(..)
            | Event::SequenceStart(..)
            | Event::Scalar(..) => {
                return Err(AgentSpecError::invalid(
                    "YAML anchors, aliases and tags are not allowed",
                ));
            }
            _ => (),
        }
    }
    let docs = YamlLoader::load_from_str(text).map_err(AgentSpecError::invalid)?;
    let [doc] = docs.as_slice() else {
        return Err(AgentSpecError::invalid("expected one YAML document"));
    };
    if !string_keys(doc) {
        return Err(AgentSpecError::invalid("YAML keys must be strings"));
    }
    Ok(crate::skill::yaml_to_json(doc))
}
fn string_keys(v: &Yaml) -> bool {
    match v {
        Yaml::Hash(h) => h
            .iter()
            .all(|(k, v)| matches!(k, Yaml::String(_)) && string_keys(v)),
        Yaml::Array(a) => a.iter().all(string_keys),
        _ => true,
    }
}
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(UniqueVisitor).map(Self)
    }
}
struct UniqueVisitor;
impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            items.push(v);
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut obj = JsonObject::new();
        while let Some((k, Unique(v))) = map.next_entry::<String, Unique>()? {
            if obj.insert(k, v).is_some() {
                return Err(de::Error::custom("duplicate JSON key"));
            }
        }
        Ok(Value::Object(obj))
    }
}
