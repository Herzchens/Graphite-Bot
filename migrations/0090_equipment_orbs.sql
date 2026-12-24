BEGIN;

-- Orbs used by equipment services. PROPOSED: Protection Orbs are Shop goods at 50,000, 200,000 and
-- 600,000 Money; the Enchant Catalyst and the two Slot Orbs are forged from fishing fragments. The
-- Slot Orb appraisals are the base prices of the specification. The NPC buys none of them.
INSERT INTO item_definitions (
    key, category, stackable, active, definition_version, rarity, stack_limit, unit_weight_grams, data
)
VALUES
    ('orb.protection.low', 'MATERIAL', TRUE, TRUE, 1, 'UNCOMMON', 16, NULL, '{}'::jsonb),
    ('orb.protection.medium', 'MATERIAL', TRUE, TRUE, 1, 'RARE', 16, NULL, '{}'::jsonb),
    ('orb.protection.high', 'MATERIAL', TRUE, TRUE, 1, 'EPIC', 16, NULL, '{}'::jsonb),
    ('orb.enchant_catalyst', 'MATERIAL', TRUE, TRUE, 1, 'RARE', 16, NULL, '{}'::jsonb),
    ('orb.slot.normal', 'MATERIAL', TRUE, TRUE, 1, 'RARE', 16, NULL, '{}'::jsonb),
    ('orb.slot.special', 'MATERIAL', TRUE, TRUE, 1, 'EPIC', 16, NULL, '{}'::jsonb);

INSERT INTO item_definition_versions (
    key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data
)
SELECT key, definition_version, category, stackable, rarity, stack_limit, unit_weight_grams, data
  FROM item_definitions
 WHERE key LIKE 'orb.%';

INSERT INTO content_registry_versions (version, label, source_reference)
VALUES (
    7,
    'Graphite content lattice v7 with Orbs',
    'Graphite Master Specification equipment services; PROPOSED Protection Orb prices and Orb recipes'
);

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
SELECT 7, content_key, display_name, content_kind, source_class, metadata
  FROM content_catalog_entries
 WHERE policy_version = 6;

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
SELECT 7, content_key, appraisal_mode, canonical_appraisal,
       npc_buy_price, npc_liquidation_allowed, shop_sell_price,
       normal_shop_allowed, shop_stock_policy, shop_class
  FROM npc_price_entries
 WHERE policy_version = 6;

INSERT INTO content_recipes (
    policy_version, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
)
SELECT 7, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
  FROM content_recipes
 WHERE policy_version = 6;

INSERT INTO content_recipe_inputs (
    policy_version, recipe_key, sequence, content_key, quantity
)
SELECT 7, recipe_key, sequence, content_key, quantity
  FROM content_recipe_inputs
 WHERE policy_version = 6;

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
VALUES
    (7, 'orb.protection.low', 'Low Protection Orb', 'MATERIAL', 'RARE', '{}'::jsonb),
    (7, 'orb.protection.medium', 'Medium Protection Orb', 'MATERIAL', 'RARE', '{}'::jsonb),
    (7, 'orb.protection.high', 'High Protection Orb', 'MATERIAL', 'RARE', '{}'::jsonb),
    (7, 'orb.enchant_catalyst', 'Enchant Catalyst Orb', 'MATERIAL', 'NOT_SHOP_SOLD', '{}'::jsonb),
    (7, 'orb.slot.normal', 'Normal Slot Orb', 'MATERIAL', 'NOT_SHOP_SOLD', '{}'::jsonb),
    (7, 'orb.slot.special', 'Special Slot Orb', 'MATERIAL', 'NOT_SHOP_SOLD', '{}'::jsonb),
    (7, 'fishing.fragment.enchant_catalyst', 'Enchant Catalyst Fragment', 'MATERIAL', 'NOT_SHOP_SOLD', '{}'::jsonb),
    (7, 'fishing.fragment.normal_slot_orb', 'Normal Slot Orb Fragment', 'MATERIAL', 'NOT_SHOP_SOLD', '{}'::jsonb),
    (7, 'fishing.fragment.special_slot_orb', 'Special Slot Orb Fragment', 'MATERIAL', 'NOT_SHOP_SOLD', '{}'::jsonb);

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
VALUES
    (7, 'orb.protection.low', 'FIXED', 50000, NULL, FALSE, 50000, TRUE, 'WIDE_OR_PER_USER', 'RARE'),
    (7, 'orb.protection.medium', 'FIXED', 200000, NULL, FALSE, 200000, TRUE, 'WIDE_OR_PER_USER', 'RARE'),
    (7, 'orb.protection.high', 'FIXED', 600000, NULL, FALSE, 600000, TRUE, 'WIDE_OR_PER_USER', 'RARE'),
    (7, 'orb.enchant_catalyst', 'FIXED', 60000, NULL, FALSE, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD'),
    (7, 'orb.slot.normal', 'FIXED', 100000, NULL, FALSE, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD'),
    (7, 'orb.slot.special', 'FIXED', 300000, NULL, FALSE, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD'),
    (7, 'fishing.fragment.enchant_catalyst', 'FIXED', 12000, NULL, FALSE, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD'),
    (7, 'fishing.fragment.normal_slot_orb', 'FIXED', 20000, NULL, FALSE, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD'),
    (7, 'fishing.fragment.special_slot_orb', 'FIXED', 60000, NULL, FALSE, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD');

INSERT INTO content_recipes (
    policy_version, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
)
VALUES
    (7, 'orb.enchant_catalyst', 'ORB', 'orb.enchant_catalyst', 1, '{}'::jsonb),
    (7, 'orb.slot.normal', 'ORB', 'orb.slot.normal', 1, '{}'::jsonb),
    (7, 'orb.slot.special', 'ORB', 'orb.slot.special', 1, '{}'::jsonb);

INSERT INTO content_recipe_inputs (
    policy_version, recipe_key, sequence, content_key, quantity
)
VALUES
    (7, 'orb.enchant_catalyst', 1, 'fishing.fragment.enchant_catalyst', 4),
    (7, 'orb.enchant_catalyst', 2, 'resource.ingot.silver', 4),
    (7, 'orb.enchant_catalyst', 3, 'resource.gem.amethyst', 2),
    (7, 'orb.slot.normal', 1, 'fishing.fragment.normal_slot_orb', 4),
    (7, 'orb.slot.normal', 2, 'resource.gem.amethyst', 4),
    (7, 'orb.slot.special', 1, 'fishing.fragment.special_slot_orb', 4),
    (7, 'orb.slot.special', 2, 'resource.gem.amethyst', 4),
    (7, 'orb.slot.special', 3, 'resource.ingot.platinum', 2);

UPDATE active_content_registry SET version = 7, activated_at = now();

-- A stat reroll is the only thing that may replace a Creation Roll, and it has to name the item in
-- its own transaction. Any other change is refused as before.
CREATE OR REPLACE FUNCTION graphite_validate_equipment_structural_state_write()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND (
        NEW.item_instance_id IS DISTINCT FROM OLD.item_instance_id
        OR ((NEW.creation_roll_numerator IS DISTINCT FROM OLD.creation_roll_numerator
             OR NEW.creation_roll_denominator IS DISTINCT FROM OLD.creation_roll_denominator)
            AND current_setting('graphite.reroll_item', TRUE)
                IS DISTINCT FROM NEW.item_instance_id::TEXT)
    ) THEN
        RAISE EXCEPTION 'Graphite Creation Roll is immutable after structural state creation';
    END IF;

    PERFORM graphite_assert_equipment_structural_state_shape(NEW.item_instance_id);
    RETURN NULL;
END;
$$;

COMMIT;
