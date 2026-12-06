# Ticket 28 — safe account disconnect

## Evidence status

The implementation worker executed no builds, tests, formatters or desktop checks. The orchestrator subsequently ran the controlled checks below and reported these observed results on 2026-12-06. No live Google writes/deletes are authorized or required by these checks.

| Check | Observed result and scope |
| --- | --- |
| `cargo check --locked --all-targets` | Passed on the final implementation, including the GTK export-field label change. |
| Mounted public-engine disconnect acceptance (`--test disconnect`) | All seven tests passed in approximately four seconds. |
| Existing authorization, accounts and TUI regressions | All 15 tests passed. |
| Actual GTK/TUI disconnect acceptance on Wayland and X11 | Both backends passed the complete controlled scenario flow; the combined run completed in 91.06 seconds. |
| Final post-change focused regressions | `cargo test --locked --test disconnect --test authorization --test accounts --test tui -- --nocapture --test-threads=1` passed: all 22 tests across four suites, 41.42 seconds. |
| Live Google / production Secret Service | Not observed or claimed. |

Observed combined desktop command (the logged-in session exposed both backends):

```sh
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_TEST_DISCONNECT=1 cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture
```

The orchestrator observed `PASS wayland` and `PASS x11` for the full disconnect scenario flow, followed by `1 passed; 0 failed` in 91.06 seconds. Earlier failed attempts are not passing evidence. Broader caller commands listed separately below are not implied to have passed.

The controlled adapters replace only Google and credential storage. Engine commands/state, SQLite durability, daemon IPC, FUSE mounts, mounted reads/writes/renames, GTK widgets/accessibility and the keyboard TUI remain real. Explicit desktop runs fail when the requested backend, FUSE, D-Bus or AT-SPI infrastructure is unavailable. The harness owns its accessibility bus/registry and private XDG directories; it does not change the user's accessibility, service, notification or tray configuration.

## Safety ordering

1. Both full interfaces submit the same public `ReviewDisconnect`, `ExportDisconnect` and `Disconnect` commands. Review names the selected email/name/stable account ID, actual approved mount path/state and counts of uploads, conflicts and namespace/deletion intents.
2. An account fence is published under the credential-publication lock, then only that account's admitted operations are drained. A three-second drain timeout refuses rather than cancelling an acknowledged save/provider operation. Existing account credential serialization is retained. The global publication lock is released before hashing, export or Secret Service operations; the global lifecycle lock is used only around safe unmount and durable removal staging. Unrelated accounts can read/write, mount/unmount and authorize while a selected keyring removal is blocked.
3. The review token covers pending metadata/intents and SHA-256/length of every recoverable source. Disconnect recomputes it under the fence. New work requires a fresh review/export; an old receipt cannot authorize discarding it.
4. Export copies real pending/uncertain-upload/conflict sources, including retained journal versions and cached conflict/namespace contents when present. Its manifest records stable account/item IDs, original names/parents, roles, hashes, uploads, conflict holds and namespace/deletion intents. Google-like MIME guesses never suppress actual pending ordinary bytes. Folder/shortcut intents remain metadata rather than fake empty content files.
5. Export requires a new absolute destination outside private cache and all streamed drives. Each parent component is opened without following symlinks; creation is exclusive. Available-space admission reserves content plus durable-commit overhead. Every content file, manifest, output directory and its parent are fsynced. Partial failed exports are never accepted as receipts and source state stays intact. A recorded export is reopened without symlink traversal and revalidated before removal, including after restart.
6. Ordinary nonforced `fusermount3 -u` must succeed; busy handles/directories/openers refuse removal. No lazy detach or force is used. A durable removal journal keeps the selected identity, approved export and its account-scoped cache filenames before credential deletion starts.
7. Production Secret Service removal searches exact `application=syncjetty, account=<stable ID>` attributes; a locked/unavailable service refuses safely. Missing items are idempotent success for crash recovery. Item deletion requiring an interactive prompt refuses; no credentials/cache success is reported while deletion is unsettled. After credential deletion completes its durable phase is recorded, then only journaled cache files are unlinked and the cache directory fsynced; only afterward is that account removed from durable state. There is no Drive deletion call.
8. Restart reconstructs fences before recovery, skips mounting/evicting staged accounts, retains their pending bytes/identity, and requires explicit review/confirmation to finish. A browser consent started before removal cannot silently restore the deleted account: account-removal generations invalidate it. Other accounts retain their own credentials/mounts/bytes.
9. The engine owns admitted lifecycle operations in spawned tasks. Neither a dropped request/UI future nor ordinary IPC timeouts cancel export/removal. Lifecycle IPC waits for the actual outcome; normal responses remain bounded/chunked. Quit may refuse while removal is unsettled; it cannot report destructive success on the removal's behalf.

## Focused mounted acceptance

From the ticket worktree, with `/dev/fuse` accessible and `fusermount3` installed, run serially:

```sh
cargo test --locked --test disconnect -- --nocapture --test-threads=1
```

Individual focused cases:

