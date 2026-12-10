-- Rates are quoted against EUR: 1 EUR = `rate` units of `currency`.
CREATE TABLE IF NOT EXISTS exchange_rates (
    rate_date  DATE          NOT NULL,
    currency   CHAR(3)       NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    rate       NUMERIC(18,8) NOT NULL CHECK (rate > 0),
    source     VARCHAR(32)   NOT NULL,
    created_at TIMESTAMPTZ   NOT NULL DEFAULT NOW(),
    PRIMARY KEY (rate_date, currency)
);

CREATE INDEX IF NOT EXISTS exchange_rates_lookup_idx
    ON exchange_rates (currency, rate_date DESC);
