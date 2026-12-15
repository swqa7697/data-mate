# Changelog

## [Unreleased]

## [2.0.0] - 2026-12-14

### Added

- Register Kilo Code, OpenCode, Hermes Agent, and Grok Build with `data-mate mcp start`.

### Changed

- The version 3 JSON reports from `mcp start`, `mcp stop` and `mcp status` now list all six clients, including those marked `unavailable`. Update strict validators of `agents[].name` to accept `kilo`, `opencode`, `hermes` and `grok` alongside `codex` and `claude`.
- Source builds now use Rust and Cargo. Install rustup and Perl, plus the Xcode Command Line Tools on macOS or `build-essential` and `libclang-dev` on Ubuntu. Prebuilt installations still use the same SQLite profiles and Tink credentials without migration.
- Store Cargo build artifacts in `.dev/target/` by default. `make uninstall PURGE=1` now removes this cache. `make clean` and `make uninstall` keep it.

## [1.1.0] - 2026-12-01

### Added

- Use `data-mate mcp autostart enable` in a production installation to prepare installed agents and start MCP at future macOS logins or Linux user-manager startups. `autostart disable` cancels future starts. Manual `mcp start` and `mcp stop` control the current session. Interactive Bash and zsh terminals show failed starts and recovery instructions.

### Changed

- `mcp status --json` and the lifecycle reports from `mcp start` and `mcp stop` now use version 3. The new `autostart` object reports the login registration and its outcome independently of current agent access.

## [1.0.1] - 2026-11-20

### Changed

- `db describe` samples up to 64 Redis key candidates across multiple scan pages and marks partial scans. It groups readable keys by type, shared prefix or explicit tag such as `{orders.prod:sync}:*` and shows up to three example names per group. UTF-8 namespaces can contain punctuation and Redis wildcard characters. Redis JSON descriptions now use version 2 and report sample counts and scan completion. Use `list_keys` to browse individual keys.
- Show a loading indicator while `db describe` fetches a connection description in an interactive terminal.
- Redis connections now accept accounts with write privileges and work on standalone services that restrict ACL inspection. The driver enforces read-only access and exposes only keys the account can read.

## [1.0.0] - 2026-11-19

### Added

- Add MongoDB 7.0+ connections through the `mongodb` driver, with the same direct, TLS, SSH and SOCKS5 routes, encrypted credentials, staged `db test` diagnostics and `db describe` as the other drivers. Each connection reaches one standalone server, replica-set member or `mongos` directly and names an account and its authentication database (default `admin`); the account's roles choose the reachable databases. Agents use `list_collections`, `describe_collection`, `find_documents` and `aggregate_documents` to browse authorized collections, inspect options, validators, views and indexes, and run bounded reads with Extended JSON filters and pipelines that return canonical Extended JSON documents. Each new pooled connection verifies that the server enforces authorization and that the account holds only read and monitoring privileges without access to credential collections; pipeline stages that write, unknown stages and server-side JavaScript are rejected.
- Add standalone Redis 7.0+ connections. Select a logical database, sample readable keys with `db describe`, and use `list_keys`, `describe_key`, and `read_key` to inspect and page through strings, hashes, lists, sets, sorted sets, and streams. Redis ACLs control key visibility and binary keys and values round-trip through MCP.
- Add MySQL 8.4+ and MariaDB 10.11+ connections through the `mysql` and `mariadb` drivers, with the same direct, TLS, SSH and SOCKS5 routes, encrypted credentials, staged `db test` diagnostics, `db describe` and MCP tools as PostgreSQL. A MySQL-family connection names a server account and no database: grants choose the reachable databases, which appear as schemas, and queries name tables as `database.table`. Accounts are audited for read-only grants across every role they can activate; sessions run in pinned, verified read-only transactions; cancellation stops server-side work; and results keep exact 64-bit, decimal and binary values. Catalog descriptions distinguish indexes on tables whose names differ only by case, report MariaDB function output parameters, and return the `ON UPDATE` timestamp expression for invisible columns.
- Default the connection port to the chosen driver's standard port and validate the driver as soon as it is entered.

### Changed

- Report the connection's `driver` in `list_tables`, `describe_table`, `list_objects`, `describe_object` and `db describe` results, and shape metadata for each database: PostgreSQL retains its existing metadata fields, while MySQL and MariaDB results use their own object kinds and table attributes. Identifier names may now be up to 64 characters.
- Recheck account privileges on the first pooled operation after 30 minutes of cached approval.
- Restrict PostgreSQL predefined role membership to approved read, monitoring, and reserved-connection roles. The audit checks table privileges reported by the server.

### Fixed

- Report PostgreSQL columns declared with a `NOT NULL` domain as non-nullable.
- Enforce configured metadata byte limits as catalog entries are read, including PostgreSQL table listings and database descriptions.

