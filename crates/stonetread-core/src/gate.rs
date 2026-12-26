//! Gates: what stands between a model's tool call and the tool running (runtime.md "gate와
//! 승인"; api.md "도구", "권한"; permissions.md Q1, Q2, Q5).
//!
//! A tool's gate, a toolset's gate and the application's gate each return a [`PermissionDecision`]. The
//! rule that combines them ("더 엄한 쪽이 이긴다") is the engine's.

use std::time::Duration;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::error::GateError;
use crate::id::Author;
use crate::policy::option_duration_millis;
use crate::question::{Answer, PendingQuestion};
use crate::tool::{ToolCall, ToolContext};

mod approval;
pub use approval::Approval;
mod inventory;
pub use inventory::{PermissionInfo, PermissionMode, PermissionSource, RememberInfo};

/// The permission decision a gate returns for one tool call. The engine combines the
/// decisions from the applicable gates before it starts the tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    /// This gate permits the call to proceed.
    Open,
    /// A person has to approve first. A blocking question.
    Approval(Ask),
    /// A person has to give input first; the tool runs with it (`cx.input()`). A blocking
    /// question.
    Input(Ask),
    /// The call does not run and nobody is asked; the reason is the call's result.
    Deny(String),
}

/// Compatibility name for [`PermissionDecision`].
pub use PermissionDecision as GateDecision;

/// What a person is asked.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Ask {
    /// The question, for a person to read.
    pub message: String,
    /// A JSON Schema for the answer. Input only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_schema: Option<serde_json::Value>,
    /// What the answer may remember. Approval only. An offer whose key is empty is not
    /// complete (`.any_requester()` or `.remember_expires_in(d)` came first, and
    /// `.remember(key)` has not): it offers nothing. [`Ask::offer`] reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<RememberOffer>,
    /// How long the question stays open. `None`: the Runtime's `question_timeout`.
    #[serde(
        default,
        with = "option_duration_millis",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_in: Option<Duration>,
}

/// What an approval offers to remember (api.md "승인을 기억하기").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RememberOffer {
    /// The grant key. Tools that give the same key share one consent.
    pub key: String,
    /// Largest scope the person can select when answering this question.
    #[serde(default, skip_serializing_if = "Remember::is_thread")]
    pub upto: Remember,
    /// The remembered approval covers anyone who asks, not only the requester of the asking run.
    #[serde(default)]
    pub any_requester: bool,
    /// How long the remembered approval lives. `None`: no end.
    #[serde(
        default,
        with = "option_duration_millis",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_in: Option<Duration>,
}

impl Ask {
    /// A question for a person to read, with nothing else set: no answer schema, no offer to
    /// remember, the Runtime's `question_timeout`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }

    /// A JSON Schema for the answer. Input only.
    #[must_use]
    pub fn response_schema(mut self, schema: serde_json::Value) -> Self {
        self.response_schema = Some(schema);
        self
    }

    /// What the answer may remember. Approval only.
    #[must_use]
    pub fn remember(mut self, offer: RememberOffer) -> Self {
        self.remember = Some(offer);
        self
    }

    /// How long the question stays open.
    #[must_use]
    pub fn expires_in(mut self, d: Duration) -> Self {
        self.expires_in = Some(d);
        self
    }

    /// What the answer may remember: the offer, when it has a key.
    #[must_use]
    pub fn offer(&self) -> Option<&RememberOffer> {
        self.remember.as_ref().filter(|offer| !offer.key.is_empty())
    }
}

impl RememberOffer {
    /// An offer to remember the approval under `key`: for the requester of the asking run
    /// only, with no end.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            upto: Remember::Thread,
            any_requester: false,
            expires_in: None,
        }
    }

    /// Limit the scope of a new answer. This does not change stored grant matching.
    #[must_use]
    pub fn upto(mut self, scope: Remember) -> Self {
        self.upto = scope;
        self
    }

    /// Whether an approving answer may remember this offer with the given scope.
    #[must_use]
    pub fn allows(&self, scope: Remember) -> bool {
        if self.is_resource() {
            return scope == Remember::Thread && self.valid_resource_terms();
        }
        !self.key.is_empty() && (scope == Remember::Thread || self.upto == Remember::Always)
    }

    /// The remembered approval covers anyone who asks.
    #[must_use]
    pub fn any_requester(mut self) -> Self {
        self.any_requester = true;
        self
    }

    /// How long the remembered approval lives.
    #[must_use]
    pub fn expires_in(mut self, d: Duration) -> Self {
        self.expires_in = Some(d);
        self
    }
}

impl PermissionDecision {
    /// Asks a person to approve, with this message.
    pub fn approval(message: impl Into<String>) -> Self {
        Self::Approval(Ask {
            message: message.into(),
            ..Ask::default()
        })
    }

