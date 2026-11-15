//! StoneTread's storage layer.
//!
//! Two implementations of [`stonetread_core::store::Store`]:
//!
//! - [`MemoryStore`] keeps everything in the process. For tests and examples.
//! - `MysqlStore` (feature `mysql`, on by default) keeps it in `MySQL`. Its schema is in
//!   `migrations/`, and `docs/data-model.md` explains it.
//!
//! Both follow the same rules, which `tests/contract.rs` checks against each.

pub mod memory;

pub use memory::MemoryStore;
