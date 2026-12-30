//! Errors returned by the API, as JSON `{"error": "..."}` with a fitting status.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Debug)]
pub enum AppError {
    NotFound(String),
    BadRequest(String),
    Conflict(String),
    Unauthorized(String),
    /// The user can see the thing but may not do this to it.
    Forbidden(String),
    /// The request body is over a size limit.
    TooLarge(String),
    Internal(anyhow::Error),
}

pub type AppResult<T> = Result<T, AppError>;

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppError::NotFound(m)
            | AppError::BadRequest(m)
            | AppError::Conflict(m)
            | AppError::Unauthorized(m)
            | AppError::Forbidden(m)
            | AppError::TooLarge(m) => f.write_str(m),
            AppError::Internal(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for AppError {}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::RowNotFound = e {
            return AppError::NotFound("not found".into());
        }
        if let sqlx::Error::Database(db) = &e {
            let msg = db.message().to_string();
            match db.code().as_deref() {
                // Raised by the nodes_check_move trigger.
                Some("OF001" | "OF002" | "OF003") => return AppError::Conflict(msg),
                // Raised by memberships_check and acl_id_check.
                // And by relations_check (OF011) and relation_kind_sync (OF013).
                Some("OF004" | "OF005" | "OF007" | "OF008" | "OF011" | "OF013") => {
                    return AppError::BadRequest(msg);
                }
                // Raised by actions_guard.
                Some("OF006") => return AppError::Conflict(msg),
                // Raised when a folder does not take a type, and by
                // relations_check when a symmetric kind relates two twice.
                Some("OF010" | "OF012") => return AppError::Conflict(msg),
                Some("23505") => {
                    return AppError::Conflict("that item is already in the target folder".into());
                }
                Some("23503") => {
                    return AppError::Conflict(
                        "the target does not exist or is in another tree".into(),
                    );
                }
                Some("23514") => return AppError::BadRequest("invalid value: ".to_string() + &msg),
                _ => {}
            }
        }
        AppError::Internal(e.into())
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Internal(e)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = match &self {
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::Conflict(_) => StatusCode::CONFLICT,
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AppError::Forbidden(_) => StatusCode::FORBIDDEN,
            AppError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            AppError::Internal(e) => {
                tracing::error!("internal error: {e:#}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let message = match &self {
            AppError::Internal(_) => "internal server error".to_string(),
            other => other.to_string(),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}
