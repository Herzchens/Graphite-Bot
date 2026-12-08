BEGIN;

-- Each machine holds exactly one real tool; while installed it leaves every other storage location.
ALTER TABLE item_instances DROP CONSTRAINT item_instances_location_check;
ALTER TABLE item_instances ADD CONSTRAINT item_instances_location_check CHECK (location IN (
    'EQUIPPED', 'TOOL_LOCKER', 'ITEM_BAG', 'CATCH_BAG', 'TEMP_OVERFLOW', 'MARKET_ESCROW',
    'TRADE_ESCROW', 'PROCESSING_OUTPUT', 'TRASH_RECOVERY', 'JOB_RESERVATION', 'DESTROYED',
    'AUTOMATION_SLOT'
));

ALTER TABLE automation_machines
    ADD COLUMN tool_item_id UUID UNIQUE REFERENCES item_instances(id);

COMMIT;
