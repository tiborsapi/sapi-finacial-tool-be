ALTER TABLE incomes
    ADD COLUMN IF NOT EXISTS currency CHAR(3) NOT NULL DEFAULT 'USD'
    CHECK (currency ~ '^[A-Z]{3}$');

CREATE INDEX IF NOT EXISTS incomes_currency_idx ON incomes (currency);
