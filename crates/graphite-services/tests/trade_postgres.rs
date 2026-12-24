use graphite_services::{
    ManualMiningError, MiningDepth, TradeAction, TradeError, TradeReceiptV1, UniqueTransferError,
    commit_manual_mining_request_v1, commit_shop_buy_request_v1, commit_trade_request_v1,
    expire_trades, load_trade,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn locked_escrow_settles_once_on_matching_confirmations_with_a_proportional_fee() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, alice_id) = trader(&store).await;
    let (bob, bob_id) = trader(&store).await;
    let (item, appraisal) = shop_item(&store).await;
    buy(&store, bob, &item, 10).await;
    let alice_wallet = wallet(&store, alice_id).await;
    let bob_wallet = wallet(&store, bob_id).await;

    act(
        &store,
        alice,
        TradeAction::Open {
            partner_discord_user_id: bob,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        act(
            &store,
            bob,
            TradeAction::Open {
                partner_discord_user_id: alice
            }
        )
        .await,
        Err(TradeError::AlreadyTrading)
    ));
    act(&store, alice, TradeAction::Money(1_000)).await.unwrap();
    let offered = act(&store, bob, offer_item(&item, 10)).await.unwrap();
    act(&store, alice, TradeAction::Lock).await.unwrap();
    assert_eq!(wallet(&store, alice_id).await, alice_wallet - 1_000);
    assert!(matches!(
        act(
            &store,
            alice,
            TradeAction::Confirm {
                revision: offered.revision
            }
        )
        .await,
        Err(TradeError::NotBothLocked)
    ));

    // A locked side cannot take its escrow into a death-risk expedition.
    assert!(matches!(
        commit_manual_mining_request_v1(
            store.pool().begin().await.unwrap(),
            alice,
            &key(),
            MiningDepth::ObsidianChasm,
        )
        .await,
        Err(ManualMiningError::LockedTradeEscrow)
    ));

    // An edit releases the lock and invalidates the old revision.
    let edited = act(&store, bob, offer_item(&item, 8)).await.unwrap();
    assert_eq!(edited.revision, offered.revision + 1);
    assert_eq!(wallet(&store, alice_id).await, alice_wallet);
    act(&store, alice, TradeAction::Lock).await.unwrap();
    act(&store, bob, TradeAction::Lock).await.unwrap();
    assert_eq!(held(&store, bob_id, &item).await, 2);
    assert!(matches!(
        act(
            &store,
            alice,
            TradeAction::Confirm {
                revision: offered.revision
            }
        )
        .await,
        Err(TradeError::StaleRevision { .. })
    ));
    let confirm = TradeAction::Confirm {
        revision: edited.revision,
    };
    assert!(!act(&store, alice, confirm.clone()).await.unwrap().committed);
    let final_key = key();
    let done = commit_trade_request_v1(
        store.pool().begin().await.unwrap(),
        bob,
        &final_key,
        &confirm,
    )
    .await
    .unwrap();
    assert!(done.committed);

    let value = appraisal * 8;
    let total = (value.max(1_000) * 250 + 9_999) / 10_000;
    let alice_fee = total * 1_000 / (1_000 + value);
    let bob_fee = total - alice_fee;
    // Shares are reported in player-id order; only their sum and the actor's own are fixed.
    let paid_alice = alice_wallet - 1_000 - wallet(&store, alice_id).await;
    let paid_bob = bob_wallet + 1_000 - wallet(&store, bob_id).await;
    assert_eq!(paid_alice + paid_bob, total);
    assert_eq!(paid_bob, done.fee);
    assert!((paid_alice - alice_fee).abs() <= 1 && (paid_bob - bob_fee).abs() <= 1);
    assert_eq!(held(&store, alice_id, &item).await, 8);
    assert_eq!(held(&store, bob_id, &item).await, 2);
    let replay = commit_trade_request_v1(
        store.pool().begin().await.unwrap(),
        bob,
        &final_key,
        &confirm,
    )
    .await
    .unwrap();
    assert_eq!(replay, done);
    assert_eq!(held(&store, alice_id, &item).await, 8);
    assert!(load_trade(store.pool(), alice).await.unwrap().is_none());
    let escrow: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM ledger_postings \
          WHERE account_kind = 'ESCROW' AND player_id = ANY($1)",
    )
    .bind(vec![alice_id, bob_id])
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(escrow, 0);
}

