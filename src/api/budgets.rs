use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

const CATEGORIES: &[&str] = &[
    "Housing",
    "Food",
    "Transport",
    "Utilities",
    "Entertainment",
    "Healthcare",
    "Savings",
    "Other",
];
const DEFAULT_PAGE_SIZE: u32 = 10;
const MAX_PAGE_SIZE: u32 = 100;

pub fn router() -> Router<PgPool> {
    Router::new()
        .route("/api/budgets", get(list_budgets).post(create_budget))
        .route(
            "/api/budgets/:id",
            get(get_budget).put(update_budget).delete(delete_budget),
        )
}

#[derive(Debug, Serialize, FromRow)]
pub struct Budget {
    id: Uuid,
    category: String,
    limit_cents: i64,
    spent_cents: i64,
    month: String,
    description: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct BudgetInput {
    category: String,
    limit_cents: i64,
    #[serde(default)]
    spent_cents: i64,
    month: String,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct BudgetFilters {
    page: u32,
    per_page: u32,
    q: Option<String>,
    category: Option<String>,
    month: Option<String>,
    sort_by: String,
    sort_order: String,
}

impl Default for BudgetFilters {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: DEFAULT_PAGE_SIZE,
            q: None,
            category: None,
            month: None,
            sort_by: "month".to_owned(),
            sort_order: "desc".to_owned(),
        }
    }
}

#[derive(Serialize)]
struct BudgetList {
    data: Vec<Budget>,
    pagination: Pagination,
    total_limit_cents: i64,
    total_spent_cents: i64,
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

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "Budget record not found".to_owned(),
        }
    }

    fn from_db(error: sqlx::Error) -> Self {
        if let sqlx::Error::Database(ref db_err) = error {
            if db_err.code().as_deref() == Some("23505") {
                return Self::conflict("A budget for this category and month already exists");
            }
        }
        tracing::error!(%error, "Budget request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "The budget request could not be completed".to_owned(),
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

fn is_valid_month(month: &str) -> bool {
    let bytes = month.as_bytes();
    if bytes.len() != 7 || bytes[4] != b'-' {
        return false;
    }
    let year_ok = bytes[0..4].iter().all(u8::is_ascii_digit);
    let month_num: Option<u8> = month[5..7].parse().ok();
    year_ok && matches!(month_num, Some(1..=12))
}

fn validate_input(mut input: BudgetInput) -> Result<BudgetInput, ApiError> {
    input.category = input.category.trim().to_owned();
    input.month = input.month.trim().to_owned();
    input.description = input
        .description
        .map(|description| description.trim().to_owned())
        .filter(|description| !description.is_empty());

    if !CATEGORIES.contains(&input.category.as_str()) {
        return Err(ApiError::bad_request("Choose a valid budget category"));
    }
    if input.limit_cents <= 0 {
        return Err(ApiError::bad_request(
            "Budget limit must be greater than zero",
        ));
    }
    if input.spent_cents < 0 {
        return Err(ApiError::bad_request("Spent amount cannot be negative"));
    }
    if !is_valid_month(&input.month) {
        return Err(ApiError::bad_request("Month must be in YYYY-MM format"));
    }
    if input
        .description
        .as_ref()
        .is_some_and(|description| description.len() > 500)
    {
        return Err(ApiError::bad_request(
            "Description must be at most 500 characters",
        ));
    }

    Ok(input)
}

fn validate_filters(filters: &BudgetFilters) -> Result<(), ApiError> {
    if filters.page == 0 {
        return Err(ApiError::bad_request("Page must be at least 1"));
    }
    if filters.per_page == 0 || filters.per_page > MAX_PAGE_SIZE {
        return Err(ApiError::bad_request("Page size must be between 1 and 100"));
    }
    if filters
        .category
        .as_ref()
        .is_some_and(|category| !CATEGORIES.contains(&category.as_str()))
    {
        return Err(ApiError::bad_request("Choose a valid budget category"));
    }
    if filters
        .month
        .as_deref()
        .is_some_and(|month| !is_valid_month(month))
    {
        return Err(ApiError::bad_request("Month must be in YYYY-MM format"));
    }
    if filters
        .q
        .as_deref()
        .is_some_and(|search| search.chars().count() > 120)
    {
        return Err(ApiError::bad_request(
            "Search must be at most 120 characters",
        ));
    }
    Ok(())
}

fn sort_column(sort_by: &str) -> Result<&'static str, ApiError> {
    match sort_by {
        "month" => Ok("month"),
        "limit" => Ok("limit_cents"),
        "spent" => Ok("spent_cents"),
        "category" => Ok("category"),
        "created_at" => Ok("created_at"),
        _ => Err(ApiError::bad_request(
            "Sort by month, limit, spent, category, or created_at",
        )),
    }
}

fn sort_direction(sort_order: &str) -> Result<&'static str, ApiError> {
    match sort_order {
        "asc" => Ok("ASC"),
        "desc" => Ok("DESC"),
        _ => Err(ApiError::bad_request("Sort order must be asc or desc")),
    }
}

