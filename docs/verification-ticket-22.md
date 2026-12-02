# Ticket #22 verification

## Scope

Native GTK4 settings uses the existing public IPC controls and persistent engine state. Settings supports account authorization/cancellation, four-account selection, activation and mount-location reapproval, cache settings, reconnection, mount controls, background/offline controls, and opening the selected streamed drive. Closing settings leaves the engine and durable pending work intact. Disconnect is explicitly unavailable.

## Commands and observed results

After the final source and acceptance-harness edits:

```sh
cargo check --locked --all-targets
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked \
  --test open_storage --test controls --test authorization --test accounts \
  --test ipc --test streamed --test tui --test search_actions \
  --test native_documents --test settings -- --nocapture
```

Both commands exited zero. The ten integration targets reported 30 passing tests, no failures. No FUSE skip variable was set. The GTK target printed separate PASS records for Wayland and X11.

Actual GTK/AT-SPI actions on both backends exercised cancellation, failed authorization recovery, four identities and refusal of a fifth authorization, populated mount rejection, deletion acknowledgement, activation, real mounted file bytes, invalid/valid cache configuration, TUI-to-GUI cache changes, account-local pause/offline controls, reconnect, safe unmount/remount, and location reapproval. Reapproval preserved unrelated contents at the old location and served the selected account's bytes through the replacement mount. Closing/reopening settings preserved the daemon, mount, offline setting, pending upload state, and exact locally saved bytes. Cache cleanup retained those pending bytes.

The open-storage regression exercised missing/unmounted/replaced mount rejection, selected-account targeting, delayed opener failure, and real pending-file bytes. While the selected opener was delayed, unmount of that account was refused and another account could unmount; the delayed opener subsequently read the retained pending contents.

The GTK run exposed and corrected a form-reset race: completion of another account's authorization rebuilt the account list and erased an in-progress mount location. Form initialization now follows selection changes rather than every account-list change. Stable accessible descriptions identify changing status/notice labels, and native toggle buttons expose operable accessibility actions.

## Desktop and live-provider observations

An actual X11 settings window was captured and visually inspected before and after activation. These captures were temporary local artifacts, not provider evidence.

A separate real `Open streamed storage` click used the installed `xdg-open`, without the acceptance test's replacement opener. Shared status reported the open request, but the file manager's folder contents were not observable through accessibility. This does **not** establish successful default-folder opening.

For retained live-provider acceptance:

```sh
python scripts/dev_live.py prepare
python scripts/dev_live.py run start --timeout 15
python scripts/dev_live.py run capture --name ticket22-settings-ready --timeout 15
python scripts/dev_live.py run stop --timeout 20
```

Preparation succeeded. Startup exceeded the 15-second harness deadline; subsequent public status reached the owned daemon and showed both retained accounts mounted with pending work retained. Capture rejected an unsettled snapshot. A bounded 90-second public-state watcher still observed loading/checking state and performed no action. The owned engine was stopped successfully; the harness failure was recorded as untested. No new browser consent, remote upload, deletion, or revocation was performed for this ticket.

## Review

**Standards:** no actionable findings. GUI callbacks guard refresh reentrancy, IPC runs outside the GTK thread, and window closure removes its updater/worker without engine shutdown controls.

**Spec:** both implementation findings were corrected: mount-location reapproval remains reachable after activation, and outstanding storage openers protect their account against concurrent unmount. Correction review found no remaining actionable implementation finding.

Relevant existing authorization, account-isolation, transport, mounted-filesystem, TUI, and default-open caller regressions passed in the scoped command above. Provider mutation protocols were not changed. Constrained-window/long-content usability and recovery after a running GUI loses its daemon connection remain coverage gaps.

## Outstanding acceptance blockers

The controlled Google/credential adapters and replacement folder opener do not prove live Google browser consent or the user's default Linux file manager. Actual browser flow and observed default-folder contents on both Wayland and X11 remain unverified. Keep the PR draft until those ticket acceptance observations are recorded; no claim of complete live/provider acceptance is made.
