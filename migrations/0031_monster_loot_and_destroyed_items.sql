BEGIN;

-- Monster loot becomes stackable Item Bag reagents (crafting inputs, not NPC-sellable). The 64-unit
-- stack cap and rarity labels are PROPOSED; production caps remain owner-pending.
INSERT INTO item_definitions (
    key, category, stackable, active, definition_version, rarity, stack_limit, unit_weight_grams, data
)
VALUES
    ('monster_loot.rotten_flesh', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.iron_nugget_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.bone_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.arrow_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.string', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.spider_eye', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.venom_sac', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.slimeball', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.slime_core', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.stone_fragment', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.silver_scale', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.ender_pearl', 'MONSTER_LOOT', TRUE, TRUE, 1, 'UNCOMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.ender_shard', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.potion_reagent_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'UNCOMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.witch_essence', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.gold_nugget_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'UNCOMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.crossbow_fragment', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.tough_hide', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.reinforced_hide', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.magma_cream', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.magma_core', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.blaze_powder', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.blaze_rod', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.bone_coal_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.wither_shard', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.gunpowder_bundle', 'MONSTER_LOOT', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.ghast_tear', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.trident_fragment', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb),
    ('monster_loot.brute_emblem', 'MONSTER_LOOT', TRUE, TRUE, 1, 'RARE', 64, NULL, '{"monster_loot":true}'::jsonb);

INSERT INTO item_definition_versions (
    key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data
)
SELECT key, definition_version, category, stackable, rarity, stack_limit, unit_weight_grams, data
FROM item_definitions
WHERE key LIKE 'monster_loot.%';

-- True death destroys items and catch lots. A destroyed instance keeps its row (history, fish
-- instance references) but leaves every storage location.
ALTER TABLE item_instances DROP CONSTRAINT item_instances_location_check;
ALTER TABLE item_instances ADD CONSTRAINT item_instances_location_check CHECK (location IN (
    'EQUIPPED', 'TOOL_LOCKER', 'ITEM_BAG', 'CATCH_BAG', 'TEMP_OVERFLOW', 'MARKET_ESCROW',
    'TRADE_ESCROW', 'PROCESSING_OUTPUT', 'TRASH_RECOVERY', 'JOB_RESERVATION', 'DESTROYED'
));

COMMIT;
