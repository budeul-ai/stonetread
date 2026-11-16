//! What the futures of `.gate(f)` and `.may_answer(f)` may return (phase 7 brief 2.3;
//! FINDINGS U2): the plain value api.md's examples return, or a `Result` for a function that
//! can fail. What a failure means is the engine's (runtime.md "gate가 실패하면 거절이다";
//! "함수가 실패하면 안 된다로 본다").

use stonetread_core::{Gate, GateError};

/// What an application gate's future may return: a [`Gate`], or a `Result<Gate, E>` whose
/// error becomes a [`GateError`].
pub trait GateOutput {
    /// The gate, or why it could not be decided.
    fn into_gate(self) -> std::result::Result<Gate, GateError>;
}

impl GateOutput for Gate {
    fn into_gate(self) -> std::result::Result<Gate, GateError> {
        Ok(self)
    }
}

impl<E: Into<GateError>> GateOutput for std::result::Result<Gate, E> {
    fn into_gate(self) -> std::result::Result<Gate, GateError> {
        self.map_err(Into::into)
    }
}

/// What a `may_answer` future may return: a `bool`, or a `Result<bool, E>` whose error
/// becomes a [`GateError`].
pub trait MayAnswerOutput {
    /// Whether the person may answer, or why it could not be decided.
    fn into_allowed(self) -> std::result::Result<bool, GateError>;
}

impl MayAnswerOutput for bool {
    fn into_allowed(self) -> std::result::Result<bool, GateError> {
        Ok(self)
    }
}

impl<E: Into<GateError>> MayAnswerOutput for std::result::Result<bool, E> {
    fn into_allowed(self) -> std::result::Result<bool, GateError> {
        self.map_err(Into::into)
    }
}
