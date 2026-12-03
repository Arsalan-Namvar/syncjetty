# Ticket #22 verification

## Scope

Native GTK4 settings uses the existing public IPC controls and persistent engine state. Settings supports account authorization/cancellation, four-account selection, activation and mount-location reapproval, cache settings, reconnection, mount controls, background/offline controls, and opening the selected streamed drive. Closing settings leaves the engine and durable pending work intact. Disconnect is explicitly unavailable.

## Commands and observed results

Initial implementation verification (before the live-acceptance correction below):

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

Relevant existing authorization, account-isolation, transport, mounted-filesystem, TUI, and default-open caller regressions passed in the scoped command above. Provider mutation protocols were not changed. Recovery after a running GUI loses its daemon connection remains a coverage gap.

## Completed live acceptance

The earlier desktop/provider blockers above were resolved using the retained real-provider session, the publisher-provisioned binary, real Secret Service credentials, the actual system browser (Zen), the installed `xdg-open`, Strata, and real FUSE mounts. No replacement provider or opener was used for these observations.

Preparation and startup:

```sh
python scripts/dev_live.py prepare
python scripts/dev_live.py run start --timeout 45
```

Both succeeded. Background work was paused for both retained accounts through actual GTK controls; already-started checks were allowed to settle. Settled state included explicit unavailable-entry/check errors and preserved conflicts, not an assertion that all remote discovery succeeded. No new file saves, fixture uploads, deletion, or revocation actions were requested; retained background work could run before pausing.

### Browser and folder observations

- Launched `syncjetty settings` with `GDK_BACKEND=wayland` and `GDK_BACKEND=x11`, using the retained session's isolated environment and desktop session bus. Compositor observations confirmed native Wayland and Xwayland settings windows respectively.
- On Wayland, clicked **Reconnect Google**, observed the real Google account chooser for the test publisher, then **Cancel sign-in**. Public state ended authorization without adding/replacing either account. Repeated cancellation on X11 also acknowledged completion without removing accounts.
- Completed real browser reconnection for the designated test account from X11 and Wayland settings. The browser displayed `syncjetty live test`; Google explicitly identified it as an unverified testing app, not a production-verified publisher. Existing signed-in consent returned successfully. Public state reported authorization completed; the same two identities, activation, mounts and pending work remained. An expired browser attempt showed a sign-in timeout; a fresh settings reconnect recovered successfully. No credentials, callback URLs, codes, or tokens were recorded.
- The first actual default-folder action exposed a malformed user-local Strata desktop entry: its shell quoting failed even though `xdg-open` returned zero. With explicit user approval, backed up that entry and repaired only its `Exec=` line to invoke the existing `eclipse-strata` wrapper. This desktop-only repair is outside the PR. `desktop-file-validate` exited zero (one category hint).
- Repeated **Open streamed storage** from both settings backends. Visually observed Strata at the primary account's approved `drive` mount, including `Shared Drives`, `Shared with you`, and retained test folders/files. Selecting the second account opened its separate `drive-account-2` mount with distinct real folder contents. Correct-folder acceptance is based on those displayed paths/entries, not merely an opener exit status.

### Large-account correction and durability

Live selection of the second account initially stalled GTK with 304 discovered folders. A native debugger sample caught the main thread in HarfBuzz/Pango layout measurement of the wrapping status label. Replaced that label with a read-only wrapped TextView in a scrollable viewport, preserving complete status and avoiding unchanged-buffer replacement.

After the source correction:

```sh
cargo check --locked --all-targets
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked \
  --test settings -- --nocapture
```

Both exited zero. The GTK target passed, with separate Wayland and X11 PASS records covering actual controls, cancellation/error recovery, activation, real mounted bytes, TUI consistency, reconnect and close/reopen preservation. Existing unused test-helper warnings remain.

Also launched the corrected binary against the retained live engine on both backends: selected the large second account, read its full status (587 discovery lines after continued enumeration), and operated its open-storage action without the earlier accessibility timeout. Both Standards and Spec correction reviews reported no actionable findings.

Read three existing pending fixture files through the primary real mount, closed settings using its actual close action, then verified the engine remained reachable, both accounts remained mounted, upload/conflict state was unchanged, and all three files retained exact bytes. No new save was needed for this check.

Closed acceptance-created file-manager windows, then `python scripts/dev_live.py run stop --timeout 20` stopped the owned engine successfully. `python scripts/dev_live.py prepare` succeeded afterward and published the corrected binary without restarting the engine. Retained accounts remain paused; private state, credentials, and pending contents are preserved.

Private screenshots and public-state snapshots remain under the retained session's `evidence/issue22-live/`; they are not committed because folder contents include account data. The user browser is left intact. Testing-mode OAuth is not production certification, and daemon-loss recovery remains untested. These limits do not substitute for the live observations above.
