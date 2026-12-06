# Ticket 27 — actionable background notifications

## Evidence boundary

Final static, focused engine/mounted-filesystem/daemon checks and explicitly selected controlled GTK notification acceptance passed after the default-action fix, as recorded below. Fresh human-confirmed acceptance also passed with the Wayland GTK client against the logged-in Quickshell notification host, including real actions, account targeting and recovery. X11-client native acceptance remains incomplete: one run exposed a fixture scheduling race, and the next was stopped at the dismissal confirmation. Both client backends use the same logged-in Wayland panel, not separate native Wayland and X11 notification servers. No live Google operation is claimed. Controlled desktop acceptance is distinct from logged-in-host evidence.

## Focused commands

Run in the ticket worktree; use its own target directory, not another worktree's build:

```sh
export CARGO_TARGET_DIR="$PWD/target-ticket-27"
cargo test --test notifications --test settings --no-run
SYNCJETTY_TEST_FUSE=1 cargo test --test notifications dismissed_conflict_remains_durable_until_real_resolution -- --exact --nocapture
SYNCJETTY_TEST_FUSE=1 cargo test --test notifications unavailable_mount_problem_survives_restart_until_actual_mount_recovery -- --exact --nocapture
SYNCJETTY_TEST_FUSE=1 cargo test --test notifications healthy_paginated_discovery_does_not_invent_actionable_name_problems -- --exact --nocapture
```

Find the compiled settings acceptance executable from Cargo's `--no-run` output (the `settings-<hash>` test executable, not the application). Set its absolute path:

```sh
export SYNCJETTY_SETTINGS_TEST_EXE="$PWD/target-ticket-27/debug/deps/settings-<hash>"
SYNCJETTY_TEST_NOTIFICATIONS=1 cargo test --test notifications actual_notification_desktop_acceptance -- --exact --ignored --nocapture
```

The desktop test is explicitly ignored in ordinary non-desktop test runs; that is not acceptance evidence. The command above selects it and fails on missing FUSE, display/backend, session bus, GI/GTK/AT-SPI, actions, or a timed-out required result. There are no successful infrastructure skips in the selected run. The default uses a real GTK notification daemon on a private D-Bus session, not the user's owner. Each backend gets its own process, rendered notification and accessibility-driven button. Google/credential adapters alone are controlled; engine controls, FUSE and GTK are real. Failure evidence is retained.

The passing controlled desktop run covers new conflict, expired authorization, permission-blocked upload; closed settings; dismissal leaving conflict and bytes intact; restart without replay; a closed-window action starting the real application; existing-window account targeting; real reconnect and reviewed conflict resolution; actual upload recovery and remote bytes; unavailable notification service; advertised no-actions capability; and explicit Notify failure with visible in-app uncertain-delivery status. No notification dismissal calls an engine control. Both controlled Wayland and X11 backends passed; this does not establish integration with the logged-in notification host.

For individually reproducible backend runs and retained artifacts:

```sh
mkdir -m 700 /tmp/syncjetty-notifications-wayland
SYNCJETTY_NOTIFICATION_BACKENDS=wayland /usr/bin/python3 tests/support/notifications.py "$SYNCJETTY_SETTINGS_TEST_EXE" /tmp/syncjetty-notifications-wayland
mkdir -m 700 /tmp/syncjetty-notifications-x11
SYNCJETTY_NOTIFICATION_BACKENDS=x11 /usr/bin/python3 tests/support/notifications.py "$SYNCJETTY_SETTINGS_TEST_EXE" /tmp/syncjetty-notifications-x11
```

## Actual logged-in notification daemon (required native proof)

The passing controlled GTK daemon checks the desktop transport/action contract on Wayland and X11, not integration with a particular panel. Use `--native` in an interactive terminal on the real desktop to observe its notification daemon. This never acquires or replaces `org.freedesktop.Notifications`, edits panel configuration, or uses real Google credentials. It generates only isolated fixture-account notifications and closes only its own windows/mounts.

```sh
mkdir -m 700 /tmp/syncjetty-notifications-native-wayland
SYNCJETTY_NOTIFICATION_BACKENDS=wayland /usr/bin/python3 tests/support/notifications.py "$SYNCJETTY_SETTINGS_TEST_EXE" /tmp/syncjetty-notifications-native-wayland --native
mkdir -m 700 /tmp/syncjetty-notifications-native-x11
SYNCJETTY_NOTIFICATION_BACKENDS=x11 /usr/bin/python3 tests/support/notifications.py "$SYNCJETTY_SETTINGS_TEST_EXE" /tmp/syncjetty-notifications-native-x11 --native
```

