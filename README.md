# Graphite Bot

Graphite is a persistent Discord game backend implemented in Rust with PostgreSQL as the authoritative state store.

It follows the Graphite master specification. What is live, partial or still missing is tracked in [docs/IMPLEMENTATION_STATUS.md](docs/IMPLEMENTATION_STATUS.md); values the specification leaves open, and every place where the code departs from it, are recorded in [docs/PLAN_DEVIATIONS.md](docs/PLAN_DEVIATIONS.md). Nothing has been smoke-tested on real Discord yet.

## Commands

Slash and text commands share the same handlers. Text commands use the `g` or `graphite` prefix, the one a server chose with `/config`, or a mention of the bot.

- Account: `/help`, `/tos`, `/register`, `/profile`, `/stats`, `/level`, `/activity`, `/achievements`, `/title`, `/leaderboard`, `/rebirth`, `/settings`, `/notifications`, `/case`, `/appeal`
- Server: `/config`, `/chatxp`, `/events`
- Money: `/balance`, `/bank`, `/transactions`, `/pay`, `/npc`, `/shop`, `/buy`, `/sell`, `/market`, `/trade`, `/lottery`
- Storage: `/itembag`, `/catchbag`, `/aquarium`, `/pokedex`, `/locker`, `/storage`, `/item`, `/open`, `/discard`, `/trash`
- Equipment: `/equipment`, `/equip`, `/unequip`, `/forge`, `/smelt`, `/repair`, `/upgrade`, `/enchant`, `/combine`, `/master`, `/reroll`, `/slot`, `/soulbind`, `/unbind`
- Gameplay: `/fish`, `/bait`, `/mine`, `/quest`, `/autominer`, `/autofisher`, `/clan`
- Minigames: `/trivia`, `/wordchain`, `/wordle`, `/hangman`, `/typing`, `/guessr`, `/mathrush`, `/bombparty`, `/twotruths`, `/werewolf`, or `/minigame` for all of them

## Layout

- `crates/graphite-core`: identities, command parsing, the domain-separated random streams.
- `crates/graphite-content`: the versioned content and price registry.
- `crates/graphite-economy`, `graphite-items`, `graphite-progression`: Money, items and experience.
- `crates/graphite-services`: the gameplay operations built on top of them.
- `crates/graphite-store`: the PostgreSQL connection and migrations.
- `apps/graphite-bot`: the Discord application.

Every request that changes something is one idempotent operation: it is keyed by the Discord interaction, stores its random root before drawing, and commits its result, ledger entries and outbox event in one transaction.

## Requirements

The production baseline is deliberately pinned to stable releases:

- Rust 1.100.1 with edition 2024 (`rust-toolchain.toml`).
- PostgreSQL 18.6 for CI and the recommended production baseline.
- A Discord application/bot token.
- The Message Content intent, switched on in the Discord Developer Portal. The bot always asks for it, and Discord refuses the connection without it.
- The bot permissions View Channels, Send Messages, Embed Links, Attach Files (Typing Race pictures), Create Private Threads and Send Messages in Threads (Minigame rooms).
- For Voice Werewolf, the bot permissions Manage Channels, Manage Messages, Manage Threads, Create Public Threads, Send Messages in Threads, Connect, Speak and Mute Members. View Audit Log and Moderate Members are optional.

Direct Rust dependencies are pinned in the workspace manifest. Upgrade them only after formatting, Clippy, workspace tests, PostgreSQL integration tests, and relevant behavioral regressions pass.

## Local setup

```bash
cp .env.example .env
# edit .env
cargo run -p graphite-bot
```

Players accept the Terms of Service when they register, so registration stays off until the three `GRAPHITE_TOS_*` values are set. `GRAPHITE_OPERATOR_IDS` names the people who may use `g op`.

The bot automatically runs checked-in SQL migrations on startup.

For faster slash-command propagation during development, set `GRAPHITE_DEV_GUILD_ID`. Omit it for global command registration.

## Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

The CI workflow provisions PostgreSQL 18.6 and runs PostgreSQL integration coverage. CI is intentionally read-only: it reports formatting or test failures instead of committing fixes back to the PR branch.

## Architecture rule

PostgreSQL owns canonical player, asset, storage, equipment, content, price-policy, progression, balance, operation, interest, service-job/reservation/runtime, and outbox state. In-memory data may accelerate reads, but it is never the source of truth for ownership, pricing policy, progression, or Money. Read-only policy previews may be computed in pure Rust, but state-changing handlers must revalidate authoritative inputs, resolve a bounded mutation, and settle it atomically before Discord side effects are emitted.