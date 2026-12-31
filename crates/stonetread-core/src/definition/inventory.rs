//! Borrowed, serializable catalog declarations. No provider calls or account lookups.
use super::ModelRef;
use crate::{AgentKey, PermissionMode, ToolsetPolicy};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use std::collections::{BTreeMap, BTreeSet};

/// Names and declarations available to an editor. Filter by the caller's access
/// before displaying or serializing them. This is not an execution grant.
#[derive(Debug, Serialize)]
pub struct CatalogInventory<'a> {
    pub models: &'a BTreeMap<String, ModelRef>,
    pub tools: Vec<CatalogTool<'a>>,
    pub skills: Vec<CatalogSkill<'a>>,
    pub toolsets: Vec<CatalogToolset<'a>>,
    /// Registered logical names. No per-request lead or identity is included.
    pub background_agents: &'a BTreeSet<AgentKey>,
}

/// A local tool or group, registered under one selectable name.
#[derive(Debug, Serialize)]
pub struct CatalogTool<'a> {
    pub name: &'a str,
    pub members: Vec<CatalogMember<'a>>,
    /// Available only through a Skill reference.
    pub skill_only: bool,
}

/// One callable member, including its group prefix when present.
#[derive(Debug, Serialize)]
pub struct CatalogMember<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub permission: Option<PermissionMode>,
}

/// A Skill's declared dependencies, without its instructions or files.
#[derive(Debug, Serialize)]
pub struct CatalogSkill<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub tools: Vec<&'a str>,
    pub toolsets: Vec<&'a str>,
    /// Whether reading this Skill needs approval.
    pub approval: bool,
}

/// A registered toolset. Per-execution providers have no catalog-time policy.
#[derive(Debug)]
pub struct CatalogToolset<'a> {
    pub name: &'a str,
    pub connector: bool,
    pub skill_only: bool,
    pub policy: Option<&'a ToolsetPolicy>,
}

// A shared set may explicitly have no policy (null). A provider's policy
// is unknown until it has been bound, so that field is absent.
impl Serialize for CatalogToolset<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut row =
            serializer.serialize_struct("CatalogToolset", if self.connector { 3 } else { 4 })?;
        row.serialize_field("name", self.name)?;
        row.serialize_field("connector", &self.connector)?;
        row.serialize_field("skill_only", &self.skill_only)?;
        if !self.connector {
            row.serialize_field("policy", &self.policy)?;
        }
        row.end()
    }
}
