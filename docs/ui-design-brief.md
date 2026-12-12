# Graphical UI design brief

Status: confirmed product-design direction. The selected composition is **C: glass focus workspace**, with light/dark treatments and concise task-focused copy, approved in [#117](https://github.com/Arsalan-Namvar/syncjetty/issues/117). The [workspace interaction contract](ui-interaction-contract.md#approved-direction-c-glass-focus-workspace) records the current decision and the earlier Material study. Approval covers design only, not production implementation or rollout.

## Product boundary

Overhaul the graphical application, with coordinated tray wording and icons. Retain the TUI layout and the existing Rust background engine, filesystem behavior, and safety guarantees.

The graphical app is an account-health and offline-management workspace, not a replacement file manager or document editor. Preserve the streaming-only product boundary in [ADR-0003](adr/0003-streaming-only-desktop-product.md) and the existing [domain vocabulary](../GLOSSARY.md).

## Visual foundation

Use Material 3 as the design foundation:

- Rounded grouping and consistent Material components.
- Compact desktop density, with clear typography and restrained controls.
- Neutral frosted gray surfaces in light mode and charcoal glass in dark mode. Readability takes priority over transparency.
- Accent color on primary controls and selection; distinguish operational states with text and icons, not color alone.

Retain Material components and interaction conventions; do not mix competing component languages. C supersedes the earlier solid-neutral surface treatment and selected composition, not the underlying behavior or safety contract. This decision does not select a new toolkit or authorize deploying prototype code.

## Appearance preferences

Provide independent, app-wide choices:

| Preference | Choices |
| --- | --- |
| Appearance | Follow system, Light, Dark |
| Accent | Follow system, manual selection |

Following the nearest supported system accent is acceptable; exact reproduction of an arbitrary desktop accent is not required. The manual color-selection interface remains to be designed.

Target GNOME, KDE Plasma, and portal-based desktops such as Hyprland. Follow the preferences that the desktop actually exposes. If no system accent is available, make that limitation visible and use an explicit application default, with manual selection available. Never claim successful detection when none occurred or modify desktop settings to obtain a match.

Following system appearance and accent does not promise full desktop-palette inheritance, wallpaper-derived colors, or terminal-palette synchronization.

## Navigation and account health

Use account-first navigation:

1. Open on an all-account health overview.
2. Select an account to enter its workspace.
3. Provide account destinations: Overview, Files, Pending work, and Account settings.
4. Keep app preferences separate and provide a clear return to all accounts.

Use C’s compact account list beside persistent workspace content. Retain “Less noise. More focus.” and an aggregate pending-item count covering uploads, conflicts, and held operations. Keep account identity visible, especially when filenames coincide. Selecting an account reveals its workspace; All accounts, Connect Google, and app preferences remain reachable. Offline storage belongs in Account settings.

Distinguish mounted state, authentication, background activity, network mode, pending uploads, conflicts, held operations, and actionable problems using concise labels and next actions. Keep explicit status on account Overview and compact strips in task views; the hero aggregate does not replace these distinctions. Zero pending items must not imply cloud completion. Pause and Work offline are separate controls; Resume must not turn networking on.

Routine screens show identity, status, useful numbers, and clearly named actions, not repeated instructional paragraphs, engine explanations, technical IDs, or metadata-check disclaimers. Provide explanations and support details only through contextual, on-demand disclosure. Do not add a dedicated Help section, permanent help panel, mandatory tour, or tooltip on every control. Preserve specific consequences, actionable errors, and explicit consent at consequential actions, including conflict resolution, permanent deletion, activation, and disconnect.

## Files and offline availability

Expose only each account's My Drive: its root and items whose real parent ancestry reaches that root, regardless of ownership or sharing permissions, subject to actual capabilities. Workspace Shared Drives and the separate Shared with you section are unsupported end to end, not hidden or deferred. Former synthetic names are ordinary My Drive folder names. Shortcuts require proven My Drive placement at every traversed target within the originating account; omit confirmed external shortcuts and withhold unverified target access with an incomplete scope check. Uncertainty or leaving scope never authorizes cloud deletion or discarding acknowledged work. Preserve same-account access, cycle detection, shortcut-only management, offline availability and bounded/paged inventories. See [ADR-0006](adr/0006-my-drive-only-storage-scope.md).

Provide filename search over discovered metadata. Search defaults to the current account and offers an explicit All accounts option. All-account results retain account identity and location. Incomplete or unavailable discovery must remain visible; search is not file-content indexing.

Support:

- Browsing files and folders.
- Pinning and unpinning supported items.
- Offline availability, download progress, and explicit exceptions.
- Opening individual files through their normal system applications.
- Showing an item's containing folder in the external file manager.

An uncached ordinary file may download on demand when opened. An uncached file opened offline must explain its unavailability. Google Docs, Sheets, and Slides open in the browser, not an in-app editor or a promised offline document.

Do not label partially downloaded folders or shortcut targets fully available offline. Unpinning and cache eviction must not imply deletion of cloud contents.

Do not add a general in-app rename, move, or delete suite. Retain existing targeted recovery actions and safety checks; ordinary file management stays in the external file manager.

## Pending work and conflicts

Use a pending-work list with a persistent detail pane. Conflicts are a clearly identified part of this queue, not a disconnected second queue.

Selected-item details show account identity, path, available local and Drive metadata, the reason work is pending, and supported actions. For conflict review, compare available local and Drive version metadata side by side. Do not invent a content preview or add a document-diff viewer within this scope.

Explain consequences before a separate confirmation:

| Conflict | Choices |
| --- | --- |
| Two surviving content versions | Keep local, Keep Drive, Keep both |
| Deletion versus edit | Preserve the edited file on both sides, or permanently delete on both sides |
| Namespace or other supported conflict | Only choices supported by the actual conflict type |

Do not resolve conflicts automatically or default to a destructive choice. Changed local or remote state invalidates an earlier review and requires fresh review. Preserve unsupported-operation explanations, including the [remote folder-deletion exception](adr/0005-hold-remote-folder-deletions.md).

## Setup, recovery, and lifecycle

Use guided account activation:

1. Connect Google.
2. Confirm account identity.
3. Choose a dedicated empty mount location and cache budget.
4. Review exposed storage and the permanent-deletion warning.
5. Explicitly acknowledge and activate.

Retain existing engine validation and account-isolation guarantees. Closing a setup flow must not silently activate an account.

Disconnect uses a separate guided review of the selected account and pending work, recovery export when needed, and final confirmation. Export is recovery, not successful upload. Closing the review must not disconnect the account.

Closing the graphical window leaves the background engine running. Quit Syncjetty remains an explicit safe action, with busy-unmount refusals and other failures visible rather than forced shutdown.

## Settings boundary

| App preferences | Account settings |
| --- | --- |
| Appearance and accent | Cache budget and protected storage |
| Login startup | Mount location and state |
| | Authentication and reconnection |
| | Reviewed disconnect |

Pause/Resume and Work offline remain distinct quick controls, not hidden equivalents of unmount, disconnect, or Quit.

## Reference library

These references illustrate components and visual patterns, not Syncjetty's data semantics:

- [Material 3](https://m3.material.io/): selected design-system foundation.
- [Material cards](https://m3.material.io/components/cards/overview): account-summary grouping.
- [Material lists](https://m3.material.io/components/lists/overview): files and pending-work rows.
- [Material side sheets](https://m3.material.io/components/side-sheets/overview): contextual detail presentation.
- [Material dialogs](https://m3.material.io/components/dialogs/overview): consequential confirmation.
- [shadcn dashboard](https://ui.shadcn.com/examples/dashboard): alternative compact-workspace reference considered, not the selected component language.
- [Fragments interface gallery](https://apps.gnome.org/Fragments/): transfer progress and status grouping.
- [XDG Settings portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Settings.html): system appearance and optional accent integration boundary, not a full palette contract.

## Open decisions and next design work

Before implementation:

- Compare concrete Files and conflict-review compositions within the selected Material direction.
- Specify detailed interaction states, including empty, loading, offline, partial discovery, error, and stale-review states.
- Specify manual accent choices, default fallback color, and detailed motion/accessibility behavior.
- Evaluate graphical toolkits and migration architecture against these requirements. The existing GTK dependency is not a constraint imposed by this brief.
- Define desktop acceptance for appearance, accent updates and fallback, keyboard/accessibility behavior, and the redesigned workflows.

Do not infer approval of a toolkit migration or production implementation from confirmation of this brief.
