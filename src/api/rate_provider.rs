//! Fetches reference rates from an ECB-based provider (Frankfurter API).
//! Requests contain only currency codes and dates, never transaction data.

use std::{collections::HashMap, time::Duration};

use anyhow::{bail, Result};
use chrono::NaiveDate;
use serde::Deserialize;
use sqlx::PgPool;

use super::{
    currencies::{is_supported, CURRENCIES},
    exchange_rates::{MAX_RATE_AGE_DAYS, PIVOT_CURRENCY},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Upper bound of past dates backfilled in one refresh.
const BACKFILL_LIMIT: i64 = 100;

#[derive(Clone, Debug)]
pub struct RateProvider {
    client: reqwest::Client,
    base_url: String,
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct ProviderRates {
    base: String,
    date: NaiveDate,
    rates: HashMap<String, serde_json::Number>,
}

fn quoted_currencies() -> impl Iterator<Item = &'static str> {
    CURRENCIES
        .iter()
        .map(|currency| currency.code)
        .filter(|code| *code != PIVOT_CURRENCY)
}

impl RateProvider {
    pub fn new(base_url: impl Into<String>, enabled: bool) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()?,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            enabled,
        })
    }

    fn url(&self, date: Option<NaiveDate>) -> String {
        let day = date.map_or_else(|| "latest".to_owned(), |date| date.to_string());
        let symbols = quoted_currencies().collect::<Vec<_>>().join(",");
        format!(
            "{}/{day}?base={PIVOT_CURRENCY}&symbols={symbols}",
            self.base_url
        )
    }

    async fn fetch(&self, date: Option<NaiveDate>) -> Result<ProviderRates> {
        if !self.enabled {
            bail!("exchange rate refresh is disabled");
        }
        let response: ProviderRates = self
            .client
            .get(self.url(date))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if response.base != PIVOT_CURRENCY {
            bail!("unexpected base currency {}", response.base);
        }
        Ok(response)
    }

    /// Stores the rates of `date` (latest when `None`) and returns how many
    /// were written. Manual rates are never overwritten.
    pub async fn refresh(&self, pool: &PgPool, date: Option<NaiveDate>) -> Result<u64> {
        let response = self.fetch(date).await?;
        let mut stored = 0;
        for (currency, rate) in &response.rates {
            if !is_supported(currency) || currency == PIVOT_CURRENCY {
                continue;
            }
            stored += sqlx::query(
                "INSERT INTO exchange_rates (rate_date, currency, rate, source)
                 VALUES ($1, $2, $3::numeric, 'provider')
                 ON CONFLICT (rate_date, currency)
                 DO UPDATE SET rate = EXCLUDED.rate
                 WHERE exchange_rates.source <> 'manual'",
            )
            .bind(response.date)
            .bind(currency)
            .bind(rate.to_string())
            .execute(pool)
            .await?
            .rows_affected();
        }
        Ok(stored)
    }

    async fn has_rates_for(pool: &PgPool, date: NaiveDate) -> Result<bool> {
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT currency) FROM exchange_rates
             WHERE rate_date <= LEAST($1, CURRENT_DATE)
               AND rate_date >= LEAST($1, CURRENT_DATE) - $2::int",
        )
        .bind(date)
        .bind(MAX_RATE_AGE_DAYS)
        .fetch_one(pool)
        .await?;
        Ok(found >= quoted_currencies().count() as i64)
    }

    /// Backfills the rates needed for a record date. Failures are only logged:
    /// saving a record must not depend on the provider.
    pub async fn ensure_rates_for(&self, pool: &PgPool, date: NaiveDate) {
        if !self.enabled {
            return;
        }
        let result = async {
            if !Self::has_rates_for(pool, date).await? {
                // The provider has no future rates.
                let today = chrono::Utc::now().date_naive();
                self.refresh(pool, Some(date.min(today))).await?;
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, %date, "Could not fetch exchange rates");
        }
    }

    async fn refresh_all(&self, pool: &PgPool) {
        if let Err(error) = self.refresh(pool, None).await {
            tracing::warn!(%error, "Could not refresh exchange rates");
            return;
        }
        let dates: Result<Vec<NaiveDate>, _> = sqlx::query_scalar(
            "SELECT DISTINCT received_on FROM incomes ORDER BY received_on DESC LIMIT $1",
        )
        .bind(BACKFILL_LIMIT)
        .fetch_all(pool)
        .await;
        match dates {
            Ok(dates) => {
                for date in dates {
                    self.ensure_rates_for(pool, date).await;
                }
            }
            Err(error) => tracing::warn!(%error, "Could not list record dates"),
        }
    }

    /// Refreshes at start-up and then once a day, in the background.
    pub fn spawn_refresh(self, pool: PgPool) {
        if !self.enabled {
            tracing::info!("Exchange rate refresh is disabled");
            return;
        }
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(REFRESH_INTERVAL);
            loop {
                interval.tick().await;
                self.refresh_all(&pool).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_only_currency_codes_and_a_date() {
        let provider = RateProvider::new("https://rates.example/v1/", true).unwrap();
        assert_eq!(
            provider.url(None),
            "https://rates.example/v1/latest?base=EUR&symbols=USD,GBP,CHF,HUF,RON"
        );
        assert!(provider
            .url(NaiveDate::from_ymd_opt(2026, 5, 1))
            .starts_with("https://rates.example/v1/2026-05-01?"));
    }

    #[tokio::test]
    async fn disabled_or_unreachable_providers_return_errors_instead_of_panicking() {
        let disabled = RateProvider::new("http://127.0.0.1:1", false).unwrap();
        assert!(disabled.fetch(None).await.is_err());
        let unreachable = RateProvider::new("http://127.0.0.1:1", true).unwrap();
        assert!(unreachable.fetch(None).await.is_err());
    }
}
