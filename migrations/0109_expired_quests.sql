-- A quest that ended unfinished never changes again, but as long as it was ACTIVE every look at the
-- board counted its progress once more, for every day the player had ever played.
ALTER TABLE player_quests
    DROP CONSTRAINT player_quests_state_check,
    ADD CONSTRAINT player_quests_state_check CHECK (state IN ('ACTIVE', 'CLAIMED', 'EXPIRED'));