At each prompt, observe the real notification account/reason and type `observed` only after it is visible. Dismiss the conflict notification using the desktop's actual close/dismiss affordance when prompted; type `clicked` afterward. Open Bob's authorization notification through its body/history default action or **Review account**, and click **Review account** for Alice's blocked upload when prompted. The harness independently requires the real settings window to show the affected account, the pending conflict to survive dismissal/restart, the reconnect to clear actual authorization state, and mounted/controlled-remote file bytes to agree after actual resolution/retry. Do not infer native display from a successful `Notify` return or from the engine journal. Capture the notification and selected-account surfaces using the compositor's ordinary screenshot tool if publishing visual evidence; avoid unrelated desktop contents.

The native interactive mode does not stop or reconfigure the user's notification daemon to simulate service absence/failure; those scenarios belong to the private-bus controlled run. A real session daemon may render notifications through its Wayland panel even when the Syncjetty settings window uses X11/Xwayland; record that distinction instead of calling it a separate X11 notification host.

### Observed native-host boundary

The initial logged-in Quickshell run rendered Alice's conflict and Bob's authorization notification, but the user reported Bob's notification was not clickable. The host's history activation requires the standard `default` action; Syncjetty had advertised only explicit review. After adding both actions and rebuilding the settings fixture, fresh human-confirmed Wayland-client acceptance passed: Alice's conflict was observed and dismissed, Bob's real notification action opened the affected settings account and reconnect cleared authorization failure, and Alice's upload notification selected Alice before actual upload recovery. Exact local and controlled-remote bytes, conflict resolution, restart and closed-window behavior were asserted. Evidence: `/tmp/syncjetty-native-final-s29rcc0f/interactive.log` and its `wayland/` artifacts. No agent synthesized observation confirmations, notification actions or D-Bus signals.

That run's X11 client observed and dismissed Alice's conflict but stopped when background detection of expired authorization won a race against the fixture's explicit Sync now request, which correctly refused already-expired authorization. The fixture now schedules its check through idempotent public unpause instead, without suppressing errors or weakening notification/recovery assertions. A fresh X11-only run (`/tmp/syncjetty-native-x11-final-8dr_uo4n/interactive.log`) observed Alice's conflict but ended when the dismissal confirmation dialog returned nonzero; no later action/recovery is claimed for X11. Both runs used the same logged-in Quickshell Wayland notification host.

## User behavior and safety

The daemon delivers native `org.freedesktop.Notifications` independently of full interfaces. Settings and TUI show notification delivery status and retain the underlying actionable work when delivery is unavailable/uncertain. The notification body contains a bounded escaped account email and fixed reason text, not provider error strings, filenames, tokens or file contents. Review actions navigate; they do not reconnect, retry, resolve conflicts or change account policy automatically. Default-application opening remains on the existing engine controls.

Delivery identities are reconciled in the same SQLite transaction as actual pending state. A retry in flight is not success; pending work remains until its successful engine result. No recovery notifications are emitted, so dismissal/restart cannot produce a false success claim. Accepted notification IDs are associated with the notification service's unique bus owner, allowing surviving notification actions after daemon restart without interpreting a recycled ID from a replacement service.

An activated account whose streamed drive cannot mount has an account-targeted, sanitized mount problem. Retrying or restarting does not retire it; actual successful mounting or explicit successful unmounting does. The focused mounted-filesystem regression replaces an approved directory, checks the durable problem through restart and retry, restores the approved directory and verifies real mounted bytes and recovery. Another account remains readable and can upload during the failure. This regression passed in the parent-run notification target; it is not desktop-notification evidence.

Valid entries held provisionally while a paginated directory is still being enumerated do not create naming notifications. Genuine duplicate, Linux-incompatible, represented-collision and reserved root names remain actionable. The focused public-engine regression controls a healthy folder's second page, checks both partial and in-flight states, then checks the completed mounted directory and actual name blocks. After correcting the controlled provider's folder metadata, its exact run passed in 0.09 seconds.

