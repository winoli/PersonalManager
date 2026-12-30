use super::types::{invalid, LaunchError, MAX_COMMAND_LINE_UTF16, MAX_LAUNCH_ARGS};
use crate::protocol::path_resolver::{validate_local_drive_absolute_path, ResolvedExecutable};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Confirmed, frozen launch input for one run. Fields are private so callers
/// must go through [`LaunchSpec::from_resolved`], which re-validates the
/// resolved executable, canonical working directory, argv array and the
/// context builder's `PM_*` environment before anything can be spawned.
#[derive(Clone)]
pub struct LaunchSpec {
    pub(super) executable: PathBuf,
    pub(super) working_dir: PathBuf,
    pub(super) environment: BTreeMap<String, String>,
    pub(super) cancel_file: PathBuf,
    pub(super) grace_period: Duration,
    pub(super) command_line: String,
}

impl LaunchSpec {
    /// Validate and freeze a confirmed resolved entry and its runtime context.
    pub fn from_resolved(
        executable: &ResolvedExecutable,
        args: &[String],
        working_dir: &Path,
        environment: &BTreeMap<String, String>,
        grace_period: Duration,
    ) -> Result<Self, LaunchError> {
        let executable_path =
            normalize_canonical_local_path(&executable.resolved_path, false, "executable")?;
        if args.len() > MAX_LAUNCH_ARGS {
            return Err(invalid(
                "args",
                format!("too many arguments (max {MAX_LAUNCH_ARGS})"),
            ));
        }
        for arg in args {
            if arg.contains('\0') {
                return Err(invalid("args", "argument contains NUL"));
            }
        }
        let command_line = format_command_line(&executable_path, args)?;
        if command_line.encode_utf16().count() + 1 > MAX_COMMAND_LINE_UTF16 {
            return Err(invalid(
                "args",
                "command line exceeds 32767 UTF-16 code units",
            ));
        }
        let working_dir = normalize_canonical_local_path(working_dir, true, "workingDir")?;
        validate_environment(environment)?;
        let cancel_text = match environment.get("PM_CANCEL_FILE") {
            Some(value) if !value.is_empty() => value,
            _ => return Err(invalid("environment", "PM_CANCEL_FILE is missing")),
        };
        let cancel_file = PathBuf::from(cancel_text);
        validate_cancel_file_path(&cancel_file)?;
        Ok(Self {
            executable: executable_path,
            working_dir,
            environment: environment.clone(),
            cancel_file,
            grace_period,
            command_line,
        })
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn cancel_file(&self) -> &Path {
        &self.cancel_file
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn grace_period(&self) -> Duration {
        self.grace_period
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn command_line(&self) -> &str {
        &self.command_line
    }
}

const REQUIRED_ENV_KEYS: [&str; 6] = [
    "PM_PROTOCOL_VERSION",
    "PM_CONTEXT_FILE",
    "PM_PACKAGE_DIR",
    "PM_RUN_DIR",
    "PM_CANCEL_FILE",
    "PM_RUN_ID",
];

fn strip_verbatim_local(raw: &Path) -> Result<PathBuf, String> {
    let text = raw
        .to_str()
        .ok_or_else(|| "path is not valid Unicode".to_string())?;
    if text.contains('\0') {
        return Err("path contains NUL".to_string());
    }
    let stripped = text.strip_prefix("\\\\?\\").unwrap_or(text);
    validate_local_drive_absolute_path(stripped).map_err(|error| error.to_string())?;
    Ok(PathBuf::from(stripped))
}

fn normalize_canonical_local_path(
    path: &Path,
    want_dir: bool,
    field: &'static str,
) -> Result<PathBuf, LaunchError> {
    let normalized = strip_verbatim_local(path).map_err(|message| invalid(field, message))?;
    let metadata = fs::metadata(&normalized)
        .map_err(|error| invalid(field, format!("path is not accessible: {error}")))?;
    if want_dir {
        if !metadata.is_dir() {
            return Err(invalid(field, "path is not a directory"));
        }
    } else if !metadata.is_file() {
        return Err(invalid(field, "path is not a file"));
    }
    let canonical = fs::canonicalize(&normalized)
        .map_err(|error| invalid(field, format!("cannot canonicalize path: {error}")))?;
    let canonical = strip_verbatim_local(&canonical).map_err(|message| invalid(field, message))?;
    let left = normalized.to_string_lossy().to_ascii_lowercase();
    let right = canonical.to_string_lossy().to_ascii_lowercase();
    if left != right {
        return Err(invalid(field, "path is not canonical"));
    }
    Ok(normalized)
}

fn validate_environment(environment: &BTreeMap<String, String>) -> Result<(), LaunchError> {
    for (key, value) in environment {
        let key_ok = key.starts_with("PM_")
            && key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if !key_ok {
            return Err(invalid(
                "environment",
                format!("environment key `{key}` is not an injected PM_* variable"),
            ));
        }
        if value.contains('\0') {
            return Err(invalid(
                "environment",
                format!("environment value for `{key}` contains NUL"),
            ));
        }
    }
    for key in REQUIRED_ENV_KEYS {
        if environment
            .get(key)
            .map(|value| value.is_empty())
            .unwrap_or(true)
        {
            return Err(invalid(
                "environment",
                format!("required environment variable `{key}` is missing or empty"),
            ));
        }
    }
    Ok(())
}

fn validate_cancel_file_path(path: &Path) -> Result<(), LaunchError> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid("cancelFile", "cancel file path is not valid Unicode"))?;
    validate_local_drive_absolute_path(text)
        .map_err(|error| invalid("cancelFile", error.to_string()))?;
    if path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(invalid(
            "cancelFile",
            "cancel file path must be normalized",
        ));
    }
    Ok(())
}

fn quote_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    quoted.push('\\');
                }
                quoted.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    quoted.push('\\');
                }
                quoted.push(other);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// Quote one argument using the MSVC `CommandLineToArgvW` rules; never shell
/// interpolation or concatenation.
pub fn format_command_line(executable: &Path, args: &[String]) -> Result<String, LaunchError> {
    let executable_text = executable
        .to_str()
        .ok_or_else(|| invalid("executable", "executable path is not valid Unicode"))?;
    if executable_text.contains('\0') {
        return Err(invalid("executable", "executable path contains NUL"));
    }
    let mut line = quote_arg(executable_text);
    for arg in args {
        if arg.contains('\0') {
            return Err(invalid("args", "argument contains NUL"));
        }
        line.push(' ');
        line.push_str(&quote_arg(arg));
    }
    Ok(line)
}
