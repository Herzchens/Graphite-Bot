use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

mod account_commands;
mod i18n;
mod names;
mod overload;
mod picture;
mod slash_options;
mod surface;
mod voice;
mod werewolf_host;

use account_commands::{CONFIG_USAGE, NPC_TEXT, game_input, render_notification};
use anyhow::{Context as _, Result, bail};
use graphite_core::{CommandId, GameCommand, IdentityFingerprint, parse_text_command};
use graphite_economy::{
    BANK_BONUS_PRINCIPAL_TRANCHE, BANK_MIN_WITHDRAWAL, BankError, BankInterestError,
    BankInterestService, BankService, WalletSpendError,
};
use graphite_items::{ItemError, ItemService, ItemView};
use graphite_services::{
    AdvancedForgeAction, AdvancedForgeStackRecipe, AutomationPurchase, ClanAction, ClanJoinMode,
    CoopAction, DowngradePrevention, EnchantCombineAction, EquipmentSlot, EquipmentTier,
    FishingArea, FishingBait, Machine, ManualFishingCastSummaryOutcomeV1,
    ManualFishingCastSummaryV1, MasterAction, OrdinarySoulBindUnbindPreflightError,
    ProtectionOrbTier, QuestBoard, RepairAction, SmeltAction, SmeltFuelKind,
    SoulBindUnbindLifecycleError, SoulBindUnbindService, TradeAction, UpgradeAttemptAction,
};
use graphite_services::{
    BombError, BombEvent, ChainLanguage, HangmanRoomEvent, ManualMiningReceiptV1, MathRoomEvent,
    MiningDepth, RaceEvent, RelayEvent, TruthsEvent, WordChainOutcome, WordChainRejection,
    WordleRoomEvent, commit_manual_mining_request_v1, commit_pay_request_v1,
    commit_supported_manual_fishing_cast_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use i18n::Lang;
use serenity::{
    all::{
        CommandDataOptionValue, CommandOptionType, Context, EventHandler, GatewayIntents, GuildId,
        Interaction, Message, Ready,
    },
    builder::{
        CreateAllowedMentions, CreateCommand, CreateCommandOption, CreateInteractionResponse,
        CreateInteractionResponseMessage,
    },
    client::ClientBuilder,
};
use surface::{Choice, Offers, Taken};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

const BANK_INTEREST_SCAN_INTERVAL: Duration = Duration::from_secs(300);
const BANK_INTEREST_BATCH_SIZE: u32 = 250;
const BANK_INTEREST_MAX_BATCHES_PER_TICK: u8 = 8;
const DISPLAY_ITEM_LIMIT: usize = 10;
const NO_ACCOUNT: &str = "No Graphite account exists yet. Use /register after reading /tos.";

struct App {
    boards: std::sync::Mutex<std::collections::HashMap<u64, (std::time::Instant, Arc<Places>)>>,
    boards_refresh: overload::Refresh,
    store: PgStore,
    bank: BankService,
    bank_interest: BankInterestService,
    items: ItemService,
    soulbind_unbind: SoulBindUnbindService,
    identity_hmac_key: Arc<Vec<u8>>,
    langs: Arc<LangCache>,
    /// Where the verification page runs; without one, everybody gets the text question.
    verify_url: Option<String>,
    offers: Arc<Offers>,
}

#[derive(Clone, Debug)]
enum BankRequest {
    Info,
    Deposit(i64),
    Withdraw(i64),
    Invalid,
}

#[derive(Clone, Debug)]
enum CommandPayload {
    None,
    Register {
        accept: bool,
        tos_version: Option<i32>,
    },
    Bank(BankRequest),
    ItemId(Option<Uuid>),
    /// `None` means the area text was not recognized.
    Fish(Option<FishingArea>),
    /// `None` shows the bait status; an unknown word is an error message.
    Bait(Result<Option<Vec<FishingBait>>, String>),
    /// Arguments in the text grammar; slash options are joined in their declared order.
    Words(String),
    /// `None` means the depth text was not recognized; empty text selects the Surface.
    Mine(Option<MiningDepth>),
    /// `None` fields mean the recipient or amount was missing or malformed.
    Pay {
        recipient: Option<u64>,
        amount: Option<i64>,
    },
    /// Empty `item` means the item text was missing; `quantity` `None` sells the whole stack.
    Sell {
        item: String,
        quantity: Option<i64>,
    },
    /// `quantity` `None` buys one.
    Buy {
        item: String,
        quantity: Option<i64>,
    },
    /// `None` means the quest arguments were malformed.
    Quests(Option<QuestRequest>),
    /// `Some(None)` views; `Some(Some(hidden))` changes visibility; `None` is malformed.
    Leaderboard(Option<LeaderboardRequest>),
    /// `None` means the market arguments were malformed.
    Market(Option<MarketRequest>),
    /// `None` means the trade arguments were malformed.
    Trade(Option<TradeRequest>),
    /// `None` means the automation arguments were malformed.
    Automation(Option<AutomationRequest>),
    /// `None` means the clan arguments were malformed.
    Clan(Option<ClanRequest>),
    /// `None` means the Minigame arguments were malformed.
    Minigame(Option<MinigameRequest>),
    /// `None` means the forge arguments were malformed.
    Forge(Option<ForgeRequest>),
    /// `None` means the repair arguments were malformed.
    Repair(Option<RepairAction>),
    /// `(book id, item id)`; `None` means the arguments were malformed.
    Enchant(Option<(uuid::Uuid, uuid::Uuid, i64)>),
    EnchantRemove(EnchantRemoval),
    Combine(Option<EnchantCombineAction>),
    Slot(Option<(uuid::Uuid, graphite_services::SlotOrbFamily, i64)>),
    /// `None` means the smelt arguments were malformed.
    Smelt(Option<SmeltAction>),
    /// `None` means the upgrade arguments were malformed.
    Upgrade(Option<UpgradeAttemptAction>),
    /// `(item id, confirmed Money cost)`; `None` means the arguments were malformed.
    Bind(Option<(uuid::Uuid, i64)>),
    /// `true` once the player typed `confirm`.
    Rebirth(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EnchantRemoval {
    item_id: uuid::Uuid,
    enchant: graphite_services::CanonicalEnchant,
    recover: bool,
    /// The exact previewed fee; 0 previews.
    confirm: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ForgeRequest {
    Claim,
    Alloy {
        name: &'static str,
        batches: i64,
    },
    /// The one-time Nether unlock; unconfirmed only shows what it costs.
    Portal {
        confirmed: bool,
    },
    Advanced(AdvancedForgeAction),
    /// `confirm` is the exact previewed Money cost; `None` previews.
    Craft {
        tier: EquipmentTier,
        slot: EquipmentSlot,
        confirm: Option<i64>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ClanRequest {
    Info,
    Act(ClanAction),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AutomationRequest {
    Status,
    /// Without an answer a new challenge is issued.
    /// Without a depth the machine's last target is used.
    Start {
        depth: Option<u8>,
        answer: Option<i32>,
    },
    Collect,
    /// Positive loads Coal, negative takes it back.
    Fuel(i64),
    /// `None` removes the installed tool.
    Tool(Option<uuid::Uuid>),
    /// `confirm` is the exact previewed AEXP price; `None` previews.
    Buy {
        purchase: AutomationPurchase,
        confirm: Option<i64>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TradeRequest {
    Status,
    Act(TradeAction),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum MarketRequest {
    /// `None` shows the caller's own listings.
    Browse(Option<String>),
    History,
    List {
        item: String,
        quantity: i64,
        unit_price: i64,
    },
    Buy {
        number: i64,
        quantity: i64,
    },
    Cancel(i64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum QuestRequest {
    View,
    Claim,
    /// Zero-based slot.
    Reroll(QuestBoard, u8),
    /// The co-op board, or one change to the caller's party.
    Coop(Option<CoopAction>),
    World,
    Server {
        claim: bool,
    },
}

struct CommandRequest {
    id: CommandId,
    payload: CommandPayload,
    discord_user_id: u64,
    external_request_key: String,
    guild_id: Option<u64>,
    channel_id: u64,
}

struct Reply {
    content: String,
    ephemeral: bool,
    /// Buttons for the next step, at most five.
    choices: Vec<Choice>,
    /// Buttons for everyone, such as joining a room.
    links: Vec<surface::Link>,
    picture: Option<Box<Picture>>,
}

/// A PNG shown under an answer, and the words that do its job where it cannot be sent.
struct Picture {
    png: Vec<u8>,
    instead: String,
}

/// The last guard against technical details in an answer: many errors carry the database error they
/// came from in their text. Operators find it in the log.
fn without_internals(content: String) -> String {
    const SIGNS: [&str; 8] = [
        "database error",
        "error returned from database",
        "error communicating with database",
        "pool timed out",
        "closed pool",
        "error occurred while decoding",
        "no rows returned by a query",
        "mismatched types",
    ];
    if SIGNS.iter().any(|sign| content.contains(sign)) {
        error!(%content, "an internal error reached an answer");
        return "Internal error; please try again in a moment.".to_owned();
    }
    content
}

impl Reply {
    fn private(content: impl Into<String>) -> Self {
        Self {
            content: without_internals(content.into()),
            ephemeral: true,
            choices: Vec::new(),
            links: Vec::new(),
            picture: None,
        }
    }

    fn public(content: impl Into<String>) -> Self {
        Self {
            content: without_internals(content.into()),
            ephemeral: false,
            choices: Vec::new(),
            links: Vec::new(),
            picture: None,
        }
    }

    fn choice(
        mut self,
        label: &'static str,
        style: serenity::all::ButtonStyle,
        payload: CommandPayload,
    ) -> Self {
        self.choices.push(Choice {
            label,
            style,
            payload,
        });
        self
    }

    /// A button that runs the previewed command for real.
    fn confirm(self, payload: CommandPayload) -> Self {
        self.choice("Confirm", serenity::all::ButtonStyle::Success, payload)
    }

    /// The same for something that cannot be undone.
    fn confirm_loss(self, payload: CommandPayload) -> Self {
        self.choice("Confirm", serenity::all::ButtonStyle::Danger, payload)
    }
}

/// Operator Discord IDs from `GRAPHITE_OPERATOR_IDS` (comma-separated); empty or unset means nobody
/// is an operator. Invalid entries are ignored so a typo can only remove access.
fn operator_ids() -> &'static std::collections::HashSet<u64> {
    static IDS: std::sync::OnceLock<std::collections::HashSet<u64>> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        env::var("GRAPHITE_OPERATOR_IDS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|part| part.trim().parse::<u64>().ok())
            .collect()
    })
}

/// Verdict-first lines (§76); details follow the verdict only for GUILTY, or for the operator view.
fn render_case(case: &graphite_services::EnforcementCase, operator_view: bool) -> String {
    let details = vec![
        format!("Case #{}", case.case_no),
        format!("Scope: {:?}", case.scope),
        format!(
            "Level: {:?}{}",
            case.level,
            if case.released { " (released)" } else { "" }
        ),
        format!("Reason: {}", case.reason),
        "Appeal: send me `g appeal <case number> <statement>` in a DM within 30 days of the verdict.".to_owned(),
    ];
    let mut lines = graphite_services::render_verdict_lines(case.verdict, &details);
    if operator_view && case.verdict != graphite_services::Verdict::Guilty {
        lines.extend(details);
    }
    lines.join("\n")
}

/// The text after the prefix when `content` is `g op ...` or `graphite op ...`.
fn operator_args(content: &str) -> Option<&str> {
    prefixed_args(content, "op")
}

/// The text after `g <word>` / `graphite <word>`.
fn prefixed_args<'a>(content: &'a str, word: &str) -> Option<&'a str> {
    let input = content.trim_start();
    for prefix in ["graphite", "g"] {
        let Some(rest) = input.get(prefix.len()..) else {
            continue;
        };
        if input[..prefix.len()].eq_ignore_ascii_case(prefix)
            && rest.starts_with(char::is_whitespace)
        {
            let rest = rest.trim_start();
            if let Some(tail) = rest
                .get(..word.len())
                .filter(|head| head.eq_ignore_ascii_case(word))
            {
                let tail = &rest[tail.len()..];
                if tail.is_empty() || tail.starts_with(char::is_whitespace) {
                    return Some(tail.trim());
                }
            }
        }
    }
    None
}

/// Kept within one Discord message.
fn render_rollback(outcome: &graphite_services::RollbackOutcome) -> String {
    use graphite_services::RollbackOutcome;
    let (heading, receipt) = match outcome {
        RollbackOutcome::Preview(receipt) => (
            format!(
                "Preview only. To perform it: `g op rollback {} confirm <reason>`.",
                receipt.source_operation_id
            ),
            receipt,
        ),
        RollbackOutcome::Done(receipt) => ("Rolled back.".to_owned(), receipt),
        RollbackOutcome::AlreadyDone(receipt) => (
            "That operation was already rolled back.".to_owned(),
            receipt,
        ),
    };
    let mut lines = vec![
        heading,
        format!("{} `{}`", receipt.source_kind, receipt.source_operation_id),
    ];
    for player in &receipt.players {
        lines.push(format!(
            "<@{}>: Wallet -{}, Bank -{}, owed {}, refunded {}, Activity EXP -{}",
            player.discord_user_id,
            player.wallet_taken,
            player.bank_taken,
            player.owed,
            player.refunded,
            player.activity_xp_taken
        ));
        for (label, list) in [
            ("Destroyed", &player.items_destroyed),
            ("Taken", &player.stacks_taken),
            ("Needs review", &player.needs_review),
        ] {
            if !list.is_empty() {
                lines.push(format!("{label}: {}", list.join(", ")));
            }
        }
        if let Some(case) = player.case_no {
            lines.push(format!("Case #{case}"));
        }
    }
    let text = lines.join("\n");
    match text.char_indices().nth(1_900) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

fn parse_user_id(token: &str) -> Option<u64> {
    token
        .trim_start_matches("<@")
        .trim_start_matches('!')
        .trim_end_matches('>')
        .parse()
        .ok()
}

impl App {
    /// A verdict-first reply when an unreleased freeze blocks `gate`; `None` lets the action run.
    async fn gate_reply(
        &self,
        user: u64,
        gate: graphite_services::EnforcementGate,
    ) -> Option<Reply> {
        match graphite_services::enforcement_blocking_case_v1(self.store.pool(), user, gate).await {
            Ok(None) if gate == graphite_services::EnforcementGate::Automation => {
                use graphite_services::VerificationNeed;
                match self.verification_need(user).await {
                    Ok(VerificationNeed::Nothing) => None,
                    Ok(VerificationNeed::Web) => Some(Reply::private(
                        "Verification needed before Automation can start. Send `g verify` and I will send you a private link to a short check in your browser.",
                    )),
                    Ok(VerificationNeed::Text) => Some(Reply::private(
                        "Verification needed before Automation can start. Send `g verify` for a short text question (no image, no time pressure beyond 5 minutes).",
                    )),
                    Err(_) => Some(Reply::private(
                        "Account checks are unavailable right now. Try again shortly.",
                    )),
                }
            }
            Ok(None) => None,
            Ok(Some(case)) => Some(Reply::private(format!(
                "{}\nSome actions are unavailable on this account while the case is open.",
                render_case(&case, false)
            ))),
            // Fail closed: if the check cannot run, do not let a possibly frozen account act.
            Err(_) => Some(Reply::private(
                "Account checks are unavailable right now. Try again shortly.",
            )),
        }
    }

    async fn verification_need(
        &self,
        user: u64,
    ) -> Result<graphite_services::VerificationNeed, graphite_services::VerificationError> {
        let page = self.verify_url.is_some();
        graphite_services::verification_needed_v1(self.store.pool(), user, page).await
    }

    /// The private message with the caller's link, or `None` when the text question is enough.
    async fn verify_link(&self, user: u64, lang: Lang) -> Option<Result<String, String>> {
        use graphite_services::{VerificationError, VerificationNeed};
        let failed = |error: VerificationError| match error {
            VerificationError::Database(error) => {
                error!(%error, "verification failed inside");
                "Verification is unavailable right now.".to_owned()
            }
            error => format!("Verification: {error}"),
        };
        let page = self.verify_url.as_ref()?;
        match self.verification_need(user).await {
            Ok(VerificationNeed::Web) => {}
            Ok(_) => return None,
            Err(error) => return Some(Err(failed(error))),
        }
        Some(
            graphite_services::verification_issue_web_v1(self.store.pool(), user)
                .await
                .map(|token| {
                    format!(
                        "Open this page to verify: <{page}/#{token}.{}>\nThe link is only for you, works once and expires in 5 minutes.",
                        lang.code()
                    )
                })
                .map_err(failed),
        )
    }

    /// `g verify` starts a challenge; `g verify <answer>` answers it. Never an accusation.
    async fn verify_command(&self, user: u64, args: &str) -> String {
        use graphite_services::{AnswerOutcome, VerificationError};
        let pool = self.store.pool();
        let answer = args.trim();
        if answer.is_empty() {
            return match graphite_services::verification_start_v1(pool, user).await {
                Ok(prompt) => prompt,
                Err(VerificationError::Database(error)) => {
                    error!(%error, "verification failed inside");
                    "Verification is unavailable right now.".to_owned()
                }
                Err(error) => format!("Verification: {error}"),
            };
        }
        match graphite_services::verification_answer_v1(pool, user, answer).await {
            Ok(AnswerOutcome::Passed) => "Verified for 24 hours. Thank you.".to_owned(),
            Ok(AnswerOutcome::Wrong { attempts_left }) => {
                format!("That is not it. {attempts_left} attempt(s) left.")
            }
            Ok(AnswerOutcome::Failed) => "No attempts left. This is not a finding about you; send `g verify` for a new question.".to_owned(),
            Ok(AnswerOutcome::Expired) => "That question expired. Send `g verify` for a new one.".to_owned(),
            Err(VerificationError::Database(error)) => {
error!(%error, "verification failed inside");
"Verification is unavailable right now.".to_owned()
}
            Err(error) => format!("Verification: {error}"),
        }
    }

    /// `g op detector list|stage <code> <stage>|findings <user>` (operators only).
    async fn operator_detector(&self, args: Vec<&str>) -> String {
        const USAGE: &str = "`g op detector list`, `detector stage <code> draft|shadow|measure|limited_enforcement|active` (one step forward, or back), `detector findings <user>`.";
        let pool = self.store.pool();
        let result: Result<String, graphite_services::DetectorError> = match args.first().copied() {
            Some("list") => graphite_services::detectors_list_v1(pool)
                .await
                .map(|rules| {
                    rules
                        .iter()
                        .map(|(code, stage, version)| format!("{code} v{version}: {stage:?}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }),
            Some("stage") => {
                let (Some(code), Some(stage)) = (
                    args.get(1).copied(),
                    args.get(2)
                        .copied()
                        .and_then(graphite_services::parse_stage),
                ) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::detector_set_stage_v1(pool, &code.to_ascii_uppercase(), stage)
                    .await
                    .map(|stage| format!("Now {stage:?}."))
            }
            Some("findings") => {
                let Some(user) = args.get(1).copied().and_then(parse_user_id) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::detector_findings_v1(pool, user)
                    .await
                    .map(|rows| {
                        if rows.is_empty() {
                            "No findings.".to_owned()
                        } else {
                            rows.iter()
                                .map(|(signal, explanation, stage)| {
                                    format!("[{stage}] {signal}: {explanation}")
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    })
            }
            _ => return format!("Usage: {USAGE}"),
        };
        result.unwrap_or_else(|error| format!("Detectors: {error}"))
    }

    /// `g op partner <guild id> <percent>`: a partner server's chat XP modifier (operators only).
    async fn operator_partner(&self, operator: u64, args: Vec<&str>) -> String {
        const USAGE: &str =
            "Usage: `g op partner <guild id> <percent>` (chat XP, 50 to 150; 100 is normal).";
        let [guild, percent] = args.as_slice() else {
            return USAGE.to_owned();
        };
        let (Ok(guild), Ok(percent)) = (
            guild.parse::<u64>(),
            percent.trim_end_matches('%').parse::<u32>(),
        ) else {
            return USAGE.to_owned();
        };
        match graphite_services::set_partner_xp_modifier_v1(
            self.store.pool(),
            operator,
            guild,
            percent,
        )
        .await
        {
            Ok((old, new)) => format!(
                "Chat XP in server {guild} is now {}% (was {}%).",
                new / 100,
                old / 100
            ),
            Err(error @ graphite_services::GuildSettingsError::InvalidModifier) => {
                format!("Partner: {error}.")
            }
            Err(error) => {
                warn!(%error, "could not set the partner modifier");
                "Partner settings are unavailable right now.".to_owned()
            }
        }
    }

    /// `g appeal <case> <statement>` (DM only; works while frozen).
    async fn appeal_command(&self, user: u64, args: &str) -> String {
        let mut parts = args.splitn(2, char::is_whitespace);
        let (Some(case_no), Some(statement)) = (
            parts
                .next()
                .and_then(|token| token.trim_start_matches('#').parse::<i64>().ok()),
            parts.next(),
        ) else {
            return "Usage: `g appeal <case number> <your statement>` (within 30 days of a guilty verdict).".to_owned();
        };
        match graphite_services::enforcement_appeal_v1(self.store.pool(), user, case_no, statement)
            .await
        {
            Ok(appeal) => format!(
                "Appeal #{} for case #{} sent. A human reviewer will decide it.",
                appeal.id, appeal.case_no
            ),
            Err(graphite_services::CaseError::Database(_)) => {
                "Appeals are unavailable right now.".to_owned()
            }
            Err(error) => format!("Appeal: {error}"),
        }
    }

    async fn operator_command(&self, operator: u64, args: &str) -> String {
        const USAGE: &str = "`g op case open <user> <automation|chat|economy|exploit|account> <reason>`, `case escalate <n> [signals=N] [objective] [association]`, `case verdict <n> guilty|not_guilty`, `case release <n>`, `case duration <n> 15m|1h|24h|1d|7d|30d|permanent`, `case show <user>`, `rollback <operation id> [confirm <reason>]`, plus `minigames pause|resume|status`, `content`, `report`, `werewolf [report number]`, `event`, `appeal`, `compensation`, `partner`.";
        let pool = self.store.pool();
        let mut parts = args.split_whitespace();
        let first = parts.next();
        if first == Some("rollback") {
            return self.operator_rollback(operator, parts.collect()).await;
        }
        if first == Some("minigames") {
            return self.operator_minigames(operator, parts.next()).await;
        }
        if first == Some("content") {
            return self.operator_content(operator, parts.collect()).await;
        }
        if first == Some("detector") {
            return self.operator_detector(parts.collect()).await;
        }
        if first == Some("appeal") || first == Some("compensation") {
            return self
                .operator_appeal(operator, first == Some("appeal"), parts.collect())
                .await;
        }
        if first == Some("event") {
            return self.operator_event(operator, parts.collect()).await;
        }
        if first == Some("werewolf") {
            return self.operator_werewolf(parts.next()).await;
        }
        if first == Some("partner") {
            return self.operator_partner(operator, parts.collect()).await;
        }
        if first == Some("report") {
            return self.operator_report(operator, parts.collect()).await;
        }
        if first != Some("case") {
            return format!("Usage: {USAGE}");
        }
        let result = match parts.next() {
            Some("open") => {
                let (Some(target), Some(scope)) = (
                    parts.next().and_then(parse_user_id),
                    parts.next().and_then(graphite_services::parse_scope),
                ) else {
                    return format!("Usage: {USAGE}");
                };
                let reason = parts.collect::<Vec<_>>().join(" ");
                graphite_services::enforcement_open_v1(pool, operator, target, scope, &reason)
                    .await
                    .map(|case| render_case(&case, true))
            }
            Some("escalate") => {
                let Some(number) = parts.next().and_then(|token| token.parse::<i64>().ok()) else {
                    return format!("Usage: {USAGE}");
                };
                let (mut signals, mut objective, mut association) = (1_u8, false, false);
                for token in parts {
                    if let Some(value) = token.strip_prefix("signals=") {
                        signals = value.parse().unwrap_or(1);
                    } else if token == "objective" {
                        objective = true;
                    } else if token == "association" {
                        association = true;
                    }
                }
                graphite_services::enforcement_escalate_v1(
                    pool,
                    number,
                    signals,
                    objective,
                    association,
                )
                .await
                .map(|case| render_case(&case, true))
            }
            Some("verdict") => {
                let (Some(number), Some(verdict)) = (
                    parts.next().and_then(|token| token.parse::<i64>().ok()),
                    parts.next().and_then(graphite_services::parse_verdict),
                ) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::enforcement_verdict_v1(pool, operator, number, verdict)
                    .await
                    .map(|case| render_case(&case, true))
            }
            Some("release") => {
                let Some(number) = parts.next().and_then(|token| token.parse::<i64>().ok()) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::enforcement_release_v1(pool, operator, number)
                    .await
                    .map(|case| render_case(&case, true))
            }
            Some("duration") => {
                let (Some(number), Some(duration)) = (
                    parts.next().and_then(|token| token.parse::<i64>().ok()),
                    parts
                        .next()
                        .and_then(graphite_services::CaseDuration::parse),
                ) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::enforcement_duration_v1(pool, number, duration)
                    .await
                    .map(|case| render_case(&case, true))
            }
            Some("show") => {
                let Some(target) = parts.next().and_then(parse_user_id) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::enforcement_cases_v1(pool, target)
                    .await
                    .map(|cases| {
                        if cases.is_empty() {
                            "No cases on record.".to_owned()
                        } else {
                            cases
                                .iter()
                                .map(|case| render_case(case, true))
                                .collect::<Vec<_>>()
                                .join("\n\n")
                        }
                    })
            }
            _ => return format!("Usage: {USAGE}"),
        };
        result.unwrap_or_else(|error| format!("Enforcement: {error}"))
    }

    async fn operator_minigames(&self, operator: u64, action: Option<&str>) -> String {
        let pool = self.store.pool();
        let result = match action {
            Some("pause") => graphite_services::minigames_pause_v1(pool, operator)
                .await
                .map(|changed| {
                    if changed {
                        "Minigames paused. Running rounds are frozen until `g op minigames resume`."
                    } else {
                        "Minigames are already paused."
                    }
                    .to_owned()
                }),
            Some("resume") => graphite_services::minigames_resume_v1(pool)
                .await
                .map(|lost| match lost {
                    Some(seconds) => {
                        format!("Minigames resumed; running rounds got {seconds} s back.")
                    }
                    None => "Minigames were not paused.".to_owned(),
                }),
            Some("status") => Ok(if graphite_services::minigames_paused() {
                "Minigames are paused.".to_owned()
            } else {
                "Minigames are running.".to_owned()
            }),
            _ => return "Usage: `g op minigames pause|resume|status`.".to_owned(),
        };
        result.unwrap_or_else(|error| {
            warn!(%error, "Minigame pause control failed");
            "Minigames: the database is unavailable.".to_owned()
        })
    }

    /// `g op content find <words>|retire <id> <reason>|restore <id>`.
    async fn operator_content(&self, operator: u64, args: Vec<&str>) -> String {
        const USAGE: &str = "Usage: `g op content find <words>`, `content retire <id> <reason>`, `content restore <id>`. Ids: a Trivia or Guessr item id, `hangman:<secret_with_underscores>` or `wordle:<word>`.";
        let pool = self.store.pool();
        let result = match args.as_slice() {
            ["find", words @ ..] if !words.is_empty() => {
                let found = graphite_services::content_find_v1(&words.join(" "));
                return if found.is_empty() {
                    "No Trivia or Guessr item matches.".to_owned()
                } else {
                    found
                        .iter()
                        .map(|(id, prompt, answer)| format!("`{id}` {prompt} = {answer}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
            }
            ["retire", id, reason @ ..] => {
                graphite_services::content_retire_v1(pool, operator, id, &reason.join(" "))
                    .await
                    .map(|()| format!("Retired `{id}`; it will not be served again."))
            }
            ["restore", id] => graphite_services::content_restore_v1(pool, id)
                .await
                .map(|()| format!("Restored `{id}`.")),
            _ => return USAGE.to_owned(),
        };
        result.unwrap_or_else(|error| format!("Content: {error}"))
    }

    /// `g op appeal list|resolve <id> upheld|overturned`, `g op compensation list|applied <case>`.
    async fn operator_appeal(&self, operator: u64, appeals: bool, args: Vec<&str>) -> String {
        const USAGE: &str = "`g op appeal list`, `appeal resolve <id> upheld|overturned`, `compensation list`, `compensation applied <case>`.";
        let pool = self.store.pool();
        let number = args.get(1).and_then(|token| token.parse::<i64>().ok());
        let result: Result<String, graphite_services::CaseError> = match (appeals, args.first().copied(), number) {
            (true, Some("list"), _) => graphite_services::enforcement_appeals_open_v1(pool)
                .await
                .map(|list| {
                    if list.is_empty() {
                        "No open appeals.".to_owned()
                    } else {
                        list.iter()
                            .map(|a| {
                                format!("Appeal #{} case #{} by <@{}>: {}", a.id, a.case_no, a.user, a.statement)
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                }),
            (true, Some("resolve"), Some(id)) => {
                let overturn = match args.get(2).copied() {
                    Some("overturned") => true,
                    Some("upheld") => false,
                    _ => return format!("Usage: {USAGE}"),
                };
                graphite_services::enforcement_appeal_resolve_v1(pool, operator, id, overturn)
                    .await
                    .map(|a| format!("Appeal #{} {}.", a.id, a.state))
            }
            (false, Some("list"), _) => graphite_services::enforcement_compensations_open_v1(pool)
                .await
                .map(|list| {
                    if list.is_empty() {
                        "No compensation pending.".to_owned()
                    } else {
                        list.iter()
                            .map(|(case, user, secs)| {
                                format!("Case #{case}: <@{user}> was restricted for {secs} s; correct their benefits, then `compensation applied {case}`.")
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                }),
            (false, Some("applied"), Some(case)) => {
                graphite_services::enforcement_compensation_applied_v1(pool, case)
                    .await
                    .map(|()| "Marked as applied.".to_owned())
            }
            _ => return format!("Usage: {USAGE}"),
        };
        result.unwrap_or_else(|error| format!("Enforcement: {error}"))
    }

    /// `g op event ...` (operators only): the event lifecycle.
    async fn operator_event(&self, operator: u64, args: Vec<&str>) -> String {
        use graphite_services::{EventScope, EventSpec, ModifierFamily};
        const USAGE: &str = "`g op event create <global|system|guild=<id>> <aexp|speed|jobspeed> <percent> <minutes> [auto] <name>`, `event list`, `event show|start|pause|resume|end|cancel <n>`, `event schedule <n> <minutes from now>`.";
        let pool = self.store.pool();
        let number = args.get(1).and_then(|token| token.parse::<i64>().ok());
        let render = |event: &graphite_services::Event| {
            format!(
                "Event #{} **{}** [{}] {} {} +{}%{}{}{}, {} min usable, {} s compensated",
                event.id,
                event.name,
                event.state,
                event.scope,
                event.family,
                event.value_bp / 100,
                event
                    .guild_id
                    .map_or_else(String::new, |guild| format!(" guild {guild}")),
                if event.automation_allowed {
                    " (automation ok)"
                } else {
                    ""
                },
                event
                    .seconds_left
                    .map_or_else(String::new, |left| format!(", {left} s left")),
                event.duration_secs / 60,
                event.compensated_secs
            )
        };
        let result = match (args.first().copied(), number) {
            (Some("create"), _) => {
                let scope = match args.get(1).copied() {
                    Some("global") => EventScope::Global,
                    Some("system") => EventScope::System,
                    Some(text) => {
                        match text.strip_prefix("guild=").and_then(|id| id.parse().ok()) {
                            Some(id) => EventScope::PartnerGuild(id),
                            None => return format!("Usage: {USAGE}"),
                        }
                    }
                    None => return format!("Usage: {USAGE}"),
                };
                let family = match args.get(2).copied() {
                    Some("aexp") => ModifierFamily::ActivityExp,
                    Some("speed") => ModifierFamily::ActionSpeed,
                    Some("jobspeed") => ModifierFamily::ProcessingSpeed,
                    _ => return format!("Usage: {USAGE}"),
                };
                let (Some(percent), Some(minutes)) = (
                    args.get(3).and_then(|token| token.parse::<i64>().ok()),
                    args.get(4).and_then(|token| token.parse::<i64>().ok()),
                ) else {
                    return format!("Usage: {USAGE}");
                };
                let automation_allowed = args.get(5).copied() == Some("auto");
                let name = args[if automation_allowed { 6 } else { 5 }..].join(" ");
                graphite_services::event_create_v1(
                    pool,
                    operator,
                    &EventSpec {
                        name,
                        scope,
                        family,
                        value_bp: percent * 100,
                        duration_secs: minutes * 60,
                        automation_allowed,
                        stack_group: None,
                    },
                )
                .await
                .map(|event| format!("Created (DRAFT).\n{}", render(&event)))
            }
            (Some("list"), _) => graphite_services::events_open_v1(pool).await.map(|events| {
                if events.is_empty() {
                    "No open events.".to_owned()
                } else {
                    events.iter().map(render).collect::<Vec<_>>().join("\n")
                }
            }),
            (Some("show"), Some(id)) => graphite_services::event_get_v1(pool, id)
                .await
                .map(|e| render(&e)),
            (Some("start"), Some(id)) => graphite_services::event_start_v1(pool, id)
                .await
                .map(|e| render(&e)),
            (Some("pause"), Some(id)) => graphite_services::event_pause_v1(pool, id)
                .await
                .map(|e| render(&e)),
            (Some("resume"), Some(id)) => graphite_services::event_resume_v1(pool, id)
                .await
                .map(|e| render(&e)),
            (Some("end"), Some(id)) => graphite_services::event_end_v1(pool, id)
                .await
                .map(|e| render(&e)),
            (Some("cancel"), Some(id)) => graphite_services::event_cancel_v1(pool, id)
                .await
                .map(|e| render(&e)),
            (Some("schedule"), Some(id)) => {
                let Some(minutes) = args.get(2).and_then(|token| token.parse::<i64>().ok()) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::event_schedule_v1(pool, id, minutes * 60)
                    .await
                    .map(|e| render(&e))
            }
            _ => return format!("Usage: {USAGE}"),
        };
        result.unwrap_or_else(|error| format!("Events: {error}"))
    }

    /// `g op report list|show <n>|close <n> actioned|dismissed|hold <n>|unhold <n>` (operators only).
    /// `g op werewolf [n]`: Werewolf reports, or the day messages kept for one.
    async fn operator_werewolf(&self, number: Option<&str>) -> String {
        let pool = self.store.pool();
        let lines = match number {
            None => graphite_services::werewolf_reports_v1(pool)
                .await
                .map(|reports| {
                    reports
                        .into_iter()
                        .map(|(id, guild, game, category, messages)| {
                            format!("#{id} {category}, server {guild}, match {game}, {messages} messages")
                        })
                        .collect::<Vec<_>>()
                }),
            Some(number) => {
                let Ok(number) = number.parse() else {
                    return "Usage: `g op werewolf [report number]`.".to_owned();
                };
                graphite_services::werewolf_report_evidence_v1(pool, number)
                    .await
                    .map(|messages| {
                        messages
                            .into_iter()
                            .map(|(user, text)| format!("<@{user}>: {text}"))
                            .collect()
                    })
            }
        };
        match lines {
            Ok(lines) if lines.is_empty() => "Nothing to show.".to_owned(),
            Ok(lines) => lines.join("\n").chars().take(1_900).collect(),
            Err(error) => {
                warn!(%error, "could not read the Werewolf reports");
                "Werewolf reports are unavailable right now.".to_owned()
            }
        }
    }

    async fn operator_report(&self, operator: u64, args: Vec<&str>) -> String {
        use graphite_services::ReportOutcome;
        const USAGE: &str = "`g op report list`, `report show <n>`, `report close <n> actioned|dismissed`, `report hold <n>`, `report unhold <n>`, `report retire <n> <reason>` (refuses those statements from now on). Closing never sanctions anyone; open an enforcement case for that.";
        let pool = self.store.pool();
        let number = args.get(1).and_then(|token| token.parse::<i64>().ok());
        let render = |report: &graphite_services::ContentReport| {
            format!(
                "Report #{} [{}{}] {} in <#{}>, author <@{}>, reporter <@{}> ({}), match {}\nNote: {}\nEvidence: {}",
                report.id,
                report.status,
                if report.held { ", held" } else { "" },
                report.category,
                report.channel,
                report.author,
                report.reporter,
                report.reporter_role,
                report.match_id,
                if report.note.is_empty() {
                    "-"
                } else {
                    &report.note
                },
                report.evidence.join(" | ")
            )
        };
        let result = match (args.first().copied(), number) {
            (Some("list"), _) => {
                graphite_services::reports_open_v1(pool, 10)
                    .await
                    .map(|reports| {
                        if reports.is_empty() {
                            "No open reports.".to_owned()
                        } else {
                            reports.iter().map(render).collect::<Vec<_>>().join("\n\n")
                        }
                    })
            }
            (Some("retire"), Some(id)) => match graphite_services::report_get_v1(pool, id).await {
                Ok(report) => {
                    let reason = args.get(2..).unwrap_or_default().join(" ");
                    return match graphite_services::content_retire_statements_v1(
                        pool,
                        operator,
                        &report.evidence,
                        &reason,
                    )
                    .await
                    {
                        Ok(count) => {
                            format!("Retired {count} statement(s) of report #{id}.")
                        }
                        Err(error) => format!("Content: {error}"),
                    };
                }
                Err(error) => Err(error),
            },
            (Some("show"), Some(id)) => graphite_services::report_get_v1(pool, id)
                .await
                .map(|report| render(&report)),
            (Some("close"), Some(id)) => {
                let Some(outcome) = args.get(2).copied().and_then(ReportOutcome::parse) else {
                    return format!("Usage: {USAGE}");
                };
                graphite_services::report_close_v1(pool, operator, id, outcome)
                    .await
                    .map(|report| format!("Closed.\n{}", render(&report)))
            }
            (Some(word @ ("hold" | "unhold")), Some(id)) => {
                graphite_services::report_hold_v1(pool, id, word == "hold")
                    .await
                    .map(|report| render(&report))
            }
            _ => return format!("Usage: {USAGE}"),
        };
        result.unwrap_or_else(|error| format!("Reports: {error}"))
    }

    /// `g op rollback <operation id>` previews; `... confirm <reason>` performs it once.
    async fn operator_rollback(&self, operator: u64, args: Vec<&str>) -> String {
        const USAGE: &str =
            "`g op rollback <operation id>` or `g op rollback <operation id> confirm <reason>`.";
        let Some(source) = args.first().and_then(|token| parse_single_uuid(token)) else {
            return format!("Usage: {USAGE}");
        };
        let reason = match args.get(1) {
            None => None,
            Some(word) if word.eq_ignore_ascii_case("confirm") => Some(args[2..].join(" ")),
            Some(_) => return format!("Usage: {USAGE}"),
        };
        match graphite_services::rollback_operation_v1(
            self.store.pool(),
            operator,
            source,
            reason.as_deref(),
        )
        .await
        {
            Ok(outcome) => render_rollback(&outcome),
            Err(error) => format!("Rollback: {error}."),
        }
    }

    /// Takes what a liability is owed from the Wallet (Spec §4.5). On a failure the debt stays and
    /// the next command or worker tick tries again.
    async fn repay_liability(&self, user: u64) {
        if let Err(error) = graphite_services::repay_liability_v1(self.store.pool(), user).await {
            warn!(%error, "liability repayment failed");
        }
    }

    async fn execute(&self, request: CommandRequest) -> Reply {
        let (user, key) = (
            request.discord_user_id,
            request.external_request_key.clone(),
        );
        // Money can also arrive between commands, so both hold before and after each one. A debt is
        // repaid first, or the overflow would move the income out of its reach.
        self.repay_liability(user).await;
        self.bank_wallet_overflow(user, &format!("{key}:wallet-before"))
            .await;
        let guild = request.guild_id;
        let earns_xp = matches!(
            request.id,
            CommandId::Mine | CommandId::Fish | CommandId::Minigame | CommandId::Quests
        );
        let mut reply = self.run(request).await;
        if earns_xp && let Some(line) = self.level_up_line(user, &key, guild).await {
            reply.content.push('\n');
            reply.content.push_str(&line);
        }
        self.repay_liability(user).await;
        if self
            .bank_wallet_overflow(user, &format!("{key}:wallet-after"))
            .await
        {
            reply
                .content
                .push_str("\nYour Wallet is full; what did not fit went to your Bank.");
        }
        reply
    }

    /// What to say about the level a request brought, or `None` when there is none to announce.
    async fn level_up_line(&self, user: u64, key: &str, guild: Option<u64>) -> Option<String> {
        match graphite_services::level_up_to_announce_v1(self.store.pool(), user, key, guild).await
        {
            Ok(up) => up.map(|up| format!("Level {}! +{} Money.", up.level, up.money)),
            Err(error) => {
                warn!(%error, "looking for a level-up failed");
                None
            }
        }
    }

    /// Moves Money above the Wallet capacity to the Bank (Spec §77.2). True if any moved. On a
    /// failure the Money simply stays in the Wallet until the next command.
    async fn bank_wallet_overflow(&self, user: u64, key: &str) -> bool {
        let room = match graphite_services::wallet_room_v1(self.store.pool(), user).await {
            Ok(Some(room)) if room.wallet > room.capacity => room,
            Ok(_) => return false,
            Err(error) => {
                warn!(%error, "wallet capacity check failed");
                return false;
            }
        };
        match self
            .bank
            .deposit(user, room.wallet - room.capacity, key)
            .await
        {
            Ok(_) => true,
            Err(error) => {
                warn!(%error, "wallet overflow deposit failed");
                false
            }
        }
    }

    async fn run(&self, request: CommandRequest) -> Reply {
        // A restricted player can still read why, and appeal.
        if !matches!(
            request.id,
            CommandId::Help
                | CommandId::Tos
                | CommandId::Case
                | CommandId::Appeal
                | CommandId::Notifications
                | CommandId::Config
        ) {
            let gate = if matches!(request.id, CommandId::AutoMiner | CommandId::AutoFisher) {
                graphite_services::EnforcementGate::Automation
            } else {
                graphite_services::EnforcementGate::Commands
            };
            if let Some(reply) = self.gate_reply(request.discord_user_id, gate).await {
                return reply;
            }
        }
        let open_to_everyone = matches!(
            request.id,
            CommandId::Help
                | CommandId::Tos
                | CommandId::Register
                | CommandId::Leaderboard
                | CommandId::Minigame
                | CommandId::Case
                | CommandId::Appeal
                | CommandId::Shop
                | CommandId::Npc
                | CommandId::Events
                | CommandId::Config
        );
        if !open_to_everyone {
            match self
                .store
                .profile_for_discord(request.discord_user_id)
                .await
            {
                Ok(Some(_)) => {}
                Ok(None) => return Reply::private(NO_ACCOUNT),
                Err(error) => return internal_error("load your account", error),
            }
        }
        if matches!(
            request.id,
            CommandId::ItemBag
                | CommandId::CatchBag
                | CommandId::Aquarium
                | CommandId::Fish
                | CommandId::Sell
                | CommandId::Mine
                | CommandId::Buy
                | CommandId::Market
                | CommandId::AutoMiner
                | CommandId::AutoFisher
        ) && let Err(error) = graphite_services::claim_pending_deliveries_v1(
            self.store.pool(),
            request.discord_user_id,
        )
        .await
        {
            // The command itself still works; the deliveries stay pending for the next attempt.
            warn!(%error, "pending deliveries could not be claimed");
        }
        match request.id {
            CommandId::Help => Reply::private(
                "Active commands: /help, /tos, /register, /profile [user], /stats, /level, /activity, /achievements, /title, /notifications, /balance, /bank, /transactions, /itembag, /catchbag, /aquarium, /pokedex, /locker, /equipment, /equip, /unequip, /item, /unbind, /storage, /discard, /trash, /open, /lottery, /settings, /chatxp, /fish, /bait, /mine [depth], /quest, /leaderboard, /market, /trade, /autominer, /autofisher, /clan, /minigame, /trivia, /wordchain, /wordle, /hangman, /typing, /guessr, /mathrush, /bombparty, /twotruths, /werewolf, /events, /case, /appeal, /config, /forge, /repair, /smelt, /upgrade, /soulbind, /rebirth, /enchant, /combine, /master, /reroll, /slot, /npc, /shop, /buy, /sell (items or `catch`), /pay. Text prefixes: g, graphite, a bot mention, or the one your server chose.",
            ),
            CommandId::Tos => self.tos_reply().await,
            CommandId::Register => {
                self.register_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Profile => {
                self.profile_reply(request.discord_user_id, request.payload)
                    .await
            }
            CommandId::Stats => self.stats_reply(request.discord_user_id).await,
            CommandId::Activity => self.activity_reply(request.discord_user_id).await,
            CommandId::Level => self.level_reply(request.discord_user_id).await,
            CommandId::Achievements => {
                self.achievements_reply(request.discord_user_id, request.payload)
                    .await
            }
            CommandId::Title => {
                self.title_reply(request.discord_user_id, request.payload)
                    .await
            }
            CommandId::Notifications => {
                self.notifications_reply(
                    request.discord_user_id,
                    request.channel_id,
                    request.payload,
                )
                .await
            }
            CommandId::Shop => self.shop_list_reply().await,
            CommandId::Npc => Reply::private(NPC_TEXT),
            CommandId::Events => self.events_reply(request.guild_id).await,
            CommandId::Case => self.case_reply(request.discord_user_id).await,
            CommandId::Appeal => {
                let CommandPayload::Words(statement) = request.payload else {
                    return Reply::private(CONFIG_USAGE);
                };
                Reply::private(
                    self.appeal_command(request.discord_user_id, &statement)
                        .await,
                )
            }
            CommandId::Config => {
                Reply::private("Use the slash command `/config` inside your server.")
            }
            CommandId::Balance => self.balance_reply(request.discord_user_id).await,
            CommandId::Bank => {
                self.bank_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Transactions => self.transactions_reply(request.discord_user_id).await,
            CommandId::ItemBag => {
                self.item_bag_reply(request.discord_user_id, request.payload)
                    .await
            }
            CommandId::CatchBag => {
                self.catch_bag_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Aquarium => {
                self.aquarium_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Pokedex => self.pokedex_reply(request.discord_user_id).await,
            CommandId::Locker => {
                self.locker_reply(request.discord_user_id, request.payload)
                    .await
            }
            CommandId::Equipment => self.equipment_reply(request.discord_user_id).await,
            CommandId::Equip => {
                self.equip_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Unequip => {
                self.unequip_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Item => {
                self.item_reply(request.discord_user_id, request.payload)
                    .await
            }
            CommandId::ChatXp => Reply::private(
                "Use `/chatxp` in a server channel; it needs the Manage Channels permission.",
            ),
            CommandId::Storage => {
                self.storage_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Discard => {
                self.discard_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Trash => {
                self.trash_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Open => {
                self.open_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Settings => {
                self.settings_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Lottery => {
                self.lottery_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.guild_id.map(|_| request.channel_id),
                    request.payload,
                )
                .await
            }
            CommandId::Bait => {
                self.bait_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Fish => {
                self.fish_reply(
                    request.discord_user_id,
                    request.guild_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::AutoMiner | CommandId::AutoFisher => {
                let machine = if request.id == CommandId::AutoMiner {
                    Machine::Miner
                } else {
                    Machine::Fisher
                };
                self.automation_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    machine,
                    request.payload,
                )
                .await
            }
            CommandId::Bind => {
                self.bind_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Rebirth => {
                self.rebirth_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Upgrade => {
                self.upgrade_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Smelt => {
                self.smelt_reply(
                    request.discord_user_id,
                    request.guild_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Slot => {
                self.slot_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Master => {
                self.master_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Reroll => {
                self.reroll_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Combine => {
                self.combine_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Enchant => {
                self.enchant_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Repair => {
                self.repair_reply(
                    request.discord_user_id,
                    request.guild_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Forge => {
                self.forge_reply(
                    request.discord_user_id,
                    request.guild_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Minigame => {
                self.minigame_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Clan => {
                self.clan_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Trade => {
                self.trade_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Market => {
                self.market_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Leaderboard => {
                self.leaderboard_reply(request.discord_user_id, request.guild_id, request.payload)
                    .await
            }
            CommandId::Quests => {
                self.quest_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.guild_id,
                    request.payload,
                )
                .await
            }
            CommandId::Buy => {
                self.buy_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Sell => {
                self.sell_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Pay => {
                self.pay_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Mine => {
                self.mine_reply(
                    request.discord_user_id,
                    request.guild_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
            CommandId::Unbind => {
                self.unbind_reply(
                    request.discord_user_id,
                    request.external_request_key,
                    request.payload,
                )
                .await
            }
        }
    }

    async fn tos_reply(&self) -> Reply {
        match self.store.current_tos().await {
            Ok(Some(tos)) => Reply::private(format!(
                "Current Graphite Terms of Service: v{} — {}\nSHA-256: {}",
                tos.version,
                tos.document_url,
                hex::encode(tos.document_sha256)
            )),
            Ok(None) => Reply::private(
                "No current Terms of Service has been configured by the operator. Registration is disabled until one exists.",
            ),
            Err(error) => internal_error("load Terms of Service", error),
        }
    }

    async fn register_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Register {
            accept,
            tos_version,
        } = payload
        else {
            return Reply::private("Invalid registration request.");
        };

        if !accept {
            return match self.store.current_tos().await {
                Ok(Some(tos)) => Reply::private(format!(
                    "Read Graphite ToS v{} at {}. To register, explicitly accept that exact version with `/register accept:true tos_version:{}` or `g register accept {}`.",
                    tos.version, tos.document_url, tos.version, tos.version
                )),
                Ok(None) => Reply::private(
                    "Registration is currently disabled because no current Terms of Service is configured.",
                ),
                Err(error) => internal_error("load Terms of Service", error),
            };
        }

        let Some(tos_version) = tos_version else {
            return Reply::private(
                "Explicit acceptance requires the exact ToS version. Example: `g register accept 1`.",
            );
        };

        let fingerprint = IdentityFingerprint::for_discord_user(
            self.identity_hmac_key.as_slice(),
            discord_user_id,
        );
        match self
            .store
            .register_player(
                discord_user_id,
                tos_version,
                fingerprint.as_bytes(),
                &external_request_key,
            )
            .await
        {
            Ok(receipt) => Reply::private(format!(
                "Graphite account ready. Player `{}` accepted ToS v{}. Starter loadout: {} bound items. Operation `{}`.",
                receipt.player_id,
                receipt.tos_version,
                receipt.starter_item_count,
                receipt.operation_id
            )),
            Err(error) => Reply::private(format!("Registration rejected: {error}")),
        }
    }

    async fn balance_reply(&self, discord_user_id: u64) -> Reply {
        if let Err(reply) = self.refresh_bank_interest(discord_user_id).await {
            return reply;
        }
        match self.store.profile_for_discord(discord_user_id).await {
            Ok(Some(profile)) => Reply::private(format!(
                "Wallet: {} Money\nBank: {} Money\nRecoverable liability: {} Money",
                profile.wallet.get(),
                profile.bank.get(),
                profile.liability.get()
            )),
            Ok(None) => Reply::private(NO_ACCOUNT),
            Err(error) => internal_error("load balance", error),
        }
    }

    async fn bank_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Bank(request) = payload else {
            return Reply::private("Invalid Bank request.");
        };
        if let Err(reply) = self.refresh_bank_interest(discord_user_id).await {
            return reply;
        }

        if let BankRequest::Withdraw(amount) = &request {
            // Without this the excess would go straight back to the Bank, minus the fee.
            match graphite_services::wallet_room_v1(self.store.pool(), discord_user_id).await {
                Ok(Some(room)) if amount.saturating_add(room.wallet) > room.capacity => {
                    return Reply::private(format!(
                        "Your Wallet holds at most {} Money and has {}. Withdraw less, or raise the limit with `/storage`.",
                        room.capacity, room.wallet
                    ));
                }
                Ok(_) => {}
                Err(error) => return internal_error("check your Wallet", error),
            }
        }

        match request {
            BankRequest::Info => match self.bank.snapshot(discord_user_id).await {
                Ok(snapshot) => Reply::private(format!(
                    "Wallet: {} Money\nBank: {} Money\nActive deposit lots: {}\nNormal minimum withdrawal: {} Money\nBase interest: 0.004%/day. Rebirth bonus applies only to the first {} Money and asymptotically raises that tranche to 0.006%/day.",
                    snapshot.wallet,
                    snapshot.bank,
                    snapshot.active_lot_count,
                    BANK_MIN_WITHDRAWAL,
                    BANK_BONUS_PRINCIPAL_TRANCHE
                )),
                Err(error) => bank_error_reply(error),
            },
            BankRequest::Deposit(amount) => match self
                .bank
                .deposit(discord_user_id, amount, &external_request_key)
                .await
            {
                Ok(receipt) => Reply::private(format!(
                    "Deposited {} Money. Wallet: {} | Bank: {}. Operation `{}`.",
                    receipt.gross_amount, receipt.wallet, receipt.bank, receipt.operation_id
                )),
                Err(error) => bank_error_reply(error),
            },
            BankRequest::Withdraw(amount) => match self
                .bank
                .withdraw(discord_user_id, amount, &external_request_key)
                .await
            {
                Ok(receipt) => Reply::private(format!(
                    "Withdrew {} Money. Fee: {} | Received: {}. Wallet: {} | Bank: {}. Operation `{}`.",
                    receipt.gross_amount,
                    receipt.fee_amount,
                    receipt.net_amount,
                    receipt.wallet,
                    receipt.bank,
                    receipt.operation_id
                )),
                Err(error) => bank_error_reply(error),
            },
            BankRequest::Invalid => Reply::private(
                "Invalid Bank syntax. Use `/bank`, `/bank deposit:<amount>`, `/bank withdraw:<amount>`, `g bank`, `g bank deposit <amount>`, or `g bank withdraw <amount>`.",
            ),
        }
    }

    async fn transactions_reply(&self, discord_user_id: u64) -> Reply {
        if let Err(reply) = self.refresh_bank_interest(discord_user_id).await {
            return reply;
        }
        match self.store.recent_transactions(discord_user_id, 10).await {
            Ok(lines) if lines.is_empty() => Reply::private("No Money ledger entries yet."),
            Ok(lines) => {
                let mut content = String::from("Recent Money ledger lines:\n");
                for line in lines {
                    use std::fmt::Write as _;
                    writeln!(
                        content,
                        "<t:{}:f> {:+} {} — `{}`",
                        line.created_at.timestamp(),
                        line.amount,
                        sentence(&line.kind),
                        line.transaction_id
                    )
                    .expect("writing to a String cannot fail");
                }
                Reply::private(content)
            }
            Err(error) => internal_error("load transactions", error),
        }
    }

    async fn item_bag_reply(&self, discord_user_id: u64, payload: CommandPayload) -> Reply {
        let Some(page) = page_of(&payload) else {
            return Reply::private("Usage: `/itembag`, or `/itembag page:<number>`.");
        };
        match self.items.item_bag(discord_user_id, page).await {
            Ok(snapshot) => {
                let mut content = format!(
                    "Item Bag Lv{} — {}/{} slots",
                    snapshot.level, snapshot.used_slots, snapshot.capacity_slots
                );
                if snapshot.pending_deliveries > 0 {
                    use std::fmt::Write as _;
                    write!(
                        content,
                        " — {} pending delivery",
                        snapshot.pending_deliveries
                    )
                    .expect("writing to a String cannot fail");
                }
                for stack in &snapshot.stacks {
                    use std::fmt::Write as _;
                    write!(
                        content,
                        "\n{} v{} [{}] ×{} ({}/{} slots)",
                        stack.definition_key,
                        stack.definition_version,
                        stack.rarity,
                        stack.quantity,
                        stack.occupied_slots,
                        snapshot.capacity_slots
                    )
                    .expect("writing to a String cannot fail");
                }
                for item in &snapshot.unique_items {
                    append_item_line(&mut content, item);
                    if let Some((enchant, level)) = snapshot.books.get(&item.item_instance_id) {
                        use std::fmt::Write as _;
                        write!(content, " — {} {level}", enchant_name(enchant))
                            .expect("writing to a String cannot fail");
                    }
                }
                if snapshot.stacks.is_empty() && snapshot.unique_items.is_empty() {
                    content.push_str("\nThe Item Bag is empty.");
                }
                append_page_line(&mut content, "itembag", snapshot.page, snapshot.pages);
                Reply::private(content)
            }
            Err(error) => item_error_reply(error),
        }
    }

    async fn catch_bag_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let Some(page) = page_of(&payload) else {
            let CommandPayload::Words(args) = payload else {
                return Reply::private(CATCH_BAG_USAGE);
            };
            return self
                .catch_extract_reply(discord_user_id, &external_request_key, args.trim())
                .await;
        };
        match self.items.catch_bag(discord_user_id, page).await {
            Ok(snapshot) => {
                let mut content = format!(
                    "CatchBag Lv{} — {:.3}/{:.3} kg",
                    snapshot.level,
                    snapshot.used_grams as f64 / 1000.0,
                    snapshot.capacity_grams as f64 / 1000.0
                );
                if snapshot.pending_deliveries > 0 {
                    use std::fmt::Write as _;
                    write!(
                        content,
                        " — {} pending delivery",
                        snapshot.pending_deliveries
                    )
                    .expect("writing to a String cannot fail");
                }
                for catch in &snapshot.catches {
                    use std::fmt::Write as _;
                    write!(
                        content,
                        "\n{} [{}] — {:.3} kg — `{}`",
                        catch.definition_key,
                        catch.rarity,
                        catch.weight_grams as f64 / 1000.0,
                        catch.item_instance_id
                    )
                    .expect("writing to a String cannot fail");
                }
                for lot in &snapshot.lots {
                    use std::fmt::Write as _;
                    write!(
                        content,
                        "\n{} ×{} — {:.3} kg — `{}`",
                        lot.definition_key,
                        lot.quantity,
                        lot.weight_grams as f64 / 1000.0,
                        lot.id
                    )
                    .expect("writing to a String cannot fail");
                }
                if snapshot.catches.is_empty() && snapshot.lots.is_empty() {
                    content.push_str("\nNo catches stored.");
                }
                if !snapshot.lots.is_empty() {
                    content.push_str(
                        "\nMove junk and treasure to your Item Bag with `/catchbag extract:all`.",
                    );
                }
                append_page_line(&mut content, "catchbag", snapshot.page, snapshot.pages);
                Reply::private(content)
            }
            Err(error) => item_error_reply(error),
        }
    }

    async fn aquarium_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        use graphite_services::{AquariumError, AquariumMove};
        use std::fmt::Write as _;
        const USAGE: &str = "Usage: `/aquarium`, `/aquarium page:<number>`, or `/aquarium move:<store|take> fish:<fish ID>`.";
        let page = page_of(&payload);
        let CommandPayload::Words(args) = payload else {
            return Reply::private(USAGE);
        };
        let words: Vec<&str> = args.split_whitespace().collect();
        let failed = |error: AquariumError| match error {
            AquariumError::Database(error) => internal_error("open your Aquarium", error),
            error => Reply::private(format!("Aquarium: {error}.")),
        };
        if let Some(page) = page {
            return match graphite_services::load_aquarium_v1(self.store.pool(), discord_user_id)
                .await
            {
                Ok(view) => {
                    let mut content = format!(
                        "Aquarium Lv{} — {}/{} fish. True death never touches them.",
                        view.level,
                        view.fish.len(),
                        view.slots
                    );
                    let pages = view.fish.len().div_ceil(DISPLAY_ITEM_LIMIT).max(1);
                    let page = (page as usize).clamp(1, pages);
                    let shown = view.fish.iter().skip((page - 1) * DISPLAY_ITEM_LIMIT);
                    for fish in shown.take(DISPLAY_ITEM_LIMIT) {
                        write!(
                            content,
                            "\n{} [{}] — {:.3} kg — `{}`",
                            fish_name(&fish.definition_key),
                            fish.rarity,
                            fish.weight_grams as f64 / 1000.0,
                            fish.id
                        )
                        .expect("writing to a String cannot fail");
                    }
                    append_page_line(&mut content, "aquarium", page as u32, pages as u32);
                    Reply::private(content)
                }
                Err(error) => failed(error),
            };
        }
        let [direction, fish] = words[..] else {
            return Reply::private(USAGE);
        };
        let moved = match direction.to_ascii_lowercase().as_str() {
            "store" => AquariumMove::Store,
            "take" => AquariumMove::Take,
            _ => return Reply::private(USAGE),
        };
        let Ok(fish) = fish.trim_matches('`').parse::<Uuid>() else {
            return Reply::private(USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("open your Aquarium", error),
        };
        match graphite_services::commit_aquarium_move_v1(
            tx,
            discord_user_id,
            &external_request_key,
            fish,
            moved,
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "{} is now in the {}. Aquarium: {}/{} fish.",
                fish_name(&receipt.definition_key),
                match moved {
                    AquariumMove::Store => "Aquarium",
                    AquariumMove::Take => "Catch Bag",
                },
                receipt.used,
                receipt.slots
            )),
            Err(error) => failed(error),
        }
    }

    async fn pokedex_reply(&self, discord_user_id: u64) -> Reply {
        use std::fmt::Write as _;
        match graphite_services::load_pokedex_v1(self.store.pool(), discord_user_id).await {
            Ok(entries) => {
                let found = entries.iter().filter(|entry| entry.caught > 0).count();
                let mut content = format!("Pokédex — {found}/{} species", entries.len());
                for entry in entries.iter().filter(|entry| entry.caught > 0) {
                    write!(
                        content,
                        "\n{} [{}] — {} caught, best {:.3} kg",
                        fish_name(&entry.definition_key),
                        entry.rarity,
                        entry.caught,
                        entry.best_weight_grams as f64 / 1000.0
                    )
                    .expect("writing to a String cannot fail");
                }
                if found < entries.len() {
                    write!(content, "\n??? × {}", entries.len() - found)
                        .expect("writing to a String cannot fail");
                }
                Reply::private(content)
            }
            Err(graphite_services::AquariumError::Database(error)) => {
                internal_error("open your Pokédex", error)
            }
            Err(error) => Reply::private(format!("Pokédex: {error}.")),
        }
    }

    async fn locker_reply(&self, discord_user_id: u64, payload: CommandPayload) -> Reply {
        let Some(page) = page_of(&payload) else {
            return Reply::private("Usage: `/locker`, or `/locker page:<number>`.");
        };
        match self.items.locker(discord_user_id, page).await {
            Ok(locker) if locker.items.is_empty() => Reply::private("Tool Locker is empty."),
            Ok(locker) => {
                let ids: Vec<Uuid> = locker.items.iter().map(|i| i.item_instance_id).collect();
                let gear = match graphite_services::gear_details_v1(self.store.pool(), &ids).await {
                    Ok(gear) => gear,
                    Err(error) => return internal_error("open your Tool Locker", error),
                };
                let mut content = String::from("Tool Locker:");
                for item in &locker.items {
                    append_item_line(&mut content, item);
                    content.push_str(&gear_suffix(gear.get(&item.item_instance_id)));
                }
                append_page_line(&mut content, "locker", locker.page, locker.pages);
                Reply::private(content)
            }
            Err(error) => item_error_reply(error),
        }
    }

    async fn equipment_reply(&self, discord_user_id: u64) -> Reply {
        match self.items.equipment(discord_user_id).await {
            Ok(items) if items.is_empty() => Reply::private("No equipment is currently equipped."),
            Ok(items) => {
                let ids: Vec<Uuid> = items.iter().map(|i| i.item.item_instance_id).collect();
                let gear = match graphite_services::gear_details_v1(self.store.pool(), &ids).await {
                    Ok(gear) => gear,
                    Err(error) => return internal_error("read your equipment", error),
                };
                let mut content = String::from("Equipped loadout:");
                for entry in items {
                    use std::fmt::Write as _;
                    write!(
                        content,
                        "\n{} — {} [{}] — `{}`{}{}",
                        entry.slot,
                        entry.item.definition_key,
                        entry.item.rarity,
                        entry.item.item_instance_id,
                        durability_suffix(&entry.item),
                        gear_suffix(gear.get(&entry.item.item_instance_id))
                    )
                    .expect("writing to a String cannot fail");
                }
                // Durability is not public (Spec §55).
                Reply::private(content)
            }
            Err(error) => item_error_reply(error),
        }
    }

    async fn item_reply(&self, discord_user_id: u64, payload: CommandPayload) -> Reply {
        const USAGE: &str = "Usage: `g item <uuid>`, optionally followed by `favorite`, `unfavorite`, `protect` or `unprotect`.";
        let CommandPayload::Words(args) = payload else {
            return Reply::private(USAGE);
        };
        let words: Vec<&str> = args.split_whitespace().collect();
        let (Some(Ok(item_id)), mark) = (words.first().map(|id| Uuid::parse_str(id)), words.get(1))
        else {
            return Reply::private(USAGE);
        };
        if let Some(mark) = mark {
            use graphite_services::ItemMark;
            let (mark, on, done) = match mark.to_ascii_lowercase().as_str() {
                "favorite" => (ItemMark::Favorite, true, "is now a Favorite"),
                "unfavorite" => (ItemMark::Favorite, false, "is no longer a Favorite"),
                "protect" => (ItemMark::Protected, true, "is now Protected"),
                "unprotect" => (ItemMark::Protected, false, "is no longer Protected"),
                _ => return Reply::private(USAGE),
            };
            return match graphite_services::set_item_mark_v1(
                self.store.pool(),
                discord_user_id,
                item_id,
                mark,
                on,
            )
            .await
            {
                Ok(()) => Reply::private(format!("Item `{item_id}` {done}.")),
                Err(error) => trash_error("change that mark", error),
            };
        }
        match self.items.item(discord_user_id, item_id).await {
            Ok(item) => {
                let gear =
                    match graphite_services::gear_details_v1(self.store.pool(), &[item_id]).await {
                        Ok(gear) => gear,
                        Err(error) => return internal_error("read that item", error),
                    };
                Reply::private(format!(
                    "Item `{}`\nDefinition: {} v{}\nCategory: {} | Rarity: {}\nLocation: {}\nStarter: {} | Bound: {} | Tradeable: {} | Sellable: {} | Discardable: {}\nEnchantable: {} | Upgradeable: {} | Unbreakable: {} | Repairable: {}{}{}",
                    item.item_instance_id,
                    item.definition_key,
                    item.definition_version,
                    item.category,
                    item.rarity,
                    item.location,
                    item.is_starter,
                    item.is_account_bound,
                    item.is_tradeable,
                    item.is_sellable,
                    item.is_discardable,
                    item.is_enchantable,
                    item.is_upgradeable,
                    item.is_unbreakable,
                    item.is_repairable,
                    durability_suffix(&item),
                    gear.get(&item_id).map(gear_page).unwrap_or_default()
                ))
            }
            Err(error) => item_error_reply(error),
        }
    }

    async fn equip_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::ItemId(Some(item_id)) = payload else {
            return Reply::private("Provide a valid item UUID. Example: `g equip <uuid>`.");
        };
        match self
            .items
            .equip(discord_user_id, item_id, &external_request_key)
            .await
        {
            Ok(receipt) => Reply::private(format!(
                "Equipped `{}` in {}.{} Operation `{}`.",
                item_id,
                receipt.slot.as_deref().unwrap_or("UNKNOWN"),
                receipt
                    .displaced_item_instance_id
                    .map(|id| format!(" Previous item `{id}` returned to Tool Locker."))
                    .unwrap_or_default(),
                receipt.operation_id
            )),
            Err(error) => item_error_reply(error),
        }
    }

    async fn unequip_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::ItemId(Some(item_id)) = payload else {
            return Reply::private("Provide a valid item UUID. Example: `g unequip <uuid>`.");
        };
        match self
            .items
            .unequip(discord_user_id, item_id, &external_request_key)
            .await
        {
            Ok(receipt) => Reply::private(format!(
                "Unequipped `{}` from {} to Tool Locker. Operation `{}`.",
                item_id,
                receipt.slot.as_deref().unwrap_or("UNKNOWN"),
                receipt.operation_id
            )),
            Err(error) => item_error_reply(error),
        }
    }

    async fn storage_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        use graphite_services::{StorageTrack, StorageUpgradeError, StorageUpgradeQuote};
        const USAGE: &str =
            "Usage: `/storage`, then `/storage upgrade:<bag> confirm:<exact price>`.";
        fn describe(quote: &StorageUpgradeQuote) -> String {
            let (name, size): (_, fn(i64) -> String) = match quote.track {
                StorageTrack::ItemBag => ("Item Bag", |slots| format!("{slots} slots")),
                StorageTrack::CatchBag => ("Catch Bag", |grams| format!("{} kg", grams / 1_000)),
                StorageTrack::Wallet => ("Wallet", |money| format!("{money} Money")),
                StorageTrack::Aquarium => ("Aquarium", |slots| format!("{slots} fish")),
            };
            format!(
                "{name} Lv {}: {} → {} for {} Money",
                quote.level,
                size(quote.capacity),
                size(quote.next_capacity),
                quote.money_cost
            )
        }
        let CommandPayload::Words(args) = payload else {
            return Reply::private(USAGE);
        };
        let words: Vec<&str> = args.split_whitespace().collect();
        let track = match words.first().map(|word| word.to_ascii_lowercase()) {
            None => None,
            Some(word) if word == "itembag" || word == "item" => Some(StorageTrack::ItemBag),
            Some(word) if word == "catchbag" || word == "catch" => Some(StorageTrack::CatchBag),
            Some(word) if word == "wallet" => Some(StorageTrack::Wallet),
            Some(word) if word == "aquarium" => Some(StorageTrack::Aquarium),
            Some(_) => return Reply::private(USAGE),
        };
        let price = words.last().and_then(|word| word.parse::<i64>().ok());
        let pool = self.store.pool();
        if let (Some(track), Some(price)) = (track, price) {
            let tx = match pool.begin().await {
                Ok(tx) => tx,
                Err(error) => return internal_error("upgrade your storage", error),
            };
            return match graphite_services::commit_storage_upgrade_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                track,
                price,
            )
            .await
            {
                Ok(receipt) => Reply::private(format!(
                    "Upgraded. {}. Wallet: {} Money.",
                    describe(&receipt.bought),
                    receipt.wallet_after
                )),
                Err(StorageUpgradeError::Database(error)) => {
                    internal_error("upgrade your storage", error)
                }
                Err(error) => {
                    debug!(%error, "storage upgrade rejected");
                    Reply::private(format!("Storage: {error}."))
                }
            };
        }
        match graphite_services::storage_upgrade_quotes_v1(pool, discord_user_id).await {
            Ok(quotes) => {
                let lines: Vec<String> = quotes
                    .iter()
                    .filter(|quote| track.is_none_or(|track| track == quote.track))
                    .map(describe)
                    .collect();
                let mut reply = Reply::private(format!(
                    "{}\nBuy one level with `/storage upgrade:<bag> confirm:<exact price>`.",
                    lines.join("\n")
                ));
                for quote in &quotes {
                    if track.is_some_and(|track| track != quote.track) {
                        continue;
                    }
                    let (label, word) = match quote.track {
                        StorageTrack::ItemBag => ("Item Bag", "itembag"),
                        StorageTrack::CatchBag => ("Catch Bag", "catchbag"),
                        StorageTrack::Wallet => ("Wallet", "wallet"),
                        StorageTrack::Aquarium => ("Aquarium", "aquarium"),
                    };
                    let payload = CommandPayload::Words(format!("{word} {}", quote.money_cost));
                    reply = reply.choice(label, serenity::all::ButtonStyle::Primary, payload);
                }
                reply
            }
            Err(error) => internal_error("read your storage", error),
        }
    }

    async fn discard_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        use graphite_services::DiscardTarget;
        const USAGE: &str = "Usage: `/discard item:<item name> quantity:<number>`, or an item UUID for equipment in your Tool Locker. You can take it back for 24 hours with `/trash`.";
        let CommandPayload::Words(args) = payload else {
            return Reply::private(USAGE);
        };
        let args = args.trim();
        let target = if let Ok(item_id) = Uuid::parse_str(args) {
            DiscardTarget::Unique(item_id)
        } else if let Some((name, quantity)) = args.rsplit_once(' ')
            && let Ok(quantity) = quantity.parse::<i64>()
        {
            DiscardTarget::Stack {
                name: name.trim().to_owned(),
                quantity,
            }
        } else {
            return Reply::private(USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("discard that", error),
        };
        match graphite_services::commit_discard_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            &target,
        )
        .await
        {
            Ok(receipt) => {
                let dropped = if receipt.dropped > 0 {
                    format!(
                        " Your trash holds {} entries, so the oldest one is gone for good.",
                        graphite_services::TRASH_LIMIT
                    )
                } else {
                    String::new()
                };
                Reply::private(format!(
                    "Discarded {} ×{}. Take it back within 24 hours with `/trash restore:{}`.{dropped}",
                    receipt.definition_key, receipt.quantity, receipt.entry_no
                ))
            }
            Err(error) => trash_error("discard that", error),
        }
    }

    async fn catch_extract_reply(
        &self,
        discord_user_id: u64,
        external_request_key: &str,
        args: &str,
    ) -> Reply {
        let target = args.strip_prefix("extract").unwrap_or(args).trim();
        let lot = if target.eq_ignore_ascii_case("all") {
            None
        } else if let Ok(lot) = target.trim_matches('`').parse::<Uuid>() {
            Some(lot)
        } else {
            return Reply::private(CATCH_BAG_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("extract that", error),
        };
        match graphite_services::commit_catch_extraction_v1(
            tx,
            discord_user_id,
            external_request_key,
            lot,
        )
        .await
        {
            Ok(receipt) => {
                let moved: Vec<String> = receipt
                    .moved
                    .iter()
                    .map(|(key, quantity)| format!("{key} ×{quantity}"))
                    .collect();
                Reply::private(format!(
                    "Moved to your Item Bag: {}.{}",
                    moved.join(", "),
                    if receipt.pending {
                        " Your Item Bag is full, so it arrives once there is room."
                    } else {
                        ""
                    }
                ))
            }
            Err(graphite_services::CatchExtractionError::Database(error)) => {
                internal_error("extract that", error)
            }
            Err(error) => {
                debug!(%error, "catch extraction rejected");
                Reply::private(format!("Unable to extract that: {error}."))
            }
        }
    }

    async fn trash_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Words(args) = payload else {
            return Reply::private("Usage: `/trash`, or `/trash restore:<number>`.");
        };
        let pool = self.store.pool();
        let number = args.trim().trim_start_matches("restore").trim();
        if number.is_empty() {
            return match graphite_services::trash_entries_v1(pool, discord_user_id).await {
                Ok(entries) if entries.is_empty() => Reply::private("Your trash is empty."),
                Ok(entries) => {
                    let lines: Vec<String> = entries
                        .iter()
                        .map(|entry| {
                            format!(
                                "#{} {} ×{}, gone <t:{}:R>",
                                entry.entry_no,
                                entry.definition_key,
                                entry.quantity,
                                entry.expires_at_unix
                            )
                        })
                        .collect();
                    Reply::private(format!(
                        "{}\nTake one back with `/trash restore:<number>`.",
                        lines.join("\n")
                    ))
                }
                Err(error) => trash_error("read your trash", error),
            };
        }
        let Ok(entry_no) = number.trim_start_matches('#').parse::<i64>() else {
            return Reply::private("Usage: `/trash`, or `/trash restore:<number>`.");
        };
        let tx = match pool.begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("restore that", error),
        };
        match graphite_services::commit_trash_restore_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            entry_no,
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "Restored {} ×{}.{}",
                receipt.definition_key,
                receipt.quantity,
                if receipt.pending {
                    " Your Item Bag is full, so it arrives once there is room."
                } else {
                    ""
                }
            )),
            Err(error) => trash_error("restore that", error),
        }
    }

    async fn open_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        const USAGE: &str = "Usage: `/open item:<bundle, crate, chest or cache> quantity:<1-16>`.";
        let CommandPayload::Words(args) = payload else {
            return Reply::private(USAGE);
        };
        let (item, quantity) = name_and_quantity(&args);
        if item.is_empty() {
            return Reply::private(USAGE);
        }
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("open that", error),
        };
        let result = graphite_services::commit_open_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            item,
            quantity,
        )
        .await;
        conversion_reply("Opened", "open that", result)
    }

    async fn settings_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        use graphite_services::{PlayerSettingsError, TotemPolicy};
        const USAGE: &str = "Usage: `/settings` with one of `language:<vi|en>`, `timezone:<Area/City>`, `totem:<escape|continue>`, `auto_pull:<on|off>`, `level_messages:<public|private>`, `privacy:<public|limited|private>`, `show:<section>`, `hide:<section>` or `delete_account`.";
        let CommandPayload::Words(args) = payload else {
            return Reply::private(USAGE);
        };
        let pool = self.store.pool();
        let words: Vec<&str> = args.split_whitespace().collect();
        let result = match words.as_slice() {
            [] => graphite_services::player_settings_v1(pool, discord_user_id)
                .await
                .map(|settings| {
                    let half = if settings.is_day { "day" } else { "night" };
                    let totem = match settings.totem_policy {
                        TotemPolicy::Escape => "leave the mine without the trip's loot",
                        TotemPolicy::Continue => "fight on",
                    };
                    let pull = if settings.auto_pull { "on" } else { "off" };
                    let levels = if settings.private_levels { "private" } else { "public" };
                    format!(
                        "Timezone: {} (it is {half} for Day Walker and Night Walker).\nAfter a Totem saves you: {totem}.\nAuto-pull from the Bank: {pull}.\nLevel-up messages: {levels}\n{USAGE}",
                        settings.timezone
                    )
                }),
            ["totem", policy] => {
                let policy = match policy.to_ascii_lowercase().as_str() {
                    "escape" => TotemPolicy::Escape,
                    "continue" => TotemPolicy::Continue,
                    _ => return Reply::private(USAGE),
                };
                graphite_services::set_totem_policy_v1(pool, discord_user_id, policy)
                    .await
                    .map(|()| "Saved.".to_owned())
            }
            ["auto_pull", value] => {
                let enabled = match value.to_ascii_lowercase().as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Reply::private(USAGE),
                };
                graphite_services::set_auto_pull_v1(pool, discord_user_id, enabled)
                    .await
                    .map(|()| {
                        if enabled {
                            "Auto-pull is on: when a cost is more than your Wallet holds, the rest is withdrawn from your Bank with the normal withdrawal fee and minimum, and you get a notification."
                        } else {
                            "Auto-pull is off: costs are paid from your Wallet only."
                        }
                        .to_owned()
                    })
            }
            ["level_messages", value] => {
                let private = match value.to_ascii_lowercase().as_str() {
                    "private" => true,
                    "public" => false,
                    _ => return Reply::private(USAGE),
                };
                graphite_services::set_private_levels_v1(pool, discord_user_id, private)
                    .await
                    .map(|()| {
                        if private {
                            "Your level-ups now go to `/notifications` only."
                        } else {
                            "Your level-ups are announced where they happen."
                        }
                        .to_owned()
                    })
            }
            [setting @ ("privacy" | "show" | "hide"), value] => {
                return self.privacy_reply(discord_user_id, setting, value).await;
            }
            ["delete" | "delete_account", rest @ ..] => {
                return self
                    .delete_account_reply(discord_user_id, &external_request_key, rest)
                    .await;
            }
            ["language", language] => {
                let Some(language) = Lang::parse(language) else {
                    return Reply::private(USAGE);
                };
                let saved =
                    graphite_services::set_locale_v1(pool, discord_user_id, language.code()).await;
                if saved.is_ok() {
                    self.langs.put(discord_user_id, Some(language));
                }
                saved.map(|()| "Saved. I will answer you in this language.".to_owned())
            }
            ["timezone", name] => graphite_services::set_timezone_v1(pool, discord_user_id, name)
                .await
                .map(|name| format!("Your timezone is {name}.")),
            _ => return Reply::private(USAGE),
        };
        match result {
            Ok(text) => Reply::private(text),
            Err(PlayerSettingsError::Database(error)) => {
                internal_error("read your settings", error)
            }
            Err(error) => Reply::private(format!("Settings: {error}.")),
        }
    }

    async fn lottery_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        channel_id: Option<u64>,
        payload: CommandPayload,
    ) -> Reply {
        use graphite_services::{
            LOTTERY_PRIZE, LOTTERY_SLOTS, LOTTERY_TICKET_PRICE, LOTTERY_TICKETS_PER_PLAYER,
            LotteryError,
        };
        let CommandPayload::Words(args) = payload else {
            return Reply::private("Usage: `/lottery tickets:<1 or 2>`.");
        };
        let args = args.trim();
        if args.is_empty() {
            let rules = format!(
                "{LOTTERY_SLOTS} tickets at {LOTTERY_TICKET_PRICE} Money each, at most {LOTTERY_TICKETS_PER_PLAYER} per person. One ticket wins {LOTTERY_PRIZE} Money. Unsold tickets belong to the house, so a round can end without a winner. Buy with `/lottery tickets:<1 or 2>`."
            );
            return match graphite_services::lottery_view_v1(self.store.pool(), discord_user_id)
                .await
            {
                Ok(Some(view)) => Reply::private(format!(
                    "Lottery round #{}: {}/{LOTTERY_SLOTS} tickets sold, {} yours. Draw <t:{}:R>.\n{rules}",
                    view.round_no, view.sold, view.yours, view.closes_at_unix
                )),
                Ok(None) => Reply::private(format!(
                    "No round is open. The first ticket opens one for 5 minutes.\n{rules}"
                )),
                Err(error) => internal_error("read the Lottery", error),
            };
        }
        let Ok(quantity) = args.trim_start_matches("buy").trim().parse::<i64>() else {
            return Reply::private("Usage: `/lottery tickets:<1 or 2>`.");
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("buy a ticket", error),
        };
        match graphite_services::commit_lottery_ticket_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            channel_id,
            quantity,
        )
        .await
        {
            Ok(receipt) => {
                let numbers: Vec<String> = receipt
                    .slots
                    .iter()
                    .map(|slot| format!("#{}", slot + 1))
                    .collect();
                Reply::public(format!(
                    "Lottery round #{}: ticket {}. Draw <t:{}:R>, or sooner if every ticket is sold.",
                    receipt.round_no,
                    numbers.join(" and "),
                    receipt.closes_at_unix
                ))
            }
            Err(LotteryError::Database(error)) => internal_error("buy a ticket", error),
            Err(error) => {
                debug!(%error, "Lottery ticket rejected");
                Reply::private(format!("Lottery: {error}."))
            }
        }
    }

    async fn enchant_remove_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        request: EnchantRemoval,
    ) -> Reply {
        use graphite_services::EnchantRemovalError;
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("remove that enchant", error),
        };
        match graphite_services::commit_enchant_removal_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            request.item_id,
            request.enchant,
            request.recover,
            request.confirm,
        )
        .await
        {
            Ok(receipt) => {
                let book = match (receipt.used_blank_book, receipt.recovered_book_id) {
                    (_, Some(id)) => format!(" Recovered as book `{id}`."),
                    (true, None) => " The recovery failed: the Blank Book is gone.".to_owned(),
                    (false, None) => String::new(),
                };
                Reply::private(format!(
                    "Removed {} {} for {} Money.{book}",
                    enchant_name(&receipt.enchant_key),
                    receipt.level,
                    receipt.money_fee
                ))
            }
            // A preview confirms 0, which never matches a fee, so nothing is committed.
            Err(EnchantRemovalError::Quote {
                enchant,
                level,
                money,
            }) => {
                let error = EnchantRemovalError::Quote {
                    enchant,
                    level,
                    money,
                };
                Reply::private(format!(
                    "{error}. The enchant leaves the gear for good. With `recover`, a Blank Enchant Book is used up too and saves the enchant half of the time."
                ))
                .confirm_loss(CommandPayload::EnchantRemove(EnchantRemoval {
                    confirm: money,
                    ..request
                }))
            }
            Err(EnchantRemovalError::Database(error)) => {
                internal_error("remove that enchant", error)
            }
            Err(error) => {
                debug!(%error, "enchant removal rejected");
                Reply::private(format!("Enchant: {error}."))
            }
        }
    }

    /// `/buy` without an item: what the Shop sells.
    async fn shop_list_reply(&self) -> Reply {
        match graphite_services::shop_goods_v1(self.store.pool()).await {
            Ok(rows) => {
                let goods: Vec<String> = rows
                    .into_iter()
                    .map(|(name, price, limited)| {
                        format!("{name} {price}{}", if limited { "*" } else { "" })
                    })
                    .collect();
                Reply::private(format!(
                    "**Shop** (Money each, * = weekly limit)\n{}\nEnchant Books, one of each kind and level a week: {}. Levels I to V cost 1, 1.75, 3, 5.25 and 9 times the 60000 base.\nBuy with `/buy item:<name> quantity:<number>`, for example `Efficiency II`.",
                    goods.join(", "),
                    graphite_services::shop_book_names().join(", ")
                ))
            }
            Err(error) => internal_error("read the Shop", error),
        }
    }

    async fn bait_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let selection = match payload {
            CommandPayload::Bait(Ok(selection)) => selection,
            CommandPayload::Bait(Err(message)) => return Reply::private(message),
            _ => None,
        };
        let pool = self.store.pool();
        if let Some(baits) = selection {
            let tx = match pool.begin().await {
                Ok(tx) => tx,
                Err(error) => {
                    error!(%error, "failed to begin the bait transaction");
                    return Reply::private("Unable to change your bait right now.");
                }
            };
            if let Err(error) = graphite_services::commit_bait_selection_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                &baits,
            )
            .await
            {
                debug!(%error, "bait selection rejected");
                return Reply::private(format!("Bait: {error}"));
            }
        }
        match graphite_services::bait_status_v1(pool, discord_user_id).await {
            Ok(status) => {
                let lines: Vec<String> = status
                    .iter()
                    .map(|entry| {
                        format!(
                            "{} {:?} Bait \u{d7}{}",
                            if entry.active { "[on]" } else { "[off]" },
                            entry.bait,
                            entry.owned
                        )
                    })
                    .collect();
                Reply::private(format!(
                    "{}\nEvery cast uses one of each bait that is on; a bait that runs out turns off. Buy with `/buy item:School Bait`, choose with `/bait use:school quality`, stop with `/bait use:none`.",
                    lines.join("\n")
                ))
            }
            Err(error) => {
                debug!(%error, "bait status rejected");
                Reply::private(format!("Bait: {error}"))
            }
        }
    }

    async fn fish_reply(
        &self,
        discord_user_id: u64,
        guild_id: Option<u64>,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Fish(Some(area)) = payload else {
            return Reply::private(
                "Unknown area. Use one of: starter_pool, river, lake, coast, deep_sea, abyss.",
            );
        };
        let mut tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the fishing transaction");
                return Reply::private("Unable to fish right now.");
            }
        };
        if let Some(guild) = guild_id
            && graphite_services::set_event_guild_context_v1(&mut tx, guild)
                .await
                .is_err()
        {
            return Reply::private("Unable to fish right now.");
        }
        match commit_supported_manual_fishing_cast_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            area,
        )
        .await
        {
            Ok(receipt) => match receipt.summary() {
                Some(summary) => {
                    let mut content = render_fish_summary(&summary);
                    match graphite_services::detached_baits_v1(
                        self.store.pool(),
                        summary.operation_id,
                    )
                    .await
                    {
                        Ok(detached) => {
                            for bait in detached {
                                content.push_str(&format!(
                                    "\nYou are out of {bait:?} Bait, so it was turned off."
                                ));
                            }
                        }
                        // The cast is committed; only the note is missing.
                        Err(error) => warn!(%error, "failed to read detached bait"),
                    }
                    Reply::public(content)
                }
                None => Reply::private(
                    "This cast was already committed earlier; its details are in your catch history.",
                ),
            },
            Err(error) => {
                debug!(%error, "manual fishing cast rejected");
                Reply::private(format!("You cannot fish right now: {error}"))
            }
        }
    }

    async fn pay_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Pay {
            recipient: Some(recipient),
            amount: Some(amount),
        } = payload
        else {
            return Reply::private(
                "Usage: /pay <user> <amount> (amount is a positive whole number).",
            );
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the pay transaction");
                return Reply::private("Unable to pay right now.");
            }
        };
        match commit_pay_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            recipient,
            amount,
        )
        .await
        {
            Ok(receipt) => {
                Reply::public(format!("You paid <@{recipient}> {} Money.", receipt.amount))
            }
            Err(error) => {
                debug!(%error, "pay rejected");
                Reply::private(format!("You cannot pay right now: {error}"))
            }
        }
    }

    async fn trip_reply(
        &self,
        machine: Machine,
        discord_user_id: u64,
        external_request_key: &str,
        request: AutomationRequest,
    ) -> Reply {
        let pool = self.store.pool();
        let command = if machine == Machine::Miner {
            "am"
        } else {
            "af"
        };
        let depth = match request {
            AutomationRequest::Start {
                depth: None,
                answer,
            } => match graphite_services::automation_target_v1(
                pool,
                discord_user_id,
                machine,
                answer.is_some(),
            )
            .await
            {
                Ok(depth) => depth,
                Err(error) => return Reply::private(format!("Automation: {error}")),
            },
            AutomationRequest::Start { depth, .. } => depth.unwrap_or(0),
            _ => 0,
        };
        let outcome = match request {
            AutomationRequest::Start { answer: None, .. } => {
                graphite_services::preview_automation_start_v1(
                    pool,
                    discord_user_id,
                    machine,
                    depth,
                )
                .await
                .map(|preview| render_automation_start(machine, command, &preview))
            }
            AutomationRequest::Start {
                answer: Some(answer),
                ..
            } => graphite_services::commit_automation_start_v1(
                pool,
                discord_user_id,
                external_request_key,
                machine,
                depth,
                answer,
            )
            .await
            .map(|trip| {
                format!(
                    "Left for {} cycles using {} Coal; `g {command} collect` in {} seconds.",
                    trip.cycles, trip.coal_used, trip.runtime_seconds
                )
            }),
            _ if machine == Machine::Fisher => match pool.begin().await {
                Ok(tx) => graphite_services::commit_fisher_collect_v1(
                    tx,
                    discord_user_id,
                    external_request_key,
                )
                .await
                .map(|receipt| {
                    format!(
                        "Collected {} fish and {} AEXP; {} fish still stored.",
                        receipt.delivered, receipt.activity_xp, receipt.remaining
                    )
                }),
                Err(error) => Err(error.into()),
            },
            _ => match pool.begin().await {
                Ok(tx) => graphite_services::commit_miner_collect_v1(
                    tx,
                    discord_user_id,
                    external_request_key,
                )
                .await
                .map(|receipt| {
                    let mut text = format!("Collected {} AEXP.", receipt.activity_xp);
                    for (key, quantity) in receipt.drops {
                        text.push_str(&format!("\n{key} ×{quantity}"));
                    }
                    text
                }),
                Err(error) => Err(error.into()),
            },
        };
        match outcome {
            Ok(text) => Reply::private(text),
            Err(error) => Reply::private(format!("Automation: {error}")),
        }
    }

    async fn automation_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        machine: Machine,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Automation(Some(request)) = payload else {
            return Reply::private(AUTOMATION_USAGE);
        };
        if matches!(
            request,
            AutomationRequest::Start { .. } | AutomationRequest::Collect
        ) {
            return self
                .trip_reply(machine, discord_user_id, &external_request_key, request)
                .await;
        }
        if let AutomationRequest::Tool(item_id) = request {
            let tx = match self.store.pool().begin().await {
                Ok(tx) => tx,
                Err(error) => {
                    error!(%error, "failed to begin the automation tool transaction");
                    return Reply::private("Automation is unavailable right now.");
                }
            };
            return match graphite_services::commit_automation_tool_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                machine,
                item_id,
            )
            .await
            {
                Ok(receipt) => Reply::private(match receipt.installed {
                    Some(id) => format!("Installed `{id}`."),
                    None => "Tool returned to the Tool Locker.".to_owned(),
                }),
                Err(error) => Reply::private(format!("Tool change failed: {error}")),
            };
        }
        if let AutomationRequest::Fuel(delta) = request {
            let tx = match self.store.pool().begin().await {
                Ok(tx) => tx,
                Err(error) => {
                    error!(%error, "failed to begin the automation fuel transaction");
                    return Reply::private("Automation is unavailable right now.");
                }
            };
            return match graphite_services::commit_automation_fuel_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                machine,
                delta,
            )
            .await
            {
                Ok(receipt) => Reply::private(format!(
                    "Hopper: {}/{} Coal.",
                    receipt.coal_after,
                    graphite_services::AUTOMATION_HOPPER_CAPACITY
                )),
                Err(error) => Reply::private(format!("Fuel change failed: {error}")),
            };
        }
        let AutomationRequest::Buy { purchase, confirm } = request else {
            return match graphite_services::load_machine(
                self.store.pool(),
                discord_user_id,
                machine,
            )
            .await
            {
                Ok(view) => {
                    let reply = Reply::private(render_machine(machine, &view));
                    let next = |request| CommandPayload::Automation(Some(request));
                    let style = serenity::all::ButtonStyle::Primary;
                    if view.trip.is_some() {
                        reply.choice("Collect", style, next(AutomationRequest::Collect))
                    } else if view.unlocked {
                        let start = AutomationRequest::Start {
                            depth: None,
                            answer: None,
                        };
                        reply.choice("Start", style, next(start))
                    } else {
                        let unlock = AutomationRequest::Buy {
                            purchase: AutomationPurchase::Unlock,
                            confirm: None,
                        };
                        reply.choice("Unlock", style, next(unlock))
                    }
                }
                Err(error) => Reply::private(format!("Automation unavailable: {error}")),
            };
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the automation transaction");
                return Reply::private("Automation is unavailable right now.");
            }
        };
        // A preview confirms price 0, which never matches, so nothing is committed.
        match graphite_services::commit_automation_purchase_v1(
            tx,
            discord_user_id,
            &external_request_key,
            machine,
            purchase,
            confirm.unwrap_or(0),
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "Purchased for {} AEXP (level {} -> {}). AEXP left: {}.",
                receipt.quote.cost,
                receipt.quote.level_before,
                receipt.quote.level_after,
                receipt.activity_xp_after
            )),
            Err(graphite_services::AutomationError::CostChanged { cost }) => Reply::private(
                format!("Price: {cost} AEXP. Repeat the command with confirm = {cost} to buy."),
            )
            .confirm(CommandPayload::Automation(Some(AutomationRequest::Buy {
                purchase,
                confirm: Some(cost),
            }))),
            Err(error) => {
                debug!(%error, "automation purchase rejected");
                Reply::private(format!("Purchase failed: {error}"))
            }
        }
    }

    async fn forge_reply(
        &self,
        discord_user_id: u64,
        guild_id: Option<u64>,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Forge(Some(request)) = payload else {
            return Reply::private(FORGE_USAGE);
        };
        if let ForgeRequest::Craft {
            tier,
            slot,
            confirm: None,
        } = request
        {
            return match graphite_services::forge_recipe(tier, slot) {
                Ok(recipe) => Reply::private(render_forge_preview(&recipe)).confirm(
                    CommandPayload::Forge(Some(ForgeRequest::Craft {
                        tier,
                        slot,
                        confirm: Some(recipe.cost.money_cost),
                    })),
                ),
                Err(error) => Reply::private(format!("Forge: {error}")),
            };
        }
        if request == (ForgeRequest::Portal { confirmed: false }) {
            return Reply::private(format!(
                "Nether Portal: {} Obsidian from your Item Bag. It unlocks every Nether depth for this account, permanently and in every server. You pay once. Use `forge portal confirm` to build it.",
                graphite_services::NETHER_PORTAL_OBSIDIAN
            ))
            .confirm(CommandPayload::Forge(Some(ForgeRequest::Portal {
                confirmed: true,
            })));
        }
        let mut tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the forge transaction");
                return Reply::private("The Forge is unavailable right now.");
            }
        };
        if let Some(guild) = guild_id
            && graphite_services::set_event_guild_context_v1(&mut tx, guild)
                .await
                .is_err()
        {
            return Reply::private("The Forge is unavailable right now.");
        }
        let result = match request {
            ForgeRequest::Alloy { name, batches } => {
                let result = graphite_services::commit_alloy_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    name,
                    batches,
                )
                .await;
                return conversion_reply("Forged", "forge that", result);
            }
            ForgeRequest::Advanced(action) => {
                return match graphite_services::commit_advanced_forge_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    action,
                )
                .await
                {
                    Ok(receipt) => Reply::private(match receipt.ready_at_unix {
                        Some(ready) => format!(
                            "Working on `{}`. Ready <t:{ready}:R>; then use `forge collect`.",
                            receipt.output_key
                        ),
                        None if receipt.succeeded => format!("Collected `{}`.", receipt.output_key),
                        None => format!("`{}` failed; the inputs are gone.", receipt.output_key),
                    }),
                    Err(error @ graphite_services::AdvancedForgeError::Quote { .. }) => {
                        let confirmed = match action {
                            AdvancedForgeAction::Craft { recipe, .. } => {
                                AdvancedForgeAction::Craft {
                                    recipe,
                                    confirmed: true,
                                }
                            }
                            AdvancedForgeAction::Promote { item_id, .. } => {
                                AdvancedForgeAction::Promote {
                                    item_id,
                                    confirmed: true,
                                }
                            }
                            AdvancedForgeAction::Collect => AdvancedForgeAction::Collect,
                        };
                        Reply::private(format!("Forge: {error}")).confirm(CommandPayload::Forge(
                            Some(ForgeRequest::Advanced(confirmed)),
                        ))
                    }
                    Err(error) => {
                        debug!(%error, "advanced forge request rejected");
                        Reply::private(format!("Forge: {error}"))
                    }
                };
            }
            ForgeRequest::Portal { .. } => {
                return match graphite_services::commit_nether_portal_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                )
                .await
                {
                    Ok(_) => Reply::private(
                        "The Nether Portal is open. `/mine` now accepts the Nether depths.",
                    ),
                    Err(error) => {
                        debug!(%error, "nether portal request rejected");
                        Reply::private(format!("Forge: {error}"))
                    }
                };
            }
            ForgeRequest::Claim => graphite_services::commit_forge_claim_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
            )
            .await
            .map(|receipt| {
                receipt
                    .items
                    .iter()
                    .map(|item| {
                        format!(
                            "Forged `{}` (roll {:.1}%) -> Tool Locker, id `{}`",
                            item.definition_key,
                            f64::from(item.creation_roll) / 10_000.0,
                            item.item_instance_id
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
            ForgeRequest::Craft {
                tier,
                slot,
                confirm,
            } => graphite_services::commit_forge_start_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                tier,
                slot,
                confirm.unwrap_or(0),
            )
            .await
            .map(|receipt| {
                format!(
                    "Forging `{}`. Ready <t:{}:R>; then use `forge claim`.",
                    receipt.definition_key, receipt.ready_at_unix
                )
            }),
        };
        match result {
            Ok(text) => Reply::private(text),
            Err(error) => {
                debug!(%error, "forge request rejected");
                Reply::private(format!("Forge failed: {error}"))
            }
        }
    }

    async fn repair_reply(
        &self,
        discord_user_id: u64,
        guild_id: Option<u64>,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Repair(Some(action)) = payload else {
            return Reply::private(REPAIR_USAGE);
        };
        let mut tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the repair transaction");
                return Reply::private("Repair is unavailable right now.");
            }
        };
        if let Some(guild) = guild_id
            && graphite_services::set_event_guild_context_v1(&mut tx, guild)
                .await
                .is_err()
        {
            return Reply::private("Repair is unavailable right now.");
        }
        match graphite_services::commit_repair_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            action,
        )
        .await
        {
            Ok(receipt) => Reply::private(match (action, receipt.ready_at_unix) {
                (_, Some(ready)) => {
                    format!("Repair started. Ready <t:{ready}:R>; then use `repair claim`.")
                }
                (RepairAction::Claim, None) if receipt.refunded_units > 0 => format!(
                    "Repaired {} item(s), back in the Tool Locker. Mosaic returned {} material.",
                    receipt.item_ids.len(),
                    receipt.refunded_units
                ),
                (RepairAction::Cancel { .. }, None) => format!(
                    "Repair cancelled; {} material returned.",
                    receipt.refunded_units
                ),
                _ => format!(
                    "Repaired {} item(s), back in the Tool Locker.",
                    receipt.item_ids.len()
                ),
            }),
            // A preview confirms cost 0, which never matches, so nothing is committed.
            Err(error @ graphite_services::RepairError::Quote { money, .. }) => {
                let reply = Reply::private(error.to_string());
                match action {
                    RepairAction::Start { item_id, .. } => {
                        reply.confirm(CommandPayload::Repair(Some(RepairAction::Start {
                            item_id,
                            confirmed_money_cost: money,
                        })))
                    }
                    _ => reply,
                }
            }
            Err(error) => {
                debug!(%error, "repair request rejected");
                Reply::private(format!("Repair failed: {error}"))
            }
        }
    }

    async fn slot_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Slot(Some((item_id, family, money))) = payload else {
            return Reply::private(SLOT_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the slot transaction");
                return Reply::private("Slot unlocking is unavailable right now.");
            }
        };
        match graphite_services::commit_slot_orb_attempt_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            item_id,
            family,
            money,
        )
        .await
        {
            Ok(receipt) if receipt.succeeded => Reply::private(format!(
                "Slot #{} unlocked. Spent {} Money.",
                receipt.slot, receipt.money_spent
            )),
            Ok(receipt) => Reply::private(format!(
                "The Orb failed. Spent {} Money; the gear is unchanged.",
                receipt.money_spent
            )),
            Err(
                error @ graphite_services::SlotOrbAttemptError::ConfirmationRequired {
                    money, ..
                },
            ) => Reply::private(format!("Slot unlock failed: {error}"))
                .confirm(CommandPayload::Slot(Some((item_id, family, money)))),
            Err(error) => {
                debug!(%error, "slot request rejected");
                Reply::private(format!("Slot unlock failed: {error}"))
            }
        }
    }

    async fn master_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Words(words) = payload else {
            return Reply::private(MASTER_USAGE);
        };
        let Some(action) = parse_master_request(&words) else {
            return Reply::private(MASTER_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("use the EXP Shop", error),
        };
        match graphite_services::commit_master_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            action,
        )
        .await
        {
            Ok(receipt) => Reply::private(match (action, receipt.book_id) {
                (MasterAction::Buy, Some(book)) => format!(
                    "Bought a Master I book `{book}` for {} Activity EXP.{}",
                    receipt.activity_xp_spent,
                    if receipt.book_pending {
                        " Your Item Bag is full, so it waits for space."
                    } else {
                        " Put it on gear with `/enchant`."
                    }
                ),
                (MasterAction::Repair { .. }, _) => format!(
                    "Fully repaired ({} durability). Repairs left in Master: {}.",
                    receipt.durability_restored, receipt.level
                ),
                _ => format!(
                    "Raised to Master II for {} Activity EXP. It holds 2 full repairs.",
                    receipt.activity_xp_spent
                ),
            }),
            Err(error) => {
                debug!(%error, "master request rejected");
                Reply::private(format!("Master: {error}"))
            }
        }
    }

    async fn reroll_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Words(words) = payload else {
            return Reply::private(REROLL_USAGE);
        };
        let words: Vec<&str> = words.split_ascii_whitespace().collect();
        let request = match words.as_slice() {
            [item] => item.parse().ok().map(|item| (item, 0)),
            [item, money] => item.parse().ok().zip(money.parse().ok()),
            _ => None,
        };
        let Some((item_id, money)) = request else {
            return Reply::private(REROLL_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => return internal_error("reroll that item", error),
        };
        match graphite_services::commit_reroll_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            item_id,
            money,
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "New stat roll: {:.2}% (was {:.2}%). Spent {} Money; Carving is used up.",
                f64::from(receipt.new_roll) / 10_000.0,
                f64::from(receipt.old_roll) / 10_000.0,
                receipt.money_spent
            )),
            Err(error @ graphite_services::RerollError::Quote { money, .. }) => {
                Reply::private(format!("Reroll: {error}"))
                    .confirm_loss(CommandPayload::Words(format!("{item_id} {money}")))
            }
            Err(error) => {
                debug!(%error, "reroll request rejected");
                Reply::private(format!("Reroll: {error}"))
            }
        }
    }

    async fn combine_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Combine(Some(action)) = payload else {
            return Reply::private(COMBINE_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the combine transaction");
                return Reply::private("Book combining is unavailable right now.");
            }
        };
        match graphite_services::commit_enchant_combine_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            action,
        )
        .await
        {
            Ok(receipt) => Reply::private(match receipt.result_book_id {
                Some(id) => format!(
                    "Success: {} {} book `{id}`.",
                    enchant_name(&receipt.enchant_key),
                    receipt.target_level
                ),
                None => format!(
                    "The combine failed and destroyed {} book(s). Fees are not refunded.",
                    receipt.destroyed_book_ids.len()
                ),
            }),
            Err(
                error @ graphite_services::EnchantCombineError::ConfirmationRequired {
                    money, ..
                },
            ) => Reply::private(format!("Combine: {error}")).confirm_loss(CommandPayload::Combine(
                Some(EnchantCombineAction {
                    confirmed_money: money,
                    ..action
                }),
            )),
            Err(error) => {
                debug!(%error, "combine request rejected");
                Reply::private(format!("Combine failed: {error}"))
            }
        }
    }

    async fn enchant_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let (book_id, item_id, top_up) = match payload {
            CommandPayload::Enchant(Some(request)) => request,
            CommandPayload::EnchantRemove(request) => {
                return self
                    .enchant_remove_reply(discord_user_id, external_request_key, request)
                    .await;
            }
            _ => return Reply::private(ENCHANT_USAGE),
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the enchant transaction");
                return Reply::private("Enchanting is unavailable right now.");
            }
        };
        match graphite_services::commit_enchant_book_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            book_id,
            item_id,
            top_up,
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "Applied {} {} to the item. The book was consumed.",
                enchant_name(&receipt.enchant_key),
                receipt.level
            )),
            Err(error @ graphite_services::EnchantBookError::TopUpRequired { money }) => {
                Reply::private(format!("Enchant: {error}."))
                    .confirm(CommandPayload::Enchant(Some((book_id, item_id, money))))
            }
            Err(error) => {
                debug!(%error, "enchant request rejected");
                Reply::private(format!("Enchant failed: {error}"))
            }
        }
    }

    async fn smelt_reply(
        &self,
        discord_user_id: u64,
        guild_id: Option<u64>,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Smelt(Some(action)) = payload else {
            return Reply::private(SMELT_USAGE);
        };
        let mut tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the smelt transaction");
                return Reply::private("Smelting is unavailable right now.");
            }
        };
        if let Some(guild) = guild_id
            && graphite_services::set_event_guild_context_v1(&mut tx, guild)
                .await
                .is_err()
        {
            return Reply::private("Smelting is unavailable right now.");
        }
        match graphite_services::commit_smelt_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            &action,
        )
        .await
        {
            Ok(receipt) => Reply::private(match receipt.ready_at_unix {
                Some(ready) => format!(
                    "Smelting {} x `{}`. Ready <t:{ready}:R>; then use `smelt claim`.",
                    receipt.units, receipt.output_key
                ),
                None => format!(
                    "Received {} x `{}` and {} AEXP. Returned: {} raw, {} fuel.",
                    receipt.units,
                    receipt.output_key,
                    receipt.activity_xp,
                    receipt.returned_raw,
                    receipt.returned_fuel
                ),
            }),
            Err(error) => {
                debug!(%error, "smelt request rejected");
                Reply::private(format!("Smelting failed: {error}"))
            }
        }
    }

    async fn upgrade_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Upgrade(Some(action)) = payload else {
            return Reply::private(UPGRADE_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the upgrade transaction");
                return Reply::private("Upgrading is unavailable right now.");
            }
        };
        match graphite_services::commit_upgrade_attempt_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            action,
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "Upgrade to +{} {}. The item is now +{}. Spent {} Money.",
                receipt.target_level,
                match receipt.downgrade_prevented_by {
                    _ if receipt.succeeded => "succeeded",
                    _ if receipt.downgraded => "failed and lost one level",
                    Some(DowngradePrevention::ProtectionOrb) => {
                        "failed; the Protection Orb stopped a downgrade"
                    }
                    Some(DowngradePrevention::Stabilize) => {
                        "failed; Stabilize stopped a downgrade and lost one level"
                    }
                    None => "failed",
                },
                receipt.new_level,
                receipt.money_spent
            )),
            Err(error @ graphite_services::UpgradeAttemptError::Quote { target, money, .. }) => {
                Reply::private(format!("Upgrade: {error}")).confirm(CommandPayload::Upgrade(Some(
                    UpgradeAttemptAction {
                        confirmed_target_level: target,
                        confirmed_money_cost: money,
                        ..action
                    },
                )))
            }
            Err(error) => {
                debug!(%error, "upgrade request rejected");
                Reply::private(format!("Upgrade: {error}"))
            }
        }
    }

    async fn bind_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Bind(Some((item_id, confirmed))) = payload else {
            return Reply::private(BIND_USAGE);
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the bind transaction");
                return Reply::private("SoulBind is unavailable right now.");
            }
        };
        match graphite_services::commit_soulbind_bind_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            item_id,
            confirmed,
        )
        .await
        {
            Ok(receipt) => Reply::private(format!(
                "Item SoulBound for {} Money. It now survives death as Broken.",
                receipt.money_spent
            )),
            Err(error @ graphite_services::SoulBindBindError::Quote { money, .. }) => {
                Reply::private(format!("SoulBind: {error}"))
                    .confirm(CommandPayload::Bind(Some((item_id, money))))
            }
            Err(error) => {
                debug!(%error, "bind request rejected");
                Reply::private(format!("SoulBind: {error}"))
            }
        }
    }

    async fn rebirth_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        if !matches!(payload, CommandPayload::Rebirth(true)) {
            return Reply::private(
                "Rebirth needs Account Level 200 and resets Account XP to Level 1. Activity EXP is kept. Use `g rebirth confirm`.",
            )
            .confirm_loss(CommandPayload::Rebirth(true));
        }
        match graphite_progression::ProgressionService::new(self.store.clone())
            .rebirth(discord_user_id, &external_request_key)
            .await
        {
            Ok(receipt) => Reply::private(format!("Rebirth {} complete.", receipt.rebirth_count)),
            Err(error) => {
                debug!(%error, "rebirth request rejected");
                Reply::private(format!("Rebirth: {error}"))
            }
        }
    }

    async fn minigame_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Minigame(Some(input)) = payload else {
            return Reply::private(MINIGAME_USAGE);
        };
        if matches!(input, MinigameRequest::Records) {
            let pool = self.store.pool();
            return match graphite_services::minigame_records_v1(pool, discord_user_id).await {
                Ok(records) => Reply::private(render_records(&records)),
                Err(error) => internal_error("read your records", error),
            };
        }
        if graphite_services::minigames_paused() {
            return Reply::private(PAUSED);
        }
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the minigame transaction");
                return Reply::private("Unable to play right now.");
            }
        };
        let outcome = match input {
            MinigameRequest::Records => return Reply::private(MINIGAME_USAGE),
            MinigameRequest::Math(input) => graphite_services::commit_math_rush_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                input,
            )
            .await
            .map(|receipt| render_math_rush(&receipt))
            .map_err(|error| format!("Math Rush: {error}")),
            MinigameRequest::Wordle(input) => graphite_services::commit_wordle_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                input,
            )
            .await
            .map(|receipt| render_wordle(&receipt, "g mg <word>"))
            .map_err(|error| format!("Wordle: {error}")),
            MinigameRequest::Typing(input, as_text) => {
                match graphite_services::commit_typing_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    input,
                )
                .await
                {
                    Ok(receipt) => {
                        let picture = if as_text {
                            None
                        } else {
                            typing_picture(&receipt)
                        };
                        if picture.is_some() {
                            let mut reply = Reply::public(format!(
                                "Type the text in the picture within {} s with `g mg type <text>`, one space between words. Cannot read pictures? `g mg typing text` shows it as text.",
                                receipt.seconds
                            ));
                            reply.picture = picture;
                            return reply;
                        }
                        Ok(render_typing(&receipt))
                    }
                    Err(error) => Err(format!("Typing Race: {error}")),
                }
            }
            MinigameRequest::DailyHangman(input) => {
                graphite_services::commit_daily_hangman_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    input,
                )
                .await
                .map(|receipt| render_hangman(&receipt))
                .map_err(|error| format!("Daily Hangman: {error}"))
            }
            MinigameRequest::DailyGuessr(input) => {
                graphite_services::commit_daily_guessr_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    input,
                )
                .await
                .map(|receipt| render_daily_guessr(&receipt))
                .map_err(|error| format!("Daily Guessr: {error}"))
            }
            MinigameRequest::DailyWordle(input) => {
                graphite_services::commit_daily_wordle_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    input,
                )
                .await
                .map(|receipt| render_wordle(&receipt, "g mg daily <word>"))
                .map_err(|error| format!("Daily Wordle: {error}"))
            }
            MinigameRequest::GuessrStreak(input) => {
                graphite_services::commit_guessr_streak_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    input,
                )
                .await
                .map(|receipt| render_streak(&receipt))
                .map_err(|error| format!("Guessr Streak: {error}"))
            }
            MinigameRequest::Guessr(input) => graphite_services::commit_guessr_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                input,
            )
            .await
            .map(|receipt| render_guessr(&receipt))
            .map_err(|error| format!("Guessr: {error}")),
            MinigameRequest::Trivia(input) => graphite_services::commit_trivia_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                input,
            )
            .await
            .map(|receipt| render_trivia(&receipt))
            .map_err(|error| format!("Trivia: {error}")),
            MinigameRequest::Hangman(input) => graphite_services::commit_hangman_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                input,
            )
            .await
            .map(|receipt| render_hangman(&receipt))
            .map_err(|error| format!("Hangman: {error}")),
        };
        match outcome {
            Ok(text) => Reply::public(text),
            Err(error) => {
                debug!(%error, "minigame rejected");
                Reply::private(error)
            }
        }
    }

    async fn clan_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Clan(Some(request)) = payload else {
            return Reply::private(CLAN_USAGE);
        };
        let ClanRequest::Act(action) = request else {
            return match graphite_services::load_clan(self.store.pool(), discord_user_id).await {
                Ok(Some(view)) => Reply::private(render_clan(&view)),
                Ok(None) => Reply::private(format!("You are not in a clan. {CLAN_USAGE}")),
                Err(error) => Reply::private(format!("Clan unavailable: {error}")),
            };
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the clan transaction");
                return Reply::private("Clans are unavailable right now.");
            }
        };
        match graphite_services::commit_clan_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            &action,
        )
        .await
        {
            Ok(receipt) if receipt.pending => Reply::private("Sent; waiting for the other side."),
            Ok(_) => Reply::private("Clan updated."),
            Err(error) => {
                debug!(%error, "clan request rejected");
                Reply::private(format!("Clan request failed: {error}"))
            }
        }
    }

    async fn trade_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Trade(Some(request)) = payload else {
            return Reply::private(TRADE_USAGE);
        };
        let mut header = String::new();
        if let TradeRequest::Act(action) = request {
            let tx = match self.store.pool().begin().await {
                Ok(tx) => tx,
                Err(error) => {
                    error!(%error, "failed to begin the trade transaction");
                    return Reply::private("Trading is unavailable right now.");
                }
            };
            match graphite_services::commit_trade_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                &action,
            )
            .await
            {
                Ok(receipt) if receipt.committed => {
                    return Reply::public(format!(
                        "Trade completed. Your fee: {} Money.",
                        receipt.fee
                    ));
                }
                Ok(receipt) if receipt.cancelled => {
                    return Reply::public("Trade cancelled; escrow returned.");
                }
                Ok(_) => header = "Trade updated.\n".to_owned(),
                Err(error) => {
                    debug!(%error, "trade request rejected");
                    return Reply::private(format!("Trade request failed: {error}"));
                }
            }
        }
        match graphite_services::load_trade(self.store.pool(), discord_user_id).await {
            // Public so the partner sees the exact offer and revision being confirmed.
            Ok(Some(view)) => {
                let mut reply = Reply::public(format!("{header}{}", render_trade(&view)));
                let next = |action| CommandPayload::Trade(Some(TradeRequest::Act(action)));
                let mine = view
                    .sides
                    .iter()
                    .find(|side| side.discord_user_id == discord_user_id);
                if let Some(mine) = mine
                    && !view.expired
                {
                    if !mine.locked {
                        reply = reply.choice(
                            "Lock",
                            serenity::all::ButtonStyle::Primary,
                            next(TradeAction::Lock),
                        );
                    } else if !mine.confirmed && view.sides.iter().all(|side| side.locked) {
                        reply = reply.confirm(next(TradeAction::Confirm {
                            revision: view.revision,
                        }));
                    }
                }
                reply.choice(
                    "Cancel trade",
                    serenity::all::ButtonStyle::Danger,
                    next(TradeAction::Cancel),
                )
            }
            Ok(None) => Reply::private(format!("You have no open trade. {TRADE_USAGE}")),
            Err(error) => {
                debug!(%error, "trade status rejected");
                Reply::private(format!("Trade request failed: {error}"))
            }
        }
    }

    async fn market_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Market(Some(request)) = payload else {
            return Reply::private(MARKET_USAGE);
        };
        // Reading takes a connection of its own, so it must not hold a transaction meanwhile.
        let read = match &request {
            MarketRequest::Browse(item) => Some(
                graphite_services::browse_market(
                    self.store.pool(),
                    discord_user_id,
                    item.as_deref(),
                )
                .await
                .map(|listings| render_listings(item.as_deref(), &listings)),
            ),
            MarketRequest::History => Some(
                graphite_services::market_history_v1(self.store.pool(), discord_user_id)
                    .await
                    .map(|deals| render_deals(&deals)),
            ),
            _ => None,
        };
        if let Some(read) = read {
            return market_answer(read);
        }
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the Market transaction");
                return Reply::private("The Market is unavailable right now.");
            }
        };
        let result = match request {
            MarketRequest::Browse(_) | MarketRequest::History => {
                return Reply::private(MARKET_USAGE);
            }
            MarketRequest::List {
                item,
                quantity,
                unit_price,
            } => graphite_services::commit_market_list_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                &item,
                quantity,
                unit_price,
            )
            .await
            .map(|receipt| {
                format!(
                    "Listed #{}: {} x{} at {} Money each. Listing fee: {} Money. The Market keeps 2.25% of every sale.",
                    receipt.number,
                    receipt.content_key,
                    receipt.quantity,
                    receipt.unit_price,
                    receipt.fee
                )
            }),
            MarketRequest::Buy { number, quantity } => {
                graphite_services::commit_market_buy_request_v1(
                    tx,
                    discord_user_id,
                    &external_request_key,
                    number,
                    quantity,
                )
                .await
                .map(|receipt| {
                    format!(
                        "Bought {} x{} from listing #{} for {} Money. Wallet: {}.",
                        receipt.content_key,
                        receipt.quantity,
                        receipt.number,
                        receipt.total,
                        receipt.wallet_after
                    )
                })
            }
            MarketRequest::Cancel(number) => graphite_services::commit_market_cancel_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                number,
            )
            .await
            .map(|receipt| {
                format!(
                    "{} listing #{}: {} x{} returned. Fee: {} Money.",
                    if receipt.expired {
                        "Reclaimed expired"
                    } else {
                        "Cancelled"
                    },
                    receipt.number,
                    receipt.content_key,
                    receipt.returned,
                    receipt.fee
                )
            }),
        };
        market_answer(result)
    }

    /// Everybody's place, of the whole bot or one server. Sorting many players is expensive, so
    /// a long list is kept for a minute.
    async fn places(&self, guild: Option<u64>) -> Option<Arc<Places>> {
        const LONG: usize = 2_000;
        let pool = self.store.pool();
        let key = guild.unwrap_or(0);
        let fresh = |at: &std::time::Instant, places: &Places| {
            let life = if places.players() < LONG { 1 } else { 60 };
            at.elapsed() < Duration::from_secs(life)
        };
        let cached = || {
            let boards = self.boards.lock().ok()?;
            let (at, places) = boards.get(&key)?;
            fresh(at, places).then(|| places.clone())
        };
        self.boards_refresh
            .get(key, cached, async {
                let places = graphite_services::load_leaderboard_snapshot(pool, guild).await?;
                let places = Arc::new(places);
                if let Ok(mut boards) = self.boards.lock() {
                    boards.retain(|_, (at, places)| fresh(at, places));
                    boards.insert(key, (std::time::Instant::now(), places.clone()));
                }
                Ok::<_, graphite_services::PlayerStatsError>(places)
            })
            .await
    }

    async fn leaderboard_reply(
        &self,
        discord_user_id: u64,
        guild_id: Option<u64>,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Leaderboard(Some(board)) = payload else {
            return Reply::private("Usage: `g leaderboard [global|server|hide|show]`.");
        };
        let guild = match (board, guild_id) {
            (LeaderboardRequest::Server, None) => {
                return Reply::private("The server leaderboard is shown inside a server.");
            }
            (LeaderboardRequest::Server, guild) => guild,
            _ => None,
        };
        if let LeaderboardRequest::Hide(hidden) = board {
            return match graphite_services::set_leaderboard_hidden(
                self.store.pool(),
                discord_user_id,
                hidden,
            )
            .await
            {
                Ok(()) if hidden => Reply::private("You are now hidden from public leaderboards."),
                Ok(()) => Reply::private("You are now listed on public leaderboards."),
                Err(error) => Reply::private(format!("Leaderboard unavailable: {error}")),
            };
        }
        let Some(places) = self.places(guild).await else {
            return Reply::private("The leaderboard is unavailable right now.");
        };
        match graphite_services::leaderboard_for(self.store.pool(), discord_user_id, &places).await
        {
            Ok(board) => {
                let mut content = String::from(if guild.is_some() {
                    "**Account level leaderboard of this server**"
                } else {
                    "**Account level leaderboard**"
                });
                for entry in &board.entries {
                    content.push_str(&format!(
                        "\n#{} <@{}> — Rebirth {}, Lv {} ({} XP)",
                        entry.rank,
                        entry.discord_user_id,
                        entry.rebirth_count,
                        entry.account_level,
                        entry.account_xp
                    ));
                }
                content.push_str(&format!(
                    "\nYour rank: #{}{}",
                    board.viewer_rank,
                    if board.viewer_hidden { " (hidden)" } else { "" }
                ));
                Reply::private(content)
            }
            Err(error) => {
                debug!(%error, "leaderboard rejected");
                Reply::private(format!("Leaderboard unavailable: {error}"))
            }
        }
    }

    async fn quest_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        guild_id: Option<u64>,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Quests(Some(request)) = payload else {
            return Reply::private(QUEST_USAGE);
        };
        let request = match request {
            QuestRequest::Coop(action) => {
                return self
                    .coop_reply(discord_user_id, external_request_key, action)
                    .await;
            }
            QuestRequest::World => return self.world_objective_reply().await,
            QuestRequest::Server { claim } => {
                return self
                    .guild_quest_reply(discord_user_id, external_request_key, guild_id, claim)
                    .await;
            }
            own => own,
        };
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the quest transaction");
                return Reply::private("Unable to open quests right now.");
            }
        };
        let result = match request {
            QuestRequest::View => {
                match graphite_services::load_quest_boards_v1(tx, discord_user_id).await {
                    Ok(quests) => graphite_services::daily_quest_streak_v1(
                        self.store.pool(),
                        discord_user_id,
                    )
                    .await
                    .map(|streak| {
                        format!("Daily streak: {streak} day(s).\n{}", render_quests(&quests))
                    }),
                    Err(error) => Err(error),
                }
            }
            QuestRequest::Claim => graphite_services::commit_quest_claim_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
            )
            .await
            .map(|receipt| {
                let containers: String = receipt
                    .containers
                    .iter()
                    .map(|(item, quantity)| format!(" +{quantity} `{item}` (`/open`)."))
                    .collect();
                format!(
                    "Claimed {} quest(s): {} Money, {} Activity EXP, {} Account XP.{}{containers} Wallet: {}.",
                    receipt.quests_claimed,
                    receipt.money,
                    receipt.activity_xp,
                    receipt.account_xp,
                    if receipt.level_money_reward > 0 {
                        format!(" Level reward: {} Money.", receipt.level_money_reward)
                    } else {
                        String::new()
                    },
                    receipt.wallet_after
                )
            }),
            QuestRequest::Reroll(board, slot) => graphite_services::commit_quest_reroll_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
                board,
                slot,
            )
            .await
            .map(|receipt| {
                format!(
                    "Rerolled for {} Money. New quest: [{}] {} 0/{}.",
                    receipt.cost,
                    receipt.difficulty,
                    quest_objective(&receipt.template),
                    receipt.goal
                )
            }),
            QuestRequest::Coop(_) | QuestRequest::World | QuestRequest::Server { .. } => {
                return Reply::private(QUEST_USAGE);
            }
        };
        match result {
            Ok(content) => Reply::private(content),
            Err(error) => {
                debug!(%error, "quest request rejected");
                Reply::private(format!("Quest request failed: {error}"))
            }
        }
    }

    async fn buy_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Buy { item, quantity } = payload else {
            return self.shop_list_reply().await;
        };
        if item.trim().is_empty() {
            return self.shop_list_reply().await;
        }
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the Shop purchase transaction");
                return Reply::private("Unable to buy right now.");
            }
        };
        match graphite_services::commit_shop_buy_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            &item,
            quantity.unwrap_or(1),
        )
        .await
        {
            Ok(receipt) => Reply::public(format!(
                "Bought {} x{} at {} Money each for {} Money.{}{}",
                receipt.content_key,
                receipt.quantity,
                receipt.unit_price,
                receipt.total,
                receipt
                    .book_id
                    .map(|id| format!(" Book id `{id}`."))
                    .unwrap_or_default(),
                if receipt.delivered_pending {
                    " Your Item Bag is full: the items wait in pending delivery."
                } else {
                    ""
                }
            )),
            Err(error) => {
                debug!(%error, "Shop purchase rejected");
                Reply::private(format!("You cannot buy that: {error}"))
            }
        }
    }

    async fn sell_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Sell { item, quantity } = payload else {
            return Reply::private(
                "Usage: `/sell <item> [quantity]` or `g sell <item> [quantity|all]`.",
            );
        };
        if item.trim().is_empty() {
            return Reply::private(
                "Usage: `/sell <item> [quantity]` or `g sell <item> [quantity|all]`.",
            );
        }
        let wants_catch = matches!(
            item.trim().to_ascii_lowercase().as_str(),
            "catch" | "fish" | "catchbag" | "catch bag"
        );
        if wants_catch {
            let tx = match self.store.pool().begin().await {
                Ok(tx) => tx,
                Err(error) => {
                    error!(%error, "failed to begin the catch sale transaction");
                    return Reply::private("Unable to sell right now.");
                }
            };
            return match graphite_services::commit_catch_sale_request_v1(
                tx,
                discord_user_id,
                &external_request_key,
            )
            .await
            {
                Ok(receipt) => Reply::public(format!(
                    "Sold {} fish for {} Money.",
                    receipt.fish_sold, receipt.total
                )),
                Err(error) => {
                    debug!(%error, "catch sale rejected");
                    Reply::private(format!("You cannot sell that: {error}"))
                }
            };
        }
        let tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the NPC sale transaction");
                return Reply::private("Unable to sell right now.");
            }
        };
        match graphite_services::commit_npc_sale_request_v1(
            tx,
            discord_user_id,
            &external_request_key,
            &item,
            quantity,
        )
        .await
        {
            Ok(receipt) => Reply::public(format!(
                "Sold {} x{} at {} Money each for {} Money.",
                receipt.content_key, receipt.quantity, receipt.unit_price, receipt.total
            )),
            Err(error) => {
                debug!(%error, "NPC sale rejected");
                Reply::private(format!("You cannot sell that: {error}"))
            }
        }
    }

    async fn mine_reply(
        &self,
        discord_user_id: u64,
        guild_id: Option<u64>,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::Mine(Some(depth)) = payload else {
            return Reply::private(
                "Unknown depth. Use one of: surface, shallow, upper_cavern, dripstone_cavern, cavern, lower_cavern, deep_cavern, crystal_depths, diamond_shelf, diamond_depths, obsidian_chasm; in the Nether: nether_fringe, basalt_depths, nether_depths, ancient_depths, abyssal_depths.",
            );
        };
        let mut tx = match self.store.pool().begin().await {
            Ok(tx) => tx,
            Err(error) => {
                error!(%error, "failed to begin the mining transaction");
                return Reply::private("Unable to mine right now.");
            }
        };
        if let Some(guild) = guild_id
            && graphite_services::set_event_guild_context_v1(&mut tx, guild)
                .await
                .is_err()
        {
            return Reply::private("Unable to mine right now.");
        }
        match commit_manual_mining_request_v1(tx, discord_user_id, &external_request_key, depth)
            .await
        {
            Ok(receipt) => Reply::public(render_mine_receipt(&receipt)),
            Err(error) => {
                debug!(%error, "manual mining expedition rejected");
                Reply::private(format!("You cannot mine right now: {error}"))
            }
        }
    }

    async fn unbind_reply(
        &self,
        discord_user_id: u64,
        external_request_key: String,
        payload: CommandPayload,
    ) -> Reply {
        let CommandPayload::ItemId(Some(item_id)) = payload else {
            return Reply::private("Provide a valid item UUID. Example: `g unbind <uuid>`.");
        };
        match self
            .soulbind_unbind
            .unbind(discord_user_id, item_id, &external_request_key)
            .await
        {
            Ok(receipt) => Reply::private(format!(
                "SoulBind removed from `{}`. Fee: {} Money. Wallet: {}. Rebind available at {}. Operation `{}`.",
                item_id,
                receipt.money_fee,
                receipt.wallet_after,
                receipt.rebind_not_before,
                receipt.operation_id
            )),
            Err(error) => soulbind_unbind_error_reply(error),
        }
    }

    async fn refresh_bank_interest(&self, discord_user_id: u64) -> std::result::Result<(), Reply> {
        match self.bank_interest.accrue_interest(discord_user_id).await {
            Ok(_) | Err(BankInterestError::PlayerNotFound) => Ok(()),
            Err(error) => Err(bank_interest_error_reply(error)),
        }
    }
}

fn render_mine_receipt(receipt: &ManualMiningReceiptV1) -> String {
    use graphite_services::ManualMiningOutcome;
    use std::fmt::Write as _;
    let fights = receipt
        .encounters
        .iter()
        .map(|encounter| {
            format!(
                "{} ({} defeated)",
                encounter.monsters.join("+"),
                encounter.kills
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if receipt.outcome == ManualMiningOutcome::TrueDeath {
        let mut text = format!(
            "You died in the mine ({fights}). The expedition's ore and rewards are lost; operating cost {} and a {} Money Wallet burn were charged, {} Mining EXP lost, {} Item Bag stack(s), {} Enchant Book(s) and {} catch lot(s) destroyed, and your armor is Broken.",
            receipt.operating_cost,
            receipt.wallet_burn,
            receipt.activity_xp_lost,
            receipt.destroyed_item_stacks,
            receipt.destroyed_books,
            receipt.destroyed_catch_lots
        );
        if receipt.destroyed_trash > 0 {
            write!(
                text,
                " {} stack(s) in your trash are gone too.",
                receipt.destroyed_trash
            )
            .expect("writing to a String cannot fail");
        }
        write!(
            text,
            " Next mine in {:.1}s.",
            f64::from(receipt.cooldown_millis) / 1000.0
        )
        .expect("writing to a String cannot fail");
        return text;
    }
    let next = f64::from(receipt.cooldown_millis) / 1000.0;
    if receipt.outcome == ManualMiningOutcome::Escaped {
        return format!(
            "A Totem saved you in the mine ({fights}) and you left at once: {} Totem(s) used, the trip's loot is lost and your armor has 1 Integrity left. Operating cost {} Money. Next mine in {next:.1}s.",
            receipt.survival.totems, receipt.operating_cost
        );
    }
    if receipt.outcome == ManualMiningOutcome::GuardianSaved {
        return format!(
            "Guardian brought you home from the mine ({fights}). Your bags and gear are safe, but the trip's loot is lost, all equipped gear is Broken, {} Mining EXP is gone and Guardian lost one level. Operating cost {} Money. Next mine in {next:.1}s.",
            receipt.activity_xp_lost, receipt.operating_cost
        );
    }
    let drops = receipt
        .drops
        .iter()
        .chain(&receipt.monster_drops)
        .map(|drop| format!("{} x{}", drop.content_key, drop.quantity))
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = format!(
        "You mined {} block(s): {drops}. +{} XP, +{} Mining EXP.",
        receipt.roll_count,
        graphite_services::MANUAL_MINING_ACCOUNT_XP_REWARD
            + i64::from(receipt.encounters.iter().map(|e| e.kills).sum::<u8>())
                .min(graphite_services::MONSTER_KILL_ACCOUNT_XP_CAP_PER_EXPEDITION),
        receipt.base_activity_xp + receipt.kill_activity_xp
    );
    if !fights.is_empty() {
        write!(text, " Fought {fights}; +{} Money.", receipt.kill_money)
            .expect("writing to a String cannot fail");
    }
    if !receipt.chest_grades.is_empty() {
        write!(text, " Mob chest: {}.", receipt.chest_grades.join(", "))
            .expect("writing to a String cannot fail");
    }
    if !receipt.chest_items.is_empty() {
        write!(text, " It held {}.", receipt.chest_items.join(", "))
            .expect("writing to a String cannot fail");
    }
    if receipt.threat > 0 && !fights.is_empty() {
        write!(text, " Threat {}/100.", receipt.threat).expect("writing to a String cannot fail");
    }
    if receipt.trench_blocks > 0 {
        write!(
            text,
            " Trench opened {} more blocks.",
            receipt.trench_blocks
        )
        .expect("writing to a String cannot fail");
    }
    if let Some(blocks) = receipt.nuke_blast {
        write!(
            text,
            " Your Nuke blew up {blocks} blocks and broke the Pickaxe."
        )
        .expect("writing to a String cannot fail");
    }
    if receipt.collapsed_to.is_some() {
        text.push_str(" The cave collapsed and dropped you one depth deeper.");
    }
    let survival = receipt.survival;
    for (used, note) in [
        (
            survival.nine_life,
            " Nine Life saved you and lost one level.",
        ),
        (survival.phoenix, " Phoenix saved you and is used up."),
    ] {
        if used {
            text.push_str(note);
        }
    }
    if survival.totems > 0 {
        write!(
            text,
            " You used {} Totem(s) to stay alive.",
            survival.totems
        )
        .expect("writing to a String cannot fail");
    }
    if receipt.mending_xp > 0 {
        write!(
            text,
            " Mending spent {} of the Mining EXP on your gear.",
            receipt.mending_xp
        )
        .expect("writing to a String cannot fail");
    }
    if receipt.operating_cost > 0 {
        write!(text, " Operating cost {} Money.", receipt.operating_cost)
            .expect("writing to a String cannot fail");
    }
    write!(
        text,
        " Next mine in {:.1}s.",
        f64::from(receipt.cooldown_millis) / 1000.0
    )
    .expect("writing to a String cannot fail");
    text
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeaderboardRequest {
    Global,
    Server,
    Hide(bool),
}

fn parse_leaderboard_request(args: &str) -> Option<LeaderboardRequest> {
    match args.trim().to_ascii_lowercase().as_str() {
        "" | "view" | "global" => Some(LeaderboardRequest::Global),
        "server" => Some(LeaderboardRequest::Server),
        "hide" => Some(LeaderboardRequest::Hide(true)),
        "show" => Some(LeaderboardRequest::Hide(false)),
        _ => None,
    }
}

fn render_stats(stats: &graphite_services::PlayerStats) -> String {
    let next = stats.xp_to_next.map_or_else(
        || "max".to_owned(),
        |next| format!("{}/{next} XP", stats.xp_into_level),
    );
    format!(
        "Rebirth {} | Level {} ({next}) | Activity EXP level {}\nExpeditions: {} | Blocks: {} | Monsters: {} | Casts: {} | Quests claimed: {}",
        stats.rebirth_count,
        stats.account_level,
        stats.activity_level,
        stats.successful_expeditions,
        stats.blocks_mined,
        stats.monsters_killed,
        stats.fishing_casts,
        stats.quests_claimed
    )
}

const AUTOMATION_USAGE: &str = "Usage: `g am` / `g af`, `unlock [confirm <price>]`, `up <trait> [levels|all] [confirm <price>]`, `fuel <n>`, `tool <id>`, `start [depth] [answer]`, `collect`.";

const BIND_USAGE: &str = "Usage: `g bind <item id>` for a quote, then `g bind <item id> <money>`.";

fn parse_bind_request(args: &str) -> Option<(uuid::Uuid, i64)> {
    match args.split_ascii_whitespace().collect::<Vec<_>>().as_slice() {
        // Zero never matches a real quote, so this form only asks for one.
        [item] => Some((item.parse().ok()?, 0)),
        [item, money] => Some((item.parse().ok()?, money.parse().ok()?)),
        _ => None,
    }
}

const UPGRADE_USAGE: &str = "Usage: `g upgrade <item id> [low|medium|high]` for a quote, then `g upgrade <item id> <target> <money> [low|medium|high]`. The last word spends that Protection Orb.";

fn parse_upgrade_request(args: &str) -> Option<UpgradeAttemptAction> {
    let lower = args.to_ascii_lowercase();
    let mut tokens = lower.split_ascii_whitespace().collect::<Vec<_>>();
    let orb = match tokens.last() {
        Some(&"low") => Some(ProtectionOrbTier::Low),
        Some(&"medium") => Some(ProtectionOrbTier::Medium),
        Some(&"high") => Some(ProtectionOrbTier::High),
        _ => None,
    };
    if orb.is_some() {
        tokens.pop();
    }
    let (item, target, money) = match tokens.as_slice() {
        // Zeros never match a real quote, so this form only asks for one.
        [item] => (item, 0, 0),
        [item, target, money] => (item, target.parse().ok()?, money.parse().ok()?),
        _ => return None,
    };
    Some(UpgradeAttemptAction {
        item_id: item.parse().ok()?,
        confirmed_target_level: target,
        confirmed_money_cost: money,
        orb,
    })
}

const MASTER_USAGE: &str = "Usage: `g master buy` (a Master I book, 250,000 Activity EXP), `g master upgrade <gear id> [top-up]` (to Master II, 500,000 Activity EXP) or `g master repair <gear id>` (spends one full repair).";
const REROLL_USAGE: &str = "Usage: `g reroll <gear id>` for a quote, then `g reroll <gear id> <money>`. The gear needs the Carving enchant.";

fn parse_master_request(args: &str) -> Option<MasterAction> {
    let lower = args.to_ascii_lowercase();
    match lower
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["buy"] => Some(MasterAction::Buy),
        ["upgrade", item, top_up @ ..] => Some(MasterAction::Upgrade {
            item_id: item.parse().ok()?,
            confirmed_top_up: match top_up {
                [] => 0,
                [money] => money.parse().ok()?,
                _ => return None,
            },
        }),
        ["repair", item] => Some(MasterAction::Repair {
            item_id: item.parse().ok()?,
        }),
        _ => None,
    }
}

const SMELT_USAGE: &str =
    "Usage: `g smelt <ore item key> <quantity> <coal|wood>`, `g smelt claim` or `g smelt stop`.";

fn parse_smelt_request(args: &str) -> Option<SmeltAction> {
    let lower = args.to_ascii_lowercase();
    match lower
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["claim"] => Some(SmeltAction::Claim),
        ["stop"] => Some(SmeltAction::Stop),
        [input, quantity, fuel] => Some(SmeltAction::Start {
            input_key: (*input).to_owned(),
            units: quantity.parse().ok()?,
            fuel: match *fuel {
                "coal" => SmeltFuelKind::Coal,
                "wood" => SmeltFuelKind::WoodLog,
                _ => return None,
            },
        }),
        _ => None,
    }
}

const ENCHANT_USAGE: &str = "Usage: `g enchant <book id> <gear id> [top-up]` or `g enchant remove <gear id> <enchant> [recover] [confirm <fee>]`.";

const SLOT_USAGE: &str = "Usage: `g slot <gear id> <normal|special> [money]`.";

fn parse_slot_request(args: &str) -> Option<(uuid::Uuid, graphite_services::SlotOrbFamily, i64)> {
    use graphite_services::SlotOrbFamily as Family;
    let words: Vec<&str> = args.split_ascii_whitespace().collect();
    let (item, family, money) = match words.as_slice() {
        [item, family] => (item, family, 0),
        [item, family, money] => (item, family, money.parse().ok()?),
        _ => return None,
    };
    let family = match family.to_ascii_lowercase().as_str() {
        "normal" => Family::NormalClass,
        "special" => Family::SpecialUniversal,
        _ => return None,
    };
    Some((item.parse().ok()?, family, money))
}

const COMBINE_USAGE: &str = "Usage: `g combine <book id> <book id> [extra <activity exp>] [catalyst] [money fee]`. Extra Activity EXP and an Enchant Catalyst Orb raise the chance. A Day Walker and a Night Walker book of one level make a Shadow Walker book.";

fn parse_combine_request(args: &str) -> Option<EnchantCombineAction> {
    let lower = args.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_ascii_whitespace().collect();
    let (first, second, mut rest) = match words.as_slice() {
        [first, second, rest @ ..] => (first, second, rest),
        _ => return None,
    };
    let mut action = EnchantCombineAction {
        first_book_id: first.parse().ok()?,
        second_book_id: second.parse().ok()?,
        confirmed_money: 0,
        extra_activity_exp: 0,
        catalyst: false,
    };
    loop {
        rest = match rest {
            [] => return Some(action),
            ["extra", amount, rest @ ..] => {
                action.extra_activity_exp = amount.parse().ok()?;
                rest
            }
            ["catalyst", rest @ ..] => {
                action.catalyst = true;
                rest
            }
            [money] => {
                action.confirmed_money = money.parse().ok()?;
                &[]
            }
            _ => return None,
        };
    }
}

fn enchant_payload(args: &str) -> CommandPayload {
    match args.split_once(' ') {
        Some((word, rest)) if word.eq_ignore_ascii_case("remove") => parse_enchant_removal(rest)
            .map_or(CommandPayload::Enchant(None), CommandPayload::EnchantRemove),
        _ => CommandPayload::Enchant(parse_enchant_request(args)),
    }
}

fn parse_enchant_removal(args: &str) -> Option<EnchantRemoval> {
    let lower = args.to_ascii_lowercase();
    let mut words: Vec<&str> = lower.split_ascii_whitespace().collect();
    let mut confirm = 0;
    if let [.., "confirm", fee] = words.as_slice() {
        confirm = fee.parse().ok().filter(|fee| *fee > 0)?;
        words.truncate(words.len() - 2);
    }
    let recover = words.last() == Some(&"recover");
    if recover {
        words.pop();
    }
    let (item, enchant) = words.split_first()?;
    Some(EnchantRemoval {
        item_id: item.parse().ok()?,
        enchant: graphite_services::parse_enchant_name(&enchant.join(" "))?,
        recover,
        confirm,
    })
}

fn parse_enchant_request(args: &str) -> Option<(uuid::Uuid, uuid::Uuid, i64)> {
    match args.split_ascii_whitespace().collect::<Vec<_>>().as_slice() {
        [book, item] => Some((book.parse().ok()?, item.parse().ok()?, 0)),
        [book, item, top_up] => {
            Some((book.parse().ok()?, item.parse().ok()?, top_up.parse().ok()?))
        }
        _ => None,
    }
}

const REPAIR_USAGE: &str = "Usage: `g repair <item id> [confirm <cost>]`, `g repair claim` or `g repair cancel <item id>`.";

fn parse_repair_request(args: &str) -> Option<RepairAction> {
    let words: Vec<&str> = args.split_ascii_whitespace().collect();
    match words.as_slice() {
        [claim] if claim.eq_ignore_ascii_case("claim") => Some(RepairAction::Claim),
        [cancel, id] if cancel.eq_ignore_ascii_case("cancel") => Some(RepairAction::Cancel {
            item_id: id.parse().ok()?,
        }),
        [id] => Some(RepairAction::Start {
            item_id: id.parse().ok()?,
            confirmed_money_cost: 0,
        }),
        [id, confirm, cost] if confirm.eq_ignore_ascii_case("confirm") => {
            Some(RepairAction::Start {
                item_id: id.parse().ok()?,
                confirmed_money_cost: cost.parse().ok().filter(|cost| *cost > 0)?,
            })
        }
        _ => None,
    }
}

const FORGE_USAGE: &str = "Usage: `g forge <wood|stone|copper|gold|iron|diamond|obsidian> <pickaxe|sword|rod|helmet|chest|legs|boots> [confirm <cost>]` or `g forge claim`. Alloys: `g forge alloy <bronze|brass|invar|electrum> [batches]`. Orbs from fishing fragments: `g forge orb <catalyst|normal|special> [count]`. Nether: `g forge portal [confirm]`. Advanced: `g forge <netherite-billet|graphite-precursor|graphite-layer|graphite-billet> [confirm]`, `g forge promote <item id> [confirm]`, `g forge collect`.";

fn parse_advanced_forge(words: &[&str]) -> Option<AdvancedForgeAction> {
    use AdvancedForgeStackRecipe as R;
    let (words, confirmed) = match words {
        [rest @ .., "confirm"] => (rest, true),
        rest => (rest, false),
    };
    let craft = |recipe| Some(AdvancedForgeAction::Craft { recipe, confirmed });
    match words {
        ["collect"] if !confirmed => Some(AdvancedForgeAction::Collect),
        ["netherite-billet"] => craft(R::NetheriteBillet),
        ["graphite-precursor"] => craft(R::GraphitePrecursor),
        ["graphite-layer"] => craft(R::GraphiteLayer),
        ["graphite-billet"] => craft(R::GraphiteBillet),
        ["promote", item] => Some(AdvancedForgeAction::Promote {
            item_id: item.parse().ok()?,
            confirmed,
        }),
        _ => None,
    }
}

fn parse_forge_request(args: &str) -> Option<ForgeRequest> {
    use EquipmentSlot as S;
    use EquipmentTier as T;
    let lower = args.to_ascii_lowercase();
    let mut words: Vec<&str> = lower.split_ascii_whitespace().collect();
    if let Some(action) = parse_advanced_forge(&words) {
        return Some(ForgeRequest::Advanced(action));
    }
    let mut confirm = None;
    if let [.., "confirm", cost] = words.as_slice() {
        confirm = Some(cost.parse::<i64>().ok().filter(|cost| *cost > 0)?);
        words.truncate(words.len() - 2);
    }
    match words.as_slice() {
        ["claim"] if confirm.is_none() => Some(ForgeRequest::Claim),
        [kind @ ("alloy" | "orb"), name, batches @ ..] if confirm.is_none() => {
            let names: &[&'static str] = if *kind == "orb" {
                &["catalyst", "normal", "special"]
            } else {
                &["bronze", "brass", "invar", "electrum"]
            };
            Some(ForgeRequest::Alloy {
                name: names.iter().copied().find(|known| known == name)?,
                batches: match batches {
                    [] => 1,
                    [count] => count.parse().ok()?,
                    _ => return None,
                },
            })
        }
        ["portal"] if confirm.is_none() => Some(ForgeRequest::Portal { confirmed: false }),
        ["portal", "confirm"] => Some(ForgeRequest::Portal { confirmed: true }),
        [tier, slot] => Some(ForgeRequest::Craft {
            tier: match *tier {
                "wood" => T::Wood,
                "stone" => T::Stone,
                "copper" => T::Copper,
                "gold" => T::Gold,
                "iron" => T::Iron,
                "diamond" => T::Diamond,
                "obsidian" => T::Obsidian,
                _ => return None,
            },
            slot: match *slot {
                "pickaxe" => S::Pickaxe,
                "sword" => S::Sword,
                "rod" => S::FishingRod,
                "helmet" => S::Helmet,
                "chest" | "chestplate" => S::Chestplate,
                "legs" | "leggings" => S::Leggings,
                "boots" => S::Boots,
                _ => return None,
            },
            confirm,
        }),
        _ => None,
    }
}

fn render_forge_preview(recipe: &graphite_services::ForgeRecipe) -> String {
    let materials = recipe
        .materials
        .iter()
        .map(|(item, quantity)| format!("{quantity} x `{item}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "`{}`: {} Money, {} AEXP, {materials}, {} minutes. It cannot be cancelled. Repeat with `confirm {}` to start.",
        recipe.definition_key,
        recipe.cost.money_cost,
        recipe.cost.activity_xp_cost,
        recipe.cost.duration_seconds / 60,
        recipe.cost.money_cost
    )
}

/// A Mining depth or a fishing area, by number or by name.
fn parse_automation_target(token: &str) -> Option<u8> {
    if let Ok(index) = token.parse::<u8>() {
        return (index <= 10).then_some(index);
    }
    parse_mining_depth(token)
        .map(|depth| depth.index())
        .filter(|index| *index <= 10)
        .or_else(|| {
            let area = parse_fishing_area(token)?;
            let index = graphite_services::ALL_FISHING_AREAS
                .iter()
                .position(|other| *other == area)?;
            u8::try_from(index).ok()
        })
}

fn automation_target_name(machine: Machine, index: u8) -> String {
    let index = usize::from(index);
    match machine {
        Machine::Miner => graphite_services::ALL_MINING_DEPTHS
            .get(index)
            .map(graphite_services::spaced),
        Machine::Fisher => graphite_services::ALL_FISHING_AREAS
            .get(index)
            .map(graphite_services::spaced),
    }
    .unwrap_or_default()
}

fn render_automation_start(
    machine: Machine,
    command: &str,
    preview: &graphite_services::AutomationStartPreviewV1,
) -> String {
    let target = automation_target_name(machine, preview.target);
    let minutes = (preview.runtime_seconds + 59) / 60;
    let wear = preview
        .wear
        .map_or_else(|| "0".to_owned(), |wear| wear.to_string());
    let mut content = format!(
        "**{target}**: at most {} cycles in {minutes} minutes, {} Coal and {wear} durability.",
        preview.cycles, preview.coal
    );
    if let Some(mine) = &preview.mine {
        content.push_str(&format!(
            "\nDeepSeek reaches {}. Pickaxe class: {:?}. Ore left here: {}%.",
            automation_target_name(machine, mine.deepest),
            mine.capability,
            mine.density_percent
        ));
    }
    let (left, right) = preview.challenge;
    content.push_str(&format!(
        "\nVerification: reply `g {command} start {} <{left} + {right}>` within 2 minutes.",
        preview.target
    ));
    content
}

fn parse_automation_request(args: &str) -> Option<AutomationRequest> {
    let lower = args.to_ascii_lowercase();
    let mut words: Vec<&str> = lower.split_ascii_whitespace().collect();
    let mut confirm = None;
    if let [.., "confirm", price] = words.as_slice() {
        confirm = Some(price.parse::<i64>().ok().filter(|price| *price > 0)?);
        words.truncate(words.len() - 2);
    }
    let purchase = match words.as_slice() {
        [] | ["status"] if confirm.is_none() => return Some(AutomationRequest::Status),
        ["fuel", count] if confirm.is_none() => {
            return Some(AutomationRequest::Fuel(
                count.parse().ok().filter(|count| *count > 0)?,
            ));
        }
        ["take", count] if confirm.is_none() => {
            return Some(AutomationRequest::Fuel(
                -count.parse::<i64>().ok().filter(|count| *count > 0)?,
            ));
        }
        ["tool", "remove"] if confirm.is_none() => return Some(AutomationRequest::Tool(None)),
        ["collect"] if confirm.is_none() => return Some(AutomationRequest::Collect),
        ["start"] if confirm.is_none() => {
            return Some(AutomationRequest::Start {
                depth: None,
                answer: None,
            });
        }
        ["start", depth, answer @ ..] if confirm.is_none() && answer.len() <= 1 => {
            return Some(AutomationRequest::Start {
                // What the slash command sends when no depth was chosen.
                depth: match *depth {
                    "last" => None,
                    depth => Some(parse_automation_target(depth)?),
                },
                answer: match answer.first() {
                    Some(answer) => Some(answer.parse().ok()?),
                    None => None,
                },
            });
        }
        ["tool", item] if confirm.is_none() => {
            return Some(AutomationRequest::Tool(Some(item.parse().ok()?)));
        }
        ["unlock"] => AutomationPurchase::Unlock,
        ["up" | "upgrade", name, rest @ ..] => {
            let track = Machine::Miner
                .tracks()
                .iter()
                .chain(Machine::Fisher.tracks())
                .copied()
                .find(|track| track.code() == *name)?;
            let levels = match rest {
                [] => Some(1),
                ["all"] => None,
                [count] => Some(count.parse().ok()?),
                _ => return None,
            };
            AutomationPurchase::Upgrade { track, levels }
        }
        _ => return None,
    };
    Some(AutomationRequest::Buy { purchase, confirm })
}

fn render_machine(machine: Machine, view: &graphite_services::MachineView) -> String {
    let name = match machine {
        Machine::Miner => "Auto Miner",
        Machine::Fisher => "Auto Fisher",
    };
    if !view.unlocked {
        return format!(
            "{name} is locked. Unlock: {} AEXP (you have {}).",
            machine.unlock_cost(),
            view.activity_xp_points
        );
    }
    let mut content = format!(
        "**{name}** | AEXP: {} | Coal: {}/{}",
        view.activity_xp_points,
        view.fuel_coal,
        graphite_services::AUTOMATION_HOPPER_CAPACITY
    );
    if let Some(tool) = view.tool_item_id {
        content.push_str(&format!("\nTool: `{tool}`"));
    }
    for (track, level) in &view.levels {
        let next = track
            .level_cost(level + 1)
            .map_or_else(|| "max".to_owned(), |cost| format!("next {cost} AEXP"));
        content.push_str(&format!(
            "\n{}: {level}/{} ({next})",
            track.code(),
            track.curve().0
        ));
    }
    match view.trip {
        Some((target, ends_at)) => content.push_str(&format!(
            "\nTrip to {}: back <t:{ends_at}:R>, then collect it.",
            automation_target_name(machine, target)
        )),
        None => content.push_str("\nNo trip is out."),
    }
    content
}

const CLAN_USAGE: &str = "Usage: `g clan`, `create <tag> <name>`, `join <tag>`, `invite|approve|kick|promote|demote|transfer @user`, `mode <open|application|invite>`, `rename <tag> <name> confirm`, `leave`, `disband confirm`, `reroll <1-5>`, `vote <yes|no>`, `escalate <1-5> confirm`.";

fn parse_clan_request(args: &str) -> Option<ClanRequest> {
    let words: Vec<&str> = args.split_ascii_whitespace().collect();
    let Some((action, rest)) = words.split_first() else {
        return Some(ClanRequest::Info);
    };
    let user = |text: &str| {
        text.trim_start_matches("<@")
            .trim_start_matches('!')
            .trim_end_matches('>')
            .parse::<u64>()
            .ok()
    };
    let action = match (action.to_ascii_lowercase().as_str(), rest) {
        ("info", []) => return Some(ClanRequest::Info),
        ("create", [tag, name @ ..]) if !name.is_empty() => ClanAction::Create {
            tag: (*tag).to_owned(),
            name: name.join(" "),
        },
        ("join", [tag]) => ClanAction::Join {
            tag: (*tag).to_owned(),
        },
        ("invite", [target]) => ClanAction::Invite(user(target)?),
        ("approve", [target]) => ClanAction::Approve(user(target)?),
        ("kick", [target]) => ClanAction::Kick(user(target)?),
        ("promote", [target]) => ClanAction::SetOfficer(user(target)?, true),
        ("demote", [target]) => ClanAction::SetOfficer(user(target)?, false),
        ("transfer", [target]) => ClanAction::Transfer(user(target)?),
        ("mode", [mode]) => ClanAction::SetMode(match mode.to_ascii_lowercase().as_str() {
            "open" => ClanJoinMode::Open,
            "application" => ClanJoinMode::Application,
            "invite" => ClanJoinMode::InviteOnly,
            _ => return None,
        }),
        // The fee is confirmed by the trailing word.
        ("rename", [tag, name @ .., "confirm"]) if !name.is_empty() => ClanAction::Rename {
            tag: (*tag).to_owned(),
            name: name.join(" "),
        },
        ("leave", []) => ClanAction::Leave,
        ("disband", ["confirm"]) => ClanAction::Disband,
        ("reroll", [number]) => ClanAction::Reroll {
            number: number.parse().ok().filter(|n| (1..=5).contains(n))?,
            escalate: false,
        },
        ("escalate", [number, "confirm"]) => ClanAction::Reroll {
            number: number.parse().ok().filter(|n| (1..=5).contains(n))?,
            escalate: true,
        },
        ("vote", ["yes"]) => ClanAction::Vote(true),
        ("vote", ["no"]) => ClanAction::Vote(false),
        _ => return None,
    };
    Some(ClanRequest::Act(action))
}

fn render_clan(view: &graphite_services::ClanView) -> String {
    let mut content = format!(
        "**[{}] {}** Lv {} ({} progress) | {} | {}/40 members | Weekly XP: {}",
        view.tag,
        view.name,
        view.level,
        view.progress_xp,
        view.join_mode,
        view.members.len(),
        view.weekly_xp
    );
    for (number, quest) in (1..).zip(&view.quests) {
        content.push_str(&format!(
            "\nQuest {number} {}: {}/{} (+{} XP)",
            quest.template, quest.progress, quest.goal, quest.reward_xp
        ));
    }
    // 40 lines of at most ~60 characters could exceed Discord's limit, so show the top 20.
    for member in view.members.iter().take(20) {
        content.push_str(&format!(
            "\n<@{}> {} — {}",
            member.discord_user_id, member.role, member.weekly_xp
        ));
    }
    content
}

const TRADE_USAGE: &str = "Usage: `g trade open @user`, `money <amount>`, `item <name or item number> <quantity>`, `lock`, `confirm <revision>`, `cancel`.";

fn parse_trade_request(args: &str) -> Option<TradeRequest> {
    let words: Vec<&str> = args.split_ascii_whitespace().collect();
    let Some((action, rest)) = words.split_first() else {
        return Some(TradeRequest::Status);
    };
    let action = match (action.to_ascii_lowercase().as_str(), rest) {
        ("status", []) => return Some(TradeRequest::Status),
        ("open", [user]) => TradeAction::Open {
            partner_discord_user_id: user
                .trim_start_matches("<@")
                .trim_start_matches('!')
                .trim_end_matches('>')
                .parse()
                .ok()?,
        },
        ("money", [amount]) => TradeAction::Money(amount.parse().ok()?),
        ("item", [item @ .., quantity]) if !item.is_empty() => TradeAction::Item {
            item: item.join(" "),
            quantity: quantity.parse().ok()?,
        },
        ("lock", []) => TradeAction::Lock,
        ("confirm", [revision]) => TradeAction::Confirm {
            revision: revision.parse().ok()?,
        },
        ("cancel", []) => TradeAction::Cancel,
        _ => return None,
    };
    Some(TradeRequest::Act(action))
}

fn render_trade(view: &graphite_services::TradeView) -> String {
    let mut content = format!(
        "**Trade, revision {}**{}",
        view.revision,
        if view.expired {
            " (timed out: cancel to release)"
        } else {
            ""
        }
    );
    for side in &view.sides {
        let items: Vec<String> = side
            .items
            .iter()
            .map(|(key, quantity)| format!("{key} x{quantity}"))
            .collect();
        content.push_str(&format!(
            "\n<@{}>: {} Money{}{}{}",
            side.discord_user_id,
            side.money,
            if items.is_empty() { "" } else { ", " },
            items.join(", "),
            match (side.locked, side.confirmed) {
                (_, true) => " ✅ confirmed",
                (true, false) => " 🔒 locked",
                _ => "",
            }
        ));
    }
    content
}

const MARKET_USAGE: &str = "Usage: `g market [browse <item>]`, `g market history`, `g market list <item or item number> <quantity> <unit price>`, `g market buy <listing> [quantity]`, `g market cancel <listing>`.";

fn parse_market_request(args: &str) -> Option<MarketRequest> {
    let words: Vec<&str> = args.split_ascii_whitespace().collect();
    let number = |text: &str| {
        text.trim_start_matches('#')
            .parse::<i64>()
            .ok()
            .filter(|value| *value > 0)
    };
    let Some((action, rest)) = words.split_first() else {
        return Some(MarketRequest::Browse(None));
    };
    match (action.to_ascii_lowercase().as_str(), rest) {
        ("browse", []) => Some(MarketRequest::Browse(None)),
        ("history", []) => Some(MarketRequest::History),
        ("browse", item) => Some(MarketRequest::Browse(Some(item.join(" ")))),
        ("list", [item @ .., quantity, price]) if !item.is_empty() => Some(MarketRequest::List {
            item: item.join(" "),
            quantity: number(quantity)?,
            unit_price: number(price)?,
        }),
        ("buy", [listing]) => Some(MarketRequest::Buy {
            number: number(listing)?,
            quantity: 1,
        }),
        ("buy", [listing, quantity]) => Some(MarketRequest::Buy {
            number: number(listing)?,
            quantity: number(quantity)?,
        }),
        ("cancel", [listing]) => Some(MarketRequest::Cancel(number(listing)?)),
        _ => None,
    }
}

fn render_deals(deals: &[graphite_services::MarketDealView]) -> String {
    if deals.is_empty() {
        return "You have not bought or sold anything on the Market yet.".to_owned();
    }
    let mut content = "**Your latest Market deals**".to_owned();
    for deal in deals {
        let item = deal.label.as_ref().unwrap_or(&deal.content_key);
        let (at, number, quantity, total) = (deal.at, deal.number, deal.quantity, deal.total);
        content.push_str(&if deal.bought {
            format!("\n<t:{at}:R> bought {item} x{quantity} for {total} Money (#{number})")
        } else {
            format!("\n<t:{at}:R> sold {item} x{quantity} and received {total} Money after the fee (#{number})")
        });
    }
    content
}

fn render_listings(
    item: Option<&str>,
    listings: &[graphite_services::MarketListingView],
) -> String {
    if listings.is_empty() {
        return match item {
            Some(_) => "No listings for that item.".to_owned(),
            None => format!("You have no open listings. {MARKET_USAGE}"),
        };
    }
    let mut content = if item.is_some() {
        "**Cheapest listings**".to_owned()
    } else {
        "**Your listings**".to_owned()
    };
    for listing in listings {
        content.push_str(&format!(
            "\n#{} {} x{} @ {} Money{}",
            listing.number,
            listing.label.as_ref().unwrap_or(&listing.content_key),
            listing.quantity_remaining,
            listing.unit_price,
            if listing.expired {
                " (expired: cancel to reclaim)"
            } else {
                ""
            }
        ));
    }
    content
}

const QUEST_USAGE: &str = "Usage: `g quest`, `g quest claim`, `g quest reroll <daily|weekly> <1-3>`, `g quest coop`, `g quest coop <create|public|queue> <1-3>`, `g quest coop join <code>`, `g quest coop <start|leave|claim>`, `g quest server [claim]` or `g quest world`.";

/// `[view|claim|reroll <daily|weekly> <slot>]`; slots are shown one-based.
fn parse_quest_request(args: &str) -> Option<QuestRequest> {
    let words: Vec<String> = args
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["view"] => Some(QuestRequest::View),
        ["claim"] => Some(QuestRequest::Claim),
        ["reroll", board, slot] => {
            let board = match *board {
                "daily" => QuestBoard::Daily,
                "weekly" => QuestBoard::Weekly,
                _ => return None,
            };
            let slot = slot.parse::<u8>().ok()?.checked_sub(1)?;
            Some(QuestRequest::Reroll(board, slot))
        }
        ["world"] => Some(QuestRequest::World),
        ["server"] => Some(QuestRequest::Server { claim: false }),
        ["server", "claim"] => Some(QuestRequest::Server { claim: true }),
        ["coop"] => Some(QuestRequest::Coop(None)),
        ["coop", rest @ ..] => {
            let slot = |slot: &str| slot.parse::<u8>().ok()?.checked_sub(1);
            Some(QuestRequest::Coop(Some(match rest {
                ["create", contract] => CoopAction::Create {
                    slot: slot(contract)?,
                    public: false,
                },
                ["public", contract] => CoopAction::Create {
                    slot: slot(contract)?,
                    public: true,
                },
                ["queue", contract] => CoopAction::Queue {
                    slot: slot(contract)?,
                },
                ["join", code] => CoopAction::Join {
                    code: (*code).to_owned(),
                },
                ["start"] => CoopAction::Start,
                ["leave"] => CoopAction::Leave,
                ["claim"] => CoopAction::Claim,
                _ => return None,
            })))
        }
        _ => None,
    }
}

fn quest_objective(template: &str) -> &str {
    match template {
        "MINE_EXPEDITIONS" => "Complete mining expeditions",
        "MINE_BLOCKS" => "Mine blocks",
        "FISH_CASTS" => "Complete fishing casts",
        "KILL_MONSTERS" => "Kill monsters while mining",
        other => other,
    }
}

/// First words of the multiplayer `/minigame` inputs.
const ROOM_GAMES: [&str; 11] = [
    "room", "bomb", "relay", "hroom", "mrush", "groom", "troom", "wroom", "race", "truths",
    "werewolf",
];

const ROOM_USAGE: &str = "Rooms: `g mg room` shows the players, `g mg room ready|unready|watch|unwatch`, `g mg join <code>` and `g mg watch <code>`. The owner also has `g mg room code|again`, `g mg room lock|unlock|close` and `g mg room invite|spectator|kick|ban|unban|transfer @user`; a running match only lets spectators be changed.";

const PAUSED: &str = "Minigames are paused for a moment; running rounds keep their remaining time.";

/// The stored game of a room word; `room` itself means any game.
fn room_game(word: &str) -> Option<&'static str> {
    Some(match word {
        "bomb" => "BOMB_PARTY",
        "relay" => "TYPING_RELAY",
        "hroom" => "HANGMAN_ROOM",
        "mrush" => "MATH_ROOM",
        "groom" => "GUESSR_ROOM",
        "troom" => "TRIVIA_ROOM",
        "wroom" => "WORDLE_ROOM",
        "race" => "TYPING_RACE",
        "truths" => "TWO_TRUTHS",
        _ => return None,
    })
}

fn room_name(word: &str) -> &'static str {
    match word {
        "bomb" => "Bomb Party",
        "relay" => "Typing Relay",
        "hroom" => "Hangman",
        "mrush" => "Math Rush",
        "groom" => "Guessr",
        "troom" => "Trivia",
        "wroom" => "Wordle",
        "race" => "Typing Race",
        _ => "Two Truths and a Lie",
    }
}

fn lobby_links(word: &str, room: u64) -> Vec<surface::Link> {
    use serenity::all::ButtonStyle;
    [
        ("Join", ButtonStyle::Primary, format!("{word} join")),
        ("Ready", ButtonStyle::Success, "room ready".to_owned()),
        ("Start", ButtonStyle::Secondary, format!("{word} start")),
        ("Leave", ButtonStyle::Danger, format!("{word} leave")),
    ]
    .into_iter()
    .map(|(label, style, command)| surface::Link {
        label,
        style,
        custom_id: format!("mg:{room}:{command}"),
    })
    .collect()
}

fn render_room(view: &graphite_services::RoomView) -> String {
    let mut lines = vec![format!("Room of <@{}>", view.owner)];
    if view.locked {
        lines.push("🔒 Locked".to_owned());
    }
    for (player, ready) in &view.players {
        let mark = if *ready || view.started { "✅" } else { "⏳" };
        lines.push(format!("{mark} <@{player}>"));
    }
    for spectator in &view.spectators {
        lines.push(format!("👀 <@{spectator}>"));
    }
    for (place, player) in (1..).zip(&view.queued) {
        lines.push(format!("{place}. <@{player}> is waiting"));
    }
    lines.join("\n")
}

/// Archives and locks the threads of rooms that are over.
async fn close_room_threads(app: &App, http: &serenity::http::Http) {
    let pool = app.store.pool();
    let threads = match graphite_services::finished_room_threads_v1(pool).await {
        Ok(threads) => threads,
        Err(error) => return warn!(%error, "looking for finished rooms failed"),
    };
    for thread in threads {
        let edit = serenity::builder::EditThread::new()
            .archived(true)
            .locked(true);
        let closed = serenity::all::ChannelId::new(thread)
            .edit_thread(http, edit)
            .await;
        match closed {
            // A refusal, such as for a deleted thread, will not change by asking again.
            Err(error)
                if !matches!(&error, serenity::Error::Http(http)
                    if http.status_code().is_some_and(|code| code.is_client_error())) =>
            {
                warn!(%error, "closing a room thread failed; trying again later");
            }
            result => {
                if let Err(error) = result {
                    warn!(%error, "a room thread could not be closed");
                }
                if let Err(error) = graphite_services::room_thread_closed_v1(pool, thread).await {
                    warn!(%error, "noting a closed room thread failed");
                }
            }
        }
    }
}

/// Offers "Play again" once under every match that just settled.
async fn offer_rooms_again(app: &App, http: &serenity::http::Http) {
    let channels = match graphite_services::rooms_to_offer_again_v1(app.store.pool()).await {
        Ok(channels) => channels,
        Err(error) => return warn!(%error, "looking for rooms to play again failed"),
    };
    for channel in channels {
        let lang = i18n::channel_lang(channel);
        let button = surface::Link {
            label: "Play again",
            style: serenity::all::ButtonStyle::Primary,
            custom_id: format!("mg:{channel}:room again"),
        };
        let message = serenity::builder::CreateMessage::new()
            .content(i18n::translate(
                lang,
                "Play again with the same players? The room owner can press the button.",
            ))
            .components(vec![surface::link_row(lang, vec![button])])
            .allowed_mentions(CreateAllowedMentions::new());
        if let Err(error) = serenity::all::ChannelId::new(channel)
            .send_message(http, message)
            .await
        {
            warn!(%error, "failed to offer another round");
        }
    }
}

/// Whether plain messages in this channel are moves of a running multiplayer game.
fn room_game_active(channel: u64) -> bool {
    graphite_services::bomb_party_channel_active(channel)
        || graphite_services::race_channel_active(channel)
        || graphite_services::wordle_coop_channel_active(channel)
        || graphite_services::trivia_room_channel_active(channel)
        || graphite_services::hangman_coop_channel_active(channel)
        || graphite_services::relay_channel_active(channel)
        || graphite_services::math_coop_channel_active(channel)
}

const MINIGAME_USAGE: &str = "Math Rush: `g mg math [profile]`, then `g mg <number>` or `g mg skip`. Wordle: `g mg wordle [hard]`, then `g mg <word>`. Daily Wordle (once a day, 2,500 Money): `g mg daily`, then `g mg daily <word>`. Daily Hangman: `g mg daily hangman`, then `g mg daily hangman <letter|word>`. Hangman: `g mg hangman [easy|hard]`, then `g mg <letter>` or `g mg solve <word>`. Typing Race: `g mg typing [en|vi] [sprint|standard|endurance] [text]`, then `g mg type <text>`. Daily Guessr (once a day, up to 4,000 Money): `g mg daily guessr [en|vi]`, then `g mg daily guess <country>` x5. Guessr Streak: `g mg streak [en|vi]`, then `g mg sguess <country>` until the first miss (10 min cooldown). Guessr (flags, capitals, pictures): `g mg guessr [en|vi] [easy|normal|hard|expert]`, then `g mg guess <country>` (one guess) or `g mg guessr reveal`. Trivia practice (no rewards): `g mg trivia [en|vi] [easy|normal|hard|expert] [1-20] [topic]`, then `g mg answer <text>`. Bomb Party, Two Truths and a Lie and Typing Race (multiplayer, no rewards): `g mg bomb`, `g mg truths`, `g mg race`, `g mg wroom` (Wordle Co-op/Race), `g mg hroom` (Hangman Co-op/Race), `g mg relay` (Typing Relay), `g mg mrush` (Math Rush Co-op/Room), `g mg werewolf` (Voice Werewolf in Vietnamese), `g mg troom` (Trivia Co-op/Room), `g mg groom` (Guessr Co-op/Room); they open a private thread, or play here with `create … here`; `g mg room` manages the lobby. Your records: `g mg records`. No AI, solver or macro in rewarded games.";

#[derive(Clone, Debug)]
enum MinigameRequest {
    Records,
    Math(graphite_services::MathRushInput),
    Wordle(graphite_services::WordleInput),
    Hangman(graphite_services::HangmanInput),
    DailyWordle(graphite_services::WordleInput),
    DailyHangman(graphite_services::HangmanInput),
    DailyGuessr(graphite_services::GuessrStreakInput),
    /// The flag asks for the prompt as text instead of a picture.
    Typing(graphite_services::TypingInput, bool),
    Trivia(graphite_services::TriviaInput),
    Guessr(graphite_services::GuessrInput),
    GuessrStreak(graphite_services::GuessrStreakInput),
}

fn parse_minigame(args: &str) -> Option<MinigameRequest> {
    use graphite_services::{HangmanDifficulty, HangmanInput, MathRushInput, WordleInput};
    let text = args.trim().to_ascii_lowercase();
    let start = |difficulty| Some(MinigameRequest::Hangman(HangmanInput::Start(difficulty)));
    match text.as_str() {
        "hangman" | "hangman normal" => return start(HangmanDifficulty::Normal),
        "hangman easy" => return start(HangmanDifficulty::Easy),
        "hangman hard" => return start(HangmanDifficulty::Hard),
        _ => {}
    }
    if text == "records" {
        return Some(MinigameRequest::Records);
    }
    if let Some(profile) = text.strip_prefix("math ") {
        let profile = graphite_services::MathProfile::parse(profile.trim())?;
        return Some(MinigameRequest::Math(MathRushInput::Start(profile)));
    }
    if let Some(answer) = text.strip_prefix("solve ") {
        return Some(MinigameRequest::Hangman(HangmanInput::Answer(
            answer.trim().to_owned(),
        )));
    }
    if let Some(rest) = text.strip_prefix("typing") {
        use graphite_services::{TypingClass, TypingInput, TypingLanguage};
        let mut language = TypingLanguage::English;
        let mut class = TypingClass::Standard;
        let mut as_text = false;
        for token in rest.split_whitespace() {
            match token {
                "en" => language = TypingLanguage::English,
                "vi" => language = TypingLanguage::Vietnamese,
                "sprint" => class = TypingClass::Sprint,
                "standard" => class = TypingClass::Standard,
                "endurance" => class = TypingClass::Endurance,
                "text" => as_text = true,
                _ => return None,
            }
        }
        if rest.is_empty() || rest.starts_with(' ') {
            return Some(MinigameRequest::Typing(
                TypingInput::Start(language, class),
                as_text,
            ));
        }
    }
    if let Some(rest) = text.strip_prefix("streak") {
        use graphite_services::{GuessrLanguage, GuessrStreakInput};
        let language = match rest.trim() {
            "" | "en" => GuessrLanguage::English,
            "vi" => GuessrLanguage::Vietnamese,
            _ => return None,
        };
        return Some(MinigameRequest::GuessrStreak(GuessrStreakInput::Start(
            language,
        )));
    }
    if let Some(guess) = args.trim().strip_prefix("sguess ") {
        return Some(MinigameRequest::GuessrStreak(
            graphite_services::GuessrStreakInput::Answer(guess.to_owned()),
        ));
    }
    if let Some(rest) = text.strip_prefix("guessr") {
        use graphite_services::{GuessrDifficulty, GuessrInput, GuessrLanguage};
        if rest.trim() == "reveal" {
            return Some(MinigameRequest::Guessr(GuessrInput::Reveal));
        }
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut language = GuessrLanguage::English;
        let mut difficulty = GuessrDifficulty::Normal;
        for token in rest.split_whitespace() {
            match token {
                "en" => language = GuessrLanguage::English,
                "vi" => language = GuessrLanguage::Vietnamese,
                "easy" => difficulty = GuessrDifficulty::Easy,
                "normal" => difficulty = GuessrDifficulty::Normal,
                "hard" => difficulty = GuessrDifficulty::Hard,
                "expert" => difficulty = GuessrDifficulty::Expert,
                _ => return None,
            }
        }
        return Some(MinigameRequest::Guessr(GuessrInput::Start(
            language, difficulty,
        )));
    }
    if let Some(guess) = args.trim().strip_prefix("guess ") {
        return Some(MinigameRequest::Guessr(
            graphite_services::GuessrInput::Answer(guess.to_owned()),
        ));
    }
    if let Some(rest) = text.strip_prefix("trivia") {
        use graphite_services::{TriviaDifficulty, TriviaInput, TriviaLanguage};
        let mut language = TriviaLanguage::English;
        let mut difficulty = TriviaDifficulty::Normal;
        let mut questions = 5_u8;
        let mut topic = None;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        for token in rest.split_whitespace() {
            match token {
                "en" => language = TriviaLanguage::English,
                "vi" => language = TriviaLanguage::Vietnamese,
                "easy" => difficulty = TriviaDifficulty::Easy,
                "normal" => difficulty = TriviaDifficulty::Normal,
                "hard" => difficulty = TriviaDifficulty::Hard,
                "expert" => difficulty = TriviaDifficulty::Expert,
                other => match other.parse() {
                    Ok(count) => questions = count,
                    Err(_) if topic.is_none() => topic = Some(other.to_owned()),
                    Err(_) => return None,
                },
            }
        }
        return Some(MinigameRequest::Trivia(TriviaInput::Start {
            language,
            difficulty,
            questions,
            topic,
        }));
    }
    if let Some(answer) = args.trim().strip_prefix("answer ") {
        return Some(MinigameRequest::Trivia(
            graphite_services::TriviaInput::Answer(answer.to_owned()),
        ));
    }
    if let Some(copy) = args.trim().strip_prefix("type ") {
        return Some(MinigameRequest::Typing(
            graphite_services::TypingInput::Submit(copy.to_owned()),
            true,
        ));
    }
    if let Some(rest) = text.strip_prefix("daily guessr") {
        use graphite_services::{GuessrLanguage, GuessrStreakInput};
        let language = match rest.trim() {
            "" | "en" => GuessrLanguage::English,
            "vi" => GuessrLanguage::Vietnamese,
            _ => return None,
        };
        return Some(MinigameRequest::DailyGuessr(GuessrStreakInput::Start(
            language,
        )));
    }
    if let Some(guess) = args.trim().strip_prefix("daily guess ") {
        return Some(MinigameRequest::DailyGuessr(
            graphite_services::GuessrStreakInput::Answer(guess.to_owned()),
        ));
    }
    if text == "daily hangman" {
        return Some(MinigameRequest::DailyHangman(HangmanInput::Start(
            HangmanDifficulty::Normal,
        )));
    }
    if let Some(rest) = text.strip_prefix("daily hangman ") {
        let rest = rest.trim();
        let mut chars = rest.chars();
        return Some(MinigameRequest::DailyHangman(
            match (chars.next(), chars.next()) {
                (Some(letter), None) if letter.is_ascii_lowercase() => HangmanInput::Letter(letter),
                _ => HangmanInput::Answer(rest.strip_prefix("solve ").unwrap_or(rest).to_owned()),
            },
        ));
    }
    if text == "daily" || text == "daily hard" {
        let hard = text.ends_with("hard");
        return Some(MinigameRequest::DailyWordle(WordleInput::Start { hard }));
    }
    if let Some(word) = text.strip_prefix("daily ") {
        return Some(MinigameRequest::DailyWordle(WordleInput::Guess(
            word.trim().to_owned(),
        )));
    }
    let mut chars = text.chars();
    if let (Some(letter), None) = (chars.next(), chars.next())
        && letter.is_ascii_lowercase()
    {
        return Some(MinigameRequest::Hangman(HangmanInput::Letter(letter)));
    }
    Some(match text.as_str() {
        "math" => {
            let profile = graphite_services::MathProfile::Arithmetic;
            MinigameRequest::Math(MathRushInput::Start(profile))
        }
        "skip" => MinigameRequest::Math(MathRushInput::Skip),
        "wordle" => MinigameRequest::Wordle(WordleInput::Start { hard: false }),
        "wordle hard" => MinigameRequest::Wordle(WordleInput::Start { hard: true }),
        word if word.len() == 5 && word.bytes().all(|byte| byte.is_ascii_lowercase()) => {
            MinigameRequest::Wordle(WordleInput::Guess(word.to_owned()))
        }
        number => MinigameRequest::Math(MathRushInput::Answer(number.parse().ok()?)),
    })
}

/// Added to a Minigame reward line; on its own line so that it translates by itself.
fn held_note(held: bool) -> &'static str {
    if held {
        "\nThis reward is held while your account is under review."
    } else {
        ""
    }
}

fn render_wordle(receipt: &graphite_services::WordleReceiptV1, hint: &str) -> String {
    use graphite_services::WordleStatus;
    let mut lines: Vec<String> = receipt
        .board
        .iter()
        .map(|(word, marks)| {
            let tiles: String = marks
                .chars()
                .map(|mark| match mark {
                    'G' => '🟩',
                    'Y' => '🟨',
                    _ => '⬛',
                })
                .collect();
            format!("{tiles} `{}`", word.to_ascii_uppercase())
        })
        .collect();
    let secret = receipt.secret.as_deref().unwrap_or_default();
    lines.push(match receipt.status {
        WordleStatus::Active if receipt.board.is_empty() => {
            format!("New board: guess with `{hint}` (6 tries).")
        }
        WordleStatus::Active => format!("{} tries left.", 6 - receipt.board.len().min(6)),
        WordleStatus::Solved => receipt.reward.map_or_else(String::new, |reward| {
            format!(
                "Solved! {} Money, {} Activity EXP, {} Account XP.{}",
                reward.money,
                reward.activity_xp,
                reward.account_xp,
                held_note(reward.held)
            )
        }),
        WordleStatus::Failed => format!("Out of tries; the word was `{secret}`."),
        WordleStatus::Expired => format!("That board expired; the word was `{secret}`."),
    });
    lines.join("\n")
}

/// The prompt of a new run as a picture, unless it cannot be drawn.
fn typing_picture(receipt: &graphite_services::TypingReceiptV1) -> Option<Box<Picture>> {
    let prompt = receipt.prompt.as_deref()?.replace('\u{200B}', "");
    Some(Box::new(Picture {
        png: picture::png_of(&prompt)?,
        instead: render_typing(receipt),
    }))
}

fn render_typing(receipt: &graphite_services::TypingReceiptV1) -> String {
    use graphite_services::TypingStatus;
    match receipt.status {
        TypingStatus::Active => format!(
            "Type this exactly within {} s with `g mg type <text>` (copy-paste will not work):\n> {}",
            receipt.seconds,
            receipt.prompt.as_deref().unwrap_or_default()
        ),
        TypingStatus::Solved => receipt.reward.map_or_else(String::new, |reward| {
            format!(
                "Perfect! {} Money, {} Activity EXP, {} Account XP.{}{}",
                reward.money,
                reward.activity_xp,
                reward.account_xp,
                receipt.wpm.map_or_else(String::new, |(speed, best)| {
                    format!("\n{speed} words per minute; your best is {best}.")
                }),
                held_note(reward.held)
            )
        }),
        TypingStatus::Failed => "That did not match exactly; the run is over.".to_owned(),
        TypingStatus::Expired => "Too slow; the run expired.".to_owned(),
    }
}

fn render_daily_guessr(receipt: &graphite_services::DailyGuessrReceiptV1) -> String {
    use graphite_services::GuessrStreakStatus;
    let mut lines = Vec::new();
    if let Some(previous) = &receipt.previous {
        lines.push(if previous.correct {
            format!("Correct: {}.", previous.answer)
        } else {
            format!("Wrong. It was {}.", previous.answer)
        });
    }
    match receipt.status {
        GuessrStreakStatus::Active => lines.push(format!(
            "Daily Guessr {}/5 ({} correct): {}\n{} s, one guess: `g mg daily guess <name>`.",
            receipt.round, receipt.correct, receipt.prompt, receipt.seconds
        )),
        GuessrStreakStatus::Over => lines.push(format!(
            "Daily Guessr done: {}/5 correct. {}",
            receipt.correct,
            receipt.reward.map_or_else(String::new, |reward| format!(
                "+{} Money{}",
                reward.money,
                held_note(reward.held)
            ))
        )),
    }
    lines.join("\n")
}

fn render_streak(receipt: &graphite_services::GuessrStreakReceiptV1) -> String {
    use graphite_services::GuessrStreakStatus;
    let over = |correct: i16| {
        format!(
            "Streak over with {correct} correct. {}",
            receipt.reward.map_or_else(String::new, |reward| format!(
                "+{} Money, +{} AEXP, +{} Account XP{}",
                reward.money,
                reward.activity_xp,
                reward.account_xp,
                held_note(reward.held)
            ))
        )
    };
    let mut lines = Vec::new();
    if let Some(previous) = &receipt.previous {
        lines.push(if previous.correct {
            format!("Correct: {}.", previous.answer)
        } else {
            format!("Wrong. It was {}.", previous.answer)
        });
    }
    lines.extend(receipt.timed_out.map(over));
    match receipt.status {
        GuessrStreakStatus::Active => lines.push(format!(
            "Streak {}: {}\n{} s, one guess: `g mg sguess <name>`.",
            receipt.correct, receipt.prompt, receipt.seconds
        )),
        GuessrStreakStatus::Over => lines.push(over(receipt.correct)),
    }
    lines.join("\n")
}

fn render_guessr(receipt: &graphite_services::GuessrReceiptV1) -> String {
    use graphite_services::GuessrStatus;
    match receipt.status {
        GuessrStatus::Active => {
            let hint = if receipt.hint.is_empty() {
                String::new()
            } else {
                format!("\nHint ({} reveal(s)): {}", receipt.reveals, receipt.hint)
            };
            format!(
                "{}{hint}\n{} s. One guess: `g mg guess <name>`; `g mg guessr reveal` costs 15% of the reward.",
                receipt.prompt, receipt.seconds
            )
        }
        GuessrStatus::Correct => format!(
            "Correct: {}. {}",
            receipt.answer.clone().unwrap_or_default(),
            receipt.reward.map_or_else(String::new, |reward| format!(
                "+{} Money, +{} AEXP, +{} Account XP{}",
                reward.money,
                reward.activity_xp,
                reward.account_xp,
                held_note(reward.held)
            ))
        ),
        GuessrStatus::Wrong => format!(
            "Not quite. {} is {}.",
            receipt.prompt,
            receipt.answer.clone().unwrap_or_default()
        ),
        GuessrStatus::Expired => format!(
            "Time is up. {} is {}.",
            receipt.prompt,
            receipt.answer.clone().unwrap_or_default()
        ),
    }
}

fn render_trivia(receipt: &graphite_services::TriviaReceiptV1) -> String {
    use graphite_services::TriviaStatus;
    let mut lines = Vec::new();
    if let Some(previous) = &receipt.previous {
        lines.push(if previous.correct {
            format!("Correct: {}.", previous.answer)
        } else {
            format!("Not quite. The answer was: {}.", previous.answer)
        });
    }
    match (receipt.status, &receipt.question) {
        (TriviaStatus::Asked, Some(question)) => lines.push(format!(
            "Trivia {}/{} ({}, {} s): {}\nAnswer with `g mg answer <text>`.",
            question.number, receipt.total, question.difficulty, question.seconds, question.prompt
        )),
        (TriviaStatus::Expired, _) => lines.push(format!(
            "Time is up. Score {}/{}. Practice only: no rewards.",
            receipt.correct, receipt.total
        )),
        _ => lines.push(format!(
            "Trivia finished: {}/{}. Practice only: no rewards.",
            receipt.correct, receipt.total
        )),
    }
    lines.join("\n")
}

/// Version 1 of the gallows, for 0 to 6 mistakes.
const GALLOWS: [&str; 7] = [
    " +---+\n     |\n     |\n     |\n    ===",
    " +---+\n O   |\n     |\n     |\n    ===",
    " +---+\n O   |\n |   |\n     |\n    ===",
    " +---+\n O   |\n/|   |\n     |\n    ===",
    " +---+\n O   |\n/|\\  |\n     |\n    ===",
    " +---+\n O   |\n/|\\  |\n/    |\n    ===",
    " +---+\n O   |\n/|\\  |\n/ \\  |\n    ===",
];

fn render_records(records: &[graphite_services::MinigameRecord]) -> String {
    if records.is_empty() {
        return "No finished rewarded games yet.".to_owned();
    }
    let mut lines = vec!["**Your Minigame records**".to_owned()];
    for record in records {
        let name = match record.game.split('.').collect::<Vec<_>>().as_slice() {
            ["typing", language, class] => format!(
                "Typing Race {} {}",
                language.to_uppercase(),
                match *class {
                    "0" => "Sprint",
                    "1" => "Standard",
                    _ => "Endurance",
                }
            ),
            ["math", profile] => format!("Math Rush {profile}"),
            ["wordle"] => "Wordle".to_owned(),
            ["hangman"] => "Hangman".to_owned(),
            [game, "daily"] => format!("Daily {}", fish_name(game)),
            _ => record.game.clone(),
        };
        let mut line = format!("{name}: won {} of {}", record.wins, record.plays);
        if let Some(best) = record.best {
            line.push_str(&if record.game.starts_with("typing") {
                format!(", best {best} words per minute")
            } else {
                format!(", best {best} correct")
            });
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn render_hangman(receipt: &graphite_services::HangmanReceiptV1) -> String {
    use graphite_services::HangmanStatus;
    let spaced: Vec<String> = receipt.shown.chars().map(String::from).collect();
    let secret = receipt.secret.as_deref().unwrap_or_default();
    let status = match receipt.status {
        HangmanStatus::Active => format!(
            "Mistakes {}/6. Tried: {}",
            receipt.mistakes, receipt.letters
        ),
        HangmanStatus::Solved => receipt.reward.map_or_else(String::new, |reward| {
            format!(
                "Solved! {} Money, {} Activity EXP, {} Account XP.{}",
                reward.money,
                reward.activity_xp,
                reward.account_xp,
                held_note(reward.held)
            )
        }),
        HangmanStatus::Failed => format!("Six mistakes; the word was `{secret}`."),
        HangmanStatus::Expired => format!("That board expired; the word was `{secret}`."),
    };
    format!(
        "Category: {}\n```\n{}\n```\n`{}`\n{status}",
        receipt.category,
        GALLOWS[receipt.mistakes.min(6)],
        spaced.join(" ")
    )
}

fn render_math_rush(receipt: &graphite_services::MathRushReceiptV1) -> String {
    let mut lines = Vec::new();
    if let Some(done) = &receipt.finished {
        lines.push(format!(
            "Run over: {} correct, {} wrong. Earned {} Money, {} Activity EXP, {} Account XP.{}",
            done.correct,
            done.mistakes,
            done.money,
            done.activity_xp,
            done.account_xp,
            held_note(done.held)
        ));
    }
    match receipt.accepted {
        Some(true) => lines.push("✅".to_owned()),
        Some(false) => lines.push("❌".to_owned()),
        None => {}
    }
    if let Some(problem) = &receipt.problem {
        lines.push(format!(
            "**{problem}** ({} s left, answer with `g mg <number>`)",
            receipt.seconds_left
        ));
    }
    lines.join("\n")
}

fn render_quests(quests: &[graphite_services::QuestView]) -> String {
    let mut lines = vec!["**Quests** (reset 00:00 Asia/Bangkok, weekly on Monday)".to_owned()];
    for quest in quests {
        let status = if quest.claimed {
            " ✅ claimed"
        } else if quest.progress >= quest.goal {
            " 🎁 ready to claim"
        } else {
            ""
        };
        lines.push(format!(
            "{}{} {} [{}] {} {}/{} — {} Money, {} AEXP, {} XP{status}",
            if quest.current { "" } else { "Earlier " },
            quest.board,
            quest.slot + 1,
            quest.difficulty,
            quest_objective(&quest.template),
            quest.progress,
            quest.goal,
            quest.reward_money,
            quest.reward_aexp,
            quest.reward_account_xp,
        ));
    }
    // Discord rejects messages over 2,000 characters; many carried-over quests could exceed it.
    let mut content = String::new();
    for line in lines {
        if content.len() + line.len() > 1_900 {
            content.push_str("\n…claim your finished quests to see the rest.");
            break;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&line);
    }
    content
}

/// `g sell <item words...> [quantity|all]`; a trailing number or `all` is the quantity.
fn parse_text_sell(args: &str) -> CommandPayload {
    let mut words: Vec<&str> = args.split_ascii_whitespace().collect();
    let mut quantity = None;
    if let Some(last) = words.last().copied() {
        if last.eq_ignore_ascii_case("all") {
            words.pop();
        } else if let Ok(value) = last.parse::<i64>() {
            words.pop();
            quantity = Some(value);
        }
    }
    CommandPayload::Sell {
        item: words.join(" "),
        quantity,
    }
}

/// Domain refusals are shown; a database failure is only logged.
/// Splits "bronze ingot 5" into a name and a quantity, which defaults to 1.
fn name_and_quantity(args: &str) -> (&str, i64) {
    let args = args.trim();
    args.rsplit_once(' ')
        .and_then(|(name, quantity)| Some((name.trim(), quantity.parse().ok()?)))
        .unwrap_or((args, 1))
}

fn conversion_reply(
    done: &str,
    action: &str,
    result: Result<
        graphite_services::StackConversionReceiptV1,
        graphite_services::StackConversionError,
    >,
) -> Reply {
    use graphite_services::StackConversionError;
    fn stacks(items: &[(String, i64)]) -> String {
        let items: Vec<String> = items
            .iter()
            .map(|(key, quantity)| format!("{key} ×{quantity}"))
            .collect();
        items.join(", ")
    }
    match result {
        Ok(receipt) => Reply::private(format!(
            "{done} {}: you got {}.{}",
            stacks(&receipt.consumed),
            stacks(&receipt.received),
            if receipt.pending {
                " Your Item Bag is full, so some of it arrives once there is room."
            } else {
                ""
            }
        )),
        Err(StackConversionError::Database(error)) => internal_error(action, error),
        Err(error) => {
            debug!(%error, "stack conversion rejected");
            Reply::private(format!("That did not work: {error}."))
        }
    }
}

fn render_lottery(result: &graphite_services::LotteryResult) -> String {
    let ticket = result.winning_slot + 1;
    match result.winner_discord_user_id {
        Some(user) => format!(
            "Lottery round #{}: ticket #{ticket} wins {} Money. Congratulations <@{user}>!",
            result.round_no,
            graphite_services::LOTTERY_PRIZE
        ),
        None => format!(
            "Lottery round #{}: ticket #{ticket} was a house ticket, so nobody wins this round.",
            result.round_no
        ),
    }
}

fn trash_error(action: &str, error: graphite_services::TrashError) -> Reply {
    if let graphite_services::TrashError::Database(error) = error {
        return internal_error(action, error);
    }
    debug!(%error, action, "item request rejected");
    Reply::private(format!("Unable to {action}: {error}."))
}

/// Joins slash options in the order the command declares them.
/// `name value` for every text option, as the text commands write it.
fn named_options(options: &[serenity::all::CommandDataOption]) -> String {
    options
        .iter()
        .filter_map(|option| match &option.value {
            CommandDataOptionValue::String(value) => Some(format!("{} {value}", option.name)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// "Giant Grouper" from `fishing.fish.giant_grouper`.
/// "SHOP_BUY" as "Shop buy".
fn sentence(code: &str) -> String {
    let text = code.replace('_', " ").to_ascii_lowercase();
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_ascii_uppercase().to_string() + letters.as_str()
    })
}

/// "LUCK_OF_THE_SEA" as "Luck Of The Sea".
fn enchant_name(key: &str) -> String {
    fish_name(&key.to_ascii_lowercase())
}

fn fish_name(definition_key: &str) -> String {
    definition_key
        .rsplit('.')
        .next()
        .unwrap_or(definition_key)
        .split('_')
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + letters.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn option_words(options: &[serenity::all::CommandDataOption], order: &[&str]) -> String {
    order
        .iter()
        .filter_map(|name| options.iter().find(|option| option.name == *name))
        .filter_map(|option| match &option.value {
            CommandDataOptionValue::String(value) => Some(value.clone()),
            CommandDataOptionValue::Integer(value) => Some(value.to_string()),
            CommandDataOptionValue::User(value) => Some(value.get().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_mining_depth(token: &str) -> Option<MiningDepth> {
    let normalized: String = token
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if normalized.is_empty() {
        return Some(MiningDepth::Surface);
    }
    graphite_services::ALL_MINING_DEPTHS
        .into_iter()
        .find(|depth| format!("{depth:?}").to_ascii_lowercase() == normalized)
}

fn page_option() -> CreateCommandOption {
    CreateCommandOption::new(CommandOptionType::Integer, "page", "Which page to show")
        .min_int_value(1)
}

fn automation_command(name: &str, description: &str, machine: Machine) -> CreateCommand {
    let mut upgrade = CreateCommandOption::new(CommandOptionType::String, "trait", "Upgrade track");
    for track in machine.tracks() {
        upgrade = upgrade.add_string_choice(track.code(), track.code());
    }
    CreateCommand::new(name)
        .description(description)
        .add_option(
            CreateCommandOption::new(CommandOptionType::String, "action", "Default: status")
                .add_string_choice("Status", "status")
                .add_string_choice("Unlock", "unlock")
                .add_string_choice("Upgrade", "upgrade")
                .add_string_choice("Load Coal", "fuel")
                .add_string_choice("Take Coal", "take")
                .add_string_choice("Install or remove tool", "tool")
                .add_string_choice("Start trip", "start")
                .add_string_choice("Collect trip", "collect"),
        )
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::Integer,
                "depth",
                "Mine depth 0-10 or fishing area 0-5; default: the last one",
            )
            .min_int_value(0)
            .max_int_value(10),
        )
        .add_option(CreateCommandOption::new(
            CommandOptionType::Integer,
            "answer",
            "Verification answer",
        ))
        .add_option(CreateCommandOption::new(
            CommandOptionType::String,
            "item",
            "Tool id to install; empty removes",
        ))
        .add_option(upgrade)
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::Integer,
                "levels",
                "Levels (0 = all), or Coal count",
            )
            .min_int_value(0),
        )
        .add_option(
            CreateCommandOption::new(CommandOptionType::Integer, "confirm", "Previewed price")
                .min_int_value(1),
        )
}

fn mining_depth_option() -> CreateCommandOption {
    graphite_services::ALL_MINING_DEPTHS.into_iter().fold(
        CreateCommandOption::new(CommandOptionType::String, "depth", "Mining depth")
            .required(false),
        |option, depth| {
            let label = graphite_services::spaced(depth);
            let name = format!("{depth:?}");
            option.add_string_choice(label, name.to_ascii_lowercase())
        },
    )
}

fn parse_bait_request(args: &str) -> Result<Option<Vec<FishingBait>>, String> {
    let lower = args.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split([' ', ','])
        .filter(|word| !word.is_empty() && *word != "bait")
        .collect();
    match words.as_slice() {
        [] => return Ok(None),
        ["none" | "off"] => return Ok(Some(Vec::new())),
        _ => {}
    }
    words
        .into_iter()
        .map(|word| {
            graphite_services::ALL_FISHING_BAITS
                .into_iter()
                .find(|bait| format!("{bait:?}").eq_ignore_ascii_case(word))
                .ok_or_else(|| {
                    format!(
                        "Unknown bait `{word}`. Choose from school, quality, rare, treasure, sturdy, or `none`."
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn parse_fishing_area(token: &str) -> Option<FishingArea> {
    let normalized = token.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match normalized.as_str() {
        "" | "starter_pool" | "starter" => Some(FishingArea::StarterPool),
        "river" => Some(FishingArea::River),
        "lake" => Some(FishingArea::Lake),
        "coast" => Some(FishingArea::Coast),
        "deep_sea" | "deepsea" => Some(FishingArea::DeepSea),
        "abyss" => Some(FishingArea::Abyss),
        _ => None,
    }
}

fn render_fish_summary(summary: &ManualFishingCastSummaryV1) -> String {
    use std::fmt::Write as _;
    let mut content = format!("Cast in {}: ", graphite_services::spaced(summary.area));
    match &summary.outcome {
        ManualFishingCastSummaryOutcomeV1::Fish(fish) => {
            let rows = fish
                .iter()
                .map(|row| {
                    format!(
                        "{} [{}] {:.2} kg",
                        row.species,
                        row.rarity,
                        row.weight_grams as f64 / 1000.0
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            write!(content, "caught {rows}.").expect("writing to a String cannot fail");
        }
        ManualFishingCastSummaryOutcomeV1::Items(items) => {
            let rows = items
                .iter()
                .map(|(key, quantity)| format!("{key} x{quantity}"))
                .collect::<Vec<_>>()
                .join(", ");
            write!(content, "hauled up {rows}.").expect("writing to a String cannot fail");
        }
        ManualFishingCastSummaryOutcomeV1::Books(books) => {
            let rows = books
                .iter()
                .map(|(enchant, level)| format!("{enchant} {level}"))
                .collect::<Vec<_>>()
                .join(", ");
            write!(content, "found Enchant Books: {rows}.")
                .expect("writing to a String cannot fail");
        }
        ManualFishingCastSummaryOutcomeV1::LineBroken => content.push_str("the line broke."),
        ManualFishingCastSummaryOutcomeV1::OverCapEscaped => {
            content.push_str("the catch escaped.");
        }
    }
    if summary.account_xp_granted > 0 || summary.activity_xp_granted > 0 {
        write!(
            content,
            " +{} XP, +{} Fishing EXP.",
            summary.account_xp_granted, summary.activity_xp_granted
        )
        .expect("writing to a String cannot fail");
    }
    if let Some(restored) = summary
        .mending_restored_durability
        .filter(|value| *value > 0)
    {
        write!(content, " Mending restored {restored} durability.")
            .expect("writing to a String cannot fail");
    }
    write!(
        content,
        " Next cast in {:.1}s. Operation `{}`.",
        f64::from(summary.cooldown_millis) / 1000.0,
        summary.operation_id
    )
    .expect("writing to a String cannot fail");
    content
}

const CATCH_BAG_USAGE: &str =
    "Usage: `/catchbag`, `/catchbag page:<number>`, or `/catchbag extract:<all or an ID>`.";

/// The page asked for: the first without any argument, `None` when the argument is not a page.
fn page_of(payload: &CommandPayload) -> Option<u32> {
    let args = match payload {
        CommandPayload::None => "",
        CommandPayload::Words(args) => args.trim(),
        _ => return None,
    };
    let args = args.strip_prefix("page").unwrap_or(args).trim();
    if args.is_empty() {
        return Some(1);
    }
    args.parse().ok().filter(|page| *page > 0)
}

fn append_page_line(content: &mut String, command: &str, page: u32, pages: u32) {
    use std::fmt::Write as _;
    if pages > 1 {
        write!(
            content,
            "\nPage {page}/{pages}. Open another with `/{command} page:<number>`."
        )
        .expect("writing to a String cannot fail");
    }
}

fn append_item_line(content: &mut String, item: &ItemView) {
    use std::fmt::Write as _;
    write!(
        content,
        "\n{} [{}] — `{}`{}",
        item.definition_key,
        item.rarity,
        item.item_instance_id,
        durability_suffix(item)
    )
    .expect("writing to a String cannot fail");
}

/// What sets a piece of gear apart from another of its kind; `/item` has the rest.
fn gear_suffix(gear: Option<&graphite_services::GearDetailsV1>) -> String {
    let Some(gear) = gear else {
        return String::new();
    };
    let mut text = String::new();
    if gear.upgrade_level > 0 {
        text.push_str(&format!(" — +{}", gear.upgrade_level));
    }
    if !gear.enchants.is_empty() {
        text.push_str(&format!(" — {} enchant(s)", gear.enchants.len()));
    }
    if gear.is_soulbound {
        text.push_str(" — SoulBound");
    }
    text
}

fn gear_page(gear: &graphite_services::GearDetailsV1) -> String {
    use graphite_services::EnchantSlotFamily as Family;
    let enchants = gear
        .enchants
        .iter()
        .map(|(enchant, level)| format!("{} {level}", graphite_services::spaced(enchant)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\nUpgrade: +{} | Stat roll: {}.{:02}% | SoulBound: {}\nEnchant slots: {}/{} normal, {}/{} special\nEnchants: {}",
        gear.upgrade_level,
        gear.creation_roll_bp / 100,
        gear.creation_roll_bp % 100,
        gear.is_soulbound,
        gear.occupied(Family::NormalClass),
        gear.normal_slots,
        gear.occupied(Family::SpecialUniversal),
        gear.special_slots,
        if enchants.is_empty() {
            "none"
        } else {
            &enchants
        }
    )
}

fn durability_suffix(item: &ItemView) -> String {
    match (item.current_durability, item.max_durability) {
        (Some(current), Some(maximum)) => format!(" — durability {current}/{maximum}"),
        _ if item.is_unbreakable => " — unbreakable".to_owned(),
        _ => String::new(),
    }
}

fn internal_error(action: &str, error: impl std::fmt::Display) -> Reply {
    error!(%error, %action, "Graphite persistence failure");
    Reply::private(format!("Unable to {action} right now."))
}

fn bank_error_reply(error: BankError) -> Reply {
    if matches!(
        &error,
        BankError::Database(_)
            | BankError::InvalidOperationResult(_)
            | BankError::LotIntegrityMismatch
            | BankError::OperationMissingAfterInsert
            | BankError::ArithmeticOverflow
            | BankError::InvalidFee
    ) {
        error!(%error, "Graphite Bank persistence/integrity failure");
        Reply::private("Unable to complete that Bank request right now.")
    } else {
        Reply::private(format!("Bank request rejected: {error}"))
    }
}

fn bank_interest_error_reply(error: BankInterestError) -> Reply {
    error!(%error, "Graphite Bank interest persistence/integrity failure");
    Reply::private("Unable to settle Bank interest right now.")
}

fn item_error_reply(error: ItemError) -> Reply {
    if matches!(
        &error,
        ItemError::Database(_)
            | ItemError::InvalidOperationResult(_)
            | ItemError::OperationMissingAfterInsert
            | ItemError::ArithmeticOverflow
            | ItemError::EquipmentIntegrityMismatch
    ) {
        error!(%error, "Graphite item/storage persistence/integrity failure");
        Reply::private("Unable to complete that item/storage request right now.")
    } else {
        Reply::private(format!("Item/storage request rejected: {error}"))
    }
}

/// Whether the item simply cannot be SoulBound: too low a tier, a starter, or somebody else's.
fn never_soulbound(error: &SoulBindUnbindLifecycleError) -> bool {
    use graphite_services::{
        OrdinaryEquipmentEnhancedResolverError as Enhanced,
        OrdinaryEquipmentRecraftResolverError as Recraft,
        OrdinaryEquipmentSoulBindStateError as State, SoulBindPolicyError as Policy,
    };
    let SoulBindUnbindLifecycleError::Settlement(OrdinarySoulBindUnbindPreflightError::State(
        state,
    )) = error
    else {
        return false;
    };
    matches!(
        state,
        State::Policy(Policy::IneligibleTier | Policy::NonOrdinaryEquipment)
            | State::Enhanced(Enhanced::Recraft(
                Recraft::NotOrdinaryEquipment
                    | Recraft::Item(
                        ItemError::ItemNotFound | ItemError::EquipmentStructuralStateMissing
                    )
            ))
    )
}

fn soulbind_unbind_error_reply(error: SoulBindUnbindLifecycleError) -> Reply {
    match &error {
        _ if never_soulbound(&error) => Reply::private("That item is not currently SoulBound."),
        SoulBindUnbindLifecycleError::PlayerNotFound => Reply::private(NO_ACCOUNT),
        SoulBindUnbindLifecycleError::Settlement(
            OrdinarySoulBindUnbindPreflightError::NotSoulBound,
        ) => Reply::private("That item is not currently SoulBound."),
        SoulBindUnbindLifecycleError::Settlement(
            OrdinarySoulBindUnbindPreflightError::ControlFlagsSet { .. },
        ) => Reply::private(
            "Clear both Favorite and Protected on that item before removing SoulBind.",
        ),
        SoulBindUnbindLifecycleError::Settlement(OrdinarySoulBindUnbindPreflightError::Wallet(
            WalletSpendError::InsufficientWallet {
                available,
                requested,
            },
        )) => Reply::private(format!(
            "SoulBind removal requires {requested} Money in Wallet; only {available} is available. Bank is not auto-pulled for this fee.",
        )),
        SoulBindUnbindLifecycleError::Settlement(OrdinarySoulBindUnbindPreflightError::Wallet(
            WalletSpendError::AccountFrozen(status),
        )) => Reply::private(format!(
            "SoulBind removal is unavailable while the account status is {status}.",
        )),
        _ => {
            error!(%error, "Graphite SoulBind unbind persistence/integrity failure");
            Reply::private("Unable to complete that SoulBind unbind request right now.")
        }
    }
}

/// WordChain lookups are cached briefly so ordinary chat does not hit the database.
/// Per-user command limiter (GCRA): one command a second on average, bursts of ten (PROPOSED).
#[derive(Default)]
struct Ingress(std::sync::Mutex<std::collections::HashMap<u64, std::time::Instant>>);

impl Ingress {
    const EVERY: Duration = Duration::from_secs(1);
    const BURST: u32 = 10;
    const USERS: usize = 50_000;

    fn allow(&self, user: u64, now: std::time::Instant) -> bool {
        let Ok(mut free_at) = self.0.lock() else {
            return false;
        };
        if free_at.len() >= Self::USERS {
            // Entries in the past carry no information.
            free_at.retain(|_, at| *at > now);
        }
        let at = free_at.get(&user).copied().unwrap_or(now).max(now);
        if at.duration_since(now) > Self::EVERY * (Self::BURST - 1) {
            return false;
        }
        free_at.insert(user, at + Self::EVERY);
        true
    }
}

type Places = graphite_services::LeaderboardSnapshot;

const TOO_BUSY: &str = "Graphite is very busy right now. Nothing was done; try again in a moment.";

fn market_answer(result: Result<String, graphite_services::MarketError>) -> Reply {
    match result {
        Ok(content) => Reply::private(content),
        Err(error) => {
            debug!(%error, "Market request rejected");
            Reply::private(format!("Market request failed: {error}"))
        }
    }
}

const TOO_FAST: &str = "Slow down a little: that was too many commands at once.";

#[derive(Default)]
struct ChainCache {
    channels: std::sync::Mutex<
        std::collections::HashMap<u64, (std::time::Instant, Option<ChainLanguage>)>,
    >,
    last_input: std::sync::Mutex<std::collections::HashMap<u64, std::time::Instant>>,
    refresh: overload::Refresh,
}

impl ChainCache {
    fn channel(&self, channel: u64) -> Option<Option<ChainLanguage>> {
        let channels = self.channels.lock().ok()?;
        let (at, language) = channels.get(&channel)?;
        (at.elapsed() < std::time::Duration::from_secs(30)).then_some(*language)
    }

    fn remember(&self, channel: u64, language: Option<ChainLanguage>) {
        if let Ok(mut channels) = self.channels.lock() {
            if channels.len() > 50_000 {
                channels.clear();
            }
            channels.insert(channel, (std::time::Instant::now(), language));
        }
    }

    /// True at most once per `seconds` for `key` (used to bound activity writes).
    fn throttle(&self, key: u64, seconds: u64) -> bool {
        let Ok(mut inputs) = self.last_input.lock() else {
            return false;
        };
        if inputs.len() > 50_000 {
            inputs.clear();
        }
        let now = std::time::Instant::now();
        match inputs.get(&key) {
            Some(at) if now.duration_since(*at) < std::time::Duration::from_secs(seconds) => false,
            _ => {
                inputs.insert(key, now);
                true
            }
        }
    }

    /// The 0.75 s per-actor input floor.
    fn allow(&self, actor: u64) -> bool {
        let Ok(mut inputs) = self.last_input.lock() else {
            return false;
        };
        if inputs.len() > 50_000 {
            inputs.clear();
        }
        let now = std::time::Instant::now();
        match inputs.get(&actor) {
            Some(at) if now.duration_since(*at) < std::time::Duration::from_millis(750) => false,
            _ => {
                inputs.insert(actor, now);
                true
            }
        }
    }
}

struct Handler {
    app: Arc<App>,
    /// Commands in progress.
    commands: Arc<overload::Turns>,
    /// Chat XP in progress; it may never keep commands waiting.
    chatter: overload::Turns,
    guild_refresh: overload::Refresh,
    apologies: tokio::sync::Semaphore,
    ingress: Ingress,
    sweeper_started: std::sync::atomic::AtomicBool,
    chains: ChainCache,
    ambient: ChainCache,
    /// One chat XP attempt a minute per person.
    chat_xp: ChainCache,
    dev_guild_id: Option<u64>,
    bot_user_id: AtomicU64,
    guilds: GuildCache,
    /// One "plays here" write an hour per person and server.
    guild_players: ChainCache,
    werewolf: Arc<werewolf_host::Host>,
}

/// Server settings, read again after a minute so another process's change shows up.
#[derive(Default)]
struct GuildCache(
    std::sync::Mutex<
        std::collections::HashMap<u64, (std::time::Instant, Arc<graphite_services::GuildSettings>)>,
    >,
);

impl GuildCache {
    fn get(&self, guild: u64) -> Option<Arc<graphite_services::GuildSettings>> {
        let guilds = self.0.lock().ok()?;
        let (at, settings) = guilds.get(&guild)?;
        (at.elapsed() < Duration::from_secs(60)).then(|| settings.clone())
    }

    fn put(&self, guild: u64, settings: Arc<graphite_services::GuildSettings>) {
        if let Ok(mut guilds) = self.0.lock() {
            if guilds.len() > 50_000 {
                guilds.clear();
            }
            guilds.insert(guild, (std::time::Instant::now(), settings));
        }
    }
}

/// Where someone sits, or `None` once they left.
fn voice_seat(state: &serenity::all::VoiceState, bot: bool) -> Option<voice::Seat> {
    Some(voice::Seat {
        channel: state.channel_id?.get(),
        muted: state.mute,
        bot,
    })
}

/// The languages people chose, read again after ten minutes.
#[derive(Default)]
struct LangCache(
    std::sync::Mutex<std::collections::HashMap<u64, (std::time::Instant, Option<Lang>)>>,
);

impl LangCache {
    fn put(&self, user: u64, lang: Option<Lang>) {
        if let Ok(mut users) = self.0.lock() {
            if users.len() > 50_000 {
                users.clear();
            }
            users.insert(user, (std::time::Instant::now(), lang));
        }
    }

    fn get(&self, user: u64) -> Option<Option<Lang>> {
        let users = self.0.lock().ok()?;
        let (at, lang) = users.get(&user)?;
        (at.elapsed() < Duration::from_secs(600)).then_some(*lang)
    }
}

impl App {
    /// The language to answer someone in: their own choice, the server's, their Discord's.
    async fn lang(&self, user: u64, guild: Option<u64>, discord: Option<&str>) -> Lang {
        let own = match self.langs.get(user) {
            Some(own) => own,
            None => match graphite_services::player_locale_v1(self.store.pool(), user).await {
                Ok(own) => {
                    let own = own.as_deref().and_then(Lang::parse);
                    self.langs.put(user, own);
                    own
                }
                Err(error) => {
                    warn!(%error, "could not read a player's language");
                    None
                }
            },
        };
        own.or_else(|| guild.and_then(i18n::guild_lang))
            .or_else(|| discord.and_then(Lang::parse))
            .unwrap_or_default()
    }
}

/// The `input` of a `/minigame` interaction, or of a game's own command.
/// PostgreSQL text cannot hold a NUL byte, so typed text loses it before anything reads it.
fn drop_nul(options: &mut [serenity::all::CommandDataOption]) {
    for option in options {
        match &mut option.value {
            CommandDataOptionValue::String(text) => text.retain(|c| c != '\0'),
            CommandDataOptionValue::SubCommand(options)
            | CommandDataOptionValue::SubCommandGroup(options) => drop_nul(options),
            _ => {}
        }
    }
}

fn slash_game_input(command: &serenity::all::CommandInteraction) -> Option<String> {
    let input = option_words(
        &command.data.options,
        &["game", "input", "language", "difficulty", "topic"],
    );
    match GameCommand::from_token(&command.data.name) {
        Some(game) => Some(game_input(game, &input)),
        None => (command.data.name == "minigame").then_some(input),
    }
}

impl Handler {
    /// Which channels have a game, for the cheap check of every message.
    async fn load_games(&self) {
        if let Err(error) =
            graphite_services::bomb_party_load_active_v1(self.app.store.pool()).await
        {
            warn!(%error, "failed to load active Bomb Party channels");
        }
        if let Err(error) =
            graphite_services::hangman_room_load_active_v1(self.app.store.pool()).await
        {
            warn!(%error, "failed to load active Hangman Co-op channels");
        }
        if let Err(error) = graphite_services::relay_load_active_v1(self.app.store.pool()).await {
            warn!(%error, "failed to load active Typing Relay channels");
        }
        if let Err(error) = graphite_services::math_room_load_active_v1(self.app.store.pool()).await
        {
            warn!(%error, "failed to load active Math Rush Co-op channels");
        }
        if let Err(error) =
            graphite_services::guessr_room_load_active_v1(self.app.store.pool()).await
        {
            warn!(%error, "failed to load active Guessr room channels");
        }
        if let Err(error) =
            graphite_services::trivia_room_load_active_v1(self.app.store.pool()).await
        {
            warn!(%error, "failed to load active Trivia room channels");
        }
        if let Err(error) =
            graphite_services::wordle_room_load_active_v1(self.app.store.pool()).await
        {
            warn!(%error, "failed to load active Wordle Co-op channels");
        }
        if let Err(error) = graphite_services::race_load_active_v1(self.app.store.pool()).await {
            warn!(%error, "failed to load active Typing Race channels");
        }
    }

    async fn on_interaction(&self, ctx: Context, interaction: Interaction) {
        let command = match interaction {
            Interaction::Command(mut command) => {
                drop_nul(&mut command.data.options);
                command
            }
            Interaction::Component(component) => {
                if let Some(key) = component.data.custom_id.strip_prefix("go:") {
                    self.press(&ctx.http, &component, key).await;
                } else if component.data.custom_id.starts_with("mg:") {
                    self.room_component(&ctx.http, &component).await;
                } else {
                    self.werewolf_component(&ctx.http, &component).await;
                }
                return;
            }
            _ => return,
        };

        let input = slash_game_input(&command);
        let id = match (&input, CommandId::from_token(&command.data.name)) {
            (Some(_), _) => CommandId::Minigame,
            (None, Some(id)) => id,
            (None, None) => return,
        };
        let input = input.unwrap_or_default();
        let allowed = self
            .ingress
            .allow(command.user.id.get(), std::time::Instant::now());
        // Opening a table takes several Discord calls, longer than an answer may take.
        let deferred = allowed
            && command.guild_id.is_some()
            && input.trim().eq_ignore_ascii_case("werewolf create");
        if deferred && let Err(error) = command.defer_ephemeral(&ctx.http).await {
            warn!(%error, "failed to defer a Discord interaction");
            return;
        }
        let mut turn = if allowed {
            self.commands.take().await
        } else {
            None
        };
        let admitted = turn.is_some();
        let special = if !allowed {
            Some(Reply::private(TOO_FAST))
        } else if turn.is_none() {
            Some(Reply::private(TOO_BUSY))
        } else if let Some(reply) = self.wordchain_config(&command, &input).await {
            Some(reply)
        } else if id == CommandId::Config {
            Some(self.guild_config(&command).await)
        } else if id == CommandId::ChatXp {
            Some(self.chat_xp_config(&command).await)
        } else if let Some(reply) = self.ambient_config(&command, &input).await {
            Some(reply)
        } else if id == CommandId::Minigame
            && let Some(reply) = self
                .games_refused(
                    command.guild_id.map(|guild| guild.get()),
                    command.channel_id.get(),
                    &input,
                )
                .await
        {
            Some(reply)
        } else if id == CommandId::Minigame {
            // A room talks to Discord meanwhile.
            drop(turn.take());
            let reply = self.bomb_slash(&ctx.http, &command, &input).await;
            if reply.is_none() {
                turn = self.commands.take().await;
            }
            if reply.is_none() && turn.is_none() {
                Some(Reply::private(TOO_BUSY))
            } else {
                reply
            }
        } else {
            None
        };
        if let Some(guild) = command.guild_id
            && admitted
        {
            i18n::remember_channel(command.channel_id.get(), guild.get());
            self.remember_guild_player(guild.get(), command.user.id.get())
                .await;
        }
        let reply = if let Some(reply) = special {
            reply
        } else {
            let payload = if id == CommandId::Minigame {
                text_payload(id, &input)
            } else {
                slash_payload(id, &command.data.options)
            };
            let request = CommandRequest {
                id,
                payload,
                discord_user_id: command.user.id.get(),
                external_request_key: format!("discord:interaction:{}", command.id.get()),
                guild_id: command.guild_id.map(|guild| guild.get()),
                channel_id: command.channel_id.get(),
            };
            self.app.execute(request).await
        };
        drop(turn);
        let guild = command.guild_id.map(|guild| guild.get());
        // Read after the command, which may have changed the language.
        let lang = if allowed && !admitted {
            guild
                .and_then(i18n::guild_lang)
                .or_else(|| Lang::parse(&command.locale))
                .unwrap_or_default()
        } else {
            self.app
                .lang(command.user.id.get(), guild, Some(&command.locale))
                .await
        };
        let ephemeral = reply.ephemeral;
        let user = command.user.id.get();
        let look = surface::dress(&self.app.offers, user, id, lang, reply);
        if deferred {
            let mut edit = serenity::builder::EditInteractionResponse::new()
                .content(look.content)
                .embeds(look.embed.into_iter().collect())
                .allowed_mentions(CreateAllowedMentions::new());
            if let Some((file, _)) = look.picture {
                edit = edit.new_attachment(file);
            }
            if let Err(error) = command.edit_response(&ctx.http, edit).await {
                warn!(%error, "failed to answer a deferred Discord interaction");
            }
            return;
        }
        let response = CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(look.content)
                .embeds(look.embed.into_iter().collect())
                .files(look.picture.map(|(file, _)| file))
                .components(look.rows)
                // Replies render mentions but must never notify anyone.
                .allowed_mentions(CreateAllowedMentions::new())
                .ephemeral(ephemeral),
        );
        if let Err(error) = command.create_response(&ctx.http, response).await {
            warn!(%error, "failed to respond to Discord interaction");
        }
    }

    async fn on_message(&self, ctx: Context, mut message: Message) {
        if message.author.bot {
            return;
        }
        message.content.retain(|c| c != '\0');

        let bot_user_id = self.bot_user_id.load(Ordering::Relaxed);
        if bot_user_id == 0 {
            return;
        }
        if let Some(guild) = message.guild_id {
            i18n::remember_channel(message.channel_id.get(), guild.get());
        }
        if self.werewolf_message(&ctx.http, &message).await {
            return;
        }
        let guild = message.guild_id.map(|guild| guild.get());
        let settings = match guild {
            Some(guild) => self.guild_settings(guild).await,
            None => None,
        };
        let parsed = parse_text_command(
            &message.content,
            bot_user_id,
            settings
                .as_ref()
                .and_then(|settings| settings.prefix.as_deref()),
        );
        let is_command = parsed.is_some()
            || ["op", "appeal", "verify"]
                .iter()
                .any(|name| prefixed_args(&message.content, name).is_some());
        // Dropped without an answer: replying to a flood would only add to it.
        if is_command
            && !self
                .ingress
                .allow(message.author.id.get(), std::time::Instant::now())
        {
            return;
        }
        if let Some(args) = operator_args(&message.content)
            && operator_ids().contains(&message.author.id.get())
        {
            let text = self
                .app
                .operator_command(message.author.id.get(), args)
                .await;
            // Operator output (case reasons) goes to a DM, never the public channel.
            if let Ok(dm) = message.author.create_dm_channel(&ctx.http).await {
                post_text(&ctx.http, dm.id.get(), Some(text)).await;
            }
            return;
        }
        if let Some(args) = prefixed_args(&message.content, "appeal") {
            let text = if message.guild_id.is_some() {
                "Appeals contain private details: send `g appeal <case number> <your statement>` to me in a DM."
                    .to_owned()
            } else {
                self.app.appeal_command(message.author.id.get(), args).await
            };
            self.reply(
                &ctx.http,
                &message,
                CommandId::Minigame,
                Reply::public(text),
            )
            .await;
            return;
        }
        if let Some(args) = prefixed_args(&message.content, "verify") {
            let text = self.verify_message(&ctx.http, &message, args).await;
            self.reply(
                &ctx.http,
                &message,
                CommandId::Minigame,
                Reply::public(text),
            )
            .await;
            return;
        }
        let Some(parsed) = parsed else {
            // No move counts while paused, in a room or an open channel game.
            if graphite_services::minigames_paused() {
                self.chat_xp_message(&ctx, &message).await;
                return;
            }
            if message.guild_id.is_some()
                && room_game_active(message.channel_id.get())
                && self
                    .app
                    .gate_reply(
                        message.author.id.get(),
                        graphite_services::EnforcementGate::Commands,
                    )
                    .await
                    .is_some()
            {
                return;
            }
            if !self.bomb_message(&ctx, &message).await
                && !self.race_message(&ctx, &message).await
                && !self.wordle_coop_message(&ctx, &message).await
                && !self.trivia_room_message(&ctx, &message).await
                && !self.hangman_coop_message(&ctx, &message).await
                && !self.relay_message(&ctx, &message).await
                && !self.math_coop_message(&ctx, &message).await
            {
                self.wordchain_message(&ctx, &message).await;
                self.ambient_message(&ctx, &message).await;
                self.chat_xp_message(&ctx, &message).await;
            }
            return;
        };
        if parsed.id == CommandId::Case && guild.is_some() {
            let reply = Reply::public(
                "Cases contain private details: use `/case`, or send `g case` to me in a DM.",
            );
            self.reply(&ctx.http, &message, parsed.id, reply).await;
            return;
        }
        let Some(mut turn) = self.commands.take().await else {
            self.too_busy(&ctx.http, &message).await;
            return;
        };
        if let Some(guild) = guild {
            self.remember_guild_player(guild, message.author.id.get())
                .await;
        }
        let args = match parsed.game {
            Some(game) => game_input(game, parsed.args),
            None => parsed.args.to_owned(),
        };
        let game_reply = if parsed.id != CommandId::Minigame {
            None
        } else if let Some(reply) = self
            .games_refused(guild, message.channel_id.get(), &args)
            .await
        {
            Some(reply)
        } else {
            // A room talks to Discord meanwhile.
            drop(turn);
            let reply = self.bomb_text(&ctx.http, &message, &args).await;
            let Some(again) = self.commands.take().await else {
                match reply {
                    Some(reply) => self.reply(&ctx.http, &message, parsed.id, reply).await,
                    None => self.too_busy(&ctx.http, &message).await,
                }
                return;
            };
            turn = again;
            reply
        };
        if let Some(reply) = game_reply {
            drop(turn);
            self.reply(&ctx.http, &message, parsed.id, reply).await;
            return;
        }
        let payload = text_payload(parsed.id, &args);
        let request = CommandRequest {
            id: parsed.id,
            payload,
            discord_user_id: message.author.id.get(),
            external_request_key: format!("discord:message:{}", message.id.get()),
            guild_id: message.guild_id.map(|guild| guild.get()),
            channel_id: message.channel_id.get(),
        };
        let reply = self.app.execute(request).await;
        drop(turn);
        self.reply(&ctx.http, &message, parsed.id, reply).await;
    }
}

#[serenity::async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        self.bot_user_id
            .store(ready.user.id.get(), Ordering::Relaxed);
        self.werewolf.hub.identify(ready.user.id.get());
        info!(user = %ready.user.name, "Graphite connected to Discord");
        if !self
            .sweeper_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            overload::limited("loading the open games", self.load_games()).await;
            tokio::spawn(bomb_party_sweeper(
                self.app.clone(),
                self.werewolf.clone(),
                ctx.http.clone(),
            ));
            tokio::spawn(errands(self.app.clone(), ctx.http.clone()));
            tokio::spawn(self.werewolf.clone().run(ctx.http.clone()));
        }
        if let Err(error) = register_commands(&ctx, self.dev_guild_id).await {
            error!(%error, "failed to register Discord application commands");
        }
    }

    async fn guild_create(&self, ctx: Context, guild: serenity::all::Guild, _: Option<bool>) {
        let bots: std::collections::HashSet<u64> = guild
            .members
            .values()
            .filter(|member| member.user.bot)
            .map(|member| member.user.id.get())
            .collect();
        for channel in guild.channels.keys() {
            i18n::remember_channel(channel.get(), guild.id.get());
        }
        for thread in &guild.threads {
            i18n::remember_channel(thread.id.get(), guild.id.get());
        }
        for member in guild.members.values() {
            self.werewolf
                .remember_name(member.user.id.get(), member.display_name());
        }
        let seats = guild.voice_states.values().filter_map(|state| {
            let user = state.user_id.get();
            let bot =
                bots.contains(&user) || state.member.as_ref().is_some_and(|member| member.user.bot);
            Some((user, voice_seat(state, bot)?))
        });
        self.werewolf
            .hub
            .server_seen(guild.id.get(), ctx.shard.clone(), seats);
    }

    async fn voice_state_update(
        &self,
        ctx: Context,
        _: Option<serenity::all::VoiceState>,
        new: serenity::all::VoiceState,
    ) {
        let Some(guild) = new.guild_id else {
            return;
        };
        let (guild, user) = (guild.get(), new.user_id.get());
        let member = new.member.as_ref();
        if let Some(member) = member {
            self.werewolf.remember_name(user, member.display_name());
        }
        let seat = voice_seat(&new, member.is_some_and(|member| member.user.bot));
        let before = self.werewolf.hub.moved(guild, user, seat, &new.session_id);
        // May wait for the audit log, and must not hold up other events.
        let host = self.werewolf.clone();
        tokio::spawn(async move {
            let change = host.voice_changed(ctx.http.clone(), guild, user, before, seat);
            overload::limited("a voice change", change).await;
        });
    }

    async fn voice_server_update(&self, _: Context, event: serenity::all::VoiceServerUpdateEvent) {
        if let Some(guild) = event.guild_id {
            self.werewolf
                .hub
                .server_assigned(guild.get(), event.token, event.endpoint);
        }
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        overload::limited("an interaction", self.on_interaction(ctx, interaction)).await;
    }

    async fn message(&self, ctx: Context, message: Message) {
        overload::limited("a message", self.on_message(ctx, message)).await;
    }
}

/// Detonates overdue bombs and expires stale lobbies, posting each event to its channel.
async fn bomb_party_sweeper(
    app: Arc<App>,
    werewolf: Arc<werewolf_host::Host>,
    http: Arc<serenity::http::Http>,
) {
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    // After a stall, one round at a time, not all the missed ones at once.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks: u64 = 0;
    loop {
        ticker.tick().await;
        ticks = ticks.wrapping_add(1);
        overload::limited("the games' clock", sweep(&app, &werewolf, &http, ticks)).await;
    }
}

/// Work that talks to Discord for long, kept away from the clocks of the games.
async fn errands(app: Arc<App>, http: Arc<serenity::http::Http>) {
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks: u64 = 0;
    loop {
        ticker.tick().await;
        ticks = ticks.wrapping_add(1);
        if ticks % 2 == 1 {
            overload::limited("closing room threads", close_room_threads(&app, &http)).await;
        }
        let mut taken = Ok(Vec::new());
        overload::limited("the notifications", async {
            taken = graphite_services::take_notification_deliveries_v1(app.store.pool()).await;
        })
        .await;
        match taken {
            Ok(deliveries) => {
                for delivery in deliveries {
                    let sent = deliver_notification(&app, &http, &delivery);
                    overload::limited("a notification", sent).await;
                }
            }
            Err(error) => warn!(%error, "notification delivery failed"),
        }
    }
}

async fn sweep(
    app: &Arc<App>,
    werewolf: &Arc<werewolf_host::Host>,
    http: &Arc<serenity::http::Http>,
    ticks: u64,
) {
    match graphite_services::events_tick_v1(app.store.pool()).await {
        Ok(tick) => {
            if tick.compensated_secs > 0 || !tick.started.is_empty() || !tick.ended.is_empty() {
                info!(?tick, "event tick");
            }
        }
        Err(error) => warn!(%error, "event tick failed"),
    }
    if ticks % 300 == 7 {
        match graphite_services::detectors_run_v1(app.store.pool()).await {
            Ok(0) => {}
            Ok(found) => info!(found, "detector findings recorded"),
            Err(error) => warn!(%error, "detector run failed"),
        }
    }
    if ticks % 15 == 8 {
        match graphite_services::held_rewards_resolve_v1(app.store.pool()).await {
            Ok(0) => {}
            Ok(settled) => info!(settled, "held Minigame rewards settled"),
            Err(error) => warn!(%error, "held reward settlement failed"),
        }
    }
    if ticks % 15 == 3
        && let Err(error) =
            graphite_services::collect_ready_notifications_v1(app.store.pool()).await
    {
        warn!(%error, "finished-job notifications failed");
    }
    if ticks % 3_600 == 1 {
        if let Err(error) = graphite_services::purge_notifications_v1(app.store.pool()).await {
            warn!(%error, "notification purge failed");
        }
        match graphite_services::reports_purge_v1(app.store.pool()).await {
            Ok(0) => {}
            Ok(purged) => info!(purged, "purged expired content-report evidence"),
            Err(error) => warn!(%error, "content-report purge failed"),
        }
    }
    match graphite_services::lottery_sweep_v1(app.store.pool()).await {
        Ok(Some(result)) => {
            for channel in &result.channels {
                post_text(http, *channel, Some(render_lottery(&result))).await;
            }
        }
        Ok(None) => {}
        Err(error) => warn!(%error, "Lottery draw failed"),
    }
    if let Err(error) = graphite_services::minigames_heartbeat_v1(app.store.pool()).await {
        warn!(%error, "Minigame heartbeat failed");
    }
    // No round times out, and no new one starts, while paused.
    if graphite_services::minigames_paused() {
        return;
    }
    if ticks % 3 == 1 {
        offer_rooms_again(app, http).await;
    }
    match graphite_services::relay_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, render_relay(&event)).await;
            }
        }
        Err(error) => warn!(%error, "Typing Relay sweep failed"),
    }
    match graphite_services::hangman_room_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, render_hangman_room(&event)).await;
            }
        }
        Err(error) => warn!(%error, "Hangman room sweep failed"),
    }
    match graphite_services::math_room_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, render_math_room(&event)).await;
            }
        }
        Err(error) => warn!(%error, "Math Rush room sweep failed"),
    }
    match graphite_services::guessr_room_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, Some(render_guessr_room(&event))).await;
            }
        }
        Err(error) => warn!(%error, "Guessr room sweep failed"),
    }
    match graphite_services::trivia_room_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, Some(render_trivia_room(&event))).await;
            }
        }
        Err(error) => warn!(%error, "Trivia room sweep failed"),
    }
    match graphite_services::wordle_room_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, render_wordle_room(&event)).await;
            }
        }
        Err(error) => warn!(%error, "Wordle room sweep failed"),
    }
    match graphite_services::race_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, render_race(&event)).await;
            }
        }
        Err(error) => warn!(%error, "Typing Race sweep failed"),
    }
    match graphite_services::trivia_ambient_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, Some(render_ambient(&event))).await;
            }
        }
        Err(error) => warn!(%error, "Ambient Trivia sweep failed"),
    }
    match graphite_services::werewolf_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                werewolf.narrate(http, channel, &[event]).await;
            }
        }
        Err(error) => warn!(%error, "Werewolf sweep failed"),
    }
    match graphite_services::truths_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_text(http, channel, render_truths(&event)).await;
            }
        }
        Err(error) => warn!(%error, "Two Truths sweep failed"),
    }
    match graphite_services::bomb_party_sweep_v1(app.store.pool()).await {
        Ok(posts) => {
            for (channel, event) in posts {
                post_bomb_event(http, channel, &event).await;
            }
        }
        Err(error) => warn!(%error, "Bomb Party sweep failed"),
    }
}

/// Sends one notification. The inbox keeps it, so a closed DM is not an error.
async fn deliver_notification(
    app: &App,
    http: &serenity::http::Http,
    delivery: &graphite_services::NotificationDelivery,
) {
    let lang = app.lang(delivery.discord_user_id, None, None).await;
    let text = i18n::translate(lang, &render_notification(&delivery.notification)).into_owned();
    if delivery.direct_message {
        let user = serenity::all::UserId::new(delivery.discord_user_id);
        match user.create_dm_channel(http).await {
            Ok(dm) => post_text(http, dm.id.get(), Some(text.clone())).await,
            Err(error) => info!(%error, "a notification stays in the inbox only"),
        }
    }
    if let Some(channel) = delivery.channel_id {
        let text = format!("<@{}> {text}", delivery.discord_user_id);
        post_text(http, channel, Some(text)).await;
    }
}

fn render_ambient(event: &graphite_services::AmbientEvent) -> String {
    match event {
        graphite_services::AmbientEvent::Asked {
            prompt,
            seconds,
            difficulty,
            money,
        } => format!(
            "**Trivia** ({difficulty}, {money} Money, {seconds} s): {prompt}\nType the exact answer as your whole message."
        ),
        graphite_services::AmbientEvent::TimedOut { answer } => {
            format!("Time is up. The answer was **{answer}**.")
        }
    }
}

async fn post_bomb_event(http: &serenity::http::Http, channel: u64, event: &BombEvent) {
    post_text(http, channel, render_bomb(event)).await;
}

async fn post_text(http: &serenity::http::Http, channel: u64, text: Option<String>) {
    let Some(text) = text else {
        return;
    };
    let text = i18n::translate(i18n::channel_lang(channel), &text);
    for part in surface::messages(&text) {
        let message = serenity::builder::CreateMessage::new()
            .content(part)
            .allowed_mentions(CreateAllowedMentions::new());
        if let Err(error) = serenity::all::ChannelId::new(channel)
            .send_message(http, message)
            .await
        {
            warn!(%error, "failed to post a message");
            return;
        }
    }
}

fn render_bomb(event: &BombEvent) -> Option<String> {
    Some(match event {
        BombEvent::Created => {
            "Bomb Party lobby open! `g mg bomb join`, then the owner runs `g mg bomb start`."
                .to_owned()
        }
        BombEvent::Joined { players } => format!("Joined ({players} players)."),
        BombEvent::Left => "Left the lobby.".to_owned(),
        BombEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        BombEvent::LobbyExpired => "The Bomb Party lobby expired.".to_owned(),
        BombEvent::Started {
            order,
            first,
            prompt,
        } => {
            let seats: Vec<String> = order.iter().map(|id| format!("<@{id}>")).collect();
            format!(
                "Bomb Party starts! Order: {}. <@{first}>: type a word containing **{prompt}**",
                seats.join(" → ")
            )
        }
        BombEvent::Accepted {
            next,
            prompt,
            life_gained,
            ..
        } => format!(
            "✅ Passed{}. <@{next}>: a word containing **{prompt}**",
            if *life_gained {
                " (+1 life from the alphabet!)"
            } else {
                ""
            }
        ),
        BombEvent::Invalid | BombEvent::Repeated => return None,
        BombEvent::Exploded {
            player,
            lives_left,
            eliminated,
            next,
            prompt,
        } => {
            let fate = if *eliminated {
                "and is out!".to_owned()
            } else {
                format!("and has {lives_left} lives left.")
            };
            format!(
                "💥 The bomb exploded on <@{player}> {fate} <@{next}>: a word containing **{prompt}**"
            )
        }
        BombEvent::Forfeit { player, next } => match next {
            Some((next, prompt)) => format!(
                "<@{player}> forfeited. <@{next}> holds the bomb: a word containing **{prompt}**"
            ),
            None => format!("<@{player}> forfeited."),
        },
        BombEvent::Finished { winner } => winner.map_or_else(
            || "Bomb Party over: no winner.".to_owned(),
            |winner| format!("🏆 <@{winner}> wins Bomb Party!"),
        ),
    })
}

fn render_truths(event: &TruthsEvent) -> Option<String> {
    Some(match event {
        TruthsEvent::Created => "Two Truths and a Lie lobby open (3-12 players)! `g mg truths join`, then the owner runs `g mg truths start`.".to_owned(),
        TruthsEvent::Joined { players } => format!("Joined ({players} players)."),
        TruthsEvent::Left => "Left the lobby.".to_owned(),
        TruthsEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        TruthsEvent::LobbyExpired => "The Two Truths lobby expired.".to_owned(),
        TruthsEvent::Started { order, author } => {
            let seats: Vec<String> = order.iter().map(|id| format!("<@{id}>")).collect();
            format!(
                "Two Truths and a Lie starts! Author order: {}. <@{author}>, you write first: use the slash command `/minigame input:truths submit <statement> | <statement> | <statement> | <number of the lie>` (90 s).",
                seats.join(" → ")
            )
        }
        TruthsEvent::NextAuthor { author } => format!(
            "<@{author}>, you are the next author: `/minigame input:truths submit <statement> | <statement> | <statement> | <number of the lie>` (90 s)."
        ),
        TruthsEvent::AuthorSkipped { author } => {
            format!("<@{author}> ran out of time; that round is skipped.")
        }
        TruthsEvent::Voting { author, statements } => format!(
            "<@{author}> wrote:
1. {}
2. {}
3. {}
Which one is the lie? Vote privately with `/minigame input:truths vote <1-3>` (45 s, you may change your vote).",
            statements[0], statements[1], statements[2]
        ),
        TruthsEvent::Revealed {
            author,
            statements,
            lie,
            fooled,
            correct,
            no_vote,
        } => format!(
            "The lie was #{lie}: \"{}\". <@{author}> fooled {fooled}, {correct} guessed right, {no_vote} did not vote.",
            statements.get(lie - 1).map_or("", String::as_str)
        ),
        TruthsEvent::Forfeit { player } => format!("<@{player}> left the game."),
        TruthsEvent::Finished { ranking } => {
            let lines: Vec<String> = ranking
                .iter()
                .enumerate()
                .map(|(index, (user, points))| format!("{}. <@{user}> — {points}", index + 1))
                .collect();
            format!("🏆 Two Truths and a Lie is over!
{}", lines.join("
"))
        }
    })
}

fn render_race(event: &RaceEvent) -> Option<String> {
    Some(match event {
        RaceEvent::Created => "Typing Race lobby open (2-8 players)! `g mg race join`, then the owner runs `g mg race start`.".to_owned(),
        RaceEvent::Joined { players } => format!("Joined ({players} players)."),
        RaceEvent::Left => "Left the lobby.".to_owned(),
        RaceEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        RaceEvent::LobbyExpired => "The Typing Race lobby expired.".to_owned(),
        RaceEvent::Started { prompt, seconds } => format!(
            "🏁 Go! Type this exactly as a normal message within {seconds} s (copy-paste will not work):\n> {prompt}"
        ),
        RaceEvent::Finished {
            player,
            millis,
            place,
        } => format!("#{place} <@{player}> finished in {}.{:03} s", millis / 1000, millis % 1000),
        RaceEvent::Forfeit { player } => format!("<@{player}> left the race."),
        RaceEvent::Settled {
            ranking,
            unfinished,
        } => {
            let mut lines: Vec<String> = ranking
                .iter()
                .enumerate()
                .map(|(index, (user, millis))| {
                    format!("{}. <@{user}> — {}.{:03} s", index + 1, millis / 1000, millis % 1000)
                })
                .collect();
            for user in unfinished {
                lines.push(format!("— <@{user}> did not finish"));
            }
            format!("🏆 Typing Race over!\n{}", lines.join("\n"))
        }
    })
}

fn render_relay(event: &RelayEvent) -> Option<String> {
    Some(match event {
        RelayEvent::Created => "Typing Relay lobby open (2-8 players)! `g mg relay join`, then the owner runs `g mg relay start`.".to_owned(),
        RelayEvent::Joined { players } => format!("Joined ({players} players)."),
        RelayEvent::Left => "Left the relay.".to_owned(),
        RelayEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        RelayEvent::LobbyExpired => "The Typing Relay lobby expired.".to_owned(),
        RelayEvent::Started { segments, seconds } => {
            let lines: Vec<String> = segments
                .iter()
                .map(|(player, text)| format!("<@{player}>: {text}"))
                .collect();
            format!(
                "🏃 Relay! Each of you types only your own segment as a normal message within {seconds} s (copy-paste will not work). Everyone must finish.\n{}",
                lines.join("\n")
            )
        }
        RelayEvent::SegmentDone { player, remaining } => {
            format!("<@{player}> finished their segment ({remaining} left).")
        }
        RelayEvent::Won { millis } => {
            format!("🎉 Relay complete in {}.{:03} s!", millis / 1000, millis % 1000)
        }
        RelayEvent::Failed { missing } => {
            let who: Vec<String> = missing.iter().map(|user| format!("<@{user}>")).collect();
            format!("Relay failed — still missing: {}.", who.join(", "))
        }
    })
}

fn render_hangman_room(event: &HangmanRoomEvent) -> Option<String> {
    let spaced = |mask: &str| mask.chars().map(String::from).collect::<Vec<_>>().join(" ");
    Some(match event {
        HangmanRoomEvent::Created { mode } => format!(
            "Hangman {} lobby open (2-8 players)! `g mg hroom join`, then the owner runs `g mg hroom start`.",
            if *mode == graphite_services::HangmanRoomMode::Race {
                "Race"
            } else {
                "Co-op"
            }
        ),
        HangmanRoomEvent::Joined { players } => format!("Joined ({players} players)."),
        HangmanRoomEvent::Left => "Left the lobby.".to_owned(),
        HangmanRoomEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        HangmanRoomEvent::LobbyExpired => "The Hangman lobby expired.".to_owned(),
        HangmanRoomEvent::Started {
            mode,
            mask,
            category,
        } => {
            let category = format!("Category: {category}");
            if *mode == graphite_services::HangmanRoomMode::Race {
                format!(
                    "Hangman Race starts (4 min, six mistakes each)! `{}` Guess privately with `/minigame input:hroom guess <letter or word>`.\n{category}",
                    spaced(mask)
                )
            } else {
                format!(
                    "Hangman Co-op starts (six shared mistakes)! `{}` Post one letter or the whole word in this channel.\n{category}",
                    spaced(mask)
                )
            }
        }
        HangmanRoomEvent::CoopGuess {
            player,
            guess,
            mask,
            mistakes,
        } => format!(
            "<@{player}> guessed `{guess}` → `{}` ({mistakes}/6 mistakes)",
            spaced(mask)
        ),
        HangmanRoomEvent::RaceFinished {
            player,
            solved,
            mistakes,
        } => {
            if *solved {
                format!("<@{player}> solved it with {mistakes} mistakes!")
            } else {
                format!("<@{player}> was hanged.")
            }
        }
        HangmanRoomEvent::CoopSettled {
            solved,
            secret,
            mistakes,
        } => {
            if *solved {
                format!("🎉 Solved together with {mistakes} mistakes! The word was `{secret}`.")
            } else {
                format!("Hanged. The word was `{secret}`.")
            }
        }
        HangmanRoomEvent::RaceSettled {
            ranking,
            failed,
            secret,
        } => {
            let mut lines: Vec<String> = ranking
                .iter()
                .enumerate()
                .map(|(index, (user, mistakes))| {
                    format!("{}. <@{user}> — {mistakes} mistakes", index + 1)
                })
                .collect();
            for user in failed {
                lines.push(format!("— <@{user}> did not solve it"));
            }
            format!(
                "🏁 Hangman Race over! The word was `{secret}`.\n{}",
                lines.join("\n")
            )
        }
        HangmanRoomEvent::Forfeit { player } => format!("<@{player}> left the game."),
    })
}

fn render_math_room(event: &MathRoomEvent) -> Option<String> {
    let mode_name = |mode: &graphite_services::MathRoomMode| {
        if *mode == graphite_services::MathRoomMode::Room {
            "Room"
        } else {
            "Co-op"
        }
    };
    Some(match event {
        MathRoomEvent::Created { mode, seconds } => format!(
            "Math Rush {} lobby open ({seconds}s)! `g mg mrush join`, then the owner runs `g mg mrush start`.",
            mode_name(mode)
        ),
        MathRoomEvent::Joined { players } => format!("Joined ({players} players)."),
        MathRoomEvent::Left => "Left the lobby.".to_owned(),
        MathRoomEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        MathRoomEvent::LobbyExpired => "The Math Rush lobby expired.".to_owned(),
        MathRoomEvent::Started {
            mode,
            seconds,
            first,
        } => match first {
            Some(problem) => format!(
                "Math Rush {} starts ({seconds}s)! Post the answer as a number; `g mg mrush skip` votes to skip.
First problem: **{problem}**",
                mode_name(mode)
            ),
            None => format!(
                "Math Rush {} starts ({seconds}s)! Play privately: `/minigame input:mrush show`, then `mrush answer <n>` or `mrush skip`.",
                mode_name(mode)
            ),
        },
        MathRoomEvent::CoopSolved {
            player,
            correct,
            next,
        } => format!("✅ <@{player}> solved it (team score {correct}). Next: **{next}**"),
        MathRoomEvent::SkipVote { votes, needed } => {
            format!("Skip vote: {votes}/{needed}.")
        }
        MathRoomEvent::CoopSkipped { next } => format!("Skipped. Next: **{next}**"),
        MathRoomEvent::CoopSettled {
            correct,
            mistakes,
            skips,
        } => format!("🏁 Time! Team score {correct} ({mistakes} wrong answers, {skips} skips)."),
        MathRoomEvent::RoomSettled { ranking } => {
            let mut rank = 0;
            let lines: Vec<String> = ranking
                .iter()
                .enumerate()
                .map(|(index, (user, correct, mistakes, tied))| {
                    if !tied {
                        rank = index + 1;
                    }
                    format!("{rank}. <@{user}> — {correct} correct, {mistakes} mistakes")
                })
                .collect();
            format!("🏁 Math Rush Room over!\n{}", lines.join("\n"))
        }
        MathRoomEvent::Forfeit { player } => format!("<@{player}> left the game."),
    })
}

fn render_guessr_room(event: &graphite_services::GuessrRoomEvent) -> String {
    use graphite_services::{GuessrRoomEvent, GuessrRoomMode};
    match event {
        GuessrRoomEvent::Created { mode } => format!(
            "Guessr {} lobby open (2-8 players)! `g mg groom join`, then the owner runs `g mg groom start`.",
            if *mode == GuessrRoomMode::Room {
                "Room"
            } else {
                "Co-op"
            }
        ),
        GuessrRoomEvent::Joined { players } => format!("Joined ({players} players)."),
        GuessrRoomEvent::Left => "Left the lobby.".to_owned(),
        GuessrRoomEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        GuessrRoomEvent::LobbyExpired => "The Guessr lobby expired.".to_owned(),
        GuessrRoomEvent::Question {
            round,
            rounds,
            prompt,
            seconds,
        } => format!("**Round {round}/{rounds}** ({seconds} s): {prompt}"),
        GuessrRoomEvent::Locked { player } => format!("🔒 <@{player}> locked in a guess."),
        GuessrRoomEvent::CoopGuess {
            player,
            guess,
            correct,
            answer,
        } => {
            if *correct {
                format!("✅ <@{player}> guessed **{guess}** for the team: correct, **{answer}**!")
            } else {
                format!("❌ <@{player}> guessed **{guess}** for the team. It was **{answer}**.")
            }
        }
        GuessrRoomEvent::Reveal { answer, guesses } => {
            let lines: Vec<String> = guesses
                .iter()
                .map(|(player, guess, correct)| {
                    format!(
                        "{} <@{player}>: {guess}",
                        if *correct { "✅" } else { "❌" }
                    )
                })
                .collect();
            format!("Reveal: **{answer}**\n{}", lines.join("\n"))
        }
        GuessrRoomEvent::TimedOut { answer } => {
            format!("Time is up. The answer was **{answer}**.")
        }
        GuessrRoomEvent::Settled {
            mode,
            rounds,
            scores,
            tied,
        } => {
            if *mode == GuessrRoomMode::CoOp {
                let team: i32 = scores.iter().map(|(_, points)| points).sum();
                return format!("🏁 Guessr Co-op over: the team scored {team}/{rounds}.");
            }
            let lines: Vec<String> = scores
                .iter()
                .enumerate()
                .map(|(index, (user, points))| format!("{}. <@{user}> — {points}", index + 1))
                .collect();
            if *tied {
                format!("🏁 Guessr Room over: a shared tie.\n{}", lines.join("\n"))
            } else {
                format!("🏁 Guessr Room over!\n{}", lines.join("\n"))
            }
        }
        GuessrRoomEvent::Forfeit { player } => format!("<@{player}> left the game."),
    }
}

fn render_trivia_room(event: &graphite_services::TriviaRoomEvent) -> String {
    use graphite_services::{TriviaRoomEvent, TriviaRoomMode};
    match event {
        TriviaRoomEvent::Created { mode } => format!(
            "Trivia {} lobby open (2-8 players)! `g mg troom join`, then the owner runs `g mg troom start`.",
            match mode {
                TriviaRoomMode::Room => "Room",
                TriviaRoomMode::Team => "Team",
                TriviaRoomMode::CoOp => "Co-op",
            }
        ),
        TriviaRoomEvent::Joined { players } => format!("Joined ({players} players)."),
        TriviaRoomEvent::Left => "Left the lobby.".to_owned(),
        TriviaRoomEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        TriviaRoomEvent::LobbyExpired => "The Trivia lobby expired.".to_owned(),
        TriviaRoomEvent::Question {
            round,
            rounds,
            sudden,
            prompt,
            seconds,
        } => {
            if *sudden {
                format!(
                    "**Sudden death {round}** ({seconds} s, first correct answer wins): {prompt}"
                )
            } else {
                format!("**Round {round}/{rounds}** ({seconds} s): {prompt}")
            }
        }
        TriviaRoomEvent::RoundSolved { player, answer } => {
            format!("✅ <@{player}> got it: **{answer}**.")
        }
        TriviaRoomEvent::QuestionVoided { player, answer } => format!(
            "<@{player}> is not playing and posted the answer (**{answer}**). This question does not count; here is another one."
        ),
        TriviaRoomEvent::RoundTimedOut { answer } => {
            format!("Time is up. The answer was **{answer}**.")
        }
        TriviaRoomEvent::Settled {
            mode,
            rounds,
            scores,
            tied,
        } => {
            let lines: Vec<String> = scores
                .iter()
                .enumerate()
                .map(|(index, (user, points))| format!("{}. <@{user}> — {points}", index + 1))
                .collect();
            if *mode == TriviaRoomMode::Team {
                let teams: Vec<String> = scores
                    .iter()
                    .map(|(team, points)| {
                        format!("Team {} — {points}", if *team == 0 { "A" } else { "B" })
                    })
                    .collect();
                if *tied {
                    format!(
                        "🏁 Trivia Team-v-Team over: a shared tie.\n{}",
                        teams.join("\n")
                    )
                } else {
                    format!("🏁 Trivia Team-v-Team over!\n{}", teams.join("\n"))
                }
            } else if *mode == TriviaRoomMode::CoOp {
                let team: i32 = scores.iter().map(|(_, points)| points).sum();
                format!(
                    "🏁 Trivia Co-op over: the team scored {team}/{rounds}.\n{}",
                    lines.join("\n")
                )
            } else if *tied {
                format!("🏁 Trivia Room over: a shared tie.\n{}", lines.join("\n"))
            } else {
                format!("🏁 Trivia Room over!\n{}", lines.join("\n"))
            }
        }
        TriviaRoomEvent::Forfeit { player } => format!("<@{player}> left the game."),
    }
}

fn render_wordle_room(event: &WordleRoomEvent) -> Option<String> {
    let tiles = |marks: &str| -> String {
        marks
            .chars()
            .map(|mark| match mark {
                'G' => '🟩',
                'Y' => '🟨',
                _ => '⬛',
            })
            .collect()
    };
    Some(match event {
        WordleRoomEvent::Created { mode } => format!(
            "Wordle {} lobby open (2-8 players)! `g mg wroom join`, then the owner runs `g mg wroom start`.",
            if *mode == graphite_services::WordleRoomMode::Race {
                "Race"
            } else {
                "Co-op"
            }
        ),
        WordleRoomEvent::Joined { players } => format!("Joined ({players} players)."),
        WordleRoomEvent::Left => "Left the lobby.".to_owned(),
        WordleRoomEvent::Cancelled => "The owner left; the lobby is cancelled.".to_owned(),
        WordleRoomEvent::LobbyExpired => "The Wordle lobby expired.".to_owned(),
        WordleRoomEvent::Started { mode } => {
            if *mode == graphite_services::WordleRoomMode::Race {
                "Wordle Race starts (5 min, six guesses each)! Guess privately with `/minigame input:wroom guess <word>`.".to_owned()
            } else {
                "Wordle Co-op starts (six shared guesses)! Post five-letter words in this channel."
                    .to_owned()
            }
        }
        WordleRoomEvent::CoopGuess {
            player,
            guess,
            marks,
            used,
        } => format!(
            "{} `{}` by <@{player}> ({used}/6)",
            tiles(marks),
            guess.to_ascii_uppercase()
        ),
        WordleRoomEvent::RaceFinished {
            player,
            solved,
            guesses,
        } => {
            if *solved {
                format!("<@{player}> solved it in {guesses} guesses!")
            } else {
                format!("<@{player}> ran out of guesses.")
            }
        }
        WordleRoomEvent::CoopSettled {
            solved,
            secret,
            used,
        } => {
            if *solved {
                format!("🎉 Solved together in {used} guesses! The word was `{secret}`.")
            } else {
                format!("Out of guesses. The word was `{secret}`.")
            }
        }
        WordleRoomEvent::RaceSettled {
            ranking,
            unsolved,
            secret,
        } => {
            let mut lines: Vec<String> = ranking
                .iter()
                .enumerate()
                .map(|(index, (user, guesses))| {
                    format!("{}. <@{user}> — {guesses} guesses", index + 1)
                })
                .collect();
            for user in unsolved {
                lines.push(format!("— <@{user}> did not solve it"));
            }
            format!(
                "🏁 Wordle Race over! The word was `{secret}`.\n{}",
                lines.join("\n")
            )
        }
        WordleRoomEvent::Forfeit { player } => format!("<@{player}> left the game."),
    })
}

fn truths_error_text(error: &BombError) -> String {
    match error {
        BombError::Database(_) | BombError::InvalidStoredState | BombError::NoPrompt => {
            error!(%error, "a multiplayer game failed inside");
            "Two Truths and a Lie is unavailable right now.".to_owned()
        }
        other => format!("Two Truths and a Lie: {other}"),
    }
}

fn bomb_error_text(error: &BombError) -> String {
    match error {
        BombError::Database(_) | BombError::InvalidStoredState | BombError::NoPrompt => {
            error!(%error, "a multiplayer game failed inside");
            "Bomb Party is unavailable right now.".to_owned()
        }
        other => format!("Bomb Party: {other}"),
    }
}

impl Handler {
    /// `g mg bomb ...` typed as a text command.
    async fn bomb_text(
        &self,
        http: &serenity::http::Http,
        message: &Message,
        args: &str,
    ) -> Option<Reply> {
        let guild = message.guild_id?;
        self.bomb_command(
            http,
            false,
            guild.get(),
            message.channel_id.get(),
            message.author.id.get(),
            args,
        )
        .await
    }

    /// `/minigame input:bomb ...`.
    async fn bomb_slash(
        &self,
        http: &serenity::http::Http,
        command: &serenity::all::CommandInteraction,
        input: &str,
    ) -> Option<Reply> {
        let Some(guild) = command.guild_id else {
            let lower = input.trim().to_ascii_lowercase();
            return (lower.starts_with("bomb")
                || lower.starts_with("truths")
                || lower.starts_with("race")
                || lower.starts_with("wroom")
                || lower.starts_with("troom")
                || lower.starts_with("groom")
                || lower.starts_with("hroom")
                || lower.starts_with("relay")
                || lower.starts_with("mrush")
                || lower.starts_with("werewolf"))
            .then(|| Reply::private("Multiplayer games are played inside a server channel."));
        };
        self.bomb_command(
            http,
            true,
            guild.get(),
            command.channel_id.get(),
            command.user.id.get(),
            input,
        )
        .await
    }

    async fn relay_command(
        &self,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("relay")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let mut language = ChainLanguage::English;
                let mut class = graphite_services::TypingClass::Standard;
                for token in parts {
                    match token {
                        "en" => language = ChainLanguage::English,
                        "vi" => language = ChainLanguage::Vietnamese,
                        "sprint" => class = graphite_services::TypingClass::Sprint,
                        "standard" => class = graphite_services::TypingClass::Standard,
                        "endurance" => class = graphite_services::TypingClass::Endurance,
                        _ => {
                            return Some(Reply::private(
                                "Usage: `g mg relay create [en|vi] [sprint|standard|endurance]`.",
                            ));
                        }
                    }
                }
                graphite_services::relay_create_v1(pool, guild, channel, user, language, class)
                    .await
            }
            Some("join") => graphite_services::relay_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::relay_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::relay_leave_v1(pool, channel, user).await,
            _ => {
                return Some(Reply::private(
                    "Typing Relay (2-8 players, co-op, no rewards): `g mg relay create [en|vi] [sprint|standard|endurance]`, `join`, `start` (owner), `leave`. Each player types only their own segment as a normal message; everyone must finish in time.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().filter_map(render_relay).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Typing Relay: {error}")),
        })
    }

    /// Whether the message was handled as a segment attempt in an active Typing Relay.
    async fn relay_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::relay_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        match graphite_services::relay_submit_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await
        {
            Ok(events) => {
                for event in &events {
                    post_text(&ctx.http, channel, render_relay(event)).await;
                }
            }
            Err(error) => warn!(%error, "typing relay segment failed"),
        }
        true
    }

    async fn hangman_room_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("hroom")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let mode = match parts.next() {
                    Some("coop") | None => graphite_services::HangmanRoomMode::CoOp,
                    Some("race") => graphite_services::HangmanRoomMode::Race,
                    Some(_) => {
                        return Some(Reply::private("Usage: `g mg hroom create [coop|race]`."));
                    }
                };
                graphite_services::hangman_room_create_v1(pool, guild, channel, user, mode).await
            }
            Some("join") => graphite_services::hangman_room_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::hangman_room_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::hangman_room_leave_v1(pool, channel, user).await,
            Some("guess") if !slash => {
                return Some(Reply::private(
                    "Race guesses are private: use the slash command `/minigame input:hroom guess <letter or word>`. In Co-op just post the letter or word in the channel.",
                ));
            }
            Some("guess") => {
                let word = parts.next().unwrap_or_default();
                return Some(
                    match graphite_services::hangman_race_guess_v1(pool, user, word).await {
                        Ok(guess) => {
                            for event in &guess.events {
                                post_text(http, guess.channel, render_hangman_room(event)).await;
                            }
                            let mask: Vec<String> = guess.mask.chars().map(String::from).collect();
                            Reply::private(format!(
                                "`{}` — {}/6 mistakes — tried: {}",
                                mask.join(" "),
                                guess.mistakes,
                                guess.tried.to_ascii_uppercase()
                            ))
                        }
                        Err(error) => Reply::private(format!("Hangman Race: {error}")),
                    },
                );
            }
            _ => {
                return Some(Reply::private(
                    "Hangman multiplayer (2-8 players, no rewards): `g mg hroom create [coop|race]`, `join`, `start` (owner), `leave`. Co-op: post one letter or the whole word in the channel. Race: private guesses with `/minigame input:hroom guess <letter or word>`.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().filter_map(render_hangman_room).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Hangman: {error}")),
        })
    }

    /// Whether the message was handled as a Hangman Co-op guess in its channel.
    async fn hangman_coop_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::hangman_coop_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        match graphite_services::hangman_coop_guess_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await
        {
            Ok(events) => {
                for event in &events {
                    post_text(&ctx.http, channel, render_hangman_room(event)).await;
                }
            }
            Err(error) => warn!(%error, "hangman co-op guess failed"),
        }
        true
    }

    async fn math_room_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        use graphite_services::{MathRoomMode, RoomInput};
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("mrush")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let usage = "Usage: `g mg mrush create [coop|room] [30-180 seconds] [profile]`.";
        let private_only = "Room boards are private: use the slash command `/minigame input:mrush show|answer <n>|skip`.";
        let result = match parts.next() {
            Some("create") => {
                let mode = match parts.next() {
                    Some("coop") | None => MathRoomMode::CoOp,
                    Some("room") => MathRoomMode::Room,
                    Some(_) => {
                        return Some(Reply::private(usage));
                    }
                };
                let mut seconds = None;
                let mut profile = graphite_services::MathProfile::Arithmetic;
                for word in parts {
                    if let Ok(number) = word.parse::<i32>() {
                        seconds = Some(number);
                    } else if let Some(known) = graphite_services::MathProfile::parse(word) {
                        profile = known;
                    } else {
                        return Some(Reply::private(usage));
                    }
                }
                graphite_services::math_room_create_v1(
                    pool, guild, channel, user, mode, seconds, profile,
                )
                .await
            }
            Some("join") => graphite_services::math_room_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::math_room_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::math_room_leave_v1(pool, channel, user).await,
            Some("skip") if !slash => {
                graphite_services::math_coop_skip_v1(pool, channel, user).await
            }
            Some(word @ ("show" | "answer" | "skip")) => {
                if !slash {
                    return Some(Reply::private(private_only));
                }
                let input = match word {
                    "show" => RoomInput::Show,
                    "skip" => RoomInput::Skip,
                    _ => match parts.next().and_then(|text| text.parse::<i64>().ok()) {
                        Some(number) => RoomInput::Answer(number),
                        None => return Some(Reply::private("Usage: `mrush answer <number>`.")),
                    },
                };
                // A slash `skip` in a Co-op match is a public team vote.
                if matches!(input, RoomInput::Skip) {
                    match graphite_services::math_coop_skip_v1(pool, channel, user).await {
                        Ok(events) => {
                            let text: Vec<String> =
                                events.iter().filter_map(render_math_room).collect();
                            return Some(Reply::public(text.join("\n")));
                        }
                        Err(BombError::NoActiveMatch | BombError::WrongPhase) => {}
                        Err(error) => {
                            return Some(Reply::private(format!("Math Rush: {error}")));
                        }
                    }
                }
                return Some(
                    match graphite_services::math_room_input_v1(pool, user, input).await {
                        Ok(step) => {
                            for event in &step.events {
                                post_text(http, step.channel, render_math_room(event)).await;
                            }
                            let verdict = match step.accepted {
                                Some(true) => "✅ Correct! ",
                                Some(false) => "❌ Wrong. ",
                                None => "",
                            };
                            Reply::private(format!(
                                "{verdict}**{}** (score {}, {}s left)",
                                step.problem, step.correct, step.seconds_left
                            ))
                        }
                        Err(error) => Reply::private(format!("Math Rush: {error}")),
                    },
                );
            }
            _ => {
                return Some(Reply::private(
                    "Math Rush multiplayer (no rewards): `g mg mrush create [coop|room] [30-180]`, `join`, `start` (owner), `leave`. Co-op (2-6): post the answer number; `g mg mrush skip` is a majority vote. Room (2-16): private boards with `/minigame input:mrush show|answer <n>|skip`.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().filter_map(render_math_room).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Math Rush: {error}")),
        })
    }

    /// Whether the message was handled as a Math Rush Co-op answer in its channel.
    async fn math_coop_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::math_coop_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        match graphite_services::math_coop_message_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await
        {
            Ok(events) => {
                for event in &events {
                    post_text(&ctx.http, channel, render_math_room(event)).await;
                }
            }
            Err(error) => warn!(%error, "math rush co-op answer failed"),
        }
        true
    }

    async fn wordle_room_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        let rest = lower.strip_prefix("wroom")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let mode = match parts.next() {
                    Some("coop") | None => graphite_services::WordleRoomMode::CoOp,
                    Some("race") => graphite_services::WordleRoomMode::Race,
                    Some(_) => {
                        return Some(Reply::private("Usage: `g mg wroom create [coop|race]`."));
                    }
                };
                graphite_services::wordle_room_create_v1(pool, guild, channel, user, mode).await
            }
            Some("join") => graphite_services::wordle_room_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::wordle_room_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::wordle_room_leave_v1(pool, channel, user).await,
            Some("guess") if !slash => {
                return Some(Reply::private(
                    "Race guesses are private: use the slash command `/minigame input:wroom guess <word>`. In Co-op just post the word in the channel.",
                ));
            }
            Some("guess") => {
                let word = parts.next().unwrap_or_default();
                return Some(
                    match graphite_services::wordle_race_guess_v1(pool, user, word).await {
                        Ok(guess) => {
                            for event in &guess.events {
                                post_text(http, guess.channel, render_wordle_room(event)).await;
                            }
                            let rows: Vec<String> = guess
                                .board
                                .iter()
                                .map(|(word, marks)| {
                                    let tiles: String = marks
                                        .chars()
                                        .map(|mark| match mark {
                                            'G' => '🟩',
                                            'Y' => '🟨',
                                            _ => '⬛',
                                        })
                                        .collect();
                                    format!("{tiles} `{}`", word.to_ascii_uppercase())
                                })
                                .collect();
                            Reply::private(rows.join("\n"))
                        }
                        Err(error) => Reply::private(format!("Wordle Race: {error}")),
                    },
                );
            }
            _ => {
                return Some(Reply::private(
                    "Wordle multiplayer (2-8 players, no rewards): `g mg wroom create [coop|race]`, `join`, `start` (owner), `leave`. Co-op: post five-letter words in the channel. Race: private guesses with `/minigame input:wroom guess <word>`.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().filter_map(render_wordle_room).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Wordle: {error}")),
        })
    }

    /// `g mg groom create [coop|room] [en|vi] [easy|normal|hard|expert]`, `join`, `start`, `leave`,
    /// `guess <country>` (Room guesses are private: slash only).
    async fn guessr_room_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        let rest = lower.strip_prefix("groom")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let mut mode = graphite_services::GuessrRoomMode::CoOp;
                let mut language = graphite_services::GuessrLanguage::English;
                let mut difficulty = graphite_services::GuessrDifficulty::Normal;
                for word in parts {
                    match word {
                        "coop" => mode = graphite_services::GuessrRoomMode::CoOp,
                        "room" => mode = graphite_services::GuessrRoomMode::Room,
                        "en" => language = graphite_services::GuessrLanguage::English,
                        "vi" => language = graphite_services::GuessrLanguage::Vietnamese,
                        "easy" => difficulty = graphite_services::GuessrDifficulty::Easy,
                        "normal" => difficulty = graphite_services::GuessrDifficulty::Normal,
                        "hard" => difficulty = graphite_services::GuessrDifficulty::Hard,
                        "expert" => difficulty = graphite_services::GuessrDifficulty::Expert,
                        _ => {
                            return Some(Reply::private(
                                "Usage: `g mg groom create [coop|room] [en|vi] [easy|normal|hard|expert]`.",
                            ));
                        }
                    }
                }
                graphite_services::guessr_room_create_v1(
                    pool,
                    guild,
                    channel,
                    user,
                    (mode, language, difficulty),
                )
                .await
            }
            Some("join") => graphite_services::guessr_room_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::guessr_room_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::guessr_room_leave_v1(pool, channel, user).await,
            Some("guess") => {
                // The original-case text after `guess` is the country name.
                let name = trimmed
                    .split_once(char::is_whitespace)
                    .and_then(|(_, tail)| tail.trim().split_once(char::is_whitespace))
                    .map_or("", |(_, name)| name.trim());
                return Some(
                    match graphite_services::guessr_room_guess_v1(pool, user, name, slash).await {
                        Ok(guess) => {
                            for event in &guess.events {
                                post_text(http, guess.channel, Some(render_guessr_room(event)))
                                    .await;
                            }
                            Reply::private("Guess recorded.")
                        }
                        Err(error) => Reply::private(format!("Guessr: {error}")),
                    },
                );
            }
            _ => {
                return Some(Reply::private(
                    "Guessr multiplayer (2-8 players, no rewards, 5 rounds): `g mg groom create [coop|room] [en|vi] [easy|normal|hard|expert]`, `join`, `start` (owner), `leave`. Co-op: one shared `g mg groom guess <country>` after 10 s of discussion. Room: private guesses with `/minigame input:groom guess <country>`.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().map(render_guessr_room).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Guessr: {error}")),
        })
    }

    /// `g mg troom create [coop|room] [en|vi] [easy|normal|hard|expert]`, `join`, `start`, `leave`.
    async fn trivia_room_command(
        &self,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("troom")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let mut mode = graphite_services::TriviaRoomMode::CoOp;
                let mut language = graphite_services::TriviaLanguage::English;
                let mut difficulty = graphite_services::TriviaDifficulty::Normal;
                let mut topic = None;
                let topics = graphite_services::trivia_topics();
                for word in parts {
                    match word {
                        "coop" => mode = graphite_services::TriviaRoomMode::CoOp,
                        "room" => mode = graphite_services::TriviaRoomMode::Room,
                        "team" => mode = graphite_services::TriviaRoomMode::Team,
                        "en" => language = graphite_services::TriviaLanguage::English,
                        "vi" => language = graphite_services::TriviaLanguage::Vietnamese,
                        "easy" => difficulty = graphite_services::TriviaDifficulty::Easy,
                        "normal" => difficulty = graphite_services::TriviaDifficulty::Normal,
                        "hard" => difficulty = graphite_services::TriviaDifficulty::Hard,
                        "expert" => difficulty = graphite_services::TriviaDifficulty::Expert,
                        _ if topics.iter().any(|known| known == word) => topic = Some(word),
                        _ => {
                            return Some(Reply::private(format!(
                                "Usage: `g mg troom create [coop|room|team] [en|vi] [easy|normal|hard|expert] [topic]`. Topics: {}.",
                                topics.join(", ")
                            )));
                        }
                    }
                }
                graphite_services::trivia_room_create_v1(
                    pool,
                    guild,
                    channel,
                    user,
                    (mode, language, difficulty),
                    topic,
                )
                .await
            }
            Some("join") => graphite_services::trivia_room_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::trivia_room_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::trivia_room_leave_v1(pool, channel, user).await,
            _ => {
                return Some(Reply::private(
                    "Trivia multiplayer (2-8 players, no rewards, 5 rounds): `g mg troom create [coop|room|team] [en|vi] [easy|normal|hard|expert] [topic]`, `join`, `start` (owner), `leave`. Team needs an even 4-8 players. Post the exact answer as your whole message.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().map(render_trivia_room).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Trivia: {error}")),
        })
    }

    /// Whether the message was handled as an answer in an active Trivia room.
    async fn trivia_room_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::trivia_room_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        match graphite_services::trivia_room_answer_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await
        {
            Ok(events) => {
                for event in &events {
                    post_text(&ctx.http, channel, Some(render_trivia_room(event))).await;
                }
            }
            Err(error) => warn!(%error, "trivia room answer failed"),
        }
        true
    }

    /// Whether the message was handled as a Wordle Co-op guess in its channel.
    async fn wordle_coop_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::wordle_coop_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        match graphite_services::wordle_coop_guess_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await
        {
            Ok(events) => {
                for event in &events {
                    post_text(&ctx.http, channel, render_wordle_room(event)).await;
                }
            }
            Err(error) => warn!(%error, "wordle co-op guess failed"),
        }
        true
    }

    async fn race_command(
        &self,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("race")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let mut language = ChainLanguage::English;
                let mut class = graphite_services::TypingClass::Standard;
                for token in parts {
                    match token {
                        "en" => language = ChainLanguage::English,
                        "vi" => language = ChainLanguage::Vietnamese,
                        "sprint" => class = graphite_services::TypingClass::Sprint,
                        "standard" => class = graphite_services::TypingClass::Standard,
                        "endurance" => class = graphite_services::TypingClass::Endurance,
                        _ => {
                            return Some(Reply::private(
                                "Usage: `g mg race create [en|vi] [sprint|standard|endurance]`.",
                            ));
                        }
                    }
                }
                graphite_services::race_create_v1(pool, guild, channel, user, language, class).await
            }
            Some("join") => graphite_services::race_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::race_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::race_leave_v1(pool, channel, user).await,
            _ => {
                return Some(Reply::private(
                    "Typing Race (2-8 players, no rewards): `g mg race create [en|vi] [sprint|standard|endurance]`, `join`, `start` (owner), `leave`. When it starts, type the prompt as a normal message.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().filter_map(render_race).collect();
                Reply::public(text.join("\n"))
            }
            Err(error) => Reply::private(format!("Typing Race: {error}")),
        })
    }

    /// Whether the message was handled as a move in an active Typing Race in its channel.
    async fn race_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::race_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        match graphite_services::race_submit_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await
        {
            Ok(events) => {
                for event in &events {
                    post_text(&ctx.http, channel, render_race(event)).await;
                }
            }
            Err(error) => warn!(%error, "typing race move failed"),
        }
        true
    }

    async fn truths_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        let rest = lower.strip_prefix("truths")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let pool = self.app.store.pool();
        let action = rest.split_whitespace().next();
        let outcome = match action {
            Some("create") => {
                let mut times = rest.split_whitespace().skip(1).map(str::parse::<i32>);
                let (author, vote) = (times.next().transpose(), times.next().transpose());
                let (Ok(author), Ok(vote)) = (author, vote) else {
                    return Some(Reply::private(
                        "Usage: `g mg truths create [author seconds 30-180] [vote seconds 15-90]`.",
                    ));
                };
                graphite_services::truths_create_v1(pool, guild, channel, user, author, vote).await
            }
            Some("join") => graphite_services::truths_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::truths_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::truths_leave_v1(pool, channel, user).await,
            Some("report") if !slash => {
                return Some(Reply::private(
                    "Reports are private: use the slash command `/minigame input:truths report <harassment|offensive|privacy|spam|other> [note]`.",
                ));
            }
            Some("report") => {
                let mut words = rest.split_whitespace().skip(1);
                let Some(category) = words
                    .next()
                    .and_then(graphite_services::ReportCategory::parse)
                else {
                    return Some(Reply::private(
                        "Usage: `report <harassment|offensive|privacy|spam|other> [note]`.",
                    ));
                };
                let note = words.collect::<Vec<_>>().join(" ");
                return Some(
                    match graphite_services::report_truths_v1(pool, channel, user, category, &note)
                        .await
                    {
                        Ok(id) => Reply::private(format!(
                            "Report #{id} sent to the moderators. Your identity stays private and nothing is punished automatically."
                        )),
                        Err(graphite_services::ReportError::Database(_)) => {
                            Reply::private("Reports are unavailable right now.")
                        }
                        Err(error) => Reply::private(format!("Report: {error}")),
                    },
                );
            }
            Some("submit" | "vote") if !slash => {
                return Some(Reply::private(
                    "Statements and votes are private: use the slash command `/minigame` with `input:truths ...` (a typed message would be visible to everyone).",
                ));
            }
            Some("submit") => {
                let body = trimmed.get(trimmed.to_ascii_lowercase().find("submit")? + 6..)?;
                let fields: Vec<&str> = body.split('|').map(str::trim).collect();
                let [first, second, third, lie] = fields.as_slice() else {
                    return Some(Reply::private(
                        "Usage: `submit <statement> | <statement> | <statement> | <number of the lie 1-3>`.",
                    ));
                };
                let Ok(lie) = lie.parse::<usize>() else {
                    return Some(Reply::private("The last field must be 1, 2 or 3."));
                };
                match graphite_services::truths_submit_v1(pool, user, [first, second, third], lie)
                    .await
                {
                    Ok(outcome) => {
                        for event in &outcome.events {
                            post_text(http, outcome.channel, render_truths(event)).await;
                        }
                        return Some(Reply::private("Submitted. Voting is open."));
                    }
                    Err(error) => return Some(Reply::private(truths_error_text(&error))),
                }
            }
            Some("vote") => {
                let choice = rest.split_whitespace().nth(1).and_then(|n| n.parse().ok());
                let Some(choice) = choice else {
                    return Some(Reply::private("Usage: `vote <1-3>`."));
                };
                return Some(
                    match graphite_services::truths_vote_v1(pool, user, choice).await {
                        Ok(()) => Reply::private("Vote recorded."),
                        Err(error) => Reply::private(truths_error_text(&error)),
                    },
                );
            }
            _ => {
                return Some(Reply::private(
                    "Two Truths and a Lie (3-12 players, no rewards): `g mg truths create`, `join`, `start` (owner), `leave`. Statements and votes are private and go through the slash command: `/minigame input:truths submit a | b | c | <lie number>` , `/minigame input:truths vote <1-3>` and `/minigame input:truths report <category> [note]`.",
                ));
            }
        };
        Some(match outcome {
            Ok(outcome) => {
                let text: Vec<String> = outcome.events.iter().filter_map(render_truths).collect();
                Reply::public(text.join(
                    "
",
                ))
            }
            Err(error) => Reply::private(truths_error_text(&error)),
        })
    }

    /// A button under an earlier reply. The result takes the place of that reply.
    async fn press(
        &self,
        http: &serenity::http::Http,
        component: &serenity::all::ComponentInteraction,
        key: &str,
    ) {
        let user = component.user.id.get();
        let guild = component.guild_id.map(|guild| guild.get());
        let lang = self.app.lang(user, guild, Some(&component.locale)).await;
        let allowed = self.ingress.allow(user, std::time::Instant::now());
        let turn = if allowed {
            self.commands.take().await
        } else {
            None
        };
        let refused = if !allowed {
            Err(TOO_FAST)
        } else if turn.is_none() {
            // The offer stays valid.
            Err(TOO_BUSY)
        } else {
            match Uuid::parse_str(key).map(|key| self.app.offers.take(key, user)) {
                Ok(Taken::Yours(offer)) => Ok(offer),
                Ok(Taken::SomeoneElses) => Err("That button belongs to someone else."),
                Ok(Taken::Gone) | Err(_) => {
                    Err("That button is used up or too old. Run the command again.")
                }
            }
        };
        let message = CreateInteractionResponseMessage::new();
        let response = match refused {
            Err(text) => CreateInteractionResponse::Message(
                message.content(i18n::translate(lang, text)).ephemeral(true),
            ),
            Ok(offer) => {
                let id = offer.id;
                let reply = self
                    .app
                    .execute(CommandRequest {
                        id,
                        payload: offer.payload,
                        discord_user_id: user,
                        external_request_key: format!("discord:button:{key}"),
                        guild_id: guild,
                        channel_id: component.channel_id.get(),
                    })
                    .await;
                let look = surface::dress(&self.app.offers, user, id, lang, reply);
                CreateInteractionResponse::UpdateMessage(
                    message
                        .content(look.content)
                        .embeds(look.embed.into_iter().collect())
                        .components(look.rows)
                        .allowed_mentions(CreateAllowedMentions::new()),
                )
            }
        };
        drop(turn);
        if let Err(error) = component.create_response(http, response).await {
            warn!(%error, "failed to respond to a button");
        }
    }

    /// Says that nothing was done, but only a few times at once: a busy bot must not queue apologies.
    async fn too_busy(&self, http: &serenity::http::Http, message: &Message) {
        if let Ok(_few) = self.apologies.try_acquire() {
            let lang = i18n::channel_lang(message.channel_id.get());
            let answer = serenity::builder::CreateMessage::new()
                .content(i18n::translate(lang, TOO_BUSY))
                .reference_message(message)
                .allowed_mentions(CreateAllowedMentions::new());
            if let Err(error) = message.channel_id.send_message(http, answer).await {
                warn!(%error, "failed to answer a message");
            }
        }
    }

    /// Answers a typed message in the author's language, without notifying anyone.
    async fn reply(
        &self,
        http: &serenity::http::Http,
        message: &Message,
        id: CommandId,
        reply: Reply,
    ) {
        let guild = message.guild_id.map(|guild| guild.get());
        let user = message.author.id.get();
        let lang = self.app.lang(user, guild, None).await;
        let look = surface::dress(&self.app.offers, user, id, lang, reply);
        let plain = |content: String| {
            serenity::builder::CreateMessage::new()
                .content(content)
                .reference_message(message)
                .allowed_mentions(CreateAllowedMentions::new())
        };
        let mut answer = plain(look.content)
            .embeds(look.embed.into_iter().collect())
            .components(look.rows);
        let mut instead = None;
        if let Some((file, words)) = look.picture {
            answer = answer.add_file(file);
            instead = Some(words);
        }
        let mut sent = message.channel_id.send_message(http, answer).await;
        // Many servers do not let bots attach files, and the clock of the run is ticking.
        if let (Err(_), Some(words)) = (&sent, instead) {
            sent = message.channel_id.send_message(http, plain(words)).await;
        }
        if let Err(error) = sent {
            warn!(%error, "failed to answer a message");
        }
    }

    /// Answers `g verify`. A link is a credential, so it only ever goes into a DM.
    async fn verify_message(
        &self,
        http: &serenity::http::Http,
        message: &Message,
        args: &str,
    ) -> String {
        let user = message.author.id.get();
        let guild = message.guild_id.map(|guild| guild.get());
        let lang = self.app.lang(user, guild, None).await;
        let link = if args.trim().is_empty() {
            self.app.verify_link(user, lang).await
        } else {
            None
        };
        let link = match link {
            None => return self.app.verify_command(user, args).await,
            Some(Err(problem)) => return problem,
            Some(Ok(link)) if guild.is_none() => return link,
            Some(Ok(link)) => link,
        };
        let private = serenity::builder::CreateMessage::new().content(i18n::translate(lang, &link));
        let sent = match message.author.create_dm_channel(http).await {
            Ok(dm) => dm.id.send_message(http, private).await.map(|_| ()),
            Err(error) => Err(error),
        };
        match sent {
            Ok(()) => "I sent you a private message with the link.".to_owned(),
            Err(error) => {
                warn!(%error, "a verification link could not be delivered");
                "I could not send you a private message. Allow direct messages from this server, then send `g verify` again.".to_owned()
            }
        }
    }

    /// A button of a room: `mg:<channel of the room>:<command>`.
    async fn room_component(
        &self,
        http: &serenity::http::Http,
        component: &serenity::all::ComponentInteraction,
    ) {
        let parts: Vec<&str> = component.data.custom_id.splitn(3, ':').collect();
        let ([_, room, command], Some(guild)) = (parts.as_slice(), component.guild_id) else {
            return;
        };
        let (guild, user) = (guild.get(), component.user.id.get());
        let here = component.channel_id.get();
        i18n::remember_channel(here, guild);
        let lang = self
            .app
            .lang(user, Some(guild), Some(&component.locale))
            .await;
        let reply = if self.ingress.allow(user, std::time::Instant::now()) {
            let room = room.parse().unwrap_or(here);
            let answer = self
                .bomb_command(http, true, guild, room, user, command)
                .await;
            match answer {
                // Pressed under the announcement: the room itself gets the news.
                Some(reply) if room != here && !reply.ephemeral => {
                    post_text(http, room, Some(reply.content)).await;
                    Reply::private(format!("Done in <#{room}>."))
                }
                Some(reply) => reply,
                None => return,
            }
        } else {
            Reply::private(TOO_FAST)
        };
        let ephemeral = reply.ephemeral;
        let look = surface::dress(&self.app.offers, user, CommandId::Minigame, lang, reply);
        let response = CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(look.content)
                .embeds(look.embed.into_iter().collect())
                .components(look.rows)
                .allowed_mentions(CreateAllowedMentions::new())
                .ephemeral(ephemeral),
        );
        if let Err(error) = component.create_response(http, response).await {
            warn!(%error, "failed to respond to a room button");
        }
    }

    /// Finds or opens the room a multiplayer command is about, and runs it there (Spec §93.4).
    async fn room_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        word: &str,
        input: &str,
    ) -> Option<Reply> {
        let pool = self.app.store.pool();
        let lower = input.trim().to_ascii_lowercase();
        let second = lower
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        if second == "create" {
            return self
                .open_room(http, slash, (guild, channel, user), word, &lower)
                .await;
        }
        let game = room_game(word);
        let found = match graphite_services::find_room_v1(pool, channel, user, game).await {
            Ok(found) => found,
            Err(error) => return Some(internal_error("find the room", error)),
        };
        let room = found.unwrap_or(channel);
        if found.is_some() && word != "room" {
            if second == "leave" {
                match graphite_services::room_unqueue_v1(pool, room, user).await {
                    Ok(false) => {}
                    Ok(true) => return Some(Reply::private("You left the waiting list.")),
                    Err(error) => return Some(Reply::private(format!("Room: {error}"))),
                }
            }
            if second == "join" {
                match graphite_services::room_wait_v1(pool, room, user).await {
                    Ok(None) | Err(BombError::NoLobby) => {}
                    Ok(Some(place)) => {
                        return Some(Reply::private(format!(
                            "The room is full or playing; you are number {place} on the waiting list."
                        )));
                    }
                    Err(error) => return Some(Reply::private(format!("Room: {error}"))),
                }
            }
        }
        let reply = if word == "room" {
            self.room_authority(http, room, user, &lower).await
        } else {
            self.game_command(http, slash, guild, room, user, input)
                .await?
        };
        // Someone who joined from outside cannot see a private thread yet.
        if second == "join" && !reply.ephemeral {
            self.add_to_room_thread(http, room, user).await;
        }
        // A seat may have come free.
        if word == "room" || second == "leave" || second == "join" {
            match graphite_services::room_fill_v1(pool, room).await {
                Ok(seated) => {
                    for player in seated {
                        self.add_to_room_thread(http, room, player).await;
                        post_text(http, room, Some(format!("<@{player}> took a free seat."))).await;
                    }
                }
                Err(error) => warn!(%error, "filling a room from its waiting list failed"),
            }
        }
        if room == channel || reply.ephemeral {
            return Some(reply);
        }
        post_text(http, room, Some(reply.content)).await;
        Some(Reply::private(format!("Done in <#{room}>.")))
    }

    /// Opens a lobby in a private thread, or in this channel when asked to.
    async fn open_room(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        word: &str,
        lower: &str,
    ) -> Option<Reply> {
        let pool = self.app.store.pool();
        let (input, asked_here) = lower
            .strip_suffix(" here")
            .map_or((lower, false), |input| (input, true));
        let in_thread = matches!(
            serenity::all::ChannelId::new(channel).to_channel(http).await,
            Ok(serenity::all::Channel::Guild(found)) if found.thread_metadata.is_some()
        );
        if asked_here || in_thread {
            let mut reply = self
                .game_command(http, slash, guild, channel, user, input)
                .await?;
            if !reply.ephemeral {
                reply.links = lobby_links(word, channel);
            }
            return Some(reply);
        }
        // The lobby is made first, so that a refused command leaves no thread behind.
        let placeholder = (Uuid::now_v7().as_u64_pair().1 >> 2).max(1);
        let reply = self
            .game_command(http, slash, guild, placeholder, user, input)
            .await?;
        if reply.ephemeral {
            return Some(reply);
        }
        let mut thread = serenity::builder::CreateThread::new(room_name(word))
            .kind(serenity::all::ChannelType::PrivateThread)
            .invitable(false);
        if word == "troom" && !input.contains("coop") {
            thread = thread.rate_limit_per_user(5);
        }
        let made = serenity::all::ChannelId::new(channel)
            .create_thread(http, thread)
            .await;
        let placed = match made {
            Ok(made) => {
                let room = made.id.get();
                graphite_services::place_room_v1(pool, placeholder, room, channel)
                    .await
                    .map(|()| room)
                    .map_err(|error| error.to_string())
            }
            Err(error) => Err(error.to_string()),
        };
        let room = match placed {
            Ok(room) => room,
            Err(error) => {
                warn!(%error, "failed to open a room thread");
                if let Err(error) = graphite_services::drop_room_v1(pool, placeholder).await {
                    warn!(%error, "failed to drop a lobby without a thread");
                }
                return Some(Reply::private(format!(
                    "I could not open a private thread here; I need Create Private Threads and Send Messages in Threads. To play in this channel instead: `g mg {input} here`."
                )));
            }
        };
        i18n::remember_channel(room, guild);
        if let Err(error) = http
            .add_thread_channel_member(room.into(), user.into())
            .await
        {
            warn!(%error, "failed to add the owner to a room thread");
        }
        let lang = i18n::channel_lang(room);
        let message = serenity::builder::CreateMessage::new()
            .content(i18n::translate(lang, &reply.content))
            .components(vec![surface::link_row(lang, lobby_links(word, room))])
            .allowed_mentions(CreateAllowedMentions::new());
        if let Err(error) = serenity::all::ChannelId::new(room)
            .send_message(http, message)
            .await
        {
            warn!(%error, "failed to post a lobby");
        }
        let mut reply = Reply::public(format!(
            "<@{user}> opened a {} room: <#{room}>",
            room_name(word)
        ));
        reply.links = lobby_links(word, room);
        reply.links.truncate(1);
        Some(reply)
    }

    /// `room ...`: what every game's lobby shares.
    async fn room_authority(
        &self,
        http: &serenity::http::Http,
        room: u64,
        user: u64,
        lower: &str,
    ) -> Reply {
        use graphite_services::RoomAction;
        let pool = self.app.store.pool();
        let words: Vec<&str> = lower.split_whitespace().skip(1).collect();
        let target = words.get(1).and_then(|word| parse_user_mention(word));
        match words.as_slice() {
            [verb @ ("watch" | "unwatch")] => {
                let watch = *verb == "watch";
                return match graphite_services::room_watch_v1(pool, room, user, watch).await {
                    Ok(()) if watch => {
                        self.add_to_room_thread(http, room, user).await;
                        Reply::public(format!("👀 <@{user}> is watching."))
                    }
                    Ok(()) => Reply::private("You stopped watching this room."),
                    Err(error) => Reply::private(format!("Room: {error}")),
                };
            }
            ["code"] => {
                return match graphite_services::room_code_v1(pool, room, user).await {
                    Ok(code) => Reply::private(format!(
                        "Invite code: `{code}`. Others use `g mg join {code}` or `g mg watch {code}`."
                    )),
                    Err(error) => Reply::private(format!("Room: {error}")),
                };
            }
            ["again"] => {
                return match graphite_services::room_again_v1(pool, room, user).await {
                    Ok((word, view)) => {
                        let mut reply =
                            Reply::public(format!("Another round!\n{}", render_room(&view)));
                        reply.links = lobby_links(word, room);
                        reply
                    }
                    Err(error) => Reply::private(format!("Room: {error}")),
                };
            }
            _ => {}
        }
        let action = match (words.as_slice(), target) {
            ([], _) => {
                return match graphite_services::room_view_v1(pool, room).await {
                    Ok(view) => Reply::private(render_room(&view)),
                    Err(BombError::NoLobby) => Reply::private(ROOM_USAGE),
                    Err(error) => Reply::private(format!("Room: {error}")),
                };
            }
            (["ready"], _) => RoomAction::Ready(true),
            (["unready"], _) => RoomAction::Ready(false),
            (["lock"], _) => RoomAction::Lock(true),
            (["unlock"], _) => RoomAction::Lock(false),
            (["close"], _) => RoomAction::Close,
            (["invite", _], Some(target)) => RoomAction::Invite(target),
            (["spectator", _], Some(target)) => RoomAction::Spectator(target),
            (["kick", _], Some(target)) => RoomAction::Kick(target),
            (["ban", _], Some(target)) => RoomAction::Ban(target),
            (["unban", _], Some(target)) => RoomAction::Unban(target),
            (["transfer", _], Some(target)) => RoomAction::Transfer(target),
            _ => return Reply::private(ROOM_USAGE),
        };
        let view = match graphite_services::room_action_v1(pool, room, user, action).await {
            Ok(view) => view,
            Err(error) => return Reply::private(format!("Room: {error}")),
        };
        if let RoomAction::Spectator(target) = action {
            self.add_to_room_thread(http, room, target).await;
        }
        if let RoomAction::Kick(target) | RoomAction::Ban(target) = action
            && matches!(
                graphite_services::is_room_thread_v1(pool, room).await,
                Ok(true)
            )
            && let Err(error) = http
                .remove_thread_channel_member(room.into(), target.into())
                .await
        {
            warn!(%error, "failed to remove a player from a room thread");
        }
        let ready = view.players.iter().filter(|(_, ready)| *ready).count();
        let all = view.players.len();
        Reply::public(match action {
            RoomAction::Ready(true) => format!("✅ <@{user}> is ready ({ready}/{all})."),
            RoomAction::Ready(false) => format!("<@{user}> is not ready ({ready}/{all})."),
            RoomAction::Lock(true) => "🔒 The room is locked; only invited people can join.".into(),
            RoomAction::Lock(false) => "🔓 The room is open again.".into(),
            RoomAction::Invite(target) => format!("<@{target}> may join this room."),
            RoomAction::Spectator(target) => format!("👀 <@{target}> is watching."),
            RoomAction::Kick(target) => format!("<@{target}> was removed from the room."),
            RoomAction::Ban(target) => format!("<@{target}> was banned from the room."),
            RoomAction::Unban(target) => format!("<@{target}> may join again."),
            RoomAction::Transfer(target) => format!("<@{target}> owns the room now."),
            RoomAction::Close => "The owner closed the room.".into(),
        })
    }

    /// A button or menu of a Werewolf table: `ww:<command>`, with the chosen values after it.
    async fn werewolf_component(
        &self,
        http: &serenity::http::Http,
        component: &serenity::all::ComponentInteraction,
    ) {
        let (Some(command), Some(guild)) = (
            component.data.custom_id.strip_prefix("ww:"),
            component.guild_id,
        ) else {
            return;
        };
        let user = component.user.id.get();
        let name = component
            .member
            .as_ref()
            .map_or(component.user.name.as_str(), |member| member.display_name());
        self.werewolf.remember_name(user, name);
        let (content, rows) = if !self.ingress.allow(user, std::time::Instant::now()) {
            (TOO_FAST.to_owned(), Vec::new())
        } else if let Some(menu) = command.strip_prefix("menu ") {
            self.werewolf.menu(user, menu).await
        } else {
            let mut input = format!("werewolf {command}");
            if let serenity::all::ComponentInteractionDataKind::StringSelect { values } =
                &component.data.kind
            {
                for value in values {
                    input.push(' ');
                    input.push_str(value);
                }
            }
            let channel = component.channel_id.get();
            let reply = self
                .bomb_command(http, true, guild.get(), channel, user, &input)
                .await;
            let Some(reply) = reply else {
                return;
            };
            (reply.content, Vec::new())
        };
        let response = CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(content)
                .components(rows)
                .allowed_mentions(CreateAllowedMentions::new())
                .ephemeral(true),
        );
        if let Err(error) = component.create_response(http, response).await {
            warn!(%error, "failed to respond to a Werewolf button");
        }
    }

    /// Text in a running table's thread. By day the living may write, and a copy is kept for
    /// reports; everything else is removed. Returns whether the message was removed.
    async fn werewolf_message(&self, http: &serenity::http::Http, message: &Message) -> bool {
        let Some(table) = self.werewolf.table_in(message.channel_id.get()) else {
            return false;
        };
        let author = message.author.id.get();
        if table.state != graphite_services::WerewolfTableState::Active
            || table.wolf_channel == Some(message.channel_id.get())
        {
            return false;
        }
        if table.is_day() && table.alive.contains(&author) {
            if let Err(error) = graphite_services::werewolf_day_message_v1(
                self.app.store.pool(),
                table.match_id,
                message.id.get(),
                author,
                &message.content,
            )
            .await
            {
                warn!(%error, "could not record a Werewolf day message");
            }
            return false;
        }
        if let Err(error) = message.delete(http).await {
            warn!(%error, "could not remove a message from a Werewolf thread");
        }
        true
    }

    async fn werewolf_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        input: &str,
    ) -> Option<Reply> {
        use graphite_services::{WerewolfAct, WerewolfBallot};
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("werewolf")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let pool = self.app.store.pool();
        let mut words = rest.split_whitespace();
        let action = words.next();
        let table = self.werewolf.table(guild);
        // A server has one table, so its lobby commands work from any channel.
        let channel = table.as_ref().map_or(channel, |table| table.thread);
        let error_reply = |error: &BombError| Reply::private(werewolf_host::error_text(error));
        match action {
            Some("create") => {
                return Some(match self.werewolf.open(http, guild, channel, user).await {
                    Ok(text) => Reply::public(text),
                    Err(text) => Reply::private(text),
                });
            }
            Some("ready") => {
                let ready = graphite_services::werewolf_ready_v1(pool, channel, user).await;
                self.werewolf.wake.notify_one();
                return Some(match ready {
                    Ok(true) => Reply::private("Bạn đã sẵn sàng."),
                    Ok(false) => Reply::private("Bạn đã bỏ sẵn sàng."),
                    Err(error) => error_reply(&error),
                });
            }
            Some("report") => {
                let category = words.next().unwrap_or_default();
                return Some(
                    match graphite_services::werewolf_report_v1(pool, guild, user, category).await {
                        Ok(()) => Reply::private(
                            "Đã gửi báo cáo. Danh tính của bạn được giữ kín và không ai bị phạt tự động.",
                        ),
                        Err(error) => error_reply(&error),
                    },
                );
            }
            _ => {}
        }
        let lobby = match action {
            Some("join") => {
                if graphite_services::werewolf_restricted_v1(pool, user)
                    .await
                    .unwrap_or(false)
                {
                    return Some(Reply::private(werewolf_host::RESTRICTED));
                }
                Some(graphite_services::werewolf_join_v1(pool, channel, user).await)
            }
            Some("start") => {
                let present: Vec<u64> = table.as_ref().map_or_else(Vec::new, |table| {
                    self.werewolf
                        .hub
                        .people(guild, table.voice)
                        .into_iter()
                        .map(|(user, _)| user)
                        .collect()
                });
                Some(graphite_services::werewolf_start_v1(pool, channel, user, &present).await)
            }
            Some("leave") => Some(graphite_services::werewolf_leave_v1(pool, channel, user).await),
            _ => None,
        };
        if let Some(outcome) = lobby {
            return Some(match outcome {
                Ok(events) => {
                    self.werewolf.narrate(http, channel, &events).await;
                    Reply::private(match action {
                        Some("join") => {
                            "Bạn đã vào bàn. Hãy vào phòng thoại của bàn rồi bấm **Sẵn sàng**."
                        }
                        Some("start") => "Ván chơi bắt đầu.",
                        _ => "Bạn đã rời bàn.",
                    })
                }
                Err(error) => error_reply(&error),
            });
        }
        if !slash {
            return Some(Reply::private(
                "Ma Sói có giọng dẫn tiếng Việt, 6–16 người, không có thưởng. `g werewolf create` mở bàn; sau đó dùng các nút trong luồng của bàn. Mọi việc bí mật chỉ làm bằng nút hoặc lệnh `/`, không gõ ra kênh.",
            ));
        }
        let seat = |word: Option<&str>| {
            word.and_then(|word| word.parse::<usize>().ok())
                .and_then(|number| number.checked_sub(1))
        };
        let act = match action {
            Some("role" | "status") => {
                return Some(
                    match graphite_services::werewolf_card_v1(pool, user).await {
                        Ok(card) => Reply::private(werewolf_host::render_card(&card)),
                        Err(error) => error_reply(&error),
                    },
                );
            }
            Some("protect") => seat(words.next()).map(WerewolfAct::Protect),
            Some("bite") => seat(words.next()).map(WerewolfAct::Bite),
            Some("poison") => seat(words.next()).map(WerewolfAct::Poison),
            Some("inspect") => seat(words.next()).map(WerewolfAct::Inspect),
            Some("hunt") => seat(words.next()).map(WerewolfAct::Hunt),
            Some("pair") => match (seat(words.next()), seat(words.next())) {
                (Some(a), Some(b)) => Some(WerewolfAct::Pair(a, b)),
                _ => None,
            },
            Some("heal") => Some(WerewolfAct::Heal),
            Some("nominate") => match words.next() {
                Some("blank") => Some(WerewolfAct::Nominate(None)),
                other => seat(other).map(|target| WerewolfAct::Nominate(Some(target))),
            },
            Some("early") => Some(WerewolfAct::EarlyEnd),
            Some("done") => Some(WerewolfAct::DefenseDone),
            Some("vote") => match words.next() {
                Some("execute") => Some(WerewolfAct::Vote(WerewolfBallot::Execute)),
                Some("spare") => Some(WerewolfAct::Vote(WerewolfBallot::Spare)),
                Some("blank") => Some(WerewolfAct::Vote(WerewolfBallot::Blank)),
                _ => None,
            },
            _ => None,
        };
        let Some(act) = act else {
            return Some(Reply::private(
                "Không có hành động này. Ghế được đánh số từ 1; hãy dùng `role` để xem vai và ghế.",
            ));
        };
        Some(
            match graphite_services::werewolf_act_v1(pool, user, act).await {
                Ok(outcome) => {
                    self.werewolf
                        .narrate(http, outcome.channel, &outcome.events)
                        .await;
                    Reply::private(match outcome.note {
                        graphite_services::WerewolfNote::Accepted => "Đã ghi nhận.".to_owned(),
                        graphite_services::WerewolfNote::Alignment { seat, wolf } => format!(
                            "Ghế {} **{}** Ma Sói.",
                            seat + 1,
                            if wolf { "là" } else { "không phải" }
                        ),
                    })
                }
                Err(error) => error_reply(&error),
            },
        )
    }

    async fn bomb_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        guild: u64,
        channel: u64,
        user: u64,
        input: &str,
    ) -> Option<Reply> {
        let first = input.split_whitespace().next()?.to_ascii_lowercase();
        // `watch` alone, or with a short word, is still a Wordle guess.
        let code = match input.split_whitespace().collect::<Vec<_>>().as_slice() {
            [_, code] if code.len() == 6 && matches!(first.as_str(), "join" | "watch") => {
                Some((*code).to_owned())
            }
            _ => None,
        };
        // A frozen account cannot play, but it may always give up its seat.
        if (ROOM_GAMES.contains(&first.as_str()) || code.is_some())
            && !input.trim().to_ascii_lowercase().ends_with(" leave")
        {
            if graphite_services::minigames_paused() {
                return Some(Reply::private(PAUSED));
            }
            if let Some(blocked) = self
                .app
                .gate_reply(user, graphite_services::EnforcementGate::Commands)
                .await
            {
                return Some(blocked);
            }
        }
        if let Some(code) = code {
            return self
                .code_command(http, slash, (guild, channel, user), &first, &code)
                .await;
        }
        if first == "room" || (ROOM_GAMES.contains(&first.as_str()) && first != "werewolf") {
            return self
                .room_command(http, slash, (guild, channel, user), &first, input)
                .await;
        }
        self.game_command(http, slash, guild, channel, user, input)
            .await
    }

    /// `join <code>` and `watch <code>`: into a room from anywhere in its server.
    async fn code_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        (guild, channel, user): (u64, u64, u64),
        verb: &str,
        code: &str,
    ) -> Option<Reply> {
        let pool = self.app.store.pool();
        let (room, word) =
            match graphite_services::room_redeem_code_v1(pool, guild, user, code).await {
                Ok(found) => found,
                Err(error) => return Some(Reply::private(format!("Room: {error}"))),
            };
        i18n::remember_channel(room, guild);
        if verb == "watch" {
            if let Err(error) = graphite_services::room_watch_v1(pool, room, user, true).await {
                return Some(Reply::private(format!("Room: {error}")));
            }
            self.add_to_room_thread(http, room, user).await;
            return Some(Reply::private(format!("You are watching <#{room}>.")));
        }
        let input = format!("{word} join");
        let reply = self
            .room_command(http, slash, (guild, room, user), word, &input)
            .await?;
        if room == channel || reply.ephemeral {
            return Some(reply);
        }
        post_text(http, room, Some(reply.content)).await;
        Some(Reply::private(format!("Done in <#{room}>.")))
    }

    /// Lets someone read a private room thread; does nothing for a room played in a channel.
    async fn add_to_room_thread(&self, http: &serenity::http::Http, room: u64, user: u64) {
        let thread = graphite_services::is_room_thread_v1(self.app.store.pool(), room).await;
        if matches!(thread, Ok(true))
            && let Err(error) = http
                .add_thread_channel_member(room.into(), user.into())
                .await
        {
            warn!(%error, "failed to add someone to a room thread");
        }
    }

    /// The rules of one game, for a room played in `channel`.
    async fn game_command(
        &self,
        http: &serenity::http::Http,
        slash: bool,
        guild: u64,
        channel: u64,
        user: u64,
        input: &str,
    ) -> Option<Reply> {
        if input.trim().to_ascii_lowercase().starts_with("relay") {
            return self.relay_command((guild, channel, user), input).await;
        }
        if input.trim().to_ascii_lowercase().starts_with("hroom") {
            return self
                .hangman_room_command(http, slash, (guild, channel, user), input)
                .await;
        }
        if input.trim().to_ascii_lowercase().starts_with("mrush") {
            return self
                .math_room_command(http, slash, (guild, channel, user), input)
                .await;
        }
        if input.trim().to_ascii_lowercase().starts_with("groom") {
            return self
                .guessr_room_command(http, slash, (guild, channel, user), input)
                .await;
        }
        if input.trim().to_ascii_lowercase().starts_with("troom") {
            return self
                .trivia_room_command((guild, channel, user), input)
                .await;
        }
        if input.trim().to_ascii_lowercase().starts_with("wroom") {
            return self
                .wordle_room_command(http, slash, (guild, channel, user), input)
                .await;
        }
        if input.trim().to_ascii_lowercase().starts_with("race") {
            return self.race_command((guild, channel, user), input).await;
        }
        if input.trim().to_ascii_lowercase().starts_with("truths") {
            return self
                .truths_command(http, slash, (guild, channel, user), input)
                .await;
        }
        if input.trim().to_ascii_lowercase().starts_with("werewolf") {
            return self
                .werewolf_command(http, slash, (guild, channel, user), input)
                .await;
        }
        let lower = input.trim().to_ascii_lowercase();
        let rest = lower.strip_prefix("bomb")?;
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let pool = self.app.store.pool();
        let result = match parts.next() {
            Some("create") => {
                let language = match parts.next() {
                    None | Some("en") => ChainLanguage::English,
                    Some("vi") => ChainLanguage::Vietnamese,
                    Some(_) => {
                        return Some(Reply::private("Usage: `g mg bomb create [en|vi]`."));
                    }
                };
                graphite_services::bomb_party_create_v1(pool, guild, channel, user, language).await
            }
            Some("join") => graphite_services::bomb_party_join_v1(pool, channel, user).await,
            Some("start") => graphite_services::bomb_party_start_v1(pool, channel, user).await,
            Some("leave") => graphite_services::bomb_party_leave_v1(pool, channel, user).await,
            _ => {
                return Some(Reply::private(
                    "Bomb Party (2-8 players): `g mg bomb create [en|vi]`, `join`, `start` (owner), `leave` (forfeits during a game). On your turn just type a word containing the prompt.",
                ));
            }
        };
        Some(match result {
            Ok(events) => {
                let text: Vec<String> = events.iter().filter_map(render_bomb).collect();
                Reply::public(text.join(
                    "
",
                ))
            }
            Err(error) => Reply::private(bomb_error_text(&error)),
        })
    }

    /// Whether the message was a Bomb Party move for an active match in its channel.
    async fn bomb_message(&self, ctx: &Context, message: &Message) -> bool {
        let channel = message.channel_id.get();
        if message.guild_id.is_none() || !graphite_services::bomb_party_channel_active(channel) {
            return false;
        }
        if !self.chains.allow(message.author.id.get()) {
            return true;
        }
        let result = graphite_services::bomb_party_submit_v1(
            self.app.store.pool(),
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await;
        let events = match result {
            Ok(events) => events,
            Err(error) => {
                warn!(%error, "bomb party move failed");
                return true;
            }
        };
        for event in &events {
            match event {
                BombEvent::Invalid => {
                    let _ = message.react(&ctx.http, '❌').await;
                }
                BombEvent::Repeated => {
                    let _ = message.react(&ctx.http, '🔁').await;
                }
                other => post_bomb_event(&ctx.http, channel, other).await,
            }
        }
        true
    }

    /// Treats a plain channel message as a WordChain move when its channel is one.
    async fn wordchain_message(&self, ctx: &Context, message: &Message) {
        if message.guild_id.is_none() {
            return;
        }
        let pool = self.app.store.pool();
        let channel = message.channel_id.get();
        let language = self
            .chains
            .refresh
            .get(channel, || self.chains.channel(channel), async {
                let language =
                    graphite_services::wordchain_channel_language_v1(pool, channel).await?;
                self.chains.remember(channel, language);
                Ok::<_, graphite_services::WordChainError>(language)
            })
            .await
            .flatten();
        if language.is_none()
            || !self.chains.allow(message.author.id.get())
            || self.chat_restricted(message).await
        {
            return;
        }
        let outcome = graphite_services::commit_wordchain_move_v1(
            pool,
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await;
        let emoji = match outcome {
            Ok(WordChainOutcome::Ignored) => return,
            Ok(WordChainOutcome::Rejected(WordChainRejection::Invalid)) => '❌',
            Ok(WordChainOutcome::Rejected(WordChainRejection::Repeated)) => '🔁',
            Ok(WordChainOutcome::Rejected(WordChainRejection::SameActor)) => '🚫',
            Ok(WordChainOutcome::Accepted(accepted)) => {
                if accepted.reward.is_some_and(|reward| reward.held) {
                    let text = held_note(true).trim_start().to_owned();
                    self.reply(&ctx.http, message, CommandId::Minigame, Reply::public(text))
                        .await;
                }
                if let Some(next) = accepted.finished_next {
                    let text = format!("Chain finished! New word: **{next}**");
                    self.reply(&ctx.http, message, CommandId::Minigame, Reply::public(text))
                        .await;
                }
                '✅'
            }
            Err(error) => {
                warn!(%error, "wordchain move failed");
                return;
            }
        };
        if let Err(error) = message.react(&ctx.http, emoji).await {
            warn!(%error, "failed to react to a wordchain move");
        }
    }

    /// Whether an open case keeps the author out of chat games.
    async fn chat_restricted(&self, message: &Message) -> bool {
        self.app
            .gate_reply(
                message.author.id.get(),
                graphite_services::EnforcementGate::Chat,
            )
            .await
            .is_some()
    }

    /// Records human activity in an Ambient Trivia channel and settles a correct answer.
    async fn ambient_message(&self, ctx: &Context, message: &Message) {
        if message.guild_id.is_none() {
            return;
        }
        let pool = self.app.store.pool();
        let channel = message.channel_id.get();
        let enabled = self
            .ambient
            .refresh
            .get(channel, || self.ambient.channel(channel), async {
                let enabled = graphite_services::trivia_ambient_enabled_v1(pool, channel)
                    .await?
                    .then_some(ChainLanguage::English);
                self.ambient.remember(channel, enabled);
                Ok::<_, graphite_services::AmbientError>(enabled)
            })
            .await
            .flatten()
            .is_some();
        if !enabled {
            return;
        }
        if self.ambient.throttle(channel, 30)
            && let Err(error) = graphite_services::trivia_ambient_activity_v1(pool, channel).await
        {
            warn!(%error, "ambient trivia activity write failed");
        }
        if !self.chains.allow(message.author.id.get()) || self.chat_restricted(message).await {
            return;
        }
        let outcome = graphite_services::commit_trivia_ambient_answer_v1(
            pool,
            channel,
            message.author.id.get(),
            message.id.get(),
            &message.content,
        )
        .await;
        match outcome {
            Ok(graphite_services::AmbientOutcome::Ignored) => {}
            Ok(graphite_services::AmbientOutcome::Cooldown(_)) => {
                if let Err(error) = message.react(&ctx.http, '⏳').await {
                    warn!(%error, "failed to react to an Ambient Trivia cooldown");
                }
            }
            Ok(graphite_services::AmbientOutcome::Solved {
                answer,
                difficulty,
                reward,
            }) => {
                let text = format!(
                    "Correct: **{answer}** ({difficulty}). +{} Money, +{} AEXP, +{} Account XP{}",
                    reward.money,
                    reward.activity_xp,
                    reward.account_xp,
                    held_note(reward.held)
                );
                self.reply(&ctx.http, message, CommandId::Minigame, Reply::public(text))
                    .await;
            }
            Err(error) => warn!(%error, "ambient trivia answer failed"),
        }
    }

    /// `/minigame input:ambient <en|vi|off>`: needs Manage Channels in the channel's guild.
    async fn ambient_config(
        &self,
        command: &serenity::all::CommandInteraction,
        input: &str,
    ) -> Option<Reply> {
        let input = input.to_lowercase();
        let setting = input.strip_prefix("ambient")?.trim().to_owned();
        let (Some(guild), Some(member)) = (command.guild_id, command.member.as_ref()) else {
            return Some(Reply::private(
                "Ambient Trivia is set up inside a server channel.",
            ));
        };
        if !member
            .permissions
            .is_some_and(|permissions| permissions.manage_channels())
        {
            return Some(Reply::private(
                "Setting up Ambient Trivia needs the Manage Channels permission.",
            ));
        }
        let language = match setting.as_str() {
            "en" => Some(graphite_services::AmbientLanguage::English),
            "vi" => Some(graphite_services::AmbientLanguage::Vietnamese),
            "off" => None,
            _ => {
                return Some(Reply::private(
                    "Usage: `/minigame input:ambient en|vi|off`.",
                ));
            }
        };
        let channel = command.channel_id.get();
        let result = graphite_services::configure_trivia_ambient_channel_v1(
            self.app.store.pool(),
            guild.get(),
            channel,
            command.user.id.get(),
            language,
        )
        .await;
        if result.is_ok() {
            self.ambient
                .remember(channel, language.map(|_| ChainLanguage::English));
        }
        Some(match result {
            Err(graphite_services::AmbientError::WordChainChannel) => Reply::private(
                "This channel is used for WordChain, so Ambient Trivia cannot run here.",
            ),
            Ok(()) if language.is_some() => Reply::public(
                "Ambient Trivia is on in this channel. A question can appear while people are talking, at most 10 per hour per server.",
            ),
            Ok(()) => Reply::public("Ambient Trivia is off in this channel."),
            Err(error) => {
                warn!(%error, "ambient trivia setup failed");
                Reply::private("Unable to change Ambient Trivia right now.")
            }
        })
    }

    /// `/chatxp state:<on|off>`: needs Manage Channels in the channel's guild.
    async fn guild_settings(&self, guild: u64) -> Option<Arc<graphite_services::GuildSettings>> {
        self.guild_refresh
            .get(guild, || self.guilds.get(guild), async {
                let settings =
                    graphite_services::guild_settings_v1(self.app.store.pool(), guild).await?;
                let settings = Arc::new(settings);
                self.guilds.put(guild, settings.clone());
                Ok::<_, graphite_services::GuildSettingsError>(settings)
            })
            .await
    }

    async fn remember_guild_player(&self, guild: u64, user: u64) {
        if self
            .guild_players
            .throttle(guild.rotate_left(17) ^ user, 3_600)
            && let Err(error) =
                graphite_services::record_guild_player_v1(self.app.store.pool(), guild, user).await
        {
            warn!(%error, "server player write failed");
        }
    }

    /// A refusal when the server limits Minigames to other channels. Leaving is always possible.
    async fn games_refused(&self, guild: Option<u64>, channel: u64, input: &str) -> Option<Reply> {
        let settings = self.guild_settings(guild?).await?;
        if settings.allows_games_in(channel)
            // A room opened in an allowed channel lives in a thread of it.
            || graphite_services::is_room_thread_v1(self.app.store.pool(), channel)
                .await
                .unwrap_or(false)
            || input.to_ascii_lowercase().ends_with(" leave")
            || self.werewolf.table_in(channel).is_some()
        {
            return None;
        }
        let channels: Vec<String> = settings
            .game_channels
            .iter()
            .map(|channel| format!("<#{channel}>"))
            .collect();
        Some(Reply::private(format!(
            "This server plays Minigames in {}.",
            channels.join(" ")
        )))
    }

    /// `/config`: needs Manage Guild.
    async fn guild_config(&self, command: &serenity::all::CommandInteraction) -> Reply {
        let (Some(guild), Some(member)) = (command.guild_id, command.member.as_ref()) else {
            return Reply::private("Server settings are changed inside the server.");
        };
        if !member
            .permissions
            .is_some_and(|permissions| permissions.manage_guild())
        {
            return Reply::private("Changing server settings needs the Manage Server permission.");
        }
        let options = named_options(&command.data.options);
        let (reply, settings) = self
            .app
            .config_reply(
                guild.get(),
                command.channel_id.get(),
                command.user.id.get(),
                &options,
            )
            .await;
        if let Some(settings) = settings {
            i18n::remember_guild(
                guild.get(),
                settings.locale.as_deref().and_then(Lang::parse),
            );
            self.guilds.put(guild.get(), Arc::new(settings));
        }
        reply
    }

    async fn chat_xp_config(&self, command: &serenity::all::CommandInteraction) -> Reply {
        let (Some(guild), Some(member)) = (command.guild_id, command.member.as_ref()) else {
            return Reply::private("Chat XP is set up inside a server channel.");
        };
        if !member
            .permissions
            .is_some_and(|permissions| permissions.manage_channels())
        {
            return Reply::private("Changing chat XP needs the Manage Channels permission.");
        }
        let enabled = match option_words(&command.data.options, &["state"]).as_str() {
            "on" => true,
            "off" => false,
            _ => return Reply::private("Usage: `/chatxp state:on` or `/chatxp state:off`."),
        };
        match graphite_services::set_chat_xp_channel_v1(
            self.app.store.pool(),
            guild.get(),
            command.channel_id.get(),
            command.user.id.get(),
            enabled,
        )
        .await
        {
            Ok(()) if enabled => Reply::public("Messages in this channel earn Account XP again."),
            Ok(()) => Reply::public("Messages in this channel no longer earn Account XP."),
            Err(error) => internal_error("change chat XP", error),
        }
    }

    /// Account XP for ordinary chat. The stored cooldown decides; the in-memory one, a second longer
    /// so it never races it, keeps chatter from reaching the database more than once a minute.
    async fn chat_xp_message(&self, ctx: &Context, message: &Message) {
        let author = message.author.id.get();
        let Some(guild) = message.guild_id else {
            return;
        };
        if message.webhook_id.is_some() {
            return;
        }
        let Some(text) = graphite_services::eligible_chat_text(&message.content) else {
            return;
        };
        if !self.chat_xp.throttle(
            author,
            graphite_services::CHAT_XP_COOLDOWN_SECONDS.unsigned_abs() + 1,
        ) {
            return;
        }
        let Some(turn) = self.chatter.take().await else {
            return;
        };
        if self.chat_restricted(message).await {
            return;
        }
        let award = graphite_services::commit_chat_xp_v1(
            self.app.store.pool(),
            author,
            guild.get(),
            message.channel_id.get(),
            message.id.get(),
            &text,
        )
        .await;
        drop(turn);
        match award {
            Ok(Some(receipt)) if receipt.level_after > receipt.level_before => {
                let key = format!("chat-xp:{}", message.id.get());
                let Some(text) = self
                    .app
                    .level_up_line(author, &key, Some(guild.get()))
                    .await
                else {
                    return;
                };
                self.reply(&ctx.http, message, CommandId::Minigame, Reply::public(text))
                    .await;
            }
            Ok(_) => {}
            Err(error) => warn!(%error, "chat XP failed"),
        }
    }

    /// `/minigame input:wordchain <en|vi|off>`: needs Manage Channels in the channel's guild.
    async fn wordchain_config(
        &self,
        command: &serenity::all::CommandInteraction,
        input: &str,
    ) -> Option<Reply> {
        let input = input.to_lowercase();
        let setting = input.strip_prefix("wordchain")?.trim().to_owned();
        let (Some(guild), Some(member)) = (command.guild_id, command.member.as_ref()) else {
            return Some(Reply::private(
                "WordChain is set up inside a server channel.",
            ));
        };
        let allowed = member
            .permissions
            .is_some_and(|permissions| permissions.manage_channels());
        if !allowed {
            return Some(Reply::private(
                "Setting up WordChain needs the Manage Channels permission.",
            ));
        }
        let language = match setting.as_str() {
            "en" => Some(ChainLanguage::English),
            "vi" => Some(ChainLanguage::Vietnamese),
            "off" => None,
            _ => {
                return Some(Reply::private(
                    "Usage: `/minigame input:wordchain en|vi|off`.",
                ));
            }
        };
        let channel = command.channel_id.get();
        let result = graphite_services::configure_wordchain_channel_v1(
            self.app.store.pool(),
            guild.get(),
            channel,
            command.user.id.get(),
            language,
        )
        .await;
        if result.is_ok() {
            self.chains.remember(channel, language);
            if language.is_some() {
                self.ambient.remember(channel, None);
            }
        }
        Some(match result {
            Ok(Some(word)) => Reply::public(format!(
                "WordChain is on in this channel. First word: **{word}**"
            )),
            Ok(None) => Reply::public("WordChain is off in this channel."),
            Err(error) => {
                warn!(%error, "wordchain setup failed");
                Reply::private("Unable to change WordChain right now.")
            }
        })
    }
}

fn slash_payload(id: CommandId, options: &[serenity::all::CommandDataOption]) -> CommandPayload {
    if let Some(words) = slash_options::typed_words(id, options) {
        return text_payload(id, &words);
    }
    match id {
        CommandId::Register => {
            let mut accept = false;
            let mut tos_version = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("accept", CommandDataOptionValue::Boolean(value)) => accept = *value,
                    ("tos_version", CommandDataOptionValue::Integer(value)) => {
                        tos_version = i32::try_from(*value).ok();
                    }
                    _ => {}
                }
            }
            CommandPayload::Register {
                accept,
                tos_version,
            }
        }
        CommandId::Bank => {
            let mut deposit = None;
            let mut withdraw = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("deposit", CommandDataOptionValue::Integer(value)) => deposit = Some(*value),
                    ("withdraw", CommandDataOptionValue::Integer(value)) => {
                        withdraw = Some(*value);
                    }
                    _ => {}
                }
            }
            let request = match (deposit, withdraw) {
                (None, None) => BankRequest::Info,
                (Some(amount), None) => BankRequest::Deposit(amount),
                (None, Some(amount)) => BankRequest::Withdraw(amount),
                (Some(_), Some(_)) => BankRequest::Invalid,
            };
            CommandPayload::Bank(request)
        }
        CommandId::Item => CommandPayload::Words(option_words(options, &["item_id", "mark"])),
        CommandId::Storage => CommandPayload::Words(option_words(options, &["upgrade", "confirm"])),
        CommandId::Aquarium => {
            CommandPayload::Words(option_words(options, &["move", "fish", "page"]))
        }
        CommandId::Discard => CommandPayload::Words(option_words(options, &["item", "quantity"])),
        CommandId::Trash => CommandPayload::Words(option_words(options, &["restore"])),
        CommandId::CatchBag => CommandPayload::Words(option_words(options, &["extract", "page"])),
        CommandId::ItemBag | CommandId::Locker => {
            CommandPayload::Words(option_words(options, &["page"]))
        }
        CommandId::Master => {
            CommandPayload::Words(option_words(options, &["action", "gear", "top_up"]))
        }
        CommandId::Reroll => CommandPayload::Words(option_words(options, &["gear", "money"])),
        CommandId::Profile => CommandPayload::Words(option_words(options, &["user"])),
        CommandId::Achievements => CommandPayload::Words(named_options(options)),
        CommandId::Title => CommandPayload::Words(option_words(options, &["name"])),
        CommandId::Notifications => {
            CommandPayload::Words(option_words(options, &["category", "delivery"]))
        }
        CommandId::Appeal => CommandPayload::Words(option_words(options, &["case", "statement"])),
        CommandId::Open => CommandPayload::Words(option_words(options, &["item", "quantity"])),
        CommandId::Lottery => CommandPayload::Words(option_words(options, &["tickets"])),
        CommandId::Settings => CommandPayload::Words(named_options(options)),
        CommandId::Equip | CommandId::Unequip | CommandId::Unbind => {
            let item_id = options.iter().find_map(|option| {
                if option.name == "item_id"
                    && let CommandDataOptionValue::String(value) = &option.value
                {
                    return Uuid::parse_str(value).ok();
                }
                None
            });
            CommandPayload::ItemId(item_id)
        }
        CommandId::Pay => {
            let mut recipient = None;
            let mut amount = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("user", CommandDataOptionValue::User(id)) => recipient = Some(id.get()),
                    ("amount", CommandDataOptionValue::Integer(value)) => amount = Some(*value),
                    _ => {}
                }
            }
            CommandPayload::Pay { recipient, amount }
        }
        CommandId::AutoMiner | CommandId::AutoFisher => {
            let mut action = "status".to_owned();
            let mut upgrade = String::new();
            let mut item = "remove".to_owned();
            let (mut levels, mut confirm) = (None, None);
            let (mut depth, mut answer) = ("last".to_owned(), None);
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("depth", CommandDataOptionValue::Integer(value)) => {
                        depth = value.to_string();
                    }
                    ("answer", CommandDataOptionValue::Integer(value)) => answer = Some(*value),
                    ("action", CommandDataOptionValue::String(value)) => action.clone_from(value),
                    ("trait", CommandDataOptionValue::String(value)) => upgrade.clone_from(value),
                    ("item", CommandDataOptionValue::String(value)) => item.clone_from(value),
                    ("levels", CommandDataOptionValue::Integer(value)) => levels = Some(*value),
                    ("confirm", CommandDataOptionValue::Integer(value)) => confirm = Some(*value),
                    _ => {}
                }
            }
            let confirm = confirm.map_or_else(String::new, |price| format!("confirm {price}"));
            let args = match action.as_str() {
                "tool" => format!("tool {item}"),
                "start" => format!(
                    "start {depth} {}",
                    answer.map_or_else(String::new, |answer: i64| answer.to_string())
                ),
                "fuel" | "take" => format!("{action} {}", levels.unwrap_or(0)),
                "unlock" => format!("unlock {confirm}"),
                "upgrade" => format!(
                    "up {upgrade} {} {confirm}",
                    levels.map_or_else(
                        || "1".to_owned(),
                        |count| {
                            if count == 0 {
                                "all".to_owned()
                            } else {
                                count.to_string()
                            }
                        }
                    )
                ),
                other => other.to_owned(),
            };
            CommandPayload::Automation(parse_automation_request(&args))
        }
        CommandId::Rebirth => CommandPayload::Rebirth(
            option_words(options, &["request"]).eq_ignore_ascii_case("confirm"),
        ),
        CommandId::Clan => {
            let mut action = "info".to_owned();
            let mut text = String::new();
            let mut user = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("action", CommandDataOptionValue::String(value)) => action.clone_from(value),
                    ("text", CommandDataOptionValue::String(value)) => text.clone_from(value),
                    ("user", CommandDataOptionValue::User(id)) => user = Some(id.get()),
                    _ => {}
                }
            }
            let user = user.map(|id| id.to_string()).unwrap_or_default();
            CommandPayload::Clan(parse_clan_request(&format!("{action} {user} {text}")))
        }
        CommandId::Trade => {
            let mut action = "status".to_owned();
            let mut item = String::new();
            let (mut user, mut number) = (None, None);
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("action", CommandDataOptionValue::String(value)) => action.clone_from(value),
                    ("user", CommandDataOptionValue::User(id)) => user = Some(id.get()),
                    ("item", CommandDataOptionValue::String(value)) => item.clone_from(value),
                    ("number", CommandDataOptionValue::Integer(value)) => number = Some(*value),
                    _ => {}
                }
            }
            let number = number.map(|v| v.to_string()).unwrap_or_default();
            let args = match action.as_str() {
                "open" => format!("open {}", user.map(|v| v.to_string()).unwrap_or_default()),
                "money" => format!("money {number}"),
                "item" if number.is_empty() => format!("item {item} 1"),
                "item" => format!("item {item} {number}"),
                "confirm" => format!("confirm {number}"),
                other => other.to_owned(),
            };
            CommandPayload::Trade(parse_trade_request(&args))
        }
        CommandId::Market => {
            let mut action = "browse".to_owned();
            let mut item = String::new();
            let (mut quantity, mut price, mut listing) = (None, None, None);
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("action", CommandDataOptionValue::String(value)) => action.clone_from(value),
                    ("item", CommandDataOptionValue::String(value)) => item.clone_from(value),
                    ("quantity", CommandDataOptionValue::Integer(value)) => quantity = Some(*value),
                    ("price", CommandDataOptionValue::Integer(value)) => price = Some(*value),
                    ("listing", CommandDataOptionValue::Integer(value)) => listing = Some(*value),
                    _ => {}
                }
            }
            let text = |value: Option<i64>| value.map(|v| v.to_string()).unwrap_or_default();
            let args = match action.as_str() {
                "list" => format!("list {item} {} {}", text(quantity.or(Some(1))), text(price)),
                "buy" => format!("buy {} {}", text(listing), text(quantity.or(Some(1)))),
                "cancel" => format!("cancel {}", text(listing)),
                _ => format!("browse {item}"),
            };
            CommandPayload::Market(parse_market_request(&args))
        }
        CommandId::Leaderboard => CommandPayload::Leaderboard(parse_leaderboard_request(
            options
                .iter()
                .find_map(|option| match (option.name.as_str(), &option.value) {
                    ("action", CommandDataOptionValue::String(value)) => Some(value.as_str()),
                    _ => None,
                })
                .unwrap_or(""),
        )),
        CommandId::Minigame => CommandPayload::Minigame(parse_minigame(
            options
                .iter()
                .find_map(|option| match (option.name.as_str(), &option.value) {
                    ("input", CommandDataOptionValue::String(value)) => Some(value.as_str()),
                    _ => None,
                })
                .unwrap_or(""),
        )),
        CommandId::Quests => {
            let mut action = "view";
            let mut board = "";
            let mut code = "";
            let mut slot = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("action", CommandDataOptionValue::String(value)) => action = value,
                    ("board", CommandDataOptionValue::String(value)) => board = value,
                    ("code", CommandDataOptionValue::String(value)) => code = value,
                    ("slot", CommandDataOptionValue::Integer(value)) => slot = Some(*value),
                    _ => {}
                }
            }
            let slot = slot.map(|slot| slot.to_string()).unwrap_or_default();
            CommandPayload::Quests(parse_quest_request(&format!(
                "{action} {board} {slot} {code}"
            )))
        }
        CommandId::Buy => {
            let mut item = String::new();
            let mut quantity = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("item", CommandDataOptionValue::String(value)) => item.clone_from(value),
                    ("quantity", CommandDataOptionValue::Integer(value)) => quantity = Some(*value),
                    _ => {}
                }
            }
            CommandPayload::Buy { item, quantity }
        }
        CommandId::Sell => {
            let mut item = String::new();
            let mut quantity = None;
            for option in options {
                match (option.name.as_str(), &option.value) {
                    ("item", CommandDataOptionValue::String(value)) => item.clone_from(value),
                    ("quantity", CommandDataOptionValue::Integer(value)) => quantity = Some(*value),
                    _ => {}
                }
            }
            CommandPayload::Sell { item, quantity }
        }
        CommandId::Mine => CommandPayload::Mine(parse_mining_depth(
            options
                .iter()
                .find_map(|option| match (option.name.as_str(), &option.value) {
                    ("depth", CommandDataOptionValue::String(value)) => Some(value.as_str()),
                    _ => None,
                })
                .unwrap_or(""),
        )),
        CommandId::Bait => CommandPayload::Bait(parse_bait_request(
            options
                .iter()
                .find_map(|option| match (option.name.as_str(), &option.value) {
                    ("use", CommandDataOptionValue::String(value)) => Some(value.as_str()),
                    _ => None,
                })
                .unwrap_or(""),
        )),
        CommandId::Fish => CommandPayload::Fish(parse_fishing_area(
            options
                .iter()
                .find_map(|option| match (option.name.as_str(), &option.value) {
                    ("area", CommandDataOptionValue::String(value)) => Some(value.as_str()),
                    _ => None,
                })
                .unwrap_or(""),
        )),
        _ => CommandPayload::None,
    }
}

fn text_payload(id: CommandId, args: &str) -> CommandPayload {
    match id {
        CommandId::Register => {
            let mut parts = args.split_ascii_whitespace();
            let accept = parts
                .next()
                .is_some_and(|token| token.eq_ignore_ascii_case("accept"));
            let tos_version = if accept {
                parts.next().and_then(|value| value.parse::<i32>().ok())
            } else {
                None
            };
            CommandPayload::Register {
                accept,
                tos_version,
            }
        }
        CommandId::Bank => CommandPayload::Bank(parse_text_bank_request(args)),
        CommandId::Item
        | CommandId::ItemBag
        | CommandId::Locker
        | CommandId::Aquarium
        | CommandId::Storage
        | CommandId::Discard
        | CommandId::CatchBag
        | CommandId::Trash
        | CommandId::Open
        | CommandId::Lottery
        | CommandId::Master
        | CommandId::Reroll
        | CommandId::Profile
        | CommandId::Achievements
        | CommandId::Title
        | CommandId::Notifications
        | CommandId::Appeal
        | CommandId::Settings => CommandPayload::Words(args.to_owned()),
        CommandId::Equip | CommandId::Unequip | CommandId::Unbind => {
            CommandPayload::ItemId(parse_single_uuid(args))
        }
        CommandId::Fish => CommandPayload::Fish(parse_fishing_area(args)),
        CommandId::Bait => CommandPayload::Bait(parse_bait_request(args)),
        CommandId::Mine => CommandPayload::Mine(parse_mining_depth(args)),
        CommandId::Pay => parse_text_pay(args),
        CommandId::Sell => parse_text_sell(args),
        CommandId::Quests => CommandPayload::Quests(parse_quest_request(args)),
        CommandId::Minigame => CommandPayload::Minigame(parse_minigame(args)),
        CommandId::Market => CommandPayload::Market(parse_market_request(args)),
        CommandId::Trade => CommandPayload::Trade(parse_trade_request(args)),
        CommandId::Clan => CommandPayload::Clan(parse_clan_request(args)),
        CommandId::Forge => CommandPayload::Forge(parse_forge_request(args)),
        CommandId::Repair => CommandPayload::Repair(parse_repair_request(args)),
        CommandId::Enchant => enchant_payload(args.trim()),
        CommandId::Combine => CommandPayload::Combine(parse_combine_request(args)),
        CommandId::Slot => CommandPayload::Slot(parse_slot_request(args)),
        CommandId::Smelt => CommandPayload::Smelt(parse_smelt_request(args)),
        CommandId::Upgrade => CommandPayload::Upgrade(parse_upgrade_request(args)),
        CommandId::Bind => CommandPayload::Bind(parse_bind_request(args)),
        CommandId::Rebirth => CommandPayload::Rebirth(args.trim().eq_ignore_ascii_case("confirm")),
        CommandId::AutoMiner | CommandId::AutoFisher => {
            CommandPayload::Automation(parse_automation_request(args))
        }
        CommandId::Leaderboard => CommandPayload::Leaderboard(parse_leaderboard_request(args)),
        CommandId::Buy => match parse_text_sell(args) {
            // "efficiency 2" is a level II book, not two of something.
            CommandPayload::Sell {
                item,
                quantity: Some(level @ 1..=5),
            } if graphite_services::parse_enchant_name(&item.to_ascii_lowercase()).is_some() => {
                CommandPayload::Buy {
                    item: format!("{item} {level}"),
                    quantity: None,
                }
            }
            CommandPayload::Sell { item, quantity } => CommandPayload::Buy { item, quantity },
            other => other,
        },
        _ => CommandPayload::None,
    }
}

fn parse_text_bank_request(args: &str) -> BankRequest {
    let mut parts = args.split_ascii_whitespace();
    let Some(action) = parts.next() else {
        return BankRequest::Info;
    };
    let Some(amount) = parts.next().and_then(|value| value.parse::<i64>().ok()) else {
        return BankRequest::Invalid;
    };
    if parts.next().is_some() {
        return BankRequest::Invalid;
    }

    if action.eq_ignore_ascii_case("deposit") {
        BankRequest::Deposit(amount)
    } else if action.eq_ignore_ascii_case("withdraw") {
        BankRequest::Withdraw(amount)
    } else {
        BankRequest::Invalid
    }
}

fn parse_text_pay(args: &str) -> CommandPayload {
    let mut parts = args.split_ascii_whitespace();
    let recipient = parts.next().and_then(parse_user_mention);
    let amount = parts.next().and_then(|value| value.parse::<i64>().ok());
    if parts.next().is_some() {
        return CommandPayload::Pay {
            recipient: None,
            amount: None,
        };
    }
    CommandPayload::Pay { recipient, amount }
}

fn parse_user_mention(token: &str) -> Option<u64> {
    let digits = token
        .strip_prefix("<@")
        .and_then(|rest| rest.strip_suffix('>'))
        .map_or(token, |inner| inner.strip_prefix('!').unwrap_or(inner));
    digits.parse::<u64>().ok().filter(|id| *id > 0)
}

fn parse_single_uuid(args: &str) -> Option<Uuid> {
    let mut parts = args.split_ascii_whitespace();
    let value = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Uuid::parse_str(value).ok()
}

/// A game's own command; its text means what it means after the game's name in `g`.
fn game_command(name: &str, description: &str) -> CreateCommand {
    CreateCommand::new(name)
        .description(description)
        .add_option(CreateCommandOption::new(
            CommandOptionType::String,
            "input",
            "Your move or option",
        ))
}

fn profile_section_option(name: &str, description: &str) -> CreateCommandOption {
    graphite_services::PROFILE_FIELDS.iter().fold(
        CreateCommandOption::new(CommandOptionType::String, name, description),
        |option, field| option.add_string_choice(field.to_lowercase().replace('_', " "), *field),
    )
}

fn trivia_command_options() -> Vec<CreateCommandOption> {
    let mut options = vec![CreateCommandOption::new(
        CommandOptionType::String,
        "input",
        "Your move or option",
    )];
    options.extend(slash_options::quiz_options());
    options
}

fn item_id_command(name: &str, description: &str) -> CreateCommand {
    CreateCommand::new(name)
        .description(description)
        .add_option(
            CreateCommandOption::new(CommandOptionType::String, "item_id", "Item instance UUID")
                .required(true),
        )
}

fn language_option(description: &str) -> CreateCommandOption {
    CreateCommandOption::new(CommandOptionType::String, "language", description)
        .add_string_choice("Tiếng Việt", "vi")
        .add_string_choice("English", "en")
}

async fn register_commands(ctx: &Context, dev_guild_id: Option<u64>) -> Result<()> {
    let commands = vec![
        CreateCommand::new("help").description("Show currently active Graphite commands"),
        CreateCommand::new("tos").description("View the current Graphite Terms of Service"),
        CreateCommand::new("register")
            .description("Create or re-consent a Graphite account")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Boolean,
                    "accept",
                    "Explicitly accept the current ToS",
                )
                .required(false),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "tos_version",
                    "Exact ToS version being accepted",
                )
                .required(false),
            ),
        CreateCommand::new("profile")
            .description("Show a Graphite profile")
            .add_option(CreateCommandOption::new(
                CommandOptionType::User,
                "user",
                "Whose profile; yours by default",
            )),
        CreateCommand::new("stats").description("Show your statistics"),
        CreateCommand::new("level").description("Show your Account Level and Rebirth"),
        CreateCommand::new("activity").description("Show your Activity EXP"),
        CreateCommand::new("achievements")
            .description("Show your achievements")
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "select",
                "Up to 3 names for your profile, separated by commas, or none",
            )),
        CreateCommand::new("title")
            .description("List your titles or equip one")
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "name",
                "The title to equip, or none",
            )),
        CreateCommand::new("shop").description("Show what the NPC Shop sells"),
        CreateCommand::new("npc").description("Show every NPC service"),
        CreateCommand::new("events").description("Show the running events"),
        CreateCommand::new("case").description("Show the cases on your account"),
        CreateCommand::new("appeal")
            .description("Appeal a guilty verdict within 30 days")
            .add_option(
                CreateCommandOption::new(CommandOptionType::Integer, "case", "Case number")
                    .min_int_value(1)
                    .required(true),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "statement",
                    "Why the verdict is wrong",
                )
                .max_length(500)
                .required(true),
            ),
        CreateCommand::new("notifications")
            .description("Read your notifications or choose how they arrive")
            .add_option(graphite_services::NOTIFICATION_CATEGORIES.iter().fold(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "category",
                    "Which notifications to change",
                ),
                |option, category| option.add_string_choice(category.to_lowercase(), *category),
            ))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "delivery",
                    "Where they arrive; the inbox keeps them unless off",
                )
                .add_string_choice("Off", "off")
                .add_string_choice("Inbox only", "inbox")
                .add_string_choice("Direct message", "dm")
                .add_string_choice("This channel", "channel")
                .add_string_choice("Direct message and this channel", "both"),
            ),
        CreateCommand::new("config")
            .description("Show or change the settings of this server")
            .default_member_permissions(serenity::all::Permissions::MANAGE_GUILD)
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "prefix",
                "A text prefix besides g and graphite, or none",
            ))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "level_messages",
                    "Announce level-ups",
                )
                .add_string_choice("On", "on")
                .add_string_choice("Off", "off"),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "games",
                    "Where Minigames can be played",
                )
                .add_string_choice("Allow this channel", "allow")
                .add_string_choice("Remove this channel", "remove")
                .add_string_choice("Everywhere", "everywhere"),
            )
            .add_option(language_option("The language for people who chose none")),
        game_command("trivia", "Trivia alone, or `room` for a group")
            .set_options(trivia_command_options()),
        game_command("wordchain", "Turn WordChain on or off here: en, vi or off"),
        game_command("wordle", "Wordle: a guess, `daily`, or `room` for a group"),
        game_command(
            "hangman",
            "Hangman: a letter, `daily`, or `room` for a group",
        ),
        game_command("typing", "Typing Race: your text, `room` or `relay`"),
        game_command(
            "guessr",
            "Guess the flag, capital or picture: `daily`, `streak` or `room`",
        ),
        game_command("mathrush", "Math Rush: a number, or `room` for a group"),
        game_command("bombparty", "Bomb Party: create, join, start or leave"),
        game_command(
            "twotruths",
            "Two Truths and a Lie: create, join, start or leave",
        ),
        game_command(
            "werewolf",
            "Werewolf with a Vietnamese narrator: create opens a table",
        ),
        CreateCommand::new("balance").description("Show your Wallet and Bank balances"),
        CreateCommand::new("bank")
            .description("View Bank or move Money between Wallet and Bank")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "deposit",
                    "Move this much Money from Wallet to Bank",
                )
                .required(false),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "withdraw",
                    "Move this much Money from Bank to Wallet before fees",
                )
                .required(false),
            ),
        CreateCommand::new("transactions").description("Show recent immutable Money ledger lines"),
        CreateCommand::new("itembag")
            .description("Show Item Bag capacity and stored stacks")
            .add_option(page_option()),
        CreateCommand::new("catchbag")
            .description("Show CatchBag weight and catches, or move junk and treasure out")
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "extract",
                "all, or the ID of one junk or treasure entry",
            ))
            .add_option(page_option()),
        CreateCommand::new("aquarium")
            .description("Show your Aquarium, or move a fish in or out")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "move", "Which way to move")
                    .add_string_choice("Store from the Catch Bag", "store")
                    .add_string_choice("Take back to the Catch Bag", "take"),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "fish",
                "Fish ID shown by /catchbag or /aquarium",
            ))
            .add_option(page_option()),
        CreateCommand::new("pokedex").description("Show the fish species you have caught by hand"),
        CreateCommand::new("locker")
            .description("Show death-safe Tool Locker equipment")
            .add_option(page_option()),
        CreateCommand::new("equipment").description("Show currently equipped loadout"),
        item_id_command("equip", "Equip an item instance from Tool Locker"),
        item_id_command("unequip", "Move an equipped item instance to Tool Locker"),
        item_id_command("item", "Inspect or mark one owned item instance").add_option(
            CreateCommandOption::new(
                CommandOptionType::String,
                "mark",
                "Marked items cannot be discarded, sold with the catch or consumed",
            )
            .add_string_choice("Favorite", "favorite")
            .add_string_choice("Not Favorite", "unfavorite")
            .add_string_choice("Protected", "protect")
            .add_string_choice("Not Protected", "unprotect"),
        ),
        CreateCommand::new("fish")
            .description("Cast your equipped Fishing Rod")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "area", "Fishing area")
                    .required(false)
                    .add_string_choice("Starter Pool", "starter_pool")
                    .add_string_choice("River", "river")
                    .add_string_choice("Lake", "lake")
                    .add_string_choice("Coast", "coast")
                    .add_string_choice("Deep Sea", "deep_sea")
                    .add_string_choice("Abyss", "abyss"),
            ),
        CreateCommand::new("open")
            .description("Open sealed fishing bundles, crates, chests and caches")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "item", "What to open")
                    .add_string_choice("Common Bundle", "common bundle")
                    .add_string_choice("Refined Bundle", "refined bundle")
                    .add_string_choice("Deep Bundle", "deep bundle")
                    .add_string_choice("Weathered Crate", "weathered crate")
                    .add_string_choice("Ironbound Chest", "ironbound chest")
                    .add_string_choice("Sunken Cache", "sunken cache")
                    .required(true),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "quantity",
                    "Quantity (default 1)",
                )
                .min_int_value(1)
                .max_int_value(16),
            ),
        CreateCommand::new("lottery")
            .description("Show the Lottery round or buy tickets")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "tickets",
                    "Tickets to buy at 10,000 Money each",
                )
                .min_int_value(1)
                .max_int_value(2),
            ),
        CreateCommand::new("settings")
            .description("Show or change your gameplay settings")
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "timezone",
                "Your timezone, such as Asia/Bangkok",
            ))
            .add_option(language_option("The language I answer you in"))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "totem",
                    "What to do after a Totem saves you",
                )
                .add_string_choice("Leave the mine", "escape")
                .add_string_choice("Fight on", "continue"),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "auto_pull",
                    "Pay what your Wallet lacks from your Bank, with the withdrawal fee",
                )
                .add_string_choice("On", "on")
                .add_string_choice("Off", "off"),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "level_messages",
                    "Where to tell you about a new level",
                )
                .add_string_choice("In the channel", "public")
                .add_string_choice("Only in my notifications", "private"),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "privacy",
                    "What other people see on your profile",
                )
                .add_string_choice("Everything except exact Money and Activity EXP", "public")
                .add_string_choice("Level, achievements and Clan", "limited")
                .add_string_choice("Nothing", "private"),
            )
            .add_option(profile_section_option("show", "Show one profile section"))
            .add_option(profile_section_option("hide", "Hide one profile section"))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "delete_account",
                    "Delete your account and everything it owns",
                )
                .add_string_choice("Explain what will be deleted", "explain")
                .add_string_choice("Delete everything now, permanently", "confirm"),
            ),
        CreateCommand::new("storage")
            .description("Show or buy Wallet, Item Bag, Catch Bag and Aquarium capacity")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "upgrade", "What to upgrade")
                    .add_string_choice("Item Bag", "itembag")
                    .add_string_choice("Catch Bag", "catchbag")
                    .add_string_choice("Wallet", "wallet")
                    .add_string_choice("Aquarium", "aquarium"),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "confirm",
                    "The exact Money price shown by /storage",
                )
                .min_int_value(1),
            ),
        CreateCommand::new("discard")
            .description("Throw an item away; it can be restored for 24 hours")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "item",
                    "Item Bag item name, or the UUID of equipment in your Tool Locker",
                )
                .required(true),
            )
            .add_option(
                CreateCommandOption::new(CommandOptionType::Integer, "quantity", "How many")
                    .min_int_value(1),
            ),
        CreateCommand::new("trash")
            .description("Show discarded items or take one back")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "restore",
                    "Number of the entry to restore",
                )
                .min_int_value(1),
            ),
        CreateCommand::new("chatxp")
            .description("Turn Account XP from chat on or off in this channel")
            .default_member_permissions(serenity::all::Permissions::MANAGE_CHANNELS)
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "state", "On or off")
                    .required(true)
                    .add_string_choice("On", "on")
                    .add_string_choice("Off", "off"),
            ),
        CreateCommand::new("bait")
            .description("Show your bait or choose which ones each cast uses")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    "use",
                    "For example `school quality`, or `none`",
                )
                .required(false),
            ),
        CreateCommand::new("pay")
            .description("Send Money from your Wallet to another registered player")
            .add_option(
                CreateCommandOption::new(CommandOptionType::User, "user", "Recipient")
                    .required(true),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "amount",
                    "Whole Money amount",
                )
                .required(true)
                .min_int_value(1),
            ),
        automation_command(
            "autominer",
            "Auto Miner unlock, upgrades and trips",
            Machine::Miner,
        ),
        automation_command(
            "autofisher",
            "Auto Fisher unlock, upgrades and trips",
            Machine::Fisher,
        ),
        CreateCommand::new("master")
            .description("Master books: buy one, raise it to Master II, or spend a full repair")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "action", "What to do")
                    .add_string_choice("Buy a Master I book (250,000 AEXP)", "buy")
                    .add_string_choice("Raise gear to Master II (500,000 AEXP)", "upgrade")
                    .add_string_choice("Spend one full repair", "repair")
                    .required(true),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "gear",
                "Gear id, except when buying",
            ))
            .add_option(CreateCommandOption::new(
                CommandOptionType::Integer,
                "top_up",
                "Confirms the Money top-up of a SoulBound item",
            )),
        CreateCommand::new("reroll")
            .description("Use up Carving to draw a new stat roll for your gear")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "gear", "Gear id")
                    .required(true),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::Integer,
                "money",
                "Confirms the quoted cost",
            )),
        CreateCommand::new("rebirth")
            .description("Rebirth at Account Level 200")
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "request",
                "`confirm`",
            )),
        CreateCommand::new("clan")
            .description("Graphite Clan membership")
            .add_option({
                let mut option =
                    CreateCommandOption::new(CommandOptionType::String, "action", "Default: info");
                for action in [
                    "info", "create", "join", "invite", "approve", "kick", "promote", "demote",
                    "transfer", "mode", "rename", "leave", "disband", "reroll", "vote", "escalate",
                ] {
                    option = option.add_string_choice(action, action);
                }
                option
            })
            .add_option(CreateCommandOption::new(
                CommandOptionType::User,
                "user",
                "Target member",
            ))
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "text",
                "Tag and name, mode, `confirm`; rename: `TAG Name confirm` (100,000 Money)",
            )),
        CreateCommand::new("trade")
            .description("Trade Money, resources and equipment directly with another player")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "action", "Default: status")
                    .add_string_choice("Status", "status")
                    .add_string_choice("Open", "open")
                    .add_string_choice("Offer Money", "money")
                    .add_string_choice("Offer item", "item")
                    .add_string_choice("Lock", "lock")
                    .add_string_choice("Confirm", "confirm")
                    .add_string_choice("Cancel", "cancel"),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::User,
                "user",
                "Partner (open)",
            ))
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "item",
                "Item name, or the item number of equipment from /locker",
            ))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "number",
                    "Money, quantity or revision",
                )
                .min_int_value(0),
            ),
        CreateCommand::new("market")
            .description("Browse, list, buy or cancel on the player Market")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "action", "Default: browse")
                    .add_string_choice("Browse", "browse")
                    .add_string_choice("List", "list")
                    .add_string_choice("Buy", "buy")
                    .add_string_choice("Cancel", "cancel")
                    .add_string_choice("History", "history"),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "item",
                "Item name, or the item number of equipment from /locker (list)",
            ))
            .add_option(
                CreateCommandOption::new(CommandOptionType::Integer, "quantity", "Units")
                    .min_int_value(1),
            )
            .add_option(
                CreateCommandOption::new(CommandOptionType::Integer, "price", "Unit price (list)")
                    .min_int_value(1),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "listing",
                    "Listing number (buy/cancel)",
                )
                .min_int_value(1),
            ),
        CreateCommand::new("leaderboard")
            .description("View the Account level leaderboard or change your visibility")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "action", "Default: view")
                    .add_string_choice("Everyone", "view")
                    .add_string_choice("This server", "server")
                    .add_string_choice("Hide me", "hide")
                    .add_string_choice("Show me", "show"),
            ),
        slash_options::minigame_command(),
        CreateCommand::new("quest")
            .description(
                "Your Daily and Weekly quests, co-op contracts, and the server and world goals",
            )
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "action", "Default: view")
                    .add_string_choice("View", "view")
                    .add_string_choice("Claim completed", "claim")
                    .add_string_choice("Reroll", "reroll")
                    .add_string_choice("Co-op: show contracts", "coop")
                    .add_string_choice("Co-op: open a party (invite only)", "coop create")
                    .add_string_choice("Co-op: open a public party", "coop public")
                    .add_string_choice("Co-op: find a public party", "coop queue")
                    .add_string_choice("Co-op: join by code", "coop join")
                    .add_string_choice("Co-op: start", "coop start")
                    .add_string_choice("Co-op: leave", "coop leave")
                    .add_string_choice("Co-op: claim", "coop claim")
                    .add_string_choice("Server weekly quest", "server")
                    .add_string_choice("Server weekly quest: claim", "server claim")
                    .add_string_choice("World weekly goal", "world"),
            )
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "board", "Board to reroll")
                    .add_string_choice("Daily", "daily")
                    .add_string_choice("Weekly", "weekly"),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "slot",
                    "Quest to reroll, or co-op contract",
                )
                .min_int_value(1)
                .max_int_value(3),
            )
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "code",
                "Invite code of a co-op party",
            )),
        CreateCommand::new("buy")
            .description("Buy goods from the Shop")
            .add_option(CreateCommandOption::new(
                CommandOptionType::String,
                "item",
                "Item name; empty lists the Shop",
            ))
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "quantity",
                    "Quantity (default 1)",
                )
                .required(false)
                .min_int_value(1),
            ),
        CreateCommand::new("sell")
            .description("Sell Item Bag resources to the NPC")
            .add_option(
                CreateCommandOption::new(CommandOptionType::String, "item", "Item name or key")
                    .required(true),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "quantity",
                    "Quantity (omit to sell the whole stack)",
                )
                .required(false)
                .min_int_value(1),
            ),
        CreateCommand::new("mine")
            .description("Mine with your equipped kit")
            .add_option(mining_depth_option()),
        item_id_command(
            "unbind",
            "Remove ordinary SoulBind from an owned item instance",
        ),
    ];

    let commands: Vec<CreateCommand> = commands
        .into_iter()
        .chain(slash_options::typed_commands())
        .collect();
    let mut commands = serenity::json::to_value(commands)?;
    i18n::localize_commands(&mut commands);
    if let Some(guild_id) = dev_guild_id {
        ctx.http
            .create_guild_commands(GuildId::new(guild_id), &commands)
            .await?;
    } else {
        ctx.http.create_global_commands(&commands).await?;
    }
    Ok(())
}

struct Settings {
    discord_token: String,
    database_url: String,
    identity_hmac_key: Vec<u8>,
    tos_document: Option<TosDocument>,
    dev_guild_id: Option<u64>,
    db_connections: u32,
    verify_url: Option<String>,
}

impl Settings {
    fn from_env() -> Result<Self> {
        let discord_token = env::var("DISCORD_TOKEN").context("DISCORD_TOKEN is required")?;
        let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
        let identity_hmac_key = decode_hex(
            "GRAPHITE_IDENTITY_HMAC_KEY_HEX",
            &env::var("GRAPHITE_IDENTITY_HMAC_KEY_HEX")
                .context("GRAPHITE_IDENTITY_HMAC_KEY_HEX is required")?,
        )?;
        if identity_hmac_key.len() < 32 {
            bail!("GRAPHITE_IDENTITY_HMAC_KEY_HEX must decode to at least 32 bytes");
        }

        let tos_version = env::var("GRAPHITE_TOS_VERSION").ok();
        let tos_url = env::var("GRAPHITE_TOS_URL").ok();
        let tos_hash = env::var("GRAPHITE_TOS_SHA256_HEX").ok();
        let tos_document = match (tos_version, tos_url, tos_hash) {
            (None, None, None) => None,
            (Some(version), Some(document_url), Some(hash)) => Some(TosDocument {
                version: version
                    .parse()
                    .context("GRAPHITE_TOS_VERSION must be an integer")?,
                document_url,
                document_sha256: decode_hex_32("GRAPHITE_TOS_SHA256_HEX", &hash)?,
            }),
            _ => bail!(
                "GRAPHITE_TOS_VERSION, GRAPHITE_TOS_URL, and GRAPHITE_TOS_SHA256_HEX must be configured together"
            ),
        };

        let dev_guild_id = env::var("GRAPHITE_DEV_GUILD_ID")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| {
                value
                    .parse::<u64>()
                    .context("GRAPHITE_DEV_GUILD_ID must be a Discord snowflake")
            })
            .transpose()?;

        let db_connections = env::var("GRAPHITE_DB_MAX_CONNECTIONS")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map_or(Ok(PgStore::CONNECTIONS), |value| {
                value
                    .trim()
                    .parse()
                    .ok()
                    .filter(|count| (1..=1_000).contains(count))
                    .context("GRAPHITE_DB_MAX_CONNECTIONS must be a number from 1 to 1000")
            })?;

        let verify_url = env::var("GRAPHITE_VERIFY_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| verify_origin(value.trim()))
            .transpose()?;

        Ok(Self {
            verify_url,
            db_connections,
            discord_token,
            database_url,
            identity_hmac_key,
            tos_document,
            dev_guild_id,
        })
    }
}

/// The address of the verification page, without a trailing slash. Links carry a secret, so only
/// this computer may do without HTTPS.
fn verify_origin(value: &str) -> Result<String> {
    let url = reqwest::Url::parse(value).context("GRAPHITE_VERIFY_URL must be a URL")?;
    let origin = url.origin().ascii_serialization();
    if url.scheme() != "https" && !(url.scheme() == "http" && url.host_str() == Some("localhost")) {
        bail!("GRAPHITE_VERIFY_URL must use https");
    }
    if value.trim_end_matches('/') != origin {
        bail!("GRAPHITE_VERIFY_URL must be only an address, such as https://verify.example.com");
    }
    Ok(origin)
}

fn decode_hex(name: &str, value: &str) -> Result<Vec<u8>> {
    hex::decode(value).with_context(|| format!("{name} must contain valid hexadecimal bytes"))
}

fn decode_hex_32(name: &str, value: &str) -> Result<[u8; 32]> {
    let bytes = decode_hex(name, value)?;
    if bytes.len() != 32 {
        bail!("{name} must decode to exactly 32 bytes");
    }
    let mut output = [0_u8; 32];
    output.copy_from_slice(&bytes);
    Ok(output)
}

fn spawn_bank_interest_worker(bank_interest: BankInterestService, store: PgStore) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(BANK_INTEREST_SCAN_INTERVAL);
        // The binary has one maintenance worker, so trade timeouts share its tick.
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            overload::limited_to(
                Duration::from_secs(600),
                "the maintenance",
                maintain(&bank_interest, &store),
            )
            .await;
        }
    });
}

async fn maintain(bank_interest: &BankInterestService, store: &PgStore) {
    if let Err(error) = graphite_services::repay_due_liabilities_v1(store.pool()).await {
        error!(%error, "liability repayment sweep failed");
    }
    if let Err(error) = graphite_services::expire_trades(store.pool()).await {
        error!(%error, "trade timeout sweep failed");
    }
    if let Err(error) = graphite_services::global_objective_tick_v1(store.pool()).await {
        error!(%error, "global objective sweep failed");
    }
    if let Err(error) = graphite_services::expire_deletion_cooldowns_v1(store.pool()).await {
        error!(%error, "deletion cooldown sweep failed");
    }
    if let Err(error) = graphite_services::pause_hard_frozen_jobs_v1(store.pool()).await {
        error!(%error, "hard freeze pause sweep failed");
    }
    if let Err(error) = graphite_services::werewolf_expire_evidence_v1(store.pool()).await {
        error!(%error, "Werewolf evidence expiry sweep failed");
    }
    if let Err(error) = graphite_services::achievement_sweep_v1(store.pool()).await {
        error!(%error, "achievement sweep failed");
    }
    if let Err(error) = graphite_services::quest_ready_sweep_v1(store.pool()).await {
        error!(%error, "finished-quest sweep failed");
    }
    if let Err(error) = graphite_services::expire_trash_v1(store.pool()).await {
        error!(%error, "trash expiry sweep failed");
    }
    match graphite_services::return_expired_listings_v1(store.pool()).await {
        Ok(0) => {}
        Ok(returned) => info!(returned, "returned expired Market listings"),
        Err(error) => error!(%error, "Market expiry sweep failed"),
    }
    if let Err(error) = graphite_services::settle_due_clan_weeks(store.pool()).await {
        error!(%error, "clan weekly settlement sweep failed");
    }
    for _ in 0..BANK_INTEREST_MAX_BATCHES_PER_TICK {
        match bank_interest
            .accrue_due_interest_batch(BANK_INTEREST_BATCH_SIZE)
            .await
        {
            Ok(summary) => {
                if summary.players_processed > 0 {
                    info!(
                        players = summary.players_processed,
                        days = summary.days_processed,
                        interest = summary.interest_credited,
                        "settled due Bank interest"
                    );
                }
                if let Some(failure) = &summary.first_failure {
                    error!(
                        players = summary.players_failed,
                        failure, "Bank interest could not be settled for some players"
                    );
                }
                // Only failures left, or fewer due accounts than fit in a batch.
                if summary.players_processed == 0
                    || summary.players_processed + summary.players_failed < BANK_INTEREST_BATCH_SIZE
                {
                    break;
                }
            }
            Err(error) => {
                error!(%error, "Bank interest worker batch failed");
                break;
            }
        }
    }
}

/// The REST client. Only test builds (`e2e` feature) can point it, and the gateway it names, at a
/// local stand-in for Discord.
fn discord_http(token: &str) -> serenity::http::Http {
    let builder = serenity::http::HttpBuilder::new(token);
    #[cfg(feature = "e2e")]
    let builder = match env::var("GRAPHITE_E2E_DISCORD") {
        // serenity's own rate limiter ignores the proxy and would call the real Discord.
        Ok(base) => builder.proxy(base).ratelimiter_disabled(true),
        Err(_) => builder,
    };
    builder.build()
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let settings = Settings::from_env()?;
    let store = PgStore::connect_with(&settings.database_url, settings.db_connections).await?;
    store.migrate().await?;
    if let Some(seconds) = graphite_services::minigames_recover_v1(store.pool()).await? {
        info!(seconds, "gave running Minigame rounds their downtime back");
    }
    graphite_services::content_retirement_load_v1(store.pool()).await?;
    if let Some(tos) = &settings.tos_document {
        store.ensure_tos_document(tos).await?;
        info!(version = tos.version, "configured current Terms of Service");
    } else {
        warn!("no current Terms of Service configured; registration will remain disabled");
    }

    // Before the first command: this takes a while, and the games read the lists in transactions.
    tokio::task::spawn_blocking(graphite_services::prepare_game_content).await?;

    let bank_interest = BankInterestService::new(store.clone());
    for (guild, locale) in graphite_services::guild_locales_v1(store.pool()).await? {
        i18n::remember_guild(guild, Lang::parse(&locale));
    }
    spawn_bank_interest_worker(bank_interest.clone(), store.clone());
    let app = Arc::new(App {
        boards: std::sync::Mutex::default(),
        boards_refresh: overload::Refresh::default(),
        bank: BankService::new(store.clone()),
        bank_interest,
        items: ItemService::new(store.clone()),
        soulbind_unbind: SoulBindUnbindService::new(store.pool().clone()),
        store,
        identity_hmac_key: Arc::new(settings.identity_hmac_key),
        langs: Arc::default(),
        verify_url: settings.verify_url,
        offers: Arc::default(),
    });
    let werewolf = Arc::new(werewolf_host::Host::new(app.store.clone()));
    // The rest stays for the games, their clocks and the workers.
    let commands = Arc::new(overload::Turns::new(settings.db_connections * 5 / 8));
    let handler = Handler {
        app,
        commands: commands.clone(),
        chatter: overload::Turns::new(settings.db_connections / 8),
        guild_refresh: overload::Refresh::default(),
        apologies: tokio::sync::Semaphore::new(8),
        ingress: Ingress::default(),
        chains: ChainCache::default(),
        ambient: ChainCache::default(),
        chat_xp: ChainCache::default(),
        sweeper_started: std::sync::atomic::AtomicBool::new(false),
        dev_guild_id: settings.dev_guild_id,
        bot_user_id: AtomicU64::new(0),
        guilds: GuildCache::default(),
        guild_players: ChainCache::default(),
        werewolf,
    };
    let intents = GatewayIntents::GUILDS
        | GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::GUILD_VOICE_STATES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT;
    let http = discord_http(&settings.discord_token);
    let mut client = ClientBuilder::new_with_http(http, intents)
        .event_handler(handler)
        .await?;
    // serenity falls back to the real gateway when it cannot ask for one; a test must never do that.
    #[cfg(feature = "e2e")]
    if env::var_os("GRAPHITE_E2E_DISCORD").is_some() {
        let gateway = client.ws_url.lock().await.clone();
        anyhow::ensure!(
            gateway.starts_with("ws://127.0.0.1:"),
            "the end-to-end test would connect to {gateway}"
        );
    }
    let shards = client.shard_manager.clone();
    tokio::select! {
        ended = client.start() => ended?,
        () = stop_requested() => {
            info!("stopping: finishing the commands in progress");
            shards.shutdown_all().await;
            if tokio::time::timeout(Duration::from_secs(8), commands.close())
                .await
                .is_err()
            {
                warn!("some commands did not finish in time");
            }
            // The last answers are on their way to Discord.
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    Ok(())
}

/// Ctrl+C, or the signal a service manager or container sends to stop the bot.
async fn stop_requested() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod ingress_tests {
    use super::{Duration, Ingress};

    #[test]
    fn verification_links_only_go_to_a_bare_https_address() {
        for good in ["https://verify.example.com", "https://verify.example.com/"] {
            assert_eq!(
                super::verify_origin(good).unwrap(),
                "https://verify.example.com"
            );
        }
        assert!(super::verify_origin("http://localhost:8787").is_ok());
        for bad in [
            "http://verify.example.com",
            "https://verify.example.com/page",
            "https://verify.example.com?x=1",
            "https://user@verify.example.com",
            "verify.example.com",
        ] {
            assert!(super::verify_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn answers_never_show_database_errors() {
        for text in [
            "Math Rush: error returned from database: column \"profile\" does not exist",
            "Quest: database error: pool timed out while waiting for an open connection.",
        ] {
            let reply = super::Reply::private(text);
            assert_eq!(
                reply.content,
                "Internal error; please try again in a moment."
            );
        }
        assert_eq!(super::Reply::public("Listed #4.").content, "Listed #4.");
    }

    #[test]
    fn a_burst_is_allowed_then_one_command_a_second_per_user() {
        let limiter = Ingress::default();
        let start = std::time::Instant::now();
        assert!((0..10).all(|_| limiter.allow(1, start)));
        assert!(!limiter.allow(1, start));
        assert!(limiter.allow(2, start), "other users are unaffected");
        assert!(limiter.allow(1, start + Duration::from_secs(1)));
        assert!(!limiter.allow(1, start + Duration::from_secs(1)));
        assert!((0..10).all(|_| limiter.allow(1, start + Duration::from_secs(60))));
    }
}

#[cfg(test)]
mod fish_tests {

    #[test]
    fn a_storage_page_is_a_positive_number_or_nothing() {
        use super::{CommandPayload, page_of};
        let page = |args: &str| page_of(&CommandPayload::Words(args.to_owned()));
        assert_eq!(page_of(&CommandPayload::None), Some(1));
        assert_eq!(page(""), Some(1));
        assert_eq!(page(" 3 "), Some(3));
        assert_eq!(page("page 12"), Some(12));
        for wrong in ["0", "-1", "all", "99999999999", "2 3"] {
            assert_eq!(page(wrong), None, "{wrong}");
        }
    }
    #[test]
    fn pay_text_arguments_parse_mentions_ids_and_reject_garbage() {
        use super::{CommandPayload, parse_text_pay};
        let CommandPayload::Pay { recipient, amount } = parse_text_pay("<@!123> 500") else {
            panic!("expected pay payload");
        };
        assert_eq!((recipient, amount), (Some(123), Some(500)));
        let CommandPayload::Pay { recipient, amount } = parse_text_pay("456 7") else {
            panic!("expected pay payload");
        };
        assert_eq!((recipient, amount), (Some(456), Some(7)));
        let CommandPayload::Pay { recipient, amount } = parse_text_pay("<@9> abc") else {
            panic!("expected pay payload");
        };
        assert_eq!((recipient, amount), (Some(9), None));
        let CommandPayload::Pay { recipient, amount } = parse_text_pay("1 2 3") else {
            panic!("expected pay payload");
        };
        assert_eq!((recipient, amount), (None, None));
    }

    #[test]
    fn quest_arguments_parse_one_based_slots_and_reject_garbage() {
        use super::{QuestRequest, parse_quest_request};
        assert_eq!(parse_quest_request(""), Some(QuestRequest::View));
        assert_eq!(parse_quest_request("view  "), Some(QuestRequest::View));
        assert_eq!(parse_quest_request("CLAIM"), Some(QuestRequest::Claim));
        assert_eq!(
            parse_quest_request("coop queue  2 "),
            Some(QuestRequest::Coop(Some(super::CoopAction::Queue {
                slot: 1
            })))
        );
        for bad in ["coop create", "coop create 0", "coop join", "server steal"] {
            assert_eq!(parse_quest_request(bad), None, "{bad}");
        }
        assert_eq!(
            parse_quest_request("reroll weekly 3"),
            Some(QuestRequest::Reroll(
                graphite_services::QuestBoard::Weekly,
                2
            ))
        );
        for bad in ["reroll daily 0", "reroll daily", "reroll hourly 1", "drop"] {
            assert_eq!(parse_quest_request(bad), None, "{bad}");
        }
    }

    #[test]
    fn market_arguments_parse_multi_word_items_and_reject_garbage() {
        use super::{MarketRequest, parse_market_request};
        assert_eq!(parse_market_request(""), Some(MarketRequest::Browse(None)));
        assert_eq!(
            parse_market_request("history"),
            Some(MarketRequest::History)
        );
        assert_eq!(
            parse_market_request("list iron ore 10 50"),
            Some(MarketRequest::List {
                item: "iron ore".to_owned(),
                quantity: 10,
                unit_price: 50
            })
        );
        assert_eq!(
            parse_market_request("buy #7"),
            Some(MarketRequest::Buy {
                number: 7,
                quantity: 1
            })
        );
        for bad in ["list 10 50", "buy x", "cancel 0", "steal 1"] {
            assert_eq!(parse_market_request(bad), None, "{bad}");
        }
    }

    #[test]
    fn trade_arguments_parse_mentions_and_reject_garbage() {
        use super::{TradeRequest, parse_trade_request};
        use graphite_services::TradeAction;
        assert_eq!(parse_trade_request(""), Some(TradeRequest::Status));
        assert_eq!(
            parse_trade_request("open <@42>"),
            Some(TradeRequest::Act(TradeAction::Open {
                partner_discord_user_id: 42
            }))
        );
        assert_eq!(
            parse_trade_request("item iron ore 3"),
            Some(TradeRequest::Act(TradeAction::Item {
                item: "iron ore".to_owned(),
                quantity: 3
            }))
        );
        for bad in ["confirm", "open x", "item 3", "steal"] {
            assert_eq!(parse_trade_request(bad), None, "{bad}");
        }
    }

    #[test]
    fn automation_arguments_parse_preview_confirm_and_all() {
        use super::{AutomationRequest, parse_automation_request};
        use graphite_services::{AutomationPurchase, AutomationTrack};
        assert_eq!(
            parse_automation_request(""),
            Some(AutomationRequest::Status)
        );
        assert_eq!(
            parse_automation_request("up radar all confirm 500"),
            Some(AutomationRequest::Buy {
                purchase: AutomationPurchase::Upgrade {
                    track: AutomationTrack::Radar,
                    levels: None
                },
                confirm: Some(500)
            })
        );
        assert_eq!(
            parse_automation_request("start upper_cavern 57"),
            Some(AutomationRequest::Start {
                depth: Some(2),
                answer: Some(57)
            })
        );
        for (text, depth) in [
            ("start", None),
            ("start last", None),
            ("start river", Some(1)),
        ] {
            assert_eq!(
                parse_automation_request(text),
                Some(AutomationRequest::Start {
                    depth,
                    answer: None
                })
            );
        }
        assert_eq!(
            parse_automation_request("unlock"),
            Some(AutomationRequest::Buy {
                purchase: AutomationPurchase::Unlock,
                confirm: None
            })
        );
        for bad in [
            "up",
            "up wheels",
            "unlock confirm 0",
            "start 11",
            "start nowhere",
        ] {
            assert_eq!(parse_automation_request(bad), None, "{bad}");
        }
    }

    #[test]
    fn clan_arguments_parse_and_disband_needs_confirm() {
        use super::{ClanRequest, parse_clan_request};
        use graphite_services::ClanAction;
        assert_eq!(parse_clan_request("info  "), Some(ClanRequest::Info));
        assert_eq!(
            parse_clan_request("create GR Graphite Miners"),
            Some(ClanRequest::Act(ClanAction::Create {
                tag: "GR".to_owned(),
                name: "Graphite Miners".to_owned()
            }))
        );
        assert_eq!(
            parse_clan_request("kick <@!7>"),
            Some(ClanRequest::Act(ClanAction::Kick(7)))
        );
        for bad in ["disband", "create GR", "mode closed", "kick x"] {
            assert_eq!(parse_clan_request(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_number_after_an_enchant_is_the_level_of_its_book() {
        let parse = |text: &str| match super::text_payload(CommandId::Buy, text) {
            CommandPayload::Buy { item, quantity } => (item, quantity),
            other => panic!("{other:?}"),
        };
        assert_eq!(parse("efficiency 2"), ("efficiency 2".to_owned(), None));
        assert_eq!(
            parse("Luck of the Sea 3"),
            ("Luck of the Sea 3".to_owned(), None)
        );
        assert_eq!(
            parse("efficiency 2 1"),
            ("efficiency 2".to_owned(), Some(1))
        );
        assert_eq!(parse("coal 2"), ("coal".to_owned(), Some(2)));
        assert_eq!(parse("efficiency II"), ("efficiency II".to_owned(), None));
    }

    #[test]
    fn sell_text_parses_item_words_and_quantity() {
        let parse = |text: &str| match super::parse_text_sell(text) {
            super::CommandPayload::Sell { item, quantity } => (item, quantity),
            other => panic!("{other:?}"),
        };
        assert_eq!(parse("coal 5"), ("coal".to_owned(), Some(5)));
        assert_eq!(parse("iron ore all"), ("iron ore".to_owned(), None));
        assert_eq!(parse("Wood Log"), ("Wood Log".to_owned(), None));
        assert_eq!(parse(""), (String::new(), None));
    }

    #[test]
    fn mine_depth_text_parses_names_and_rejects_unknown() {
        assert_eq!(super::parse_mining_depth(""), Some(MiningDepth::Surface));
        assert_eq!(
            super::parse_mining_depth("shallow"),
            Some(MiningDepth::Shallow)
        );
        assert_eq!(
            super::parse_mining_depth("Obsidian-Chasm"),
            Some(MiningDepth::ObsidianChasm)
        );
        assert_eq!(
            super::parse_mining_depth("upper cavern"),
            Some(MiningDepth::UpperCavern)
        );
        assert_eq!(super::parse_mining_depth("bogus"), None);
    }

    #[test]
    fn mine_receipt_renders_drops_xp_and_cooldown() {
        let receipt = graphite_services::ManualMiningReceiptV1 {
            operation_id: uuid::Uuid::nil(),
            player_id: uuid::Uuid::nil(),
            depth_index: 0,
            roll_count: 3,
            pressure_before_scaled: 0,
            pressure_after_scaled: 0,
            drops: vec![graphite_services::ManualMiningDropV1 {
                content_key: "resource.stone".to_owned(),
                quantity: 3,
            }],
            base_activity_xp: 3,
            cooldown_millis: 10_000,
            ..Default::default()
        };
        let text = super::render_mine_receipt(&receipt);
        assert!(text.contains("3 block(s)"));
        assert!(crate::names::readable(&text).contains("Stone x3"));
        assert!(text.contains("+2 XP, +3 Mining EXP"));
        assert!(text.contains("10.0s"));
    }

    use super::*;

    #[test]
    fn fishing_areas_parse_and_unknown_text_is_rejected() {
        assert_eq!(parse_fishing_area(""), Some(FishingArea::StarterPool));
        assert_eq!(parse_fishing_area("Deep-Sea"), Some(FishingArea::DeepSea));
        assert_eq!(parse_fishing_area("river"), Some(FishingArea::River));
        assert_eq!(parse_fishing_area("moon"), None);
    }

    fn summary(outcome: ManualFishingCastSummaryOutcomeV1) -> ManualFishingCastSummaryV1 {
        ManualFishingCastSummaryV1 {
            operation_id: Uuid::nil(),
            area: FishingArea::River,
            outcome,
            account_xp_granted: 2,
            activity_xp_granted: 4,
            cooldown_millis: 8_696,
            mending_restored_durability: Some(3),
        }
    }

    #[test]
    fn fish_summary_renders_catch_xp_mending_and_cooldown() {
        let text = render_fish_summary(&summary(ManualFishingCastSummaryOutcomeV1::Fish(vec![
            graphite_services::ManualFishingCastSummaryFishV1 {
                species: "Salmon".to_owned(),
                rarity: "Uncommon".to_owned(),
                weight_grams: 4_266,
            },
        ])));
        assert!(text.contains("caught Salmon [Uncommon] 4.27 kg."));
        assert!(text.contains("+2 XP, +4 Fishing EXP."));
        assert!(text.contains("Mending restored 3 durability."));
        assert!(text.contains("Next cast in 8.7s."));
    }

    #[test]
    fn fish_summary_hides_xp_for_outcomes_that_earn_none() {
        let mut line_broken = summary(ManualFishingCastSummaryOutcomeV1::LineBroken);
        line_broken.account_xp_granted = 0;
        line_broken.activity_xp_granted = 0;
        line_broken.mending_restored_durability = None;
        let items =
            ManualFishingCastSummaryOutcomeV1::Items(vec![("resource.stone".to_owned(), 3)]);
        let text = render_fish_summary(&summary(items));
        assert!(text.contains("hauled up resource.stone x3."), "{text}");
        let books = ManualFishingCastSummaryOutcomeV1::Books(vec![("Lure".to_owned(), 2)]);
        let text = render_fish_summary(&summary(books));
        assert!(text.contains("found Enchant Books: Lure 2."), "{text}");

        let text = render_fish_summary(&line_broken);
        assert!(text.contains("the line broke."));
        assert!(!text.contains("XP"));
        assert!(!text.contains("Mending"));
    }
}

#[cfg(test)]
mod forge_command_tests {
    use super::{EquipmentSlot, EquipmentTier, ForgeRequest, parse_forge_request};

    #[test]
    fn forge_arguments_parse_preview_confirm_and_claim() {
        assert_eq!(parse_forge_request("Claim"), Some(ForgeRequest::Claim));
        assert_eq!(
            parse_forge_request("copper rod confirm 5000"),
            Some(ForgeRequest::Craft {
                tier: EquipmentTier::Copper,
                slot: EquipmentSlot::FishingRod,
                confirm: Some(5000),
            })
        );
        assert_eq!(parse_forge_request("netherite sword"), None);
        assert_eq!(parse_forge_request("claim confirm 5"), None);
    }
}
