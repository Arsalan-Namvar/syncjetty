# Ticket #24 verification

## Scope

The GTK settings window exposes persistent content conflicts, deletion-versus-edit decisions, namespace conflicts, naming blocks, and permission-blocked pending work using the existing engine controls. Every decision identifies its account and item and opens a separate confirmation showing the reviewed state. Refreshing state never applies a choice. Failed submissions clear the confirmation without retrying; refreshed engine state remains visible. Typed remote names and inspection destinations survive ordinary snapshot refreshes.

Content conflicts offer Keep local, Keep Drive, and Keep both. Deletion-versus-edit conflicts offer permanent Delete both and Keep edited on both. Saved resolution journals explain the requested choice, preserved copies, completed phases, and remaining work across failures and restart. Closing settings does not stop the daemon or cancel engine-owned resolution work.

Naming blocks expose explicit remote rename, folder refresh, permission review, and a separate inspection-copy download where permitted. Rename and inspection requests carry the reviewed entry rather than silently accepting a newer discovery result. An inspection copy is not a mounted-name substitute, upload, or permission repair. Permission holds explain that reconnection repairs authorization, not item permissions, and do not offer Trash or access removal as substitutes. Unsupported remote folder deletion remains held.

Keep both retains the original local name for the original item and uses a dated, collision-safe Drive-conflict suffix for the preserved Drive version, including when Drive renamed the original before resolution.

## Verification status

**Passed combined controlled acceptance.** After integrating the other ticket branches, `cargo check --locked --all-targets` passed with test-helper dead-code warnings. The opt-in desktop command below passed **1/1 in 264.20 seconds**, with separate successful general-settings and conflict/naming outcomes on **both Wayland and X11**. Actual GTK/AT-SPI, PTY TUI, public IPC, persistent state and mounted exact-byte assertions were exercised. Serial engine checks passed all 28 `conflicts` tests and all 7 `shortcut_deletion_conflicts` tests; scoped authorization, cache, controls, lifecycle, naming and shortcut checks passed another 52 tests. No live-provider acceptance or new live-provider fixture was performed for this ticket.

The Rust desktop fixture controls only provider/credential adapters. Its Python driver operates actual GTK accessibility controls, real IPC, persistent state, and mounted FUSE files on both Wayland and X11. It does not use live Google credentials or modify retained live-provider sessions.

Desktop corrections use actual GTK response completion and current rendered review state, rather than assuming independent IPC publication means the UI callback completed. Naming inputs expose item-specific accessible descriptions independently of mnemonic captions. The permanent Show conflicts and naming control scrolls the actual confirmation/pending section using native widget bounds and scroll adjustment. Fixture screenshot requests publish atomically; unsupported AT-SPI component scrolling is not used.

Combined acceptance waits for numbered GTK acknowledgements for permission review and folder refresh. Before offline restart assertions it pauses automatic checks, finishes explicit discovery and then switches offline, so interrupted discovery is not mistaken for complete offline enumeration. It resumes background work before expecting permission-blocked pending deletions: Sync now while paused checks metadata but does not drain mutations.

An initial parallel conflict run failed two unmount assertions. The subsequent serial conflict/deletion run passed. Unmount failures now retain the actual `fusermount3` diagnostic in public state; no retry or weakened shutdown assertion was introduced. The parallel shutdown flake is not evidence that the final desktop conflict flow passed.

## Scoped commands

Run from the ticket worktree:

```sh
cargo check --locked --all-targets
SYNCJETTY_TEST_DESKTOP=1 SYNCJETTY_REQUIRE_FUSE=1 \
  SYNCJETTY_TEST_SCREENSHOTS=/tmp/syncjetty-ticket24-screenshots \
  cargo test --locked --test settings graphical_settings_on_real_desktop -- --exact --nocapture
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test name_conflicts -- --nocapture
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test cache -- --nocapture
```

Related existing control regressions can be run separately when assessing the changed engine callers:

```sh
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test conflicts --test shortcut_deletion_conflicts -- --nocapture --test-threads=1
```

No skip setting should be used for FUSE or the explicitly opted-in desktop checks. Desktop acceptance requires the existing GTK/AT-SPI prerequisites, native Wayland and X11 availability, and FUSE access. Missing prerequisites are not successful acceptance.

## Observed desktop outcome coverage

- Actual GTK Keep local and Keep Drive choices compare mounted and controlled-remote bytes; a second account with the same item identity retains its own bytes and metadata.
- Keep both encounters an existing dated sibling and a renamed original. The original retains the local name and bytes; exactly one collision-safe Drive copy survives a failed later phase and daemon restart.
- An intervening Drive edit rejects a previously reviewed conflict choice without overwriting either side and requires a fresh explicit review. An attempted mounted local replacement during a pending conflict is explicitly rejected with `EBUSY`; reviewed state and both versions remain unchanged, and the original local version remains selectable through GTK. Existing public-engine mounted-write coverage checks the latest acknowledged pre-hold save and writes racing resolution, including already-open descriptors.
- Both directions of deletion versus edit exercise the applicable choices and inspect surviving or removed mounted/provider contents.
- Permission denial retains pending local bytes and presents the hold; external permission restoration followed by explicit synchronization can complete the work without implying the GUI changed permissions.
- Duplicate and Linux-invalid remote names remain held. Conditional remote rename rejects collisions and invalidated reviewed metadata; entered names survive refresh. A permitted inspection copy remains reachable even where rename is denied, and a stale inspection request creates no destination file.
- A real PTY TUI resolution becomes visible in the already-open GTK panel through persistent engine state.
- Unrelated eligible uploads continue while another item remains conflicted.
- Closing GTK during a held provider resolution leaves engine-owned intent running; release completes the resolution. A separate unresolved conflict survives complete daemon and GTK restart.
- Approved public-engine regressions cover reviewed naming-state rejection and Keep both naming/content outcomes without relying on widget wiring or source-text assertions.

## Visually inspected actual-window captures

With the screenshot environment variable above, the fixture captures only its own settings window while a conflict confirmation is open:

- `/tmp/syncjetty-ticket24-screenshots/wayland-conflict-panel.png`
- `/tmp/syncjetty-ticket24-screenshots/x11-conflict-panel.png`

The test-only window child snapshots its existing allocated GTK window child into a native renderer texture and saves PNG inside the isolated fixture. It never captures the desktop or a screen region. Python atomically publishes the capture request and copies the completed PNG to the evidence directory. On failure the Rust wrapper retains fixture logs/state. Final integration captures are under `/tmp/sj-final-settings-screenshots`; the inspected Wayland PNG has corrupted label rendering even with `GSK_RENDERER=cairo`. These PNGs do not establish readable visual layout; the successful GTK accessibility and mounted-byte assertions remain the behavioral evidence.

## Remaining evidence gaps

Static checking, scoped engine regressions and corrected actual GTK conflict/naming acceptance passed as recorded above. Final PNG capture corruption limits visual evidence. Controlled-provider acceptance cannot establish Google Drive's live conditional-write enforcement, live permission behavior, or production OAuth readiness. No new live fixture was authorized or created. Review should reuse the repository's existing provider-contract evidence while keeping those limits distinct from the completed controlled desktop checks.
