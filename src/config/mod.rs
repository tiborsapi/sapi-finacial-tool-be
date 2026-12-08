use anyhow::{Context, Result};
use std::env;

#[derive(Clone, Debug)]
pub struct Settings {
    pub database_url: String,
    pub port: u16,
    pub exchange_rate_refresh: bool,
    pub exchange_rate_provider_url: String,
}

impl Settings {
    pub fn from_env() -> Result<Self> {
        let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
        let port = env::var("PORT")
            .unwrap_or_else(|_| "8080".to_string())
            .parse::<u16>()
            .context("PORT must be a valid port number")?;

        let exchange_rate_refresh = env::var("EXCHANGE_RATE_REFRESH")
            .map_or(true, |value| !value.eq_ignore_ascii_case("off"));
        let exchange_rate_provider_url = env::var("EXCHANGE_RATE_PROVIDER_URL")
            .unwrap_or_else(|_| "https://api.frankfurter.dev/v1".to_string());

        Ok(Self {
            database_url,
            port,
            exchange_rate_refresh,
            exchange_rate_provider_url,
        })
    }
}
