BEGIN;

-- Registry rows are immutable, so this is v5: the Blank Enchant Book (Spec: 50,000 Money in the
-- Normal Shop) and prices for fishing junk, relics and monster loot, which had no exit from the Item
-- Bag. Every loot price is PROPOSED and none is sold by the Shop. Monster loot is a crafting input the
-- NPC does not buy (Spec section 77.9); its price only values it for the player Market.
INSERT INTO item_definitions (
    key, category, stackable, active, definition_version, rarity, stack_limit, unit_weight_grams, data
)
VALUES ('enchant.book.blank', 'MATERIAL', TRUE, TRUE, 1, 'COMMON', 16, NULL, '{}'::jsonb);

INSERT INTO item_definition_versions (
    key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data
)
SELECT key, definition_version, category, stackable, rarity, stack_limit, unit_weight_grams, data
  FROM item_definitions
 WHERE key = 'enchant.book.blank';

ALTER TABLE content_catalog_entries DROP CONSTRAINT content_catalog_entries_content_kind_check;
ALTER TABLE content_catalog_entries ADD CONSTRAINT content_catalog_entries_content_kind_check
    CHECK (content_kind IN (
        'BLOCK', 'RESOURCE', 'ORE', 'INGOT', 'GEM', 'MATERIAL', 'ALLOY', 'BAIT', 'LOOT'
    ));

INSERT INTO content_registry_versions (version, label, source_reference)
VALUES (
    5,
    'Graphite content lattice v5 with Blank Enchant Books and loot prices',
    'Graphite Master Specification Shop books; PROPOSED loot prices'
);

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
SELECT 5, content_key, display_name, content_kind, source_class, metadata
  FROM content_catalog_entries
 WHERE policy_version = 4;

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
SELECT 5, content_key, appraisal_mode, canonical_appraisal,
       npc_buy_price, npc_liquidation_allowed, shop_sell_price,
       normal_shop_allowed, shop_stock_policy, shop_class
  FROM npc_price_entries
 WHERE policy_version = 4;

INSERT INTO content_recipes (
    policy_version, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
)
SELECT 5, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
  FROM content_recipes
 WHERE policy_version = 4;

INSERT INTO content_recipe_inputs (
    policy_version, recipe_key, sequence, content_key, quantity
)
SELECT 5, recipe_key, sequence, content_key, quantity
  FROM content_recipe_inputs
 WHERE policy_version = 4;

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
SELECT 5, key, initcap(replace(split_part(key, '.', array_length(string_to_array(key, '.'), 1)), '_', ' ')),
       'LOOT', 'NOT_SHOP_SOLD', '{}'::jsonb
  FROM item_definitions
 WHERE category IN ('FISHING_JUNK', 'FISHING_RELIC', 'MONSTER_LOOT');

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
VALUES (5, 'enchant.book.blank', 'Blank Enchant Book', 'MATERIAL', 'ESSENTIAL_COMMON', '{}'::jsonb);

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
SELECT 5, key, 'FIXED', price, CASE WHEN npc THEN price END, npc, NULL, FALSE, 'NOT_SOLD', 'NOT_SHOP_SOLD'
  FROM (
    SELECT key, CASE key
             WHEN 'fishing.junk.driftwood' THEN 10
             WHEN 'fishing.junk.rusted_can' THEN 15
             WHEN 'fishing.junk.torn_net' THEN 20
             WHEN 'fishing.junk.broken_hook' THEN 25
             WHEN 'fishing.relic.ancient_coin' THEN 500
             WHEN 'fishing.relic.sea_glass' THEN 800
             WHEN 'fishing.relic.fossil_shell' THEN 1500
             WHEN 'fishing.relic.abyssal_idol' THEN 5000
             ELSE CASE rarity WHEN 'COMMON' THEN 30 WHEN 'UNCOMMON' THEN 90 ELSE 250 END
           END::BIGINT AS price,
           category <> 'MONSTER_LOOT' AS npc
      FROM item_definitions
     WHERE category IN ('FISHING_JUNK', 'FISHING_RELIC', 'MONSTER_LOOT')
  ) AS loot;

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
VALUES (5, 'enchant.book.blank', 'FIXED', 50000, NULL, FALSE, 50000, TRUE, 'WIDE_OR_PER_USER', 'ESSENTIAL_COMMON');

UPDATE active_content_registry SET version = 5, activated_at = now();

COMMIT;
