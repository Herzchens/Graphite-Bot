//! Rolls the real Fishing kernels many times and compares the outcome with the specification.
//!
//! Every expected number is written out from the specification, not read from the policy tables, so
//! a wrong table and a wrong use of a right table both fail here. Draws are pinned: no flakiness.

use std::collections::BTreeMap;

use graphite_core::RootSeed;
use uuid::Uuid;

use crate::fishing_leveled_kernels::resolve_manual_fishing_leveled_branch_v2 as branch;
use crate::{
    FishingArea, FishingCatchBranch, FishingFishInstanceNumericV1, FishingNonFishRollError,
    FishingResolvedNonFishOutcomeV1, ManualFishingRngContext,
    preview_manual_fishing_fish_candidate_v2, resolve_manual_fishing_direct_book_candidate_v1,
    resolve_manual_fishing_multi_treasure_count_v1, resolve_manual_fishing_multicatch_count_v1,
    resolve_manual_fishing_non_fish_outcome_v1, resolve_manual_fishing_school_bait_quantity_v1,
};

const ROLLS: u128 = 100_000;
/// Sizing one fish takes much longer than the other rolls.
const FISH: usize = 10_000;

fn casts() -> impl Iterator<Item = ManualFishingRngContext> {
    (1..=ROLLS).map(|n| {
        ManualFishingRngContext::derived(RootSeed::from_bytes([42; 32]), Uuid::from_u128(n))
    })
}

/// Fails when an outcome is missing, unexpected, or more than five standard deviations away.
fn compare(what: &str, seen: &BTreeMap<String, u32>, expected: &[(&str, f64)]) {
    let total: f64 = seen.values().map(|count| f64::from(*count)).sum();
    let weight: f64 = expected.iter().map(|(_, weight)| weight).sum();
    for name in seen.keys() {
        assert!(
            expected.iter().any(|(key, _)| key == name),
            "{what}: unexpected {name}"
        );
    }
    for (name, share) in expected {
        let p = share / weight;
        let got = f64::from(seen.get(*name).copied().unwrap_or(0));
        let sigma = (total * p * (1.0 - p)).sqrt().max(1.0);
        assert!(
            (got - total * p).abs() <= 5.0 * sigma,
            "{what}: {name} came up {got} times in {total}, expected {:.1} +- {sigma:.1}",
            total * p
        );
    }
}

fn count<T: std::fmt::Debug>(outcomes: impl Iterator<Item = T>) -> BTreeMap<String, u32> {
    let mut seen = BTreeMap::new();
    for outcome in outcomes {
        *seen.entry(format!("{outcome:?}")).or_insert(0) += 1;
    }
    seen
}

#[test]
fn catch_branches_match_the_specification() {
    let roll = |treasure, luck, bait, gold| {
        count(casts().map(|rng| branch(rng, treasure, luck, bait, gold).unwrap()))
    };
    let odds = |junk: f64, treasure: f64| {
        [
            ("Fish", 88.0),
            ("Junk", 8.5 * junk),
            ("Treasure", 3.5 * treasure),
        ]
    };
    compare("plain", &roll(None, None, false, false), &odds(1.0, 1.0));
    compare(
        "Treasure X",
        &roll(Some(10), None, false, false),
        &odds(1.0, 1.8),
    );
    compare(
        "Luck of the Sea X",
        &roll(None, Some(10), false, false),
        &odds(0.7, 1.0),
    );
    compare(
        "Treasure Bait",
        &roll(None, None, true, false),
        &odds(0.9, 1.15),
    );
    compare(
        "everything",
        &roll(Some(10), Some(10), true, true),
        &odds(0.6, 2.1),
    );
}

type Fish = FishingFishInstanceNumericV1;

fn fish(
    area: FishingArea,
    luck_of_the_sea: Option<u8>,
    rare_bait: bool,
    quality_bait: bool,
    gold_rod: bool,
) -> Vec<Fish> {
    casts()
        .take(FISH)
        .map(|rng| {
            preview_manual_fishing_fish_candidate_v2(
                rng,
                area,
                0,
                luck_of_the_sea,
                rare_bait,
                quality_bait,
                None,
                gold_rod,
            )
            .unwrap()
            .numeric
        })
        .collect()
}

