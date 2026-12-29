use super::*;
pub(crate) fn push_setting_change(
    diff: &mut Vec<ConfigSettingChange>,
    field: &str,
    current: Value,
    incoming: Option<Value>,
) {
    if let Some(incoming) = incoming {
        if current != incoming {
            diff.push(ConfigSettingChange {
                field: field.to_string(),
                current,
                incoming,
            });
        }
    }
}

pub(crate) fn kind_str(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}

pub(crate) fn overlap_policy_str(policy: OverlapPolicy) -> &'static str {
    match policy {
        OverlapPolicy::Skip => "skip",
        OverlapPolicy::QueueOne => "queue_one",
        OverlapPolicy::Parallel => "parallel",
    }
}

pub(crate) fn bool_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

pub(crate) fn encode_setting_string(value: &str) -> String {
    Value::String(value.to_string()).to_string()
}


pub(crate) fn row_text(row: &Map<String, Value>, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn row_i64(row: &Map<String, Value>, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

pub(crate) fn row_flag(row: &Map<String, Value>, key: &str) -> bool {
    row.get(key).and_then(Value::as_i64).unwrap_or(0) != 0
}


pub(crate) fn registration_error_to_config(error: RegistrationError, detail: &str) -> ConfigError {
    match error.code {
        crate::application::registration_service::RegistrationErrorCode::Storage => {
            ConfigError::storage(error.message)
        }
        crate::application::registration_service::RegistrationErrorCode::InvalidDirectory => {
            ConfigError::validation("invalid_directory", error.message)
        }
        _ => ConfigError::validation(detail, error.message),
    }
}

