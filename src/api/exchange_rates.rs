use axum::{
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

use super::{currencies::is_supported, error::ApiError, rate_provider::RateProvider};

/// All rates are quoted against this currency, so it has no stored rate.
pub const PIVOT_CURRENCY: &str = "EUR";

/// A rate older than this, relative to the record date, counts as missing.
pub const MAX_RATE_AGE_DAYS: i32 = 7;

pub fn router() -> Router<PgPool> {
    Router::new()
        .route("/api/exchange-rates", get(list_rates).put(put_rate))
        .route("/api/exchange-rates/refresh", post(refresh_rates))
}

#[derive(Debug, Deserialize)]
pub struct RateQuery {
    date: Option<NaiveDate>,
}

#[derive(Debug, Serialize, FromRow)]
struct Rate {
    currency: String,
    date: NaiveDate,
    /// Decimal kept as text so no precision is lost.
    rate: String,
    source: String,
}

#[derive(Debug, Deserialize)]
pub struct RateInput {
    date: NaiveDate,
    currency: String,
    rate: serde_json::Number,
}

fn validate_rate(input: &RateInput) -> Result<(), ApiError> {
    if !is_supported(&input.currency) || input.currency == PIVOT_CURRENCY {
        return Err(ApiError::bad_request(
            "CURRENCY_UNSUPPORTED",
            "Choose a supported currency other than EUR",
        ));
    }
    let in_range = input
        .rate
        .as_f64()
        .is_some_and(|rate| (0.000_001..1_000_000_000.0).contains(&rate));
    if !in_range {
        return Err(ApiError::bad_request(
            "RATE_INVALID",
            "Rate must be a positive number",
        ));
    }
    Ok(())
}

fn internal(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "Exchange rate request failed");
    ApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "INTERNAL",
        message: "The exchange rate request could not be completed".to_owned(),
    }
}

/// The rates in effect on a date (today when omitted).
async fn list_rates(
    State(pool): State<PgPool>,
    Query(query): Query<RateQuery>,
) -> Result<Json<Vec<Rate>>, ApiError> {
    let date = query.date.unwrap_or_else(|| Utc::now().date_naive());
    let rates = sqlx::query_as::<_, Rate>(
        "SELECT DISTINCT ON (currency)
                currency::text AS currency, rate_date AS date, rate::text AS rate, source
         FROM exchange_rates
         WHERE rate_date <= $1 AND rate_date >= $1 - $2::int
         ORDER BY currency, rate_date DESC",
    )
    .bind(date)
    .bind(MAX_RATE_AGE_DAYS)
    .fetch_all(&pool)
    .await
    .map_err(internal)?;
    Ok(Json(rates))
}

/// Stores a manual rate. It takes precedence over later provider refreshes.
async fn put_rate(
    State(pool): State<PgPool>,
    Json(input): Json<RateInput>,
) -> Result<StatusCode, ApiError> {
    validate_rate(&input)?;
    sqlx::query(
        "INSERT INTO exchange_rates (rate_date, currency, rate, source)
         VALUES ($1, $2, $3::numeric, 'manual')
         ON CONFLICT (rate_date, currency)
         DO UPDATE SET rate = EXCLUDED.rate, source = EXCLUDED.source",
    )
    .bind(input.date)
    .bind(&input.currency)
    .bind(input.rate.to_string())
    .execute(&pool)
    .await
    .map_err(internal)?;
    tracing::info!(currency = %input.currency, date = %input.date, "exchange_rate_set");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Refreshed {
    stored: u64,
}

/// Fetches the latest rates from the provider now.
async fn refresh_rates(
    State(pool): State<PgPool>,
    Extension(provider): Extension<RateProvider>,
) -> Result<Json<Refreshed>, ApiError> {
    let stored = provider.refresh(&pool, None).await.map_err(|error| {
        tracing::warn!(%error, "Manual exchange rate refresh failed");
        ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "RATES_UNAVAILABLE",
            message: "Exchange rates could not be refreshed".to_owned(),
        }
    })?;
    Ok(Json(Refreshed { stored }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(currency: &str, rate: &str) -> RateInput {
        RateInput {
            date: NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            currency: currency.to_owned(),
            rate: serde_json::from_str(rate).unwrap(),
        }
    }

    #[test]
    fn accepts_positive_rates_for_non_pivot_currencies() {
        assert!(validate_rate(&input("USD", "1.0865")).is_ok());
        assert!(validate_rate(&input("HUF", "369.35")).is_ok());
    }

    #[test]
    fn rejects_the_pivot_unknown_currencies_and_non_positive_rates() {
        for (currency, rate, code) in [
            ("EUR", "1", "CURRENCY_UNSUPPORTED"),
            ("JPY", "160", "CURRENCY_UNSUPPORTED"),
            ("USD", "0", "RATE_INVALID"),
            ("USD", "-1", "RATE_INVALID"),
            ("USD", "1e20", "RATE_INVALID"),
        ] {
            assert_eq!(
                validate_rate(&input(currency, rate)).unwrap_err().code,
                code
            );
        }
    }
}
