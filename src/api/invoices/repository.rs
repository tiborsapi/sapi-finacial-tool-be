//! PostgreSQL access for invoices. Every query is parameterized; the only
//! interpolated SQL fragments are compile-time constants and allowlisted
//! sort columns from [`ListQuery`].
//!
//! Each SQL statement runs in its own [`statement`] span, so a request's trace
//! shows how long every query took.

use chrono::NaiveDate;
use sqlx::{
    postgres::{PgArguments, PgRow},
    query::QueryAs,
    FromRow, PgPool, Postgres,
};
use tracing::{Instrument, Span};
use uuid::Uuid;

use super::{
    error::ApiError,
    model::{Direction, Invoice, InvoiceDraft, InvoiceStatus, INVOICE_COLUMNS},
    validation::ListQuery,
};

/// Same rule as [`super::model::is_overdue`]; `$7` is today's date.
const OVERDUE_CONDITION: &str = "status = 'open' AND due_date < $7";

const LIST_CONDITIONS: &str = "
    ($1::text IS NULL OR invoice_number ILIKE $1 OR partner_name ILIKE $1)
    AND ($2::text IS NULL OR direction = $2)
    AND ($3::text IS NULL OR status = $3)
    AND ($5::date IS NULL OR issue_date >= $5)
    AND ($6::date IS NULL OR issue_date <= $6)";

pub struct InvoicePage {
    pub invoices: Vec<Invoice>,
    pub total_items: i64,
    pub open_amount_cents: i64,
    pub overdue_amount_cents: i64,
}

/// The result of a successful update.
pub struct Updated {
    pub previous_status: InvoiceStatus,
    pub invoice: Invoice,
}

/// The span of one SQL statement on the invoices table, named like
/// `SELECT invoices (totals)`. It holds no parameter values: amounts and
/// partner names stay out of the traces.
fn statement(name: &'static str, operation: &'static str) -> Span {
    tracing::info_span!(
        "db_statement",
        otel.name = name,
        otel.kind = "client",
        db.system.name = "postgresql",
        db.operation.name = operation,
        db.collection.name = "invoices",
    )
}

/// Binds the filter parameters `$1`..`$7` shared by the listing queries.
fn with_filters<'q, O>(
    sql: &'q str,
    query: &'q ListQuery,
    today: NaiveDate,
) -> QueryAs<'q, Postgres, O, PgArguments>
where
    O: for<'r> FromRow<'r, PgRow>,
{
    sqlx::query_as(sql)
        .bind(query.search_pattern.as_deref())
        .bind(query.direction.map(Direction::as_str))
        .bind(query.status.map(InvoiceStatus::as_str))
        .bind(query.overdue_only)
        .bind(query.from)
        .bind(query.to)
        .bind(today)
}

pub async fn list(
    pool: &PgPool,
    query: &ListQuery,
    today: NaiveDate,
) -> Result<InvoicePage, ApiError> {
    let conditions = format!("{LIST_CONDITIONS} AND (NOT $4 OR ({OVERDUE_CONDITION}))");

    let totals_sql = format!(
        "SELECT COUNT(*),
                COALESCE(SUM(amount_cents) FILTER (WHERE status = 'open'), 0)::BIGINT,
                COALESCE(SUM(amount_cents) FILTER (WHERE {OVERDUE_CONDITION}), 0)::BIGINT
         FROM invoices WHERE {conditions}"
    );
    let (total_items, open_amount_cents, overdue_amount_cents): (i64, i64, i64) =
        with_filters(&totals_sql, query, today)
            .fetch_one(pool)
            .instrument(statement("SELECT invoices (totals)", "SELECT"))
            .await
            .map_err(ApiError::internal)?;

    let page_sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM invoices WHERE {conditions}
         ORDER BY {} {}, id ASC
         LIMIT $8 OFFSET $9",
        query.sort_column, query.sort_order
    );
    let invoices: Vec<Invoice> = with_filters(&page_sql, query, today)
        .bind(query.limit())
        .bind(query.offset())
        .fetch_all(pool)
        .instrument(statement("SELECT invoices (page)", "SELECT"))
        .await
        .map_err(ApiError::internal)?;

    Ok(InvoicePage {
        invoices: invoices
            .into_iter()
            .map(|invoice| invoice.with_overdue_flag(today))
            .collect(),
        total_items,
        open_amount_cents,
        overdue_amount_cents,
    })
}

