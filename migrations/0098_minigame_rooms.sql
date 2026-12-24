BEGIN;

-- A room normally lives in a private thread of the channel it was opened in.
ALTER TABLE minigame_matches
    ADD COLUMN parent_channel_id BIGINT,
    ADD COLUMN thread_closed_at TIMESTAMPTZ,
    ADD COLUMN locked BOOLEAN NOT NULL DEFAULT FALSE;

CREATE INDEX minigame_matches_parent_idx
    ON minigame_matches (parent_channel_id) WHERE parent_channel_id IS NOT NULL;

-- What the owner decided about people outside the roster: an invitation passes a locked room.
CREATE TABLE minigame_match_guests (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    discord_user_id BIGINT NOT NULL,
    access TEXT NOT NULL CHECK (access IN ('INVITED', 'BANNED')),
    PRIMARY KEY (match_id, discord_user_id)
);

COMMIT;
