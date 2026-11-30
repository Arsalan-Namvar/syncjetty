# Ticket #5 verification

## Observable contract

Completed directory discovery resumes persistent Drive changes cursors. Initial enumeration checkpoints its baseline before listing, then replays changes before reporting completion. Interrupted replay and uncertain observations retain a retry baseline across restarts. Ordinary checks do not restart full-tree enumeration.

Content checksums distinguish unchanged bytes from metadata-only renames/moves. Pending local contents survive remote edits and confirmed deletion as persistent pending conflicts. Missing roots, access failures, incomplete inventory and ambiguous removal events retain data and pause affected uploads. Unrelated safe namespaces and uploads remain available. Confirmed nonconflicting trash removes streamed entries and recorded cached revisions permanently; it does not create a recovery copy or ask for batch approval.

The actual TUI displays discovery state, last successful check and retained-data pause reasons, including a compact viewport. Failed/incomplete checks do not advance freshness. A 404 alone remains ambiguous, even following a previous trash observation.

## Evidence boundaries

The authorized live probe uses the retained isolated `syncjetty@gmail.com` session and creates only a disposable `Syncjetty-issue-5-*` subtree. It independently changes Drive through its API, observes exact contents and names through the real mount, checks the persisted changes cursors and cached-entry removal, and permanently deletes only that authorized subtree. Private snapshots and result records remain outside Git under the retained session's `evidence/` directory. OAuth values and account inventory are not published.

Controlled-adapter tests cover access loss, incomplete inventory, missing roots, current-state replay, restart recovery, and conflicting local edits. Those scenarios are not claims of live permission revocation or real-provider conflict testing for this ticket. The actual TUI is exercised through PTY tests, including compact discovery state and pause reasons; no new live browser-consent or Wayland/X11 interaction is certified. Shared Drives, shared-with-you storage, and conflict resolution remain outside this slice.

## Regression evidence

The mounted relocation check exposed an obsolete-path alias after reading the new path. An initial location-aware-inode correction made old paths disappear but failed `opened_before_rename.metadata()` with `ENOENT`: Linux did not supply a file handle to `getattr` for that `fstat`. That correction was rejected rather than weakening the open-file assertion. The regression retains an open reader across remote rename and move, checks old-path disappearance, and checks its metadata and exact contents.

## Verification commands

```sh
SYNCJETTY_TEST_FUSE=1 cargo test --locked --lib --test discovery --test engine --test uploads --test streamed --test name_conflicts --test native_documents --test tui --test ipc --test acceptance_runner -- --test-threads=1
```

This command exercises the changed provider adapter, public-engine discovery, actual FUSE consumers, actual TUI PTY, IPC, and acceptance-runner behavior. It does not run the entire repository suite.

The authorized live sequence is `python scripts/dev_live.py prepare`, `python scripts/dev_live.py run start --timeout 15`, then the throwaway independent-Drive probe. The probe retains a descriptor before rename/move, checks `os.fstat` and exact bytes afterward, and verifies both old names disappear. It checks confirmed trash and cached-entry cleanup, then removes only its disposable subtree. The owned daemon is stopped afterward; the isolated account metadata and private evidence are retained.

## Observed results

- Final scoped command: **84 tests passed, 0 failed**, exit status 0. The 14 discovery tests used actual FUSE mounts; the TUI test used the actual PTY surface. Existing upload-baseline maturation and durable-write consumer regressions also passed.
- Final authorized live probe: **passed**, including open-descriptor metadata and exact bytes after rename/move, old-path disappearance, confirmed trash, cached revision cleanup, and persisted cursors. Only the authorized disposable subtree was deleted. The owned daemon was stopped and the throwaway probe removed.
- **Standards:** no outstanding actionable findings after correcting nested-parent identity translation and replacing location-aware inodes. **Spec:** no outstanding actionable findings after scope-specific holds, freshness/cleanup corrections, and the stable-inode replacement. Review was source-based; passing runtime evidence above is separate.
- Remaining concurrency coverage gaps: notifier failure/retry, an in-flight lookup crossing invalidation, and ancestor-folder relocation were source-reviewed but not independently fault-injection tested. No whole-repository suite was run.
