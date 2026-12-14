//! Serializable policies describe an offer. Only the evaluated offer enters a question.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Ask, Remember, RememberOffer};
use crate::policy::option_duration_millis;
use crate::{Error, Result, check_grant_key, limits};

mod template;
use template::Template;

/// A reusable approval declaration. The default asks once per call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remember: Option<RememberPolicy>,
    #[serde(
        default,
        with = "option_duration_millis",
        skip_serializing_if = "Option::is_none"
    )]
    expires_in: Option<Duration>,
}

/// What a declaration may offer. `key` can be a literal or an argument template.
/// A by-name declaration is resolved after group names are applied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RememberPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_name: bool,
    #[serde(default, skip_serializing_if = "Remember::is_thread")]
    pub upto: Remember,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_requester: bool,
    #[serde(
        default,
        with = "option_duration_millis",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_in: Option<Duration>,
}

impl Approval {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the automatically generated approval prompt.
    #[must_use]
    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = Some(text.into());
        self
    }

    /// Use a shared literal key or a template, e.g. `push.v1:{repo}`.
    #[must_use]
    pub fn remember(mut self, key: impl Into<String>) -> Self {
        let offer = self.remember.get_or_insert_default();
        offer.key = Some(key.into());
        offer.by_name = false;
        self
    }

    /// Use the final public tool name as the key.
    #[must_use]
    pub fn remember_by_name(mut self) -> Self {
        let offer = self.remember.get_or_insert_default();
        offer.key = None;
        offer.by_name = true;
        self
    }

    /// Let the user choose a scope up to this limit.
    #[must_use]
    pub fn upto(mut self, scope: Remember) -> Self {
        self.remember.get_or_insert_default().upto = scope;
        self
    }

    /// The grant can also apply to other requesters.
    #[must_use]
    pub fn any_requester(mut self) -> Self {
        self.remember.get_or_insert_default().any_requester = true;
        self
    }

    /// Lifetime of the grant from the moment the answer is recorded.
    #[must_use]
    pub fn remember_expires_in(mut self, duration: Duration) -> Self {
        self.remember.get_or_insert_default().expires_in = Some(duration);
        self
    }

    /// Time to answer the question.
    #[must_use]
    pub fn expires_in(mut self, duration: Duration) -> Self {
        self.expires_in = Some(duration);
        self
    }

    /// Check declaration syntax even before a server's input schema is available.
    pub fn validate(&self) -> Result<()> {
        self.check_schema(None)
    }

    pub(crate) fn check_schema(&self, schema: Option<&Value>) -> Result<()> {
        if self
            .message
            .as_ref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(Error::invalid_argument(
                "an approval message cannot be blank",
            ));
        }
        if let Some(duration) = self.expires_in {
            check_duration("approval expiry", duration)?;
        }
        let Some(offer) = &self.remember else {
            return Ok(());
        };
        if let Some(duration) = offer.expires_in {
            check_duration("remember expiry", duration)?;
        }
        match (&offer.key, offer.by_name) {
            (None, true) => Ok(()),
            (Some(key), false) => {
                let template = Template::parse(key)?;
                if let Some(schema) = schema {
                    for name in template.fields() {
                        if schema["properties"].get(name).is_none() {
                            return Err(Error::invalid_argument(format!(
                                "remember refers to unknown argument `{name}`"
                            )));
                        }
                    }
                }
                Ok(())
            }
            _ => Err(Error::invalid_argument(
                "remember requires exactly one of key or by_name",
            )),
        }
    }

    /// `get` returns only public, validated values. An unusable argument removes
    /// only the offer, never the requirement to ask.
    pub(crate) fn ask<'a>(
        &self,
        name: &str,
        default_message: impl FnOnce() -> String,
        get: impl Fn(&str) -> Option<&'a Value>,
    ) -> Ask {
        let remember = self.remember.as_ref().and_then(|policy| {
            let key = if policy.by_name {
                name.to_owned()
            } else {
                Template::parse(policy.key.as_deref()?).ok()?.render(get)?
            };
            check_grant_key(&key).ok()?;
            Some(RememberOffer {
                key,
                upto: policy.upto,
                any_requester: policy.any_requester,
                expires_in: policy.expires_in,
            })
        });
        Ask {
            message: self.message.clone().unwrap_or_else(default_message),
            remember,
            expires_in: self.expires_in,
            ..Ask::default()
        }
    }

    pub(super) fn remember_policy(&self) -> Option<&RememberPolicy> {
        self.remember.as_ref()
    }

    pub(crate) fn auto_message(&self) -> bool {
        self.message.is_none()
    }
}

