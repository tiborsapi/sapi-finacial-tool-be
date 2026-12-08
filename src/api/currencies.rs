use axum::{routing::get, Json, Router};
use serde::Serialize;
use sqlx::PgPool;

pub const DEFAULT_CURRENCY: &str = "USD";

/// Every supported currency has two minor-unit digits, so amounts can be
/// stored as integer cents. Adding one means adding a line here.
pub const CURRENCIES: &[Currency] = &[
    Currency::new("USD", "US Dollar", "$"),
    Currency::new("EUR", "Euro", "€"),
    Currency::new("GBP", "British Pound", "£"),
    Currency::new("CHF", "Swiss Franc", "CHF"),
    Currency::new("HUF", "Hungarian Forint", "Ft"),
    Currency::new("RON", "Romanian Leu", "lei"),
];

#[derive(Debug, Serialize)]
pub struct Currency {
    pub code: &'static str,
    name: &'static str,
    symbol: &'static str,
    minor_units: u8,
}

impl Currency {
    const fn new(code: &'static str, name: &'static str, symbol: &'static str) -> Self {
        Self {
            code,
            name,
            symbol,
            minor_units: 2,
        }
    }
}

pub fn is_supported(code: &str) -> bool {
    CURRENCIES.iter().any(|currency| currency.code == code)
}

#[derive(Serialize)]
struct CurrencyList {
    default: &'static str,
    currencies: &'static [Currency],
}

pub fn router() -> Router<PgPool> {
    Router::new().route("/api/currencies", get(list_currencies))
}

async fn list_currencies() -> Json<CurrencyList> {
    Json(CurrencyList {
        default: DEFAULT_CURRENCY,
        currencies: CURRENCIES,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_only_listed_upper_case_codes() {
        for code in ["USD", "EUR", "GBP", "CHF", "HUF", "RON"] {
            assert!(is_supported(code));
        }
        for code in ["", "usd", "JPY", "US", "USD "] {
            assert!(!is_supported(code), "{code:?} should be rejected");
        }
        assert!(is_supported(DEFAULT_CURRENCY));
    }
}
