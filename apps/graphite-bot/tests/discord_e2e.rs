//! The real bot binary driven through a fake Discord: gateway events in, REST calls out.

#![recursion_limit = "256"]

mod support;

use serde_json::json;
use support::{CHANNEL, OPERATOR, World, player};

async fn register(world: &World, players: &[u64]) {
    for user in players {
        let reply = world.dm(*user, "g register accept 1").await;
        assert!(reply.starts_with("Graphite account ready"), "{reply}");
    }
}

/// Replies the bot gives when something it should handle failed inside.
fn is_internal_error(reply: &str) -> bool {
    reply.contains("right now") || reply.contains("nternal error")
}

#[tokio::test(flavor = "multi_thread")]
async fn every_slash_command_answers_before_and_after_registration() {
    let Some(world) = World::start("slash").await else {
        return;
    };
    let names: Vec<String> = world
        .commands()
        .iter()
        .map(|command| command["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(names.len() > 20, "{names:?}");
    let newcomer = player(1);
    for name in &names {
        let reply = world.slash(newcomer, name, json!([])).await;
        assert!(
            !reply.content.is_empty() || !reply.embeds.is_null(),
            "/{name} answered nothing"
        );
        assert!(
            !is_internal_error(&reply.content),
            "/{name} without an account: {}",
            reply.content
        );
    }
    let member = player(2);
    register(&world, &[member]).await;
    for name in &names {
        let reply = world.slash(member, name, json!([])).await;
        assert!(
            !is_internal_error(&reply.content),
            "/{name}: {}",
            reply.content
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn operators_get_case_details_in_private_and_nobody_else_can_open_cases() {
    let Some(world) = World::start("operator").await else {
        return;
    };
    let suspect = player(1);
    register(&world, &[suspect]).await;
    let mark = world.mark();
    let command = format!("g op case open {suspect} economy funnel under review");
    world.type_in(CHANNEL, player(2), &command);
    world.type_in(CHANNEL, OPERATOR, &command);
    let private = world
        .wait_for(mark, "the operator's case", |post| {
            post.channel == support::dm_channel(OPERATOR)
        })
        .await;
    assert!(private.content.contains('1'), "{}", private.content);
    let cases: i64 = sqlx::query_scalar("SELECT count(*) FROM enforcement_cases")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(cases, 1, "only the operator's message opens a case");
    assert!(
        world
            .posts_since(mark)
            .iter()
            .all(|post| post.channel != CHANNEL || !post.content.contains("funnel")),
        "case reasons never reach a public channel"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_deliveries_reach_the_bag_and_books_show_their_id() {
    let Some(world) = World::start("bags").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    // One stack and one Enchant Book are waiting for space the player now has.
    sqlx::raw_sql(
        "INSERT INTO pending_asset_deliveries (id, operation_id, mutation_key, player_id, \
             definition_key, definition_version, quantity, desired_location, reason) \
         SELECT gen_random_uuid(), o.id, 'test:stack', o.player_id, 'resource.coal', 1, 70, \
                'ITEM_BAG', 'CAPACITY' FROM operations o WHERE o.player_id IS NOT NULL LIMIT 1; \
         BEGIN; \
         INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location, is_enchantable, is_upgradeable, is_repairable) \
         SELECT '00000000-0000-4000-8000-000000000001', 'enchant.book.finished', 1, player_id, \
                id, 'TEMP_OVERFLOW', FALSE, FALSE, FALSE \
           FROM operations WHERE player_id IS NOT NULL LIMIT 1; \
         INSERT INTO item_instance_finished_enchant_books (item_instance_id, enchant_key, level) \
         VALUES ('00000000-0000-4000-8000-000000000001', 'efficiency', 3); \
         INSERT INTO pending_asset_deliveries (id, operation_id, mutation_key, player_id, \
             definition_key, definition_version, quantity, desired_location, reason, \
             item_instance_id) \
         SELECT gen_random_uuid(), o.id, 'test:book', o.player_id, 'enchant.book.finished', 1, 1, \
                'ITEM_BAG', 'CAPACITY', '00000000-0000-4000-8000-000000000001' \
           FROM operations o WHERE o.player_id IS NOT NULL LIMIT 1; \
         COMMIT;",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let bag = world.slash(user, "itembag", json!([])).await;
    assert!(bag.ephemeral, "storage is private");
    let bag = bag.content;
    assert!(bag.contains("resource.coal") && bag.contains("70"), "{bag}");
    assert!(
        bag.contains("00000000-0000-4000-8000-000000000001") && bag.contains("efficiency 3"),
        "{bag}"
    );
    assert!(!bag.contains("pending"), "{bag}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_account_cannot_play_multiplayer_games_but_may_leave() {
    let Some(world) = World::start("frozen").await else {
        return;
    };
    let (user, friend) = (player(1), player(2));
    register(&world, &[user, friend]).await;
    let created = world.say(user, "g mg bomb create").await;
    assert!(created.contains("Bomb Party"), "{created}");
    sqlx::query(
        "INSERT INTO enforcement_cases (discord_user_id, scope, level, reason, opened_by) \
         VALUES ($1, 'ACCOUNT', 'SOFT_FREEZE', 'test', $2)",
    )
    .bind(i64::try_from(user).unwrap())
    .bind(i64::try_from(OPERATOR).unwrap())
    .execute(&world.pool)
    .await
    .unwrap();
    let blocked = world.say(user, "g mg bomb start").await;
    assert!(blocked.contains("unavailable"), "{blocked}");
    let left = world.say(user, "g mg bomb leave").await;
    assert!(!left.contains("unavailable"), "{left}");
    let blocked = world.say(user, "g mg werewolf create").await;
    assert!(blocked.contains("unavailable"), "{blocked}");
}