```sh
cargo test --locked --test disconnect mounted_offline_pending_bytes_require_durable_export_and_spare_other_account -- --exact --nocapture
cargo test --locked --test disconnect clean_disconnect_refuses_busy_handles_and_never_touches_other_identity -- --exact --nocapture
cargo test --locked --test disconnect unsafe_failed_or_changed_export_never_authorizes_losing_pending_bytes -- --exact --nocapture
cargo test --locked --test disconnect insufficient_disk_and_new_mounted_work_invalidate_disconnect_approval -- --exact --nocapture
cargo test --locked --test disconnect conflict_and_namespace_intents_export_real_survivors_without_remote_mutation -- --exact --nocapture
cargo test --locked --test disconnect interrupted_credential_removal_restarts_fenced_with_identity_and_bytes_intact -- --exact --nocapture
cargo test --locked --test disconnect dropped_control_caller_does_not_cancel_admitted_removal_or_block_other_accounts -- --exact --nocapture
```

These cover clean disconnect; actual busy file handles; dirty offline saves; meaningful identity/real binary exported bytes; existing destination, symlink/parent-symlink, traversal, missing parent, mount/cache destination rejection; corrupted export; insufficient space; new mounted work after review/export; conflict plus rename intent; failed keyring deletion and restart; selected credential removal with other-account identity/remote bytes unchanged; dropped caller; unrelated account read/write/mount/unmount/authorization; and Quit refusal while credential removal is unsettled. They do not prove live Google or desktop rendering.

Directly affected lifecycle/credential callers (orchestrator may run after focused acceptance):

```sh
cargo test --locked --test lifecycle --test authorization --test accounts --test ipc -- --nocapture --test-threads=1
cargo test --locked --test cache --test conflicts --test namespace_mount --test shortcuts --test shortcut_deletion_conflicts -- --nocapture --test-threads=1
```

Do not set `SYNCJETTY_SKIP_FUSE` for disconnect acceptance. Missing mounts must fail, not become passing skips.

## Actual Wayland and X11 GTK + TUI acceptance

Requirements: actual logged-in display/session bus, GTK4, `python3` with PyGObject `Atspi/Gio/GLib`, AT-SPI registry service, `dbus-daemon`, and real FUSE. No Xvfb or simulated widgets are used. The existing settings fixture launches the actual GTK adapter and the actual TUI on a real PTY against its controlled daemon. The new selector runs only disconnect scenarios, not the unrelated settings catalogue.

Run the backend-specific commands serially from the desktop session (preserve its `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY`/`DISPLAY`):

```sh
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_TEST_DISCONNECT=1 SYNCJETTY_TEST_BACKEND=wayland cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_TEST_DISCONNECT=1 SYNCJETTY_TEST_BACKEND=x11 cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture
```

An explicitly requested absent backend fails. The harness retains its private evidence directory and child log on failure. Its printed `PASS <backend>` comes only after all assertions and safe cleanup complete. The orchestrator observed the complete flow pass on both actual backends as recorded above; this uses controlled provider/credential adapters, not live Google or production Secret Service.

For **each backend**, the harness performs:

- GTK clean selected-account review, real busy-handle refusal, separate acknowledgement/removal, credential absence and unchanged remote bytes.
- GTK dirty offline pending save, refused unexported disconnect, collision/symlink/missing-parent export failures, insufficient-space refusal, real recoverable export, new-work rejection, conflict hold/export, blocked credential removal beyond the ordinary IPC timeout, closing the real GTK window, abrupt daemon interruption/restart, explicit staged-removal confirmation and other-account byte/credential isolation.
- TUI selected-account conflict review through uppercase `X`, unexported refusal through `d/y`, collision and low-space exports, real exported conflict bytes/identity, busy-handle refusal, locked-keyring staged refusal, closing the terminal and restarting the daemon, explicit interrupted-removal retry, and independent account bytes/credentials/remote state. A final clean TUI `d/y` disconnect covers the no-pending-work path.
- TUI browser-connected, unactivated account disconnect without activating a mount; 59-column confirmation refusal followed by full-width review; cross-interface removal of Alice between terminal `d` and `y`, with Bob already reviewed at the same account index, asserting Bob's exact identity, credential bytes, mounted bytes and provider bytes survive.

Manual UI reproduction uses the same controls: GTK **Review disconnect**, **Disconnect export directory**, **Export reviewed pending work**, **I reviewed this identity and resolved or exported its pending work**, **Disconnect reviewed account**. TUI **X**, **f** refresh, **e** plus a new absolute directory and Enter, **d** then **y**, Escape to cancel. Export does not itself disconnect. Keep a file open when testing busy refusal; close it before retry. In narrow terminals the full identity/preservation review must fit before confirmation is enabled.

## Live-provider boundary

These checks make no live Google mutations. Production Secret Service behavior must additionally be observed using explicitly provisioned disposable credentials before claiming live credential-store evidence. Do not disconnect a real account with unique pending work merely to collect evidence. Any live Drive writes/deletes need separate authorization for disposable storage under the parent policy.
