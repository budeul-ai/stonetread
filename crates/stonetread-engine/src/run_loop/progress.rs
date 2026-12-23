//! Step limits include the parent turns we continue. Persistent usage and step
//! totals only include this run, across all its ownership attempts.

use stonetread_core::{ModelCallPurpose, RunTotals, Usage};

use super::{Exit, read};
use crate::body::{OwnedRun, Ownership};
use crate::budget::Budget;

pub(crate) struct Progress {
    pub(super) totals: RunTotals,
    pub(super) turns: Option<super::turns::Turns>,
    budget: Budget,
    /// Last input included by `prepare_run` or `begin_step`.
    pub(super) boundary: u64,
    pub(crate) inherited_steps: u32,
    /// Only the last completed step can supply a provider-reported count.
    pub(super) last_input_tokens: Option<u64>,
}

impl Progress {
    pub(crate) async fn load(
        owned: &OwnedRun,
        boundary: u64,
        budget: Budget,
    ) -> Result<Self, Exit> {
        let mut progress = Self {
            totals: RunTotals::default(),
            turns: None,
            budget,
            boundary,
            inherited_steps: 0,
            last_input_tokens: None,
        };
        if matches!(owned.ownership, Ownership::TakenOver(_)) {
            let run = owned.record.run_ref();
            let calls = read(|| owned.store.model_calls(&run)).await?;
            for call in calls {
                progress.totals.usage.add(call.usage);
                if call.purpose == ModelCallPurpose::Step {
                    progress.totals.steps += 1;
                    if call.finished_at.is_some() {
                        progress.last_input_tokens =
                            (!call.usage_estimated).then_some(call.usage.input_tokens);
                    }
                }
            }
        }
        Ok(progress)
    }

    pub(crate) fn counted_steps(&self) -> u32 {
        self.inherited_steps.saturating_add(self.totals.steps)
    }

    pub(crate) fn step(&self) -> u32 {
        self.totals.steps
    }

    pub(crate) fn boundary(&self) -> u64 {
        self.boundary
    }

    pub(crate) fn tokens(&self) -> u64 {
        let usage = self.totals.usage;
        usage.input_tokens.saturating_add(usage.output_tokens)
    }

    pub(crate) fn last_input_tokens(&self) -> Option<u64> {
        self.last_input_tokens
    }

    pub(crate) fn admit(&mut self) -> Result<(), Exit> {
        self.budget.admit(self.totals.usage)
    }

    pub(super) fn check_tokens(&self) -> Result<(), Exit> {
        self.budget.check_tokens(self.totals.usage)
    }

    pub(crate) fn record_usage(&mut self, usage: Usage) {
        self.totals.usage.add(usage);
    }
}
