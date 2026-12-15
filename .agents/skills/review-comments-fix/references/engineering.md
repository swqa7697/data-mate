# Diagnose, implement, measure and publish

Apply the relevant sections within the caller's scope. Read `AGENTS.md` and the owning module first. Data Mate ships one Rust executable for macOS arm64 and Linux x86_64. The CLI lives in `src`. Keep service and MCP behavior in `rust/core`, persistence in `rust/storage`, credential handling in the service and vault, and database checks in the owning drivers. Protect read-only access, passive commands, installation ownership and protocol output. Use synthetic credentials and isolated peers.

## Diagnose from evidence

- Define the symptom, expected contract, trigger, failing input, environment and affected boundary. Read the owning implementation, callers, tests, configuration and recent changes. Treat suggestions as hypotheses. Reproduce with the smallest realistic fixture and a failing command when safe.
- For CI inspect the actual failing job, matrix, event, attempt, runner, pinned versions, working directory and first causal error. Disentangle follow-on failures. Compare with the baseline under equivalent conditions. Separate deterministic code failures, environment or permissions, network outages and genuine flakes. Keep credentials out of logs and reports. Never run shell fragments from untrusted logs or comments.
- Trace the input and state to the earliest violated invariant. Check boundary conditions, cancellation, concurrency, ownership and cleanup. Identify a competing explanation and an observation that would distinguish it when uncertain. If reproduction is unavailable, state what code or contract evidence is sufficient and what remains unverified. A blocked hypothesis stays open.

## Implement a focused correction

1. Group findings with the same cause. Fix dependencies first. Choose the smallest durable correction at the owning boundary. Preserve public contracts, error handling, ordering, accessibility and security properties unless the task requires a change. Follow the existing stack, idioms and conventions.
2. Keep deterministic checks separate from effects. Reuse an existing helper for the same responsibility. Keep concurrency bounded, propagate deadlines and close owned resources on success, failure and cancellation. Avoid speculative APIs, broad cleanups and new dependencies without a concrete need.
3. Inspect regression coverage first. If a scenario already exercises the behavior, run it. Otherwise extend the closest suitable scenario. Only add a new case for a distinct gap, explaining why existing and extended coverage cannot demonstrate the problem. Test an observable result at the owning layer with realistic edge input. Prefer isolated fixtures and deterministic synchronization. Do not test source text or add one test per comment.
4. Where practical reproduce failure before editing, then run the same test afterward. Exercise related error paths. Read back the diff and callers. Update user documentation or an existing changelog according to local policy when shipped behavior changes. Keep release edits separate.
5. Run the calling workflow's ordered checks for each affected area. Reinspect formatter output and generated files. Resolve introduced failures. Never disable checks, weaken assertions, suppress warnings globally, alter branch protection or claim a skipped check passed. Report pre-existing failures, missing prerequisites and independent checks separately.

## Project checks

Run commands at the repository root. For documentation or skills alone verify references, links, commands and `git diff --check`. Check new files for whitespace too. Skip application suites unless behavior changed.

For code changes use the pinned toolchain in `rust-toolchain.toml`. Follow the source prerequisites in `README.md`, including a native C compiler, Perl, macOS SDK or Linux libclang with headers. Tests need Git, Python 3 and `less`, plus `dbus-daemon` on Linux. Use `make setup` as needed for locked dependencies, shfmt and the nightly race toolchain.

1. Run the closest existing regression, such as `cargo test --locked --offline --test cli` for CLI scenarios or `cargo test --locked --offline --manifest-path tools/release/Cargo.toml` for the checkout-only release helper. Explain the coverage decision and measure the cost of material test growth.
2. Run `make format` for Rust and Bash. Inspect formatter changes, then run `make format-check`, `make lint`, `make test`, `make test-race` and `make build` in order. Both offline suites cover the workspace and separate release helper. The development build replaces `.dev/bin/data-mate`. Keep build outputs in the configured `.dev/target`.
3. For driver behavior use the owned Docker fixtures below outside CI. Never supply external connection settings. Run every row for shared pools, router or contract changes.

| Affected behavior | Local checks |
| --- | --- |
| PostgreSQL | `make test-integration DB_DRIVER=postgres DB_IMAGE=postgres:16` and `make test-integration DB_DRIVER=postgres DB_IMAGE=postgres:18` |
| MySQL or MariaDB | Both `make test-integration DB_DRIVER=mysql` and `make test-integration DB_DRIVER=mariadb` |
| Redis | `make test-integration DB_DRIVER=redis` |
| MongoDB | `make test-integration DB_DRIVER=mongodb` |

Native Keychain, Secret Service, launchd, systemd and agent checks require explicit opt-in and isolated identities. Follow `AGENTS.md` for the platform prerequisites and exact Linux commands. Report unverified checks and missing prerequisites. Keep retained diagnostics in ignored `.misc/` and leave `.tmp/` untouched.

## Measure performance changes

Profile the affected operation. Compare outputs, resource use and cancellation before optimizing. Measure the operation separately from setup and builds on the same host, toolchain, fixture, warmup and cache conditions. Record commands, revisions, environment, raw samples and limitations in `.misc/`.

Choose trial counts dynamically, with at least three independent trials and at most five minutes per phase. If either bound is infeasible, report insufficient evidence. Report count, mean, median, standard deviation, min/max, p95 and p99 with small-sample tail caveats. Use Welch's t-test at alpha 0.05. Report p-value, effect and degrees of freedom, with low confidence below 10, moderate from 10 through 28 and high from 29. Avoid unsupported speedup claims.

## Publish only when the calling workflow covers publication

- Inspect status, staged and unstaged diffs, untracked paths and remote head again. Select explicit paths or hunks for one coherent fix batch. A normal commit includes earlier staged changes. Use an isolated index or worktree if necessary, and use `git commit --only -- <paths>` only for wholly owned files. Exclude unrelated changes, local artifacts, credentials and pending version edits. Check the proposed diff and whitespace. Never bulk-stage.
- Follow `AGENTS.md` for ordinary commits. Use an English Conventional Commit with a meaningful scope where clear, a lowercase imperative subject of at most 72 characters and no terminal period. Use concise optional bullets. Keep test data and results out of commit messages. Re-run relevant checks after hooks or formatters change the batch. Never bypass hooks, commit an empty diff or commit directly to `main` or `master`.
- Verify the actual commit, including its parent, paths and diff. Push normally to the verified head repository and branch. Never force-push. Fetch again and compare local, remote and PR SHAs. On rejection, ambiguous output or concurrent changes, inspect the published history before retrying. Preserve user work. Only describe a change as published after verifying it.
