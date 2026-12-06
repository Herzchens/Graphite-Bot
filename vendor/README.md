# Vendored crates

## serenity 0.12.5

Copied from the owner's Serenya-Bot repository (`vendor/serenity`). It is the published crate with one change: `tokio-tungstenite` 0.21 is raised to 0.26 and the gateway code is ported to its API. The old version pulled in `rustls` 0.22 and `rustls-webpki` 0.102 (RUSTSEC-2026-0346, -0349, -0382 and others).

Remove this directory and the `[patch.crates-io]` entry once a serenity release uses `rustls` 0.23. serenity is licensed under ISC; see `serenity/LICENSE.md`.

Graphite-specific delta: `gateway/ws.rs` passes `url.as_str()` to `connect_async_with_config`, because `tungstenite` 0.26 implements `IntoClientRequest` for `url::Url` only behind its optional `url` feature, which this workspace does not enable.
