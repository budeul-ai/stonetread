//! The contract suite on `MysqlStore`. Each test gets an empty database of its own (made,
//! migrated, and dropped when the test ends, even when it fails), because the sweeps look
//! across threads; the second handle is a second pool on it.
//!
//! The server is `STONETREAD_TEST_MYSQL_URL` (see `stonetread_store::testing`). Without it
//! every test here is skipped and says so.
#![cfg(feature = "mysql")]
// The suite's functions are tests that the macro wraps in `#[tokio::test]`, so clippy does not
// see them as tests: they fail by panicking, like any test.
#![allow(clippy::missing_panics_doc, clippy::unwrap_used)]

#[macro_use]
mod contract;
// `stonetread_store::testing`, the one copy: a test cannot turn on its own crate's `testing`
// feature, so it compiles the module's file itself.
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::sync::Arc;

use contract::Harness;
use testing::TestDatabase;

/// A fresh database with the schema, and two stores on it sharing one clock.
async fn harness() -> Option<Harness> {
    let database = TestDatabase::create("st_contract").await?;
    let store = database.store();
    let second = database.second_store().await;
    let clock = database.clock().clone();
    Some(Harness::new(Arc::new(store), clock, Arc::new(second)).cleaned_up_by(database))
}

contract_tests!(crate::harness, not(stonetread_test_mysql));