async fn list_budgets(
    State(pool): State<PgPool>,
    Query(filters): Query<BudgetFilters>,
) -> Result<Json<BudgetList>, ApiError> {
    validate_filters(&filters)?;
    let sort_column = sort_column(&filters.sort_by)?;
    let sort_direction = sort_direction(&filters.sort_order)?;
    let category = filters.category.as_deref();
    let month = filters.month.as_deref();
    let search = filters
        .q
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
        .map(|search| format!("%{search}%"));
    let page_size = i64::from(filters.per_page);
    let offset = i64::from(filters.page - 1) * page_size;
    let where_clause = "
        ($1::text IS NULL OR category = $1)
        AND ($2::text IS NULL OR month = $2)
        AND ($3::text IS NULL OR category ILIKE $3 OR COALESCE(description, '') ILIKE $3)
    ";

    let (total_items, total_limit_cents, total_spent_cents): (i64, i64, i64) =
        sqlx::query_as(&format!(
            "SELECT COUNT(*), COALESCE(SUM(limit_cents), 0)::BIGINT, COALESCE(SUM(spent_cents), 0)::BIGINT
             FROM budgets WHERE {where_clause}"
        ))
        .bind(category)
        .bind(month)
        .bind(&search)
        .fetch_one(&pool)
        .await
        .map_err(ApiError::from_db)?;

    let data = sqlx::query_as::<_, Budget>(&format!(
        "SELECT id, category, limit_cents, spent_cents, month, description, created_at, updated_at
         FROM budgets WHERE {where_clause}
         ORDER BY {sort_column} {sort_direction}, category ASC
         LIMIT $4 OFFSET $5"
    ))
    .bind(category)
    .bind(month)
    .bind(search)
    .bind(page_size)
    .bind(offset)
    .fetch_all(&pool)
    .await
    .map_err(ApiError::from_db)?;

    Ok(Json(BudgetList {
        data,
        pagination: Pagination {
            page: filters.page,
            per_page: filters.per_page,
            total_items,
            total_pages: (total_items + page_size - 1) / page_size,
        },
        total_limit_cents,
        total_spent_cents,
    }))
}

