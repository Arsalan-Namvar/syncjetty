# Syncjetty

Native Rust Google Drive client for Arch Linux. Mount streamed **My Drive** through FUSE 3 with keyboard-first TUI controls and a persistent background engine. Ordinary files download on open; successful downloads are reused across opens and restarts. Create ordinary files and folders, and edit ordinary files through the mount where Drive permissions allow. Saves acknowledge durable local contents and pending work, **not cloud completion**; upload status is separate. Remote conflicts hold pending work without overwriting it; conflict resolution UI is not yet available. Google Docs, Sheets and Slides appear as typed read-only browser-link entries, not exported documents. Deletion, rename/move, mirrored folders, cache-budget enforcement, shortcuts and symlinks are unsupported.

```sh
cargo build --locked
cargo run -- tui
```

Packaged builds require publisher-owned Google desktop OAuth configuration. A source build without it launches normally but explains that authorization is unavailable. End users are not asked to create Google projects or edit configuration. See [publisher provisioning, runtime requirements, and authorized live acceptance](docs/publisher-oauth.md).

Install `fuse3`, `xdg-utils`, and the Secret Service requirements below. Activation mounts only the approved empty dedicated directory. The TUI shows mount and download failures, cloud-only/cached state, and entries held for duplicate or Linux-incompatible names. Enter opens ordinary files through the default application; `M` mounts/retries and `U` safely unmounts. Closing the TUI leaves the engine running. `syncjetty status` reports the shared state; `syncjetty daemon` starts it directly. An optional [systemd user service](packaging/syncjetty.service) supports background startup. SIGTERM requests non-forced unmount; busy drives keep the daemon alive until applications release them.

Pending uploads and failures remain visible in shared status and the TUI across restarts. Network or later permission failures preserve acknowledged local work; known permission denial rejects new writes. Do not discard private state or treat a successful local save as a confirmed remote backup. Existing read-only OAuth grants require reconnecting for the full Drive write scope; reconnect is explicit consent, not automatic authorization.

Press `o` to toggle **Work offline** for the selected account. The setting survives daemon restarts. Last-known discovered directories and downloaded ordinary files remain available; cached files can be edited and new files/folders queued where previously verified permissions allow. Uncached opens fail with an unavailable-network error instead of returning empty contents. Going online resumes discovery and reconciles pending uploads against current Drive state; incompatible remote edits stay explicit conflicts. Authorization loss pauses network work until `r` reconnects the same account in the browser, retaining cached bytes and pending saves.

Google documents use `.gdoc`, `.gsheet`, and `.gslides` browser-link suffixes appended to their remote names. The TUI shows the original name and represented mount name. Duplicate or incompatible remote names, oversized represented names, and all represented-name collisions stay held for explicit remote rename: no winner or counter suffix is chosen. These read-only links contain identity/browser metadata, not document bytes; they cannot be edited or pinned as ordinary offline files. Opening revalidates Google access, so unavailable/offline documents fail explicitly rather than promise offline editing. Metadata discovery/refresh preserves their remote identities without exporting or uploading binary replacements.

For normal mounted-link default opening, install `syncjetty` on PATH and explicitly run `sh packaging/install-browser-links.sh install` with `shared-mime-info`, `desktop-file-utils` and `xdg-utils` installed. This registers only Syncjetty's browser-link MIME type in the user's XDG data/config directories, without changing browser or ordinary-file associations. `sh packaging/install-browser-links.sh uninstall` removes the installed MIME/desktop files; a retained custom-type preference in mimeapps.list is harmless and is left untouched to preserve user edits. The handler accepts only current known mounted entries; copied descriptors and arbitrary local files are not trusted launch requests. TUI Enter uses the same validated native-document opening without needing the file association.

```sh
cargo check --all-targets --locked
cargo test --locked
```

The [Rust CI workflow](.github/workflows/rust.yml) runs these exact commands on Ubuntu 24.04 with Rust 1.100.0 for pull requests targeting `main` and pushes to `main`. Its stable merge-check name is `Rust checks`; either command failing fails that job. The job has a 15-minute timeout and read-only repository permissions.

Deterministic engine, IPC, authorization, Python 3 PTY, and real FUSE tests use isolated external adapters without Google access or the user's Secret Service. Run `cargo test --locked --test streamed --test tui` with accessible `/dev/fuse` and `fusermount3`. On hosts without FUSE, explicitly set `SYNCJETTY_SKIP_FUSE=1`; that skips mounted-filesystem evidence, not a pass for it. These tests do not replace opt-in live Google, Secret Service, or desktop acceptance: follow [authorized live acceptance](docs/publisher-oauth.md) only with explicit authorization. Historical [ticket #2 evidence](docs/verification-ticket-2.md) does not verify the streamed-drive slice.