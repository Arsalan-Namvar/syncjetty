# Syncjetty

Native Rust Google Drive client for Arch Linux. The current slice mounts **read-only streamed My Drive** through FUSE 3, with keyboard-first TUI controls and a persistent background engine. Ordinary cloud-only files download on open; successful downloads are reused across opens and restarts. Writes, uploads, deletion, mirrored folders, cache-budget enforcement, native documents and shortcut opening are not supported in this slice.

```sh
cargo build --locked
cargo run -- tui
```

Packaged builds require publisher-owned Google desktop OAuth configuration. A source build without it launches normally but explains that authorization is unavailable. End users are not asked to create Google projects or edit configuration. See [publisher provisioning, runtime requirements, and authorized live acceptance](docs/publisher-oauth.md).

Install `fuse3`, `xdg-utils`, and the Secret Service requirements below. Activation mounts only the approved empty dedicated directory. The TUI shows mount and download failures, cloud-only/cached state, and entries held for duplicate or Linux-incompatible names. Enter opens ordinary files through the default application; `M` mounts/retries and `U` safely unmounts. Closing the TUI leaves the engine running. `syncjetty status` reports the shared state; `syncjetty daemon` starts it directly. An optional [systemd user service](packaging/syncjetty.service) supports background startup. SIGTERM requests non-forced unmount; busy drives keep the daemon alive until applications release them.

```sh
cargo check --all-targets --locked
cargo test --locked
```

The [Rust CI workflow](.github/workflows/rust.yml) runs these exact commands on Ubuntu 24.04 with Rust 1.100.0 for pull requests targeting `main` and pushes to `main`. Its stable merge-check name is `Rust checks`; either command failing fails that job. The job has a 15-minute timeout and read-only repository permissions.

Deterministic engine, IPC, authorization, Python 3 PTY, and real FUSE tests use isolated external adapters without Google access or the user's Secret Service. Run `cargo test --locked --test streamed --test tui` with accessible `/dev/fuse` and `fusermount3`. On hosts without FUSE, explicitly set `SYNCJETTY_SKIP_FUSE=1`; that skips mounted-filesystem evidence, not a pass for it. These tests do not replace opt-in live Google, Secret Service, or desktop acceptance: follow [authorized live acceptance](docs/publisher-oauth.md) only with explicit authorization. Historical [ticket #2 evidence](docs/verification-ticket-2.md) does not verify the streamed-drive slice.