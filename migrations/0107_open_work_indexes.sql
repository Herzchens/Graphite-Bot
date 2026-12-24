-- These are read with every command or every few seconds, and without an index each read went
-- through everything that ever happened.
CREATE INDEX enforcement_cases_open_by_user_idx ON enforcement_cases (discord_user_id)
    WHERE released_at IS NULL;
CREATE INDEX service_jobs_running_idx ON service_jobs (player_id) WHERE state = 'RUNNING';
CREATE INDEX minigame_matches_play_again_idx ON minigame_matches (ended_at)
    WHERE state = 'SETTLED' AND again_offered_at IS NULL AND game <> 'WEREWOLF'
        AND thread_closed_at IS NULL;
CREATE INDEX minigame_matches_open_thread_idx ON minigame_matches (ended_at)
    WHERE parent_channel_id IS NOT NULL AND thread_closed_at IS NULL;
