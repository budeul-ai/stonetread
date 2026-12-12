//! One revision protects task state and all its pending deliveries.
use super::{MemoryStore, request};
use stonetread_core::{
    EventPlan, ExecutionScope, NewRun, RunRequested, StoreFuture, TeamRecord, TeamStore, ThreadId,
    ThreadNews,
};

impl TeamStore for MemoryStore {
    fn team<'a>(&'a self, root: &'a str) -> StoreFuture<'a, Option<TeamRecord>> {
        Box::pin(async move { Ok(self.world().teams.get(root).cloned()) })
    }

    fn teams<'a>(
        &'a self,
        thread: Option<&'a ThreadId>,
        after: &'a str,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            Ok(self
                .world()
                .teams
                .values()
                .filter(|r| r.root.as_str() > after && thread.map_or(r.active, |t| &r.thread == t))
                .take(limit as usize)
                .cloned()
                .collect())
        })
    }

    fn save_team_checked<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunId, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let origin =
                origin.map(|(id, n)| (stonetread_core::RunRef::new(&record.thread, id), n));
            self.save_team_for_run(record, news, plan, origin.as_ref().map(|(r, n)| (r, *n)))
                .await
        })
    }

    fn save_team_for_run<'a>(
        &'a self,
        mut record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunRef, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            crate::checks::team_record(&record)?;
            self.with(|world, now| {
                let scope = ExecutionScope::from(&record.thread);
                // Stop and cleanup revisions are still needed after archival.
                if let Err(error) = request::refuse_closed(world, &scope)
                    && (record.version == 0
                        || error.code() != stonetread_core::ErrorCode::ThreadArchived)
                {
                    return Err(error);
                }
                // Only a live writer may retry a revision conflict.
                if let Some((run, attempt)) = origin {
                    let row = world
                        .scopes
                        .get(&run.scope)
                        .and_then(|s| s.rows.run(&run.run_id));
                    crate::checks::team_writer(&record, row, attempt, now)?;
                }
                if world
                    .teams
                    .get(&record.root)
                    .map_or(record.version != 0, |old| {
                        old.version != record.version || old.thread != record.thread
                    })
                {
                    return Ok(false);
                }
                world.transact(&scope, now, |tx| {
                    if !news.is_empty() {
                        tx.tell(plan, news)?;
                    }
                    Ok(())
                })?;
                record.version += 1;
                world.teams.insert(record.root.clone(), record);
                Ok(true)
            })
        })
    }

    fn admit_team_run<'a>(
        &'a self,
        request: NewRun,
        version: u64,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<RunRequested>> {
        Box::pin(async move {
            let link = crate::checks::team_link(&request)?.clone();
            let parent = ExecutionScope::from(&link.thread);
            crate::checks::new_run(&request)?;
            self.with(|world, now| {
                request::refuse_closed(world, &parent)?;
                if !world
                    .teams
                    .get(&link.root)
                    .is_some_and(|r| r.version == version && r.active && r.thread == link.thread)
                {
                    return Ok(None);
                }
                let scope = request.scope.clone();
                request::refuse_closed(world, &scope)?;
                world.transact(&scope, now, |tx| {
                    let instance = stonetread_core::RunId::from(&link.instance);
                    let owner = tx.rows.run(&instance).map(|run| &run.request);
                    crate::checks::team_owner(&link, &request.run_id, owner)?;
                    tx.rows.parent = Some(parent);
                    request::request_in(tx, request, plan).map(Some)
                })
            })
        })
    }
}
