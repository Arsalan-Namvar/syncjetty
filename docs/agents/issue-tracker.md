# Issue tracker: GitHub

Issues and specs live in GitHub Issues for `Arsalan-Namvar/syncjetty`. Use the `gh` CLI from this clone.

## Target repository

Before the first issue creation of a session, run `gh repo view --json nameWithOwner`. If the result is not `Arsalan-Namvar/syncjetty`, stop and resolve the target with the user before writing.

## Issue operations

- Create: `gh issue create --title "..." --body-file -`, supplying a heredoc for multiline bodies.
- Read: `gh issue view <number> --json number,title,body,labels,comments`.
- List: `gh issue list --state open --json number,title,body,labels`; add label and state filters as needed.
- Comment: `gh issue comment <number> --body "..."`.
- Label: `gh issue edit <number> --add-label "..."` or `--remove-label "..."`. Read `docs/agents/triage-labels.md` for role mappings.
- Close non-implementation issues: post the explanation with `gh issue comment`, then run `gh issue close`. This also preserves explanations for already-closed tickets. Implementation tickets follow the delivery procedure below and stay open until their PR merges.

When a skill says to publish to the issue tracker, create a GitHub issue. When it says to fetch a ticket, read the corresponding issue.

## Implementation ticket delivery

This is the repository-specific delivery contract for `/implement` and orchestrated ticket work. The installed implement skill ends with review and commit; here delivery continues through push and PR creation. Follow the ticket-branch rules in root `AGENTS.md`.

1. Implement the ticket's acceptance criteria on its dedicated branch from `main`, or resume its existing ticket branch.
2. Verify the changes against the ticket and review them with the installed code-review skill's Standards and Spec axes. Resolve findings before delivery. Record the checks, results, and limitations; for documentation-only work, inspect paths and procedure consistency rather than inventing application tests.
3. Commit only the ticket's changes on that branch.
4. Push the ticket branch: `git push -u origin <ticket-branch>`.
5. Open a PR against `main`: `gh pr create --base main --head <ticket-branch> --title "..." --body-file -`. Use the installed pr skill's Summary, Evidence (before/after), and Merge Danger template. Include the actual verification results/limitations and `Closes #<implementation-issue-number>` in the body.
6. Report the observed PR URL and verification results/limitations. Leave the implementation ticket open until its PR merges; review, commit, push, or an open PR is not permission to close it manually. Merge is a separate integration action requiring authorization.
7. Reconcile the PR description with current evidence and limitations after corrections. Mark it ready for review when identified blockers are resolved and required checks pass. If it remains draft, name each outstanding blocker. Ready-for-review status does not authorize merge; request or await separate integration authorization.

Use these distinct status boundaries in reports:

- **Implementation complete:** the requested changes are implemented, verified, reviewed, and committed; report any verification limitations. This does not mean a PR was delivered.
- **PR delivered:** the branch is pushed and an open PR targeting `main` is observed. Report its URL and verification results/limitations; the implementation ticket remains open.
- **Merged:** the PR's merge is observed. Only then report merge completion and observed issue closure; if closure has not occurred, report that rather than claiming it.

Keep the parent-spec boundary: a child implementation PR closes its own implementation ticket, not its parent spec. Completion of one child does not establish completion of the parent's acceptance criteria or authorize closing it. Explicit non-implementation decision/research workflows, including `/wayfinder` below, retain their comment-and-close behavior; an implementation child follows this delivery contract instead.

## Post-merge cleanup

Every authorized PR merge includes cleanup after the merge is observed. GitHub's **Automatically delete head branches** setting owns remote branch deletion; CI remains read-only. Local branches and worktrees require agent cleanup.

1. Read the PR's observed `state`, `baseRefName`, `headRefName`, and `headRefOid` with `gh pr view`. Proceed only for a merged PR targeting `main`; never infer merge from a closed issue or passing checks.
2. Run `git fetch origin --prune`. Inspect `git worktree list --porcelain`, the ticket branch tip, and `git status --short` in each associated worktree. Preserve dirty worktrees, worktrees in active use, and branch tips with commits not reachable from `origin/main`; report any retained work. For squash/rebase merges, retain a branch whose ancestry cannot prove safe deletion rather than forcing it.
3. From a retained worktree, remove an idle, clean ticket worktree with `git worktree remove <path>` after confirming its HEAD is reachable from `origin/main`. If using the ticket worktree as the retained checkout, switch it to `main` first; do not remove the current working directory. Leave unrelated worktrees and branches untouched.
4. With the ticket branch checked out nowhere and its tip reachable from `origin/main`, delete it with `git branch -d <ticket-branch>` from a retained checkout whose HEAD also contains that tip. If deletion is refused, retain the branch and report why; never force removal or discard changes to finish cleanup.
5. Verify the exact remote head is absent with `git ls-remote --heads origin refs/heads/<ticket-branch>`, and inspect local branches/worktrees. If GitHub retained the remote branch, report it instead of claiming cleanup succeeded. Report cleanup separately from merge completion, listing any retained branches/worktrees and the reason.

## Parent issues and blockers

Use GitHub native sub-issues and issue dependencies when available:

- Link a child: `gh api --method POST repos/Arsalan-Namvar/syncjetty/issues/<parent-number>/sub_issues -F sub_issue_id=<child-database-id>`.
- Add a blocker: `gh api --method POST repos/Arsalan-Namvar/syncjetty/issues/<child-number>/dependencies/blocked_by -F issue_id=<blocker-database-id>`.
- Resolve an issue database ID: `gh api repos/Arsalan-Namvar/syncjetty/issues/<number> --jq .id`. Use this numeric ID, not the issue number or node ID, in relationship requests.
- Count open blockers: `gh api repos/Arsalan-Namvar/syncjetty/issues/<number> --jq .issue_dependencies_summary.blocked_by`.

If native relationships are unavailable, put `Part of #<parent>` and `Blocked by: #<number>` at the top of child bodies, and maintain a child task list in the parent. A ticket is startable only when all blockers are closed.

## Pull requests as a triage surface

**PRs as a request surface: no.**

## Wayfinding

For `/wayfinder`, the map is a GitHub issue labeled `wayfinder:map`. Link its child tickets as sub-issues, or use the parent task-list fallback above. Label children `wayfinder:research`, `wayfinder:prototype`, `wayfinder:grilling`, or `wayfinder:task` as appropriate.

Choose the first open, unassigned child in map order with no open blocker. Claim it with `gh issue edit <number> --add-assignee @me` as the session's first write. Resolve it by commenting with the answer, closing it, and appending a gist and link to the map's Decisions-so-far section.
