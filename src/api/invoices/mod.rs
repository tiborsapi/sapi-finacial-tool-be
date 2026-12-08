//! `/api/invoices`: CRUD for invoices with status tracking and overdue detection.
//!
//! Layers: [`validation`] turns request data into typed values, [`repository`]
//! talks to PostgreSQL, and the handlers below only connect the two and log
//! the audit events.
//!
//! Tracing: each handler runs in an `invoices.*` span inside the request span
//! (see [`crate::telemetry`]), with child spans for validation and for every
//! SQL statement.

mod error;
mod model;
mod repository;
mod validation;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use chrono::{NaiveDate, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use self::{
    error::ApiError,
    model::Invoice,
    validation::{validate_filters, validate_input, InvoiceFilters, InvoiceInput},
};

pub fn router() -> Router<PgPool> {
    Router::new()
        .route("/api/invoices", get(list_invoices).post(create_invoice))
        .route(
            "/api/invoices/:id",
            get(get_invoice).put(update_invoice).delete(delete_invoice),
        )
}

/// The date used for overdue detection: the server's current UTC date.
fn today() -> NaiveDate {
    Utc::now().date_naive()
}

#[derive(Serialize)]
struct InvoiceList {
    data: Vec<Invoice>,
    pagination: Pagination,
    /// Sum of the open invoices matching the filters, across all pages.
    open_amount_cents: i64,
    /// Sum of the overdue invoices matching the filters, across all pages.
    overdue_amount_cents: i64,
}

#[derive(Serialize)]
struct Pagination {
    page: u32,
    per_page: u32,
    total_items: i64,
    total_pages: i64,
}

#[tracing::instrument(name = "invoices.list", skip_all)]
async fn list_invoices(
    State(pool): State<PgPool>,
    Query(filters): Query<InvoiceFilters>,
) -> Result<Json<InvoiceList>, ApiError> {
    let query = validate_filters(filters)?;
    let page = repository::list(&pool, &query, today()).await?;
    let page_size = query.limit();

    Ok(Json(InvoiceList {
        data: page.invoices,
        pagination: Pagination {
            page: query.page,
            per_page: query.per_page,
            total_items: page.total_items,
            total_pages: (page.total_items + page_size - 1) / page_size,
        },
        open_amount_cents: page.open_amount_cents,
        overdue_amount_cents: page.overdue_amount_cents,
    }))
}

#[tracing::instrument(name = "invoices.get", skip_all, fields(invoice.id = %id))]
async fn get_invoice(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<Invoice>, ApiError> {
    repository::find(&pool, id, today()).await.map(Json)
}

#[tracing::instrument(name = "invoices.create", skip_all)]
async fn create_invoice(
    State(pool): State<PgPool>,
    Json(input): Json<InvoiceInput>,
) -> Result<(StatusCode, Json<Invoice>), ApiError> {
    let draft = validate_input(input)?;
    let invoice = repository::insert(&pool, draft, today()).await?;

    tracing::info!(
        invoice_id = %invoice.id,
        invoice_number = %invoice.invoice_number,
        status = invoice.status.as_str(),
        "invoice_created"
    );
    Ok((StatusCode::CREATED, Json(invoice)))
}

#[tracing::instrument(name = "invoices.update", skip_all, fields(invoice.id = %id))]
async fn update_invoice(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(input): Json<InvoiceInput>,
) -> Result<Json<Invoice>, ApiError> {
    let draft = validate_input(input)?;
    let repository::Updated {
        previous_status,
        invoice,
    } = repository::update(&pool, id, draft, today()).await?;

    tracing::info!(
        invoice_id = %invoice.id,
        invoice_number = %invoice.invoice_number,
        "invoice_updated"
    );
    if previous_status != invoice.status {
        tracing::info!(
            invoice_id = %invoice.id,
            invoice_number = %invoice.invoice_number,
            from = previous_status.as_str(),
            to = invoice.status.as_str(),
            "invoice_status_changed"
        );
    }
    Ok(Json(invoice))
}

#[tracing::instrument(name = "invoices.delete", skip_all, fields(invoice.id = %id))]
async fn delete_invoice(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    repository::delete(&pool, id).await?;
    tracing::info!(invoice_id = %id, "invoice_deleted");
    Ok(StatusCode::NO_CONTENT)
}
