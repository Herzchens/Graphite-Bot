-- The highest appraisal the owner has paid SoulBind protection for since the item was bound. An
-- appraisal that falls and climbs back up to it is not charged again. It starts over with each
-- binding; NULL on a bound item means it was bound before this column existed.
ALTER TABLE item_instance_soulbind_state
    ADD COLUMN paid_appraisal BIGINT CHECK (paid_appraisal >= 0);
