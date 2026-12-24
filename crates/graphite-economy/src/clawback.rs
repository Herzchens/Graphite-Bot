//! Taking back Money for an operator rollback (Spec §4.5): Wallet first, then Bank lots without a
//! fee; what is gone already becomes the caller's liability.

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::bank::{BankError, take_lots};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Clawback {
    pub wallet: i64,
    pub bank: i64,
    pub shortfall: i64,
}

/// Debits up to `amount` from the balances. The caller holds the player and balance locks, writes
/// the ledger postings and records the shortfall.
pub async fn claw_back_money(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    amount: i64,
) -> Result<Clawback, BankError> {
    let (wallet, bank): (i64, i64) =
        sqlx::query_as("SELECT wallet, bank FROM player_balances WHERE player_id = $1")
            .bind(player_id)
            .fetch_one(&mut **tx)
            .await?;
    let taken = split(wallet, bank, amount.max(0));
    if taken.bank > 0 {
        take_lots(tx, player_id, taken.bank).await?;
    }
    sqlx::query(
        "UPDATE player_balances SET wallet = wallet - $2, bank = bank - $3, updated_at = now() \
          WHERE player_id = $1",
    )
    .bind(player_id)
    .bind(taken.wallet)
    .bind(taken.bank)
    .execute(&mut **tx)
    .await?;
    Ok(taken)
}

fn split(wallet: i64, bank: i64, amount: i64) -> Clawback {
    let from_wallet = wallet.min(amount);
    let from_bank = bank.min(amount - from_wallet);
    Clawback {
        wallet: from_wallet,
        bank: from_bank,
        shortfall: amount - from_wallet - from_bank,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_wallet_then_the_bank_and_owes_the_rest() {
        let taken = |amount| {
            let part = split(100, 50, amount);
            (part.wallet, part.bank, part.shortfall)
        };
        assert_eq!(taken(80), (80, 0, 0));
        assert_eq!(taken(120), (100, 20, 0));
        assert_eq!(taken(200), (100, 50, 50));
    }
}