## [0.3.0] - 2026-10-20

### Added

- Expose each connection's current finite row, result-byte, and timeout limits through MCP `list_connections`. Guide agents to inspect limits before database operations and omit disabled limits.

### Changed

- Return up to 50,000 query rows by default and remove application size, complexity and metadata count caps. Default query execution time and result bytes to unlimited while retaining optional limits. Reset all previously saved execution limits, including custom values, to the new defaults; preserve subsequent user choices.

### Fixed

- Keep MCP sessions usable after tool failures, malformed requests, concurrent request saturation, cancellation, and response encoding failures. Preserve other in-flight calls and allow corrected requests through the same bridge without restarting the agent.

## [0.2.3] - 2026-10-03

### Added

- Add `db export` and `db import` to move connections through CSV files. Export writes nonsecret settings to an owner-only file, marking secrets a connection lacks as `<none>` without writing secret values; import accepts optional secrets in the file, prompts for missing ones, resolves existing aliases with `--on-conflict` or a prompt, supports `--ssh-enroll`, and validates and saves each row independently.

### Changed

- Check connections concurrently in `db test` through one service request, showing each connection immediately in `db list` order with an animated terminal indicator until its result arrives; preserve redirected output, JSON and exit codes.

### Fixed

- Allow custom MCP client settings and explicitly reenabled Codex registrations without reporting registration conflicts; preserve user settings during status and start and retain modified registrations during uninstall.
- Stop intermittently disconnecting MCP clients that send up to sixteen concurrent tool calls, or reuse a request ID, immediately after receiving a response.

## [0.2.2] - 2026-09-27

### Added

- Add automatic GNOME Keyring setup and unlocking through hidden terminal prompts, including over SSH, for credential-dependent commands and confirmed purge. Confirm new keyring passwords, retry incorrect passwords, and resume the original command without reentering connection details; preserve existing keyrings and encrypted credentials, with no credential migration.

### Fixed

- Fix Linux credential access after a GNOME Keyring restart by unlocking before validating saved keyset identity and accepting GNOME's added schema metadata.

## [0.2.1] - 2026-09-27

### Changed

- Simplify installation, reinstall, updates and uninstall into retryable file operations with atomic executable replacement; preserve existing directory permissions, directory and shell-config symlinks, and saved credentials without manual repairs or cleanup helpers.
- Honor standard HTTPS proxy settings for release downloads while verifying checksums and publisher signatures before execution; report shell setup conflicts as warnings without undoing installation.

### Fixed

- Allow fresh installation and unused-installation removal without a service manager or credential store; preserve retry state when actual service, registration or keyset cleanup fails.
- Fix the piped installer's cleanup trap so a failed download or install retains the original error instead of reporting an unbound staging variable.

## [0.2.0] - 2026-09-27

### Added

- Add Linux x86_64 support for Ubuntu 24.04+ user sessions, with Secret Service credential storage (including running services without activation files), systemd service lifecycle, signed installation and upgrades, and complete uninstall/purge; retain existing CLI/MCP behavior and make zsh optional on Linux.
- Add `list_objects` and `describe_object` MCP tools for routine source, enum and other type details (including arrays and table-row types), and sequence configuration; expand table descriptions with defaults, indexes, constraints, triggers, view definitions, and row-security policies without evaluating stored expressions.
- Add `db describe [alias]` with an interactive profile picker, compact color-grouped grids of unquoted enums, tables, views, sequences, indexes, and functions under application schemas, and automatic terminal paging (`--no-pager` to bypass). Exclude system schemas, retain extension objects in application schemas, use singular legend labels including Schema, provide plain group headings without color and complete versioned `--json` metadata, and fail clearly when complete results exceed catalog, byte, or timeout limits.

### Changed

- Simplify `data-mate version` output by omitting the commit hash and showing `(dirty)` only for dirty builds.
- Require a live read-only account check before saving every connection addition/edit and before using a newly opened pool; reuse approval only while physical connections remain, and make `db test` always check fresh privileges. Failed saves preserve existing profiles and credentials.
- Allow system-catalog reads, application and extension routines, `SHOW`, and `EXPLAIN` of read queries; keep schema-qualified table names, read-only transactions, and resource limits. Return catalog-visible definitions and relationships independently of row-access grants.
- Show one `PASS` or `FAIL` summary per connection in `db test`, with details only for failed checks and green/red terminal status labels that honor `NO_COLOR`; preserve plain redirected output and complete JSON diagnostics.

### Removed

- Remove configurable database scope, its CLI command and flags, saved profile fields, output labels, and filtering. PostgreSQL privileges now determine data access; schema qualification and read-only enforcement remain. Old profiles must be removed with the previous executable and recreated with credentials after upgrading; no automatic migration is provided.

### Fixed

