ALTER TABLE incomes ADD COLUMN archived BOOLEAN NOT NULL DEFAULT FALSE;

CREATE INDEX incomes_archived_received_on_idx ON incomes (archived, received_on DESC, id);
