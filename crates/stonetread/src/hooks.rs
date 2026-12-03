//! Adapts application gates and answer policies that return plain values or fallible results.

use stonetread_core::{GateError, PermissionDecision};

/// Accepts either a [`PermissionDecision`] or a fallible decision from an application gate.
/// The error of a fallible decision is converted to [`GateError`].
pub trait GateOutput {
    /// Converts the callback output into a decision or an error from the gate.
    fn into_gate(self) -> std::result::Result<PermissionDecision, GateError>;
}

impl GateOutput for PermissionDecision {
    fn into_gate(self) -> std::result::Result<PermissionDecision, GateError> {
        Ok(self)
    }
}

impl<E: Into<GateError>> GateOutput for std::result::Result<PermissionDecision, E> {
    fn into_gate(self) -> std::result::Result<PermissionDecision, GateError> {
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
