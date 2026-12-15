---
name: review-comments-fix
description: "Investigate and fix actionable CodeRabbit or Greptile feedback on a current or specified Data Mate PR. Use for review comments, CodeRabbit fix, Greptile fix, or PR review triage. Reconcile evidence and validate fixes locally."
---

# Review comments for Data Mate

Work from the repository root. Read `AGENTS.md`, `specs/PRD.md` for scope, `specs/DESIGN.md` for technical contracts and `README.md` for implemented behavior. A design can precede implementation.

## Identify the review

1. Use the supplied PR URL or number, otherwise resolve the current branch's unique open PR. Verify `github.com/swqa7697/data-mate`, state, base, source repository and owner, branch and head SHA with authenticated `gh`. Ask for the URL if ambiguous.
2. Report the target. Inspect the local branch, HEAD, staged, unstaged and untracked work. Check ahead-only commits for unpublished fixes. If the checkout differs, isolate the correct revision safely or report the mismatch. Never carry unrelated changes between branches.
3. Keep assessment requests read-only and standalone fixes local by default. When called by `topic-pr`, accept the URL, expected SHA, active reviewers and prior findings. Return validated changes to `topic-pr` for publication. Never duplicate pushes, replies, thread resolutions or bot triggers.

## Evaluate and fix

1. Follow the [feedback procedure](references/feedback.md) for CodeRabbit and Greptile, including summaries and unresolved threads. Respect a named reviewer restriction. Use human feedback as context and address it when explicitly in scope.
2. Reproduce and correct confirmed problems by root cause with the [engineering procedure and project checks](references/engineering.md). Continue through validation when fixes were requested. Keep release decisions and unrelated work out of scope.
3. Recheck the diff, remote head, threads and edited summaries. Reconcile new findings or commits before claiming coverage. Standalone work need not await another review cycle. When nothing applies, leave the tree unchanged.
4. Report the PR URL, reviewed SHA, unique findings with original links, decisions and evidence, local changes, actual checks and open items. Distinguish local fixes, published commits and GitHub thread state.