Quit waits for native notification delivery to stop before its successful IPC response. Native calls are cancellable, including an in-flight call, and a pending batch stops between individual notifications and obsolete-message cleanup. A refused safe Quit does not stop delivery. The passing controlled desktop harness holds a real notification call while 24 actual mounted-file conflicts are pending, requires successful Quit plus process/socket/ownership release within five seconds, rejects further delivery after acknowledgement, then checks the same durable problems and exact local/Drive bytes after restart. Cancellation cannot retract a request the desktop server already received or claim it was never displayed.

There is no atomic transaction spanning SQLite and another process's `Notify` method. Syncjetty durably marks the attempt before sending: an interrupted/failed reply is visibly uncertain and is not automatically replayed as a new problem after restart. A definitely unavailable service before any send leaves delivery pending for availability recovery. Neither policy changes the pending conflict/error, retained local bytes, account isolation, deletion holds or synchronization eligibility.

## Result record

Observed parent-run results:

| Check | Observed result and boundary |
| --- | --- |
| `cargo check --locked --all-targets` | Final run passed after the default-action fix; `local://102.log`. |
| `SYNCJETTY_TEST_FUSE=1 cargo test --locked --test notifications --test controls --test lifecycle -- --nocapture` | Final run passed: 17 tests across the three targets; one explicitly ignored desktop acceptance. Controls: eight passed (8.10 seconds); lifecycle: six passed (3.55 seconds); notifications: three passed, one ignored (0.36 seconds); `local://102.log`. Static check plus this command completed in 12.01 seconds. |
| Earlier focused and diagnostic runs | Controls initially passed eight tests. Notifications initially passed conflict durability and mount recovery but failed the pagination fixture; after its fix the exact pagination case passed in 0.09 seconds. Lifecycle initially passed five tests and failed the unread-PTY exit wait; after correcting terminal draining the exact case passed in 1.93 seconds, with a direct compiled-test pass in 2.01 seconds. The final combined run above supersedes those failures for these targets. |
| `cargo test --test ipc` | Existing 15,000-entry paginated inventory/restart caller passed (one test, 53.33 seconds); `local://63.log`. The earlier early-EOF failure is not counted as a pass; no particular production root cause was established. |
| `cargo test --locked --test settings --no-run`, then `SYNCJETTY_TEST_NOTIFICATIONS=1 cargo test --test notifications actual_notification_desktop_acceptance -- --exact --ignored --nocapture` with the rebuilt settings fixture selected | Final run: one passed (81.75 seconds), both controlled Wayland and X11 backends after the default-action fix. Observed real GTK notification surfaces/default and review actions and account routing, mounted conflict bytes, dismissal/restart, authorization and blocked-upload recovery, closed windows, unavailable/no-actions/failure delivery, and bounded blocked-native Quit with durable conflict restart; `local://101.log`. This supersedes the earlier passing run and intermediate stale-fixture selector failures. |
| `SYNCJETTY_NOTIFICATION_BACKENDS=wayland,x11 /usr/bin/python3 -u tests/support/notifications.py "$SYNCJETTY_SETTINGS_TEST_EXE" /tmp/syncjetty-controlled-final-HPBxcM` | Final direct controlled rerun after replacing the racy authorization trigger with idempotent public unpause: both backends passed, exit zero in 70.18 seconds. Actual GTK default/review actions, account routing, conflict bytes/dismissal/restart, authorization/upload recovery, closed windows, unavailable/no-actions/failure delivery, bounded blocked-native Quit and durable conflict restart all completed. Retained artifacts: `/tmp/syncjetty-controlled-final-HPBxcM/{wayland,x11}/`. |
| Logged-in Quickshell notification host | Fresh Wayland GTK-client human acceptance passed actual notification actions, correct account routing, authorization and upload recovery, conflict dismissal/restart, mounted/controlled-remote bytes and closed-window daemon continuity. Evidence: `/tmp/syncjetty-native-final-s29rcc0f/interactive.log` and `wayland/`. X11 GTK-client native completion remains unverified: the first run exposed a scheduling race and the next stopped at dismissal confirmation (`/tmp/syncjetty-native-x11-final-8dr_uo4n/interactive.log`). Same logged-in Wayland notification host for both clients; no native X11 server or live Google acceptance claimed. |

For subsequent desktop runs, record exact commands, backend and native notification server, observed account/reason/action, mounted/local and controlled-remote bytes, restart/dismissal outcome, unavailable-service visible state, screenshot/evidence paths and failures. Do not promote transport acknowledgement or focused engine passes to native desktop acceptance.
