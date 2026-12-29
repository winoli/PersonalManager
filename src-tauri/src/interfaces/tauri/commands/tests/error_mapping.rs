use super::*;

    // -- Error mapping ------------------------------------------------------

    #[test]
    fn ipc_error_mapping_is_stable_and_preserves_source_detail() {
        let validation: IpcError = TaskError::invalid_input("bad inputs").into();
        assert_eq!(validation.code, IpcErrorCode::Validation);
        assert_eq!(validation.detail.as_deref(), Some("invalid_input"));
        assert!(!validation.retryable);

        let task_conflict: IpcError =
            TaskError::conflict("request already queued in another slot").into();
        assert_eq!(task_conflict.code, IpcErrorCode::Conflict);
        assert!(task_conflict.retryable);

        let pending: IpcError = ServiceError::new(
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            "restart accepted; pending confirmation",
        )
        .into();
        assert_eq!(pending.code, IpcErrorCode::Conflict);
        assert!(pending.retryable);
        assert_eq!(
            pending.detail.as_deref(),
            Some("restart_accepted_pending_confirmation")
        );

        let service_conflict: IpcError = ServiceError::conflict("already running").into();
        assert_eq!(service_conflict.code, IpcErrorCode::Conflict);
        assert!(service_conflict.retryable);

        let trust: IpcError = RegistrationError {
            code: RegistrationErrorCode::TrustRequired,
            message: "trust must be confirmed".to_string(),
            conflicts_with: None,
            missing: Vec::new(),
        }
        .into();
        assert_eq!(trust.code, IpcErrorCode::Validation);
        assert_eq!(trust.detail.as_deref(), Some("trust_required"));
        assert!(!trust.retryable);

        let active: IpcError = RegistrationError {
            code: RegistrationErrorCode::ActiveRuns,
            message: "active runs prevent archive".to_string(),
            conflicts_with: None,
            missing: Vec::new(),
        }
        .into();
        assert_eq!(active.code, IpcErrorCode::Conflict);
        assert!(active.retryable);
        assert_eq!(active.detail.as_deref(), Some("active_runs"));

        let conflict: IpcError = RegistrationError {
            code: RegistrationErrorCode::PathConflict,
            message: "already registered".to_string(),
            conflicts_with: Some("reg-1".to_string()),
            missing: Vec::new(),
        }
        .into();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert!(!conflict.retryable);
        assert_eq!(conflict.entity_id.as_deref(), Some("reg-1"));

        let not_found: IpcError = ReadModelError::not_found("missing").into();
        assert_eq!(not_found.code, IpcErrorCode::NotFound);
        assert_eq!(not_found.detail.as_deref(), Some("not_found"));

        let storage: IpcError = DbError::Msg("disk full".to_string()).into();
        assert_eq!(storage.code, IpcErrorCode::Storage);
        assert_eq!(storage.detail.as_deref(), Some("msg"));
        assert_eq!(storage.message, "disk full");
    }
