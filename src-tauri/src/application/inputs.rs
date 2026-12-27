//! Parameterized task inputs (doc/01 §6.2.2): schedule presets, the
//! "may this schedule be enabled" guard and redaction of manual values.
//!
//! Pure helpers over a validated [`Manifest`]; the authoritative value
//! validation stays in `protocol::context_builder::resolve_task_inputs`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::protocol::context_builder::resolve_task_inputs;
use crate::protocol::manifest_loader::{InputSpec, InputType, Manifest};

fn declared(manifest: &Manifest) -> &[InputSpec] {
    manifest.inputs.as_deref().unwrap_or(&[])
}

/// Keys that must never be persisted: `secret: true` inputs.
pub fn secret_keys(manifest: &Manifest) -> HashSet<String> {
    declared(manifest)
        .iter()
        .filter(|input| input.secret)
        .map(|input| input.key.clone())
        .collect()
}

fn provided(preset: &Map<String, Value>, key: &str) -> bool {
    match preset.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// Why a preset may not be stored at all: undeclared keys, secret keys, or
/// values that fail the manifest's own input validation.
pub fn preset_violations(manifest: &Manifest, preset: &Map<String, Value>) -> Vec<String> {
    let declared = declared(manifest);
    let keys: HashSet<&str> = declared.iter().map(|input| input.key.as_str()).collect();
    let mut violations = Vec::new();
    for key in preset.keys() {
        if !keys.contains(key.as_str()) {
            violations.push(format!("input `{key}` is not declared by this manifest"));
        }
    }
    for input in declared {
        if input.secret && preset.contains_key(&input.key) {
            violations.push(format!(
                "secret input `{}` must not be stored in scheduledInputs",
                input.key
            ));
        }
    }
    if violations.is_empty() {
        if let Err(error) = resolve_task_inputs(manifest, preset) {
            violations.push(error.to_string());
        }
    }
    violations
}

/// Reasons a schedule must stay disabled: after applying manifest defaults
/// (booleans default to `false`) a required input is still unsatisfied, or a
/// required input is secret and therefore can never be preset.
pub fn enable_blockers(manifest: &Manifest, preset: Option<&Map<String, Value>>) -> Vec<String> {
    let mut blockers = Vec::new();
    for input in declared(manifest) {
        if !input.required {
            continue;
        }
        if input.secret {
            blockers.push(format!(
                "required secret input `{}` cannot be preset for scheduled runs",
                input.key
            ));
            continue;
        }
        if input.input_type == InputType::Boolean || input.default.is_some() {
            continue;
        }
        if preset.is_some_and(|preset| provided(preset, &input.key)) {
            continue;
        }
        blockers.push(format!(
            "required input `{}` has neither a manifest default nor a scheduled preset",
            input.key
        ));
    }
    blockers
}

/// Last manual run values without any secret input.
pub fn redacted_manual_inputs(manifest: &Manifest, resolved: &Map<String, Value>) -> Map<String, Value> {
    let secrets = secret_keys(manifest);
    resolved
        .iter()
        .filter(|(key, _)| !secrets.contains(key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::manifest_loader::parse_manifest_bytes;

    fn build_manifest(inputs: &str) -> Manifest {
        let raw = format!(
            r#"{{"manifestVersion":1,"protocolVersion":"1.1","id":"demo.task","name":"Demo","version":"1.0.0","kind":"task","entry":{{"executable":"run.cmd"}},"inputs":{inputs}}}"#
        );
        parse_manifest_bytes(raw.as_bytes()).expect("manifest parses")
    }

    #[test]
    fn preset_rejects_unknown_and_secret_keys() {
        let manifest = build_manifest(
            r#"[{"key":"query","label":"Q","type":"string","required":true},
                {"key":"token","label":"T","type":"string","secret":true},
                {"key":"count","label":"C","type":"number","min":1,"max":5}]"#,
        );
        let mut preset = Map::new();
        preset.insert("token".into(), Value::String("s3cret".into()));
        preset.insert("other".into(), Value::String("x".into()));
        let violations = preset_violations(&manifest, &preset);
        assert_eq!(violations.len(), 2, "{violations:?}");
        assert!(violations.iter().any(|v| v.contains("secret input `token`")));
        assert!(violations.iter().any(|v| v.contains("`other` is not declared")));

        let mut invalid = Map::new();
        invalid.insert("count".into(), json_number(9.0));
        let violations = preset_violations(&manifest, &invalid);
        assert_eq!(violations.len(), 1, "{violations:?}");
    }

    #[test]
    fn enable_blockers_cover_required_secret_and_missing_preset() {
        let manifest = build_manifest(
            r#"[{"key":"query","label":"Q","type":"string","required":true},
                {"key":"token","label":"T","type":"string","secret":true,"required":true},
                {"key":"flag","label":"F","type":"boolean","required":true},
                {"key":"unit","label":"U","type":"string","required":true,"default":"kg"}]"#,
        );
        let blockers = enable_blockers(&manifest, None);
        assert_eq!(blockers.len(), 2, "{blockers:?}");
        assert!(blockers.iter().any(|b| b.contains("secret input `token`")));
        assert!(blockers.iter().any(|b| b.contains("required input `query`")));

        let mut preset = Map::new();
        preset.insert("query".into(), Value::String("backup".into()));
        let blockers = enable_blockers(&manifest, Some(&preset));
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert!(blockers[0].contains("secret input `token`"));

        let no_secret = build_manifest(
            r#"[{"key":"query","label":"Q","type":"string","required":true},
                {"key":"flag","label":"F","type":"boolean","required":true}]"#,
        );
        assert!(enable_blockers(&no_secret, Some(&preset)).is_empty());
        assert_eq!(enable_blockers(&no_secret, None).len(), 1);
    }

    #[test]
    fn manual_values_drop_secret_inputs() {
        let manifest = build_manifest(
            r#"[{"key":"query","label":"Q","type":"string"},
                {"key":"token","label":"T","type":"string","secret":true}]"#,
        );
        let mut resolved = Map::new();
        resolved.insert("query".into(), Value::String("backup".into()));
        resolved.insert("token".into(), Value::String("s3cret".into()));
        let redacted = redacted_manual_inputs(&manifest, &resolved);
        assert_eq!(redacted.len(), 1);
        assert_eq!(redacted.get("query"), Some(&Value::String("backup".into())));
        assert!(!redacted.contains_key("token"));
    }

    fn json_number(value: f64) -> Value {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .expect("finite")
    }
}
