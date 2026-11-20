//! The contract suite on `MemoryStore`. Two handles on one store are two clones of it.

// The suite's functions are tests that the macro wraps in `#[tokio::test]`, so clippy does not
// see them as tests: they fail by panicking, like any test.
#![allow(clippy::missing_panics_doc, clippy::unwrap_used)]

#[macro_use]
mod contract;

use std::sync::Arc;

use contract::Harness;
use stonetread_store::{ClockOffset, MemoryStore};

/// A fresh `MemoryStore` for one test.
#[allow(clippy::unused_async)]
async fn harness() -> Option<Harness> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let second = Arc::new(store.clone());
    Some(Harness::new(Arc::new(store), clock, second))
}

contract_tests!(crate::harness, any());
