//! StoneTread's output layer.
//!
//! What a run produces reaches clients through here, as [AG-UI] events:
//!
//! - [`Hub`] gives every thread one ordered stream. A run publishes to it through a
//!   [`RunEmitter`]; any number of clients [`subscribe`](Hub::subscribe) to it and see the
//!   same events in the same order, whoever started the run.
//! - A client that opens a thread takes a [`snapshot`](Hub::snapshot) and subscribes from
//!   it. One that lost its connection subscribes from the last event it applied. Either
//!   way it is given what it missed, then the live stream.
//! - Text is let out at a steady pace ([`StreamingConfig`]), set per model and per agent.
//! - [`agui`] is the only place that knows the wire protocol, and [`sse`] frames events
//!   for HTTP.
//!
//! The runtime does not depend on a connection: a run goes on when its clients leave, and
//! is stopped by asking the runtime, not by closing a stream.
//!
//! [AG-UI]: https://docs.ag-ui.com
//! [`StreamingConfig`]: stonetread_core::streaming::StreamingConfig

pub mod agui;
mod hub;
mod pacer;
pub mod sse;

pub use hub::{Cursor, Hub, HubConfig, RunEmitter, RunOutput, Sequenced, Subscription, ThreadSnapshot};

/// The AG-UI types, as the version of the SDK this crate was built with defines them.
pub use ag_ui;
