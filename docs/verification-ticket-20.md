# Ticket #20 verification

## Scope

Per-account Pause/Resume, Work offline, and Sync now use the shared engine commands and persistent status. Pause permits explicit opens/browsing/checks but suspends background uploads, discovery, and pin downloads. Work offline prohibits new account-scoped provider requests, including reconnect. Existing in-flight requests may finish; subsequent request boundaries recheck policy. Resume and going online preserve the independent mode, queued saves, and conflicts. A successful account metadata check does not imply completed uploads.

## Automated acceptance

Checks use isolated controlled Drive adapters, real FUSE mounts, daemon IPC, and actual Python PTYs. They do not use Google credentials or live writes/deletes.

Commands run during implementation:

```sh
cargo check --all-targets --locked
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test controls --test tui --test name_conflicts --test native_documents --test namespace --test shared_drives -- --test-threads=1
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --lib --test accounts --test authorization --test cache --test discovery --test engine --test namespace_mount --test permissions --test shared_folders --test shortcut_deletion_conflicts --test shortcuts --test streamed --test uploads -- --test-threads=1
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test conflicts --test acceptance_runner -- --test-threads=1
cargo test --locked --test ipc -- --test-threads=1
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test tui --test name_conflicts --test native_documents -- --test-threads=1
```

Observed results: `cargo check` passed. Controls: 8 passed; namespace: 13 passed; Shared Drives: 9 passed. The final surface rerun passed all 8 TUI, 3 name-conflict, and 2 native-document cases. The library/caller group passed all 189 tests across its targets. Conflict and acceptance-runner targets passed 28 and 1 tests. The final standalone 15,000-entry IPC test passed in 19.92 seconds. These are scoped commands, not a whole-suite run.

Earlier verification exposed browser-pagination interference, constrained-layout visibility gaps, and stale PTY mode checkpoints. The corrections above were rerun successfully. The PTY now waits for the exact account offline-mode label rather than matching the global shortcut heading, and observes the acknowledged online transition before triggering discovery failure.

The eight controls tests exercise exact mounted/remote bytes, durable queued edits across restart, suspended pins, explicit opens and metadata checks during Pause, offline network prohibition including reconnect, current-state conflict detection, authentication recovery, two-account isolation with identical remote IDs, interrupted automatic checks retaining explicit Sync now, paused remounts without provider effects, cancellation of queued checks, and automatic failed-replay recovery without another control.

Shared Drive acceptance retains the previous successful account timestamp and inventory after membership loss rather than reporting complete-account success. The existing IPC acceptance transfers 15,000 entries beyond the response-frame limit and checks identities and retained state after restart. Background discovery must not consume browser-owned continuation pages; periodic work defers healthy unfinished pagination but retries failed replay.

Actual terminal acceptance covers account controls through IPC, visible checking/success/failure status, persistent independent modes, pending-work recovery, and constrained terminal layouts. Active name-resolution editors are exercised at 10×80 with a retained account-check error and typed rename/inspection values. Selected pending actions, permission recovery, and discovery errors take priority over optional status rows.

## Review corrections

Standards and Spec were reviewed separately. Corrections retain explicit Sync now intent when Pause interrupts automatic discovery, reject account-check success for unavailable Shared Drives, prevent background permission inspection during paused remounts, settle policy-cancelled queued checks, and preserve automatic recovery from transient changes-replay failures. Pagination polling inspects borrowed state rather than repeatedly cloning the complete inventory.

## Limitations

No live Google OAuth/HTTP acceptance, production Secret Service acceptance, Workspace membership/role changes, browser/default-application desktop checks, graphical settings/tray checks, or separate Wayland/X11 checks were run for this ticket. Controlled adapters do not establish those live results. No live writes/deletes were authorized or performed. The targeted checks are not a claim that the full release acceptance contract is complete.
