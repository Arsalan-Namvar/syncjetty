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

Use these distinct status boundaries in reports:

- **Implementation complete:** the requested changes are implemented, verified, reviewed, and committed; report any verification limitations. This does not mean a PR was delivered.
- **PR delivered:** the branch is pushed and an open PR targeting `main` is observed. Report its URL and verification results/limitations; the implementation ticket remains open.
- **Merged:** the PR's merge is observed. Only then report merge completion and observed issue closure; if closure has not occurred, report that rather than claiming it.

Keep the parent-spec boundary: a child implementation PR closes its own implementation ticket, not its parent spec. Completion of one child does not establish completion of the parent's acceptance criteria or authorize closing it. Explicit non-implementation decision/research workflows, including `/wayfinder` below, retain their comment-and-close behavior; an implementation child follows this delivery contract instead.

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
