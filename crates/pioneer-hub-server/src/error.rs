//! Error types and HTTP error responses for `pioneer-hub-server`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pioneer_hub_contract::ValidationError;
use serde::Serialize;

fn format_validation_errors(errs: &[ValidationError]) -> String {
    errs.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Unified server error type.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[cfg(feature="doc_archive")]
    #[error("{1}")]
    Lifecycle(StatusCode, String, Option<String>),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("event log error: {0}")]
    EventLog(String),

    #[error("sqlite error: {0}")]
    Sqlite(String),

    #[error("projection error: {0}")]
    Projection(String),

    #[error("dataset validation failed: {}", format_validation_errors(.0))]
    Validation(Vec<ValidationError>),

    #[error("hub data directory is locked: {owner_summary}")]
    Locked { owner_summary: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("Independent review required: {0}")]
    Review(String),

    #[cfg(feature = "task_edit")]
    #[error("Another editor changed {0}. Compare the latest value before saving.")]
    TaskConflict(&'static str),
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
    code: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    validation_errors: Vec<ValidationError>,
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        #[cfg(feature="doc_archive")]
        if let Self::Lifecycle(status, message, current) = &self {
            return (*status, Json(serde_json::json!({"error":message,"current_doc_id":current}))).into_response();
        }
        let message = self.to_string();
        let (status, code, validation_errors) = match self {
            #[cfg(feature="doc_archive")]
            Self::Lifecycle(..) => unreachable!(),
            #[cfg(feature = "task_edit")]
            Self::TaskConflict(_) => (StatusCode::CONFLICT, "task_edit_conflict", Vec::new()),
            Self::Locked { .. } => (StatusCode::CONFLICT, "hub_locked", Vec::new()),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "not_found", Vec::new()),
            Self::Review(_) => (StatusCode::BAD_REQUEST,"skeptic_review_required",Vec::new()),
            Self::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request", Vec::new()),
            Self::Validation(errs) => (StatusCode::BAD_REQUEST, "validation_error", errs),
            Self::EventLog(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "event_log_error",
                Vec::new(),
            ),
            Self::Sqlite(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "sqlite_error",
                Vec::new(),
            ),
            Self::Projection(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "projection_error",
                Vec::new(),
            ),
            Self::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "io_error", Vec::new()),
            Self::Json(_) => (StatusCode::INTERNAL_SERVER_ERROR, "json_error", Vec::new()),
        };

        let body = ErrorBody {
            error: message,
            code,
            validation_errors,
        };
        (status, Json(body)).into_response()
    }
}
