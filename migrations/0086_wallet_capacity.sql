BEGIN;

-- Wallet capacity (Spec §77.2): 250,000 Money at level 0. Money above it moves to the Bank.
ALTER TABLE player_storage_profiles
    ADD COLUMN wallet_level BIGINT NOT NULL DEFAULT 0 CHECK (wallet_level >= 0);

COMMIT;
