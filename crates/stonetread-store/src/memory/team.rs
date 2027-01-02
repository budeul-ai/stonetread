//! One revision protects task state and all its pending deliveries.
use super::{MemoryStore, request};
use stonetread_core::{
    EventPlan, ExecutionScope, NewRun, RunRequested, StoreFuture, TeamMessage, TeamRecord,
    TeamStore, ThreadId, ThreadNews,
};

impl TeamStore for MemoryStore {
    fn team<'a>(&'a self, root: &'a str) -> StoreFuture<'a, Option<TeamRecord>> {
        Box::pin(async move { Ok(self.world().teams.get(root).cloned()) })
    }

    fn teams_by_root<'a>(&'a self, roots: &'a [String]) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            let world = self.world();
            Ok(roots
                .iter()
                .filter_map(|r| world.teams.get(r).cloned())
                .collect())
        })
    }

    fn teams_by_thread<'a>(
        &'a self,
        threads: &'a [ThreadId],
        after: Option<(&'a ThreadId, &'a str)>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            let world = self.world();
            let mut rows: Vec<_> = world
                .teams
                .values()
                .filter(|row| {
                    threads.binary_search(&row.thread).is_ok()
                        && after.is_none_or(|cursor| (&row.thread, row.root.as_str()) > cursor)
                })
                .collect();
            rows.sort_unstable_by(|a, b| a.thread.cmp(&b.thread).then_with(|| a.root.cmp(&b.root)));
            Ok(rows.into_iter().take(limit as usize).cloned().collect())
        })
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
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunRef, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move { self.save_team_revision(record, news, plan, origin, None, None) })
    }

    fn save_team_with_steer<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        steer: stonetread_core::TeamSteer<'a>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let key = crate::receipt::Control::steer(steer)?;
            self.save_team_revision(record, news, plan, None, None, Some(&key))
        })
    }

    fn save_team_with_message<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        result: Option<TeamMessage<'a>>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move { self.save_team_revision(record, news, plan, None, result, None) })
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
                    crate::checks::team_owner(&link, &request, owner)?;
                    tx.rows.parent = Some(parent);
                    request::request_in(tx, request, plan).map(Some)
                })
            })
        })
    }
}

impl MemoryStore {
    fn save_team_revision(
        &self,
        mut record: TeamRecord,
        mut news: Vec<ThreadNews>,
        plan: EventPlan<'_>,
        origin: Option<(&stonetread_core::RunRef, u32)>,
        result: Option<TeamMessage<'_>>,
        control: Option<&crate::receipt::Control>,
    ) -> stonetread_core::Result<bool> {
        crate::checks::team_record(&record)?;
        if let Some(change) = result {
            crate::checks::team_message(&record, change)?;
        }
        self.with(|world, now| {
            let scope = ExecutionScope::from(&record.thread);
            // Stop and cleanup revisions are still needed after archival.
            if let Err(error) = request::refuse_closed(world, &scope)
                && (record.version == 0
                    || result.is_some()
                    || control.is_some()
                    || error.code() != stonetread_core::ErrorCode::ThreadArchived)
            {
                return Err(error);
            }
            if let Some(key) = control
                && key.replayed(
                    world
                        .scopes
                        .get(&scope)
                        .and_then(|s| s.rows.receipts.get(&key.key)),
                )?
            {
                return Ok(true);
            }
            // Only a live writer may retry a revision conflict.
            let mut launch = None;
            if let Some((run, attempt)) = origin {
                if run.scope != scope && (run.conversation_id().is_some() || record.version == 0) {
                    request::refuse_closed(world, &run.scope)?;
                }
                let row = world
                    .scopes
                    .get(&run.scope)
                    .and_then(|s| s.rows.run(&run.run_id));
                match crate::checks::team_writer(&record, row, attempt, now)? {
                    crate::checks::TeamWrite::Change => {}
                    crate::checks::TeamWrite::Replay => return Ok(false),
                    crate::checks::TeamWrite::Bind(call) => launch = Some((run, call)),
                }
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
            if let Some(TeamMessage::Question { seq, .. }) = result
                && world
                    .scopes
                    .get(&scope)
                    .map_or(0, |s| s.rows.last_message_seq)
                    .checked_add(1)
                    != Some(seq)
            {
                return Ok(false);
            }
            let ((), mut changes) = world.stage(&scope, now, |tx| {
                if let Some(change) = result {
                    let stored = match change {
                        TeamMessage::Question { message, .. } => {
                            tx.store_message(message.clone(), None)?
                        }
                        TeamMessage::Answer(message) => tx.store_server_message(message.clone())?,
                    }
                    .ok_or_else(crate::checks::duplicate_task_message)?;
                    news.push(ThreadNews::Messages {
                        messages: vec![stored],
                    });
                }
                if let Some(key) = control {
                    std::sync::Arc::make_mut(&mut tx.rows.receipts)
                        .insert(key.key.clone(), key.entry());
                }
                if !news.is_empty() {
                    tx.tell(plan, news)?;
                }
                Ok(())
            })?;
            if let Some((run, call)) = launch {
                world.bind_launch(&scope, &mut changes, run, call, record.root.clone())?;
            }
            world.commit(&scope, changes);
            record.version += 1;
            world.teams.insert(record.root.clone(), record);
            Ok(true)
        })
    }
}
