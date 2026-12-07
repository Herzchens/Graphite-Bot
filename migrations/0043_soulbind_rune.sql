BEGIN;

-- Account-bound: it has no price-registry entry, so Shop, Market and Trade cannot move it.
INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
VALUES ('rune.soulbind', 'RUNE', TRUE, TRUE, 1, 'MYTHIC', 64, '{}'::jsonb);

INSERT INTO item_definition_versions (key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data)
SELECT key, definition_version, category, stackable, rarity, stack_limit, unit_weight_grams, data
  FROM item_definitions WHERE key = 'rune.soulbind';

COMMIT;
