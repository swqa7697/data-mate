# PR identity, labels and publication

## Bind the workflow to the correct refs

Inspect `AGENTS.md`, local branch, HEAD, status, upstream and remotes before making changes. Use authenticated `gh` with `repo=swqa7697/data-mate` on `github.com` and verify both the fetch and push destinations. Avoid printing credential-bearing URLs. Identify the upstream and head remotes separately for forks. Fetch the intended refs. If the base is missing, stop and report it. Never create an integration branch. Quote all ref arguments and specify the repository on every GitHub operation.

Use the session's authorization for the staging, commits and pushes necessary for a requested PR workflow, including validated fixes. Keep all unrelated changes out. Respect narrower requests, branch policies and separate version review. Editing workflow instructions, an audit or a metadata-only request does not start a publication workflow. Never force-push, merge, tag, deploy, modify reviewer settings or send unrelated messages.

1. Use the caller's base and head. Look up matching open PRs, including all pages when needed. Verify exact head owner, repository, branch, base and state before reuse. When ambiguous ask for the PR URL. Capture the current metadata, draft state, labels, URL and head SHA. Do not retarget another PR.
2. For a topic source use the requested branch or the current branch regardless of naming convention. Inspect all unpublished commits and verify intended scope. Publish missing or ahead-only branches with a normal explicit push to the verified head remote as needed. For a behind-only clean branch fast-forward safely when allowed. Reconcile divergence or unexpected movement without overwriting work. Never carry dirty work across branches or include unrelated local changes. Isolate if necessary. Release sources follow the caller's stricter dev alignment rules.
3. Review the log and three-dot diff from the fetched base to the actual head. Use immutable SHAs for the review snapshot. Inspect both the full diff and `git diff --name-status --no-renames "$base_sha...$head_sha"` so moves and deletions retain both owners. Stop on an empty proposal. Before publishing, recheck refs and reconcile concurrent changes.
4. Follow a PR template if present. Explain the problem, resulting behavior, risks, compatibility, operator steps and validation. For new tests explain why existing coverage or an extension was insufficient. Include the cost of material test growth. Separate local and hosted results, skipped checks and reasons. Omit raw logs and secrets.

## Labels

Data Mate releases one executable. Never infer labels from crate or driver paths. Topic PRs have no automatic labels. Preserve requested and manual labels and draft state. Do not add review controls to silence checks.

For a release PR only, include `release` on creation or add it to the matching PR if missing. After version approval, list all labels with `gh api --method GET --paginate "repos/$repo/labels?per_page=100"`. If absent, create `release` with `gh label create release --repo "$repo" --color 0e8a16`. Read back the name and color. Preserve existing definitions and report a color difference or permission failure. Check live state after an ambiguous write. Never remove labels without authorization.

## Create, update and read back

Set `base` and the bare source `branch` from verified refs. List before creating, filtering by the exact head repository and owner. Follow up with paginated API results if the list is truncated.

```bash
gh pr list --repo "$repo" --base "$base" --head "$branch" --state open \
  --json number,url,headRepository,headRepositoryOwner,headRefName,headRefOid,baseRefName
```

For a new PR, set `head` to the bare branch or a supported fork's owner-qualified source. Set `title` from the calling procedure. Write the exact Markdown into a private disposable `body_file` following session rules. Avoid shell interpolation of user or bot content. Initialize `label_args=()` and append `label_args+=(--label "$label")` for each selected label. Add `--draft` only when requested.

```bash
gh pr create --repo "$repo" --base "$base" --head "$head" --title "$title" \
  --body-file "$body_file" "${label_args[@]}"
```

For an existing PR, read the latest fields before any edit. Set `number` from the verified match. Preserve manual sections, titles, checklists, bot blocks and concurrent changes. Surface a conflicting hand-written release title. Update only stale workflow-authored fields with `gh pr edit "$number" --repo "$repo"` and the needed `--title "$title"`, `--body-file "$body_file"` or `--add-label "$label"` options. Skip unchanged edits.

Read back the PR after creation, reuse or update. For creation, get `number` from the returned URL and verify the match.

```bash
gh pr view "$number" --repo "$repo" \
  --json url,state,isDraft,title,body,labels,baseRefName,baseRefOid,headRepository,headRepositoryOwner,headRefName,headRefOid
```

Verify the returned URL, open state, repo pair, branches, SHA, authored fields and labels after creation, reuse or update. If an operation may have partially succeeded, inspect live state before retrying. Report metadata discrepancies separately from code publication. Remove the temporary body file when practical.
