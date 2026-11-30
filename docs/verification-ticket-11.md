# Ticket #11: Workspace Shared Drives verification

## Implemented surface

The TUI's `g` control discovers Shared Drives separately from My Drive. The mount adds a collision-free synthetic Shared Drives directory; existing My Drive names are preserved. Drive directories retain their remote IDs, represent unsafe names safely, and disambiguate identical display names. Ordinary files use existing durable local-save, download, upload and conflict behavior under inspected capabilities.

Membership discovery is paginated independently of file inventories. Each folder retains its drive-scoped cursor and cursor scope across restart. Moving a folder between scopes starts a new baseline; retained identities absent from the replacement inventory are inspected or held as uncertain, never deleted from absence. Drive-level change events are decoded separately from file events. Membership loss, inaccessible roots, incomplete discovery and ambiguous removals preserve last-known data and accepted pending work. Confirmed nonconflicting deletions retain the existing permanent automatic policy.

## Observed isolated checks

These commands used controlled Google/credential adapters, not real Google authorization. `/dev/fuse` and `fusermount3` were available; mounted cases were not skipped.

- `cargo check --all-targets --locked`: passed after integration corrections. Shared fixture reuse produces dead-code warnings in `tests/support/discovery.rs`.
- `SYNCJETTY_TEST_FUSE=1 cargo test --locked --lib --test shared_drives --test discovery --test streamed --test uploads --test tui --test engine --test acceptance_runner --test native_documents --test name_conflicts --test ipc -- --nocapture`: the final joined invocation passed 46 provider tests, the acceptance wrapper (65 Python tests), 14 discovery tests, three engine tests and the large-inventory IPC regression, then stopped on an obsolete mounted-root assertion in `name_conflicts`. Earlier evidence exposed and corrected a background-pagination ownership regression and public evidence-schema mismatch.
- `SYNCJETTY_TEST_FUSE=1 cargo test --locked --test shared_drives --test streamed --test uploads --test tui --test native_documents --test name_conflicts -- --nocapture`: after updating `name_conflicts`, this passed its three tests and exposed the equivalent obsolete root assertion in `native_documents`.
- `SYNCJETTY_TEST_FUSE=1 cargo test --locked --test shared_drives --test streamed --test uploads --test tui --test native_documents -- --nocapture`: after the final assertion correction, passed: seven Shared Drive tests, two streamed tests, 21 upload tests, two PTY TUI tests, and two native-document tests. No code changes followed this command.

Shared Drive checks observe exact mounted contents, remote fixture bytes, durable pending state after restart, actual permission-denied opens/creates, retained saves after capability loss, explicit conflicts, membership loss/recovery, independent cursors, cross-drive moves, incomplete inventory holds, same-page root-loss/deletion ordering, collision-safe mount access and unsafe/overlong drive names. The new actual PTY case navigates `g`, Enter and Backspace and checks identity, errors, retained timestamps, selected entries and compact rendering. Existing caller regressions cover account isolation, acknowledged-save process death, native-document opening and remote name holds.

The full repository suite was not run; checks were scoped to changed behavior and its callers.

## Review

Standards and Spec were reviewed independently. Corrections addressed synthetic default-application paths, inventory errors erased by membership refresh, cross-scope cursor reuse and uncertain replacement inventories, drive-level provider events, root-name collisions and unsafe synthetic drive names. The existing cancellation/credential publication and conditional-write protocols remain unchanged; their acceptance regressions were reused. Large-inventory IPC was rerun successfully. These are controlled observations, not Workspace/provider contract proof.

CI follow-up: the hosted PTY onboarding check exposed background discovery starting an undiscovered My Drive child while the root still required manual pagination. Background initial enumeration is now limited to Shared Drive scopes; My Drive folders must already have a verified inventory before background refresh. This preserves explicit initial browsing and keeps background work from taking the account-wide discovery slot during first-page navigation.

## Required live prerequisite — not verified

No authorized Workspace Shared Drive fixture or disposable-storage write/delete authorization was supplied. The designated Gmail test-account identity alone does not establish Workspace membership. No live Google, organization-policy, role-transition, membership-removal, Secret Service or real desktop Shared Drive acceptance was performed. Controlled HTTP responses do not prove actual Shared Drive payloads or conditional-write enforcement.

The user explicitly accepted deferring live Workspace acceptance and requested ready-for-review status. This is a review-status waiver, not a live test pass or merge authorization. Personal accounts alone are available; no Workspace fixture operations were authorized. Live role/membership behavior remains unverified.

To complete live verification, obtain an explicitly authorized work/school Workspace account, Shared Drive ID, disposable fixture scope and allowed role/membership changes. Follow `docs/publisher-oauth.md`'s durable local workflow and permission gates. Verify reader/contributor/manager capabilities as actually reported by Drive, file reads/creates/edits, remote changes, pending work during permission loss, membership restoration and restart through the real TUI/mount. Live deletes require explicit disposable-storage authorization. Record exact actions and observations; do not infer a pass from fixture availability or consent alone.
