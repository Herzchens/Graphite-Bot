BEGIN;

-- Shop-listed ingots, alloys and Leather had no ItemDefinition and could not be delivered.
-- The 64-unit stack cap matches other resources and stays PROPOSED.
INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT key, 'RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, '{}'::jsonb
  FROM unnest(ARRAY[
    'alloy.ingot.brass', 'alloy.ingot.bronze', 'alloy.ingot.electrum', 'alloy.ingot.invar',
    'resource.ingot.aluminum', 'resource.ingot.copper', 'resource.ingot.gold', 'resource.ingot.iron',
    'resource.ingot.lead', 'resource.ingot.nickel', 'resource.ingot.silver', 'resource.ingot.tin',
    'resource.ingot.zinc', 'resource.leather'
  ]) AS key
ON CONFLICT (key) DO NOTHING;

-- Forgeable ordinary equipment: tools Wood-Obsidian, armor Copper/Iron/Diamond/Obsidian.
INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT 'equipment.' || kind || '.' || lower(tier), category, FALSE, TRUE, 1, 'COMMON', NULL,
       jsonb_build_object('tier', tier, 'ordinary_durability', durability)
  FROM (VALUES
    ('WOOD', 600, 700, 600), ('STONE', 850, 1000, 900), ('COPPER', 1250, 1500, 1400),
    ('GOLD', 450, 600, 550), ('IRON', 1900, 2300, 2200), ('DIAMOND', 2800, 3400, 3300),
    ('OBSIDIAN', 4200, 5200, 5000)
  ) AS t(tier, sword, pickaxe, rod)
 CROSS JOIN LATERAL (VALUES
    ('sword', 'SWORD', sword), ('pickaxe', 'PICKAXE', pickaxe), ('rod', 'FISHING_ROD', rod)
  ) AS s(kind, category, durability);

INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT 'equipment.armor.' || lower(tier) || '.' || piece, 'ARMOR', FALSE, TRUE, 1, 'COMMON', NULL,
       jsonb_build_object('tier', tier, 'slot', slot, 'integrity', integrity, 'ordinary_durability', integrity)
  FROM (VALUES
    ('COPPER', 2, 5, 4, 3), ('IRON', 4, 9, 7, 6), ('DIAMOND', 6, 15, 11, 10), ('OBSIDIAN', 10, 23, 17, 15)
  ) AS t(tier, helmet, chest, legs, boots)
 CROSS JOIN LATERAL (VALUES
    ('helmet', 'ARMOR_HELMET', helmet), ('chest', 'ARMOR_CHEST', chest),
    ('legs', 'ARMOR_LEGS', legs), ('boots', 'ARMOR_BOOTS', boots)
  ) AS s(piece, slot, integrity);

INSERT INTO item_definition_versions (
    key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data, is_ordinary_equipment
)
SELECT d.key, d.definition_version, d.category, d.stackable, d.rarity, d.stack_limit,
       d.unit_weight_grams, d.data, NOT d.stackable
  FROM item_definitions d
 WHERE NOT EXISTS (SELECT 1 FROM item_definition_versions v WHERE v.key = d.key AND v.version = d.definition_version)
   AND (d.key LIKE 'equipment.%' OR d.key LIKE '%ingot%' OR d.key = 'resource.leather');

CREATE TABLE forge_jobs (
    job_id UUID PRIMARY KEY REFERENCES service_jobs(id),
    definition_key TEXT NOT NULL,
    definition_version INTEGER NOT NULL,
    creation_roll INTEGER NOT NULL CHECK (creation_roll BETWEEN 1 AND 1000000),
    ready_at TIMESTAMPTZ NOT NULL,
    item_instance_id UUID REFERENCES item_instances(id),
    FOREIGN KEY (definition_key, definition_version) REFERENCES item_definition_versions(key, version)
);

COMMIT;