pub async fn find(pool: &PgPool, id: Uuid, today: NaiveDate) -> Result<Invoice, ApiError> {
    sqlx::query_as::<_, Invoice>(&format!(
        "SELECT {INVOICE_COLUMNS} FROM invoices WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .instrument(statement("SELECT invoices (by id)", "SELECT"))
    .await
    .map_err(ApiError::internal)?
    .map(|invoice| invoice.with_overdue_flag(today))
    .ok_or_else(ApiError::not_found)
}

pub async fn insert(
    pool: &PgPool,
    draft: InvoiceDraft,
    today: NaiveDate,
) -> Result<Invoice, ApiError> {
    let invoice = sqlx::query_as::<_, Invoice>(&format!(
        "INSERT INTO invoices (id, invoice_number, direction, partner_name, amount_cents,
                               issue_date, due_date, status, paid_on, description, income_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         RETURNING {INVOICE_COLUMNS}"
    ))
    .bind(Uuid::new_v4())
    .bind(draft.invoice_number)
    .bind(draft.direction.as_str())
    .bind(draft.partner_name)
    .bind(draft.amount_cents)
    .bind(draft.issue_date)
    .bind(draft.due_date)
    .bind(draft.settlement.status().as_str())
    .bind(draft.settlement.paid_on())
    .bind(draft.description)
    .bind(draft.income_id)
    .fetch_one(pool)
    .instrument(statement("INSERT invoices", "INSERT"))
    .await
    .map_err(ApiError::from_write)?;
    Ok(invoice.with_overdue_flag(today))
}

/// Replaces an invoice. The row is locked while the status transition is
/// checked, so concurrent updates cannot skip the transition rules.
pub async fn update(
    pool: &PgPool,
    id: Uuid,
    draft: InvoiceDraft,
    today: NaiveDate,
) -> Result<Updated, ApiError> {
    let mut tx = pool
        .begin()
        .instrument(statement("BEGIN", "BEGIN"))
        .await
        .map_err(ApiError::internal)?;

    let (previous,): (String,) =
        sqlx::query_as("SELECT status FROM invoices WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .instrument(statement("SELECT invoices (for update)", "SELECT"))
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(ApiError::not_found)?;
    let previous_status = InvoiceStatus::try_from(previous)
        .map_err(|error| ApiError::internal(sqlx::Error::Decode(Box::new(error))))?;
    let next_status = draft.settlement.status();
    if !previous_status.can_change_to(next_status) {
        return Err(ApiError::unprocessable(format!(
            "A {} invoice cannot be changed to {}",
            previous_status.as_str(),
            next_status.as_str()
        )));
    }

    let invoice = sqlx::query_as::<_, Invoice>(&format!(
        "UPDATE invoices
         SET invoice_number = $2, direction = $3, partner_name = $4, amount_cents = $5,
             issue_date = $6, due_date = $7, status = $8, paid_on = $9, description = $10,
             income_id = $11, updated_at = NOW()
         WHERE id = $1
         RETURNING {INVOICE_COLUMNS}"
    ))
    .bind(id)
    .bind(draft.invoice_number)
    .bind(draft.direction.as_str())
    .bind(draft.partner_name)
    .bind(draft.amount_cents)
    .bind(draft.issue_date)
    .bind(draft.due_date)
    .bind(next_status.as_str())
    .bind(draft.settlement.paid_on())
    .bind(draft.description)
    .bind(draft.income_id)
    .fetch_one(&mut *tx)
    .instrument(statement("UPDATE invoices", "UPDATE"))
    .await
    .map_err(ApiError::from_write)?;

    tx.commit()
        .instrument(statement("COMMIT", "COMMIT"))
        .await
        .map_err(ApiError::internal)?;
    Ok(Updated {
        previous_status,
        invoice: invoice.with_overdue_flag(today),
    })
}

pub async fn delete(pool: &PgPool, id: Uuid) -> Result<(), ApiError> {
    let result = sqlx::query("DELETE FROM invoices WHERE id = $1")
        .bind(id)
        .execute(pool)
        .instrument(statement("DELETE invoices", "DELETE"))
        .await
        .map_err(ApiError::internal)?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(())
}