    /// Asks a person for input that follows `response_schema`.
    pub fn input(message: impl Into<String>, response_schema: serde_json::Value) -> Self {
        Self::Input(Ask {
            message: message.into(),
            response_schema: Some(response_schema),
            ..Ask::default()
        })
    }

    /// Refuses the call without asking.
    pub fn deny(reason: impl Into<String>) -> Self {
        Self::Deny(reason.into())
    }

    /// Offers to remember the approval under `key`. Only an approval offers anything: on an
    /// input, an open gate or a refusal this changes nothing.
    #[must_use]
    pub fn remember(mut self, key: impl Into<String>) -> Self {
        if let Some(offer) = self.offer_mut() {
            offer.key = key.into();
        }
        self
    }

    /// Largest scope to offer with `remember`. Defaults to this execution scope.
    #[must_use]
    pub fn upto(mut self, scope: Remember) -> Self {
        if let Some(offer) = self.offer_mut() {
            offer.upto = scope;
        }
        self
    }

    /// The remembered approval covers anyone who asks. On an approval, kept whether it comes
    /// before or after `.remember(key)`; changes nothing on another gate.
    #[must_use]
    pub fn any_requester(mut self) -> Self {
        if let Some(offer) = self.offer_mut() {
            offer.any_requester = true;
        }
        self
    }

    /// How long the remembered approval lives. On an approval, kept whether it comes before or
    /// after `.remember(key)`; changes nothing on another gate.
    #[must_use]
    pub fn remember_expires_in(mut self, d: Duration) -> Self {
        if let Some(offer) = self.offer_mut() {
            offer.expires_in = Some(d);
        }
        self
    }

    /// How long the question stays open. Approval and input; changes nothing otherwise.
    #[must_use]
    pub fn expires_in(mut self, d: Duration) -> Self {
        if let Self::Approval(ask) | Self::Input(ask) = &mut self {
            ask.expires_in = Some(d);
        }
        self
    }

    /// Whether a person is asked: an approval or an input.
    #[must_use]
    pub fn asks(&self) -> bool {
        matches!(self, Self::Approval(_) | Self::Input(_))
    }

    /// The approval's offer, made empty (no key yet) when there is none.
    fn offer_mut(&mut self) -> Option<&mut RememberOffer> {
        match self {
            Self::Approval(ask) => Some(ask.remember.get_or_insert_with(|| RememberOffer::new(""))),
            _ => None,
        }
    }
}

/// How far an approving answer is remembered: in this thread, or in every thread.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum Remember {
    /// Keep allowing this in this thread.
    #[default]
    Thread,
    /// Keep allowing this in every thread.
    Always,
}

impl Remember {
    #[allow(clippy::trivially_copy_pass_by_ref)] // serde skip_serializing_if borrows the field.
    fn is_thread(&self) -> bool {
        *self == Self::Thread
    }

    /// `"thread"` or `"always"`, as an AG-UI `resume` value carries it.
    pub(crate) fn as_str(self) -> &'static str {
        self.into()
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// The application's gate (Runtime `.gate(f)`): every tool call passes it, and it may only
/// tighten.
pub type AppGateFn = dyn Fn(
        ToolCall,
        ToolContext,
    ) -> BoxFuture<'static, std::result::Result<PermissionDecision, GateError>>
    + Send
    + Sync;

/// Check visibility separately from the policy on an actual answer.
pub type MayViewQuestionFn = dyn Fn(&PendingQuestion, &Author) -> BoxFuture<'static, std::result::Result<bool, GateError>>
    + Send
    + Sync;

/// Who may answer a question (Runtime `.may_answer(f)`).
pub type MayAnswerFn = dyn Fn(
        &PendingQuestion,
        &Answer,
        &Author,
    ) -> BoxFuture<'static, std::result::Result<bool, GateError>>
    + Send
    + Sync;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_carries_its_reason() {
        assert_eq!(
            PermissionDecision::deny("한 번에 1,000만 원을 넘게 보낼 수 없다"),
            PermissionDecision::Deny("한 번에 1,000만 원을 넘게 보낼 수 없다".into())
        );
        assert!(!PermissionDecision::deny("no").asks());
    }

    #[test]
    fn remember_applies_only_to_an_approval() {
        let PermissionDecision::Approval(ask) =
            PermissionDecision::approval("push?").remember("github.push")
        else {
            unreachable!()
        };
        assert_eq!(
            ask.remember,
            Some(RememberOffer {
                key: "github.push".into(),
                upto: Remember::Thread,
                any_requester: false,
                expires_in: None,
            })
        );
        let PermissionDecision::Input(ask) =
            PermissionDecision::input("which?", serde_json::json!({})).remember("k")
        else {
            unreachable!()
        };
        assert_eq!(ask.remember, None);
        assert_eq!(
            PermissionDecision::Open.remember("k"),
            PermissionDecision::Open
        );
        assert_eq!(
            PermissionDecision::deny("no").remember("k"),
            PermissionDecision::deny("no")
        );
    }

