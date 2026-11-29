## Agent skills

### Issue tracker

Track issues and specs in GitHub Issues for Arsalan-Namvar/syncjetty. Before reading, changing, or delivering tickets, or merging PRs and cleaning up merged branches/worktrees, read `docs/agents/issue-tracker.md`.

### Triage labels

Use the five default triage labels. Before classifying or labeling tickets, read `docs/agents/triage-labels.md`.

### Domain docs

Use a single-context layout. Before exploring domain code or proposing domain changes, read `docs/agents/domain.md`.

### Ticket branches

Before implementing a ticket, create a dedicated branch from `main` named `ticket/<issue-number>-<short-slug>`, or switch to that ticket's existing branch when resuming. Keep each ticket's changes and commits on its own branch; never implement tickets directly on `main` or reuse another ticket's branch. This applies to `/implement` and orchestrated ticket work; merge completed ticket branches through the integration workflow rather than committing multiple tickets on one branch.

### Review

Before reviewing a diff, read `docs/reviewer-checklist.md` for Syncjetty's state and surface risks; assess Standards and Spec separately.

### Live Google tests

Before running live Google tests or asking for publisher OAuth values, read [Durable local workflow](docs/publisher-oauth.md#durable-local-workflow).
