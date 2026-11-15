//! Errors on their way out of the `MySQL` store.

use sqlx::mysql::MySqlDatabaseError;
use stonetread_core::error::{Error, StoreError};

/// The server's error numbers the store acts on.
const ER_DUP_ENTRY: u16 = 1062;
const ER_LOCK_DEADLOCK: u16 = 1213;

/// Why a statement or a transaction stopped.
///
/// The store's own functions return this rather than [`Error`], so that `?` works on what
/// sqlx returns, and so that a transaction can still tell a deadlock, which is worth
/// another attempt, from everything else.
#[derive(Debug)]
pub(super) enum Fault {
    /// The database could not be reached, or refused a statement.
    Database(sqlx::Error),
    /// Something the caller is told as it is.
    Refused(Error),
}

impl Fault {
    /// Whether the database stopped the transaction to break a deadlock. It undid all of
    /// the transaction when it did, so running it again is safe.
    pub(super) fn is_deadlock(&self) -> bool {
        self.server_error()
            .is_some_and(|error| error.number() == ER_LOCK_DEADLOCK)
    }

    /// The unique key a statement ran into, when that is why it failed.
    pub(super) fn duplicate_key(&self) -> Option<&str> {
        let error = self.server_error()?;
        if error.number() != ER_DUP_ENTRY {
            return None;
        }
        // "Duplicate entry '7-call_1' for key 'st_tool_calls.uq_tool_calls_key'". The
        // entry is caller data and can hold anything, so read the key from the end.
        let (_, key) = error.message().rsplit_once(" for key '")?;
        let key = key.strip_suffix('\'')?;
        Some(key.rsplit_once('.').map_or(key, |(_, index)| index))
    }

    fn server_error(&self) -> Option<&MySqlDatabaseError> {
        match self {
            Self::Database(sqlx::Error::Database(error)) => error.try_downcast_ref(),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for Fault {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        Self::Refused(error)
    }
}

impl From<StoreError> for Fault {
    fn from(error: StoreError) -> Self {
        Self::Refused(error.into())
    }
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Database(error) => database(&error),
            Fault::Refused(error) => error,
        }
    }
}

/// What a caller is told when sqlx fails. A failure to read a row back as the type it
/// should hold is corrupt data; anything else is the database failing.
pub(super) fn database(error: &sqlx::Error) -> Error {
    let unreadable = matches!(
        error,
        sqlx::Error::ColumnDecode { .. }
            | sqlx::Error::Decode(_)
            | sqlx::Error::ColumnNotFound(_)
            | sqlx::Error::ColumnIndexOutOfBounds { .. }
            | sqlx::Error::TypeNotFound { .. }
    );
    // sqlx never puts the connection URL in an error's text, so none of this can carry
    // the password.
    let message = error.to_string();
    if unreadable {
        StoreError::Corrupt(message).into()
    } else {
        StoreError::Database(message).into()
    }
}

/// A stored value that is not one the store could have written.
pub(super) fn corrupt(what: impl Into<String>) -> Fault {
    StoreError::Corrupt(what.into()).into()
}

/// `text`, cut to at most `max` characters. For diagnostics that go in a short column:
/// a long one must not be the reason the row cannot be written.
pub(super) fn clip(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_on_a_character_boundary() {
        assert_eq!(clip("timeout", 64), "timeout");
        assert_eq!(clip("커넥터가 응답하지 않습니다", 3), "커넥터");
        assert_eq!(clip("", 3), "");
    }
}
