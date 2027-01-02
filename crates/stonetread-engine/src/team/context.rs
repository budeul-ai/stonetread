//! Provenance of result-bearing updates in a task's private journal.
use super::{AgentKey, Author, Result, TaskHandle, TaskSnapshot, Team, invalid};
use std::collections::BTreeSet;

impl TaskHandle {
    /// Agent keys to recheck before using this task's reports, in sorted order.
    ///
    /// Includes the task and its delegating ancestors, and the authors of reports
    /// delivered by waiting for children, recursively. Earlier work in the same
    /// instance contributes its received reports to a follow-up. Unread sibling
    /// reports are not included. No prompt, report or resource is returned.
    ///
    /// This describes delegation and returned reports only. It cannot track
    /// arbitrary data copied into instructions, messages or shared storage.
    /// Authenticate the original requester, check the conversation and enforce
    /// current resource access in the application before disclosing data.
    pub async fn context_agents(&self, by: &Author) -> Result<Vec<AgentKey>> {
        let team = self.outcome_team(by).await?;
        let agents = team.context_agents(&self.id)?;
        crate::visibility::ensure_thread(self.inner.store.as_ref(), &self.thread).await?;
        Ok(agents)
    }
}

impl Team {
    pub(super) fn context_agents(&self, id: &str) -> Result<Vec<AgentKey>> {
        let mut agents = BTreeSet::new();
        let mut parent = self.job(id)?.view.parent_id.as_deref();
        let mut ancestors = BTreeSet::new();
        while let Some(key) = parent {
            if !ancestors.insert(key) {
                return Err(invalid("cyclic task ancestry"));
            }
            let view = &self.job(key)?.view;
            agents.insert(view.agent.as_str());
            parent = view.parent_id.as_deref();
        }

        // Traverse only reports delivered to this journal. Inspecting the
        // parent's other reports here would bind unrelated siblings together.
        let mut pending = vec![id];
        let mut seen = BTreeSet::new();
        while let Some(key) = pending.pop() {
            if !seen.insert(key) {
                continue;
            }
            let job = self.job(key)?;
            let view = &job.view;
            agents.insert(view.agent.as_str());
            if view.instance_id != view.id {
                let end = ordinal(view)?;
                for prior in self.jobs.values() {
                    if prior.view.instance_id == view.instance_id && ordinal(&prior.view)? < end {
                        pending.push(&prior.view.id);
                    }
                }
            }
            for child in &job.read {
                let result = &self.job(child)?.view;
                if result.parent_id.as_deref() != Some(key) {
                    return Err(invalid("report from an unrelated task"));
                }
                if result.result.is_some() || result.error.is_some() {
                    pending.push(child);
                }
            }
        }
        agents.into_iter().map(AgentKey::parse).collect()
    }
}

// Child IDs carry the team's admission number, not the identity of
// the delegating parent. Lexicographic ordering fails at the tenth child.
fn ordinal(view: &TaskSnapshot) -> Result<usize> {
    view.id
        .strip_prefix(&view.root_id)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| invalid("invalid child task number"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonetread_core::{Collaboration, TaskStatus};

    #[test]
    fn a_follow_up_keeps_received_reports_without_reading_a_sibling_or_future_turn() {
        let mut team = Team::new(
            "root",
            "lead",
            &Author::user("reader"),
            "check",
            Collaboration::new().max_depth(2),
            100,
        );
        for (id, parent, instance, agent, read) in [
            ("root.1", "root", "root.1", "editor", vec!["root.2"]),
            ("root.2", "root.1", "root.2", "archive", vec![]),
            ("root.3", "root", "root.3", "finance", vec![]),
            ("root.4", "root", "root.1", "editor", vec![]),
            ("root.10", "root", "root.1", "editor", vec!["root.11"]),
            ("root.11", "root.10", "root.11", "index", vec![]),
        ] {
            let mut job = team.job("root").expect("root").clone();
            job.view.id = id.into();
            job.view.instance_id = instance.into();
            job.view.agent = agent.into();
            job.view.parent_id = Some(parent.into());
            job.view.status = TaskStatus::Completed;
            job.view.result = Some("private".into());
            job.read = read.into_iter().map(String::from).collect();
            team.jobs.insert(id.into(), job);
        }
        team.job_mut("root")
            .expect("root")
            .read
            .insert("root.1".into());
        let check = |id, names: &[&str]| {
            let agents = team.context_agents(id).expect("known report sources");
            assert_eq!(
                agents.iter().map(AgentKey::as_str).collect::<Vec<_>>(),
                names
            );
        };
        for id in ["root", "root.1", "root.2", "root.4"] {
            check(id, &["archive", "editor", "lead"]);
        }
        check("root.3", &["finance", "lead"]);
        check("root.10", &["archive", "editor", "index", "lead"]);
        let prior = team.context_agents("root.4").expect("before storage limit");
        team.storage_failure("root");
        let restored: Team =
            serde_json::from_value(serde_json::to_value(team).expect("save")).expect("restore");
        assert_eq!(
            restored
                .context_agents("root.4")
                .expect("after storage limit"),
            prior
        );
    }
}