pub(super) fn matches_key(template: &str, key: &str) -> bool {
    Template::parse(template).is_ok_and(|parsed| parsed.matches_key(key))
}

fn check_duration(what: &str, duration: Duration) -> Result<()> {
    if duration.is_zero() || !duration.subsec_nanos().is_multiple_of(1_000_000) {
        return Err(Error::invalid_argument(format!(
            "{what} must be a positive whole number of milliseconds"
        )));
    }
    limits::check_duration(what, duration)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_policy_roundtrips_without_changing_the_stored_offer() -> Result<()> {
        let policy = Approval::new()
            .upto(Remember::Always)
            .remember("ignored")
            .remember_by_name()
            .remember_expires_in(Duration::from_hours(1))
            .expires_in(Duration::from_secs(30))
            .any_requester();
        policy.validate()?;
        let value = serde_json::to_value(&policy).expect("serializable");
        assert_eq!(
            value,
            json!({
                "remember": { "by_name": true, "upto": "always", "any_requester": true, "expires_in": 3_600_000 },
                "expires_in": 30000
            })
        );
        let restored: Approval = serde_json::from_value(value).expect("valid policy");
        assert_eq!(restored, policy);
        let ask = policy.ask("gh__push", || "go?".into(), |_| None);
        assert_eq!(
            ask.offer(),
            Some(
                &RememberOffer::new("gh__push")
                    .any_requester()
                    .upto(Remember::Always)
                    .expires_in(Duration::from_hours(1))
            )
        );
        let default = policy.remember("final").upto(Remember::Thread);
        assert_eq!(
            default
                .ask("ignored", String::new, |_| None)
                .remember
                .expect("offer")
                .key,
            "final"
        );
        Ok(())
    }

    #[test]
    fn invalid_declarations_fail_before_execution() {
        for key in [
            "",
            "bad key",
            "{repo}",
            ":{repo}",
            "k:{x}{y}",
            "k:{x}/{y}",
            "k:{x}={y}",
            "k:{x",
            "k:x}",
            "k:{}",
            "k:{x.y}",
            "k:{{x}}",
        ] {
            assert!(Approval::new().remember(key).validate().is_err(), "{key}");
        }
        for policy in [
            Approval::new().any_requester(),
            Approval::new().upto(Remember::Thread),
            Approval::new().message(" "),
            Approval::new().expires_in(Duration::ZERO),
            Approval::new()
                .remember("k")
                .remember_expires_in(Duration::from_nanos(1)),
            Approval::new().remember("x".repeat(129)),
        ] {
            assert!(policy.validate().is_err());
        }
        assert!(serde_json::from_value::<Approval>(json!({"remmber":"oops"})).is_err());
        let ambiguous: Approval =
            serde_json::from_value(json!({"remember": {"key":"k", "by_name":true}}))
                .expect("structural shape");
        assert!(ambiguous.validate().is_err());
    }

    #[test]
    fn scalar_keys_preserve_types_and_never_fall_back_to_another_key() {
        let policy = Approval::new().remember("push:{org}:{repo}");
        policy.validate().expect("valid template");
        for (repo, key) in [
            (json!(1), Some("push:acme:i=1")),
            (json!("1"), Some("push:acme:1")),
            (json!(true), Some("push:acme:b=true")),
            (json!("true"), Some("push:acme:true")),
            (
                json!("team/sub-project.0"),
                Some("push:acme:team/sub-project.0"),
            ),
            (json!("a:b"), None),
            (json!(""), None),
            (json!("한국어"), None),
            (json!("x".repeat(120)), None),
            (json!(null), None),
            (json!(1.5), None),
            (json!([]), None),
            (json!({}), None),
        ] {
            let args = json!({"org":"acme", "repo":repo});
            let ask = policy.ask("default", || "Push?".into(), |field| args.get(field));
            assert_eq!(ask.message, "Push?");
            assert_eq!(ask.offer().map(|o| o.key.as_str()), key, "{repo}");
        }
    }
}
