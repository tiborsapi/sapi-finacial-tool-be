CREATE TABLE IF NOT EXISTS invoices (
    id UUID PRIMARY KEY,
    invoice_number VARCHAR(50) NOT NULL,
    direction VARCHAR(16) NOT NULL CHECK (direction IN ('issued', 'received')),
    partner_name VARCHAR(120) NOT NULL,
    amount_cents BIGINT NOT NULL CHECK (amount_cents > 0),
    issue_date DATE NOT NULL,
    due_date DATE NOT NULL,
    status VARCHAR(16) NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'paid', 'cancelled')),
    paid_on DATE,
    description VARCHAR(500),
    income_id UUID REFERENCES incomes (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT invoices_due_after_issue CHECK (due_date >= issue_date),
    CONSTRAINT invoices_paid_on_matches_status CHECK (
        (status = 'paid' AND paid_on IS NOT NULL AND paid_on >= issue_date)
        OR (status <> 'paid' AND paid_on IS NULL)
    ),
    CONSTRAINT invoices_income_only_when_issued CHECK (income_id IS NULL OR direction = 'issued')
);

CREATE UNIQUE INDEX IF NOT EXISTS invoices_number_unique_idx ON invoices (LOWER(invoice_number));
CREATE INDEX IF NOT EXISTS invoices_status_due_date_idx ON invoices (status, due_date);
CREATE INDEX IF NOT EXISTS invoices_issue_date_idx ON invoices (issue_date DESC);
CREATE INDEX IF NOT EXISTS invoices_income_id_idx ON invoices (income_id);