#[test]
fn species_of_every_area_match_the_specification() {
    use FishingArea as A;
    // Name, pool weight, Rare or better.
    type Species<'a> = &'a [(&'a str, f64, bool)];
    let pools: [(A, Species); 6] = [
        (
            A::StarterPool,
            &[
                ("Bluegill", 45.0, false),
                ("Carp", 35.0, false),
                ("Catfish", 15.0, false),
                ("Koi", 5.0, true),
            ],
        ),
        (
            A::River,
            &[
                ("Trout", 30.0, false),
                ("Salmon", 25.0, false),
                ("Catfish", 20.0, false),
                ("Pike", 15.0, true),
                ("Sturgeon", 10.0, true),
            ],
        ),
        (
            A::Lake,
            &[
                ("Carp", 25.0, false),
                ("Bass", 25.0, false),
                ("Catfish", 20.0, false),
                ("Koi", 15.0, true),
                ("Sturgeon", 15.0, true),
            ],
        ),
        (
            A::Coast,
            &[
                ("Mackerel", 30.0, false),
                ("Snapper", 25.0, false),
                ("Tuna", 20.0, true),
                ("Pufferfish", 15.0, true),
                ("Swordfish", 10.0, true),
            ],
        ),
        (
            A::DeepSea,
            &[
                ("Tuna", 25.0, true),
                ("Swordfish", 20.0, true),
                ("Marlin", 15.0, true),
                ("GiantGrouper", 15.0, true),
                ("Shark", 15.0, true),
                ("Coelacanth", 10.0, true),
            ],
        ),
        (
            A::Abyss,
            &[
                ("Anglerfish", 25.0, true),
                ("AbyssEel", 25.0, true),
                ("Coelacanth", 20.0, true),
                ("Moonfish", 15.0, true),
                ("LeviathanFry", 5.0, true),
                ("GiantGrouper", 10.0, true),
            ],
        ),
    ];
    for (area, pool) in pools {
        for (luck, bait, gold, rare_factor) in [
            (None, false, false, 1.0),
            (Some(10), false, false, 1.6),
            (Some(10), true, true, 1.87),
        ] {
            let expected: Vec<_> = pool
                .iter()
                .map(|(name, weight, rare)| {
                    (*name, if *rare { weight * rare_factor } else { *weight })
                })
                .collect();
            let seen = count(
                fish(area, luck, bait, false, gold)
                    .into_iter()
                    .map(|fish| fish.species),
            );
            compare(&format!("{area:?} x{rare_factor}"), &seen, &expected);
        }
    }
}

#[test]
fn variants_size_and_price_match_the_specification() {
    for (quality, special, center) in [(false, 1.0, 1.0), (true, 1.1, 1.05)] {
        let caught = fish(FishingArea::River, None, false, quality, false);
        compare(
            "variants",
            &count(caught.iter().map(|fish| fish.variant)),
            &[
                ("Normal", 94.0),
                ("Silver", 3.0 * special),
                ("Golden", 1.5 * special),
                ("Albino", 1.0 * special),
                ("Iridescent", 0.5 * special),
            ],
        );
        // Log-normal with sigma 0.25 around the reference weight.
        let mut ratios: Vec<f64> = caught
            .iter()
            .map(|fish| fish.weight_ratio_scaled() as f64 / fish.fixed_point_scale() as f64)
            .collect();
        ratios.sort_by(f64::total_cmp);
        let at = |share: f64| ratios[(ratios.len() as f64 * share) as usize];
        for (share, z) in [
            (0.158_655, -1.0),
            (0.5, 0.0),
            (0.841_345, 1.0),
            (0.977_25, 2.0),
        ] {
            let expected = center * f64::exp(0.25 * z);
            let got = at(share);
            assert!(
                (got / expected - 1.0).abs() < 0.025,
                "size quantile {share}: {got} instead of {expected}"
            );
        }
        assert!(ratios[0] >= 0.4 && ratios[ratios.len() - 1] <= 2.5);
        for fish in &caught {
            let (reference_grams, reference_millimetres, value) =
                match format!("{:?}", fish.species).as_str() {
                    "Trout" => (1_000.0, 350.0, 100.0),
                    "Salmon" => (3_000.0, 650.0, 180.0),
                    "Catfish" => (3_000.0, 550.0, 150.0),
                    "Pike" => (4_000.0, 700.0, 350.0),
                    "Sturgeon" => (8_000.0, 1_100.0, 900.0),
                    other => panic!("unexpected {other}"),
                };
            let variant = match format!("{:?}", fish.variant).as_str() {
                "Normal" => 1.0,
                "Silver" => 1.25,
                "Golden" => 1.75,
                "Albino" => 2.0,
                "Iridescent" => 3.0,
                other => panic!("unexpected {other}"),
            };
            let scale = fish.fixed_point_scale() as f64;
            let ratio = fish.weight_scaled_grams() as f64 / scale / reference_grams;
            let price = value * ratio.powf(0.85).clamp(0.5, 4.0) * variant;
            assert!((fish.npc_value_money as f64 - price).abs() <= 0.5001);
            let noise = fish.length_scaled_millimeters() as f64
                / scale
                / (reference_millimetres * ratio.cbrt());
            assert!((0.949_999..=1.050_001).contains(&noise), "{noise}");
        }
    }
}

#[test]
fn quantities_match_the_specification() {
    compare(
        "Multicatch X",
        &count(casts().map(|rng| {
            resolve_manual_fishing_multicatch_count_v1(rng, 10)
                .unwrap()
                .fish_count
        })),
        &[
            ("1", 85.75),
            ("2", 10.0),
            ("3", 3.0),
            ("4", 1.0),
            ("5", 0.25),
        ],
    );
    compare(
        "Multi Treasure X",
        &count(casts().map(|rng| resolve_manual_fishing_multi_treasure_count_v1(rng, 10).unwrap())),
        &[("1", 92.5), ("2", 6.0), ("3", 1.5)],
    );
    let school = |fish| {
        count(casts().map(|rng| {
            resolve_manual_fishing_school_bait_quantity_v1(rng, fish)
                .unwrap()
                .quantity
                .final_fish_count()
        }))
    };
    compare("School Bait", &school(1), &[("1", 92.0), ("2", 8.0)]);
    compare("School Bait at the cap", &school(5), &[("5", 1.0)]);
}

#[test]
fn treasure_results_match_the_specification() {
    let results = count(casts().map(|rng| {
        match resolve_manual_fishing_non_fish_outcome_v1(rng, FishingCatchBranch::Treasure, None) {
            Ok(FishingResolvedNonFishOutcomeV1::Treasure { result, payloads }) => {
                assert_eq!(payloads.len(), 1);
                format!("{result:?}")
            }
            Err(FishingNonFishRollError::EnchantBookRequiresDedicatedResolver) => {
                "EnchantBook".to_owned()
            }
            other => panic!("{other:?}"),
        }
    }));
    let unquoted = results
        .into_iter()
        .map(|(key, count)| (key.trim_matches('"').to_owned(), count))
        .collect();
    compare(
        "treasure",
        &unquoted,
        &[
            ("MaterialBundle", 40.0),
            ("CrateOrChest", 30.0),
            ("EnchantBook", 8.0),
            ("OrbOrCatalystFragmentOrItem", 8.0),
            ("RareBaitOrUtilityItem", 10.0),
            ("RelicOrCollectible", 4.0),
        ],
    );
}

#[test]
fn fished_books_match_the_specification() {
    let books: Vec<_> = casts()
        .map(|rng| resolve_manual_fishing_direct_book_candidate_v1(rng, 0).unwrap())
        .collect();
    compare(
        "book pool",
        &count(books.iter().map(|book| book.pool)),
        &[
            ("ShopCommon", 58.0),
            ("MidLoot", 24.0),
            ("Rare", 12.0),
            ("Mending", 4.0),
            ("Mythic", 2.0),
        ],
    );
    let of = |pool: &str| {
        books
            .iter()
            .filter(|book| format!("{:?}", book.pool) == pool)
            .collect::<Vec<_>>()
    };
    let levels = |pool: &str, skip: &str| {
        count(
            of(pool)
                .into_iter()
                .filter(|book| format!("{:?}", book.enchant) != skip)
                .map(|book| book.level),
        )
    };
    compare(
        "mythic books",
        &count(of("Mythic").iter().map(|book| book.enchant)),
        &[("Nuke", 45.0), ("Annihilation", 30.0), ("Phoenix", 25.0)],
    );
    compare("Mending", &levels("Mending", ""), &[("1", 1.0)]);
    compare(
        "mid levels",
        &levels("MidLoot", "Carving"),
        &[
            ("2", 24.0),
            ("3", 24.0),
            ("4", 22.0),
            ("5", 16.0),
            ("6", 10.0),
            ("7", 4.0),
        ],
    );
    compare(
        "rare levels",
        &levels("Rare", ""),
        &[
            ("3", 14.0),
            ("4", 22.0),
            ("5", 26.0),
            ("6", 20.0),
            ("7", 12.0),
            ("8", 6.0),
        ],
    );
    compare(
        "Nuke and Annihilation levels",
        &levels("Mythic", "Phoenix"),
        &[
            ("1", 28.0),
            ("2", 24.0),
            ("3", 20.0),
            ("4", 12.0),
            ("5", 8.0),
            ("6", 5.0),
            ("7", 3.0),
        ],
    );
    // Bait Rack stops at III and Carving at I; their books keep only the levels that exist.
    let common = levels("ShopCommon", "BaitRack");
    compare(
        "common levels",
        &common,
        &[
            ("1", 34.0),
            ("2", 28.0),
            ("3", 20.0),
            ("4", 12.0),
            ("5", 5.0),
            ("6", 1.0),
        ],
    );
}