#[tokio::test]
async fn cancel_and_timeout_return_escrow() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, alice_id) = trader(&store).await;
    let (bob, bob_id) = trader(&store).await;
    let (item, _) = shop_item(&store).await;
    buy(&store, bob, &item, 5).await;
    let alice_wallet = wallet(&store, alice_id).await;

    for timeout in [false, true] {
        let opened = act(
            &store,
            alice,
            TradeAction::Open {
                partner_discord_user_id: bob,
            },
        )
        .await
        .unwrap();
        act(&store, alice, TradeAction::Money(500)).await.unwrap();
        act(&store, bob, offer_item(&item, 5)).await.unwrap();
        act(&store, alice, TradeAction::Lock).await.unwrap();
        act(&store, bob, TradeAction::Lock).await.unwrap();
        assert_eq!(held(&store, bob_id, &item).await, 0);
        if timeout {
            sqlx::query(
                "UPDATE trade_sessions SET expires_at = now() - interval '1 second' WHERE id = $1",
            )
            .bind(opened.session_id)
            .execute(store.pool())
            .await
            .unwrap();
            assert!(matches!(
                act(&store, alice, TradeAction::Money(1)).await,
                Err(TradeError::Expired)
            ));
            assert!(expire_trades(store.pool()).await.unwrap() >= 1);
        } else {
            assert!(
                act(&store, bob, TradeAction::Cancel)
                    .await
                    .unwrap()
                    .cancelled
            );
        }
        assert_eq!(wallet(&store, alice_id).await, alice_wallet);
        assert_eq!(held(&store, bob_id, &item).await, 5);
        assert!(load_trade(store.pool(), bob).await.unwrap().is_none());
    }
}

/// Every operation holds a key-share lock on its player. Returning escrow used to wait for it while
/// that operation waited for the trade: a deadlock.
#[tokio::test]
async fn returning_escrow_does_not_wait_for_another_operation_of_that_player() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, _) = trader(&store).await;
    let (bob, bob_id) = trader(&store).await;
    let (item, _) = shop_item(&store).await;
    buy(&store, bob, &item, 5).await;
    act(
        &store,
        alice,
        TradeAction::Open {
            partner_discord_user_id: bob,
        },
    )
    .await
    .unwrap();
    act(&store, bob, offer_item(&item, 5)).await.unwrap();
    act(&store, bob, TradeAction::Lock).await.unwrap();

    let mut other = store.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR KEY SHARE")
        .bind(bob_id)
        .execute(&mut *other)
        .await
        .unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *tx)
        .await
        .unwrap();
    commit_trade_request_v1(tx, alice, &key(), &TradeAction::Cancel)
        .await
        .unwrap();
    other.rollback().await.unwrap();
    assert_eq!(held(&store, bob_id, &item).await, 5);
}

#[tokio::test]
async fn fresh_accounts_cannot_offer_money() {
    let Some(store) = test_store().await else {
        return;
    };
    let (fresh, _) = register(&store).await;
    let (other, _) = register(&store).await;
    act(
        &store,
        fresh,
        TradeAction::Open {
            partner_discord_user_id: other,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        act(&store, fresh, TradeAction::Money(1)).await,
        Err(TradeError::FreshAccountGate)
    ));
}

fn offer_item(item: &str, quantity: i64) -> TradeAction {
    TradeAction::Item {
        item: item.to_owned(),
        quantity,
    }
}

