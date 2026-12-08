-- Bank statement import (Banca Transilvania). Idempotent: applied on every startup.

-- One row per import: what was read, what was saved, and whether it was reverted.
CREATE TABLE IF NOT EXISTS import_batches (
    id UUID PRIMARY KEY,
    bank VARCHAR(8) NOT NULL DEFAULT 'bt' CHECK (bank IN ('bt')),
    file_name VARCHAR(255) NOT NULL,
    imported_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    period_from DATE,
    period_to DATE,
    rows_read INTEGER NOT NULL CHECK (rows_read >= 0),
    imported INTEGER NOT NULL CHECK (imported >= 0),
    left_out INTEGER NOT NULL CHECK (left_out >= 0),
    already_present INTEGER NOT NULL CHECK (already_present >= 0),
    total_in_cents BIGINT NOT NULL CHECK (total_in_cents >= 0),
    total_out_cents BIGINT NOT NULL CHECK (total_out_cents >= 0),
    days_checked INTEGER NOT NULL CHECK (days_checked >= 0),
    days_mismatched INTEGER NOT NULL CHECK (days_mismatched >= 0),
    category_totals JSONB NOT NULL DEFAULT '{}'::jsonb,
    reverted_at TIMESTAMPTZ,
    CHECK (period_from IS NULL OR period_to IS NULL OR period_from <= period_to)
);

CREATE INDEX IF NOT EXISTS import_batches_imported_at_idx ON import_batches (imported_at DESC);

-- Categories the user chose for a name, applied before any built-in rule on later imports.
CREATE TABLE IF NOT EXISTS learned_categories (
    key VARCHAR(200) PRIMARY KEY,
    direction VARCHAR(3) NOT NULL CHECK (direction IN ('in', 'out')),
    bank_category VARCHAR(32) NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Money put into deposits, so a later maturity imports only the interest.
CREATE TABLE IF NOT EXISTS deposit_ledger (
    account VARCHAR(64) PRIMARY KEY,
    amount_cents BIGINT NOT NULL CHECK (amount_cents > 0),
    opened_on DATE,
    closed BOOLEAN NOT NULL DEFAULT FALSE,
    batch_id UUID REFERENCES import_batches (id) ON DELETE SET NULL,
    closed_batch_id UUID REFERENCES import_batches (id) ON DELETE SET NULL
);

-- Imported rows live in the existing incomes/expenses tables.
ALTER TABLE incomes ADD COLUMN IF NOT EXISTS currency CHAR(3) NOT NULL DEFAULT 'USD' CHECK (currency IN ('USD', 'RON'));
ALTER TABLE incomes ADD COLUMN IF NOT EXISTS origin VARCHAR(8) NOT NULL DEFAULT 'manual' CHECK (origin IN ('manual', 'bt'));
ALTER TABLE incomes ADD COLUMN IF NOT EXISTS bank_ref VARCHAR(64);
ALTER TABLE incomes ADD COLUMN IF NOT EXISTS bank_category VARCHAR(32);
ALTER TABLE incomes ADD COLUMN IF NOT EXISTS import_batch_id UUID REFERENCES import_batches (id);

ALTER TABLE expenses ADD COLUMN IF NOT EXISTS currency CHAR(3) NOT NULL DEFAULT 'USD' CHECK (currency IN ('USD', 'RON'));
ALTER TABLE expenses ADD COLUMN IF NOT EXISTS origin VARCHAR(8) NOT NULL DEFAULT 'manual' CHECK (origin IN ('manual', 'bt'));
ALTER TABLE expenses ADD COLUMN IF NOT EXISTS bank_ref VARCHAR(64);
ALTER TABLE expenses ADD COLUMN IF NOT EXISTS bank_category VARCHAR(32);
ALTER TABLE expenses ADD COLUMN IF NOT EXISTS import_batch_id UUID REFERENCES import_batches (id);

-- A bank row always belongs to an import and has a bank category; a typed row has neither.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'incomes_origin_consistent') THEN
        ALTER TABLE incomes ADD CONSTRAINT incomes_origin_consistent CHECK (
            (origin = 'manual' AND import_batch_id IS NULL AND bank_ref IS NULL AND bank_category IS NULL)
            OR (origin = 'bt' AND import_batch_id IS NOT NULL AND bank_category IS NOT NULL)
        );
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'expenses_origin_consistent') THEN
        ALTER TABLE expenses ADD CONSTRAINT expenses_origin_consistent CHECK (
            (origin = 'manual' AND import_batch_id IS NULL AND bank_ref IS NULL AND bank_category IS NULL)
            OR (origin = 'bt' AND import_batch_id IS NOT NULL AND bank_category IS NOT NULL)
        );
    END IF;
END $$;

-- The same bank transaction can never be imported twice.
CREATE UNIQUE INDEX IF NOT EXISTS incomes_bank_ref_key ON incomes (bank_ref) WHERE bank_ref IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS expenses_bank_ref_key ON expenses (bank_ref) WHERE bank_ref IS NOT NULL;
CREATE INDEX IF NOT EXISTS incomes_import_batch_idx ON incomes (import_batch_id);
CREATE INDEX IF NOT EXISTS expenses_import_batch_idx ON expenses (import_batch_id);
