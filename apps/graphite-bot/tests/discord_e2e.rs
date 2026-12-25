//! The real bot binary driven through a fake Discord: gateway events in, REST calls out.

#![recursion_limit = "256"]

mod support;

use serde_json::json;
use support::{CHANNEL, OPERATOR, VOICE, World, player};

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
    // A person gets ten commands in a burst, so several people share the list.
    for (index, name) in names.iter().enumerate() {
        let newcomer = player(10 + index as u64 / 9);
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
    let members: Vec<u64> = (0..=names.len() as u64 / 8).map(player).collect();
    register(&world, &members).await;
    for (index, name) in names.iter().enumerate() {
        let member = members[index / 8];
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
async fn a_repeated_case_gets_a_private_link_that_opens_automation_again() {
    let Some(world) = World::start("verify").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    // One case: the text question, as before.
    let case = format!("g op case open {user} automation regular timing");
    world.dm(OPERATOR, &case).await;
    assert!(world.say(user, "g verify").await.contains("what is"));
    let gate = world.say(user, "g autominer start").await;
    assert!(gate.contains("short text question"), "{gate}");

    // A second one: a link, and only in private.
    world.dm(OPERATOR, &case).await;
    let gate = world.say(user, "g autominer start").await;
    assert!(gate.contains("private link"), "{gate}");
    let mark = world.mark();
    let public = world.say(user, "g verify").await;
    assert!(public.contains("sent you a private message"), "{public}");
    let posts = world.posts_since(mark);
    let (private, open): (Vec<_>, Vec<_>) = posts
        .iter()
        .filter(|post| post.content.contains("verify.example.com"))
        .partition(|post| post.channel == support::dm_channel(user));
    assert!(open.is_empty(), "the link reached a channel");
    let link = &private[0].content;
    let token = link
        .split_once("https://verify.example.com/#")
        .and_then(|(_, rest)| rest.split_once(".en-US>"))
        .map(|(token, _)| token.parse().unwrap())
        .unwrap_or_else(|| panic!("no usable link: {link}"));
    graphite_services::verification_complete_web_v1(&world.pool, &token)
        .await
        .unwrap();
    let after = world.say(user, "g autominer start").await;
    assert!(!after.contains("Verification needed"), "{after}");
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
    assert!(bag.contains("Coal") && bag.contains("70"), "{bag}");
    assert!(
        bag.contains("00000000-0000-4000-8000-000000000001") && bag.contains("Efficiency 3"),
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

#[tokio::test(flavor = "multi_thread")]
async fn every_bait_can_be_bought_turned_on_and_used_until_it_runs_out() {
    let Some(world) = World::start("bait").await else {
        return;
    };
    let baits = [
        ("School", 35),
        ("Quality", 50),
        ("Rare", 75),
        ("Treasure", 100),
        ("Sturdy", 50),
    ];
    for (index, (bait, price)) in (1..).zip(baits) {
        let user = player(index);
        register(&world, &[user]).await;
        sqlx::query("UPDATE player_balances SET wallet = 1000")
            .execute(&world.pool)
            .await
            .unwrap();
        let bought = world.say(user, &format!("g buy {bait} bait 1")).await;
        assert!(bought.contains(&price.to_string()), "{bought}");
        let choice = json!([{"name": "use", "type": 3, "value": bait}]);
        let status = world.slash(user, "bait", choice).await.content;
        let line = |state: &str, left: i64| format!("[{state}] {bait} Bait \u{d7}{left}");
        assert!(status.contains(&line("on", 1)), "{status}");
        let cast = world.slash(user, "fish", json!([])).await.content;
        assert!(cast.starts_with("Cast in"), "{cast}");
        let status = world.slash(user, "bait", json!([])).await.content;
        assert!(status.contains(&line("on", 0)), "{status}");
        sqlx::query("DELETE FROM player_manual_action_cooldowns")
            .execute(&world.pool)
            .await
            .unwrap();
        // A running speed event shortens this cast's cooldown from 10.0 to 9.1 seconds.
        sqlx::query(
            "INSERT INTO events (name, scope, family, value_bp, stack_group, duration_secs, \
                state, ends_at, created_by) \
             VALUES ('Speed', 'GLOBAL', 'ACTION_SPEED', 1000, $1, 3600, 'ACTIVE', \
                now() + interval '1 hour', 1)",
        )
        .bind(bait)
        .execute(&world.pool)
        .await
        .unwrap();
        let cast = world.slash(user, "fish", json!([])).await.content;
        assert!(cast.contains(&format!("out of {bait} Bait")), "{cast}");
        assert!(cast.contains("Next cast in 9.1s"), "{cast}");
        sqlx::query("UPDATE events SET state = 'ENDED', ends_at = NULL")
            .execute(&world.pool)
            .await
            .unwrap();
        let status = world.slash(user, "bait", json!([])).await.content;
        assert!(status.contains(&line("off", 0)), "{status}");
    }
    let wrong = world.say(player(1), "g bait worms").await;
    assert!(wrong.contains("Unknown bait"), "{wrong}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caught_fish_moves_to_the_aquarium_and_shows_in_the_pokedex() {
    let Some(world) = World::start("aquarium").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    let empty = world.say(user, "g dex").await;
    assert!(empty.contains("0/22 species"), "{empty}");
    let fish = uuid::Uuid::now_v7();
    sqlx::query(
        "WITH o AS (INSERT INTO operations (id, player_id, external_request_key, kind, state, \
                policy_version, request_hash, rng_root) \
             SELECT gen_random_uuid(), id, 'e2e-fish', 'MANUAL_FISHING_CAST', 'COMMITTED', 1, \
                    decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex') \
               FROM players RETURNING id, player_id) \
         INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
                created_by_operation_id, location, catch_weight_grams) \
         SELECT $1, 'fishing.fish.giant_grouper', 1, player_id, id, 'CATCH_BAG', 1500 FROM o",
    )
    .bind(fish)
    .execute(&world.pool)
    .await
    .unwrap();
    let options = json!([
        {"name": "move", "type": 3, "value": "store"},
        {"name": "fish", "type": 3, "value": fish.to_string()},
    ]);
    let stored = world.slash(user, "aquarium", options).await.content;
    assert!(
        stored.contains("Giant Grouper is now in the Aquarium"),
        "{stored}"
    );
    let view = world.say(user, "g aq").await;
    assert!(
        view.contains("1/20 fish") && view.contains("1.500 kg"),
        "{view}"
    );
    let dex = world.say(user, "g dex").await;
    assert!(dex.contains("1/22 species"), "{dex}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_forge_builds_a_nether_portal_after_a_preview() {
    let Some(world) = World::start("portal").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    let locked = world.say(user, "g mine nether fringe").await;
    assert!(locked.contains("/forge portal"), "{locked}");
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, \
         quantity) SELECT id, 'resource.obsidian', 1, 'ITEM_BAG', 10 FROM players",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let preview = world.dm(user, "g forge portal").await;
    assert!(preview.contains("10 Obsidian"), "{preview}");
    let built = world.dm(user, "g forge portal confirm").await;
    assert!(built.contains("open"), "{built}");
    let mined = world.say(user, "g mine nether fringe").await;
    assert!(!mined.contains("/forge portal"), "{mined}");
}
#[tokio::test(flavor = "multi_thread")]
async fn a_public_profile_never_shows_money() {
    let Some(world) = World::start("profile").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    sqlx::query("UPDATE player_balances SET wallet = 918273")
        .execute(&world.pool)
        .await
        .unwrap();
    let profile = world.slash(user, "profile", json!([])).await;
    assert!(!profile.ephemeral);
    assert!(profile.content.contains("Rebirth 0"), "{}", profile.content);
    assert!(!profile.content.contains("918273"), "{}", profile.content);
}

#[tokio::test(flavor = "multi_thread")]
async fn public_answers_do_not_show_what_somebody_owns() {
    let Some(world) = World::start("quiet").await else {
        return;
    };
    let (payer, friend) = (player(1), player(2));
    register(&world, &[payer, friend]).await;
    sqlx::query("UPDATE player_balances SET wallet = 918273")
        .execute(&world.pool)
        .await
        .unwrap();
    let bought = world.say(payer, "g buy coal 1").await;
    let paid = world.say(payer, &format!("g pay <@{friend}> 100")).await;
    for answer in [&bought, &paid] {
        assert!(!answer.contains("Wallet"), "{answer}");
    }
    let typed = world.say(payer, "g case").await;
    assert!(typed.contains("private details"), "{typed}");
    let own = world.dm(payer, "g case").await;
    assert!(!own.contains("private details"), "{own}");
    let loadout = world.slash(payer, "equipment", json!([])).await;
    assert!(loadout.ephemeral, "{}", loadout.content);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trip_that_cannot_leave_is_refused_before_the_question() {
    let Some(world) = World::start("trips").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    let refused = world.say(user, "g am start").await;
    assert!(refused.contains("not unlocked"), "{refused}");
    sqlx::query(
        "INSERT INTO automation_machines (player_id, machine, fuel_coal) SELECT id, 'MINER', 2 FROM players",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let status = world.slash(user, "autominer", json!([])).await;
    assert!(
        status.content.contains("No trip is out"),
        "{}",
        status.content
    );
    let refused = world.press(user, &status, "Start").await;
    assert!(
        refused.content.contains("no tool installed"),
        "{}",
        refused.content
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_commands_is_refused_for_that_person_only() {
    let Some(world) = World::start("flood").await else {
        return;
    };
    let mut refused = 0;
    for _ in 0..15 {
        let reply = world.slash(player(1), "help", json!([])).await;
        if reply.content.starts_with("Slow down") {
            assert!(reply.ephemeral);
            refused += 1;
        }
    }
    assert!(refused > 0, "fifteen commands at once were all answered");
    let other = world.slash(player(2), "help", json!([])).await;
    assert!(!other.content.starts_with("Slow down"));
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_levels_a_player_up_except_where_a_channel_is_blocked() {
    let Some(world) = World::start("chatxp").await else {
        return;
    };
    let (blocked, open) = (player(1), player(2));
    register(&world, &[blocked, open]).await;
    // One award from Level 2.
    sqlx::query("UPDATE player_progression SET account_xp = $1")
        .bind(graphite_progression::account_total_xp_for_level(2).unwrap() - 1)
        .execute(&world.pool)
        .await
        .unwrap();
    let state = |state: &str| json!([{"name": "state", "type": 3, "value": state}]);
    let off = world.slash(blocked, "chatxp", state("off")).await.content;
    assert!(off.contains("no longer earn"), "{off}");
    world.type_in(CHANNEL, blocked, "good morning everyone");
    let level = world
        .say_in(CHANNEL + 1, open, "good morning everyone")
        .await;
    assert!(level.starts_with("Level 2!"), "{level}");
    let awards: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_xp_state")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(awards, 1, "the blocked channel paid");
    let on = world.slash(blocked, "chatxp", state("on")).await.content;
    assert!(on.contains("earn Account XP again"), "{on}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_up_is_announced_unless_the_player_or_the_server_wants_it_quiet() {
    let Some(world) = World::start("levels").await else {
        return;
    };
    let (open, shy, muted) = (player(1), player(2), player(3));
    register(&world, &[open, shy, muted]).await;
    sqlx::query("UPDATE player_progression SET account_xp = $1")
        .bind(graphite_progression::account_total_xp_for_level(2).unwrap() - 1)
        .execute(&world.pool)
        .await
        .unwrap();
    let mined = world.slash(open, "mine", json!([])).await;
    assert!(mined.content.contains("Level 2! +"), "{}", mined.content);
    assert!(!mined.ephemeral);

    let quiet = json!([{"name": "level_messages", "type": 3, "value": "private"}]);
    let saved = world.slash(shy, "settings", quiet).await.content;
    assert!(saved.contains("/notifications"), "{saved}");
    let mined = world.slash(shy, "mine", json!([])).await.content;
    assert!(!mined.contains("Level 2!"), "{mined}");
    let inbox = world.slash(shy, "notifications", json!([])).await.content;
    assert!(inbox.contains("Level 2! +"), "{inbox}");

    sqlx::query(
        "INSERT INTO guild_settings (guild_id, level_messages, changed_by) VALUES ($1, FALSE, 1) \
         ON CONFLICT (guild_id) DO UPDATE SET level_messages = FALSE",
    )
    .bind(i64::try_from(support::GUILD).unwrap())
    .execute(&world.pool)
    .await
    .unwrap();
    let mined = world.slash(muted, "mine", json!([])).await.content;
    assert!(!mined.contains("Level 2!"), "{mined}");
    let inbox = world.slash(muted, "notifications", json!([])).await.content;
    assert!(inbox.contains("Level 2! +"), "{inbox}");
}

#[tokio::test(flavor = "multi_thread")]
async fn storage_is_bought_and_a_discarded_item_comes_back() {
    let Some(world) = World::start("storage").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    sqlx::query("UPDATE player_balances SET wallet = 21000")
        .execute(&world.pool)
        .await
        .unwrap();
    let quote = world.slash(user, "storage", json!([])).await.content;
    assert!(quote.contains("36 slots → 42 slots for 20000"), "{quote}");
    let buy = json!([
        {"name": "upgrade", "type": 3, "value": "itembag"},
        {"name": "confirm", "type": 4, "value": 20000}
    ]);
    let bought = world.slash(user, "storage", buy).await.content;
    assert!(bought.contains("Wallet: 1000 Money"), "{bought}");
    world.say(user, "g buy coal 3").await;
    let gone = world.dm(user, "g discard coal 2").await;
    assert!(gone.contains("Coal ×2"), "{gone}");
    let number = gone.split("restore:").nth(1).unwrap();
    let number = number.split('`').next().unwrap();
    let back = world.dm(user, &format!("g trash {number}")).await;
    assert!(back.starts_with("Restored Coal ×2"), "{back}");
}

#[tokio::test(flavor = "multi_thread")]
async fn money_above_the_wallet_limit_goes_to_the_bank() {
    let Some(world) = World::start("walletcap").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    // Money that arrived while the player was away.
    sqlx::query("UPDATE player_balances SET wallet = 400000")
        .execute(&world.pool)
        .await
        .unwrap();
    let balance = world.slash(user, "balance", json!([])).await.content;
    assert!(balance.contains("Wallet: 250000 Money"), "{balance}");
    assert!(balance.contains("Bank: 150000 Money"), "{balance}");
    // A withdrawal that would not fit is refused before any fee.
    let refused = world.dm(user, "g bank withdraw 100000").await;
    assert!(refused.contains("holds at most 250000"), "{refused}");
    let upgrade = world.dm(user, "g storage wallet 30000").await;
    assert!(upgrade.starts_with("Upgraded."), "{upgrade}");
    let withdrawn = world.dm(user, "g bank withdraw 100000").await;
    assert!(withdrawn.starts_with("Withdrew 100000"), "{withdrawn}");
    // A sale that overflows says so.
    sqlx::query("UPDATE player_balances SET wallet = 549999")
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, \
         quantity) SELECT id, 'resource.coal', 1, 'ITEM_BAG', 10 FROM players",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let sold = world.dm(user, "g sell coal 10").await;
    assert!(sold.contains("went to your Bank"), "{sold}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lottery_announces_its_draw_where_tickets_were_bought() {
    let Some(world) = World::start("lottery").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    sqlx::query("UPDATE player_balances SET wallet = 30000")
        .execute(&world.pool)
        .await
        .unwrap();
    let empty = world.slash(user, "lottery", json!([])).await;
    assert!(empty.ephemeral && empty.content.contains("No round is open"));
    let mark = world.mark();
    let bought = world.say(user, "g lot 2").await;
    assert!(bought.contains("ticket #1 and #2"), "{bought}");
    let limit = world.say(user, "g lottery 1").await;
    assert!(limit.contains("at most two"), "{limit}");
    sqlx::query("UPDATE lottery_rounds SET closes_at = now()")
        .execute(&world.pool)
        .await
        .unwrap();
    let drawn = world
        .wait_for(mark, "the Lottery draw", |post| {
            post.content.contains(" wins ")
        })
        .await;
    assert_eq!(drawn.channel, CHANNEL);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shop_lists_and_sells_books_that_can_be_applied_and_removed() {
    let Some(world) = World::start("books").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    let list = world.slash(user, "buy", json!([])).await;
    assert!(list.ephemeral && list.content.chars().count() < 2_000);
    assert!(
        list.content.contains("Blank Enchant Book 50000") && list.content.contains("efficiency"),
        "{}",
        list.content
    );
    sqlx::query("UPDATE player_balances SET wallet = 200000")
        .execute(&world.pool)
        .await
        .unwrap();
    let bought = world.dm(user, "g buy lure ii").await;
    let book = bought.split("Book id `").nth(1).unwrap();
    let book = book.split('`').next().unwrap();
    let bag = world.dm(user, "g itembag").await;
    assert!(bag.contains(book), "{bag}");
    let nothing = world
        .dm(user, &format!("g enchant remove {book} lure"))
        .await;
    assert!(nothing.contains("no such enchant"), "{nothing}");
    // Every page that lists gear tells what has been done to it.
    let rod: String = sqlx::query_scalar(
        "WITH rod AS (INSERT INTO item_instances (id, definition_key, definition_version, \
            owner_player_id, created_by_operation_id, location, current_durability, max_durability) \
         SELECT gen_random_uuid(), d.key, d.version, p.id, \
                (SELECT id FROM operations o WHERE o.player_id = p.id LIMIT 1), 'TOOL_LOCKER', x.m, x.m \
           FROM players p, item_definition_versions d CROSS JOIN LATERAL \
                (SELECT (d.data->>'ordinary_durability')::BIGINT AS m) x \
          WHERE d.key = 'equipment.rod.iron' RETURNING id) \
         INSERT INTO item_instance_equipment_structural_state (item_instance_id, \
            creation_roll_numerator, creation_roll_denominator, upgrade_level) \
         SELECT id, 3, 4, 7 FROM rod RETURNING item_instance_id::TEXT",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let applied = world.dm(user, &format!("g enchant {book} {rod}")).await;
    assert!(applied.starts_with("Applied Lure 2"), "{applied}");
    // Stay under the rate limit.
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    let page = world.dm(user, &format!("g item {rod}")).await;
    assert!(
        page.contains("Upgrade: +7 | Stat roll: 75.00% | SoulBound: false")
            && page.contains("Enchant slots: 1/4 normal, 0/3 special")
            && page.contains("Enchants: Lure 2"),
        "{page}"
    );
    let locker = world.dm(user, "g locker").await;
    assert!(locker.contains(" — +7 — 1 enchant(s)"), "{locker}");
    world.dm(user, &format!("g equip {rod}")).await;
    let worn = world.dm(user, "g equipment").await;
    assert!(worn.contains(" — +7 — 1 enchant(s)"), "{worn}");
    let alloy = world.dm(user, "g forge alloy bronze").await;
    assert!(alloy.starts_with("That did not work"), "{alloy}");
    let open = world.dm(user, "g open sunken cache").await;
    assert!(open.starts_with("That did not work"), "{open}");
}

#[tokio::test(flavor = "multi_thread")]
async fn vietnamese_chat_does_not_stop_the_bot_and_a_server_can_set_a_prefix() {
    let Some(world) = World::start("guildconfig").await else {
        return;
    };
    let user = player(1);
    register(&world, &[user]).await;
    // Byte 1 of this message is inside its first letter; it used to crash the handler.
    world.type_in(CHANNEL, user, "đi chơi không");
    let set = json!([{"name": "prefix", "type": 3, "value": "đ!"}]);
    let reply = world.slash(user, "config", set).await;
    assert!(reply.content.contains("đ!"), "{}", reply.content);
    let level = world.say(user, "đ!level").await;
    assert!(level.contains("Level 1"), "{level}");

    let elsewhere = CHANNEL + 1;
    let games = json!([{"name": "games", "type": 3, "value": "allow"}]);
    world.slash(user, "config", games).await;
    let refused = world.say_in(elsewhere, user, "g wordle").await;
    assert!(refused.contains("plays Minigames in"), "{refused}");
    let started = world.say(user, "g wordle").await;
    assert!(!started.contains("plays Minigames in"), "{started}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_people_form_a_party_and_an_account_is_deleted_only_when_confirmed() {
    let Some(world) = World::start("coopdel").await else {
        return;
    };
    let (one, two) = (player(1), player(2));
    register(&world, &[one, two]).await;
    let action = |value: &str| json!([{"name": "action", "type": 3, "value": value}]);
    let created = world
        .slash(
            one,
            "quest",
            json!([
                {"name": "action", "type": 3, "value": "coop create"},
                {"name": "slot", "type": 4, "value": 1}
            ]),
        )
        .await
        .content;
    let code = created.split('`').nth(1).unwrap_or_default().to_owned();
    assert_eq!(code.len(), 8, "{created}");
    let joined = world.say(two, &format!("g quest coop join {code}")).await;
    assert!(joined.contains("(2/4)"), "{}", joined);
    let started = world
        .slash(one, "quest", action("coop start"))
        .await
        .content;
    assert!(started.contains("2 people"), "{started}");
    let board = world.slash(two, "quest", action("coop")).await.content;
    assert!(board.contains(&code) && board.contains("0/"), "{board}");
    for view in ["world", "server"] {
        let text = world.slash(two, "quest", action(view)).await.content;
        assert!(text.contains("weekly") || text.contains("week"), "{text}");
    }

    let option = |value: &str| json!([{"name": "delete_account", "type": 3, "value": value}]);
    let explained = world
        .slash(one, "settings", option("explain"))
        .await
        .content;
    assert!(explained.contains("14 days"), "{explained}");
    let balance = world.slash(one, "balance", json!([])).await.content;
    assert!(balance.contains("Wallet"), "{balance}");
    let deleted = world
        .slash(one, "settings", option("confirm"))
        .await
        .content;
    assert!(deleted.contains("account is deleted"), "{deleted}");
    let after = world.slash(one, "balance", json!([])).await.content;
    assert!(!after.contains("Wallet"), "{after}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_previewed_price_is_paid_once_with_a_button_by_its_owner() {
    let Some(world) = World::start("buttons").await else {
        return;
    };
    register(&world, &[player(0), player(1)]).await;
    sqlx::query("UPDATE player_balances SET wallet = 200000")
        .execute(&world.pool)
        .await
        .unwrap();
    let preview = world.slash(player(0), "storage", json!([])).await;
    assert!(preview.embeds[0]["description"].is_string(), "{preview:#?}");

    let other = world.press(player(1), &preview, "Item Bag").await;
    assert_eq!(other.content, "That button belongs to someone else.");
    let bought = world.press(player(0), &preview, "Item Bag").await;
    assert!(
        bought.content.starts_with("Upgraded."),
        "{}",
        bought.content
    );
    let again = world.press(player(0), &preview, "Item Bag").await;
    assert!(again.content.contains("used up"), "{}", again.content);
}

#[tokio::test(flavor = "multi_thread")]
async fn minigame_modes_can_be_chosen_and_leave_a_record() {
    let Some(world) = World::start("modes").await else {
        return;
    };
    let (player, other) = (player(0), player(1));
    register(&world, &[player, other]).await;
    let algebra = world.say(player, "g mg math algebra").await;
    assert!(algebra.contains("x = ?"), "{algebra}");
    let none = world.say(player, "g mg records").await;
    assert!(none.contains("No finished rewarded games yet"), "{none}");
    sqlx::query("UPDATE minigame_math_runs SET deadline = clock_timestamp() - interval '1 second'")
        .execute(&world.pool)
        .await
        .unwrap();
    let over = world.say(player, "g mg 1").await;
    assert!(over.contains("Run over"), "{over}");
    let records = world.say(player, "g mg records").await;
    assert!(
        records.contains("Math Rush algebra: won 0 of 1, best 0 correct"),
        "{records}"
    );
    let hangman = world.say(other, "g mg hangman easy").await;
    assert!(
        hangman.contains("Category: ") && hangman.contains("+---+"),
        "{hangman}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_lives_in_its_own_thread_until_the_match_is_over() {
    let Some(world) = World::start("rooms").await else {
        return;
    };
    let (owner, friend) = (player(0), player(1));
    let mark = world.mark();
    let input = json!([{"name": "input", "type": 3, "value": "bomb create"}]);
    let opened = world.slash(owner, "minigame", input).await;
    assert!(
        opened.content.contains("opened a Bomb Party room"),
        "{opened:#?}"
    );
    let lobby = world
        .wait_for(mark, "the lobby", |post| {
            post.content.contains("lobby open")
        })
        .await;
    let thread = lobby.channel;
    assert_ne!(thread, CHANNEL);
    let made = world
        .calls()
        .into_iter()
        .find(|call| call.path.ends_with("/threads"))
        .unwrap();
    // A private thread that members cannot open to others.
    assert_eq!(made.body["type"], 12);
    assert_eq!(made.body["invitable"], false);

    let joined = world.press(friend, &opened, "Join").await;
    assert!(joined.ephemeral && joined.content.contains(&thread.to_string()));
    world
        .wait_for(mark, "the news in the thread", |post| {
            post.channel == thread && post.content.contains("Joined (2 players)")
        })
        .await;
    let member = format!("/thread-members/{friend}");
    assert!(
        world
            .calls()
            .iter()
            .any(|call| call.path.ends_with(&member))
    );

    let early = world.press(owner, &lobby, "Start").await;
    assert!(early.content.contains("waiting for"), "{early:#?}");
    let ready = world.press(friend, &lobby, "Ready").await;
    assert!(ready.content.contains("(2/2)"), "{ready:#?}");
    let started = world.press(owner, &lobby, "Start").await;
    assert!(
        started.content.contains("Bomb Party starts"),
        "{started:#?}"
    );
    // Typed in the channel, the command still finds the room.
    let left = world.say(friend, "g mg bomb leave").await;
    assert!(left.contains(&thread.to_string()), "{left}");
    sqlx::query("UPDATE minigame_matches SET ended_at = ended_at - interval '6 minutes'")
        .execute(&world.pool)
        .await
        .unwrap();
    let closed = format!("/channels/{thread}");
    world
        .until("the thread closes", || {
            world.calls().iter().any(|call| {
                call.method == "PATCH"
                    && call.path.ends_with(&closed)
                    && call.body["archived"] == true
                    && call.body["locked"] == true
            })
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_to_a_typed_command_never_pings_anyone() {
    let Some(world) = World::start("pings").await else {
        return;
    };
    let mark = world.mark();
    world.say(player(0), "g help").await;
    let post = &world.posts_since(mark)[0];
    let parse = &post.allowed_mentions["parse"];
    assert!(parse.as_array().is_some_and(Vec::is_empty), "{post:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_and_a_server_can_choose_vietnamese() {
    let Some(world) = World::start("language").await else {
        return;
    };
    // Nobody chose a language: English. The server chooses Vietnamese: everybody gets it.
    let english = world.slash(player(0), "balance", json!([])).await.content;
    let set = world
        .slash(
            OPERATOR,
            "config",
            json!([{"name": "language", "type": 3, "value": "vi"}]),
        )
        .await;
    assert!(set.content.contains("Ngôn ngữ: vi"), "{}", set.content);
    let vietnamese = world.slash(player(0), "balance", json!([])).await.content;
    assert_ne!(english, vietnamese);

    let names: Vec<String> = world
        .commands()
        .iter()
        .map(|command| command["name"].as_str().unwrap().to_owned())
        .collect();
    let localized = world
        .commands()
        .iter()
        .filter(|command| command["description_localizations"]["vi"].is_string())
        .count();
    assert!(
        localized * 10 >= names.len() * 9,
        "{localized} of {}",
        names.len()
    );

    // Every command answers in Vietnamese, apart from names the game keeps in English.
    let members: Vec<u64> = (1..=1 + names.len() as u64 / 8).map(player).collect();
    register(&world, &members).await;
    let mut leftovers = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let reply = world.slash(members[index / 8], name, json!([])).await;
        for line in reply.content.lines() {
            let line = line.to_ascii_lowercase();
            let english = [" your ", " you ", " is ", " are ", " with ", " no "];
            // Usage text quotes commands, and Trivia asks in the language of the game.
            if line.ends_with('?') {
                continue;
            }
            let prose: String = line.split('`').step_by(2).collect();
            if english
                .iter()
                .any(|word| format!(" {prose} ").contains(word))
            {
                leftovers.push(format!("/{name}: {line}"));
            }
        }
    }
    assert!(leftovers.is_empty(), "{leftovers:#?}");

    // A person's own choice wins over the server's.
    let own = world
        .slash(
            members[0],
            "settings",
            json!([{"name": "language", "type": 3, "value": "en"}]),
        )
        .await;
    assert!(own.content.starts_with("Saved."), "{}", own.content);
}

/// Ends the running phase now instead of waiting for its clock.
async fn end_phase(world: &World) {
    sqlx::query("UPDATE minigame_werewolf SET phase_deadline = clock_timestamp()")
        .execute(&world.pool)
        .await
        .unwrap();
}

async fn werewolf_room(world: &World) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT w.room FROM minigame_werewolf w JOIN minigame_matches m ON m.id = w.match_id \
          ORDER BY m.created_at DESC LIMIT 1",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

/// Ends phases until the game reaches `phase` (and, at night, the role being called).
async fn play_until(world: &World, phase: &str, role: Option<&str>) {
    let mark = world.mark();
    for _ in 0..200 {
        let room = werewolf_room(world).await;
        if room["phase"] == phase
            && role.is_none_or(|role| {
                world
                    .posts_since(mark)
                    .iter()
                    .rfind(|post| post.content.contains("hãy thức dậy"))
                    .is_some_and(|post| post.content.contains(role))
            })
        {
            return;
        }
        end_phase(world).await;
        tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    }
    panic!("the game never reached {phase}");
}

async fn open_table(world: &World, owner: u64) -> u64 {
    let opened = world
        .slash(
            owner,
            "minigame",
            json!([{"name": "input", "type": 3, "value": "werewolf create"}]),
        )
        .await;
    assert!(opened.content.contains("Đã mở bàn"), "{}", opened.content);
    channel_in(&opened.content)
}

/// The first channel a text links to.
fn channel_in(text: &str) -> u64 {
    let link = text.split("<#").nth(1).unwrap();
    link.split('>').next().unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_werewolf_table_mutes_narrates_pauses_and_cleans_up() {
    let Some(world) = World::start("werewolf").await else {
        return;
    };
    let players: Vec<u64> = (0..6).map(player).collect();
    register(&world, &players).await;
    let owner = players[0];
    let deleted = |channel: u64| {
        let path = format!("/channels/{channel}");
        world
            .calls()
            .iter()
            .any(|call| call.method == "DELETE" && call.path == path)
    };

    // Without a voice room the bot makes one, and removes it when the lobby is cancelled.
    let thread = open_table(&world, owner).await;
    let ping = world
        .wait_for(0, "the invitation", |post| {
            post.channel == thread && post.content.contains("hãy vào phòng thoại")
        })
        .await;
    let room = channel_in(&ping.content);
    world.click(owner, thread, "ww:leave", &[]).await;
    world
        .until("the empty room is removed", || deleted(room))
        .await;

    // The owner's own room is used when they sit in one, and it is never removed.
    let watcher = player(20);
    for user in players.iter().chain([&watcher]) {
        world.sit(*user, Some(VOICE));
    }
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let mark = world.mark();
    let thread = open_table(&world, owner).await;
    let board = world
        .wait_for(mark, "the lobby board", |post| {
            post.channel == thread && post.content.contains("Sẵn sàng")
        })
        .await;
    assert!(board.content.contains("người chơi văn minh"));
    assert!(board.components.to_string().contains("ww:start"));
    for user in &players[1..] {
        let joined = world.click(*user, thread, "ww:join", &[]).await;
        assert!(joined.content.contains("đã vào bàn"), "{}", joined.content);
    }
    let early = world.click(owner, thread, "ww:start", &[]).await;
    assert!(early.content.contains("chưa sẵn sàng"), "{}", early.content);
    for user in &players {
        let ready = world.click(*user, thread, "ww:ready", &[]).await;
        assert!(ready.content.contains("đã sẵn sàng"), "{}", ready.content);
    }
    let started = world.click(owner, thread, "ww:start", &[]).await;
    assert!(started.content.contains("bắt đầu"), "{}", started.content);

    // Night: everybody is muted, spectators too, and text in the thread is removed.
    world
        .until("the night mute", || {
            players
                .iter()
                .chain([&watcher])
                .all(|user| world.is_muted(*user))
        })
        .await;
    let whisper = world.type_in(thread, players[1], "tôi là tiên tri");
    world
        .until("the night message is removed", || {
            let path = format!("/channels/{thread}/messages/{whisper}");
            world.calls().iter().any(|call| call.path == path)
        })
        .await;

    let wolves: Vec<u64> = {
        let room = werewolf_room(&world).await;
        let roles = room["game"]["roles"].as_array().unwrap().clone();
        let seats = room["players"].as_array().unwrap().clone();
        seats
            .iter()
            .zip(roles)
            .filter(|(_, role)| role == "Werewolf")
            .map(|(id, _)| id.as_u64().unwrap())
            .collect()
    };
    assert_eq!(wolves.len(), 2);
    let victim = *players.iter().find(|user| !wolves.contains(user)).unwrap();
    let role = world.click(wolves[0], thread, "ww:menu role", &[]).await;
    assert!(
        role.ephemeral && role.content.contains("Ma Sói"),
        "{}",
        role.content
    );

    // The Wolves get a channel nobody else can see, for their turn only.
    play_until(&world, "Night", Some("Ma Sói")).await;
    let secret = world
        .wait_for(mark, "the Wolf channel", |post| {
            post.components.to_string().contains("ww:menu night")
                && post.content.contains("bàn bạc")
        })
        .await
        .channel;
    let made = world
        .calls()
        .into_iter()
        .rfind(|call| call.path.ends_with("/channels") && call.body["name"] == "hang-soi")
        .unwrap();
    let access = made.body["permission_overwrites"].to_string();
    for user in &players {
        assert_eq!(access.contains(&user.to_string()), wolves.contains(user));
    }
    let refused = world.click(victim, thread, "ww:menu night", &[]).await;
    assert!(
        refused.content.contains("Chưa tới lượt"),
        "{}",
        refused.content
    );
    let seat = (1 + werewolf_room(&world).await["players"]
        .as_array()
        .unwrap()
        .iter()
        .position(|id| id.as_u64() == Some(victim))
        .unwrap())
    .to_string();
    let menu = world.click(wolves[0], secret, "ww:menu night", &[]).await;
    assert!(menu.components.to_string().contains("ww:bite"));
    for wolf in &wolves {
        let bite = world.click(*wolf, secret, "ww:bite", &[&seat]).await;
        assert!(bite.content.contains("Đã ghi nhận"), "{}", bite.content);
    }

    // Day: the living may speak; the dead and the spectator stay muted.
    play_until(&world, "Discussion", None).await;
    assert!(
        deleted(secret),
        "the Wolf channel is gone after the Wolves' turn"
    );
    let living: Vec<u64> = players
        .iter()
        .copied()
        .filter(|user| *user != victim)
        .collect();
    world
        .until("the living are unmuted", || {
            living.iter().all(|user| !world.is_muted(*user))
        })
        .await;
    assert!(world.is_muted(victim) && world.is_muted(watcher));
    let said = world.type_in(thread, living[0], "tôi nghi ghế 2");

    // A moderator who lifts a mute is named; the muted person is not blamed.
    let moderator = player(30);
    let mark = world.mark();
    world.unmute_by(moderator, victim);
    let warning = world
        .wait_for(mark, "the warning", |post| {
            post.content.contains("bỏ tắt tiếng")
        })
        .await;
    assert!(warning.content.contains(&format!("<@{moderator}>")));
    assert!(!warning.content.contains(&format!("<@{victim}>")));
    assert!(world.is_muted(victim));

    // Without the narrator's voice the clock stops, and it goes on once the bot is back.
    world.voice_down(true);
    world
        .wait_for(mark, "the pause", |post| post.content.contains("Tạm dừng"))
        .await;
    let paused = world.click(living[0], thread, "ww:early", &[]).await;
    assert!(paused.content.contains("tạm dừng"), "{}", paused.content);
    world.voice_down(false);
    world
        .wait_for(mark, "the game goes on", |post| {
            post.content.contains("ván chơi tiếp tục")
        })
        .await;

    // At the next night the day's messages disappear, but not from the evidence.
    play_until(&world, "Night", None).await;
    world
        .until("the day messages are removed", || {
            world.calls().iter().any(|call| {
                call.path.contains("/messages/")
                    && (call.path.ends_with(&said.to_string())
                        || call.body.to_string().contains(&said.to_string()))
            })
        })
        .await;
    let kept: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM werewolf_day_messages WHERE message_id = $1 AND removed",
    )
    .bind(i64::try_from(said).unwrap())
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(kept, 1);

    // The Wolves leave, the Village wins, and nobody stays muted.
    for wolf in &wolves {
        world.click(*wolf, thread, "ww:leave", &[]).await;
    }
    world
        .wait_for(mark, "the result", |post| {
            post.content.contains("Dân làng thắng")
        })
        .await;
    world
        .until("everyone is unmuted", || {
            players
                .iter()
                .chain([&watcher])
                .all(|user| !world.is_muted(*user))
        })
        .await;
    let mut open = 1_i64;
    for _ in 0..40 {
        open = sqlx::query_scalar("SELECT COUNT(*) FROM werewolf_tables")
            .fetch_one(&world.pool)
            .await
            .unwrap();
        if open == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    assert_eq!(open, 0, "the table is closed");
    assert!(!deleted(VOICE), "a room the bot did not make stays");
}

/// PostgreSQL text cannot hold a NUL byte, so one typed by a person must not reach a query.
#[tokio::test(flavor = "multi_thread")]
async fn a_nul_character_is_ignored_and_not_an_internal_error() {
    let Some(world) = World::start("nul").await else {
        return;
    };
    let user = player(1);
    world.dm(user, "g register accept 1").await;
    let typed = world.say(user, "g market browse co\u{0}al").await;
    let option = json!([{"name": "name", "type": 3, "value": "Vete\u{0}ran"}]);
    let picked = world.slash(user, "title", option).await.content;
    for answer in [typed, picked] {
        assert!(!answer.contains("nternal error"), "{answer}");
    }
}

/// Items that were never bound are an ordinary refusal, not a fault of the bot.
#[tokio::test(flavor = "multi_thread")]
async fn unbinding_something_unbound_says_so() {
    let Some(world) = World::start("unbind").await else {
        return;
    };
    let (user, other) = (player(1), player(2));
    world.dm(user, "g register accept 1").await;
    world.dm(other, "g register accept 1").await;
    let gear = |who: u64| {
        let pool = world.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT i.id::TEXT FROM item_instances i JOIN players p \
                   ON p.id = i.owner_player_id WHERE p.discord_user_id = $1 LIMIT 1",
            )
            .bind(i64::try_from(who).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    for item in [gear(user).await, gear(other).await] {
        let answer = world.say(user, &format!("g unbind {item}")).await;
        assert_eq!(answer, "That item is not currently SoulBound.");
    }
}

/// The prompt of a rewarded run is a picture; text is there for whoever asks or cannot get files.
#[tokio::test(flavor = "multi_thread")]
async fn a_typing_prompt_is_a_picture_and_text_only_when_needed() {
    let Some(world) = World::start("typing").await else {
        return;
    };
    let prompt = |who: u64| {
        let pool = world.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT canonical FROM minigame_typing_runs r JOIN players p ON p.id = r.player_id \
                  WHERE p.discord_user_id = $1",
            )
            .bind(i64::try_from(who).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let people = [player(1), player(2), player(3), player(4)];
    for user in people {
        world.dm(user, "g register accept 1").await;
    }
    let plain = |post: &support::Post| post.content.replace('\u{200B}', "");

    let post = world.say_post(people[0], "g mg typing vi sprint").await;
    let text = prompt(people[0]).await;
    assert_eq!(post.pictures, 1, "{post:?}");
    assert!(
        !plain(&post).contains(&text),
        "the words are in the picture only"
    );
    let solved = world.say(people[0], &format!("g mg type {text}")).await;
    assert!(solved.starts_with("Perfect!"), "{solved}");

    let game = json!([{"name": "game", "type": 3, "value": "typing"}]);
    let post = world.slash(people[1], "minigame", game).await;
    assert_eq!(post.pictures, 1, "{post:?}");
    assert!(!plain(&post).contains(&prompt(people[1]).await));

    let post = world.say_post(people[2], "g mg typing text").await;
    assert_eq!(post.pictures, 0);
    assert!(plain(&post).contains(&prompt(people[2]).await));
    assert!(post.content.contains('\u{200B}'), "copies are spoiled");

    world.refuse_files(true);
    let post = world.say_post(people[3], "g mg typing").await;
    assert_eq!(post.pictures, 0);
    assert!(plain(&post).contains(&prompt(people[3]).await), "{post:?}");
}

/// Reading the word lists takes seconds in a slow build. The first round after a start must not do
/// that inside its transaction, where it keeps rows locked and a connection busy.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_round_after_a_start_does_not_keep_its_transaction_waiting() {
    let Some(world) = World::start("cold").await else {
        return;
    };
    let (owner, friend) = (player(1), player(2));
    register(&world, &[owner, friend]).await;
    sqlx::raw_sql(
        "DO $$ BEGIN EXECUTE format('ALTER DATABASE %I SET \
         idle_in_transaction_session_timeout = %L', current_database(), '1500ms'); END $$",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    world.restart().await;
    world.say(owner, "g mg bomb create here").await;
    let joined = world.say(friend, "g mg bomb join").await;
    assert!(joined.contains("Joined"), "{joined}");
    world.say(friend, "g mg room ready").await;
    world.say(owner, "g mg room ready").await;
    let started = world.say(owner, "g mg bomb start").await;
    assert!(started.contains("Bomb Party starts"), "{started}");
}

/// A database error names tables and connections. Players get a plain sentence instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_database_is_never_quoted_to_players() {
    let Some(world) = World::start("broken").await else {
        return;
    };
    const LINES: [&str; 62] = [
        "mine",
        "fish",
        "sell coal",
        "sell fish",
        "buy coal 1",
        "bait",
        "bait school",
        "pay <@{other}> 5",
        "market",
        "market history",
        "market list coal 1 10",
        "market buy 1",
        "market cancel 1",
        "trade",
        "trade start <@{other}>",
        "trade cancel",
        "clan",
        "clan create Test TST",
        "quest",
        "quest claim 1",
        "quest coop",
        "quest world",
        "leaderboard",
        "smelt",
        "smelt iron_ore 1 coal",
        "forge",
        "forge sword wood",
        "forge claim",
        "forge portal",
        "forge alloy bronze 1",
        "open crate",
        "repair claim",
        "discard coal 1",
        "trash",
        "trash 1",
        "storage",
        "storage itembag 1",
        "aquarium",
        "pokedex",
        "catchbag",
        "catchbag extract all",
        "itembag",
        "locker",
        "level",
        "stats",
        "profile",
        "activity",
        "achievements",
        "title",
        "balance",
        "bank",
        "bank deposit 5",
        "transactions",
        "lottery",
        "lottery buy",
        "autominer",
        "autofisher",
        "rebirth confirm",
        "minigame math start",
        "minigame wordle",
        "minigame trivia",
        "settings",
    ];
    // Each phase breaks another part, so that both the first and the later statements fail.
    let phases: [&[&str]; 3] = [
        &["operations"],
        &["item_stacks", "minigame_matches", "player_quests"],
        &["market_listings", "trade_sessions", "clan_members"],
    ];
    let users: Vec<u64> = (0..40).map(player).collect();
    register(&world, &users).await;
    let mut leaks = Vec::new();
    let mut failures = 0;
    for tables in phases {
        for table in tables {
            let rename = format!("ALTER TABLE IF EXISTS {table} RENAME TO broken_{table}");
            sqlx::raw_sql(sqlx::AssertSqlSafe(rename))
                .execute(&world.pool)
                .await
                .unwrap();
        }
        for (index, line) in LINES.iter().enumerate() {
            let other = users[(index + 1) % users.len()].to_string();
            let line = format!("g {}", line.replace("{other}", &other));
            let answer = world.say(users[index % users.len()], &line).await;
            failures +=
                usize::from(answer.contains("right now") || answer.contains("Internal error"));
            let lower = answer.to_lowercase();
            if ["database", "relation", "sql", "column", "broken_"]
                .iter()
                .any(|word| lower.contains(word))
            {
                leaks.push(format!("{line} -> {answer}"));
            }
        }
        for table in tables {
            let rename = format!("ALTER TABLE IF EXISTS broken_{table} RENAME TO {table}");
            sqlx::raw_sql(sqlx::AssertSqlSafe(rename))
                .execute(&world.pool)
                .await
                .unwrap();
        }
    }
    assert!(
        leaks.is_empty(),
        "{} leaks:\n{}",
        leaks.len(),
        leaks.join("\n")
    );
    assert!(
        failures > 60,
        "only {failures} commands met the broken database"
    );
}
