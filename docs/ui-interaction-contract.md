# Graphical workspace interaction contract

Status: **approved design contract**, revised by [#117](https://github.com/Arsalan-Namvar/syncjetty/issues/117) to select [C: glass focus workspace](#approved-direction-c-glass-focus-workspace). The earlier Material study and revised-A approval below are historical composition evidence. Existing workflow, state, preference, accessibility, and safety requirements remain authoritative except for the explicit visual and copy revisions below. Approval does not authorize production implementation or rollout.

The [design brief](ui-design-brief.md), [glossary](../GLOSSARY.md), and ADRs [0002](adr/0002-permanent-automatic-deletions.md), [0003](adr/0003-streaming-only-desktop-product.md), [0004](adr/0004-durable-offline-streamed-filesystem.md), and [0005](adr/0005-hold-remote-folder-deletions.md) remain authoritative. This proposal changes no domain semantics.

## Concrete compositions

Disposable visual primary source: [`docs/prototypes/material-workspace.html` at immutable snapshot `d986645189`](https://github.com/Arsalan-Namvar/syncjetty/blob/d986645189d1e1acc96550a9f6467a52785da0ad/docs/prototypes/material-workspace.html), retained on branch `design/84-material-snapshot`, not merged into main. Download that single HTML file and open it directly, or in a checkout of the snapshot serve the repository with `python3 -m http.server 8840 --bind 127.0.0.1` and open `/docs/prototypes/material-workspace.html`. No dependency installation, Google credentials, engine connection, or desktop modification is required. All interactions are labeled simulations; no preference or operational state is persisted. The prototype is evidence for composition, not runtime safety or desktop integration. Only this approved contract belongs in main; never promote the throwaway source into the production frontend.

Three alternatives use the same route, sample data, and screen set:

| Variant | Structural choice | Review tradeoff |
| --- | --- | --- |
| `?variant=A` | Persistent account navigation at left; inventory/queue at left of contextual detail | Recommended: stable navigation and list context; less horizontal space for wide metadata |
| `?variant=B` | Full-width top navigation; Files as dense rows with detail below | More width for results; detail can move below the fold |
| `?variant=C` | Compact navigation; Files detail leads, compact inventory follows | Prioritizes the selected item; scanning and reading orders differ from A |

Use the bottom comparison bar to cycle layouts. Left/Right shortcuts apply outside controls, text entry, and modal dialogs only. The bar and scenario/desktop controls belong to the study, not the proposed shipped app. `?page=files`, `?page=pending`, `?page=activation`, `?page=disconnect`, and `?page=preferences` open compositions directly.

All variants stay within Material 3: neutral surface containers, 20px grouped cards, rounded filled/outlined buttons, selection indicators, readable text hierarchy, and no competing shadcn visual language. Desktop content uses 14px body text, 12px supporting text, 40px minimum interactive controls, 24–28px workspace padding, and restrained accent on controls, focus, and selection. These are reviewable design targets, not a selected widget toolkit.
### Historical review direction: revised A

The user explicitly selected **A** and approved the preference decisions. The interaction/accessibility contract was **not approved**: “it needs to be more intuative and sleek, more use of colors, and at the end better emphisis on sync status”. This is a revision request, not approval of the remaining gate.

Revised A retains the rail/split-pane structure, simplifies grouping with lighter container edges and tighter spacing, adds navigation symbols and a Pending work count, and puts a prominent **Not fully synced** status composition before account workspace content. Three directly actionable status groups distinguish uploads waiting (blue), conflicts (rose), and held operations (amber); offline availability uses green, with words and markers in every case. The large status title changes to Sync paused, Sync waiting · Work offline, or Sync needs attention as appropriate. Local-save versus cloud-completion and metadata-check distinctions remain explicit. Color is concentrated in status chips, type markers, and controls; page/container surfaces remain neutral Material rather than adopting an accent wash. Preferences and accessibility behavior remain independent of status color.

The status composition is the new review target. It is not a progress percentage or a claim that checking metadata completes uploads. Selecting a colored metric opens its corresponding pending-work detail without executing recovery. B/C remain historical comparison options; A is the selected direction.
Final approved simplification: retain the full sync summary on all-account health and account Overview; use a compact status strip on Files, Pending work, and Account settings. Remove repeated status paragraphs from health cards and put prototype diagnostics after task content. Preserve the selected Material layout, preference decisions, and safety contract. Color communicates state without making every surface colorful; concise identity, status, and a clear next action take priority over decoration.

### Approved direction: C, glass focus workspace

The user selected C, requested dark mode, and explicitly approved the following design after reviewing its production boundaries. This supersedes the earlier selected A composition, solid-neutral surface treatment, and repetitive explanatory-copy direction; it does not change domain semantics or weaken the remaining interaction contract.

Visual primary source: [glass prototype at immutable snapshot `c4bf75e7b7`](https://github.com/Arsalan-Namvar/syncjetty/tree/c4bf75e7b78639c67fc1172d5944f5af184ec091/graphical/src), retained on [`prototype/glassmorphism-workspace`](https://github.com/Arsalan-Namvar/syncjetty/tree/prototype/glassmorphism-workspace), outside main. Run `cd graphical && pnpm prototype:glass` from that snapshot and open `http://127.0.0.1:4317/?variant=C&theme=dark` or `theme=light`. The prototype establishes composition, not production coverage, accessibility compliance, or permission to ship its code. Its forest tint, tiny labels, diagnostics, and repeated explanations are not approved production requirements.

#### Composition and navigation

- Keep a compact account list beside persistent workspace content, the slogan “Less noise. More focus.”, and the aggregate pending-item count. The aggregate is uploads + conflicts + held operations across accounts; it is not sync progress or proof of cloud completion.
- Preserve All accounts, Connect Google, Overview, Files, Pending work, Account settings, and app-wide preferences. Offline storage belongs in Account settings, not an additional top-level destination. Preserve actual file/queue lists and selected-item details rather than replacing them with summary counts.
- Account Overview and compact task-view strips expose uploads, conflicts, held work, mount, authentication, pause, offline state, and actionable failures with concise labels and next actions. Inspection navigates to details without executing recovery. Zero pending items must not say “fully synced” or hide offline/reconnect problems.
- At narrow widths, stack account navigation above content and provide an explicit jump to selected details. Preserve the existing small-window, zoom, keyboard, and focus contract.

#### Natural task-focused copy

- Routine views show identity, concise status, useful numbers, and clearly named actions. Examples: “3 awaiting upload”, “1 conflict · Review”, and “Work offline”. Use accurate states instead of a generic green “Connected” badge that could imply cloud completion.
- Remove repeated instructional paragraphs, metadata-check disclaimers, engine details, account IDs, and prototype diagnostics from normal views. Make useful technical/support details available on demand in context. Account identity remains visible; hiding internal IDs does not remove identity checks or account isolation.
- No dedicated Help section, permanent help panel, mandatory tour, or tooltip on every control. Common actions must be understandable from their labels; explanations are contextual and requested by the user.
- Keep decision-critical consequences, actionable errors, and required acknowledgements visible where the user acts. In particular, permanent deletion, conflict-version replacement, activation, and disconnect with unuploaded work retain their specific consequences and explicit consent. General warnings do not repeat across routine screens.
- Later wording requirements in this contract describe facts the UI must communicate, not mandatory paragraphs to repeat verbatim. Communicate a limitation through accurate labels where possible; use contextual disclosure for background explanation, never for a hidden destructive consequence.

#### Light, dark, and accessibility

- Use neutral frosted gray in light mode and neutral charcoal glass in dark mode, not the prototype’s fixed forest background. Keep Material components and interaction conventions.
- Follow system appearance by default, with explicit Light and Dark overrides. Preserve independent system/manual accents and the existing fallback, persistence, and live-update requirements. Limit accent to controls, focus, selection, and restrained ambient glow; warning/error semantics do not inherit it.
- Readability wins over transparency and density. Adjust opacity and typography to meet the existing contrast, scalable-text, target-size, focus, constrained-window/zoom, and reduced-motion requirements. The prototype’s small type and translucent edges are not a production accessibility baseline.

This approval is a design specification only. No engine behavior, activation/recovery/conflict/disconnect safeguard, lifecycle rule, or toolkit decision changes. Production implementation is a separate task; do not merge throwaway variants or the comparison switcher into the shipped app.




## Stable sample identities

| Identity | Role |
| --- | --- |
| Northstar Studio · `maya@northstar.studio` | Selected work account; mounted, authenticated, running, online initially |
| Personal · `maya.chen@gmail.com` | Second account; authenticated, unmounted; a different `budget.xlsx` under Household |
| Northstar / My Drive / Campaign / `budget.xlsx` | Two surviving edited versions; local L7, 84 KiB, 10:42; Drive D9, 86 KiB, 10:44 |
| Northstar / My Drive / Campaign / `brief.docx` | Locally retained pending upload in both Files and Pending work |
| Northstar / My Drive / Campaign / `references.pdf` | Uncached ordinary file for online on-demand and offline-refusal review |
| Northstar / My Drive / Campaign / Assets | Folder pin: 7/10 downloaded, 2 queued, 1 failed; not fully available offline |
| Northstar / My Drive / Campaign / Roadmap | Google Docs, browser-only |
| Northstar / My Drive / Campaign / Partner assets | Shortcut with an inaccessible same-account target |
| Northstar / My Drive / Archive | Held remote folder deletion, never a successful deletion |

No duplicate filename authorizes crossing accounts. Every actionable detail, review, and confirmation retains account and path. The illustrative setup reuses Northstar to compare the same identity across screens; it is a separate pre-activation scenario, not permission to connect a duplicate active account.

## Navigation and flows

### Health and account workspace

Open to All accounts. Show up to four compact account summaries and Needs attention before routine health. Zero accounts gives a Connect Google call to action, not an empty technical form. Choosing an account enters Overview, Files, Pending work, or Account settings; All accounts remains a visible escape. App preferences are outside account navigation and remain app-wide.

Keep mounted/unmounted, authenticated/reconnect-required, running/paused, online/Work offline, metadata-check state/time, pending uploads, pending conflicts, and other held work separately named. A recent successful metadata check is not an upload-complete signal. Account summaries must not collapse these into one green dot.

Pause stops background work but permits explicit on-demand opens. Work offline prevents all account networking. Resume leaves Work offline unchanged. Sync now reports a request or a refusal, never blanket completion. Open drive and Show in folder resolve the actual mounted account; unmounted state is a visible refusal, not opening a backing directory. Mount, safe unmount, reconnect, low-space and transfer problems stay account-targeted. Reconnect verifies the same account identity.

### Files

Search discovered filename metadata, default Current account; All accounts is an explicit choice. All-account results retain account and full supported location even for identical names, and actions use the result identity, not merely the enclosing account workspace. Each account exposes only My Drive: its root and items whose real parent ancestry reaches that root, regardless of ownership or sharing permissions. Actual capabilities still govern operations. Workspace Shared Drives and the separate Shared with you section have no navigation, discovery, search, pin, mount, tray, notification or activation controls. Former synthetic names are ordinary My Drive folder names. Incomplete checks remain explicit; uncertainty and items leaving scope never authorize cloud deletion or discard acknowledged local work. Production rendering must preserve existing bounded/paged inventories rather than loading an entire drive.

Rows show name, type, location, offline state/progress, and exceptions. Selection changes detail, not the filesystem. Detail offers supported Pin/Unpin, Open (or Open in browser), and Show in folder; no general rename/move/delete suite. An online uncached ordinary-file open can fetch on demand; an offline uncached open refuses without creating an empty file. Google documents do not promise offline editing. Read-only ordinary contents can still be browsed, opened, and pinned. Folder pin intent covers future discovered ordinary-file descendants; native documents, inaccessible shortcuts, cycles, and partial downloads prevent a false complete-offline claim. Shortcut targets never borrow another account's credentials. Unpin and cache eviction never delete cloud entries or pending local contents.

Shortcuts cannot expand this boundary: every traversed target must be proven within the originating account's My Drive. Omit confirmed external shortcuts from inventories, mounts and search, including external shared and Shared Drive targets. Unresolved ancestry reports an incomplete scope check and withholds target access, not a confirmed external placement, permission denial or deletion. Apply this boundary to Open, Show in folder, native-document opening, downloads and recursive pins including future descendants; retain cycle detection and shortcut-only rename/move/delete semantics. No action may borrow another connected account's credentials. The inaccessible shortcut fixture above represents an in-scope target, not an external-access exception.

### Pending work and conflict confirmation

One queue includes uploads, conflicts, permission/naming recovery, and held operations. At wide widths the queue stays beside a persistent selected-item detail pane. Show account, path, requested operation, retained state, reason, available local/Drive metadata, and only supported actions. Inspection-copy export, retry, retained-pin recovery, naming and permission recovery remain reachable in context; do not replace them with a generic success toast.

For two surviving content versions, compare metadata side by side, with Keep local, Keep Drive, and Keep both and explicit replacement/preservation consequences. No content preview is invented. For deletion versus edit, offer Preserve the edited file on both sides or Permanently delete on both sides. Namespace and shortcut conflicts expose only engine-supported choices, never the ordinary-content menu by analogy. Keeping both uses engine-validated distinct names; shortcut resolution affects the shortcut, not its target.

Nothing is preselected. Choosing a radio explains consequences; Review confirmation opens a separate modal naming the account, item, reviewed versions, and exact consequence. Initial focus is Cancel. Confirm must revalidate local and Drive state through the engine. A changed local **or** remote revision clears the choice, dismisses any actionable confirmation, and displays Review expired; no automatic retry or silently renewed consent. Refresh shows current metadata and requires a fresh choice. Unsupported remote folder deletion stays held, including empty folders and after explicit conflict choice. Ordinary-file deletion remains permanent under the existing policy; no Trash substitution.

### Guided activation

1. Connect Google in the browser. Closing or cancelling never activates an account. Cancellation acknowledgement waits for any in-flight credential publication to settle; do not claim cancellation while its result remains unknown.
2. Review exact Google identity; mismatch during reconnect is an error, not account replacement.
3. Choose a dedicated empty mount and cache budget. Reject populated, unsafe, overlapping, and invalid locations without adopting contents. Explain protected storage outside the evictable budget.
4. Review account, mount, cache, all exposed storage, and permanent ordinary-file deletion in both directions. Explain no Trash, recovery area, or batch-size approval threshold, and the held remote-folder exception. Initial discovery is not bulk downloading, uploading, or deleting.
5. Require an unchecked explicit acknowledgement and activation confirmation. Revalidate through the engine. Failure retains review context without claiming mount or activation success.

### Disconnect, settings, and lifecycle

Disconnect is a separate account-identity and pending-work review. Require validated recovery export when retained work requires it; writable destinations must be outside streamed mounts. Export failure or insufficient space blocks final removal. Explain export as local recovery, **not uploaded to Drive**. A separate confirmation requests safe unmount and removal of this account only. Cancellation leaves it connected; busy unmount or validation failure refuses removal visibly, with no forced/lazy unmount or discarded local work.

Account settings hold mount, reconnect, cache budget/protected storage, clean-cache review, and reviewed disconnect. Evictable, protected, reclaimable, and retained-in-use contents remain distinct; cache cleanup preserves pins, pending uploads, conflicts, and cloud entries. App preferences hold appearance, accent, and login startup. Closing the window keeps the engine running; explicit Quit uses safe shutdown and displays busy-drive refusal. Notifications navigate to an account/item, never execute a recovery choice. Tray wording uses the same Pause, Resume, Work offline, and Pending work vocabulary.

## State contract

The study's Scenario selector makes these compositions inspectable; it is not proposed application UI. Content from a previous successful fetch stays visible while checking, marked with its last-check time. Unknown metadata is labeled unavailable, never invented as zero or “now.”

| State | Visible wording and permitted behavior |
| --- | --- |
| Empty | All accounts: “No accounts connected.” Files: “No matching discovered filenames”; retain discovery qualification. Queue: “No pending work,” not a guarantee of future cloud state. No selected-item action on an empty list. |
| Loading | “Checking metadata…” / “Loading metadata…” with accessible status; distinguish initial loading from refreshing cached results. Do not flash an empty-success state. |
| Offline | “Work offline is on”; show saved metadata and its age. Cached ordinary files can open, uncached files cannot. Pending upload: “Saved locally. Waiting for upload — not yet cloud-complete.” Resume does not go online. |
| Partial discovery | Name completed and incomplete scopes, e.g. My Drive checked, Shared Drives checking. Search results are explicitly incomplete, not proof of absence. Uncertain disappearance never authorizes deletion. |
| Error | Show affected account/scope/item, retained state, reason, and available next action: reconnect, fix permissions, free disk, retry, mount. Other accounts/scopes remain usable. Failures do not erase pending work or overwrite discovery status with complete. |
| Stale review | “Review expired: local or Drive state changed.” Clear selection, block confirm, and require refresh plus new review. A failed resolution retains pending work and reports failure, not completion. |
| Folder deletion hold | “Remote folder deletion is unsupported; unseen children cannot be safely guarded.” Remote folder remains. No retry/confirmation bypass. |
| Preference save failure | “Could not save preferences. Preview is temporary; previous saved preferences remain.” Retry or revert; never claim persisted success. |

## Proposed appearance and preference decisions

Appearance and accent are independent enums. Proposed initial preferences: Follow system for each. Login startup is a separate explicit choice, not silently enabled by activation.

| Named accent | Light control/focus | Dark control/focus |
| --- | --- | --- |
| Indigo (application fallback) | `#4F46A5` | `#C6BFFF` |
| Blue | `#185B9D` | `#A0CAFF` |
| Teal | `#006B60` | `#82D5C6` |
| Green | `#38683D` | `#A0D4A0` |
| Rose | `#984167` | `#FFB0D1` |
| Amber | `#7C5700` | `#F4C459` |

Manual UI: six named radio swatches, with visible names and selected indicator; no arbitrary color picker. Names persist while light/dark selects the corresponding accessible tone. Primary text on these tones is white in light mode, `#171719` in dark mode. Selection surfaces stay restrained, with an accent edge and text marker, not color alone. Warning/error semantics never inherit the selected accent.

Consume exposed GNOME, Plasma, and portal-based desktop preferences without modifying the desktop. System accents may map to the nearest supported named hue; surface “System accent mapped to Blue,” rather than claiming exact color reproduction. Exact perceptual distance algorithm and provider precedence are technical questions for stack evaluation. Full palette, wallpaper, and terminal inheritance are excluded.

If accent is absent, invalid, or unsupported: use **Indigo**, visibly labeled “System accent unavailable; using Indigo — app default.” If appearance is unavailable or has no light/dark preference: use **Light**, visibly labeled app fallback. Keep Follow system selected, automatically adopt a valid future source, and return to explicit fallback if the source disappears; never retain an unexplained stale detected value. Manual appearance and accent each ignore only their own system input.

Apply changes live to all app windows and future dialogs without remounting the workspace, losing selection/scroll position, stealing focus, or restarting the engine. System-change notices are polite and coalesced, not repeated alerts. No theme transition animation is necessary.

Intended persistence: per OS user, app-wide, separate from Google accounts; save appearance source, accent source, last manual named color, and login-startup choice. Retain across window/engine restarts, sign-out/disconnect, and updates. Persist choices, not transient detected colors. Last manual color is remembered when switching to/from Follow system. Atomic save/migration format, settings location, startup integration, and write-failure handling must be chosen during stack design. In the prototype everything remains memory-only, and reload intentionally resets it.

## Constrained windows and accessibility

Proposed desktop reference: 1280×800. At widths below 850px, account navigation wraps into a top group; list/detail stacks in document order with headings and no inaccessible clipped columns. At 520px and below, local/Drive metadata stacks with explicit side labels; account identity, warnings, and confirmation buttons wrap. The minimum design review viewport is 360×640 at 100%, plus 640×480 and 200% zoom. This does not claim that a future native toolkit can inherit browser reflow without verification.

Use visible text, icons/markers, and accessible names together. Targets are at least 40×40px on desktop (never below 24×24), with 3px visible focus rings. Normal text contrast target is 4.5:1; large text and non-text controls 3:1. Body/supporting text scales with user text settings; never hide a warning behind a hover-only tooltip or ellipsize its consequence. Long account names, Unicode paths, and mount locations wrap; full identity is available without a pointer. Scroll the review body when height is limited; final actions remain reachable and labelled, never clipped offscreen.

Tab follows header, navigation, workspace controls, rows, details, and contextual actions in reading order. Enter/Space activate buttons; native radio arrows change selections; do not steal arrow keys while editing or inside dialogs. A skip-to-workspace link bypasses navigation. File/queue rows have programmatic selected state; results announce selection and discovery qualification without repeatedly reading an entire table. Search is visibly/programmatically named, scope is explicit, and progress carries a numeric label. Loading, saved-locally, stale-review, and failure messages use appropriate accessible status; do not steal focus for background changes.

Route changes focus the workspace heading/container. Row selection keeps focus on its trigger and updates labelled detail. At constrained widths add an explicit “Read selected details” focus jump in production if details are below the fold. Opening review/confirmation places focus on the title or Cancel, never a destructive control. A modal traps focus; Escape/Cancel returns to its initiating control. Successful completion moves focus to the next surviving row or empty-state heading; stale review returns to the review-expired message/refresh action. Cancelling setup/disconnect returns to the originating account/Connect action. Background appearance updates preserve the currently focused control.

Motion: no celebratory, spring, parallax, or navigation animation. At most a 120ms opacity/state affordance when useful; zero animation for theme changes and reduced-motion preference. Progress remains textually understandable without animation. Reduced motion must not delay acknowledgement or hide intermediate work/error states.

The browser study demonstrates native keyboard controls, responsive composition, text wrapping, focus outlines, and modal focus containment. It does **not** establish native screen-reader support, actual system preference events, real persistence, cancellation ordering, provider concurrency, IPC pagination, mounted-file safety, or live desktop behavior. These must be tested at the parent spec's approved actual-application seam after toolkit selection, separately on Wayland/X11 and real supported desktops.
## Verification evidence and limits

After the final prototype edit, the actual browser rendered all 96 combinations of three layouts, eight screens, and four viewports (1280×800, 360×640, 640×480, 640×400) without horizontal overflow or missing main headings. The last size models the layout viewport at 200% zoom; actual browser/OS text zoom remains unverified. Desktop Files and full constrained Pending work screenshots were inspected. Native accessibility/keyboard controls drove empty/loading/offline/partial/error/stale scenarios; duplicate-account filename results; offline uncached-open refusal; status-to-upload detail routing; conflict choice/consequence/confirmation/cancel, stale blocking, deletion-versus-edit, and held folder deletion; setup Unicode path/cache retention, invalid-location scenario, acknowledgement and cancellation; disconnect failed export, truthful export wording, confirmation and cancellation; independent manual/system appearance/accent, fallback, live simulated desktop changes and startup retention; quick-control focus, Resume while offline, and sample account isolation. Browser output reported each exercised check passing. The small-window surface had no running button animations; real reduced-motion desktop integration remains a later acceptance requirement.

Standards and Spec reviews ran independently. Their findings about shared account state, discarded setup values, startup reset, lost focus, and hidden conflict consent were corrected and exercised through the browser. No Rust files or production behavior changed; Rust typechecking and unrelated application test suites were not run for this design-only delivery. Browser-prototype evidence does not establish real provider, filesystem, native assistive-technology, persistence, or desktop integration behavior.


## Approval gate and remaining technical questions

Explicit approval record:

1. First review: user selected **A**, approved preference decisions, and requested a sleeker, more intuitive interaction composition with more color and stronger sync-status emphasis. The interaction contract remained unapproved at that point.
2. Revised review: user selected **approve** for “revised A and the documented interaction/accessibility/state contract; complete the design gate (no toolkit or production rewrite authorization)”, with the final comment “its need to be more intuative and sleek, LESS IS MORE”.
3. Final composition follows that instruction by removing repeated card status and using a compact status strip in task views, retaining the prominent health/Overview summary. Six named accents, fallback policies, independent live preferences/persistence intent, constrained reflow, keyboard/focus, status naming, reduced motion, and the complete flow/state safety contract are approved design requirements.
4. C review in #117: user selected the glass focus composition and light/dark support, retained its slogan and aggregate hero, and approved neutral glass, independent accents, the full existing navigation/workflows, and readability-first accessibility. After rejecting explanatory clutter, the user approved concise routine screens, contextual explanations only (no dedicated Help section), and inline decision-critical consequences. Final confirmation: **approved**. This supersedes the earlier selected composition and routine-copy direction, not behavior or safety requirements; no production implementation is authorized.

An unanswered review, browser check, commit, or PR would not have constituted approval. The explicit responses above establish this design gate only; #84 remains open until its implementation PR merges, and parent #83 is not closed by this child. No toolkit or production migration is selected.

Technical questions intentionally remain for the later stack investigation: Material fidelity without accent-tinted surfaces; native accessibility and scalable text; desktop settings provider precedence/change subscriptions; nearest-accent mapping; durable preference storage and migration; login-startup integration; public engine contracts for revision-bound confirmations, targeted recovery, and bounded inventory; packaging and Wayland/X11 acceptance tooling. None selects a toolkit or weakens engine safety authority.
