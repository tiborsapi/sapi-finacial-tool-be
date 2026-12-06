//! Error type of the invoice API, rendered as `{ "error": "..." }`.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

/// PostgreSQL SQLSTATE codes the invoice API turns into client errors.
mod sqlstate {
    pub const UNIQUE_VIOLATION: &str = "23505";
    pub const FOREIGN_KEY_VIOLATION: &str = "23503";
    pub const CHECK_VIOLATION: &str = "23514";
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn unprocessable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: message.into(),
        }
    }

    pub fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "Invoice not found".to_owned(),
        }
    }

    pub fn internal(error: sqlx::Error) -> Self {
        tracing::error!(%error, "Invoice request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "The invoice request could not be completed".to_owned(),
        }
    }

    /// Maps a failed write: constraint violations become client errors,
    /// anything else is an internal error.
    pub fn from_write(error: sqlx::Error) -> Self {
        let code = error
            .as_database_error()
            .and_then(|db_error| db_error.code());
        match code.as_deref().and_then(Self::for_constraint) {
            Some(client_error) => client_error,
            None => Self::internal(error),
        }
    }

    fn for_constraint(code: &str) -> Option<Self> {
        match code {
            sqlstate::UNIQUE_VIOLATION => Some(Self {
                status: StatusCode::CONFLICT,
                message: "An invoice with this number already exists".to_owned(),
            }),
            sqlstate::FOREIGN_KEY_VIOLATION => {
                Some(Self::unprocessable("The linked income does not exist"))
            }
            sqlstate::CHECK_VIOLATION => {
                Some(Self::unprocessable("The invoice violates a data rule"))
            }
            _ => None,
        }
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // UT-09 (the database-backed paths are covered by the API integration tests)
    #[test]
    fn maps_constraint_violations_to_client_errors() {
        let status = |code| ApiError::for_constraint(code).map(|error| error.status);
        assert_eq!(status("23505"), Some(StatusCode::CONFLICT));
        assert_eq!(status("23503"), Some(StatusCode::UNPROCESSABLE_ENTITY));
        assert_eq!(status("23514"), Some(StatusCode::UNPROCESSABLE_ENTITY));
        assert_eq!(status("40001"), None);
    }

    #[test]
    fn maps_other_failures_to_internal_errors() {
        assert_eq!(
            ApiError::from_write(sqlx::Error::PoolClosed).status,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(ApiError::not_found().status, StatusCode::NOT_FOUND);
    }
}
