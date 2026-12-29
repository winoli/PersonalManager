mod acl;
mod services;
mod tasks;
mod watch;

use super::test_support::Harness;
use serde_json::Value;
use std::time::Duration as StdDuration;

    fn audit_text(h: &Harness) -> String {
        Value::Array(
            h.db.read_json(
                "SELECT created_at, principal_type, principal_id, entry_type, action,
                        target_model, target_registration_id, upstream_provider,
                        upstream_model, duration_ms, input_tokens, output_tokens,
                        status_code, error_code
                 FROM gateway_audit_ledger ORDER BY id",
                &[],
            )
            .unwrap()
            .into_iter()
            .map(Value::Object)
            .collect(),
        )
        .to_string()
    }

    fn wait_until<T>(label: &str, mut condition: impl FnMut() -> Option<T>) -> T {
        let deadline = std::time::Instant::now() + StdDuration::from_secs(5);
        loop {
            if let Some(value) = condition() {
                return value;
            }
            if std::time::Instant::now() >= deadline {
                panic!("timed out waiting for {label}");
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }
