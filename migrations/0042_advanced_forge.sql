BEGIN;

-- Advanced Forge components (stack cap 64 stays PROPOSED).
INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT key, 'MATERIAL', TRUE, TRUE, 1, 'COMMON', 64, '{}'::jsonb
  FROM (VALUES ('material.netherite_billet'), ('material.graphitic_precursor'),
               ('material.graphite_layer'), ('material.graphite_billet')) AS t(key);

INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT 'equipment.' || kind || '.' || lower(tier), category, FALSE, TRUE, 1, 'COMMON', NULL,
       jsonb_build_object('tier', tier, 'ordinary_durability', durability)
  FROM (VALUES ('NETHERITE', 6300, 7800, 7600), ('GRAPHITE', 9000, 11000, 11000))
       AS t(tier, sword, pickaxe, rod)
 CROSS JOIN LATERAL (VALUES
    ('sword', 'SWORD', sword), ('pickaxe', 'PICKAXE', pickaxe), ('rod', 'FISHING_ROD', rod)
  ) AS s(kind, category, durability);

INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT 'equipment.armor.' || lower(tier) || '.' || piece, 'ARMOR', FALSE, TRUE, 1, 'COMMON', NULL,
       jsonb_build_object('tier', tier, 'slot', slot, 'integrity', integrity, 'ordinary_durability', integrity)
  FROM (VALUES ('NETHERITE', 14, 34, 25, 22), ('GRAPHITE', 20, 50, 37, 33))
       AS t(tier, helmet, chest, legs, boots)
 CROSS JOIN LATERAL (VALUES
    ('helmet', 'ARMOR_HELMET', helmet), ('chest', 'ARMOR_CHEST', chest),
    ('legs', 'ARMOR_LEGS', legs), ('boots', 'ARMOR_BOOTS', boots)
  ) AS s(piece, slot, integrity);

INSERT INTO item_definition_versions (key, version, category, stackable, rarity, stack_limit,
    unit_weight_grams, data, is_ordinary_equipment)
SELECT d.key, d.definition_version, d.category, d.stackable, d.rarity, d.stack_limit, d.unit_weight_grams,
       d.data, NOT d.stackable
  FROM item_definitions d
 WHERE (d.key LIKE 'material.%' OR d.key LIKE 'equipment.%netherite%' OR d.key LIKE 'equipment.%graphite%')
   AND NOT EXISTS (SELECT 1 FROM item_definition_versions v WHERE v.key = d.key AND v.version = d.definition_version);

CREATE TABLE advanced_forge_jobs (
    job_id UUID PRIMARY KEY REFERENCES service_jobs(id),
    output_key TEXT NOT NULL,
    -- NULL for a component craft; the promoted ItemInstance otherwise.
    item_instance_id UUID REFERENCES item_instances(id),
    succeeded BOOLEAN NOT NULL,
    ready_at TIMESTAMPTZ NOT NULL
);

COMMIT;
