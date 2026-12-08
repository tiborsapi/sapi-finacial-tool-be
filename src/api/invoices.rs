use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch},
    Json, Router,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

const DEFAULT_PAGE_SIZE: u32 = 10;
const MAX_PAGE_SIZE: u32 = 100;

pub fn router() -> Router<PgPool> {
    Router::new()
        .route("/api/invoices", get(list_invoices).post(create_invoice))
        .route(
            "/api/invoices/:id",
            get(get_invoice).put(update_invoice).delete(delete_invoice),
        )
        .route("/api/invoices/:id/status", patch(update_status))
}

#[derive(Debug, Serialize, FromRow)]
pub struct Invoice {
    id: Uuid,
    transaction_id: Option<Uuid>,
    invoice_number: String,
    amount_cents: i64,
    issued_on: NaiveDate,
    due_on: NaiveDate,
    status: String,
    notes: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct InvoiceInput {
    transaction_id: Option<Uuid>,
    invoice_number: String,
    amount_cents: i64,
    issued_on: NaiveDate,
    due_on: NaiveDate,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StatusInput {
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct InvoiceFilters {
    page: u32,
    per_page: u32,
    status: Option<String>,
}

impl Default for InvoiceFilters {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: DEFAULT_PAGE_SIZE,
            status: None,
        }
    }
}

#[derive(Serialize)]
struct InvoiceList {
    data: Vec<Invoice>,
    pagination: Pagination,
}

#[derive(Serialize)]
struct Pagination {
    page: u32,
    per_page: u32,
    total_items: i64,
    total_pages: i64,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: message.into(),
        }
    }
    fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "Invoice not found".to_owned(),
        }
    }
    fn internal(error: sqlx::Error) -> Self {
        tracing::error!(%error, "Invoice request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "The invoice request could not be completed".to_owned(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorResponse {
                error: self.message,
            }),
        )
            .into_response()
    }
}

fn validate_input(mut input: InvoiceInput) -> Result<InvoiceInput, ApiError> {
    input.invoice_number = input.invoice_number.trim().to_owned();
    input.notes = input
        .notes
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if input.invoice_number.is_empty() || input.invoice_number.len() > 120 {
        return Err(ApiError::bad_request(
            "Invoice number must contain between 1 and 120 characters",
        ));
    }
    if input.amount_cents <= 0 {
        return Err(ApiError::bad_request("Amount must be greater than zero"));
    }
    if input.due_on < input.issued_on {
        return Err(ApiError::bad_request(
            "Due date must be on or after issue date",
        ));
    }
    if input.notes.as_ref().is_some_and(|notes| notes.len() > 500) {
        return Err(ApiError::bad_request(
            "Notes must be at most 500 characters",
        ));
    }
    Ok(input)
}

fn validate_filters(filters: &InvoiceFilters) -> Result<(), ApiError> {
    if filters.page == 0 || filters.per_page == 0 || filters.per_page > MAX_PAGE_SIZE {
        return Err(ApiError::bad_request(
            "Page must be at least 1 and page size must be between 1 and 100",
        ));
    }
    if filters
        .status
        .as_deref()
        .is_some_and(|status| !matches!(status, "open" | "paid" | "overdue"))
    {
        return Err(ApiError::bad_request(
            "Status must be open, paid, or overdue",
        ));
    }
    Ok(())
}

const STATUS_SQL: &str =
    "CASE WHEN status = 'open' AND due_on < CURRENT_DATE THEN 'overdue' ELSE status END";

async fn list_invoices(
    State(pool): State<PgPool>,
    Query(filters): Query<InvoiceFilters>,
) -> Result<Json<InvoiceList>, ApiError> {
    validate_filters(&filters)?;
    let status = filters.status.as_deref();
    let page_size = i64::from(filters.per_page);
    let offset = i64::from(filters.page - 1) * page_size;
    let where_clause = format!("($1::text IS NULL OR ({STATUS_SQL}) = $1)");
    let total_items: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM invoices WHERE {where_clause}"
    ))
    .bind(status)
    .fetch_one(&pool)
    .await
    .map_err(ApiError::internal)?;
    let data = sqlx::query_as::<_, Invoice>(&format!(
        "SELECT id, transaction_id, invoice_number, amount_cents, issued_on, due_on, {STATUS_SQL} AS status, notes, created_at, updated_at
         FROM invoices WHERE {where_clause} ORDER BY due_on ASC, id ASC LIMIT $2 OFFSET $3"
    )).bind(status).bind(page_size).bind(offset).fetch_all(&pool).await.map_err(ApiError::internal)?;
    Ok(Json(InvoiceList {
        data,
        pagination: Pagination {
            page: filters.page,
            per_page: filters.per_page,
            total_items,
            total_pages: (total_items + page_size - 1) / page_size,
        },
    }))
}

