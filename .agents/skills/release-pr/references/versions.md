# Version review and publication

Use this procedure for the single Data Mate release from `dev` into `main`. Separate release preparation from opening a PR for an already published commit.

## Version authority and release rules

Root `VERSION` supplies the single application version to `build.rs`. Leave Cargo package versions and both lockfiles alone. Require stable `X.Y.Z` with decimal components, no leading zeroes and at most one final LF. A release requires an increase over `origin/main:VERSION`, a matching `release data-mate: X.Y.Z` tip subject and one nonempty dated `## [X.Y.Z] - YYYY-MM-DD` section in `CHANGELOG.md`.

Verify the root `Makefile` and `scripts/release-tools.sh` on the candidate. The wrapper runs Cargo with `--locked --manifest-path tools/release/Cargo.toml`. See `tools/release/src/changes.rs` for parsing and rollover, `tools/release/src/git.rs` for commit and push, and `tools/release/src/tests.rs` for refusal and recovery scenarios. The parser accepts undated sections too. Keep the stricter dated heading for a release PR.

## Decide what is missing

1. Compare both fetched tips, the previous stable tag and published release, and the complete diff. Check whether `main` has moved ahead of the published version. Resolve conflicting baselines before preparing a release. Inspect user-visible CLI and MCP behavior, schemas under `internal`, database support, credentials, upgrades and platform compatibility.
2. Inspect `git status --short --branch`, `git diff --cached`, `git diff` and local commits. Account separately for the index and working tree, including staged-only changes. Include pending work only when it belongs to this candidate on `dev`. Never switch away from, stash or overwrite user work to force alignment.
3. Compare version components numerically. Recommend patch for compatible corrections, minor for compatible features and major for breaking changes. Use the largest impact across the candidate. Documentation, tests and internal refactors alone may warrant deferral. If the proposed plan leaves `dev` at the same version as `main`, defer the release PR.
4. Keep a sufficient increase already present. Flag decreases, malformed versions, missing or duplicate notes, conflicting staged edits, an insufficient bump or a mismatched release subject. Do not add an empty marker, rewrite history or bump again to repair a subject. Report the specific discrepancy and reconcile the release plan first.

## Review with the user

Present a single row populated from the inspected state, with both remote SHAs, the exact commands, changes to `VERSION` and `CHANGELOG.md`, push effects and PR action.

| Application | Evidence and impact | Main | Published dev | Local or pending | Proposed | Reason |
| --- | --- | --- | --- | --- | --- | --- |
| Data Mate | Shipped behavior affected | Base version | Head version | Value or dash | Exact version | Bump level, reuse or defer |

Obtain explicit approval for the concrete plan before any release edits, push, label creation or PR writes. A generic PR request, elapsed time and `YES=1` cannot approve an inferred version. Reuse approval for the same plan without a second Git or PR prompt. After a pause fetch again and check the refs, pending changes, tooling and PR. Reassess changes to scope or impact before proceeding.

## Run only unfinished preparation steps

| State | Approved action |
| --- | --- |
| Valid release at the remote tip | Skip both Make steps. Verify the published candidate. |
| Local release commit after a failed push | Inspect the commit, parent and remote history. Recover the existing commit as described below. |
| Correct pending release files on aligned `dev` | Skip the bump. Validate both files before the commit step. |
| Missing increase with complete `[Unreleased]` notes | Run one bump, verify the result, then use the commit step. |

### Bump

Require attached `dev` with `HEAD` equal to `origin/dev` and no unrelated tracked or staged changes. The tool requires clean release files, unique section names, at least one top-level bullet under `[Unreleased]` and no existing section for the target. Verify Keep a Changelog entries against the shipped behavior and preserve spacing. If entries are missing, flag the gap before running the target. Never bypass a refusal or discard existing edits.

From the root run the approved `make bump-patch`, `make bump-minor` or `make bump-major`. The target increments one component, zeros lower components, rolls the entries into today's dated section and leaves an empty `[Unreleased]`. Only `VERSION` and `CHANGELOG.md` change. There is no staging, commit, push or tag. Do not roll notes a second time.

### Commit and push

1. Review `git diff HEAD -- VERSION CHANGELOG.md` and `git diff --check HEAD`. Verify the actual version, notes, date and complete file set against the plan. Review [project checks](../../review-comments-fix/references/engineering.md) for the affected behavior. Verify candidate evidence and report any gaps. Recheck the remote tips before committing.
2. Run `make release-commit YES=1` at the root on aligned `dev`. Without `YES=1`, `make release-commit` prompts in a terminal. The Rust helper rejects detached HEAD, `main`, `master`, unrelated tracked or staged changes, a non-increase over `HEAD:VERSION`, invalid notes and an existing origin branch at a different SHA. Require the existing upstream `dev` even though the helper can create a branch.
3. The target previews the diff, stages both files, commits `release data-mate: X.Y.Z` and pushes the current branch to `origin` with `--no-follow-tags`. Do not add a separate commit or push on success. Fetch and verify the remote SHA, parent, subject, changed paths, notes and version against the plan.
4. On failure inspect the index, local history and remote tip first. A push failure retains the local commit. If the remote already contains it, verify the current candidate. If the verified release commit is the only unpublished commit and its parent is still `origin/dev`, recover with `git push --no-follow-tags -u origin HEAD:refs/heads/dev` from that approved `dev` tip and verify again. Stop on divergence or changed scope. Never force-push or restart the bump.
