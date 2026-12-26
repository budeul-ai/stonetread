//! StoneTread's store: the implementations of [`stonetread_core::Store`].
//!
//! - [`MemoryStore`] keeps everything in the process: for tests and small demos.
//! - `MysqlStore` (feature `mysql`, on by default) keeps it in MySQL 9.7, on the schema in
//!   `migrations/`.
//!
//! Both keep the contract written on the trait (statements T1 to D1), which the suite in
//! `tests/contract/` checks against each store.
//!
//! Background [`jobs`] use a separate queue. Applications can implement [`jobs::JobBackend`]
//! without implementing the conversation store.
//!
//! Feature `testing` (off by default; implies `mysql`) adds the `testing` module: a fresh MySQL
//! database for one test, for the tests of every crate that runs against MySQL.

// `testing` names this crate as other crates do, so that this crate's own tests can compile the
// same file (`tests/` include it by path: a test cannot turn on its own crate's feature).
extern crate self as stonetread_store;

mod agents;
pub use agents::MemoryAgents;
#[cfg(feature = "mysql")]
pub use mysql::agents::MysqlAgents;
mod checks;
mod dispatch;
mod finish;
pub mod jobs;
#[cfg(feature = "mysql")]
pub use mysql::jobs::MysqlJobs;
mod invocation;
mod memory;
#[cfg(feature = "mysql")]
mod mysql;
mod receipt;
mod rules;
#[cfg(any(feature = "testing", all(test, feature = "mysql")))]
pub mod testing;
mod usage;

pub use memory::MemoryStore;
#[cfg(feature = "mysql")]
pub use mysql::MysqlStore;
pub use stonetread_core::ClockOffset;
