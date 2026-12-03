# Ticket #25 verification

Branch: `ticket/25-safe-background-lifecycle`.

## Verification status

**Initial controlled acceptance passed before the review corrections below.** A serial, package-clean build passed `cargo check --locked --all-targets`. With `SYNCJETTY_TEST_FUSE=1 SYNCJETTY_TEST_USER_SERVICE=1`, `cargo test --locked --test lifecycle --test ipc --test open_storage --test controls -- --nocapture` passed all 16 tests: six lifecycle, one large-inventory IPC, one storage opener and eight account-control tests. The lifecycle target completed in 3.08 seconds; the large-inventory IPC case took 29.28 seconds.

`SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture` passed on both Wayland and X11 (25.26 seconds), including actual GTK/AT-SPI, PTY TUI state sharing, mounted exact bytes and window-close pending-save continuity.

Observed refusal named the busy account and `Device or resource busy`, retained its mount, and succeeded after release. Admitted-check timeout reported that the engine remained running; retry after release passed. The isolated actual-daemon/CLI/TUI/user-service test passed, including transient service stop waiting in `deactivating` until a busy handle was released. It did not change the user's installed service or enable login startup. Actual logout/login and externally forced machine/session termination were not tested. No live Google operations were performed by these controlled checks.

An earlier concurrent cross-worktree build reported `Command::Quit` absent despite its presence in this checkout. Cleaning only this package's shared-target artifacts and rebuilding serially resolved that inconsistency; the results above are from the fresh serial build.

## Final correction verification

The orchestrator's final serial `cargo check --locked --all-targets` passed after correcting the new authorization regression's construction of the non-Clone dependencies value. Final actual GTK acceptance also passed on **both Wayland and X11**, in **25.85 seconds**, using `SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture`. This exercised the actual GTK/AT-SPI surface, shared PTY TUI state, mounted bytes and window-close pending-save continuity on the corrected code.

Final exact regressions were then observed by the orchestrator: `quit_refuses_blocked_credential_publication_then_preserves_connected_identity_on_restart` passed **1/1 in 3.02 seconds**, including the actionable publication-in-flight refusal; the three upload `process_death` regressions passed **3/3 in 2.35 seconds**; and `actual_daemon_cli_tui_and_isolated_user_service_preserve_acknowledged_work` passed **1/1 in 3.68 seconds**, including owned abrupt daemon death, disconnected-mount recovery, and real isolated user-service stop waiting for release. A broader scoped command also exited successfully, but its captured output did not retain individual execution evidence; no aggregate final test count is claimed here. The isolated transient user-service run demonstrates controlled rootless service startup and stop, **not actual logout/login**: the user's installed service and session were not altered, and real login startup and externally forced session/machine termination remain untested. Both final Standards and Spec correction reviews reported no actionable findings.

## Review corrections — verified by orchestration

Quit now acquires the same publication lock as Cancel/Connect before cancelling browser authorization. A bounded lock wait refuses without cancelling or advancing the generation of an already publishing keyring save; that publication can finish and persist its connected identity before a later Quit. The same three-second deadline covers publication wait and admitted-operation drain. The added public Engine regression blocks the credential-store save, requires an actionable Quit refusal without cancelling authorization, then releases the save, retries Quit and checks exact connected identity/credential association after restart. Its final passing result is recorded above.

```sh
cargo test --locked --test authorization \
  quit_refuses_blocked_credential_publication_then_preserves_connected_identity_on_restart \
  -- --exact --nocapture
```

The actual-daemon lifecycle harness makes a fresh mounted write plus fsync, confirms a retained conflict, kills only its own isolated `Popen` daemon, observes disconnected FUSE roots, and restarts the actual binary without test-side unmount. It requires exact bytes, all account identities, uploads and conflicts to survive. Startup recovers only an approved path reporting `ENOTCONN` whose mountinfo entry is this user's `syncjetty` FUSE filesystem; cleanup is ordinary `fusermount3 -u` without force/lazy options, followed by existing approved backing-directory identity validation. Busy/disconnected cleanup failure remains actionable and refuses Quit rather than claiming success. Existing upload crash tests no longer mask recovery with lazy harness unmounts. Final crash and lifecycle passes are recorded above; the transient-unit test still does not claim real login/logout evidence.

```sh
cargo test --locked --test uploads acknowledged_existing_and_created_file_saves_survive_process_death -- --exact --nocapture
cargo test --locked --test uploads partial_download_is_not_readable_offline_after_process_death_and_can_be_downloaded_again -- --exact --nocapture
cargo test --locked --test uploads active_upload_process_death_retains_exact_acknowledged_bytes_and_resumes_safely -- --exact --nocapture
SYNCJETTY_TEST_USER_SERVICE=1 cargo test --locked --test lifecycle \
  actual_daemon_cli_tui_and_isolated_user_service_preserve_acknowledged_work -- --exact --nocapture
```

## Focused commands

Run from this ticket's worktree, serially with the other ticket worktrees. Reuse the shared dependency directory:

