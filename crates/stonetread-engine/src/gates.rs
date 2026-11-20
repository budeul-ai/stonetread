//! Combining a tool's (or toolset's) own gate with the application's gate (runtime.md "gate는
//! 셋이다"; permissions.md "gate는 셋이고, 더 엄한 쪽이 이긴다"). A pure function.

use stonetread_core::{Ask, GateDecision, GateError, check_grant_key};

use crate::sentences::{CANNOT_ASK, PERMISSION_NOT_CHECKED};

/// What the gates decided for one call.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Decision {
    /// Run it.
    Open,
    /// Ask a person first: an approval, or (`input`) a gate's input.
    Ask { input: bool, ask: Ask, joint: bool },
    /// Refuse it, with the reason the model reads.
    Deny(String),
}

/// The stricter of the two gates wins. `app` is `None` when there is no
/// application gate, or when the own gate refused and it was not called. `may_ask` is false for
/// client tools and the framework's tools, whose own gate is `Open`.
pub(crate) fn combine(
    own: GateDecision,
    app: Option<std::result::Result<GateDecision, GateError>>,
    may_ask: bool,
) -> Decision {
    // Checked first, on every gate result given: a gate that offers a key that is not a key
    // has failed, and a gate that fails refuses (runtime.md "gate가 실패하면 거절이다").
    let offers_a_bad_key = |gate: &GateDecision| match gate {
        GateDecision::Approval(ask) | GateDecision::Input(ask) => ask
            .offer()
            .is_some_and(|offer| check_grant_key(&offer.key).is_err()),
        GateDecision::Open | GateDecision::Deny(_) => false,
    };
    if offers_a_bad_key(&own) || matches!(&app, Some(Ok(gate)) if offers_a_bad_key(gate)) {
        return Decision::Deny(PERMISSION_NOT_CHECKED.to_owned());
    }
    if let GateDecision::Deny(reason) = own {
        return Decision::Deny(reason);
    }
    let app = match app {
        None => None,
        Some(Err(_)) => return Decision::Deny(PERMISSION_NOT_CHECKED.to_owned()),
        Some(Ok(GateDecision::Deny(reason))) => return Decision::Deny(reason),
        Some(Ok(gate)) => Some(gate),
    };
    if !may_ask && app.as_ref().is_some_and(GateDecision::asks) {
        return Decision::Deny(CANNOT_ASK.to_owned());
    }
    match (own, app.unwrap_or(GateDecision::Open)) {
        (GateDecision::Approval(own), GateDecision::Approval(app)) => joined(own, &app, false),
        (GateDecision::Input(own), GateDecision::Input(app)) => {
            if own.response_schema != app.response_schema {
                return Decision::Deny(
                    "the tool and application require incompatible input schemas".into(),
                );
            }
            joined(own, &app, true)
        }
        (GateDecision::Input(input), GateDecision::Approval(approval))
        | (GateDecision::Approval(approval), GateDecision::Input(input)) => {
            joined(input, &approval, true)
        }
        (GateDecision::Approval(ask), GateDecision::Open)
        | (GateDecision::Open, GateDecision::Approval(ask)) => Decision::Ask {
            input: false,
            ask,
            joint: false,
        },
        (GateDecision::Input(ask), GateDecision::Open)
        | (GateDecision::Open, GateDecision::Input(ask)) => Decision::Ask {
            input: true,
            ask,
            joint: false,
        },
        (GateDecision::Deny(reason), _) | (_, GateDecision::Deny(reason)) => Decision::Deny(reason),
        (GateDecision::Open, GateDecision::Open) => Decision::Open,
    }
}

/// The one answer must address both prompts. A reusable grant can replace that
/// answer only when both gates offer the same terms.
fn joined(mut ask: Ask, other: &Ask, input: bool) -> Decision {
    if ask.message != other.message {
        ask.message.push('\n');
        ask.message.push_str(&other.message);
    }
    if input || ask.offer() != other.offer() {
        ask.remember = None;
    }
    ask.expires_in = match (ask.expires_in, other.expires_in) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    Decision::Ask {
        input,
        ask,
        joint: true,
    }
}

