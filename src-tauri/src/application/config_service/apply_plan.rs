use super::*;
pub(crate) fn apply_plan_tx(
    tx: &Transaction<'_>,
    planned: &[PlannedWrite],
    settings_updates: &[(String, String)],
    modules: Option<&ParsedSettings>,
) -> Result<(), ConfigError> {
    let ts = now_rfc3339();
    for (key, value_json) in settings_updates {
        upsert_setting_tx(tx, key, value_json)?;
    }
    let ctx = SectionApplyContext {
        settings: modules,
        planned,
        ts: &ts,
    };
    for codec in section_codecs() {
        codec.apply(tx, &ctx)?;
    }
    Ok(())
}

pub(crate) fn upsert_setting_tx(tx: &Transaction<'_>, key: &str, value_json: &str) -> Result<(), ConfigError> {
    tx.execute(
        "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
        params![key, value_json],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    Ok(())
}