async fn get_budget(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<Budget>, ApiError> {
    sqlx::query_as::<_, Budget>(
        "SELECT id, category, limit_cents, spent_cents, month, description, created_at, updated_at
         FROM budgets WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&pool)
    .await
    .map_err(ApiError::from_db)?
    .map(Json)
    .ok_or_else(ApiError::not_found)
}

async fn create_budget(
    State(pool): State<PgPool>,
    Json(input): Json<BudgetInput>,
) -> Result<(StatusCode, Json<Budget>), ApiError> {
    let input = validate_input(input)?;
    let budget = sqlx::query_as::<_, Budget>(
        "INSERT INTO budgets (id, category, limit_cents, spent_cents, month, description)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, category, limit_cents, spent_cents, month, description, created_at, updated_at",
    )
    .bind(Uuid::new_v4())
    .bind(input.category)
    .bind(input.limit_cents)
    .bind(input.spent_cents)
    .bind(input.month)
    .bind(input.description)
    .fetch_one(&pool)
    .await
    .map_err(ApiError::from_db)?;

    tracing::info!(
        budget_id = %budget.id,
        limit_cents = budget.limit_cents,
        spent_cents = budget.spent_cents,
        category = %budget.category,
        month = %budget.month,
        "budget_created"
    );
    Ok((StatusCode::CREATED, Json(budget)))
}

async fn update_budget(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(input): Json<BudgetInput>,
) -> Result<Json<Budget>, ApiError> {
    let input = validate_input(input)?;
    let budget = sqlx::query_as::<_, Budget>(
        "UPDATE budgets
         SET category = $2, limit_cents = $3, spent_cents = $4, month = $5,
             description = $6, updated_at = NOW()
         WHERE id = $1
         RETURNING id, category, limit_cents, spent_cents, month, description, created_at, updated_at",
    )
    .bind(id)
    .bind(input.category)
    .bind(input.limit_cents)
    .bind(input.spent_cents)
    .bind(input.month)
    .bind(input.description)
    .fetch_optional(&pool)
    .await
    .map_err(ApiError::from_db)?
    .ok_or_else(ApiError::not_found)?;

    tracing::info!(
        budget_id = %budget.id,
        limit_cents = budget.limit_cents,
        spent_cents = budget.spent_cents,
        category = %budget.category,
        month = %budget.month,
        "budget_updated"
    );
    Ok(Json(budget))
}

async fn delete_budget(
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let result = sqlx::query("DELETE FROM budgets WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .map_err(ApiError::from_db)?;

    if result.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    tracing::info!(budget_id = %id, "budget_deleted");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_input() -> BudgetInput {
        BudgetInput {
            category: "Food".to_owned(),
            limit_cents: 40_000,
            spent_cents: 12_500,
            month: "2026-12".to_owned(),
            description: Some("Monthly groceries".to_owned()),
        }
    }

    #[test]
    fn normalizes_valid_budget_fields() {
        let mut valid = valid_input();
        valid.category = "  Food  ".to_owned();
        valid.month = " 2026-12 ".to_owned();
        valid.description = Some("  Monthly groceries  ".to_owned());

        let normalized = validate_input(valid).unwrap();
        assert_eq!(normalized.category, "Food");
        assert_eq!(normalized.month, "2026-12");
        assert_eq!(normalized.description.as_deref(), Some("Monthly groceries"));
        assert_eq!(normalized.limit_cents, 40_000);
    }

    #[test]
    fn converts_blank_descriptions_to_none() {
        let mut input = valid_input();
        input.description = Some("  \n ".to_owned());

        let normalized = validate_input(input).unwrap();
        assert_eq!(normalized.description, None);
    }

    #[test]
    fn rejects_invalid_budget_fields_with_unprocessable_entity() {
        let mut zero_limit = valid_input();
        zero_limit.limit_cents = 0;
        let mut negative_limit = valid_input();
        negative_limit.limit_cents = -100;
        let mut negative_spent = valid_input();
        negative_spent.spent_cents = -1;
        let mut invalid_category = valid_input();
        invalid_category.category = "Unknown".to_owned();
        let mut invalid_month_format = valid_input();
        invalid_month_format.month = "2026/12".to_owned();
        let mut invalid_month_num = valid_input();
        invalid_month_num.month = "2026-13".to_owned();
        let mut long_description = valid_input();
        long_description.description = Some("n".repeat(501));

        for invalid in [
            zero_limit,
            negative_limit,
            negative_spent,
            invalid_category,
            invalid_month_format,
            invalid_month_num,
            long_description,
        ] {
            let error = validate_input(invalid).unwrap_err();
            assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        }
    }

    #[test]
    fn accepts_supported_sort_fields_and_orders() {
        for (requested, expected) in [
            ("month", "month"),
            ("limit", "limit_cents"),
            ("spent", "spent_cents"),
            ("category", "category"),
            ("created_at", "created_at"),
        ] {
            assert_eq!(sort_column(requested).unwrap(), expected);
        }
        assert_eq!(sort_direction("asc").unwrap(), "ASC");
        assert_eq!(sort_direction("desc").unwrap(), "DESC");
    }

    #[test]
    fn rejects_untrusted_sort_fields_and_orders() {
        for invalid in ["id", "id; DROP TABLE budgets", "limit_cents"] {
            assert_eq!(
                sort_column(invalid).unwrap_err().status,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        for invalid in ["random", "DESC", "asc; DROP TABLE budgets"] {
            assert_eq!(
                sort_direction(invalid).unwrap_err().status,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
    }

    #[test]
    fn rejects_invalid_listing_filters() {
        let invalid_filters = [
            BudgetFilters {
                page: 0,
                ..BudgetFilters::default()
            },
            BudgetFilters {
                per_page: 0,
                ..BudgetFilters::default()
            },
            BudgetFilters {
                per_page: MAX_PAGE_SIZE + 1,
                ..BudgetFilters::default()
            },
            BudgetFilters {
                category: Some("Unknown".to_owned()),
                ..BudgetFilters::default()
            },
            BudgetFilters {
                month: Some("2026-00".to_owned()),
                ..BudgetFilters::default()
            },
            BudgetFilters {
                q: Some("q".repeat(121)),
                ..BudgetFilters::default()
            },
        ];

        for filters in invalid_filters {
            let error = validate_filters(&filters).unwrap_err();
            assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        }
    }
}
