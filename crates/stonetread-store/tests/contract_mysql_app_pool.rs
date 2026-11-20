//! The contract suite on `MysqlStore::from_pool`, on pools an application made from
//! `MysqlStore::pool_options()` with a size of its own (S-7): the store's session comes with
//! the options, so the suite passes as on `connect`'s pool.
//!
//! Skipped, saying so, without `STONETREAD_TEST_MYSQL_URL` (see `stonetread_store::testing`).
#![cfg(feature = "mysql")]
#![allow(clippy::missing_panics_doc, clippy::unwrap_used)]

#[macro_use]
mod contract;
// `stonetread_store::testing`, compiled from its file (see `contract_mysql.rs`).
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::sync::Arc;

use contract::Harness;
use sqlx::mysql::MySqlConnectOptions;
use stonetread_store::MysqlStore;
use testing::TestDatabase;

/// A store on an application's pool of `size` connections, on `database`.
async fn app_store(database: &TestDatabase, size: u32) -> MysqlStore {
    let options: MySqlConnectOptions = database.url().parse().unwrap();
    let pool = MysqlStore::pool_options()
        .max_connections(size)
        .connect_with(options)
        .await
        .unwrap();
    MysqlStore::from_pool(pool)
        .await
        .unwrap()
        .with_clock(database.clock().clone())
}

/// A fresh database with the schema, and two stores on pools of the application's.
async fn harness() -> Option<Harness> {
    let database = TestDatabase::create("st_app_pool").await?;
    let store = app_store(&database, 4).await;
    let second = app_store(&database, 4).await;
    let clock = database.clock().clone();
    Some(Harness::new(Arc::new(store), clock, Arc::new(second)).cleaned_up_by(database))
}

contract_tests!(crate::harness, not(stonetread_test_mysql));
