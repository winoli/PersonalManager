use super::models;
use crate::application::read_models::ReadModelErrorCode;

    #[test]
    fn missing_details_return_not_found() {
        let models = models();
        assert_eq!(
            models.task_detail("missing").unwrap_err().code,
            ReadModelErrorCode::NotFound
        );
        assert_eq!(
            models.service_detail("missing").unwrap_err().code,
            ReadModelErrorCode::NotFound
        );
        assert_eq!(
            models.execution_detail("missing").unwrap_err().code,
            ReadModelErrorCode::NotFound
        );
    }
