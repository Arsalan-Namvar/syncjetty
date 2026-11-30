# Ticket #8 verification

## Checks

Executed after the final production edit:

```sh
cargo check --all-targets --locked
env -u SYNCJETTY_SKIP_FUSE SYNCJETTY_TEST_FUSE=1 cargo test --locked --lib --test conflicts --test tui --test name_conflicts --test uploads --test discovery --test acceptance_runner -- --nocapture
```

Typechecking passed. All 98 Rust test entrypoints passed: library/provider 36, conflicts 22, discovery 14, names 3, TUI 1, uploads 21, acceptance runner 1. The acceptance runner also ran its Python process-interface regressions. No tests were filtered out. These are targeted affected-code/caller checks, not a full-suite result.

An earlier check invocation supplied `google::tests` as a global filter and executed zero tests; it is not counted. The unfiltered command above supersedes it. The first cold compilation reached its command deadline after completing typechecking; later checks completed. An initial TUI failure exposed its deliberate download-outage fixture repeating after restart; the corrected fixture passed the final run.

## Observed controlled-adapter outcomes

Real FUSE mounts and exact local/provider bytes proved all three choices, account isolation, latest acknowledged pre-conflict saves, pending holds across restart, unrelated uploads, dated-name collisions including unuploaded local names, reviewed remote renames and in-scope moves, stale content/name/identity rejection, permission/access loss, and repeated conflicts. Ambiguous provider completion and process death after download, copy creation, and original replacement retained recoverable work. Editing a discovered partial-resolution copy did not lose the newer acknowledged save. A gated conflict transfer did not block unrelated uploads in either account. Pre-conflict writable descriptors could not acknowledge saves into replaced/orphaned inodes.

Actual PTY keyboard actions exercised `C`, selection/review, `l`/`d`/`b`, separate `y` confirmation, and Escape cancellation. The existing TUI test checked a 10×80 terminal's disabled confirmation, stale-token refresh after a newer Drive edit, and exact keep-local results after restart. The conflict PTY checked keep-Drive and keep-both through the real mounted filesystem. These checks use isolated controlled Drive adapters, not live Google or default desktop applications.

## Review

Standards and Spec were reviewed independently against the initial clean `HEAD` and issue #8/parent #1. Four Spec findings were corrected: protecting newer local edits to resolution copies; allowing verified in-scope moves; replacing the global resolution upload gate with identity-scoped serialization; and refreshing rejected reviews, including production stale-rename error classification. Follow-up source review marked all four resolved. Standards reported no additional blocking findings.

## Limits

- No live Google mutations, publisher OAuth, Secret Service, default-application, Wayland, or X11 acceptance was run. Existing account-specific v2 conditional-write observations in `research/drive-conditional-writes.md` are historical evidence, not a new provider guarantee.
- Pending conflicts intentionally reject writes with `EBUSY`; accepted local edits after review cannot be generated through that public filesystem policy. Tests cover latest acknowledged pre-hold bytes, rejected writes, and old-descriptor safety instead.
- Long Unicode conflict identities and conflict-heavy IPC transport limits have no new dedicated surface evidence. Existing general browsing/transport checks are not claimed as proof of these new cases.
- Drive permits duplicate sibling names and has no atomic unique-name create. Complete sibling checks avoid known collisions; a concurrent competing creation leaves an explicit hold rather than overwriting an existing identity.
- Protected journal sources remain on disk after successful resolution. Cache-budget enforcement remains unsupported; no claim of automatic space reclamation is made.
