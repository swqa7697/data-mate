# Data Mate — Technical Design

## 1. Purpose and scope

Data Mate makes saved database connections available to independently launched terminal agents through a local, read-only MCP service. Users manage connections and visibility in the terminal; agents discover database structure and query permitted data without receiving connection credentials.

This document defines the implemented architecture and technical contracts for Tink, SQLite, and centralized service-owned credential access, plus the distribution contracts in section 13. The [PRD](PRD.md) defines product requirements, the [README](../README.md) documents implemented setup and usage, and the [changelog](../CHANGELOG.md) records user-visible changes. Implementation plans and validation evidence belong in ignored `.misc`, not in this design. Compatibility with published distribution contracts is required; obsolete development-only vault state must be reported without silently deleting it.

The supported platforms are macOS 15+ on Apple Silicon and Linux x86_64 with glibc 2.39+ (Ubuntu 24.04+), with one Go executable installed in the checkout's `.dev`. Agent adapters support Codex and Claude Code. Database drivers support PostgreSQL 16 or later, MySQL 8.4 or later, MariaDB 10.11 or later, standalone Redis 7.0 or later, and MongoDB 7.0 or later through a direct connection to one standalone server, replica-set member or `mongos`, without per-major semantic manifests. PostgreSQL SQL syntax follows the pinned native parser version. The integration matrix is PostgreSQL 16 and 18, MySQL 8.4 and 9.7, MariaDB 10.11 and 12.3, Redis 7.0 and 8.10, and MongoDB 7.0 and 9.0.

Production distribution, explicit upgrades, terminal uninstall, shell completion, and development/production service exclusion are implemented under section 13. macOS distribution is published. Linux distribution becomes publicly available when a release containing its signed artifacts passes the existing acceptance gates. Further database drivers, unattended updates, credential export, and key rotation remain deferred. Linux uses Secret Service without changing credential encryption. Windows and Intel macOS are outside the product scope. There is no GUI, Electron runtime, cloud service, account system, model API integration, agent launcher, database mutation tool, database migration runner, query history, telemetry, or plugin loader. SQLite stores Data Mate's own state only; Data Mate does not manage database users or change server permissions.

The design follows these principles:

- One background service per installation owns credential access, profile mutations, and shared database operations; MCP exposure is explicitly enabled.
- SQLite stores nonsecret profiles and encrypted credential bundles in separate records; one Tink keyset lives in OS secure storage.
- Tink owns encryption, nonce generation, authentication, and ciphertext/keyset formats. Data Mate owns input validation, context binding, persistence, and lifecycle policy.
- Query and metadata tools use the database's own privileges for application-data access. Drivers restrict SQL statement kinds, Redis commands and MongoDB aggregation stages.
- Resources, cancellation, ownership, and partial failures have explicit bounds and outcomes.
- The normal workflow is add a connection, start MCP, and launch an agent normally.

## 2. Architecture

```mermaid
flowchart LR
    User[Terminal user] --> CLI[Data Mate CLI]
    CLI -->|Private management socket| Service[Background Go service]
    CLI --> Lifecycle[Service lifecycle and agent registration]
    CLI -->|Passive nonsecret reads| Store[(SQLite state)]
    Keychain[OS secure storage: one Tink keyset] -->|Load at unlock| Service
    Agent[Codex or Claude Code] -->|MCP over stdio| Bridge[Data Mate bridge]
    Bridge -->|MCP socket when enabled| Service
    Service --> Vault[Tink credential encryption]
    Vault --> Store
    Service --> Store
    Service --> Driver[Driver router, shared pools and read-only operations]
    Driver -->|Direct, SSH, or SOCKS5; optional TLS| DB[(PostgreSQL, MySQL, MariaDB, Redis or MongoDB)]
```

The binary has three process roles:

| Role             | Responsibility                                                                                           |
| ---------------- | -------------------------------------------------------------------------------------------------------- |
| User CLI         | Forms, confirmed management requests, passive nonsecret reads, agent registration, and service lifecycle |
| Internal service | Profile mutations, OS keyset access, Tink encryption, CLI database operations, and enabled MCP sessions  |
| Internal bridge  | Relay MCP bytes between agent stdio and the service socket                                               |

Development agent registration invokes `data-mate mcp bridge --root <absolute-root>`. Production registration omits `--root` and uses the fixed installation described in section 13.2. A private service entry point runs under launchd on macOS or systemd on Linux. It starts in management-only mode. An explicit `mcp start` or an authorized production login task can then enable MCP. These internal commands require no separate user setup. The bridge has no database connection, keyset, or management API. Each bridge creates one socket connection and an independent MCP session. Stdout carries protocol messages only; diagnostics use stderr.

The service listens on a Unix domain socket in an owner-checked private directory. Directory/socket permissions and native peer UID/PID checks authenticate local peers before MCP begins. A bounded identity preamble precedes the SDK transport; agents see only MCP messages. The service uses the pinned Go MCP SDK for initialized protocol handling, tool dispatch, cancellation, and session shutdown.

### Package boundaries

| Location                                            | Responsibility                                                                                      |
| --------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| `cmd/data-mate`, `internal/cli`                     | Entry point, commands, forms, output, and exit contracts                                            |
| `internal/config`                                   | Profile validation, revisions, SQLite transactions/schema, paths, ownership, and locks              |
| `internal/contracts`                                | Strict public JSON schemas, decoding, examples, and safe error codes                                |
| `internal/vault`                                    | Tink credential encryption, authenticated context, keyset lifecycle, and OS key providers           |
| `internal/database`                                 | Driver boundary, router, shared bounds, budgets, diagnostics traces and parameter decoding          |
| `internal/database/pool`                            | Admission, lazy per-profile pools, account approval, cursor authentication and invalidation         |
| `internal/database/postgres`                        | PostgreSQL connections, catalogs, read-only transactions, execution, and codecs                     |
| `internal/database/postgres/sqlguard`               | Bounded statement-kind, relation-reference and explicit-routine checks                              |
| `internal/database/mysql`                           | MySQL and MariaDB connections, account audit, catalogs, sessions, execution, and codecs             |
| `internal/database/redis`                           | Redis sessions, command allowlist, key discovery, binary-safe values, and paged reads               |
| `internal/database/mongodb`                         | MongoDB OP_MSG sessions, SCRAM, privilege audit, collection catalogs, guarded reads, and codecs     |
| `internal/database/mysql/sqlguard`                  | Bounded MySQL-dialect lexer and statement-kind checks                                               |
| `internal/transport`                                | Direct, TLS, SSH, and SOCKS5 connection paths and owned SSH host pins                               |
| `internal/service`                                  | Lifecycle, identity, separate management/MCP listeners, profile mutations, and request coordination |
| `internal/mcp`                                      | Tool handlers, session framing/admission, and stdio bridge                                          |
| `internal/agent`                                    | Client detection, registration inspection, and ownership-safe mutation                              |
| `internal/devtools`, `scripts`, `.github/workflows` | Developer commands, regression harnesses, and CI                                                    |

Concrete packages implement most behavior. Interfaces represent external seams: the database driver, key provider, lifecycle/client operations, and dialing. Each driver implements `database.Operations` for profile and access validation, diagnostics, and CLI description. SQL drivers implement `RelationalOperations` for catalog and query tools. Redis implements `KeyOperations` for key discovery, metadata, and value reads. MongoDB implements `DocumentOperations` for collection listing and description, `find`, and `aggregate`. An incompatible tool returns `QUERY_UNSUPPORTED` before connection checkout. A `database.Router` dispatches each operation on the profile's driver and implements the service-facing `database.Driver`, whose invalidation and close reach one shared `pool.Registry`, so admission, pool and cursor bounds span all drivers. Object pages and descriptions are driver-shaped documents marshaled unchanged by callers. Callers hold the profile state lease until driver cleanup and result preparation finish. Credentials travel only through private in-memory access snapshots.

Agent adapters own compatibility and registration, not database policy. Catalog visibility and query semantics remain driver-aware. Additional drivers must satisfy the credential, visibility, cancellation, and read-only contracts; there is no universal query language or dynamic plugin framework.

Implementation dependencies are pinned in [go.mod](../go.mod) and `go.sum`. The implementation uses pinned `github.com/tink-crypto/tink-go/v2` and `github.com/mattn/go-sqlite3` alongside the CLI, MCP, PostgreSQL, MySQL (`github.com/go-sql-driver/mysql`), MongoDB, and transport dependencies. MongoDB uses only the `bson` package of `go.mongodb.org/mongo-driver/v2`, with `github.com/xdg-go/scram` and `github.com/xdg-go/stringprep` for authentication; its wire client is Data Mate's own, and no other mongo-driver package is imported except `x/bsonx/bsoncore`, the BSON core that `bson` itself uses and that has no network code. Tink provides credential cryptography; the standard library handles JSON, filesystem/process primitives, and non-credential hashing where suitable. Native Keychain access and the PostgreSQL parser require cgo and the macOS SDK. OS adapter selection and native validation are specified in section 6.3.

## 3. CLI contract

During development, `make dev ARGS="..."` invokes the installed binary with the checkout's absolute `.dev/data-mate` data root.

The table below describes implemented commands. Section 13.1 defines production command availability and completion.

| Command                              | Behavior                                                                        |
| ------------------------------------ | ------------------------------------------------------------------------------- |
| `db add [options]`                   | Collect a connection, preview nonsecret settings, confirm, and save             |
| `db edit [alias]`                    | Select a connection when omitted; edit, preview, confirm, and save              |
| `db remove [alias]`, `db rm [alias]` | Confirm removal of a profile and its credentials                                |
| `db list`, `db ls`                   | Show aliases, driver, endpoint, and database                                    |
| `db describe [alias]`                | Describe a catalog or summarize a Redis keyspace sample                    |
| `db test [alias]`                    | Diagnose one connection, or all concurrently in one request when omitted        |
| `db export <file.csv>`               | Write settings and secret-presence markers, never secrets, to an owner-only CSV |
| `db import <file.csv>`               | Add, skip, or update connections from a CSV; prompt for missing secrets         |
| `mcp start`                          | Start or reuse the service, then ensure supported-agent registrations           |
| `mcp stop`                           | Stop the service and sessions; preserve profiles and registrations              |
| `mcp status`                         | Report service readiness, client registrations, login autostart and its outcome |
| `mcp autostart enable\|disable`         | Configure login startup in production while preserving current MCP access        |
| `upgrade`, `update`                  | Install the latest verified stable release in production; development uses Make |
| `help`, `version`                    | Show usage or build version                                                     |

Confirmed profile changes start or reuse the management-only service without exposing MCP or registering agents. `db test`, `db describe`, `db import`, and `db export` of credentialed connections also use that service. Listing and previews remain passive nonsecret reads. Users authorize agent access with `mcp start` or opt into automatic enablement at future user logins.

### 3.1 Forms and credential input

The basic add form asks for driver, alias, host, port, database, username, and password, in that order. PostgreSQL is the default driver, and the port defaults to the chosen driver's standard port: 5432 for PostgreSQL, 3306 for MySQL and MariaDB, 6379 for Redis, and 27017 for MongoDB. Redis accepts a canonical decimal logical database index in `--database`, defaulting to 0. MongoDB takes its authentication database in `--database`, defaulting to `admin`; the name is validated, labelled `Authentication database` in the form and preview and `auth_database=` in `db list`, and is never presented as a reachable-database scope. Changing driver clears an incompatible database name or index: changing to MongoDB without `--database` sets `admin`, and changing away from MongoDB discards it. A driver is validated as soon as it is entered. MySQL-family profiles skip the database prompt and reject `--database`; a driver change drops the database (to MySQL or MariaDB) or requires one (to PostgreSQL), and a port still at the previous driver's default follows the change. Username remains visible; secret input is hidden. Advanced flags enable their corresponding transport fields. Aliases are unique and editable; stable connection IDs survive renames.

Previews show only nonsecret settings and whether a secret is configured or changing. Blank edit fields preserve existing values; keeping and clearing a secret are separate actions. Confirmations default to No. Ctrl-C during the form or negative confirmation exits 130 without publishing a connection change. Cancellation after submission follows the transaction-outcome rules below. Omitted edit/remove aliases use selection by number or exact alias.

Listing and previews use ownership-checked read-only SQLite access without initializing state or accessing Keychain. After confirmation, terminal modes are restored before the CLI starts/reuses the service and submits the mutation. The service compares the preview revision with the current revision, including a change generation covering credential edits; a stale preview requires a fresh review. Invalid configuration remains untouched. Every confirmed add/edit validates the candidate account through a fresh connection before publication; SSH enrollment additionally probes and confirms the host fingerprint.

Scripts supply complete required fields and `--yes`. Non-TTY commands report missing input rather than prompt. Add requires explicit password input or `--passwordless`. MongoDB authenticates with SCRAM-SHA-256 only, so a MongoDB profile without a password fails the `authentication` stage of live validation. Secret input modes are mutually exclusive and cannot also drive a form:

| Input                 | Contract                                                                                                                    |
| --------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `--password-stdin`    | One UTF-8 password line; remove only one terminal LF or CRLF, preserving other whitespace                                   |
| `--credentials-stdin` | One strict bounded JSON object with optional `password`, `ssh_password`, `ssh_key_passphrase`, and `proxy_password` strings |

Both modes require `--yes`; each secret is limited to 128 KiB. Secrets are never accepted as command-line values or in credential-bearing URLs. `db import` additionally reads secrets from its CSV credential cells and prompts for missing ones with hidden input (section 3.3). The [credential input schema](../internal/contracts/schemas/credentials-input.json) defines the JSON object.

Omitted edit secrets remain unchanged. `--clear-password`, `--clear-ssh-password`, `--clear-ssh-key-passphrase`, and `--clear-proxy-password` clear individual secrets. `--clear-ssh` and `--clear-proxy` clear both transport settings and their secrets. SSH key files are read once by the CLI and submitted as bounded secret bytes for encryption; their source files remain untouched. A missing bundle can be repaired by explicitly supplying credentials for all configured transports. Missing keysets or corrupt persistent state are never silently recreated.

Advanced options include `--tls`, `--tls-ca`, `--ssh-host`, `--ssh-port`, `--ssh-user`, `--ssh-key-file`, `--ssh-enroll`, `--proxy`, and `--proxy-user`. TLS, SSH, and SOCKS5 are off by default. `--tls=false` clears the CA path; enabling TLS preserves an omitted existing CA field. Transport rules are specified in section 8. Limits use `--query-timeout` in whole milliseconds from `0ms` to PostgreSQL's `2147483647ms` maximum, positive `--max-rows`, and nonnegative `--max-result-bytes`. Zero timeout/bytes disables the application limit.

A profile and its encrypted bundle are removed in the same SQLite transaction. They are either both removed or both preserved. If a reply is lost after commit, report that the outcome is unknown and require a fresh state read before retrying; do not imply rollback or automatically replay the mutation.

### 3.2 Diagnostics and output

`db describe [alias] [--json] [--no-pager]` selects one saved profile, using the existing terminal picker when the alias is omitted; noninteractive callers must supply an alias. It starts or reuses management-only service access without enabling MCP. The private `describe` request binds profile ID, alias and expected store revision; check the revision again under the database-work lease. The driver's `DescribeDatabase` operation prepares the catalog under that same snapshot, and finishes driver cleanup before releasing the lease or writing output.

PostgreSQL descriptions show catalog-visible application schemas, including empty schemas, enums, sequences, relations of the supported kinds, ordinary and partitioned indexes (including constraint-backed indexes), and ordinary and window functions. Exclude procedures and aggregates; deduplicate functions by name within each schema before applying result limits. Exclude `information_schema` and every schema prefixed `pg_` within the catalog SQL before fetching results or applying limits; retain extension objects in application schemas. Share relation-kind selection with existing tools; do not impose schema USAGE or object privilege filters on metadata. One ordered catalog statement preserves empty schemas with a left join and C-collated schema/name/kind ordering. This application-only presentation does not change MCP catalog access. For MySQL and MariaDB, each schema is a visible application database (excluding `information_schema`, `mysql`, `performance_schema` and `sys`), enums are absent, sequences exist only on MariaDB, and index entries carry their table because index names are unique only per table; human output prints them as `table.index`. For MongoDB, each schema is a database the account is authorized to list, excluding `admin`, `local` and `config`. Its tables are collections, views and time-series collections with kinds `collection`, `view`, `timeseries` or `other`, excluding `system.*` names, and its index entries carry their collection. No documents are read.

Human output shows unquoted database/schema/object names, escaping control and nonprinting characters without losing printable Unicode or punctuation. Under each schema, group names into enums, tables (including partitioned/foreign), views (including materialized), sequences, indexes, and functions, in that order; omit empty groups and show empty catalogs/schemas explicitly. Each group uses an alphabetically ordered row-major grid with per-column display-cell widths, two-space gutters and indentation, and as many columns as fit stdout's terminal width (80 columns when unavailable). Preserve long names in a single column rather than truncating. Terminal stdout uses magenta, green, cyan, yellow, blue, and red respectively. Schema headings use bold default foreground. One compact legend uses matching styles and singular labels: Schema, Enum, Table, View, Sequence, Index, Function; plain output uses a heading per group. MongoDB uses the labels Collection, View and Index, and lists time-series and other collections under Collections. Any present `NO_COLOR` value disables color, independently of stdin.

