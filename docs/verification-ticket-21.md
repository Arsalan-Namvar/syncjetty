# Ticket #21 verification

## Scope

Filename search projects the shared engine's durable discovered metadata across connected accounts. It uses no provider requests or content indexing. Results preserve account/remote identities and show location, type, availability, permissions, pin intent, and per-account inventory limitations. Actual TUI actions use existing engine Open/Pin controls and the new Reveal control; reveal opens a containing mounted directory without fetching file contents. Native documents retain browser-access validation and do not offer ordinary-file pins.

## Commands and observed results

```sh
cargo check --all-targets --locked
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test search --test search_actions --test tui --test native_documents --test shortcuts --test streamed --test controls -- --test-threads=1
```

Both commands passed after the fixture correction. Search: 4 passed; mounted search actions: 1 passed; TUI: 9 passed; native documents: 2 passed; shortcuts: 8 passed; streamed filesystem: 2 passed; controls: 8 passed (34 total). No FUSE skip variable was set. Existing shared-fixture dead-code warnings remain; typechecking completed successfully. These are scoped tests of the changed behavior and its callers, not a whole-suite run.

An earlier run caught a new PTY fixture returning ordinary-file metadata for the root directory. The fixture was corrected to expose real folder identities, implement native-document validation, and distinguish confirmed removal from uncertain access. The exact search PTY case then passed independently:

```sh
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test tui cross_account_filename_search_on_real_terminal -- --exact --nocapture
```

After the final review corrections, typechecking and the affected search/surface targets were rerun:

```sh
cargo check --all-targets --locked
SYNCJETTY_REQUIRE_FUSE=1 cargo test --locked --test search --test search_actions --test shortcuts --test tui -- --test-threads=1
```

Typechecking passed; all 22 tests passed (4 search, 1 mounted action, 8 shortcut, 9 TUI). This final run includes shortcut-discovered target/descendant lookup, permission-revoked download explanations and successful retry, and long Unicode query navigation at 24×72.

## Observable acceptance

- Engine metadata acceptance finds cloud-only filenames case-insensitively across two accounts with identical IDs and names, without provider/download effects. Separate same-name remote identities remain separate and ambiguous filesystem paths remain held.
- Incremental rename removes the old search name; positively confirmed removal removes its identity across restart. Uncertain disappearance retains the known result with disabled actions and an access explanation. Partial discovery and failed metadata checks remain explicitly incomplete/unavailable.
- Native documents expose browser-only status and no ordinary-file pin action; read-only/shared ordinary files remain pinnable. Shared ancestor locations remain visible.
- Real FUSE/public-engine actions observe containing-directory reveal without downloads, folder open without content reads, exact ordinary-file bytes, cached offline open, uncached offline failure, native Docs/Sheets/Slides URLs, provider-denied browser access, unsupported-native rejection, account isolation, and mount-loss rejection. The desktop opener is an isolated external executable recording actual arguments, not a real desktop application.
- Actual Python PTY acceptance drives `/` query editing, selection, open/reveal, pin/unpin, offline queued pin intent under the originating account, native pin rejection/browser dispatch, read-only pin completion, rename/removal updates via daemon IPC, retained queries, no-result behavior, and unavailable metadata. It observes 52×200 and constrained 24×72 terminals; results retain account identity and remain navigable. Search and reveal do not create download observations; explicit open verifies exact mounted bytes.
- Existing controls, shortcut, native-document, streamed-filesystem, and TUI regressions passed, retaining durable saves/pending work, independent offline/pause behavior, permission holds, and account-local shortcut handling.

## Review and limitations

Standards and Spec were reviewed independently. Standards found fixed search headers could hide all results with long query/diagnostic text; fixed headers are now bounded and overflow scrolls, with actual long-Unicode PTY acceptance. Spec found missing shortcut-discovered metadata and invisible detailed download failures; search now includes portal-target identities/locations and failed/downloading content state, covered through public engine/FUSE and actual PTY outcomes. Both reviewers confirmed the corrections with no outstanding actionable findings. No authentication/publication, reconciliation/deletion protocol, persistence format, or IPC framing change is introduced. Search uses the existing snapshots and confirmed/uncertain discovery semantics rather than a second inventory. Large-inventory IPC and concurrent-pagination mechanisms are unchanged; their full existing acceptance targets were not rerun for this ticket.

No live Google OAuth/HTTP tests, production Secret Service tests, Workspace membership/role changes, actual default application/browser desktop launches, graphical/tray checks, or separate Wayland/X11 checks were run. No live writes/deletes were authorized or performed. Controlled-provider and PTY evidence does not establish those live results or complete the parent release contract.