/// A grant matched by lookup already has the right scope, account and requester.
pub(crate) fn grant_covers(
    joint: bool,
    offer: &stonetread_core::RememberOffer,
    grant: &stonetread_core::Grant,
) -> bool {
    !joint
        || ((!grant.any_requester || offer.any_requester)
            && offer.expires_in.is_none_or(|ttl| {
                grant
                    .expires_at
                    .and_then(|until| std::time::Duration::try_from(until - grant.created_at).ok())
                    .is_some_and(|lifetime| lifetime <= ttl)
            }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(decision: &Decision) -> (bool, &str) {
        match decision {
            Decision::Ask { input, ask, .. } => (*input, ask.message.as_str()),
            other => panic!("not a question: {other:?}"),
        }
    }

    #[test]
    fn the_tools_refusal_wins_and_the_app_gate_is_not_called() {
        // The engine does not call the application's gate after a refusal: it passes none.
        assert_eq!(
            combine(GateDecision::deny("no"), None, true),
            Decision::Deny("no".into())
        );
    }

    #[test]
    fn a_failing_app_gate_refuses_with_permission_not_checked() {
        let decision = combine(GateDecision::Open, Some(Err(GateError::new("down"))), true);
        assert_eq!(decision, Decision::Deny(PERMISSION_NOT_CHECKED.into()));
        let decision = combine(
            GateDecision::approval("ok?"),
            Some(Err(GateError::new("down"))),
            true,
        );
        assert_eq!(decision, Decision::Deny(PERMISSION_NOT_CHECKED.into()));
    }

    #[test]
    fn the_app_gates_refusal_wins() {
        let decision = combine(
            GateDecision::approval("ok?"),
            Some(Ok(GateDecision::deny("app says no"))),
            true,
        );
        assert_eq!(decision, Decision::Deny("app says no".into()));
    }

    #[test]
    fn the_app_gate_can_only_refuse_a_client_or_framework_tool() {
        let decision = combine(
            GateDecision::Open,
            Some(Ok(GateDecision::approval("ok?"))),
            false,
        );
        assert_eq!(decision, Decision::Deny(CANNOT_ASK.into()));
        let decision = combine(GateDecision::Open, Some(Ok(GateDecision::Open)), false);
        assert_eq!(decision, Decision::Open);
    }

    #[test]
    fn both_gates_must_offer_the_same_grant_to_skip_the_person() {
        let own = GateDecision::approval("tool?").remember("send");
        let Decision::Ask { input, ask, .. } =
            combine(own.clone(), Some(Ok(GateDecision::approval("app?"))), true)
        else {
            panic!("one fresh approval was required");
        };
        assert!(!input);
        assert_eq!(ask.message, "tool?\napp?");
        assert!(ask.offer().is_none());
        let Decision::Ask { ask, .. } = combine(own.clone(), Some(Ok(own)), true) else {
            panic!("a remembered approval was offered");
        };
        assert_eq!(ask.offer().map(|offer| offer.key.as_str()), Some("send"));
        let decision = combine(
            GateDecision::approval("tool?"),
            Some(Ok(GateDecision::input("which?", serde_json::json!({})))),
            true,
        );
        assert_eq!(asks(&decision), (true, "which?\ntool?"));
    }

    #[test]
    fn an_open_tool_asks_with_the_app_gates_question() {
        let decision = combine(
            GateDecision::Open,
            Some(Ok(GateDecision::approval("app?"))),
            true,
        );
        assert_eq!(asks(&decision), (false, "app?"));
        let decision = combine(
            GateDecision::Open,
            Some(Ok(GateDecision::input("which?", serde_json::json!({})))),
            true,
        );
        assert_eq!(asks(&decision), (true, "which?"));
    }

    #[test]
    fn two_opens_run() {
        assert_eq!(
            combine(GateDecision::Open, Some(Ok(GateDecision::Open)), true),
            Decision::Open
        );
        assert_eq!(combine(GateDecision::Open, None, true), Decision::Open);
    }

    #[test]
    fn input_doubles_as_approval() {
        let decision = combine(
            GateDecision::input("which?", serde_json::json!({})),
            Some(Ok(GateDecision::approval("app?"))),
            true,
        );
        assert_eq!(asks(&decision), (true, "which?\napp?"));
    }

    #[test]
    fn an_invalid_remember_key_from_either_gate_is_a_gate_failure() {
        let own = GateDecision::approval("ok?").remember("has space");
        assert_eq!(
            combine(own, None, true),
            Decision::Deny(PERMISSION_NOT_CHECKED.into())
        );
        let app = GateDecision::approval("ok?").remember("k".repeat(129));
        assert_eq!(
            combine(GateDecision::approval("tool?"), Some(Ok(app)), true),
            Decision::Deny(PERMISSION_NOT_CHECKED.into())
        );
    }
}