After driver cleanup, lease release, and management-client closure, interactive human output uses `/usr/bin/less -R -F -X` with controlled options, disabled personal key bindings/history, and no shell execution. Short output returns immediately; longer output supports scrolling, searching and normal successful quit. `--no-pager`, JSON, or redirected stdin/stdout bypass paging. Failure to start the pager falls back to direct output; cancellation reaps the child, restores terminal state, and exits 130. Successful early quit tolerates a closed input pipe.

The relational version-1 JSON envelope contains `version`, `alias`, `driver`, `database` (PostgreSQL only), and `schemas`; each schema contains `name`, `tables` (entries with `name` and exact relation `kind`, including views), plus `enums`, `sequences`, `indexes` (with an optional `table`), and `functions` (entries with `name`, without function signatures). Catalog collections are arrays even when empty. The exact contract is `db-describe.output.json`. MongoDB uses the same envelope without `database`, and its collection names may reach 255 characters.

Redis returns a version-2 envelope with `alias`, `driver`, `database` and a `keyspace` summary. Start at cursor zero and issue at most eight `SCAN cursor COUNT n` calls in the selected database. The candidate budget is the smaller of 64 and the profile row limit. For each call, use the smaller of 16 and the remaining budget for `n`. Each raw candidate consumes one slot, including duplicates and inaccessible keys. Once the budget is exhausted, leave any surplus candidates in that reply unexamined. Skip duplicates and use the type and value-read checks from `list_keys` before including a key. Follow nonzero cursors even after empty pages while both budgets allow. Set `scan_complete` to true only when every candidate in the final reply was examined and its cursor was zero. In human output, indicate when the scan was partial.

Count distinct readable keys in `observed_keys`. Each entry in `groups` has a Redis `type` and a sample `count`. A nonempty leading `{tag}:` is an explicit namespace even for one observed key. It may contain colons. Otherwise use the first nonempty segment before the first colon when at least two distinct readable keys share it. Only the prefix must be valid UTF-8 to travel in the string-valued `list_keys` pattern. Keep the suffix byte-exact and accept namespaces of any length within the existing reply and profile budgets. Escape Redis glob metacharacters in the literal prefix before appending `:*`. Group other keys by type. For each group, including those with a pattern, include its first three distinct readable names in `examples`, or all its names if fewer. Encode names with the Redis key codec and cap each at 96 raw bytes. Preserve UTF-8 character boundaries when shortening text. Mark shortened examples with `truncated: true`. Emit an empty group array when the sample contains no readable keys. To browse individual keys, clients can page through `list_keys` with an optional pattern until the cursor is null, including across empty pages.

In interactive human output, show the same pending indicator as `db test` while fetching a description, and clear it before presenting the result. JSON and redirected output contain only the requested result.

Relational descriptions have no application schema/object count cap. A positive profile byte cap or execution timeout still applies. The byte cap measures the JSON description, without an MCP compatibility envelope. Exceeding an enabled size limit returns `RESOURCE_LIMIT`, never successful truncation. Connection, credential, timeout, cancellation, stale-selection and configuration failures follow existing safe error/exit contracts and print no partial description to stdout. Catalog descriptions omit application rows, columns, enum values, definitions and row counts. The Redis summary counts only readable keys in the sample.

`db test` submits the selected profiles in one management request. The service unlocks an existing keyset at most once before any check starts, then checks the profiles concurrently, with at most sixteen diagnostics running across the service. Each profile has its own deadline, starting after preparation and once it holds a diagnostic slot, that includes lease acquisition and vault access. Each result records reached `config`, `vault`, `dial`, `authentication`, `version`, and `read_only` stages. Dial includes the route and TLS handshake; an observed PostgreSQL authentication exchange, or a received MySQL-family greeting followed by any TLS verification, distinguishes authentication failures. Diagnostics use a fresh short-lived connection. SQL drivers verify the authenticated identity, read-only transaction state and account privileges. Redis authenticates with the configured username and password, verifies the server version and standalone mode, and selects the configured database at the `read_only` stage. The driver enforces its command allowlist on that session. MongoDB counts the route, TLS and `hello` exchange as `dial`, and fails an unsupported topology or wire version at `version` before sending credentials; `authentication` covers SCRAM-SHA-256 and the identity check, `version` reads `buildInfo`, and `read_only` runs the privilege audit and authorization-enforcement probe (section 9.7). Diagnostics read no application data and run independently of pool approval. Where the driver audits account privileges, the result describes those privileges at the time of the check.

The terminal `stage` and `ok` fields summarize each result. A failed stage includes a safe error object; later stages are omitted. Ordinary per-profile failures are results and never delay other profiles. Invalid profile state and unknown aliases fail before output because no validated selection exists. Cancellation, a profile changed or removed during the batch, or an undeliverable result stops the command: completed human rows remain, pending rows are omitted, and JSON prints nothing. The service reports each result only after releasing its state lease. Diagnostics run through the management service and may unlock an existing keyset, but do not create or repair secrets, keysets, or database grants.

Human `db test` output prints one `alias  PASS` or `alias  FAIL` summary per connection in alias order, followed only by failed checks as indented `stage: CODE: message` lines. Successful check details are omitted. When stdout is a terminal and `TERM` is set and not `dumb`, every selected connection appears immediately with an animated indicator that its summary replaces when the result arrives. A window starting at the first pending row is redrawn in place within the terminal height, while completed rows above it scroll normally. Keyring prompts clear the window and pause redrawing while they own the terminal. Otherwise, each row is written once it and all earlier rows complete, so redirected output matches a sequential run. The indicator is uncolored and still animates when `NO_COLOR` is set. Only the status labels are colored: green for `PASS`, red for `FAIL`, when stdout is a terminal and `NO_COLOR` is absent. Color detection is independent of stdin; any present `NO_COLOR` value, including an empty value, disables color. Redirected output remains plain text. JSON retains all reached stages.

Human previews honor `NO_COLOR`; machine output has no color. `db list`, `db test`, `db describe`, and public MCP lifecycle commands support `--json`. The lifecycle v3 report includes `state`, `agents`, `mcp_enabled`, `keyset_state` and `autostart`. The configure commands return a v1 envelope containing just `version` and `autostart`. See the [command schemas](../internal/contracts/schemas). Diagnostics use stderr. Exit codes are 0 for success, 1 for operational failure, 2 for invalid usage/configuration, and 130 for cancellation. A test batch exits nonzero if any profile fails.

### 3.3 Connection import and export

`db export <file.csv>` writes every saved connection, sorted by alias, as one CSV row under this header:

`alias,driver,host,port,database,username,tls,tls_ca,ssh_host,ssh_port,ssh_user,ssh_auth,proxy,proxy_user,query_timeout,max_rows,max_result_bytes,password,ssh_key_file,ssh_password,ssh_key_passphrase,proxy_password`

Setting columns hold nonsecret profile fields: `tls` is `true` or `false`, `proxy` is `socks5://host:port`, and `query_timeout` is whole milliseconds such as `60000ms`. Credential columns never contain secret values. A credential column applies when the connection uses that secret: `password` always, `ssh_password` or `ssh_key_passphrase` by SSH authentication, and `proxy_password` with a proxy username. In an applicable cell, `<none>` records that the secret is absent and an empty cell records that a saved secret was withheld. `ssh_key_file` is always empty because the key's source path is not stored. Connections without a credential bundle are marked without contacting the service. Otherwise export sends one `credential-presence` request bound to the previewed revision (section 4.4), which may unlock the keyset once; a profile whose bundle is missing keeps empty cells.

Export creates a new owner-only (0600) file without following symlinks. An existing path requires terminal confirmation (default No) or `--yes`, settled before any keyring prompt; without either, export exits 2. Replacement writes and syncs a temporary sibling file, then renames it over the path. Output reports the connection count without echoing the path.

`db import <file.csv>` reads a regular UTF-8 file of at most 8 MiB, ignoring a leading byte-order mark. The header may name any subset of the export columns in any order; `alias`, `host`, and `username` columns and values are required. PostgreSQL rows also require a `database` value; MySQL and MariaDB rows leave it empty or omit the column. Redis rows use the logical index with a default of 0, and MongoDB rows use the authentication database with a default of `admin`. Unknown or duplicate columns, malformed records, more than 128 rows, repeated aliases, and invalid cells exit 2 before prompting, key access, or state changes. Diagnostics name lines and fixed column names, never cell values. Setting cells follow the rules of the matching `db add` flags; empty setting cells use add defaults, and integers are decimal. A credential cell holds a secret, `<none>` (store that secret as empty), or nothing (not supplied); a secret that is literally `<none>` must be entered at the prompt. `ssh_key_file` takes an absolute path read like `--ssh-key-file`; `ssh_auth=key` or a key file selects SSH key authentication. Data Mate neither checks nor modifies the CSV; protecting a file that contains secrets is the user's responsibility.

Existing aliases require a policy, and there is no default. `--on-conflict stop` exits 2 and `skip` leaves those connections untouched. With `update`, each row is authoritative for that connection's nonsecret settings and keeps its ID. Saved secrets are kept unless the row supplies a value or `<none>`, and secrets for transport the row no longer uses are cleared. A row matching the saved profile without credential cells is reported unchanged and not submitted. Without the flag, a terminal asks for `stop`, `skip`, or `update` and re-asks on any other answer; `stop` exits 130. A noninteractive import with existing aliases exits 2 and lists them.

New rows require the secrets `db add` requires; update rows require only secrets newly needed by changed transport. Empty required cells are prompted in file order with hidden input labelled by alias, and a blank answer stores no secret. SSH key authentication without a key file asks for the path. When a row supplies a new key and leaves `ssh_key_passphrase` empty, a terminal import without `--yes` asks for the passphrase; otherwise the key is stored without one. Without a terminal, any missing required secret exits 2. `--ssh-enroll` requires a terminal and cannot be combined with `--yes`; it probes and confirms each distinct SSH endpoint once and attaches that pin to every submitted row using it. Added and updated rows are previewed like add/edit, and one confirmation (default No) covers the import unless `--yes` is given.

After confirmation, rows are saved in file order, each as its own `mutate` request with its own live account validation and mutation budget. Before each request, the CLI rereads the passive snapshot and requires the revision published by the previous row, so a concurrent change stops the import instead of being saved over unreviewed state. Stdout prints `alias  added`, `updated`, `unchanged`, or `skipped` per row, or `alias  FAIL  CODE: message` when validation rejects a row without publishing; later rows still run. Cancellation, revision changes, keyring or service failures, and uncertain publication stop the import, omit later rows, and report on stderr that the remaining connections were not attempted. Import exits 0 when no row failed, 1 when a row failed or the import stopped, 2 for invalid input, and 130 for cancellation. Formula prefixes are not escaped for spreadsheets because escaping would break the round trip.

## 4. Agent integration and service lifecycle

### 4.1 Registration and ownership

`mcp start` ensures a user-level stdio registration for each installed supported client after service readiness. Production `mcp autostart enable` performs the same registration from the configuring CLI before installing its login task. Each adapter detects its client, inspects existing configuration, adds an absent entry, and verifies the result. Client writes use argument arrays with no shell interpolation. The implemented development registrations are:

```text
codex mcp add <registration-name> -- <absolute-binary> mcp bridge --root <absolute-root>
claude mcp add --transport stdio --scope user <registration-name> -- <absolute-binary> mcp bridge --root <absolute-root>
```

The development registration name is `data-mate-dev-<root-hash>`, using the first 16 hexadecimal characters of the canonical root digest. Absolute binary/root paths isolate checkouts. Production registrations use `data-mate` and omit `--root` as specified in section 13.2. Start output identifies the registration and root. New agent sessions load the registration; existing sessions may need their normal reconnect or restart. Native approval, trust, sandbox, managed policy, and project overrides remain the client's responsibility.

Inspection reads Codex TOML and Claude user-scope JSON directly, without invoking client health checks. Codex uses `$CODEX_HOME/config.toml` or `~/.codex/config.toml`; Claude uses `$CLAUDE_CONFIG_DIR/.claude.json` or `~/.claude.json`. Overrides must be absolute. Reads are capped at 4 MiB and reject unsafe files, duplicate keys, and unsupported layouts. Only absolute PATH directories participate in detection and child PATH. Registration subprocesses run from `/` with eight-second and 64-KiB output bounds; their output is discarded.

