use tauri_specta::{collect_commands, Builder};

/// Single source of truth for the Tauri IPC command list.
/// Both the runtime `invoke_handler` and the TypeScript export use this.
pub fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![
        crate::runtime::log_stream::subscribe_log_append,
        crate::runtime::log_stream::unsubscribe_log_append,
        super::get_shell_navigation,
        super::get_dashboard,
        super::get_activity_page,
        super::get_archived_registration_detail,
        super::get_task_detail,
        super::get_service_detail,
        super::get_execution_detail,
        super::get_appearance_settings,
        super::search_shell,
        super::get_notifications,
        super::list_notification_channels,
        super::create_notification_channel,
        super::update_notification_channel,
        super::delete_notification_channel,
        super::test_notification_channel,
        super::list_notification_routes,
        super::create_notification_route,
        super::update_notification_route,
        super::delete_notification_route,
        super::get_notification_deliveries,
        super::get_quiet_hours,
        super::update_quiet_hours,
        super::get_gateway_settings,
        super::update_gateway_settings,
        super::get_gateway_status,
        super::get_gateway_usage_summary,
        super::start_gateway,
        super::stop_gateway,
        super::list_ai_providers,
        super::get_ai_provider,
        super::create_ai_provider,
        super::update_ai_provider,
        super::delete_ai_provider,
        super::test_ai_provider,
        super::list_ai_model_routes,
        super::get_ai_model_route,
        super::create_ai_model_route,
        super::update_ai_model_route,
        super::delete_ai_model_route,
        super::get_script_ai_policy,
        super::save_script_ai_policy,
        super::delete_script_ai_policy,
        super::list_external_callers,
        super::get_external_caller,
        super::create_external_caller,
        super::update_external_caller,
        super::delete_external_caller,
        super::set_external_caller_enabled,
        super::rotate_external_caller_token,
        super::revoke_external_caller_token,
        super::list_caller_script_permissions,
        super::set_caller_script_permission,
        super::delete_caller_script_permission,
        super::get_gateway_audit,
        super::export_config,
        super::preview_config_import,
        super::apply_config_import,
        super::preview_task_schedule,
        super::get_task_schedule,
        super::save_task_schedule,
        super::set_task_schedule_enabled,
        super::delete_task_schedule,
        super::update_task_policy,
        super::update_service_policy,
        super::update_appearance_settings,
        super::mark_notifications_read,
        super::mark_notification_ids_read,
        super::precheck_registration,
        super::register_package,
        super::archive_registration,
        super::get_plugin_package_detail,
        super::resolve_plugin_media,
        super::resolve_plugin_media_artifact,
        super::set_plugin_slot_enabled,
        super::set_plugin_widget_order,
        super::set_plugin_permissions,
        super::set_plugin_authorized_targets,
        super::set_plugin_media_roots,
        super::set_plugin_dev_ui_url,
        super::set_plugin_action_concurrency,
        super::reload_plugin,
        super::list_plugin_action_runs,
        super::start_plugin_action,
        super::cancel_plugin_action,
        super::get_plugin_kv_usage,
        super::clear_plugin_kv,
        super::plugin_ai_models,
        super::plugin_ai_chat,
        super::plugin_ai_chat_stream,
        super::abort_plugin_ai_stream,
        super::list_plugin_capability_targets,
        super::get_plugin_capability_task_status,
        super::run_plugin_capability_task,
        super::get_plugin_capability_request,
        super::cancel_plugin_capability_request,
        super::get_plugin_capability_execution,
        super::get_plugin_capability_execution_result,
        super::get_plugin_capability_artifacts,
        super::stop_plugin_capability_execution,
        super::get_plugin_capability_service_status,
        super::get_plugin_capability_service_dependency,
        super::start_plugin_capability_service,
        super::restart_plugin_capability_service,
        super::stop_plugin_capability_service,
        super::get_plugin_kv,
        super::set_plugin_kv,
        super::delete_plugin_kv,
        super::list_plugin_kv_keys,
        super::send_plugin_notification,
        super::open_plugin_external_url,
        super::reveal_plugin_path,
        super::get_plugin_theme_catalog,
        super::get_plugin_contributions,
        super::list_plugin_service_dependencies,
        super::bind_plugin_service,
        super::unbind_plugin_service,
        super::control_plugin_service,
        super::run_task,
        super::stop_execution,
        super::stop_task_executions,
        super::cancel_queued_request,
        super::start_service,
        super::stop_service,
        super::restart_service,
        super::get_task_request_history,
        super::get_request_detail,
        super::get_execution_history,
        super::get_service_session_history,
        super::get_service_session_detail,
        super::get_run_log_page,
        super::tail_run_log,
        super::get_service_log_page,
        super::tail_service_log,
    ])
}

/// Export TypeScript bindings to `src/api/generated.ts`.
/// Run via: `cargo test export_bindings --manifest-path src-tauri/Cargo.toml -- --ignored --nocapture`
#[cfg(test)]
pub fn export_ts() {
    let builder = specta_builder();
    builder
        .export(
            specta_typescript::Typescript::default()
                // i64/u64 fields (e.g. ActivityItem.id SQLite rowid) are emitted as
                // `number` to match the existing frontend contract. Values in this
                // system stay within JS safe-integer range.
                .bigint(specta_typescript::BigIntExportBehavior::Number)
                .header("// @ts-nocheck\n// AUTO-GENERATED by tauri-specta. Do not hand-edit.\n// Re-generate: cargo test export_bindings --manifest-path src-tauri/Cargo.toml -- --ignored --nocapture"),
            "../src/api/generated.ts",
        )
        .expect("Failed to export TypeScript bindings");
}

#[cfg(test)]
mod tests {
    use super::export_ts;

    /// Re-generates `src/api/generated.ts` from the live Tauri command contract.
    /// Intentionally `#[ignore]`d so normal test runs don't rewrite sources;
    /// run it explicitly when the command contract changes.
    #[test]
    #[ignore]
    fn export_bindings() {
        export_ts();
    }
}