async fn act(store: &PgStore, who: u64, action: TradeAction) -> Result<TradeReceiptV1, TradeError> {
    commit_trade_request_v1(store.pool().begin().await.unwrap(), who, &key(), &action).await
}

async fn trader(store: &PgStore) -> (u64, Uuid) {
    let (discord, player) = register(store).await;
    for statement in [
        "UPDATE players SET created_at = now() - interval '5 days' WHERE id = $1",
        "UPDATE player_progression SET account_xp = 20000 WHERE player_id = $1",
        "UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1",
    ] {
        sqlx::query(statement)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    (discord, player)
}

async fn shop_item(store: &PgStore) -> (String, i64) {
    sqlx::query_as(
        "SELECT p.content_key, p.canonical_appraisal FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
           JOIN item_definition_versions d ON d.key = p.content_key AND d.version = 1 AND d.stackable \
          WHERE p.normal_shop_allowed AND p.shop_stock_policy = 'WIDE_OR_PER_USER' \
            AND p.canonical_appraisal > 0 ORDER BY p.canonical_appraisal, p.content_key LIMIT 1",
    )
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn buy(store: &PgStore, who: u64, item: &str, quantity: i64) {
    commit_shop_buy_request_v1(
        store.pool().begin().await.unwrap(),
        who,
        &key(),
        item,
        quantity,
    )
    .await
    .unwrap();
}

async fn held(store: &PgStore, player: Uuid, item: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

fn key() -> String {
    format!("test:trade:{}", Uuid::now_v7())
}
async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn register(store: &PgStore) -> (u64, Uuid) {
    let version = match store.current_tos().await.unwrap() {
        Some(current) => current.version,
        None => {
            // Parallel tests may bootstrap the same ToS row; accept losing that race.
            let _ = store
                .ensure_tos_document(&TosDocument {
                    version: 1,
                    document_url: "https://example.invalid/tos/v1".to_owned(),
                    document_sha256: [9; 32],
                })
                .await;
            store
                .current_tos()
                .await
                .unwrap()
                .expect("ToS bootstrapped")
                .version
        }
    };
    let uuid = Uuid::now_v7();
    let raw = u64::from_be_bytes(uuid.as_bytes()[8..16].try_into().unwrap());
    let discord = (raw % 8_000_000_000_000_000_000_u64).max(1);
    store
        .register_player(
            discord,
            version,
            &[7_u8; 32],
            &format!("test:register:{uuid}"),
        )
        .await
        .unwrap();
    let player = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
        .bind(i64::try_from(discord).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    (discord, player)
}
async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    Some(store)
}

#[tokio::test]
async fn equipment_changes_hands_only_as_described() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, alice_id) = trader(&store).await;
    let (bob, bob_id) = trader(&store).await;
    let item = sword(&store, alice_id).await;
    let open = TradeAction::Open {
        partner_discord_user_id: bob,
    };
    let offer = || offer_item(&item.to_string(), 1);

    act(&store, alice, open.clone()).await.unwrap();
    assert!(matches!(
        act(&store, alice, offer_item(&item.to_string(), 2)).await,
        Err(TradeError::OneAtATime)
    ));
    assert!(matches!(
        act(&store, bob, offer()).await,
        Err(TradeError::Unique(UniqueTransferError::NotInLocker))
    ));
    act(&store, alice, offer()).await.unwrap();
    // Stripping the sword after offering it must not slip past the partner.
    sqlx::query("UPDATE item_instances SET current_durability = 1 WHERE id = $1")
        .bind(item)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(matches!(
        act(&store, alice, TradeAction::Lock).await,
        Err(TradeError::OfferedItemChanged(_))
    ));
    act(&store, alice, offer()).await.unwrap();
    act(&store, alice, TradeAction::Lock).await.unwrap();
    assert_eq!(
        place(&store, item).await,
        (alice_id, "TRADE_ESCROW".to_owned())
    );
    act(&store, alice, TradeAction::Cancel).await.unwrap();
    assert_eq!(
        place(&store, item).await,
        (alice_id, "TOOL_LOCKER".to_owned())
    );

    act(&store, alice, open).await.unwrap();
    act(&store, alice, offer()).await.unwrap();
    let edited = act(&store, bob, TradeAction::Money(1_000)).await.unwrap();
    let view = load_trade(store.pool(), bob).await.unwrap().unwrap();
    assert_eq!(
        view.sides[0].items,
        [(
            "equipment.sword.iron +3, roll 50.0%, SHARPNESS 5, 1/100".to_owned(),
            1
        )]
    );
    act(&store, alice, TradeAction::Lock).await.unwrap();
    act(&store, bob, TradeAction::Lock).await.unwrap();
    let confirm = TradeAction::Confirm {
        revision: edited.revision,
    };
    act(&store, alice, confirm.clone()).await.unwrap();
    let settled = act(&store, bob, confirm).await.unwrap();
    assert!(settled.committed);
    assert_eq!(
        place(&store, item).await,
        (bob_id, "TOOL_LOCKER".to_owned())
    );
}

/// A +3 iron Sword with Sharpness V in the Tool Locker.
async fn sword(store: &PgStore, player: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    for statement in [
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, 'equipment.sword.iron', 1, $2, (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), \
                'TOOL_LOCKER', 80, 100",
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, creation_roll_numerator, \
         creation_roll_denominator, upgrade_level, normal_enchant_slot_capacity, special_enchant_slot_capacity) \
         SELECT $1, 1, 2, 3, 4, 3 WHERE $2::UUID IS NOT NULL",
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         SELECT $1, 'SHARPNESS', 5 WHERE $2::UUID IS NOT NULL",
    ] {
        sqlx::query(statement)
            .bind(id)
            .bind(player)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    id
}

/// Owner and location.
async fn place(store: &PgStore, item: Uuid) -> (Uuid, String) {
    sqlx::query_as("SELECT owner_player_id, location FROM item_instances WHERE id = $1")
        .bind(item)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn enchant_books_come_back_from_a_cancelled_trade_and_change_hands_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, alice_id) = trader(&store).await;
    let (bob, bob_id) = trader(&store).await;
    let mut books = Vec::new();
    for level in [3_i16, 5] {
        let id = Uuid::now_v7();
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query(
            "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location) VALUES ($1, 'enchant.book.finished', 1, $2, \
             (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), 'ITEM_BAG')",
        )
        .bind(id)
        .bind(alice_id)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_instance_finished_enchant_books (item_instance_id, enchant_key, level) \
             VALUES ($1, 'SHARPNESS', $2)",
        )
        .bind(id)
        .bind(level)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        books.push(id);
    }
    for settle in [false, true] {
        let open = TradeAction::Open {
            partner_discord_user_id: bob,
        };
        act(&store, alice, open).await.unwrap();
        let mut revision = 0;
        for book in &books {
            let offered = act(&store, alice, offer_item(&book.to_string(), 1)).await;
            revision = offered.unwrap().revision;
        }
        act(&store, alice, TradeAction::Lock).await.unwrap();
        for book in &books {
            let held = (alice_id, "TRADE_ESCROW".to_owned());
            assert_eq!(place(&store, *book).await, held);
        }
        if !settle {
            act(&store, alice, TradeAction::Cancel).await.unwrap();
            for book in &books {
                let held = (alice_id, "ITEM_BAG".to_owned());
                assert_eq!(place(&store, *book).await, held);
            }
            continue;
        }
        act(&store, bob, TradeAction::Lock).await.unwrap();
        let confirm = TradeAction::Confirm { revision };
        act(&store, alice, confirm.clone()).await.unwrap();
        assert!(act(&store, bob, confirm).await.unwrap().committed);
        for book in &books {
            let held = (bob_id, "ITEM_BAG".to_owned());
            assert_eq!(place(&store, *book).await, held);
        }
    }
}
