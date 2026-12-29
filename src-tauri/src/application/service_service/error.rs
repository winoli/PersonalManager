//! Typed service errors and supervisor error mapping.

use std::fmt;

use crate::infrastructure::db::DbError;
use crate::runtime::service_supervisor::RESTART_ACCEPTED_PENDING_CODE;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceErrorCode {
    InvalidArgument,
    TargetNotFound,
    TargetUnavailable,
    Conflict,
    RestartAcceptedPendingConfirmation,
    Storage,
    Internal,
}

impl ServiceErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::TargetNotFound => "target_not_found",
            Self::TargetUnavailable => "target_unavailable",
            Self::Conflict => "conflict",
            Self::RestartAcceptedPendingConfirmation => RESTART_ACCEPTED_PENDING_CODE,
            Self::Storage => "storage",
            Self::Internal => "internal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub code: ServiceErrorCode,
    pub message: String,
}

impl ServiceError {
    pub fn new(code: ServiceErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::InvalidArgument, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::TargetNotFound, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::TargetUnavailable, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::Conflict, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::Internal, message)
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ServiceError {}

impl From<DbError> for ServiceError {
    fn from(error: DbError) -> Self {
        Self::new(ServiceErrorCode::Storage, error.to_string())
    }
}

pub(super) fn map_supervisor_error(message: String) -> ServiceError {
    if message.starts_with(RESTART_ACCEPTED_PENDING_CODE) {
        return ServiceError::new(
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            message,
        );
    }
    if message.contains("already running")
        || message.contains("waiting to restart")
        || message.contains("restart already pending")
        || message.contains("cannot enter stopping")
    {
        ServiceError::conflict(message)
    } else {
        ServiceError::internal(message)
    }
}
