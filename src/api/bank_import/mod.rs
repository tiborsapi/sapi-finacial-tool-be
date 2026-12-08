//! Bank statement import (Banca Transilvania).
//!
//! The browser reads the PDF on the user's device; this API only ever receives
//! the rows the user reviewed and chose to import, never the PDF or its full text.
//! It owns validation, duplicate matching, saving an import as one batch, the
//! import history and revert, remembered categories and the deposit ledger.
//! Audit logs carry ids and counts only, never names or amounts.

pub mod catalog;
pub mod duplicates;
pub mod validate;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Json, Router,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use catalog::app_category;
use duplicates::{match_rows, Candidate, Existing};
use validate::{can_revert, revert_deadline, validate_import, validate_learned, MAX_ROWS};

pub fn router() -> Router<PgPool> {
    Router::new()
        .route("/api/imports", get(list_imports).post(create_import))
        .route("/api/imports/context", get(context))
        .route("/api/imports/duplicates", post(find_duplicates))
        .route("/api/imports/:id/revert", post(revert_import))
        .route("/api/imports/:id", delete(delete_import))
        .route("/api/bank-entries/:kind/:id/category", patch(recategorize))
}

// ---------------------------------------------------------------- types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    In,
    Out,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::In => "in",
            Direction::Out => "out",
        }
    }

    /// Trusted constant: money in is saved as an income, money out as an expense.
    pub fn table(self) -> &'static str {
        match self {
            Direction::In => "incomes",
            Direction::Out => "expenses",
        }
    }

    fn from_table(kind: &str) -> Option<Self> {
        match kind {
            "incomes" => Some(Direction::In),
            "expenses" => Some(Direction::Out),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportRow {
    pub direction: Direction,
    pub received_on: NaiveDate,
    pub amount_cents: i64,
    pub name: String,
    pub note: Option<String>,
    pub bank_category: String,
    pub bank_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LearnedInput {
    /// Exact-name key built by the browser: "in=POPESCU MARIA".
    pub key: String,
    pub direction: Direction,
    pub bank_category: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DepositKind {
    /// Money moved into a deposit: remember the principal.
    Open,
    /// The deposit matured (its interest is imported as a row).
    Close,
    /// The deposit was cancelled: the money came back, nothing is income.
    Cancel,
    /// The user typed the principal of a deposit opened before the statement.
    Principal,
}

#[derive(Debug, Deserialize)]
pub struct DepositInput {
    pub account: String,
    pub kind: DepositKind,
    pub amount_cents: Option<i64>,
    pub date: Option<NaiveDate>,
}

#[derive(Debug, Deserialize)]
pub struct RenameInput {
    /// An earlier bank entry that matched a row by date and amount under another name.
    pub record_id: Uuid,
    pub direction: Direction,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct ImportRequest {
    pub file_name: String,
    pub period_from: Option<NaiveDate>,
    pub period_to: Option<NaiveDate>,
    pub rows_read: i32,
    pub left_out: i32,
    pub already_present: i32,
    pub days_checked: i32,
    pub days_mismatched: i32,
    pub rows: Vec<ImportRow>,
    #[serde(default)]
    pub learned: Vec<LearnedInput>,
    #[serde(default)]
    pub deposits: Vec<DepositInput>,
    #[serde(default)]
    pub renames: Vec<RenameInput>,
}

#[derive(Debug, Serialize, FromRow)]
struct BatchRow {
    id: Uuid,
    file_name: String,
    imported_at: DateTime<Utc>,
    period_from: Option<NaiveDate>,
    period_to: Option<NaiveDate>,
    rows_read: i32,
    imported: i32,
    left_out: i32,
    already_present: i32,
    total_in_cents: i64,
    total_out_cents: i64,
    days_checked: i32,
    days_mismatched: i32,
    category_totals: Value,
    reverted_at: Option<DateTime<Utc>>,
}

/// A batch as the history shows it, with whether it can still be reverted.
#[derive(Debug, Serialize)]
struct Batch {
    #[serde(flatten)]
    row: BatchRow,
    revert_deadline: DateTime<Utc>,
    can_revert: bool,
}

impl Batch {
    fn new(row: BatchRow, now: DateTime<Utc>) -> Self {
        let can = row.reverted_at.is_none() && can_revert(row.imported_at, now);
        Self {
            revert_deadline: revert_deadline(row.imported_at),
            can_revert: can,
            row,
        }
    }
}

const BATCH_COLUMNS: &str = "id, file_name, imported_at, period_from, period_to, rows_read, imported, left_out, \
     already_present, total_in_cents, total_out_cents, days_checked, days_mismatched, category_totals, reverted_at";

// ---------------------------------------------------------------- errors

#[derive(Debug)]
pub struct BankError {
    pub status: StatusCode,
    pub message: String,
}

impl BankError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: message.into(),
        }
    }

    fn not_found(message: &str) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn conflict(message: &str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    fn internal(error: sqlx::Error) -> Self {
        tracing::error!(%error, "bank import request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "The bank import request could not be completed".into(),
        }
    }
}

impl From<sqlx::Error> for BankError {
    fn from(error: sqlx::Error) -> Self {
        let unique = error
            .as_database_error()
            .is_some_and(|e| e.code().as_deref() == Some("23505"));
        if unique {
            BankError::conflict("A transaction of this statement is already in the app")
        } else {
            BankError::internal(error)
        }
    }
}

impl IntoResponse for BankError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

type ApiResult<T> = Result<T, BankError>;

// ---------------------------------------------------------------- context

/// What the browser needs before it categorizes: the user's remembered choices
/// and the deposits opened in earlier imports.
async fn context(State(pool): State<PgPool>) -> ApiResult<Json<Value>> {
    let learned: Vec<(String, String)> =
        sqlx::query_as("SELECT key, bank_category FROM learned_categories ORDER BY key")
            .fetch_all(&pool)
            .await?;
    let deposits: Vec<(String, i64, Option<NaiveDate>, bool)> = sqlx::query_as(
        "SELECT account, amount_cents, opened_on, closed FROM deposit_ledger ORDER BY account",
    )
    .fetch_all(&pool)
    .await?;
    let learned: BTreeMap<_, _> = learned.into_iter().collect();
    let ledger: BTreeMap<_, _> = deposits
        .into_iter()
        .map(|(account, amount_cents, opened_on, closed)| {
            (
                account,
                json!({ "amount_cents": amount_cents, "opened_on": opened_on, "closed": closed }),
            )
        })
        .collect();
    Ok(Json(
        json!({ "learned": learned, "deposit_ledger": ledger }),
    ))
}

// ---------------------------------------------------------------- duplicates

#[derive(Debug, Deserialize)]
struct DuplicateRow {
    direction: Direction,
    received_on: NaiveDate,
    amount_cents: i64,
    name: String,
    bank_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DuplicatesRequest {
    rows: Vec<DuplicateRow>,
}

async fn find_duplicates(
    State(pool): State<PgPool>,
    Json(req): Json<DuplicatesRequest>,
) -> ApiResult<Json<Value>> {
    if req.rows.len() > MAX_ROWS {
        return Err(BankError::invalid("A statement can hold at most 5000 rows"));
    }
    let rows: Vec<Candidate> = req
        .rows
        .into_iter()
        .map(|r| Candidate {
            direction: r.direction,
            received_on: r.received_on,
            amount_cents: r.amount_cents,
            name: r.name,
            bank_ref: r.bank_ref.filter(|x| !x.trim().is_empty()),
        })
        .collect();

    let mut existing = Vec::new();
    for direction in [Direction::In, Direction::Out] {
        let mine: Vec<&Candidate> = rows.iter().filter(|r| r.direction == direction).collect();
        let (Some(from), Some(to)) = (
            mine.iter().map(|r| r.received_on).min(),
            mine.iter().map(|r| r.received_on).max(),
        ) else {
            continue;
        };
        let refs: Vec<String> = mine.iter().filter_map(|r| r.bank_ref.clone()).collect();
        let table = direction.table();
        let found: Vec<(Uuid, NaiveDate, i64, String, Option<String>, String)> =
            sqlx::query_as(&format!(
                "SELECT id, received_on, amount_cents, source, bank_ref, origin FROM {table}
             WHERE received_on BETWEEN $1 AND $2 OR bank_ref = ANY($3)
             ORDER BY created_at, id"
            ))
            .bind(from)
            .bind(to)
            .bind(&refs)
            .fetch_all(&pool)
            .await?;
        existing.extend(found.into_iter().map(
            |(id, received_on, amount_cents, name, bank_ref, origin)| Existing {
                id,
                direction,
                received_on,
                amount_cents,
                name,
                bank_ref,
                from_bank: origin == "bt",
            },
        ));
    }
    Ok(Json(json!({ "matches": match_rows(&rows, &existing) })))
}

// ---------------------------------------------------------------- import

async fn create_import(
    State(pool): State<PgPool>,
    Json(req): Json<ImportRequest>,
) -> ApiResult<(StatusCode, Json<Batch>)> {
    let req = validate_import(req)?;
    let batch_id = Uuid::new_v4();
    let (mut total_in, mut total_out) = (0_i64, 0_i64);
    let mut per_category: BTreeMap<String, i64> = BTreeMap::new();
    for row in &req.rows {
        match row.direction {
            Direction::In => total_in += row.amount_cents,
            Direction::Out => total_out += row.amount_cents,
        }
        *per_category
            .entry(format!("{}:{}", row.direction.as_str(), row.bank_category))
            .or_default() += row.amount_cents;
    }

    let mut tx = pool.begin().await?;
    let batch: BatchRow = sqlx::query_as(&format!(
        "INSERT INTO import_batches (id, file_name, period_from, period_to, rows_read, imported, left_out,
             already_present, total_in_cents, total_out_cents, days_checked, days_mismatched, category_totals)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         RETURNING {BATCH_COLUMNS}"
    ))
    .bind(batch_id)
    .bind(&req.file_name)
    .bind(req.period_from)
    .bind(req.period_to)
    .bind(req.rows_read)
    .bind(req.rows.len() as i32)
    .bind(req.left_out)
    .bind(req.already_present)
    .bind(total_in)
    .bind(total_out)
    .bind(req.days_checked)
    .bind(req.days_mismatched)
    .bind(json!(per_category))
    .fetch_one(&mut *tx)
    .await?;

    for row in &req.rows {
        let category = app_category(row.direction, &row.bank_category).expect("validated");
        let table = row.direction.table();
        sqlx::query(&format!(
            "INSERT INTO {table} (id, amount_cents, source, category, description, received_on,
                 currency, origin, bank_ref, bank_category, import_batch_id)
             VALUES ($1, $2, $3, $4, $5, $6, 'RON', 'bt', $7, $8, $9)"
        ))
        .bind(Uuid::new_v4())
        .bind(row.amount_cents)
        .bind(&row.name)
        .bind(category)
        .bind(&row.note)
        .bind(row.received_on)
        .bind(&row.bank_ref)
        .bind(&row.bank_category)
        .bind(batch_id)
        .execute(&mut *tx)
        .await?;
    }

    for rename in &req.renames {
        let table = rename.direction.table();
        let renamed = sqlx::query(&format!(
            "UPDATE {table} SET source = $2, updated_at = NOW() WHERE id = $1 AND origin = 'bt'"
        ))
        .bind(rename.record_id)
        .bind(&rename.name)
        .execute(&mut *tx)
        .await?;
        if renamed.rows_affected() == 0 {
            return Err(BankError::invalid(
                "Only an earlier bank entry can take the statement's name",
            ));
        }
    }

    for learned in &req.learned {
        save_learned(&mut tx, learned).await?;
    }
    for deposit in &req.deposits {
        save_deposit(&mut tx, deposit, batch_id).await?;
    }
    tx.commit().await?;

    tracing::info!(
        batch_id = %batch_id,
        imported = batch.imported,
        days_checked = batch.days_checked,
        days_mismatched = batch.days_mismatched,
        "bank_import_created"
    );
    Ok((StatusCode::CREATED, Json(Batch::new(batch, Utc::now()))))
}

async fn save_learned(tx: &mut Transaction<'_, Postgres>, learned: &LearnedInput) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO learned_categories (key, direction, bank_category) VALUES ($1, $2, $3)
         ON CONFLICT (key) DO UPDATE SET bank_category = EXCLUDED.bank_category, updated_at = NOW()",
    )
    .bind(&learned.key)
    .bind(learned.direction.as_str())
    .bind(&learned.bank_category)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn save_deposit(
    tx: &mut Transaction<'_, Postgres>,
    deposit: &DepositInput,
    batch_id: Uuid,
) -> ApiResult<()> {
    let account = deposit.account.trim();
    match deposit.kind {
        DepositKind::Open | DepositKind::Principal => {
            let closed = deposit.kind == DepositKind::Principal;
            sqlx::query(
                "INSERT INTO deposit_ledger (account, amount_cents, opened_on, closed, batch_id, closed_batch_id)
                 VALUES ($1, $2, $3, $4, $5, CASE WHEN $4 THEN $5 END)
                 ON CONFLICT (account) DO UPDATE SET amount_cents = EXCLUDED.amount_cents,
                     opened_on = EXCLUDED.opened_on, closed = EXCLUDED.closed,
                     batch_id = EXCLUDED.batch_id, closed_batch_id = EXCLUDED.closed_batch_id",
            )
            .bind(account)
            .bind(deposit.amount_cents)
            .bind(deposit.date)
            .bind(closed)
            .bind(batch_id)
            .execute(&mut **tx)
            .await?;
        }
        DepositKind::Close | DepositKind::Cancel => {
            sqlx::query(
                "UPDATE deposit_ledger SET closed = TRUE, closed_batch_id = $2 WHERE account = $1 AND NOT closed",
            )
            .bind(account)
            .bind(batch_id)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- history and revert

async fn list_imports(State(pool): State<PgPool>) -> ApiResult<Json<Vec<Batch>>> {
    let now = Utc::now();
    let rows: Vec<BatchRow> = sqlx::query_as(&format!(
        "SELECT {BATCH_COLUMNS} FROM import_batches ORDER BY imported_at DESC, id"
    ))
    .fetch_all(&pool)
    .await?;
    Ok(Json(
        rows.into_iter().map(|row| Batch::new(row, now)).collect(),
    ))
}

#[derive(Debug, Deserialize)]
struct RevertRequest {
    confirm: String,
}

/// Removes every entry of one import (also ones recategorized since). Hand-typed
/// entries are never touched. Allowed for 30 days and only with the word REVERT.
async fn revert_import(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(req): Json<RevertRequest>,
) -> ApiResult<Json<Batch>> {
    if req.confirm != "REVERT" {
        return Err(BankError::invalid(
            "Type REVERT in capitals to revert this import",
        ));
    }
    let mut tx = pool.begin().await?;
    let batch: Option<BatchRow> = sqlx::query_as(&format!(
        "SELECT {BATCH_COLUMNS} FROM import_batches WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let batch = batch.ok_or_else(|| BankError::not_found("Import not found"))?;
    if batch.reverted_at.is_some() {
        return Err(BankError::conflict("This import was already reverted"));
    }
    let now = Utc::now();
    if !can_revert(batch.imported_at, now) {
        return Err(BankError::conflict(
            "An import can only be reverted within 30 days",
        ));
    }

    let mut removed = 0;
    for table in [Direction::In.table(), Direction::Out.table()] {
        removed += sqlx::query(&format!(
            "DELETE FROM {table} WHERE import_batch_id = $1 AND origin = 'bt'"
        ))
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    // Deposits this import recorded are forgotten; deposits it closed are open again.
    sqlx::query("DELETE FROM deposit_ledger WHERE batch_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE deposit_ledger SET closed = FALSE, closed_batch_id = NULL WHERE closed_batch_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let batch: BatchRow = sqlx::query_as(&format!(
        "UPDATE import_batches SET reverted_at = NOW() WHERE id = $1 RETURNING {BATCH_COLUMNS}"
    ))
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    tracing::info!(batch_id = %id, removed, "bank_import_reverted");
    Ok(Json(Batch::new(batch, now)))
}

/// A reverted import may be removed from the history; a live one may not.
async fn delete_import(State(pool): State<PgPool>, Path(id): Path<Uuid>) -> ApiResult<StatusCode> {
    let reverted: Option<(Option<DateTime<Utc>>,)> =
        sqlx::query_as("SELECT reverted_at FROM import_batches WHERE id = $1")
            .bind(id)
            .fetch_optional(&pool)
            .await?;
    match reverted {
        None => Err(BankError::not_found("Import not found")),
        Some((None,)) => Err(BankError::conflict(
            "Revert the import before removing it from the history",
        )),
        Some((Some(_),)) => {
            sqlx::query("DELETE FROM import_batches WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await?;
            tracing::info!(batch_id = %id, "bank_import_removed_from_history");
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

// ---------------------------------------------------------------- recategorize

#[derive(Debug, Deserialize)]
struct RecategorizeRequest {
    bank_category: String,
    /// The exact-name key to remember the choice under ("in=POPESCU MARIA").
    learned_key: String,
}

/// Changing an imported entry's category changes every imported entry of the same
/// direction with exactly the same name, and remembers the choice.
async fn recategorize(
    State(pool): State<PgPool>,
    Path((kind, id)): Path<(String, Uuid)>,
    Json(req): Json<RecategorizeRequest>,
) -> ApiResult<Json<Value>> {
    let direction =
        Direction::from_table(&kind).ok_or_else(|| BankError::not_found("Unknown record kind"))?;
    let category = app_category(direction, &req.bank_category)
        .ok_or_else(|| BankError::invalid("Choose a valid category for this direction"))?;
    let learned = LearnedInput {
        key: req.learned_key,
        direction,
        bank_category: req.bank_category.clone(),
    };
    validate_learned(&learned)?;

    let table = direction.table();
    let mut tx = pool.begin().await?;
    let record: Option<(String, String)> = sqlx::query_as(&format!(
        "SELECT source, origin FROM {table} WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (name, origin) = record.ok_or_else(|| BankError::not_found("Record not found"))?;
    if origin != "bt" {
        return Err(BankError::conflict(
            "Only imported bank entries are recategorized here",
        ));
    }
    let updated = sqlx::query(&format!(
        "UPDATE {table} SET bank_category = $2, category = $3, updated_at = NOW()
         WHERE origin = 'bt' AND UPPER(source) = UPPER($1)"
    ))
    .bind(&name)
    .bind(&req.bank_category)
    .bind(category)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    save_learned(&mut tx, &learned).await?;
    tx.commit().await?;

    tracing::info!(record_id = %id, updated, "bank_entry_recategorized");
    Ok(Json(
        json!({ "updated": updated, "category": category, "bank_category": req.bank_category }),
    ))
}