async fn get_invoice(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<Invoice>, ApiError> {
    sqlx::query_as::<_, Invoice>(&format!("SELECT id, transaction_id, invoice_number, amount_cents, issued_on, due_on, {STATUS_SQL} AS status, notes, created_at, updated_at FROM invoices WHERE id = $1"))
        .bind(id).fetch_optional(&pool).await.map_err(ApiError::internal)?.map(Json).ok_or_else(ApiError::not_found)
}

async fn create_invoice(
    State(pool): State<PgPool>,
    Json(input): Json<InvoiceInput>,
) -> Result<(StatusCode, Json<Invoice>), ApiError> {
    let input = validate_input(input)?;
    let id = Uuid::new_v4();
    let invoice = sqlx::query_as::<_, Invoice>(&format!(
        "INSERT INTO invoices (id, transaction_id, invoice_number, amount_cents, issued_on, due_on, notes)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id, transaction_id, invoice_number, amount_cents, issued_on, due_on, {STATUS_SQL} AS status, notes, created_at, updated_at"
    )).bind(id).bind(input.transaction_id).bind(input.invoice_number).bind(input.amount_cents).bind(input.issued_on).bind(input.due_on).bind(input.notes)
        .fetch_one(&pool).await.map_err(ApiError::internal)?;
    tracing::info!(invoice_id = %id, "invoice_created");
    Ok((StatusCode::CREATED, Json(invoice)))
}

async fn update_invoice(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(input): Json<InvoiceInput>,
) -> Result<Json<Invoice>, ApiError> {
    let input = validate_input(input)?;
    let invoice = sqlx::query_as::<_, Invoice>(&format!(
        "UPDATE invoices SET transaction_id = $2, invoice_number = $3, amount_cents = $4, issued_on = $5, due_on = $6, notes = $7, updated_at = NOW()
         WHERE id = $1 RETURNING id, transaction_id, invoice_number, amount_cents, issued_on, due_on, {STATUS_SQL} AS status, notes, created_at, updated_at"
    )).bind(id).bind(input.transaction_id).bind(input.invoice_number).bind(input.amount_cents).bind(input.issued_on).bind(input.due_on).bind(input.notes)
        .fetch_optional(&pool).await.map_err(ApiError::internal)?.ok_or_else(ApiError::not_found)?;
    tracing::info!(invoice_id = %id, "invoice_updated");
    Ok(Json(invoice))
}

async fn update_status(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(input): Json<StatusInput>,
) -> Result<Json<Invoice>, ApiError> {
    if !matches!(input.status.as_str(), "open" | "paid") {
        return Err(ApiError::bad_request("Status must be open or paid"));
    }
    let invoice = sqlx::query_as::<_, Invoice>(&format!(
        "UPDATE invoices SET status = $2, updated_at = NOW() WHERE id = $1
         RETURNING id, transaction_id, invoice_number, amount_cents, issued_on, due_on, {STATUS_SQL} AS status, notes, created_at, updated_at"
    )).bind(id).bind(input.status).fetch_optional(&pool).await.map_err(ApiError::internal)?.ok_or_else(ApiError::not_found)?;
    tracing::info!(invoice_id = %id, "invoice_status_updated");
    Ok(Json(invoice))
}

async fn delete_invoice(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let result = sqlx::query("DELETE FROM invoices WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .map_err(ApiError::internal)?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    tracing::info!(invoice_id = %id, "invoice_deleted");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_input() -> InvoiceInput {
        InvoiceInput {
            transaction_id: None,
            invoice_number: "INV-001".to_owned(),
            amount_cents: 1250,
            issued_on: NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            due_on: NaiveDate::from_ymd_opt(2026, 5, 15).unwrap(),
            notes: Some("  hosting  ".to_owned()),
        }
    }

    #[test]
    fn normalizes_and_accepts_invoice_input() {
        let value = validate_input(valid_input()).unwrap();
        assert_eq!(value.invoice_number, "INV-001");
        assert_eq!(value.notes.as_deref(), Some("hosting"));
    }

    #[test]
    fn rejects_invalid_amount_dates_and_statuses() {
        let mut amount = valid_input();
        amount.amount_cents = 0;
        let mut dates = valid_input();
        dates.due_on = dates.issued_on.pred_opt().unwrap();
        assert!(validate_input(amount).is_err());
        assert!(validate_input(dates).is_err());
        assert!(validate_filters(&InvoiceFilters {
            status: Some("cancelled".to_owned()),
            ..Default::default()
        })
        .is_err());
    }
}
