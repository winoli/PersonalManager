//! Read-model error types shared by every read model subdomain.

use crate::infrastructure::db::DbError;
use std::fmt;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadModelErrorCode {
    Validation,
    NotFound,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadModelError {
    pub code: ReadModelErrorCode,
    pub message: String,
}

impl ReadModelError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self {
            code: ReadModelErrorCode::Validation,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: ReadModelErrorCode::NotFound,
            message: message.into(),
        }
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self {
            code: ReadModelErrorCode::Storage,
            message: message.into(),
        }
    }
}

impl fmt::Display for ReadModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ReadModelError {}

impl From<DbError> for ReadModelError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

