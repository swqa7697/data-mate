---
name: release-pr
description: "Prepare, open, locate or update the Data Mate release PR from dev to main. Review the exact version plan, use the Make release tools for approved preparation, and verify an already pushed release without bumping again."
---

# Release PR for Data Mate

Use `$release-pr` in Codex or `/release-pr` in Claude Code. Work from the repository root with Git and authenticated `gh`. Read `AGENTS.md`, `specs/DESIGN.md` sections 13.3 and 13.9, `README.md` and the [PR procedure](../topic-pr/references/pr.md).

## Review the candidate

1. Verify `origin` points to `github.com/swqa7697/data-mate` for both fetch and push. Look up the exact same-repository `dev` → `main` PR. For a lookup-only request, report the URL or absence and stop. Otherwise fetch `origin` and record both `origin/main` and `origin/dev` commit IDs. Require both branches.
2. Inspect `git log --no-merges origin/main..origin/dev`, the full three-dot diff, changes unique to `main` and both versions and changelogs. Stop on an empty release. Use the [version review](references/versions.md) to assess the entire candidate, including any pending preparation on aligned `dev`. For an open-only request, use only published refs. Skip preparation and report any unmet prerequisite.
3. Show the version table, evidence, planned commands and PR action. **Wait for the user's approval of the exact plan**, including a plan to reuse a pushed bump. Reuse an explicit decision already given for that plan. Recheck both tips and local state after a pause. Obtain a new decision if the plan changes.
4. Only prepare a release if the approved plan includes preparation. Follow the [Make procedure](references/versions.md) on aligned `dev`. Use the applicable `make bump-patch`, `make bump-minor` or `make bump-major` only for a missing bump. After validation, `make release-commit YES=1` commits and pushes `VERSION` and `CHANGELOG.md`. Skip completed steps. Never push ordinary review fixes to `dev` as release preparation.

## Open or refresh the PR

Follow `specs/DESIGN.md` section 13.3 for the PR step. Use published refs without changing branches, staging, committing or pushing. Fetch again and compare the actual release with the approved diff and version plan.

- Read `git show origin/main:VERSION`, `git show origin/dev:VERSION`, `git show origin/dev:CHANGELOG.md` and `git log -1 --format=%s origin/dev`. Require a stable increase, one matching nonempty dated section and the exact tip subject `release data-mate: X.Y.Z`. Use that subject verbatim as the title. Stop on a mismatch.
- Use the [PR procedure](../topic-pr/references/pr.md) with `--base main --head dev` and only the automatic `release` label (`#0e8a16`). Reuse a matching PR. Preserve manual and bot content. If creation or editing fails, check live state before retrying. A metadata failure never warrants another release commit.
- Read back the URL, repository pair, refs, SHAs, title, body and labels. Use the [CI and review checks](../topic-pr/references/loop.md) to verify the current candidate without entering the topic repair phase. Greptile's checked-in rules exclude both the `main` base and the `release` label. Verify live activity, CodeRabbit and all CI gates independently.
- Report the URL, compared SHAs, version change, published commit, check results, blockers and remaining operator steps. Distinguish pending or skipped checks from passes. Never merge, run `make tag` or `make release`, deploy or publish binaries.

## PR body and operator checklist

Use the matching section in `origin/dev:CHANGELOG.md` for highlights by category. Show the main and dev versions side by side. Include setup or compatibility changes, migrations, actual validation and remaining gaps. Check the release notes against commands, configuration, dependencies and distribution changes. Include these operator steps in the PR.

- [ ] Merge only after required checks and review pass. Confirm immutable releases are enabled and the `release` environment is restricted to `v*` tags with the four Apple secrets from `.github/workflows/release.yml` and `LINUX_SIGNING_PRIVATE_KEY` configured. Never expose secret values.
- [ ] On clean, up-to-date `main` the operator runs `make tag` and completes the interactive CAPTCHA. The annotated stable tag push triggers `.github/workflows/release.yml`.
- [ ] Verify tag validation, signing and tamper tests on both platforms, macOS notarization, fresh macOS and Linux acceptance, then immutable publication of all eight assets listed in `tools/release/src/publish.rs`.
- [ ] Record outstanding interactive Keychain, Secret Service, agent, database and genuinely toolchain-free host checks separately from hosted acceptance.
