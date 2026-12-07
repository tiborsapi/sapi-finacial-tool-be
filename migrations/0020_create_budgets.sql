CREATE TABLE IF NOT EXISTS budgets (
    id UUID PRIMARY KEY,
    category VARCHAR(32) NOT NULL,
    limit_cents BIGINT NOT NULL CHECK (limit_cents > 0),
    spent_cents BIGINT NOT NULL DEFAULT 0 CHECK (spent_cents >= 0),
    month VARCHAR(7) NOT NULL,
    description VARCHAR(500),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (category, month)
);

CREATE INDEX IF NOT EXISTS budgets_month_idx ON budgets (month DESC);
CREATE INDEX IF NOT EXISTS budgets_category_idx ON budgets (category);