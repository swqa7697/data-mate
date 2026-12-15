# CI and review loop

For `topic-pr` follow all four steps. For `release-pr` use steps 1 and 2 to verify the published candidate and report any failures or outstanding reviews. Keep fixes off the release branch.

Carry the verified PR identity, expected base, published head SHA, applicable checks and a finding inventory across rounds. Start from live state on resume. A previously completed matching attempt can be reused after a fresh feedback read. A PR URL alone never completes a full run.

## 1. Determine what must finish

Read `.github/workflows/ci.yml` on the candidate and check live branch rules. PRs into `dev` and `main` run **Format and lint**, **Test and build** and **Race tests** on both `macos-15` and `ubuntu-latest`. Each platform job runs `make setup`. Require both matrix results for each group and its aggregate gate with the same name. No draft, path or label exclusion applies to this CI workflow. Superseded runs can be cancelled. The tag-triggered release and cache workflows are separate.

Check [provider eligibility](../../review-comments-fix/references/feedback.md) against draft state, base, labels, title, author, changed paths, app activity and hosted settings. Re-evaluate after metadata changes. For each CI context and each provider distinguish expected, explicitly excluded, absent by verified policy and unknown. When both providers run, account for both.

Set `sha` to the verified PR head commit. Capture check runs, statuses, a PR-level check view, workflow attempts and provider output including [all feedback surfaces](../../review-comments-fix/references/feedback.md). Use an equivalent API where needed.

```bash
gh pr view "$number" --repo "$repo" --json state,baseRefName,baseRefOid,headRefName,headRefOid,headRepository,headRepositoryOwner,isDraft,labels,statusCheckRollup
gh pr checks "$number" --repo "$repo" --json name,state,bucket,link,workflow,event
gh api --method GET --paginate "repos/$repo/commits/$sha/check-runs?per_page=100"
gh api --method GET --paginate "repos/$repo/commits/$sha/statuses?per_page=100"
```

A nonzero checks exit may mean pending or failed checks. Inspect the result and distinguish access errors. Match checks, statuses and reviews to the exact SHA. For a synthetic merge job require evidence tying the run to this PR and current head/base pair. Distinguish workflows, matrix cells, apps and reruns. Newer in-progress attempts supersede old successes. A green check for one job cannot cover a missing required job.

- **CI** — Track required and applicable jobs, including external statuses. A cancelled, missing, timed out or unexpectedly skipped required check stays incomplete. For failures inspect the exact run and failed step, for example `gh run view "$run_id" --repo "$repo" --log-failed`. Diagnose the first causal error with the [engineering procedure](../../review-comments-fix/references/engineering.md). For `topic-pr` fix reproducible in-scope failures even when there are no bot comments. Retry a demonstrated transient failure only when permitted, then verify the new attempt. Do not loop on an outage.
- **CodeRabbit** — Inspect verified app checks, legacy statuses, commit-bound reviews, progress and skip messages. Respect branch and incremental review settings. Require evidence of a completed review for this head. Read findings even on success or failure. A walkthrough or an older terminal record cannot cover a pending round.
- **Greptile** — Correlate app activity with commit-bound reviews, completed checks and the actual reviewed-commit link in the latest summary when available. Re-fetch edited comments by ID. Inspect review bodies and inline findings even when the overview looks favorable. An updated timestamp, a confidence score, a mention, or automatic marking of an older item does not establish review of a new SHA.
- **No applicable provider** — Complete CI and process all known actionable findings. Report the actual coverage. For uncertain configuration allow detection time and explicitly distinguish no observed trigger from a verified exclusion. A missing expected review is never a pass.

## 2. Wait and collect

Poll pending work about every 30 seconds with progress updates while active. Honor user deadlines and project CI timings. Otherwise allow about two minutes for a trigger, twenty minutes for a running review and forty-five minutes for running CI. Adjust for known queues and API rate limits. Bound waiting per attempt and avoid resetting the clock on each poll. Productive repair rounds are independent of those timers.

Recheck the PR identity and SHA on every poll. Stop mutations if it closes, merges or changes base or head branch. For unexpected commits inspect the delta and reconcile safely before restarting on the new head. A changed base can invalidate merge tests and the diff. For `release-pr`, return to version review if either tip changes. Never overwrite another contributor's work.

Diagnose available failures while other signals are pending. Collect all known feedback even if a provider was skipped or timed out. Let applicable in-progress attempts finish where possible before batching fixes. Respect draft and review controls. Do not alter filters, post bot commands, request repeated reviews or create empty commits to provoke a trigger. On a timeout, outage or missing expected result, report unresolved coverage and continue independent work within scope. For `release-pr` report any problems here without making code changes or triggering reviews.

## 3. Repair, publish and repeat

1. For eligible findings announce `review-comments-fix` by canonical name before applying [review-comments-fix](../../review-comments-fix/SKILL.md) with the PR URL, expected SHA and reviewer scope. Use the same [engineering procedure](../../review-comments-fix/references/engineering.md) for CI failures.
2. Group duplicate findings across CI and reviewers. Validate a coherent batch, retaining evidence and links per finding. Keep version decisions out of ordinary fix commits. Confirm the PR remains open and the remote head is unchanged immediately before publication.
3. Publish only the validated batch using the [scoped commit procedure](../../review-comments-fix/references/engineering.md). Verify the pushed SHA on GitHub. Reconcile each finding against published code per [feedback](../../review-comments-fix/references/feedback.md). Keep blocked findings open. No change means no commit or push. Recompute [PR metadata and labels](pr.md) from the entire current published diff.
4. **Every push restarts step 1 on its new SHA**, including a CI-only repair. Never inherit prior success. Without a push, re-fetch the current PR, check attempts, threads, reviews and edited summaries after any reconciliation or metadata update. Wait again for pending work and handle late findings.

## 4. Finish on evidence

Return success only on a stable published SHA with passing applicable CI, completed reviews from all expected providers, no in-progress attempts, complete fresh retrieval and no actionable unresolved issues. Require a verified fix, a demonstrated prior correction or evidence contradicting each claim. Distinguish excluded providers, thread state and any outstanding manual actions. A review explicitly skipped by policy can be inapplicable. An unknown, untriggered or failed expected review remains unverified.

Continue while a sound next fix or new result exists. If a blocker remains, an attempt makes no progress, the same unsolved failure repeats, or access and concurrency prevent verification, return incomplete with URLs, latest reviewed and published SHAs, validation, committed changes, remaining evidence and the specific blocker. Preserve progress. On resumption start from the actual published PR.
