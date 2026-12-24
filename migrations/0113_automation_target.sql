-- The depth (or fishing area) of the machine's last start; a start without one uses it again.
ALTER TABLE automation_machines
    ADD COLUMN target_index SMALLINT NOT NULL DEFAULT 0 CHECK (target_index BETWEEN 0 AND 10);
UPDATE automation_machines m SET target_index = t.depth_index
  FROM automation_trips t WHERE t.player_id = m.player_id AND t.machine = m.machine;
