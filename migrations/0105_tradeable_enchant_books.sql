BEGIN;

-- Finished Enchant Books may change hands. Bound ones stay with their owner.
UPDATE item_instances i SET is_tradeable = TRUE
  FROM item_instance_finished_enchant_books b
 WHERE b.item_instance_id = i.id AND NOT i.is_account_bound AND NOT i.is_tradeable;

-- One item can wait for room more than once in its life, but only in one place at a time.
ALTER TABLE pending_asset_deliveries
    DROP CONSTRAINT pending_asset_deliveries_item_instance_id_key;
CREATE UNIQUE INDEX pending_asset_deliveries_item_waiting
    ON pending_asset_deliveries (item_instance_id) WHERE state = 'PENDING';

COMMIT;
