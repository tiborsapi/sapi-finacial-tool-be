//! Finance management backend: an Axum API over PostgreSQL.

pub mod api;
pub mod config;
pub mod db;

use axum::{routing::get, Router};
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

/// Builds the HTTP application. Used by the server binary and the API tests.
pub fn app(pool: PgPool) -> Router {
    Router::new()
        .merge(api::incomes::router())
        .merge(api::invoices::router())
        .route("/health", get(api::health::health_check))
        .layer(TraceLayer::new_for_http())
        .with_state(pool)
}
