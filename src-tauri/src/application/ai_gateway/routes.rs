//! Logical model routes: alias/target validation, persistence and
//! resolution.

use super::*;
use super::providers::load_provider;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelTarget {
    pub provider_id: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteInput {
    pub alias: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub targets: Vec<ModelTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteView {
    pub id: String,
    pub alias: String,
    pub enabled: bool,
    pub targets: Vec<ModelTarget>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub(super) struct StoredRoute {
    pub(super) id: String,
    pub(super) alias: String,
    pub(super) enabled: bool,
    pub(super) targets: Vec<ModelTarget>,
    pub(super) created_at: String,
    pub(super) updated_at: String,
}

impl StoredRoute {
    fn view(&self) -> ModelRouteView {
        ModelRouteView {
            id: self.id.clone(),
            alias: self.alias.clone(),
            enabled: self.enabled,
            targets: self.targets.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

fn route_from_row(row: &ReadRow) -> Result<StoredRoute, AiGatewayError> {
    let targets_value: Value =
        serde_json::from_str(&row_text(row, "targets_json")).unwrap_or_else(|_| json!([]));
    let targets: Vec<ModelTarget> = serde_json::from_value(targets_value).map_err(|error| {
        AiGatewayError::storage(format!("invalid model route targets: {error}"))
    })?;
    Ok(StoredRoute {
        id: row_text(row, "id"),
        alias: row_text(row, "alias"),
        enabled: row_flag(row, "enabled"),
        targets,
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    })
}

const ROUTE_SELECT: &str = "SELECT id, alias, targets_json, enabled, created_at, updated_at \
    FROM ai_model_routes";

pub(super) fn load_routes(db: &Database) -> Result<Vec<StoredRoute>, AiGatewayError> {
    let sql = format!("{ROUTE_SELECT} ORDER BY created_at, id");
    let rows = db.read_json(&sql, &[])?;
    rows.iter().map(route_from_row).collect()
}

pub(super) fn load_route(db: &Database, id: &str) -> Result<Option<StoredRoute>, AiGatewayError> {
    let sql = format!("{ROUTE_SELECT} WHERE id = ?1");
    let rows = db.read_json(&sql, &[&id])?;
    match rows.first() {
        Some(row) => route_from_row(row).map(Some),
        None => Ok(None),
    }
}

pub(super) fn load_route_by_alias(db: &Database, alias: &str) -> Result<Option<StoredRoute>, AiGatewayError> {
    let sql = format!("{ROUTE_SELECT} WHERE alias = ?1");
    let rows = db.read_json(&sql, &[&alias])?;
    match rows.first() {
        Some(row) => route_from_row(row).map(Some),
        None => Ok(None),
    }
}

impl AiGateway {
    // -- Model routes ------------------------------------------------------

    pub fn list_ai_model_routes(&self) -> Result<Vec<ModelRouteView>, AiGatewayError> {
        Ok(load_routes(&self.inner.db)?
            .iter()
            .map(StoredRoute::view)
            .collect())
    }

    pub fn get_ai_model_route(&self, route_id: &str) -> Result<ModelRouteView, AiGatewayError> {
        let route = load_route(&self.inner.db, route_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI model route `{route_id}` not found"))
        })?;
        Ok(route.view())
    }

    pub fn create_ai_model_route(
        &self,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, AiGatewayError> {
        let normalized = self.validate_model_route(input, None)?;
        let now = format_ts(self.inner.clock.now());
        let route = StoredRoute {
            id: Uuid::new_v4().to_string(),
            alias: normalized.alias,
            enabled: normalized.enabled,
            targets: normalized.targets,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner
            .db
            .with_write_txn(|tx| insert_route_tx(tx, &route).map_err(|e| DbError::Msg(e.to_string())))?;
        Ok(route.view())
    }

    pub fn update_ai_model_route(
        &self,
        route_id: &str,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, AiGatewayError> {
        let existing = load_route(&self.inner.db, route_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI model route `{route_id}` not found"))
        })?;
        let normalized = self.validate_model_route(input, Some(&existing.id))?;
        let updated = StoredRoute {
            id: existing.id,
            alias: normalized.alias,
            enabled: normalized.enabled,
            targets: normalized.targets,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner.db.with_write_txn(|tx| {
            let changed = tx.execute(
                "UPDATE ai_model_routes
                 SET alias = ?2, targets_json = ?3, enabled = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![
                    updated.id,
                    updated.alias,
                    serde_json::to_string(&updated.targets).unwrap_or_else(|_| "[]".into()),
                    updated.enabled as i64,
                    updated.updated_at,
                ],
            )?;
            if changed != 1 {
                return Err(DbError::Msg("AI model route not found".into()));
            }
            Ok(())
        })?;
        Ok(updated.view())
    }

    pub fn delete_ai_model_route(&self, route_id: &str) -> Result<(), AiGatewayError> {
        let existing = load_route(&self.inner.db, route_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI model route `{route_id}` not found"))
        })?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM ai_model_routes WHERE id = ?1",
                params![existing.id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn validate_model_route(
        &self,
        input: ModelRouteInput,
        current_id: Option<&str>,
    ) -> Result<ModelRouteInput, AiGatewayError> {
        let alias = input.alias.trim().to_string();
        if !is_valid_alias(&alias) {
            return Err(AiGatewayError::validation(
                "model alias must match ^[a-z][a-z0-9._-]{0,63}$",
            ));
        }
        if let Some(existing) = load_route_by_alias(&self.inner.db, &alias)? {
            if current_id != Some(existing.id.as_str()) {
                return Err(AiGatewayError::conflict(format!(
                    "model alias `{alias}` already exists"
                ))
                .with_detail("alias_exists"));
            }
        }
        if input.targets.is_empty() {
            return Err(AiGatewayError::validation(
                "a model route needs at least one upstream target",
            ));
        }
        let mut targets = Vec::new();
        for raw in input.targets {
            let provider_id = raw.provider_id.trim().to_string();
            let model = raw.model.trim().to_string();
            if provider_id.is_empty() {
                return Err(AiGatewayError::validation(
                    "target providerId must not be empty",
                ));
            }
            if model.is_empty() || model.chars().count() > 200 {
                return Err(AiGatewayError::validation(
                    "target model must contain 1..=200 characters",
                ));
            }
            if load_provider(&self.inner.db, &provider_id)?.is_none() {
                return Err(AiGatewayError::validation(format!(
                    "target provider `{provider_id}` does not exist"
                )));
            }
            if targets
                .iter()
                .any(|existing: &ModelTarget| existing.provider_id == provider_id && existing.model == model)
            {
                return Err(AiGatewayError::validation(
                    "duplicate target provider/model in model route",
                ));
            }
            targets.push(ModelTarget { provider_id, model });
        }
        Ok(ModelRouteInput {
            alias,
            enabled: input.enabled,
            targets,
        })
    }

    pub fn resolve_model_route(&self, alias: &str) -> Result<ModelRouteView, AiGatewayError> {
        let route = load_route_by_alias(&self.inner.db, alias)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("logical model `{alias}` is not configured"))
        })?;
        if !route.enabled {
            return Err(AiGatewayError::not_found(format!(
                "logical model `{alias}` is disabled"
            )));
        }
        Ok(route.view())
    }
}

fn insert_route_tx(conn: &Connection, route: &StoredRoute) -> Result<(), AiGatewayError> {
    conn.execute(
        "INSERT INTO ai_model_routes (id, alias, targets_json, enabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            route.id,
            route.alias,
            serde_json::to_string(&route.targets).unwrap_or_else(|_| "[]".into()),
            route.enabled as i64,
            route.created_at,
            route.updated_at,
        ],
    )
    .map_err(|error| match error {
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            AiGatewayError::conflict("model alias already exists").with_detail("alias_exists")
        }
        other => AiGatewayError::storage(other.to_string()),
    })?;
    Ok(())
}
