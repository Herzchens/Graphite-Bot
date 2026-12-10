BEGIN;

ALTER TABLE minigame_matches DROP CONSTRAINT minigame_matches_game_check;
ALTER TABLE minigame_matches
    ADD CONSTRAINT minigame_matches_game_check CHECK (game IN ('BOMB_PARTY', 'TWO_TRUTHS'));

ALTER TABLE minigame_match_players ADD COLUMN points INTEGER NOT NULL DEFAULT 0;

-- Two Truths and a Lie round state: `author_seat` is the author of the current round.
CREATE TABLE minigame_truths_state (
    match_id UUID PRIMARY KEY REFERENCES minigame_matches(id) ON DELETE CASCADE,
    author_seat INTEGER NOT NULL,
    phase TEXT NOT NULL CHECK (phase IN ('SUBMIT', 'VOTE', 'REVEAL')),
    phase_deadline TIMESTAMPTZ NOT NULL,
    statements TEXT[] NOT NULL DEFAULT '{}',
    lie_index INTEGER CHECK (lie_index BETWEEN 0 AND 2)
);

CREATE TABLE minigame_truths_votes (
    match_id UUID NOT NULL REFERENCES minigame_matches(id) ON DELETE CASCADE,
    author_seat INTEGER NOT NULL,
    voter BIGINT NOT NULL,
    choice INTEGER NOT NULL CHECK (choice BETWEEN 0 AND 2),
    PRIMARY KEY (match_id, author_seat, voter)
);

COMMIT;
