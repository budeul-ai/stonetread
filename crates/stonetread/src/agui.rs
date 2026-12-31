//! The AG-UI side an application's HTTP handlers use (api.md "AG-UI 요청 받기", "메시지, run,
//! 구독"; examples/server.md): the request body (`Input`, `decode`), the SSE response (`sse`,
//! `Sse`, `frame`), a reconnect's position (`last_event_id`), and the protocol's types.
//!
//! `Input` has its own body limit, 16 MiB unless the route sets another with
//! `.layer(Extension(agui::InputLimit::mib(n)))`, because the client sends the whole message
//! list on every run request.
//!
//! `Message` is the AG-UI message (not `stonetread::Message`): what a client holds, the history a
//! `StreamCheck` of a stream that starts `after` a position is seeded with.

#[cfg(feature = "testing")]
pub use stonetread_agui::StreamCheck;
pub use stonetread_agui::media;
pub use stonetread_agui::{
    Event, EventKind, EventType, Input, InputLimit, Message, RunAgentInput, RunSnapshot,
    RunToolCall, Sse, ThreadSnapshot, Tool, ToolActivity, decode, frame, interrupt, last_event_id,
    sse,
};
pub use stonetread_agui::{Frame, ThreadUpdated, ThreadWatch};
pub use stonetread_core::AguiRunOptions;
