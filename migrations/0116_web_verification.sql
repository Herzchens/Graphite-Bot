BEGIN;

-- A strong (web) pass is kept apart, so that a text answer can never stand in for it.
ALTER TABLE account_verifications ADD COLUMN web_verified_until TIMESTAMPTZ;

COMMIT;
