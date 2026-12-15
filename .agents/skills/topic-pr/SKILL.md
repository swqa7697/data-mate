---
name: topic-pr
description: "Open or update a normal Data Mate pull request from any topic or feature branch into dev. Wait for CI and configured CodeRabbit or Greptile reviews, fix findings, push, repeat and refresh the PR."
---

# Topic PR for Data Mate

Work from the repository root. Read `AGENTS.md`, `specs/PRD.md`, `specs/DESIGN.md` and `README.md`. Use [PR operations](references/pr.md) to verify `github.com/swqa7697/data-mate` and the actual source repository, including forks.

## Open or update a topic PR

1. Target the existing upstream `dev` branch. Use the requested or current topic branch regardless of prefix. Reject detached HEAD and integration or release branches as sources. Never target `main` or perform a version bump here.
2. Inspect intended commits, pending work and local validation. For changes in scope follow the [engineering procedure and project checks](../review-comments-fix/references/engineering.md). Publish the intended topic head if needed. Verify the remote SHA and review the whole published diff against `dev`.
3. Create or reuse the exact PR. Use a short scoped imperative title. Explain the problem, resulting behavior, significant changes, verification, limitations and any operator steps. Preserve manual and bot content and existing labels. Data Mate has no automatic topic or per-crate labels.
4. Announce the verified URL. For new and existing PRs continue into the [CI and review loop](references/loop.md). Verify both platforms and aggregate checks. Check Greptile eligibility under `.greptile/config.json` and CodeRabbit activity independently. Use [review-comments-fix](../review-comments-fix/SKILL.md) for actionable feedback.
5. After each push and before finishing, compare the current published diff and verified checks with the PR. Refresh stale authored fields only. Read back changes and resume the loop for new work. Keep metadata accurate even if verification remains blocked.
6. Report the URL, labels, final and reviewed SHAs, CI and reviewer results, fix commits, evidence for dismissed findings and remaining limitations.
