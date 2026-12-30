//! StoneTread's output part: protocol and delivery (overview.md "출력부"; output.md).
//!
//! This is the only part that knows AG-UI. It reads an AG-UI request for `receive`
//! ([`decode`], [`Input`], [`read_request`]), turns the engine's internal events into AG-UI
//! events and back ([`Translator`]), and delivers every thread's stored event log to the
//! subscribers of this process ([`EventTailer`], [`Subscriptions`], [`sse`]). It writes
//! nothing to the database: the engine writes, and this part reads what was written.
//!
//! - **One log per thread.** Events are delivered in the order the store numbered them; a
//!   subscriber gets event `n + 1` only after event `n` (output.md "보내는 규칙은 하나다").
//! - **Catch-up events.** A subscriber that starts in the middle of a thread is first sent
//!   what brings it to where the thread is, built from what is stored, the same on every
//!   process (output.md "시작하는 방법").
//! - **The same process sees its own writes at once.** [`Waking`] wraps the store the engine
//!   writes through and wakes the tailer after each write.

#[cfg(feature = "a2ui")]
pub mod a2ui;
mod activity;
mod delegated;
pub use activity::ToolActivity;
pub use delegated::ResponsePolicy;
pub mod media;
mod projection;
mod reads;
mod request;
mod snapshot;
mod sse;
mod subscribe;
mod tail;
mod translate;
mod waking;
mod wire;

#[cfg(feature = "testing")]
mod check;

use std::time::Duration;

pub use request::{
    Input, InputLimit, ReadRequest, decode, read_for_admission, read_request, read_submission,
    read_tracked,
};
pub use snapshot::{RunSnapshot, RunToolCall, ThreadSnapshot, run_snapshot, snapshot};
pub use sse::{Sse, frame, last_event_id, sse};
pub use subscribe::{
    Frame, RunTextCursor, RunTextEvent, RunTextStream, Subscription, Subscriptions, ThreadUpdated,
    ThreadWatch,
};
pub use tail::{EventTailer, TailerSettings};
pub use translate::Translator;
pub use waking::Waking;
pub use wire::interrupt;

#[cfg(feature = "testing")]
pub use check::StreamCheck;

/// The AG-UI message `StreamCheck::new` is seeded with: the conversation a client holds.
pub use ag_ui::Message;
/// The AG-UI request body `receive` reads (examples/server.md).
pub use ag_ui::RunAgentInput;
/// The AG-UI event a subscription yields (api.md: `frame.event (agui::Event)`).
pub use ag_ui::{Event, EventKind, EventType};
/// A tool the screen offers: core's `ToolSpec` (api.md: "그 항목 `stonetread::agui::Tool`은 core의
/// `ToolSpec`과 같은 타입이다").
pub type Tool = stonetread_core::ToolSpec;

/// How often a followed thread with no run in progress is polled (overview.md "뒤에서 도는 일").
pub(crate) const IDLE_POLL: Duration = Duration::from_secs(1);

/// How many recent events the tailer keeps for each followed thread.
pub(crate) const RECENT: usize = 1_000;

/// How many bytes of recent events the tailer keeps for each followed thread at most: a few large events (tool results, state snapshots) do not hold
/// a thousand slots' worth. Older events are read from the store.
pub(crate) const RECENT_BYTES: usize = 256 * 1024;

/// How many events one read asks for.
pub(crate) const PAGE: u32 = 1_000;

/// Maximum payload per database page, allowing one larger first event.
pub(crate) const PAGE_BYTES: usize = 1024 * 1024;

/// How many pages one poll cycle reads for a thread before leaving the rest to the next cycle.
pub(crate) const PAGES_PER_CYCLE: usize = 10;

/// How many moved threads the tailer reads at once.
pub(crate) const TAIL_CONCURRENCY: usize = 16;

/// How long a gap above the pruned point is waited out before it is reported.
pub(crate) const GAP_WAIT: Duration = Duration::from_secs(2);

/// `Input`'s body limit when the route sets no `InputLimit`: 16 MiB.
pub(crate) const INPUT_LIMIT: usize = 16 * 1024 * 1024;

/// A keep-alive comment after this much silence on an SSE response.
pub(crate) const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The waits before each retry of a subscription's failed read (output.md "구독": 50, 200,
/// 800 ms).
pub(crate) const READ_RETRIES: [Duration; 3] = [
    Duration::from_millis(50),
    Duration::from_millis(200),
    Duration::from_millis(800),
];
