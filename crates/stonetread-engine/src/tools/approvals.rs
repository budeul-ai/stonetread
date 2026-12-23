//! Apply delegated-work restrictions after gate checks and grant lookup.

use stonetread_core::QuestionKind;

use super::{Exit, Live, is_child, read};

/// Every route to human approval goes through the same checks, including a
/// revoked grant and a retry after loss of the worker. The policy fingerprint
/// is that of the original gate, before clipping the displayed offer and TTL.
pub(super) async fn ask_for_call(
    live: &mut Live,
    mut question: stonetread_core::NewQuestion,
) -> Result<Option<crate::ToolOutcomeReason>, Exit> {
    if is_child(live) {
        let policy = &live.approval;
        let available = if let Some(deadline) = policy.deadline_ms {
            let now = read(|| live.store().now()).await?;
            let now = i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX);
            u64::try_from(deadline.saturating_sub(now)).unwrap_or_default()
        } else {
            u64::MAX
        };
        let has_approver = question.body.account_owner.is_some()
            || question.body.requested_by.is_some()
            || live
                .owned
                .engine
                .upgrade()
                .is_some_and(|e| e.questions.has_approval_policy());
        match delegated_timeout(
            policy,
            question.kind,
            question.expires_in,
            available,
            has_approver,
        ) {
            Ok(ttl) => question.expires_in = Some(ttl),
            Err(reason) => {
                tracing::info!(?reason, "delegated call could not ask for approval");
                return Ok(Some(reason));
            }
        }
        if policy.origin.task.is_some() && !policy.reuse_thread_grants {
            question.body.remember = None;
        }
        // Only private work needs an explicit link. Direct questions can reconstruct
        // their origin from the journal and keep their original persisted shape.
        question.body.origin.clone_from(&policy.origin);
    }
    live.pending.questions.push(question);
    Ok(None)
}

fn delegated_timeout(
    policy: &crate::run_loop::ApprovalContext,
    kind: QuestionKind,
    declared: Option<std::time::Duration>,
    available_ms: u64,
    has_approver: bool,
) -> Result<std::time::Duration, crate::ToolOutcomeReason> {
    use crate::ToolOutcomeReason as Reason;
    use std::time::Duration;
    if !policy.ask {
        return Err(Reason::QuestionsDisabled);
    }
    if !has_approver {
        return Err(Reason::NoApprover);
    }
    if policy.limit_hit && kind != QuestionKind::Retry {
        return Err(Reason::QuestionLimit);
    }
    let max_ms = if policy.origin.subagent.is_some() {
        let half = available_ms / 2;
        if half < 60_000 {
            return Err(Reason::InsufficientTime);
        }
        half
    } else {
        available_ms.min(policy.remaining_ms.unwrap_or_default())
    };
    let duration = declared
        .unwrap_or(Duration::from_hours(24))
        .min(Duration::from_millis(max_ms));
    if duration.is_zero() {
        return Err(Reason::InsufficientTime);
    }
    Ok(duration)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolOutcomeReason as Reason;
    use crate::run_loop::ApprovalContext;
    use std::time::Duration;
    use stonetread_core::RunId;

    #[test]
    fn a_delegate_uses_half_the_remaining_parent_time_and_honors_a_shorter_offer() {
        let mut policy = ApprovalContext {
            ask: true,
            ..ApprovalContext::default()
        };
        policy.origin.subagent = Some(RunId::from("worker"));
        let ask =
            |time, expiry| delegated_timeout(&policy, QuestionKind::Approval, expiry, time, true);
        assert_eq!(ask(1_800_000, None), Ok(Duration::from_mins(15)));
        assert_eq!(ask(120_000, None), Ok(Duration::from_mins(1)));
        assert_eq!(ask(119_999, None), Err(Reason::InsufficientTime));
        let short = Duration::from_secs(10);
        assert_eq!(ask(500_000, Some(short)), Ok(short));
    }

    #[test]
    fn a_retry_does_not_override_a_deadline_or_an_unattended_job() {
        let mut policy = ApprovalContext {
            ask: true,
            remaining_ms: Some(1200),
            limit_hit: true,
            ..ApprovalContext::default()
        };
        let ask = |policy: &ApprovalContext, kind, time, approver| {
            delegated_timeout(policy, kind, None, time, approver)
        };
        assert_eq!(
            ask(&policy, QuestionKind::Input, 5000, true),
            Err(Reason::QuestionLimit)
        );
        assert_eq!(
            ask(&policy, QuestionKind::Retry, 5000, true),
            Ok(Duration::from_millis(1200))
        );
        assert_eq!(
            ask(&policy, QuestionKind::Retry, 800, true),
            Ok(Duration::from_millis(800))
        );
        assert_eq!(
            ask(&policy, QuestionKind::Retry, 0, true),
            Err(Reason::InsufficientTime)
        );
        assert_eq!(
            ask(&policy, QuestionKind::Retry, 1000, false),
            Err(Reason::NoApprover)
        );
        policy.ask = false;
        assert_eq!(
            ask(&policy, QuestionKind::Retry, 1000, true),
            Err(Reason::QuestionsDisabled)
        );
    }
}
