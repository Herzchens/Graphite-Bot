BEGIN;

-- Natural Mining resources become stackable Item Bag items. The 64-unit stack cap and unit weight
-- are PROPOSED (they follow the Fishing payload precedent); production resource stack caps remain
-- an owner-pending value (see docs/PLAN_DEVIATIONS.md).
INSERT INTO item_definitions (
    key, category, stackable, active, definition_version, rarity, stack_limit, unit_weight_grams, data
)
VALUES
    ('resource.ancient_debris', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.bauxite', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.blackstone', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.coal', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.cobblestone', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.deepslate', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.amethyst', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.blood_diamond', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.diamond', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.jade', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.onyx', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.ruby', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.sapphire', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.gem.topaz', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.lapis', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.netherrack', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.obsidian', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.cobalt', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.copper', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.gold', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.iron', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.lead', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.nickel', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.platinum', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.silver', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.tin', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.titanium', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.tungsten', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.ore.zinc', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.quartz.nether', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.redstone', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.stone', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb),
    ('resource.wood.log', 'MINING_RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, NULL, '{"mining_resource":true}'::jsonb);

INSERT INTO item_definition_versions (
    key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data
)
SELECT key, definition_version, category, stackable, rarity, stack_limit, unit_weight_grams, data
FROM item_definitions
WHERE key IN (
    'resource.ancient_debris',
    'resource.bauxite',
    'resource.blackstone',
    'resource.coal',
    'resource.cobblestone',
    'resource.deepslate',
    'resource.gem.amethyst',
    'resource.gem.blood_diamond',
    'resource.gem.diamond',
    'resource.gem.jade',
    'resource.gem.onyx',
    'resource.gem.ruby',
    'resource.gem.sapphire',
    'resource.gem.topaz',
    'resource.lapis',
    'resource.netherrack',
    'resource.obsidian',
    'resource.ore.cobalt',
    'resource.ore.copper',
    'resource.ore.gold',
    'resource.ore.iron',
    'resource.ore.lead',
    'resource.ore.nickel',
    'resource.ore.platinum',
    'resource.ore.silver',
    'resource.ore.tin',
    'resource.ore.titanium',
    'resource.ore.tungsten',
    'resource.ore.zinc',
    'resource.quartz.nether',
    'resource.redstone',
    'resource.stone',
    'resource.wood.log'
);

COMMIT;
