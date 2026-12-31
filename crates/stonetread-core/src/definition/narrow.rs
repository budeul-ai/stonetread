use crate::{
    Author, Error, PermissionDecision, RunStart, ToolContext, Toolset, ToolsetCall,
    ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetPolicy, ToolsetTool,
};
use futures::future::BoxFuture;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::Arc};

pub(super) struct Narrowed {
    pub inner: Arc<dyn Toolset>,
    pub members: Option<BTreeSet<String>>,
    pub additional: BTreeSet<String>,
    pub approval: bool,
}
impl Narrowed {
    fn allows(&self, name: &str) -> bool {
        self.members.as_ref().is_none_or(|m| m.contains(name)) || self.additional.contains(name)
    }
}
impl Toolset for Narrowed {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn selected_members(&self) -> Option<BTreeSet<String>> {
        self.members
            .as_ref()
            .map(|members| members.union(&self.additional).cloned().collect())
            .or_else(|| self.inner.selected_members())
    }
    fn account(&self) -> Option<&str> {
        self.inner.account()
    }
    fn account_owner(&self) -> Option<&Author> {
        self.inner.account_owner()
    }
    fn target(&self) -> Option<&crate::ToolTarget> {
        self.inner.target()
    }
    fn check_policy(&self) -> crate::Result<()> {
        self.inner.check_policy()
    }
    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        self.inner.declared_policy()
    }
    fn requires_approval(&self) -> bool {
        self.approval || self.inner.requires_approval()
    }
    fn allows_unknown_retry(&self) -> bool {
        self.inner.allows_unknown_retry()
    }
    fn allows_unknown_retry_for(&self, member: &str) -> bool {
        self.inner.allows_unknown_retry_for(member)
    }
    fn policy_fingerprint(&self) -> crate::Result<String> {
        let params = (
            self.inner.policy_fingerprint()?,
            &self.members,
            self.approval,
        );
        let bytes = if self.additional.is_empty() {
            serde_json::to_vec(&params)
        } else {
            serde_json::to_vec(&(params, &self.additional))
        }
        .map_err(|e| Error::invalid_argument(e.to_string()))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }
    fn gate(
        &self,
        t: &ToolsetTool,
        args: &serde_json::Value,
        cx: &ToolContext,
    ) -> PermissionDecision {
        self.inner.gate(t, args, cx)
    }
    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async move {
            let mut list = self.inner.list_tools(start).await?;
            list.tools.retain(|t| self.allows(t.name()));
            Ok(list)
        })
    }
    fn check_listing(&self, tools: &[ToolsetTool]) -> crate::Result<()> {
        self.inner.check_listing(tools)?;
        if let Some(names) = &self.members
            && let Some(missing) = names.iter().find(|n| !tools.iter().any(|t| t.name() == *n))
        {
            return Err(Error::invalid_argument(format!(
                "toolset {} does not offer {missing}",
                self.name()
            )));
        }
        Ok(())
    }
    fn call<'a>(
        &'a self,
        c: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        if !self.allows(&c.tool) {
            return Box::pin(async {
                Err(ToolsetCallError::ToolChanged(
                    "member is not selected".into(),
                ))
            });
        }
        self.inner.call(c, cx)
    }
}