```sh
export CARGO_TARGET_DIR=/home/arsalan/Projects/syncjetty/target
cargo check --locked --all-targets
cargo test --locked --test lifecycle -- --nocapture
cargo test --locked --test ipc --test open_storage --test controls -- --nocapture
```

FUSE checks need accessible `/dev/fuse`, `fusermount3`, and Python 3. Do not set `SYNCJETTY_SKIP_FUSE=1` for acceptance: that deliberately skips mounted evidence. The lifecycle tests use public Engine commands and real mounted files, not private lifecycle counters. Expected observations:

- Four accounts with identical remote IDs remain independent. Successful local saves retain exact binary bytes; an explicit local/Drive conflict stays pending across safe Quit and restart. Offline restart performs no provider calls.
- An ordinary open file blocks non-forced Quit with an account-specific explanation, leaves the busy drive mounted and controls actionable, and succeeds on retry after closing the file. Other safely unmounted accounts accurately report unmounted state.
- A gated admitted provider check is not abandoned: new work is rejected while stopping, and shutdown completes after release. A check exceeding the bounded drain window produces a refusal without cancelling its owner; release and a later Quit succeed.
- Abandoning a Quit caller does not cancel its independently owned shutdown. Repeating public shutdown after successful Quit is idempotent.
- A running selected-account file-manager opener refuses unmount/Quit without blocking unrelated-account safe unmount. Pending bytes remain exact after the opener exits.
- Public IPC Quit delivers its result before daemon teardown, releases socket/state ownership, and works after recovering an inventory larger than one response frame.

The `actual_daemon_cli_tui_and_isolated_user_service_preserve_acknowledged_work` test drives the actual executable and a PTY TUI using isolated XDG/home/config/data paths. It seeds state only through a controlled public Engine in a separate process, then starts the production daemon offline. It checks startup recovery; same-socket and different-socket/same-state duplicate ownership refusal; lowercase `q` leaving mounts/daemon alive; CLI and uppercase `Q` busy refusal/retry; successful uppercase `Q` closing the TUI without restarting the daemon; SIGTERM refusal for a busy working directory and a second signal succeeding after release; and absent-daemon `quit --wait` without auto-start. The seed contains pending binary bytes and a persistent conflict for four isolated identities, with no real provider credentials.

## Isolated rootless user-service acceptance

A reachable user systemd manager is needed. This is one bounded logical controlled acceptance run; do not run the installed user's service or use live accounts:

```sh
SYNCJETTY_TEST_USER_SERVICE=1 cargo test --locked --test lifecycle \
  actual_daemon_cli_tui_and_isolated_user_service_preserve_acknowledged_work \
  -- --exact --nocapture
```

The harness invokes the rootless installer with a throwaway HOME/config directory, executes the installed binary, and starts a unique `syncjetty-acceptance-<random>.service` transient unit. It carries the installed unit's actual service safety properties, overriding only the executable/ExecStop path and private environment. It never enables a service, changes the manager environment, or starts/stops `syncjetty.service` belonging to the user. It holds a mounted file while invoking real `systemctl --user stop` and requires **ActiveState=deactivating**, the stop command still pending, readable exact bytes, and reachable daemon state. Releasing the handle must let safe stop complete, remove the socket, and preserve durable state for recovery. Cleanup targets only the unique unit.

This is functional user-manager/install/stop evidence when run, not source-text-only unit assertions. It is not a real logout/login or machine-poweroff test. Record those separately if exercised in a disposable session; never imply that systemd can preserve live FUSE availability against an externally forced session or machine termination.

## Existing callers and real GTK continuity

Run only focused existing callers needed by review, not the complete repository suite:

Caller targets touched by the lifecycle/admission seam are `engine`, `authorization`, `accounts`, `cache`, `streamed`, `uploads`, `namespace`, `namespace_mount`, `conflicts`, `shortcut_deletion_conflicts`, `shortcuts`, `discovery`, `shared_drives`, `shared_folders`, `search`, `search_actions`, `native_documents`, `name_conflicts`, `permissions`, and `tui`, in addition to the focused commands above. This is a caller inventory, not an instruction to run all targets or the whole suite. Select individual test-name filters if review identifies a particular caller risk. In a real desktop session with the existing isolated controlled-provider GTK harness:

```sh
SYNCJETTY_TEST_DESKTOP=1 cargo test --locked --test settings -- --nocapture
```

The existing GTK acceptance closes the real settings window with acknowledged pending file bytes, then asserts daemon liveness, mounted availability, pending state, exact bytes, and recovery after reopening the window. It exercises available Wayland/X11 backends via AT-SPI. It does not claim that a real provider, the user's actual default file manager, login session, or production Secret Service was verified. Live provider checks remain separate and require authorized disposable storage under the publisher-OAuth instructions; none are necessary to verify the local background lifecycle.

## Record observed evidence

Evidence above records the executed scope. The procedures in this document remain runnable; they are not claims of live Google, real logout/login, or forced-poweroff acceptance.
