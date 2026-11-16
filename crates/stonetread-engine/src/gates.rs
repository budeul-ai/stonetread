//! Combining a tool's (or toolset's) own gate with the application's gate (runtime.md "gate는
//! 셋이다"; permissions.md "gate는 셋이고, 더 엄한 쪽이 이긴다"). A pure function.

use stonetread_core::{Ask, Gate, GateError, check_grant_key};

use crate::sentences::{CANNOT_ASK, PERMISSION_NOT_CHECKED};

/// What the gates decided for one call.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Decision {
    /// Run it.
    Open,
    /// Ask a person first: an approval, or (`input`) a gate's input.
    Ask { input: bool, ask: Ask },
    /// Refuse it, with the reason the model reads.
    Deny(String),
}

/// The stricter of the two gates wins (brief 2.6's table). `app` is `None` when there is no
/// application gate, or when the own gate refused and it was not called. `may_ask` is false for
/// client tools and the framework's tools, whose own gate is `Open`.
pub(crate) fn combine(
    own: Gate,
    app: Option<std::result::Result<Gate, GateError>>,
    may_ask: bool,
) -> Decision {
    // Checked first, on every gate result given: a gate that offers a key that is not a key
    // has failed, and a gate that fails refuses (runtime.md "gate가 실패하면 거절이다"; 7A.55).
    let offers_a_bad_key = |gate: &Gate| match gate {
        Gate::Approval(ask) | Gate::Input(ask) => ask
            .offer()
            .is_some_and(|offer| check_grant_key(&offer.key).is_err()),
        Gate::Open | Gate::Deny(_) => false,
    };
    if offers_a_bad_key(&own) || matches!(&app, Some(Ok(gate)) if offers_a_bad_key(gate)) {
        return Decision::Deny(PERMISSION_NOT_CHECKED.to_owned());
    }
    if let Gate::Deny(reason) = own {
        return Decision::Deny(reason);
    }
    let app = match app {
        None => None,
        Some(Err(_)) => return Decision::Deny(PERMISSION_NOT_CHECKED.to_owned()),
        Some(Ok(Gate::Deny(reason))) => return Decision::Deny(reason),
        Some(Ok(gate)) => Some(gate),
    };
    if !may_ask && app.as_ref().is_some_and(Gate::asks) {
        return Decision::Deny(CANNOT_ASK.to_owned());
    }
    match (own, app) {
        // The own gate's question, one, whatever the application's gate said.
        (Gate::Approval(ask), _) | (Gate::Open, Some(Gate::Approval(ask))) => {
            Decision::Ask { input: false, ask }
        }
        (Gate::Input(ask), _) | (Gate::Open, Some(Gate::Input(ask))) => {
            Decision::Ask { input: true, ask }
        }
        (Gate::Open | Gate::Deny(_), _) => Decision::Open,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(decision: &Decision) -> (bool, &str) {
        match decision {
            Decision::Ask { input, ask } => (*input, ask.message.as_str()),
            other => panic!("not a question: {other:?}"),
        }
    }

    #[test]
    fn the_tools_refusal_wins_and_the_app_gate_is_not_called() {
        // The engine does not call the application's gate after a refusal: it passes none.
        assert_eq!(
            combine(Gate::deny("no"), None, true),
            Decision::Deny("no".into())
        );
    }

    #[test]
    fn a_failing_app_gate_refuses_with_permission_not_checked() {
        let decision = combine(Gate::Open, Some(Err(GateError::new("down"))), true);
        assert_eq!(decision, Decision::Deny(PERMISSION_NOT_CHECKED.into()));
        let decision = combine(
            Gate::approval("ok?"),
            Some(Err(GateError::new("down"))),
            true,
        );
        assert_eq!(decision, Decision::Deny(PERMISSION_NOT_CHECKED.into()));
    }

    #[test]
    fn the_app_gates_refusal_wins() {
        let decision = combine(
            Gate::approval("ok?"),
            Some(Ok(Gate::deny("app says no"))),
            true,
        );
        assert_eq!(decision, Decision::Deny("app says no".into()));
    }

    #[test]
    fn the_app_gate_can_only_refuse_a_client_or_framework_tool() {
        let decision = combine(Gate::Open, Some(Ok(Gate::approval("ok?"))), false);
        assert_eq!(decision, Decision::Deny(CANNOT_ASK.into()));
        let decision = combine(Gate::Open, Some(Ok(Gate::Open)), false);
        assert_eq!(decision, Decision::Open);
    }

    #[test]
    fn the_tools_question_is_asked_once_whatever_the_app_says() {
        for app in [
            Gate::Open,
            Gate::approval("app?"),
            Gate::input("app in?", serde_json::json!({})),
        ] {
            let decision = combine(Gate::approval("tool?"), Some(Ok(app)), true);
            assert_eq!(asks(&decision), (false, "tool?"));
        }
    }

    #[test]
    fn an_open_tool_asks_with_the_app_gates_question() {
        let decision = combine(Gate::Open, Some(Ok(Gate::approval("app?"))), true);
        assert_eq!(asks(&decision), (false, "app?"));
        let decision = combine(
            Gate::Open,
            Some(Ok(Gate::input("which?", serde_json::json!({})))),
            true,
        );
        assert_eq!(asks(&decision), (true, "which?"));
    }

    #[test]
    fn two_opens_run() {
        assert_eq!(
            combine(Gate::Open, Some(Ok(Gate::Open)), true),
            Decision::Open
        );
        assert_eq!(combine(Gate::Open, None, true), Decision::Open);
    }

    #[test]
    fn input_doubles_as_approval() {
        let decision = combine(
            Gate::input("which?", serde_json::json!({})),
            Some(Ok(Gate::approval("app?"))),
            true,
        );
        assert_eq!(asks(&decision), (true, "which?"));
    }

    #[test]
    fn an_invalid_remember_key_from_either_gate_is_a_gate_failure() {
        let own = Gate::approval("ok?").remember("has space");
        assert_eq!(
            combine(own, None, true),
            Decision::Deny(PERMISSION_NOT_CHECKED.into())
        );
        let app = Gate::approval("ok?").remember("k".repeat(129));
        assert_eq!(
            combine(Gate::approval("tool?"), Some(Ok(app)), true),
            Decision::Deny(PERMISSION_NOT_CHECKED.into())
        );
    }
}