`registrations.json` binds its version, installation UUID, full root/digest, client/config location, name, expected command/arguments, canonical entry fingerprint, and intent/owned phase. Add intent is durable before the client write. A retry reconciles an interrupted add when the launch command and arguments match (and Claude's transport is `stdio`), preserving additional user settings. Matching unrecorded entries are usable without granting deletion authority. Readiness does not compare the full entry fingerprint: client policy, timeout, environment and other custom fields may change without blocking status or start. Removal still requires recorded ownership and an unchanged full entry fingerprint. A relocated config override remains a start conflict; cleanup uses the exact recorded configuration location. Same-name entries with a different launch command, arguments or transport remain conflicts.

Configuration is inspected immediately before and after client writes; unrelated values must remain unchanged. External client edits are not transactionally locked by Data Mate. Observed changes produce a conflict, and Data Mate does not overwrite user changes through wholesale rollback.

Agent states are `unavailable`, `pending`, `ready`, `disabled`, `conflict`, and `failed`. Ready means the user registration matches, not that session policy grants access. Codex's disabled flag is preserved and reported. Missing clients are skipped and do not block service startup. Adapter failures exit 1 while retaining the healthy service and successful registrations, making another start a safe retry. Passive status reads ownership and client configuration without repair; invalid/unreadable metadata exits 2.

### 4.2 Start, stop, and status

The lifecycle manager uses one job in the current user's GUI launchd domain. Its generated plist lives beneath the installation root. A confirmed mutation or explicit CLI database operation may bootstrap the job in management-only mode; `mcp start` starts or enables MCP on the same process. The optional production login task has its own label. `RunAtLoad=true` applies to bootstrap, `KeepAlive=false` disables crash restart, and `ExitTimeOut=5` delegates forced termination to the verified job. The management service persists across CLI invocations until stopped or the login session ends.

Section 13.6 enforces first-wins exclusion across production and development roots, including management-only services; per-installation ownership and readiness checks still apply.

Start serializes these operations under the lifecycle lock:

1. Validate installation ownership, profiles, executable identity, and owned runtime state.
2. Reuse a healthy matching service or clean up only verified stale resources.
3. Start/reuse the management service, validate existing credential bundles using its loaded keyset, and enable the MCP listener. Credential preparation has a separate five-minute deadline; readiness afterward has a 30-second deadline. An explicit interactive start may authorize keyset access; denial or timeout leaves MCP disabled. A previously healthy management process is preserved on enablement failure.
4. Ensure agent registrations, then report service and independent per-agent results.

An empty installation starts with zero connections without creating a keyset. Management readiness requires valid SQLite state but permits a locked keyset so nonsecret operations remain available. Keyset state is `absent`, `locked`, `ready`, or `unavailable`; it is separate from MCP enablement and process readiness. Existing credentials must be readable before MCP is enabled. Database connections open lazily, so an unreachable database does not prevent readiness. Startup failures clean only newly created, verified partial runtime resources.

`mcp stop` terminates the whole verified job, including management-only instances. The service rejects new work, cancels active operations, and closes sessions, pools, transports, SQLite handles, and the in-memory keyset. The launchd adapter verifies the exact plist path and ProgramArguments from bounded inspection output before bootout; unknown layouts fail closed. It waits for job removal before unlinking owned runtime state. A PID file alone never authorizes signaling a process. Stop is idempotent and preserves profiles, credentials, and registrations. A later explicit CLI management operation may start a new management-only instance; bridges never start or restart the service.

Status checks launchd, runtime identity/readiness, profile validity, and registration metadata. It does not connect to databases, retrieve secrets, unlock Keychain, start processes, or repair configuration. Service states are `stopped`, `starting`, `running`, `degraded`, and `stale`; status also reports `mcp_enabled` and the service's nonsecret keyset state. A management-only process is never presented as available to agents. Invalid reloaded configuration degrades a running service and blocks database work. Stopped is a successful query; invalid configuration/state exits 2 and other inspection failures exit 1. Status still emits the requested report alongside stderr diagnostics on failure. Public status schemas must be updated with implementation.

#### Optional production login task

`mcp autostart enable` prepares installed clients in the invoking shell, then publishes the installation-owned login task. `disable` removes the task and its saved outcome. Both commands preserve current MCP access. Manual start and stop preserve the registration. A manual stop cancels a pending automatic enablement for the same user-manager session. Upgrade suppresses activation for that session while preserving the registration for the next one. Uninstall removes the owned task before removing its executable.

Linux uses `com.data-mate.autostart.service`, a one-shot user unit wanted by `default.target`. Enrollment records the effective user unit directory so removal can find the original registration after an XDG configuration change. macOS uses `com.data-mate.autostart`, an Aqua LaunchAgent with `RunAtLoad` enabled and `KeepAlive` disabled. Each invokes the installed absolute executable with `__autostart --installation <uuid>`. It reuses the normal management service, first-wins ownership checks and noninteractive credential validation. The task can enable MCP once per user-manager session. Subsequent terminals, SSH connections and bridges do not relaunch it. Data Mate leaves systemd linger and login authentication settings to the operator.

The root-local `autostart.json` record binds the installation, session and attempt. Service startup, stop, publication and cleanup check lifecycle ownership. After credential preparation, the service rechecks the current attempt under the lifecycle lock before opening MCP. A locked or inaccessible credential store leaves MCP closed. A competing installation retains its service slot.

The `autostart` report contains `enabled`, `result`, and a safe `reason` when available. Results are `disabled`, `waiting`, `starting`, `succeeded`, `failed`, `stopped`, `recovered`, and `unknown`. A marker for a pending or failed attempt lets an interactive Bash or zsh prompt check the nonsecret outcome. A pending attempt that outlives its deadline is reported as interrupted. The installed CLI reads the current session and saved reason without prompting or starting a service. Each terminal displays the failure on stderr once. Manual recovery, stop and disable clear the reminder. Noninteractive shells leave protocol and file-transfer streams available to their callers.

### 4.3 Runtime identity and handshake

Service state binds the full installation identity, internal protocol version, instance nonce, application version/revision, executable SHA-256, and observed PID. A byte-changing rebuild requires restart even if version/revision are unchanged. Incompatible bridges and CLI probes report the mismatch instead of relaying uncertain protocol messages.

The preamble is a four-byte big-endian length followed by strict JSON, capped at 4 KiB before body allocation. Both peers check native UID/PID and the full identity/nonce. The MCP socket is `/private/tmp/dm-<uid>-<root-suffix>/s`; a distinct `m` socket in that directory serves management requests. An independent marker binds the directory to the full installation identity. The directory is mode 0700; marker and sockets are mode 0600. Short runtime paths support long installation paths and spaces; service roots containing control characters are rejected. Cleanup preserves unrelated runtime entries.

Daemon streams go to `/dev/null`; the service creates no persistent log. Callers receive bounded safe readiness diagnostics.

### 4.4 Private management protocol

Only the CLI management path can submit profile mutations, credential patches, database descriptions, and diagnostic requests. MCP sessions and bridges have no dispatch path to these operations. Management peers verify the installation, protocol version, instance nonce, UID/PID, and expected executable identity before sending secrets. This separates interfaces within the application; it is not a sandbox against arbitrary code running as the same OS user.

Requests carry an operation, expected revision, and bounded typed input. There is no generic SQL, arbitrary-path, keyset-export, or saved-password retrieval endpoint. The `credential-presence` request supports `db export`: bound to an exact revision, it returns only whether each saved secret field is nonempty, never values. The CLI submits only newly entered secret values and explicit keep/clear actions; merging with saved secrets happens inside the service. Responses contain nonsecret state or safe operation results. The service revalidates all requests independently of CLI validation.

Management frames use length-prefixed strict JSON with an 8 MiB request cap checked before allocation; decoded profiles, individual secrets, and ordinary replies retain their owning-contract bounds. Nonsecret database-description replies use the full uint32 length-framing range without an application byte cap or fixed output timer, honor caller cancellation, and still enforce an optional positive profile byte cap. Allow at most four active management requests and reject excess requests without an unbounded queue. Handshakes and blocked output retain the ten-second and five-second bounds. Protocol version 3 wraps server responses in typed challenge, test-result, or final-reply frames. A `db test` batch names its profile targets once and holds one management slot for its whole duration. The service writes one result frame per target under the five-second blocked-output bound, all before the final reply; clients reject result frames for other operations and for unrequested or repeated aliases. Hello requires an exact build match, so frame additions within a build do not change the protocol version. Each terminal challenge identifies creation (including consent and local confirmation) or unlocking, the bounded attempt number, and an unpredictable connection-local answer ID. Password/cancellation answers are accepted only for the outstanding challenge on that authenticated connection and original request; reject malformed, unsolicited, oversized, or repeated answers. Answer frames have a smaller preallocation cap and decoded passwords use the existing 128 KiB secret limit. A disconnect cancels preparation and any subsequent work. Incompatible services require an explicit restart; no MCP operation can initiate this exchange.

Credential preparation has a five-minute overall deadline, including terminal input and retries, with individual provider calls bounded at 30 seconds or less. Database validation and publication share the existing 30-second mutation budget beginning after preparation; diagnostics/catalog work start their profile deadlines after preparation, and batch diagnostics also after acquiring a diagnostic slot. Execute the original operation once, preserving revision and save-confirmation checks. A failed preparation reports no publication. Native prompting may not be interruptible: a timed-out request cannot publish later, and late provider results must be discarded safely. Native validation must establish bounded shutdown behavior. Mutable password buffers and protocol buffers are cleared after use; upstream provider text, passwords, and keysets never enter diagnostics or persisted state.

Only an explicit interactive management operation or `mcp start` can authorize an OS unlock prompt. Noninteractive callers may use an already-loaded or noninteractively accessible keyset; otherwise they receive a safe unlock-required failure. MCP requests, passive listing, and status never trigger unlock. Declining confirmation sends no mutation. Passive add/edit/remove previews never start the service. The CLI releases bootstrap lifecycle ownership before submitting a management mutation, allowing service-side keyset initialization to acquire that ownership without deadlock.

## 5. Persistent data and configuration

### 5.1 Installation layout and ownership

```text
.dev/
  bin/data-mate
  data-mate/                   # Data root; production equivalent: ~/.local/share/data-mate/
    data-mate.db               # Nonsecret profiles, encrypted bundles, keyset metadata
    data-mate.db-journal       # SQLite-owned transient rollback journal
    known_hosts                # Enrolled SSH host pins, when present
    installation.json
    state.lock
    state-gate.lock
    lifecycle.lock
    registrations.json
    service.plist
    service.json
    purge.json                 # Terminal receipt during interrupted purge
```

Files are created when their owning operation needs them. Install/build initialize the nonsecret identity, empty SQLite schema, and stable locks without creating a keyset, service job, or registration. New application directories default to mode 0700; existing directory modes and directory symlinks are preserved. New SQLite, journal, and other private state files are mode 0600. A restrictive process umask also covers files SQLite creates.

The installation identity records its UUID, full root digest, established-profile state, purge tombstone, and a separately recorded absolute executable path. The data-file inventory contains exact root-relative names, including the SQLite database/journal and fixed publication siblings for remaining JSON metadata. Only the corresponding exclusive writer can recover interrupted publication; unknown files remain untouched. Verify database and sidecar ownership and symlink safety before SQLite opens them. Directory traversal uses ordinary filesystem permissions and supports user-managed links; in-operation descriptor checks still detect stale lock waiters. SQLite schema changes require exclusive lifecycle/state ownership and transactional migration; unknown schema versions fail closed. An ownership-checked database must also match the installation UUID/root in its metadata. Do not replace a live database by rename or manually delete a hot journal; recovery belongs to SQLite under exclusive state ownership.

`--root` identifies the canonical data directory. Without an override, the development executable resolves the sibling `data-mate/` directory from its real executable location, independently of the caller's working directory. The developer installer creates that directory and accepts only a verified sibling `bin/data-mate` executable, recording its absolute path before atomic publication. Runtime launch and agent registration use the recorded executable path and pin the data root. Cleanup verifies the executable directory separately and retains its binding in the purge receipt; missing identity never grants deletion authority. Installations never fall back to shared user configuration or another checkout's Keychain namespace. Section 13.2 specifies the production layout under `~/.local/share/data-mate/`; production roots resolve from the OS account home and reject overrides.

### 5.2 Profile schema and revisions

SQLite schema version 1 and installation inventory version 2 identify this storage format; the private service protocol is version 3. Public CLI envelopes remain version 1.

The removal of configurable scope is a breaking profile and output contract change. Strict decoding rejects the obsolete `scope` field, with no compatibility decoder, migration or automatic reset; invalid state remains untouched. SQLite layout and profile/CLI envelope versions stay unchanged. Before upgrading, use the previous executable to list and record nonsecret settings and remove each connection; recreate connections and re-enter credentials after upgrading. Apply the same procedure to development builds that saved scope settings. See README for commands.

The logical profile representation retains the nonsecret fields described in [profiles.json](../internal/contracts/schemas/profiles.json). It is validated in memory and persisted in SQLite; the JSON example below describes a logical snapshot, not an editable authoritative file. A profile contains only nonsecret connection, transport, and limit settings:

```json
{
  "version": 1,
  "connections": [
    {
      "id": "936e3468-5b48-4ef2-9a89-964449f06d98",
      "alias": "analytics",
      "driver": "postgres",
      "connection": {
        "host": "127.0.0.1",
        "port": 5432,
        "database": "analytics",
        "username": "analytics_reader"
      },
      "credential_ref": "4a43b349-904a-49b7-8395-7af73d613165",
      "transport": { "tls": { "mode": "disabled" } }
    }
  ]
}
```

`credential_ref` addresses an encrypted SQLite bundle, never an OS credential-store item. It may be omitted when the connection needs no managed credentials. A nonexistent bundle returns `CREDENTIAL_MISSING`; `db edit` can attach credentials. The CLI management protocol is the supported mutation path. Direct editing of SQLite or a legacy `connections.json` file is unsupported; no parallel JSON file overrides or synchronizes with SQLite. `db import` and `db export` (section 3.3) move connection settings through CSV files over this protocol; exporting credential values and importing keysets remain unsupported.

Strict decoding rejects unknown fields/versions, recursive duplicate keys, trailing values, invalid UTF-8, duplicate IDs/aliases/credential references, invalid ports, and embedded secret fields. Profiles are bounded to 1 MiB and 128 connections. Aliases match `^[a-z][a-z0-9_-]{0,62}$`. UUID comparisons normalize case. The connection object accepts explicit fields, with no DSN or unrestricted option-string passthrough. `driver` is `postgres`, `mysql`, `mariadb`, `redis`, or `mongodb`. Redis profiles store their logical database in `database` as a canonical decimal string from 0 to 2147483647. The server validates availability during connection setup. MongoDB profiles require `database` as the SCRAM authentication database (`authSource`): 1–63 bytes of UTF-8 without `/`, `\`, `.`, space, `"`, `$` or NUL. It locates the account and does not limit the reachable databases, so `list_connections` omits it. PostgreSQL profiles require `database`; MySQL-family profiles forbid it, since their accounts reach every database their grants allow. Omitting the field keeps existing PostgreSQL canonical JSON, digests and revisions unchanged.

Transport objects contain TLS `{mode:"disabled"|"verify-full",ca_file?:absolute-path}`, optional SSH `{host,port,user,auth:"password"|"key"}`, or optional SOCKS5 `{kind:"socks5",host,port,username?}`. Authentication material stays in the vault. CA files require verified TLS; SSH and SOCKS5 are mutually exclusive.

| Optional limit     | Default | Accepted range                                          |
| ------------------ | ------- | ------------------------------------------------------- |
| `query_timeout_ms` | 0       | 0–2147483647; zero means no application timeout         |
| `max_rows`         | 50000   | Positive representable integer                          |
| `max_result_bytes` | 0       | Nonnegative representable integer; zero means unlimited |

Saved limits include `version: 2`. Unversioned historical limits, including custom values, normalize to all new defaults during decoding. A normal subsequent save writes version 2; new custom limits then survive decoding. This logical migration leaves SQLite, credentials and keyset state untouched during passive reads and requires no SQLite schema migration. Omitted current-version members take individual defaults. Profile digests include the normalized limits and their version, with normalized UUIDs, explicit defaults, and sorted profiles. Formatting and profile order do not change the digest; settings and limits do. A revision also carries a database generation incremented in the same transaction for every profile or credential change, so credential-only edits invalidate stale previews and service resources.

SQLite owns one authoritative set of records:

| Record                | Contents and constraints                                                                                             |
| --------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Installation metadata | Schema version, installation UUID/root binding, and change generation                                                |
| Profiles              | Unique connection ID and alias, validated nonsecret settings, optional unique credential reference                   |
| Credential bundles    | Unique reference and owning connection ID, payload version, opaque Tink ciphertext BLOB                              |
| Keyset metadata       | Exact OS item identity, initialization phase, keyset fingerprint, and encryption-use accounting; no secret key bytes |

Enforce profile/bundle ownership and referential constraints with foreign keys and uniqueness constraints, including deferred checks where a transaction creates both records. Enable foreign keys on every connection. Use a bounded pool, one writer, rollback-journal mode (`journal_mode=DELETE`), `synchronous=EXTRA`, and memory-backed temporary storage. Enable the macOS full-sync facility where supported and verify effective durability settings. This small store does not require WAL; avoiding WAL also keeps passive read-only access and the owned-sidecar inventory simple. SQLite handles journaling and recovery; application leases retain the stronger query-versus-mutation semantics below. See [SQLite durability settings](https://www.sqlite.org/pragma.html#pragma_synchronous).

### 5.3 Locking, publication, and reload

Stable OS lock files coordinate processes; replaceable data-file inodes are never the lock authority. Lock order is lifecycle, admission gate, then state. Lifecycle locking serializes initialization, start/stop, executable publication, and the complete uninstall coordinator. Readers briefly hold the exclusive admission gate while acquiring a shared state lease; writers retain it through exclusive state access. A process-local writer-preferring queue supplements independently opened flock descriptors. Acquisition is context-bounded, and acquired leases recheck named lock inodes and installation identity so stale waiters cannot mutate a recreated root.

Database requests hold shared state access from profile validation through execution, cleanup, and bounded response preparation. Service-side mutations take exclusive access and compare the preview revision. Once a change command succeeds, no operation using the previous configuration remains active. Socket output occurs after lease release. SQLite busy waits must honor the owning operation's deadline; transactions are never held across human input or OS unlock prompts.

All input validates before publication. Resolve any needed keyset access before taking the exclusive mutation lease, then recheck cancellation, identity, and revision. Encrypt credential changes in memory through Tink, after reserving their key-use budget as described in section 6.1. A single SQLite transaction publishes profiles, encrypted bundles, removals of superseded bundles, and the new generation. A failed transaction leaves the previous connection and credentials intact; an encryption reservation may remain consumed. Deleting a connection needs no decryption and atomically deletes its bundle. Only ciphertext crosses the SQLite boundary, including journal and temporary storage.

Remaining non-SQLite metadata and host-pin files use same-directory atomic replacement, file sync, and parent-directory sync. An explicitly enrolled SSH pin is published before the profile transaction; a failed profile save may leave an unused nonsecret pin. The OS keyset and SQLite cannot share a transaction; section 6.2 defines initialization and purge recovery.

The service admits work before reading its profile snapshot, so queued callers hold no old configuration. Each operation reads and validates the current generation and relevant records. Changed profiles or credentials invalidate their pools, transports, and cursors; private pool fingerprints also include credentials and host pins. Invalid configuration blocks operations instead of retaining last-known-good settings. Live catalog and grant results are never cached. Passive SQLite readers hold shared state leases; if a hot journal requires recovery they report recovery required instead of opening a writer or starting the service implicitly.

## 6. Centralized credential vault

### 6.1 Library-owned encryption and formats

Use [Tink Go](https://github.com/tink-crypto/tink-go) for credential encryption. Tink generates a keyset with one AES-256-GCM primary key, supplies the AEAD primitive, and owns nonce generation, authentication tags, keyset serialization, and ciphertext encoding. The application stores the opaque result of `Encrypt` and passes it unchanged to `Decrypt`; it does not construct an envelope, generate encryption nonces, implement a cipher, or copy Electron/Chromium internals. Tink is a Go dependency, not a subprocess or remote KMS requirement. See the [AEAD API](https://developers.google.com/tink/encrypt-data) and [library formats](https://developers.google.com/tink/wire-format).

One installation has one OS credential-store item containing the serialized Tink keyset. On macOS it is a non-synchronizing generic-password item with a fixed application service and an account derived from the canonical root and installation UUID. The number of connections does not change the number of OS items. Store the keyset directly in the OS store; no additional application-designed key-wrapping layer is needed. Sensitive keyset serialization is confined to in-memory buffers at this boundary using Tink's explicit key-material APIs. Keyset bytes never enter SQLite, filesystem backups, subprocess output, environment variables, or logs. Bound serialization to 64 KiB and validate permitted key types and statuses when loading; arbitrary imported keysets are unsupported.

Each connection has one encrypted bundle containing its database password, SSH password/private key/passphrase, and proxy password as applicable. Plaintext is a strict versioned JSON object, decoded only after authenticated decryption. This is application data serialization, not a cryptographic format. Reject duplicate/unknown fields, invalid UTF-8, null or missing required members, and over-limit values. Each secret/imported key is capped at 128 KiB, one encoded bundle at 4 MiB, and all stored ciphertext at 8 MiB across at most 128 connections. Bound ciphertext before decryption and decoded content before use.

Supply authenticated associated data using a deterministic JSON array of strings in this fixed order: purpose `data-mate/credential-bundle`, payload version, full root digest, installation UUID, connection UUID, and credential-reference UUID. Normalize UUIDs and generate this context from validated local identity and the current profile, not from an untrusted ciphertext header. A credential replacement gets a new reference; alias changes retain connection identity. Tink's authenticated context binds the bundle to its installation and connection, following its [record-binding guidance](https://developers.google.com/tink/bind-ciphertext). The application still validates profile ownership and bounds; SQLite constraints or Tink key-ID prefixes alone are not authentication.

Library-owned encryption does not remove the application's duty to respect [AEAD usage limits](https://developers.google.com/tink/aead). Retain the conservative maximum of one million encryption attempts per installation keyset. Before calling `Encrypt`, reserve the attempt in a small committed SQLite metadata transaction while holding exclusive state ownership; a failed save consumes the reservation. This is usage policy, not a nonce source or custom ciphertext sequence. Exhaustion refuses new encryption with a safe diagnostic; reads and deletion remain available. Key rotation is deferred, so the counter is never automatically reset. There is no separate `vault.json` or `vault-usage.json` file.

SQLite and Tink do not prevent an actor from restoring an entire old database snapshot. The generation and usage counter support consistency and bounded use, not adversarial rollback protection. Whole-database rollback and restoring old usage accounting are unsupported.

### 6.2 Keyset lifecycle, prompting, and recovery

The persistent service owns normal OS keyset operations and all encryption/decryption. The first confirmed save requiring a managed secret initializes the keyset; saves with no database or transport secrets do not. Keyset initialization is serialized by lifecycle ownership without holding a SQLite transaction or state lease across an OS prompt:

1. Validate installation identity and durably record an initialization intent, exact OS item identity, and fingerprint of the newly generated serialized keyset in SQLite. Keep secret material only in memory.
2. Create the exact OS item without overwriting an existing item. If it already exists, load and verify it against the recorded identity/fingerprint. Duplicate or ambiguous matches are not permission to replace or select an arbitrary keyset.
3. Reacquire state ownership, recheck identity, cancellation, and the preview revision, and mark the keyset ready. Only then reserve encryption use and publish the connection transaction.

A crash after OS creation but before readiness leaves a recoverable intent: retry loads and verifies the existing item. An intent with no OS item and no committed encrypted data may be restarted with a newly generated keyset. A ready keyset that disappears, mismatched fingerprints, missing metadata, or encrypted records without a keyset require explicit repair; never silently create a replacement. A failed connection save can leave an unused ready keyset that later saves reuse. Removing the last connection retains the keyset and usage accounting.

Once loaded, the service retains the Tink handle for its lifetime. New CLI invocations send credential patches to the service and do not load Keychain themselves. The user-facing contract is: **while the service is unlocked, ordinary connection additions and edits perform no further OS credential-store access**. First initialization, unlock after restart, OS access denial, keyset repair, and explicit purge are separate lifecycle events. Cancellation or expiry during keyset acquisition may leave initialization metadata or an unused keyset, but cannot subsequently publish the connection change. Check cancellation again before the final commit; cancellation racing with commit can yield an unknown outcome and requires a fresh read, not a claim that committed data was rolled back.

Initial authorization and access after binary changes may still prompt. Stable code signing is necessary for predictable executable identity across updates; unsigned/ad-hoc development rebuilds cannot promise prompt-free restarts. Do not broaden OS access controls to suppress prompts. Even [Electron documents this Keychain limitation](https://www.electronjs.org/docs/latest/api/safe-storage#platform-specific-key-providers). OS locking does not revoke a keyset already loaded into this service; `mcp stop` ends the process and its access. An automatic lock-on-screen-lock policy is outside this design.

Locked/unavailable OS storage, denied access, authentication failure, corrupt accounting, or unknown formats produce safe errors and preserve data. A failed decryption never deletes its ciphertext. No plaintext, hardcoded-password, or ambient key-source fallback is allowed. Nonsecret listing, passive status, and connection deletion need no unlock. Profile edits need existing credentials for mandatory live validation, even when only nonsecret settings change. SQLite deletion does not guarantee physical erasure of journals, freed pages, or backups.

Bundles decrypt at use; active connections retain only the credentials they require. Profile changes and shutdown retire affected resources. Mutable temporary buffers are cleared where practical, but Go and library-managed memory cannot guarantee complete secret erasure. Copying SQLite does not provision the keyset or destination namespace; moving installations or exporting credential values is not supported. Users can move nonsecret settings with `db export` and `db import` and re-enter credentials.

Credentials and keysets never appear in agent settings, MCP results, previews, diagnostics, command-line arguments, or Data Mate-created plaintext files. The CLI reads explicitly selected SSH source files without modifying them. Upstream errors are translated rather than logged verbatim. Protection covers secrets at rest and the MCP interface; it does not isolate arbitrary code running as the same OS user, a compromised service, or a hostile database server. Approved database results remain intentionally visible to agents.

### 6.3 OS adapters and implementation acceptance

Keep a narrow native provider boundary for exact lookup, create-if-absent, and idempotent deletion, with explicit interaction policy and safe errors. Preserve file-based Keychain compatibility for the checkout-local executable, non-synchronizing ownership, and deletion after executable changes. [Keybase's Go bindings](https://github.com/keybase/go-keychain) are the preferred library candidate for native macOS calls, subject to those contracts. The implementation retains the native shim because the reviewed binding does not cover file-based interaction policy and exact-reference deletion after executable changes. Retain a small native shim wherever the binding cannot express required ownership or interaction behavior. OS integration code is distinct from implementing credential cryptography.

Linux stores the same serialized Tink keyset through a pinned Go D-Bus client in the persistent default Secret Service collection. The adapter connects only to `/run/user/<uid>/bus`, checks Unix peer identity, pins the Secret Service owner for each operation, and uses the standard plain session over local IPC. It does not use ambient bus addresses, subprocess key material, file-key fallbacks, or the ephemeral session collection. Collection unlocking respects explicit interaction policy and bounded cancellation; ambiguous item matches fail closed. Verify plaintext application/account attributes after unlocking, since GNOME may expose only hashed lookup attributes while locked. Permit the provider's optional `xdg:schema` description alongside those exact identity fields, but reject other attributes. A per-account bus-name reservation serializes lookup/create/delete across Data Mate processes without replacing an existing item. Item content-type and schema labels are not cryptographic authority; Tink validates the returned serialized keyset.

For GNOME Keyring, interactive CLI operations use hidden terminal prompts on stderr on both desktop and SSH sessions. Inspect the pinned owner's D-Bus capabilities before requesting a password; invoke `UnlockWithMasterPassword` and `CreateWithMasterPassword` directly through GNOME's private password interface, with standard Secret Service sessions. Never invoke daemon subprocesses, shell scripts, or Python. Recheck the provider owner and default collection after input; a replacement aborts. Existing locked keyrings require their existing password, which may differ from the Linux login password. Allow three attempts and cancellation at any prompt; verify the collection is unlocked before continuing. Other providers retain their supported native interaction, and never receive GNOME password calls without advertising those capabilities.

Only initialization with no saved encrypted data may create a missing default collection. Offer creation with a nonempty password and confirmation. A separate user-bus name serializes first setup across Data Mate installations. Recheck the default after acquiring that reservation, after terminal input, and immediately before setting an alias; reuse a default that appeared concurrently. Create a persistent collection labelled `Data Mate`, then assign the default alias only if still absent. Secret Service offers no conditional `SetAlias`, so the reservation coordinates Data Mate processes while other clients are checked immediately before publication. Never reset passwords, delete an existing collection, or deliberately replace a configured default. Keep protected resources and initialization metadata after partial failure for a subsequent retry.

Linux requires a systemd user session, local user bus, and installed Secret Service provider. Normal D-Bus activation is allowed. The operator manages provider packages, PAM, and system-wide service settings. Data Mate owns its optional per-user login registration. When authentication is needed without terminal input and stderr, fail with actionable instructions. There are no keyring-password flags, environment variables, or alternate stdin channel; `--yes` only skips command confirmations. Distinguish incorrect passwords, missing user bus, unavailable provider, unsupported terminal capability, provider replacement, and keyset repair in safe diagnostics. Before confirmed purge, use the same provider preparation through the existing local-cleanup exception, release state/SQLite access before prompting, and complete authentication before destructive cleanup. Exact deletion remains retryable and cannot request another terminal password under the cleanup lease. macOS keeps native Keychain interaction. Linux does not imply unattended headless/container support or macOS-equivalent per-application access control; the [Secret Service specification](https://specifications.freedesktop.org/secret-service/latest/ch10.html) does not mandate such access controls. Existing keysets and encrypted credentials require no migration.

Pin Tink, the SQLite driver, and any OS binding when implementing; do not assume a keyring package provides encryption or a turnkey secure-storage service. Native acceptance must demonstrate one initialization/unlock followed by multiple independent CLI saves with zero additional OS key reads/writes, then restart, denied access, locked storage, and changed-executable behavior. Also validate cancellation without late publication, exact cleanup, and keyset/SQLite interruption recovery. These are required acceptance boundaries, not claims of completed implementation or native validation.

## 7. Catalog visibility

A PostgreSQL profile addresses one database; a MySQL-family profile addresses an account, whose schemas are the databases its grants expose. A MongoDB profile also addresses an account: its catalog lists, by name only, the databases and collections the server reports as authorized for it. The database enforces row privileges, including newly created or renamed objects. Metadata tools use the database's catalog access, PostgreSQL catalogs or MySQL `information_schema`, without additional schema, relation, type-USAGE, or sequence-grant filters. System schemas, automatic arrays and table-row types are discoverable. Metadata access does not confer permission to query the described data.

Catalog tools use parameterized SQL and keyset pagination. PostgreSQL table descriptions expose actual type names, columns, defaults/generated expressions, keys, foreign-key endpoints, constraints, indexes, triggers, views and row-security policies. Stored expressions are deparsed, never evaluated. There are no `supported` or `reason` fields. Missing description targets, including missing or inaccessible MongoDB collections, return the existing safe `PERMISSION_DENIED` result.

Routine descriptions include exact identity arguments, source, language, volatility and security mode; aggregates include their transition/state and combination metadata. Extension membership is descriptive. Types include enums, domains, composites, ranges, multiranges, arrays, table-row types and pseudo-types. Sequences expose configuration and owner-table/column metadata; ordinary qualified queries may read sequence state, but must not advance it. Definitions and foreign-key endpoints are returned without requiring row access or recursively fetching dependencies.

Authenticated cursors bind version, tool, profile ID/revision, schema/kind filters, position, and process invalidation epoch. PostgreSQL orders schema, name and kind with C collation and uses OID to distinguish overloads. MySQL and MariaDB use byte-wise ordering. MongoDB orders byte-wise by database, then collection, and stores both in the cursor position. Tokens are at most 2 KiB and expire on restart or invalidation. Agent pages default to 100 objects and accept a positive page size that leaves room for the extra-row check. Descriptions have no application collection or type-depth caps. Metadata shares an optional positive profile result-byte cap, with incremental byte accounting and final encoded-size accounting. Exceeding an enabled cap fails with RESOURCE_LIMIT without partial output.

Metadata results are driver-shaped and carry `driver`. PostgreSQL results keep their shapes. MySQL and MariaDB results use native fields instead of PostgreSQL concepts: section 9.5 defines them. Section 9.7 defines the MongoDB collection and document results.

## 8. Database transport and connection management

### 8.1 Explicit transport paths

| Route/protection | Behavior                                                                                              |
| ---------------- | ----------------------------------------------------------------------------------------------------- |
| Direct           | TCP to the configured database host/port                                                              |
| TLS              | Off by default; verified certificates and database hostname using system roots or an explicit CA file |
| SSH              | One explicit jump host, password or imported-key authentication, and exact owned host pins            |
| SOCKS5           | Explicit endpoint, optionally authenticated with vault credentials                                    |

TLS can layer over any route. Failure never falls back to plaintext or direct access, and there is no skip-verification setting. Previews disclose disabled TLS, including a note for non-loopback endpoints. SSH and SOCKS5 are mutually exclusive. Database hostnames resolve at the selected jump host/proxy, while TLS still verifies the original database hostname. Cancellation connections retain the original database endpoint.

Connection configuration uses explicit profile/vault values. Startup removes inherited `PG*` variables before application goroutines; a missed sanitation fails closed. The MySQL client reads no environment or option files. The MongoDB client reads no connection string, SRV or TXT records, environment, or option files, never contacts members a replica set reports, and makes no OCSP or HTTP requests. The initialized pgx template uses explicit placeholders and `/dev/null` password/service files, then validated settings and an allowlisted session configuration. Only TCP hostnames/IPs are accepted. No ambient SSH agent/configuration, proxy environment, password/service file, or helper process supplies fallback behavior.

SSH enrollment uses interactive `db add/edit --ssh-enroll`: a TTY, explicit SHA-256 fingerprint confirmation, and final default-No profile confirmation are required. `--yes` and stdin credential modes cannot enroll. The probe sends no authentication material. The candidate stays in memory until the confirmed writer rechecks revision and current pin, then atomically publishes mode-0600 `known_hosts` before the profile. Cancellation publishes nothing; a later save failure may leave an unused owned pin.

The known-host file is bounded to 1 MiB and accepts exact endpoint public-key entries only. Duplicate endpoints, wildcards, certificates, and markers are rejected. Unknown/changed keys fail at runtime, and enrollment cannot overwrite a changed pin. Background operations cannot enroll hosts.

Each database connection owns its SSH TCP connection and forwarding channel, or its SOCKS5 socket. Closing the database connection closes its route. SSH deadlines dispose the entire route, including writes blocked on channel credit. Connection setup is bounded to ten seconds and honors earlier cancellation. SOCKS5 username/password fields have a 255-byte protocol bound. Credential and pin snapshots are read under the caller's state lease; changes retire pools through private access fingerprints.

### 8.2 Pools, admission, and cleanup

One registry shared by all drivers owns lazy pools with no initial idle connections, at most eight connections per profile, at most sixteen pools, and five-minute idle eviction. Driver admission allows 32 active operations, 128 waiters, and a 60-second queue deadline. The service manager separately applies the same admission bounds before acquiring state access. Execution has no default application deadline; a positive profile timeout starts after service admission and profile resolution and includes credentials, driver admission, pool waiting, connection setup, execution and result reading. Nested contexts never extend it, and earlier caller deadlines win. Connection listing retains a five-second snapshot deadline. Sixteen pools of eight connections permit at most 128 pooled connections; only 32 operations are admitted at once. Batch diagnostics share a service-wide limit of sixteen concurrent checks. A positive profile timeout sets local PostgreSQL statement_timeout; zero leaves database statement_timeout unchanged. MongoDB sends the remaining positive profile budget as `maxTimeMS` on find, aggregate and list commands, never on `getMore`. Data Mate does not set lock_timeout. Connection setup, admission and transaction cleanup retain their independent deadlines.

Relational queries, catalog operations, and SQL diagnostics use the same connection boundary: a read-only READ COMMITTED transaction with an actual transaction-state and authenticated-identity check. MongoDB has no read-only transaction; its boundary is the account audit and authorization-enforcement probe, commands that Data Mate builds itself, the input guard, and cursor cleanup (section 9.7). MongoDB caches approval on each physical connection for up to 30 minutes. Relational drivers cache approval on the pool for up to 30 minutes while physical connections remain. The Redis driver checks each outgoing command against its allowlist (section 9.6). The database still enforces privileges on each executed operation. PostgreSQL statement and description caches are disabled. Successful PostgreSQL operations roll back and run `DISCARD ALL` before pool reuse; MySQL-family cleanup is defined in section 9.5. Cleanup failures discard the connection. Profile invalidation cancels active work and invalidates cursors.

Rollback has an independent two-second budget. Uncertain connections are discarded; cleanup failure cannot return success. Deliberate byte truncation closes a relational connection before returning a complete bounded result instead of draining unread rows. MongoDB instead kills the server cursor with `killCursors` on the same connection under the two-second cleanup budget and discards the connection if that fails; when cancellation already closed the route, a short-lived side connection kills a known cursor. No executing query is automatically retried. Driver cleanup finishes before the caller releases its state lease.

PostgreSQL connections have no application message-body cap. A constant-memory header observer records when authentication starts for diagnostics; it retains no message data. PostgreSQL protocol and driver representation constraints still produce safe request failures.

## 9. Read-only database execution

Data Mate provides read-only database access. Sections 9.1–9.4 define PostgreSQL, section 9.5 defines MySQL and MariaDB, section 9.6 defines Redis, and section 9.7 defines MongoDB. For PostgreSQL, the guard checks read statement kinds and explicit relation schemas; PostgreSQL owns expression semantics and privilege enforcement.

### 9.1 Account admission and server trust

Every confirmed add/edit, including unchanged and alias-only edits, requires live validation by the selected driver before publication. PostgreSQL, MySQL, MariaDB and MongoDB audit account privileges. Redis validates its authenticated session (section 9.6). The service resolves candidate credentials and confirmed SSH pins in memory, releases state leases before network work, and uses the existing bounded mutation deadline plus the profile deadline. Failed validation preserves profiles, ciphertext and known hosts. Publication rechecks revision and cancellation. Removal and passive listing need no database access. Validation failures use safe database error codes through the private management reply.

The shared auditor inspects the authenticated role, inherited privileges, PUBLIC grants, and roles reachable through SET ROLE. It rejects superuser/CREATEROLE/CREATEDB/replication capabilities, membership administration, persistent ownership, database/schema CREATE, table and column write privileges (including version-supported MAINTAIN), sequence USAGE/UPDATE, large-object UPDATE, ALTER SYSTEM grants, and administrative predefined roles. For table privileges, it derives the server's full privilege list from the default owner ACL and permits only SELECT, subject to the pg_settings exception below. Effective membership in a predefined role requires an explicit allowance for pg_read_all_data, pg_monitor, pg_read_all_settings, pg_read_all_stats, pg_stat_scan_tables, or pg_use_reserved_connections. Other predefined roles, including pg_signal_backend, fail admission. Persistent object inspection covers the connected database; role capabilities are cluster-wide. It never attempts mutations or connects to other databases. TEMP and the default PUBLIC UPDATE on pg_settings are permitted because the latter implements session settings, not persistent relation writes. Account defaults and routine volatility are not safety certificates.

New pools remain lazy. Their first physical connection is audited before use; concurrent openers share that validation. Approval is published after rollback/reset. It expires 30 minutes later or when the last physical connection closes, whichever comes first. At expiry, the next checkout runs a new audit and concurrent checkouts wait for its result. Operations already admitted can finish. Waiting requests and in-progress dials do not retain approval. Observing the final disconnection clears approval even if the pool object survives. Invalidation, retirement, idle eviction and shutdown also clear it; stale completions cannot approve replacement pools. Failure wakes waiters and permits a fresh retry. Explicit db test and add/edit validation always use independent short-lived connections, never pool approval. No approval is persisted.

Administrators can change grants while a pool remains connected; fresh validation detects those changes. Every operation explicitly begins READ ONLY and verifies transaction state and identity regardless of cached approval or account defaults. PostgreSQL prevents ordinary persistent writes. The server, administrator, installed code and external capabilities remain trusted: read-only transactions are not a sandbox for arbitrary routines or external connections. See [PostgreSQL transaction semantics](https://www.postgresql.org/docs/18/sql-set-transaction.html).

### 9.2 Query guard

The pinned native parser validates SQL without application text, token, AST-count or depth caps. An iterative AST walk preserves lexical CTE visibility without recursive Go calls. Permit one SELECT-family statement (`SELECT`, `VALUES`, `TABLE`), SHOW, or EXPLAIN (including ANALYZE) of a permitted SELECT-family statement. Reject modifying CTEs, SELECT INTO, locking clauses, multiple statements, transaction control, CALL, DO and COPY. CTE names follow lexical scopes; physical relations require schema qualification. PostgreSQL validates database qualifiers. System schemas are allowed.

Direct and indirect application/extension routines, aggregates, windows, sampling methods, casts and operators follow PostgreSQL resolution and privileges. There are no routine-origin/OID checks, overload blacklists, semantic manifests, SQL rewriting or routine-body audits. Session search_path remains pg_catalog; qualify application routine names explicitly. Keep standard_conforming_strings=on so the native parser and server agree on string syntax.

### 9.3 Execution

1. Validate the current profile, JSON parameters and read-only query guard under the existing state lease.
2. Admit work, acquire an approved pool connection (auditing a new pool generation or renewing expired approval), begin READ ONLY READ COMMITTED, set local timeouts and verify transaction state/identity.
3. Parse/describe the original SQL through PostgreSQL's extended protocol with unspecified parameter OIDs. Check the server's parameter count.
4. Fetch only result type names and array/domain dependencies in one recursive catalog query with duplicate elimination. This is decoding metadata, not a semantic audit.
5. Bind values separately and execute the same prepared statement with text-format results. Preserve labels, including duplicates, and PostgreSQL's query semantics; do not rewrite SQL or LIMIT.
6. Consume complete rows within the row/byte budgets. One extra row detects truncation. Close the socket before closing the result reader on truncation or early failure, preventing unbounded draining.
7. Roll back completed operations and `DISCARD ALL` before pool reuse. Rollback/reset use the bounded cleanup context. Closed/uncertain connections are discarded before releasing admission and state access.

### 9.4 Bounds and codecs

| Resource              | Contract                                                                              |
| --------------------- | ------------------------------------------------------------------------------------- |
| Query deadline        | Unlimited by default; optional positive profile timeout and caller/database deadlines |
| Lock wait             | Database setting and caller cancellation                                              |
| Returned rows         | Default 50,000; positive profile cap without an application maximum; caller may lower |
| Result envelope       | Unlimited by default; optional positive profile byte cap                              |
| Protocol message body | No application cap                                                                    |
| SQL                   | No application byte or complexity cap                                                 |
| Parameters            | PostgreSQL extended-protocol count limit of 65,535; no application byte caps          |
| Result type metadata  | No count/depth cap; dependency cycles fail safely                                     |

Native parsing cannot be interrupted by a Go context; the worst-shape regression runs in a deadline-controlled subprocess. Timeouts and cancellation return failures without partial results. Row truncation or an enabled byte budget returns complete rows with `truncated: true`; column metadata exceeding an enabled byte budget fails with `RESOURCE_LIMIT`. Encoded-size accounting includes escaping, base64 and both MCP result representations.

Rows are arrays aligned with columns. SQL NULL becomes JSON null. Int8/numeric values are exact strings; finite floats are numbers and special values are strings. Local timestamps have no invented zone; timestamptz normalizes to UTC. BC/infinity remain explicit strings. Bytea uses base64. JSON retains exact numbers and duplicate members without application size or depth caps. Standard-library syntax and encoding constraints still apply.

PostgreSQL arrays become nested JSON arrays, retaining null elements, multidimensional shape and the scalar representation of each element. Empty arrays become `[]`; lower bounds normalize to JSON indexing. Domains use their base representation. Other types, including enums, ranges and composites, use PostgreSQL text with actual type names and `encoding: postgres_text`. Array encoding markers describe their elements (for example bytea arrays use `base64`). No unselected column participates in result decoding.

`parameters` is an ordered JSON value array. Strings become their contents, numbers preserve their original decimal text, booleans become textual booleans, null becomes SQL NULL, and objects/arrays become compact JSON text. PostgreSQL infers types; explicit casts such as `$1::uuid`, `$2::jsonb` and `$3::text[]` resolve ambiguity. PostgreSQL-array input uses an array-text string. To pass JSON null rather than SQL NULL, pass the string `"null"` and cast to json/jsonb. Parameters are never interpolated into SQL. [Codec fixtures](../internal/database/postgres/testdata/README.md) exercise exact representations.

### 9.5 MySQL and MariaDB

The `mysql` and `mariadb` drivers share one package, with a flavor per server. MySQL 8.4 or later and MariaDB 10.11 or later are required. A server of the other flavor, or one reporting an older version (such as a fork reporting 8.0), fails the version stage with a driver hint.

**Profiles and scope.** A MySQL-family profile names a server account and no database, so connections open without a default database. Each MySQL database is one schema in tool inputs and outputs, and metadata covers every database the account's grants expose. The server enforces no database boundary, and Data Mate adds none; operators scope accounts with grants. Unqualified physical relations fail on the server (error 1046) and are reported as `INVALID_ARGUMENT` with a `database.table` hint.

**Client.** The pinned `go-sql-driver/mysql` client uses an explicit configuration for each physical connection:
- the transport dialer, and verified TLS without plaintext fallback;
- no LOCAL INFILE, multiple statements, or client-side interpolation;
- a no-op logger, because the library's default logger writes upstream text to stderr;
- utf8mb4, UTC, the server's maximum packet size, and a ten-second connection setup timeout.

A library failure on malformed server data is recovered per connection and becomes `CONNECT_FAILED`.

**Account audit.** The auditor parses `SHOW GRANTS` for the account and for every role it can activate.
- MySQL expands direct and mandatory roles from `information_schema.APPLICABLE_ROLES` through `SHOW GRANTS FOR CURRENT_USER() USING`; the server includes the roles those roles were granted.
- MariaDB shows a role's grants to an ordinary account only while the role is active. The auditor activates each role granted to the account or to PUBLIC, reads `SHOW GRANTS FOR CURRENT_ROLE`, restores the original role, and reads `SHOW GRANTS FOR PUBLIC`.

The parser is strict: unrecognized lines, and grants the server refuses to show, fail closed. Only USAGE, SELECT, SHOW VIEW, SHOW DATABASES, EXECUTE, PROCESS, LOCK TABLES, replication-monitoring privileges, SHOW_ROUTINE, and SHOW CREATE ROUTINE are accepted, at any level. The auditor rejects any other privilege, ALL, GRANT OPTION, ADMIN OPTION, PROXY, and grantable roles. It rejects CREATE TEMPORARY TABLES because MySQL read-only transactions may write temporary tables and there is no session reset. The audit covers every database, because one query can reference several. Password-hash text is never retained.

**Sessions.** Each operation sets up its session in three steps:
1. One statement pins these session settings:
   - the flavor's default `sql_mode` as an explicit literal, never including ANSI_QUOTES or NO_BACKSLASH_ESCAPES;
   - utf8mb4 character sets and UTC;
   - the maximum `sql_select_limit`;
   - the remaining positive profile timeout as `max_execution_time` (MySQL) or `max_statement_time` (MariaDB). With no profile timeout the database setting applies;
   - READ COMMITTED isolation and a read-only session default. MariaDB before 11.1 uses the `tx_*` variable names.
2. `START TRANSACTION READ ONLY`.
3. A read-back of the mode, character sets, read-only default, and `CURRENT_USER()`, failing closed on any mismatch.

The read-only variable reports the session default, not the current transaction; the explicit `READ ONLY` start under that verified default is the evidence. Cleanup runs `ROLLBACK` and `DO RELEASE_ALL_LOCKS()` within two seconds, and any failure discards the connection. The pinned client cannot send `COM_RESET_CONNECTION`. Instead, the guard rejects session assignments, every operation re-pins its settings, and cleanup releases named locks. Remaining session state can come only from administrator-trusted routines, for example user variables or `LAST_INSERT_ID(expr)` set inside functions.

**Query guard.** The lexer reads strings, identifiers, and comments as the server does under the pinned mode. It rejects any input where the two could disagree:
- executable `/*!` and `/*M!` comments, and `/*+` optimizer hints;
- `--` followed by an ambiguous control character, and a lone CR in a line comment;
- a backslash outside strings, and unterminated tokens.

It accepts one SELECT-family statement, SHOW, EXPLAIN or DESCRIBE of a read query or a table, and MariaDB ANALYZE of a SELECT. A WITH clause is checked structurally, so its main statement must be a read query. One trailing semicolon is allowed and stripped before preparation. INTO, FOR UPDATE, FOR SHARE, LOCK IN SHARE MODE, and `:=` are rejected anywhere unless quoted. Server-side prepared statements also reject multiple statements. The audited account and the read-only transaction remain the primary boundary.

**Execution.**
- Statements are prepared on the server, and the parameter count must match. Rows use the binary protocol. A statement the server cannot prepare (error 1295) runs once through the text protocol, only when no parameters are given.
- Truncation closes the socket before closing rows, because the client library would otherwise drain them.
- Handshake, account audit, session setup and cleanup each have an 8 MiB receive budget measured below TLS. Query and catalog results use the optional profile byte limit on the encoded result.
- Cancellation closes the socket and sends `KILL QUERY` over a short-lived connection to the same endpoint, route, and account, bounded at two seconds. An enabled statement timeout also bounds server-side work.

**Codecs.**
- Integers of up to 32 bits and YEAR are JSON numbers. BIGINT, BIGINT UNSIGNED, DECIMAL, and BIT are exact strings. FLOAT keeps 32-bit precision.
- DATETIME uses `T` without a zone; TIMESTAMP is UTC with `Z`. Zero dates keep their server spelling.
- Text is UTF-8. Binary, spatial, and unknown values are base64 with `encoding: base64`. MySQL JSON keeps exact numbers.
- Parameters bind integers and booleans as integers, other numbers as exact decimal text, and JSON values as text.

Type names use MySQL spelling, such as `bigint unsigned`. [Codec fixtures](../internal/database/mysql/testdata/README.md) define the exact representations.

**Catalogs.** Metadata comes from `information_schema`, which shows the objects the account has some privilege on. Byte-wise casts give exact keyset ordering.
- `list_tables` includes system databases.
- `describe_table` adds AUTO_INCREMENT, ON UPDATE, and the engine, and reports defaults as SQL expression text. It omits triggers, which MySQL shows only to accounts with the TRIGGER privilege that the audit rejects.
- Objects are functions and procedures, plus MariaDB sequences, identified by schema, name, and kind without identity arguments. Routine parameters report procedure modes and MariaDB function output modes (`out` and `inout`). Input-only function parameters retain a null mode. A sequence's configuration is read from its row, which needs SELECT and never advances it.

### 9.6 Standalone Redis

The Redis driver owns one RESP2 session per physical pool connection. It uses the common transport dialer and verified TLS settings. Each new session authenticates with the profile’s username and password using `HELLO 2 AUTH`, verifies Redis 7.0+ in standalone mode, and selects the profile’s logical database. Cluster redirects and Sentinel lookup are unsupported. Cancellation during I/O discards the connection without retry.

The driver enforces read-only access at the RESP send boundary. It permits only the commands it uses for connection setup, key discovery, metadata and value reads. The driver constructs each command and encodes user-provided keys and patterns as binary-safe arguments. It rejects other commands before writing to the socket. Accounts may hold write privileges. Saving, testing, opening a pool and reading keys require no ACL inspection commands.

Discovery scans only the selected database. Before exposing a candidate’s name or metadata, the driver checks its type and executes a bounded value-read command for that type and key. The driver requests an empty range for strings, lists, sorted sets and streams. For hashes and sets, it scans with a pattern that matches no field or member. Redis applies the account’s command and key permissions to each read, and the driver verifies that the probe returned no value data. Listing omits inaccessible keys. Explicit requests for inaccessible keys return `PERMISSION_DENIED`. For an absent, accessible key, metadata returns type `none`, `ttl_ms: -2`, and a null length. Persistent keys have `ttl_ms: -1`. Length is measured in bytes for strings and entries for collections.

Pages default to 100 and accept up to 1,000 items, subject to the profile row limit. A string page contains a byte range. Hashes preserve field/value pairs, sets and lists return individual members, sorted sets retain scores as strings, and stream entries retain IDs and ordered fields, including repeated names. Every byte string carries its `utf8` or `base64` encoding. The RESP reader bounds a single reply to 8 MiB before decoding bulk strings or arrays, independently of the optional public result budget.

Cursors bind the operation, profile revision (including logical database), and filter or exact key. A partially consumed scan batch preserves its position and a keyed digest. If replay returns a different batch, the driver reports `STALE_CURSOR` so the client can restart. A scan may return an empty page with a continuation. Clients stop at a null cursor and treat results as a live view. Concurrent edits can change indexed positions, repeat entries, or invalidate a continuation. The driver never enumerates keys using `KEYS`. [Redis SCAN](https://redis.io/docs/latest/commands/scan/)

### 9.7 MongoDB

The `mongodb` driver speaks OP_MSG to one server through the common transport dialer and verified TLS settings, with one session per physical pool connection. It requires wire version 21 or later and a `buildInfo` version of 7.0.0 or later. A standalone server, a replica-set primary, secondary or hidden member, and `mongos` are supported. Arbiters, replica-set ghosts and other members, inconsistent `hello` replies, and load-balanced servers fail at `version` before any credentials are sent. Commands to replica-set members carry the `primaryPreferred` read preference, so secondaries and hidden members serve reads. The driver never discovers or contacts other members and has no failover: a member that changes replica-set state or shuts down returns `CONNECT_FAILED`, and its connection is discarded.

**Profiles and scope.** A MongoDB profile names an account and its SCRAM authentication database (`authSource`) in `database`, defaulting to `admin`. That database only locates the account. The account's roles choose the reachable databases, so `list_connections` omits it and every collection and document tool names its own `database`. Database names are 1–63 bytes of UTF-8 without `/`, `\`, `.`, space, `"`, `$` or NUL. Collection names are 1–255 bytes without NUL or `$`, and `database.collection` is at most 255 bytes. Invalid names fail with `INVALID_ARGUMENT` before any connection is used.

**Client.**
- The handshake `hello` sends only the client name `data-mate` with an unreported version, the OS type, and an empty compression list. The client never sends speculative authentication, `lsid`, transactions, compression, exhaust or `moreToCome` requests, or retries, and it reads no environment.
- Replies must be OP_MSG with exactly one body section, a matching `responseTo`, and no compression, `moreToCome` or other low flag bits. A CRC-32C checksum is verified when the server includes one.
- Receive bounds are checked from the message header before allocation: 8 MiB for control replies (handshake, authentication, audit, `buildInfo` and `killCursors`) and, for results, the smaller of the server's `maxMessageSizeBytes` and its `maxBsonObjectSize` plus 16 KiB. `hello` sizes outside their documented ranges are protocol errors. A command larger than the server's limits fails with `RESOURCE_LIMIT` before it is written.
- A validator bounded to 256 nesting levels checks the BSON structure of every reply before use; deeper replies return `RESOURCE_LIMIT`. Replies the driver interprets reject duplicate keys. Server `errmsg` and `codeName` text is never read.
- Protocol and I/O failures discard the connection and return `CONNECT_FAILED`. Cancellation closes the route.

**Authentication.** Only SCRAM-SHA-256 is used, with SASLprep applied to the password. The client rejects an iteration count outside 4,096–1,048,576 before deriving keys, limits the server's first message to 4 KiB, and verifies the server signature. `connectionStatus` must then report exactly the profile user in its authentication database. Failures return fixed messages at the `authentication` stage, and a profile without a password fails there.

**Account audit.** Admission runs `connectionStatus` with `showPrivileges`, never `showCredentials`, on every new pooled connection, on `db test`, and on add/edit validation. The first checkout of a physical connection after its 30-minute approval expires repeats the audit and probe on that connection. Every expanded privilege must name only allowed actions on a recognized resource:
- Tier A, reads: `find`, `listCollections`, `listIndexes`, `listSearchIndexes`, `listDatabases`, `collStats`, `dbStats`, `dbHash`, `killCursors`, `changeStream`, `planCacheRead` and `performRawDataOperations`.
- Tier B, read-only monitoring: `serverStatus`, `top`, `inprog`, `listSessions`, `connPoolStats`, `netstat`, `hostInfo`, `getCmdLineOpts`, `getParameter`, `getLog`, `getDefaultRWConcern`, `replSetGetConfig`, `replSetGetStatus`, `getShardMap`, `listShards`, `shardingState`, `shardedDataDistribution`, `listClusterCatalog`, `allCollectionStats`, `indexStats`, `useUUID`, `getDatabaseVersion`, `getShardVersion`, `queryStatsRead`, `queryStatsReadTransformed`, `listSampledQueries`, `listExtensions`, `getTransitionToDedicatedConfigServerStatus` and `shardDrainingStatus`.
- Every other action fails, including `anyAction`, `internal`, `operationMetrics`, `viewUser`, `viewRole`, `querySettings`, `killop`, `killAnyCursor`, and every write, definition, user, role or cluster-management action.

Each resource must match one of the server's ten privilege resource shapes (cluster, any resource, database, collection and system-buckets forms); unknown keys or shapes fail closed. Every resource is checked, not only the databases an agent names, because one pipeline can reach other namespaces. A credential rule then rejects any privilege on `system.users`, `system.backup_users` or `system.keys` in any database, and `find`, `changeStream` or `performRawDataOperations` on any resource (`anyResource`). Finally, `usersInfo` for a random nonexistent user must fail with an authorization error; success means the server does not enforce authorization, and admission fails. More than 4,096 roles, 16,384 privileges or 256 actions in one privilege returns `RESOURCE_LIMIT`. Other denials return `READ_ONLY_VIOLATION` with fixed messages and no server text.

As a result, `read` and `readAnyDatabase` pass, while `readWrite`, `dbAdmin`, `userAdmin`, `clusterManager`, `backup`, `__queryableBackup`, and roles that view users or read credential collections fail. `clusterMonitor` passes from MongoDB 8.2; earlier releases fail admission. It also inherits `read` on `local` and `config` and can read every `system.profile` collection, so on a replica set it exposes the oplog, which records every write to every database, including user credential changes. Operators should grant it only when that exposure is acceptable. A supported deployment must implement this authorization probe. MongoDB Atlas does not support the required `usersInfo` command. [MongoDB command compatibility](https://www.mongodb.com/docs/manual/reference/command/usersinfo/)

**Input and guard.** These checks run before admission and connection checkout.
- `filter`, `projection`, `sort` and each pipeline stage are JSON objects in canonical or relaxed Extended JSON. Strict decoding rejects duplicate keys and invalid UTF-8. Integer literals must fit in 64 bits; larger values use `{"$numberDecimal": …}`, whose string is at most 64 bytes. Values then become ordered BSON.
- Server-side JavaScript is rejected anywhere with `QUERY_UNSUPPORTED`: BSON JavaScript values, `$where`, `$function`, `$accumulator`, and every key starting with `$_`, which covers internal operators such as `$_internalJsEmit`.
- Pipelines are checked recursively, including `$lookup` and `$unionWith` pipelines and `$facet` branches. Each stage must be a document with exactly one stage operator, and nested pipelines must have their documented shapes; otherwise the request fails with `INVALID_ARGUMENT`. Positional rules are left to the server.

| Stages                                                                                                                                                                                                                                                                   | Result                                         |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------- |
| `$addFields`, `$set`, `$unset`, `$project`, `$replaceRoot`, `$replaceWith`, `$match`, `$limit`, `$skip`, `$sort`, `$sortByCount`, `$count`, `$group`, `$bucket`, `$bucketAuto`, `$unwind`, `$sample`, `$redact`, `$setWindowFields`, `$densify`, `$fill`, `$graphLookup` | Allowed                                        |
| `$lookup`, `$unionWith`, `$facet`                                                                                                                                                                                                                                        | Allowed; nested pipelines are checked          |
| `$collStats`, `$indexStats`, `$planCacheStats`, `$geoNear`, `$search`, `$searchMeta`, `$vectorSearch`, `$listSearchIndexes`, `$listSessions`, `$documents`                                                                                                               | Allowed; the server enforces first-stage rules |
| `$out`, `$merge`, at any depth                                                                                                                                                                                                                                           | `READ_ONLY_VIOLATION`                          |
| Database-level: `$currentOp`, `$listLocalSessions`, `$listSampledQueries`, `$queryStats`, `$listClusterCatalog`, `$listCatalog`, `$shardedDataDistribution`, `$querySettings`, `$operationMetrics`, `$backupCursor`, `$backupCursorExtend`                               | `QUERY_UNSUPPORTED`                            |
| Tailable: `$changeStream`, `$changeStreamSplitLargeEvent`                                                                                                                                                                                                                | `QUERY_UNSUPPORTED`                            |
| Unreviewed: `$rankFusion`, `$scoreFusion`, `$score`                                                                                                                                                                                                                      | `QUERY_UNSUPPORTED`                            |
| Every `$_…` stage and unknown stage names                                                                                                                                                                                                                                | `QUERY_UNSUPPORTED`                            |

**Execution and cursors.** Data Mate builds every command itself.
- `find` sends the filter (default `{}`), optional projection and sort, a positive `skip`, and `limit` and `batchSize` of `row_limit + 1`. `aggregate` sends the pipeline unchanged with the same batch size and no appended stage. `row_limit` defaults to `limits.max_rows` and cannot exceed it.
- A positive remaining profile timeout becomes `maxTimeMS` on find, aggregate and list commands, never on `getMore`. Data Mate never sends sessions, transactions, read concern, `allowDiskUse`, `hint`, `let`, `collation`, `comment`, raw-data options or retries.
- Results follow the `query` model: complete documents until the row limit or the profile byte budget, `truncated` when more remained, and no continuation. The driver checks cancellation between buffered documents and charges each document against the MCP envelope exactly like a query row. More than 64 consecutive empty batches fail with `QUERY_FAILED`.
- No server cursor outlives the operation. `killCursors` runs on the same connection under the two-second cleanup budget; cleanup requires the requested ID in `cursorsKilled` or `cursorsNotFound`. An unconfirmed kill discards the connection and fails an otherwise successful call with `CONNECT_FAILED`. When cancellation or a route failure has already closed the connection, a best-effort short-lived side connection with the same route and account kills a known cursor. A cursor whose first reply was lost to cancellation has no known id; it expires on the server after its idle timeout, ten minutes by default.
- Server error codes map to fixed messages: authorization errors to `PERMISSION_DENIED`, time limits to `QUERY_TIMEOUT`, rejected arguments to `INVALID_ARGUMENT`, unsupported targets to `QUERY_UNSUPPORTED`, server resource limits to `RESOURCE_LIMIT`, replica-set state changes and shutdown to `CONNECT_FAILED`, and other failures to `QUERY_FAILED`.

**Codecs.** Before encoding, each result document is validated again: keys, strings and regular expressions must be valid UTF-8, DBPointer namespaces must not contain quotes, backslashes or control characters, and subtype-2 binary values must have consistent inner lengths. It is then written as canonical Extended JSON, preserving key order, duplicate keys, typed numbers, `-0.0`, NaN and Decimal128 digits. A document that fails validation fails the call with the unsupported-value error (`QUERY_UNSUPPORTED`). Database, collection and index names must be valid result names; one invalid name fails the whole page or description. [Codec fixtures](../internal/database/mongodb/testdata/README.md) define the exact representations.

**Catalogs.**
- `list_collections` reads `listDatabases` with `nameOnly` and `authorizedDatabases` unless a database is given, then `listCollections` with `nameOnly` and `authorizedCollections` for each database, in byte order by database and collection. Entries carry `database`, `name` and `type` (`collection`, `view`, `timeseries` or `other`). An authorization error on one database lists it as empty. Metadata visibility does not grant document access.
- Pages bound retained collection entries by the requested page size and the configured result-byte budget. Each page re-lists the remaining collections in the databases it visits. The cursor records the database filter and the last database and collection. An encoded cursor longer than 2,048 characters fails with `RESOURCE_LIMIT`; choose a different `page_size` or database filter.
- `describe_collection` returns the collection `type`, its `listCollections` `options` (validator, view source and pipeline, capped settings, time series and collation), and its verbatim `listIndexes` specifications in server order; views have no indexes. Options need the `listCollections` action on the database, as MongoDB requires for full collection information, so an account with only collection-level privileges can list and read a collection but gets `PERMISSION_DENIED` when it describes it. A missing or inaccessible collection returns `PERMISSION_DENIED`. No documents are sampled. Options and index specifications are canonical Extended JSON: untrusted database text, never evaluated.
- `db describe` maps databases to schemas and collections to tables, as section 3.2 describes.

## 10. MCP contract

### 10.1 Tools and results

Thirteen tools expose strict embedded [input/output schemas](../internal/contracts/schemas):

| Tool               | Input                                                                                   | Output                                                                      |
| ------------------ | --------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| `list_connections` | Empty object                                                                            | Aliases, drivers, PostgreSQL names or Redis database indices, and finite limits      |
| `list_tables`      | `connection`; optional `schema`, `cursor`, `page_size`                                  | Visible table names, kinds, and next cursor                                 |
| `describe_table`   | `connection`, `schema`, `table`                                                         | Columns, expressions, keys, relationships, indexes, triggers, views and RLS |
| `list_objects`     | `connection`; optional `kind`, `schema`, `cursor`, `page_size`                          | Routine/type/sequence identities, extension membership and next cursor      |
| `describe_object`  | `connection`, `kind`, `schema`, `name`; `identity_arguments` required only for PostgreSQL routines | Identity plus kind-specific routine/type/sequence metadata                  |
| `query`            | `connection`, `sql`; optional JSON-value `parameters`, `row_limit`                      | Columns, rows, row count, truncation, and elapsed time                      |
| `list_keys` | `connection` and optional `pattern`, `page_size`, `cursor` | Readable Redis key names, types, and next cursor |
| `describe_key` | `connection`, `key` (encoded bytes) | Redis type, TTL in milliseconds, and native length |
| `read_key` | `connection`, `key`, optional `page_size`, `cursor` | Type-specific items and next cursor |
| `list_collections` | `connection`; optional `database`, `cursor`, `page_size` | Authorized MongoDB databases, collection names and kinds, and next cursor |
| `describe_collection` | `connection`, `database`, `collection` | Collection kind, creation options and verbatim index specifications |
| `find_documents` | `connection`, `database`, `collection`; optional Extended JSON `filter`, `projection`, `sort`, and `skip`, `row_limit` | Canonical Extended JSON documents, document count, truncation, and elapsed time |
| `aggregate_documents` | `connection`, `database`, `collection`, `pipeline` of Extended JSON stages; optional `row_limit` | Same as `find_documents` |

All tools declare read-only intent. Database operations enforce the driver-specific policies in section 9. Inputs reject additional fields. No tool accepts connection overrides, credentials, DSNs, hosts, or arbitrary file paths; no tool modifies profiles or grants privileges. Schema validation alone does not authorize execution. Connection listing reads only the public profile snapshot and never loads credentials.

Every listed connection includes a `limits` object with its current positive `max_rows` (default 50,000). Positive `max_result_bytes` and `query_timeout_ms` are included only when configured; omitted optional members mean Data Mate imposes no corresponding budget. No zero, null, or storage-version members are exposed. Timeout and byte budgets apply to query and metadata tools, including the MongoDB collection and document tools. The byte budget counts the complete MCP tool result envelope, including both structured and text content and escaping, without the JSON-RPC wrapper. The timeout is measured in milliseconds and follows the execution scope in [section 8.2](#82-pools-admission-and-cleanup). Earlier caller and database deadlines still apply. Each listing reads the normalized configuration under its state lease; a later listing on the same session reflects edits. Execution uses the configuration effective when its own state lease is acquired.

Database tool descriptions direct agents to call `list_connections` before work. The query input schema declares the 65,535-parameter maximum and explains that an omitted `row_limit` uses `limits.max_rows`; an explicit value must be positive and cannot exceed that connection limit. `find_documents` and `aggregate_documents` declare the same `row_limit` rule.

Each handler calls the shared service manager and prepares both `structuredContent` and identical compact JSON text under the state lease. A positive profile cap bounds the combined envelope for database tools; zero disables that budget. Serialization/output after preparation holds no state lease. A session never caches successful live authorization.

Example structured query result:

```json
{
  "connection": "analytics",
  "columns": [{ "name": "order_count", "type": "int8" }],
  "rows": [["42"]],
  "row_count": 1,
  "truncated": false,
  "elapsed_ms": 8
}
```

Tool failures use `isError` and a safe `{code,message,retryable,sqlstate?}` object. Codes include `CONFIG_INVALID`, `CONNECTION_NOT_FOUND`, `CREDENTIAL_MISSING`, `VAULT_UNAVAILABLE`, `CONNECT_FAILED`, `QUERY_UNSUPPORTED`, `QUERY_TIMEOUT`, `RESOURCE_LIMIT`, `READ_ONLY_VIOLATION`, `PERMISSION_DENIED`, `QUERY_FAILED`, `STALE_CURSOR`, `INVALID_ARGUMENT`, `SERVICE_UNAVAILABLE`, and `CANCELLED`. Unexpected internal failures become `SERVICE_UNAVAILABLE`; invalid tool arguments and protocol errors remain JSON-RPC errors. Raw DSNs, parameters, upstream database details/hints, and decrypted secrets never enter diagnostics.

Database text is untrusted data, not operational instruction. Database privileges control retrieval; permitted text can still contain prompt injection aimed at the consuming agent.

### 10.2 Sessions, framing, and cancellation

After the authenticated identity preamble, a custom SDK connection negotiates MCP `2025-11-25`. Stateless `server/discover` receives a protocol error so newer SDK clients can fall back to initialization. Subscriptions, sampling, prompts, and persistent resources are not exposed. Each socket owns an independent server session.

The listener caps handshakes plus sessions at sixteen. A pre-dispatch guard admits at most sixteen concurrent requests per session, including control requests, and filters repeated/unknown cancellation IDs. Saturated tool calls return retryable RESOURCE_LIMIT results; control requests return JSON-RPC -32000. Existing work and the session survive. Service/driver queue exhaustion also returns typed tool errors. Duplicate in-flight IDs are ignored without reexecution or an extra response. Private SDK string IDs preserve original string/integer wire IDs exactly, including integers above 2^53.

Frames are newline-delimited JSON objects without application byte caps. The connection handles malformed JSON (-32700), duplicate keys/invalid envelopes/batches (-32600), unknown methods (-32601) and invalid parameters (-32602) without returning a read failure to the SDK. Unknown or malformed notifications and unsolicited responses are ignored. Before initialization, work receives a protocol error and a corrected initialize can proceed on the same socket. Initialization and output have no fixed application timer. Standard-library decoding errors remain request failures. Tool panics and result encoding failures return safe errors after normal deferred cleanup.

The bridge copies cancellable byte streams without frame parsing or size checks. Inherited stdout uses a nonblocking duplicate registered with Go's poller so cancellation interrupts writes. Output holds no state lease. Normal stdin EOF ends the bridge successfully; unexpected service EOF is an operational failure. EOF, I/O failures and service cancellation end the connection and cancel session work, without reconnecting or replaying requests. Recoverable request failures never close the socket or stdio streams. Protocol and upstream error details are neither logged nor copied into diagnostics.

## 11. Development operations and cleanup

### 11.1 Build and validation commands

`VERSION` is the sole checked-in application version. Build metadata may add revision and dirty-state information. The public `version` command omits the revision and appends ` (dirty)` only when the build dirty state is true. The pinned toolchain in `go.mod` and `scripts/common.sh`, native cgo, and the macOS SDK or Linux C compiler/libc development headers are required. Dependency checks provide guidance rather than installing system software. Docker is needed only for explicit integration tests.

| Target                     | Contract                                                                                                       |
| -------------------------- | -------------------------------------------------------------------------------------------------------------- |
| `make setup`               | Prepare pinned dependencies/tools without building or creating `.dev`                                          |
| `make upgrade`             | Upgrade direct Go dependencies and tools, then tidy. `MAJOR=1` enables major-version discovery and import rewrites. |
| `make install`             | Prepare dependencies, build, and install `.dev/bin/data-mate`                                                  |
| `make build`               | Atomically rebuild the development executable without agent/credential changes                                 |
| `make dev ARGS="..."`      | Run the installed binary with this checkout's absolute root                                                    |
| `make format`, `make tidy` | Format Go and Bash; tidy is an alias                                                                           |
| `make format-check`        | Check formatting without writing files                                                                         |
| `make lint`                | Run go vet and pinned staticcheck                                                                              |
| `make test`                | Run isolated offline unit/regression tests                                                                     |
| `make test-race`           | Run the same suite with the race detector                                                                      |
| `make test-integration`    | Run owned PostgreSQL, MySQL, MariaDB, Redis or MongoDB Docker fixtures for `DB_DRIVER`; excluded from CI              |
| `make clean`               | Default uninstall with purge disabled, even if `PURGE=1` was supplied                                          |
| `make uninstall`           | Remove service, owned registrations, executable, and runtime artifacts; preserve configuration and credentials |
| `make uninstall PURGE=1`   | Also remove owned SQLite state/journal, exact OS keyset, host pins, and installation state                     |

`VERBOSE=1` enables Go download/build diagnostics for setup/install/build. Executable publication verifies the built sibling and atomically renames it under lifecycle locking. Purge tombstones block publication. Stop an active service before rebuilding; afterwards `mcp start` enables agent access, or the next explicit management operation starts management-only mode. Its process image is not hot-swapped.

[AGENTS.md](../AGENTS.md) defines development and validation conventions; [CLAUDE.md](../CLAUDE.md) points to the same guide. Retained plans and evidence use ignored `.misc`; developer-managed `.tmp` is not application state.

### 11.2 Uninstall and purge

This section describes implemented development cleanup. Section 13.7 applies the same sequence to production command and shell integration.

Cleanup uses exact inventory and verified ownership under an outer lifecycle lease. Default uninstall stops the verified job in either management-only or MCP-enabled mode, removes unchanged owned agent registrations, drains state readers, closes SQLite handles, and removes the executable. It preserves SQLite profiles, encrypted bundles and keyset metadata, the OS keyset item, SSH pins, installation identity, and stable locks for reinstall. SQLite owns journal recovery; cleanup cannot discard a journal required to recover preserved state.

The Make wrapper runs the installed executable directly. If default uninstall already removed it, Make builds a disposable runner under `/tmp` for a later purge and removes that runner on exit. There is no retained helper or helper retry protocol. External cleanup failures preserve the installed executable and identity; rerun `make uninstall` with the same `PURGE` setting.

Explicit purge checks durable keyset metadata. Existing or initializing keysets must be deleted from OS storage before SQLite or identity is removed; never-used keysets need no OS access. If SQLite is corrupt, conservatively delete the exact account recorded in installation identity. Mark a durable credential purge tombstone before deletion, preserve it and data when deletion fails, and treat an already-deleted item as success. Uninstall is the exception to service-only OS access: it can delete that exact key after shutdown but cannot load it for encryption or replace it. No SQLite transaction covers OS deletion.

A terminal `purge.json` receipt preserves root/installation identity through final identity and lock removal. Startup/publication rejects that receipt; only cleanup can recreate missing terminal locks. Deleting the receipt commits terminal cleanup. All lock waiters recheck named inodes and identity. Obsolete development-only JSON state requires its own verified inventory or explicit user-managed removal; its presence never authorizes automatic conversion or deletion.

Unrelated `.dev` contents, external agent settings, source keys, certificates, unrecognized logs/build files, and shared Go caches remain untouched. Directories are removed only when empty. Ownership is never inferred from a filename prefix.

## 12. Validation boundaries

Tests live beside the owning Go packages; reusable fixtures and public examples live in package-local `testdata`. The offline suite uses isolated roots, synthetic peers, and fake key providers. Native credentials, user agent configuration, and external databases require explicit opt-in. Detailed test-growth and validation rules live in [AGENTS.md](../AGENTS.md).

| Area                    | Contract coverage                                                                                                                                                              |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Configuration and vault | Strict decoding, SQLite constraints/recovery, atomic profile/bundle changes, revisions, preview races, Tink tamper/context rejection, use limits, and one-keyset ownership     |
| CLI                     | Hidden input, cancellation, non-TTY behavior, JSON/exit contracts, multi-profile diagnostics, and CSV import/export                                                            |
| Lifecycle and agents    | Independent checkouts, management-only start, explicit MCP enablement, registration ownership, start/stop, locked/ready keysets, stale/rebuilt identities, and cleanup retries |
| MCP and resources       | Initialization, schemas, independent sessions, frame/queue limits, disconnect/cancellation, bounded output, and redaction                                                      |
| Management and secrets  | Interface separation, peer identity, credential patch semantics, no secret-return endpoint, cancellation without late publication, and no OS access after unlock               |
| PostgreSQL              | Broad read SQL, schema qualification, cached account admission, server write/permission rejection, codecs, truncation, rollback/reset and connection disposal                  |
| Redis                   | Standalone handshake, read-only command enforcement, key visibility, byte encoding, paged values and cancellation |
| MongoDB                 | Wire framing and receive bounds, topology gate, SCRAM, privilege audit and probe, input guard, codecs, and cursor cleanup                                                      |
| MySQL and MariaDB       | Lexer guard corpus and fuzzing, grant classification, role expansion, session pins, receive budget, KILL QUERY cancellation, codecs, catalogs and database visibility          |
| Shared pools            | Admission, saturation, approval single-flight, partial and final disconnects, credential retirement, eviction, idle retirement and cursor authentication                       |
| Ownership and purge     | Symlink/identity protection, state-reader draining, tombstones/receipts, exact-key deletion, and preservation of unrelated files                                               |

Bounded fuzz seeds exercise decoding and query guard. Race tests cover concurrent behavior. CI uses `ubuntu-latest` and `macos-15` jobs for Format and lint, Test and build, and Race tests, each with `make setup`; Docker integration is excluded.

`make test-integration DB_DRIVER=postgres|mysql|mariadb|redis|mongodb` owns its Docker containers, networks, credentials, and synthetic data for the driver's matrix: PostgreSQL 16 and 18, MySQL 8.4 and 9.7, MariaDB 10.11 and 12.3, Redis 7.0 and 8.10, or MongoDB 7.0 and 9.0. `DB_IMAGE` selects one entry of that matrix, such as `postgres:16` or `mariadb:12.3`. Image overrides still face version and semantic-readiness checks. The harness never accepts an arbitrary existing database URL and tears down on success, failure, and interruption. Owned local SSH/SOCKS5 fixtures exercise transport paths.

The MongoDB fixture runs one standalone server whose port accepts both plaintext and verified TLS (`preferTLS`), seeded by [`seed.js`](../internal/database/mongodb/testdata/seed.js), and a second single-node replica set without authorization that admission must refuse. Secondary, hidden and `mongos` topologies are covered only by offline protocol fakes. MongoDB images require AVX on x86_64 hosts. The fixture keeps glibc's restartable-sequence registration (`GLIBC_TUNABLES=glibc.pthread.rseq=1`, the glibc default) because MongoDB 8.0 and later images otherwise refuse to start on Linux 6.19 through 7.0.13 (SERVER-121912).

Native Keychain, service lifecycle, registration, and agent round-trip checks require explicit opt-in. Those fixtures exercise the centralized storage design; their presence alone does not establish a successful run. Native service fixtures isolate client configuration; actual agent workflows use authenticated clients and unique owned registrations in their current user configuration, with an owned Docker database and temporary installation. These checks cover boundaries that fakes cannot prove. Test availability or a documented acceptance scenario is not a claim of a completed native/integration run; results and environment-dependent skips belong in validation reports.

The end-to-end acceptance workflow is local installation, profile creation through the management-only service, `mcp start`, and independently launched Codex/Claude Code sessions using the tools for their database driver. Repeated connection edits after unlock must perform no OS keyset access and preserve atomic state changes, pool-lifetime account validation, bounded read-only execution, and ownership-safe default uninstall/purge across the supported database matrix.

### Native acceptance for login startup

Use an isolated OS account on a supported host with its own service slot. From a prepared checkout in that user's session, run the opt-in native fixtures individually. The login-task fixture asks the OS manager to launch a uniquely named task with a synthetic executable, then checks its arguments. The lifecycle fixture exercises the service in that same manager.

```bash
DATA_MATE_NATIVE_TEST=1 go test -count=1 -run '^TestNativeLoginTask$' ./internal/autostart
DATA_MATE_NATIVE_TEST=1 go test -count=1 -run '^TestNativeServiceLifecycle$' ./internal/service
# Linux, with dbus-daemon and gnome-keyring-daemon
DATA_MATE_NATIVE_TEST=1 go test -count=1 -run '^TestNativeSecretServiceLifecycle$' ./internal/vault
# macOS, with a GUI session and an unlocked test account keychain
DATA_MATE_NATIVE_TEST=1 go test -count=1 -run '^TestNativeKeychainLifecycle$' ./internal/vault
```

Exercise real login and credential timing separately on a disposable Linux VM and a disposable macOS user account:

1. Install the production candidate and an agent in the test account. Use a signed production candidate on macOS. Add and test a password-protected connection to a fixture database that will be available after login. Run `data-mate mcp stop`, then `data-mate mcp autostart enable` from the agent's normal shell. Verify that `data-mate mcp status --json` shows `autostart.enabled: true` and `mcp_enabled: false`.
2. For successful startup, use the usual login integration that unlocks the account's credential store and grants Data Mate access. Start a fresh systemd user manager on Linux by rebooting the disposable VM and logging in with its password. On macOS, log out and log back into the graphical session. Verify that status shows `succeeded` and MCP enabled without a manual start. Open a new agent session and read the fixture database.
3. Run `data-mate mcp stop` and open another terminal in the same user-manager session. Status must show autostart enabled, the current session stopped and MCP closed. Run `data-mate mcp start` and open a new agent session. Run `data-mate mcp autostart disable` and confirm that agent session can still read. Enable autostart again before the next login.
4. For a blocked start on Linux, reboot, then log in first using an SSH public key while the password-protected GNOME keyring is locked. On macOS, use the test account's Keychain Access settings to require confirmation for reading Data Mate's keyset item, then start a fresh graphical session. Verify MCP stays closed and status shows the failure reason. An interactive Bash/zsh terminal with the loader must display one recovery message, including when the terminal opens during startup. Additional prompts must stay quiet. From another machine, run `ssh test-host true` with the VM's SSH host name and check that Data Mate adds no output.
5. Run `data-mate mcp start` interactively and authorize access. Confirm a fresh agent session can read the fixture, status reports recovery and a new terminal has no outstanding reminder. Uninstall the candidate from the test account and check that its login task is gone.

## 13. Production distribution and terminal integration

This section defines the implemented distribution contract. Public release availability still requires publication and the native acceptance gates in section 13.8; implementation alone does not establish release readiness. It extends the existing ownership, SQLite, Keychain, and lifecycle contracts. Production installation requires neither a checkout nor Go, Xcode, Homebrew, Docker, or administrator access. Releases target native macOS arm64 and Linux x86_64, with platform and native-library compatibility checked before publication.

### 13.1 User workflow and command availability

Publish the bootstrap as a GitHub release asset built from `scripts/install-release.sh`; retain `scripts/install.sh` for development. Install the latest stable release with:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/swqa7697/data-mate/releases/latest/download/install.sh | /bin/bash
```

The bootstrap contains function definitions followed by one final entry call so a truncated download cannot execute a partially received installation sequence. It installs for the invoking user, including root when invoked by root, and reports the installed version, absolute executable path, and shell activation instructions. It never starts the service, registers agents, or accesses Keychain.

| Command                                                 | Behavior                                                                                                                                    |
| ------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `data-mate upgrade`, `data-mate update`                 | Install the latest stable release through the shared release engine; same-version reinstall safely refreshes the executable and shell setup |
| `data-mate uninstall [--purge] [--yes]`                 | Preview and confirm the production cleanup scope; `--yes` supplies explicit noninteractive confirmation                                     |
| `data-mate completion zsh`, `data-mate completion bash` | Write a completion script to stdout without installing or sourcing it                                                                       |

Upgrade and uninstall are production-only. Development help omits them; attempts exit 2 with the relevant `make install` or `make uninstall` guidance before network access or mutation. Completion is available in both environments. Uninstall confirmation defaults to No; cancellation exits 130, and noninteractive uninstall requires `--yes`. Existing operational/invalid-input exit codes remain unchanged.

### 13.2 Paths, environment identity, and inventory

```text
~/.local/bin/data-mate -> ~/.local/share/data-mate/bin/data-mate
~/.local/share/data-mate/
  bin/data-mate                  # Stable signed executable path
  data-mate.db                   # Same direct data-root layout as development
  installation.json             # Fixed root identity and store ownership
  distribution.json             # Production artifact inventory
  known_hosts                   # When enrolled
  shell/                        # Owned PATH/completion loaders and generated scripts
  ...                           # Existing locks and optional service/agent records
```

The executable binding remains separate from the data-file inventory even though the production executable is inside the production directory. Production always resolves `~/.local/share/data-mate` from the current user's OS account home; it does not apply the development sibling-directory rule or accept an environment/configuration variable as an alternate root. Symlink invocation and a changed working directory resolve the same installation. Build metadata identifies `development` or `production`, and persisted inventory must agree; moving a development binary or passing `--root` cannot enable production upgrade/uninstall behavior. `VERSION` remains the only checked-in application version source.

Register the persistent `--root` flag only in the development command tree. Production rejects `--root`, including `--root=<path>`, as invalid input with exit 2 before filesystem mutation, service startup, Keychain access, or network activity; production help and completion omit it. Reject the flag even when its value equals the fixed production path. Development retains its current absolute override, executable-relative default, `make dev` invocation, and isolated test roots. Select the environment before flag registration from build metadata, never from user flags or the presence of a directory. Keep shared store operations parameterized by an already-resolved root so this CLI policy does not require duplicating storage logic.

Production agent registration uses `<absolute-binary> mcp bridge` without a root argument. Production launchd service, installer, upgrade, and hidden cleanup entry points resolve the same fixed root and verify its recorded identity/executable binding; hidden commands do not reintroduce an arbitrary root option. Development service/bridge/cleanup arguments keep `--root` as today. Reject cross-environment inventory use. Isolated production tests inject the account-home/path resolver through test seams rather than adding a production override.

New production installations have one root and no custom-root enrollment. The PRD's previously recorded custom-root cleanup requirement is recovery-only: if a supported legacy inventory contains exact owned roots, retain and verify that inventory for cleanup, never expose those roots for normal production use or silently migrate them. An initial release with no such records needs no root index; unknown legacy formats fail closed with recovery guidance. Cleanup must preserve unrelated development roots.

Installation identity version 3 retains environment, UUID, root digest and credential namespace. Its legacy pending-distribution field is read for migration and cleared by successful installation; new distribution operations never set it. Service records use protocol 3. Status JSON version 3 reports autostart and retains the optional blocking owner.

The version-1 distribution receipt stores the release version, installation association and shell startup paths. It can decode previously published receipts, including retained and interrupted installations, without consulting historical inode/device values, file hashes, directory inventories or publication phases. Preserve the installation UUID, database and keyset account when adopting these states. Legacy purge intent still requires finishing credential deletion; it cannot be cleared by installing.

Use ordinary file operations for existing directories and user-managed symlinks, including `.local`, `.local/bin`, the data root and binary directory. Do not inspect ancestor owners or permission bits, change existing directory modes, or require manual permission repairs. Create new private application data with restrictive defaults and keep credential/service identity checks. Refuse an unrelated command at `~/.local/bin/data-mate`. Only recognized Data Mate command links are replaced or removed. Report actual filesystem operations and paths when access fails.

### 13.3 Release artifacts and trust

Build on native Apple Silicon with the pinned Go toolchain, cgo, and macOS SDK. Publish a clean `v<VERSION>` tag as a stable GitHub release containing `install.sh`, a raw `data-mate_darwin_arm64` executable, `SHA256SUMS`, and bounded release metadata declaring platform, minimum OS version, version, and supported store/inventory versions. A raw binary avoids archive extraction and path-traversal handling. Verify that native dependencies resolve only to supported macOS system libraries/frameworks; no dependency may resolve into a developer's Homebrew or build directory.

Sign the executable with a stable Developer ID Application identity and notarize the release before marking it stable. Validate signature, expected Team ID and code identifier, and platform policy before executing downloaded code. Do not disable Gatekeeper or strip quarantine to make installation succeed. Apple's [Developer ID guidance](https://developer.apple.com/developer-id/) and [notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) define the distribution checks. Signing credentials and the actual Team ID are release prerequisites, not values to invent in source. Verify Keychain access across a signed upgrade with isolated native fixtures; preserve existing keys if authorization requires another prompt.

Bootstrap and upgrade download verification require a valid signature from the pinned Developer ID publisher, but do not request an online notarization lookup or impose the `notarized` code requirement. Signing and fresh-runner release acceptance still verify notarization before publication. Leave macOS certificate, Gatekeeper, and execution policies intact; this does not guarantee that all OS security checks work offline. The Go verifier preserves cancellation and the existing per-command timeout.

The bootstrap is trusted through the documented HTTPS repository URL. Release downloads use HTTPS, verify SHA-256 against the exact release manifest, and verify the pinned signing identity; a checksum downloaded beside an artifact is an integrity check, not independent publisher authentication. Use standard HTTPS clients with normal proxy configuration and HTTPS redirects, set time and size bounds, reject incomplete responses, and never evaluate metadata as shell code. Pin all assets to one resolved release tag so a concurrent publication cannot mix versions. Use [immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases) to prevent replacement of a published tag or assets. Drafts, prereleases, unsupported platforms, and automatic downgrades are excluded.

Release-author tooling is development-only Go/Bash under `internal/devtools` and `scripts`. The `bump-major/minor/patch` Make targets update only `VERSION` and the dated changelog; `release-commit` previews and confirms staging, committing and pushing those files from a non-main/master branch, using `release data-mate: X.Y.Z`. The shared `release-pr` instructions live in `.agents/skills/release-pr`, with `.claude/skills/release-pr` symlinked there. `release-pr` operates on remote refs and opens or locates a PR into `main` without Git mutations. `make tag` requires clean current `main`, matching release notes, no conflicting release tag, and an interactive CAPTCHA before creating and pushing an annotated stable tag. Failed pushes preserve the local commit/tag for explicit recovery.

The release workflow triggers on version-shaped tag pushes, then enforces strict stable version syntax, agreement with `VERSION`, nonempty matching changelog notes, and membership in `main` history. Tag pushes are the only trigger; failed runs can be retried without manual dispatch. Subsequent jobs check out the validated commit SHA. Format/lint/unit/race/build checks run in the separate CI workflow; the release workflow does not add those test stages. Signing uses the tag-restricted `release` environment and ephemeral Keychain. Native candidate trust/tamper regression and separate fresh macOS 15 arm64 acceptance precede automatic publication. Per-tag workflow concurrency prevents competing runs for the same release.

Only the publication job has repository contents-write permission. It refuses existing releases, creates a draft, uploads exactly the platform distribution assets listed in section 13.9, checks their sizes and SHA-256 digests against GitHub's asset records, and rechecks the remote tag before publishing. Signing diagnostics stay in the retained workflow artifact bundle. Failures before publication leave drafts unpublished; retries require inspecting state and, if rebuilding, explicitly deleting only the unpublished draft while retaining its tag. Published releases are never overwritten or retagged. Administrators maintain the immutable-release setting; the workflow token has no administration permission to inspect or change it, and publication verifies the resulting release's immutable flag.

### 13.4 One install and upgrade engine

`scripts/install-release.sh` is a small bootstrap using the macOS-provided Bash and system download/signature tools. It downloads and verifies the stable executable in a private staging directory, then invokes its hidden installation entry point. Existing `data-mate upgrade` performs the same acquisition and delegates to that same entry point in the verified target executable. Neither route builds Go code or fetches and executes a mutable branch script. Release resolution, verification, inventory publication, and recovery belong in a concrete `internal/distribution` package; reuse config/lifecycle/agent cleanup operations instead of duplicating those responsibilities in Bash.

1. Resolve one stable release, download all assets from that version and verify checksums and the pinned publisher before executing the candidate. Native architecture, library and build-image policy are release acceptance checks. Keep download size/time bounds and existing metadata/hidden entry points so published clients can upgrade.
2. Prepare a complete executable sibling in the target directory. Acquire the distribution operation lock, then lifecycle and state locks in the existing order. Recheck the version and credential purge state after locking. Installation only initializes nonsecret local state; no service manager or keyring is required, and no service is started.
3. If a service record exists, verify and stop only this installation's service while holding lifecycle through executable publication. Never stop a competing production/development installation. With no record, do not query the service manager.
4. Atomically replace the executable. Publish the command link, generated completion/loaders and recognizable shell blocks. Preserve UUID, credentials and database contents. No installed signature copy or repeated publisher verification is needed for already-running code.
5. Leave the service stopped for this session, preserve the login registration and print activation/restart instructions. Shell setup errors warn while the installed executable remains usable. Other post-replacement failures return an error and are resolved by rerunning the same installer/update path.

Download, verification and pre-replacement failures preserve the old executable. The sequence is deliberately not a transaction across files: there is no exact rollback, global pending block, per-file journal, persistent helper or guarantee of zero residue after arbitrary interruption. Operation locks still detect stale waiters; lifecycle locks exclude concurrent startup and replacement. Only explicitly recorded, scope-checked legacy staging/rollback/helper paths are cleaned during adoption; never scan the account for filename prefixes. Unknown files remain untouched.

Store schema compatibility is checked before stopping an existing service. A future incompatible schema migration requires a separate design; executable replacement does not imply a SQLite rollback.

### 13.5 Tab hints and shell activation

Use the pinned [Cobra completion support](https://cobra.dev/docs/how-to-guides/shell-completion/) to generate zsh and Bash scripts from the command tree, with descriptions where the shell supports them. Expose only those two shells initially. No separate completion daemon, package manager, or network lookup is required.

| Input before Tab                                      | Candidates                                           |
| ----------------------------------------------------- | ---------------------------------------------------- |
| `data-mate `                                          | Public commands for the active environment           |
| `data-mate db `                                       | Database subcommands and aliases                     |
| `data-mate db edit `                                  | Saved connection aliases from the selected root      |
| `data-mate db import ` or `data-mate db export `      | Local `.csv` paths                                   |
| A flag with a finite value set or explicit local path | Allowed values or appropriately filtered local paths |

Alias completion also applies to remove/rm, test, and describe. It uses the existing passive nonsecret store reader against the fixed production root or the development root selected by its default/explicit `--root`, and never starts a service, creates files, accesses Keychain, or queries a database. Bound the lookup to 100 ms, 256 candidates, and 64 KiB of output; unavailable, locked, missing, or invalid state yields no dynamic candidates without terminal diagnostics. Static command/flag completion remains available. Disable arbitrary filename fallback for alias and secret-valued arguments. Omit hidden service/bridge/install commands and suppress schema catalog completion because that would require live database access. Escape shell metacharacters and omit candidates containing control characters; a stored alias is data, never shell code.

Install generated scripts and small shell loaders under the owned `shell/` directory. By default, the installer configures the user's supported login shell with one uniquely marked block sourcing its absolute loader path, and records the startup file path. A bootstrap `--no-shell` option installs the executable/completion assets and prints manual activation instructions without modifying shell startup files. Unsupported shells receive manual PATH guidance. Installer output distinguishes successful binary installation from incomplete shell setup.

For zsh, use `${ZDOTDIR:-$HOME}/.zshrc` after validating an explicit absolute `ZDOTDIR`. The loader adds `~/.local/bin` to PATH only when absent, reuses an existing completion system or initializes it without writing a new dump, then sources the generated script. Do not bypass completion-directory security checks, rewrite user completion styles, or install a global zsh plugin. This follows the [zsh completion initialization contract](https://zsh.sourceforge.io/Doc/Release/Completion-System.html). For Bash, cover interactive non-login startup via `.bashrc` and login startup via the first existing `.bash_profile`, `.bash_login`, or `.profile` (creating `.bash_profile` only if none exists); loaders are idempotent when both paths run. Validate the generated script on macOS's system Bash as well as zsh before claiming support.

Follow startup-file symlinks when updating their targets; preserve the original links, existing modes and unrelated contents. Use a single identifiable marker pair for repeatable replacement/removal without file fingerprints. Ambiguous markers or unwritable files produce warnings rather than rolling back installation. Loader and completion source statements check readability, so interrupted removal does not cause shell startup errors. New terminals receive PATH and completion setup automatically. A child installer cannot change its parent shell: print a correctly quoted source command to activate the loader immediately, or advise opening a new terminal. Report PATH shadowing when another `data-mate` still resolves first. Development installation never changes user shell startup files or the production symlink; developers can explicitly source generated completion for their installed development executable.

### 13.6 First-wins service exclusion

Allow one Data Mate service per OS user across the fixed production installation and development checkouts. Management-only services also occupy this slot: allowing both environments to hold credentials and perform database work would undermine the PRD's service exclusion. Passive list/status/completion and filesystem-only install operations remain available in the other environment.

Use one fixed launchd label, `com.data-mate.service`, in the existing per-user GUI domain. Launchd registration arbitrates concurrent bootstraps; retain per-root lifecycle locks for root mutations. Every job inspection verifies the owning root, installation UUID, environment, executable binding, and ProgramArguments before reuse or cleanup. Only the process launched under that verified job may serve requests; direct invocation of an internal service command cannot bypass exclusion. There is no shared profile store or fallback to the winner's credentials.

A losing start or management operation exits 1, identifies the owning environment/root safely, and prints the owning installation's explicit stop command. It never stops the winner, changes its registration, or silently switches profiles. Status reports the selected installation's state and the blocking owner separately. Stop/uninstall for one root cannot boot out another root's job. A stopped/crashed job must be removed through ownership-verified lifecycle recovery before another root acquires the label; a PID alone is insufficient evidence.

Agent registrations remain installation-owned. After an explicit stop, an unchanged registration recorded as owned by another Data Mate installation may be removed only through that installation's verified adapter cleanup before replacement; arbitrary same-name entries remain conflicts. Extend the start workflow to report and guide that handoff instead of overwriting a stopped environment's registration. Older development builds using per-root labels must be stopped with their original tooling before adopting the shared-label contract; mixed legacy versions cannot claim enforced exclusion.

### 13.7 Complete terminal uninstall and recovery

Production uninstall is a repeatable sequence in the current process, using the fixed installation paths and recorded shell/agent locations:

1. Hold the distribution and lifecycle locks. Remove the owned login task, stop the verified service and remove owned agent registrations. Without a service record, do not require an available service manager. Report genuine service/registration errors before deleting the executable.
2. Remove recognizable shell blocks, known completion/loaders and this installation's command symlink. Follow user-managed startup links while preserving links, mode and unrelated content. Ambiguous shell blocks are retained with a warning, allowing other cleanup to continue.
3. By default retain profiles, encrypted credentials, host pins, UUID/keyset identity and the minimal reuse state. With `--purge`, delete existing or initializing OS keysets first, then SQLite and identity. A never-used installation needs no keyring. Credential failures preserve data and retry identity.
4. Remove the executable and known installation files, then empty application directories. Already-absent files succeed. Keep user directories, their symlinks and unrelated contents. Never recursively delete a user's directory or shell/agent config.

Unix allows the running process to unlink its own executable. There is no persistent cleanup helper, helper signature or new account-home terminal receipt. The small root-local credential purge tombstone remains only to protect key-deletion ordering and retry identity. Default uninstall followed by reinstall reuses the same UUID, ciphertext and OS keyset. Normal completed cleanup removes this project's runtime files; arbitrary interruption may leave temporary files, and rerunning completes known-path cleanup.

Read published receipts to clean explicitly recorded staging/rollback/helper paths after validating their scope. Historical inode/device identity is ignored. Old account-home terminal receipts are removed only when their recorded purge cleanup has completed. A bootstrap `--uninstall --purge` downloads and verifies a candidate, then directly resumes cleanup without reinstalling or accepting `--root`.

### 13.8 Implementation acceptance boundaries

Extend existing CLI, config, lifecycle, agent, and installed-binary regressions first, following the test-growth ladder in AGENTS.md. Release transport/signature seams use local fixtures and synthetic identities; ordinary tests must never fetch a real release or edit actual user shell/agent files. Required behavior coverage includes:

- Fresh install and reinstall without Go; release-image OS/architecture validation, root-account installation, unrelated target collision, download truncation, invalid checksum/signature, prerelease/downgrade rejection, and concurrent release publication.
- Production rejection of both `--root` forms before side effects, including hidden entry points; unchanged development overrides, executable-relative defaults, and `make dev`; production service/bridge/cleanup root agreement and refusal of environment-based root redirection.
- Both installer rerun and upgrade/update reaching the same publication path; same-version reinstall, failed replacement and interrupted completion/retry, purge races, incompatible store refusal, and preservation of credentials and development roots.
- Real isolated zsh and system Bash startup plus completion callbacks: commands/flags, aliases with shell metacharacters, fixed production and selectable development roots, absent/locked stores, no secret/service effects, repeated install, edited shell blocks, and removal of owned setup.
- Simultaneous development/production/management starts with exactly one winner; loser diagnostics, explicit handoff, crash recovery, and inability of stop/uninstall to target the other installation.
- Default uninstall followed by credential reuse; purge after default uninstall; interrupted key deletion and direct cleanup retry; supported legacy cleanup records and relocated agent configs; complete managed-artifact removal while preserving unrelated content.

Run the repository's ordered code checks when implementation lands. The release workflow builds/signs/notarizes native artifacts and validates the same candidate on a separate fresh macOS 15 arm64 runner, using system tools without a Go setup or build. Acceptance verifies checksums, publisher/notarization and compiled metadata before executing installation, passive listing/status, Bash/zsh completion, same-version reinstall, credential-preserving uninstall, reinstall, and purge. It uses the disposable runner's real account home; no production root override is introduced. The acceptance script refuses ordinary workstation execution.

GitHub-hosted images contain developer tools, so this automated publication gate is narrower than a physically toolchain-free host test. Interactive Keychain access across signed upgrades, actual agents, and database integrations remain isolated opt-in checks; passing automated acceptance does not claim those checks passed. Keep database integration local and opt-in as before. Retain workflow signing diagnostics for failed-run investigation, and report native/hosted checks as unverified until an actual successful run. Update README usage and changelog only as behaviors become available.

### 13.9 Linux distribution and release operations

Linux supports x86_64 with glibc 2.39 or newer, using Ubuntu 24.04 as the build baseline. Source builds remain native Go/cgo. Hosted Linux jobs use `ubuntu-latest`; release construction builds inside the digest-pinned Ubuntu 24.04 image in `scripts/release-linux-build.sh`, using the pinned Go toolchain and downloaded module cache. The builder has no signing key or network access during compilation. Production requires Bash, curl, core system utilities and OpenSSL for bootstrap verification, not Go or a compiler. Runtime database/service operations require a systemd user manager and persistent Secret Service keyring. zsh is optional; both completion-generation commands remain available.

The Linux service is a transient `com.data-mate.service` user unit, with `Type=exec`, `Restart=no`, private umask, a five-second stop timeout, and independent activation by the optional production login task. Systemd arbitrates competing starts with fail-on-existing semantics. The owned `service.unit.json` descriptor replaces the macOS plist. Structured unit properties, exact arguments, installation identity, executable and nonce must match before admission or cleanup. Peer authentication uses `SO_PEERCRED` and hashes the executable handle under `/proc/<pid>/exe`. Private runtime sockets live under `/tmp`; production/development root and ownership rules otherwise remain the same. No system-wide service or administrator access is required for application operation.

Keep the existing macOS assets (`install.sh`, `data-mate_darwin_arm64`, `release.txt`, `SHA256SUMS`) and the exact three-entry macOS checksum manifest so published clients can upgrade. Linux adds `data-mate_linux_amd64`, `data-mate_linux_amd64.sig`, `release_linux_amd64.txt`, and `SHA256SUMS_linux_amd64`. The Linux checksum manifest contains the installer, binary, signature and Linux metadata. Metadata retains format 1, version/platform/store/inventory fields, replacing `minimum_macos` with `minimum_glibc` only for Linux. Acquisition selects the host platform and pins all downloads to the resolved stable tag.

Linux executables carry a detached RSA-3072 PKCS#1 v1.5/SHA-256 publisher signature. The public key is pinned in the executable and bootstrap, never trusted from a downloaded release. Verify the signature before executing a candidate; then compare its compiled metadata with the downloaded metadata. Release acceptance checks ELF architecture, supported native libraries, absent custom library search paths and host glibc. The installer/updater verifies the detached signature before executing a candidate; installation does not retain signature copies or verify already-running executables again. Uninstall needs neither a signature sidecar nor a helper.

The protected GitHub `release` environment contains `LINUX_SIGNING_PRIVATE_KEY` alongside the existing Apple secrets. The Linux private key remains only in that secret after provisioning; signing jobs materialize it in a private temporary directory and delete it on exit. The public key and its SHA-256 fingerprint may be retained. Do not rotate the key casually: already installed clients pin the previous publisher, so rotation requires an explicitly designed signed transition.

The release workflow retains validate → signed-artifacts → acceptance → publish. Validation and publication run on `ubuntu-latest`; only signed-artifacts and acceptance have platform matrices. Both candidates must pass the existing native candidate/tamper test and the existing fresh-runner install/list/status/completion/reinstall/uninstall/purge acceptance before one immutable release is published. macOS additionally retains notarization checks; Linux uses Bash and executes zsh only if installed. Linux passive acceptance installs and removes a fresh installation without provisioning a keyring. Systemd and credential stores are needed only for operations that actually use those integrations. No unit, race, PostgreSQL, keyring, service-integration or extra acceptance suites are added to this workflow. The ordinary CI workflow retains its three job groups on both platforms. Each group has an aggregate gate with the original required-check name, preserving existing main-branch protection while requiring both platform jobs to succeed.

Local native Linux provider checks use a private D-Bus/Keyring fixture with synthetic credentials; service checks require explicit opt-in and a vacant service slot. Their success does not establish hosted release success, actual agent interoperability or PostgreSQL integration results. Preparation leaves VERSION, Git commits/tags and publication unchanged until explicitly requested.
