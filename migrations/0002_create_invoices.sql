CREATE TABLE IF NOT EXISTS invoices (
    id UUID PRIMARY KEY,
    transaction_id UUID,
    invoice_number TEXT NOT NULL CHECK (char_length(invoice_number) BETWEEN 1 AND 120),
    amount_cents BIGINT NOT NULL CHECK (amount_cents > 0),
    issued_on DATE NOT NULL,
    due_on DATE NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'paid')),
    notes TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT invoices_due_after_issue CHECK (due_on >= issued_on),
    CONSTRAINT invoices_notes_length CHECK (notes IS NULL OR char_length(notes) <= 500)
);

CREATE INDEX IF NOT EXISTS invoices_due_on_idx ON invoices (due_on);
CREATE INDEX IF NOT EXISTS invoices_status_idx ON invoices (status);
CREATE INDEX IF NOT EXISTS invoices_transaction_id_idx ON invoices (transaction_id);
