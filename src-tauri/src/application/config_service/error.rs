//! Error and preview metadata types for the configuration codec.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigErrorCode {
    Validation,
    Conflict,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub code: ConfigErrorCode,
    pub message: String,
    pub detail: Option<String>,
}

impl ConfigError {
    pub fn validation(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ConfigErrorCode::Validation,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn conflict(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ConfigErrorCode::Conflict,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self {
            code: ConfigErrorCode::Storage,
            message: message.into(),
            detail: None,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<DbError> for ConfigError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigUnsupportedModule {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSettingChange {
    pub field: String,
    pub current: Value,
    pub incoming: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigThemeFallback {
    pub field: String,
    pub requested: String,
    pub applied: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigConflictRef {
    pub registration_id: String,
    pub manifest_id: String,
    pub path: String,
}
