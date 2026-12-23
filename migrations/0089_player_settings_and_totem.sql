BEGIN;

-- Personal gameplay settings. A missing row means the defaults.
CREATE TABLE player_settings (
    player_id UUID PRIMARY KEY REFERENCES players(id) ON DELETE CASCADE,
    timezone TEXT NOT NULL DEFAULT 'Asia/Bangkok',
    timezone_changed_at TIMESTAMPTZ,
    totem_policy TEXT NOT NULL DEFAULT 'ESCAPE' CHECK (totem_policy IN ('ESCAPE', 'CONTINUE'))
);

-- The Totem (Spec Appendix A, section 13) is used from the Item Bag. PROPOSED: 50,000 Money, weekly
-- limited, and the NPC does not buy it back.
INSERT INTO item_definitions (
    key, category, stackable, active, definition_version, rarity, stack_limit, unit_weight_grams, data
)
VALUES ('utility.totem', 'MATERIAL', TRUE, TRUE, 1, 'RARE', 16, NULL, '{}'::jsonb);

INSERT INTO item_definition_versions (
    key, version, category, stackable, rarity, stack_limit, unit_weight_grams, data
)
SELECT key, definition_version, category, stackable, rarity, stack_limit, unit_weight_grams, data
  FROM item_definitions
 WHERE key = 'utility.totem';

INSERT INTO content_registry_versions (version, label, source_reference)
VALUES (
    6,
    'Graphite content lattice v6 with Totems',
    'Graphite Master Specification Totem; PROPOSED price'
);

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
SELECT 6, content_key, display_name, content_kind, source_class, metadata
  FROM content_catalog_entries
 WHERE policy_version = 5;

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
SELECT 6, content_key, appraisal_mode, canonical_appraisal,
       npc_buy_price, npc_liquidation_allowed, shop_sell_price,
       normal_shop_allowed, shop_stock_policy, shop_class
  FROM npc_price_entries
 WHERE policy_version = 5;

INSERT INTO content_recipes (
    policy_version, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
)
SELECT 6, recipe_key, recipe_kind, output_content_key, output_quantity, metadata
  FROM content_recipes
 WHERE policy_version = 5;

INSERT INTO content_recipe_inputs (
    policy_version, recipe_key, sequence, content_key, quantity
)
SELECT 6, recipe_key, sequence, content_key, quantity
  FROM content_recipe_inputs
 WHERE policy_version = 5;

INSERT INTO content_catalog_entries (
    policy_version, content_key, display_name, content_kind, source_class, metadata
)
VALUES (6, 'utility.totem', 'Totem', 'MATERIAL', 'LIMITED', '{}'::jsonb);

INSERT INTO npc_price_entries (
    policy_version, content_key, appraisal_mode, canonical_appraisal,
    npc_buy_price, npc_liquidation_allowed, shop_sell_price,
    normal_shop_allowed, shop_stock_policy, shop_class
)
VALUES (6, 'utility.totem', 'FIXED', 50000, NULL, FALSE, 50000, TRUE, 'WEEKLY_LIMITED', 'LIMITED');

UPDATE active_content_registry SET version = 6, activated_at = now();

COMMIT;
