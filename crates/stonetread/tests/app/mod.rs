//! The application the example pages assume (phase 7 brief 3.2): `Db`, `User`, `ApiError`,
//! the fake services, and the pages' own application code, verbatim.
//!
//! Each test file that needs it declares `mod app;`; not every file uses every item.

// The fake services are `async` as the pages call them, with nothing to wait for.
#![allow(
    dead_code,
    unused_imports,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::unused_async,
    clippy::unused_async_trait_impl
)]

pub mod db;
pub mod fakes;
#[rustfmt::skip]
pub mod handoff;
#[rustfmt::skip]
pub mod memory;
#[rustfmt::skip]
pub mod operations;
#[rustfmt::skip]
pub mod tools;
pub mod web;

pub use db::{
    AgentRow, ConnectorRow, Db, DbError, FeedItem, FeedKind, Instance, Members, MemoryDoc, Notice,
    Project, ProjectId, SkillRow, Workspace,
};
pub use fakes::{Bank, Docs, FakeError, Git, Hold, Mailer, SentMail, Tokens, Transfer};
pub use handoff::Handoff;
pub use memory::{Feed, Instances, Notices, github_toolset, notices};
pub use tools::{build, deploy, plan_release_tool, push, search, send_mail, transfer};
pub use web::{ApiError, User, listen_for_sigterm, stop_server};

use stonetread::Runtime;

/// What helpers that take `app` read (examples/multi-agent.md line 348, skills-and-toolsets.md
/// line 247).
#[derive(Clone)]
pub struct App {
    pub runtime: Runtime,
    pub db: Db,
}
