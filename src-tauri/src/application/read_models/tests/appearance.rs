use super::{insert_theme_plugin, models};
use crate::application::read_models::*;
use crate::infrastructure::db::Database;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;

    #[test]
    fn appearance_defaults_match_first_start_migration_and_updates_bump_revision() {
        let models = models();
        let initial = models.appearance_settings().unwrap();
        assert_eq!(initial.theme, "system");
        assert_eq!(initial.preferred_light_theme, "notion-linear");
        assert_eq!(initial.preferred_dark_theme, "cyberpunk-2077");
        assert_eq!(initial.density, "comfortable");

        let updated = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("cyberpunk-2077".to_string()),
                density: Some("compact".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(updated.theme, "cyberpunk-2077");
        assert_eq!(updated.density, "compact");
        assert_eq!(updated.preferred_light_theme, "notion-linear");
        assert!(updated.revision > initial.revision);

        let reread = models.appearance_settings().unwrap();
        assert_eq!(reread.theme, "cyberpunk-2077");
        assert_eq!(reread.density, "compact");
        assert_eq!(reread.revision, updated.revision);
    }

    #[test]
    fn appearance_update_rejects_unknown_or_non_builtin_values_without_writing() {
        let models = models();
        let before = models.appearance_settings().unwrap();

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("tokyo-night".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:com.example:dark".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("system".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                density: Some("cozy".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest::default())
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        // A partially invalid update must not persist its valid fields.
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                density: Some("compact".to_string()),
                theme: Some("tokyo-night".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let after = models.appearance_settings().unwrap();
        assert_eq!(after.theme, before.theme);
        assert_eq!(after.density, before.density);
        assert_eq!(after.revision, before.revision);
    }

    #[test]
    fn plugin_theme_settings_persist_while_registered_and_enabled_and_reject_when_removed() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_theme_plugin(
            &db,
            "p-theme",
            "home.example.theme",
            json!([
                {
                    "id": "dawn",
                    "name": "Dawn",
                    "appearance": "light",
                    "extends": "notion-linear",
                    "file": "themes/dawn.json"
                },
                {
                    "id": "midnight",
                    "name": "Midnight",
                    "appearance": "dark",
                    "extends": "cyberpunk-2077",
                    "file": "themes/midnight.json"
                }
            ]),
            json!({ "dawn": true, "midnight": true }),
        );

        let saved = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:midnight".to_string()),
                preferred_light_theme: Some("plugin:home.example.theme:dawn".to_string()),
                preferred_dark_theme: Some("plugin:home.example.theme:midnight".to_string()),
                density: None,
            })
            .unwrap();
        assert_eq!(saved.theme, "plugin:home.example.theme:midnight");
        assert_eq!(saved.preferred_light_theme, "plugin:home.example.theme:dawn");
        assert_eq!(saved.preferred_dark_theme, "plugin:home.example.theme:midnight");

        // The plugin theme IDs round-trip through the persisted settings store.
        let reread = models.appearance_settings().unwrap();
        assert_eq!(reread.theme, saved.theme);
        assert_eq!(reread.preferred_light_theme, saved.preferred_light_theme);
        assert_eq!(reread.preferred_dark_theme, saved.preferred_dark_theme);

        // Unknown, malformed, and disabled plugin themes are rejected without writes.
        for bad in [
            "plugin:home.example.other:midnight",
            "plugin:home.example.theme:missing",
            "plugin:home.example.theme",
            "plugin::midnight",
            "plugin:home.example.theme:midnight:extra",
        ] {
            let before = models.appearance_settings().unwrap();
            let err = models
                .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                    theme: Some(bad.to_string()),
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(err.code, ReadModelErrorCode::Validation, "theme={bad}");
            assert_eq!(models.appearance_settings().unwrap().revision, before.revision);
        }
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET enabled_slots_json = ?1 WHERE id = 'p-theme'",
                params![json!({
                    "sidebarPages": {},
                    "dashboardWidgets": {},
                    "detailTabs": {},
                    "detailActions": {},
                    "themes": { "dawn": true, "midnight": false }
                })
                .to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:midnight".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        // Removing (archiving) the plugin removes its themes from the selectable set.
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts
                 SET removed_at = '2026-01-02T00:00:00.000Z'
                 WHERE id = 'p-theme'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let before_removed = models.appearance_settings().unwrap();
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:dawn".to_string()),
                preferred_light_theme: Some("plugin:home.example.theme:dawn".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
        let after_removed = models.appearance_settings().unwrap();
        assert_eq!(after_removed.theme, before_removed.theme);
        assert_eq!(
            after_removed.preferred_light_theme,
            before_removed.preferred_light_theme
        );
        assert_eq!(after_removed.revision, before_removed.revision);
    }

    #[test]
    fn plugin_preferred_themes_must_match_slot_appearance_while_builtins_are_unchanged() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_theme_plugin(
            &db,
            "p-theme",
            "home.example.theme",
            json!([
                {
                    "id": "dawn",
                    "name": "Dawn",
                    "appearance": "light",
                    "extends": "notion-linear",
                    "file": "themes/dawn.json"
                },
                {
                    "id": "midnight",
                    "name": "Midnight",
                    "appearance": "dark",
                    "extends": "cyberpunk-2077",
                    "file": "themes/midnight.json"
                }
            ]),
            json!({ "dawn": true, "midnight": true }),
        );

        // A dark plugin theme cannot fill preferredLightTheme and a light one
        // cannot fill preferredDarkTheme.
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("plugin:home.example.theme:midnight".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_dark_theme: Some("plugin:home.example.theme:dawn".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        // Matching plugin themes are accepted in their semantic slot.
        let saved = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("plugin:home.example.theme:dawn".to_string()),
                preferred_dark_theme: Some("plugin:home.example.theme:midnight".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(saved.preferred_light_theme, "plugin:home.example.theme:dawn");
        assert_eq!(saved.preferred_dark_theme, "plugin:home.example.theme:midnight");

        // The explicit preference accepts either plugin appearance as-is.
        let explicit = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:dawn".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(explicit.theme, "plugin:home.example.theme:dawn");

        // Built-in preferred theme behavior is unchanged: both built-ins remain
        // accepted in either slot, and `system` is still rejected there.
        let builtin = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("cyberpunk-2077".to_string()),
                preferred_dark_theme: Some("notion-linear".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(builtin.preferred_light_theme, "cyberpunk-2077");
        assert_eq!(builtin.preferred_dark_theme, "notion-linear");
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("system".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_dark_theme: Some("plugin:home.example.missing:dawn".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
    }
