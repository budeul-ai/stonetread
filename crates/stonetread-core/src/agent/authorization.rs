//! One policy per worker, checked separately in each assembly attempt.
use super::{Agent, BoxFuture, ResolveError, RunStart};
use crate::{
    ModelRegistry,
    definition::{AgentResources, ModelRef},
};

#[doc(hidden)]
pub type AgentPolicyFn =
    dyn Fn(RunStart, AgentResources) -> BoxFuture<'static, Result<(), ResolveError>> + Send + Sync;

fn selected(models: &ModelRegistry, name: &str) -> Result<ModelRef, ResolveError> {
    let model = models.resolve(name)?;
    Ok(ModelRef::Named {
        provider: model.provider.name().to_owned(),
        name: model.model,
    })
}

fn unavailable() -> ResolveError {
    ResolveError::new("agent assembly is unavailable")
}

impl RunStart {
    // Source data is installed before checking any resources and is sealed for the
    // policy, layer and eventual providers. A new attempt always gets a new slot.
    #[doc(hidden)]
    pub fn freeze_assembly(&self) -> Result<(), ResolveError> {
        self.assembly
            .upgrade()
            .ok_or_else(unavailable)?
            .lock()
            .map_err(|_| unavailable())?
            .frozen = true;
        Ok(())
    }

    #[doc(hidden)]
    pub async fn authorize_agent(
        &self,
        agent: &Agent,
        models: &ModelRegistry,
    ) -> Result<(), ResolveError> {
        let mut resources = {
            let owned = self.assembly.upgrade().ok_or_else(unavailable)?;
            let mut slot = owned.lock().map_err(|_| unavailable())?;
            slot.frozen = true;
            if slot.policy.is_none() {
                return Ok(());
            }
            slot.approved.last().cloned().unwrap_or_default()
        };
        resources.include_agent(agent);
        resources.model = if agent.is_tool_only() || self.tool_invocation().is_some() {
            None
        } else {
            Some(selected(models, agent.model())?)
        };
        self.authorize_resources(&resources, models).await
    }

    #[doc(hidden)]
    pub async fn authorize_resources(
        &self,
        resources: &AgentResources,
        models: &ModelRegistry,
    ) -> Result<(), ResolveError> {
        let owned = self.assembly.upgrade().ok_or_else(unavailable)?;
        let Some(check) = owned.lock().map_err(|_| unavailable())?.policy.clone() else {
            return Ok(());
        };
        let mut current = resources.clone();
        if self.tool_invocation().is_some() {
            current.model = None;
        }
        // The restored model can receive the old conversation with today's
        // bindings. Check that combination as well as the new declaration.
        let restored = self
            .restored_model()
            .filter(|_| current.model.is_some())
            .map(|name| selected(models, name))
            .transpose()?;
        let pinned = restored
            .filter(|m| current.model.as_ref() != Some(m))
            .map(|model| {
                let mut previous = current.clone();
                previous.model = Some(model);
                previous
            });
        for state in pinned.into_iter().chain([current]) {
            if owned
                .lock()
                .map_err(|_| unavailable())?
                .approved
                .contains(&state)
            {
                continue;
            }
            check(self.clone(), state.clone()).await?;
            owned
                .lock()
                .map_err(|_| unavailable())?
                .approved
                .push(state);
        }
        Ok(())
    }
}
