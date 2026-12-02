# Ticket #18 verification

## Scope

Ordinary-file pin intent is durable and account-scoped. The public engine controls and TUI expose queued, downloading (actual destination-file bytes), available offline, and explained error states. Availability derives from complete published content or an acknowledged local save, not intent or partial contents. Unpin changes cache retention only; pending uploads and conflicts remain protected. Google-native documents are browser-only. Direct recursive folder pinning remains a separate slice.

## Automated acceptance

The checks use isolated controlled Drive adapters, the production engine/IPC/TUI, real PTYs, and real FUSE mounts. No Google credentials or live provider writes/deletes are used.

Commands run during implementation:

```sh
cargo check --all-targets
SYNCJETTY_REQUIRE_FUSE=1 cargo test --test cache -- --test-threads=1
cargo test --test tui -- --test-threads=1
cargo test --test acceptance_runner
```

The first successful scoped run passed typechecking, all 12 cache tests, all 7 TUI tests, and the acceptance-runner test. Existing unused fixture-helper warnings remained. Subsequent coverage additions require the final commands/results recorded below.

Earlier runs exposed two corrected defects: an explicit uncached offline read incorrectly changed an unattempted queued pin to an error after restart; the gated test provider returned before its Tokio append was flushed, breaking inspection-copy completeness. Neither failure is counted as a pass.

Acceptance exercises byte progress before availability, exact binary offline reads, restart persistence, acknowledged offline edits, dirty unpin and later upload, account isolation with identical IDs, read-only content, low-space and download/permission failures, clean and dirty cache pressure, and absence of remote namespace changes/deletion. The interruption scenario kills an isolated child process during a partial pin transfer, restarts with persisted credentials, rejects partial offline reads, and retries to exact bytes. Actual TUI acceptance covers pin/unpin/retry, all states and summary counts, unsupported native documents/folders, shortcut controls, and a 24×72 viewport with a long Unicode name/error.

Additional regressions cover discovering changed remote contents while the earlier transfer is blocked (no stale availability or stale offline read), and unpinning during a transfer with a one-byte budget (completed unpinned bytes are reclaimed without cloud effects).

Final source checks passed after the last source change:

```sh
cargo check --all-targets --locked
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test cache -- --test-threads=1
cargo test --locked --test tui --test conflicts -- --test-threads=1
```

Results: typechecking passed with existing unused test-helper warnings; all 17 cache tests, 7 TUI tests, and 28 conflict tests passed. FUSE was available and required for cache acceptance. These counts include subprocess helper entries that intentionally return outside their child environment.

Affected callers also passed after the final source change:

```sh
cargo test --locked --test streamed --test uploads --test shortcuts --test namespace_mount --test namespace --test discovery --test ipc --test acceptance_runner -- --test-threads=1
```

Results: 69 tests passed across these eight files (including the Python acceptance-runner regressions and 15,000-entry IPC/restart test). No full suite was run; verification was scoped to the changed behavior and affected callers.

## Review and limitations

Standards and Spec are reviewed independently against issue #18 and the accepted parent contract. The checklist's authorization cancellation and large-inventory transport mechanisms are unchanged. Existing inventory/discovery and transport regressions remain applicable to those mechanisms; the 15,000-entry transport fixture does not include pins. No mutation protocol was changed, so new conditional-write validation is not applicable.

The Spec review found that retained upload records suppressed per-file pin status in the TUI. Corrected: pin state/actions now accompany upload/conflict status. Actual PTY acceptance performs a mounted offline edit, sees pin availability plus pending upload, reconnects, and sees pin availability plus uploaded confirmation with exact provider bytes. Added heading actions also initially split `C conflicts` across rows at 160 columns; action-group wrapping corrected this without dropping warnings. Final TUI and conflict file runs passed (7 and 28 tests respectively). Standards reported no blocking findings; focused Spec re-review confirmed its finding resolved.

No live Google, Workspace role/membership, production OAuth, browser/default-application, graphical-window/tray, or separate Wayland/X11 desktop checks were run for this ticket. Controlled provider, mounted-filesystem, and PTY evidence does not establish those live results.
