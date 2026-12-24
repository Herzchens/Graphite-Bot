BEGIN;

-- The first rule in the Account scope. Like the others it starts in DRAFT.
INSERT INTO detector_rules (code, dimension) VALUES ('SANCTION_EVASION', 'ACCOUNT');

COMMIT;
