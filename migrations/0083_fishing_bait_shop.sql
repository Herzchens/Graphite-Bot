BEGIN;

-- Spec 77.13: every bait has a Normal Shop price. Registry rows are immutable, so this is v4.
ALTER TABLE content_catalog_entries DROP CONSTRAINT content_catalog_entries_content_kind_check;
ALTER TABLE content_catalog_entries ADD CONSTRAINT content_catalog_entries_content_kind_check
    CHECK (content_kind IN (
        'BLOCK', 'RESOURCE', 'ORE', 'INGOT', 'GEM', 'MATERIAL', 'ALLOY', 'BAIT'
    ));

INSERT INTO content_registry_versions (version, label, source_reference)
VALUES (
    4,
    'Graphite frozen content lattice v4 with Fishing bait in the Normal Shop',
    'Graphite Master Specification 77.13 Bait catalog'
);

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
SELECT 4, content_key, display_name, content_kind, source_class, metadata
  FROM content_catalog_entries
 WHERE policy_version = 3;

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
SELECT 4, content_key, appraisal_mode, canonical_appraisal,
       npc_buy_price, npc_liquidation_allowed, shop_sell_price,
       normal_shop_allowed, shop_stock_policy, shop_class
  FROM npc_price_entries
 WHERE policy_version = 3;

INSERT INTO content_recipes (
    policy_version, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
)
SELECT 4, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
  FROM content_recipes
 WHERE policy_version = 3;

INSERT INTO content_recipe_inputs (
    policy_version, recipe_key, sequence, content_key, quantity
)
SELECT 4, recipe_key, sequence, content_key, quantity
  FROM content_recipe_inputs
 WHERE policy_version = 3;

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
VALUES
    (4, 'fishing.bait.school', 'School Bait', 'BAIT', 'ESSENTIAL_COMMON', '{}'::jsonb),
    (4, 'fishing.bait.quality', 'Quality Bait', 'BAIT', 'ESSENTIAL_COMMON', '{}'::jsonb),
    (4, 'fishing.bait.rare', 'Rare Bait', 'BAIT', 'ESSENTIAL_COMMON', '{}'::jsonb),
    (4, 'fishing.bait.treasure', 'Treasure Bait', 'BAIT', 'ESSENTIAL_COMMON', '{}'::jsonb),
    (4, 'fishing.bait.sturdy', 'Sturdy Bait', 'BAIT', 'ESSENTIAL_COMMON', '{}'::jsonb);

-- The NPC does not buy bait back; its appraisal is the Shop price.
INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
VALUES
    (4, 'fishing.bait.school', 'FIXED', 35, NULL, FALSE, 35, TRUE, 'WIDE_OR_PER_USER', 'ESSENTIAL_COMMON'),
    (4, 'fishing.bait.quality', 'FIXED', 50, NULL, FALSE, 50, TRUE, 'WIDE_OR_PER_USER', 'ESSENTIAL_COMMON'),
    (4, 'fishing.bait.rare', 'FIXED', 75, NULL, FALSE, 75, TRUE, 'WIDE_OR_PER_USER', 'ESSENTIAL_COMMON'),
    (4, 'fishing.bait.treasure', 'FIXED', 100, NULL, FALSE, 100, TRUE, 'WIDE_OR_PER_USER', 'ESSENTIAL_COMMON'),
    (4, 'fishing.bait.sturdy', 'FIXED', 50, NULL, FALSE, 50, TRUE, 'WIDE_OR_PER_USER', 'ESSENTIAL_COMMON');

UPDATE active_content_registry SET version = 4, activated_at = now();

COMMIT;
