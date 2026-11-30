# Ticket #10 verification

## Observable contract

Shared folders have a separate TUI section (`h`) and a synthetic `Shared with you/` mount directory. Entries retain account-scoped Drive identities and real parents, including inaccessible owner parents. Enumeration does not add folders to My Drive or download ordinary contents. The mount-root section name is reserved; colliding My Drive entries are held for explicit rename.

Owners and current capabilities appear for the selected TUI entry. Known read-only ordinary files remain readable and reject writes/creates; writable ordinary files use existing durable local saves and conditional uploads. Pin controls remain a later workflow. Missing visibility is ambiguous, not confirmed deletion: cached bytes and pending work survive. Concurrent remote/local edits retain the existing persistent conflict hold.

## Regression corrections

- Live Google changes requests with `includeItemsFromAllDrives=true` but no `supportsAllDrives=true` returned HTTP 403, reason `supportsTeamDrivesRequired`. The otherwise identical read-only request with support enabled returned HTTP 200. The adapter now sends both parameters.
- V3 listing carries owner/access metadata while V2 validator inspection does not. Downloaded write baselines now compare identity/content metadata, exact version and exact content revision without requiring presentation metadata equality. The mounted regression strips inspection access and disables subsequent inspections before saving.
- Connectivity-only discovery holds pause remote reconciliation, not durable local editing of cached files. The mounted regression induces failed discovery, saves and rereads exact local bytes, verifies unchanged remote bytes, then recovers and verifies uploaded contents. Explicit permission denials and conflict holds still reject writes.
- Actual PTY coverage includes nested shared navigation, per-account breadcrumbs, owners, read-only advice and selected entries at 10×80. Shortened advice fits that compact viewport. Account connection waits for public discovery to settle rather than sending controls during loading.

## Verification commands

```sh
cargo check --all-targets --locked
SYNCJETTY_TEST_FUSE=1 cargo test --locked --lib --test shared_folders --test discovery --test streamed --test uploads --test name_conflicts --test native_documents --test tui --test engine --test ipc --test authorization --test acceptance_runner -- --test-threads=1
```

The selected targets exercise changed provider requests, public engine state, real FUSE file operations, actual PTY controls, IPC and strict acceptance-evidence decoding. They are scoped checks, not the whole repository suite. Controlled adapters do not establish live Google sharing or revocation.

## Review boundaries

Standards and Spec were reviewed independently against the ticket, relevant ADRs and reviewer checklist. Both reviewers identified the baseline mismatch; Spec also identified overbroad offline local-write rejection. Both corrections received static follow-up with no outstanding findings. Execution evidence remains separate from that source review.

Credential publication/cancellation ordering is unchanged. Existing large-inventory IPC coverage remains applicable, but owner-rich shared inventories have not received a separate scale test. No new provider mutation protocol is introduced; conditional validators and commit routes are reused. Desktop browser consent is human-driven in Zen, not automated Chrome acceptance.

## Observed results

- Final scoped command: **94 Rust tests passed, 0 failed**, including the acceptance-runner wrapper. Real FUSE and both PTY scenarios ran with `SYNCJETTY_TEST_FUSE=1`; none of those scenarios was skipped. `cargo check --all-targets --locked` passed. The shared fixture emits an unused `Cloud::add` warning.
- Authorized read-only Google probes: minimal file listing, shared-folder listing and root metadata returned HTTP 200. The exact changes request returned HTTP 403 before `supportsAllDrives=true` and HTTP 200 with it. These probes establish request compatibility, not writable/read-only/revoked shared-fixture acceptance.
- Live shared fixtures remain pending second-account consent. No unrelated collaborator contents have been used for mutation or deletion.