    #[test]
    fn any_requester_and_remember_expires_in_need_remember() {
        let day = Duration::from_hours(24);
        // Without a key nothing is offered.
        let PermissionDecision::Approval(ask) = PermissionDecision::approval("push?")
            .any_requester()
            .remember_expires_in(day)
        else {
            unreachable!()
        };
        assert_eq!(ask.offer(), None);
        let PermissionDecision::Approval(ask) = PermissionDecision::approval("push?")
            .remember("github.push")
            .any_requester()
            .remember_expires_in(day)
        else {
            unreachable!()
        };
        let offer = ask.remember.unwrap();
        assert!(offer.any_requester);
        assert_eq!(offer.expires_in, Some(day));
    }

    #[test]
    fn the_gate_builders_give_the_same_gate_in_any_order() {
        let day = Duration::from_hours(24);
        let hour = Duration::from_hours(1);
        let expected = PermissionDecision::approval("push?")
            .remember("github.push")
            .any_requester()
            .remember_expires_in(day)
            .expires_in(hour);
        for gate in [
            PermissionDecision::approval("push?")
                .any_requester()
                .remember("github.push")
                .remember_expires_in(day)
                .expires_in(hour),
            PermissionDecision::approval("push?")
                .remember_expires_in(day)
                .any_requester()
                .expires_in(hour)
                .remember("github.push"),
            PermissionDecision::approval("push?")
                .expires_in(hour)
                .remember_expires_in(day)
                .remember("github.push")
                .any_requester(),
        ] {
            assert_eq!(gate, expected);
        }
        let PermissionDecision::Approval(ask) = expected else {
            unreachable!()
        };
        assert_eq!(
            ask.offer(),
            Some(&RememberOffer {
                key: "github.push".into(),
                upto: Remember::Thread,
                any_requester: true,
                expires_in: Some(day),
            })
        );
        // Only an approval offers anything.
        let input = PermissionDecision::input("which?", serde_json::json!({}));
        assert_eq!(
            input
                .clone()
                .any_requester()
                .remember("k")
                .remember_expires_in(day),
            input
        );
    }

    #[test]
    fn expires_in_applies_to_approval_and_input() {
        let hour = Duration::from_hours(1);
        let PermissionDecision::Approval(ask) =
            PermissionDecision::approval("send?").expires_in(hour)
        else {
            unreachable!()
        };
        assert_eq!(ask.expires_in, Some(hour));
        let PermissionDecision::Input(ask) =
            PermissionDecision::input("which?", serde_json::json!({})).expires_in(hour)
        else {
            unreachable!()
        };
        assert_eq!(ask.expires_in, Some(hour));
        assert_eq!(
            PermissionDecision::Open.expires_in(hour),
            PermissionDecision::Open
        );
        assert_eq!(
            PermissionDecision::deny("no").expires_in(hour),
            PermissionDecision::deny("no")
        );
    }

    #[test]
    fn asks_is_true_for_approval_and_input() {
        assert!(PermissionDecision::approval("send?").asks());
        assert!(PermissionDecision::input("which?", serde_json::json!({})).asks());
        assert!(!PermissionDecision::Open.asks());
        assert!(!PermissionDecision::deny("no").asks());
    }

    #[test]
    fn a_gate_round_trips_through_json() {
        let gate = PermissionDecision::approval("push?")
            .remember("github.push")
            .remember_expires_in(Duration::from_secs(60))
            .expires_in(Duration::from_secs(600));
        let json = serde_json::to_value(&gate).unwrap();
        assert_eq!(json["approval"]["expires_in"], 600_000);
        let restored: PermissionDecision =
            serde_json::from_value::<crate::GateDecision>(json).unwrap();
        assert_eq!(restored, gate);
    }

    #[test]
    fn an_ask_and_a_remember_offer_built_with_setters_equal_the_literal() {
        let offer = RememberOffer::new("calendar.write")
            .any_requester()
            .expires_in(Duration::from_hours(1));
        assert_eq!(
            offer,
            RememberOffer {
                key: "calendar.write".into(),
                upto: Remember::Thread,
                any_requester: true,
                expires_in: Some(Duration::from_hours(1)),
            }
        );
        assert_eq!(
            Ask::new("일정을 바꿀까요?")
                .response_schema(serde_json::json!({ "type": "object" }))
                .remember(offer.clone())
                .expires_in(Duration::from_mins(5)),
            Ask {
                message: "일정을 바꿀까요?".into(),
                response_schema: Some(serde_json::json!({ "type": "object" })),
                remember: Some(offer),
                expires_in: Some(Duration::from_mins(5)),
            }
        );
        assert_eq!(
            Ask::new("ok?"),
            Ask {
                message: "ok?".into(),
                ..Ask::default()
            }
        );
    }
}
