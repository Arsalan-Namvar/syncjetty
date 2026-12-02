# Ticket #19 verification

## Scope

Folder pin intent persists by account and stable entry identity, includes future ordinary-file descendants, and resumes after restart. Shortcut pins use only the originating account. Aggregate status distinguishes exact completed contents, incomplete discovery, and per-entry exceptions; native documents remain browser-only. Unpin removes only its own retention requirement, never cloud contents, and preserves overlapping explicit pins and pending uploads.

## Controlled acceptance

Commands executed after the final production-source changes:

```sh
cargo check --all-targets --locked
SYNCJETTY_REQUIRE_FUSE=1 SYNCJETTY_TEST_FUSE=1 cargo test --locked --test cache --test shortcuts --test tui -- --test-threads=1
```

Results: typechecking passed with existing unused fixture-helper warnings; cache **21 passed**, shortcuts **8 passed**, TUI **7 passed**, zero failures. Real FUSE mounts were enabled and required. These counts include subprocess helper entries that return outside their child environment.

Coverage includes offline queued intent and restart, interrupted downloads, exact binary mounted reads, new descendants announced incrementally (including newly discovered nested folders), deduplicated aggregate progress, overlapping file/folder/shortcut requirements, low-disk refusal and recovery, incompatible and duplicate names, native documents, inaccessible folders/targets, cycles, originating-account isolation, and read-only shared-folder/Shared Drive access. Cache cleanup and unpin tests check unchanged remote bytes and absence of provider mutations/deletes.

Actual PTY actions pin/retry/unpin folders and shortcuts, observe aggregate status, and read a pinned descendant through the offline mount. At **24 rows × 72 columns**, `P` opens the selected recursive pin in **PENDING WORK / OFFLINE PINS**; wrapped native-document reasons are visible, and `End` reaches inaccessible-folder/native-document reasons after twelve additional native descendants force scrolling. `PgUp`, `PgDn`, `Home`, and `End` use the existing pending-work navigation.

Affected caller checks also passed:

```sh
cargo test --locked --test acceptance_runner -- --test-threads=1
SYNCJETTY_TEST_FUSE=1 cargo test --locked --test streamed --test uploads -- --test-threads=1
SYNCJETTY_TEST_FUSE=1 cargo test --locked --test discovery --test ipc -- --test-threads=1
SYNCJETTY_TEST_FUSE=1 cargo test --locked --test conflicts -- --test-threads=1
SYNCJETTY_TEST_FUSE=1 cargo test --locked --test namespace --test namespace_mount -- --test-threads=1
```

Results: acceptance runner **1**, streamed **2**, uploads **26**, discovery **14**, IPC **1**, conflicts **28**, namespace **13**, namespace mount **6** passed. The acceptance runner exercises Python schema/evidence regressions, now accepting and preserving recursive pin progress. The 15,000-entry IPC/restart regression passed; it does not contain a large recursive pin payload.

Earlier runs found and corrected test discovery races, the evidence parser's rejection of the new progress field, and compact-terminal exception clipping. A parallel caller run timed out in the existing large-deletion test's five-second wait; the complete namespace and namespace-mount files passed when rerun without parallel load. A combined caller invocation exceeded its execution deadline and is not counted as a pass. No whole-suite run was performed; checks were scoped to pin behavior and affected callers.

## Review and limitations

Standards and Spec were independently reviewed against issue #19 and the accepted parent contract. No hard standards breach or additional Spec defect was identified. Standards identified unreadable compact-terminal recursive exceptions; the reviewer confirmed the scrollable details surface and actual narrow-PTY regression resolve it, with no blocking correctness issue in the correction.

Credential publication and provider mutation protocols are unchanged. Existing cancellation, discovery, permanent-deletion, conflict, and IPC coverage was reused where relevant. New descendant discovery is covered, but concurrent move/removal during a recursive walk and large recursive-pin IPC payloads remain specific coverage gaps, not claims of verified behavior.

No live Google, Workspace role/membership, production OAuth, graphical-window/tray, default-application/browser, or separate Wayland/X11 checks were run. Controlled provider, real mounted-filesystem, and actual PTY evidence does not establish those live results. No live storage was written or deleted.
