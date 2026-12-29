use super::common::*;
use crate::application::plugins::themes::parse_theme_document;
use crate::application::plugins::*;
use crate::application::registration_service::RegistrationService;
use crate::infrastructure::db::Database;
use serde_json::json;

#[test]
fn theme_validation_diagnostics_catalog_and_disabled_fallback() {
    let db = Database::open_in_memory().unwrap();
    let mut manifest = base_plugin_manifest("home.example.theme", "1.0.0");
    manifest["contributions"]["themes"] = json!([{
        "id": "nord-dark",
        "name": "Nord",
        "appearance": "dark",
        "extends": "cyberpunk-2077",
        "file": "themes/nord.json"
    }]);
    // Low-contrast pair: non-blocking WCAG warning.
    let theme_doc = json!({
        "schemaVersion": 1,
        "name": "Nord",
        "appearance": "dark",
        "extends": "cyberpunk-2077",
        "colors": {
            "bg.canvas": "#101010",
            "bg.surface": "#101010",
            "text.primary": "#202020",
            "accent.primary": "#fcee0a",
            "accent.foreground": "#090a10",
            "unknown.key": "#ffffff"
        },
        "shadows": {"popover": "0 6px 20px rgba(0, 0, 0, 0.45)"},
        "decorations": {"sidebarActiveIndicator": "pill", "logFontSize": 14, "logLineHeight": 22}
    });
    let pkg = plugin_package("home.example.theme", "1.0.0", &manifest);
    pkg.write_file("themes/nord.json", &theme_doc.to_string());
    let plugin = register(&db, &pkg);
    let host = PluginHostService::new(&db);
    let detail = host.package_detail(&plugin.id).unwrap();
    assert_eq!(detail.themes.len(), 1);
    let theme = &detail.themes[0];
    assert_eq!(theme.global_id, "plugin:home.example.theme:nord-dark");
    assert!(theme
        .diagnostics
        .warnings
        .iter()
        .any(|w| w.contains("unknown theme color key")));
    assert!(theme.diagnostics.contrast.iter().any(|c| !c.passes_aa));
    assert!(theme
        .diagnostics
        .warnings
        .iter()
        .any(|w| w.contains("contrast check")));

    let catalog = host.theme_catalog().unwrap();
    assert!(catalog.themes.iter().any(|t| t.id == "cyberpunk-2077"));
    assert!(catalog.themes.iter().any(|t| t.id == "notion-linear"));
    let plugin_theme = catalog
        .themes
        .iter()
        .find(|t| t.id == "plugin:home.example.theme:nord-dark")
        .expect("plugin theme in catalog");
    assert_eq!(plugin_theme.appearance, "dark");
    assert_eq!(
        plugin_theme.tokens.get("--bg-canvas").map(String::as_str),
        Some("#101010")
    );
    assert!(catalog
        .themes
        .iter()
        .any(|t| t.id == "plugin:home.example.theme:nord-dark"));

    // Disabling the theme slot removes it from the catalog (fallback).
    host.set_slot_enabled(&plugin.id, PluginSlotKind::Themes, "nord-dark", false)
        .unwrap();
    let catalog = host.theme_catalog().unwrap();
    assert!(!catalog.themes.iter().any(|t| t.id.contains("nord-dark")));
    assert!(catalog.warnings.iter().any(|w| w.contains("disabled")));

    // Removing the plugin entirely also falls back to built-ins.
    RegistrationService::new(&db).archive(&plugin.id).unwrap();
    let catalog = host.theme_catalog().unwrap();
    assert!(!catalog.themes.iter().any(|t| t.id.contains("nord-dark")));

    // Reject invalid themes at registration time (blocking).
    let mut bad_manifest = base_plugin_manifest("home.example.badtheme", "1.0.0");
    bad_manifest["contributions"]["themes"] = json!([{
        "id": "bad",
        "name": "Bad",
        "appearance": "dark",
        "extends": "cyberpunk-2077",
        "file": "themes/bad.json"
    }]);
    let bad_pkg = plugin_package("home.example.badtheme", "1.0.0", &bad_manifest);
    bad_pkg.write_file(
            "themes/bad.json",
            r##"{"schemaVersion":1,"name":"Bad","appearance":"dark","extends":"cyberpunk-2077","colors":{"bg.canvas":"javascript:alert(1)"}}"##,
        );
    assert_eq!(
        RegistrationService::new(&db)
            .precheck(&bad_pkg.root)
            .unwrap_err()
            .code,
        RegistrationErrorCode::InvalidManifest
    );
    // Unknown keys are warnings, not errors.
    let parsed_diagnostics = parse_theme_document(
        &ThemeSpecView {
            id: "nord-dark".to_string(),
            name: "Nord".to_string(),
            appearance: "dark".to_string(),
            extends: "cyberpunk-2077".to_string(),
            file: "themes/nord.json".to_string(),
        },
        &theme_doc,
    )
    .unwrap()
    .diagnostics;
    assert!(parsed_diagnostics
        .warnings
        .iter()
        .any(|w| w.contains("unknown theme color key `unknown.key`")));
    assert!(parsed_diagnostics.contrast.iter().any(|c| !c.passes_aa));
}
