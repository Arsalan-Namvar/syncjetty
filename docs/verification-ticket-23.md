# Ticket #23 verification

## Scope

Graphical settings uses the shared engine commands and durable account snapshots for cache budgets, file/folder/shortcut-target pinning, Pause/Resume, Work offline, and Sync now. A bounded metadata browser exposes My Drive, Shared with you, Shared Drives, folder navigation, remote pagination and local inventory pages. Pin status distinguishes persisted intent, actual downloaded bytes, completed availability, inherited protection and traversal exceptions. Exception pages retain access to every recorded exception without materializing an unbounded accessibility tree. Unsaved cache-budget edits survive periodic refresh and external setting changes until saved; unchanged inventory rows retain selection.

The account summary separates evictable, protected and currently reclaimable usage, pending uploads, authentication/check failures and last successful checks. Offline state does not imply remote completion. Controls do not add a second synchronization policy: the engine owns admission, pin traversal, durable publication and eviction. Cache cleanup and unpinning remain retention operations, not remote deletion commands.

## Verification status

**Passed on Wayland and X11.** The orchestrator's final `cargo check --locked --test settings` passed after the production corrections. The final opt-in desktop command below passed **1/1 in 177.72 seconds**, running both backends with real GTK/AT-SPI, PTY TUI, public IPC, persistence and mounted exact-byte checks. Both backend-specific PNGs were captured and visually inspected: offline exceptions, selected item, retention controls and bounded lists were readable without overlapping controls. The captured section intentionally scrolls the account controls above the viewport.

## Scoped commands

Run serially from the ticket worktree, reusing the shared target directory:

```sh
export CARGO_TARGET_DIR=/home/arsalan/Projects/syncjetty/target
cargo check --locked --test settings
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_REQUIRE_FUSE=1 \
  SYNCJETTY_SETTINGS_SCREENSHOTS=/tmp/syncjetty-ticket-23-evidence \
  cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture
```

The desktop target runs once for each available `WAYLAND_DISPLAY` and `DISPLAY`, prints separate backend results, and fails rather than silently accepting missing accessibility/FUSE prerequisites after explicit opt-in. Full acceptance here requires both backends. It launches only fixture-owned daemons, GTK windows and real PTYs, under temporary account/state/runtime paths. Only external Drive, credential storage, available disk-space accounting and the existing folder-opener recorder are controlled; IPC, persistence, GTK/AT-SPI, TUI and FUSE reads/writes are real. No live credentials or provider writes/deletes are used.

For existing shared-engine caller regressions, select the relevant tests rather than running the full suite:

```sh
cargo test --locked --test controls -- --list
cargo test --locked --test cache -- --list
cargo test --locked --test tui -- --list
```

Use the listed names to run the focused budget/pin/network-policy cases after the desktop run. The GTK adapter is the only changed production source; no exported engine contract or provider mutation protocol changed.

## Observed outcome coverage

The extended `tests/settings.rs` / `tests/support/settings.py` acceptance drives actual accessible controls and asserts:

