//! Chat Completions and Responses count cache reads and writes in the input total.

use serde::Deserialize;
use stonetread_core::model::{CacheWrites, Usage};

/// Deserialize the usage object in a Chat Completions or Responses event, then
/// convert it to [`Usage`]. This lets custom transports share the streaming adapters'
/// accounting. Input counts must already include cache reads and writes.
#[derive(Debug, Deserialize)]
pub struct OpenAiUsage {
    #[serde(default, alias = "input_tokens")]
    prompt_tokens: Option<u64>,
    #[serde(default, alias = "output_tokens")]
    completion_tokens: Option<u64>,
    #[serde(alias = "prompt_tokens_details")]
    input_tokens_details: Option<InputDetails>,
    #[serde(alias = "completion_tokens_details")]
    output_tokens_details: Option<OutputDetails>,
    // Some compatible endpoints put the fields at the top level.
    cache_read_input_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_write_tokens_details: Option<Lifetimes>,
    cache_creation: Option<Lifetimes>,
}

#[derive(Debug, Default, Deserialize)]
struct InputDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
    cache_write_tokens_details: Option<Lifetimes>,
    cache_creation: Option<Lifetimes>,
}

#[derive(Debug, Deserialize)]
struct OutputDetails {
    reasoning_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct Lifetimes {
    #[serde(rename = "ephemeral_5m_input_tokens")]
    five_minutes: Option<u64>,
    #[serde(rename = "ttl_30m_tokens")]
    thirty_minutes: Option<u64>,
    #[serde(rename = "ephemeral_1h_input_tokens")]
    one_hour: Option<u64>,
    #[serde(rename = "ttl_12h_tokens")]
    twelve_hours: Option<u64>,
}

impl Lifetimes {
    fn counts(self) -> Option<CacheWrites> {
        let mut writes = None;
        for (ttl, count) in [
            (300, self.five_minutes),
            (1800, self.thirty_minutes),
            (3600, self.one_hour),
            (43_200, self.twelve_hours),
        ] {
            if let Some(n) = count {
                writes = Some(
                    writes
                        .unwrap_or_else(CacheWrites::default)
                        .with(Some(ttl), n),
                );
            }
        }
        writes
    }
}

impl OpenAiUsage {
    pub(super) fn has_counts(&self) -> bool {
        self.prompt_tokens.is_some() && self.completion_tokens.is_some()
    }
}

impl From<OpenAiUsage> for Usage {
    fn from(raw: OpenAiUsage) -> Self {
        // Preserve the existing conversion for callers processing partial counts.
        let mut usage = Usage::new(
            raw.prompt_tokens.unwrap_or_default(),
            raw.completion_tokens.unwrap_or_default(),
        );
        if let Some(n) = raw.output_tokens_details.and_then(|d| d.reasoning_tokens) {
            usage = usage.reasoning_tokens(n);
        }
        let input = raw.input_tokens_details.unwrap_or_default();
        if let Some(n) = input.cached_tokens.or(raw.cache_read_input_tokens) {
            usage = usage.cached_tokens(n);
        }
        // Multiple spellings can occur in the same envelope. Prefer the native
        // total, count it once, and assign only its remainder to unknown TTL.
        let total = input
            .cache_write_tokens
            .or(raw.cache_write_tokens)
            .or(input.cache_creation_tokens)
            .or(raw.cache_creation_tokens)
            .or(raw.cache_creation_input_tokens);
        // A compatible endpoint may send empty placeholders. Prefer the
        // first recognized breakdown, including an explicit zero, without
        // adding aliases together.
        let breakdown = [
            input.cache_write_tokens_details,
            raw.cache_write_tokens_details,
            input.cache_creation,
            raw.cache_creation,
        ]
        .into_iter()
        .flatten()
        .find_map(Lifetimes::counts);
        match (total, breakdown) {
            (Some(n), Some(w)) if w.total() <= n => usage.cache_writes(w.with(None, n - w.total())),
            (Some(n), _) => usage.cache_write_tokens(n),
            (None, Some(w)) => usage.cache_writes(w),
            (None, None) => usage,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse(value: Value) -> Usage {
        serde_json::from_value::<OpenAiUsage>(value).unwrap().into()
    }

    #[test]
    fn identical_chat_and_responses_accounting_even_with_duplicate_totals() {
        let details = json!({
            "cached_tokens": 4,
            "cache_creation_tokens": 9,
            "cache_write_tokens": 9,
            "cache_write_tokens_details": { "ttl_30m_tokens": 2, "ttl_12h_tokens": 5 }
        });
        let chat = parse(json!({"prompt_tokens": 20, "completion_tokens": 1,
            "prompt_tokens_details": details, "cache_creation_tokens": 9}));
        let responses = parse(json!({"input_tokens": 20, "output_tokens": 1,
            "input_tokens_details": details}));
        assert_eq!(chat, responses);
        assert_eq!(chat.cache_write(), Some(9));
        assert_eq!(chat.uncached_input(), Some(7));
        assert_eq!(chat.cache_writes.thirty_minutes, 2);
        assert_eq!(chat.cache_writes.twelve_hours, 5);
        assert_eq!(chat.cache_writes.unclassified, 2);
    }

    #[test]
    fn empty_details_do_not_hide_a_reported_lifetime_breakdown() {
        for empty in [
            json!({}),
            json!({"ttl_30m_tokens":null}),
            json!({"unknown":9}),
        ] {
            let usage = parse(json!({
                "prompt_tokens": 20, "cache_creation_input_tokens": 8,
                "prompt_tokens_details": {"cached_tokens": 5, "cache_write_tokens_details": empty},
                "cache_creation": {"ephemeral_5m_input_tokens": 3, "ephemeral_1h_input_tokens": 4}
            }));
            assert_eq!(usage.cache_write(), Some(8));
            assert_eq!(usage.uncached_input(), Some(7));
            assert_eq!(
                usage.cache_writes.by_ttl().collect::<Vec<_>>(),
                [(Some(300), 3), (Some(3600), 4), (None, 1)]
            );
        }
        let explicit = parse(json!({
            "input_tokens_details": {"cache_write_tokens_details": {"ttl_30m_tokens":0}},
            "cache_creation": {"ephemeral_5m_input_tokens": 3}
        }));
        assert_eq!(explicit.cache_write(), Some(0));
    }

    #[test]
    fn zero_null_missing_and_unrecognized_lifetime_are_distinct() {
        let absent = parse(json!({"prompt_tokens": 8, "prompt_tokens_details": {
            "cached_tokens": null, "cache_write_tokens_details":{"unknown": 10}
        }, "completion_tokens_details": {"reasoning_tokens":null}}));
        assert_eq!(absent, Usage::new(8, 0));
        let miss = parse(json!({"prompt_tokens": 8,
            "prompt_tokens_details": {"cached_tokens": 0, "cache_creation_tokens": 0}}));
        assert_eq!(miss.uncached_input(), Some(8));
        let writes = parse(
            json!({"prompt_tokens": 8, "cache_read_input_tokens": 1, "cache_creation": {
                "ephemeral_5m_input_tokens": 2, "ephemeral_1h_input_tokens": 3
            }}),
        );
        assert_eq!(writes.uncached_input(), Some(2));
        assert_eq!(writes.cache_writes.one_hour, 3);
        let invalid = parse(json!({"input_tokens": 1, "cache_write_tokens": 1,
            "cache_write_tokens_details": {"ttl_30m_tokens": 2}}));
        assert_eq!(invalid.cache_writes, CacheWrites::default().with(None, 1));
    }
}
