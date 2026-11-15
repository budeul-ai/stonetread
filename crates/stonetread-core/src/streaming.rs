//! How fast streamed text reaches a client.
//!
//! A model does not write evenly: it sends a burst of pieces, pauses, and sends another.
//! Forwarded as it comes, text jumps. The output layer holds what arrives and lets it out
//! at a steady rate instead, and this is where that rate is set: for a model, and over
//! that for an agent.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How one kind of streamed text is let out.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Pace {
    /// As it arrives from the model, in the pieces the model sent.
    Immediate,
    /// At a steady rate.
    Steady {
        /// Characters a second, counted as a person would count them (grapheme clusters).
        chars_per_second: f64,
        /// How far the text shown may fall behind the text received. When a model writes
        /// faster than `chars_per_second`, the rate rises so the gap stays within this.
        #[serde(with = "duration_millis")]
        max_lag: Duration,
    },
}

impl Pace {
    /// A steady pace that may fall up to two seconds behind the model.
    #[must_use]
    pub fn steady(chars_per_second: f64) -> Self {
        Self::Steady {
            chars_per_second,
            max_lag: Duration::from_secs(2),
        }
    }
}

/// The pacing of a run's output.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StreamingConfig {
    /// The answer.
    pub text: Pace,
    /// The model's thinking. Usually faster than the answer: it is skimmed, not read.
    pub reasoning: Pace,
}

impl StreamingConfig {
    /// Everything as it arrives.
    pub const IMMEDIATE: Self = Self {
        text: Pace::Immediate,
        reasoning: Pace::Immediate,
    };

    /// The answer at `chars_per_second`, thinking at four times that.
    #[must_use]
    pub fn steady(chars_per_second: f64) -> Self {
        Self {
            text: Pace::steady(chars_per_second),
            reasoning: Pace::steady(chars_per_second * 4.0),
        }
    }
}

impl Default for StreamingConfig {
    /// About as fast as a person reads along: 90 characters a second for the answer.
    fn default() -> Self {
        Self::steady(90.0)
    }
}

mod duration_millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        Ok(Duration::from_millis(u64::deserialize(deserializer)?))
    }
}