- Existing cancellation, sign-in failure recovery, four identities/fifth-account refusal, selected account, activation acknowledgement, populated-mount rejection and mount-location reapproval remain usable.
- A new account displays the 10 GiB budget; per-account changes persist, the actual TUI observes/edits GTK settings, external applied-budget changes do not replace an unsaved GTK edit, and another identity retains its own budget and empty pin set.
- A 2,000-entry controlled inventory supports real GTK pagination and further cache editing without rendering all entries as widgets or losing the active edit.
- Pausing holds a new pin download while an explicit Sync now metadata check and an actual uncached mounted-file read still succeed; the account remains paused afterward.
- Folder pins expose future-descendant intent, progress and exact completed ordinary-file bytes, including read-only content. A subsequent controlled remote descendant appears and downloads automatically without another pin action.
- Shortcut pinning resolves/downloads only through the originating identity, retains exact target bytes, and never switches to another connected account.
- Recursive pin exceptions identify native browser documents, denied downloads and traversal cycles without claiming complete offline availability or exporting native documents. Native item pin controls are visibly unavailable.
- Zero externally reported free space blocks download admission and records a visible pin/download error. Actual Retry after space recovery completes. A held partial download shows real `5/total` progress while other GTK controls remain usable.
- A retry while background work is paused acknowledges the engine control without pretending the previous download error is cleared or bytes are available. The GTK acceptance waits for that actual acknowledgement before Resume, then requires completed availability; queued AT-SPI activation alone is not treated as completion.
- Every graphical engine-command activation waits for its own numbered daemon-response acknowledgement before the harness selects another item or issues another control. Persisted state from an independent IPC reader, AT-SPI submission and native toggle appearance are not substituted for GTK having consumed that response. After external TUI mode changes, GTK must display the resulting modes before its toggles are inspected.
- GTK file pins are observed, removed and recreated by the real TUI; TUI Pause/Work offline changes are reflected in GTK.
- Work offline disables Sync now with an explicit reason. After pre-existing requests settle, exact mounted ordinary/folder/shortcut bytes remain readable, uncached evicted opens fail, and no new controlled provider call occurs.
- Unpinning and repinning cached folders and shortcuts work offline without provider calls. Cache cleanup preserves protected bytes and never invokes the controlled provider mutation method.
- A low-space mounted write is not acknowledged and does not replace existing pinned bytes. An acknowledged binary save remains durable pending work, its controlled upload failure is visible, and cleanup cannot discard it.
- Closing/reopening GTK leaves the daemon, mounts, settings, pins and exact saved bytes intact. A daemon restart retains budgets, distinct account modes, completed pins, recursive exceptions and exact pending/offline bytes.
- More than 20 permission-blocked mounted-file deletions remain inspectable through bounded Pending operations pages, including entries removed from current listings.
- Confirmed scope removal leaves ordinary-file, folder and shortcut-target intent accessible in Retained offline pins; direct unpin works offline without current listing metadata. Pending local saves remain protected independently.
- Navigating My Drive while already at its root clears native and logical selection together, allowing the same row to be selected and pinned again.

## Screenshot and visual inspection

Screenshot capture is opt-in through `SYNCJETTY_SETTINGS_SCREENSHOTS`. At the offline exception-panel state the helper activates the real Show offline availability navigation control, waits for its completed navigation acknowledgement, and requests a snapshot from the fixture GTK child. Navigation uses the existing widget's allocated bounds and scroll adjustment, without accessibility Component scrolling or timers. A test-only GLib callback renders the existing window's `WidgetPaintable` through its native renderer to PNG. It reads a single PNG basename from a fixed request file in a private fixture subdirectory and never captures screen/desktop pixels, uses compositor geometry, changes application policy, or creates synthetic controls. Requested capture fails if the actual window cannot be rendered; child diagnostics and private fixture evidence are retained on acceptance failure.

Expected artifacts are `ticket-23-wayland-offline-pins.png` and `ticket-23-x11-offline-pins.png` in the requested directory. Inspect both for readable actual GTK controls, correct selected account, visible offline exceptions/progress, and absence of overlapping/truncated controls. Capture itself is not proof of visual correctness; record the actual inspection separately. Widget-only screenshots contain controlled fixture identities and contents, never pixels from unrelated desktop windows.

## Remaining evidence boundaries

Controlled adapters establish local desktop behavior, not Google availability, real OAuth expiry, actual device exhaustion, or provider-side conditional mutation guarantees. The acceptance does not authorize or perform live writes/deletes. Existing permanent ordinary-file deletion, remote-folder deletion holds, uncertain-disappearance/access/root holds and explicit conflict-resolution protocols are unchanged. Screenshot rendering used each backend's native GTK renderer; screenshots contain only fixture widgets. These are explicit evidence boundaries.
