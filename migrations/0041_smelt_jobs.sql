BEGIN;

-- Smelting recipe inputs and outputs that had no ItemDefinition. 64 stack cap stays PROPOSED.
INSERT INTO item_definitions (key, category, stackable, active, definition_version, rarity, stack_limit, data)
SELECT k.key, 'RESOURCE', TRUE, TRUE, 1, 'COMMON', 64, '{}'::jsonb
  FROM (
    SELECT output_content_key AS key FROM content_recipes WHERE recipe_kind = 'SMELT'
    UNION
    SELECT i.content_key FROM content_recipe_inputs i
      JOIN content_recipes r ON r.policy_version = i.policy_version AND r.recipe_key = i.recipe_key
     WHERE r.recipe_kind = 'SMELT' AND i.content_key LIKE 'resource.%'
  ) k
ON CONFLICT (key) DO NOTHING;

INSERT INTO item_definition_versions (key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data)
SELECT d.key, d.definition_version, d.category, d.stackable, d.rarity, d.stack_limit, d.unit_weight_grams, d.data
  FROM item_definitions d
 WHERE d.stackable AND NOT EXISTS (
    SELECT 1 FROM item_definition_versions v WHERE v.key = d.key AND v.version = d.definition_version);

CREATE TABLE smelt_jobs (
    job_id UUID PRIMARY KEY REFERENCES service_jobs(id),
    input_key TEXT NOT NULL,
    output_key TEXT NOT NULL,
    fuel_kind TEXT NOT NULL CHECK (fuel_kind IN ('COAL', 'WOOD_LOG')),
    fuel_items BIGINT NOT NULL CHECK (fuel_items > 0),
    units BIGINT NOT NULL CHECK (units > 0),
    started_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMIT;