- Remove recorded installation artifacts during uninstall even after edits, replacement, permission changes, or filesystem device renumbering; preserve unrelated files and symlink targets, and report the path when cleanup fails.

## [0.1.1] - 2026-09-25

### Fixed

- Prevent installation and upgrades from failing on an additional online notarization lookup; retain checksum and pinned publisher-signature verification, release notarization, and macOS security enforcement.

## [0.1.0] - 2026-09-25

### Added

- Add a checkout-local macOS Apple Silicon CLI with help, build-version reporting, a separate `.dev/data-mate/` data root beside `.dev/bin/data-mate`, and executable-relative root discovery.
- Add Make commands for local installation, atomic rebuilds, formatting, linting, and isolated unit and race tests, plus dependency-only `make setup` and optional `VERBOSE=1` setup/build diagnostics. Installation initializes nonsecret state and publishes executables under lifecycle locking; rebuilding reports when the service needs an explicit restart. `make clean` delegates to uninstall with purge disabled.
- Add strict nonsecret connection profiles with validated scopes, transport settings, resource limits, and atomic SQLite persistence shared with encrypted credential records.
- Add Tink AES-256-GCM credential bundles backed by one macOS Keychain keyset per installation, with authenticated connection binding, durable encryption accounting, atomic updates, and recoverable initialization and purge. The persistent service retains its unlocked keyset so ordinary connection saves require no further Keychain access.
- Add interactive and scripted `db add`, `db edit`, `db remove`/`rm`, and `db list`/`ls`, with nonsecret previews, default-No confirmation, cancellation before submission without saved changes, and versioned JSON listing. Confirmed changes use a private management service; listing and previews remain passive.
- Add password and credential input through stdin, explicit secret preservation/clearing, and saved scope, TLS, SSH, proxy, and query-limit settings without opening database connections.
- Add internal PostgreSQL direct and verified TLS connections, read-only transactions, scoped catalog pagination and table descriptions, bounded connection pools, and redacted diagnostics. Metadata lists readable relations, including those accessible through column-level SELECT grants, and reports actual types without support flags.
- Add bounded PostgreSQL read queries through an operator-managed read-only account and read-only transactions. A small guard checks statement kind and directly referenced relation scope while PostgreSQL enforces privileges and query semantics, including views, arrays, enums, custom types, generated columns, windows, and recursive CTEs. Queries accept JSON value arrays as parameters and return structured array results or PostgreSQL text fallbacks for other types, with fresh authorization checks, row and byte limits, cancellation cleanup, and distinct write, permission, and query errors with safe SQLSTATE values. The default timeout is 60 seconds, configurable up to five minutes, with up to eight connections per profile.
- Add SSH password/imported-key and SOCKS5 routes with optional verified TLS, remote database DNS, bounded cancellation, and interactive `db add/edit --ssh-enroll` fingerprint confirmation with strict host-key pinning.
- Add interactive, searchable `db scope` with lazy catalog pages, exact scripted scope replacement, and confirmation that waits for existing database work to finish.
- Add staged `db test [alias]` diagnostics with versioned JSON, safe errors, shared service-owned credential access, a `read_only` transaction check, and continued testing after individual connection failures.
- Add opt-in, isolated Docker integration checks for PostgreSQL 16 and 18 through `make test-integration`.
- Add `mcp start`, `mcp stop`, and passive `mcp status` with versioned JSON, a shared first-wins launchd service slot across development and production, verified service identity, bounded readiness and shutdown, and profile reload handling. Management-only startup keeps agent access disabled until `mcp start`; status reports MCP enablement, keyset availability, and a blocking installation owner separately.
- Add four read-only MCP tools and an authenticated stdio bridge, with strict schemas, scoped metadata, shared query authorization, bounded payloads, cancellation, and redacted errors. Each session accepts up to 16 concurrent requests; shared admission allows 32 active operations and 128 waiters with a 60-second queue deadline.
- Add automatic user-scope Codex/Claude registration after service readiness, passive per-agent status, conflict preservation, and recoverable ownership records that retain exact agent configuration locations for cleanup; partial registration failures keep the service available.
- Add ownership-checked uninstall with credential-preserving reinstall, explicit `PURGE=1` exact-key cleanup, lifecycle serialization, interruption recovery and retained cleanup helpers on failure. Purge removes the empty `.dev` directory, including on retries, while preserving unrelated files and symlinks.
- Add standalone signed/notarized macOS 15+ Apple Silicon installation at a fixed per-user root, verified stable-release `upgrade`/`update`, recoverable publication, and production `uninstall` with credential retention or explicit `--purge` cleanup. Release bootstrap availability begins with the first stable publication.
- Add passive Bash/zsh command and connection-alias completion, owned shell activation with `--no-shell` opt-out, and preservation of unrelated startup-file content. Development retains root overrides and uses Make for installation and cleanup.
