//! Recording fakes of `CustomCompaction` and `CustomSummary`: they keep
//! every input they get and return what the test set.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use stonetread_core::{
    CompactionInput, CompactionOutput, ContextError, CustomCompaction, CustomSummary, SummaryInput,
    SummaryOutput,
};

/// What the fake compaction does at one call.
#[derive(Clone)]
pub enum Compacts {
    Not,
    At(CompactionOutput),
    Fails,
    PanicsBeforeFuture,
    Panics,
}

#[derive(Clone, Default)]
pub struct FakeCompaction {
    pub inputs: Arc<Mutex<Vec<CompactionInput>>>,
    plan: Arc<Mutex<VecDeque<Compacts>>>,
}

impl FakeCompaction {
    /// Does these, in order; then declines.
    pub fn new(plan: impl IntoIterator<Item = Compacts>) -> Self {
        Self {
            inputs: Arc::default(),
            plan: Arc::new(Mutex::new(plan.into_iter().collect())),
        }
    }

    pub fn inputs(&self) -> Vec<CompactionInput> {
        self.inputs.lock().unwrap().clone()
    }
}

impl CustomCompaction for FakeCompaction {
    fn compact<'a>(
        &'a self,
        input: &'a CompactionInput,
    ) -> BoxFuture<'a, Result<Option<CompactionOutput>, ContextError>> {
        self.inputs.lock().unwrap().push(input.clone());
        let next = self
            .plan
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Compacts::Not);
        match next {
            Compacts::Not => futures::future::ready(Ok(None)).boxed(),
            Compacts::At(output) => futures::future::ready(Ok(Some(output))).boxed(),
            Compacts::Fails => {
                futures::future::ready(Err(ContextError::new("the compaction failed"))).boxed()
            }
            Compacts::PanicsBeforeFuture => {
                panic!("the compaction broke before returning a future")
            }
            Compacts::Panics => async { panic!("the compaction broke") }.boxed(),
        }
    }
}

/// What the fake summary does.
#[derive(Clone)]
pub enum Summarizes {
    With(SummaryOutput),
    Nothing,
    Panics,
}

#[derive(Clone)]
pub struct FakeSummary {
    pub inputs: Arc<Mutex<Vec<SummaryInput>>>,
    then: Summarizes,
}

impl FakeSummary {
    pub fn new(then: Summarizes) -> Self {
        Self {
            inputs: Arc::default(),
            then,
        }
    }

    pub fn inputs(&self) -> Vec<SummaryInput> {
        self.inputs.lock().unwrap().clone()
    }
}

impl CustomSummary for FakeSummary {
    fn summarize(&self, input: &SummaryInput) -> Option<SummaryOutput> {
        self.inputs.lock().unwrap().push(input.clone());
        match &self.then {
            Summarizes::With(output) => Some(output.clone()),
            Summarizes::Nothing => None,
            Summarizes::Panics => panic!("the summary broke"),
        }
    }
}
