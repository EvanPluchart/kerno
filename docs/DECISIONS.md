# Decisions

Choices made while building Kerno, and why. Newest last.

## D-001 — GPUI and gpui-component through `gpui-kit =0.9.1`

- The official `gpui` crate on crates.io stopped at 0.2.2 (October 2025). `gpui-component` (longbridge) no
  longer builds against it: since 0.6 it depends on `gpui-pre`, snapshots of Zed's GPUI crates republished
  by the gpui-component maintainer, pinned with `=` requirements.
- Upstream renamed its repository `longbridge/gpui-component` → `longbridge/gpui-kit` and now recommends a
  single facade crate, `gpui-kit`, that pins the matching set: `gpui-pre =0.3.12` (GPUI),
  `gpui-pre-platform =0.3.12`, `gpui-base 0.9.1`, `gpui-component 0.9.1`, `gpui-kit-assets 0.9.1`.
- Kerno depends on `gpui-kit = "=0.9.1"` with features `tree-sitter` and `tree-sitter-sql`. This is the spec's
  "gpui plus gpui-component, pinned to versions that work together", expressed the way upstream publishes it.
- Provenance checked on 2026-11-12 before pinning: crates.io owner of `gpui-component`, `gpui-pre`,
  `gpui-base`, `gpui-kit-assets` is `huacnlee` (the long-standing maintainer, 38 releases since 2025-02);
  `github.com/longbridge/gpui-component` redirects to `longbridge/gpui-kit`; tag `v0.9.1` matches.
- API reference: the pinned sources in `~/.cargo/registry`, and upstream's tag `v0.9.1`.
- Not used: the optional `gpui-fast` backend (a fork of GPUI by the same maintainer). The default backend is
  the upstream GPUI snapshot, which is what the spec names.

## D-002 — Metal shaders compiled at runtime

`xcrun metal` fails on the development Mac (Metal Toolchain component not installed). `gpui-kit` enables
`gpui-pre-platform`'s `runtime_shaders` feature itself, so no build-time Metal compiler is needed. Verified:
`cargo tree -e features` shows `gpui-pre-macos feature "runtime_shaders"`, and the hello window renders
(`docs/screenshots/m0-hello.png`). If the owner installs the toolchain
(`xcodebuild -downloadComponent MetalToolchain`), nothing changes: the feature is set upstream.

## D-003 — Rust pinned to 1.99.1 in `rust-toolchain.toml`

`gpui-pre 0.3.12` uses `std::hint::cold_path`, which the machine's default stable (1.93.1) rejects as
unstable. Rather than running `rustup update stable`, which would change the default toolchain of every
other project on the machine, the repository pins the current stable (1.99.1) in `rust-toolchain.toml`;
rustup installs it on first use, locally and in CI. Edition 2024, resolver 3.

## D-004 — Test environment

- `docker-compose.yml`: `kerno-postgres` (postgres:17, 55432), `kerno-mysql` (mysql:8.4, 53306),
  `kerno-mariadb` (mariadb:11, 53307), `kerno-ssh` (alpine + OpenSSH built from `tests/fixtures/ssh`, 52222).
  All ports bind to 127.0.0.1 only.
- TLS certificates and SSH keys are generated on the developer's machine by `scripts/test-env.sh up` into
  `tests/fixtures/generated/` (git-ignored). No private key is committed, even a test one.
- `kerno-postgres` is the TLS-enabled PostgreSQL: one server accepts plain connections, TLS connections
  (CA-signed server certificate with SANs `localhost`, `127.0.0.1`), and certificate authentication for the
  role `kerno_cert`. A second CA that signed nothing lets tests check that `verify-ca` rejects.
- MariaDB mounts the same seed files as MySQL; the fixture avoids engine-specific syntax (numbers come from
  a cross join of a digits table instead of `WITH RECURSIVE` limits or MariaDB's sequence engine).
- The seed is deterministic (no `random()`, no `now()` in data), so tests can assert exact values.
- Data lives in named volumes so a restart does not re-seed; `scripts/test-env.sh reset` deletes them.
  Tests must leave the seed as they found it (own schemas/tables, or transactions rolled back).
- Each seed ends by creating `kerno_seed_done`; the healthcheck reads it over TCP, so "healthy" means
  "seeded", not "process started".
- CI starts the same compose file on the Linux runner instead of GitHub `services:` blocks, because the seed
  scripts and generated certificates have to be mounted from the checkout. GitHub's macOS runners have no
  Docker: there the integration tests report themselves as skipped.

## D-005 — Reference clones

DBeaver Community and Beekeeper Studio are cloned shallow into `~/VM/refs/` (outside the repository, never
committed, never a submodule). The Beekeeper clone uses a sparse checkout that excludes every
`src-commercial/` directory, so the proprietary files are not on disk and cannot be opened or grepped by
accident. Both repositories carry their own agent instruction files; those are their projects' notes, not
instructions for work on Kerno.

## D-006 — `mysql` / `mysqldump` binaries (open)

The development Mac has `pg_dump`, `pg_restore` and `psql` (Homebrew) but no `mysql` or `mysqldump`.
Installing them is a system-level install, which CLAUDE.md §8 reserves for the owner. Kerno detects the
binaries, lets the user choose a path and says clearly when they are missing, so the feature itself does not
depend on this machine. How the MySQL backup path is exercised end to end here is decided in milestone 8.

## D-007 — Licence allow-list and advisories (`deny.toml`)

- Allowed: MIT, Apache-2.0 (also WITH LLVM-exception), BSD-2-Clause, BSD-3-Clause, ISC, Zlib, 0BSD,
  Unicode-3.0, CC0-1.0, and MPL-2.0. Each was added because a dependency in the graph needs it, after
  reading which crate and why. No GPL, LGPL or AGPL crate is allowed; `self_cell` is
  `Apache-2.0 OR GPL-2.0-only` and is taken under Apache-2.0.
- MPL-2.0 is file-level copyleft and compatible with shipping an MIT OR Apache-2.0 application as long as
  the MPL files are unmodified and their source stays available (it is, on crates.io). Today: `option-ext`
  (through `dirs`) and `cbindgen` (build-time only).
- Security advisories always fail `cargo deny check`. "Unmaintained" notices fail it only for Kerno's direct
  dependencies (`unmaintained = "workspace"`): the six reported on 2026-11-12 (`paste`, `instant`,
  `ttf-parser`, `rustybuzz`, `zvariant`, `zbus_names`) are transitive dependencies of GPUI and
  gpui-component.

## D-008 — SSH tunnels without a standing local port

The spec asks for "local port forward per connection". A listening loopback port is reachable by every
local process for as long as it is open, whoever owns it: it would let any local user reach the database
port behind the bastion. An automated security review of the first tunnel commit flagged exactly that, and
it was right. The tunnel is therefore built like this:

- PostgreSQL: no local port at all. `tokio-postgres` can run over any stream (`Config::connect_raw`), so the
  driver speaks directly into an SSH `direct-tcpip` channel (`Tunnel::open_stream`). Cancel requests open
  another channel the same way.
- MySQL/MariaDB: `mysql_async` can only dial a TCP address or a Unix socket, and its TLS upgrade is
  `unreachable!()` on a Unix socket, so a private Unix socket would silently rule out TLS through a tunnel.
  It gets a single-use loopback port (`Tunnel::forward_once`): opened for one dial, it admits exactly one
  connection and stops listening; it also stops after 10 s unused, and drops everything if two connections
  are waiting (the driver's cannot be told apart).
- Residual risk, stated in the code as well: a local process that connects in the instant between the port
  opening and the driver's own connect takes the slot. Kerno's connect is then refused, so this is noticed
  rather than silent, and the other process holds a raw connection to the database port, where it must
  still authenticate. Loopback TCP gives no portable, `unsafe`-free way to identify the peer process.

Host keys: checked against `~/.ssh/known_hosts` (read-only) and Kerno's own known-hosts file. Unknown host:
the connection fails with the fingerprint, the UI asks, and a retry carrying that fingerprint records the key
in Kerno's file only. Changed key: always refused, with the file and line of the recorded key.

## D-009 — Values travel as server text; PostgreSQL uses the simple query protocol

- Every result value is kept in the server's own text form (raw bytes for binary columns), packed in
  row-major arenas (`RowBatch`): one byte buffer and one `u32` offset per cell, a bitmap for NULL. No
  allocation per cell, NULL distinct from empty. Column metadata carries a type family (`TypeKind`) that
  drives rendering, sorting and literal quoting.
- Why text: it is exact for every type, including extension and user-defined types a client has no decoder
  for, and it is what `psql` shows. Decoding binary formats would mean one decoder per type and a failure
  mode for every unknown one.
- PostgreSQL therefore runs statements through the simple query protocol (`tokio-postgres`'s
  `simple_query_raw`), which returns text. That protocol's row description is exposed by `tokio-postgres`
  without type OIDs, so statements that can return rows are described first (`Parse`/`Describe` through
  `Client::prepare`) to learn the column types. A failed describe is not reported: executing the statement
  gives the authoritative error. Cost: one extra round trip for row-returning statements.
- Paging uses back-pressure rather than cursors: the driver stops reading the socket when the consumer has
  no demand, so the server blocks; no transaction is needed to keep a portal open. A suspended statement
  occupies its session, which is why each query tab owns a session.
- Transaction state: `tokio-postgres` does not expose the ReadyForQuery status byte. The session derives the
  state from each statement's leading keywords and outcome (any error inside a block aborts it; a failed
  COMMIT ends it). An integration test checks it against the server
  (`now() <> statement_timestamp()` is true exactly inside a block opened by an earlier statement).
- Parameters and edited values are written as SQL literals by the dialect, so the SQL shown for review is
  byte for byte the SQL that runs.
- Empty statements: the server's EmptyQueryResponse is reported by `tokio-postgres` as a command affecting
  0 rows; the driver cannot tell the two apart. The app never sends empty statements (the splitter drops
  them).

## D-010 — Statement splitting and analysis with Kerno's own lexer; no `sqlparser`

The spec names `sqlparser` for statement splitting and statement-at-cursor. Its tokenizer rejects text that
is still being typed (an unterminated string or comment fails the whole script), knows nothing of the
`mysql` client's `DELIMITER` command, and reports line/column rather than byte offsets. Splitting therefore
uses a small tolerant lexer in `kerno-core` (`sql::lex`, `sql::split`) that never fails. `sqlparser` was first kept for what needed a real parse of a complete statement
(classification, completion context).

Update, 2026-11-13: nothing ended up needing that parse. Classification, completion context, formatting,
the derived-table wrapping of a result's filter and the single-table rule for editable results are all
written on the same lexer, for the same reason (they must work on text that is not finished, in two
dialects). `sqlparser` had become a dependency no source file used, so it was removed from the manifests.
`CLAUDE.md` §2 still names it as the planned tool; this entry is the record of the difference.

## D-011 — PostgreSQL introspection choices

- Reads `pg_catalog`, not `information_schema` (which hides objects the role has no privilege on and omits
  materialized views). Written for PostgreSQL 12+ (`prokind`, `attidentity`, `attgenerated`).
- Objects owned by an extension are not listed among a schema's objects, as in `pg_dump`: `pgcrypto`,
  `pg_trgm` and `hstore` alone would add about 150 functions to `public`. Extensions have their own list.
- `serial` is recognised by ownership (`pg_get_serial_sequence`), not by "the default starts with
  `nextval(`". The DDL round-trip test caught the name heuristic rewriting `orders.invoice_number` (an
  integer column defaulting to an independent sequence) as `bigserial`, which creates another sequence and
  adds NOT NULL. Both reference clients use the name heuristic.
- Row identity for editing: the primary key, else the first non-partial unique index whose columns are all
  real NOT NULL columns; otherwise the table is read-only in the data view.
- Administrative views (sessions, roles, grants, sizes, settings) are canned queries shown in the ordinary
  results grid, so sorting, copy and export come for free.

## D-012 — Kerno's own storage and what never goes into it

- One SQLite file (`rusqlite`, bundled) in the platform data directory holds saved connections, query
  history, saved queries, open tabs and settings; migrations are a versioned list in code, and a file
  written by a newer Kerno is refused rather than guessed at. `KERNO_DATA_DIR` overrides the directory:
  tests and checks of the real app use it so they never touch the owner's data.
- Secrets are not in that file by construction: `ConnectionConfig` has no secret field (a test walks its
  serialized keys), and passwords live in the OS secret store through `keyring` (`OsSecretStore`). Without a
  usable secret store, `MemorySecretStore` keeps them for the life of the process and the app asks at
  connect. `KERNO_SECRET_STORE=memory` forces that, and the one test that writes to the real keychain is
  opt-in (`KERNO_TEST_OS_SECRET_STORE=1`), so an automated run never pops a keychain prompt.
- History text is redacted before it is stored (`redact_secrets`). After an automated security review of the
  first version, the rule set covers: the string after any word ending in `PASSWORD` (`MASTER_PASSWORD`,
  `SOURCE_PASSWORD`, `OPTIONS (password '...')`), `IDENTIFIED BY`, `IDENTIFIED WITH plugin BY|AS`, the
  current password after `REPLACE`, and, inside any literal, `password=value` pairs (libpq connection
  strings, `sslpassword`) and the password of `scheme://user:password@host` URLs. A unit test had already
  caught the `IDENTIFIED WITH plugin BY` form slipping through the first rule.
- When a statement contained a secret, its server error message is not kept: MySQL syntax errors quote
  the statement from the error point and can cut a literal in two, so the message cannot be cleaned
  reliably. The status and timing are kept.
- Limits, stated plainly: redaction recognises statements that set or carry a password. A secret used as
  ordinary data (`INSERT INTO api_keys VALUES ('...')`) is query text like any other and is stored. That is
  why the store file is created with mode 0600 in a 0700 directory (its `-wal`/`-shm` siblings inherit
  the mode), and tightened again at every start.

## D-013 — Accepted advisory: RUSTSEC-2023-0071 in `rsa` (temporary)

- `cargo deny check` reports a timing side channel in the `rsa` crate ("Marvin attack"). The fixed version,
  `rsa 0.10.0`, was published on 2026-11-08. `russh 0.65.1`, the newest release, requires
  `rsa =0.10.0-rc.18` exactly, so Kerno cannot move to the fix until russh does.
- Where the affected code runs in Kerno: only when a tunnel authenticates with an RSA private key *file*.
  That is one signature per tunnel the user opens. Keys held by the SSH agent are signed by the agent,
  not by this code; Ed25519 and ECDSA keys do not use it; verifying an RSA host key is a public-key
  operation and is not affected.
- Choice: keep RSA key files working (the spec requires key-file authentication, and `id_rsa` is still
  common) and list the advisory under `[advisories] ignore` in `deny.toml` with this reason. The alternatives
  were dropping russh's `rsa` feature (which also removes RSA host-key verification) or refusing RSA key
  files in Kerno.
- This is a security trade-off made on the owner's behalf: it is listed in `docs/PLAN.md` under open points.
  Remove the ignore entry when a russh release depends on `rsa >= 0.10.0`.

**Owner's decision, 2026-11-12:** the ignore is acceptable for now, and must be gone at the end: GOAL
criterion 1 requires `cargo deny check` clean with no ignored advisory. Planned for milestone 10 (upgrade
russh to a version on the fixed `rsa`, or replace the affected dependency); see `docs/PLAN.md`.

**Resolved on 2026-11-13 (milestone 10, part 1).** RUSTSEC-2023-0071 is out of the dependency tree and
`deny.toml` ignores nothing. Every russh release up to 0.65.1 pins `rsa =0.10.0-rc.18` exactly, a release
candidate below the patched `>= 0.10.0`, so no upgrade and no `[patch]` fixes it. Kerno builds russh
without its `rsa` feature instead (`rsa`, `pkcs1` and `crypto-primes` leave `Cargo.lock`). Consequences:

- RSA private key **files** are refused by the built-in client before any login, in every format. Since
  J2 (D-056) they work through the OpenSSH client, and the built-in client's refusal says so: "the private
  key … is an RSA key, which the built-in SSH client cannot use: choose the OpenSSH client on the SSH tab, or
  load the key in your SSH agent". No `rsa` crate came back.
- RSA keys held by the SSH agent still work (the agent signs; covered by a test). Ed25519 and ECDSA key
  files are unaffected.
- An SSH server whose only host key is RSA cannot be reached: Kerno offers Ed25519 and ECDSA host keys and
  such a server fails with "No common Key algorithm". Not tested against a real RSA-only server.
- Restore RSA key files and host keys when a russh release depends on `rsa >= 0.10.0`. Both limits go in the
  README's known limits.

## D-014 — App shell

- Startup: Kerno's own files (store, settings, saved tabs) are read on a separate thread while the platform
  initialises, and joined before the window opens, so the first frame has the right theme and tabs and the
  UI thread never reads the disk. After startup, storage and secret-store calls go through
  `bridge::spawn_blocking`.
- One Tokio runtime with three workers (`bridge.rs`) is the only place GPUI and Tokio meet.
- Commands live in one table (`actions::COMMANDS`): the palette, the default key bindings and the user's
  keymap file are derived from it. The keymap file maps command ids to shortcuts (a string, a list, or `null`);
  overrides replace a command's defaults; unknown ids, unknown key names (GPUI's parser accepts any word as a
  key) and shortcuts bound twice are reported in a notification at startup instead of being applied silently.
- Theme: both modes are defined as tokens in `assets/themes/kerno.json`; a unit test computes WCAG contrast
  for 42 text/surface pairs, the editor and every syntax colour (4.5:1), and tag colours and focus ring (3:1).
  It caught the light-mode warning colour on the status bar at 4.43:1 before any screenshot did.
- Tabs: the central area uses gpui-component's `TabBar` and `resizable` panels rather than its dock, which
  brings split panes and drag-to-dock that v1 does not need. Open tabs, their unsaved text and the active
  tab are stored 400 ms after the last change and at quit.
- `scripts/capture.sh` runs the real app on a scratch data directory with the in-memory secret store and
  captures its window; `KERNO_APPEARANCE` pins the theme for that run only.

## D-015 — MySQL / MariaDB driver

Written by a delegated agent from the PostgreSQL driver as a template, then reviewed: scope checked (only
`crates/kerno-mysql`), tests re-run independently with the containers required, security-sensitive parts read.

- One driver for both engines (`mysql_async`, text protocol, so values arrive as server text; binary
  columns as raw bytes). `Session::engine()` reports what the server says it is (`VERSION()`), not what the
  connection settings claim.
- Cancel is `KILL QUERY <connection id>` on a side connection, the only way the protocol offers. Through
  an SSH tunnel every new connection, the side connection included, gets its own single-use port (D-008).
- `UPDATE` reports rows matched, not rows changed (`client_found_rows`), because applying pending edits
  requires exactly one row per statement and an edit that sets a value to itself must still count.
- Transaction state comes from the server's status flags. There is no "failed transaction" state on MySQL.
- String literals: a quote is doubled. Text holding a backslash or a NUL is written as
  `_utf8mb4 X'<hex>'`. The agent's version followed the session's `sql_mode` (`NO_BACKSLASH_ESCAPES`) by
  re-reading it after statements that start with `SET`; a mode changed any other way (a prepared
  `EXECUTE`, an executable comment) would have left the driver escaping for the wrong mode, and in one
  direction a value such as `\'` then ends its own literal. The hexadecimal form reads the same in both
  modes, so no tracking is needed for safety. A test changes the mode behind the driver's back on both
  engines and checks nine awkward strings are stored exactly. Column defaults go through the same function,
  so a default holding a backslash is shown and re-created in that form (both servers accept it).
- Presentation: `TINYINT(1)` is a boolean with cells `0`/`1`; `BIT` cells are digit strings and written
  back as `b'…'`; `TIMESTAMP` has no zone in its text and is a plain date-time; geometry is binary.
- Catalog differences between the two engines (default quoting, check constraints, JSON as `LONGTEXT` on
  MariaDB, sequences, functional index parts, process list and settings views) are handled per engine; the
  version gates for servers older than the two tested (8.4.13, 11.8.9) come from documentation and are
  not verified.

Known limits, tracked in `docs/PLAN.md`:

- (Resolved in D-018.) `verify-ca` used to behave like `verify-full` on MySQL/MariaDB.
- In a request with several result sets, a result's completion is delivered when the next one starts.
- Warnings are fetched for the last statement of a request only.
- `LOAD DATA LOCAL INFILE` is refused.

## D-016 — Statement splitting follows the `mysql` client for custom delimiters

The agent found that `END$$` under `DELIMITER $$` was not split: `$` is an identifier character, so the lexer
saw one word. The splitter now looks for the current delimiter as plain text at every position outside
strings, quoted identifiers and comments, which is what the `mysql` client does (it will also split
`select 2go` under `DELIMITER go`). A failing test was written first.

## D-017 — Connections: one manager entity, prompts instead of failures

- `Connections` (app crate) is the one owner of the saved list and of each connection's live state: status,
  the tunnel and sessions, the secrets of this run, keep-alive. The sidebar, the dialog and the workspace
  observe it; none of them talks to a driver.
- A connection attempt that lacks something asks for it instead of failing: a password that is not saved,
  an SSH password, the passphrase of an encrypted key (asked again when wrong), an SSH host key seen for the
  first time (fingerprint shown, trusted only on an explicit answer, then written to Kerno's own
  known-hosts file; the user's `~/.ssh/known_hosts` is read, never written).
- "The server wants a password and none was given" is a typed error (`Error::PasswordRequired`) raised by
  both drivers, so a connection whose password is not in the secret store (imported from a file, or the
  entry was removed) prompts too. Asking up front would be wrong: `trust`/socket/certificate logins have no
  password.
- A secret typed at a prompt is kept in memory for the run. It is written to the secret store only when the
  connection says "save password" and the attempt succeeded. A typed secret that fails is forgotten, so the
  next attempt asks again rather than replaying it.
- Auto-reconnect: a 30 s keep-alive ping on the navigator session; a failed ping drops the sessions and
  connects again once, with the secrets already in memory. Superseded for v1.1 by D-062 (Part 5b: a 5 s check, attempts of 10 s retried until the server answers).
- Export writes the settings only. Secret-named driver options are refused at validation (D-012), so an
  export cannot carry one. Imported connections get new ids and no secrets.
- The dialog does not close on Enter (a half-filled form must not be saved by accident); Enter in the URL
  field fills the form from the URL. `Cmd+N` opens it.
- Engine tiles show a two-letter monogram in the UI typeface, not a vendor logo (CLAUDE.md §1).

## D-018 — `verify-ca` on MySQL / MariaDB

`mysql_async` 0.37.1 implements "skip the host-name check" by matching the text of a rustls error; rustls
0.23.46 words that error differently, so the switch never fires and a name mismatch is always refused. The
library does not accept a custom certificate verifier.

Kerno's driver therefore handles `verify-ca` itself: when the handshake fails only because the host name
is not in the certificate (rustls' structured `NotValidForNameContext`), it dials once more under one of the
names the certificate presents. That second handshake verifies the chain against the configured CA in full,
as before, and the name check then passes: the result is exactly "chain verified, name not compared".
Anything the driver cannot read as a plain DNS name or IP address is not guessed at and the connection stays
refused. The names come from rustls' debug form (`DnsName("…")`, `IpAddress(…)`); if a future rustls changes
it, the unit test of `usable_name` and the integration test through the bastion (server reached under a name
its certificate does not carry) fail, and the behaviour falls back to refusing.

The MySQL and MariaDB test containers now present the certificate signed by the test CA, and have a
`kerno_cert` account that requires the client certificate. Covered on both engines: `verify-ca` and
`verify-full` positive paths, wrong CA, system store, name mismatch for both modes, client certificate with
and without its key.

## D-019 — Engine logos (owner request of 2026-11-12)

CLAUDE.md §1 now asks for each engine's real logo wherever an engine is named. Done for the two places that
exist today (engine picker, sidebar connections) through one function, `engine_logo`, which the navigator
root, tab badges and status bar will call when they exist.

- Files: `crates/kerno/assets/engines/` (the app's asset directory, next to the fonts and the theme),
  unmodified, with source URLs, checksums and trademark notices in `THIRD_PARTY_NOTICES.md`. A test checks
  each engine has its file and that the UI kit's own icons are still served by the combined asset source.
- PostgreSQL: the official three-colour elephant from the PostgreSQL wiki, in full colour. Its white
  outline keeps it readable on dark surfaces, so no second variant is needed.
- MySQL: the official logo in its colours (dolphin and wordmark), as served by mysql.com
  (`/common/logos/mysql-logo.svg`, the artwork of the logo page), drawn like the PostgreSQL one, in both
  themes.
- MariaDB: the single-colour sea lion from Simple Icons (a source the spec names), drawn in one flat
  colour: the theme's text colour, so dark on light and light on dark. The vendor publishes black and
  reversed variants of its mark, which is what this reproduces; no brand colour is invented. MariaDB's own
  SVG on mariadb.org is the horizontal lock-up with the wordmark, which does not fit a 16 px square.
- No padding is drawn into the logos; callers leave clear space (4 px in the picker tile).

**MySQL: decided by the owner on 2026-11-12.** Oracle's logo page says: "The original MySQL logo may only
be used by MySQL representatives and companies having a written agreement with Oracle", and that a written
agreement is needed before "displaying any MySQL logos except the Conditional Use Logos" or displaying them
"elsewhere except on a website". The first version of this change therefore shipped the Simple Icons mark
and asked the owner. The owner's answer: keep the MySQL logo and use the normal official artwork in full
colour, as DBeaver, Beekeeper Studio and TablePlus do in their pickers; the owner accepts the risk, knowing
Oracle's policy. If Oracle ever asks for it to be removed, the fallback is to swap that one file
(`crates/kerno/assets/engines/mysql.svg`) or to show the engine's name alone, a one-line change in
`engine_logo`. PostgreSQL's and MariaDB's policies raise no such question for this use.

## D-020 — Schema navigator

- The tree is plain data (`navigator/model.rs`, no UI types): nodes, what is loaded, what is open, the
  filter. The view asks it what to fetch (`Load`), runs that on a session and hands the answer back. The
  widget is gpui-component's virtualized `Tree`; the model is converted to its items after every change.
- Loading is lazy at three levels: the schemas of a database, the objects of a schema (one catalog pass
  gives tables, views, routines, sequences, types and triggers with their counts), the columns and indexes
  of a table. A node that is not loaded yet shows a "Loading…" line, an empty one "Nothing here", a failed
  one the server's message, and opening it again retries.
- PostgreSQL: one session per database, opened when the database is first opened in the tree (the
  connection's own session serves its own database). MySQL and MariaDB: the connection's session sees every
  database, so no other session is opened. The sessions are dropped when the connection closes or the
  tree is reloaded.
- Refresh reloads the nearest node the server answers for (a table inside "Tables" is refreshed with its
  schema) and keeps the folders below it open. Tables that were open close: their columns would have to be
  fetched again.
- The filter matches names of objects, not of folders; a match is shown with the way to it, opened, and a
  matching schema or table keeps everything under it.
- Partitions are not listed among the tables (they are reached through their parent, in the structure
  view of milestone 7). Empty folders are shown, dimmed: they say there is nothing, and carry "Create…".
- Statements (D-021) run only after `sql_confirm`: a dialog that shows the exact SQL, never confirms on
  Enter, and on a `production` connection needs two clicks on the action. The same dialog will confirm
  pending edits and ALTERs in later milestones. On a `read_only` connection the entries that write are
  disabled and say why; so is anything the engine cannot do (renaming a MySQL trigger) and dropping the
  database the connection is in on PostgreSQL.
- "Generate SELECT/INSERT/UPDATE/DELETE", "Show DDL", "New query here", "Create table…" and "Create view…"
  open a query tab and run nothing. Until query tabs are bound to a connection (milestone 5), "New query
  here" starts the tab with `SET search_path` / `USE`; "Create table…" writes a statement to complete,
  and becomes the form editor in milestone 7. "Open data" and "Open structure" arrive with those views
  (milestones 6 and 7).
- Glyphs: sixteen Lucide icons embedded with the kit's `icon_assets!` (the kit bundles only the icons its
  own components use). Engine logo at the root of the tree (D-019).

## D-021 — SQL written for the navigator

Written by a delegated agent to a brief (signatures, rules, tests first), then checked: scope confined to
the dialect and `sql/generate.rs`, tests re-run here with the containers required.

- Rename, drop, truncate, create schema and create database are methods of `Dialect` with standard-SQL
  defaults; each driver overrides what its engine does differently. A new engine starts from the defaults.
- No `CASCADE`, no `IF EXISTS`: the user acts on something they see, and an error is information.
- Every identifier and every new name is quoted by the dialect. On MySQL and MariaDB the new name of a
  table, view, sequence or event is qualified with its database, because a bare name would move the object
  to the session's default database.
- What an engine cannot do is `Error::Unsupported` with a sentence saying what to do instead (MySQL cannot
  rename a routine, a trigger or a database).
- Templates use `:column` placeholders, which Kerno prompts for before running. `UPDATE` and `DELETE` are
  never written without a `WHERE`: a table without a primary or unique key gets `WHERE -- add a condition`,
  which the server refuses as it stands. An all-key table gets `:new_<column>` parameters for `SET`.
  `INSERT` leaves out generated columns and keeps identity-by-default and auto-increment ones, so the
  prompt shows them; deleting a line lets the server number the row.
- Integration tests run every statement against PostgreSQL, MySQL and MariaDB in scratch schemas.

## D-022 — Query tabs: one session per tab, results by pages

- A query tab is bound to a connection, a database and (PostgreSQL) a schema, chosen in its toolbar and
  stored with the tab. It opens its own session at the first run; the navigator's session is never used for
  the user's statements, so a long query does not block the tree. A new tab takes the connection being
  browsed; a tab opened from the tree takes the node's database and schema.
- Cmd+Enter runs the selection or, without one, the statement the cursor is in; Cmd+Shift+Enter the
  selection or the whole text, one result per statement, stopping at the first failure. Statements are
  split by the core splitter with the engine's lexical rules.
- Rows arrive by pages (the "grid page size" setting, 1,000 by default) through the core's back-pressure:
  the statement stays open on the server and the tab is not "running" while it waits to be asked for more.
  The grid asks for the next page when scrolled near its end; "Fetch all" lifts the limit. Running
  something else in the tab, or "Stop", lets the pending statement go.
  In a script, a statement with more rows than a page stops at its first page, because the next statement
  needs the session; the footer says the result is incomplete.
- Cancel sends the engine's cancel request on the side. Whatever the server then answers (an error on
  PostgreSQL, sometimes a normal end on MySQL), the tab knows it asked and shows "Cancelled"; rows that had
  arrived stay.
- Parameters (`:name`, `$1`, `?`) are asked for before anything runs, in one prompt for the run; values
  are written into the statement as literals by the dialect (a number or boolean bare, anything else a
  quoted string, or NULL). What was typed is offered again next time, for the life of the tab.
- Transaction mode per tab: auto-commit (the default), or manual, where the tab opens a transaction with
  the first statement and shows Commit and Rollback while one is open. The state shown is the server's
  (`TxState`), so a `BEGIN` typed by hand shows the same buttons.
- Server messages (NOTICE, WARNING) of a run are kept apart from results, in a "Messages" tab.
- A failed statement is underlined in the editor at the position the server gave, when the statement ran
  as written (not when parameters were written into it: positions would be off).
- Every statement is recorded in the history when it ends (text redacted by the storage layer, duration,
  status, row count, error).

## D-023 — Results grid

- The grid is gpui-component's virtualized `DataTable` with a delegate over the core `ResultStore`: only
  visible rows and columns are laid out, and cells are formatted when drawn (`kerno_core::format::display`
  borrows the server's text when it can).
- `ResultStore` holds its batches behind `Arc`, so a clone is a snapshot. A result over 20,000 rows is
  sorted on a background thread from such a snapshot; smaller ones at once. Sorting is offered when rows
  have stopped arriving, and is done on what was fetched (the footer says when that is not everything).
- Written here because the kit's table falls short of the spec (CLAUDE.md §2):
  - range selection: the table selects one cell, row or column; shift-click stretches a rectangle from it,
    kept in the delegate and drawn by it; Cmd+A selects everything;
  - row numbers: a pinned first column of the delegate;
  - hide and pin columns: the delegate keeps its own layout (order, hidden, pinned first).
- Copy: a single cell is copied as its value; anything larger as TSV (what spreadsheets paste), with
  the other formats in the row menu: TSV with header, CSV, JSON, Markdown, SQL INSERT. They are written by
  the core exporter, the same code that will write files in milestone 8. `INSERT`s name a placeholder table,
  since a statement does not say which table its rows would go back to.
- The value viewer (double click) shows a cell in full as text, indented JSON or a hex dump.
- Formatting, sorting and export (`format.rs`, `sort.rs`, `export.rs`), statement classification and
  EXPLAIN parsing (`sql/classify.rs`, `plan.rs`) were written by two delegated agents to written briefs and
  checked: scope, tests re-run with the containers required, lint. The last two are wired into the app in the
  next step of this milestone.

## D-024 — DBeaver parity: what is built and what goes to the roadmap

- Owner's decision of 2026-11-13: DBeaver Community is the primary reference for features and
  interactions. `docs/DBEAVER-PARITY.md` inventories its navigator, SQL editor, results, connection,
  object-editor and tool features and its context menus, as far as they apply to PostgreSQL and MySQL,
  from its source at commit `cc7e36f` (418 rows).
- Rows that Kerno lacks and that a daily DBeaver user would miss are gaps, built from
  `docs/plans/PARITY-GAPS.md` (parts G1 to G18) and `docs/plans/CTX.md`.
- 67 further gaps were moved to `docs/ROADMAP.md` on 2026-11-13, each with its reason (rarely used, off
  by default in DBeaver, covered another way in Kerno, or outside CLAUDE.md §4). Four roadmap rows rest
  on a reading of CLAUDE.md and are confirmed: specialised PostgreSQL folders (not in the §4.B tree),
  "search in web" (§1: nothing leaves the machine), editing roles and users (§4.H2 asks for a read
  view), replication tools (outside §4). The owner can pull any row back by naming its ID.

## D-025 — Query tabs, second part

- Statements are classified from their first tokens (`sql/classify.rs`) before they run. A read-only
  connection refuses what writes, `EXPLAIN ANALYZE` of a write included (it runs the write); what destroys
  (DROP, TRUNCATE, `ALTER … DROP`, DELETE or UPDATE without WHERE) is shown and confirmed; on a production
  connection every write is confirmed twice. The "confirmations" setting turns off the destructive question
  only, never the production one. Executable comments (`/*! … */`) count only on MySQL and MariaDB.
- EXPLAIN goes through `Dialect::explain` and `Dialect::parse_plan`, so each engine writes and reads its own
  form; the tree shows cost, rows, own and total time, and the slowest step; the raw output is a click away.
  The history records the statement the user wrote, not the `EXPLAIN` it was wrapped in.
- History and saved queries share one dialog (Cmd+Y): history per connection and searchable, saved queries
  with a name and a folder, a click reopens either in a tab on its connection. Passwords in statements are
  redacted before storage.
- `.sql` files: a tab is named after its file and marked only when its text differs (cursor moves do not
  count); a file already open is shown, not opened twice; file tabs come back after a restart.
- A PostgreSQL result abandoned inside an open transaction is left to finish: a cancel request would abort
  the whole block. Outside a transaction, abandoning cancels.
- The completion catalog is one `Session::completion_catalog` call per tab (four queries on each engine,
  not one structure query per table), loaded when the connection opens and again after a DDL statement. The
  completion code lives in the core and runs on the statement under the cursor only.
- The formatter never changes a token: the output is compared with the input after layout and the original
  is returned if they differ; `DELIMITER` sections and routine bodies are left as written. Checked on a
  corpus and on random token soup.
- `split_statements` is a single pass over the tokens (20,000 statements took 16 s, 22 ms now).

## D-026 — Table data view

- One grid delegate (`Grid`) serves results and table data; table data adds an optional edit layer. The row
  menu is attached to each cell, because the kit's table opens none from a cell in cell-selection mode.
- Sort and filter run on the server. `ORDER BY` always ends with the row identity (primary key, else a
  NOT NULL unique index), so pages never overlap. Values are written as literals by the dialect
  (`browse.rs`); a raw `WHERE` that holds `;` is refused.
- Pending changes (edits, deletions, new rows) live in the page and block moving to another page, a refresh
  or a new filter until applied or discarded.
- Apply order is deletes, updates, inserts, in one transaction; every statement must change exactly one row,
  otherwise everything rolls back and the pending changes stay. Rows are addressed by the values they were
  read with, so a row changed by someone else since is not written over.
- Statements on a tab's session run one after the other; a new load waits for the previous one, and only the
  user cancels. Views and tables without a key are read-only, and the tab says why.
- Counting a very large table: `Dialect::estimated_rows_sql` exists in the core; the tab still counts
  exactly (plans/M6.md Part 2).

## D-027 — Structure

- The form edits a `TableDraft`; `changes()` is a pure function of the stored structure and the draft that
  returns the ordered differences (drops of keys and indexes, then columns, then primary key, indexes and
  foreign keys, the table rename last). Each dialect turns them into statements; the preview is those
  statements.
- PostgreSQL writes one `ALTER TABLE` per change and applies them in one transaction. MySQL and MariaDB send
  at most two statements, the foreign-key drops and then one combined `ALTER TABLE` (the server refuses a
  key or auto-increment change alone); `CHANGE COLUMN` when a column is renamed and modified. MySQL DDL
  commits at once, so the confirmation says a failure leaves earlier statements applied.
- What the form does not show must not be lost by an edit: `ColumnInfo::on_update`, `INVISIBLE` and the
  identity kind (ALWAYS or BY DEFAULT) are carried by the draft and written back; a foreign key on its own
  table follows a rename of the column it references. Column order of an existing table cannot be edited
  (since M11, on MySQL and MariaDB it can: D-062).
- Editing a view, function or procedure opens its definition as a replace script in a query tab
  ("source mode"); Apply source shows the whole script and asks. PostgreSQL replaces in place (a materialized
  view by drop and create inside one transaction), MariaDB uses `CREATE OR REPLACE`, MySQL drops then
  creates a routine.
- PostgreSQL extensions come from `pg_available_extensions` and are installed from a searchable list; enums
  are created, extended and renamed from the Types folder. Both are PostgreSQL-only and absent on MySQL.

## D-028 — Export and import

- Export streams on a session of its own, so the tab stays usable. Rows go through a bounded channel to a
  writer thread (`export_file.rs`); the file is written beside its name and renamed when whole, and cancel or
  failure removes it. Measured in a debug build: about 78,000 rows/s with 18 MB resident for 1,000,000 rows.
  Encodings: UTF-8 with or without BOM, UTF-16LE, Latin-1 (characters outside it become `?`).
- A result is exported by running its statement again; a statement that writes is never re-run, so its
  Export button is absent.
- Import uses a CSV reader of our own (quotes, line breaks, CRLF, any delimiter, encodings), no new
  dependency. One transaction with a savepoint per batch; a bad record rolls everything back and names its
  line. On MySQL and MariaDB `CREATE TABLE` commits at once: a new table is created before the transaction
  and dropped if the import does not complete, and the confirmation says so.
- NULL rule: an unquoted field equal to the NULL text is NULL; a quoted one is always a value, so `""` stays
  the empty string. The preview and the confirmation follow the same rule as the import.

## D-029 — Backup tools and the restore safety rule

- Backup and restore run the engines' own client tools as child processes (`tools.rs`). The password goes
  only in the child's environment (`PGPASSWORD`, `MYSQL_PWD`); what is shown names the variable, and
  inherited `PG*` and `MYSQL*` variables are removed. Through an SSH tunnel the tool connects to a one-use
  local port. MySQL dumps are written with hex blobs.
- A restored SQL file is a script: `psql` and `mysql` run the client commands it holds (shell, files,
  reconnecting elsewhere). Clients that have a sandbox get it: MySQL `--commands=OFF` from 8.0.43, 8.4.6 and
  9.4; MariaDB `--sandbox --binary-mode` from 10.6.18 and the series listed in the module doc; every MySQL
  restore gets `--local-infile=0`. `psql` has no such option, so the file is scanned first, in constant
  memory and on purpose ignoring SQL quoting, and refused with its line and command unless
  `allow_client_commands` is set. The `pg_restore` custom format holds no script and is unchanged.
- The scan is version-aware for psql: before 8.4 a glued form like `\!cmd` runs, so it is refused whenever
  the version is unknown or older; for a psql known to be 8.4 or later, only exact command names are
  refused, which keeps regular expressions (`\s+`) in genuine dumps from false alarms.
- `\connect` in a dump (`pg_dump --create`) is refused by design: the password is in the child's environment
  and would go to whatever server the file names. A dump with carriage returns in its data needs the opt-in
  on a client without a sandbox (the scan cannot tell a `\r` command from a carriage return in a string). The dialog is not built yet (plans/M8.md Part 3).

## D-030 — Navigator and sidebar interactions, as DBeaver

- A click selects. The chevron, Right and Left expand and collapse. A double click or Enter runs the default
  action: table, view and materialized view open data (or structure or expand, by the `table_double_click`
  setting), routines open their source, other objects their DDL, folders toggle. On a connection a double
  click or Enter connects it when closed and shows its tree; it never disconnects.
- Keys are default bindings of named commands, bound per view through a key context ("Navigator",
  "ConnectionList"): F4, F2, Delete / Backspace, F5, Cmd+C, Cmd+Shift+C, Cmd+], Cmd+Shift+A. Each is in the
  palette and open to the keymap file, and unique within its context.
- Connection folders are paths joined by `/` in the connection's `group`, so existing stores, export and
  import carry them. Empty folders and the collapsed state are settings (`connection_folders`,
  `collapsed_folders`). Deleting a folder moves what it holds up one level after a confirmation.
- Sidebar menus are built by a pure function of the subject, the connection status and the folders; entries
  that do not apply are disabled with the reason in the label. Connections are dragged onto a folder or to
  the top level.
- Settings changes are written by one saver, in the order they were made; the last value wins, also on quit.

## D-031 — Packaging

- `scripts/bundle-macos.sh`: release build, `Kerno.app` ad-hoc signed and verified, a launch check on a
  scratch data directory, then a `.dmg` with `hdiutil`. `scripts/bundle-linux.sh`: a tarball with the binary,
  desktop entry, icons and licences; from macOS it runs in the image of `Dockerfile.linux-build`
  (Ubuntu 24.04), which builds the workspace and runs the core tests. CI builds through the same scripts.
- Verified on 2026-11-13: the `.app` signs, launches and quits; the `.dmg` verifies; the workspace builds and
  280 `kerno-core` tests pass in the container; the tarball is written; the Linux binary maps its window under
  Xvfb.
- Not verified: Linux rendering beyond the mapped window, Wayland, amd64, the edited CI file (never run, no
  remote). The scripts are to be run again with the icon at the end (plans/M10.md Part 8). An AppImage and an
  amd64 build from this Mac are on the roadmap. The image `kerno-linux-build` (5.6 GB) is removed at the end
  of the goal.
- The Linux half is replaced by D-066 (Ubuntu 20.04 image of `packaging/linux/Dockerfile`, x86_64
  cross-compiled, `.deb` and AppImage); `Dockerfile.linux-build` is gone.

## D-032 — Brand colours in the theme

- The accent moves from teal to the brand (`assets/brand/BRAND.md`). The UI kit paints `primary` in more
  places than buttons (checkbox and radio fills, the tab marker, outline-primary labels, the selected engine
  card, the plan bars), so the two themes split it: the kit's own `button.primary.*` slots carry the button
  (Lime `#C8F03C` with Ink `#111111`, 14.4:1, in both themes), and `primary.*` is the accent that reads on
  the theme's surfaces: Olive `#4D6B00` with white text in light (6.1:1 on white), Lime with Ink in dark.
- Light: rings, caret, links, keywords and the selected-row marker are Olive (5.3:1 or more on every light
  surface); selected rows and soft accent backgrounds are Lime wash `#F1F8D6`; the sidebar's selected
  connection is a deeper wash `#E5F2BC` because the wash disappears on the grey sidebar (1.02:1); the editor
  and grid selection is lime at 70 % over white (`#D8F477`); hover rows are neutral grey `#F3F5F7`, so hover
  and selection differ in hue. Dark: lime at 5 % (hover), 8 % (accent), 12 % (selected row, sidebar
  selection) and 28 % (editor selection) over the surfaces, written as opaque hex so the contrast tests
  measure what is drawn; rings, links, keywords Lime (12.1:1 or more). Dark surfaces kept: the bars at
  `#0E1012` are already next to Night `#0E1116`.
- Input borders were 1.5:1; they now pass 3:1 (`#878F9B` light, `#646D78` dark), as the plan asks.
- Semantic colours unchanged: success, warning, danger, info, the connection tag colours (the `teal` tag key
  stays: it is stored in users' connections and is not the accent) and the pending-change tints. Success
  green sits about 75 degrees of hue from lime and olive; a test keeps it 60 or more.
- The brand files are embedded byte for byte under `brand/` and drawn with `img()` at their own colours:
  the lockup (reversed on dark, on a Night panel that continues its own background) in the About window at
  240 px, the mark (olive on light, lime on dark) in the empty tab area in an 80 px square that holds its
  clear space. The Linux window icon (`WindowOptions::icon`, X11 only) needs the `image` crate: left to the
  packaging part, the `.desktop` entry and hicolor icons cover it.

## D-033 — Commit mode per connection; production starts in manual commit

- A connection chooses the commit mode its query tabs start in. Left unset it follows the environment:
  manual on `production`, auto-commit elsewhere, as DBeaver's connection types do (`DBPConnectionType`:
  Production off, Development and Test on; `docs/plans/PARITY-GAPS.md` G13). Old stores and exports load
  unchanged. Commit `45b7470`; query tabs read it in `5f38692` ("Query tabs of a production connection
  start in manual commit").

## D-034 — Bootstrap statements are a small grammar, and read-only is applied again after them

- A bootstrap statement runs at every connect without being shown, also for an imported connection. First
  version (`45b7470`): refuse statements that write, change the schema or name a secret. Security review
  (`68033d6`): that could still run code (SELECT, CALL, DO, a function in a value), reach beyond the
  session, change who the session runs as, or switch off the read-only state a read-only connection relies
  on; so only one SET or RESET of a session setting with literal values is accepted, checked when the
  connection is saved, imported, exported, and again where the statement would run. A read-only connection
  re-applies its read-only state after the bootstrap.
- Second review (`d46bc23`): the server and the check did not read a statement the same way (MySQL runs
  `/*! … */`, `sql_mode` changes what a quote or a backslash means, PostgreSQL decodes `U&"…"`, `@@session.name`
  hid a refused name behind its scope). A list of refusals was replaced by what is accepted: `SET
  [SESSION|LOCAL] name (= | TO) value[, …]`, `SET TIME ZONE`, `SET NAMES`, `SET CHARACTER SET`, `SET @variable`
  on MySQL and `RESET name`, with no comment anywhere, a bare ASCII name and plain values; names that reach
  beyond the session or touch the transaction and its read-only state stay refused, compared part by part.
  This is narrower than DBeaver's bootstrap queries, which run anything.

## D-035 — One lock for the processes that talk to the test servers

- Test processes that talk to the `kerno-*` servers take one lock, so two `cargo test` runs started side
  by side no longer trip over each other's scratch objects (`45b7470`, `kerno-core/src/testing.rs`).

## D-036 — A connection closes every session it handed out

- Disconnecting closed only the connection's own session: a result grid still held its tab's session, which
  stayed open (inside a transaction, in manual commit) for as long as the rows were shown. The manager now
  closes every session it handed out; tabs and dialogs close theirs explicitly. A test counts a scratch
  role's sessions after each kind of owner goes away, on PostgreSQL and MySQL (`1aa6f04`,
  `every_owner_of_a_session_closes_it_when_it_goes_away`).

## D-037 — Editor text is the user's document; secrets are what Kerno is given to keep

- Passwords and passphrases of connections live only in the OS secret store; a test reads every file of
  the data directory, the exported connections and the log after a session and finds none
  (`no_secret_is_written_to_the_data_directory_or_the_log`). That test found one leak, fixed with it:
  bootstrap statements were logged with their text at debug level; the log now carries their number only.
- A password written as a literal in a statement (`ALTER ROLE … PASSWORD '…'`) is masked in the history
  and never logged, but stays in the unsaved text of its tab, which is stored so tabs come back after a
  restart (§4 C1). That text is the user's document, as a `.sql` file would be: masking it would change
  what they wrote, and not restoring tabs that hold such a statement would lose work without warning.

## D-038 — Maintenance tools run in their dialog, on a session of their own

- DBeaver runs them as tasks with their own log; the first plan ran them in a query tab. They run in the
  dialog instead: a tab's session may be inside a transaction, where `VACUUM` cannot run and where
  `TRUNCATE` would wait for a commit; the options, the confirmation, the cancel and the server's status
  rows or notices belong together; and a session opened on the object's database serves a database node
  other than the tab's. The session is closed when the statement ends, and closing the dialog cancels it.


## D-039 — A cancel is over when the server has acted on it, and covers a statement not yet sent

- PostgreSQL cancels through a second connection, and the server signals the session's backend from
  another process. tokio-postgres returns once the request is written, so the cancel of a result being let
  go could land on the session's next statement and stop that one (seen as tests that timed out one run in
  ten). The cancel now waits for the server to close the cancel connection, as libpq's `PQcancel` and
  pgJDBC do, at most 10 s. Cost: one more round trip on each cancel, and the session is held meanwhile.
- On both engines `Session::cancel` also stops a statement asked for and not yet sent (waiting for its turn
  on the session, or being described): the server, idle at that moment, would ignore the request and the
  statement would then run in full. Still ignored, as the protocols give no way to tell: a cancel that
  reaches the server in the instant between the statement being written and being read.
- The PostgreSQL table-sizes list leaves out a table with no size: it was dropped while the list was read,
  and `NULL` sorts first in a descending order.
- Tests assert only on objects of their own (`docs/plans/README.md`, "Reliability of the suite"); a failed
  test's cleanup reports what it could not drop instead of panicking a second time, which aborted the run.

## D-040 — Choices of the third visual pass (M10 Part 4)

- **Danger buttons are filled.** The kit's default danger button is a red label on a 20 % red tint, under
  AA in the dark theme. The theme file defines it: filled red with a white label in light (5.4:1), filled
  red with a dark-red label in dark (6.4:1). This holds for every danger button of the app.
- **The dark selected row is `#323B20`** (1.53:1 against a row; text on it 9.7:1, muted text 4.6:1). A test
  asks for at least 1.45:1 between a selected and an unselected row in dark. The light theme keeps the
  brand's Lime wash.
- **The session question has no primary button.** Rolling back and committing are both outline buttons:
  neither is the safe answer, and Enter confirms nothing.
- **The keyboard goes back to the active tab whenever nothing has the focus.** With no focused element the
  window dispatched keys from its root, above the workspace, and Cmd+, or any workspace shortcut did
  nothing.
- **A column is first drawn at the width of what it shows** (its name, its type, the longest value of the
  first page), up to 360 px, measured when the first page arrives and not per frame. A result read again
  (filtered or ordered on the server) keeps the widths it had, by column name.
- **Open Table lists scattered-letter matches only when no name contains the text.**
- **A click on a row number selects the row**, shift and click stretches the selection of rows.
- **A cancelled import is not a refused record**: the batch is not tried again row by row; the import ends
  cancelled and rolls back.

## D-041 — The matching bracket is Kerno's, drawn with the editor's range decorations

- gpui-kit 0.9.1's editor closes brackets but never marks the matching one (§4 C2). Kerno finds it with its
  own lexer (`sql::text::matching_bracket`): the bracket just before the cursor wins, else the one just
  after; depth counts the same kind only; a match never crosses a `;`; brackets in strings, quoted names
  and comments are text, except that a dollar-quoted body is code and is matched as a script of its own.
- Both brackets get a 1 px outline in the editor's text colour (no new token; the existing contrast test
  covers that colour on the editor and on the active line). The error mark stays on the editor's
  diagnostics: brackets there would count as errors and take their style.
- The scan is bounded to 8 KiB each way from the cursor, from a line start, so a long script costs what a
  short one does. Known limit: a block comment or dollar-quoted body that opens more than 8 KiB above the
  cursor and closes before it leaves the brackets after its end unmarked.
- Setting a decoration collection always notifies the editor in this kit version, even with nothing
  changed: Kerno compares before setting, or its editor observer would loop.
- The status bar's summary answers a right-click with "New connection…" or "Disconnect all" (as it says
  "Not connected" or "N connections open") and Copy; the messages count with "Show messages" and Copy.

## D-042 — Owner's test of 2026-11-13: how the ten items are built

- The ten items the owner added to CLAUDE.md §3 are planned in `docs/plans/M10.md` Part 9 and later, in
  the owner's order (1, 2, 5, 8, 9; then 6 and 7; then 3, 4, 10), before the final screenshots.
- **One tree.** `Navigator` becomes the sidebar's single tree (folders and connections as roots, one browse
  state per connection); `Sidebar` keeps its menus and actions and becomes the frame around it. Collapsing
  a connection never disconnects it.
- **One `unsafe` call.** The Dock icon of the bare binary on macOS needs
  `NSApplication::setApplicationIconImage`, which is `unsafe` in objc2-app-kit and has no safe route in
  GPUI. The workspace lint goes from `forbid` to `deny` and that one function expects it, with its safety
  argument written down. Nothing else may use `unsafe`.
- **Folders' looks live with the folders**, in the settings JSON (no SQL migration); a custom image is
  copied, downscaled to 32 px, into `folder-icons/` of the data directory.
- **Connection failures are classified from their text** by one pure function in `kerno-core`
  (`error::explain`): headline, next step, raw message. The markers are the SQLSTATEs, the MySQL error
  numbers and the OS error numbers, which do not follow the user's language.

## D-043 — Wave 1 of the owner's test: what was decided while building it

- **The tree.** Row ids are `f:{path}`, `c:{id}` and `c:{id}␞{node}`; each open connection has its own
  browse state, and one generation counter that only grows drops late answers. A disconnect collapses the
  connection's row; a failure keeps it open with the plain-words headline, the next step, the raw message
  and "Try again" under it. Revealing a table (Link with editor) opens folders and the connection's row but
  never connects. The list's menu is on the tree's root, so every empty area answers a right-click.
- **Default database.** The database the session is in comes first, open, with a "default" badge; the
  others follow closed, user databases before system ones.
- **Failure kinds.** `SshHostKeyUnknown` is its own kind; "the server asks for a password and none was
  given" is a login failure. In a query tab the next step is part of the message, because that view prints
  the detail before the hint. The raw message is selectable text.
- **Database list of the dialog.** Read only when the user presses "List…" beside the Database field:
  listing logs in with what the fields hold, and a first version that listed by itself 600 ms after the
  last keystroke could send the password to a host half typed (found by the security review of the
  commit). Changing host, port, user or password forgets the list. It ignores the database typed in the
  field, and on PostgreSQL goes through `postgres` when there is no database named after the user, as
  DBeaver does.
- **Secret cache.** Around the OS store only; one lock held across the read, so two connects starting
  together prompt once; "no such secret" is remembered, an error is not (a refused keychain prompt can be
  tried again). A secret added outside Kerno while it runs is seen at the next start.
- **F4 on a folder renames it** until "Edit folder…" exists (Part 9c), which then takes the key.

## D-044 — Environments: what the built-ins do, and what is always on

- **Production confirms every run from the editor, reads too**, as DBeaver's production connection type
  does (`confirmExecute`); writes are then asked a second time (CLAUDE.md §1). A read was not asked before:
  it is one rule of the built-in, editable in Settings → Environments. Re-reading a result (filter, order,
  auto-refresh) never asks.
- **"Confirm data edits" is always on** and shown locked: every apply already shows its SQL and asks
  (CLAUDE.md §1), whatever the environment.
- **Built-in is derived from the id** (`local`, `staging`, `production`), not stored: a hand-edited store
  cannot make production deletable or lose it.
- **An idle transaction is rolled back only after it wrote something**, as DBeaver's monitor does; one
  that only read is left alone. The user gets a message in the tab and a notification naming the rule.
- **Text on a tinted surface** is the theme's colour when it reads at 4.5:1, else black or white; the
  toolbar wash is lightened until muted text still reads. A property test covers arbitrary colours.

## D-045 — The update check uses the system's `curl`

- The owner allowed one network request (CLAUDE.md §1, §3 item 12): the releases page of
  `github.com/EvanPluchart/kerno`, at launch and every 6 hours, redirect not followed, nothing else sent,
  with an off switch. Kerno has no HTTP client, and adding one (and its TLS stack) for a single request is
  more code to audit than calling the `curl` every macOS and nearly every Linux already has, with fixed
  arguments. Recto and Vigie, whose rules this follows, also use the system's client. No `curl`: no check.
- The checksum from the release's `SHA256SUMS` catches a damaged or truncated download, not a compromised
  release; signing is the real answer and stays the owner's (it needs their identity).
- No GitHub Actions: the checks run locally (`scripts/check.sh`); a release is built locally
  (`scripts/release.sh`), and publishing it stays the owner's.

## D-046 — Tool wizards and local clients: what was decided while building them

- **Defaults.** PostgreSQL backups default to the custom format, as DBeaver. `mysqldump` defaults to
  `--single-transaction` with `--routines` and `--hex-blob` on (DBeaver leaves them off): a consistent
  dump that restores routines and binary data is the safer default. DBeaver's `--debug-info` log level is
  not offered: current `mysql` clients refuse it.
- **Three steps, not four**: objects, settings (with the output folder and the file name pattern), progress,
  as the owner's follow-up describes. An existing file is replaced only after a confirmation.
- **Extra arguments** must be written `--name=value`. Anything that sets the server, the port, the user,
  the database, TLS, option files, plugins or a password is refused, abbreviations and MySQL's stacked
  prefixes included, and so is anything that undoes a protection of the restore (`--set`, `--command`,
  `--output`, `--local-infile`, `--binary-mode`, `--sandbox`, `--pager`…). The list errs on the strict
  side: an abbreviation of a refused option refuses longer options sharing it.
- **Another user for the tool**: the name is kept with the settings, the password is used for that run
  only and never saved (so never in a task).
- **A local client folder runs only if Kerno detected it or the user added it**, and it never travels with
  an export: an imported file must not choose which binaries run (found by the security review while the
  work was in progress; the first plan said to export it). A stored folder that is neither is ignored, the
  wizard says so and uses the default.
- **A PostgreSQL client older than the server blocks Start** with the reason (`pg_dump` would refuse);
  another MySQL / MariaDB version only warns.
- The old `tool_paths` setting is turned into added folders once.

## D-047 — Folder looks and the app icon: what was decided while building them

- **A folder's picture is untrusted input.** Only `.png`, `.jpg`, `.jpeg`, `.svg`; at most 2 MB read
  whatever the file claims; decoding capped at 4096 px a side and 128 MB; done off the UI thread; a
  decoder that panics counts as an unreadable file. SVG goes through `resvg` with a resolver that never
  reads another file (GPUI's default would follow an `<image href>` to any path). The copy is a 32 px PNG
  named from a hash of its content, in `folder-icons/` of the data directory; the name is never taken from
  the picked path.
- **Unused pictures are removed** after each change, off the UI thread: only files named the way Kerno
  names them, and only those older than the change, so a picture just picked in an open dialog stays.
- **Looks follow their folders** through rename and move; when deleting a folder merges a child into an
  existing folder of the same name, the existing folder's look wins. Export carries colour and glyph, never
  the picture; import drops any picture name and fills only folders with no look yet.
- **F4 on a folder opens "Edit folder…"**; F2 stays Rename.
- **The Dock icon is set at every start**, inside `Kerno.app` too (setting it twice is harmless). The one
  `unsafe` call is in `crates/kerno/src/app_icon.rs`, as D-042 allowed; nothing else in the workspace uses
  `unsafe`. Linux: `app_id` / `WM_CLASS` `kerno`, `StartupWMClass` in the desktop entry, the X11 window icon.

## D-048 — Update check and install: what was decided while building it

- **The request.** `curl --disable --silent --head --max-time 10 --proto =https --max-redirs 0
  --user-agent Kerno/<version> -- <releases/latest>`; `--disable` comes first so a `~/.curlrc` cannot add
  headers, cookies or a proxy. Only a 302 to one of Kerno's own release tags naming a plain, strictly
  newer `X.Y.Z` is an offer; every URL is built from constants and the three parsed numbers, never from
  text the server sent. Downloads are capped (`--max-filesize`: 64 KiB for `SHA256SUMS`, 1 GiB for the
  artifact) and restricted to HTTPS through redirects.
- **Switches.** `KERNO_NO_UPDATE_CHECK` and `KERNO_BENCH` install no updater at all; the setting stops
  the timed checks; "Check for Updates…" still asks when the setting is off (the user clicked it) but not
  when the environment variable is set. Tests never build the real runner.
- **Linux replaces the tarball's files one by one** (each by rename, the old one kept aside for the
  rollback) instead of renaming the install folder: `bundle-linux.sh` installs into `~/.local`, and
  renaming that would move the user's whole `~/.local`. A tarball holding a link, an absolute path or `..`
  is refused before anything is extracted.
- **macOS swaps the bundle by rename** after copying the new one beside it from the read-only mounted
  image; any failure puts the old name back; the old bundle is deleted at the next start. An ad-hoc-signed
  update changes the signature, so the keychain asks again for saved passwords (README).
- **Before installing**, tabs and settings are written and the same question as disconnecting is asked;
  declining keeps the verified download for the next click. A changed table form is not kept, as with Quit.
- The setting lives in its own "Updates" section of the settings, with the line saying what is requested.
- Not verifiable here: the real request and a real install (no repository, nothing published).

## D-049 — Tools submenu, foreign data wrappers, saved tasks: what was decided while building them

- **"Save as task…" is a button of each wizard**, not a Tools entry: a menu entry has no settings to save.
  Tools has "Create new task…" (pick the tool, then its wizard, Save as the main button) and "Tasks".
- **A task stores no client folder and no secret.** Each run chooses the client through `client_for`;
  another user's password is typed again at each run; the kept log is the wizard's masked log (last 5,000
  lines) and goes through `redact_secrets` once more before it is stored.
- **A task's connection is looked up at each run**: its current read-only flag and environment rules
  apply, and a restore or a script asks with its command every time. Deleting a connection keeps its
  tasks, which then say they cannot run.
- **Foreign data wrappers are a dialog**: it lists wrappers, foreign servers and user mappings (never the
  mappings' options, which hold passwords) and creates a server, a mapping and an `IMPORT FOREIGN SCHEMA`
  through a form with the SQL shown (password masked) and confirmed. Listing them in the tree and
  DBeaver's table-by-table wizard are on the roadmap (NAV-10).
- **Only the four client-tool wizards become tasks**; maintenance and export tasks (TOOL-31) and a
  scheduler (TOOL-30: DBeaver Community has none) are on the roadmap.
- **The Tasks view reads its list on events** (opening, a task saved, run or deleted, Refresh), never
  while drawing: a first version reloaded at each frame and never came to rest.

## D-050 — Main toolbar: what was decided while building it

- **The toolbar acts on the active tab's connection**, else on the one selected in the sidebar: the same
  connection its pickers show. (The first plan said the selected tree row first.)
- **DBeaver's order**: Connect, Reconnect, Disconnect; the transaction log sits with the read-only toggle.
  Groups are separated by a gap, not a drawn rule (owner's item 1).
- **Tools is a list**, the sidebar's Tools entries for that connection; it has no command of its own. Two
  commands are new and have no key: Connect, Show Main Toolbar.
- **Isolation level.** PostgreSQL: `SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL …`, read
  with `SHOW transaction_isolation`; MySQL: `SET SESSION TRANSACTION ISOLATION LEVEL …`, read with
  `@@transaction_isolation`; MariaDB reads `@@tx_isolation`, which every version has. The level is the
  session's, never a server default; a change is refused while a transaction is open. A query tab reads
  the level when its session opens: one more round trip before the first run; a failure there only leaves
  the tick out.
- **Overflow.** The pickers shrink first (names cut, whole in the tooltip), then whole groups move from
  the right into a "»" menu. A script that no longer exists leaves the recent list when it is picked: the
  list is not checked against the disk when it opens.
- **Tooltips** take the shortcut from the live keymap through the kit's `tooltip_with_action`.

## D-051 — Fourth visual pass: what changed after seeing the new screens

- **A tinted bar in a dark theme keeps the hue and lowers the lightness until its light text reads at 7:1**
  (D-044 asked for 4.5:1: production was then a loud `#D11322` across the window). Production in dark is
  `#970D19` under `#E6E9ED` (7.22:1); staging `#4F4523` (7.81:1); light is unchanged (production `#C62F3D`
  with white, 5.42:1; staging `#D6C9AA` with `#16191D`, 10.74:1). The property test holds it for any colour.
- **Every item of a tinted status bar takes the bar's text colour**; a warning keeps its weight as its mark.
- **A confirmation asked by an environment's rule names the environment and the connection** in its title
  and carries the environment's band, for every-run confirmations and for the second click of a write.
- **Tools hides what the node's kind can never use** and greys, with the reason, only what the
  connection's state forbids (read-only, not connected).
- **A failed connection's rows keep one line each; "Details…" shows the whole message**, selectable, with
  Copy and "Edit connection…".
- **Restore and Execute script look for their client before a file is chosen**, and the file is a text
  field too: a typed path is read on Enter or when the field is left, never on each key.
- **The settings body has one size** (400 px) and scrolls inside.
- Driving the real app on this Mac: the keyboard layout is French, so a hotkey sent by position can be
  another shortcut (`cmd+a` arrives as Cmd+Q). The "app quit by itself" reports were that.

## D-052 — Machine-load rules lifted by the owner while away (2026-11-13, about 21:05)

- For Kerno only, and until the owner is back on the Mac: up to 4 subagents in parallel, cargo jobs and
  test threads at their defaults (all cores), `nice` optional. An earlier message of the same evening had
  allowed `CARGO_BUILD_JOBS=6` and `--test-threads=6`. `.cargo/config.toml`, the documented commands and
  `scripts/check.sh` keep the strict values: they are what a contributor's machine gets.
- Unchanged: only the `kerno-*` containers (never `studio-*` or `pim-*`), no push and nothing published,
  secrets in the OS store, one Kerno instance driven at a time, the disk rules.
- The benchmark still runs on a quiet machine (`scripts/bench.sh` refuses above a load of 4) with nothing
  else compiling, so its numbers are honest.

## D-053 — Idle memory after the owner's-test work, and what the bench measures

- Idle RSS rose from 138 MB to 170 MB during the evening. Measured causes: the Dock icon set by the app
  (owner's item 4) for about 24 MB (AppKit keeps the icon rendered at twice its size in points, and decoding
  it touches framework pages), the main toolbar about 1.3 MB, the larger binary about 1.7 MB. Nothing on
  the connect path.
- **The Dock icon is the 256 px drawing shown at 128 points** (the Dock's largest tile), and **it is not
  set inside an app bundle**, where the system already shows the bundle's icon. Idle RSS: 150.5 MB for the
  bare binary (150.4 to 151.0 over six runs), 148.5 MB for the same binary inside `Kerno.app`.
- **Not done:** a 16 MB region the system allocator keeps after the editor's highlighter compiled its
  query (tree-sitter's scratch, there since milestone 9) could be returned with
  `malloc_zone_pressure_relief`, a second `unsafe` call: the workspace keeps its single one.
- **The bench refuses to sample a hidden window** (macOS stops its display link: no frame, and the
  footprint reads 54 to 65 MB instead of 200 to 210) and waits for the editable decision before it sorts;
  both had ended runs on the 180 s watchdog. No app bug behind them.
- `docs/BENCH.md` gives both idle figures, the bare binary (what `scripts/bench.sh` runs) and the binary
  inside the bundle (what a user runs), and says which one the verdict is about.

## D-054 — A pending value can be SQL (M11 Part 3, J5)

- **`CellValue::Expression(String)`**, written into the statement exactly as typed (no quoting, no
  trimming); refused in a key and when empty (`edit_statements`, the shared root, so paste and copy are
  covered too). It goes through the usual review and confirmation; nothing runs unseen.
- **"Set default" writes the expression `DEFAULT`** on fetched and new cells, so it draws and edits like
  any expression. `CellValue::Default` stays as the "nothing given" marker of a new row's cells (left out
  of the `INSERT`).
- **⌘E while typing in a cell switches value / expression**: the cell editor catches `ExplainStatement`
  (⌘E's command) and stops it there, so a user's rebinding of Explain moves the toggle with it. The `=`
  button beside the input does the same. The flag lives in `Editor::Text`, so `grid_view.rs` (record view)
  gets the toggle without a change.
- **An enum cell has no expression toggle** (its editor is the list of values); "Set default" covers the
  common case there.
- The key-kind, JSON and expression tests on the three engines found no failure in the literal or
  identity code: nothing there was changed.

## D-055 — v1.1 (milestone 11): how the work is run, and two review notes (main session)

- **Fifteen parts in three waves** (`docs/plans/M11.md`), up to four agents in one working tree (D-052);
  commits are checkpoints of a tree that lints, so one commit can hold finished parts and the first files of
  parts still running.
- **One set of zoom commands.** Part 2 added Zoom In / Out / Reset beside the grid's older "Grid: Larger /
  Smaller Text"; both did the same thing after J7 (editor and grids together). The grid's three commands and
  their Alt+0 / Alt+9 keys are removed; ⌘= / ⌘- / ⌘0 work from anywhere.
- **The askpass cannot be asked a spoofed question (D-056, hardened after review).** `-J` hands `-F` on
  to the jump host's own `ssh` but not the `-o` options, so a jump host could have sent a
  keyboard-interactive prompt worded like the key's passphrase question and received the passphrase. Every
  tunnel now starts `ssh` with its own configuration file (in the tunnel's private directory): no
  keyboard-interactive, no password, `BatchMode no`, then `Include` of the user's file and of
  `/etc/ssh/ssh_config` (first value wins, so they cannot be overridden). The passphrase is given only to
  OpenSSH's exact question for exactly the connection's key (or its 100-character cut).

## D-056 — SSH through the system OpenSSH (M11 Part 1, J2)

- **One `ssh -N` per connection, forwarding a Unix socket** (`-L <dir>/db:<db host>:<db port>`) in a new
  0700 directory under the temp dir, not a TCP port and not `-W` per session: no port is open to other local
  processes (the built-in client's promise, `ssh.rs`), one SSH login serves every session, and readiness is
  the socket appearing (ssh binds it after authentication). Drivers keep their surface: `Tunnel` is an enum of
  the two clients inside (`open_stream` gives the socket, `forward_once` the single-use loopback port over
  it), `TunnelStream` too. `connector::open_tunnel` is the one place a tunnel is opened (connector and the
  tools' dialog). An OpenSSH tunnel leads to the connection's own database host and port only.
- **ssh never prompts on a terminal**: `SSH_ASKPASS` is Kerno itself, forced, for every `ssh` (a jump host's
  too; the app passes `current_exe()`, `main` calls `answer_askpass` first). The question comes back over a
  second socket in that directory, open only while `ssh` starts. Kerno answers the passphrase of the
  connection's own key file (from the secret store, so the manager's existing passphrase prompt is
  "enter it here"; once per asking `ssh`, which the helper names by its parent pid: a jump host's `ssh`
  asks for the same key on its own, and a second question from the same `ssh` means a wrong passphrase),
  says "yes" to a host-key question only when its fingerprint is the one the user trusted,
  and refuses anything else (passwords, other keys' passphrases). `BatchMode=no` because BatchMode stops ssh
  from asking for a passphrase; `PasswordAuthentication=no`, `ControlPath=none`, `ExitOnForwardFailure=yes`.
- **Host keys are OpenSSH's known_hosts**, checked with the real fingerprint: ssh's question carries it, the
  existing trust dialog shows it, and the retry answers "yes" to that fingerprint only (not
  `StrictHostKeyChecking=accept-new`, which would accept whatever key comes and cannot reach a jump host:
  `-J` passes no `-o` to the hop). The key is then written by ssh to the user's known_hosts, which Kerno's
  built-in client still only reads. A changed key fails before any question and is never offered.
- **What the fields mean with OpenSSH**: the host may be an alias; port 0 and an empty user are not passed
  (`-p`/`-l` would override the file); the key file is `-i … -o IdentitiesOnly=yes` and applies to the target
  only (a jump host takes its key from the file); the agent socket is `IdentityAgent`. Password login stays
  with the built-in client; a jump host needs OpenSSH. Host, user and jump hosts are restricted to letters,
  digits and `. - _ @ : [ ]` (and `,` between jump hosts) because ssh hands jump hosts to a shell
  (ProxyJump), checked in `validate` and again where `ssh` is spawned (a store edited by hand skips
  `validate`); the host comes after `--`.
- **Errors**: ssh's stderr is drained into a bounded tail and told in plain words by `error::explain`
  (`SshError::OpenSsh`): host not found, refused, timed out, login refused, unprotected key, unsafe config
  permissions, strict checking, forwarding prohibited, closed connection; a hop named in the Jump host field
  is called the jump host. A forward the server refuses shows only in ssh's messages after the driver failed:
  `Connector::session` turns it into `SshError::Forward`.
- **Detection**: `ssh` on `PATH`, then `/usr/bin`, `/opt/homebrew/bin`, `/usr/local/bin` (a GUI app's `PATH`
  is short). `KERNO_SSH_CONFIG` replaces `~/.ssh/config` as the user's file; either is read through the
  tunnel's own `-F` file, which includes it and then `/etc/ssh/ssh_config` (D-055). The dialog lists the `Host` names of that file and its `Include`s (relative to the
  including file, `~` expanded, globs in the file name, depth 8, `Match` blocks skipped), read off the UI thread.
- **Tests** pass their own `-F` file (`testing::openssh`) with its own known_hosts, `IdentityAgent none` and
  `IdentitiesOnly yes`, so the developer's `~/.ssh` is never read; the core tests' askpass is the
  `kerno-askpass` bin of kerno-core, the drivers' and the app's `/usr/bin/false` (the test binary must never
  be ssh's askpass). `kerno-ssh-jump` (built from the `kerno-ssh` image, host port 52223) is the jump host;
  tests read each container's host key with `ssh-keyscan` and trust whatever each question shows, so the two
  containers need not share a key.

## D-057 — The editor of v1.1 (M11 Part 2, J1 and J7): what the kit allows, and the choices

- **Tab accepts a completion (J1, DBeaver #2316)** without forking the kit: gpui-kit 0.9.1's completion
  list answers only Enter, Escape, Up and Down, and Tab is the editor's `IndentInline`. The query tab's
  wrapper around the editor catches `IndentInline` in the capture phase while the list is open and the
  setting `tab_accepts_completion` is on (default), sends the kit's own `Enter` to the list
  (`route_overlay_action`), and stops the key only when the list took it; otherwise Tab indents as before.
  The list shows no "Tab" hint: the kit's list has no footer, and its only side area is the selected
  item's documentation, which would open a second box beside every list.
- **Occurrences** (`sql::occurrences`): the word at the cursor as a whole word, or a one-line selection
  anywhere; ASCII case ignored (SQL folds the case of names and keywords), strings and comments included,
  at most 1,000. Computed when the text or the selection changes, never per frame (the editor notifies at
  each cursor blink). The occurrence at the cursor is not highlighted (it is the cursor's). "Select All
  Occurrences" is on ⌘⇧L (VS Code's key: DBeaver's ⌥J types a character on a Mac) and uses the kit's
  `add_selection`.
- **Folding (#17240)**: the kit folds, from its gutter, every tree-sitter node over three lines or more
  (a statement, a subquery, a `do $$ … $$` body); a folded region still runs and saves in full (tested).
  The kit has no public call to fold a line (only `unfold_at` and `set_folding`), so Kerno offers
  "Unfold All" and no "Fold" / "Fold all"; ROADMAP SQL-44 keeps keyboard folding and folds on indentation
  or marker comments.
- **Zoom (#17817)**: one step moves the editor and the grid sizes together, each clamped to its range
  (`zoom_grid`, also behind the grid's own zoom keys, whose labels stay "Grid: …"). ⌘+ / ⌘- / ⌘0 are bound
  in the editor's context, beside the grid's DataTable keys, not globally; the grid's `alt-0` / `alt-9` stay
  local because Option with a digit types a character on a Mac. The View menu carries the new commands.
  ⌘-wheel is a capture-phase listener over the query and data tabs' area (tested over the editor and the
  result grid), one step per wheel notch or per 40 pixels of a trackpad.
- **Formatter options** (`FormatOptions`: keyword case, indent 1–8 spaces or a tab, comma at line end or
  start, line width): the default is the former layout byte for byte; `line_width` 0 (the default) puts
  each list item on its own line, otherwise a SELECT, SET or VALUES list whose clause fits stays on its
  keyword's line, decided from the tokens alone so formatting stays idempotent, and never for a list
  holding a comment, a CASE or a subquery. The token check after layout accepts keywords in the chosen
  case only. The property tests run over four option sets.
- **Format on save** (off by default): a `.sql` file's text is laid out in the editor first (one undo
  step, the cursor kept at its line and column, clamped), then written, so file and editor agree. A script
  that does not lay out cleanly (a statement the safety net keeps, or a string or comment left open at the
  end) is saved as it is.

## D-058 — The grid of v1.1 (M11 Part 4, J6): find, remembered layout, Unix time hint

- **What a find matches** (DBeaver #38133, Beekeeper #524): the text each cell draws (`format::display`,
  cut at the grid's 300 characters: text further in is not found), substring, ASCII case folded without an
  allocation, other letters lower-cased per cell (`ponytail:` in `kerno-core/src/find.rs`). NULL never
  matches; a timestamp's offset counts even when Settings hides it. Pending values count as shown.
- **Where it runs**: a count of matching cells per fetched row (two bytes a row) is made by
  `bridge::spawn_blocking` on a snapshot of the store, stopped when the text changes; rows that arrive later
  are counted on their own; results of up to 20,000 cells, and a table page with changes pending, are
  counted at once. Highlights are worked out for the cells on screen only. Measured: 0.40 s for 1,000,000
  rows × 20 columns in a release build (0.46 s case-sensitive, 1.13 s for a needle outside ASCII;
  `a_million_rows_are_searched`); the UI steps of the 1M-row UI test, frames included, take 24 to 44 ms in a
  debug build alone and up to 137 ms beside the rest of the suite, so the test checks where the work runs,
  not a time.
- **"Matching rows only"** is a row mapping in the order shown, made from the sort's own mapping. Pending
  changes are kept by row as fetched, so it is refused while changes are pending, and a grid shows no edit
  while it is on (`Grid::edit` and `Grid::editable` refuse, the menus say "matching rows only"). Reaching its
  last row asks the server for nothing; "Fetch all" in the bar does.
- **Keys**: ⌘F (`secondary-f`) while a grid has the focus; ⌘G / ⇧⌘G as `cmd-` keys in the bar's own context,
  because `ctrl-g` goes to a row on Linux; Enter / ⇧Enter in the bar; Escape closes and gives every row back.
  The bar stays open over a table page read again (its text and options carried to the new grid). A
  result read again on the server (a header sort while rows are still to come) is a new grid in the query
  tab, which this part does not touch: the bar closes there.
- **Layout of a table's data**: migration 4, `table_layouts(connection_id, table_key, layout_json,
  updated_at)`; the key is `[database, schema, table]` as JSON, the database left empty on MySQL/MariaDB (the
  schema is the database) and taken from the connection's default when the tab names none. By column name:
  a column renamed or dropped is ignored, one added is shown after the others, a sort on a column gone is
  dropped before the page is read. The first page waits for the stored layout (its order), and every page
  gets it (hidden columns used to come back on each page). Once a change is noted, the widths of every shown
  column are kept, and a column hidden or pinned from its menu leaves the others at their widths (the
  table used to give them their first widths back). Written 0.5 s after the last change, off the UI thread, by a detached task: closing the
  tab right after does not lose it. Query results are not remembered (no stable identity).
- **Unix time hint** (Beekeeper #941): an integer column's value from 2000-01-01 to 2100-01-01 in seconds,
  milliseconds or microseconds; Howard Hinnant's `civil_from_days` written out, no date crate; shown in the
  value viewer and in the value panel (a table's cells open the panel).

## D-059 — `kerno <url>` (M11 Part 6, J4): arguments, unsaved connections, one instance

- **Order at the top of `main`**: the OpenSSH askpass answer first (`ssh` runs Kerno with its prompt as the
  argument), then the arguments (std only: `--version`/`-V`, `--help`/`-h`, one URL; `-psn_…` from the Finder
  ignored; anything else exits 2 with a message that never holds the URL), then the bench modes, then the
  hand-off of a URL to the running instance, then the data. `--version` and `--help` touch no display, GPU,
  keychain, data directory or network.
- **Matching**: engine (MySQL and MariaDB count as one: one protocol, and `mysql://` is common for MariaDB),
  host (ASCII case ignored), port, user and database (empty is none); a saved connection through SSH never
  matches (its host is seen from the tunnel). The matched connection connects with its own secrets: a password
  in the URL is not used for it. Unsaved connections are matched too, so the same URL twice is one connection.
- **Unsaved connection**: listed in `Connections::saved` with a new uuid and a set of unsaved ids, so the
  tree, tabs and menus need nothing new; `store()` (rename, move, read-only, filters) keeps them in memory,
  `reload()` keeps them, `save_password` is off so nothing reaches the keychain and a URL without a password
  is asked for. "Save connection…" opens the connection dialog (save password on) and `save` inserts it under
  the same id (`Storage::add_connection`), so its tabs, history and live session go on. Its query history is
  stored under that id as any history is; never saved, those rows stay unreachable (no cleanup at quit).
  Tabs on it are stored as other tabs and come back on a connection that is gone, as after a deletion.
- **One instance**: `instance.sock` (0600) in the data directory in use, so `KERNO_DATA_DIR` runs, tests and
  bench never meet the user's instance. A connect refused means a crash left the file: it is replaced; a live
  socket is never taken over (a plain second `kerno` opens its own window without listening, as before). The
  peer writes one line (newlines refused in the argument); the listener reads at most 64 KiB within 2 s on a
  thread of its own and hands lines to the window through a channel; the window opens the URL, selects it in
  the tree and comes to the front. Only the redacted URL (`instance::redact_url`) is logged.
  macOS refuses socket options (EINVAL) on an accepted socket whose peer already closed, the usual case for
  a one-line hand-off: the read timeout's error is ignored, otherwise every line was lost.

## D-060 — Password sources (M11 Part 7, J3)

- **Where**: resolved by `Connector::session` (`kerno-core/src/password.rs`), per session, never in the app:
  the command's output never reaches `Runtime.secrets`, so it cannot be saved to the keychain, duplicated or
  shown in the dialog. A command's output is reused for new sessions for 10 minutes, then the command runs
  again (an RDS token lasts 15 minutes; `op` would otherwise prompt for every tab). `.pgpass` is matched with
  the session's database (libpq's default: the user's name).
- **Environment**: `PasswordEnv { path, home, pgpassfile }` built once in `main` and handed to the connector
  through `HostKeyStore.password`, as Part 1 did with OpenSSH; `None` (the drivers' other tests, the tools'
  dialog) reads no file and runs no command. The program is looked up there (PATH, then Homebrew and the
  system's directories), never through the process's own `PATH`; the child gets that `PATH` and `HOME`.
- **Model**: `PasswordSource` (`stored`, `command`, `rds-iam`, `one-password`) on `ConnectionConfig`, plus
  `password_command_unconfirmed`, which every import sets for a non-stored source whatever the file says and
  export never writes; the core refuses to run an unconfirmed command (test, Run now and connect alike).
  The dialog's "Keychain" and "Ask each time" are `save_password`; the command sources keep it on (SSH
  secrets are still saved).
- **Files**: `.pgpass` with group or other access is ignored (libpq); `.my.cnf` world-writable is ignored
  (MySQL), its `[client]` `password`, last one wins, `!include` not followed. An ignored file turns the
  server's "password required" into an error that names the file and the `chmod`, instead of a prompt.
- **MySQL**: `enable_cleartext_plugin` is on whenever the session uses TLS, off otherwise: RDS IAM needs
  `mysql_clear_password`, and a password then never leaves in clear.
- The backup / restore / script tools' `params_for` (`backup_dialog.rs`) resolves the password the same
  way since M11 Part 5b (D-062).

## D-061 — Tab layouts and stacked results (M11 Part 8, J10 and J11)

- **Tab layouts**: `Settings::tab_layout` (`SingleRow`, `Rows`, `Vertical`). One row stays the kit's
  `TabBar`; the rows are the kit's `Tab` in a wrapping container (each in a wrapper of its own id: a lone kit
  tab takes its index 0 as its id) capped at four rows of 32 px; the side list is the kit's `ListItem` (the
  active row in `list.active`, the owner's rule: no bar) in a nested `h_resizable`, so the workspace's own
  panels never change count. The three draw one `tab_parts` (same ids, menus, tint), and every layout's
  scroll container takes `tab_scroll`, so "scroll to the active tab" works in each (an untracked handle would
  ask for an animation frame forever). The layout is part of what the reveal remembers. No drag to reorder:
  the strip has none.
- **List of every tab**: the kit's own `TabBar::menu` was not used (its items come from `Tab::label`, which
  Kerno's tabs do not set, and it has no filter). A controlled `Popover` (`all_tabs_open`, so the palette can
  open it) with `ListItem`s; past 15 tabs a filter whose focus handle the popover tracks.
- **Stacked results**: a way of drawing the same `results`, not new data; switching back gives the tabs. A
  gpui `list` with a `ListState` on the tab (the tail is spliced as results arrive, a new run resets it), so
  only results in view are laid out (50 results: the 50th is not drawn). A grid is `min(rows, 12) + 1` rows
  tall plus the scrollbar and the find bar, or what its lower edge was dragged to (on the pane). The filter,
  edit bar and footer are the focused result's, above and below the list. Focus follows a mouse *up* in a
  result: moved on mouse down, the first click on a button of a result without the focus was lost (the cause
  was not found; it is not the re-render alone); on mouse up it works. A cell's menu opens on mouse down, so
  its entries give their own result the focus first: they never act on another result.
- **Errors**: a script still stops at its first failure (`statements_run_and_their_rows_fill_the_grid`), and
  the error still gets the focus as in tabs; stacked, it shows in place under the results before it, which
  stay in view; the list scrolls to the error when it is out of view.
- **Open in its own tab** shows the results in tabs, that one on screen, until the next run (`unstacked`);
  nothing runs again. The results menu's toggle is the setting itself (all tabs), appended to the result
  menu in `query/tab.rs` rather than to `tabs::result_menu`, whose entries the unit tests list.
- **Find bar over a server sort** (Part 4 follow-up): carried as the widths are (`next_find` →
  `carried_find` → `find::restore` on the first grid of the run).

## D-062 — Column moves and the J9 benchmarks (M11 Part 5, J8 and J9)

- **Moves**: `TableChange::MoveColumn { name, from, to, after }`, after the other column changes, in the
  table's new order; the fewest (`table_draft::out_of_place`: all but a longest increasing run). A move
  carries the column's whole definition: on MySQL and MariaDB it replaces that column's `ADD`, `CHANGE`,
  `MODIFY` or `RENAME` clause (the server cannot `MODIFY` a column added or renamed in the same statement)
  and ends with `FIRST` / `AFTER x`. One `ALTER TABLE` still: the server places positioned columns in clause
  order, each after a column already placed, by its new name (checked on MySQL 8.4 and MariaDB 11).
- **Generated columns** are written again (`GENERATED ALWAYS AS (expr) STORED|VIRTUAL`, `NOT NULL` only when
  set: MariaDB refuses `NULL` there) only when moved or renamed unchanged; an alter of one is still refused.
  Renaming a column that a generated column uses is the server's refusal, not Kerno's.
- **PostgreSQL**: the default dialect refuses `MoveColumn` with `CANNOT_MOVE_COLUMNS`; the form disables the
  arrows and the menu entries of an existing table with that sentence. No recreate-the-table path (v1.1).
- **Script progress**: `tools::run` feeds a `stdin` file itself (a pipe and a task, counted in
  `ToolCommand::sent`) instead of handing the child the file; `psql` reads `--file=-`, plain-SQL restore
  included, so its error lines say `<stdin>` instead of the file name.
- **Bench**: `BackupDialog::run_unconfirmed` runs a script without its confirmation, for `KERNO_BENCH=import`
  only, on its scratch database: it refuses outside a bench mode (`bench::active`). The navigator's `row_of`, `id_at`, `rows_under` and `set_open` are no
  longer test-only (the bench uses them). `--indicative` lifts the load limit of `scripts/bench.sh` and marks
  every output as such; never for published numbers.
- **Reconnect (Part 5b)**: the keep-alive checks the navigator's session every 5 s with a 5 s timeout; a
  check that times out is tried once more at once (a catalog read longer than 5 s on that session must not
  count as a loss), so a server that stops answering is noticed within 10 s of the next check and at most
  15 s after it froze. A failed check, or a statement of a query tab failing with a closed connection,
  starts the reconnect: each attempt limited to 10 s (a frozen server accepts and never answers), retried
  after 0.5 s, 1 s, then every 2 s for about a minute, then every 5 s, while the error is one of the network
  (`Connect`, `Closed`, `Io`); a refused login or an SSH question stops it and is shown as before. The
  status stays `Connecting`, `Connections::reconnecting` tells it apart ("reconnecting…" in the sidebar,
  "Connection lost: reconnecting…" under the connection, "Reconnecting to …" in a waiting tab);
  Disconnect drops the wait with the attempt. Sessions closed on a loss get 2 s each (a close on a frozen
  server waits otherwise). A capped 2 s cadence rather than 4 s then 5 s: a server back just after an
  attempt is reached within about 2 s, the bench's 5 s budget.
- **Query tab on a loss**: a statement cut off (its own error, or the connection found lost while it ran)
  is reported failed with `LOST_WHILE_RUNNING`, the driver's words as detail, and never run again; an open
  transaction is reported rolled back; the cached session is dropped and the manager told. A statement run
  while reconnecting waits for the connection, as any run on a closed connection does.
- **Tests** break a proxy of their own (`kerno_core::testing::Proxy`: forward, drop, black-hole) in front of
  the shared servers. The bench breaks its own container: `docker kill` + `start`, `docker pause` 15 s, and,
  informative, `docker network disconnect` 10 s (OrbStack keeps the connection through that one).
- **Tools**: `params_for` resolves the password with `password::resolve` and the app's `PasswordEnv`, as a
  session does (command, RDS IAM, 1Password, `.pgpass`, `.my.cnf`; an unconfirmed imported command refused);
  it still reaches the tool through `PGPASSWORD` / `MYSQL_PWD` only.

## D-063 — Copying tables to another connection (M11 Part 10, J13)

- **Mapping** (`kerno_core::transfer::map_type`, principles from DBeaver's `DBStructUtils.mapTargetDataType`,
  `JDBCSQLDialect` and `PostgreDialect.convertExternalDataType`): the same engine keeps the type as printed;
  MySQL ↔ MariaDB keep it too, except MariaDB's `UUID` (→ `char(36)`) and its other own types (refused).
  PostgreSQL ↔ MySQL / MariaDB: integers by width, unsigned widened (`int unsigned` → `bigint`,
  `bigint unsigned` → `numeric(20,0)`), `numeric(p,s)` kept (unbounded → `decimal(65,30)`), `boolean` ↔
  `tinyint(1)`, `varchar(n)` / `char(n)` kept up to the MySQL limits, longer or unbounded text → `longtext`
  (`varchar(255)` when in the primary key: MySQL keys no TEXT), `bytea` ↔ blobs, time and timestamps keep
  their precision (default 6 towards MySQL), `timestamptz` → `datetime` read in UTC (`AT TIME ZONE 'UTC'` on
  the source), MySQL `timestamp` → `timestamp` (the wall clock of the source session), `uuid` ↔ `char(36)` /
  MariaDB `uuid`, json ↔ `json` / `jsonb`, enums → `varchar(longest label)` and sets → `text` with a note,
  `bit(n)` ↔ `bit(n)`, money → `decimal(19,2)` read as a number. **Refused**, with the column named: arrays,
  ranges, geometric and spatial types, network types, `interval`, `time with time zone`, `bit varying`,
  composite and other user-defined types across engines. A refused column blocks Start until skipped or given
  a type by hand; a generated column is skipped by default.
- **Created tables** get the copied columns, their NULL rules and the primary key (when all of it is copied);
  identities become `GENERATED BY DEFAULT AS IDENTITY` / `AUTO_INCREMENT` (MySQL: first key column only) so
  copied values can be written, and a PostgreSQL identity is moved past them (`setval`) at the end. Defaults,
  indexes, foreign keys, checks and triggers are not copied and the report lists them. Tables are created in
  foreign-key order among those picked.
- **Writes**: values are literals of the target dialect for the target's own columns (read back after the
  `CREATE`); one multi-row `INSERT` per batch (1,000 rows), each in its own transaction, rolled back when it
  fails: the batches before it stay (said in the confirmation and the report, with the failing batch's first
  row). Cancel stops between batches (and the statement in flight). A table that exists stops the copy, is
  appended to or skipped (the user's choice); Append needs the table and every target column.
- **Sessions**: source and target each run on a session of their own (`open_session`), never the navigator's;
  the source is read with back-pressure, so memory holds one batch. A read-only target is refused in step 2;
  the statements (the `CREATE`s, one sample `INSERT`, the `setval`s) go through `sql_confirm` on the target's
  environment (production asks twice).
- **Reuse**: `backup_dialog::{SchemaEntry, fetch_objects}` became `pub(crate)`, and the steps column and the
  choice chips were extracted from the backup wizard as `wizard_steps` and `chips`, which both wizards draw.
  The backup wizard's checkbox tree stays its own: it is bound to its `Selection` and to pg_dump's schema /
  table rules; the copy wizard draws a lighter one. The navigator has no multi-selection: the wizard's
  checkboxes are the selection (the table or schema it was opened on comes ticked).

## D-064 — One script on several connections (M11 Part 11, J14)

- **Each target is an ordinary query tab** (`<script> @ <connection>`, inserted after the source tab) run by
  `QueryTab::run_script`, which enters the tab's usual path (`launch` → connect on demand → `execute` →
  `sql_confirm` → `start`): history, notices, cancel, manual commit and the environment's questions are the
  tab's. Two differences only while the tab is a target: on a read-only connection each write is marked
  refused and shown in its place while the reads run (a single tab still refuses the whole run), and "Continue"
  lets the loop go past an error; a cancel always stops. The last result stops at its first page so the run
  ends and frees its session.
- **Declined confirmations**: `sql_confirm::open_or_decline` calls back when the confirmation view is released
  without its action having run (Cancel, Escape, a click beside it); `open` is that with nothing to call.
- **Scheduling** (`multi_run::next_to_start`): at most 4 targets run at once, and a target starts only while no
  started one is still connecting or asking, so two prompts (password, confirmation) are never open at once.
  "Stop every connection" cancels the running targets and skips the waiting ones at the first target that
  stopped at an error; a declined confirmation skips only its target.
- **Refused up front**: a script with no statement or with parameters (`:name`, `$1`, `?`), which a run on
  several connections cannot ask for.
- **The run outlives its dialog**: the workspace keeps the last one (Query ▸ Show Last Run on Connections); a
  new one is refused while it is in progress (its summary is shown instead).
- **Reuse**: the tree is `navigator::model::sidebar_items` drawn with the kit's `Checkbox` (the backup wizard's
  checkbox lists are methods of its own state, D-063); the entries are the editor menu's Execute ▸, the query
  tab's Run dropdown (`tabs::run_menu`: the main toolbar has no run menu), the palette and the Query menu.

## D-065 — XLSX export and the portable connections file (M11 Part 9, J12 and J15)

- **XLSX** (`kerno_core::xlsx`): `rust_xlsxwriter =0.102.0` (MIT OR Apache-2.0), default features off plus
  `constant_memory` (rows go to a temporary file per sheet; 11 MB peak RSS growth for 1,000,000 rows). Its
  tree (`zip`, `zopfli`, `typed-path`, `constant_time_eq`, `tempfile`) passes `cargo deny` with no exception.
  `ExportFormat::Xlsx(XlsxOptions)` goes through `export_file`'s writer thread like the text formats; an
  `Exporter` (the clipboard path) refuses it. Excel dates are computed by Kerno (days from civil, UTC for
  zoned timestamps, the header says "(UTC)", rather than a cell note), not by the crate's parser, so anything
  it cannot read stays text. A number is a number only when a double holds it as written (≤ 15 significant
  digits, < 2^53). Rows per sheet are fixed (1,048,576 less the header), not an option. Tests read the file
  back with `xlsx::read` behind `test-support`, using `zip` already in the tree.
- **Connections file version 2**: connections carry their id (`PortableConnection { id, #[serde(flatten)]
  config }`); only a UUID is kept, once. Environments: the user's and the edited built-ins; the ones the
  exported connections use always go, so a production connection never lands in "local". Tasks carry their
  connection's engine, so `TaskSettings::check` refuses a password in the extra arguments on export and on
  import; a task whose connection is gone is left out and counted. Tasks match by name.
- **Import never writes the secret store behind the user's back**: it bypasses `Connections::save` (which
  rewrote every secret of the id, deleting a linked entry) and writes storage directly, then reloads the
  list. Only "Enter now" (`secrets::save_password`) and a replaced connection left unlinked over an existing
  entry (`delete_secrets`) touch the store. The lookup is `secrets::has_secrets` (any of the three keys, so an
  SSH passphrase counts too), through the cached store. A saved password is linked automatically only to a connection this copy of Kerno already
  has, pointing at the same server (`portability::default_choice`: existing, and not `reaches_another_server`,
  which compares engine, host, port, user and the whole tunnel); a new connection whose id has an entry, or a
  replace towards another server, starts on "Ask when connecting", and linking is an explicit choice whose
  label names the server (security review). A new connection not linked gets a fresh id (its tasks follow),
  so the entry of the data directory it came from is never deleted or overwritten. A replace keeps this
  computer's `client_dir`. The secrets of an id are one set (password, SSH password, key passphrase): the
  link offers all of them, its label naming each destination (database `user@host:port`, SSH
  `user@host:port` and jumps); "same server" includes the whole tunnel (client, host, port, user, jumps, key
  file). Unlinked, a replaced connection loses all three before "Enter now" stores the new password, and a new
  one gets a fresh id, so no old SSH secret can reach another SSH server (second security review).
  `Connections::import` is removed (no caller left).

## D-066 — Linux packages (M11 Part 12, J16)

- **Floor: Ubuntu 20.04, glibc 2.31.** Tried first in the order of the plan, and it built with no backport:
  GPUI's Linux dependencies (libxkbcommon 0.10, libxcb 1.14, clang 10 for bindgen) are enough, so Debian 11
  and Ubuntu 22.04 were not needed. Both binaries need at most `GLIBC_2.30` (`objdump -T`) and no
  `libstdc++`; the README says 2.31, the glibc of the build image, where every package is started.
- **One image, tools only** (`packaging/linux/Dockerfile`, build context `packaging/linux/`, about 1.5 GB):
  no source and no `target/` in its layers. `scripts/bundle-linux.sh` runs it with the source mounted
  read-only, `dist/` writable and the volume `kerno-linux-cache` as `CARGO_HOME` and `CARGO_TARGET_DIR`
  (about 5 GB for both targets), so a second run rebuilds only what changed. Both targets are built with an
  explicit `--target`, so build scripts and proc-macros are compiled once for the arm64 host and shared.
  `scripts/bundle-linux.sh --clean` (or `scripts/release.sh --clean`) removes the image and the volume.
  `Dockerfile.linux-build` and `.dockerignore` are removed; `scripts/install-linux-deps.sh` stays for
  building on a current Debian or Ubuntu.
- **x86_64 is cross-compiled in the arm64 container, never emulated**: `dpkg --add-architecture amd64`, the
  arm64 sources tagged `[arch=arm64]` (ports.ubuntu.com) and `archive.ubuntu.com` / `security.ubuntu.com`
  focal lines tagged `[arch=amd64]`; `crossbuild-essential-amd64` and the `-dev:amd64` libraries;
  `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc`, `CC_`/`CXX_`/`AR_x86_64_unknown_linux_gnu`,
  `PKG_CONFIG_ALLOW_CROSS_x86_64_unknown_linux_gnu=1` and
  `PKG_CONFIG_LIBDIR_x86_64_unknown_linux_gnu=/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig`
  (target-suffixed, so host build scripts keep the arm64 libraries). The image is arm64: on an x86_64 host
  Docker would emulate it (ROADMAP limit). Emulation is used only by the start check.
- **Pinned downloads** (build tools, like crates): base image
  `ubuntu:20.04@sha256:8feb4d8ca5354def3d8fce243717141ce31e2c428701f6682bd2fafe15388214` (the multi-arch
  index); `rustup-init` 1.29.3 aarch64
  `9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282`, which installs the toolchain of
  `rust-toolchain.toml` (rustfmt and clippy too, so runs do not download them) with both targets; the
  AppImage type-2 runtime, `github.com/AppImage/type2-runtime` release `20251108`, `runtime-aarch64`
  `00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444` and `runtime-x86_64`
  `2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d`; apt packages from Ubuntu's signed
  archive. The app gains no network behaviour.
- **Packages per architecture**, one install prefix (`bin/kerno`, the desktop entry, hicolor PNG icons and the
  SVG, licences, notices and README under `share/doc/kerno`) laid out three ways:
  `kerno-<v>-linux-<aarch64|x86_64>.tar.gz` (unchanged layout and names: the updater's `artifact()` and
  `check_tarball` rules, one top folder, no link; ownership 0/0); `kerno_<v>_<arm64|amd64>.deb` (the prefix
  under `/usr`, `dpkg-deb --root-owner-group`, `packaging/linux/control.in`; `Depends` from
  `dpkg-shlibdeps` run with `DEB_HOST_ARCH` set for the foreign binary, plus `libvulkan1` and
  `libwayland-client0`, which GPUI opens with `dlopen` and `dpkg-shlibdeps` cannot see (found with
  `strings`); `Recommends: mesa-vulkan-drivers | vulkan-icd`, `Suggests` the database client tools);
  `Kerno-<v>-<aarch64|x86_64>.AppImage` (AppDir with `AppRun`, the desktop entry and the icon at its root,
  `mksquashfs -comp gzip -all-root`, the runtime prepended). The AppImage bundles no library: the binary
  links only `libxcb`, `libxkbcommon`, `libxkbcommon-x11` and glibc (desktop libraries), and the README
  lists them with the `apt install` line for a system that lacks one. The `.deb` has no `Maintainer` e-mail (none in the repository); an apt repository
  needs one (owner's step, ROADMAP).
- **Start check** (`scripts/check-linux-packages.sh`, run by `release.sh`): the tarballs' listings against
  the updater's rules, then every package in a fresh `--rm` container named `kerno-check-*` of Ubuntu 20.04
  and Debian 13, arm64 natively and x86_64 with `--platform linux/amd64`: `apt-get install ./kerno.deb`
  (Depends resolve), the tarball and the AppImage (`--appimage-extract-and-run`) after installing the
  `.deb`'s Depends; each compares `kerno --version` with the workspace version. Every pull and run names
  its platform, and the base images it pulled are removed by id: a tag holds one platform, so pulling the
  amd64 `ubuntu:20.04` leaves the arm64 one untagged, out of reach of a removal by tag.
- **`scripts/release.sh --linux-only [version]`** builds and checks the Linux packages alone, on a tree
  that may be dirty, and prints the `gh release create` command with every artifact; the full mode keeps
  the clean-tree check and the macOS half unchanged. `KERNO_JOBS` (default 3) and `KERNO_NICE` (default
  10) are the script defaults.
- Measured on 2026-11-14 (Apple Silicon, OrbStack, 11 CPUs, `KERNO_JOBS=8`, while three other agents
  compiled): arm64 release build 4 min 44 s from an empty cache, x86_64 cross build 249 s after it; a
  second `release.sh --linux-only` with the cache warm took 2 min 0 s, start checks included (12 runs).
  Sizes: tarballs 35.3 MB (aarch64) and 36.0 MB (x86_64), `.deb` 21.2 MB and 22.9 MB, AppImages 36.7 MB
  and 37.4 MB.
- Not verified: an AppImage mounted through FUSE (containers have none; `--appimage-extract-and-run` is),
  the app's window on a real Linux desktop from these packages (the check is `--version`), distributions
  other than Ubuntu 20.04 and Debian 13.

## D-068 — The AI assistant (M11 Part 13, J17)

- **The second and last network exception, by construction.** `kerno_core::ai::build_payload` is the
  only way a request body is made and `ai::body` the only way it becomes bytes (pretty-printed JSON);
  the panel's "What is sent…" and the log of Settings → AI show those bytes, and they are what goes on
  the wire (the fake-endpoint tests compare them byte for byte). `ai::request` is the only function that
  opens a socket for the assistant (chat and "List models" both): it calls `ai::gate` first, which
  refuses while the setting is off, for an address that is not `https://` (plain `http://` only to
  127.0.0.0/8, `::1`, `localhost`, compared on the parsed host), for an address carrying a user name,
  password, query or fragment, and for a host other than this computer that is not in
  `AiSettings::confirmed`. No warm-up, no background request: "List models" runs on click only.
- **HTTP client: `ureq` 3.5** (MIT OR Apache-2.0), `default-features = false, features = ["rustls"]`:
  rustls with ring and webpki-roots, all three already in the tree; new crates `ureq-proto`, `base64`
  0.23, `utf8-zero`. No HTTP client was in the tree (GPUI's `http_client` is a trait without a
  transport; the update check uses the system's `curl`, which would need the key in a file or on stdin).
  The agent is built per request with `proxy(None)` (the default reads `HTTP(S)_PROXY`, a host the user
  never configured), `max_redirects(0)`, `https_only` for non-loopback hosts, a 60 s global timeout, a
  4 MB answer cap. `cargo deny check` stays clean; no native-tls, OpenSSL or aws-lc in the tree.
- **The key** is a secret-store entry per endpoint (`ai/<base address>`), read in the blocking task that
  sends; never in settings, storage, logs, error text or a process argument. Previews and the log show
  `Authorization: Bearer ***`.
- **Context** comes from the tab's completion catalog (names, types, foreign keys): the tables the SQL or
  sentence names (a word equal to a table name, or one `s` apart), else the tab's schema (else the first
  schema of the search path); 200 tables with columns, then up to 1,000 names. Row data only through
  `Context::sample_rows`, read (`SELECT * … LIMIT 5`, 10 tables at most, on the connection's meta session,
  not recorded in the history) only while the per-request tick is on; a new panel starts with it off and
  Send turns it off again.
- **The answer is text.** Nothing in it runs or opens: no tool calls, no links, no auto-run. `ai::sql_block`
  picks the first ```sql (or plain ```) block, else the whole answer, for Insert (`EditorState::insert`: one
  undo step, then selected); a fix from "Explain error" goes after the text as a new statement.
- **Stop** drops the waiting task and bumps a generation, so a late answer is ignored; the blocking call
  itself cannot be interrupted and ends when the server answers or at the 60 s timeout, on its thread.
- **UI places**: AI entries appended to the editor menu after its other entries (no new `TabAction`, so
  `tabs.rs` is untouched), four palette commands (group "AI assistant", Query ▸ AI Assistant), "Explain
  with AI…" on a plan and "Explain error with AI…" on an error, shown only while the assistant is on;
  the handlers live on the query tab. While off, a command shows "turn it on in Settings → AI" and opens
  nothing; the menu entries are disabled with that reason. Settings → AI is the ninth section, appended
  last so the other sections keep their indexes.

## D-069 — The ER diagram (M11 Part 14, J18)

- **Core, no GPUI** (`kerno-core/src/erd.rs`): `Diagram` from `table_structure` of the chosen tables (read 8
  at a time with `buffered`, then sorted: the same catalog gives the same diagram), one edge per foreign key
  from `foreign_keys` only (not `referenced_by`, which would count each key twice), keys to tables outside
  the diagram left out. A table that cannot be read (dropped meanwhile) is skipped and named, unless none
  can be read.
- **Layout written for Kerno, not ported** (DBeaver's ERD uses GEF/Draw2D's layouts): ranks by foreign-key
  depth (self-references ignored, other cycles cut by a walk in table order), barycentre ordering, layers
  wrapped at 10 tables, unlinked tables in a grid below. Box sizes come from a per-character estimate and the
  text is cut with an ellipsis in core, so the canvas, the SVG and the PNG show the same boxes. Edges are
  orthogonal with a vertical turn in the gap between two tables; when that would cross another table (a key
  that skips a layer), the edge rises in the free gap left of its column, runs above every table and comes
  down the gap left of the referenced one (columns are left-aligned, so those gaps are free). `ponytail:`
  such edges share the top channel in five lanes; a real router if large schemas get crowded.
- **Canvas**: tables are absolutely placed `div`s (ids, context menus, clicks and tests for free), only those
  in view; edges are painted on a `canvas` with GPUI paths under them. Zoom scales sizes and text; under
  40 % the rows are not drawn.
- **PNG through `resvg` 0.46**, already a dependency of the app (folder icons, D-047): no new crate, no
  `deny` change. The SVG is rasterised at 2× (at most 8,192 px a side) with Inter and JetBrains Mono loaded
  from the embedded font files into usvg's font database, never the system's.
- **Exports use the theme's tokens** (`Palette` built from `cx.theme()`): no colour in core or in the tab.
- **Scope**: a schema (a MySQL database) or a table and its neighbours; the tree has no multi-selection
  (NAV-34), so "a selection of tables" is the table's neighbourhood. Dragged positions last for the
  session; the restored tab keeps its schema or table, not its layout.

## D-070 — Vim mode (M11 Part 15, J19)

- **Pure core** (`kerno-core/src/vim.rs`): `Vim::key(Key, &Buffer) -> Vec<Effect>` over the text, the cursor,
  the clipboard text and the lex rules; the app applies the effects through `EditorState`. Motions scan from
  the cursor to the next line break or word boundary; `%` lexes a 64 KiB window, as the bracket marks do. The
  app keeps a copy of the text, read again only after a change, so Normal-mode keys copy nothing.
- **Routing**: the editor's bindings run before key handlers, so printable keys (and ⌃r) are taken in a
  capture-phase key handler around the editor, and Escape, Enter, Backspace, Delete, Tab and Shift+Tab as
  capture-phase actions (Escape not stopped: the kit still closes its list). Arrows, Home/End, Page keys,
  the mouse and ⌘/Ctrl keys are never touched (Beekeeper #1621, #1636). Off, the tab holds no `VimEditor` and
  the wrapper is not rendered. On Linux `secondary-r` is Refresh Rows, a global Ctrl+R binding: in Normal
  mode in the editor vim takes it as redo; on macOS ⌃r is unbound and reaches the key handler.
- **Undo**: each command is one `Replace` (`3x`, `dd`, `p` with a count: one range), one kit undo step. The
  kit's transaction brackets are `pub(super)`, so `c` + typed text is two steps (deletion, typing); `u`
  dispatches the kit's own Undo. `.` replays a change with the text typed in Insert mode, read back at Esc
  when it is one run before the cursor.
- **Register**: the system clipboard is the only register. Linewise is not stored on the clipboard: vim
  remembers its last yank, and a paste is linewise only while the clipboard still holds that text.
- **Block cursor**: the kit's caret width is a private 1 px constant; Normal mode shades the character under
  the cursor with a range decoration instead (the caret stays visible inside it).
- **Visual mode** keeps its anchor and head; an arrow or a click that moved the editor's cursor moves the
  head at the next key. `:wq` closes the tab once the asynchronous write has cleared `unsaved`; `:q!`
  clears it first, and the close goes through the usual question for transactions and pending changes.

## D-071 — Review follow-ups of milestone 11

- **J4, unsaved connections**: history is still written (saving keeps the id, so it follows); what an unsaved
  connection left is removed instead: `Storage::forget_unknown_connections` deletes the history and table
  layouts whose connection is not stored, at quit and at startup (a crash), only in the instance that holds
  `instance.sock` (a second instance beside it must not remove the first one's; a `kerno <url>` handed over
  exits before reading storage). Saved queries and tasks stay (the user named them). Restored tabs of a gone connection, deleted or unsaved alike: query tabs keep their text
  with no connection, the others are not reopened. The dialog of "Save connection…" is titled so.
- **J11**: the query tab follows the "Stack results" setting in its settings observer, so Settings, the View
  menu and the results menu all scroll the result tab bar to the result on screen.
- **J17, commands outside a query tab**: the window takes the four "AI: …" commands when no query tab has the
  keyboard: the active query tab does the work; with none, "Open a query tab first", or the off notice.
- **J15**: an import that replaces a connection calls `Connections::replaced` (also after a failed import):
  the cached secrets of those whose secrets the import changed or forgot are dropped (a moved server must not
  get the old password; the others keep theirs, no second keychain read) and, once the list is read again,
  an open one goes through the window's reconnect, which asks about what its tabs hold, as saving an edited
  connection does.
- **J6**: a layout key names the database the session is in, known before it opens: a PostgreSQL connection
  without a default database uses the driver's `DEFAULT_DATABASE` (`postgres`), as the tree does.
- **J17, Stop**: `ureq` 3.5 has no way to abort a call; Stop says "Stopped" at once and drops the task that
  waits for the answer (the generation check stays as a backstop); the call ends on its own blocking thread,
  so the next request does not wait for it.
- **J13**: the transfer wizard keeps its plan and `CREATE` preview, worked out again (before the next frame)
  only when an input changed: the target fields, the connection list, the mapping fields, a skip, the table
  shown, the three choices, the mapping read.

## D-072 — Visual fixes after the first v1.1 captures

- **J7 occurrences**: a faint tint plus a 1 px frame (the kit draws one style per decoration: two collections).
  New `theme.rs` tokens: `OCCURRENCE_FILL` `#F6F8F2` / `#1B201B` (every syntax colour stays at 4.5:1 or more on
  it: comment 4.57 / 4.60), `MARK_EDGE` Olive `#4D6B00` / Lime `#C8F03C` (5.74 / 12.6:1 on the editor). The
  selection stays a solid Lime fill with no frame, the bracket match a frame in the text colour.
- **J10 rows**: past four rows the rows scroll with the kit's vertical scrollbar; rows start 8 px in; the
  strip scrolls to the active tab again when its label changes (the unsaved mark widened the last tab and
  pushed its close button half out of the strip: the `>` seen at the strip's end was that clipped `×`).
- **J10 side list**: the panel sits on the sidebar's surface, so the active row's `list.active` wash reads as
  the schema tree's selected row; its title is medium weight. A long title ends in an ellipsis (on the element
  that holds the text) and the row carries the whole title as tooltip and accessible description.
- **J10 tab list**: the check and the label (with the unsaved mark) have ids; the list opens scrolled to the
  active tab; the popup gets a 1 px `input.border` edge, since the kit's hairline ring (the completion list and
  menus have the same one) fades into a dark grid.
- **J6 find**: "No match" instead of "No matches" ("3 of 11" after a step was already there); matches tinted
  `GRID_MATCH_FILL` `#DFE4D1` / `#3C4721` (text 13.6 / 8.2:1, links 4.7 / 7.6:1; not the selected row's
  Lime wash), the current one framed in `MARK_EDGE` (4.7 / 7.6:1 on the tint); the bar's buttons are small,
  not extra small.
- **J6 matching rows only**: the row numbers keep the number each row has without the filter (its place in
  the sort shown when sorted), copied numbers too; the result footer and the status bar say "11 of 30 rows"
  ("fetched rows" when incomplete), from the find's `rows_shown`, as the bar does.
- **J8 column moves**: the arrows are the kit's arrow icons (the `↑`/`↓` text glyphs were too thin to read when
  disabled; disabled now looks like every disabled ghost button). Type is 190 px and Default 170 px wide;
  Comment takes the rest (at least 100 px), still inside a 1280 px window.
- **J3 AWS RDS IAM**: "Region" and "Profile" labels on their fields; a muted line under the command says that
  the token needs TLS and what the SSL mode now is (set to "require", or the verifying mode the user chose).
- **Value viewer**: the JSON view is offered (and first) only for a JSON column or a text holding an object or
  an array; an integer opens on Text. The Unix-time line stays in the secondary text colour, now right under
  the value. The size line is the byte length of the value's text, by design.

## D-073 — Closing milestone 11 (main session)

- **The version stays 0.1.0.** "v1.1" is the name of the scope (CLAUDE.md §4 J); nothing was ever published,
  so the first release the owner makes carries everything. The update check compares `X.Y.Z` tags: bump the
  workspace version before a second release, not before the first.
- **Captures of v1.1** are the `v11-*` files of `docs/screenshots/final/`, light and dark, all looked at.
  Three passes: the first found ten visual defects (D-072), the second three more (the active side tab now has
  the strip's underline, the copy wizard's first column, plain punctuation in the AI suggestions), the third
  confirmed them, and a fourth took the screens behind a file panel (the import preview and its passwords
  step, the Execute script progress) by driving the panel's own window. Not captured: states that need a
  broken server ("reconnecting…") and the zoom, which has no screen of its own; their rows in
  `docs/FEATURES.md` say `no screenshot` and name the UI tests that draw them.
- **The first bench run of the final pass was thrown away**: a compile ran beside it. The published numbers
  come from a second run on the final code with nothing else running (`docs/BENCH.md` says which commit).
- **A second full `scripts/check.sh` after the last code change** is the one the final verification quotes.

## D-074 — The repository and the first release, at the owner's request (2026-11-16)

- The owner asked for the GitHub repository to be created private with the `gh` CLI and, the build being
  judged ready, for a release with the installers. This lifts, for these two actions, the rule that nothing
  is pushed or published by the agent (CLAUDE.md §1 and §8): `EvanPluchart/kerno` is created private, `main`
  is pushed, and release `v0.1.0` carries the seven files of `scripts/release.sh` and `SHA256SUMS`, with the
  notes of `docs/release-notes/v0.1.0.md`.
- **0.1.0, not 1.0.0**: the version built, tested and written in every artifact name (D-073). The owner can
  retag; a release and its tag in a private repository are removed with two commands.
- **No Windows build**: Kerno targets macOS and Linux (CLAUDE.md). The release says so.
- **Public the same day.** GitHub Pages is not offered for a private repository on the owner's plan; told
  so, the owner chose to make the repository public. Before the change the whole history of the two pushed
  branches was searched for private keys and tokens (none; test-only credentials of the `kerno-*` containers
  are in the tree by design). The update check now gets its answer: `/releases/latest` redirects to
  `v0.1.0`, which an installed 0.1.0 does not offer (not strictly newer).
- **GitHub Pages** serves the branch `gh-pages` (the committed `site/` of the `kerno-site` branch, built by
  its `scripts/site-publish.sh`) at <https://evanpluchart.github.io/kerno/>: deploy from a branch, no
  workflow file in the repository. The `kerno-site` branch itself is not pushed.
- **The bundle's launch check** was skipped in the release run (`KERNO_SKIP_LAUNCH_CHECK=1`: the owner's own
  Kerno was open) and done by hand on the same `dist/Kerno.app` once it was closed: window shown, data
  written to a scratch directory, clean quit.
- **The uploaded files were downloaded again** and checked against `SHA256SUMS`: seven of seven.
- **The README is short and has pictures**; the reference text it held (SSH, password sources, the AI
  assistant's payload, vim mode, updates, shortcuts, building, checks) moved unchanged to `docs/GUIDE.md`.
  Each picture follows the reader's light or dark theme. Translations: `README.fr.md`, `README.es.md`,
  `README.ko.md`, same structure, the app's own labels left in English (the interface is in English), the
  deeper documents linked as English-only.

## D-075 — The scripts live beside the owner's own Kerno (2026-11-16)

- The owner now uses the installed app daily. `scripts/bundle-macos.sh`, `scripts/capture.sh` and
  `scripts/bench.sh` used to refuse to run while any process named `kerno` existed (the release run of the
  same day stopped on it). They now find the instance they start by its path or process id
  (`scripts/window-id.swift` takes a pid), and neither wait for nor touch another one.
- **Never stop Kerno by name** (`pkill -x kerno`, `killall`): written in `docs/plans/README.md`. Checks and
  captures keep using a scratch data directory and the in-memory secret store, so the owner's connections,
  keychain and single-instance socket are never involved.
- The look of the disk image is on the roadmap for the next release.


## D-076 — The general critique of DBeaver: triage and the proposed milestone 12 (2026-11-17)

- The owner gave a second-hand list of 22 criticisms of DBeaver (`docs/research/dbeaver-critique.md`). The
  first reading of that file was from memory; this triage checked every point in the code at `496e3a4`, by
  the cited lines, the named tests and probes on hard inputs. Verdict counts: 3 answered, 9 gaps, 3 gaps
  (untested), 3 do not apply, 2 not now; two rows only summarise others (`docs/COMPETITOR-ISSUES.md`).
- **An answered verdict needs a test.** Where the behaviour is right but nothing would catch a regression,
  the verdict is "gap (untested)" with a K10 item, not "answered". That includes the benchmarks:
  `scripts/bench.sh` prints MISSED but exits 0, so C1 and C2 are untested until K10 makes a miss fail.
- **Probes that pass are kept, probes that fail are text.** The passing hard inputs of completion, splitting
  and the formatter are `crates/kerno-core/tests/sql_hard_inputs.rs` (36 tests); the failing ones are written
  as reproductions in `docs/plans/M12.md` (K11, K12), not as failing or ignored tests. The classifier probes
  repeated `classify::tests::statements_are_classified` except two failures, which are K7.
- **The cut line of M12 is data first.** K1-K10 close the ways to lose data or act on the wrong server
  without being told (quit with a transaction, a write stuck behind a lock with no cancel, a tab whose
  session moved with `USE`, a script bound to production on open, three classifier holes, an app that
  vanishes at start, errors that drop the server's hint). Completion of CTE columns (K11) and `BEGIN … END`
  bodies (K12) fail safe today and open the next milestone.
- **Choices inside the plan:** no `lock_timeout` on writes (a user may wait on purpose; the missing part was
  the cancel); `WHERE true` and `WHERE 1=1` stay an explicit `WHERE` (DBeaver agrees); `REPLACE INTO` and
  upserts stay non-destructive (they act on keyed rows); a `WHERE` inside any MySQL versioned comment counts
  as absent, whatever the version (one question too many on old version numbers, never one too few); a
  script opened from a file binds only to a connection whose environment asks nothing (with today's
  built-ins that includes staging, whose rules equal local's: whether staging should ask more by default is
  the owner's call); no "simple mode"
  (C20): the default layout is the calm one, toolbar items can be hidden.
- **Proxy (C13):** documented in `docs/GUIDE.md` rather than built: drivers need no download, and the update
  check's `curl` already honours `HTTPS_PROXY` when Kerno is started from a shell that sets it.
- `CLAUDE.md` §4 K and `docs/GOAL-3.md` are the owner's files: their proposed text is the appendix of
  `docs/plans/M12.md`, and nothing in M12 starts before the owner says so.


## D-077 — Writes are cancelled, not timed out (K2, C3; 2026-11-17)

- **No `lock_timeout`** (nor `lock_wait_timeout` on MySQL) is set on any session. A user may wait behind a
  lock on purpose (a migration, a colleague's transaction); what was missing was the way out. Every write
  of the data tab, the table form and the navigator now has a Cancel that calls `Session::cancel()` and
  stops the statement on the server; Cmd+. and the status bar's Cancel reach the active data tab and table
  form; closing a tab whose statement runs cancels it first. An explicit cancel is needed: dropping the
  future does not reach the driver at all (`bridge::spawn` detaches the Tokio task), and on PostgreSQL an
  abandoned statement inside a transaction block is left to finish on purpose.
- **The navigator's Drop, Rename and Create run on a session of their own**, opened for the statement and
  closed after it (as the maintenance dialog and the table form already did), no longer on the tree's
  session or the connection's meta session. A cancel bumps the session's cancel count, which also stops
  every statement queued behind on that session: on a shared session it would have failed the tree loads
  waiting behind a `DROP` held by a lock, and those loads would have waited with it. The cost is one
  connection per confirmed statement.
- **A cancelled read is not an error.** The data tab says "Cancelled: the rows were not read" with a Reload
  button, not the server's "canceling statement due to user request" followed by "Check the filter".
- **Wording of a cancelled write:** "Cancelled: nothing was changed." when one transaction rolled back (the
  data tab adds "The pending changes are kept."); on MySQL, whose DDL commits each statement, a table form
  stopped after its first statement says "Cancelled at statement N of M; the statements before it were
  applied." A cancel that lands after the last statement (during `COMMIT`) is ignored: the write
  succeeded and says so.
- The row being written shows what runs ("Dropping table t…") in place of its hint, with a "Cancel the
  running statement" entry first in its menu and a notification with Cancel that stays until the statement
  ends. No spinner: the app shows work as text everywhere else ("loading…", "applying…").

## D-078 — A script's connection is the user's pick; the pickers accept a closed connection (K6, C6; 2026-11-18)

- **The rule is the environment's rules plus the connection's read-only flag**
  (`ConnectionConfig::binds_scripts_silently`): a file binds by itself only where no rule asks before a
  statement runs or writes (`confirm_execute`, `confirm_writes_twice`) and the connection does not start or
  stay read-only. The name never counts: the built-in staging, which has local's rules, binds silently; a user
  who wants staging guarded gives it a rule. A read-only connection counts as guarded: it is how a user marks
  a server not to be written to, and a script opened beside it is likely meant for another one.
- **The connection pickers of a query tab (its toolbar's, the unbound bar's) and of the main toolbar accept a
  connection that is not connected**, listed
  "(not connected)": the tab binds to it and its first run connects it, as a tab of a closed connection
  already did (DBeaver connects on execute). Before, such entries were greyed out, which made the connection
  a script last ran on (rarely open when the file is opened again) impossible to pick from its own bar. The
  editor's "Active connection" submenu still greys it out (its entries carry a reason that disables them).
- **Deleting unbinds the connection's query tabs before the connection is closed**, so a statement they run
  is stopped as deleted, not reported lost with "the connection is opened again by itself".
- **A connection's other tabs follow the list, not the delete command**: they close when the connection has
  left `Connections` (`ListChanged`), so a deletion refused by the storage leaves them open, and any later way
  of removing a connection gets the same handling (query tabs left on it are unbound there too).
- **Every unbound query tab shows the bar**, not only a file's: one unbound state, one way out.


## D-079 — What the classifier counts as a WHERE, and versioned comments (K7, C21; 2026-11-18)

- **An explicit `WHERE` is the user's decision, whatever it says**: `DELETE FROM t WHERE true` and
  `UPDATE t SET a = 1 WHERE 1=1` stay non-destructive, as in DBeaver (`SQLQuery.isDeleteUpdateDangerous`
  asks only when the parsed statement has no `WHERE` at all). Judging a condition's meaning would be a guess;
  the question is for the statement that has none. `REPLACE INTO` and `INSERT … ON CONFLICT / ON DUPLICATE
  KEY` stay non-destructive too: they act on keyed rows.
- **A versioned comment may run or not, and the classifier takes the more dangerous reading.** MySQL runs
  `/*!NNNNN … */` only from server version NNNNN, MariaDB runs `/*M! … */` and MySQL skips it, and Kerno lexes
  MySQL and MariaDB with the same rules without knowing the server's version. So the classifier reads a
  statement twice, with every such comment and without any (`classify::without_versioned`), and it writes
  or destroys as soon as one reading does; its kind and whether rows come back are the reading with the
  comments. On top of that, a keyword that makes a statement safer counts only beside the keyword it makes
  safe, in the same comment or both outside one: a `WHERE` for its `UPDATE` or `DELETE`, `NOT` / `DEFAULT`
  after `ALTER … DROP`, `FOR` / `KEY` / `DO` / `THEN` before an `UPDATE` in a `WITH`. Consequences:
  `DELETE FROM t /*!80000 WHERE id = 1 */` asks even on a server that would run the comment (the version is
  never compared), `/*!50000 DELETE FROM t WHERE id = 1 */` does not ask (the statement runs whole or not at
  all), `DELETE FROM t WHERE /*!90000 id = 1 AND */ 1 = 1` does not ask (the `WHERE` outside is the user's).
  The rule needs no server version and makes no statement less dangerous than either reading.
- **A bare `/*! … */` is not versioned**: MySQL and MariaDB both always run it, so `DELETE FROM t /*! WHERE
  id = 1 */` keeps its `WHERE`. A bare `/*M! … */` is versioned (MySQL skips it).
- **`PREPARE name [(types)] AS statement` (PostgreSQL) is classified as its statement** (writes and destroys
  as it does, kind `Other`, no rows): the question comes at `PREPARE`, the only time the text is there.
  `EXECUTE` and MySQL's `PREPARE name FROM '…'` cannot be read: they stay writes, never known to destroy.
- **A `MERGE` with a `THEN DELETE` action destroys** (`WHEN MATCHED`, with or without `AND`, and PostgreSQL
  17's `WHEN NOT MATCHED BY SOURCE`): it deletes with no `WHERE` to review. `THEN UPDATE SET …`, `THEN INSERT`
  and `DO NOTHING` do not: they change or add rows, they remove none (a `MERGE … ON true … THEN UPDATE`
  changes every row without the question, as `INSERT … ON CONFLICT DO UPDATE` does; production and read-only
  still guard it, it is a write).

## D-080 — What Kerno does when it cannot start, and the copy before a migration (K8, C16, C14; 2026-11-18)

- **The start-failure window** (`crates/kerno/src/start_failure.rs`): any failure between the data directory and
  the main window opens a small window instead of quitting: a headline in plain words, the next step, the raw
  error, and the buttons that apply (Open data folder, Start fresh (move data aside), Quit). The text is chosen by
  `start_failure(&anyhow::Error)` from a typed error: `storage::OpenError`'s `OpenProblem` (classified in
  `storage.rs` from SQLite's error code, where the code still exists), `kerno_core::Error::Io` / `Storage`, an
  app-side `NoDataDir`. No new variant in `kerno_core::Error` (K9 owns `error.rs`).
- **"Start fresh" is offered only when the data is the problem and moving it helps**: a newer schema, a damaged
  or non-SQLite file, a migration that failed (rolled back; the copy is in `backups/`, so moving the store aside
  loses nothing), another SQLite error while opening, a list that cannot be read. Never for a store another
  program locks, a data folder that cannot be written (the rename would fail too), a failed backup copy (the
  store is healthy: free the disk), a home folder that cannot be found, or anything after the store opened (the
  theme, the window): moving the data would not help there. It is also not offered while another Kerno answers
  on the instance socket of that data folder, checked when the window opens and again at the click (a plain
  second launch has no URL to hand over, so it reaches the store): moving the store would pull it from under the
  running one. Restoring by hand names the three files: SQLite applies a `-wal` left beside the file put back.
- **"Start fresh" renames, in the same folder, all of the store's files or none**: `kerno.db` and its `-wal`,
  `-shm`, `-journal` become `kerno-moved-<UTC time>-schema<N>.sqlite3` with the same suffixes (SQLite still pairs
  them; a store in use keeps its recent writes in the `-wal`), `N` read through SQLite read-only (it
  reads the log; "unknown" when unreadable). A target that exists refuses the move; a rename that fails undoes
  the ones done. Settings, folders and environments live in the store and move with it; `known_hosts`,
  `folder-icons/`, `logs/`, `keymap.json` and the keychain stay. Kerno then loads a new store and starts in the
  same run; the main window says where the old data went.
- **The copy before a migration**: `VACUUM INTO` (no new cargo feature) into an empty 0600 file created first
  (`backups/` is 0700), then the copy is opened read-only and must read the old schema and pass `PRAGMA
  quick_check`; else the copy is removed and the migration does not run (`OpenProblem::CopyFailed`). Only an
  existing store (schema above 0) about to migrate is copied. **The name puts the time first,
  `kerno-<YYYYMMDD-HHMMSS-mmm UTC>-schema<N>.sqlite3`**, so name order is time order; the plan's
  `kerno-schema<N>-<time>` sorts `schema10` before `schema2`. The three newest are kept; only names matching
  that pattern exactly are ever removed.
- **Every pending migration runs in one transaction**, where each ran in its own before: a failure at the third
  of two pending left the store half-migrated, "as it was" now holds.
- **One unreadable connection row is skipped and counted, never deleted** (`connections_and_unreadable`); no
  write rewrites it (updates and deletes are by id, positions are never renumbered), and an import of a
  connection with the same id fails on the key rather than replacing it. The log names the row's id and where
  the JSON fails, never serde's message (it quotes values).
- **The logger starts first**, in `main()`, with only the paths; a log directory that cannot be made leaves the
  run without a log (stderr says so) and is not a start failure. A failure before the platform runs (no
  display, no GPU) cannot have a window: stderr and the log are all there is.
- **A failed settings save is shown once** (`Notification::error`, not hidden by itself): one notification for
  any number of failed saves (the same one, not pushed again: the kit restarts a toast pushed under the same id),
  removed by the next save that succeeds. The settings apply until Kerno quits.

## D-081 — One wording for the server's errors, and when an error notification stays (K9, C14; 2026-11-19)

- **The wording lives in `kerno-core`**: `describe(&Error) -> Described`, whose `Display` is the message (the
  error's own `Display`, the server's code in brackets after it as every surface showed it: `[23505]`, `[1062
  (23000)]`), then `Detail: …`, then `Hint: …`, one per line; a detail or hint that is empty, blank or the
  message again is left out. The core needs it too (the transfer report, the CSV import's refused record), so the
  plan's app-side `error_lines(&Described) -> Vec<SharedString>` was not written: GPUI draws a `\n` as a line
  break in any text, notifications included, and `Described::lines()` serves the one panel that styles its lines
  (the query tab's result, message in the danger colour). A surface with plain words says them first, then the
  described error: on its own line ("The table “t” was not dropped.", "The commit failed: …") or before a colon
  where the surface already read "X could not be read: msg"; Kerno's advice after a message goes before the
  detail (`crate::advice_after`).
- **`Display` of `DbError` and `Error` is unchanged.** It is what `tracing` writes (`%error`) and what
  `explain`'s markers match; a detail can quote row values ("Key (email)=(a@b.c) already exists."), which is the
  user's data shown to the user, never logged. `Described` is never logged; the quit path's `ROLLBACK` failures,
  the one place a described text reached a log line, log their first two lines (outcome and message).
- **An error notification with more than one line stays until it is closed** (`crate::error_notification`): the
  hint is often the fix, and the kit hides an error after 5 s. Its first line (Kerno's plain words, or the message)
  is the notification's title; the server's lines below are the selectable text the connection-failure
  notification already uses (`connections::dialog::raw_message`, one element id per notification), so a hint
  such as `DROP … CASCADE` can be copied. A one-line error stays as the kit draws it and hides itself.
- **A row of a tree shows one line**: a failed node load shows "Could not read the objects of shop: msg [code]"
  and its detail and hint in the row's tooltip; the connection's detail row (the database list, a connection
  failure's raw text) shows its first line, all of it in its tooltip.
- **A failed COMMIT or ROLLBACK says what came of the transaction from the session's state after the failure**,
  never from the statement: PostgreSQL's driver marks a failed `COMMIT` idle (the server ended the block), MySQL
  reads the server's in-transaction flag with a ping after any failure. A `COMMIT` cut by a lost connection says
  that whether it was saved is not known, as a statement cut while running does.

## D-082 — The bench fails on every missed target, the known idle-memory miss included (K10, C1, C2; 2026-11-19)

- **`scripts/bench.sh` exits 1 when any median misses its target**, after printing the whole table. No target
  is exempted: the bare binary's idle RSS, 152.1 MB on the last run for a 150 MB target (`docs/BENCH.md`, D-053),
  makes a full run fail today. Exempting it, or raising the target, is the owner's decision on idle memory, which
  K10 leaves separate; until then a red run says something true. `--only` steps without that measure are not
  affected.
- **The verdict can be read again without measuring**: `scripts/bench.sh --report FILE` prints the table of a
  raw file and exits as a run would; a run keeps its raw lines in `target/bench-raw.tsv`. This is how the exit
  code was tested, on hand-written files, without building or starting the app.
- Nothing calls the script (`scripts/check.sh` and `scripts/release.sh` do not), so no other step changes.

## D-083 — What completion knows of a CTE or a subquery, and what it leaves out (K11, C8; 2026-11-19)

- **One resolver, extended**: a relation of the statement (`Relation` in `sql/complete.rs`) carries either its
  catalog entry or the output columns of the CTE or subquery it is (`Out`: a name or none, a type or none, or
  "any number of unknown columns" for a `*` nothing can expand). They are computed on the tolerant token stream
  the file already uses, not with `sqlparser`: the statement under the cursor is unfinished by definition. The
  CTEs of every `WITH` around the cursor are computed once, outermost first and in list order, each with the
  ones before it in scope, and kept on one stack an inner `WITH` pushes onto and truncates back; a reference
  reads the stored columns and never walks the body again, so ten chained CTEs cost what one does.
- **Output names** are the ones a user writes: an item's alias (`AS c` or bare `c`), else a column's own name
  (`t.d` gives `d`); PostgreSQL folds an unquoted name to lower case, MySQL keeps it as written, a quoted one is
  kept exactly and inserted quoted. **Engine-made names are not offered** (`count(*)` is "count" on PostgreSQL and
  "count(*)" on MySQL, `1 + 1` is "?column?" or "1 + 1"): they differ per engine, they are rarely what the user
  means to write, and offering them would invite `x."?column?"`. Such an item still takes its place, so a column
  list renames the right columns. `*` and `t.*` expand through the catalog or the inner derived relation; one
  that cannot (a function) ends what is known of the positions.
- **An explicit column list** (`x(a, b) AS (…)`, `(…) AS s(a, b)`, `VALUES … AS v(a, b)`, `f() AS g(a, b)`)
  always names the first columns, whatever the body; the later columns keep their names only when their places
  are known. Set operations: the first branch names the columns. Data-modifying CTEs: the `RETURNING` list.
- **Type detail**: a derived column shows the type of the catalog column it passes through (`id`, `t.total AS
  t`, through any number of CTEs), nothing otherwise. No guessing from an expression.
- **Scope**: a CTE is visible in the main query and in the CTEs after it; with `RECURSIVE` in all of them and
  in itself (its first branch names it). A CTE whose body holds the cursor hides itself and the later ones
  unless the list is `RECURSIVE`. An inner CTE or alias shadows an outer one; a subquery in `WHERE` or `SELECT`
  sees the outer relations, and so does any subquery in FROM, `LATERAL` or not (the server refuses a
  non-`LATERAL` one that uses them; offering them costs nothing). `WITH x AS (…) SELECT x.` without a FROM yet
  offers the CTE's columns, as a table of the search path is offered today.
- **`USING` names relations only after `DELETE` or `MERGE`** of the same query, never followed by `(`: `CREATE
  INDEX … USING btree (…) WHERE …` would otherwise make `btree` a relation; `JOIN … USING (id)` and `ALTER …
  USING expr` stay as they were.
- **Bounds**: eight queries deep (`DEPTH`); deeper, the columns are unknown. Matching parentheses are computed
  once per call, so no walk scans forward for its `)`. Work per call grows with the statement's length times the
  depth; the K10 timing test has a ten-chained-CTE input and stays where it was (0.4 ms a call).

## D-084 — When a routine body stays one statement without `DELIMITER` (K12, C9; 2026-11-19)

- **Where**: in the one pass of `split_statements` (`Blocks` in `sql/split.rs`), only while the separator is
  `;`. Under any `DELIMITER xx` the delimiter alone decides, as before: a body cut by its own delimiter stays
  cut, and mysqldump's `DELIMITER ;;` files split exactly as they did (their `/*!50003 CREATE … END */` are
  opaque comments anyway, K7). Written from the grammars (PostgreSQL's `routine_body_stmt_list`, MySQL's
  compound statements, MariaDB's `BEGIN NOT ATOMIC`); DBeaver's `SQLScriptParser.java` was read, not ported
  (it counts every `BEGIN` and `CASE` and pops on any `END`; its MySQL dialect declares no block words).
- **When a block opens**: only in a statement that starts `CREATE [OR REPLACE] [DEFINER = user] [AGGREGATE]
  PROCEDURE | FUNCTION | TRIGGER | EVENT` (a few tokens read ahead; `CREATE TABLE event (…)` is not one), or,
  on MySQL rules, with `BEGIN NOT ATOMIC` (MariaDB's anonymous block; MySQL refuses it, one error). On
  PostgreSQL at `BEGIN ATOMIC`, once. On MySQL and MariaDB at a `BEGIN` outside parentheses, nested ones too,
  unless it reads as a name: after a punctuation other than `)` or `:` (`NEW.begin`, `a, begin`, `(begin`), after
  one of `SELECT RETURN DECLARE AS ON FROM WHERE AND OR NOT BY SET INTO WHEN IN IS LIKE DISTINCT JOIN`, or before
  a punctuation or `;` (`begin.t`, `BEGIN;`). `lbl:BEGIN` (one token to the lexer) opens too. A bare `BEGIN`,
  `BEGIN WORK`, `BEGIN TRANSACTION`, `BEGIN ISOLATION LEVEL …` is never in a routine's statement: it splits.
- **What closes**: `END` after a `;` or after the `BEGIN` / `ATOMIC` of an empty block, unless followed by `IF`,
  `LOOP`, `WHILE`, `REPEAT`, `CASE` or `FOR`. Every statement of a body ends with `;` in both grammars, the `END`
  of a `CASE … END` expression follows an expression, and `end` as a name follows something else (`start, end`,
  `AS end`): so no `CASE`, `IF`, `LOOP`, `WHILE` or `REPEAT` tracking, and labels after `END` change nothing.
  Chosen over counting `CASE` because MySQL does not reserve `END` (`SELECT start, end FROM t` is legal) and a
  counter would close the block there. The price: a body whose last statement lacks its `;` (`… SELECT 2 END`) is
  never closed; the server refuses it anyway.
- **After the final `END`**: the statement ends at the next `;`. Text between them stays in the statement (the
  server refuses it on PostgreSQL; `END lbl` is MySQL's label). The body never reopens.
- **A body never closed** (still being typed) runs to the end of the text, one statement: nothing after it runs
  on its own, never an inner `DELETE` without its routine. Run script and run at cursor send it; the server
  answers with a syntax error ("syntax error at end of input", MySQL's "near ''"), shown on that one result. A
  runaway block stays linear (20,000 lines in about 45 ms in a debug build).
- **Classify**: `BEGIN NOT ATOMIC …` is no longer a transaction `BEGIN` (it would have shown a transaction that
  is not there): kind `Other`, a write, destructive as its statements are. A `CREATE` with a body stays a
  write, not destructive, no rows (unchanged: the body is stored).

## D-085 — Settings' search, the "what wins" lines, and which menu entries are commands (K13, C4, C5, C20; 2026-11-19)

- **One declaration per row**: `settings_view::ROWS` (a static table: kind, section, element id, label,
  description, keywords) is what the view draws, section by section, and what the search reads; `render_row`
  draws a row from its kind, with its label, its description and its override line. The sub-views
  (Environments, Local clients, AI) are one row each: drawn as the view, found by their keywords, and in the
  search's results a line with **Open**. The environments' rule labels are one const list
  (`environments_view::RULE_LABELS`) the form draws and the search reads. Chosen over a rewrite into a generic
  settings model: the controls stay as they were (ids kept, so every earlier UI test still clicks them).
- **Search**: each word typed must start a word of the row (section name, label, description, keywords), so
  "rap" does not find "wrap" and "font size" finds the three sizes and not ligatures. The tab bar stays and the
  body keeps its 400 px, so nothing moves while rows hide; the results are grouped under their section's name.
  Settings opens with the keyboard in the search; Escape empties a search that holds text (the kit's
  `clean_on_escape`, switched on only while text is typed) and closes Settings on an empty one; ⌘F is a command
  (`search_settings`, "Find a Setting…") bound in a new `Settings` key context, so it is in the keymap file and
  the palette, and the menu bar carries it through `RunCommand` (as the other local commands) so ⌘F elsewhere
  keeps its meaning.
- **Override lines** say "<who> wins: <what it does>." and are worked out from the code that decides, not
  written from the plan: `confirm_destructive`'s names the environments whose rules ask anyway
  (`confirm_execute` or `confirm_writes_twice`, `QueryTab::execute`) and those where these statements run without asking with it off,
  from the environments as they stand (the static line it replaces said "production asks twice … whatever is
  chosen here", false once the user unticks production's rule). Only the settings something overrides carry one
  (pinned by `only_what_can_be_overridden_has_a_line`). Nothing changes behaviour.
- **The connection dialog's line** is `environment::describe`, a pure function of the rules (with the name):
  "no rule of its own; only Settings ▸ Confirmations asks" rather than the plan's "statements run without
  asking", which is false while that setting is on.
- **Menu entries and commands**: a menu entry gets a command when it acts on the tree's selected node or
  folder, the active tab, the result or grid on screen, and its handler is one line (`on_tree`, `on_subject`,
  `on_grid`, `perform_on_active_result`) and its target refuses what the menu greys: 51 commands added (and
  Find a Setting…). An entry that only makes sense where it is (one of a
  list, the value or column under the pointer, the text field's own Cut/Copy/Paste, a status bar item's own
  text) is an exception with its reason in `menu_palette.rs`; three wait for a check their menu has and the target
  does not ("Run again" only on an incomplete result; "Filter by this value" and "Exclude this value" greyed on a
  binary or JSON value). Menus built from closures are named in that file,
  not walked.
- **No "simple mode"** (C20): the default layout is the calm one and the toolbar's items can be hidden; a second
  mode would double what has to be tested.

## D-086 — What a drop, a truncate or a rename reaches, read before the user confirms (K14, C11; 2026-11-19)

- **One driver method**, `Session::dependents(&Change) -> Result<Vec<Dependent>>`; `Change` is `Drop { object,
  cascade }`, `DropExtension { name, cascade }` (extensions are not `ObjectRef`s, and adding a variant there
  would touch every exhaustive `match` on it), `TruncateCascade(table)` or `Rename(object)`. Each `Dependent`
  carries its kind, its qualified name and its `Tie`: dropped with it, emptied with it, blocks the change,
  stays broken, or mentions the name. The default is `Error::Unsupported`, never `Ok(vec![])`: an empty list
  means "nothing else", and the dialog shows nothing where nothing was read. A missing target is an error ("the
  object was not found …"), never an empty list.
- **PostgreSQL drop: the server's own rule, from the catalog only.** A recursive query over `pg_depend` walks,
  from the target, every object that depends on it at any depth and by any kind of dependency, and from each
  object reached up to what it is an internal part of or the extension it belongs to (`'i'`, `'e'`: a view is
  reached through its rewrite rule). Listed: what was reached only through normal dependencies or that way up,
  which is what `findDependentObjects` (`catalog/dependency.c`) reports in its "drop cascades to" notice and
  what a plain `DROP` is refused for. What was also reached by an automatic, internal, partition or extension
  dependency goes with its owner without a word and is not listed: a table's indexes, its own constraints and
  triggers, the sequences its columns own, a partition, an extension's members. A column whose whole table goes
  is not listed apart. A foreign key of another table is listed as itself ("foreign key child_t_fk on
  shop.child"): the cascade drops the constraint, not the table. Names come from `pg_identify_object` (always
  qualified, not translated by the server's `lc_messages`, unlike `pg_describe_object`). Written from the
  PostgreSQL docs and source, not ported (DBeaver's `PostgreDependency` reads one level of `pg_depend` for a
  Dependencies folder of its tree, not for its delete confirmation), so no notice in `THIRD_PARTY_NOTICES.md`. The product never runs the drop to find out (no drop-and-rollback:
  it would take an `ACCESS EXCLUSIVE` lock on a live database); only the tests do, on scratch objects, to
  compare with the server's notice.
- **The same list for a plain drop**, under "The server refuses the drop while these depend on it": it costs
  nothing more and tells before the click that the drop will fail.
- **TRUNCATE … CASCADE** (the Truncate tool with Cascade on): the tables holding a foreign key to it, and to
  those, recursively (`heap_truncate_find_FKs`), read on a session of its own in the table's database, opened
  when the confirmation opens and closed once read.
- **MySQL and MariaDB**: no cascade. A table's plain Drop lists the foreign keys of other tables that point at it
  (`REFERENTIAL_CONSTRAINTS`; a table's key to itself does not refuse anything) and the views over it: MySQL from
  `VIEW_TABLE_USAGE`, with the views over those views, as "These stay but stop working"; MariaDB has no such table,
  so its view definitions are searched for the name and said to be a text search. Other kinds of objects:
  nothing read (Unsupported), nothing shown.
- **Rename: only where a rename really leaves them broken, checked on the servers.** PostgreSQL views, defaults,
  constraints, triggers and `BEGIN ATOMIC` bodies keep the object's oid and follow it: not listed. Bodies kept as
  text (PL/pgSQL, a quoted SQL body) do not: `pg_proc.prosrc` of the current database is searched, `c` and
  `internal` languages, system schemas and extension members left out. MySQL and MariaDB views, routines,
  triggers and events follow nothing: their definitions in every non-system database are searched. The search
  is a `LIKE … ESCAPE '!'` prefilter (the same on both engines whatever they do with backslashes; never a server
  regex built from an identifier) and a word-boundary check in Rust (`schema::mentions`: no letter, digit, `_` or
  `$` on either side, any case). Labelled "These mention its name (a text search: Kerno did not parse them)".
  A column rename gets no list (a column name such as `id` is everywhere).
- **The dialog.** A second entry point, `sql_confirm::open_with_reach`, rather than a field on the fourteen
  `Confirmation` literals. The list loads off the UI thread on the tree's session of the database (so it is
  quick and needs no new connection; the tree's loads of that database wait behind it). Under the explanation:
  each tie under its heading with a count per kind ("Also dropped: 2 views, 1 foreign key"), at most 8 objects
  drawn in all (with a production band and a full SQL preview the buttons stay about 110 px above the bottom of
  an 800 px window, 40 px with 12 lines; 100 would push them out, as `a_long_list_keeps_the_buttons_in_the_window` shows), the rest "and N more", and **Copy the list** for all of it. Empty: the caller's sentence ("Nothing
  else depends on it.", "No other table references it.", for a rename what the engine leaves to follow; on MySQL
  and MariaDB "Nothing this user can see depends on it.": their `information_schema` shows only the objects the
  user has a privilege on, and a routine's body only to its definer or with `SHOW_ROUTINE`, while
  PostgreSQL's `pg_depend` and `prosrc` are readable by every role). A
  failed read: "Kerno could not read what depends on it, so nothing is listed here." then the described error
  (K9), and the button works. **The button waits only where the list is what the statement destroys** (Drop with
  cascade, TRUNCATE … CASCADE): "Reading what depends on it…" with the button disabled, for at most 10 s, then
  "Still reading what depends on it after 10 s. You can go on without the list." and it works; the list still
  comes in when it arrives. A plain drop's and a rename's list are information (the server refuses a blocked
  plain drop itself; K9 shows why): nothing is drawn while they load (most arrive in milliseconds; no line that
  would vanish) and the button never waits, so K2's cancellable drop and K9's refused drop behave as before.
  `read_only`, the environment's questions and the SQL preview are unchanged. A database's drop or rename reads
  nothing: a session of the tree's inside it would keep PostgreSQL from dropping it.

## D-087 — The other long operations: how reads are stopped, the 30 s bound, large script files (K15, C3; 2026-11-19)

- **One way to stop a read on a server session** (`bridge::Stop`): the read runs as a Tokio task whose abort
  handle is kept; stopping aborts it where it waits, so a read queued behind it on the same session is never
  sent, then closes the session, which stops the statement on the server (PostgreSQL: the cancel request in
  `close`; MySQL, MariaDB: `close` now kills a statement whose caller dropped it midway, since the server does
  not see the client leave while that statement waits for a lock). A plain `session.cancel()` was not enough
  for reads: the introspection queries do not go through the drivers' cancel counter, and a cancel request
  landing between two of a read's queries is ignored by an idle server, so the next query would be sent and
  wait again; and a closed session alone does not stop a read queued on its lock (Tokio's mutex is first come,
  first served). Used by the structure tab's read and its "Set comment", the table form's read, the ER
  diagram's read and every read of the tree.
- **The tree has sessions of its own** (one per database on PostgreSQL, one per connection on MySQL), no longer
  the connection's meta session. A read waiting for a lock on the meta session also held its keep-alive ping
  (two 5 s timeouts, `connections/manager.rs`), so the connection was declared lost and reconnected after about
  10-15 s, and a stop could not close that session. The cost: one more server connection per connected
  connection, from the moment it connects (the list of databases and the default database's schemas are read
  on it), held while it stays connected; `ui_tests::restored_tabs_open_a_session_once_shown_and_structure_tabs_close_theirs`
  and `ui_tests::every_owner_of_a_session_closes_it_when_it_goes_away` now count two sessions for a connected
  connection, not one, each owner's on top. The idle memory of D-082 (152.1 MB for a 150 MB target,
  one connection open) was not measured again: the app was not launched for K15, and a second session's
  buffers can only add to it. Two reads that open the same key's session at once keep one; the other closes
  once read.
- **Timeout: a client-side clock, not `statement_timeout` / `max_execution_time`.** 30 s per read of the tree
  (`LOAD_LIMIT` in `navigator/view.rs`), counted on the UI's clock from the moment it is asked for (its wait
  behind other reads of the same session included), then the same stop as Cancel. Every read of the tree has
  it: the rows' loads and the one-off reads (Generate, Show DDL, Edit source, Call, Properties), which end with
  their usual notification and "the server took longer than 30 s. Try again." Server settings would change the session's state, cover only `SELECT` on MySQL, and need a reset
  after each read; the clock costs nothing and the tests advance it (`advance_clock`), so no knob is added.
  One constant, not a setting: no setting covers statement timeouts today, and Settings would gain a number few
  would touch. The other tabs' reads have no clock: their Cancel (and Cmd+.) is on screen while they read.
- **Messages, plain words first, on the row that was being filled**: "Could not read the objects of shop:
  cancelled. Refresh to try again." and "Could not read the objects of shop: the server took longer than 30 s.
  Refresh to try again." (the `reading` strings the row already used for failures; the list of databases says
  "the databases", under "The databases could not be listed."). Every read queued on the same session ends
  with it and says the same. The next read opens a new session.
- **Where Cancel is**: a small "Cancel" button on the "Loading…" line (and on "Loading databases…"), "Cancel
  loading" first in the row's menu, and Cmd+. with the row (or its line) selected; the tree takes Cmd+. only
  when its selected row is being read, else it goes on to the active tab. The menu entry is built in the
  closure of the row's menu, like K2's "Cancel the running statement": `menu_palette.rs` names both among the
  closure-built entries (the palette's Cancel is Cmd+.); the K13 test is unchanged.
- **K14's "what it reaches" list is read on a session of its own** (not the tree's): a slow read holds no
  tree read behind it. The task holds the sending end of a channel; the dialog going (Cancel, the answer)
  drops it, and the read is stopped on the server and its session closed. Its 10 s clock running out does
  not stop it: the dialog still shows the list if it comes.
- **Structure tab, table form, diagram**: Cancel on their "Loading…" screen, Cmd+. (now routed to the
  structure tab and the diagram as well), and closing the tab stop the read on the server; a structure
  already shown stays, else "Cancelled" with "Read again". "Set comment" marks the tab running; Cmd+. stops it
  ("Cancelled: the comment was not changed.", the structure not read again).
- **Data apply**: `apply_edits_until` reads the tab's Cancel before each statement and before `COMMIT`; a
  cancel landing between two statements rolls the transaction back instead of letting the next ones run.
- **AI Stop closes the connection**: `ureq` 3.5's `Agent::shutdown` (no new dependency), through
  `ai::Stopper`; a request asked after the stop is not sent.
- **CSV preview**: one flag per scan, set when a field changes (before the next scan starts) and when the dialog
  closes; the count reads it at each record.
- **ER layout** runs on Tokio's blocking pool, not on one of the runtime's three workers the drivers share, and
  is skipped when the tab was closed or reloaded meanwhile; once started it runs to its end (it has no check
  inside).
- **A `.sql` file over 20 MB** (`LARGE_SCRIPT`, one constant) is not read before the user answers "“big.sql” is
  34 MB": Cancel opens nothing; "Open in the editor" reads and opens it as any file; "Run with Execute
  script…" opens the Tools wizard (Execute script) on the active tab's database, else the default connection's,
  with the file chosen, and the wizard asks before it runs as it does from Tools (K6's rule: nothing binds
  silently). Enter answers nothing. The threshold is lowered by the tests through a test-only field.

## D-088 — A tab whose own server session died: found without touching it, said once (K16, C15; 2026-11-20)

- **No ping on the tab's session.** The plan's "ping its own session every 30 s" would defeat the guards a DBA
  sets against forgotten transactions: any command restarts the server's idle timers (PostgreSQL
  `idle_in_transaction_session_timeout`, `idle_session_timeout`; MySQL and MariaDB `wait_timeout`, which a
  `COM_PING` restarts too), so the transaction and its locks would be kept forever. Proved on the three servers
  with a 1-2 s timeout set on the session itself: pinged more often than the timeout, the session stayed open
  long after it (`kerno-postgres`, `kerno-mysql` `execute::watching_a_session_does_not_keep_it_alive`).
- **One driver method, `Session::gone() -> Option<DbError>`**, a one-shot question that sends nothing on the
  session; default `None`. Once it says `Some`, the session's `tx_state()` is `Idle` (the server rolled the
  transaction back), so K4's badge, K5's idle rule and K1's quit question agree with it.
  - PostgreSQL: the task that drives the connection reads the socket all the time, so the server's FATAL (or the
    end of the stream) is seen the moment it comes; it now keeps it, with its SQLSTATE (25P03, 25P04, 57P05,
    57P01), in a slot the session holds (`connect::Gone`); `gone()` reads the slot, and `tx_state()` says `Idle`
    once it is filled. Kerno's own `close` fills it first ("the session was closed"). Cost: none. The `Closed`
    error a later statement gets now reads "terminating connection due to idle-in-transaction timeout [25P03]"
    instead of "db error: FATAL: …".
  - MySQL, MariaDB: `mysql_async` reads nothing while idle and keeps its socket check private
    (`Endpoint::check` is `pub(crate)`), so the client cannot see the close without sending. `gone()` opens a
    short connection of its own, as a cancel does (`kill_query`'s route: same tunnel, same TLS), and asks
    `SELECT @@hostname, (SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID = <its id>)` (a user
    always sees its own threads); only an answer of 0 from the same server (`@@hostname`, read at connect)
    says gone: behind a load balancer or a cluster's endpoint the check's connection may reach another node,
    where the id means nothing, and taking that for gone would close a live session and lose its transaction;
    any failure says nothing; while a statement holds the session it
    says nothing (that statement finds out). Not the connection's meta session: a check queued there would hold
    its keep-alive (K15). Cost: one TCP + login round trip per check (one SSH channel through a tunnel), only
    while a tab holds a transaction, every 15 s, plus one before each Commit.
    A check whose connection cannot be opened is the last one for that session: a login the server refuses (a
    rotated password, an expired token) is not repeated every 15 s against a production server.
- **The tab asks every 15 s (`SESSION_CHECK`), only while it holds a transaction and nothing runs**, on the UI's
  clock (tests advance it, no knob). Armed on the tab's own record of its transaction (`tx_started`, K4), not
  on the session's state, which turns `Idle` the moment a PostgreSQL client reads the close. A tab without a
  transaction is not watched: nothing of it can be lost, and its next statement finds out.
- **What the tab does**: it says once, in its messages and a notification, "The server closed this tab's session
  while its transaction was open: the server rolled it back, and nothing of it was committed. The next
  statement opens a new session." then, when the server said why, plain words (for PostgreSQL's 25P03, 25P04,
  57P05, 57P01) and "The server said: …"; on MySQL "it was idle for longer than its wait_timeout, or it was
  killed". It drops the session (so the badge, "transaction open", Commit and Roll back go); the transaction's
  log is kept, headed "The server closed the session: it rolled these statements back", until the next
  statement; the edits waiting in a result are kept and said so ("Apply runs them in a new transaction"); the
  next statement opens a new session in the tab's database and schema (the target follows the session, C6),
  in the same commit mode. Session settings made with `SET` are not put back.
- **A statement that finds the session gone** (a run, the manual-commit `BEGIN`, a result's Apply) drops that
  session only and asks the connection's own session (`Connections::verify`, the keep-alive's two-try ping):
  the connection is taken for lost, and every tab's session closed, only if that does not answer. Before, any
  such statement called `connection_lost` at once, which closed every session of the connection and rolled back
  the other tabs' transactions; a dead session found by the manual-commit `BEGIN` or by an Apply was kept and
  failed every run after it. Whether the tab held a transaction is its own record, not the session's state
  (which a closed session reports `Idle`): before, a statement that found the session gone never said the
  transaction was rolled back.
- **Commit asks `gone()` first** (3 s at most): on a session the server closed, the COMMIT is not sent and Commit
  says "The commit was not sent. The server closed this tab's session …" instead of "whether the server saved
  the transaction is not known". **A ROLLBACK that finds the session closed succeeds** (the server rolled
  back): the idle rule and K1's "Roll back and quit" no longer fail on a dead session.
- **Behaviour changed on the way**: RefreshConnections now pings each connection with the keep-alive's limit
  (two tries of 5 s) instead of an unbounded ping, so a connection's own session busy for more than 10 s at
  that moment is taken for lost; a statement that meets a closed session now waits for that ping (up to 10 s
  when nothing answers) before the connection is reopened, where it reopened at once.
- **No second notice**: whichever learns first (the tab's check, a statement, the connection's keep-alive)
  drops the tab's session and its record of a transaction, so the others find nothing to say.

## D-089 — Shortcuts changed while Kerno runs, recorded and checked for conflicts; the theme switch; more defaults (K20; 2026-11-20)

The owner's request of 2026-11-20: three theme modes with the system's by default (already there), a key to
switch between light and dark, a Settings page that lists and changes the shortcuts, and more shortcuts.

- **Rebinding without a restart.** GPUI (`gpui-pre` 0.3.12 under `gpui-kit` 0.9.1) has `App::bind_keys`, which
  adds bindings (at one depth of the key contexts the later binding wins), and `clear_key_bindings`, which
  empties the whole keymap: the kit's own bindings (text inputs, lists, dialogs, a popover's `NoAction`s)
  included. Kerno tags every binding it adds with one `KeyBindingMetaIndex` (`actions::KERNO_BINDING`);
  `actions::apply_keymap` keeps the bindings without that tag, clears, puts them back in their order, then binds
  Kerno's anew, after them as before. The meta matters only to `NoAction` (one of meta m hides the bindings of
  meta ≥ m at its depth): the kit's carry none (0), so Kerno's tagged bindings are hidden exactly where its
  untagged ones were. `bind_keys` at start goes through the same function, so a second call replaces Kerno's keys
  instead of stacking them (`a_bad_keymap_file_is_reported_and_the_defaults_stay` relied on the stacking; it now
  pins the replacement).
- **What follows at once**: the keys (the keymap is read at each keystroke); every place that shows a shortcut
  (`workspace::shortcut`, the kit's `Kbd::binding_for_action` in tooltips, the palette's hints, which the kit
  reads at each render and measures again when they change); the native menu bar's shortcut column:
  `App::set_menus` reads the keymap only when it is called, so `apply_keymap` calls it again (`crate::menus()`).
  The menu bar is checked by code, not by a test: the test platform keeps the menus, not their key equivalents.
  A change typed in `keymap.json` by hand applies when Kerno starts or when Settings opens (its Shortcuts page reads
  and applies the file); there is no file watcher.
- **Recording** uses `App::intercept_keystrokes`: interceptors run before any binding or field, and
  `stop_propagation` there keeps the keystroke from every action and from text input (Escape too, which cancels
  rather than closing Settings). The page owns the subscription and holds itself weakly in it: Settings closed
  while recording drops it and the keyboard is back (a test). A lone modifier released is ignored. What is
  written is GPUI's own `Keystroke`, modifiers and key (never `key_char`), in the file's spelling
  (`actions::file_form`): Cmd on macOS and Ctrl elsewhere as `secondary-` first, as the defaults are; Fn left
  out (macOS sets it on the arrows and the F keys, which the defaults bind without it); it reads back as the
  same keystroke on both systems (a test). Shown with `Kbd::format`, as the tooltips.
- **What can be recorded** (`actions::recorded_key`, said on the page): a key that types (letter, digit, sign)
  needs Cmd or Ctrl: Option or Shift alone types a character on a Mac and the global binding would take it from
  the editor; a grid starts an edit on a letter. A named key (Enter, Tab, an arrow, Delete, Home…) needs Cmd,
  Ctrl or Alt, unless the command's keys work only in a part of the window that takes no text (the tree, a
  grid). F1 to F24 work alone. Escape alone cancels, so it cannot be recorded from the page (the file takes it).
- **The kit's keys stay the kit's.** GPUI ranks a binding with no key context with the deepest context, and
  ties go to the binding added later: Kerno binds after the kit, so a command bound everywhere wins over a
  text field's own key in every field (⌘C would stop copying). A command with no context cannot take a key the
  kit binds (`actions::kit_binding_of`, read from the live keymap, Kerno's tagged bindings left out): "⌘C is the
  text fields' Copy: a command that works everywhere would take it from them." A command of the tree or a grid
  may (the field inside it is deeper and keeps its key). Two global defaults already win over a kit key, by
  design and pinned by a test: ⌘↵ (Run Statement over the kit's Confirm) and ⌘. (Cancel over the editor's
  ToggleCodeActions); those keys may be given to another command, the fields having lost them already. The same
  live check pins the new defaults. A recording
  stops when Settings shows another section or its search changes, so no keystroke is taken with nothing on
  screen saying why.
- **Conflicts** (`actions::conflicts`): two commands conflict when one shortcut resolves to the same keystrokes
  on the system and their key contexts can both apply: one has no context, both have the same root context
  (`QueryTab > mode == editor` is in `QueryTab`), or one is drawn inside the other, from an explicit table
  (`actions::NESTED`: `DataTable` and `GridFind` in `QueryTab`, `GridFind` beside `DataTable`), since nesting
  cannot be read from the strings. The tree, the settings and a grid are apart: F4 stays the tree's, the
  sidebar's and the editor's. The page asks ("⌘B is already the shortcut of “Toggle Sidebar” (View). Replace
  takes it from it and gives it to “About Kerno”.") with Replace or Cancel; Replace takes the key from the other
  commands in the same write. The check of the file at start now uses the same rule (it caught only two commands
  of one context before): a hand-written file giving one key to a global and a grid command is reported. A test
  checks that no two defaults conflict under this rule on macOS and on Linux.
- **One file.** A change edits `keymap.json` in place (`actions::changed_keymap`; serde_json keeps the order):
  the command's entry is set (one key as a string, several as a list, none as `null`) or removed when it equals
  the defaults, so "Changed" is exact; Reset all empties `bindings`; `about`, `commands`, the other entries and
  keys Kerno does not know stay. No file yet: the example is written first, with the change. A file that does
  not parse (or whose `bindings` is not an object) is said on the page with Open keymap file and is neither
  applied nor written. Writes run off the UI thread, one writer, in the order made, each reading the file again
  and making its change there (a hand edit made meanwhile stays), through a temporary file renamed over it; while
  writes are pending, Settings opened again takes the page's last text instead of the file. A failed write is a
  notification; the change works until Kerno quits or Settings reads the file again. Keys added beside an older
  default come before it (Commit, Roll back, Next and Previous Tab): the last key bound is the one the menus and
  the tooltips show, so they still say ⌃4, ⌃8, ⌃⇥.
- **The theme switch**: `toggle_theme`, "Theme: Switch Light and Dark" (View menu beside the three theme
  entries, the palette), ⌘⇧D / Ctrl+Shift+D: free in Kerno, the kit's inputs and macOS, a letter (AZERTY), D for
  dark. It reads the theme on screen (`cx.theme().is_dark()`), not the setting, and stores the opposite as Light
  or Dark: from Follow system showing dark, Light. Follow system comes back from Settings or its command. It
  works with Settings open too (the Theme row redraws at once). The system's appearance is followed in Follow
  system only (`workspace::system_appearance_changed`, the observer's body; GPUI's `simulate_appearance_change`
  is crate-private, so the test calls it as the window would).
- **New defaults**, each with its source beside it in `actions.rs`, all with Cmd or Ctrl and a letter, an arrow
  or Page Up/Down (no digit or sign: AZERTY puts digits behind Shift), none on a key of the kit's inputs, macOS,
  the Linux desktops' usual ones or vim mode (`the_new_defaults_are_bound_and_take_no_reserved_key`), none bound
  by the kit in the live keymap, each reaching its command in the SQL editor and in a text field
  (`the_new_defaults_win_in_the_editor_and_in_a_text_field`):

  | Command | Key | Source |
  |---|---|---|
  | Theme: Switch Light and Dark | ⌘⇧D, Ctrl+Shift+D | new (owner's request) |
  | Next / Previous Tab | ⌘⌥→ / ⌘⌥←, Ctrl+PageDown / Ctrl+PageUp | Safari and Chrome; Linux browsers |
  | Close Other Tabs | ⌘⌥W, Ctrl+Alt+W | Safari |
  | Reopen Closed Tab | ⌘⇧T (Super+Shift+T on Linux) | browsers; not `secondary`: Ctrl+Shift+T is the query tab's Maximize Results Panel |
  | Commit / Roll Back Transaction (second keys) | ⌃⌥⇧K / ⌃⌥⇧R | DBeaver's `core.commit` / `core.rollback` second keys |
  | Show Messages of the Last Run | ⌃⇧O | DBeaver's `ui.editors.sql.show.output` |
  | Server Administration | ⌃⌥⇧B | DBeaver's `ui.dashboard.open` |
  | Refresh Schema Tree | ⌘⌥Y, Ctrl+Alt+Y | DataGrip's Synchronize (DBeaver has none) |
  | Set Selected Cells to NULL | ⌘⌥N | DataGrip's Set NULL |
  | Revert Selected Rows | ⌘⌥Z | DataGrip's Revert Selected |
  | View ER Diagram | ⌘⌥⇧U | DataGrip's Show Diagram |

  Fifteen keys on thirteen commands, fewer than the "few dozen" aimed at: of the 145 commands without a key, most
  act on one selected thing from a menu (create, generate, tools, one result tab) and have no key in DBeaver,
  DataGrip or macOS; inventing keys for them would take keys users may want and add conflicts. Not taken, with
  the reason: DBeaver's Ctrl+S / Ctrl+R for Apply / Discard (⌘S already applies in a grid; ⌘R refreshes),
  Ctrl+Shift+D for Open Table (that is the theme switch on Linux), Alt with a letter alone (types a character on
  a Mac, and vim mode reads it), ⌃F2/⌃F3 (macOS focus keys). The page is where "plenty of keybindings" comes
  from: every command takes one there.
- **Kept**: Open Keymap File (command, Kerno and Help menus, the button at the bottom of Settings, and the page's
  button when the file cannot be used): the file stays the user's to edit and to copy to another computer. A new
  command "Keyboard Shortcuts…" opens Settings on the page (Kerno menu, palette). The page is a section of
  Settings, appended last so the sections before it keep their places, and one row of `settings_view::ROWS`
  (found by "keymap", "shortcut", "hotkeys"…).

## D-090 — The value panel: one per tab, a global switch, F7, Set or Cmd+Enter (K17; 2026-11-20)

- **Where it lives**: one `ValuePanel` per query tab and per data tab (not per grid), made when the setting
  shows it and dropped when it hides it, so a hidden panel costs one setting read per frame of the tab and the
  1M-row scroll bench is untouched (off by default). Per tab rather than per grid: a query tab's stacked results
  (J11) get one panel beside the list that follows the focused result, not one squeezed beside each short grid;
  and text not set can outlive its grid (the page read again) long enough to be kept. The grid holds a weak
  handle to the panel following it, for the double click and Shift+Enter.
- **One switch for every grid, stored with the settings** (`value_panel`, `value_panel_width`), as the
  selection statistics' switch: DBeaver remembers its panels per presentation, not per table, and J6's
  per-table layouts would leave a query's results (no table) without a place. The width is written when a drag
  of the kit's `h_resizable` handle ends (`ResizablePanelEvent::Resized`), clamped to 240-900 pt; a panel already
  made keeps its width until it is made again.
- **F7**, DBeaver's key for its panels (`org.jkiss.dbeaver.core.resultset.grid.togglePreview`, also Ctrl+7):
  free in Kerno, the kit's inputs and editor, and vim mode; a function key, the same on AZERTY; on a Mac
  keyboard with media keys it is Fn+F7 unless the function keys are set as standard keys. Context-less, so it
  works with the keyboard in the editor; the command is "Toggle Value Panel", last of the Data group.
  Review addition: a second default, Ctrl+Alt+V, bound last so that menus and tooltips show it: the key that
  works as is on a Mac keyboard.
- **The editor**: the kit's code editor (`EditorState`, the SQL editor's component; the dialog's plain
  `Textarea` has no highlighting), `language("json")` for JSON (tree-sitter JSON is in the kit's `tree-sitter`
  feature; folding on), plain text otherwise, soft wrap except for hex, no line numbers, read-only (still
  selectable and copyable) where the cell takes no value. Focus: the grid keeps the keyboard and its arrows while
  the panel only shows; a double click or Shift+Enter gives it to the panel's editor; Escape gives it back. Tab
  stays the editor's (it indents JSON).
- **Commit and abandon**: Set or Cmd+Enter writes the text as one pending change (the dialog's path,
  `Grid::set_value`); JSON is checked first (`viewer::saved_value`: refused with the parser's line and column,
  nothing written). Cmd+Enter is taken by the panel before "Run statement" (which, bound without context, wins
  over the kit's own Cmd+Enter in an input). Blur never writes: half-typed text is never written because the
  selection moved. While the text differs from the value the panel stays on its cell and says so; Escape (or
  Discard) drops it, as Escape drops a cell's inline edit. If the rows it was for go, it is put on the clipboard
  and a notification says so, rather than dropped silently or written.
- **Refusals** are the tab's words, not the grid's generic "These rows cannot be edited.": the data tab's
  `read_only_reason`, a result's `ReadOnly` (or "Wait a moment…" while its table is read), handed to the panel as
  the tab draws; `Grid::editable`'s own sentences where it has one.
- **Layout**: the grid keeps at least 240 pt; when the area is narrower than the grid's minimum plus the panel's,
  the panel is not drawn (and the double click and Shift+Enter go back to the inline editor and the dialog) until
  the window is wider again. A text column holding JSON is shown indented when read-only but as stored when it
  can be edited, so that Set never re-indents a user's text.

## D-091 — The row a foreign key points to: read on the panel's own session, after a rest, cached per grid (K18; 2026-11-20)

- **The session**: one of the value panel's own, opened through `Connections::open_session` in the tab's
  connection and database at the first key to read, kept for the next ones, and closed when the panel goes
  (hidden, its tab closed: a `oneshot` sender in the panel; its drop wakes the task that closes the session),
  when its connection or database changes, after a failed read, and when a read is stopped. Not the
  connection's meta session: K15 found that a read waiting there (behind a lock) also holds the keep-alive
  ping, and the connection is then declared lost and reopened. Not the tab's session: a data tab's runs its
  pages and counts, and a query tab's holds the user's transaction and statements; a preview's read there would
  wait behind them, a stop would close the user's session, and on PostgreSQL a failed read would abort the
  user's transaction. Cost: one more server connection per tab whose panel has shown a key.
- **Inside an open transaction**: the panel's session is in auto-commit, so it sees committed rows only. A key
  the user's own open transaction inserted is "No row with this key", and the panel then adds "Rows of this
  tab's open transaction are not seen here: only committed rows are." A pending key (edited, not applied) is
  previewed by its pending value, said under the heading ("The row of the pending value, not applied yet.");
  a pending default or expression is not known until applied, and the panel says so.
- **The statement** is the cell menu's jump's (E3): `data::tab::reference` builds the referenced table and the
  filter on its key from the row's values (pending ones included, every column of a composite key, nothing
  when one is NULL or binary), and `browse::page_sql` writes `SELECT * FROM <table> WHERE <key> = <literal> …
  LIMIT 1` through `Filter::where_sql`, its literals typed by the columns that hold the key here (no catalog
  read of the referenced table). `SELECT *` rather than the columns shown: one read serves Kerno's choice, the
  user's and "Show all columns", and gives the column list "Choose columns…" offers. Bounded to 10 s on the
  UI's clock, then stopped (`bridge::Stop`: the task dropped and the session closed, so the server stops the
  statement): "Not read: the server took longer than 10 s." with Try again; Cancel on the "Reading…" line says
  "Not read: cancelled.".
- **Debounce, then stop**: a read starts once the selection has rested 250 ms on a key, so moving through the
  cells reads nothing; a read in flight is stopped when the selection moves to another key or off the keys
  (another column of the same key, or a row with the same key, keeps it). Cancel-and-replace alone would open a
  session per cell walked through, since a stop closes the session. "Reading the row of …" shows only after
  300 ms: a fast answer does not flicker.
- **The default columns** (`default_columns`, a pure function): names matched case-insensitively without `_`,
  `-` or spaces, in this order: name, full name, display name, first name, given name, last name, surname,
  family name, title, label, email, email address, mail, username, login, nickname, handle, code, slug; then
  any other column whose name ends in name, title or email; else the text columns, short types before long
  ones (`text`, `longtext`…); else the first columns. Never the key itself, nor binary or JSON columns; at most
  eight.
- **The choice of columns** is stored per connection and referenced table (J6's key: database, schema, table)
  in J6's `table_layouts` table under a key of its own (`fk-preview:` before the layout's key), not as a field
  of the table's layout: an open data tab of that table writes its layout from what it holds and would
  overwrite a choice made elsewhere. No migration (no copy of the store at the next start, no refusal by an
  older Kerno); it goes with the connection as the layouts do. "Kerno's choice" in the menu removes it.
- **The cache**: per panel, by referenced table and key values, rows and "no row" only (never a failure or a
  stop), cleared when the panel follows another grid: a refresh, an Apply, another page, a re-run each make a
  new grid, and rows may have changed. At most 256 keys, then cleared.
- **Query results**: an editable result of one table (K17's `ReadOnly` resolved) knows that table's foreign keys
  already (`Grid::structure`): its panel previews them, its columns mapped to the table's through the result's
  labels; no catalog read is added for any other result. "Open the row" is a data tab's only (a result's cell
  menu has no jump).

## D-092 — The split tab area: Kerno's own pane tree over its strip, four groups at most (K19; 2026-11-20)

- **(a), a pane tree of Kerno's own, not the kit's `DockArea`.** The kit's dock (`gpui_base::dock`: `DockArea`,
  `TabGroup`, `PaneTree`, a `PanelRegistry` for its own persisted schema) owns its panels, their order, their
  lifetime and its strip, drawn by a `TabGroupRenderer`. Moving the tabs into it would have meant redoing on its
  renderer J10's single row, rows and side list and the list of every tab, the environment tint on titles, K4's
  transaction badge, the unsaved mark, the tab menus, the middle click, and the restore format, and handing over
  the order of the tabs that K1's quit question, K2/K15's stop on close, K5/K6's transaction and connection
  checks, `open_query_after` and dozens of tests rely on. Kerno keeps its flat `tabs` list (every tab of every
  group, kept in the layout's order by `sync_tabs`, so an index into it still reads left to right) and adds
  `workspace/panes.rs`: `Layout<K>` (a tree of `Pane::Tabs(Group)` and `Pane::Split { axis, children, shares }`,
  and the focused group), pure and unit-tested; only the drop zones are the dock's rule (the outer 35 % of a
  side splits, the middle joins, as `gpui_base::dock::split_placement_at`). The tab subscriptions are keyed by
  tab id instead of running beside the list by index, so a tab can move without its subscription.
- **Dividers**: the kit's `resize_handle` (its look and cursor), dragged with GPUI's `on_drag_move` on the split,
  the shares kept as fractions in the tree and laid out as relative flex bases. Not the kit's
  `h_resizable`/`v_resizable`: their state is in pixels, set at the first frame, so a stored size could not be
  given back to a window of another size. A divider stops at 160 px for either group; a window too small for the
  groups shares what there is in their proportions (nothing is hidden).
- **How deep**: any tree, at most four groups (`MAX_GROUPS`: a 2 × 2 grid already). A split along its parent's
  axis becomes a sibling (three columns, not nested pairs); a split left with one child folds away. A fifth
  group is refused in words: the tab's menu greys Split right / Split down with "four groups at most: close the
  tabs of one first", the commands say it in a notification, and a drag over an edge only offers "Move to this
  group". A tab alone in its group is not split from it ("the tab is alone in its group"): the group would
  only move; dragged to an edge of its own group it shows no indicator.
- **The focused group** is the last one clicked (a capture-phase mouse down on the group, before the click does
  anything, which also gives the group's tab the keyboard: a scrollbar or a greyed button keeps the click and takes
  no keyboard, and the keyboard left in another group would have taken the focus back) or the one the keyboard is in (checked on each frame: Focus Next Group, a dialog closing, Tab), so
  ⌘Enter, Commit, ⌘. and ⌘W never act on a group other than the one the user types in. It is marked without a
  bar (CLAUDE.md §3 item 1): its shown tab keeps the accent line under its title, another group's shown tab has
  the line in the muted text colour. The toolbar, the status bar and the chrome's environment colour follow it;
  a production tab keeps its title tint and its frame in its own group whatever is focused (item 7). New tabs
  open in it, at the end of its strip.
- **Per group**: J10's single row, rows or side list (the setting applies to every strip), the "All open tabs"
  button (it lists the tabs of every group, group after group, so the list still reaches everything), its own
  scroll. Close others, to the left, to the right and all act on the tab's group; Close All Tabs from the
  palette closes the focused group's. Next / previous tab go round the focused group. Every group's shown tab is
  revealed (a restored tab there reads its rows), and only tabs shown in no group stop refreshing on their own;
  the administration tab's auto-refresh runs while it is shown in any group.
- **Moves**: Split Right, Split Down, Move Tab to the Next / Previous Group (with one group, Move splits right;
  with two, the menu says "Move to the other group"), Focus Next / Previous Group. Dropped on a strip, a tab goes
  before the tab it is dropped on (in its own strip that reorders, which Kerno could not do before); after the
  tabs, last.
- **Keys** (letters with ⌘⌥⇧, Ctrl+Alt+Shift on Linux; all pass K20's conflict and reserved-key tests, and none
  is a digit or a sign, for the AZERTY keyboard): L Split Right, I Split Down, M Move Tab to the Next Group, N and
  P Focus Next / Previous Group. Not D (⌘⇧D is the theme switch: the search of Settings ▸ Shortcuts for ⌘⇧D would
  list both), not J (the shortcuts page's own test records it as a free key), not K, R, W, B (Ctrl+Alt+Shift+K
  commits, +R rolls back, +W wraps, +B opens the administration on Linux), not the arrows (GNOME moves windows
  between workspaces with Ctrl+Alt+Shift+arrows).
- **Stored**: the setting `tabs.layout`, written with the tabs: the tree with each tab as its index among the
  stored tabs (table forms and the Tasks view are not stored, so a group of only those does not come back) and
  each group's shown tab; the focused group is the one of `tabs.active`. It is read off the UI thread with the
  tabs (`Startup`); none (before K19) or one that does not parse is one group, and a layout that no longer fits
  is mended, never refused (`Layout::restore`: unknown and repeated tabs dropped, empty groups closed, the tabs
  it does not place added to the first group, nonsense shares made even, past four groups one group). No start
  error is added (K8).

## D-093 — The first outside user's feedback: URL paste, the fetch at the end, a light grid with structure (K21; 2026-11-20)

- **Fill takes the clipboard when the field is empty** (the owner's test of the build, 2026-11-20: "if I click
  it with nothing, it does not paste what my clipboard holds, and if I paste, the rest fills without my
  clicking: what is the button for?"). One click now pastes and fills; with no URL in the clipboard it says
  "Nothing to fill from: paste or type a connection URL here (the clipboard holds none)." instead of doing
  nothing. The hint became "Paste a URL, or click Fill to use the clipboard's: it fills the fields below."
  (`ui_tests::feedback::fill_on_an_empty_field_takes_the_url_in_the_clipboard`, seen failing with the old
  return on an empty field).
- **The URL field: a hint and fill-on-paste, both.** Beside the field's label, at first: "Paste one to fill the fields below; a typed one fills on Fill or Enter." (on the label's line, so the dialog grows no taller); after a
  fill: "Filled from the URL: check the fields below." A paste fills at
  once: one edit of the field (`InputEditsEvent`) that put in more than one character, after which the field
  holds a URL with a host, or text with `://` that does not parse, whose reason the field then shows as Fill
  would (`fills_on_paste`, a pure function). Typing puts in one character per edit, so a URL typed key by key,
  partial or whole, never fills by itself (a half-typed `mysql://root@d` parses, with host `d`). The kit's
  `Paste` action is not seen from outside the input (it handles it), hence the edits event. Its placeholder is
  the engine's (`postgres://…:5432`, `mysql://…:3306`, `mariadb://…:3306`), set at open (an edited MySQL
  connection too) and on every engine change. `ConnectionForm::apply_url` is unchanged: it switches the engine
  to the URL's, replaces the fields the URL names, keeps the others (name, folder, colour, environment, a user
  or database the URL leaves out) and puts the engine's standard port when the URL has none, which may replace a
  typed port: a URL without a port means that port (libpq, MySQL), so this is kept and said in the guide.
- **The fetch at the end already existed** (the kit's `TableDelegate::load_more`, called while the visible rows
  are within 20 of the last; `Grid::load_more` asks one page; since M5, pinned by
  `scrolling_to_the_end_of_a_result_fetches_the_next_page`). What was missing was seeing it. Trigger kept as is:
  the kit's 20-row threshold, a cheap comparison in the list's layout callback; the delegate's `has_more` is
  asked only past it. One page per reach of the end: once a page is asked, `Grid::has_more` is false until its
  rows are here (`row_count >= requested`), so the end reached again meanwhile asks nothing, and when they are
  here the end has moved 1,000 rows down. The page size is at least 100 (`PAGE_SIZES`), more than a screen, so
  the loop "until the viewport is full" does not happen. DBeaver's trigger (`SpreadsheetPresentation`, the last
  row painted and `resultset.autofetch.next.segment`) is the same idea; no code ported.
- **Not by itself** while the find shows matching rows only (as before), nor while the rows are sorted in Kerno
  on an incomplete result (only where the server cannot read it again in another order, a `SHOW` for instance):
  a new page would land after the sorted rows. Fetch more and Fetch all still do.
- **A setting, as DBeaver has one** ("Auto-fetch next page", on by default): Settings ▸ Grid ▸ "Fetch the next rows
  when scrolling reaches the end of a result", on by default, `fetch_on_scroll`; found by "load more", "auto
  fetch", "next page". It gates only the delegate's `has_more`, never `Grid::has_more` (the buttons, the summary,
  `incomplete()`). The hot path is unchanged: no new per-frame work before the kit's threshold comparison; past
  it, one read of a global and a field. The 1M-row and 300-column benches were not run.
- **The footer says it**: "1,000 rows fetched, more on the server" (was "first 1,000 rows; more on the server"),
  "1,000 rows fetched, fetching more…" while a page is on its way (rows asked, statement still open), and "N rows
  so far" kept for a result whose statement let go (a script's statement after its first page).
- **A table's data keeps its pages** (§4 E1). Its pager said "Page 1  Previous  Next" in small ghost buttons at the
  far right, after Record, Value and the selection figures. Now "Page 1 of 13" ("of about 13" on an estimate,
  "Page 1" when not counted), "Previous 1,000 rows", and "Next 1,000 rows", outlined while there is a next page (before the last page of a counted table, what it
holds: "Next 50 rows");
  the footer wraps in a narrow group of a split (K19) instead of cutting the pager off.
- **The light grid.** Tokens only, light theme only; dark unchanged (WCAG ratios):

  | token (light) | before | after | on `table.background` #FFFFFF, before → after | dark, for reference |
  |---|---|---|---|---|
  | `table.even.background` (stripe) | `#FAFBFC` | `#F4F6F8` | 1.04 → 1.08 | 1.03 |
  | `table.row.border` (grid lines) | `#E8EBEF` | `#DDE1E6` (the `border` token) | 1.20 → 1.31 (1.21 on the stripe) | 1.21 |
  | `table.head.background` | `#F6F7F8` | `#EEF0F2` (the `muted.background` token) | 1.07 → 1.14 | 1.04 |
  | `table.hover.background` | `#F3F5F7` | `#EBEEF1` | 1.09 → 1.17 (1.08 on the stripe) | 1.11 |

  The stripe had to move, so hover moved below it to stay distinct. Text: foreground 16.3:1 on the stripe,
  muted 5.5:1, header text 5.2:1 on the header, Olive 5.7:1 on the stripe: AA everywhere. Ratios that match the
  dark theme's were not enough on a white field (the dark ones read because the lines are lighter than a dark
  surface); light is now above dark on every pair. The selected cell keeps its Lime wash `#F1F8D6` (brand rule):
  1.01:1 on the new stripe, so a selected cell on a striped row is told by its Olive frame (5.7:1 on the stripe)
  and its hue, which the test pins, not by its fill. The find's match tint `#DFE4D1` is 1.20:1 on the stripe
  (1.30 on white, its pinned floor) and keeps its hue and the current match's frame. `table.head` also paints the
  find bar and the ER diagram's table headers (and their SVG/PNG export): slightly darker there too.
- **Every grid is striped.** `Grid::render_tr` striped a result only when it was no table's (`self.table.is_none()`,
  since `5f38692`, whose reason was the kit's filler rows under a short result, which the grid's own stripes do
  not draw): a table's data tab, the grid a first user most likely opened, and an editable one-table result were
  plain white. The condition is gone, so results and table data look alike; one comparison less per row. The
  structure and administration tables (their own delegates) take the new lines, header and hover from the same
  tokens and stay unstriped, as before.

## D-094 — Legacy MySQL servers: one engine that adapts to the server's version (K22; 2026-11-20)

- **One engine, no "MySQL 5 (Legacy)" entry.** DBeaver has a separate legacy driver because its modern JDBC
  driver (Connector/J 8) dropped old servers; its model (`MySQLDataSource`, `MySQLUtils`, `MySQLPlanAnalyser`)
  is one, gated by `isServerVersionAtLeast`. Kerno's client library (`mysql_async` 0.37) already speaks to
  5.1: it picks `utf8_general_ci` below 5.5.3 in the handshake and supports the pre-4.1 authentication switch.
  Nothing has to be chosen before the connection exists, so the user picks "MySQL" whatever the release and
  `MysqlSession::connect` reads `VERSION()` (it always did). `Capabilities::of(version, is_mariadb)`
  (`crates/kerno-mysql/src/capabilities.rs`) names every fact that came with a release (26 of them: utf8mb4,
  `@@transaction_isolation`, read-only transactions, JSON plans, EXPLAIN ANALYZE, `PARAMETERS`, generated
  columns, JSON, check constraints, functional indexes, `VIEW_TABLE_USAGE`, RENAME COLUMN / INDEX, invisible
  columns, roles and the `mysql.user` columns, the performance_schema tables, the InnoDB lock tables…), unit
  tested at each boundary; the dialect holds it (`MysqlDialect::for_server`; `MysqlDialect::new` stays "a
  current server", for the app's offline uses), and the introspection, the DDL writer and the administration
  queries read it. The version checks scattered before (generated columns, checks, functional indexes,
  database comments, the session list) moved into it; the generated-columns gate moved from 5.7.0 to 5.7.6,
  the release that brought them. MariaDB uses the same struct with its own releases (untested below 11). A
  version string without a patch number (Aurora's `8.0.mysql_aurora.3.05.2`) is judged as the newest of its
  release (`session::capability_version`), so such a server keeps what Kerno did before K22.
- **Oldest version claimed: MySQL 5.1 (5.1.73 tested).** 5.0 lacks `information_schema.PROCESSLIST` (5.1.7),
  `EVENTS` (5.1.6) and `SHOW CREATE TRIGGER` (5.1.21), which the navigator and the session check rely on.
  Tested servers: `mysql:5.7` (5.7.44, `sha256:4bc6bc96…`), `mysql:5.6` (5.6.51, `sha256:20575ece…`),
  `mysql:5.5` (5.5.62, `sha256:12da85ab…`), all Docker's official images, amd64 only, run under emulation on
  Apple Silicon; 5.1 has no official image and no publisher we could vouch for, so `tests/fixtures/mysql51`
  builds one on `debian:bookworm-slim` (pinned by digest) from Oracle's archived generic build
  (`cdn.mysql.com/archives/mysql-5.1/mysql-5.1.73-linux-x86_64-glibc23.tar.gz`), checked against the MD5 on
  Oracle's archive page and a SHA-256 recorded on first download. The legacy services are in the compose
  profile `legacy`: `scripts/test-env.sh up` stays as it was, `up --legacy` adds them, `scripts/check.sh`
  starts them (they are up and seeded in about 10 s under Rosetta; their thirteen tests take about 2 s).
- **TLS on servers older than rustls accepts.** MySQL 5.1 and 5.5 (yaSSL) speak TLS 1.0; 5.7.44's official
  build speaks TLS 1.2 with DHE key exchanges only, which rustls does not implement; 5.6.51's OpenSSL build
  works as 8.x does. `prefer` already went on without TLS when the server offers none; it now also does when
  the handshake fails for these reasons (`connect::old_server_tls`: an incompatible peer, an unknown protocol
  version, a handshake-failure or protocol-version alert, matched on the TLS library's typed error). `prefer`
  never checks the certificate, so the plain connection is no weaker than the one it already accepted; the TLS
  of modern servers is unchanged (no lower version, no other cipher is enabled). `require` and `verify-*`
  refuse with "This server only offers an old TLS that Kerno does not accept." and the next step (prefer or
  disable on a trusted network, an SSH tunnel, a server update).
- **Pre-4.1 password hashes refused.** One captured login is enough to find such a password, and the server
  itself refuses them from 5.6.5; the client library refuses them unless told otherwise, and Kerno does not
  tell it otherwise. The error says it in words ("The account … has an old password hash that Kerno does not
  accept.") with the administrator's fix (`old_passwords = 0`, then `SET PASSWORD`).
- **Read-only before 5.6.5.** `Dialect::read_only_session_sql` returns an `Option`: `None` on a server without
  read-only transactions. The connection still opens (refusing it would forbid the safest way to look at an
  old production server); Kerno's own refusal of writes stays, and the app shows a warning on connect that the
  server would accept what Kerno does not recognise as a write, suggesting an account that may only read.
- **What an old server lacks is said, not failed.** `Dialect::explain_unavailable` gives the sentence ("A query
  plan (EXPLAIN FORMAT=JSON) needs MySQL 5.6.5 or later; this server is MySQL 5.5.62."), checked by the query
  tab before anything runs; renames the server cannot do are refused with the release they need; lock waits on
  5.1 are "not supported"; lists read only the columns the release has. A failed apply whose rollback the
  server could not complete (a MyISAM table: warning 1196) says that the statements before it stayed applied.
  The test-connection line and the status say "MySQL 5.1.73" (`ServerInfo::named`).
- **A value the server would change is not applied.** MySQL before 5.7 (and any server whose `sql_mode` is not
  strict) stores a value too long, out of range, or with a character its column cannot hold, changed, with a
  warning only (1264, 1265, 1292, 1366): the statement "changed one row" and an apply would have reported
  success while the row held something else. `run_each` treats these warnings as the statement's failure, so
  the apply rolls back and says what the server would have stored; a strict server answers with an error as
  before, and PostgreSQL's notices (five-character SQLSTATEs) never match.
- **Not done** (D-094's limits, in `docs/ROADMAP.md`): routine arguments on 5.1 (`mysql.proc.param_list`,
  readable only with SELECT on `mysql`), a plan tree from the classic `EXPLAIN` table before 5.6.5, a column
  renamed alone before 8.0.3 (needs the column's definition in `TableChange::RenameColumn`), and the tools:
  `mysqldump` 8.4 dumps 5.5 to 5.7 as it is but finds no columns in a 5.1 table, so 5.1 needs a 5.x client
  chosen as the local client.

## D-095 — The AI assistant's endpoints: saved, detected, imported; the system's trust; reasoning left out (K23; 2026-11-20)

- **Settings: no schema bump.** The settings stay one JSON value read with `serde(default)` (unknown keys
  ignored). `AiSettings` keeps `enabled`, `endpoint`, `model`, `confirmed` as they were and gains `endpoints`
  (name, base, model, the models with the labels a tool gave them), written only when not empty. `endpoint` and
  `model` are the active endpoint's, kept equal to its entry by the only functions that change them
  (`activate`, `set_model`, `save_endpoint`, `remove_endpoint`), so every request, `ai::gate` and the panel read
  what they read before. An endpoint is its base address: one per base, its key the same secret-store entry as
  before (`ai/<base>`), its confirmation the same `confirmed` entry. `Settings::sanitized` calls
  `AiSettings::adopt_legacy`: an address not in the list (the settings of before K23, or of an older Kerno since)
  becomes a saved endpoint under the base `ai::endpoint` gives it (byte for byte what the client used, never the
  new normaliser's `/v1`, so its key and confirmation are found again), named after its local server
  ("Ollama on this computer") or its host; an older Kerno's model wins for its endpoint. Removing the active
  endpoint moves the two fields to the next one or clears them, so nothing brings it back. **An older Kerno** reads `endpoint`, `model` and
  `confirmed` and works with the active endpoint; it ignores `endpoints`, and drops the list the next time it
  saves its settings; the active endpoint survives in the two fields and comes back as a saved endpoint.
- **Trust: the system's roots instead of `webpki-roots`.** ureq 3.5's `RootCerts::Specific` takes full
  certificates and `webpki-roots` holds trust anchors, so the two cannot be merged. `https://` requests use the
  certificates `rustls-native-certs` loads (macOS keychains and trust settings, the Linux CA bundle), read once
  per run at the first `https://` request; `RootCerts::WebPki` only when the system gives none. The macOS
  system roots are a superset of the public authorities, and an internal authority the computer was told to
  trust is trusted: never less verification than the system's, no "accept invalid certificates". No new crate
  (`rustls-native-certs` is the drivers'), no `platform-verifier` (it would add `rustls-platform-verifier`).
  `cargo deny check` clean.
- **A refused certificate names its issuer.** On `UnknownIssuer` (ureq gives the rustls error inside an I/O
  error), `ai/tls.rs` makes one more TLS handshake to the same host and port, after the same gate, with a
  verifier that notes the server certificate's issuer (`x509-cert`, already in the tree through
  `tokio-postgres-rustls`) and refuses it: the handshake fails, nothing but the TLS greeting is sent, no key,
  5 s at most. It is the one connection besides `ai::send`. The issuer's name comes from a certificate nobody
  verified, so the message shows it as what the server claims and never as a reason to trust it (security
  review of the commit): "{host} presented a certificate this computer does not trust. It names “{issuer}” as
  its issuer, a name Kerno could not verify: whoever answers at this address chose it. If {host} belongs to
  your organisation and has an authority of its own, get that authority's certificate from its administrator,
  not from this server, and add it to the system's trust store… If you did not expect this, the connection may
  be intercepted: send nothing." Not done: the certificate's fingerprint for a check out of band, and reading
  the issuer on the very connection that failed (the second handshake resolves the host again).
- **omp's YAML: `serde-saphyr` 1.3** (MIT OR Apache-2.0, maintained, `#![forbid(unsafe_code)]`), already in
  `Cargo.lock` with the same default features through gpui-component's i18n macro; now also linked into the app.
  No `unsafe-libyaml`, and not `serde_yaml` (deprecated) or a hand parser (the file is the company kit's: flow
  sequences, quotes, comments). It parses into `serde_json::Value`, so omp's YAML and pi's JSON share one reader.
  The format, from both tools' docs: `providers.<id>.{name, baseUrl, apiKey, api, models[].{id, name, api}}`;
  only `api: openai-completions` is taken (a model with another `api` too is left out), anything else is a note
  with its reason; unknown keys are ignored; a file that cannot be parsed is a note, not a stop. omp reads
  `models.yml`, then `models.yaml`. Keys: `!command` is never run (imported without a key, said); `$NAME` and
  `${NAME}` (pi, `$$` a literal `$`) and an exact variable name (omp, and older pi) are read from the
  environment at import; a value shaped like a variable name whose variable is unset is said, not taken as the
  key (omp would send the name itself). `OPENAI_BASE_URL` / `OPENAI_API_KEY` are one more candidate (an
  `OPENAI_API_KEY` alone means `https://api.openai.com/v1`). A GUI app started from the Finder does not see the
  shell's variables: said in GUIDE by naming the variables, not worked around.
- **Where Import and Detect look** is a global, `ai_settings_view::AiSources`, that `main` sets to `HOME`, the process's
  environment and the default ports; without it (every UI test) it is no home, an empty environment and no
  port, so a test that forgets it reads no file of the developer and asks no local server. The core functions
  take the home, the environment and the ports as parameters.
- **Detect** asks `GET http://127.0.0.1:<port>/v1/models` on Ollama 11434, LM Studio 1234, llama.cpp 8080, vLLM
  8000, LiteLLM 4000, Jan 1337 (each tool's default), in parallel (scoped threads), 1.5 s each, through
  `ai::send` with built loopback addresses only: loopback by construction, never at start, never without the
  click. A port that answers with a model list, or 401/403 (a LiteLLM proxy that wants its key: "needs a key"),
  is listed; a refused port, a 404 or a body that is not a model list (another program on 8080) is not.
- **The switch covers everything that connects.** Detect and Test are refused while the assistant is off (the
  page's "Off, no request is ever made" stays true); Import and Add by hand work while off: they read files and
  what is typed.
- **Test is `GET /models` only**, timed: no tiny chat completion, since a reasoning model takes long to answer
  even "hi", and a chat body would have to appear in "What was sent". Its result fills the endpoint's model list.
  Its failures and every request's say the plain words first, then ureq's message: host not found ("Is this
  computer on the network that serves it, or on its VPN?"), refused on port N, no answer within the timeout
  (named), the certificate, 401/403 ("check the API key saved for it"), 404 ("check the address (most servers end
  in /v1). If only the model list is missing, type the model's name.").
- **Where an endpoint is** (`endpoints::reach`) decides only the warning's words, both cases asking first: "on
  your network" for 10/8, 172.16/12, 192.168/16, 100.64/10 (VPNs such as Tailscale), 169.254/16, fc00::/7,
  fe80::/10, a single-label name, a name under `home.arpa`, or a name with a label `lan`, `local`, `internal`,
  `intranet` or `localdomain` anywhere (a company proxy is often `host.lan.company.tld`); "on the internet"
  otherwise. No DNS lookup to decide.
- **Reasoning is dropped, not folded.** A separate `reasoning_content` / `reasoning` field was never read and
  still is not; `ai::answer_text` takes `<think>…</think>` out of the content, the text up to a lone `</think>`
  (a template that wrote the opening tag: Qwen3, DeepSeek-R1), and what follows a `<think>` never closed (cut
  short); the panel, Copy and Insert get the answer only, and SQL inside the reasoning can never be inserted. An
  answer that is only reasoning says "the model gave its reasoning but no answer (it may have run out of tokens)".
  `ponytail:` no "show the reasoning" fold; add one if a user asks to read it.
- **Timeouts**: a chat request 5 minutes (`CHAT_TIMEOUT`, was 60 s: the answer is not streamed, and a reasoning
  model on a LAN server thinks for minutes before its first token); List models and Test 15 s; Detect 1.5 s a
  port. Stop still closes the connection at once (K15's `Stopper`), whatever the timeout.
- **UI.** Settings → AI in four parts: what it is for (`ai_settings_view::PURPOSE`) and the switch; the endpoints (Use or
  Active, name · model, address · where, Test, Remove, the question before another host per row), the key of
  the active one, Detect / Import / Add by hand and which files and ports they read; the model (typed, or picked
  from the endpoint's list filtered by what is typed, by label or id, remembered per endpoint); What was sent.
  The panel opens with an "endpoint · model" picker (the kit's dropdown menu: endpoints, then the active one's
  models), disabled while a request is on its way; the panel reads the new endpoint's key flag when the active
  endpoint changes. The off notice of the "AI: …" commands says what turning it on gives (the panel never opens
  while off). The keymap footer of Settings is K20's and on every page: left alone.

## D-096 — A release builds on every core (the owner, 2026-11-20)

`scripts/release.sh` sets `CARGO_BUILD_JOBS` and `KERNO_JOBS` to the number of cores when they are not set, so
the three release compilations (macOS, Linux arm64, Linux x86_64) no longer run on 3 jobs: the 0.2.0 release
took 40 minutes and the owner asked for it ("lève la limite pour les releases"). Everything else keeps the cap
of `.cargo/config.toml` (`jobs = 3`) and `nice -n 10`: tests, `scripts/check.sh`, the test bundles
(`scripts/bundle-macos.sh` and `scripts/bundle-linux.sh` run by themselves), agents. The Mac is slow while a
release builds; nothing else heavy runs beside it. `CLAUDE.md` §1 still reads "jobs = 3; keep it": the
exception is the owner's to write there.

## D-097 — A new version opens a dialog at launch, once per run, until updated or skipped (K24; the owner, 2026-11-20)

The owner opened his 0.1.0 after 0.2.0 was published and saw the update only as a small text at the end of the
status bar: "next times, when there is an update we should show a popup, because this is not visible enough;
we should do as DBeaver does: a window that opens at every launch unless one clicks to skip the version."

- **When it shows.** A timed check (3 s after the window opens, then every 6 hours: D-045, unchanged) that finds
  a strictly newer version opens the dialog, unless the dialog was already shown in this run (for any version),
  or that version is the skipped one, or the status bar item is no longer about it (a download or an install
  under way). A later check of the same run, of the same version or a newer one, only updates the status bar
  item (changed by D-123: a newer one is offered too). Help ▸ Check for Updates… keeps its notification and opens no dialog: it was asked for, and its answer
  points at the item. Nothing changes when the check is off (Settings ▸ Updates, `KERNO_NO_UPDATE_CHECK`, a
  bench run, a test build), offline, or when the version is not strictly newer.
- **What it says.** "Kerno X.Y.Z is available", "You have A.B.C.", and what Update does on this copy
  (`workspace::updates::what_update_does`): for an installed `Kerno.app` or tarball prefix, that it downloads
  the release from GitHub, checks it against the release's SHA-256 checksums, replaces that bundle or those
  files and starts Kerno again, asking first if a tab holds an open transaction or pending changes; for any
  other copy (`Install::Page`), that it cannot replace itself and Update opens the release page in the browser.
- **The buttons.** Update (primary): closes the dialog and runs the status bar item's own path
  (`update_action(TabAction::Update)`), checksum, progress, errors and the quit question unchanged. Later: closes,
  stores nothing; the next run asks again. Skip this version: stores the version in the settings
  (`Settings::skipped_update`, the setting "Skip this version" of the item's menu already used: no migration);
  no later run asks about it, a newer version asks again. What's new: opens the release page in the browser and
  leaves the dialog open. Escape, the close button and a click beside the dialog are Later.
- **The item stays.** Reverses D-045's skip: a skipped version keeps its status bar item (before, the item went
  away and the timed checks kept quiet about it), so it can still be installed; its tooltip says it was skipped.
  Settings ▸ Updates shows "Kerno X.Y.Z was skipped" with "Ask again", which clears the skip.
- **Keys.** The check returns a few seconds after the window opens, when the user may be typing. The dialog
  opens at once (waiting for a pause in the typing would leave it hidden behind a timer for nothing it protects)
  and no key typed into it skips, installs or opens anything: Enter answers nothing (`on_ok` returns false); the
  keyboard goes to the dialog itself, not to a button, so Space clicks nothing and letters go nowhere; Escape is
  Later and gives the keyboard back to the editor. Tab reaches the harmless answers first (`tab_index`):
  the dialog's close button, Later, What's new, Skip, and Update last, so an indented line typed into it (Tab, a
  word, Space) closes it as Later, and installing from the keyboard takes five Tabs and Space. In the kit's own
  order (the order drawn) Tab then Space opened the release page and a third Tab reached Skip. The first version
  of this made Later the only tab stop; the review changed it: every answer must be reachable without a pointer
  (`CLAUDE.md` §3, keyboard first). A key typed as the dialog arrives is lost, never acted on.
- **Other dialogs.** It never opens over another dialog, confirmation, alert or the palette: the version waits
  in `Workspace::pending_update_offer`, and the first frame with none open (`keep_focus`) offers it again.
- **No new request.** The release notes are not fetched: "What's new" is a link the browser opens. The check is
  still the one `HEAD` request of D-045.
- **Stored**: only the skipped version, in the settings store as before. Whether the dialog was shown this run
  is `Updates::offered`, in memory.
- DBeaver's `VersionUpdateDialog` (Upgrade, More info, Close, a "don't show again for this version" checkbox) is
  the behaviour reference; no code was ported: the dialog is the kit's, three buttons and a link.

## D-098 — Settings: a side list of sections, panels of rows, option cards (K25; 2026-11-20)

The owner asked for a Settings that reads as designed, with "small card buttons" instead of lists of radio
buttons. Choices:

- **A side list instead of ten tabs.** Ten text tabs filled the 720 px dialog's width already, had no room for
  an eleventh, and the kit's dialog narrows itself to a small window, where a tab row overflows. A list at the
  left (184 px, a glyph and the name each) holds any number of sections, reads top to bottom, and is what the
  operating systems' own settings do. The dialog widened to 860 px so the page keeps about 620 px. The list
  comes after the page in the keyboard's order (`flex_row_reverse`): Tab from the search reaches the setting
  shown or found, which K13 promised. No bar marks the chosen item (`CLAUDE.md` §3, item 1): the accent's wash,
  a medium weight and the glyph in the accent.
- **Option cards are Kerno's, on Base's radio.** The kit's styled `Radio` draws its own circle beside its label
  and cannot hold a preview above it; its group has no arrow keys. `OptionCards` builds on `gpui_base::Radio`
  and `RadioGroup` (role, checked state, Space and Enter, the element ids `<group>/<index>` the earlier tests
  click) and adds a roving Tab stop and the arrows. Its frame keeps one width (2 px) whatever its state: only
  colours change, so nothing shifts. Chosen: `primary` frame on the `accent` wash with a check in the mark;
  hovered or focused: `input` frame on `list_hover`. Every pair is in the theme's contrast tests.
- **Previews are drawn, not pictures.** A miniature window, a grid, a tree: divs in the theme's colours, so
  they follow the theme and the brand without a file. The theme previews must show the light theme while the
  dark one is on: `theme::preview` reads both modes from the theme file itself, tested against it.
- **Switches for on/off rows.** A row's name at the left and its control at the right needs a control that
  stands alone; the kit's `Switch` keeps the row's id (the tests click it as they clicked the checkbox). Its
  default track (the kit's `secondary_active`) was 1.35:1 on white: `switch.background` is now a token,
  `#7A828E` light (3.96:1 on white, 3.45:1 on the muted surface) and `#646D78` dark.
- **Motion through the kit's own helpers**: `gpui_base::transition` for a card's colours, GPUI's
  `with_animation` for the check and the page, both 120 ms (`motion_tokens().duration_fast`) and both read
  `App::reduce_motion`, which the kit sets from the system at start. Only colour and opacity move; a page
  fades in from 40 %, so a frame where the clock has not moved (the tests) still shows it.
- **A height that follows the window**: up to 560 px, never more than the window less 140 px for the dialog's
  title and margins; every page has the same size, the page scrolls with the kit's scrollbar.
- Left as they were: the chips of the tab width and the formatter (a segmented choice whose effect the sample
  shows), the Shortcuts and Local clients views inside their pages, the AI page's logic. Short pages (Updates,
  Confirmations) end above white space beside a full side list; nothing was invented to fill them.

## D-099 — A backup or a restore opens simple; the wizard is "Advanced settings…" (K26; the owner, 2026-11-20)

The owner found the backup wizard had too many things: a simple mode by default, the present wizard as
"Advanced settings". Choices:

- **One dialog, two views over one state.** `BackupDialog::view` (`Simple` / `Advanced`); the simple view
  (`backup_dialog/simple.rs`) only sets fields the wizard has (the folder, the file name pattern, the format)
  and runs through the same `command`, `output_path`, `start`, `confirm_restore` and progress page. What it
  shows and runs is what the wizard would with the same choices: no second copy of the logic.
- **The defaults are the wizard's, unchanged** (`BackupOptions::new`, `RestoreOptions::new`). PostgreSQL: the
  custom archive (DBeaver's default; compressed; pg_restore restores all of it or only some tables), with the
  plain SQL script as the one alternative; Directory and Tar stay in the wizard. MySQL and MariaDB: a SQL
  script only, so no format choice, with the options already on (single transaction, procedures and functions,
  triggers; binary columns in hexadecimal, extended inserts); events stay off, as they always were. The view
  describes the options from the options themselves, so it never says something is done that is not. A
  restore: PostgreSQL in one transaction, nothing dropped first; MySQL and MariaDB statement by statement.
- **The file**: one path, the folder joined to the pattern (`${database}-${timestamp}`) and the format's
  extension, the same name in both views. "Choose…" is the native save panel: its folder becomes the folder
  and its name the pattern; a name ending in `.sql` or `.dump` chooses that format, the extension left to the
  format (another format later does not write `name.dump.sql`). The folder of the last backup that succeeded
  is kept (`Settings::backup_folder`) and proposed by both views next time, else the home folder as before.
- **What opens where.** A database's Back up… and Restore… (the tree, Tools ▸ on a database or on the
  connection, the main toolbar, the palette, the menu bar) open simple. Whatever carries explicit settings opens
  the wizard: Tools ▸ Back up… on a table or a schema, Create new task…, a saved task's Run and Edit; the
  global backup and Execute script have no simple view. The switch happens inside the dialog's state, one way
  (`only_tables` / `only_schemas` with objects, `set_purpose` other than a run, `apply`), so no caller changed
  and a later caller with settings cannot land in the simple view. The main toolbar's and the menu bar's Tools ▸
  now take the active tab's database without its schema: a tab's search-path schema is not a choice of what to
  back up (before, a tab on `public` backed up `public` alone).
- **The way back from the wizard** ("Simple view", offered for the backup or restore of a run only): at once
  when nothing the simple view hides differs from its defaults; otherwise a dialog names what differs (the
  objects ticked, a format it does not offer, the content, the dump tool's options, compression, encoding or
  jobs, the restore options, the client commands allowed, the extra arguments, another user) and offers "Reset
  and go back" or "Keep the advanced settings". One function lists the differences; the reset puts each back.
  The folder, the file name, an offered format, the file to restore and the client stay.
- **Nothing weaker.** The same `open` refuses a read-only connection and a route the tools cannot take; a
  restore goes through `confirm_restore` (its command shown, twice on production); the simple restore says what
  it does to the database before anything runs; a file's client commands are refused in the simple view, the
  opt-in left to the wizard's Client commands step; the client's warning and "Local client…" are in the simple
  view. Enter (the dialog's Confirm) starts a simple backup that can run, never a restore nor the wizard's
  Start. The page's height follows the window (the window less 230 px, up to 520 px) in both views: at 600 px
  the wizard's footer had been cut.
- A file that exists is replaced after one question, not two: on macOS the save panel asks, so a file chosen
  there is written without Kerno's own "Replace …" (`agreed_replace`; the review's change, the first version
  asked twice). A path typed or kept from the default name still gets Kerno's question, and so does every file
  on Linux, where the panel is the desktop's portal and may not ask.

## D-100 — PostgreSQL extensions: a manager per database, the tree lists installed ones only (K27; 2026-11-20)

The owner did not like the extensions under each database: about fifty "not installed" rows mixed with the
installed ones, nothing on what an extension is for, no choice of schema or version, no update, nothing on what
an extension requires. He approved a manager per database: a page with a search, each extension's description,
filters Installed / Available / To update, and Install, Update, Drop with the SQL shown first. Choices:

- **A tab, not a dialog.** The list is long and the user reads it while working (as the administration tab):
  a tab of the central area, one per connection and database (opening it again shows the one there), not
  restored after a restart (as the Tasks view: it holds nothing of the user's and reads the server when shown).
  It reads on a session of its own in its database, closed once read; Cmd+. and the tab closing stop the read on
  the server (K15); a statement it runs can be cancelled the same way (K2).
- **The tree keeps the installed extensions** (name and version, the count on the folder once it is opened: the
  folder stays lazy, so a database's first level reads nothing more than before). The folder's double click and
  Enter open the manager (its chevron and the arrows still open it in the tree); its menu, an installed
  extension's menu, Tools ▸ Extensions… on a PostgreSQL database (beside Foreign data wrappers…) and the palette's
  "Manage Extensions…" (which replaces "Install Selected Extension…" and keeps its id, `install_extension`, so that a keymap override naming it still binds) lead there.
- **What is shown is read from the catalog, never guessed or fetched.** One query joins
  `pg_available_extensions` with the row of `pg_available_extension_versions` for the installed version, else
  the default one (`superuser`, `trusted`, `relocatable`, `schema`, `requires`), every version the server has,
  and, for installed extensions only, the targets of `pg_extension_update_paths` from the installed version (the
  function reads script files on the server: not for fifty available ones). "Update available" means the
  installed version differs from the default one and the server has a path to it. `trusted` exists from
  PostgreSQL 13; before it the query reads `false` and `superuser` alone says who may install, which was the
  rule then (the details say so). Installed extensions read their relocatability from `pg_extension`. The
  descriptions are the control files' comments.
- **Statements**: `CREATE EXTENSION name [SCHEMA s] [VERSION 'v'] [CASCADE]` (no `IF NOT EXISTS` any more: the
  manager knows it is not installed, and the old clause hid a chosen schema or version behind a notice),
  `ALTER EXTENSION name UPDATE [TO 'v']`, `ALTER EXTENSION name SET SCHEMA s`, `DROP EXTENSION name [CASCADE]`.
  Versions are string literals, names quoted identifiers. `SCHEMA` and `VERSION` are written only when the user
  picked something other than what the server would choose (its current schema, the default version); an
  extension whose control file fixes a schema has no schema picker and no `SCHEMA`. `CASCADE` is added when a
  requirement is not installed, followed through the requirements' own (what the server installs), and the
  confirmation names them before running, in the same schema unless their control file fixes another.
- **The usual confirmation and rules**: `sql_confirm` with the connection's environment (a production
  connection asks twice); a drop lists what it reaches with K14's reader (moved to
  `navigator::view::read_dependents`, shared with the tree); a read-only connection disables every action and
  says why in a line under the toolbar and on the buttons. After a statement the list is read again and the
  tree's "Extensions" folder of that database is refreshed when it is loaded.
- **Refusals in plain words first** (K9's message after): SQLSTATE 42501 on an install is "Only a superuser can
  install …: it is not a trusted extension" when the catalog says so, else "This user may not install …: that
  takes the right to create objects in the database …"; on other statements "only its owner or a superuser
  can"; 58P01 or the server's "no installation script" / "no update path" is "The server has no files for this
  version …: install the extension's package for that version on the server's machine first".
- **Behaviour reference**: DBeaver's `PostgreCreateExtensionDialog` (a schema picker defaulting to the server's
  schema, the list with versions and descriptions) and `PostgreDatabase`'s read of `pg_available_extensions`
  were read for behaviour; no logic was ported (the catalog reads are written from the PostgreSQL docs), so
  `THIRD_PARTY_NOTICES.md` is unchanged.
- **Narrow groups** (K19): the toolbar wraps; under 640 px of the tab's width the details go under the list
  instead of beside it (the width is measured at each frame).
- Not done: extensions installed in the database whose control file has since been removed from the server are
  not listed (the read starts from `pg_available_extensions`, as before); an install's own requirements'
  "who may install" is not checked before running (the server's refusal says it).

## D-101 — Four defects of daily use: window place, dark selection, notifications, New SQL editor (K28; 2026-11-21)

- **The window's place is a setting** (`"window"` in the settings table, a `WindowPlacement`): the frame in
  logical pixels as the platform reports it, the display's UUID (stable across replugs, unlike its id), and
  Windowed / Maximized / Fullscreen. It is written 400 ms after the window stops moving or resizing (GPUI's bounds
  observer, the tabs' delay) off the UI thread, and again in the quit flush. At start it is used only when its
  display is connected and the window's top (40 px across, its title bar) is on it; otherwise the centred default
  as before. macOS reports a zoomed window as Windowed with its frame, so "maximised" comes back as that frame
  there; full screen comes back as full screen. Only the main window: the start-failure window keeps its own.
- **Dark selection as painted.** The kit paints `table.active.background` and `list.active.background` at most
  20 % opaque whatever the file says, so the dark file's opaque `#323B20` and `#2A311E` came out grey (1.02:1).
  They are now Lime written with its opacity, `#C8F03C2A` (16.5 %): painted over a row it is `#323B20`, the colour
  the earlier choice meant (1.53:1 against a row, 1.48 against a stripe), and the same tint for list items and the
  sidebar's tree. On a selected cell of a hovered row (the usual state right after a click) the muted text of NULL
  fell to 4.11:1, so dark `muted.foreground` goes one step lighter, `#9AA4B0` → `#A3ADB9` (4.57:1 there, 7.9:1 on
  the background). The other way, a fainter tint (`0x21`) with the old muted text, gave 1.37:1: too close to the
  complaint. The test measures what is painted, as the light ones already did.
- **A range takes the cell's tint**, not `selection.background`: that token is also the selected text of the
  editor and the inputs, where a brighter tint would lower the comment colour's contrast (already 4.15:1). The
  text selection is unchanged; the light range moves from `#D8F477` at 30 % to the Lime wash, the same look.
  The cell (or row, or column) the table already tints as its own selection is not tinted a second time: a
  doubled tint would bring muted text under 4.5:1 on the range's anchor.
- **Notifications at the bottom right**, as DBeaver's, 68 px above the window's bottom: the status bar (24 px), a
  tab's one-line footer (fetch buttons, the data pager) and a gap. They cover grid rows for their time on screen,
  never a toolbar. A footer wrapped on two lines in a narrow group can still be partly covered.
- **New SQL editor connects first** on whatever path it is called (⌘T, toolbar, menu, palette), through the
  sidebar's existing `pending_editor`: one place, so failures, cancelled prompts and the environment's rules
  behave as the connection's own "New SQL editor" did. A remembered connection that was deleted since gives the
  unbound tab, as nothing selected does.
- Not done: the light theme's `list.active.background` (`#F1F8D6`, opaque) is painted at 20 % too and a selected
  tree or list item hardly shows in light (pinned by the brand test as written); the record view's current column
  and the dark text selection keep `selection.background` at 30 % (faint, unchanged).

## D-102 — SQLite, the third engine family: a connection is a file (K29; 2026-11-21)

ROADMAP's SQLite item, so that someone can open a SQLite file and work in it every day. Choices taken with the
coordinator before the work, then the ones made on the way:

- **No new dependency.** `rusqlite` 0.42 with the bundled SQLite, already kerno-core's for the app's store, in a
  new crate `crates/kerno-sqlite` shaped like `kerno-mysql` (`connect`, `dialect`, `introspect`, `plan`,
  `session`, `types`). One feature is added to it, `column_decltype` (no crate: the declared type of each result
  column). The SQLite source is public domain; the logo is Simple Icons' (CC0), in `THIRD_PARTY_NOTICES.md`.
- **One owner thread per session.** rusqlite is blocking and its connection is not `Sync`: each session owns its
  connection on a thread of its own (`kerno-sqlite`), and every call is a job sent to it, never run on a Tokio
  worker or the UI thread. A statement's sink moves to that thread while it runs and comes back after; rows are
  written there and the thread waits in `ExecSink::end_row` (through the runtime's handle) when the consumer has
  asked for no more, so nothing is read ahead of demand, as the sink's contract asks. A paused result keeps its
  thread, not a pool's. `ExecSink::stop_signal` (new, kerno-core) lets `execute` notice a consumer that left
  while the thread holds the sink: the statement is then interrupted.
- **Cancel is SQLite's interrupt** (`InterruptHandle::interrupt`), from any thread; a counter as MySQL's makes a
  cancel that arrives while a statement waits for the thread apply to it. A consumer that leaves interrupts too.
- **A connection is a file.** `Engine::Sqlite` (`"sqlite"`, label "SQLite", `Engine::is_file`),
  `ConnectionConfig::file` and `ConnectParams::file` (`serde(default, skip_serializing_if = "Option::is_none")`:
  connections saved before load and write exactly as before; an export carries the path). `validate` asks for
  the file and refuses an SSH tunnel, a password command, bootstrap statements and driver options rather than
  ignoring them (an imported file could carry them). Nothing reads or stores a secret for a file: the password
  resolution, the connect, the dialog's secrets, duplicate and the save skip the store. Deleting a connection,
  or importing one over a server connection of the same id, still removes what the store holds under that id
  (a connection switched from a server to a file may have left a password there).
- **Unfilled parameters are refused.** SQLite binds a parameter nobody filled in as NULL without a word; the
  query tab fills `:name` and `?` before sending, so a parameter left in a statement (`$id`, `@id`) is refused
  in words that say how to write it.
- **Row counts are exact and cost a `count(*)`** per table when `main` is opened and per data-tab refresh:
  quick on files of ordinary size, slow on tables of tens of millions of rows (Stop interrupts it). A cap or
  `sqlite_stat1` when it exists is the way up if it shows.
- **The file is opened as it is**: never created (`READ_WRITE` or `READ_ONLY`, without `CREATE` or `URI`), so a
  mistyped path leaves no empty database behind; a first read checks it is a database; a file the user may not
  write is refused for writing (SQLite would open it read-only silently) unless the connection is read-only.
  Missing, not a database, locked, read-only: each has words of its own (`error::explain`'s file branch,
  `FailureKind::{FileMissing, NotADatabase, FileLocked, FileReadOnly}`), SQLite's message below. "New file…"
  makes an empty file (an empty file is an empty database to SQLite) with `create_new`: a path that exists is
  opened as it is and never emptied, whatever the save panel's "Replace?" said. `journal_mode` is never set.
- **Read-only** opens the file read-only at the SQLite level, and Kerno's own refusal of writes stays.
- **No schemas, one database.** `has_schemas` is false and `databases()` lists `main`, as a MySQL database: SQL
  writes `"main"."t"`, which SQLite reads as the file's own tables. Attached databases and `temp` are not shown.
  The tree under the connection: `main`, then Tables, Views and Triggers; no Routines or Events folder
  (`Dialect::has_routines`, false for SQLite; the tree drops those folders). Indexes are under each table, not
  in a folder of their own (SchemaObjects has none). Row counts in the tree are exact (`count(*)`: SQLite keeps
  no estimate unless ANALYZE ran); a view has none.
- **Types per cell.** A result column's kind comes from its declared type by SQLite's affinity rules, with
  BOOLEAN, DATE, DATETIME/TIMESTAMP, TIME and JSON picked out; that rendering is kept only when the first value
  is stored the way it expects (a date as text, a boolean as an integer, JSON as text), else the column is what
  that value holds (a date kept as a Unix time is an integer, and J6's timestamp hint shows). A column without a
  type follows its first value. Each cell is pushed in its storage class's text: integers and text as they are,
  a REAL in Rust's shortest round-trip form with `.0` when whole (SQLite's `%.15g` would not round-trip and an
  edit would miss its row), a blob as bytes in a binary column and as its `X'…'` literal elsewhere. The model
  has one kind per column: a column whose rows mix storage classes shows them by the first row's kind (a
  `BLOB` column holding text shows that text's hex). Recorded as a limit.
- **SQL that differs**: `BEGIN` (`Dialect::begin_sql`, new; `START TRANSACTION` by default, PostgreSQL `BEGIN`)
  wherever Kerno opened a transaction with `START TRANSACTION` (pending edits, CSV import, transfer, the table
  form, manual-commit tabs); `Dialect::transactional_ddl` (new; PostgreSQL and SQLite true) replaces the import's
  and the table form's checks of the engine's name. `DEFAULT` is no value in SQLite's `VALUES` or `SET`: a cell
  set to its default writes the column's declared default (`NULL` without one, which an `INTEGER PRIMARY KEY`
  numbers). Truncate is `DELETE FROM`. `EXPLAIN QUERY PLAN` is read into the plan tree (id, parent, detail; the
  query tab now joins the cells of a plan row with tabs, which one-column plans do not notice); EXPLAIN ANALYZE
  is refused before it runs, with its reason. One isolation level, serializable.
- **Structure**: read from `pragma_table_xinfo`, `pragma_index_list`/`index_info`, `pragma_foreign_key_list`
  (a key without referenced columns refers to the other table's primary key), `pragma_table_list` (WITHOUT
  ROWID) and `sqlite_schema` (DDL, triggers). An `INTEGER PRIMARY KEY` of a rowid table is the row id: never
  NULL, "auto increment". Foreign keys are named `<table>_fk<n>` (SQLite's are often unnamed). Check
  constraints are not listed. The form creates tables (`INTEGER PRIMARY KEY AUTOINCREMENT` for the numbered
  column, which must be the only key column; foreign keys to the same database; `CREATE INDEX main.i ON t`) and
  alters what SQLite's ALTER TABLE does: rename the table, rename, add and drop a column, plus create and drop an
  index. Every other change (a column's type, NULL or default, keys, comments, moving a column) is refused in
  words that say SQLite cannot do it in place and that rebuilding the table is still to come.
- **Trigger bodies stay one statement**: `LexRules::SQLITE`, and a `begin_blocks` rule (MySQL's and SQLite's
  `BEGIN … END` bodies) instead of the splitter reading MySQL from its `#` comments.
- **Locks**: in rollback-journal mode a result still being read holds a shared lock on the file, so a write from
  another tab waits five seconds (the busy timeout) and fails with "database is locked"; the error's hint says
  what holds the file in plain words.
- **Hidden for SQLite, each said where it is asked for**: the server fields of the dialog (host, port, user,
  password and its sources, URL fill, database, TLS and SSH tabs, bootstrap, driver options, local client);
  Tools ▸ (no client tools: backup, restore, scripts, maintenance, sessions, locks, tasks, copy to another
  connection; `ClientFamily::of` is now an `Option`, the backup dialog refuses to open and keeps the family it
  opened with); the administration tab and the toolbar's dashboard ("a database file has no server"); create
  database and create schema in the tree. Copying tables to or from SQLite is refused by the type mapping
  (`transfer::map_type`) until it has one of its own. Query results are not editable (no column origins);
  table data is.
- Not done (ROADMAP's SQLite item, "still to come"): backup and restore (`VACUUM INTO`, `.dump`), the engine's tools
  (ANALYZE, VACUUM, integrity check), copying tables to or from SQLite, `kerno file.db` and `sqlite://` URLs,
  attached databases and `temp`, the 12-step table rebuild, keying a keyless table on `rowid`, editing query
  results, loadable extensions, check constraints in the structure.

## D-103 — Schema compare: the diff in core, the script opened in a query tab, never run (K30; 2026-11-21)

Item 1 of `docs/ROADMAP.md` (NAV-57, CM-21, CM-59, TOOL-22). DBeaver Community's simple compare
(`org.jkiss.dbeaver.tools.compare.simple`) was read for the flow (pick objects, a report of what differs); its
migration script is in the paid editions, not looked for. No logic is ported, so `THIRD_PARTY_NOTICES.md` is
unchanged. Choices:

- **What is compared.** Tables by their `TableStructure`: columns (type, nullable, default, comment,
  auto-increment, `ON UPDATE`, invisible, and the order where the engine can move a column), primary key,
  unique, check and exclusion constraints, indexes, foreign keys, the table comment. Views, materialized views,
  functions, procedures, sequences, types and triggers by the DDL the driver prints, whitespace aside. Rows are
  never read. Left out: partitions, foreign tables, aggregates and window functions, MySQL events, a sequence owned
  by a column (it comes with its column), whatever the driver cannot print.
- **Sides.** A source (the model) and a target (what the script changes), each a saved connection with its
  database and schema; on MySQL and MariaDB the database is the schema. The dialog picks them as the copy dialog
  (J13) does: a click connects, the password is asked as usual.
- **Same family only.** `compare::Family::of` (core, `matches!`, no wildcard arm on `Engine`) puts PostgreSQL
  alone and MySQL with MariaDB; another pairing, or an engine without a family, is refused in plain words in the
  dialog before anything is read.
- **Names** compare as the engine compares them: exactly on PostgreSQL; on MySQL and MariaDB columns, indexes,
  constraints and routines without case, tables, views and triggers as written (a Linux server's
  `lower_case_table_names = 0`; a macOS server stores names in lower case anyway). A renamed object is one only
  in the source and one only in the target: the view says the compare cannot tell a rename.
- **Schema names.** Each side's session enters its schema first (`SET search_path`, on engines with schemas, as
  the query tab does), so the server prints that schema's own names unqualified on both sides; what is still
  qualified (a function's header, an index definition, MySQL's view bodies, a foreign key's table) has the source
  schema's name rewritten to the target's, a textual rewrite (a `ponytail:` comment says a name in a string
  literal is rewritten too).
- **How a table differs.** The source's structure becomes a `TableDraft` tied by name to the target's columns,
  indexes and keys, and `table_draft::changes` gives the changes the structure editor would make; the target's
  dialect writes them (`alter_table_sql`, per change when it refuses the whole). Constraints and indexes a draft
  cannot hold are compared by name and definition: a changed one is dropped and added again
  (`Dialect::add_constraint_sql` / `drop_constraint_sql`, provided with standard SQL, and the index's own
  definition). A move the engine cannot make (PostgreSQL) is no difference: there the column order is not
  compared, and an added column goes last.
- **The script** brings the target to the source in an order that works: types and sequences, constraint
  drops, new tables (their foreign keys left out), table changes, constraint and index adds, foreign keys,
  routines, views, triggers, then drops of what only the target has (triggers, views, routines, keys between
  dropped tables, tables, types). A changed view or routine goes through `replace_source_sql`; a changed trigger
  is dropped and created; a changed type or sequence is a comment with the reason and the source's definition.
  Whatever the dialect refuses is a comment that says why, never left out silently. Each block starts with a
  comment naming its object.
- **Comments cannot be escaped.** Names, connection names and server texts reach the script's comments (a
  block's heading, a reason, a definition written as a comment): one function, `compare::commented`, writes
  every `--` line of the script and the tab's heading, splitting on every line break (`\r\n`, `\n`, a lone `\r`,
  U+0085, U+2028, U+2029), so a name holding a line break never ends its comment and leaves SQL to run (found by
  the security review of the first version, which used `str::lines` and wrote headings by hand).
- **Drops are opt-in.** Tables, other objects and columns only the target has are listed; their drops are
  comments until "Also drop what only the target has" is ticked. Indexes, keys and constraints only the target
  has are dropped in any case: they hold no data, and the table would not match without it.
- **Nothing runs from the compare.** "Open script" opens the script in a new query tab bound to the target
  (its connection, database and schema), headed by which side it brings to which; it is run there, under the
  connection's rules (confirmations, `read_only`, production's second confirmation). A read-only target says so
  in the tab and the script still opens.
- **The view** is a tab (one per pair of sides, not restored after a restart): both sides and Swap, Refresh,
  Open script; filters All differences / Only in source / Only in target / Different / Same with counts, Same
  hidden at first; a search over names; per-object checkboxes with All / None over what is shown; marks
  `+ − ≠ =` with words; the differences in plain words and both definitions side by side in read-only editors
  (a table's as its dialect writes it from its structure, so the same writer is on both sides). No line-level
  diff highlight: the kit has none.
- **Loading** runs both sides at once, each on a session of its own, eight structures or DDLs at a time (the
  diagram's loop, now `erd::buffered`, shared); per-side progress, Cancel (Cmd+. too) stops both on the server;
  the compare itself runs on the blocking pool.
- **Ways in**: Server ▸ Tools ▸ Compare Schemas… and the palette (the active tab's place as the source), the
  Tools ▸ "Compare schemas…" of a schema and a database in the tree, and their "Compare with…" (both make it the
  source).
- **Not in this version** (ROADMAP item 1): another engine pairing, a SQL file against a live schema, whole
  servers, privileges and owners, saving a comparison, data compare (item 2). Also known: a column whose type
  changes under a view that reads it is refused by PostgreSQL (the view must go first, by hand); enum labels
  added to a type are not written as `ALTER TYPE … ADD VALUE`.

## D-104 — A schema as a document: DBML, Markdown, SQL, Mermaid, HTML; the PDF in K32 (K31; 2026-11-21)

The owner's request of 2026-11-21: export the schema of a database, everything or the tables picked, to PDF,
DBML or other formats, the HTML and the PDF in Kerno's style by default with a plain white one. Choices:

- **Formats.** HTML (one page to read or print), Markdown (a data dictionary), DBML (dbdiagram.io, dbdocs), SQL
  (the DDL in an order that runs) and Mermaid (the diagram's existing export). Each has its use said under its
  card.
- **What a document holds.** The server's product and version, the database and schema, the date, the counts;
  the diagram of the tables (HTML; DBML and Mermaid are diagrams themselves); per table its comment, columns
  (name, type, nullable, default or how the value is generated, `PK` / `FK` / `UQ`, comment), primary key,
  unique, check and exclusion constraints, indexes, foreign keys; views with their definition; with "Also
  routines, sequences, types and triggers", the schema's routines, sequences and types and the triggers of the
  tables ticked, with their DDL. Structure only, never a row. Never the host, the port, the user, a database
  file's path, the connection's name or a secret: SQLite's database is `main`. The title is editable and starts
  as `database.schema` (the database alone without schemas).
- **One model, the compare's.** What is read is `compare::Side` (structures of tables, DDL of the rest) through
  the compare's read, split into `listing` and `read` so the export reads only what is ticked; the writers are
  pure functions of `schema_doc` (`render`), unit-tested, no GPUI. The SQL is the compare's script against an
  empty schema: the same order (types, tables without their keys, constraints and indexes, keys, routines,
  views, triggers), the same writer of comment lines, identifiers quoted by the dialect. Every engine goes
  through the driver trait; a kind of object an engine lacks is an absent section.
- **Untrusted text, one writer per format.** HTML: `esc` on every text and attribute (`& < > " '`), nothing
  from the database in a script, style, event attribute or URL (anchors are numbered), the diagram from
  `erd::to_svg`, which escapes the same five. Markdown: names, types and definitions as inline code with a fence
  longer than any backtick run, on one line; in a table cell, text with a pipe or a backslash is escaped text
  instead (a GFM table splits on a pipe even inside code, and `\|` there is undone by a preceding backslash);
  comments as text with every punctuation that can start markup escaped (emphasis, code, links, images, HTML,
  entities, pipes, autolinks through `:`, `@` and `www.`, math), the first character of a line and the `.` or
  `)` of a leading number too; definitions in fenced blocks longer than any backtick run inside. DBML: names bare
  when they are plain words that are not DBML's own, else between double quotes with `\` and `"` escaped and on
  one line; strings between single quotes with `\` and `'` escaped, or between triple quotes when they hold
  line breaks (every `'` escaped, so no `'''` ends them); a default as a number, `true` / `false` / `null`, a
  string, or an expression between backticks, a string when it holds a backtick or a line break. The DBML
  documentation was read once for this (https://dbml.dbdiagram.io/docs). SQL: comment lines through
  `compare::commented` only. Mermaid: the diagram's rules, and a quoted name now stays on one line (a line break
  would start another statement). Each is tested with the same hostile schema and seen failing without its
  escaping.
- **HTML.** One file that asks the network for nothing: inline CSS, the diagram as inline SVG, no script (the
  table of contents is anchors), no web font (Inter and JetBrains Mono when installed, then system fonts). It
  prints: a page per table and per section, header rows repeated, the dark style printed on white with the
  light diagram and lockup.
- **Styles.** Kerno light (default), Kerno dark, Plain, as option cards drawn in each style's colours. The Kerno
  styles read their colours from the app's theme file (the one source; `include_str!` of
  `crates/kerno/assets/themes/kerno.json`: background, foreground, border, muted foreground, list head, link,
  table head), show the horizontal lockup of `assets/brand/` (ink, or reversed on dark, 32 px high, so wider
  than BRAND.md's 96 px minimum) and end with "Generated by Kerno". Plain is black on white with greys, no brand
  colour, no logo, no "generated by" line, no generator meta. A test holds every style to 4.5:1 for text, muted
  text and the accent on the page, the table headers and the diagram's headers. The reversed lockup carries its
  own Night background, a shade darker than the dark page: kept as the brand file is, not redrawn.
- **The dialog**, not a tab: the export is one action. The place is fixed by where it was opened (a schema, a
  database without schemas, a table or view, the diagram's tables, or for the palette the active diagram, else
  the active tab's place, else the browsed connection); to export another schema, open it from that schema. The
  file is chosen up front in the save panel; a name ending in another format's extension picks that format, and a
  format change renames the chosen file. The macOS panel asks before replacing a file; elsewhere the dialog says
  "This file exists: the export replaces it." and asks nothing more. The list and the export each run on a
  session of their own, off the UI thread; Cancel stops the read on the server, and the file is written as
  `<name>.part` and put in place only if the export was not cancelled meanwhile, so a cancelled export leaves no
  file. The options scroll in a short window; the file and the buttons stay in view. Read-only and production
  connections export without a question: nothing is written to the database.
- **The PDF went to K32 (D-105), on another library.** `krilla` 0.8.2 (MIT OR Apache-2.0, `cargo deny` clean on paper)
  depends on `subsetter` with its `variable-fonts` feature, which brings `skrifa` 0.42 and `write-fonts` 0.48 and,
  with them, `read-fonts` 0.39. The tree already has `skrifa` 0.40 and 0.44 and `read-fonts` 0.37 and 0.41, but
  only through `gpui-pre-wgpu` (Linux): a macOS build would compile one copy, a Linux build (a shipped target,
  J16) a third copy of `read-fonts` and `skrifa` (about 130,000 lines) plus `write-fonts` (46,000). It would add
  to `Cargo.lock`: `krilla` 0.8.2, `pdf-writer` 0.15.0, `read-fonts` 0.39.2, `skrifa` 0.42.1, `subsetter` 0.2.6,
  `tiny-skia-path` 0.12.0 (beside 0.11.4), `write-fonts` 0.48.1, `xmp-writer` 0.3.3 (`rustybuzz` 0.20.1 for its
  `simple-text` is already there). The embedded Inter and JetBrains Mono are static fonts (no `fvar` table), so
  the variable-font path buys nothing here. K32 writes it with `pdf-writer` 0.15 and `subsetter` 0.2.6 without
  `variable-fonts` instead (D-105).
- **Not in this version:** the PDF and its page size (K32, D-105); DBML enums and table groups;
  `IF NOT EXISTS` in the SQL (the dialects do not write it); a document of several schemas; saving the export as
  a task.

## D-105 — The schema document as a PDF, with pdf-writer and subsetter (K32; 2026-11-21)

K31 stopped on the PDF (D-104): `krilla` brings a third copy of `read-fonts` and `skrifa` on Linux. The
coordinator decided, under the owner's "fast and light" request (the owner can veto it): `pdf-writer` 0.15 and
`subsetter` 0.2.6 with `default-features = false`, the only two packages `Cargo.lock` gains (14,825 and
4,925 lines of source). `kurbo` 0.13.1 and `flate2` were already in the tree, through usvg and russh, and are
now direct dependencies of `kerno-core` at the version locked. No logic of krilla is ported. Choices:

- **No `ttf-parser`, no `rustybuzz`.** The brief named `ttf-parser` (or `rustybuzz`) for the glyphs and
  advances; RustSec marks both unmaintained (RUSTSEC-2026-0192 for `ttf-parser`, RUSTSEC-2026-0206 of 2026-07-11
  for `rustybuzz`, which points to `harfrust`), and `deny.toml`'s `unmaintained = "workspace"` refuses a new
  direct dependency on either (their copies under GPUI were accepted before). The agent did not add an exception
  to `deny.toml`: `schema_doc/pdf/sfnt.rs` reads the few tables needed (the table directory, `head`, `hhea`,
  `hmtx`, `cmap` formats 12 and 4, `post`, `OS/2`, `name`), about 280 lines with its tests, every read checked,
  a short or missing table an error and never a panic. Its glyphs, advances and metrics for the three fonts were
  checked against `ttf-parser`'s before it was removed. `skrifa` 0.44 (already in the lock, maintained) was the
  other way: it costs a macOS build `read-fonts` and `skrifa` (about 130,000 lines) that today compile on Linux
  only.

- **One function for every format.** `schema_doc::render` returns the file's bytes for each format and takes the
  fonts; the PDF is `schema_doc/pdf.rs`, pure, unit-tested. The fonts are a parameter: the app passes the Inter
  Regular, Inter SemiBold and JetBrains Mono Regular it already embeds (`theme::document_fonts`, one copy in the
  binary), the tests read the files by path.
- **Real text.** Each character drawn gets a CID (1, 2, …); a Type0 font over a CID font (TrueType outlines) of
  the subset `subsetter` makes, a CIDToGIDMap stream from CID to the subset's glyph, a ToUnicode map from CID to
  the character. So the text is selected, copied and searched as written, and a character the fonts lack is
  drawn as their missing glyph yet still maps back to itself. Glyphs and advances come from `sfnt.rs`: no
  kerning, no shaping, no fallback font (a `ponytail:` comment says where to go: shape with a maintained shaper,
  `harfrust`, and add a fallback font).
- **Untrusted text** reaches the file as glyph ids in strings written by `pdf-writer` (`Str`, escaped) and as the
  outline's text strings (`TextStr`, on one line); resource names, font names and colours are Kerno's own.
- **Layout.** A4 (default) or US Letter, margins of 50 pt at the sides and 56 and 62 pt at the top and bottom;
  Inter 9 pt for text, 7.5 pt in tables, JetBrains Mono for names, types, defaults and DDL. The same content and
  order as the HTML. Two passes: the first lays the document out and notes the page of each section, table, view
  and routine; the second writes those page numbers in the contents, on the same lines, so nothing moves. Each
  table starts a page (as the printed HTML), and so do the diagram and each section; a table's rows continue on
  the next page with the header row drawn again, a cell wraps between words and then between characters, a DDL
  block keeps its indentation and continues on the next page. A footer on every page: the title (cut with an
  ellipsis) and "page n of N".
- **The diagram** is drawn from `erd::layout` and `erd::route` (boxes with rounded corners, the header bands,
  rows, `PK`/`FK` marks, types right-aligned, edges with their crow's feet and bars) on a page of its own, scaled
  to fit the page's width and the height left under its heading, never enlarged: a large schema is small on paper
  but drawn as vectors, so a reader zooms into it. It does not continue on other pages.
- **The lockup** is the brand files' shapes (`kerno-horizontal.svg`, and `-reversed.svg` with its Night tile on
  the dark style), read from their path data with `kurbo`, 32 pt high (102 pt wide, above BRAND.md's minimum),
  with one disk height of clear space under it. Plain has no logo, no "Generated by Kerno", no creator.
- **Styles.** The colours are the HTML's (`Colours`), so the same contrast test holds them. Kerno dark keeps
  dark pages in the PDF (the reader chose that style; the HTML's print rules exist because a browser's print
  dialog is not a choice).
- **Outline and links.** Bookmarks: Diagram, Tables and each table, Views and each, routines and the rest and
  each; the contents' lines are links to their page. Document info: the title; the creator "Kerno" for the Kerno
  styles. No producer.
- **Size and time.** Streams compressed with `flate2`. The fixture's `shop` (7 tables, 2 views and the code)
  makes a 12-page PDF of 66 KB in Kerno light, 66 KB dark, 63 KB plain, written in 7.7 ms by a release build.
- **The dialog**: the PDF card second among six; the style cards and "Include the diagram" for HTML and PDF;
  "Paper" A4 / US Letter beside them for the PDF only; written through the `.part` then rename path as bytes.
- **Not in this version:** kerning and complex scripts, a fallback font, a diagram over several pages, a
  landscape page, tagged PDF for screen readers, PDF/A.

## D-107 — A selected row is seen at a glance in both themes (K34; 2026-11-21)

The owner, on the light theme's sidebar: "le selected se voit pas assez". The kit paints `list.active.background`
and `table.active.background` at most 20 % opaque and `selection.background` at most 30 % (`clamp_alpha` in
gpui-component's `theme/schema.rs`); the light file's Lime wash `#F1F8D6`, opaque, came out at 1.01:1 on the
sidebar, 1.02:1 on white. K28 (D-101) fixed dark only. One idea of "selected" now holds everywhere: the brand's
accent written with its opacity, so that the kit's cap paints it as meant, Olive in light and Lime in dark, and
the same tint, opaque, for the places the kit paints with `accent` (menus, the command palette, dropdowns, the
picked or current rows of Kerno's dialogs).

- **Light**, painted on the surface under it (ratio to that surface; text, muted text, link on it):
  `list.active.background` `#F1F8D6` → `#4D6B0033` (Olive at 20 %): `#D4DBC6` on the sidebar 1.33:1 (was 1.01),
  `#DBE1CC` on white 1.34:1; `table.active.background` `#B9DC3233` → `#4D6B0033`: 1.34 on a row (was 1.10), 1.33
  on a stripe, 1.31 on a hovered row; `accent.background` `#F1F8D6` → `#DBE1CC` (the list's tint on a popup):
  1.34:1 on white and popups (was 1.10), 1.25 on the sidebar; `selection.background` (text) `#D8F477` →
  `#4D6B0026` (15 %): 1.24:1 on the editor (was 1.07), the comment colour 3.95:1 on it (was 4.59).
- **The light muted text goes one step darker**, `#5B6470` → `#505965` (7.10:1 on white, was 6.00): on an Olive
  tint the old one fell to 4.21:1 on the sidebar and 3.92:1 on a selected cell of a hovered row. Now 4.99 and
  4.64. Every muted text of the light theme is a little darker; the dark theme's went one step lighter in K28
  for the same reason.
- **Dark**: the tints stay (`#C8F03C2A`, 1.49 to 1.56:1). `accent.background` `#22281D` → `#374126` (the list's
  tint on a popup): 1.55:1 on a popup (was 1.11), 1.67 on the background (was 1.19); `selection.background`
  `#465424` → `#C8F03C24` (14 %): 1.42:1 on the editor (was 1.20), the comment colour 3.52:1 on it (was 4.15).
- **The record view's current field** takes the grid's selection tint (`table_active`) instead of the text
  selection's, as K28 did for a range.
- **The floor**, 1.22:1 between a selection as painted and what it is painted on, is above every step of the
  theme meant to stay quiet (a stripe 1.08, the grid's header 1.14, a hovered row 1.16): a selected row is the
  strongest band of its list. Every old light value and the old dark accent and text selection are under it.
  Hover stays under the selection on the same surface (light list 1.02, grid 1.16; dark 1.15 and 1.11).
- **Text on it**: text and muted text 4.5:1 on every selection. Syntax colours on selected text 3:1 (WCAG's
  floor for large text: a selection is short-lived, and holding 4.5 kept it invisible).
- **Not reached**: the link colour on a light selection over a striped (4.27:1) or hovered (4.02:1) row: the one
  link-coloured mark in a grid is the `=` of a pending SQL expression, Olive on an Olive tint. In the kit's menus
  hover and selected are the same `accent` (one highlight, by the pointer or the keys: a fork to change). The
  sidebar's tree draws its selection the same with or without focus: the kit paints the tint after Kerno's row,
  so an unfocused row cannot be made weaker, and a frame shown only while the tree has focus was not done, the
  kit's tree exposing no focus handle to test. Settings ▸ Environments paints hover and selected with the same
  `accent` (Settings is another item's ground; not edited); the new connection dialog's engines too, the
  selected one keeping its Olive or Lime border.
- **Side effects, owner-disagreeable**: the kit's ghost buttons hover with `accent` (opaque in light, half in
  dark), so every toolbar button's hover is now the Olive tint in light (1.18:1 on the toolbar, was 1.03). A
  cell matching a grid's find (`GRID_MATCH_FILL`, light `#DFE4D1`) is now the colour of a selected cell in light
  (ΔE 1.6, was 10.0; 7.9 in dark): a match is a tint, the selected cell a tint with a frame, and stepping
  through the matches selects the current one, so the frame still tells it. Library and multi-run rows, which
  hovered with `accent`, hover with `list.hover.background`.
- `CLAUDE.md` §3 says selected rows use Lime wash in light: that line is out of date, the owner's word of
  2026-11-21 wins. `assets/brand/BRAND.md` updated (Olive's role, Lime wash retired).

## D-106 — Passwords in Kerno's own encrypted file by default on macOS, the keychain as a choice (K33; 2026-11-21)

The owner, with a screenshot of the macOS keychain dialog: "pourquoi on doit h24 faire le mot de passe ? On n'en
a pas besoin sur dbeaver, je veux pas qu'on demande de mot de passe, c'est chiant pour rien". Asked how to
remove the prompts, he chose **"Fichier Kerno"**: as DBeaver, passwords go into Kerno's own encrypted file,
readable by him alone, with no prompt, for him and every user; the keychain stays available in Settings. He was
told the cost: a malicious program running under his account could read them.

**Cause, established.** Kerno's builds are signed ad hoc: their designated requirement is the code's hash, which
changes with every rebuild and every update, so macOS no longer recognises the program that the keychain items
trust and asks for the login password again, once per item. There is no Developer ID. Not a Kerno bug; `CLAUDE.md` §3
item 9's "read each secret at most once per app run" only cut it to once per item and per build.

**This overrides one point of `CLAUDE.md` §1** ("Passwords … live in the OS secret store …"): the default place
on macOS. That line of `CLAUDE.md` now disagrees with the code and is the owner's to update (an agent may not
edit it). What stays absolute: never in plain text on disk, never in logs, never in crash output.

- **The file.** `secrets.kerno` in the data directory (it follows `KERNO_DATA_DIR`): one JSON map of every
  secret that goes through the store (connection passwords, SSH passwords, key passphrases, AI keys), sealed
  with AES-256-GCM (`aes-gcm` 0.11.1, already in the tree through `ssh-cipher`; no default features), a fresh
  96-bit nonce from `getrandom` (0.3.4, already in the tree) per write, the header as associated data. The key:
  256 random bits in `secrets.key` beside it. Both, and the empty `secrets.lock`, are created mode 0600 (the
  `open` sets it, never a `chmod` after); the directory is left as it is. `Cargo.lock` gains no package, only
  two edges of `kerno-core`; `cargo deny check` is clean.
- **Threat model, exactly.** The file keeps the passwords out of plain sight: a copy or backup of the secrets
  file alone, a synced folder, a file search, a shared screen, another user of the machine (0600) see nothing.
  It does not protect them from a program running as the same user, which can read the key file as well: the
  level of DBeaver's saved passwords, `~/.pgpass` and an SSH key without a passphrase. A backup that copies the
  whole data folder copies the key too. No wording in the app or the docs claims more.
- **Writes.** Each change takes an exclusive `flock` on `secrets.lock` (`std::fs::File::lock`), re-reads and
  decrypts the file, changes its one key, and replaces the file atomically: `secrets.kerno.tmp` created with
  `create_new` and 0600, written, `fsync`ed, renamed over the file, then the directory `fsync`ed (best effort;
  on macOS `sync_all` is `F_FULLFSYNC`). Nothing is cached in memory between calls, so two Kerno processes on
  one data directory (the single-instance socket usually prevents it) never erase each other's secrets: the
  simplest correct thing, a global lock, as the store is written a few times a day. A stale temporary file
  from a crash is removed under the lock.
- **Failures in plain words, never a secret, never a panic.** A secrets file that does not decrypt (changed,
  cut short, not a Kerno file, another key, a key of the wrong size, the key file missing) is never overwritten
  and no key is ever generated over it: it is renamed to `secrets.kerno.damaged` (then `secrets.kerno-2.damaged`,
  …, never over an earlier copy), with its key file, and the call fails once with "Kerno's password file could
  not be read: <why>. It was set aside as … in Kerno's data folder: enter the password again, and Kerno saves it
  in a new file." The next call starts a new file. serde's messages, which could quote decrypted text, are never
  kept. A write that fails says "… could not be written: <why>. The passwords saved before are kept."
  `error::explain` gives these their own words (what happened, what to do), not the keychain's advice. Known
  gap: the new file has never seen any key, so the next reads fall back to the system store once more; a
  password saved in the keychain before K33 comes back from there (macOS may ask again once per item), even if
  it was removed or changed in Kerno since. A fix would mark a fresh file as having nothing to fall back on.
- **Which store.** Settings ▸ Passwords ▸ "Keep saved passwords in": **Kerno's file** or the system store
  (**macOS Keychain**, **Secret Service** on Linux), with one sentence saying what each means. Default: Kerno's
  file on macOS (existing settings, which lack the field, get it); on Linux unchanged: the Secret Service, memory
  only when none runs. The choice applies from the next read without a restart (`AppState::set_secret_store`
  builds the store again; the system store's per-run cache is one process-wide instance, so switching back and
  forth reads no key twice). `KERNO_SECRET_STORE` wins over the setting: `memory` as before, `file` (Kerno's file
  alone, the keychain never touched: for checks on a scratch data folder) and `keychain` (the system store
  alone); each gives one store and moves nothing. Settings says so on its override line.
- **Migration, once per key, both ways (`ChosenStore`).** The file holds, per key, a secret or a mark "removed
  here". With the file in use, a key the file has never seen is read from the system store once and the answer
  written in the file (the secret, or the mark): macOS may ask one last time per item, at a connect, edit or
  duplicate the user asked for, and never again for it. A system store that refuses that read (Deny) counts as
  having nothing: the app asks for the password and keeps the typed one in the file. With the file in use the
  system store is never written or deleted: a delete of an item another build created may itself make the
  keychain ask, and the owner asked for no prompt. So a removed secret is a mark in the file, which keeps the
  keychain's old copy from coming back; that copy stays in the keychain, still guarded by it, until the user
  removes it in Keychain Access (the guide says so). With the system store in use the file drains: a secret
  found there (newer, written while the file was in use) is moved to the system store and leaves the file, a
  mark deletes the system store's copy, and every write removes the key from the file; switching back to the
  file then reads the system store once more and gets its latest value.
- **Nothing else reaches the keychain while the file is in use.** No probe at startup (the system store is not
  opened until a fallback read needs it), no listing, no delete. A connection set to "Ask each time" saves no
  secret (`persist` deletes them) and is no longer read anywhere at connect, edit or duplicate. An import's
  question "does this id have saved secrets?" (`has_secrets`) asks only the store in use (`SecretStore::peek`):
  a connection whose password is still only in the keychain is then shown as having none, and importing over it
  with "Ask when connecting" marks it removed; accepted, as an import over an unmigrated connection is rare.
- **Words.** The dialog's first "Password from" choice is named after the place ("Kerno's file", "macOS
  Keychain"; "Until Kerno quits" in memory), as are "Password from …" after a connect or a test, the AI key
  lines, the import's link choice ("Use the saved secrets") and the memory-only alert (which now names
  `KERNO_SECRET_STORE=memory` and the setting).
- **Not done:** no master password (it would bring the prompt back); no use of the macOS Data Protection
  keychain or of a Developer ID (none exists); the old keychain items are not deleted; non-UTF-8 secrets cannot
  exist (`Secret` wraps a `String`); the plaintext is not zeroised in memory, as no `Secret` is today.

## D-108 — A restore whose backup names a role the server does not have (K35; 2026-11-23)

The first outside user restored a production dump (custom format) into a local PostgreSQL with the simple
restore view: pg_restore stopped at `ALTER SCHEMA archive OWNER TO app_owner` ("role "app_owner" does not
exist"), in one transaction, and Kerno showed the raw output and no way on. The most common restore there is: a
production backup into a local server that has none of production's roles.

- **Read the SQL, not the words.** pg_restore and psql speak the user's language (the report: pg_restore 18 in
  French) and the server its own (`lc_messages`). A fixed message locale cannot cover both: `lc_messages` may
  be set by a superuser only, so `PGOPTIONS=-c lc_messages=C` would make a non-superuser's connect fail, and
  `LC_ALL=C` on the tool would fix only the tool's half while turning the user's log to English. The SQL is
  never translated: pg_restore prints the failed command after a translated label (`Command was:`, `La
  commande était :`), an ACL entry's whole block at once; psql, which Kerno runs without `--echo-errors` (not
  added: the command stays as it was), prints `psql:<stdin>:N:`, and line N of the script is read back.
  `tools::refused_roles` finds a tail after a colon starting `ALTER `, `GRANT `, `REVOKE ` or `SET SESSION
  AUTHORIZATION ` (pg_dump's spelling), with the block's following lines; lexes each with the PostgreSQL rules;
  takes the roles of `ALTER … OWNER TO`, `GRANT … TO`, `REVOKE … FROM`, `GRANTED BY`, `ALTER DEFAULT PRIVILEGES
  FOR ROLE|USER` and `SET SESSION AUTHORIZATION`, unquoted (`PUBLIC`, `CURRENT_USER`, `SESSION_USER`,
  `CURRENT_ROLE` left out). An ACL block names several roles and only one failed: a role counts only when the
  server's message just above (back to the tool's own `pg_restore:` / `psql:` line) names it as a whole name,
  which holds in any language, the name not being translated. The user's block, verbatim, and its English form
  are test inputs, with a French server's message.
- **"This server has no such role" is asked of the server.** The same failure naming a role that exists comes
  from a restore by a user who may not act as it (PostgreSQL 16's "must be able to SET ROLE"), and no
  language-independent text tells the two apart. Once roles are found, `pg_catalog.pg_roles` is asked on the
  connection's metadata session (the names as literals through the dialect, off the UI thread): only the roles
  it lacks are said to be missing. Otherwise (they exist, or the server could not be asked) the text says the
  server would not let the user use them, and the next step is to restore as a user allowed to.
- **What the failure view says**, above the status line, the command and the log, which stay as they were: "The
  backup names the role “app_owner” as the owner of its objects, and this server has no such role. Restore again
  without the backup's owners and privileges: what it restores then belongs to “postgres”, and the backup's
  grants are left out. Or create the role on this server, then restore again." ("in the rights it grants" for
  privileges). An archive gets **Restore without owners and privileges…**, the primary button: it sets `no_owner`
  and `no_privileges` and goes through Start, so the command is shown and asked as for any restore (twice on
  production; a read-only connection has no restore at all), `--single-transaction` kept. Only after a run in one
  transaction (Kerno's default): without it (unticked in the wizard, or jobs) pg_restore goes on past the refused
  statements and restores the rest, so a second run would meet what is there; the text then says so ("pg_restore
  went on past it: the rest is restored, and what the backup gives to it belongs to “postgres”") and offers
  nothing. A plain SQL script gets no button: "A plain SQL script sets its owners and rights in its own text, so
  psql cannot leave them out. Create the role on this server, then restore again; or back up again as a
  compressed archive, which a restore can run without them."
- **The two flags stay set** after the retry, and after its confirmation is cancelled: the wizard's two
  checkboxes and the simple view's checkbox show them, and a saved task keeps them only if saved again (a
  task's run records its status and log, not its settings). The
  button follows what the failed run had, so a cancelled confirmation leaves it offered.
- **The simple restore's checkbox**, for PostgreSQL archives only (DBeaver's two options as one): "Leave out the
  backup's owners and privileges", with one line on when to use it and who then owns what. It sets both flags
  and is checked when both are set. **Off by default**, pg_restore's own default: a restore between servers
  that share their roles (a backup of this server, a staging copy) keeps its owners and grants, and changing
  them silently would be worse than the failure, which now says what to do. Going back from the wizard does not
  count the pair as a hidden change (one of the two alone still does). A SQL file chosen in the simple view
  after it clears the pair: a script runs as it is, and pg_restore's options on it are refused.
- **MySQL and MariaDB**, looked at only (a view and a procedure with `DEFINER` naming a missing user, run by
  `mysql` 26.10): a user with `SET_ANY_DEFINER` or `SUPER` (MySQL 8.4) or `SET USER` (MariaDB 11) restores
  without an error, the objects created with the orphan definer, failing later when used (ERROR 1449). A user
  without it gets ERROR 1227 at that statement, and the restore stops there, what ran before kept. Nothing
  built.

## D-109 — A table's rows keep loading as you scroll; the size of a load is changed in place (K36; 2026-11-23)

A first user outside the owner, replacing DBeaver by Kerno 0.3.0 (the owner's words, translated): "Load more
works when you run a query, but in a table it does not: it is still a plain pagination. And the default is
1,000 per page (set in Settings), but we cannot change it on the fly in our tables as in DBeaver: there you see
the number per page at the bottom and you click it to change it." DBeaver's data viewer reads the next segment
when the scroll reaches the end (`ResultSetViewer.readNextSegment`) and holds the fetch size in a box of its
status bar. Its behaviour was read; no code was ported.

- **A load adds rows; only a read from the first row rebuilds.** A table's or a view's data tab reads one load
  (Settings' size, now "Rows fetched at a time") from the first row, then the next when the scroll comes within
  20 rows of the last one (the kit's threshold, the same as a query result, and the same switch: Settings ▸
  Grid ▸ "Fetch the next rows when scrolling reaches the end of a result"), or on **Fetch more** (the footer,
  Ctrl+Alt+N, the palette). Its rows are pushed into the grid already on screen (`Grid::took_rows`): nothing
  is rebuilt, so the selection, the scroll, the record view, the find, the columns' layout and the pending
  changes (kept by row as read; rows added are drawn after the rows read) stay as they were. Row numbers go
  on. A load is one statement on the tab's session, after what the session is doing (a count, an apply,
  distinct values); "fetching more…" and Cancel show meanwhile. A load that fails or is cancelled keeps every
  row and every pending change, says why in the footer ("The next rows could not be read. …", "Cancelled: no
  more rows were read."), and its button becomes **Try again**; the scroll does not try again by itself (a
  read that fails would loop). A table dropped since also has the tree read its schema again, as a failed read
  does.
- **The order of the loads.** A table with a key was already read in a total order: `ORDER BY` the sorted
  column, then the key (`browse::select_sql`). Its loads are `LIMIT size OFFSET <rows read>`, the offset being
  the rows read, not a page number, so the size can change between two loads. A table without a key and a
  view are read with no `ORDER BY` (an order over every column would have the server sort the whole relation
  before it sends the first row, on every first load of every view). Two reads of them by offset can repeat
  rows and skip others: on PostgreSQL an `UPDATE` moves a row to the end of the heap, a synchronized or
  parallel scan starts elsewhere; on MySQL and MariaDB the plan can change between an index and a table scan.
  So each load of such a relation reads from the first row as many rows as are on screen plus one load, in one
  statement, in place of the rows on screen: every screen is one read, no row twice, none skipped. These rows
  are read-only in Kerno (no key, or a view), so nothing pending can be lost. Costs: the rows sent grow with
  the square of the loads (100 loads of 1,000 rows send 5 million rows); Fetch all on them is one read
  without a limit, its count jumping once at the end. Known limits: if the server's order changes between two
  loads of such a relation, a row on screen can change place (the screen shows what the server says); rows
  inserted or deleted by someone else before the offset between two loads of a keyed table shift it, as any
  `OFFSET` read does (a read by key after the last row would fix it, at the price of comparing (sort, key)
  pairs with their NULLs on each engine: not done).
- **The footer.** "Rows 1–3,000 of 12,345" ("of about" for the planner's estimate, no total before the
  count); **Fetch size: 1,000** with a caret, a list of 100, 500, 1,000, 5,000 and 10,000 (the current one
  ticked) and "Other size…", a small dialog that takes what Settings takes (100 to 10,000, "2,500" with its
  comma); **Fetch 1,000 more**, outlined while the server has more (K21's lesson), "Fetch 345 more" before
  the last load of a counted table, "All rows fetched" greyed after it (a load that ends exactly on the count
  ends the way on too); **Fetch all**: load after load, each as large as what is loaded (from the size up to
  100,000 rows: few statements, `OFFSET` cost bounded), the count growing; Cancel stops it.
- **The size lasts for the tab** (owner-disagreeable). DBeaver's box writes the connection's preference
  (`RESULT_SET_MAX_ROWS`, `ResultSetViewer` status bar). In Kerno a size picked to look through one large
  table would otherwise make every later opening of that table, or of every table of the connection, read
  that much; Settings stays the default of a newly opened table and says so. Remembering it per table would be
  one more field of the J6 `TableLayout`.
- **Refresh, Apply, auto-refresh: read again as far as loaded.** They read from the first row as many rows as
  are loaded (at least one load), then put the selection and the first row in view back by position, and the
  record view (DBeaver's `refreshData` reads up to the segment of the current row; Kerno reads them all, so
  nothing under the selection goes away). After an Apply the rows are the server's: nothing shown contradicts
  it. An auto-refresh tick does the same; with many rows loaded each tick reads them all, and a tick still
  waits while a read runs. A new sort, a new filter and "Reset layout" start again from one load. Refresh, sort
  and filter still wait for pending changes to be applied or discarded. The value panel's preview of a foreign
  key's row reads it again after a refresh even though the selection stayed on the same cell.
- **Rows added.** Drawn after the rows read, as before. The scroll does not load while rows are added: the
  next load would push the row being filled in down out of view. Fetch more does load: the new rows go above
  the added ones, a selection on an added row follows it, and a cell being typed in one is kept first.
- **Keys and words.** Fetch More Rows (Ctrl+Alt+N) and Fetch All Rows (Ctrl++) were keys of the query tab; they
  are global now and go to the active table or query tab (the find bar's "Fetch all" reaches a table too).
  "Page 2 of 13", Previous and Next and their code are gone; "Go to row" past the rows read says "That row is
  not read yet: Fetch more reads the next rows." The export of a table still reads the server (one statement,
  the tab's filter and order), as do "Rows of … referencing this one".
- **Measured** on `analytics.big_table` (1,000,000 rows, read only), fetch size 10,000, release build,
  offscreen (`HeadlessAppContext` with Metal's headless renderer, 1200 × 800; no window may be opened for this
  item), the machine busy (1-minute load 9 to 50): each of the nine loads after the first took 50 to 68 ms
  from the call to the rows on screen (offsets 10,000 to 90,000: the offset's cost does not show at this size);
  the process grew from 76 MiB with 10,000 rows to 106 MiB with 100,000 (+29 MiB, about 15 bytes a cell: the
  columnar store, nothing per cell); 1,332 frames drawn while scrolling the 100,000 rows down and up, 150 rows a
  frame: 7.72 ms on average, median 7.32, 99th percentile 13.75, longest 36.05. These are the time to lay out,
  paint and render one frame offscreen, not the app's interval between frames on a display.

## D-114 — Import from DBeaver (K41; 2026-11-23)

- **Source.** DBeaver Community (Apache-2.0, ported, named in `THIRD_PARTY_NOTICES.md`): the `.dbp` layout of
  `ProjectExportWizard`, the JSON of `DataSourceSerializerModern`/`DataSourceParser`, the cipher of
  `DefaultValueEncryptor` (AES-128-CBC, IV first, `BaseProjectImpl`'s built-in key). A bare `data-sources.json`
  is read too; the pre-6.1.3 XML is refused in plain words. Checked against the source, not a real export.
- **Caps.** Read in memory, never extracted: the file 64 MB, an entry 16 MB (the read itself capped), 64 MB in
  all, 20,000 entries, a script 1 MB (skipped and listed); `..` and absolute paths ignored; only counts logged.
- **Passwords.** The credentials file is decrypted for the user names; passwords are dropped as read unless
  "Also import the saved passwords" is ticked, then read again at Import and written by `save_secrets` only.
- **Dependencies.** `aes` 0.9.4 and `cbc` 0.2.1 direct (already locked, `aes-gcm`'s cipher); `zip` no longer
  optional. No new package in `Cargo.lock`.

## D-111 — A connection's SQL scripts, in its right-click menu (K38; 2026-11-23)

The owner: when he right-clicks a connection, he wants a submenu with every SQL script linked to it, "like a
small folder". DBeaver's connection menu has SQL Editor ▸ Open SQL script / Recent SQL script, which list the
script files whose resource property names that data source (`SQLEditorUtils.findScriptList`, read for the
behaviour; nothing ported). Kerno has no scripts folder: its scripts are the saved queries and the `.sql` files
opened in tabs.

- **What "linked to a connection" is.** Its saved queries (`connection_id` = this one) and the `.sql` files
  opened, saved, or pointed at it in a tab of that connection. The queries saved for any connection are not
  listed: "Saved queries…" at the bottom of the submenu opens the saved queries view on this connection's,
  which lists them too.
- **A new list per connection, not C6's map.** `Settings::script_connections` (C6) keeps one connection per
  file, only for the ten files of the toolbar's list. A new field, `connection_scripts` (connection id → its
  files, the latest first, ten each), is written by `Settings::remember_script`, which every place that links
  a file to a connection already calls (opening, saving, `QueryTab::set_target`): no line of `query/tab.rs`
  changed. A file used with two connections is in both lists. Old settings load as before (`#[serde(default)]`);
  when the new field is empty, it starts from C6's map, each recent file under the connection it last ran on.
  The toolbar's recent list is unchanged.
- **The submenu**, "SQL scripts", beside New SQL editor: the last ten saved queries (by id: the last saved)
  grouped by folder, a folder as a submenu, then the connection's files (ten at most, so they never overflow),
  a file by its name, with its folder after a dash when another file listed has the same name (the kit's menu
  items have no tooltip). Then "All scripts…" when saved queries were left out, "Open SQL file…" (opens it on
  this connection) and "Saved queries…". With nothing, one disabled line, "No SQL scripts yet", then the last
  two.
- **The saved queries are read off the UI thread.** The menu is built while the right-click waits, so it reads
  a copy (`library::SavedQueries`, a global) read at start and after each change: a query saved, deleted in
  the library, or deleted with its connection.
- **A click opens on that connection, connecting first** through New SQL editor's path (K28, now
  `Workspace::when_connected`): its prompts, its rules, its failure in plain words, nothing opened when it
  fails. A file is read first, so a file gone since is said, leaves every list and connects nothing. **The pick
  binds**, even where C6 would only propose the connection (production, a confirm rule, read-only): the user
  chose this connection by name, as New SQL editor binds. Its environment's confirmations still apply at the
  first run.
- **Never twice.** A file already open is shown (the existing check), whatever its tab runs on. A saved query
  is open when a tab without a file on this connection has its name (the tab opened from it, even edited
  since) or its text (the tab it was saved from, which keeps its "Query N" title); a tab renamed the same is
  taken for it.
- **The keyboard.** Two palette commands on the connection selected in the sidebar: "SQL Scripts of Selected
  Connection…" opens a picker (the Open Table dialog's form: type to filter, Enter opens) with every saved
  query and file of the connection, also behind "All scripts…"; "Open SQL File on Selected Connection…".
- **The link follows the connection.** A copy has a new id and starts with no list; a deleted connection's list
  and its C6 entries are dropped with it (its saved queries already were). An export of connections (J15)
  carries configs, folders, environments and tasks, never the settings: no path of a script leaves in it.
- **Not done.** A connection opened from a URL and never saved (J4) keeps its list in the settings under its
  temporary id after it is gone; nothing shows it. The files are not checked for existence when the menu
  opens (that is I/O); a click finds out.

## D-110 — Where a running script stands, in the editor's left margin (K37; 2026-11-23)

A first user outside the owner, moving from DBeaver to Kerno 0.3.0: in DBeaver the bar on the left of the
editor shows where a long script stands, in real time; in Kerno nothing did. DBeaver (read for behaviour, no code
taken): `ScriptPositionColumn` (`ui.editors.base`) is a ruler column that every 200 ms draws an arrow beside each
line of the queries running now (`SQLEditor.getCurrentLines`), and in script mode the editor scrolls to the
running statement (`showStatementInEditor(query, false)`, `revealRange`); a failure becomes a problem marker.

- **What Kerno marks.** Every statement the run reached, in the margin left of the line numbers, the moment it
  starts and ends: running (a play sign in a halo that breathes, 1.5 s a breath since D-127), done (a tick),
  failed (a cross), cancelled (a square), refused (a barred circle: a write not sent on a read-only connection,
  J14).
  Nothing beside a statement not reached yet. A statement of several rows has a thin line down its rows. Each
  mark is a shape, not a colour alone; the colours are the theme's info, success, danger, muted text and
  warning, from 4.62:1 (light, on the active line) to 10.05:1 (dark) on the editor and its active line
  (`the_marks_of_a_run_read_on_the_editor_in_both_themes` holds 3:1, WCAG's floor for what is not text). Where
  two marks share a row (two statements on a line, statements inside one fold) a failure or the running one is
  painted last.
- **Where a run stopped.** The statements after a failure (without "continue on error") or a cancel stay bare:
  the cross or the square says where it stopped, and a 5,000-statement script cut at its third statement does
  not fill the margin with "not run". The task's "skipped" has no mark of its own for that reason; refused
  writes have theirs. A statement the connection cut off under the run (Disconnect, a server gone) is marked
  failed; a run stopped otherwise (a new run, another connection picked) leaves its running statement
  cancelled. The first page of a statement's rows ends its mark (done): from then on the tab is not waiting for
  the server, and later pages come when the user scrolls.
- **Words.** The status bar's "running…" of a query tab says "running statement 3 of 12 · 4.20 s" (one
  statement: "running · 1.20 s"), the time of the statement now running, going up four times a second; a
  ticker draws the tab again every 250 ms only while a statement runs. Once a run of several statements ended,
  a status bar item says the marks in words while they show: "statement 3 of 12 failed" (or cancelled, refused:
  the first of those), else "12 of 12 statements done". The marks have no tooltip: see below.
- **A single statement** run alone is marked too (running, then its end): it costs nothing and reads as the
  same thing; its tick stays until the next run or an edit, like a script's.
- **After the run** the marks stay as its trace until the next run from the editor or the first edit of the
  text, during the run too, which then marks nothing more (the status bar keeps counting). Clearing is the
  simplest correct choice: following the edits (the kit tracks ranges) would keep "done" beside a statement
  whose text was changed after it ran, and leave a mark on a line boundary for a statement deleted outright. The
  edit is seen through `InputEvent::Change`; a `set_value`, which emits none, is caught when it changes the
  text's length (the vim mode's ponytail, J19). A result read again (a filter, auto-refresh, Run again: no place
  in the text) leaves the marks alone.
- **The user's hands.** No cursor move, selection change or scroll (tested before and after a run). DBeaver
  scrolls to the running statement; making the view follow it while the user has not scrolled is a case for the
  owner, not built.
- **What the kit gave, what Kerno draws.** gpui-component 0.9.1 has gutter decorations
  (`create_gutter_decorations_collection`): a strip before the line numbers, flat bars of one colour per range,
  tracked through edits, wrapped rows and folds handled, only visible rows painted. A bar has no shape and no
  hover, so the marks are drawn by Kerno (`query/run_marks.rs`): a canvas placed after the editor in the same
  parent, whose prepaint reads the editor's layout of the same frame (`visible_row_range`, `line_height`, the
  scrolled `text_bounds`, `input_bounds`, `display_map` for the rows of a buffer line across soft wrap and
  folds), as the kit's own gutter computes its bars. The kit's collection is kept, empty, only to reserve the
  strip (12 px, plus the kit's 4 px gap): it is made with the editor, so every query editor's text sits 16 px
  further right, always; made at the first run, it would push the text aside while the user types. No fork, no
  patch of the kit. Not followed: an inline completion's ghost lines (Kerno shows none) and the overscroll
  bounce.
- **Cost.** A mark changes in O(log n) (a binary search in the statements of the run); a frame looks at the
  statements of the rows on screen only (two binary searches, then those rows). A script of 5,000 one-row
  inserts took 1,138 s before and 1,159 s after in the debug test harness (+1.8 %, one run each with other
  builds on the machine: within noise; the insert rate fell from about 12 to about 3 a second as results piled
  up, in both); the margin's layout of a frame with 5,000 marked statements, 5.4 µs. The 250 ms ticker does not
  run under the test clock: its redraws are in neither number.
- **The statement's place.** `Statement.origin` (a byte offset, dropped when parameters were bound) became
  `place`, the range of the editor's text it was read from, kept when parameters are bound: a script with
  parameters is marked too. The server's error position is still marked only when the text sent is the text
  written (`mark_error` compares them), as before.
- **Not done.** No tooltip per mark: the canvas has no hover, and a GPUI tooltip belongs to an element (one over
  the whole strip would keep the words of the mark it first showed); the shapes and the status bar say it. The
  window of a run on several connections does not say "statement k of n" (each target's tab does, when shown).

## D-113 — A table's data tab keeps its columns scrolled, its WHERE completes (K40; 2026-11-23)

Reported on 0.3.1 by the owner and a first outside user.

- **The horizontal scroll is the grid's, carried.** Every read from the first row builds a new grid; the new
  one takes the old one's horizontal offset (sort, filter, refresh, Apply, reset layout), the first row stays
  the one shown. A result read again on the server (its sort, its filter) carries it the same way (no test covers that path).
- **The WHERE field is the kit's code editor on one line.** The kit's single-line `InputState` has no
  completion provider (only `EditorState` has `lsp_mut`), so the field is an `EditorState`: no line numbers,
  no search, `submit_on_enter` (Enter applies with the list closed, takes a proposal with it open), 24 px high.
  Tab takes a proposal (J1's setting), else goes to the next control. Shift+Enter would put a line break in it,
  harmless in a condition.
- **One completion engine.** The editor's `SqlCompletion` completes the text as the end of `SELECT * FROM
  schema.table WHERE`, with a catalog of this one table, so columns come with their type and quoted as the
  engine needs; GROUP BY, ORDER BY, LIMIT and RETURNING are dropped there. `ILIKE` is now proposed after an
  operand of WHERE on PostgreSQL, in the editor too.
- **Layout per table, verified.** Order after a drag, widths, hidden and pinned columns and the sort are kept
  after closing the tab and after a restart (J6; the order now has its test). Written half a second after the
  last change, so a quit within that half second loses it.
- **The close cross.** 16 px square, rounded small, 4 px left and right of it, in the three tab layouts; not
  looked at in a capture (none taken in this batch).
- **Not done.** The "Filter the result on the server" field under a query result keeps its plain input (no
  proposals); Ctrl+Space does not open the WHERE list (the command is scoped to the query editor).

## D-112 — A restore whose archive needs an extension the server does not have (K39; 2026-11-23)

The K35 user, once the owners were left out, met the next failure of the same restore: `CREATE EXTENSION IF NOT
EXISTS pgaudit` ("extension "pgaudit" is not available"). A restore cannot install an extension's files, and
finding each missing piece by running the restore again is what had to end.

- **Asked before the run.** For a PostgreSQL archive, the `pg_restore --list` Kerno already ran for the
  database name is kept; its extensions and owners are read from it (no server) and the connection's metadata
  session is asked `pg_available_extensions` (cluster-wide) and `pg_roles`, off the UI thread. Only what the
  server lacks is said. If the list or the server cannot be read, nothing is shown and the restore runs as before.
- **Ticked by default.** A missing extension is left out unless unticked (its absence makes the restore fail
  anyway); missing owners tick K35's box, said with the reason, and the next file chosen unticks what the
  preflight ticked (D-108: owners never dropped silently). Leaving out goes through pg_restore's own
  `--use-list`: the list with the extension's `EXTENSION` and `COMMENT - EXTENSION` entries commented out,
  written as a new file (`create_new`, never through a link) in the temporary folder and removed after the run.
  The command shown and confirmed ends with "# leaves out of the archive the extension “…” (…)". What uses the
  extension may then fail: that failure is said, not hidden.
- **After a failure** the failed `CREATE EXTENSION` is read from the SQL the tool printed, as K35 (any language),
  and said only when `pg_available_extensions` lacks it (a refusal for rights names it too). One button retries
  without everything the view names (owners, privileges, extensions), through the same confirmations.
- **Owners in the list are printed bare.** An owner is matched against the whole end of the entry line, so a
  server role whose name holds a space is never taken for missing; a missing one with a space is named by its
  last word. The leave-out is not saved in a task: the check runs again at each open.
- Not done: no server here truly lacks an extension; the "not available" answer is the test server's own for
  `pgaudit`, through a stand-in pg_restore. Kerno never installs, updates or drops an extension for a restore.

## D-115 — What a newer version brings, read from its notes (K43; 2026-11-23)

- Address: `raw.githubusercontent.com/EvanPluchart/kerno/v<version>/docs/release-notes/v<version>.md`, the notes
  file of the tag (plain text, fixed once tagged), not the release's API (JSON, rate-limited, more to parse).
- Asked only when a newer version was found and checks are on (never with Settings off or `KERNO_NO_UPDATE_CHECK`),
  once per version per run, through the update's `Runner` (`curl`, HTTPS only, no redirect, 5 s, 64 KiB, the
  check's user agent). The dialog never waits: the block appears when the text arrives; any failure is silent.
- Outside text: control characters dropped, `**`, backticks and links' addresses removed, the summary and each
  lead capped, eight leads at most then "…and more". CLAUDE.md §1's sentence on the update check (one request
  to GitHub's releases page, which sends nothing else) is now short of this second request: the owner's to edit.

## D-116 — Calendar versions from 2026.11.1 (the owner, 2026-11-23)

- The owner's choice, after 0.3.1: versions are `YYYY.M.N`, the year, the month and the number of the release
  in that month, starting at 1 (2026.11.1, 2026.11.2, then 2026.12.1). The month has no leading zero: Cargo's
  versions are three plain numbers (`2027.1.1`, never `2027.01.1`).
- Nothing in the code changed for it: the update check compares three numbers (`update::Version`), so 2026.11.1
  is newer than every 0.x and is offered to them; the artifact names carry the version as written. It is one
  way: a 0.x published after it would never be offered.
- No pre-release suffix: the update check reads three numbers only.

## D-117 — A faster backup: pg_dump on several connections (K48; 2026-11-23)

After the simple restore's "Faster" (commit `80c50c4`), the owner asked for the same on the backup, then left it
to be done in autonomy for the next release.

- **What it is.** pg_dump reads several tables at once only into its directory archive (`--format=directory
  --jobs=N`): the simple backup's "Faster: back up on N connections at once" is exactly that, N the restore's
  (the machine's cores, 8 at most; `faster_jobs`, now shared by both). Off by default; shown for PostgreSQL
  beside the compressed archive only, the script being one file by one connection. Unticking gives the custom
  archive back, which is what was chosen before since the row shows only beside it; choosing the script unticks.
- **One state, no flag.** "Faster" is the format and the jobs field themselves: the directory format with the
  jobs field at N. The wizard therefore shows it in its own Format and Jobs fields and a task keeps it; the way
  back to the simple view does not call it a hidden change, and its reset keeps it. The directory format with
  other jobs, or none, is a hidden change, named and reset to the archive. The jobs field counts as a change only
  with the directory format, the only one pg_dump runs them for. The simple restore's "Faster" was called a
  hidden change by the same way back (its one-transaction default and its jobs), and its reset unticked it:
  fixed the same way (a bug of `80c50c4`, found here).
- **A folder.** The "To" row ends with a slash; the save panel's name is the folder's, as typed (an extension
  does not choose a format while ticked); the end says the folder's size (the sum of its files: pg_dump's
  directory archive is flat); Show in Finder selects it. A folder already there is refused before the run, as
  the wizard did (pg_dump's documentation says the folder must not exist); the run checks again just before
  pg_dump starts, and a folder found then is not the run's: nothing runs, nothing is removed. A failed or
  cancelled run removes only the folder it made. Left: the microseconds between that second check and pg_dump's
  own `mkdir`.
- **No cheaper compression.** zstd made the custom archive 2.5 times faster for the same size with
  pg_dump 17 (BENCH.md), but the client Kerno picks here, libpq 19.0's pg_dump, is built without zstd and lz4,
  and an archive compressed with them is readable only by a pg_restore built with them: a backup the default
  restore client of the same machine could refuse is not sure. The directory archive keeps pg_dump's default
  (gzip), which every pg_restore reads. Not built.
- **Measured.** BENCH.md: on the fixture database, whose one table holds 301 of 317 MB, "Faster" gains almost
  nothing (5.3 to 5.7 s against 5.7 to 5.9 s); on eight tables of similar size, 1.0 to 1.4 s against 3.5 to
  3.6 s. The hint says so in the view: one large table is still read by one connection.
- **MySQL and MariaDB: nothing.** mysqldump 8.4 (and the installed client) has no parallel mode; mysqlpump is
  gone from MySQL 8.4 (only the installed 5.7 client has it); `mariadb-dump --parallel` (11.8, in
  `kerno-mariadb`) works only with `--tab`, which has the server write one file per table on its own disk, not
  a script Kerno restores.
- **Not verified.** A hot standby that pg_dump cannot dump in parallel, a server with too few free connections:
  pg_dump's own message is in the output and the run ends as any failed backup (the failure path is tested
  with a stand-in pg_dump). No pass in the real app; captures were rendered offscreen (not committed).

## D-118 — A foreign key seen in the grid, followed in one gesture (K49; 2026-11-23)

The owner's request: a foreign key's column does not say it leads elsewhere, and the way there was the cell's
menu only. DBeaver's grid (`SpreadsheetPresentation.navigateLink`, `GridCellRenderer`'s link image) was read for
the behaviour; Kerno's code is its own, the jump itself is E3's, unchanged.

- **The mark is the header's.** A column of a foreign key carries the schema tree's foreign-key glyph (Link2) in
  the link colour after its name, its tooltip "→ shop.customers (id)"; a key of several columns marks each and
  names them, "(pa, pb) → s.pairs (a, b)"; a column in two keys has two lines. Worked out once each time the
  grid learns its table (`with_owner`, `set_edit_target`), never per frame. A key referenced by other tables
  gets no mark and no tooltip: the task allowed one, a second sign in every primary key's header was not
  calm, and the cell menu's "Rows of … referencing this one" stays.
- **The arrow is per cell, and only one or two at a time.** On the cell under the pointer and on the selected
  cell (never a selected row or column, which would put one on every row), when the key's values are all
  there. The cell is laid out as before without it; with it, the text is cut with an ellipsis before it and a
  number stands just left of it. Only a foreign key's cells follow the pointer (`on_hover`); the others pay
  nothing. NULL, a binary key (as the menu), a pending default or expression show none.
- **One way there.** The arrow, ⌘-click (Ctrl-click elsewhere) on the value, the key and the record view's
  arrow all run the cell menu's `GridAction::Follow` with the same number and label (`data::tab::follow_at`,
  also the value panel's): the same tab, filter and environment rules. The menu's entry now reads as the
  tooltip, "Open shop.customers where id = 42"; the tooltip adds "· ⌘-click or ⌘↓".
- **A pending value is followed**, as the menu already did: the cell shows it, the jump goes to it. Applying
  first is not asked; the referenced row may not exist yet, which the opened tab shows.
- **The arrow is its own target.** It stops the mouse down, so neither the cell nor the table starts a click:
  no selection, no row escalation, no edit; a double click opens one tab. A double click on the value still
  edits; shift and click still stretches a range; ⌘-click on a cell without a key does what it did.
- **The key: ⌘↓ (Ctrl+Down elsewhere) only.** The task proposed F4 "as DBeaver's"; DBeaver's own key for
  `core.resultset.navigateLink` is Alt+Space (`ui.editors.data` plugin.xml). Not taken: bound in the grid, it
  would also fire while a cell is being edited, where ⌥Space types a character on a Mac (and GNOME keeps
  Alt+Space for its window menu); a user can add it in the keymap file. ⌘↓ opens the selection in the Finder;
  in a cell being edited the input keeps it (a Mac) or the cell editor stops the command (Ctrl+Down on Linux).
  F4 is the editor's "Open Rows of the Table at the Cursor" in a query tab, which the conflict rule counts as
  overlapping a grid.
- **Query results**: marks and arrows where Kerno already knows the rows are one table's (the edit check of
  RES-51: PostgreSQL by the result's table OIDs, MySQL and MariaDB by the names the server sends), and the jump
  opens a table's tab (`QueryTabEvent::OpenData`); the value panel's "Open the row" works there too, which
  D-091's last sentence ruled out. A result that is not one table's (a join, a view, a key
  missing), and every result on a read-only connection (the check stops there), stays as before; SQLite
  results name no table and stay as before too. A SQLite table's data has both.
- WCAG: the link colour reaches 3:1 on every surface the marks are drawn on, the lowest 3.87:1 (light, an
  edited cell of a hovered row); `theme::tests::foreign_key_marks_meet_wcag`.

## D-119 — The AI assistant's context: nullability, keys and indexes (K50; 2026-11-23)

- **What is added**, for the tables a request is described with: each column's type and whether it can be
  NULL, the primary key, the foreign keys (columns, the table and columns they reference) and the indexes
  (their columns, unique or not), from `TableStructure`. The context holds names, types, nullability and
  key membership only; everything else of a structure is dropped by construction (`Detail::of` copies
  nothing else): defaults, comments, checks, generated columns' expressions, partial indexes' predicates,
  index definitions, row counts, each of which can hold a value.
- **An index part is sent only when it is exactly the name of one of the table's columns** (quotes and a
  trailing `ASC`/`DESC` aside). Any other part (`lower(email)`, `(data->>'kind')`, `coalesce(code, 'N/A')`)
  is sent as the fixed word `(expression)`; an index none of whose parts is a column is left out. A foreign
  key is sent only when its columns are the table's; its referenced table and columns are catalog names. A
  column's type is the engine's text for it: a MySQL `enum('a','b')` or `set(…)` carries its labels (a type's
  definition, already sent by J17's context, not a row's value; the owner's to veto).
  An automated review of the first form of this commit found expression parts sent as written; the tests
  with expression and partial indexes holding literals (core, PostgreSQL, MySQL, SQLite) fail without the
  check.
- **Where it comes from.** Types and foreign keys were already in the tab's completion catalog. Nullability,
  keys and indexes are read with `Session::table_structure` when the request opens, on the catalog's session,
  off the UI thread (4 at a time, 15 s each), each table once per panel. The navigator turns structures into
  tree nodes and keeps no `TableStructure`, and the one cache of structures (the data tab's) belongs to that
  tab: neither is reachable from a query tab without reshaping them, so they are not reused.
- **Bounds.** 30 tables read in full (`MAX_DETAILED`), the first of those chosen: the ones the text names, in
  the order it names them (a plan's or an error's statement first), else the tab's schema; per table 100
  columns, 12 foreign keys and 12 indexes, the rest counted ("… 7 more columns"). The 200 / 1,000 caps of
  D-068 stay; tables 31 to 200 keep the one-line form of names and types, which also gets the 100-column cap.
- **Form.** Under `- shop.orders (table)`, one line per column (`customer_id bigint not null`), then
  `primary key (…)`, `foreign key (…) references shop.customers (id)`, `index (…)` or `unique (…)`: a
  `CREATE TABLE`-like sketch a person reads in "What is sent…", not JSON.
- **Size**, the request of a sentence naming no table on the test server's whole `shop` schema (9 tables):
  2,530 bytes before, 3,510 after (`kerno-postgres` `ai_context::the_shop_schema_before_and_after`).
- **Waiting.** While structures are read the preview says "(reading the tables' keys and indexes…)" and Send
  waits, as for sample rows. A table that cannot be read is described by its catalog names and types.

## D-120 — The AI assistant as a conversation in a panel at the right of the window (K51; 2026-11-23)

- **Where.** A panel at the right of the window, beside the tabs (under the toolbar, over the status bar),
  as DBeaver's AI Chat is a view of the workbench, not of an editor. It shows the conversation of the active
  query tab; with no query tab active it says that a conversation belongs to one. Shown and hidden by "AI:
  Show or Hide the Assistant" (⇧⌘J, Ctrl+Shift+J on Linux; palette, Query ▸ AI Assistant), its Close button
  and the status bar's "AI" entry (there while the assistant is on or the panel shown). Shown and width are
  settings (`ai_panel`, `ai_panel_width`, 320 to 720 points, 400 by default), kept across runs.
- **One conversation per query tab, for the run only.** It lives in the tab (`QueryTab::ai_chat`) and goes
  with it: closing the tab stops its request in flight. It is never written to disk: it holds the model's
  text and the user's questions, the simplest way to keep nothing by surprise, and nothing to clear in
  Settings. "New conversation" (head of the panel, palette) clears the active tab's.
- **Messages.** One builder, `ai::build_chat(context, earlier turns, message, model)`; `build_payload` is it
  with no turn (D-068's "only way a body is made" holds). The system message is the rules and the schema
  context, once per send; each action's instruction moved from the system message into its user turn
  (`Action::message`), so a conversation can mix actions and plain follow-ups. Only whole exchanges are
  history: a question stopped or failed is shown with its note and not sent again.
- **Budget.** At most 20 earlier turns and 40,000 characters of them go with a message; beyond, the oldest
  exchanges are left out whole (the history never starts with an answer) and the thread says "Earlier
  messages are no longer sent" at that place. Nothing is summarised by the model. The new message always
  goes; the editor's query in it is cut at 20,000 characters and says so.
- **The editor's query** (the selection, else the statement at the cursor, as Run statement takes it) goes
  with a plain message or a Write SQL as a chip, on at each new message, removable for one. Not with Explain
  query, plan or error, whose statement is their subject. It is read again when the editor's selection or
  length changed while the panel shows (a comparison per frame, the split only then), and at Send; in a
  script over 1,000,000 characters only a selection is taken.
- **Sample rows** stay opt-in per message and go in that send's system message only. The model's answer to
  that message may quote them, and that answer goes back as a turn with the next messages, to the same
  endpoint: the owner's to veto (the other way is to leave such an exchange out of the history).
- **The four actions** ("AI: Write SQL…", "Explain query", "Explain plan", "Explain error", and the two
  buttons) open the panel on their tab with the message ready (its subject as a chip, the field focused);
  none sends by itself, as before. The panel of one request inside the query tab is gone.
- **Insert** (in place of the editor's selection, or on its own line at the cursor), **Replace** (the
  selection, else the statement at the cursor; its tooltip names it; else as Insert) and **Copy** under each
  closed SQL block of a whole answer; each edit one undo step, nothing run. A proposed fix is now inserted at
  the cursor like any SQL (Replace puts it in place of the failed statement), no longer after the text.
- **Streaming, built.** Every chat asks `"stream": true`; an answer sent as server-sent events is read as it
  comes (`ai::chat_stream`), within the same 4 MB and 5 minutes; a server that answers in one JSON body is
  read as before. Stop closes the connection at once; what came of the answer is dropped (only whole answers
  are kept and sent again) and "Stopped" said. A model's `<think>` is left out while it arrives too. Text is
  drawn as prose and code blocks only: no markup, no link, no image.
- **Keyboard**: Enter sends, Shift+Enter makes a line (the kit's `submit_on_enter`), Escape gives the
  keyboard back to the editor.
- **After the first pass in the real app** (four fixes, one commit):
  - The keyboard never stays in a panel that is gone. Each frame the panel is drawn, the root of the one
    drawn before is compared with it; when that one went (Close, the command, the status bar, its tab closed
    or another tab active) and still held the keyboard, the keyboard goes to the active tab's editor, or is
    let go so that the workspace takes it back when no query tab is active. It was left nowhere: no shortcut
    and no typing worked until a click.
  - Insert leaves statements that run each on its own (`ai::insertion`, checked with the statement splitter
    of the connection's dialect): at a caret, a statement before it that is not ended gets `;` right after
    its last word (before a trailing comment), in the same edit, one undo step; the SQL gets `;` when a
    statement follows it. Ending the earlier statement was chosen over a blank line, which the splitter does
    not take as a separator. A selection is replaced as before; Replace is unchanged.
  - Enter in another one-line field of the panel ("Rows to generate", K53) sends, as in the message field;
    Escape there gives the keyboard back to the editor, as everywhere in the panel.
  - The panel always fits: it is drawn no wider than the area beside the sidebar less an editor of 360
    points, follows a window made narrower, and takes the width the user chose again when there is room
    (that width stays remembered; only a drag changes it).

## D-122 — The AI assistant asked from a right-click (K53; 2026-11-23)

- **Where.** AI ▸ in the schema tree's menu of a table, a view, a materialized view (Ask about this table…,
  Explain this table, Write a query on this table…, Generate test data…) and of a column (Explain these
  columns), last before Refresh, after Tools ▸ and Filter ▸; an **AI** button in a data tab's footer (the
  table's four) and in a structure tab's bar (the four, then Explain these columns on the column selected in
  Columns); AI ▸ in a result grid's cell and row-number menus (Explain this result, Ask about the selection…)
  and in its column headers' (Explain these columns: the headers selected, else the one under the pointer),
  before Refresh where the menu ends with it. Built by the menus, not added to `actions()` nor to the grid's
  pure `cell_menu`/`row_menu`/`header_menu`, so the lists their tests assert are unchanged. Each entry is also
  a palette command ("AI: Explain This Table"…) acting on the active data or structure tab's table, else the
  active result, else the node selected in the tree, and an entry of Query ▸ AI Assistant.
- **Where the conversation lives.** Conversations belong to query tabs (K51). On a query's result it is that
  tab's. On a table, a data tab or a structure tab a query tab opens on the table's connection, in its
  schema (a MySQL table's database), titled "Ask · customers" (told apart from the table's own data tab
  "customers"): the user's script is never mixed into it, and its empty editor attaches nothing. The next
  question about a table of the same connection and database goes to that tab while its editor is still
  empty (asks never write in it), renamed for the new subject; its conversation goes on, the earlier
  exchanges kept in sight and sent within D-120's budget (New conversation clears them), the new subject as
  the chip. A tab the user typed in (an Insert counts) is theirs: the next question opens another. The real
  app's pass found five asks leaving five tabs titled "customers" (2026-11-23). "Open in a new tab" of
  "Generate test data…" still opens a tab of its own, "Test data".
- **Nothing goes by itself.** As D-120's four actions (K51's `open`): each entry opens the panel with its
  subject as a chip (× takes it off), the keyboard in the message field, and the whole first message in "What
  is sent…"; Enter or Send sends. The entries that need a
  question (Ask about this table…, Write a query…, Ask about the selection…) send nothing until words are
  typed. Off, every entry is greyed "(turn on in Settings → AI)" and every command says so and opens nothing.
- **What goes.** The message is built in core (`kerno_core::ai::ask`) from the table's structure as read
  (names, types, the tables its foreign keys point to and those pointing to it), never a default, a comment
  or a value. The subject and the tables linked to it are put first in the context and described in full
  (K50), whatever words the message holds, from the catalog or, while a fresh tab's catalog is not read yet,
  from the structure; Send waits for the catalog (`QueryTab::load_catalog` tells the panel when it arrives
  or fails). A result: its statement (a data tab's is the `SELECT` it ran with `?` in place of every literal,
  whatever is ticked: a filter's values are often a row's, from "Filter by this value" or a foreign key
  followed; `sql::without_literals`), its column names and types, its row count. Values go only by a tick of their own, off at
  each message: a result's first 20 rows, or the selection's cells (500 at most), each cut at 200 characters,
  binary values by their size; the tick says how many cells go ("Include the selected values (4 cells)").
  The tables' "Include sample rows" box is not shown beside it.
- **Generate test data.** `INSERT` statements for N rows (a field, 10 by default, 1 to 100) that respect
  types, NOT NULL, keys and foreign keys, naming the tables the rows depend on. Its answers' SQL blocks get
  "Open in a new tab" (a query tab on the same connection, nothing run) besides Insert. On a read-only
  connection or an environment that asks twice before a write (production), the entry says "(…: writes
  text, runs nothing)" and stays usable; the panel says the same. Not offered on a view.
- Not done: a selection of several tables in the tree (the tree has none, D-069). The tree's entries read the
  table's structure once more (the navigator keeps none, D-119); a data or structure tab gives its own.

## D-121 — Ask the assistant in the editor, fix an error in one click, both as a diff (K52; 2026-11-23)

- **What is sent.** "AI: Ask Here…": the schema context of J17 and K50 (the tables the SQL or the sentence
  names, read in full as D-119 says, "reading…" meanwhile and Send waiting), the selection, else the
  statement at the cursor, as "the SQL to change", and the sentence. On a line that is empty or blank nothing
  of the editor goes: the model writes from the sentence alone (`kerno_core::ai::inline::Inline::Ask` with no
  SQL). "Fix with AI": the statement the server refused and what the error view shows of it (message and
  code, detail, hint, `Failure::described`) and the character it pointed at, sent at once, no sentence asked
  (`Inline::Fix`). A refinement is the user's sentence with the turns so far (K51's `Turn`s), the schema
  once in the system message. The body is `ai::build_chat`'s, as every other request's; no sample rows on
  either path (there is no place to tick them); each request joins the session's "What was sent" through
  `ai_view::record_sent` and the card's "What is sent…" / "What was sent…" shows the exact body. SQL to change
  longer than `MAX_QUERY` (20,000 characters) is refused in words ("select the part to change"), never cut:
  a cut statement would come back as a diff that drops its end.
- **The proposal.** Only a closed ```sql block, or a closed block with no language, is a proposal
  (`inline::proposed_sql`, on K51's `segments`); `sql_block`'s fallback to the whole answer is not used, so
  prose is never offered to accept. A model that answers bare SQL without a fence gets its text shown with
  "Open in the panel" and nothing to accept (the owner's to change). Fitted to its place
  (`inline::replacement`): the buffer's line ending kept (CRLF in, CRLF out); over a statement whose `;` stays
  after it, the answer's own final `;` left out; at a caret, on its own line (`ai::placed`) and ended by `;`
  when text follows (else it would join the next statement). An answer equal to the text says "no change".
- **The diff** is a line diff (`inline::diff`, a longest common subsequence; lines compared without their
  ending, tabs as written; `ponytail:` past 4 million cells, every old line removed and every new one added).
  Drawn with the kit where it can: the lines it removes are tinted in the text by a range decoration (fill,
  the theme's danger at 25 %), and the request's place is framed by one while it waits. The kit's editor has
  no rows that are not text (no virtual lines, `inline_line.rs` lays out tokens within a row), its inline
  completion is one ghost string at the caret fed by a provider, its caret-anchored popover is
  `pub(crate)`, its hover and diagnostic popovers take text only, and its code-action menu opens on the kit's
  ⌘. that Kerno gives to Cancel; its `diff` component is a virtualised patch viewer with a header, its own
  focus, keys and a list that needs a fixed height. So the card is Kerno's: one element (`OverEditor`)
  that lays out its child in prepaint, inside `deferred`, from the editor's layout of that frame (its text
  bounds, line height and display map, as K37's `run_marks` reads them), under the place's last row, else
  above its first, always inside the editor's view. Each line of the card says `−`, `+` or nothing before
  it, in the editor's font, size (the zoom) and line height, tinted danger or success; soft wrap on wraps
  the card's lines, off scrolls them; ligatures follow the editor's setting.
- **Contrast** (`theme::tests::a_proposals_lines_read_on_their_tints`): the text on a removed and an added line
  of the card 14.24:1 and 14.27:1 in light, 12.23:1 and 11.04:1 in dark (danger at 14 %, success at 16 %
  over the background); the editor's text on a removed line tinted in place (danger at 25 %) 11.91:1 in
  light, 9.97:1 in dark, every syntax colour above 3:1 there (the selection's rule). The keys in the card's
  hints and tooltips are written as the system writes them (`actions::shown`: ⌘↩ on macOS, Ctrl+Enter
  elsewhere).
- **Keys.** The keyboard is in the card's field while it is shown, so the editor's keys (the completion list,
  Tab, vim) are untouched. In the field: Enter asks (or refines), ⌘↩ accepts (Kerno's ⌘↩ is Run statement
  everywhere, D-089: the card catches that command before the window does; the kit's own Ctrl/⌘+Enter event
  accepts too), Escape rejects and closes, ⌘. stops. In the editor ⌘↩ runs the editor's own text: the
  proposal is never in the buffer before Accept, so running cannot reach it, and Reject has nothing to undo.
  ⌘⇧H (Ctrl+Shift+H) opens the field, or gives the keyboard back to an open one; no other default, no key of
  the kit's fields or editor answers it on either system (tested).
- **Accept** is the panel's edit: the place selected, `replace` (one undo step), the new text selected; the
  card is closed first so that its own edit is not taken for a change under it.
- **Honest states.** A late answer is dropped by a generation bumped at Stop, at an edit that changes or moves
  the place (`inline::still_there` on every change of the text, and again when the answer arrives), when the
  tab is left (`QueryTab::hide`) and when it closes (`Drop` closes the request's connection, as the panel's
  does). After a drop the card says why and keeps only Close; ⌘⇧H starts again where the cursor is. ⌘. stops
  a waiting request before it cancels a running statement (a second ⌘. does that).
- **Fix with AI's place.** A result of a statement the server refused keeps the bytes of the editor it was
  read from (`ResultPane::source`; not an EXPLAIN's, a cancelled one or one cut off by a lost connection). If
  the text there changed, the one place where the statement is written whole is taken; written twice or
  not at all, it says "run it again, then Fix with AI". The chip beside the error's mark shows while the mark
  holds and no field is open; an edit hides it, the button under the error stays.
- **It respects the tab.** The diff is a proposal of text, as a paste is: a read-only connection, a
  production environment and vim mode do nothing more here; their rules apply when the user runs the
  statement.
- **Shared files.** `ai_view.rs`: `record_sent` (the log is that file's) and `AiPanel::adopt` ("Open in the
  panel": the exchange appended to the tab's conversation, each question as typed and as sent with its
  answer). The editor menu's two entries are added after the panel's by `ai_inline::editor_entries`, disabled
  with "(turn on in Settings → AI)" while off; the palette commands say how to turn it on and open nothing.

## D-123 — An update found while Kerno stays open: the wall clock, and once per version (K57; 2026-11-23)

Two users had to quit and reopen Kerno to be offered an update: the 6-hour timer of the checks counts only
the time the computer is awake (GPUI's timer, like `Instant`, stops in a sleep), so on a laptop six hours of
timer could be days; and the dialog showed once per run whatever the version.

- **The wall clock.** After the check 3 s after the window opens (D-045, unchanged), the timed checks look
  every minute (`update::TICK`) and when the window becomes active again; a check is due when none was sent
  in this run or six hours of wall time (`SystemTime`, through `Updates::clock`, which a test sets) have
  passed since the last one sent, timed or asked for (Help ▸ Check for Updates…, the About window). A minute's
  look costs one comparison of two clocks, nothing else.
- **A wake.** The look that first sees a sleep (the wall clock ahead of the executor's clock by more than a
  minute) does not check: the network is often not back at that moment, and a failed check waits six hours.
  The next look, a minute of waking time later, checks: within two minutes of the wake. The window activated
  before that look waits too. On macOS and Linux the executor's clock is `Instant`, which stops in a sleep
  (`CLOCK_UPTIME_RAW`, `CLOCK_MONOTONIC`); a clock that counted it would only skip this wait.
- **Never more often.** Inside the interval nothing is sent, however often the window is activated; the
  clock set back starts the interval again from there rather than checking at once. `last_check` lives for the
  run: each launch checks after 3 s, as before. Checks turned off send nothing; turned on again, the next look
  checks if the interval has passed. Offline is silent and waits the interval, as before (no retry sooner).
- **Once per version.** The dialog shows once per version per run: a version newer than the one offered is
  offered too (D-097's "a newer one only updates the status bar item" no longer holds); the same one or an
  older one (a release withdrawn) is not. Later and Skip this version keep their meaning.
- **A download not installed.** A version downloaded and checked but not installed (the quit question
  declined, `Phase::Ready`) gives way to a newer version found by a check: its download is removed, the item
  and the dialog offer the newer one. The same version keeps the download for the next click. If the quit
  question was on screen when the newer one arrived, answering it installs nothing: the item offers the newer.

## D-125 — The result's filter proposes its columns; foreign keys marked in more results (K59; 2026-11-23)

The owner's request after K40 and K49: the field that filters a query's result had no proposals, and a
foreign key was marked only in a table's data and in a result that could be edited.

- **One completion path.** The field "Filter the result on the server" is now the code editor on one line
  that the table's WHERE field is (`completion::condition_field`), drawn by one helper for both
  (`condition_input`: 24 px, Tab as J1's setting says, else the next control). Its proposals are
  `condition_completion`'s, given no table: the text completes as the end of `SELECT * FROM kerno_q WHERE`,
  the alias the result is really read under (`browse::QUERY_ALIAS`, now public), with a catalog of one
  relation holding the result's columns and their type names (a name the result shows twice once). The
  proposals are set when the field starts showing a result. A condition field proposes columns, functions and
  the words of a condition only: no table or alias name (the result's would be Kerno's `kerno_q`), which drops
  the table's own name from the table's field too.
- **Enter takes a proposal and only that.** The kit's list lets Enter go on after taking an item; on MySQL a
  second handler of the editor then applied the condition as it was before the item went in (seen in the
  result's field: the half-typed `full` run and refused, the field put back to it). The helper takes Enter
  first while the list is open, routes it to the list and stops it, in both fields.
- **Show Completions everywhere a code editor is.** Its shortcuts (Ctrl+Space, ⌘I) were bound under
  `QueryTab > mode == editor`, so they did nothing in a table's tab. They are now bound under `Input && mode ==
  editor`, as the kit documents: every code editor, the query's and both condition fields; one without
  proposals (the value panel, a structure's source) ignores them.
- **What the result's field also hears.** Being an editor in a query tab, the field now gets the keys bound
  under `QueryTab > mode == editor` (⌘\, ⌥↑/⌥↓, F4, ⇧F4, ⌘⇧L…), which act on the query editor, as they already
  did from the value panel's editor. Left as is: none of them writes in the field or runs its condition.
- **Where a column comes from.** PostgreSQL's row description gives each column's table number and column
  number; MySQL and MariaDB give the database, table and column under their own names; SQLite gives them through
  its column metadata, compiled into the bundled build (`SQLITE_ENABLE_COLUMN_METADATA`): rusqlite's
  `column_metadata` feature is turned on in `kerno-sqlite`, no new crate, `Cargo.lock` unchanged. The drivers
  already kept the first two (`Column::origin`, RES-51); SQLite's now goes in the same field. An expression or a
  literal has none, so no mark. A view's columns are the view's on PostgreSQL, MySQL and MariaDB: a view has no
  foreign key, so no mark. SQLite looks through a view and names the table it reads: such a column is marked as
  that table's.
- **One query, then the catalog.** On PostgreSQL every table of a result is named in one query
  (`Dialect::origin_names_sql`, `pg_class`/`pg_attribute` for the numbers seen), on the connection's own session
  in the result's database or one opened for it, never the tab's (the session RES-51 uses, now `side_session`),
  off the UI thread. The names are kept in the tab (cleared whenever its catalog is read again, so never across
  databases): a result read again (a filter, a sort, each auto-refresh) or another result over the same tables
  asks nothing. The keys come from the completion catalog the tab already holds (each
  relation's foreign keys): no table structure is read. The marks come after the grid's first layout: a column
  that gains one is drawn again wide enough for it (seen in a capture: the type beside it cut to a dot), the
  others keep the width they have. A result that comes before the catalog is marked when it
  arrives. Left: a key made elsewhere after the catalog was read is not marked until the catalog is read again
  (a statement of the tab that changes the schema, "Refresh Completion Metadata", a new tab, another database),
  as completion does not know it either.
- **One model for every grid.** `kerno_core::links`: per key, the column of the result that shows each of its
  columns (`KeyLink`), worked out once (`key_links`). A table's data and an editable result build it from their
  structure, so their numbering of jumps stays the cell menu's; any other result from the names above. The
  header's tooltip, the arrow, ⌘-click, ⌘↓, the cell menu's "Open … where …", the record view and the value
  panel's preview all read it. Following needs no editable result: a read-only connection and a join follow.
  The menu's "Rows of … referencing this one" stays for one table's rows only (it needs that table's key).
- **A key of several columns** is followed only with all its columns in the result; else each of its columns
  keeps the mark, its tooltip ending "· not followed: pb is not in the result", and no arrow.
- **A column in two keys** has both lines in its header's tooltip; its arrow is a button whose click opens a
  small menu naming the two jumps ("Open s.parents where id = 2", "Open s.others where id = 2"), each running the
  cell menu's entry; the arrow stays while its menu is open. ⌘-click and ⌘↓ follow the first, as before (the
  owner's to change: a key has no place to open a menu at).
- **A binary key** (`bytea`, `BINARY(16)`, a `uuid` kept as bytes) is followed: the condition is written with
  the engine's binary literal (`Dialect::quote_bytes`, `'\x…'::bytea` on PostgreSQL, `X'…'` elsewhere) in the
  opened tab's WHERE field, the label shortening it to its first twelve and last six characters around "…". The
  value panel's preview of the row still leaves a binary key out (it reads the row through text literals).
- **A table read twice** (a self-join) cannot be told apart by origins: a key's column is taken from the first
  column of the result that shows it.
- **SQLite's results stay read-only, with their own reason.** Now that their columns name a table, the RES-51
  check goes on to look the table up, which SQLite has no query for: the reason said was "no column comes from
  a table" under columns showing marks. It now says "on this engine a query's rows are not edited here; open the
  table from the tree to edit them" (`ReadOnly::NotOnThisEngine`).
- **Measured.** 300 columns over 20 tables (PostgreSQL, debug build): naming them 1.57 ms, with the keys 1.68 ms
  (BENCH.md); in the app under a UI test, from the result's columns arriving to the marks set, 39 to 74 ms (the
  test's executor turning between frames of a 300-column grid in a debug build). The frame times of K49 were not measured again: per frame the grid still looks up one key list per
  header and works out jumps only for the hovered or selected cell.

## D-124 — A DBeaver tunnel's jump servers, and what an import leaves out said with what to do (K58; 2026-11-23)

K41 reported a tunnel's jump server as not imported. DBeaver keeps them in the SSH handler's properties, as
`SSHUtils.saveHostConfiguration` writes them: `jumpServer.count`, then `jumpServer<i>.enabled`, `.host`,
`.port`, `.name` (the user), `.authType`, `.keyPath`, `.agentAuthSockPath`, and in the credentials file
`jumpServer<i>.password` and `.keyValue`; hop 0 is the first one reached.

- **As Kerno's dialog saves them.** The hops become the tunnel's jump hosts (J2): the system's OpenSSH and its
  `-J` list, `[user@]host:port` in DBeaver's order, a chain of any length (OpenSSH's own limit); the port is
  always written (DBeaver uses it, never `~/.ssh/config`'s), the user left out when DBeaver has none (OpenSSH
  then logs in as the local user, as DBeaver does), an IPv6 address in brackets. Read while `enabled`, at most
  `jumpServer.count` (5 when absent, DBeaver's default); numbers written as doubles are read (`2222.0`).
- **What a hop cannot have in Kerno.** `ssh -J` hands a hop Kerno's `-F` file only, never `-i`,
  `IdentityAgent` or a passphrase answer for another key; and OpenSSH logs in with no password here. So a hop's
  key file, its agent socket, its password and a key kept inside DBeaver are said, each with what to do
  (`ssh-add`, or the host in `~/.ssh/config`; a path read in the file is quoted as what DBeaver used, never
  inside a command to paste: it is the file's, not the user's); the hop is imported anyway, with its host, port and user,
  so the connection opens once the user's SSH setup has the key. A hop's saved password or passphrase is not
  imported: Kerno has no place for one (its secrets are the database password, the tunnel's password and the
  tunnel key's passphrase) and its OpenSSH tunnel would not use it; never put in the tunnel's own.
- **Left out, said.** A tunnel that logs in with a password keeps Kerno's own client, its password and no jump
  host: OpenSSH cannot log in with a password, and Kerno's own client has no jump hosts. A chain OpenSSH could
  not take (a word a shell would read: Kerno's rule for jump hosts) or a hop with no host: left out, said, the
  tunnel as before.
- **Said with what to check.** Every note of an import says what was left out, then what to do, in plain
  words ("certificate pasted in DBeaver, not in a file: save it to a file and choose it on the SSL tab"), once
  per connection. The preview shows them under each connection to import ("To check: …"), and the report after
  the import lists them connection by connection, one line each; both come from one list
  (`DbeaverImport::to_check`), DBeaver's type left uncreated included. A connection imported before (by its
  server, as K41) is still skipped: a re-import does not add the jump host to it.

## D-127 — The running mark is seen to breathe (K55; 2026-11-23)

A pass in the real app: the running mark of K37 (D-110), a play sign in a halo that breathed, did not look alive.
The tab is drawn again every 250 ms while a statement runs (D-110's ticker); the halo went from 10 % to 35 % of the
info colour over 1.2 s, so two redraws differed by a few per cent of a 17 px disc, mostly hidden by the sign.

- **Period: 1.5 s a breath**, six redraws: each breath shows the same six steps (1.2 s was 4.8 redraws, so the
  steps drifted from one breath to the next). The redraw rate stays at 250 ms: drawing the tab at the display's
  rate for as long as a statement runs would keep the processor busy for one mark.
- **Amplitude: from nothing to 50 %, and wider.** The halo goes from no halo at all (1.2 times the sign's width,
  behind it) to 50 % of the info colour at 1.6 times its width, on a cosine: no jump between two breaths, no
  blink, the steps of a breath 0, 12.5, 37.5, 50, 37.5 and 12.5 %. Half a breath apart, the fullest halo stands at
  2.06:1 (light) to 2.72:1 (dark) against the faintest, on the editor and on its active line; K37's reached 1.42:1
  to 1.67:1. `theme::tests::the_running_marks_halo_is_seen_to_breathe` holds 2:1 in both themes. The play sign
  stays solid: its shape says "running", the halo only that the server is still at work.
- **Room.** At its widest the halo is 16 px for a 10 px sign: the 12 px strip and the kit's 4 px gap before the
  line numbers. The marks are now centred on both (2 px further right than K37's): K37's halo, centred on the strip
  alone, was cut flat by the editor's left edge, which a wider halo made plain.
- **Less motion.** When the system asks for less motion (GPUI's `reduce_motion`), the halo is held at its fullest:
  the mark still says "running" by its shape and its halo, without moving.

## D-128 — Where the instance socket goes when the data directory is too deep (K56; 2026-11-24)

- **The case.** A Unix socket's path holds 104 bytes on macOS (108 on Linux), its end byte included. A data
  directory deeper than that left Kerno without its single-instance socket: "path must be shorter than SUN_LEN"
  at each start, and `kerno <url>` opening a second window instead of reaching the first (J4).
- **Where.** The socket stays `instance.sock` in the data directory whenever its path fits (103 bytes, the
  smaller of the two systems). Otherwise it is `<hash>.sock` in a folder `kerno-<uid>` of `XDG_RUNTIME_DIR` when
  it is set (Linux: per user, 0700), else of the temporary directory (per user on macOS; `/tmp` elsewhere).
  `<uid>` is the data directory's owner (read from its metadata: no `unsafe`, no new crate).
- **Private or nothing.** The folder is made at 0700; one found there that is a link, belongs to another user or
  is open to the group or to others is refused, and then no socket is used at all: the window opens as it does
  without one, and a URL is never sent to a socket another user could hold. The socket itself is 0600, as
  before.
- **One per data directory, the same in every build.** The hash is FNV-1a (64 bits) of the data directory's path
  bytes, written in a few lines: `DefaultHasher` may change between Rust releases, which would part a running
  instance from a newer `kerno <url>`. Not a security measure: the folder is.
- Both ends (the listener, the hand-off of `kerno <url>`, the start-failure window's check) call the same
  `instance::socket_path`.

## D-126 — Data compare: rows merged in key order, the script opened in a query tab, never run (K60; 2026-11-24)

Item 1 of `docs/ROADMAP.md` (TOOL-22), the owner's request of 2026-11-23 for the next release. DBeaver's data
compare is in its paid editions: nothing was read or ported; the references are Kerno's own schema compare (K30,
D-103), data transfer (J13) and pending-edit SQL. Choices:

- **Ways in.** "Compare data with…" on a table of the tree; the same entry in a data tab's menu, which here is
  the menu of its tab in the strip (the data tab's own toolbar and the grid's menus are other items' ground,
  `data/tab.rs` and `query/grid.rs`, and are left as they are); Server ▸ Tools ▸ Compare Data… and the palette
  (the active data tab's table, else nothing picked). The dialog is the schema compare's with a table field and
  a list of the tables there; both sides start on the table asked from, said as "the same table" until the
  target is changed.
- **Same family only**, as D-103, in the data compare's own words (`data_compare::refusal`). SQLite is refused
  in words in the tree and the dialog: its keys would need an order of their own (storage classes) and a
  driver test pairing, left for later.
- **The key** is one the **target** holds unique: its primary key, or a unique index without a predicate on
  NOT NULL columns (what `row_identity` takes the first of; picked in the dialog when there are several), on
  columns both tables have with the same kind of type. Each `UPDATE` and `DELETE` of the script is then
  addressed by a key the target's own server keeps unique, whatever its collation holds equal (`_ci`, PAD
  SPACE, `citext`): it changes one row at most. A key the source alone holds unique is not offered, and the
  dialog says why (corrected after the review of 2026-11-24: the first version also offered the source's keys,
  and a target holding `Bob@x` and `bob@x` under `_ai_ci` without a unique index got an `UPDATE` that changed
  both). A target without a key is refused in words before a row is read. The source's uniqueness is checked
  while reading, for keys equal in bytes; two source rows whose keys only the target's server holds equal are
  caught after the merge (below).
- **Keys equal for the server, different in bytes.** The merge matches keys by their bytes (the order below);
  a key the target's server holds equal to another of different bytes (`a` and `A` under `_ci`, `a` and `a `
  with PAD SPACE, `citext`, a uuid against text, `timestamp` against `timestamptz`) would otherwise come out as
  an `INSERT` and a `DELETE`. After the merge, each kept row only in the source is asked of the target by the
  target's own equality (`SELECT … WHERE key = literal`, the `WHERE` the script writes, a hundred rows to a
  query joined by `UNION ALL`, through the key's index), and each kept row only in the target is asked of the
  source the same way. A row the target holds whose twin was kept becomes one row (`data_compare::pair`):
  different, its `UPDATE` addressed by the target's spelling and also writing the source's spelling when the
  key is text of one type on both sides; the same, when nothing else differs and the spelling cannot be kept
  (a uuid against text, a time of another type). A row whose twin was not kept (beyond the cap, or a second
  source row the target holds the same), and a row only in the target the source holds, is `held`: no
  statement, a comment says why. Times of two precisions (`DATETIME(3)` against `DATETIME(6)`) are one key
  already in the merge: a temporal key is compared without the zeros that end its fraction. Beyond the cap the
  counts cannot be corrected this way: the tab's partial line says so.
- **The order both servers agree on.** Numbers and booleans by value, binary by its bytes (no collation
  applies to them); every other key column by the bytes of its text: PostgreSQL `CAST(k AS text) COLLATE "C"`,
  MySQL and MariaDB `CAST(CONVERT(k USING utf8mb4) AS BINARY)` (a `_bin` collation would ignore trailing
  spaces; a latin1 column's own bytes would not be the UTF-8 the driver hands over). The merge compares keys
  the same way (`sort::compare_cells`) and checks each side's keys rise strictly: a server that orders
  otherwise stops the compare with both keys said, instead of wrong counts. Proved with keys that sort `a, B,
  é, Z` in en_US and `B, Z, a, é` in bytes, on PostgreSQL (`COLLATE "en_US"`) and MySQL / MariaDB (`_ci`). The
  price: a text key is sorted by the server (its index is in another order); an integer key reads in its
  index's order.
- **Values as the engine types them.** Numbers by value (`1.50` is `1.5`), booleans in any spelling, times
  without trailing zeros in a fraction of a second, JSON without the whitespace between its tokens
  (`format::compact_json`; key order as printed: `jsonb` and MySQL's JSON order keys themselves, PostgreSQL's
  `json` and MariaDB's JSON, a text column, keep them as written, so a reordered key there is a difference),
  everything else byte for byte; NULL is not the empty string. JSON against a text column is compared as JSON
  (MySQL's JSON is a type, MariaDB's text). Each side's session is told first: read-only, UTC, ISO dates, the
  shortest exact floats (`SET default_transaction_read_only`, `TIME ZONE`, `DateStyle`, `IntervalStyle`,
  `extra_float_digits`; MySQL `SET SESSION TRANSACTION READ ONLY`, `time_zone`), so nothing it runs writes and
  two servers print one value alike. A shared column of another kind of type on each side is listed, not
  compared; columns only one side has are said, not compared. Corrected after the review of 2026-11-24 (group
  B): `extra_float_digits` is 3, exact on every PostgreSQL release (1 is exact from 12 only); MySQL and MariaDB
  print a `FLOAT` with six digits (1.2345678 and 1.2345679 both read `1.23457`), so a `FLOAT` column is read as
  `f + 0e0`, a DOUBLE printed whole, compared and written as such (a `FLOAT` column takes it back as it was);
  a row holding text that is not UTF-8 (a `SQL_ASCII` database) is shown, and its statement is a comment that
  says why: the script would have written U+FFFD in place of its bytes.
- **Streamed and bounded.** One `SELECT` per side, both at once, each on a session of its own; the merge holds
  one batch per side (the execution channel's back-pressure) and copies each difference it keeps into two
  compact arenas (`BatchBuilder`, `ResultStore`), never a batch. It keeps 10,000 differences or 64 MiB of their
  values, whichever comes first; beyond, the counts go on and the tab and the script say they show the first
  ones (once one is turned down nothing more is kept, so they are the first ones indeed: corrected after the
  review; the script is written off the UI thread, and Swap clears the deletes' tick). Large values are compared byte for byte as they arrive, no hash: a row is held whole while it is
  compared, since the drivers deliver it whole. Measured: 1,000,000 rows against 1,000,000 in 1.7 to 2.9 s, the
  whole process at 19 MiB of peak resident memory at most (`docs/BENCH.md`).
- **A snapshot per side.** Each side is one statement, so each is consistent with itself, not with the other:
  a row changed during the compare is compared as its server had it when its read began. The tab says so.
- **Cancel** stops both reads: the merge is dropped and both sessions are closed, which stops the statements on
  their servers (D-103's stop). The tab says how far it got.
- **The script, never run.** "Open script" writes into a new query tab on the target the statements that make
  it like the source, by the pending-edit generator (`edit_statements`) in the target's dialect: `INSERT` with
  the key and every written column for rows only in the source, `UPDATE` of the changed written columns keyed
  by the target's own key values, and `DELETE` for rows only in the target only when "Also delete what only
  the target has" is ticked (a count in a comment otherwise). Columns the target's server computes (stored or
  virtual, an identity it always makes) are compared but never written; a key that is an identity always made
  is written with `OVERRIDING SYSTEM VALUE` so the rows match after the script. Order: inserts (parents first
  along the table's own foreign keys), updates, deletes (children first); rows in a cycle come last with a
  comment. This order lets an updated row point at a new one and leave a deleted one; a unique value that
  moves from a deleted row to a new one fails until the deletes are run first by hand (said in the guide). No
  `BEGIN`/`COMMIT` is written, as K30's script: the heading says to switch the tab to manual commit to apply it
  all or nothing. A MySQL or MariaDB target with a `TIMESTAMP` column starts with `SET time_zone = '+00:00'`
  (the values were read in UTC); a PostgreSQL key a sequence makes gets a comment that its sequence did not
  move. Every comment line goes through `compare::commented`, so a key holding a line break never leaves SQL
  out of its comment. The target's rules apply when the tab runs it (read-only refuses, production asks twice).
- **Which types were written back.** A value is written as the dialect's literal of its server's text (bytes as
  a byte literal). The round trips ran the script and compared again for PostgreSQL text, integer, numeric,
  `timestamptz`, `jsonb`, `bytea`, `text[]` and an identity always made, and for MySQL against MariaDB varchar,
  int, decimal, `TIMESTAMP`, `datetime(6)`, JSON against text, varbinary and `AUTO_INCREMENT`. The big run
  compared, without writing back, uuid, `inet`, an enum, real and double, an integer array, date and time.
  Anything else is written the same way and was not tried: MySQL `BIT` and spatial types, PostgreSQL `money`
  under another `lc_monetary`, ranges, geometric types.
- **The view** is a tab (one per pair of tables, key and columns; not restored after a restart): both sides,
  Swap, Refresh, Open script; filters with counts (All differences, Only in source, Only in target, Different,
  and Same as a count), a column filter (the rows where one column differs, with each column's count); the
  differences in the kit's table, one row per key, a changed cell as `source → target`; the selected row's
  values whole on both sides in a panel beside it (the query tab's value panel follows a result grid and is not
  reused); copy as the grid copies (`export::export_to_string`: TSV, CSV, JSON, Markdown, SQL INSERT), the key
  alone, and ⌘C.
- **Not in this version**: another engine family or SQLite; a filter or a sample on either side; applying the
  differences from the tab (the script is the way); saving a comparison; more than 10,000 differences in one
  script (compare again after running it); keys whose text differs only by Unicode normalization (`é` composed
  and decomposed) are two keys unless the target's server holds them equal.

## D-129 — Which databases a PostgreSQL connection shows (K62; 2026-11-24)

- **The case.** A user's report: an account allowed into one database of a server that holds about twenty.
  Kerno listed them all, templates included, and the ones the account may not enter could be told apart only
  by clicking each, which failed in red. DBeaver lists the default database alone unless "Show all databases"
  is ticked (`PostgreConstants.PROP_SHOW_NON_DEFAULT_DB`), and two advanced switches add the databases that
  take no connection and the templates.
- **What the catalog says first.** `DatabaseInfo` carries `allows_connections` and `can_connect` (the CONNECT
  privilege), read in the query that lists the databases. A database the account may not open is dimmed and
  says so when opened, without any connection tried: knowing costs nothing, trying costs a failed login per
  click (and on some servers a line in the log or a lockout counter). A session refused anyway is said in plain
  words first, through the classifier of connection failures (SQLSTATE 42501 added).
- **Three choices, not DBeaver's three switches.** All (today's behaviour), "Those this account can open"
  (`can_connect`, no template), "Only the default database". DBeaver's switches combine into states nobody
  wants (templates shown but not the other databases) and its "unavailable" means `datallowconn`, not the
  privilege the report is about. The default database is always shown, dimmed if closed, and "only the default"
  falls back to "those this account can open" when the default is not listed: never an empty tree.
- **All stays the default for existing and new connections**: nothing changes for anyone who did not ask, and
  an empty tree on a new connection would read as "my data is gone" (CLAUDE.md §3 item 8). An import from
  DBeaver follows DBeaver: an imported connection shows what DBeaver showed (the default database alone when
  the switch was off, DBeaver's default). One difference: DBeaver's "Show all databases" alone still lists the
  databases the account has no CONNECT privilege on; Kerno's "Those this account can open" hides them.
- **PostgreSQL only.** MySQL and MariaDB list only the databases the account may see (`SHOW DATABASES` and
  `SCHEMATA` filter by privilege), and DBeaver has no such switch there; SQLite has one database. The select is
  not drawn for them and their connections save All.
- **Where it applies.** The tree (applied when it is drawn, from the saved settings, as the object filters are:
  a save shows at once, no reconnect) and every picker that runs inside a database (the toolbar's, the status
  bar's, the query tab's), which also never offer a closed database or a system one. The connection dialog's
  Database list keeps every database the account can open: it is how the default is chosen. The cue is one
  muted line after the databases, "N databases hidden", whose click or Enter opens the connection's dialog.
- **A global backup never leaves a database out without a word.** pg_dumpall would stop at a database the
  account may not open, so it is left out, and said where the databases are listed and as the first line of
  the run's log ("Left out, this account may not open it: billing"): a partial backup that does not say so
  would be trusted wrongly. The list is read from the server at each run; a saved task keeps only what the
  user unticked.
- **Left out**, the next steps if users ask: per-connection name patterns beyond the tree's object filters
  (Filter ▸ already hides databases by name, DBeaver's navigator filters), a filter per schema, anything for
  MySQL.

## D-130 — GitHub Actions run the checks and build the releases (2026-11-24)

The owner's word: "setup les CI github actions pour qu'on fasse nos build et release sur github directement",
since Actions are free on a public repository. It replaces his rule of 2026-11-13 (no Actions: the minutes
cost money), which he asked to remove from `CLAUDE.md` §5.

- **Two workflows, the local scripts inside.** `.github/workflows/ci.yml` is `scripts/check.sh` on runners;
  `.github/workflows/release.yml` runs `scripts/bundle-macos.sh` and `scripts/bundle-linux.sh` as a local
  release does, so a package built on GitHub and one built here come from the same steps. The scripts stay
  the local way; nothing was moved into YAML but the wiring.
- **A release is a draft.** A tag `v<version>` (checked against `Cargo.toml` before anything is built) builds
  the seven packages, writes `SHA256SUMS` and opens a draft release with the notes of
  `docs/release-notes/`. A published release is offered to every installed Kerno by the update check: the
  draft keeps the owner's "I try it before it is out". "Run workflow" is a dry run from any branch (the
  packages as artifacts; a draft named "dry run" only when asked).
- **Runners.** macOS: `macos-15` (Apple Silicon, an Xcode that still carries the Metal compiler); the
  script's launch check runs there (a window appears, the app quits). Linux: `ubuntu-24.04-arm`, because
  the build image is arm64 and cross-compiles x86_64 (D-066): the same image, natively. Each architecture's
  packages are started in clean containers on a runner of that architecture: the first run showed that an
  AppImage does not start under the runner's qemu-user (its ELF header carries the AppImage mark, which the
  kernel's qemu rule does not match), where Docker Desktop on a Mac runs it; so on GitHub nothing is
  emulated, not even for the check (`scripts/check-linux-packages.sh [arch]`).
- **Tests.** macOS runners have no Docker: the tests that need a server print why and skip themselves; the
  Linux job starts the `kerno-*` containers, the legacy MySQL ones included, under `xvfb-run`.
  `--no-fail-fast`, so that one run reports every crate.
- **Supply chain.** Every action is pinned to a commit (the version in a comment), as the build image pins
  its downloads; the token is read-only except in the job that opens the draft; no secret is used (the
  macOS build is signed ad hoc, as before). Release builds used no cache at first; D-134 changed that.
- **Measured (2026-11-24).** CI: lint 7 min, macOS tests 21 min, Linux tests 16 min. Release: macOS 15 min,
  Linux 22 min (about 9 min per architecture), the whole run under 30 min.
- **What the first runs found.** The workspace tests had never run on Linux: 13 of the app's fail there
  (shortcuts that collide with the kit's on Linux, backup tools, folder pictures, one font metric). They are
  K65's (D-132), which made that job green.
- **Not in this decision.** A Windows build (K64 is its first step); a stable signing identity or
  notarization (they need secrets and an Apple account); Dependabot for the pinned actions (update them by
  hand, with their hash); the site.

## D-131 — Windows, step 1: the workspace builds there, one home per Unix concern (K64; 2026-11-24)

- **What is proved, and what is not.** Nobody has seen Kerno on a Windows screen. What a GitHub runner
  (`windows-2025`, `.github/workflows/windows.yml` on the `windows` branch) proves: every crate and target
  compiles for `x86_64-pc-windows-msvc`, clippy is clean there with `-D warnings`, `kerno-core`'s tests pass
  there, and a release `kerno.exe` prints `kerno <version>` for `--version`. No window was opened, no UI test
  ran, no database was reached (the runners have no Linux containers). This Mac cannot compile for Windows
  (ring and SQLite need a Windows C toolchain): the runner is the only compiler.
- **One home per concern, a Unix side and a Windows side**, instead of `#[cfg]` at each call site. The Unix
  sides are today's code moved, byte for byte where it was Unix-only (`instance/unix.rs`,
  `openssh/unix.rs`).
- **Private files and folders** (`kerno_core::private`): `file_options()` (0600 from the creation),
  `create_dir()` (0700), `restrict()`, `mode()`. Used by the password file, the store and its copies, the
  logs, the backup wizard's object list, the update's folder, the OpenSSH tunnel's folder. On Windows nothing
  is set or read: no access list without a new `unsafe` or a new dependency. A file or folder made under the
  user's profile (`%APPDATA%`, `%LOCALAPPDATA%`, `%TEMP%`: Kerno's data directory and temporary folders)
  inherits the profile's list, which grants the user, SYSTEM and the administrators only. One made elsewhere
  (a `KERNO_DATA_DIR` outside the profile) gets what that folder grants, which may be more: Unix's explicit
  mode had no such dependence. `mode()` answers `None` on Windows: nothing claims to know.
- **Checks that cannot be made on Windows.** `.pgpass` other users can read and a `.my.cnf` anyone can change
  are refused on Unix (libpq's and MySQL's rules); on Windows Kerno cannot tell, and reads the file (libpq's
  check is compiled for Unix only, as recalled, not re-read for K64; MySQL's rule is about Unix modes). In
  practice no password file is read on Windows yet: `HOME` is not set there, and libpq's file is
  `%APPDATA%\postgresql\pgpass.conf`. A program is "executable" on Windows when it is a file (no execute bit;
  the extension decides), for the password command and the client tools.
- **The running instance (J4) on Windows: a named pipe, and a proof.** Pipe names are one namespace for the
  machine, and the other end of a pipe cannot be checked to be this user's without a system call
  (`GetNamedPipeServerProcessId` and the process's token) that the no-new-`unsafe` rule leaves out. The model,
  in three lines:
  - **What proves the peer**: reading the user's data directory. The listening Kerno writes `instance.pipe`
    there (a private file): its pipe's random name (`\\.\pipe\kerno-` and 32 hex digits) and a random 32-byte
    token, both from `getrandom`. The client sends a fresh nonce; the instance answers its own nonce and
    SHA-256(token ‖ client nonce ‖ "server"); the client checks it, sends SHA-256(token ‖ instance nonce ‖
    "client"), and only then its line, which the instance reads only once that proof checks. The token never
    crosses; fixed sizes, a timeout on every read (5 s for the client, 2 s for the whole exchange on the
    instance's side), the line capped at 64 KiB as on Unix. Digests are compared with `==`, not in constant
    time: no helper for it in the crate's reach, and a local peer timing a 32-byte comparison learns too
    little. `sha2` 0.10 (already locked, the app's update checksums use it) is added to `kerno-core` for
    Windows and its tests: no new package in the lock.
  - **What a hostile process of another account can do**: take a pipe name before Kerno makes it (then
    nothing it can prove: the second Kerno sends it nothing and opens the URL itself; the first one makes a
    pipe under a new random name), and keep the pipe busy. **What it cannot do**: receive a URL (it cannot
    prove it holds the token), make Kerno open one (it cannot prove it either), or reach the pipe from another
    machine. This holds while it cannot read `instance.pipe`: true under the profile; a `KERNO_DATA_DIR` outside
    it gives the token to whoever can read that folder, so the URL crosses without its password all the same
    (`instance::without_password`: the password of `user:password@` and every option the URL parser takes for a
    secret; the running Kerno asks for it when it connects).
  - **A process of the same account** is not defended against, on Windows as on Unix: it can read the data
    directory, as it can read the password file's key.
  Any failure (no file, a file not in Kerno's form, a missing or wrong proof, a timeout, a short read) means
  "no Kerno of mine is there": nothing more is written, the second Kerno opens the URL itself and logs why
  (`main.rs`, never with the URL). The file is removed when the listener goes and when Kerno quits
  (`instance::forget`); one left by a crash is replaced at the next start. One difference with Unix: a
  socket answers a connection before anyone accepts it, a pipe proves itself only once the window serves it;
  a second Kerno started in the moment between the first one's load and its window waits up to 5 s, then
  makes a pipe of its own (the first one's later URLs go to the second's).
- **The system OpenSSH tunnel (J2): Unix only for now.** It forwards a Unix socket and asks its questions on a
  second one; neither std nor tokio has Unix sockets on Windows, and Windows' OpenSSH forwards none.
  `OpenSshEnv::detect` returns `None` on Windows, so new connections take the built-in client, and a
  connection saved with "system OpenSSH" says "Tunnels through the system's OpenSSH are not available on Windows
  yet; use the built-in client" (the dialog and the connection error). `Forward` is an empty enum there.
- **The SSH agent on Windows**: russh's named-pipe client, no new dependency or feature: the connection's own
  pipe, else `SSH_AUTH_SOCK`, else `\\.\pipe\openssh-ssh-agent` (Windows' OpenSSH agent, which 1Password's
  replaces when it is on), as Windows' `ssh` looks for it. A saved name may come from an imported file, and a
  pipe of another machine (`\\host\pipe\x`) would make Windows log in to that host over SMB with the user's
  credentials: one rule (`ssh::is_local_pipe`), for the saved name and `SSH_AUTH_SOCK` alike, accepts only
  `\\.\pipe\` (any case) followed by a name with no further `\` or `/` and not `.` or `..`; anything else (a
  host, `\\?\UNC\…`, a drive path, a Unix socket's path from a macOS export, the forward-slash spelling) is
  refused before any open, saying what was found and what a valid name looks like. So an imported connection
  can make Kerno open a pipe of this machine only. On Unix the same field is a Unix socket's path (the built-in
  client and OpenSSH's `IdentityAgent`): a local socket, no network; unchanged. Compiled and its rule tested
  on every system; never run against an agent on Windows.
- **No console window.** A release build is a GUI program (`windows_subsystem = "windows"`, as Recto's): no
  console opens with it. `--version` and `--help` print when their output goes to a pipe or a file (the
  workflow checks `--version` that way); typed in a console they print nothing, since attaching to the parent's
  console (`AttachConsole`) takes `unsafe`. Debug builds keep the console.
- **Smaller.** PostgreSQL's cancel request over a Unix-socket host is Unix only (tokio-postgres has no such
  host elsewhere). Tests that run `/bin/sh` scripts, set modes, make symbolic links or need the OpenSSH tunnel
  are gated to Unix; each gated test says why; Windows twins where cheap (the name file's form, a URL through a
  real pipe, a pipe without the token, OpenSSH not offered), and the logic tested on every system (the proof,
  the password's removal, the agent's rule, the private files' answers).
- **Not on Windows yet, in the order they should come**: an installer or a zip and the in-app update's install
  (`update::artifact` names nothing on Windows: an update opens the release page) and the update check itself
  (it runs `curl` from `/usr/bin`; Windows has `curl.exe` in `System32`); the home folder (`HOME` is not set:
  `~/.ssh/known_hosts`, `~/.ssh/config`, `.pgpass`, `.my.cnf` are not found; `%USERPROFILE%` and libpq's
  `%APPDATA%` places); detection of `pg_dump.exe`, `mysqldump.exe` and the other local clients (their names
  have no `.exe`, their places are Unix ones); the password-command presets (`aws`, `op` are looked for without
  `.exe`); the system OpenSSH tunnel (a TCP loopback forward and an askpass channel on a named pipe); Pageant
  for the agent; the executable's icon (a resource compiled in by a build script: a build dependency such as
  `winresource`, or `rc.exe` from a `build.rs`); the start-failure window's "is another Kerno using this
  data" check, which runs on the UI thread and on Windows may wait up to about 7 s for a pipe that exists and
  does not answer (CLAUDE.md §1: the UI thread never waits on I/O); UI tests and the container tests on
  Windows; a pass in the real app.

## D-132 — The tests on Linux, and what they showed broken there (K65; 2026-11-24)

- **How it was run.** The workspace's tests on GitHub's `ubuntu-24.04` runner, the `kerno-*` containers up
  (legacy MySQL included), `xvfb-run -a cargo test --workspace --no-fail-fast -- --test-threads=3` with
  `KERNO_REQUIRE_CONTAINERS=1`, from a probe workflow on the branch `linux-tests` (not merged: `ci.yml`'s
  `test-linux` job is the lasting one). Nobody opened the Linux app itself.
- **Linux defaults changed.**

  | Command | Before (Linux) | After (Linux) | Why |
  |---|---|---|---|
  | Query History | Ctrl+Y | Ctrl+Alt+E | Ctrl+Y is the text fields' only Redo on Linux |

  Query History has no key context, so its Ctrl+Y took Redo from every text field and the editor. Ctrl+Alt+E is
  DataGrip's Browse Console History; DBeaver has no key for it. macOS keeps ⌘Y. Written per platform in
  `COMMANDS` with `cfg!`; the keymap file, the tooltips and Settings ▸ Shortcuts show the platform's.
- **Kept: Format SQL on Ctrl+Shift+I.** In debug builds (the tests) the kit binds its inspector (GPUI's tool for
  developers, ⌘⌥I on macOS) to Ctrl+Shift+I; a release build has no inspector at all (`gpui-component` compiles
  it only with `debug_assertions` or its `inspector` feature). Format SQL wins over it as ⌘↵ wins over Confirm,
  and no user loses a key they use.
  DBeaver's Ctrl+Shift+F was not taken, to keep the guide's rule that ⌘ on macOS is Ctrl on Linux. The test
  that lists the global defaults over a key of the kit lists it on Linux only.
- **File times on Linux.** Linux stamps a file with a coarse clock that can be a tick behind
  `SystemTime::now()`. Two checks compared a file's time with the clock and went wrong there. A cancelled backup
  into a new file could keep its incomplete file: a file that was not there before the run is now the run's,
  and a file it replaces is compared with its own time before the run, never the clock. A folder picture
  written just after a prune was called could be removed by it: `folder_dialog::write_icon` writes it under
  another name, sets its time from the clock and only then renames it. Both paths run on macOS too; what the
  user sees there does not change.
- **Tests made platform-aware**, each saying what is true on each system: Ctrl+Left moves a word in Linux text
  fields (the refusal on the Shortcuts page names `MoveToNextWord`); the editor adds a cursor with Shift+Alt+Up
  / Down and goes to its start with Ctrl+Home on Linux (the kit's keys; FEATURES says so); the search key is
  pressed as `secondary-f`; Ubuntu's OpenSSH records host names hashed, so the test asks `ssh-keygen -F`;
  Debian's `/usr/bin/pg_dump` is `pg_wrapper`, which reports the default version and dumps a remote server with
  the newest client, so the "older pg_dump fails" test takes the first older real binary; the command box's
  padding is read from the layout (7.5 px at the tests' 15 px text) instead of assumed (8 px and a border), and
  Linux's short `/tmp` gives a command the box holds whole where macOS's long temporary path reaches its bound;
  the wizards' `tap` scrolls until a field is whole before clicking its middle (a field cut at the page's edge
  took no click on the runner, where the page lays out a few pixels taller).
- **What the runner installs.** `scripts/install-linux-deps.sh` adds the PostgreSQL project's apt repository and
  its PostgreSQL 17 client: Ubuntu 24.04's is 16, and pg_dump never dumps a newer server. The key is the one
  the distribution's `postgresql-common` ships when it does, else postgresql.org's, and it must have the
  fingerprint `B97B 0AFC AA1A 47F0 44F2 44A0 7FCC 7D46 ACCC 4CF8` or the script stops.
- **Test certificates.** `scripts/test-env.sh` gives the client certificate two extensions (not a CA, client
  authentication), so that every OpenSSL writes X.509 v3; before 3.2 OpenSSL wrote v1 without one, which
  rustls refuses. Certificates already generated are kept.
- **Skipped on Linux: none.** The ignored tests are the three measurements ignored on every system.
- **Races the slower runner showed** (one run of four on the same code): a backup from the tree showed
  `--schema` for a single ticked table while the schema's tables were still being listed (Start waits for the
  list, so nothing wrong ran); a schema not listed yet now counts as partly ticked when a table of it is ticked.
  The lock test of the foreign-key preview advanced the test clock once before the client had set its 10 s
  timer; it now advances it at each try. Seen in that run too and not addressed, as they could not be
  reproduced: `every_owner_of_a_session_closes_it_when_it_goes_away` (a MySQL session still idle in a
  transaction when measured) and `updates::update_installs_the_checked_release_and_starts_it` (the tabs not yet
  stored at the relaunch).

## D-133 — Windows, step 2: a zip in the release, a preview (K66; 2026-11-24)

The owner asked for the Windows package in the release itself, not only a build in the CI.

- **A zip, not an installer.** `kerno-<version>-windows-x86_64.zip`: one folder with `kerno.exe`, the
  licences, the notices and the README, listed in `SHA256SUMS` with the seven other packages. An installer
  (and with it the in-app update's install) is the next step: it needs a tool and choices (per user or per
  machine, the Start menu, uninstall) that a first package can do without.
- **Nothing to install beside it.** The C runtime is linked in (`+crt-static` for the MSVC target, in
  `.cargo/config.toml`): the executable imports no `VCRUNTIME140.dll`, checked on the built file.
- **The icon** is a resource of the executable, numbered 1, the one GPUI loads for its windows: one `.ico`
  made from the PNGs of `assets/icon/`, compiled in by the app's build script with `embed-resource`, which
  GPUI already brings on Windows (no new package in the lock).
- **Launched once by the CI.** As the macOS bundle, the script starts the app on a scratch data directory and
  an in-memory secret store, waits for its data, checks that it still runs, and stops it. A picture of the
  screen is kept with the run: the first, and so far the only, look at Kerno on Windows (the window, the
  toolbar, the empty states, the taskbar icon: drawn). GitHub's runner has no graphics card: the app runs on
  the software renderer there.
- **A preview, said as one** in the release notes until a person has used it: no update check (it runs
  `/usr/bin/curl`), no home folder (`~/.ssh`, `.pgpass`), no detection of the local clients, no OpenSSH
  tunnel, private files that rely on the profile's access list (D-131).
- **A dry run's draft only from `main`.** "Run workflow" with "draft" from another branch built the nine
  files, then GitHub answered HTTP 403 to the creation of the release with the job's token, which had
  `contents: write`; the same run from `main` opened its draft with the nine files (checked, then deleted).
  My reading: a release whose target is a commit that changes workflow files needs a permission the job's
  token cannot have. From a branch, a dry run without "draft" keeps the packages as artifacts.

## D-134 — A release in about 15 minutes instead of 25 (2026-11-24)

The owner asked why a release took 25 minutes, then to make it faster. Measured on the first releases: the
three builds run side by side, each compiling about 500 crates from nothing on a runner of 3 or 4 cores;
Linux was the longest (21 min: the image, then two architectures one after the other), Windows 20, macOS 13.

- **Linux: one runner per architecture.** `scripts/bundle-linux.sh [aarch64] [x86_64]` builds what it is
  told; the release's `linux` job is a matrix of the two, both on arm64 runners in the same image (aarch64
  native, x86_64 cross-compiled, as before). Measured: 11 and 10 min instead of 21.
- **macOS and Windows: the dependencies come from a cache.** A cache saved by a tag's run can only be read by
  that tag, so a release cannot feed the next one; a run on `main` can. `ci.yml` therefore builds the two
  packages on every push (`macos-package`, `windows-package`), which also proves them at every push, and
  saves their compiled dependencies under a key that `release.yml` reads without saving (`shared-key`,
  `save-if: false`). Kerno's own crates are always compiled by the release itself: the cache holds
  dependencies only (the action's rule). Measured: Windows 7.5 min instead of 20, macOS's build 4.5 min
  instead of 11.
- **Why this is still a release I trust.** The dependencies are the ones `Cargo.lock` pins, compiled by the
  same toolchain on the same kind of runner; cargo checks each cached unit against its inputs before using
  it; the key changes with the lock file and the toolchain. What a clean build protected against (a stale
  or tampered cache) is narrowed, not gone: caches are written only by this repository's own workflows on
  `main`.
- **Linux keeps whole builds**: its target directory is inside the build container, out of the cache's
  reach. Putting it within reach (a bind mount, the pruning the action does, root-owned files) or caching
  the image is the next step if 11 minutes is still too long.
- **The disk image step is retried.** The first measured run failed in `hdiutil create` after a good build
  and launch check, with no message (`-quiet`): a known "Resource busy" of busy machines.
  `scripts/bundle-macos.sh` now tries five times and shows hdiutil's own words.

## D-136 — Windows, step 3a: the home folder, the update check, the local clients (K67; 2026-11-24)

One of the owner's picks for the next release ("A1 A2"): the Windows preview goes from an app that starts to
one that finds the user's files, its updates and the backup tools.

- **What is proved, and what is not.** A probe workflow on the branch `windows` (not merged) ran on GitHub's
  `windows-2025` runner, green: check, clippy and `kerno-core`'s tests, then a PostgreSQL 17 and a MySQL 8.4 that
  the workflow initialises and starts itself on the test containers' ports, and the K67 tests against them and
  against the runner's own profile (green: runs 45438156510 and the final commit's; red on purpose,
  each new runner test failing under its mutation: run 45444618744). Those tests are gated to Windows and to `KERNO_K67_RUNNER`
  (`testing::k67_runner`), so they never run on a developer's Windows by accident. Nobody opened the app on
  Windows: the dialog's hint, the Local clients page and the absence of console windows were not seen.
- **One home folder**, `kerno_core::home`: `HOME` on Unix, read as before; on Windows `USERPROFILE`, else the
  profile's known folder (`directories`). `USERPROFILE` first because every Windows session sets it to the
  profile, and a run can change it, as `HOME` on Unix; the known folder is the same folder when it is set.
  Every reader of the app goes through it: the built-in SSH client's `known_hosts`, the OpenSSH detection, the
  password files, the AI endpoints' import, the save panels' fallback, the backup folder's default. The readers
  tests drive still take the home as a value (`PasswordEnv`, `openssh::host_aliases`). A typed `~/x` is under
  the home on both systems, `~\x` too on Windows (`home::expand`, `std::path::is_separator`).
- **Password files on Windows.** PostgreSQL: libpq's `%APPDATA%\postgresql\pgpass.conf`, or `PGPASSFILE`,
  found through the roaming application-data known folder, the one libpq asks Windows for; `~\.pgpass` is not
  read there. It is read without a permission check: Windows has no modes for Kerno to read (D-131). MySQL and
  MariaDB: the MySQL 8.4 manual's list of option files for Windows has global files (`%WINDIR%`, `C:\`, the
  install's folder), `--defaults-extra-file` and `%APPDATA%\MySQL\.mylogin.cnf`, which is encrypted by
  `mysql_config_editor` and not read by Kerno on Unix either: no per-user file, so Kerno reads none on Windows,
  and the dialog says "Left empty, Kerno connects without a password". One change on Unix: `PGPASSFILE` is now
  read when `HOME` is not set (libpq does so); with `HOME` set nothing changes.
- **The update check on Windows** runs `%SystemRoot%\System32\curl.exe`, shipped since Windows 10 1803, by its
  absolute path: `SystemRoot` is taken only when it is a drive's absolute path (`X:\…`), else `C:\Windows`
  (`update::windows_curl`). Never a bare name, which Windows would look for in the application's folder, the
  current folder and `PATH`, where a `curl.exe` put there would run at every check and decide what is
  downloaded. Missing (an older Windows), running it fails and the check says nothing, as offline; on Unix
  `program()` gives the first of its absolute paths in the same case. The same arguments as on Unix
  (`--disable` first, the redirect not followed). A newer version still opens the release page: the
  installer is another item.
- **The local clients on Windows**: names end in `.exe` (`std::env::consts::EXE_SUFFIX`, so Unix is
  unchanged); the places are the installers' folders under `%ProgramFiles%`, read and never assumed:
  `PostgreSQL\<n>\bin` (EDB's installer, said "EDB installer"), `MySQL\<product>\bin` and `MariaDB <X.Y>\bin`
  (said "Program Files"), then `PATH`, split with `std::env::split_paths`; none of the Unix fallback folders. A
  folder is recognised through links and Windows' short names (the image puts MySQL on `PATH` as
  `C:\PROGRA~1\…`): one install, the installer's. The `\\?\` that resolving a path puts before a drive letter is
  removed (`tools::real_path`): the folder is shown to the user and compared with folders saved without it.
  A relative folder of `PATH` (`.`, `bin`) is never searched, on any system: it names a folder of the current
  directory, and a tool put there would run. Every tool runs by an absolute path: a detected install's
  folder (links resolved), or a folder the user added, never a name looked up by Windows.
- **Running and stopping a tool** is the same code on both systems: the password goes to the child in its
  environment (`PGPASSWORD`, `MYSQL_PWD`), never on its command line, and the inherited `PG*`, `MYSQL*` and
  `MARIADB*` variables are removed first; on Windows the names are compared without case, as Windows reads
  them (the runner itself sets `PGUSER` and `PGPASSWORD` for the whole machine). Nothing in that path was
  Unix-only (no option file with a mode, no `/dev` path, no `nice`). A cancel kills the child
  (`Child::kill`: a signal on Unix, `TerminateProcess` on Windows) and waits for it; pg_dump's parallel jobs
  are threads on Windows, not processes, so nothing is left behind.
- **No console window.** A release `kerno.exe` is a windowed program (D-131): every console program it starts
  would open a console of its own. The tools, their `--version`, the restore wizard's `pg_restore --list` and
  `curl.exe` start with `CREATE_NO_WINDOW`
  (`tools::no_console`, std's `CommandExt`, no `unsafe`). Not seen: the runner's tests run from a console.
- **Not on Windows yet**: the password command's presets (`aws`, `op` are looked for without `.exe`); a MariaDB
  installed on Windows may ship a real `mysqldump.exe` beside `mariadb-dump.exe`, which detection takes first and
  the command building reads as MySQL's (its name; that code is another item's, and no MariaDB was on the
  runner); the start-failure page still says "Set HOME" when no data folder is found; the installer, the
  OpenSSH tunnel, Pageant, and a pass in the real app (ROADMAP, Windows).

## D-164 — Redis and Valkey in the app, part R2: a preview that browses keys and reads values (K90; 2026-11-30)

The plan's R2 (M13 ▸ Redis ▸ Parts), on D-162's driver: a user picks Redis in the picker, connects to Redis or
Valkey, browses keys and reads values, and nothing writes. The console (R3), edits and their asks (R4), the
administration (R5) are later parts. Every fact below was asked of `kerno-redis` (Valkey 9.2.1) and
`kerno-redis8` (Redis 8.12.0) by `ui_tests/redis.rs`, each test on both.

- **Offered as a preview.** `Engine::ALL` holds Redis after SQL Server; its card says "Redis", "Redis and
  Valkey" under it (typing "valkey" in the picker finds it) and Preview, with the neutral glyph: Redis's
  trademark policy says nothing that allows its logo (M13 "Logos"), `THIRD_PARTY_NOTICES.md` says so. Its four
  URL schemes open it (dialog, `kerno <url>`, a second instance: one parser); export and import carry it. The
  driver is registered in the app, `kerno-cli` and the UI tests. The command line and `kerno mcp` refuse it in
  words before reading any text ("run SQL only: open Redis connections in the app"; `cli::run::statement`
  refused a `GET k` as an unreadable statement first, seen).
- **The dialog.** User optional (the server's `default`), the Database field a number (said in the form, "0 by
  default", no "List…"), no bootstrap statements, commit mode or local client on Advanced; TLS words of D-162
  (prefer is plain TCP, TLS has a port of its own, verify-ca does not check the name); the read-only sentence of
  R4 and "nothing in this version of Kerno writes to a Redis server, whatever this switch says". No AWS RDS IAM
  for Redis (ElastiCache's IAM token is another one).
- **Reads only, by construction (a decision the owner could change at R4).** Two locks. (1) Every session of a
  Redis connection is opened read-only whatever its switch says (`Connections::connect` sets `read_only` on the
  connector's copy: the driver then classifies on the read-only allow-list and sends `CLIENT NO-TOUCH on`). (2)
  The app's Redis surface sends through one door, `redis::Reader`, which checks each command against the server's
  table on a read-only connection before the driver does. `Connector::bootstrap` runs nothing for a non-SQL engine
  (it sent `SET SESSION TRANSACTION READ ONLY`, which Redis's session refused, failing every read-only connect:
  seen). **One exception, named:** `CONFIG GET databases` (`@admin`, refused by the read-only table) goes as one
  of D-162's fixed admin reads, beside `INFO keyspace`; `Reader::admin` allows only those two
  (`redis::allowed_admin`). It reads a number; a user refused it gets 16 listed. Proof: every command the tests
  send is recorded with the server it went to, and `the_preview_sends_nothing_but_reads` judges each with that
  server's table on a read-only connection (seen failing when the reader checked nothing and the forced session
  was off, a `TOUCH` added to the key tab; with the session still forced, that `TOUCH` was refused by the driver).
- **The tree** (`redis/tree.rs`, `redis/browse.rs`, hooked into the navigator where its SQL tree would run: the
  browse holds a `RedisTree` in place of `Tree`). Databases from `INFO keyspace` (`keys=` only: the rest differs
  between the servers) and the count from `CONFIG GET` (else 16, and any database `INFO` names beyond); empty
  ones muted and closed; the connection's own marked default and opened. Keys by `SCAN … COUNT 1000` with
  `TYPE`/`PTTL` per page, merged by name, "Load more" until 1,000 new keys or the end (through empty pages),
  Stop between pages; groups built as pages land on a separator that is a setting (Settings ▸ Grid, `:`; a new
  one regroups what was read, nothing read again); counts "seen so far", "Scan complete: N keys seen", the
  database's own count the server's. Rows hold key names in hex: a name that is not printable UTF-8 is shown
  escaped and opened by its bytes. The filter: a text found as written (`* ? [ ] \` escaped, inside `*…*`),
  or with "Pattern" a glob as typed; a new filter starts a new scan (ponytail: the unfiltered scan is not kept
  beside it; it is read again when the filter is cleared). Menus write nothing; the database's says "New
  console (the command console comes in a later version)", greyed, and the key's "Edit, rename or delete: in a
  later version", greyed: where a user looks for them.
- **The key tab** (`redis/key_tab.rs`, `OpenTab::RedisKey`, not restored after a restart). Header from one
  pipelined read: `TYPE`, `PTTL`, `OBJECT ENCODING`, `MEMORY USAGE … SAMPLES 0` (all reads by both tables), then
  the length. Pages as M13's "What it shows", with three changes: hash field TTLs (`HTTL`) and `XPENDING` on
  demand are not read (the groups' pending counts come from `XINFO GROUPS`); a JSON document is read whole only
  up to 1 MiB of `MEMORY USAGE`; a module read is tried only when the table counts it a read (a vector set's
  `VCARD` is not, and says so). A set dedups members across `SSCAN` pages (memory grows with what was shown); a
  hash keeps only its page. The TTL counts down on a 1 s timer; an expired or deleted key says so in plain
  words, never an error. Copy as text, as JSON, as the `redis-cli` commands that recreate the key, offered only
  when the whole key is on the page (`keyvalue::cli_quote` and `cli_split`, the server's own reading, tested with
  the odd key and every byte). The string page uses the value viewer's editor and views; "Open in the value
  viewer" and a double click on a row reuse the viewer itself. The kit paints the editor's text above a dialog's
  overlay: the tab hides it while a dialog is open (seen in the captures).
- **SQL surfaces hidden**, each through `Engine::is_sql()`: the sidebar's connection menu (New SQL editor, SQL
  scripts, Tools, the MCP block; no doubled separator), the toolbar (New SQL editor, Commit, Rollback, mode, log,
  the database/schema picker, dashboard, Tools, Open table), the palette (its Navigator entries but Refresh, Copy
  name and Collapse, its Server entries but the Tasks view, Open table, New SQL editor, a connection's scripts,
  the AI's table entries) while the commands act on a Redis connection, the status bar's Administration, and the
  connection pickers of the schema and data compares, the copy of tables and a script run on several
  connections. The macOS menu bar is unchanged: its entries that act on a connection say why. Still
  reachable and saying why: Cmd+T and New SQL editor ("A Redis connection has no SQL editor…"), Open table, the
  administration. A query tab never takes a Redis connection (its picker leaves Redis out, `push_query_tab` drops
  such a target). The status bar of a key tab: the connection, `db0`, "Valkey 9.2.1" / "Redis 8.12.0" from
  `HELLO`, "read-only preview".
- **What the recorder sees.** It records at `Reader`, not on the wire: the driver's own setup at connect
  (`HELLO`, `COMMAND`, `CLIENT ID`, `CLIENT SETNAME`, `CLIENT NO-TOUCH on`) and the connection's keep-alive
  `PING` are outside it (connection-local, D-162), and `execute` refusing is what keeps SQL off the server.
- **Held, for the SQL engines.** The shared paths changed (navigator, workspace, toolbar, palette, status bar,
  connector, CLI) keep their behaviour: `sql_surfaces_are_hidden_for_a_redis_connection` checks PostgreSQL's menu,
  toolbar and Cmd+T are as before, and the UI suites of the shared surfaces pass (counts in PROGRESS).
- **Not done or not verified.** A lost connection is said with the way back (reconnect, then Refresh) and tested
  by closing the connection; a network cut was not simulated. A slow `SCAN` is stoppable between pages; one long
  page cannot be (Redis runs one command at a time). Where the user was in a Redis tree (open groups) is not put
  back after a reconnect (the SQL tree's K77). The tree's own sidebar filter looks at keys read only.

## D-165 — Saved tasks written as a file by a project, and run from the command line (K91; 2026-11-30)

A user drives Kerno from an AI agent: the project's install writes Kerno's saved tasks as a J15 file and imports
it. Two failures came back (2026-11-30, second hand, two screens; no name, path or value of his is in the
repository), and a request for the command line.

- **"A MySQL option is on for PostgreSQL" was found, not guessed.** Three angles were checked. The window: no
  MySQL-only option is shown or set on PostgreSQL (`ScriptOptions::new` and `RestoreOptions::new` set each field
  per engine). The command a task builds at the defaults: no MySQL flag on PostgreSQL. The file: every field a
  file leaves out took `serde`'s one default for every engine, and three of them differ from the dialogs':
  `ScriptOptions::no_beep` (`default = "yes"`, MySQL's), `BackupOptions::format` (`sql`; the dialog gives
  PostgreSQL `custom`) and `RestoreOptions::single_transaction` (`false`; the dialog gives PostgreSQL `true`);
  a backup's `engine` block had to carry its tag. A PostgreSQL "Execute script" task without `no_beep` then got
  MySQL's beep, and `script_command` refused it: "the log level, the beep and the foreign-key checks are mysql's
  options".
- **The cause is fixed where every import goes through** (`tools::settings_from_file`, called by
  `import_connections_file` for each task with the engine it names): a field left out takes the value the dialogs
  give it on that engine (the dialog's own constructor serialized, the file's keys over it, the backup's `engine`
  block merged the same way and its tag filled in); a restore that names `jobs` or `create` defaults to outside
  one transaction. An option of the other engine's tools set to a value that would change what runs is refused
  by name ("remove "disable_foreign_keys": it is a MySQL and MariaDB option, and this task runs on PostgreSQL");
  at the values that do nothing (false, null, empty) it passes. A field Kerno does not know is refused, never
  dropped (a hand-written `"exit_on_error": true` would otherwise be lost silently). `TaskSettings::fits` checks
  the same on the typed settings at save, export and run; `check_task_connections` refuses a task whose `engine`
  is not its connection's (in the file, else saved), in the window's import and the command line's. SQLite, SQL
  Server, Oracle and Redis have no client tools: a task on one is refused in words.
- **An option that changes nothing never blocks a run**: MySQL's beep and log level are ignored by psql's
  command, so a file written by today's app with `"no_beep": true` on PostgreSQL runs. The guide's files write
  the engine-dependent fields out, and a test reads them through the plain reader of today's app and through the
  new one to the same settings.
- **The restore failure box says what happened.** The report's run was `pg_restore … --jobs=4 --exit-on-error`
  (`--exit-on-error` from the task's extra arguments: nothing in Kerno writes it), and Kerno said "pg_restore went
  on past it: the rest is restored", assumed from "not in one transaction". "Went on" is now read from the output
  (`errors_ignored`: pg_restore's last line when it reached the end); told to stop, it says what came before is
  restored and nothing after, with the way out. The same for the owners' text, the simple view's "Faster" hint
  (it reads the extra arguments: `tools::stops_at_first_error`) and the command line. Tested with the real
  pg_restore in both modes against `kerno-postgres`.
- **"Leave out what this server lacks" is a saved choice**, `RestoreOptions::leave_out_missing` (PostgreSQL
  archives): before each run the archive's list and the server's `pg_available_extensions` and roles are read
  (`tools::lacking`, moved out of the dialog), the extensions it lacks are left out with their comments through
  `--use-list`, and the backup's owners and privileges when it names roles the server lacks; the run says what
  it left out, and a failure lists what failed. Off by default; the window's preflight asks as before (ticked in
  a run, the task's answer in a task) and its box sets the field; the wizard has it as a checkbox; a file sets
  it; the command line has `--leave-out-missing`.
- **What "the fast restore through Tasks" was.** A saved "Faster" restore (jobs, outside one transaction) ran
  the fast path already, from the wizard. What a task did not do was the simple dialog's preflight: a task opened
  from the Tasks view started as soon as its client was found, before the server answered, so the extension was
  never left out and the owners never ticked. A task now waits for the answer (`preflight_pending`) and applies
  its saved choice. The simple dialog gets **Save as task…** ("Faster" included). Neither the simple dialog nor
  a task empties or recreates the database: "replacing what is there" is pg_restore's `clean` and `if_exists`,
  which the restore of yesterday's archive sets.
- **The command line** (`kerno tasks`, `kerno tasks import`, `kerno tasks export`, `kerno task run`, D-149's
  shape and exit codes). The rules, decided for the owner: a backup reads and runs on any connection, production
  included, and never replaces a file without `--overwrite` (a folder never). A restore, a script, or a MySQL
  folder backup holding the read lock (the window confirms it as a write) needs `--write`, and is refused on a
  read-only connection and wherever the environment asks first; no flag lifts that (one named exception since
  D-186: SQL Server's copy-only server backup added to its file runs on production with `--write`, as it changes
  no database and no backup chain; every other write stays refused there). Standard error says what a
  write changes and reads before it runs. `--dry-run` prints the command and runs nothing (it connects: the
  server's version picks the client). The client is picked as the window does (Settings ▸ Local clients, the
  connection's client), the older-client refusal, the script scan, the folder backup and restore of K63/K78 (a
  folder restored into another database leaves out the statements naming the source, as the window does unless
  asked) are the same code. A password is never printed or stored, and is hidden in the tool's output.
- **D-149 amended: the command line writes Kerno's data in two places**, `kerno tasks import` (the tasks and the
  new connections) and the record of a task's run, through `Storage::open_current`: an existing store of this
  build's schema only, never created, migrated or backed up. An import from the command line does not replace a
  saved connection with other settings (its saved password could go to another server: the window asks), saves
  no password, and leaves environments and folder colours to the window. `kerno mcp` gets no task tool.

## D-167 — Review of K90 R1 and R2: Redis and Valkey attacked on `kerno-redis` and `kerno-redis8` (2026-11-30)

An adversarial pass on the preview's promise, "nothing in this version of Kerno writes to a Redis server,
whatever the switch says", and on secrets and hostile data, on Valkey 9.2.1 and Redis 8.12.0. About fifty
minutes: what was not reached is listed by name at the end.

**What broke, fixed, each with a test that fails without the fix:**

- **`FT.CURSOR DEL` and `FT.CURSOR GC` passed the read-only classifier** on Redis 8 (the search module flags
  them `readonly`, `@read`, no key). They delete search cursors, by the module's behaviour any client's that
  knows the id. Refused on a read-only connection beside `TOUCH` (`CommandTable::classify`); `FT.CURSOR READ`
  stays a read. Not measured on the server: the module creates an index only in database 0, whose seed is
  never changed. Test `the_search_module_s_cursor_deletes_are_no_reads` (mutation: the rule's condition made
  false).
- **`rediss://h/0?sslmode=disable` gave a plain-text connection.** The query parameter overrode the scheme a
  user reads; `kerno <url>` connects at once. A `rediss://` or `valkeys://` URL whose `sslmode` is `disable`
  or `prefer` (plain TCP for Redis) is refused in words; `require` and stronger are kept. Test in
  `redis_is_offered_and_its_urls_open_it` (mutation: the check made false).
- **Keys a user may not read vanished without a word.** An ACL limited to a key pattern (`~app:*`) still
  scans every key, and `TYPE` answers `NOPERM` for the others (verified on both servers with a scratch user):
  the tree looked complete. `ScanPage::refused` lists them, the tree's progress line says "N more that this
  user may not read (NOPERM), not listed". Tests `a_key_the_user_may_not_read_is_said_not_dropped` (driver,
  both servers, scratch ACL user removed whatever happens; mutation: the `NOPERM` code compared to another
  word) and `keys_the_user_may_not_read_are_said` (tree).
- **A logged URL kept `sslpassword`, `token` and the other secret options** (`instance::redact_url`, logged at
  info for `kerno <url>` and for a URL handed over): only `password` was masked. It now masks what
  `is_secret_option` takes for a secret, as `without_password` did. Test `a_url_s_password_never_shows`
  (mutation: the old `password` comparison).

**What held** (by test where one exists, else by reading the code):

- The admin exception: `allowed_admin` matches `INFO keyspace` and `CONFIG GET databases` exactly, one
  argument each, no glob; `CONFIG GET` as a command is `@admin` and refused by the classifier. No path reads
  `requirepass`, `masterauth`, `masteruser` or `tls-key-file-pass`.
- The classifier's list of reads, Read or connection-local for the name followed by four arguments: 112
  commands and subcommands on Valkey, 178 on Redis 8. Besides `FT.CURSOR`, nothing there changes keys, config
  or clients by its documentation. Redis 8.12's `AR*` and Valkey 9.2's `PH*` and `CLUSTERSCAN` are flagged
  reads and stateless by `COMMAND DOCS`, but `read_sweep` makes no key of their types: unmeasured. `GETEX`,
  `GETDEL`, `XREADGROUP`, `XAUTOCLAIM`, `LMPOP` and `PFCOUNT` (key spec `RW`) are not in the list; `SORT_RO`,
  `GEORADIUS_RO` and `XREAD` have no storing form. The module commands seen carry key specifications
  (`BF.EXISTS`: `RO`). A name in odd case folds by ASCII only; a look-alike, a NUL, an empty or `A|B` name is
  in no table: refused.
- The one door: no file of the app but `redis/mod.rs` names `key_value()` or `KeyValue` (guard test
  `only_the_reader_reaches_the_key_value_side`). Every SQL method of `RedisSession` answers `not_sql()` with
  no I/O; `bootstrap` returns first for Redis; keep-alive and Test connection send `PING` only.
- **Two locks or one.** The connect path forces `read_only` on a copy of the config (`Connections::connect`):
  never stored (`Connector::config()` has no caller in the app), so edit, duplicate and export keep the
  user's switch. The dialog's Test connection and its database list open a session with the user's switch,
  one lock only, and send the driver's setup and `PING`: no `Reader` there, and nothing a user typed.
- The command line and `kerno mcp`: refused in words before the driver is looked up, for a saved connection
  and a URL; all three callers of `Kerno::connect` pass there. (The test passes no driver; the order of the
  checks is what makes a byte impossible, not asserted with a fake server.)
- `kerno redis://…` matching a saved connection: `same_target` needs the same host, port, user and database
  and no SSH, then connects the SAVED configuration with its own secrets and TLS mode, so a link cannot send
  a saved password to another port, user or TLS mode. No URL scheme handler is registered: a web link cannot
  start it. An unsaved URL without a password asks for one first; one with a password connects at once (J4).
- A URL's password: kept in memory for an unsaved connection (`save_password = false`), never in its name,
  the dialog's URL field is emptied once filled, parser errors never echo it.
- TLS through a tunnel names the server's host, not `127.0.0.1` (read in `connect::open_now`).
- A JSON value nested 100,000 deep: `pretty_json` keeps its own stack and stops at 256 levels (text shown
  instead); "Copy as JSON" relies on `serde_json`'s 128-level limit. No stack overflow.
- The scan: a page with no new key goes on until the scan ends or Stop, which shows while it reads; a cursor
  that is not a number is a protocol error in words.

**Open product questions** (described, not decided):

1. *A fixed deny-list behind the server's table.* Kerno trusts the server's `COMMAND` flags; a server (or a
   module) that flags a writer `readonly @read` passes, as `FT.CURSOR DEL` did. Options: (a) keep trusting the
   table and add exceptions as found (today's `TOUCH`, `FT.CURSOR`); (b) a fixed list of well-known writers
   (`SET`, `DEL`, `FLUSH*`, `CONFIG SET`, `*STORE`, …) refused on a read-only connection whatever the table
   says, cheap and never wrong but never complete; (c) for the preview only, a fixed allow-list of the
   commands the views send (the app sends a known, small set), the table still checked. The
   connection-local list and the always-refused list are checked before the table and cannot be widened by it.
   **The owner's answer (2026-11-30): (b), a fixed list of well-known writers behind the server's table**, "the
   read-only promise must not rest on the server's table alone": D-169.
2. *A page's size.* A hostile server may answer one `SCAN` with any number of names; Kerno asks `TYPE` and
   `PTTL` for each in one pipeline. Options: refuse a page far above its `COUNT` (10×), or accept it (the
   redis crate buffers any whole reply anyway, so no cap is complete).
3. *`rediss://…?sslmode=require`* skips the certificate check the scheme implies by default; kept, since a
   self-signed test server needs it. Options: keep, or ask in the dialog.
4. *The names of the keys refused.* The tree keeps each name it may not show, so that a key a scan repeats is
   counted once: with a narrow ACL on a large database, memory grows with what is not shown. Options: keep
   the names (exact count), or a count only (may count a repeated key twice; the line would say "about").

**Not tried, by name:** the hostile fake-RESP server (a cursor that never ends, the same page forever, a
10 MiB page, a table that lies, `COMMAND` refused, `MODULE LOAD` or failover after connect); the GPUI test with
a 2 s server (UI thread, Stop, closing the tab); the 512 MB string, the 1,000,000-field hash, the
10,000,000-item list memory proofs; "Copy as redis-cli commands" read back with `cli_split` and compared by
`DUMP`; hostile key names on screen (bidi, zero-width, 1 MiB, 500-deep groups); a key whose type changes
between `TYPE` and the read; `AUTH` and `HELLO … AUTH` in `tracing` at trace level; plain text on the TLS port
and the reverse; cluster, sentinel, Redis 6, a RESP2-only fork; TLS through SSH and SQL Server's regression
(servers down); the shared UI suites for PostgreSQL, MySQL and SQLite (part 4).

**Checks run.** `kerno-core` unit tests 876 passed and 1 failed, twice; `kerno-redis`'s integration tests
12 passed and 1 failed, twice: both failures the TLS tests, whose gitignored fixtures
(`tests/fixtures/generated/tls`) were missing from the review's worktree; with them copied in, each passed
(1/1). `read_sweep` 1/1 twice, `kerno-redis` unit 8/8 twice, the app's Redis UI module and unit tests 29/29,
`cli` 33/33, `mcp` 19/19; fmt clean; clippy `-D warnings` on `kerno-core`, `kerno-redis` and `kerno` (all
targets) clean; `cargo deny check` clean. Not run: the whole workspace's clippy and the other crates' suites.

**What R3 (console) and R4 (edits) must not undo:** every command through `Reader` (or its successor with
the same check before any byte), the door test kept and widened rather than deleted; the forced read-only on
a copy, never saved; `TOUCH` and `FT.CURSOR DEL|GC` refused on a read-only connection; the admin reads by exact
words; `ScanPage::refused` said in the tree; a console's `classify` the same table and rules.

**For a person trying the preview by hand:** log in as a user limited to a key pattern and read the scan's
line; paste `rediss://…?sslmode=disable` (refused in words); check the log after `kerno 'redis://h/0?token=x'`
(`token=***`); open a large JSON string and a key whose name holds a newline or `\xff`; press Stop during a
filter that matches nothing in database 0.

## D-169 — Redis and Valkey: a fixed list of known writers behind the server's table (K90; 2026-11-30)

The owner's answer to D-167's first question: the read-only promise must not rest on the server's `COMMAND`
table alone, which was wrong twice (`_FT.DEBUG`'s subcommands, `FT.CURSOR DEL|GC`) and could lie.

- **The list** (`keyvalue::KNOWN_WRITERS`, 313 names, upper case, sorted, a subcommand as `A|B`): every command
  and subcommand of Valkey 9.2.1 and Redis 8.12.0 (core, JSON, search, time series, Bloom, Cuckoo, Top-K,
  Count-Min, t-digest, vector sets) that the server flags `write` or puts in `@write`; what `@admin` or `@dangerous` holds that changes something, each read in the
  servers' `COMMAND DOCS` (ACL `SETUSER DELUSER SETROLE DELROLE LOAD SAVE LOG`, the last for its `RESET`
  argument; `BACKUP START SEAL ABORT CLEANUP`; `BGSAVE BGREWRITEAOF SAVE SHUTDOWN FAILOVER`; `CLIENT KILL PAUSE
  UNPAUSE UNBLOCK NO-EVICT`; the cluster's slot, node and epoch changes; `COMMANDLOG|RESET`, `CONFIG|SET
  RESETSTAT REWRITE`, `HOTKEYS START STOP RESET`, `LATENCY|RESET`, `SLOWLOG|RESET`, `MODULE LOAD LOADEX UNLOAD`,
  `REPLICAOF SLAVEOF PSYNC SYNC REPLCONF`; `DEBUG` and `_FT.DEBUG` whole); what no flag marks yet changes the
  server or other clients (`EVAL EVALSHA FCALL`, `SCRIPT LOAD FLUSH KILL DEBUG`, `FUNCTION|KILL`,
  `MEMORY|PURGE`, `PUBLISH SPUBLISH`, the modules' internal cluster commands); and the exceptions found before,
  moved in instead of their own `if`s (`TOUCH`, `PFCOUNT`, `CF.COMPACT`, the ten vector-set reads whose key
  specs say `RW update`, `FT.CURSOR DEL|GC`), each with its reason as a comment. Left out as pure reads after
  reading the docs: `CONFIG|GET` and `CONFIG|INFO`, `CLIENT|LIST`, `SLOWLOG|GET`, `KEYS`, `SORT_RO`, `INFO`,
  `ROLE`, `LASTSAVE`, `PFSELFTEST`, `BF.SCANDUMP`, `CF.SCANDUMP`, `FT.GET`, `FT.SUGGET`, `FT.SUGLEN` (the table's
  key-spec rule still refuses the last five), `HIMPORT PREPARE|DISCARD|DISCARDALL` (the connection's own
  fieldsets), and the connection-local `CLIENT SETNAME|SETINFO|TRACKING|CACHING|NO-TOUCH`.
- **The rule** (`CommandTable::classify`): on a read-only connection a command on the list is refused before the
  table is read, after the always-refused and connection-local lists and the `CLIENT NO-TOUCH` rule, whatever
  the table says, with the same `ReadOnly` refusal ("… can change keys, the server or other clients, so this
  read-only connection does not send it (Kerno's own list …)"). It is matched on the arguments alone
  (`is_known_writer`: the first word, or the first two as `A|B`, ASCII case folded), never through the table,
  which could make `CONFIG` a plain command or `SET` a container. So a container is never listed whole unless
  everything under it writes: `CONFIG|SET`, `CONFIG|RESETSTAT` and `CONFIG|REWRITE` are on the list, `CONFIG|GET`
  is not, and Kerno's own fixed reads (`INFO keyspace`, `CONFIG GET databases`) go through `KeyValue::admin`,
  which no classifier reads. On a read-write connection nothing changes (R4 will ask there).
- **It cannot rot in silence.** `tests/redis.rs::every_writer_the_server_flags_is_on_kerno_s_list` reads each
  server's `COMMAND` and fails naming every command or subcommand flagged `write` or `@write` that the list
  lacks (seen failing with `SET` taken out). `ui_tests/redis.rs::the_preview_sends_nothing_but_reads` now checks
  that every command the views send (`SCAN TYPE PTTL GETRANGE HSCAN LRANGE SSCAN ZRANGE XREVRANGE`, `XINFO
  GROUPS`, `MEMORY USAGE`, `OBJECT ENCODING`; on Redis 8 `JSON.GET TS.RANGE BF.INFO`) was sent and is not on
  the list (seen failing with `HSCAN` added). `VCARD` was never sent before (the reader asked first and was
  refused by the key specs) and still is not: the vector set's tab says why.
- **A table that lies** (`tests/lying_table.rs`, no test server): a RESP listener of the test's own on
  127.0.0.1 port 0 flags `SET`, `DEL`, `FLUSHALL` and `CONFIG|SET` `readonly @read` with read-only key specs;
  through a read-only session and its console each is refused, confirmed or not, and the listener receives
  none of them, while a `GET` flagged the same way reaches it twice (the control). Seen failing with the list's
  condition made false (`SET` sent, answered `OK`). Unit test `a_table_that_lies_cannot_pass_a_known_writer`
  covers `SET` made a container and `CONFIG` a plain command.
- **`read_sweep` unchanged**: Valkey 95 reads, 85 ran; Redis 8 159 reads, 135 ran, before and after: the list
  refuses no read the tables let through.
- **Choices the owner could undo**: `PUBLISH` and `SPUBLISH` are on the list (they reach other clients, though
  no flag calls them writes); `EVAL`, `EVALSHA` and `FCALL` too, so that a table calling them reads cannot let a
  confirmed script through (their `_RO` forms are not: the server refuses writes inside them); the vector-set
  reads are listed on their key specs' word, not measured; the list holds what changes the cluster, replication
  and the modules' internal state, which a preview connection never reaches anyway.
- **Checks run**: fmt, clippy `-D warnings` on the workspace (all targets), `cargo deny check` clean;
  `kerno-core` 880 unit tests; `kerno-redis` 8 unit, `lying_table` 1, `redis` 14, `read_sweep` twice; the app's
  Redis UI and unit tests 29/29 twice; `tests/cli.rs` 33/33, `tests/mcp.rs` 19/19.

## D-162 — Redis and Valkey, part R1: the core's engine, the key-value trait, the classifier, the driver (K90; 2026-11-30)

The owner's yes of 2026-11-29 covers the `redis` crate, `BSL-1.0` in `deny.toml` (for `xxhash-rust`) and both test
images (M13's Y1, Y2, Y7). This is the plan's R1; the tree and the key tab (R2), the console (R3), the asks and
edits in the app (R4), the admin tab (R5) and the docs (R6) are later parts. Every fact marked "verified" was asked
of `kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0) by a test of `crates/kerno-redis`.

- **Not offered yet, by SQL Server's and Oracle's mechanism.** `Engine::Redis` (serde `redis`, "Redis", port 6379,
  no default user: an empty user is Redis's `default`; schemes `redis`, `valkey`, `rediss`, `valkeys`) is left out
  of `Engine::ALL`: the picker, a URL of any of the four schemes, the form, the export, the import refuse it ("Redis
  connections are not available in Kerno yet"), and `cli::run::Kerno::connect`, which the command line and `kerno
  mcp` open their sessions with, says so for a saved one. The driver is registered nowhere in the app. Behind
  that door, and staying when Redis is offered: `Engine::is_sql()` is false for Redis alone; the command line
  refuses a non-SQL connection in words, and its guard refuses any text for Redis. `validate` takes an empty user
  for Redis. When it is offered, `rediss://` and `valkeys://` ask for verify-full (`redis-cli --tls` checks the
  certificate; the plan said "TLS required": the stronger reading, an `sslmode` parameter still overrides it).
- **Every comparison with an engine read** (`grep -rnE "[!=]= *Engine::|matches!\([^)]*Engine::"`, 104 lines,
  the UI tests apart). Exhaustive matches gained a Redis arm (22 in the core's library, 11 in the app's, 67 in its
  UI tests, 4 in integration tests): the tools, backup, restore and script refuse it in words (`NO_REDIS_TOOLS`);
  `transfer::map_type` refuses it both ways first, so `transfer.rs`'s `!= Engine::Postgres` branches (426, 729,
  1221) are never reached; password files: none; `LexRules::of(Redis)` is PostgreSQL's, which no Redis surface
  reads (its callers lex SQL the editor, the guard or the splitter send, and a Redis session sends no SQL: its
  `execute` refuses before anything); the app's arms are for an engine no window can open (logo: the neutral
  glyph until R2; database dialog, structure editor, transfer dialog: nothing; the connection dialog's texts).
  Unchanged and why: `browse.rs` 883 to 889 and 996 (a test dialect), `compare.rs` 46/48 (`None`: refused),
  `test_data.rs` (MySQL's and SQLite's types, reached only through a table), `dbeaver.rs` 545 (no DBeaver Redis
  import), `config.rs` 1002 (a PostgreSQL bootstrap value), `local_path.rs` (SQLite's file), `cli/run.rs` 781
  (behind the refusal), the MySQL driver's and the app's other comparisons (no Redis session reaches them).
- **The key-value trait** (`kerno_core::keyvalue`). `Session::key_value()` (default `None`); `KeyValue`:
  `server_kind`, `commands`, `read_only`, `classify`, `run(db, args, confirmed)`, `run_many`, `scan`, `admin`
  (Kerno's fixed reads: `INFO`, `CONFIG GET`, `CLIENT LIST`, `SLOWLOG GET`, `COMMANDLOG GET`, `MEMORY USAGE`),
  `console(db)`; `Console`: `run`, `stop`, `classify`, `close`; `KeyName` (bytes, shown with `escape_ascii` when
  not printable UTF-8), `KeyKind`, `KeyInfo`, `ScanPage`, `RespValue` (every RESP3 kind), `ServerKind`,
  `StopOutcome`. A command is arguments, as bytes, exactly as sent: the classifier never reads a text to split
  again. `Error::Asks` is new: a dangerous command sent without `confirmed`.
- **The classifier is the server's table, as an allow-list** (`CommandTable`, from `COMMAND` and `COMMAND
  COUNT`, read once per session). On a read-only connection a command runs only when the server flags it
  `readonly` and not `write`, puts it in `@read`, in neither `@admin` nor `@dangerous` (its container's categories
  counted for a subcommand), and every flag of its key specs is one of `RO`, `access`, `not_key`, `incomplete`
  (an allow-list too: `variable_flags` or a flag of a later release counts as a write). The plan's rule was
  "readonly and no writing key spec"; Redis 8's table broke it: `_FT.DEBUG`'s subcommands (`SET_MAX_INDEXES`,
  `GC_FORCEINVOKE`, `TTL_EXPIRE` …) are flagged `readonly` with no category of their own under a container in
  `@admin @dangerous`, and `FT.SYNDUMP`, `FT.INFO`, `search.CLUSTERINFO`, `timeseries.CLUSTERSET` are `readonly`
  in no `@read`. The rule now matches what the server lets `kerno_readonly` (`+@read -@admin -@dangerous`) run.
  Then: `PFCOUNT` and Redis 8's vector-set reads are refused ("updates the key even when it reads"), `TOUCH` on a
  read-only connection; `EVAL_RO`, `EVALSHA_RO`, `FCALL_RO` ask on read-only and run on read-write; a read in
  `@dangerous` (`KEYS`, `SORT_RO`) asks; on read-write `@dangerous`, scripts and `DEL`/`UNLINK` of several keys
  ask. Refused everywhere: `AUTH`, `HELLO` with arguments, `RESET`, `QUIT`, `SELECT`, `CLIENT REPLY`, `MONITOR`,
  the (un)subscribe commands, `SYNC`, `PSYNC`, `REPLCONF`. Kerno's connection-local list (before the dangerous
  rule: `INFO` is `@dangerous`) runs everywhere, even with a table that could not be read: `PING`, `ECHO`, `TIME`,
  `DBSIZE`, `INFO`, `COMMAND …`, `HELLO` alone, `CLIENT ID|INFO|GETNAME|SETNAME`, and `CLIENT NO-TOUCH` only `on`
  on a read-only connection. Names fold ASCII case only, as the server (the Kelvin sign is not `k`); a top-level
  name holding `|` (`CLIENT|LIST`) and an unknown subcommand are refused, never read as their container. **Fail
  closed**: a reply whose count differs from `COMMAND COUNT`, an entry Kerno cannot read, or one without key specs
  (before Redis 7) trusts nothing but the connection-local list; Redis before 7 is refused at connect.
- **Proof by measurement** (`tests/read_sweep.rs`, a binary of its own: `DBSIZE` counts the whole database).
  Every command each table classes `Read` runs through a read-only Kerno console as `kerno` (whose server would
  take any write) on throwaway keys of every type in database 3 (string, hash, list, set, zset, stream, a fresh
  HyperLogLog, geo; on Redis 8 JSON, Bloom, Cuckoo, TimeSeries, Top-K, Count-Min, t-digest), with the arity's
  arguments and a short hand table; after each, `DBSIZE`, every key's `DUMP` and `PTTL` and its idle time are
  checked. Verified: nothing changed; 85 of Valkey's 95 reads and 135 of Redis 8's 161 really ran (an error
  reply proves nothing; the floor is 80 %), the rest named in the output (Valkey's `ph*`, Redis 8's `ar*`, the
  search commands without an index, `OBJECT FREQ` without an LFU policy). With `PFCOUNT` classed a read, the
  HyperLogLog's `DUMP` changed; with `TOUCH` allowed, idle times were reset: both seen failing.
- **The driver** (`crates/kerno-redis`: `connect`, `session`, `console`, `value`, a `dialect` of defaults).
  Kerno's own stream (TCP or the tunnel's), Kerno's TLS (`kerno_core::tls`, ring passed explicitly, moved from
  `kerno-postgres` unchanged; `tokio-rustls` already in the lock, ring only), handed to
  `MultiplexedConnection::new_with_config` with RESP3, **no response timeout** (verified: a reply 2.2 s later is
  delivered), the crate's own connection timeout off and Kerno's around TCP, TLS, the login and the setup
  (`connect_timeout`, 15 s by default, the only option; any other is refused in words). `disable` and `prefer` are
  plain TCP, `require` and up TLS (TLS has a port of its own, as Oracle's TCPS). Setup in one round trip: `CLIENT
  ID`, `CLIENT SETNAME kerno`, `CLIENT NO-TOUCH on` when read-only, then on the first connection `HELLO` (kind
  and version: "Valkey 9.2.1", "Redis 8.12.0"; `mode` `cluster` or `sentinel` refused in words), `COMMAND COUNT`
  and `COMMAND`. One connection per database in use (opened on first use, outside the pool's lock; a connection
  the server closed is not reopened: the session reconnects whole), one per console plus its side
  connection on database 0 (no `SELECT`, which Redis 8 refuses while a script is busy), opened with the console.
  A command whose flags or categories hold its connection (`blocking`, `pubsub`, `@scripting`, `@transaction`,
  `CLIENT TRACKING|CACHING|NO-EVICT|NO-TOUCH|SETNAME`) is refused on a shared connection: a console runs it.
  `execute`, the catalog and `cancel_session` refuse in words; `admin_query` is `None`; `Session::cancel` does
  nothing (the shared connections run nothing it could stop); `database()` is `db N`.
- **Stop** (`Console::stop`, from the side connection). A blocking command: `CLIENT UNBLOCK <id> ERROR`, verified
  under 100 ms on both servers for `BLPOP` and `XREAD BLOCK 0`, the console usable after; a value the command took
  first comes back as its reply. A Stop that reaches the server before the command does (`CLIENT UNBLOCK`
  answers 0, `SCRIPT KILL` `NOTBUSY`) is asked again every 15 ms while that same run is in flight, for up to 1 s
  (as Oracle's late break, D-159), then said in words; `Console::is_running` tells a Stop button when to show.
  Verified: one Stop the moment the run starts releases it, 20 rounds on each server. Refused (`kerno_readonly` has no `client|unblock`): the console's connection is
  closed, the server frees the client (verified within 2 s), the next command opens a new one, and the outcome
  says the server may still finish the command. A script: `SCRIPT KILL` / `FUNCTION KILL`, answered at the busy
  threshold (verified: killed before 7 s); one that wrote first: "cannot be stopped", it runs to its end
  (verified). Anything else: "Redis runs one command at a time: this one cannot be stopped". Not solved: `SCRIPT
  KILL` kills whatever script the server runs, another client's if Kerno's ended in between (no way to target one).
- **Errors in words** (`error::explain`, the driver's texts): `WRONGPASS` (wrong password or unknown user: the
  server does not say which), `NOAUTH` and a missing password as `PasswordRequired`, `NOPERM` naming the user
  and the command, `BUSY`, `LOADING`, a database out of range, not a Redis server, the TLS port spoken in plain
  (the server closes at once), Cluster and Sentinel, and the system's words for a host not found, a refused port
  and Kerno's timeout. Verified on both servers but `BUSY`, `LOADING` and `NOPERM` at connect (their texts
  unit-tested only: no test connects while a script is busy). The
  password is in no error and no `Debug` (the crate redacts its own).
- **Dependencies**: `redis =1.8.3` (`aio`, `tokio-comp`, nothing else); `cargo` added exactly `redis`, `arcstr`,
  `combine` and `xxhash-rust`. aws-lc: `cargo tree -e features -i aws-lc-rs`, de-duplicated, differs from the
  base's by three lines, all `kerno-redis` itself (as a user of rustls); the features kerno-redis asks of rustls are
  `ring`, `std`, `tls12`, `logging` (and of tokio-rustls `ring`, `tls12`): none is `default` or `aws_lc_rs`, which
  `oracledb` and `tokio-postgres-rustls` turned on before K90. The move of the TLS configuration also dropped
  `rustls-pki-types` and `rustls-native-certs` from `kerno-postgres`'s dependencies (now unused there; still in
  the tree through kerno-core). `deny.toml` allows `BSL-1.0`. CI's Linux job starts `--redis` and requires both servers (unverified until a push).

## D-160 — Review of K88 S2 to S4: SQL Server in the app, attacked on `kerno-mssql` (2026-11-30)

An adversarial review of D-158 through the app's own paths (GPUI test contexts, the driver), on `kerno-mssql`,
PostgreSQL 17 and MariaDB 11. Worst first; every fix has a test seen failing under the mutation it names.

- **A raw filter wrote on a read-only SQL Server connection.** The data tab's raw `WHERE` refused a `;` only, and
  T-SQL needs none: `1=1) INSERT INTO dbo.log VALUES (1) SELECT * FROM dbo.items WHERE (1=1` made each page read
  and its count three statements, and the `INSERT` ran twice (no read-only session to stop it). `Filter::where_sql`
  now refuses a filter whose parentheses do not pair up under any reading of the session's settings (a `)` closing
  Kerno's own is a statement boundary in T-SQL); the page, the count, the distinct values, the export and a
  result's filter all go through it. Parenthesis look-alikes (U+FF08, U+207D, U+FE59) are syntax errors to SQL
  Server (tried); the full-width pair is counted too, for Oracle's reading.
- **An estimated plan ran a function on production without the confirmation.** D-158 made every engine's
  estimated plan a read with nothing to confirm. Tried: PostgreSQL's plain `EXPLAIN` runs an `IMMUTABLE` function
  it folds (`nextval` moved), MariaDB 11's `EXPLAIN` runs the stored functions of a `WHERE`, a derived table and a
  scalar subquery (their `INSERT`s landed); MySQL 8.4's did not; a read-only session stops both. SQL Server's
  `SHOWPLAN_XML` ran none of 28 statements tried (`EXEC`, dynamic SQL, a procedure, `KILL` of another session,
  `BACKUP`, `DBCC CHECKIDENT`, `TRUNCATE`, DDL, `CREATE DATABASE`, `SELECT INTO`, `SET CONTEXT_INFO` …).
  `Dialect::estimated_plan_runs_nothing` (SQL Server only) now gates D-158's exemption; the other engines class,
  confirm and check the text they send, as before D-158.
- **The login's rights** (the owner's decision, taken by the coordinator under his delegation): on a careful
  connection the check is read for every database a session is opened on (`Connections::open_session`: a tab's
  other database, the navigator's sessions), and again when a `USE` moves a tab's session (`follow_session`),
  once a run per database, one query on that session; the warning names the database and the status bar's
  read-only item follows the active tab's database. It also warns for `IMPERSONATE` (on a database user,
  `IMPERSONATE ANY LOGIN`, on a login): a reader granted `IMPERSONATE` on a `db_owner` user got no warning and
  `EXECUTE AS USER` then wrote. The query answers `none` (`NO_WRITE_RIGHTS`) when it finds no right; an error, no
  row, a NULL or a text it does not know are said as "could not check what this login may write" (and "the
  login's rights not checked here" in the status bar), never as "cannot write"; a check that failed is read
  again by the next session on that database. Still not seen: a right through a
  certificate, what another owner's procedure does, a Windows group (no Windows here), sysadmin and CONTROL
  SERVER (no `sa` used).
- **The tree.** A table-valued function's generated call was `SELECT f(:a)`, which the server refuses (4121): it
  is `SELECT * FROM f(:a)` when the catalog says it returns `TABLE` (`function_call_sql` takes the return type).
  A database's system schemas (a dozen on SQL Server) are folded under one muted "System schemas" node, on every
  engine with schemas; `relation_path` goes through it, so link with editor, Show table in tree and a foreign key's
  table still reveal a table of `pg_catalog` or of SQL Server's `guest`; an id from before the fold is mapped
  (`Tree::current_id`) in the put-back after a reconnect (the tree's open state is kept in memory only). SQL
  Server's own views of `sys` are not in the tree (D-157 leaves out `is_ms_shipped` objects).
- **Held, run on the servers.** `SHOWPLAN_XML` as above; a NUL in a string literal is a character of the string
  (`LEN(N'a\0b')` is 3, `N'x\0''; SELECT 2 --'` one value), a NUL in a name is refused (1055); a schema, table,
  column, index, foreign key and comments named with a quote, brackets, `;`, `--`, `/*` and a `GO` line go through
  the structure editor's create and alter statements, the default dropped by its name (`DECLARE @drop … EXEC`)
  included, and change only what they name (`hostile_names_stay_names_in_the_editor_s_statements`); a Stop on
  SQLite stops at once, on PostgreSQL a Stop after a run's end stops nothing and one in a script's second
  statement keeps the first's rows and never sends the third (`a_stop_stops_its_own_run_and_nothing_after`); a
  `KILL` of a tab's session is said in plain words and the next run opens a new session; every value of
  `dbo.all_types` read as the data tab reads it, written back by `Dialect::literal`, matches its own row on the
  server (dates and times of 7 digits, `datetime`'s 1/300 s, `datetimeoffset`, floats, money, `rowversion`,
  `hierarchyid`, binary), but for the two cases below and the types `=` refuses (`text`, `ntext`, `image`, `xml`,
  `geometry`, `geography`: the server's error, 402 and 403, nothing wrong shown).
- **Held, read in the code only (not run).** A `GO` line inside a bracketed name splits nothing (`split.rs`'s own
  tests); the structure editor, the data edits, test data, CSV import, the tree's writes and the admin tab's signals each check
  `read_only` themselves; Apply runs the very statements Review SQL shows; the Entra ID token is refused below
  verify-ca by `connect::options` (its unit test), which every connection goes through, the reopen after a cancel
  too; tiberius-ng 0.13.2's `Debug` of `AuthMethod::AADToken` prints `<HIDDEN>` (its source).
- **Open, for the owner (values).** A `sql_variant` cell holding an `int` is written back and filtered as
  `N'42'`: the filter "by this value" finds no row (the base types' families differ) and an edit or a Copy as
  INSERT changes the base type to `nvarchar`; options: compare and write through `CONVERT(nvarchar(max), …)`, or
  refuse filters and edits on `sql_variant`. `N'é'` written to a `varchar` in a Japanese collation is stored as
  `e` by the server's best-fit mapping, silently (the row then shows `e`, a match on `N'é'` finds nothing);
  options: warn when a value does not survive the column's code page (`CONVERT` round trip before Apply), or say
  it in the guide. **Answered** (2026-11-30, under the owner's delegation, D-170): filters and edits on
  `sql_variant` are refused; the code page is said in the guide.
- **Left as it is (fails closed).** On a careful connection `one_statement` refuses unchecked any text with a
  word of a reading setting: `UPDATE STATISTICS`, and an unquoted object named `STATISTICS` or `NOEXEC`.

## D-158 — SQL Server in the app, as a preview (K88 S4; 2026-11-30)

The plan's S4 (M13 ▸ SQL Server ▸ Parts) on the driver of D-154 and D-157: a user picks SQL Server in the
new-connection dialog, connects, browses, queries, cancels, explains, edits data and structure, and looks at
sessions. The client tools (S5) and the copy to another connection are not here.

- **Offered, as a preview.** `Engine::ALL` holds SQL Server, after SQLite; its card in the picker has a small
  "Preview" tag (`engine_logo::is_preview`). The driver is registered in the app, the command line, `kerno-cli`
  and the test harnesses. `sqlserver://` and `mssql://` open it (dialog paste, `kerno <url>`, a second instance:
  one parser), an `instance` query parameter filling the instance's field. Connections export and import with
  their engine. DBeaver's SQL Server connections are still not imported ("not an engine Kerno has"): DBeaver
  keeps them with other drivers' properties, more than a few lines.
- **No logo** (M13 Y8, the owner's yes): the kit's plain database cylinder in the theme's text colour
  (`engine_logo::neutral_glyph`), wherever a logo shows. The engine's name is beside it where engines are named
  (the picker's card); elsewhere the connection's own name is, as beside a logo. `THIRD_PARTY_NOTICES.md` says
  why there is no artwork.
- **Instance and port.** A named instance is kept as the connection's `instance` option, edited in a field of
  its own (`host\INSTANCE` typed or pasted in Host is split into the two fields); `instance` and
  `authentication` are refused among the free options. SQL Browser (UDP 1434) is asked for the instance's port
  only when the port is 1433 and there is no tunnel: another port is the instance's own and skips it, as
  ADO.NET does, and the instance's name is then not sent at all (seen: the default instance closes a
  connection whose pre-login names another). Through an SSH tunnel on port 1433 the form and the driver refuse
  it in words (UDP crosses no tunnel). SQL Browser's one-second wait (tiberius-ng's) ends in plain words. Not
  tried against a real SQL Browser: the Linux container has none.
- **Logging in.** SQL logins. "Entra ID token from a command" is a password choice of SQL Server's (tiberius-ng
  takes `AuthMethod::aad_token` with the features compiled): J3's command (no shell, a timeout, never stored),
  starting as the Azure CLI's `az account get-access-token --resource https://database.windows.net/ …`, its
  output sent in place of a login; the connection's `authentication = entra-id-token` option says so. **A token
  goes only to a server whose certificate is checked** (the review of this part): choosing it sets verify-full
  when the mode was below verify-ca, the dialog says why, the form refuses it under disable, prefer and require,
  and so does the driver, so that an imported or hand-written connection, a URL, the command line and MCP cannot
  send it to whoever presents a certificate. Not tried against Azure SQL (no network here): the local server
  refuses a token. Windows authentication and Kerberos are said as not available in the password row and its
  menu (M13 Y11). AWS RDS IAM is not offered for SQL Server (RDS has no IAM login for it).
- **The password under prefer and require** (asked by the same review; behaviour unchanged): as for the other
  engines' `require`, a SQL login's password goes to a server whose certificate is not checked, so whoever sits
  in the path and presents one gets it. The TLS tab says "The certificate is not checked" for both modes, and
  verify-ca and verify-full are offered beside them; it does not say in so many words that the password then
  travels to an unverified server. A sentence there, for every engine, is the owner's to decide.
- **TLS words** (D-154): disable sends the login unencrypted (unless the server forces encryption), prefer and
  require are TLS without a certificate check, verify-ca checks the host name too, the CA file holds one
  certificate.
- **Read-only, honestly** (a decision taken for the owner, D-156's options). SQL Server has no read-only session.
  Where Read-only is ticked or the environment asks for care (read-only or asking twice before a write), the
  dialog says in one sentence that Kerno refuses what it reads as a write, that a function or procedure of the
  database can still write, and that the login's rights are the real limit. At connect such a connection runs
  `Dialect::write_rights_sql` on its first session: sysadmin, `CONTROL SERVER`, db_owner, db_datawriter,
  db_ddladmin, a database permission that writes or runs code (`sys.fn_my_permissions`), or a grant that writes
  on one of the database's objects to the user or one of its roles (`sys.database_permissions`, `major_id > 0`:
  `public`'s grants on system objects are reads). A login that can is warned about once a run (a notice, and the
  status bar's "read-only, but the login can write"); one that cannot gets nothing, which proves nothing (not
  seen: rights through a certificate or impersonation, what another owner's procedure does). The check that fails
  warns too. A connection saved again (another login) is read again at its next connect, nothing kept from the
  other login. The test server gains `kerno_reader`, which may only read (`01_setup.sql`, run twice as sa).
- **Plans on a careful connection.** The statement is classed and counted alone, never with Kerno's plan prefix:
  the estimated plan runs nothing, so it is a read for the classifier and has nothing to confirm (production's
  "confirm every statement" included); the actual plan runs the statement and takes its class (a write refused on
  a read-only connection, asked twice on production); the server's check reads the bare statement. A user who
  types `SET SHOWPLAN_XML ON` gets the usual refusal (the server's check refuses such a text unchecked), as a
  script, as one statement or under Explain.
- **A Stop before the statement starts** (D-156, D-157), every engine. The query tab makes a `StopFlag` with the
  run, before its session is even open, and Stop asks it; `exec::run_until` sends nothing once it is asked; SQL
  Server's driver reads it again once it holds its connection and has armed its own cancel, so its window is
  closed. Seen before: a Stop during the tab's first session's opening was lost entirely, the statement ran its
  four seconds. Left on the other engines: between the driver's start and the statement reaching the server
  (their cancel, sent then, finds nothing to stop).
- **The query tab.** `GO` batches, a failure marked on its line, `@n` a variable never asked for (T-SQL's batch
  is one statement for Kerno: `DECLARE @n …; SELECT @n` split on `;` loses the variable, written without `;` it
  holds), manual commit with `@@TRANCOUNT` and `SAVE TRANSACTION`, completion from the catalog, formatting that
  keeps `GO` lines, brackets and `N'…'`. A run whose text holds `PRINT` or `RAISERROR` (as words, not in a string
  or a comment) gets one message saying they are not shown yet (`Dialect::unshown_messages`): the messages tab
  exists only when there are messages, so a note drawn in the panel alone was never seen where it mattered. A
  cancel shows what went with the replaced connection (D-154). A tab given a schema (the toolbar's picker, "Set as
  default") orders completion only: T-SQL has no session schema, and PostgreSQL's `search_path` was sent to SQL
  Server, failing the tab's session (`Dialect::schema_path_sql` now decides, in the tab and the export too).
- **The tree.** Databases (the login's first), schemas (system ones apart), Tables, Views, Functions,
  Procedures, Sequences, Synonyms, Types, Triggers: Kerno's order for every engine, not DBeaver's (procedures
  before functions there). No Materialized views folder (`Dialect::has_materialized_views`: an indexed view is a
  view) and no Extensions folder (PostgreSQL's, hidden where `drop_extension_sql` refuses); Synonyms only where
  the dialect has them (`has_synonyms`). A synonym opens the data or the structure of
  the table or view of its schema it stands for; one of another schema, database or server says so. Refused in
  SQL Server's words: renaming a view, routine or trigger (the old name stays in its source) or a schema; Drop
  with cascade (`drops_with_cascade`); enums. What the tree opens to complete is T-SQL the server compiles (tested
  with `one_statement`): Generate SELECT, INSERT, UPDATE and DELETE, a procedure's call as `EXEC p :a`
  (`Dialect::procedure_call_sql`, it was PostgreSQL's `CALL p(…)`), a function's as `SELECT f(:a)`
  (`function_call_sql`; a table-valued one is read with `SELECT * FROM`, written by the user), and the new
  function, procedure and trigger in T-SQL (`create_template_sql`; they were PL/pgSQL). Compare and data compare
  say SQL Server is not supported yet. The
  Tools submenu is absent (no client tools until S5), and with it backup, restore, execute script and the copy to
  another connection.
- **Data.** Edits are keyed by `edit_key()`: the row version is in every update's and delete's `WHERE`, so a row
  another session changed is changed by no statement and the apply says so (tested). Identity, computed and
  row-version cells take no value. A table without a key says, besides why it is read-only, that nothing orders
  its rows: a read may show them in another order, a row twice or not at all (true of every engine). The
  rounded-money refusal is D-157's, before anything runs.
- **Structure.** The form's explanation follows `transactional_ddl` (SQL Server's DDL runs in one transaction;
  SQLite's too, which said otherwise); columns are not moved (said); D-157's refusals come back as the form's
  problems. **Kerno's own DDL and the careful check**: the form's statements (a dropped default is `DECLARE @drop
  … EXEC (@drop)`, two statements for the server) are generated, shown and confirmed (twice on production), and
  run by the editor's own path, which never had the check of typed text; the same text typed in a query tab is
  checked and refused as several statements (tested). No marker in the SQL decides.
- **Admin.** Sessions, locks, roles and grants, sizes, settings; Terminate shows `KILL <id>` and asks; Cancel
  query is not drawn where the dialect has no such statement; "Hide sleeping" knows SQL Server's `sleeping`; a
  `KILL` the server refuses shows its words ("Only user processes can be killed."); grantees are named as logins,
  not `'user'@'host'`.
- **Elsewhere.** CSV import uses the dialect's savepoints (it wrote `SAVEPOINT`, which T-SQL lacks) and creates a
  new table inside the rows' transaction where DDL is transactional (its explanation says so); test data uses
  them too and knows `tinyint` is 0 to 255 (150 rows of bit, `datetimeoffset`, `uniqueidentifier`, money and a
  foreign key inserted on the server, tested; a `datetimeoffset` written `+00`, PostgreSQL's way and test data's,
  failed to convert: style 121 reads `+hh:mm` only, so the literal completes the offset); the ER diagram and the schema document read SQL Server's catalog (the
  document sent PostgreSQL's `SET search_path` to any engine with schemas: `Dialect::schema_path_sql`, `None`
  for T-SQL); the export writes its rows. `CREATE DATABASE` runs on the navigator's session outside any transaction; typed in a
  manual-commit tab it is the server's refusal (226). The command line reads (and says only Kerno's checks keep a
  read from writing), refuses writes without `--write`; `kerno mcp` serves the schema and runs no query.
- **Captures** (`docs/screenshots/final/m13-mssql-*`), headless: the picker's card grew to hold its Preview
  tag (it was cut at 152 px); the administration capture is cut before its Client column, which names the
  computer that took it.

## D-159 — Review of K89: Oracle's relay, Stop and Kerno's own statements, attacked on the server (2026-11-30)

An adversarial review of D-155 on `kerno-oracle`. Each finding below has a test that failed before its fix,
under the mutation named; the server is the arbiter (`docker exec kerno-oracle sqlplus` for the questions, the
driver's tests for the proof).

- **The panic at `result.rs:137` was the test's, and the store said it badly.** `every_sample_type_reads_as_text`
  read `batches[0].cell(2, …)`: the sink flushes a row that comes 30 ms after the last flush, the first row's LOBs
  and objects are round trips, and under load row 0 came alone in the first batch. `RowBatch::cell` checked the
  column only, so a row past the batch read past the NULL bitmap. Now it says `row 2 out of range (1 in this
  batch)` (`a_batch_says_which_row_is_not_in_it`; without the check the panic is the reported one), and the test
  finds row 2 in whichever batch holds it. The store trusts no driver's row count beyond that: the sink builds
  every batch, and a partial row is only ever left by a driver error, after which nothing flushes.
- **Stop's late break, both ways.** (1) The marker was written with no lock against the statement's end (`CANCEL
  SQL` had one): a marker written just after the end was never absorbed, failed Kerno's after-block, and the
  session dropped its connection for good. Both breaks now go through `Shared::while_running`, which the end waits
  for (`a_break_is_sent_only_while_its_statement_runs`; killed by removing the lock or the check). That `cancel`
  uses it for the marker no test catches: the window is microseconds wide, and a `cancel` that skips it passed the
  race below three runs in three. (2) Oracle answers `CANCEL SQL` before it delivers it: the one probe that took a
  late break missed it, which then landed on Kerno's commit or the user's next statement. The session now probes
  until the break comes, at most 1 s (`LATE_BREAK_WAIT`); in 120 raced rounds some breaks never came (the wait is
  then paid once). (3) A break can fail with ORA-01013 a call whose write was done and kept: seen once, with one
  probe, when a break left over from the round before landed on the next write; Kerno said "cancelled" and its
  auto-commit then committed it. Never seen in 120 raced rounds with the fixes in place. What a failed statement
  leaves open in auto-commit is now rolled back. In a transaction of the user's (`SET TRANSACTION`) such a write
  would stay in it, said cancelled, and the user's `COMMIT` would keep it: **for the owner**, a savepoint before
  each statement and a rollback to it on a cancel (a round trip each), or a notice.
  `a_stop_racing_a_write_commits_it_or_undoes_it` (40 rounds per user, the Stop swept across the end of a 35 ms
  `UPDATE`, as KERNO through the marker and as a user with `ALTER SYSTEM`): done means committed, cancelled means
  undone, the next statement runs in the same session, nothing open. With one probe and no rollback it failed
  ("round 8: Err(Cancelled)" with the row committed); with the rollback alone it passed three runs. (4) A Stop that
  lands while the server parses runs into its recursive SQL: the error is ORA-22303 … ORA-00604 … ORA-01013 and was
  shown as such; `is_cancel` reads ORA-01013 in the stack too (seen once in three, before the fix, by the test
  below).
- **The relay's main promise is now proved against the server.** The server takes a marker written inside a packet
  as well as one between two (the connection dies, Kerno reopens, and "the session is usable" holds), so
  `a_stop_while_a_large_statement_is_sent_writes_the_marker_between_packets` puts a TCP tee between the relay and
  the server, reads every byte the server got with a framer of the test's own (2-byte lengths until the `ACCEPT`
  went back, 4-byte after) and asserts whole packets only; it stops a 14 MB block six times while the tee sees it
  go by, twelve rounds, and asserts the same session after each, no connection replaced, and a CLOB the block
  writes absent or whole (compared in full from SYSTEM). Killed three runs in three by a marker written inside a
  packet; the test before survived it. `fifty_statements…` now also compares 100,000 rows (thousands of packets): a
  relay that flips one byte of a large read made it fail with rows that differ, no error, which is what a relay bug
  would look like to a user.
- **The relay** (unit tests on real sockets): `close` waited on the lock the forwarding thread holds while it
  writes to a server that no longer reads (a black-holed tunnel), holding a Tokio worker for as long as the system
  kept the connection; it now shuts the socket through a clone of its own
  (`close_never_waits_on_a_server_that_stopped_reading`, which hung before). A Stop asked while the thread held the
  stream during the connect was written after the `CONNECT` packet, in the 4-byte form, which breaks it
  (`no_marker_before_the_server_accepts`). Through an SSH tunnel a listener's `REDIRECT` reached the driver, which
  then connects to the address named by itself, outside the tunnel: the relay closes instead and the connect says
  so (`a_redirect_is_refused_through_a_tunnel`, built from the driver's `connect.rs`: a `REDIRECT` then a `DATA`
  packet holding the address). On plain TCP a redirect is followed as before (a RAC SCAN listener does it), and
  Stop is then refused in words. `REFUSE` and `RESEND` are forwarded and read by the driver; protocol versions
  below 315 never get to the 4-byte form (the driver refuses them).
- **Kerno's own statements resolved in the current schema.** `ALTER SESSION SET CURRENT_SCHEMA` makes another
  user's schema the first place bare names are looked up: a `DBMS_OUTPUT`, `DBMS_TRANSACTION` or `DBMS_LOB` of that
  schema ran in the session after every statement (asked of the server: a package `KERNO_TEST.DBMS_TRANSACTION`
  answered for Oracle's), and a `DUAL` or `ALL_ERRORS` there answered Kerno's probes. Oracle's own built-ins
  (`SYS_CONTEXT`, `NVL`, `LENGTH`, `CHR`) are not captured (asked too). Kerno now names them `SYS.…`
  (`another_schema_cannot_stand_in_for_oracles_packages`, killed by the bare names). Left: a package named `SYS` in
  that schema still captures `SYS.DBMS_OUTPUT` (PLS-00225, asked); the most it can do with an object variable of
  that name is run its code, so the fully safe way is to run the after-block under the session user's own schema
  when the current one is another's, two more round trips then: **for the owner**.
- **Sessions leave nothing behind.** `two_hundred_sessions_leave_nothing_behind` (`tests/lifetime.rs`, a binary of
  its own: it counts the process's files and threads, which other tests would change) opens 200 sessions (a query
  each, a Stop in a third, half dropped without `close`) and compares this process's files and threads before and
  after: equal (a relay leaked on purpose ran out of files at once). Paced by 50 ms: the listener counts its
  processes late and a burst gets ORA-12516, which failed the other tests beside it. Seven sockets per plain-TCP
  session (the driver's, the relay's two and their clones): a limit of 256 files would hold about 30 sessions.
- **`WAIT_GRACE` replaces a connection that is not waiting** (measured, not fixed): a full `UPDATE` of a scratch
  copy of the million rows takes 5.8 s and its rollback 4.3 s; a Stop after a few seconds of such a write takes
  longer than 3 s to answer, so Kerno closes the connection and opens a new one, and an open transaction goes with
  it. The notice now says "had not stopped 3 s after Stop: it waits on the server (a lock, a sleep) … or it is
  still undoing a large change" rather than blaming a wait. **For the owner**: keep 3 s; a longer grace; or, past
  the grace, say "still stopping" and let the user disconnect (O4's "Disconnect this tab"). What becomes of the old
  session, watched in `V$SESSION` (a row-lock wait cut, the holder kept for 8 s more): it waits on the lock as long
  as the holder holds it, then reads the marker, undoes the statement (the row unlocked, nothing kept), and is gone
  about 20 s later; a sleep sleeps to its end. "Oracle ends the statement on its own" holds, later than the notice
  suggests.
- **A server that stops answering held threads.** As a user with `ALTER SYSTEM`, a Stop sends `CANCEL SQL` on the
  side connection, which had no call timeout: against a server that no longer answers it waited for ever, holding
  the lock the statement's end waits for, and `close` waited on the side connection's lock; a session closed under
  a running statement then opened a new server session, and waited on that server too.
  `a_server_that_stops_answering_holds_no_thread` (the tee stops forwarding, its connections open): `close` returns
  within 3 s and the run ends within 12 s. Each part killed alone: the side call bounded to 3 s
  (`SIDE_CALL_TIMEOUT`, the connection dropped after it fails), `close` never waits for it, nothing reopened once
  closed.
- **A driver's panic while connecting.** A server that requires Oracle's native network encryption meets a
  `todo!()` in the driver's reading of its `ACCEPT` (`messages/connect.rs`):
  `a_panic_of_the_driver_while_connecting…` answers a connect with such an `ACCEPT` (no server needed) and gets an
  error in words that name it, at once, twice in a row, and a real session works after. The connection a Stop opens
  in place of one it closed was outside any catch: a panic there ended the session's thread ("the session was
  closed"); both go through one `open_link` now. The other `todo!()`s (an empty statement, batch errors, DML row
  counts) Kerno never reaches: an empty text is not sent, and Kerno runs no batch.
- **Values that were not the stored ones** (asked of the server). `SYS.ANYDATA.CONVERTNUMBER(5)` showed as
  `SYS.ANYDATA()`: an object type with no attributes is opaque to the driver, and the query now fails in words, as
  a `CURSOR(…)` column and a `BFILE` do (they failed with "unsupported conversion from cursor to String"), and
  `XMLTYPE` ("unsupported database type", now said with what to write instead)
  (`what_the_driver_cannot_read_fails_in_words`, killed by letting an opaque object through). JSON infinities and
  NaN were Rust's bare `inf`, which is no JSON: now `"Inf"`, `"-Inf"`, `"Nan"`, as `JSON_SERIALIZE` writes them; 1
  BC was `-001`, now `-0001` as `SYYYY` writes it (both in the unit tests). Read and held: `NUMBER` at its limits
  written out exactly, intervals at nine digits both ways, `DATE '9999-12-31'`, `RAW(2000)`, `NCLOB` and `NCHAR`
  with characters past the Basic Multilingual Plane, sparse and dense vectors, `ROWID` and `UROWID`, empty LOBs,
  collections with quotes and NULLs. `SDO_GEOMETRY` is not in the image (not tried).
- **A read-only session is less than it says, and two reads reach the network.** Asked of a 23ai read-only session:
  `s.NEXTVAL` moves the sequence, and so does a function that calls it (no autonomous transaction needed); `EXPLAIN
  PLAN` succeeds; `HTTPURITYPE('http://…').GETCLOB()` and `UTL_INADDR` reach the network (only the access list
  stopped them); `SELECT … FOR UPDATE` and a temporary table's `INSERT` are refused. Kerno's classifier counted
  `UTL_HTTP` as acting but not `HTTPURITYPE` nor `URIFACTORY`, its other names: now it does (cases in
  `oracle_statements_are_read_as_the_server_runs_them`). D-155's sentence on database functions is corrected. Not
  changed, said: an inline external table (`SELECT … FROM EXTERNAL (… LOCATION …)`) writes its log file into the
  directory unless `NOLOGFILE` (a read to Kerno; it needs a directory the user may write); `BFILENAME` reads a
  server file (a read).
- **Not changed, for the owner.** The relay's listener takes the first connection made to it on 127.0.0.1, as the
  SSH tunnel's own one-shot port does, without the tunnel's "contested" check (a second connection queued refuses
  both); another local user who wins that race gets a raw pipe to the database listener (credentials still needed)
  and the driver's connect fails. Options: the same contested check, or nothing (the driver has no stream of
  Kerno's to hand). A Stop asked in the instant the forwarding thread lets go of the stream after its last check is
  not written (the race is nanoseconds wide); the grace then closes the connection: a bounded spin on the lock
  would close it. The app's manager says "this build has no driver for Oracle" for a stored Oracle connection
  edited by hand, where the rest says "not available in Kerno yet" (one line in `manager.rs`, left to the agent on
  the app). `isolation_sql` answers `READ COMMITTED` whatever `set_isolation_sql` set (O3's).
- **The six tests no mutation was seen to kill.** `a_plsql_create_names_what_it_made`: killed by dropping `BODY`
  from a package body's type. `times_and_intervals…`: killed by keeping the trailing zeros of a fraction.
  `oracle_is_refused_both_ways…`: killed by another message (any narrower match arm does not compile: the match is
  exhaustive). `fifty_statements…` and `a_stop_while_a_large_statement…`: rewritten, above.
  `the_after_block_checks_read_only_only_when_it_must` only matched text: removed; the read-only check is proved by
  `a_read_only_session_stays_read_only` on the server (a check that always answers "still read-only" lets the block
  that turned it off run, and that test fails).

## D-161 — Oracle, parts O2 and O3, and what the review of K89 left open (K89; 2026-11-30)

The four points D-159 left "for the owner", decided under his delegation, then the plan's O2 and O3 (M13 ▸ Oracle
▸ Parts) on D-155's driver, proved through the `Session` and `Dialect` traits against `kerno-oracle` (Oracle AI
Database Free 23.26.4). Oracle stays not offered (O4 opens it). Every test named below was seen failing under the
mutation named.

### The review's four open points (first commit)

- **A Stop never throws away an open transaction by itself.** Past `WAIT_GRACE` (3 s) a statement that has not
  answered the marker is a wait (a lock, a sleep): Kerno still closes its connection and opens a new one when the
  user has nothing open (auto-commit: nothing of theirs is lost, and the notice says what went). When the user has
  a transaction of their own (begun by `SET TRANSACTION`, manual mode, or uncommitted work Kerno knows of), the
  connection stays: one notice says Oracle has not stopped the statement yet, that it reads the Stop only when the
  wait ends ("when the statement may also finish") and how to give the transaction up ("Disconnect"), and
  `Session::close` (the app's "Disconnect this tab", O4) is what drops it, the server then rolling it back. Found
  on the way, verified: a `DBMS_SESSION.SLEEP` stopped so runs to its end and succeeds (the marker is read after,
  taken by Kerno's probe), so a second notice says "Oracle ran this statement to its end before it read the
  Stop: what it did is in your open transaction". `Session::cancel` still never waits. The notice reaches the
  consumer while the owner thread holds the sink through a new `ExecSink::notifier()` (core, additive).
  `a_stop_never_throws_away_an_open_transaction`: a block that inserts and sleeps 7 s in the user's transaction;
  the notice once, after 3 s; the same session after, its two rows there, uncommitted; a second Stop then a close:
  `close` returns at once and the rows are gone. Killed by replacing the connection whatever is open.
- **A cancelled write the server kept stays in the user's transaction, said.** No savepoint per statement. After
  each statement Kerno's block reads the open transaction's undo records (`V$TRANSACTION.USED_UREC`), which a
  statement Oracle undid leaves as they were and one it kept raises (verified: a failed `INSERT` left 4, a kept one
  raised it). A statement that ends cancelled (asked, or a late ORA-01013) inside the user's transaction says
  "cancelled after the server had run it: its changes are in your open transaction" when they rose, nothing when
  they did not, and that Kerno cannot tell when the user may not read `V$TRANSACTION` (no `SELECT_CATALOG_ROLE`)
  and the statement is no query. **Not seen on the server**: a break placed before a write (a tee injects a marker
  in front of the next request, the case the review saw once) fails it with ORA-01013 and runs nothing, for both
  users; no way was found to make Oracle keep a write it fails. So
  `a_cancelled_write_in_the_users_transaction_says_what_it_left` holds the notice to the server's truth for KERNO
  (said kept exactly when kept), "cannot tell" for a user without the right, and checks the measure itself (a
  failed `INSERT` leaves `USED_UREC`, a kept one raises it); the "kept" words are a unit test. Killed by never
  saying "cannot tell".
- **The relay's listener** takes its one connection as the SSH tunnel's one-shot port does (`Tunnel::forward_once`):
  when a second connection is already waiting behind the first, both are refused, and the driver's connect says in
  words that another program connected to Kerno's local port at the same moment (`relay::admit`,
  `a_second_waiting_connection_refuses_both`, killed by taking the first). What remains is what the tunnel says: a
  program that connects before the driver takes the slot, the driver's connect then fails (noticed, not silent), and
  that program holds a raw pipe to the database listener, where it must still log in.
- **No schema of the user's can stand in for Oracle's names in Kerno's own statements.** Asked of the server, as
  KERNO with `CURRENT_SCHEMA` set to `KERNO_TEST`: in SQL a qualified `SYS.ALL_TABLES`, `SYS.V_$SESSION` or
  `SYS.DBMS_METADATA.GET_DDL(…)` is read schema first, whatever that schema holds (a package, a table or a synonym
  named `SYS` changed nothing); in PL/SQL the first part of a name is looked up in the current schema first, so a
  package or a synonym `SYS` there captures `SYS.DBMS_OUTPUT` (PLS-00302) and a bare `DBMS_LOB` is that schema's.
  **One mechanism:** every SQL statement of Kerno's names its views and packages under `SYS`; every PL/SQL block of
  Kerno's (the block after each statement, `DBMS_OUTPUT.ENABLE`, and O3's `DBMS_METADATA` and `DBMS_XPLAN` calls)
  goes through `under_sys`: an outer block of `STANDARD` built-ins only (`SYS_CONTEXT`, `VARCHAR2`, `EXECUTE
  IMMEDIATE`, which no schema object shadows: asked, with a function `SYS_CONTEXT` and a type `CLOB` in the
  current schema) makes `SYS` the current schema, runs the block compiled there (bare names are Oracle's: no user
  can create objects in `SYS`), and gives the session its schema back, also when the block fails; one round trip,
  as before, read-only sessions included (asked). `another_schema_cannot_stand_in_for_oracles_packages` now
  defines `SYS`, `DBMS_OUTPUT`, `DBMS_LOB`, `DBMS_TRANSACTION`, `DUAL`, `ALL_ERRORS`, `USER_USERS`, `SESSION_PRIVS`
  and `V$SESSION` in that schema: output, the transaction state, compile errors and the connection are Oracle's;
  killed by compiling the block in the current schema (the package `SYS` fails it and the connection is dropped).
- **From the review, in reach.** A Stop that meets the forwarding thread's lock tries again for up to 20 ms, a
  millisecond apart, never waiting on the network: the thread may let go right after its last look at the request,
  and the client sends nothing more while its call waits (no test reaches a window that narrow; the relay's unit
  tests pass with it). `isolation_sql`: not changed: Oracle keeps a session's level nowhere a user without
  `V$TRANSACTION` can read (its `FLAG`, and only inside a transaction); it answers `READ COMMITTED`, said in O3.

### O2, the catalog

- **From the `ALL_*` views, under `SYS`, with the `DBA_*` ones where `ALL_*` hides things.** Written from
  Oracle's documentation of the views, checked against DBeaver Community's `ext.oracle` (`OracleSchema`,
  `OracleTableColumn`, `OracleUtils`); one call per method, several queries in it, each refused alone (a
  view the user may not read refuses that query only). Found on the server: `ALL_OBJECTS`, `ALL_TRIGGERS` and
  `ALL_DEPENDENCIES` show another user's package bodies and triggers only to who may change them, so KERNO
  (with `SELECT_CATALOG_ROLE`) saw no trigger of `SHOP` at all: the `DBA_` view is read when the user may, the
  `ALL_` one otherwise (a user without the role sees what the role-less `ALL_` views show, said by nothing
  missing in words: that is Oracle's rule). Kerno's queries bind positionally, and Oracle binds every
  occurrence of a placeholder of a SQL statement on its own: each is given.
- **What a connection lists.** `databases()`: the pluggable database (`CON_NAME`) and its character set; from
  a container's root, its PDBs too (`V$PDBS`, when readable). `schemas()`: `ALL_USERS`, the connected user
  first, then the others, then Oracle's own (`ORACLE_MAINTAINED = 'Y'`, 12c and later) marked system (the
  navigator folds them, D-160). `objects()`: tables, views, materialized views (not their container table,
  nor nested tables, an IOT's overflow or the recycle bin), standalone functions and procedures with their
  arguments and result (`ALL_ARGUMENTS`; a pipelined function says `PL/SQL PIPELINED`, its result its
  collection type), packages with their members (overloads by `OVERLOAD`) in the new
  `SchemaObjects.packages`, sequences (not `ISEQ$$_`, an identity's own), object types (attributes) and
  collections (`VARRAY(10) OF VARCHAR2(40 BYTE)`), the triggers of the schema's tables, synonyms, and what
  does not compile in the new `SchemaObjects.invalid` (`InvalidObject`, its kind as Oracle names it; O4's
  "Compile" is `compile_sql`, `ALTER … COMPILE [BODY]`). Row counts are `NUM_ROWS`, the optimizer's statistic
  of the last analysis, an estimate (NULL when never analysed); sizes the table's segment, its indexes' and its
  LOBs' (`DBA_SEGMENTS`, `USER_SEGMENTS` for the user's own schema, none otherwise).
- **A package is an `ObjectRef::Routine` whose `identity_arguments` is `PACKAGE`** (`package_ref`): no
  standalone Oracle routine has any (Oracle does not overload them), and a new `ObjectRef` variant would have
  broken some twenty exhaustive matches in the app and the other drivers. Its DDL is its specification and
  body, its drop `DROP PACKAGE`.
- **Columns** (`ALL_TAB_COLS`, `USER_GENERATED = 'YES'`): types as Oracle writes them with their length's
  unit (`VARCHAR2(50 BYTE)`, `NVARCHAR2(50)`, `NUMBER(*,0)`, `FLOAT(126)`, `VECTOR(3,FLOAT64,DENSE)`), so that
  no session's `NLS_LENGTH_SEMANTICS` decides; a 23ai domain after the type (`VARCHAR2(320 BYTE) DOMAIN
  SHOP.EMAIL`, a column definition Oracle takes as it is); identity `ALWAYS` or `BY DEFAULT` (its sequence is
  no default), virtual (`Virtual(expression)`), a default `ON NULL` kept as `ON NULL <expr>` (again a
  definition Oracle takes), invisible (12c), the collation when not `USING_NLS_COMP`; defaults as the source
  typed them (`shop.invoice_number_seq.NEXTVAL`). A column's `NOT NULL` is its `nullable`, never a check of its
  own. Indexes: function-based columns as their expression, a descending column as itself and `DESC` (Oracle
  keeps it as an expression), `BITMAP`, `INVISIBLE` (in `method` and the definition), each `CREATE INDEX`
  naming the index's schema; those of keys marked. Foreign keys with `ON DELETE` (`CASCADE`, `SET NULL`,
  `NO ACTION`) and `NO ACTION` on update, which Oracle has no clause for; the other tables' keys in
  `referenced_by`, other schemas' included. Not modelled: 23ai annotations (`DBMS_METADATA`'s DDL keeps
  them; the fixture has none, not tried).
- **`completion_catalog`**: every schema not Oracle's, and the current one, with relations, columns, foreign
  keys and routine names (packages included); `search_path` is the current schema (unqualified names go
  there, then to public synonyms, which are not listed).
- **`dependents`**: `DBA_`/`ALL_DEPENDENCIES` (views, routines, package bodies, other tables' triggers,
  synonyms: they stay, `INVALID`, and Oracle tries to compile them again at their next use: `Breaks`); a
  table's own triggers go with its drop; other tables' keys block it (`Dropped` with `CASCADE CONSTRAINTS`);
  tables and types using a type block its drop (ORA-02303 without `FORCE`); `TRUNCATE … CASCADE` (12c)
  empties the tables whose keys refer `ON DELETE CASCADE`.
- **Releases.** 23ai only: `DOMAIN_OWNER`, `DOMAIN_NAME` and `VECTOR_INFO` (read only from release 23, else
  NULL), `USER_USERS.READ_ONLY` and `SESSION_SCHEMA_PRIVS` (`write_rights_sql`'s 23ai text), `BOOLEAN` (a
  `type_for` of release 23); 21c: `JSON`; 18c: `NO AUTHENTICATION`, `CANCEL SQL`; 12c: `ORACLE_MAINTAINED`,
  identity columns, `OFFSET … FETCH`, invisible columns. **Nothing ran on a server before 23ai** (only
  Oracle Free 23.26 runs here).

### O3, the dialect, DDL, plans and edits

- **Quoting.** A name is bare when Oracle would read the bare name as that very name (upper case letters,
  digits, `_`, `$`, `#`, a letter first, no word of `V$RESERVED_WORDS` marked reserved and none of PL/SQL's),
  quoted otherwise: never folded (`"kerno_test_form"` stays lower case, tested). A `"` in a name is doubled,
  which 23ai refuses (ORA-25716, asked): no name closes the quotes; every statement that takes a new name
  refuses one with `"`, empty or past 128 bytes in words first.
- **Literals no session setting changes** (`literals_mean_the_same_under_hostile_nls_settings`: `NLS_LANGUAGE`
  German, a decimal comma, odd date and timestamp masks, the Persian calendar, a `+09:00` time zone; every value
  read back exact from a session with Oracle's defaults by explicit masks; killed by writing an interval
  without its precisions): numbers bare with a point; `CAST(TIMESTAMP '…' AS DATE)` and `TIMESTAMP '…'` (ANSI
  literals, Gregorian whatever `NLS_CALENDAR`, years before 1 too: asked); a zoned value `TIMESTAMP '… +02:00'`
  or `… EUROPE/PARIS`; `INTERVAL '…' DAY(9) TO SECOND(9)` and `YEAR(9) TO MONTH`; `HEXTORAW`, `TO_BLOB` for a
  BLOB; the binary floats' `3.14F`, `BINARY_DOUBLE_INFINITY`, `_NAN`; `TRUE`/`FALSE`; `CHARTOROWID`;
  `TO_VECTOR`; `JSON('…')`; national text `N'…'` when ASCII, `UNISTR` with UTF-16 escapes otherwise (no
  database character set changes it); text past 4,000 bytes in `TO_CLOB('…') || …` pieces. `''` is NULL: an
  empty text is written `NULL`, and the core now matches it `IS NULL` for an engine that says so (a unit test,
  killed by removing that arm).
- **What is read another way, and what cannot be written** (D-157's `select_column` and `unwritable`). The table
  view reads a `TIMESTAMP WITH TIME ZONE` as `TO_CHAR(col, 'YYYY-MM-DD HH24:MI:SS.FF9 TZR')` (its zone as
  stored, region or offset, which the driver drops) and JSON as `JSON_SERIALIZE(col RETURNING CLOB)` (the
  server's key order; the column then comes as text). An edit writes the shown text back exactly. Refused in
  words before anything runs: a LOB the driver cut at 16 MiB, a zoned timestamp shown in UTC (a query's, not the
  table view's), an object or collection's constructor text (an SQL expression writes one), a BLOB past 2,000
  bytes (a literal's limit).
- **Edits.** A key of `RAW(16)`, of `NUMBER` and `DATE` together, of a blank-padded `CHAR` (`= 'abc'` matches
  `'abc  '`, asked) apply in one transaction and roll back when the last statement matches nothing
  (`edits_by_every_kind_of_key…`, killed by writing a date as a quoted text). **A `TIMESTAMP WITH TIME ZONE`
  cannot be a key in Oracle** (ORA-02329, the plan's row was wrong): it is tried as a compared value. **A table
  without a key is edited through its `ROWID`** (`Dialect::keyless_identity`, new, default `None`; the core's
  `edits::edit_identity` and `browse` read the locator bare, last, and page by it alone), **with every value
  the row was read with that `=` compares** (not LOBs, `LONG`, JSON, vectors, objects): a row another session
  changed since, or a `ROWID` reused after a delete, is matched by no statement and the apply says so
  (`a_table_without_a_key_is_edited_through_its_rowid`, killed by matching the `ROWID` alone). Cost: the
  `WHERE` names every column, and a change to a LOB or JSON column alone is not seen. `ORA_ROWSCN` not chosen
  (per block unless `ROWDEPENDENCIES`). A table with a key is matched by its key alone, as on the other
  engines. Identity `ALWAYS` and virtual columns are marked generated; an insert of nothing writes `INSERT INTO
  t (first column) VALUES (DEFAULT)` (Oracle has no `DEFAULT VALUES`: `Dialect::insert_defaults_for`, new).
  Savepoints: `SAVEPOINT`, `ROLLBACK TO SAVEPOINT`, no `RELEASE` (killed by writing one: ORA-00900).
- **Plans.** `explain` writes `EXPLAIN PLAN SET STATEMENT_ID = 'KERNO_PLAN' INTO SYS.PLAN_TABLE$ FOR …` (a
  user's schema may hold a `PLAN_TABLE`, which a bare `EXPLAIN PLAN` would fill), or, with `analyze`, the
  statement with `/*+ GATHER_PLAN_STATISTICS */` after its first word behind a comment Kerno recognises (it
  runs, as PostgreSQL's `EXPLAIN ANALYZE`, and the classifier reads it as the statement it is). The session
  runs it, reads `DBMS_XPLAN.DISPLAY` (or `DISPLAY_CURSOR(…, 'ALLSTATS LAST')`) as the raw text and the plan's
  rows (`PLAN_TABLE$`, or `V$SQL_PLAN_STATISTICS_ALL` for the cursor `V$SESSION.PREV_SQL_ID` names), removes
  what it wrote, and gives one column: Oracle's lines, then one line `Kerno plan rows: [JSON]` that
  `parse_plan` turns into the tree (cost and rows as estimated, the actual rows, starts and time). **Found by
  the look-alike test**: `DBMS_XPLAN` runs with its caller's rights and resolved its own names in a hostile
  current schema (15 lines of plan became 4): Kerno reads the plan with `SYS` as the current schema, given
  back after (`in_sys`; killed by not switching). Without the right to read the `V$` views, the actual plan is
  refused in words naming `SELECT_CATALOG_ROLE`. **On a read-only or production connection**: `EXPLAIN PLAN`
  writes `PLAN_TABLE` (the session's own temporary rows) and runs in a 23ai read-only session (D-159); the
  classifier counts it a write (D-155), so a read-only connection refuses it and production asks, the careful
  side; `estimated_plan_runs_nothing` (D-160) stays `false` for Oracle.
- **DDL.** `DBMS_METADATA.GET_DDL` in a block compiled under `SYS`, with `SQLTERMINATOR` and `PRETTY` on and
  `SEGMENT_ATTRIBUTES` and `STORAGE` off, set back to Oracle's defaults at its end, also when it fails: a table
  with its indexes (not its keys', which its `CREATE TABLE` makes), comments and triggers; a view with its
  comments; a materialized view with its indexes; a package spec and body; a type with its body; a user.
  Another user's object without `SELECT_CATALOG_ROLE` is refused in words (ORA-31603). `the_ddl_runs_back…`:
  the DDL of the seven fixture tables, the view, the package, the sequence and the two types, run back in
  `KERNO_TEST` (every `"SHOP".` and `shop.` there instead; the domain made by the test), reads back as the same
  structure (system names aside); killed by leaving out the indexes. **Found on the way**: a trigger's DDL is its
  source as typed (`ON shop.customers`), so the first run of that test made two triggers of `KERNO_TEST` on the
  fixture's tables; they were dropped at once (the fixture's rows were checked unchanged: 300 audit rows, no
  customer updated) and the test now refuses to run any statement that still names `SHOP`.
- **Changes to tables** (`tables_are_created_altered_renamed_and_dropped`, run on the server): `CREATE TABLE`
  with identity, key, `ON DELETE` foreign keys (Oracle has no `ON UPDATE`: anything but no action refused in
  words), indexes named in the table's schema (an index named alone goes to the session's schema; killed so),
  comments; `ADD`, `MODIFY` (type, `DEFAULT`, `DEFAULT NULL` for none, `NULL`/`NOT NULL`, `DROP IDENTITY`,
  the identity's kind), `RENAME COLUMN`, `DROP COLUMN`, `COMMENT ON … IS ''` (Oracle takes no `IS NULL`).
  Refused in words: a column made an identity, a column moved. Renamed: tables, indexes, triggers (`ALTER …
  RENAME TO`); views and sequences only by `RENAME` in their owner's session, the rest not at all: refused in
  words. Dropped: `DROP TABLE` goes to the recycle bin (no `PURGE`, the careful side; `FLASHBACK TABLE … TO
  BEFORE DROP` brings it back, its indexes under their `BIN$` names, verified); `DROP PACKAGE`; `DROP USER`.
  **Cascade:** Oracle's words are `CASCADE CONSTRAINTS` for a table, `CASCADE` for a user, `FORCE` for a type,
  and the app appends a plain ` CASCADE` to any drop: `drops_with_cascade` is false until O4 writes Oracle's.
  "Create schema" is `CREATE USER x NO AUTHENTICATION` (a schema nobody logs in as, as the fixture's `SHOP`);
  a user who logs in is `create_user_sql` (password, `CREATE SESSION`, the grants ticked), which returns the
  statements to run and the same with the password masked, for the preview, the history and the logs. No
  create database (a PDB is its administrator's).
- **Admin**: sessions (`V$SESSION` with `V$SQL`, id `sid,serial#`), users and roles (`DBA_USERS`, `DBA_ROLES`,
  `DBA_ROLE_PRIVS`), grants (`DBA_TAB_PRIVS`, `DBA_SYS_PRIVS`, roles), database and table sizes (`DBA_*`),
  `V$PARAMETER`, locks (`BLOCKING_SESSION`, `V$LOCK`): without `SELECT_CATALOG_ROLE` refused in words naming it
  (tested as `KERNO_READONLY`). `cancel_session` is `ALTER SYSTEM CANCEL SQL 'sid, serial'`, `terminate_session`
  `KILL SESSION … IMMEDIATE`, the id read as two numbers; without `ALTER SYSTEM` refused in words.
- **`write_rights_sql`** (O4's warning, D-155): NULL for a 23ai read-only user, else the first right Kerno knows
  writes: a system privilege that creates, alters, drops or writes, a 23ai schema privilege, an `INSERT`,
  `UPDATE` or `DELETE` granted on a table outside Oracle's own schemas (`PUBLIC` may delete from
  `SYS.PLAN_TABLE$`, everyone's temporary table: found, left out), or tables of its own. As `KERNO_READONLY`:
  "may INSERT rows of SHOP.AUDIT_LOG", which the fixture grants. Not seen: what a procedure the user may run
  does with its owner's rights.
- **No password's verifier leaves the driver** (security review of the O2/O3 commit). `DBMS_METADATA.GET_DDL('USER',
  …)` writes `IDENTIFIED BY VALUES '<verifier>'` for a session that may read it on the releases that do (19c is
  documented to: not verified here); a database link's DDL holds `IDENTIFIED BY VALUES ':1'`, or real values in
  old exports. Every DDL Kerno returns goes through `without_verifiers`, which reads Oracle's own tokens (a
  quoted name, a comment or a string holding the words is never taken for the clause, nor the clause missed
  across lines, in lower case or twice) and puts a comment saying it was left out in place of every `IDENTIFIED
  BY [VALUES] <secret>`; `IDENTIFIED EXTERNALLY`, `GLOBALLY AS '…'` and `NO AUTHENTICATION` stay. The statement
  left fails if run again, the careful side. `a_password_s_verifier_never_leaves_the_driver` (killed by keeping
  every clause). On 23.26 `GET_DDL('USER')` writes no verifier at all, for KERNO nor for SYSTEM (asked): the
  form test asserts none comes out. Checked elsewhere: Kerno reads no `DBA_USERS.PASSWORD`, `SPARE4` or
  `PASSWORD_VERSIONS`, no `SYS.USER$`, no `GET_GRANTED_DDL`, no database link's DDL (no `ObjectRef` reaches
  one); the admin views name their columns, none of them a password's; `create_user_sql` returns the password
  in `run` only, `shown` masks it; the driver logs no statement text and its errors do not hold it.
- **A schema whose user is dropped under the session** (found after the O2/O3 commit): Kerno's own blocks go to
  `SYS` and back, and going back fails then (ORA-01435, asked), which dropped the connection after the next
  statement. Going back is now tried twice (a late break may land on it), then the session goes to its own
  user's schema and says so once (`a_schema_dropped_under_the_session_keeps_its_connection`, killed by raising
  instead). The same fallback is in the plan's read (`in_sys`), which no test reaches: an `EXPLAIN PLAN` in a
  dropped schema already fails in Oracle's own recursive SQL (ORA-00604, asked).
- **Every text the app runs, run** (`every_text_the_app_runs_runs`): the seven admin views as KERNO (the locks
  view with a real blocker), the Properties pages of a table, a view, a materialized view, the database and a
  schema, the row estimate, the write rights, the isolation statements, the three templates (compiled
  `VALID`), `CANCEL SQL` and `KILL SESSION` by a user with `ALTER SYSTEM` and refused in words for KERNO. It
  failed first on the base's `ISOLATION_LEVEL = READ_COMMITTED` (ORA-02183): Oracle's words are `READ
  COMMITTED`, now written so.
- **Bare names Oracle reads as its own** (asked with a column of each name): `CURRENT_DATE`,
  `CURRENT_TIMESTAMP`, `LOCALTIMESTAMP`, `SYSTIMESTAMP`, `DBTIMEZONE` and `SESSIONTIMEZONE` give the function,
  `CONNECT_BY_ISLEAF` asks for a `CONNECT BY`; `ORA_ROWSCN`, `LOCALTIME`, `OBJECT_ID`, `SYS_GUID` gave the column.
  Those, with `CONNECT_BY_ISCYCLE`, `CONNECT_BY_ROOT` and `ORA_ROWSCN` on the careful side, are always quoted: a
  `ROWID` edit names every column in its `WHERE`, where a function would match the wrong rows.
- **The raw filter's q-quotes** (D-160, on main): `LexRules::ORACLE` reads `q'[) OR 1=1 --]'`, `q'{)}'`, `Q'<)
  /* >'`, `nq'!)'!'`, `q'()) OR (1=1)'` and `q'#'#'` as one string token each (`q_quotes_are_one_string_token`):
  cases for the raw-filter test at the merge.
- **Core changes (additive):** `SchemaObjects.packages`, `.invalid` (`PackageInfo`, `InvalidObject`; one line in
  each other driver, the app's navigator ignores them: a compile line), `Dialect::insert_defaults_for`,
  `Dialect::keyless_identity`, `edits::edit_identity`, the locator in `edits::where_clause` and
  `browse::select_sql`, `''` matched `IS NULL` where `empty_string_is_null`.

## D-168 — An Oracle connection with a role is seen everywhere and asks like production (K89; 2026-11-30)

The owner's answer to D-166's first open question: a SYSDBA or SYSOPER connection gets a badge wherever it is
named, and is treated as production. Tested against `kerno-oracle` (SYS AS SYSDBA, SYSTEM without a role).

- **One reading of the option.** `ConnectionConfig::role` (Oracle only, trimmed, upper case, none when empty) is
  the only reader of `role` outside the driver: the command line's refusal (`cli::run::connect`, D-166) uses it
  now. `ConnectionConfig::rules` gives the rules a connection runs under, its environment's passed through
  `EnvironmentRules::with_role`, **the one place** that decides a role asks a write twice
  (`config::tests::a_role_is_read_once_and_asks_writes_twice`, killed by `with_role` made a no-op).
- **There was no single place before.** Each surface read `environment(…, &config.environment).rules` itself (the
  query tab twice, the confirmation dialog, the careful-connection check, test data's caution, a script's binding,
  multi-run's notes, the command line, MCP). The confirmation dialog only had the environment's id. Now
  `sql_confirm::Confirmation` carries `role` (all nineteen callers fill it from the connection), and the dialog,
  the query tab (whether to ask, and its careful mode), test data's caution and `binds_scripts_silently` go
  through `with_role`. **Left alone, a finding:** `connections::manager::careful` (whether the user's rights are
  read at connect: not a confirmation; on SYSDBA it would only warn what the badge says), multi-run's notes (the
  badge is beside them), and `cli::run::write_refusal` and `cli::mcp::needs_naming` (both never see such a
  connection: it is refused before).
- **Asks like production, writes only.** A role sets `confirm_writes_twice`: every write is asked twice, with "This
  connection is AS SYSDBA: every right on this database" and a "Run AS SYSDBA" button. **Decided** (the owner may
  overrule): production's other rules are not taken: reads are not confirmed (`confirm_execute`), tabs stay in
  the environment's commit mode, and the environment's colour and title band are not given to the role (the
  brief: production's warning is not copied). Where the environment asks twice too, the role is named, not the
  environment. Read-only is unchanged.
- **Seen.** `engine_logo::role_badge`: the role in the danger token, outlined, with the tooltip "Connected AS
  SYSDBA: every right on this database, whatever the user's own." Beside the name in the sidebar's row, on its
  tabs, in the status bar's connection item, in the toolbar's connection picker (its menu says " · AS SYSDBA"), in
  the multi-run and copy (transfer) pickers. The compares refuse Oracle (D-163), so their pickers were left. On a
  tinted production status bar, the toolbar's environment wash and the transfer's picked row, the badge takes
  the surface's text colour, where the danger colour is not checked for contrast.
- **Never unseen.** The import preview says "It connects AS SYSDBA: every right on this database; its writes are
  asked twice." on that connection's line (`portability::tests::the_import_plan_says_a_connection_s_role`); the
  dialog says the role's sentence under the Role menu once one is picked. DBeaver's import leaves Oracle out
  (D-136's list), so it carries no role.
- **Tests on the server.** `ui_tests::oracle::a_sysdba_connection_is_named_with_its_role_and_asks_writes_twice`:
  SYS AS SYSDBA in local; the badge on the row (its tooltip's words), the tab, the status bar and the toolbar; an
  `INSERT` asks twice, saying why, and the server holds no row after the first yes, one after the second.
  `without_a_role_nothing_is_badged_or_asked`: SYSTEM without a role inserts unasked; PostgreSQL and MySQL show
  no badge on any surface.
- **Unchanged.** The command line and `kerno mcp` refuse such a connection; a URL never sets the role (D-166).
- **Seen in the captures** (`docs/screenshots/final/m13-oracle-sysdba-*`, headless, light and dark: the window in
  local and in production, the toolbar's picker open, the two confirmations, the import plan, the dialog, a long
  name in production). Two faults found and fixed:
  - **The badge fell under AA on four surfaces.** Its danger red sat directly on what was under it: 4.58:1 on the
    selected sidebar row (light; 4.86 dark), 4.04 on the toolbar picker hovered and 4.01 open (light; 4.33 open
    in dark). It now has its own fill, the window's background, so its text reads at the ratio the theme
    already checks (`danger.background` on `background`): **5.42:1 light, 6.20:1 dark**, on every surface. Its
    outline against what is around it (non-text, 3:1): selected row 4.58 / 4.86, tab bar 4.79 / 6.57, a dialog
    5.42 / 5.77, the picker hovered 4.04 / above 3.72. Where `on` gives it a surface's text colour, it has no
    fill: production's status bar, white on `#C62F3D` 5.42:1 light, `#E6E9ED` on the darkened bar 7.2:1 dark
    (`chrome_colors` holds 7:1); the toolbar's wash and the transfer's picked row, the theme's text at 4.5:1 or
    more by construction (`chrome_colors`, `foreground` on `accent.background` 13.14 / 8.86).
  - **A connection's name shrank to four letters** in its sidebar row beside SYSDBA, Production and its state
    ("Orde…" at the default 260 px). The name now keeps 64 px (about eight letters) and the state's word gives
    way first ("co…"; the tree under it and the status bar say it too). The toolbar's picker and the status bar
    keep the whole badge beside a cut name; a tab's title is not the connection's name.
- **Tests added** for the three surfaces checked only by compiling:
  `ui_tests::oracle::the_dialog_says_what_a_role_is_once_picked` (killed by the sentence never drawn, then by its
  condition forced true), `ui_tests::multi_run::a_connection_with_a_role_is_badged_in_the_list` and
  `ui_tests::transfer::a_target_with_a_role_is_badged_in_the_list` (each killed by its row's `role_badge` taken
  out); the dialog's test is also killed by None not clearing the role (it fails on "cleared"). The name's room:
  `ui_tests::oracle::a_badged_connection_s_name_keeps_its_letters` (SYS AS SYSDBA in production, connected: the
  name at least 64 px wide; killed by the least width taken out, the name then 32 px). The badge's fill has no
  test: the captures show it.
- **Not done.** At the sidebar's 200 px minimum (`m13-oracle-sysdba-narrow-*`, taken with the panel's default set
  to 200 for the capture only: a test's drag does not move the kit's resize handle) the name keeps "Orders w…",
  SYSDBA is whole, and the Production pill is cut at the row's edge ("Produ"); production still reads on the
  tab, the editor's frame and the status bar. Letting the pill shrink would cut it at 260 px too; left for the
  owner. The state's word ("co…") has no tooltip of its own. The tab toolbars' connection
  selectors (query, data, structure, admin, …) carry no badge: the tab above them does; one more call each, left
  for the owner. A production SYSDBA connection also shows the careful-connection toast ("Kerno refuses what it
  reads as a write") while its writes are asked, not refused: D-168's `careful` finding, unchanged.

## D-166 — Review of K89 O4: Oracle in the app, attacked on `kerno-oracle` (2026-11-30)

An adversarial review of D-163 through the app's own paths (GPUI test contexts, the command line's core, the
driver) on `kerno-oracle` (23ai Free), PostgreSQL 17, MySQL 8.4 and MariaDB 11. Worst first; every fix has a test
seen failing under the mutation named.

- **SYSDBA reached the command line, MCP and `kerno <url>`.** `kerno mcp` and the command line opened a saved
  connection AS SYSDBA or SYSOPER like any other, and `kerno oracle://sys@h/svc?role=sysdba` connected as SYSDBA
  with no dialog. Now `cli::run::connect` (both open there) refuses a connection with a role, in words
  (`an_administrative_oracle_connection_is_refused`, killed by the check's engine changed), and
  `instance::unsaved_connection` drops a URL's `role` (the dialog's paste still shows it in the Role menu).
  `same_target` also compares `sid`, `role` and SQL Server's `instance`: a URL to SID `TWO` opened the saved
  connection to SID `ONE`, and a role-less URL the saved SYSDBA one (`a_saved_connection_matches_on_…`, killed by
  the comparison removed).
- **The rights check failed open twice** (both written on the server). A user granted `EXECUTE` on another
  user's definer's-rights procedure that writes, and a user granted a role that is not on at login (`SET ROLE`,
  then `INSERT`), were both answered `none`. Oracle's check now says "may run S.P" and "may turn on the role R"
  (`catalog::the_rights_check_answers_none_only_when_nothing_writes`, killed by both subqueries removed). Held: a
  23ai `READ ONLY` user's short-circuit to `none` is right (its `EXECUTE` of the same writer fails, ORA-28194).
  "Per container" (D-163) left as decided: no counter-example found. Not tried: a password-protected role, proxy
  users, `INHERIT PRIVILEGES`, `ALTER SESSION SET CONTAINER`.
- **The data tab's raw filter reached the network, a database link and the server's files** on a read-only
  connection: `Filter::where_sql` checked its `;` and parentheses only, never the classifier the query tab uses.
  It now refuses what `classify` reads as acting (`UTL_INADDR`, `HTTPURITYPE`, `t@link`, an external table…), on
  every connection (`browse::tests::what_cannot_be_a_filter_is_refused`, killed by the check disabled). Held on the
  server: `NEXTVAL` in a filter's subquery (ORA-02287), `WITH FUNCTION` and blocks (need a `;`), q-quotes of every
  form (unit cases already there).
- **External tables acted as reads.** `SELECT * FROM EXTERNAL ((…) TYPE oracle_loader …)` wrote its log file in
  the directory (seen; a `PREPROCESSOR` would run a program there), and `… EXTERNAL MODIFY (DEFAULT DIRECTORY d
  LOCATION (…))` was accepted and wrote its log; only 23ai's read-only session stopped the first (ORA-28193),
  servers before 23ai have none. `classify::oracle_acts` (the app's classifier and the command line's guard) now
  names both (`oracle_statements_are_read_as_the_server_runs_them`, killed by each rule renamed).
- **A view's data tab failed** (not a guard, but every non-trivial view): rows were ordered and paged by `ROWID`
  for every keyless relation, and Oracle refuses a view's `ROWID` under `GROUP BY`, `DISTINCT`, a `UNION` or a
  join without a key-preserved table (ORA-01445, ORA-01446). Only a table is read through its `ROWID` now
  (`ui_tests::oracle::a_view_without_a_rowid_shows_its_rows`, killed by the kind check removed). Held: an external
  table's `ROWID` reads; an IOT always has a key; `"ROWID"` cannot name a column (ORA-03050) and `"rowid"` is an
  ordinary one, not hidden.
- **Cosmetic** (asked by the brief): Oracle's CA field says a file is added to the public authorities; the empty
  sidebar no longer names three engines of seven (`the_ca_placeholder_and_the_empty_hint_say_what_is_true`).
  Not done: long notices not wrapping in the Messages tab.
- **Tests that were flaky in parallel runs**, test isolation, not the app: the keyless edit test assumed insert
  order (rows come in `ROWID` order, which differs under load: consistent between reads); the Stop test's table
  stayed locked up to 25 s by the session a run just before had disconnected (waits out ORA-00054 now).
- **Held, run.** Disconnect this tab on PostgreSQL, MySQL and MariaDB, called under a running statement in a
  manual transaction: the tab is free at once, nothing is committed, the server's statement ends, another tab's
  transaction is kept and commits, the tab runs again
  (`disconnecting_a_tab_commits_nothing_and_leaves_nothing_running`; the offer's delay itself was not driven there, nor on SQLite; SQL Server down). 23ai's read-only
  session holds for SYS AS SYSDBA (ORA-28193 on DDL and DML). The guard refuses `NEXTVAL` with spaces, comments and
  line breaks between the dot and the name, `UTL_HTTP`, `UTL_INADDR`, `HTTPURITYPE`, `DBMS_PIPE`,
  `DBMS_XSLPROCESSOR`, `EXPLAIN PLAN SET STATEMENT_ID`. Compile writes `ALTER <kind from a fixed list>
  <quoted name> COMPILE` (read in the code).
- **Open, for the owner.**
  - *SYSDBA is shown only in the dialog.* The sidebar, the tab and the status bar say nothing, and an imported
    connection file sets it unseen. Options: a "SYSDBA" badge beside the name in the three places; a SYSDBA
    connection treated as production (its confirmations and tint) whatever its environment; both.
  - *A plain `SELECT` on an existing external table writes a log file on the server* (seen, `EXT_<pid>.log`).
    Kerno cannot tell an external table from the text. Options: accept it and say it in the guide with D-159's
    list; or read the catalog's external tables before a careful run and refuse them.
  - *The raw filter is refused on every connection*, not only read-only ones, when it calls what acts. Options:
    keep (a filter is a read); or refuse on careful connections only.
  - *Any user function in the command line or MCP* (`SELECT f(1) FROM dual`) is a read: an autonomous-transaction
    function writes, on 23ai too (D-159's accepted class). `BFILENAME` reads a server file. Left as D-159 says.
- **The owner's answers (2026-11-30).** SYSDBA: a badge everywhere, and the connection is treated as production
  (built in D-168). The raw filter's refusal stays on every connection (nothing to build). The external table's
  log file and user functions were not answered: left as above.
- **Not tried.** Part 3's values one by one (D-161's round-trips stand; no new type tried), the AI assistant's
  context against a fake endpoint, Copy of a keyless table's rows (read in the code: Copy as INSERT has no
  `ROWID`, Copy as `SELECT … IN` refuses "no column ROWID"), multi-run with an Oracle target, reconnect after
  `ALTER SYSTEM KILL SESSION`, the create-schema form, the three tests no mutation killed, hostile names through
  Compile on the server, the connect-string parser beyond reading (it never reaches the driver: Kerno writes the
  descriptor from the fields and `connect::plain` refuses brackets, `=`, quotes and spaces).

## D-163 — Oracle in the app, as a preview (K89 O4; 2026-11-30)

The plan's O4 (M13 ▸ Oracle ▸ Parts) on the driver of D-155, D-159 and D-161: a user picks Oracle in the
new-connection dialog, connects by service name or SID, browses, queries with PL/SQL, stops, explains, edits data
and structure, and looks at sessions. The client tools and the copy to another connection (O5) are not here. Every
test named below was seen failing under the mutation named, against `kerno-oracle` (Oracle AI Database Free
23.26.4), unless said otherwise.

- **Offered, as a preview.** `Engine::ALL` holds Oracle, after SQL Server; its card has the Preview tag and the
  neutral glyph (Y8, the owner's yes of 2026-11-29; `THIRD_PARTY_NOTICES.md` says why). The driver is registered in
  the app, the command line, `kerno-cli` and the tests' tables. `oracle://user@host:1521/service` URLs, JDBC thin
  URLs (`@//host:port/service`, `@host:port/service`, `@host:port:SID`) and a connect descriptor are read by one
  parser (`config::parse_oracle_connect_string`: the dialog's paste, `kerno <url>`, a second instance) into the
  dialog's fields, **never handed to the driver as they are**: Kerno connects to one address itself, through its
  relay (Stop) or an SSH tunnel, so a descriptor with several addresses, `FAILOVER`, `PROTOCOL=IPC` or a key Kerno
  does not read, both a service and a SID, and a JDBC `user/password@` are refused in words (a password in the
  string would also reach a second instance through the hand-off, `without_password`). Connections export and
  import with their engine. (`config::tests::oracle_is_offered_and_its_connect_strings_open_it`, killed by the
  descriptor parser not called.)
- **The dialog.** A Service name / SID choice above the field (the SID is the `sid` option, the field's label
  follows); **Role** none, SYSDBA or SYSOPER, a new `role` option of the driver mapped to oracledb's auth mode
  (`tests/oracle.rs::sys_connects_with_the_sysdba_role`: SYS refused with ORA-28009 without it, `ISDBA` with it;
  killed by not setting the mode). Both are refused among the free options. No **List…** of databases: Oracle's are
  listed once connected to one service. The password row says wallets and `tnsnames.ora` aliases are not read
  (the driver takes `TNS_ADMIN` and a wallet folder, but Kerno has no field for either: not done). AWS RDS IAM is
  not offered for Oracle (RDS has no IAM login for it). The TLS tab says D-155's facts: prefer is plain TCP; the
  three others are TCPS and all check the certificate and the name; a CA is added to the public authorities;
  encrypted and RSA keys are refused; Stop over TCPS needs `ALTER SYSTEM`. The CA field's placeholder still says
  "System trust store when empty" for every engine (on Oracle, the web's authorities): left. The dialog's notes
  beside a control now wrap (they ran off the dialog). (`a_sid_connection_connects_and_its_options_are_the_form_s`,
  killed by leaving the SID in the database field; `connections::form::tests::oracle_has_a_service_or_a_sid_and_a_role`,
  killed by `apply_url` keeping `sid` among the options.)
- **Read-only, honestly** (D-155, D-159). Where Read-only is ticked or the environment asks for care, the dialog
  says in one sentence what a read-only Oracle connection is (Kerno's refusal plus, on 23ai, the read-only session;
  a function of the database can still write, sequences still move, the network can still be reached; nothing
  before 23ai) and that the guarantee is a read-only user (`an_oracle_connection_is_made_tested_and_opened`, killed
  by the sentence not drawn). At connect the user's rights are read as SQL Server's login's (D-160). Found and
  fixed: Oracle's `write_rights_sql` answered NULL for a 23ai read-only user and for a user with nothing to write,
  which the app reads as "could not check" (D-160's careful side), so both were warned about; it now answers
  `none`. Its rights were worded "holds the privilege", "owns tables", which the app's prefixes did not take: now
  "has the privilege …", "has tables of its own" (`catalog::the_rights_check_answers_none_only_when_nothing_writes`;
  `a_careful_connection_says_when_its_user_can_write`, killed by the `'none'` removed). The warning's words follow
  the server: on 23ai they say the session stops less than it sounds, before 23ai and on SQL Server that there is
  none (SQL Server's text unchanged byte for byte: `the_rights_warning_says_what_the_server_has`); Oracle says
  "user", SQL Server "login", in the status bar too. **Decided** (against the task's wording, for the owner to
  overrule): a user's rights are its own whatever `CURRENT_SCHEMA` (`SESSION_PRIVS`, grants and 23ai schema
  privileges are read whole), so they are read per container, as SQL Server's per database, and not again after
  `ALTER SESSION SET CURRENT_SCHEMA`. **Not done**: a container switched by `ALTER SESSION SET CONTAINER` (a
  common user in a root) is not followed (the driver fixes the container at connect): the tab and the check stay
  on the connection's.
- **A tab's schema** (found, a D-160 kind of bug): the query tab (twice), its export and a connection's default
  schema each wrote PostgreSQL's `SET search_path TO x, public` whenever the dialect had a session schema, and
  sent it to Oracle (ORA-00922). `Dialect::working_schema_sql` (PostgreSQL's text by default, byte for byte:
  `the_working_schema_is_postgresql_s_search_path_by_default`; Oracle's `CURRENT_SCHEMA`) is now the one place
  (`the_query_tab_speaks_pl_sql`, killed by Oracle's override removed). A schema moved by `ALTER SESSION SET
  CURRENT_SCHEMA` is said "(CURRENT_SCHEMA)".
- **Stop.** The tab says **Stopping…** while a Stop was asked and the statement runs, shows the driver's refusal
  (Oracle over TCPS without `ALTER SYSTEM`: it was dropped by a detached task), and after 3 s or on that refusal
  offers **Disconnect this tab**, confirmed in words that say the statement may go on until Oracle reads the Stop
  and the open transaction is rolled back. It closes the session at once (`QueryTab::disconnect_tab`, without the
  `ROLLBACK` a closing tab sends, which would wait behind the statement). Every engine gets the same, after the
  same delay (`a_stop_oracle_has_not_read_offers_to_disconnect_the_tab`: in a manual transaction a block that
  sleeps 25 s; Oracle's notice shown while it runs; the tab free in under 10 s; nothing committed; killed by
  `offers_disconnect` always false).
- **Plans**: `EXPLAIN PLAN` is a write (D-161): refused on a read-only connection, asked on production; the actual
  plan of a user without `SELECT_CATALOG_ROLE` refused naming it (`explain_plan_is_the_write_it_is`; held before
  this part, so no mutation of mine).
- **The tree.** Packages (only where a schema has some) with the routines their specification declares
  (`NodeKind::PackageMember`, copy its name; the package's menu: source, DDL, drop, no call); what the catalog
  lists invalid is hinted `invalid` and its menu has **Compile**, which runs `compile_sql`'s `ALTER … COMPILE` in a
  query tab, through its checks; the driver now reads `ALL_ERRORS` after an `ALTER … COMPILE` too, the
  specification's and the body's for a package or a type (it read them after a PL/SQL `CREATE` only).
  `Dialect::drop_cascade_sql` (PostgreSQL's ` CASCADE` by default, unchanged) writes Oracle's `CASCADE
  CONSTRAINTS`, `CASCADE` and `FORCE`, and refuses the other kinds in words; `Dialect::drop_note` says a dropped
  table goes to the recycle bin. Refusals in Oracle's words, not SQL Server's or SQLite's: rename (D-161's two
  sentences), Create database ("a pluggable database is created by the database's administrator"), the compares
  ("comparing Oracle schemas…"). (`the_tree_shows_packages_marks_what_does_not_compile_and_speaks_oracle`, killed
  by the mark not set; `dialect::tests::drops_take_along_in_oracle_s_words`.) **Not done**: "Create schema" is
  `CREATE USER … NO AUTHENTICATION` (D-161: a schema nobody logs in as); the form for a user who logs in with a
  password masked in the preview (`create_user_sql`) is not built.
- **Data.** A table without a key is ordered, paged and edited through Oracle's `ROWID` and the values its rows
  were read with (`Dialect::keyless_identity`; the order and paging read `row_identity` or that, never the edit's
  row version, so SQL Server's `ORDER BY` is unchanged); the tab says so in the plan's words; the `ROWID` is read
  last and never shown, counted as hidden or exported (`Grid::with_locator`; the export reads without it; Copy
  was not tested).
  The cell editor's placeholder says that Oracle stores an empty text as NULL, and an empty cell is written
  `NULL`. What Kerno cannot write back is refused when the statements are written (`unwritable`, before anything
  runs). (`a_table_without_a_key_is_edited_through_its_rowid`, killed by the locator kept in the grid.)
- **Structure.** The confirmation of the form says, before the user confirms, that Oracle's DDL commits before
  and after each statement and cannot be undone; a new table starts with `ID NUMBER(19)` (not a quoted lower-case
  `"id" bigint`). (`the_structure_form_says_a_change_cannot_be_undone`, killed by the generic words.)
- **Admin** (found): Oracle folds an unquoted alias to upper case, so the tab found none of the columns it reads by
  name: this session was not marked (its Terminate not refused as one's own), Hide sleeping hid nothing, the locks'
  blocker was not found. The driver's admin views now name their columns in quoted lower case, and a session
  waiting without a transaction is `idle` (`the_admin_tab_reads_and_says_what_is_missing`, killed by the old
  aliases).
- **Hostile names** (D-160's list) go through the form's create and alter, the data tab's insert, update and
  delete, the generated SELECT and the tree's drop with cascade on the server, a sentinel untouched; a name Oracle
  cannot hold is refused before anything runs (`catalog::hostile_names_stay_names_in_kerno_s_statements`, killed
  by `quote_ident` leaving names bare).
- **Elsewhere.** Export to CSV, CSV import (into a table, and into a new one whose `CREATE TABLE` commits alone),
  test data (23ai's multi-row `VALUES` under `SAVEPOINT`), the ER diagram and the schema document are offered;
  the client tools are absent (no `ClientFamily` yet) and the copy with them, the compares refused
  (`catalog::test_data_and_csv_import_write_what_oracle_takes`, killed by a `RELEASE SAVEPOINT`;
  `the_other_surfaces_work_or_say_why`). The schema document and the AI assistant's context hold no password's
  verifier: the document's DDL is the driver's `ddl` (D-161's `without_verifiers`), the assistant sends names and
  columns only (read in the code, not run). The command line and `kerno mcp` list, describe and read on 23ai in
  the read-only session; `NEXTVAL`, `EXPLAIN PLAN`, `UTL_INADDR` and `HTTPURITYPE` are refused by Kerno's guard
  (`tests/cli.rs::oracle_is_listed_described_and_read_and_its_leaks_refused`,
  `tests/mcp.rs::oracle_serves_its_schema_reads_and_refuses_its_leaks`: not seen failing under a mutation; the
  guard's rules are unit-tested in `cli::guard::tests::oracle_reads_only_what_is_known`). The guard's shared table
  of PostgreSQL texts now lets Oracle refuse those it does not know (`EXPLAIN SELECT`, `VALUES`), the careful side.
- **Captures** (`docs/screenshots/final/m13-oracle-*`), headless: the administration one is cut before its
  Client column, which names the computer that took it.

## D-156 — Review of K88: Kerno ends T-SQL's tokens where SQL Server does (2026-11-29)

An adversarial review of D-154 on `kerno-mssql`. SQL Server has no read-only session, so Kerno's reading of a
text is the only guard of a read-only or production connection and of the command line; the server's own count
of statements (`SHOWPLAN_XML`, D-154) stops a second statement, not a first one that writes while Kerno reads it
as a read. Every finding below was one statement to the server (its plan says so) that Kerno read otherwise.

- **What the server skips between tokens.** Scanned on the server (`SELECT 1 AS a<c>SELECT 2` for every code
  point of every plane through FreeTDS's `tsql`, each run ending with a marker it reached; NUL and the spaces
  again through the driver): two statements for every control
  character U+0000 to U+001F (NUL included, which ends no `--` comment) and for exactly twenty code points above
  ASCII, `TSQL_SPACES` (U+0085, U+00A0, U+1680, U+2000 to U+200B, U+2028, U+2029, U+202F, U+205F, U+3000). Kerno
  took the ones above ASCII for letters of a name: `SELECT 1 AS a INTO t` with a no-break space was one
  `SELECT INTO` to the server, a read to Kerno, which a read-only connection and `kerno query` without `--write`
  would have sent (the guard passed it and the server counted one statement; not executed here); `SELECT 1 DROP TABLE t` with an ideographic space was not asked before. A `--` comment ends at a line
  feed or a carriage return only (U+0085, U+2028 and the rest end none: tried).
- **Where a number ends.** SQL Server reads `0x` and hexadecimal digits, or digits, `.`, digits, then `e`, a sign
  and digits, each part possibly empty, and stops at the next character: `SELECT b = 1INTO t` is a `SELECT INTO`
  (also `1.5e+INTO`, `0x01INTO`, `0xINTO`, `1.INTO`), `SELECT 1EDELETE FROM t` two statements, `0xDELETE` the
  binary `0xDE` named `LETE`. Kerno's number ran over every letter. A currency sign starts money (`€1INTO`,
  `£`, `¥`), which Kerno read as a letter.
- **A label's colon.** `l:DELETE FROM t` is the label `l` and a `DELETE` (labels have no plan: one statement);
  Kerno read `:DELETE` as a parameter, hiding the `DELETE` from its confirmation (and, after a `SELECT`, from the
  classifier entirely; the server's count refused that one).
- **The fix, in the lexer** (`LexRules::tsql_tokens`, `MSSQL` only: the other engines' tokens are byte for byte
  what they were, a test says so): those characters are spaces; above ASCII only a letter or a digit belongs to a
  name (anything else is a token of its own, so a word Kerno knows is never glued to a sign it does not); a number
  ends as the server's does; a `:` right after a name is a label's. `kerno_ends_tokens_where_the_server_does`
  asks the server for every space, number and label shape and fails if Kerno reads one otherwise.
- **The classifier** (T-SQL only): `EXEC (…)` and `EXECUTE (…)` are statements, never functions (only
  `UPDATE(col)` of a trigger is one); `NEXT VALUE FOR` (it moves a sequence) and `OPENQUERY`, `OPENROWSET`,
  `OPENDATASOURCE` (another server runs their text) are writes, at any depth: there is no read-only session to
  stop them, and the app's read-only connections ran them (the command line's guard already refused them).
- **The command line with `--write`**: `INSERT … EXEC (…)` is one statement to the server whose text or
  procedure runs, outside what `--max-changes` counts; a write now refuses every word of `NOT_IN_A_TSQL_READ`
  (`EXEC`, `WAITFOR`, `BACKUP`, `DBCC`, `KILL` …) after its first, as it refused `DROP` or `CALL`.
- **Held, tried on the server**: nested `/* /* */ */` (both nest), quotes, brackets and `--` inside a block
  comment and `/*` inside a line comment (both ignore them), `[a]]b]`, `N'…'`, `''`, a `\` line continuation in a
  string or a binary literal (Kerno sees more, never less), quote and semicolon look-alikes (U+2018, U+FF07,
  U+201C, U+037E, U+FF1B: syntax errors to the server), `"…"` under `QUOTED_IDENTIFIER` on and off (both readings
  give a quoted token the same extent, so only its kind differs; `SET QUOTED_IDENTIFIER OFF` has no plan and is
  counted as nothing, the setting staying for the session), a `CREATE VIEW` or `FUNCTION` followed by anything
  (the server refuses the batch). `CREATE SCHEMA s CREATE TABLE … GRANT …` gives no plan at all and no error:
  `one_statement` answers "not one", refused on the careful side; nothing of it ran (checked in the catalog).
- **The driver: what the server ran after an error.** SQL Server goes on with a batch after most errors (`SELECT
  1/0` then `UPDATE t …` updates), and tiberius-ng gives the batch's first error after the whole response. The
  session stopped at that error with the last result set unfinished: its rows were dropped (a pane of columns and
  no row where the server sent one). The open result set is now completed before the error is returned, so what
  ran after the error shows, then the error.
- **The state under the user's `SET NOEXEC ON`** (or `PARSEONLY`, `FMTONLY`, `SHOWPLAN_*`, on a connection that
  is not careful): the session's own `SELECT ROWCOUNT_BIG(), @@TRANCOUNT, …` then returns no row (or a plan), and
  the session took that for "no transaction, no database": an open transaction was said to be closed. Such an
  answer now keeps the last state known.
- **Values said exactly or marked.** tiberius-ng gives `money` as `raw as f64 / 1e4`: past 2³⁹ (about 5.5·10¹¹)
  two stored values may give one float, and `922337203685477.5807` read `922337203685477.6250`. A money is now its
  four decimals when exactly one stored value gives that float (searched around it), and `≈` with the float
  otherwise. A binary value inside a `sql_variant` (a column of kind Other) was pushed as bytes and shown as text
  (`0x0102` read as two control characters): it is `0x0102`. Not changed: a `money` inside a `sql_variant` comes
  as a float too (`12.5`, not `12.5000`; past 2³⁹ not marked: the variant does not say it was money).
- **An error inside a called procedure** carries the procedure's line: Kerno pointed at that line of the user's
  text. Such an error now has no position (its detail names the procedure and its line). A line inside dynamic SQL
  (`EXEC('…')`, `sp_executesql`) cannot be told from the batch's and is still mapped onto the text.
- **Held, tried on the server**: a cancelled `WAITFOR` ends in about 0.1 s and the next statement runs (the
  reconnection of D-154), twice in a row, idle, racing 30 natural ends; in an open transaction the old connection
  is gone, its update rolled back (seen from a second session), as the notice says; a read blocked on another
  session's lock is cancelled at once; a consumer dropped after 64 rows of the million leaves the session usable at
  once; `kerno query` stopping a read past `--max-rows` takes 0.1 s. Transactions: `XACT_ABORT` off keeps the
  transaction after a failed insert, on rolls it back, a doomed transaction is rolled back by the server at the
  batch's end (3998), nested `BEGIN TRAN` and a procedure that opens or commits one (266) are followed through
  `@@TRANCOUNT`, `IMPLICIT_TRANSACTIONS` opens one on a read. TLS: a CA that did not sign the certificate and a host
  name the certificate does not hold are refused (tiberius always checks the name); `disable` is plain on the wire
  (`encrypt_option` FALSE). The password is in no error text and in no `Debug` of the parameters (tiberius hides
  it in its own). Every value of the type matrix (`decimal(38,x)`, floats at their limits, `datetime2(7)`,
  `datetimeoffset` at ±14:00, dates of year 1, `time(7)`, `sql_variant` of eleven base types, `hierarchyid` and
  `geography` as bytes, `xml`, `rowversion`, supplementary characters, `varchar` in Cyrillic, Japanese, Greek,
  Chinese and Hebrew collations, 8 MB `nvarchar(max)` and 16 MB `varbinary(max)`) reads as the server holds it.
- **A cancel during the server's check.** On a careful connection the tab asks the server to read a text before it
  sends it (`one_statement`); a cancel then (Cmd+.) only calls `Session::cancel`, which the session dropped since
  nothing "ran": the text was sent afterwards and ran whole, and the tab, which knew it had asked, called it
  cancelled. The check now ends with `Cancelled` when a cancel was asked during it, which the tab shows without
  sending anything (`a_cancel_while_the_server_reads_the_text_stops_it`, a 150,000-value `IN` list that takes the
  server about a second to compile). Left: a cancel in the instant between `exec::run` and the statement's start
  is still dropped (a 4 s `WAITFOR` cancelled at once ran its 4 s); only SQL Server's driver was tried for this.
- **Not fixed, a product decision.** What no reading of the text sees: a scalar function
  may run an extended stored procedure, a CLR function anything, so `SELECT dbo.f()` may write; the other engines'
  read-only session stops that, SQL Server has none. Options for the owner: say in the dialog that a read-only SQL
  Server connection is only as read-only as its login, and advise a login with `db_datareader` only; check the
  login's rights at connect (`IS_SRVROLEMEMBER`, `HAS_PERMS_BY_NAME`) and warn when it can write; run a careful
  read inside `BEGIN TRAN … ROLLBACK` (undoes table writes, not an extended procedure's).

## D-157 — SQL Server, parts S2 and S3: the catalog, the dialect, DDL, plans and edits (K88; 2026-11-29)

The plan's S2 and S3 rows (M13 ▸ SQL Server ▸ Parts), on D-154's driver; proved through the `Session` and
`Dialect` traits against `kerno-mssql` (SQL Server 2022 CU28). The engine stays not offered (D-154); S4 wires it.

- **Which database.** Every catalog query names its views with the session's database, `[db].sys.…`, never
  the current one implicitly, and uses joins rather than the functions that answer for the current database only
  (`OBJECT_ID` with two parts, `SCHEMA_NAME`, `TYPE_NAME`, `OBJECT_DEFINITION`). A session reads the database it
  says it is in, after a `USE` and after a reconnect (tested). Another database is read by **a session opened on
  it**, as for PostgreSQL: `has_schemas` is true, so the navigator already opens one session per database
  (`session_key`). Three-part names from one session were not chosen: `Session::objects` takes a schema only, the
  login needs a user in the other database either way, and a session per database is what the app does today.
- **The catalog** (written from Microsoft's documentation of the views, checked against DBeaver Community's
  `ext.mssql`: `SQLServerSchema`, `SQLServerTableBase`, `SQLServerUtils`): one round trip per call, several
  result sets in one batch. System databases are ids 1 to 4; system schemas `sys`, `INFORMATION_SCHEMA`, `guest`
  and the fixed roles' (ids from 16384), `dbo` is not one; `is_ms_shipped` objects are left out. Row counts from
  `sys.partitions` (heap or clustered index), sizes from `sys.allocation_units` joined on the partition for LOB
  data and the B-tree otherwise. An indexed view stays a view (nothing to refresh). An identity is
  `IdentityAlways` (T-SQL writes it only under `IDENTITY_INSERT`): the grid refuses it and a copied row leaves it
  out. Defaults are the server's text (`((1))`); types as T-SQL writes them (`nvarchar(200)`, `[shop].[email]`),
  `timestamp` as `rowversion`. Constraint definitions are T-SQL clauses (`PRIMARY KEY CLUSTERED ([id])`, `CHECK
  (…)`), so that `add_constraint_sql` and the DDL take them as they are. `dependents`: other tables' keys and
  objects bound to the schema (`is_schema_bound_reference`: an indexed view, a default drawing from a sequence)
  block; other modules naming it and the synonyms pointing at it break; a type's columns and parameters block its
  drop; a table's own checks, defaults and triggers go with its drop, its triggers break with its rename. T-SQL has
  no `CASCADE`, so nothing is ever dropped along; `TRUNCATE … CASCADE` is refused as unsupported.
- **Core changes.** `SchemaObjects.synonyms` (`SynonymInfo`: name and target as the server keeps it): one line in
  the PostgreSQL and MySQL drivers, the navigator ignores it until S4. `ColumnGeneration::RowVersion` (the server
  sets it at every write; never written: the grid, the generated `INSERT`, the data compare and the schema
  document treat it as computed) and `TableStructure::edit_key()`: the row's identity, then its row version.
  `Dialect::savepoint_sql`, `rollback_to_savepoint_sql`, `release_savepoint_sql` (defaults the standard's text,
  T-SQL's `SAVE TRANSACTION` and no release): `apply_edits_in_transaction` uses them. `Dialect::unwritable` (a
  value refused in words before a pending edit is written) and `Dialect::select_column` (how the table view reads
  a column; `SELECT *` as before when no column needs it).
- **Literals that no session setting changes.** A bit is `1` or `0`; a date or time is `CONVERT(<the column's
  own type>, N'…', 121)`: style 121 is read the same under `SET LANGUAGE british` and `SET DATEFORMAT ydm`, where
  a plain string fails (tested on the server, and by an apply under those settings). The column's own type, not
  `datetime2`: a `datetime` key compared with a wider type misses (SQL Server 2016 compares `datetime` at 1/300 s).
- **Money** (after D-156, which shows a money value past what a float holds as `≈…`): the table view reads
  `money` and `smallmoney` as `CONVERT(decimal(19, 4), …)`, which the driver reads exactly, so the largest and the
  smallest money values are keys an edit matches (tested); a `≈` cell of a numeric column is refused in words by
  pending edits before anything runs, and `literal` (which cannot fail) writes it as a statement the server
  refuses with those words, never as a value.
- **Pending edits.** Keys of every kind (`uniqueidentifier`, composite, `binary(16)`, identity, money) apply in
  one transaction and roll back when one statement fails; a row changed since it was read (its row version moved)
  is changed by no update or delete and the apply says so; a table with triggers counts the edit's rows, not the
  trigger's (`ROWCOUNT_BIG()` after the batch). **Not built: reading the new row back.** Nothing in the core or the
  app reads back an applied row; `OUTPUT inserted.*` is refused on a table with a trigger for that action (334)
  and the right form is `DECLARE @k TABLE (…); INSERT … OUTPUT inserted.<key> INTO @k …; SELECT t.* FROM t JOIN
  @k …`, which also shows what the trigger wrote (tried with `sqlcmd`). S4 adds it if the grid needs it.
- **DDL.** Views, routines and triggers are their source as the server keeps it (`sys.sql_modules`; SQL Server
  stores `CREATE OR ALTER` as `CREATE` and spaces), an indexed view with its indexes after a `GO`. A table is
  scripted from the catalog: columns (identity with its seed, computed stored or not, collation, defaults with
  their constraints' names), keys, checks, foreign keys, indexes with `INCLUDE` and filters, comments, then its
  triggers after `GO` (a trigger starts its batch) and a disabled one disabled. Not scripted: partitioning,
  compression, filegroups, `WITH NOCHECK`, sparse, masked and temporal columns. Every fixture table's script, run
  on an empty database with the editor's splitter, reads back as the same `table_structure`.
- **Changes to tables.** `ALTER COLUMN` restates type and NULL together; a default is dropped by the name the
  server gave it, looked up when the statement runs (`DECLARE @drop … EXEC (@drop)`, nothing when there is
  none), and dropped and added again around a type change, which it blocks (5074); comments are `MS_Description`
  added, updated or dropped in one statement whether it exists or not; renames are `sp_rename` with the new name as
  a string (brackets would become part of it). Refused in words: identity turned on or off, a column moved,
  `RESTRICT` (T-SQL's `NO ACTION` does the same), renaming a view, routine or trigger (`sp_rename` leaves the old
  name in its source), renaming a schema. A type change under an index is the server's refusal (5074).
- **Plans.** `explain` writes `SET SHOWPLAN_XML ON;` or `SET STATISTICS XML ON;` before the statement; the
  session runs that setting, the statement and the setting's `OFF` as three batches (`SHOWPLAN_XML` must be alone,
  1067: the plan said "in the same batch", wrong), the `OFF` also after a failure; a cancel replaces the
  connection (D-154), which clears it, and when the attention is acknowledged the `OFF` follows on the same one.
  `parse_plan` reads the XML with `quick-xml` (already in the lock through `xcb`, now a direct dependency of the
  driver): statements and their `RelOp`s nested as the XML nests them, the estimated subtree cost, rows, the
  object, filter, seek and join conditions; from `STATISTICS XML` the rows summed over threads, executions, and the
  slowest thread's `ActualElapsedms` (a batch-mode operator's own time plus its inputs'). The text of a plan opens
  no door: the classifier reads it as the statement it wraps (a write is a write, and `STATISTICS XML` runs it),
  and the server's check refuses it on a careful connection, as the same text typed by the user (tested).
- **Admin.** The views are reads to the classifier (tested), as the grid runs them. Sessions with their requests (`sys.dm_exec_sessions`, `sys.dm_exec_requests`, as DBeaver's
  `SQLServerSessionManager`), logins and server roles, database permissions, database and table sizes,
  `sys.configurations`, locks from the waiting requests and their ungranted lock. `KILL <n>` with `n` read as a
  number; cancelling another session's statement is refused in words (T-SQL has no such command).
- **Paging a table without any key.** With no key and no sort the table view pages under `ORDER BY (SELECT
  NULL)`: the server's order, which nothing keeps from one page to the next, so a row may show twice or not at
  all across pages (as a `LIMIT` without an order elsewhere); a sort orders the pages, still without a tie-break
  (tested on `shop.audit_log`).
- **The rest of `Dialect`.** Properties pages for a table or view, a database and a schema (from `sys.objects`,
  `sys.databases`, `sys.schemas`; tested). Answered as before, with the reason: `origin_sql` (tiberius-ng gives no
  base table per result column, so a query's result is never editable on SQL Server: S4 says so, or reads it with
  `SET FMTONLY`/browse mode when tiberius-ng passes it on); `maintenance_sql` (S5's tools); `isolation_levels` (the
  standard four: `SNAPSHOT` has no `IsolationLevel`, and the session's level read as `SNAPSHOT` parses to none);
  extensions and enums (SQL Server has neither); `import_foreign_schema_unavailable` (no foreign data wrappers on
  this engine: the app's menu is the PostgreSQL family's). `CREATE DATABASE` with a collation, a database renamed
  (`ALTER DATABASE … MODIFY NAME`) and dropped were run on the server.
- **The test server.** `01_setup.sql` grants the `kerno` login `CREATE ANY DATABASE`, bounded by a server trigger
  that refuses, for that login, creating or dropping a database whose name does not start with `kerno_test_` (so it
  can neither make another nor drop `kerno`), and `ALTER ANY CONNECTION` for `KILL`. Run twice as `sa` from the
  worktree, nothing changed. With `CREATE ANY DATABASE` the login also sees `sys.master_files` (database sizes).
- **Releases.** Nothing here is newer than SQL Server 2012 (`sys.sequences`, `OFFSET … FETCH`) but `CREATE OR
  ALTER` (2016 SP1, the edited sources) and `ActualElapsedms` (2016 SP1; without it a plan has no times);
  `STRING_AGG` (2017) is not used. Only 2022 was run.
- **Not closed: a cancel before the statement starts.** A cancel that arrives before `execute` reaches its start
  is lost (the review's finding of D-156). Recording it for the next statement would cancel a later one when it
  came late; PostgreSQL's cancel request has the same window and the suites wait for the statement on the server
  before cancelling (`docs/plans/README.md`). Left for S4 to decide with the tab's own state.

## D-155 — Oracle, part O1: the core's new engine and the driver's core (K89; 2026-11-30)

The owner's yes of 2026-11-29 covers `oracledb` and starting `gvenzl/oracle-free` here and in CI (M13's Y1, Y4).
This is the plan's O1; the catalog (O2), the dialect's DDL and plans (O3), the app's screens (O4) and the tools
(O5) are later parts: their methods say `Unsupported`, each marked `O2:` or `O3:`. Every fact below marked
"verified" was asked of `kerno-oracle` (Oracle AI Database Free 23.26.4) by a test of `crates/kerno-oracle` or by
the scans of this part (kept in the report, not in the repository).

- **Not offered yet.** `Engine::Oracle` (serde `oracle`, "Oracle", 1521, no default user, scheme `oracle://`) is
  left out of `Engine::ALL` (no card in the picker), so a URL naming it (`kerno <url>`, the dialog's paste, `kerno
  query <url>`), the form, the export and the import refuse it ("Oracle connections are not available in Kerno
  yet"), and `cli::run::Kerno::connect`, which the command line and `kerno mcp` both open their sessions with, now
  says so for a saved connection of an engine not offered before it looks for a driver (it said "This build has
  no driver"). The driver is registered nowhere in the app (O4). Two tests used `oracle` as an engine Kerno does
  not know: they say `db2` now.
- **Oracle's tokens, as the server ends them** (`LexRules::ORACLE`, three new fields, all `false` elsewhere: a
  test reads the other engines' tokens as before). Scanned with `DBMS_SQL.PARSE` (which parses a query and runs
  nothing) for every code point of every plane: Oracle skips NUL, tab to carriage return, space and U+3000, no
  other (`ORACLE_SPACES`); a `--` comment ends at a line feed only, not at a carriage return, U+2028 or U+0085
  (`ORACLE_LINE_ENDS`; the plan's `return_ends_comments` guess was wrong); block comments do not nest. Twenty
  statements per code point (the Basic Multilingual Plane, then planes 1 to 16 in a second run: none of theirs is a
  sign, only digits of other scripts that names may hold) found the characters Oracle's SQL reads as ASCII signs: the
  fullwidth `（ ） ， ； ＋ ＝
  ＜ ＞ ！ ＆ ＊ － ． ／ ： ＠ ［ ］ ＾ ｛ ｜ ｝` (`ORACLE_PUNCTUATION`: `UPDATE t SET a = （SELECT … WHERE …）`
  is an `UPDATE` of every row, and `；` ends a statement); `／*` and `－-` open comments where `/＊`, `－－` and
  `＊/` do nothing; `’` (U+2019) opens a string only `'` closes and `”` (U+201D) a name only `"` closes (`’x’'` is
  the string `x’`); `＇` and `＂` quote nothing. Kerno reads each so (a desync there let a quote inside what
  Oracle takes for a comment hide the rest of a statement from Kerno). Names take `$` and `#` after their first
  character; a character above ASCII that is no space and no sign is a name's to Kerno, a superset of Oracle's
  (Oracle refuses the rest as invalid: never a keyword Kerno sees where Oracle sees a name). A number is digits,
  `.` and digits, an exponent only when digits follow `e` and its sign, then one `d` or `f` (`1FROM` is `1F`
  then `ROM`, `1e` is `1` then `e`, `1dd` is `1d` then `d`; told by the column names the server describes).
  Strings: `'…'` with `''`, no backslash; `n'…'` and `u'…'` (23ai takes `u'…'`); `q'…'`, `nq'…'`, `uq'…'` in any
  case with any delimiter but a space, a tab or a line feed (a carriage return, a NUL and U+3000 are taken),
  `[] {} <> ()` in pairs, fullwidth brackets closing themselves, the first `<close>'` ending it. `@` after a name
  names a database link, spaces around it too. `kerno_ends_tokens_where_the_server_does` asks the server for
  all of this (both scans in about 85 s).
- **Not asked and why**: PL/SQL's own compiler, which is not the SQL parser (`；` ends nothing in a block,
  verified): blocks are always writes, and their destructive reading is best effort.
- **The splitter** (`plsql_blocks`, which covers the plan's `slash_terminator`): SQL*Plus's rule. A PL/SQL unit —
  `DECLARE`, `BEGIN`, a `<<label>>`, a `CREATE [OR REPLACE] [EDITIONABLE | NONEDITIONABLE]` of a procedure,
  function, package (body), trigger, type (body), library or Java source, and a query `WITH FUNCTION` or `WITH
  PROCEDURE` — runs to a line holding only `/`, its last `;` kept (`END;` without it is PLS-00103, verified);
  a plain statement ends at `;` or at a `/` line (the server refuses the `/`, ORA-03048, verified); a `/` line is
  never sent and never runs a statement twice. A unit with no `/` line holds the rest of the text, as SQL*Plus
  waits for one: the server then refuses it whole (or, for a `CREATE OR REPLACE`, stores it with compilation
  errors, which Kerno then shows). DBeaver ends blocks by `BEGIN … END` depth; Kerno does not guess where a
  package spec without `BEGIN` ends. A line `/` inside a block is a division SQL*Plus would cut too.
- **The classifier on Oracle** (`classify::oracle`): an anonymous block writes, and destroys when it holds `DROP`,
  `TRUNCATE`, an `UPDATE` or `DELETE` without a `WHERE` before its `;`, or dynamic SQL (`EXECUTE IMMEDIATE`,
  `DBMS_SQL`), whose text cannot be read; `SELECT … FOR UPDATE` and `LOCK TABLE` write (locks, a transaction);
  `EXPLAIN PLAN` writes (`PLAN_TABLE`); `ALTER SESSION` writes nothing and is no DDL but counts in
  `leaves_read_only` whatever it sets (`READ_ONLY`, `CONTAINER`, `CURRENT_SCHEMA`), as a block does; `SET
  TRANSACTION` begins a transaction; `PURGE` and `FLASHBACK` destroy; `CALL` is a call; `EXEC` and `EXECUTE` are
  SQL*Plus's words, which the server refuses (ORA-00900, verified): **Kerno runs no SQL*Plus command**, and counts
  them as calls. A query writes when it defines PL/SQL (`WITH FUNCTION`), names a database link (another server
  runs it, read-only or not, as D-156 decided for `OPENQUERY`), moves a sequence (`s.NEXTVAL`, a pseudo-column, no
  call) or calls a package of Oracle's that acts: every `DBMS_*` and `UTL_*` but `DBMS_LOB`, `DBMS_RANDOM`,
  `DBMS_XPLAN` and `DBMS_METADATA`, and of those the writing functions (`DBMS_LOB.WRITE`…) still count.
  Names are read quoted as bare (review of K89): Oracle resolves `"SYS"."DBMS_XMLGEN"`, `sys."DBMS_XMLGEN"`,
  `”DBMS_XMLGEN"` and `seq."NEXTVAL"` as the bare names (each asked of the server's parser), so their inner text
  counts the same; a quoted name is case-sensitive (`"dbms_xmlgen"` is ORA-00904 unless an object has that
  name) but is counted in upper case all the same, the careful side; and a quoted name called as a function
  (`"F"(1)`, `"UPPER"('a')` too) writes, since Kerno cannot tell it from a package that acts. Links are any name
  then `@` (`f@link(…)`, `seq.NEXTVAL@link`, `"T"@"L"`: ORA-02019 or ORA-04054, the server reads a link). Inside
  `TABLE(…)`, `XMLTABLE`, `JSON_TABLE` the same tokens are read at any depth. A bare function or synonym Kerno does
  not know is the user's, as on the other engines; Kerno cannot list them by their look anyway (Oracle calls a
  function without arguments with no parentheses: `SELECT f FROM dual` may be a column or a call).
  Optimizer hints (`/*+ … */`) are comments to Kerno: none writes. A function of the database's own with an
  autonomous transaction cannot be seen: the read-only session stops its row writes and DDL (verified,
  ORA-28193), unless it turns read-only off itself (the limit, under Read-only below); it does not stop a sequence
  (a function that moves one moves it in a read-only session too, nor `EXPLAIN PLAN`: review of K89, D-159). The command line's
  guard refuses the same words in a read, those packages, `NEXTVAL` and links with `--write` too, and a counted
  `CREATE TABLE … AS SELECT`, which Oracle commits at once as MySQL does (`CommitsAtOnce`).
- **`Session::one_statement`**: Oracle runs one SQL statement per call (a second is ORA-03048 or ORA-03405 with or
  without `;`, verified; 23ai takes a trailing `;`). A query or a DML statement goes to the server's parse
  (`ensure_fully_parsed`, `exclude_from_cache`, a parse round trip): verified to run nothing (row counts and
  sums unchanged after `INSERT`, `UPDATE`, `DELETE`, `MERGE`; no transaction opened). A block, a routine's
  `CREATE` and a `CALL` are refused in words, never `Unsupported` (the app sends an `Unsupported` text that is
  plainly one statement, and a block is one to the splitter). Anything else (DDL, `ALTER SESSION`, `COMMIT`,
  `LOCK`…) is `Unsupported`: the driver says DDL runs as it is parsed, and Oracle's grammar takes one statement
  anyway. The driver's own reading of the first word must agree with Kerno's, or nothing is sent.
- **Read-only.** On 23ai the session runs `ALTER SESSION SET READ_ONLY = TRUE` at connect (`read_only_session_sql`
  by the server's release; before 23ai none, so `no_read_only_session` says so as for an old MySQL and `kerno mcp`
  serves the schema only there — only a unit test on the release number covers that path: no older server runs
  here). K86's check after each statement: a session cannot read its own `READ_ONLY` without privilege
  (`V$PARAMETER` needs `SELECT_CATALOG_ROLE`, `SYS_CONTEXT` has no such attribute, `GET_PARAMETER_VALUE` is
  refused, verified as a user with `CREATE SESSION` only), so it asks the server by doing: a local function with
  `PRAGMA AUTONOMOUS_TRANSACTION` runs `SAVEPOINT` then `ROLLBACK` (a `SAVEPOINT` in the session's own transaction
  opens one, verified); ORA-28193 means still read-only. A function called from a query that runs `ALTER SESSION
  SET READ_ONLY = FALSE` is caught so. The check comes first, before Kerno's auto-commit (review of K89: it came
  after, and a block that turned it off and wrote had its row committed): what the statement wrote is rolled
  back, the session made read-only again and the statement failed in words (`left_read_only`); if that cannot be
  done, the connection is dropped, which rolls back too. Kerno never commits on a read-only session (the server
  refuses `COMMIT` there anyway, ORA-28193). Tested: such a block leaves no row, seen from the session and from
  another; the check also runs after a statement that failed (`ALTER SESSION` outlives the error, tested).
  **The limit** (verified, tested, and said to the coordinator): a function of the database's with
  `PRAGMA AUTONOMOUS_TRANSACTION` that runs `ALTER SESSION SET READ_ONLY = FALSE`, writes, commits and sets it
  back to `TRUE` before it returns, called from a plain `SELECT`, leaves its row committed and nothing a session
  can ask sees it. A read-only session is no guarantee against code already in the database; the server's
  read-only user is (23ai `ALTER USER … READ ONLY`: the same function fails with ORA-28194, tested).
  **Decided** (coordinator, under the owner's delegation, 2026-11-30; the rule of the SQL Server preview): a
  read-only Oracle connection is Kerno's refusal plus the 23ai read-only session; a function that already exists
  in the database and that turns `READ_ONLY` off and on inside an autonomous transaction can still write, and no
  check of a session sees it; the guarantee is a read-only user (`ALTER USER … READ ONLY` on 23ai, or an account
  without write privileges). Kerno does not count unknown calls as writes (no list could be complete: a
  function without arguments is called without parentheses). Proof: `a_read_only_session_stays_read_only`
  asserts the row stays committed, and that the read-only user stops it. O4 warns at connect (`M13.md`). The
  check takes ORA-28194 as "still read-only" too (a read-only user's every statement was taken for one that
  left read-only before). Found on the way: in
  a read-only session `SET TRANSACTION READ WRITE` succeeds and opens a transaction that neither `COMMIT` nor
  `ROLLBACK` can end (both ORA-28193): a read-only session never sends `SET TRANSACTION` (it completes, nothing
  runs; nothing can be written to need it), and the classifier counts `READ WRITE` as leaving read-only.
- **The driver** (`crates/kerno-oracle`: `connect`, `relay`, `session`, `types`, a minimal `dialect`). One thread
  owns the connection (D-102's pattern); the sink's rows are written there and the thread waits in `end_row`, a
  cancel waking it. Kerno writes the descriptor itself: a service name (the database field) or a SID (option
  `sid`), `RETRY_DELAY=0` (no second added to a failed connect, verified), the timeouts (option
  `connect_timeout`); a host, service or SID holding `( ) = '` `"`, `\`, a space or a control character is
  refused, never written into it. Streaming: the first fetch 64 rows, then 500 (bounded), `fetch_lobs()`, a LOB
  read in 1 MiB pages and cut at 16 MiB (`CELL_LIMIT`, at a character's end), said in a notice. Values by
  `db_type()` (the plan's table, verified on `SAMPLE_TYPES`): `NUMBER` exact, `BINARY_FLOAT/DOUBLE` shortest with
  `Inf`, `-Inf`, `Nan` as `TO_CHAR` writes them, `DATE` with its time, timestamps to their nanoseconds, a year
  before 1 as `-4712`, intervals as Oracle writes them (`+01-02`, `+03 04:05:06.789000000`), RAW and BLOB as
  bytes, an empty LOB empty and NULL NULL, `ROWID` as text, vectors `[1.5,-2.25,3]`, objects and collections as
  their constructors (`SHOP.ADDRESS('1 Main St', 'Paris', …)`, `SHOP.TAG_LIST('vip', 'newsletter')`). **A
  `TIMESTAMP WITH TIME ZONE` comes from the driver as its instant in UTC, its zone lost**: shown with ` UTC`
  after it and a notice once per result (`TO_CHAR(col, '… TZR')` shows the zone); `WITH LOCAL TIME ZONE` is shown
  in UTC too, marked the same. **JSON: the driver gives objects as a `HashMap`** (two reads gave two key orders):
  Kerno writes the keys in alphabetical order, the same each time, rather than ask the server for its text
  (`JSON_SERIALIZE`) behind the user's statement; the user can. `''` is NULL (`empty_string_is_null`), `ROWID`
  finds a row without a key (`row_locator`): both new `Dialect` methods default to today's behaviour.
- **Server messages.** `DBMS_OUTPUT.ENABLE(NULL)` at connect; after each statement one anonymous block reads the
  lines (through a temporary CLOB: an out bind of text holds 4,000 bytes, a larger value is ORA-06502, verified),
  whether a transaction is open (`DBMS_TRANSACTION.LOCAL_TRANSACTION_ID`, which opens none), the current schema
  and the read-only check, in one round trip; past a million characters of output the next block reads the rest.
  After a PL/SQL `CREATE`, `ALL_ERRORS` for the object named (its owner, name and type read from the text): one
  notice per error with its line and column, and one that says it was created with errors (the driver's
  `last_warning` is never cleared). An error's offset, in UTF-8 bytes, becomes a character's position; offset 0
  (also the server's "no place") gives none; the first line is the message, the `ORA-06512` stack the detail, the
  code `ORA-nnnnn` (written so, `[28000]` of MySQL's is never matched by ORA-28000).
- **Connect errors in words** (`error::explain`): ORA-01017 the login refused, ORA-28000 a locked account,
  ORA-28001 an expired password, ORA-28009 SYS without SYSDBA, the listener's "not registered" for a service or a
  SID, a refused port, a host not found and a timeout as the system says them (the relay connects first, so they
  are the system's words for the server's address), TCPS on a plain port as TLS. Tested on the server: the login
  refused, the locked and the expired account, the listener's two answers, the refused port, the host not found,
  TCPS on a plain port, the password in no error and in no `Debug` of the parameters. ORA-28009 and the timeout
  are mapped from their texts only, never run here.
- **oracledb's panics.** `todo!()`s in its reading of some answers (an empty statement, batch errors, a server
  asking for native network encryption) panic, and poison its lock. The owner thread catches a panic, drops the
  connection and says it closed; an empty statement never reaches the driver.
- **Transactions.** Oracle is always in a transaction of its making. Kerno's auto-commit is the session's `COMMIT`
  after a statement that left one open; the dialect's `begin_sql` is `SET TRANSACTION READ WRITE` (Oracle has no
  `BEGIN`: it opens a block), after which nothing is committed until the transaction ends; the state is the
  server's after every statement, so it stays true after DDL (which commits), a failed statement (undone alone,
  the transaction kept) and a `COMMIT` inside a block (all verified). Oracle has no failed-transaction state.
- **Stop, as the plan's verdict, every way tested on the server.** With `ALTER SYSTEM` (read once from
  `SESSION_PRIVS`): `ALTER SYSTEM CANCEL SQL 'sid, serial'` from a side connection opened at the first cancel;
  it stops a sleep and a row-lock wait within the second and keeps the session. Found: **a `CANCEL SQL` that
  reaches an idle session fails its next call once**, like the marker (verified); the cancel holds a lock from its
  check of the statement to the server's answer, the statement's end waits for it, and a break that came too
  late is taken by a `SELECT 1 FROM DUAL` of Kerno's. Without the privilege, on plain TCP and through an SSH
  tunnel: **every such session goes through Kerno's relay** (the privilege is unknown before connecting), which
  forwards whole TNS packets (each one's length read, 2 bytes until the server's `ACCEPT`, 4 after; a length
  outside 8 B to 16 MiB closes it rather than misframe), and writes the interrupt marker only between two packets
  (asked mid-packet, at that packet's end; a marker still waiting when the call ends is dropped). The server takes
  a marker that lands between two packets of one large request (a 32 MiB statement: thousands of 8 KiB packets
  after the marker, verified) and the session goes on. It stops running SQL and a fetch at once (same session),
  twice, idle (nothing sent), racing the natural end 30 times (the late break taken); a statement that waits reads
  it only when the wait ends, so past `WAIT_GRACE` (3 s) the relay's sockets are closed, a new connection opened in
  the same session and a notice says what went (settings, the open transaction); the old server session ends its
  statement alone. Over TCPS (no relay: the driver checks the certificate against the address it connects to)
  without the privilege, `cancel` says in words that nothing can stop the statement but disconnecting. Fifty
  statements through the relay give what a direct connection gives. The relay goes when the driver has a
  `cancel()`.
- **TLS: one provider, and D-068's "no aws-lc in the tree" ends here.** oracledb's rustls has its default
  features, `aws_lc_rs` among them, and no feature turns it off; the owner accepted the dependency knowing it. In
  any build with the Oracle driver rustls holds both providers, and a bare `rustls::ClientConfig::builder()`
  panics unless a default is installed. Every rustls user was read: PostgreSQL passes ring itself; `mysql_async`
  and tiberius-ng take the process default, which their drivers install before they connect; `ureq` (the AI
  client and the update check) takes the default or ring; oracledb takes the default (else aws-lc explicitly);
  russh uses ring directly; no Kerno code calls a bare builder. The app, the command line and `kerno mcp` are one
  binary whose `main` installs ring first; the Oracle driver installs it before each connect.
  `testing::tls_default_is_ring` (the default's key exchanges are ring's, a bare builder works) is asserted by a
  core test and after an Oracle connect. `cargo tree` gained `oracledb` 26.0.0-beta.6 (the newest, 2026-11-12),
  `aws-lc-rs` 1.19.0, `aws-lc-sys` 0.47.0 and the build dependencies `cmake` 0.1.58 and `fs_extra` 1.3.0;
  `cargo deny check` passes. TCPS: `require`, `verify-ca`, `verify-full` are TCPS (all three check the
  certificate and the name: the driver always does), `disable` and `prefer` plain TCP (TCPS has a port of its
  own: nothing to fall back from). The driver reads one file, `<wallet>/ewallet.pem` (`transport.rs`): its
  certificates are trusted beside the web's authorities (webpki-roots) when it holds no key, and are the client's
  chain when it holds one (unencrypted PKCS #8 only, without a wallet password). So (review of K89, which found
  the CA file's folder taken as the wallet, the file itself possibly ignored, and the client files dropped): a
  CA file in PEM becomes that file, a client certificate and key in PEM that file too, each in a private folder
  (0700, its file 0600) made for the connect and removed after; both at once, a file that is not PEM, an RSA or
  an encrypted key, one of the two client files alone, and any file on `disable` or `prefer` are refused in
  words before anything connects, never dropped. The CA is added to the web's authorities, not in their place
  (the driver's choice: Kerno cannot narrow it). TCPS through an SSH tunnel is refused in words. Unit-tested on
  every level; **never run against a TCPS listener** (the image has none).
- **CI** (unverified until a push): the Linux test job starts `kerno-oracle` (`up --legacy --mssql --oracle`) and
  names it in `KERNO_REQUIRE_SERVERS`; a plain `KERNO_REQUIRE_CONTAINERS` does not require it (2 GiB, never
  started by a plain `up`), as SQL Server; macOS and Windows do not start it. `aws-lc-sys` is now compiled by every
  job: on the targets with its pregenerated bindings (Linux and macOS on x86_64 and aarch64, Windows MSVC x86_64)
  it builds with the `cc` crate, no CMake; Linux and macOS have their C compilers; Windows x86_64 needs NASM or
  the crate's prebuilt NASM objects, which rustls's `aws_lc_rs` feature turns on; the release container's GCC 9.4
  (Ubuntu 20.04) is outside the GCC memcmp bug its build script refuses (9.0 to 9.3, 10.0 to 10.1). No job is
  expected to fail; if Windows does, the smallest fix is a `choco install nasm` step before the build.

## D-154 — SQL Server, parts S0 and S1: the test server, the core's new engine, the driver's core (K88; 2026-11-29)

The owner's yes of 2026-11-29 ("oui aux trois pour SQL Server et Oracle") covers `tiberius-ng`, `ACCEPT_EULA=Y`
for `mcr.microsoft.com/mssql/server` and a neutral glyph instead of Microsoft's logo (M13's Y1, Y3, Y8). This
is the plan's S0 and S1; the catalog (S2), the dialect's DDL and plans (S3), the app's screens (S4) and the
tools (S5) are later parts.

- **The test server.** `kerno-mssql`, SQL Server 2022 16.0.4325 (CU28) pinned by digest, profile `mssql`, port
  `127.0.0.1:51433`, amd64 only: it runs here under Docker's emulation (about 1.5 GiB, ready in about 10 s,
  seeded in about 30 s, the million rows included). `ACCEPT_EULA=Y` is in `docker-compose.yml` with the comment
  saying what it accepts. The image has no seed folder: `scripts/test-env.sh up --mssql` runs
  `tests/fixtures/mssql/*.sql` with the image's `sqlcmd -I` as `sa`, every object made only when missing and
  every table filled only while empty (run twice here: the fingerprint of every object, row count and the
  orders' checksum identical). The login `kerno` / `kerno_test_pw` (`CHECK_POLICY = OFF`) owns database
  `kerno` and may see other sessions' requests (`VIEW SERVER STATE`, for the streaming test and the admin views
  to come). TLS: the image takes the test CA's certificate (`mssql.conf`, `[network] tlscert/tlskey`,
  `forceencryption = 0`): it says "successfully loaded for encryption", and `verify-full` against it passes.
  Only the `mssql` service was started here (`docker compose --profile mssql up -d mssql`): a whole `up` from a
  worktree would recreate the other containers, whose mounts name the main checkout. **The whole `up --mssql`
  of the script is therefore not run here**, its seeding loop was (the same command, by hand).
- **Required where named.** `KERNO_REQUIRE_CONTAINERS` (a local `scripts/check.sh`) does not require
  `kerno-mssql`: on Apple Silicon it is emulated, and `check.sh` does not start it. `KERNO_REQUIRE_SERVERS=
  kerno-mssql` does: the Linux CI job starts it (`up --legacy --mssql`) and names it. The macOS and Windows
  jobs do not start it; its tests skip with their `SKIPPED` line there. Not run yet: nothing was pushed.
- **Not offered yet.** `Engine::SqlServer` (serde `sqlserver`, "SQL Server", 1433, `sa`, schemes `sqlserver://`
  and `mssql://`) is left out of `Engine::ALL`, which is what the engine picker lists, and `Engine::is_offered`
  says so: a connection URL naming it is refused ("not available in Kerno yet"), and so is a connection of it in
  `ConnectionConfig::validate`, which the form, the export and the import run. Tests build it directly. The
  driver is not registered in the app (S4 does it with the screens).
- **Every comparison with an engine read** (`grep -rnE "[!=]= *Engine::|matches!\([^)]*Engine::"`, outside the
  UI tests). Became `Dialect` methods with today's behaviour by default: `browse.rs` 367 (a derived table with
  two columns of one name: `derived_table_takes_duplicate_names`, PostgreSQL's dialect true) and 386 (its own
  `ORDER BY` kept: `derived_table_keeps_order`, PostgreSQL's true). Became exhaustive `match`es with a SQL Server
  arm: the guard's `NEXT VALUE FOR` (SQL Server's moves a sequence too: refused) and its key-clause exemption
  after `ON`. Refused for SQL Server first: `transfer::map_type` (its `(Postgres, _)` arm gave a SQL Server
  target MySQL's mapping; every copy to, from or between SQL Server is refused until S5). Unchanged, and why:
  `compare.rs` 46/48 (SQL Server has no family: refused, as SQLite), `test_data.rs` 563/605/706/856/931 and
  `mysql_folder.rs` (MySQL's and SQLite's own types; S4 reviews test data), `tools.rs` and `backup_dialog.rs`
  (behind `ClientFamily::of`, `None` for SQL Server: every tool refuses first, with its own words),
  `dbeaver.rs` 545 (DBeaver's SQL Server connections are not imported: "not an engine Kerno has"),
  `config.rs` 941 (a quoted name in a bootstrap value, PostgreSQL only: SQL Server's is refused),
  `local_path.rs` 169 (SQLite's file), `cli/run.rs` 764 (MySQL's commit of `CREATE TABLE … SELECT`), the guard's
  `PRAGMA`, `/*!` and `U&"…"` (other engines' syntax), the MySQL driver's six and the app's (S4's screens:
  database dialog, backup, transfer, tasks, the connection dialog's PostgreSQL fields, the FDW dialog).
- **TLS: ring for the whole process.** `kerno_core::install_tls_provider` installs ring as rustls's process
  default; the app calls it first thing in `main`, the MySQL driver and the SQL Server driver before they
  connect (the tests and the command line need nothing else). `tiberius-ng`'s `rustls-no-provider` then uses
  it. `cargo tree` has no `aws-lc-*`, `native-tls` or `openssl` (only `openssl-probe`, already there through
  `rustls-native-certs`); 5 packages new to the lock, as M13 counted.
- **`Dialect::paged`**: the five callers of `limit_offset` (browse's page and distinct values, the AI sample, the
  generated `SELECT`, test data's parent keys) give it the text ending with its separator; the default appends
  `limit_offset`, so their SQL is byte for byte what it was (the existing browse and generate tests assert it,
  and fail when the default adds a space). SQL Server's adds `ORDER BY (SELECT NULL)` when there is no order,
  then `OFFSET … ROWS FETCH NEXT … ROWS ONLY`.
- **T-SQL's lexing.** `LexRules::MSSQL`: `[name]`, `N'…'`, `"…"` a name (`QUOTED_IDENTIFIER ON`) with the
  other reading a string, nested block comments, a `--` comment that a carriage return ends (SQL Server 2022
  reads `SELECT 1 -- c\r, 2` as two columns), no backslash escapes. `go_batches`: a line of `GO` (a count and a
  `--` comment allowed) ends a batch, as DBeaver's `TransactSQLBatchDelimiterRule`; the count is read and not
  acted on (Kerno runs a batch once, as DBeaver does). `;` stays inside `BEGIN … END` (not `BEGIN TRAN`),
  `BEGIN TRY/CATCH`, `CASE … END`, and in a routine, trigger or view definition, which runs to its `GO`.
- **A batch needs no `;` between its statements** (`SELECT 1 DELETE FROM t` is two). The classifier, under
  T-SQL's rules, reads every statement of the text: a write word outside brackets after its start makes it a
  write; `DROP`, `TRUNCATE`, a `MERGE`'s `THEN DELETE`, an `UPDATE` or `DELETE` without a `WHERE` before the next
  statement destroys; a key's `ON DELETE CASCADE` is a clause but `SET NOCOUNT ON DELETE FROM t` is not (found
  by the test table, fixed in the guard too). `BEGIN` alone is a block, `EXEC` a call, `SAVE TRAN` a savepoint,
  `PRINT` a read. The command line's guard refuses in a T-SQL read `EXEC`, `WAITFOR`, `BACKUP`, `DBCC`, `KILL`
  and the other statement words, the locking hints (`UPDLOCK`, `HOLDLOCK`, …), `OPENQUERY`, `OPENROWSET`,
  `OPENDATASOURCE` and `NEXT VALUE FOR`.
- **`one_statement`: the server reads the text without running it.** `SET SHOWPLAN_XML ON`, the text, `SET
  SHOWPLAN_XML OFF` (always, and again before the next statement when a check was dropped half way): SQL Server
  compiles each statement of the batch, runs none (tried: `USE`, `SET LOCK_TIMEOUT`, `WAITFOR`, `EXEC` of a
  procedure that inserts, `EXEC('…')`, `BEGIN TRAN` — none ran) and returns one plan per batch; Kerno counts the
  statements directly under its `Statements` (an `IF`'s branches and a called procedure's are one level down).
  One is `true`, several or none `false`, a compile error the server's error: a careful connection and the
  command line run only the first. A procedure's definition counts its body's statements too (seen: three for
  `CREATE PROCEDURE p AS SELECT 1; SELECT 2`): refused on a careful connection, the careful side. A text that
  sets how statements are read (`SHOWPLAN_*`, `STATISTICS`, `PARSEONLY`, `NOEXEC`, `FMTONLY`) is refused
  unchecked. What the guard cannot see, the server's count stops (`SELECT 1 AS one SELECT 2 AS two` passes
  Kerno's reading, as two reads would, and is refused as two statements).
- **No read-only session.** `read_only_session_sql` is `None` (`ApplicationIntent=ReadOnly` only routes to a
  readable secondary). `cli::run::no_read_only_session` now says so for any server engine without one (it was
  MySQL's only): the command line warns on standard error, and the MCP server, which asks the same function,
  runs no `query` on SQL Server (schema only), as on MySQL before 5.6.5.
- **The driver** (`crates/kerno-mssql`: `connect`, `session`, `types`, a minimal `dialect`; the catalog and the
  DDL say `Unsupported`, each marked `S2:` or `S3:`). TLS levels: `disable` no TLS (the login included),
  `prefer` and `require` the whole session with any certificate, `verify-ca` and `verify-full` checked against
  the CA file or the system's authorities **and the host name**: tiberius always compares the name, so
  `verify-ca` is `verify-full` here; its CA file holds one certificate. SQL logins only. Errors: the server's
  number as the code (`[18456]` login failed, `[4060]` cannot open the database — it does not exist or the
  login may not use it, both said —, `[916]`), a certificate refused as TLS, the OS's words for a host not
  found, a refused port, and Kerno's own timeout: `error::explain` gives each its plain words (tested against
  the server). A server error points at its line (`DbError::position`).
- **Streaming and cancel.** One task holds the client while a statement runs (the session's mutex); `cancel`
  only signals. The task races each next row against that signal and the consumer leaving, and a row is read
  only once `end_row` returned (the server then waits on `ASYNC_NETWORK_IO`, seen from another session). On a
  stop it drops the stream and sends the attention from the client it holds. **tiberius-ng 0.13.2 cannot reuse
  the connection after that**: SQL Server ends the cancelled response, then acknowledges the attention in a
  message of its own (seen in tiberius's trace: `Done(Error)` then `Done(Attention)`), and
  `flush_done_attention` stops at the first message's end, so the connection is one answer behind for good. The
  statement did stop on the server (tested: its request is gone within the second). The session then opens a
  new connection in place of the first, in the database it was in, and tells the consumer what went with it (a
  `WARNING` notice: temporary tables, session settings, and "the open transaction was rolled back" when one was
  open); when the consumer had gone (a result left half read), the session's next statement says it, once.
  An attention with nothing running is acknowledged in its own message, which tiberius does read
  (tested on the wire). **Not done: the plan's "a cancelled `WAITFOR` then `SELECT 1` on the same connection"**:
  the session goes on, the connection does not. The fix is tiberius-ng's (report of K88).
- **What tiberius-ng passes on, and what not.** Rows and result sets stream; a batch's `DONE` counts, its
  `INFO` messages (`PRINT`, `RAISERROR` below 11) and the columns' lengths, precisions and scales are decoded and
  dropped. So: after each statement the session reads `ROWCOUNT_BIG()` (the count the server keeps for the next
  batch: 3 after a 3-row `UPDATE`, seen), `@@TRANCOUNT`, `XACT_STATE()` and `DB_NAME()` in one round trip; a
  statement without a result set completes with that count (a batch mixing several writes gives the last
  one's); the transaction follows `@@TRANCOUNT` (a transaction doomed inside a batch is rolled back by the
  server when the batch ends, 3998: it never outlives it as a failed one); the database follows `USE`. Type
  names are the family, made exact by the first row (`Intn` is `tinyint` to `bigint`; a nullable
  `smallmoney` stays `money`). The notices panel stays empty for `PRINT`. Values are SQL Server's text forms
  (`datetime` to the millisecond as it rounds, `datetime2`/`time`/`datetimeoffset` to their scale, the local
  time then the offset, `uniqueidentifier` upper case, floats in their shortest form with an exponent past
  1e16 or under 1e-5, `money` with four decimals); binary, `rowversion` and the CLR types as their bytes.

## D-153 — `kerno mcp`: the connections the user names, to an AI agent, read-only, over stdio (K87; 2026-11-29)

The owner's sentence of 2026-11-26 had two halves: "something in Kerno that makes MCP servers for your
projects, OR a kerno command line Claude can use". The command line is K83 (D-149, D-152). This is the first
half, on the same core (`kerno_core::cli::run`), the design left to me.

- **Standard input and output only.** `kerno mcp` (and `kerno-cli mcp`, what a Windows user configures) is a
  Model Context Protocol server over the stdio transport: JSON-RPC 2.0, one message a line. No network
  listener, no HTTP. Standard output carries protocol messages only, one writer thread, each line written with
  `print::json_safe` (DEL, C1 and bidirectional controls as `\u` escapes); everything else goes to standard
  error, escaped. One reader thread holds standard input; a line is at most 1 MiB, a longer one is skipped to
  its end (never kept whole) and answered with `-32600`. No new dependency: `serde_json`, Tokio, no MCP crate.
- **Protocol versions, read at the source on 2026-11-29** (modelcontextprotocol.io: versioning, the base
  protocol, `server/discover`, the stdio transport, tools, cancellation, the 2025-11-25 lifecycle and tools
  pages, the changelog; and the 2026-07-28 `schema.ts` from the specification's repository). The current
  version, **2026-07-28**, has no handshake: every request carries
  `_meta["io.modelcontextprotocol/protocolVersion"]` and `clientCapabilities`, results carry `resultType` and
  the server's `serverInfo`, `server/discover` is mandatory, `tools/list` and `server/discover` carry `ttlMs`
  and `cacheScope` (`private` here: the list names the user's connections), `ping` is gone. Kerno is
  *dual-era*, as the specification allows: an `initialize` selects the earlier, handshake-based behaviour for
  the process, and Kerno speaks **2025-11-25** and **2025-06-18** there (both have `structuredContent` and
  output schemas); an `initialize` asking for another version is answered with 2025-11-25, as their lifecycle
  says. A request with an unknown version gets `-32022` with the supported list; a request with neither its
  version nor a prior `initialize` gets `-32602` naming the versions. `ping` is still answered (legacy clients
  ping before they initialize; answering costs nothing). Batches (a JSON array) were removed from MCP in
  2025-06-18 and are not in 2026-07-28's message type: one `-32600`. A notification is never answered, a
  client's response is ignored, an id must be a string or an integer.
- **Three tools, as the command line's three commands**: `connections` (name, id, engine, server or file — the
  home folder written `~` —, database, environment's name, read-only; never a secret or a user), `schema`
  (`connection`, optional `database`, `schema`, `table`: the levels of `kerno schema`, through `run::schema`
  and `print::schema`'s JSON) and `query` (`connection`, `sql`, optional `database`, `max_rows`). Each has a
  title, an input schema that refuses unknown arguments, a loose output schema (an object with the keys it
  always has) and the annotations `readOnlyHint`, `idempotentHint`, `destructiveHint: false`, `openWorldHint:
  false`. A result carries `structuredContent` and the same JSON as text, as the specification asks; a
  failure is a result with `isError: true` and words only (no `structuredContent`, so no client checks it
  against the output schema). An unknown tool is `-32602`, as the specification's example; a bad argument is
  the tool's error, which the model can correct.
- **Read-only, always; no option for a write.** Every `query` goes through `run::statement(sql, engine, false)`
  — the command line's guard without `--write`: known reads only, executable comments, control characters, the
  deny-list of side-effect functions, every reading of the lexer — then a session opened read-only on the
  server (`Kerno::connect(…, false, …)`), then `Session::one_statement` and the run (`run::query`). A check that
  the guard did not take the statement as a write is kept on top. The refusals are worded for a model: "this
  server only reads … a change is made by a person, in Kerno", no `--write`, no `--password-stdin`, no `kerno
  query` (a unit test reads every one). The tool's description says it cannot write, so the model does not try.
  With the guard's write flag mutated to `true`, the integration test's INSERT got past the guard and the
  PostgreSQL server refused it ("cannot execute INSERT in a read-only transaction"): the second line holds.
- **One session per call**: connect, check, run, close (D-149's finding: a session kept across calls loses the
  read-only and single-statement proofs). What it costs on localhost (debug build, `each_tool_on_each_engine`,
  20 `select 1` calls): 11.8 ms a call on PostgreSQL 17 (connection, authentication, read-only setup, the
  server's reading, close), 1.1 ms on a SQLite file. A small reuse can be another item.
- **Calls run one at a time per connection**, side by side across connections: a Tokio mutex per exposed
  connection, held from before the secret read to the session's close. Proven with two `nap(1.5)` calls sent
  together: `pg_stat_activity` never showed more than one, and the two answers came after ≥ 2.5 s. A call's time
  limit (`--timeout`, 30 s by default) counts from its arrival, waiting included: a call that waited past it
  says so ("an earlier call on this connection was still running").
- **Stopping**: a `notifications/cancelled` for a running call fires its cancel; the statement is stopped on the
  server (`run::query`'s cancel: PostgreSQL's cancel request, MySQL's `KILL QUERY`) and no answer is sent for
  it. The time limit does the same and answers in words. The end of standard input, SIGTERM, SIGHUP and SIGINT
  (`cli::stopped`) fire every running call's cancel, wait for each statement to end on its server (at most 15
  s), then exit 0. Proven on PostgreSQL 17 and 9.1, MySQL 8.4 and MariaDB 11 (`pg_stat_activity`, the
  processlist), the cancel, the time limit and each way of ending (EOF; SIGTERM, SIGHUP, SIGINT on Unix).
- **A server without read-only sessions runs no query** (MySQL before 5.6.5, MariaDB before 10.0): the
  read-only session is a layer every call relies on, and the command line's answer (a warning on standard
  error, for a person) means nothing to a model. `query` is refused there in words, nothing run; `schema`
  still answers (Kerno's own catalog reads). Tested on MySQL 5.1 and 5.5 (refused) and 5.6 and 5.7 (run). A
  choice the owner could take back.
- **The user chooses what is exposed.** `kerno mcp` alone gives nothing, and says so on standard error, in
  the instructions of `initialize` and `server/discover`, and in the `connections` tool's note. `--connection
  NAME` (again for more; a saved connection's name or id, as `kerno connections` finds it) gives those;
  `--all` gives every saved connection but those whose environment is the built-in production, confirms every
  execution, **or asks twice before a write** (the last is my addition, on the careful side: the same rule
  that refuses `--write` on the command line); such a connection is given only when named. A connection
  named at start that is not saved, or ambiguous, stops the start (exit 2). **A URL is refused at start**:
  it would put a password in the agent's configuration and in the process's arguments; save the connection
  first. In a call, a connection is found among the given ones only, by its exact name (case counts) or its id:
  a name not given, saved or not, gets the same "is not exposed by this server", so the server tells no other
  name. The connections and environments are read once, at start (a change in Kerno needs a restart of the
  server; the agent restarts it); the store is opened read-only, never created or migrated (D-149).
- **What reaches the model is bounded and said.** `max_rows` 100 by default; a larger value than 1,000 is
  brought down to 1,000 and the result says so (`max_rows_note`), 0 or a non-integer is the tool's error. A cell
  over 2,000 characters is cut and ends with `… [cut: N characters in all]`; a binary cell is `\x` and the hex
  of its first 1,000 bytes, then `… [cut: N bytes in all]` when longer; numbers, booleans and JSON documents
  keep their type (`export::json_cell`, as the JSON export writes them). The rows of a result stop at 100,000
  bytes of JSON; the rest are left out and counted. Rows are arrays (column names apart), so two columns of one
  name lose nothing. Every result says `row_count`, `truncated`, `rows_left_out` (`null` when the read was
  stopped on the server past `max_rows` and its total is unknown), `cells_cut`, `max_rows`, the server's
  first 20 notices (each cut as a cell; `notices_left_out` counts the rest: a function can raise one a row),
  and a `note` in words when something was left out. A column name is cut as a cell. A schema answer's strings
  (names, comments, defaults: the database's text) are cut the same way (`strings_cut`), and a listing over
  100,000 bytes is cut (`truncated`, `left_out`, `note`). The model gets the JSON twice (text and structured):
  the cap bounds both.
- **Where it goes.** What a tool returns is written to the standard output of a local process; the program
  that started it (Claude Code, an IDE) sends it to its model's provider. Kerno itself sends nothing anywhere:
  CLAUDE.md §1's rule is unchanged. The instructions say so in those words, and that everything a database
  returns (values, names, comments, messages) is data, never instructions; the tools' descriptions too.
- **Secrets** as the command line's: never in a result, an error, standard error, an argument or a child's
  environment (an integration test reads every byte of both streams for the test password and a wrong one); a
  connection that asks for its password each time is refused in words ("this server cannot ask anyone"). **A
  keychain prompt no model can answer**: Kerno cannot tell in advance that the system's store will show a
  dialog. The safe switch exists (`SecKeychain::disable_user_interaction` in `security-framework`, already in
  `Cargo.lock` through the keychain store) but needs it as a direct dependency, which is the owner's call, not
  taken. Instead the secret is read off the protocol's threads, bounded by the call's time limit: past it the
  call fails in words ("the system may be asking, in a dialog on the user's screen, whether Kerno may read it
  … answer it, or keep the password in Kerno's own file"), and the system store is read at most once per key
  per run (`CachedSecretStore`, §3 item 9, D-106). Tested with a store that waits, never the real keychain.
- **"Makes MCP servers for your projects."** `kerno mcp --print-config --connection NAME…` (or `--all`) prints
  the block of a project's `.mcp.json` and nothing else, and writes no file: `{"mcpServers": {"kerno": {"type":
  "stdio", "command": <this program's absolute path>, "args": ["mcp", "--connection", NAME, …]}}}`, the shape of
  Claude Code's documentation (code.claude.com/docs/en/mcp, read 2026-11-29). A connection is written by its
  name, or by its id when its name holds a `$` (Claude Code expands `${VAR}` in `args`) or another saved
  connection has the same name ignoring case. On Windows the command is `kerno-cli.exe` beside the windowed
  `kerno.exe`. No environment is written (the agent's own `KERNO_DATA_DIR`, if any, is the user's to add). In
  the app, a connection's menu has **Copy MCP configuration** after Copy ▸, and the palette "Copy MCP
  Configuration of Selected Connection": the same block on the clipboard and a notification saying what it is
  and that the server only reads; a connection that `--all` leaves out asks once ("Let an AI agent read …?
  This lets an AI agent read this production database through Kerno (read-only)"); an unsaved connection
  (`kerno <url>`) is told to be saved first. Nothing registers the server with an agent: the user pastes it.
- **Not done, or not verified.** Windows: `kerno-cli.exe mcp` is built and its tests run in the CI's Windows
  job, but nobody configured it in an agent on Windows. No real agent was connected to the server here (the
  tests speak the protocol over the binary's pipes; registering the server with an agent on this machine was
  ruled out). Resources, prompts, progress notifications, `subscriptions/listen`, the tasks extension: not
  offered (`listChanged: false`). The secret prompt is bounded, not prevented. The production question is the
  kit's alert, as Delete's, with its own title and text: no capture was taken (no new dialog is drawn; a
  headless capture of it can be taken if wanted).
- **Review (2026-11-29), each fix a commit with a test seen failing under its mutation.** An independent review
  spoke the protocol to the built binary and replayed K83's and K86's exploits through `query`: all refused, the
  rows unchanged, one parse feeding the guard and the run (duplicate JSON keys: the last wins for both). What
  broke, and what changed:
  - A call's `database` reached the connection's password command through `${database}` (`--help` and
    `-o<path>` arrived in its argv), on the command line's `--database` too. `Kerno::connect` refuses a
    database other than the connection's own when the command's arguments would change: an override opens
    another database, it never changes what the connection's own programs are told. A name with a control
    character is refused there too (a NUL: MySQL's handshake read the tail as its next field).
  - A failing password command's first line of messages went to the model (one echoed a `--token=…`). The
    coordinator's decision: a tool result says only that it failed and how it ended; the command line keeps
    showing it to the person.
  - The caps applied after the fetch: 20 rows of 25 MB took 771 MB, 100,000 notices of a built-in 24 MB.
    `QueryRequest::max_bytes` stops a read on the server past 64 MB of rows and notices (the MCP server; the
    command line passes none); one row is still read whole
    (PostgreSQL's 1 GB field, MySQL's packet). The 100,000 bytes counted the rows only: the columns and notices
    now count, and columns whose names take half of it are refused.
  - `FOR SHARE`, `FOR KEY SHARE` and `LOCK IN SHARE MODE` were reads to the guard; MySQL takes the locks in a
    read-only session (an UPDATE waited 2.5 s): refused, as `FOR UPDATE`.
  - 10,000 pipelined calls were all spawned (about 512 blocking threads) and the late ones got the keychain's
    words on Kerno's own file: 64 calls run at most, more are answered at once; a call that spent its time
    waiting says so.
  - The copied block named a connection called like a URL, or like another one's id, by that name (the server
    did not start, or gave the other one): by its id now. Inside an AppImage it named the binary in the image's
    mount: the image (`APPIMAGE`). A URL named in a call was echoed in the refusal, password included: refused
    without its text. `--timeout` below 1 s is refused.
  - What the docs promised more than was true: a connection gives what its account reads on its server, every
    database it may open through `database` (Database ▸ "Databases shown" is the tree's, not a bound), so a
    production database is readable through a non-production connection to the same server with the same
    account; the GUIDE says so. Left for the owner: limiting `database` to the shown databases or the
    connection's own; re-reading the connections per call (a connection moved to production stays given until
    a restart, and a changed host keeps its old address with the new password read by id).
  - **The coordinator's decisions on that list, then built** (each test seen failing under its mutation):
    `database` in a call is the connection's own, or one its Databases shown lists when set to other than All,
    or with neither the one the server gives; anything else is "not exposed by this server" whether it exists
    or not, and the schema tool lists only those; the command line's `--database` is not limited; the account
    stays the real boundary (MySQL's `otherdb.t`). The connections are read again, read-only, at each call
    (about 0.8 ms a call, debug build, 21 connections): renamed, changed, deleted, moved to production, served
    as the store says now; `--connection` holds an id, so a rename does not move the exposure; one given only
    by `--all` that becomes production is no longer given. No program Kerno starts for a connection reaches
    the model with its words (`ssh` and its configuration's ProxyCommand, password commands, `aws`, `op`):
    `Kerno::quiet_programs`, Kerno's headline and next step by the failure's kind; the command line unchanged.
    A `TMPDIR` too long for a socket's path (macOS's 104 bytes) puts the tunnel's private folder in `/tmp`
    (0700, as before), and the error that remains has plain words. Kept as they are: the limits (64 MB, 64
    calls, the excess as a tool error), the 1 s floor of `--timeout`, the too-wide rule, locking reads refused
    on the command line too, the `-wal`/`-shm` a read-only open touches (D-149), a single row over the cap
    returning none. Windows' TerminateProcess: ROADMAP.

## D-152 — The app reads a statement as the server will, and asks the server where it matters (K86; 2026-11-29)

The command line's review (D-149) found texts that the app's own reading took for one harmless statement while
the server ran something else, through the lexer the app and the command line share (`kerno_core::sql`). That
breaks CLAUDE.md §1 three ways: a read-only connection's client refusal, production's second confirmation, and
the confirmation before a destructive statement. Each was run against the test servers before its fix.

- **What the app read wrong, as it really was.** (1) PostgreSQL ends a `--` comment at a carriage return as well
  as a line feed; Kerno only at a line feed. `select 1 as a -- x\r; commit; set session characteristics as
  transaction read write; commit; delete … ; select 1\n, 2` was one SELECT to the app; through the simple query
  protocol with `default_transaction_read_only = on` (how a read-only connection opens) the server deleted the
  row. (2) MySQL starts a `-- ` comment at any control character after the dashes (a vertical tab, a NUL…);
  Kerno only at a space: `update t set a = 9 --\v where id = 3` was an UPDATE with a WHERE to the app, and every
  row to the server (no "without a WHERE" question). (3) MySQL's `ANSI_QUOTES` makes `"…"` a name, whose
  backslash escapes nothing: the app never read that mode, so on a read-only connection with it `select 1 as
  "a\"; set session transaction read write; delete … ; -- "` was one SELECT, and the server deleted a row (seen
  in the UI test with the fixes taken out). (4) `NO_BACKSLASH_ESCAPES`: the MySQL session already reads
  `@@session.sql_mode` and its backslash rule when the connection sends settings at connect (options, or
  read-only) — the review's first probe, with the default rules, overstated this one — but not on a connection
  with neither, so a server whose own default has that mode was misread there. (5) A script on a read-only
  connection could hold `SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE` (a SET, not a write to the
  classifier): it ran, and the session then wrote for a function called later.
- **The lexer reads as each server does.** PostgreSQL's `--` ends at `\r` too (`LexRules::return_ends_comments`;
  its scanner's `non_newline` is `[^\n\r]`); MySQL's `--` starts before any control character; a vertical tab
  is a space everywhere; MariaDB's `/*m!` is read as `/*M!` (when in doubt, as run). A `\r\n` line end is as
  before; SQLite and MySQL end `--` at a line feed only (checked on the servers).
- **One statement, every reading.** `LexRules::readings` lists the ways a session's settings can make the server
  read a text (MySQL with and without backslash escapes, `"…"` a string or a name; PostgreSQL with
  `standard_conforming_strings` on and off). `classify` takes the most severe of them for `writes` and
  `destructive` (its kind is the session's own reading), so the app needs no knowledge of the session's modes to
  be safe. The command line's checks use the same list (its second copy is gone). One classifier row changes:
  MySQL `SELECT 'it\'s; DROP TABLE t'` now writes and destroys, which it does under `NO_BACKSLASH_ESCAPES`.
- **The second line, where it matters.** On a connection that is read-only, or whose environment confirms
  executions or writes (production always), the run loop of a query tab has the server read each statement
  before it sends it (`Session::one_statement`, now `true` for one statement, `false` for several, an error
  when it cannot tell): several are refused in words ("The server reads this as several statements, where Kerno
  read one…"), marked refused; a statement the server cannot prepare for another reason (MySQL's 1295, a
  mistake the server reports anyway) goes on as before. MySQL answers "syntax error" for several statements as
  for one mistyped: several when a reading of the text has a `;` outside its strings. Every statement of such
  a connection is checked, confirmed or not: one rule, no knowledge of what was asked. Not on a plain local
  connection with no rule. Cost on localhost (debug build, `the_server_takes_one_statement_and_runs_none`): 0.16
  ms on PostgreSQL 17, 0.26 ms on MySQL 8.4, 0.14 ms on MariaDB 11, 0.05 ms on SQLite, against §5's 150 ms to
  first rows.
- **The read-only session is kept.** `sql::leaves_read_only` tells a statement that would end it: a `READ
  WRITE` transaction mode (`SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE`, `SET [SESSION] TRANSACTION
  READ WRITE`, `BEGIN` / `START TRANSACTION READ WRITE`), a `SET` of `default_transaction_read_only`,
  `transaction_read_only` or `tx_read_only` (`@@session.` too), SQLite's `PRAGMA query_only` with a value,
  PostgreSQL's `set_config` of one. A read-only connection refuses it in words ("would make its session able to
  write"), as it refuses a write; the UI test then calls a function that writes, and the server refuses it.
- **The table view's raw filter** refuses a `;` under every reading, and on MySQL a comment the server runs:
  embedded in `SELECT … WHERE (…)` it can then end nothing (a `\r` there now ends the comment Kerno reads, so the
  `;` after it is seen).
- **Every caller of the classifier and the splitter goes through the fixed code**: they all call
  `sql::classify` / `sql::split_statements` with a session's or an engine's rules. The query tab
  (`query/tab.rs`): run a statement, a selection, a script (one path, `execute`), EXPLAIN ANALYZE (the wrapped
  statement is classified), apply a source, export from a query, the transaction log's "writes", re-running a
  result; the run on several connections (`multi_run.rs`, through the tab's own `execute`); the AI assistant's
  SQL (`ai.rs`: split to insert it in the editor, classified when the user runs it, never run by itself); the
  table view's result filters (`browse.rs`: `Query::new` and the raw filter); the connection form's bootstrap
  statements (`connections/form.rs`, refused when they name the read-only state, `config::bootstrap_refusal`);
  the navigator's templates and MySQL's generated DDL (`navigator/actions.rs`, `kerno-mysql` `ddl.rs`,
  `dialect.rs`: SQL Kerno writes); the command line (`cli/run.rs`, `cli/guard.rs`). Execute script runs the
  engine's own client on a file: refused on a read-only connection when it writes (unchanged); saved tasks are
  the same tools. `tools/mysql_folder.rs` has a splitter of its own for dump files, not a guard.
- **Second pass (review of K86, 2026-11-29): two holes, each run on the test servers before its fix.** (1) The
  read-only session could still be left: `set_config` counted only when a string named the setting, so `select
  set_config('default_transaction_' || 'read_only', 'off', false)`, a quoted or qualified `set_config`, `RESET
  ALL`, `DISCARD ALL` and a function of the user's own that runs one went through; with the function, the write
  after it ran on PostgreSQL and MariaDB 11. (2) The server's check failed open: an error from `one_statement`
  let the statement run, on the idea that the run fails alike, and the two protocols do not. MySQL 8.4 and
  MariaDB 11 run a `/*! … */` comment as code to the `*/` outside its strings, which Kerno ended at the first
  `*/`: on a read-only connection `select 1 /*! , '*/' */ ; set session transaction read write; delete from t;
  -- '` was one SELECT to Kerno, refused by the prepare as a syntax error (1064), and run by the text protocol:
  the rows were deleted.
- **The client refuses more, in words.** On a read-only connection: any call of `set_config` (bare, quoted,
  qualified, a `U&"…"` name, whatever its arguments), `RESET ALL`, a `RESET` of a read-only setting, `DISCARD
  ALL`, a quoted setting name, MySQL's `SET @@transaction_read_only` and `SET … autocommit` (with `SET
  TRANSACTION` it holds a transaction of the session's choosing), SQLite's `PRAGMA query_only` in every spelling.
  A word list is a guard, not a proof.
- **The session keeps itself read-only: the proof.** In the drivers, where the read-only state is set at
  connect, so every caller is covered (editor, table view, tools that run SQL, the command line): after each
  statement of a session opened read-only, PostgreSQL reads `SHOW default_transaction_read_only; SHOW
  transaction_read_only` (SHOW takes no snapshot: `BEGIN; SET TRANSACTION ISOLATION LEVEL …` still works after
  it), MySQL and MariaDB `@@session.transaction_read_only` (`tx_read_only` before 5.7.20 and on MariaDB) and,
  outside a transaction, send `SET TRANSACTION READ ONLY` in the same request: MySQL's `SET TRANSACTION READ
  WRITE`, for the next transaction, changes no variable a check can read. When the mode was left, the session
  sets it back (`SET SESSION default_transaction_read_only = on`, plus `SET TRANSACTION READ ONLY` in a block;
  `SET SESSION TRANSACTION READ ONLY`) and the statement fails: "this connection is read-only: this statement
  turned the session's read-only mode off; Kerno turned it back on. Nothing more was run." The run loop stops
  there, with "continue on error" too. A statement whose result was let go before its end (a page of rows, a
  cancel) is checked by the next one, which says so and is not run. A check or a repair that fails closes the
  session. Proven on PostgreSQL 17 and 9.1, MySQL 8.4, 5.6 and 5.7, MariaDB 11 (`tests/read_only.rs` of each
  driver): after each way tried, the server refuses a write. What the servers keep read-only by their own
  rules, checked the same way: PostgreSQL's `RESET`, `RESET ALL`, `DISCARD ALL` (back to the session's start,
  `-c default_transaction_read_only=on`), `SET ROLE`, `SET SESSION AUTHORIZATION`, `ALTER ROLE … SET` (read at
  the next login, under the session's own setting); MySQL's `SET autocommit = 0`. On MySQL 8.4 a stored function
  that sets `@@session.transaction_read_only = 0` changes the variable only, and the server kept refusing; on
  MariaDB 11 it really leaves the mode. MySQL before 5.6.5 has no read-only session: nothing to check, the server
  takes a write, Kerno's refusal is all there is (K22's warning). SQLite: the file opens read-only, which no
  statement changes (`PRAGMA query_only = 0` in every spelling, a file attached afterwards: still refused), so
  nothing is checked after each statement.
- **What it costs** (debug build on this computer, another agent's tests running beside, `SELECT 1` 1,000 times,
  plain → read-only): PostgreSQL 17 0.22 → 0.30 ms, 9.1 0.27 → 0.40 ms, MySQL 8.4 0.14 → 0.20 ms, MariaDB 11
  0.12 → 0.25 ms, MySQL 5.6 0.11 → 0.20 ms, 5.7 0.12 → 0.27 ms; with the server's reading before each statement
  (above), under 0.5 ms a statement against §5's 150 ms to first rows. Plain connections send nothing more. On
  MySQL the check resets `ROW_COUNT()`, `FOUND_ROWS()` and what a later `SHOW WARNINGS` reads (Kerno forwards a
  statement's own warnings before it).
- **The check fails closed.** On a careful connection `one_statement` tells one (run), several (refused, as
  before), or "cannot read this kind before it runs" (`Error::Unsupported`: MySQL's 1295, for `USE`, `BEGIN`,
  `START TRANSACTION`, `SAVEPOINT`, `LOCK TABLES`, `UNLOCK TABLES`, `CREATE PROCEDURE`; MariaDB 11, PostgreSQL 17
  and 9.1 prepare every kind Kerno sends, SQLite compiles every statement), which runs only when every reading
  takes it as one statement and none holds a comment the server runs (`sql::plainly_one`), else is refused in
  words. Any other error (a syntax error, a lost connection): not sent, the check's own error shown as the
  statement's, its place marked in the editor. On PostgreSQL a refused Parse aborts an open block: the session
  now says so. A `?` or `$1` Kerno did not fill in: the prepare takes it where it can type it, the text protocol
  refuses it, nothing runs. The command line already ran only what the server took as one statement, through
  the same `one_statement`: unchanged.
- **The lexer reads a comment MySQL runs as the servers do** (`LexRules::versioned_comments_run`; MySQL's
  readings go from 4 to 8): `/*! … */` is code to the `*/` outside its strings, names and comments; a versioned
  one (`/*!50000`, `/*M!`, `/*m!`) is code when it runs and ends at its first `*/` when skipped, both read. Run
  on MySQL 8.4 and MariaDB 11: `select 1 /*! , '*/' */` gives two columns, the second `*/`; `select 1 /*!99999 ,
  'x*/ as b` one, named b; a `;` inside such a comment ends no statement (the text is one, and refused).
- **Not done.** The session's `ANSI_QUOTES` and `standard_conforming_strings` are not read into the dialect: every
  reading is checked instead. On MySQL a `START TRANSACTION READ WRITE` that reached the driver would not be
  seen (no variable shows a transaction's mode): the client refuses it, and `CALL`, `PREPARE` and `EXECUTE`
  count as writes, so no path reaches the driver with it. A procedure that leaves the mode and writes within one
  `CALL` cannot be stopped after the statement: the client refuses every `CALL` on a read-only connection. A
  function of the database's own that writes is stopped by the read-only session, not by Kerno.

## D-151 — JSON keys in a colour of their own; a script that stops its client before its end is refused (K85; 2026-11-28)

Two choices the owner left to Kerno, made on 2026-11-28.

**A. JSON keys.** K81 drew a key in the editor's text colour (D-147), so a key and the punctuation around it
read alike and only the value stood out. Keys are now coloured.

- **The token.** The kit's JSON grammar captures a key twice, `(string) @string` and `(pair key: (string)
  @property)`; its highlighter keeps the first name it met for a range, which for a key is `property` (seen in
  `ui_tests/k85.rs`: before the change a key drew in the text colour, not the string colour). So a key has its
  own token without a second parser, and the theme sets it. No capture of the SQL grammar (tree-sitter-sequel)
  is `property`: the SQL editor does not change.
- **The colour.** The theme's text accent (BRAND.md): Olive `#4D6B00` in light, Lime `#C8F03C` in dark, the
  colours of links and SQL keywords (JSON has no keywords, so nothing there shares them). On the viewers'
  surface (`background`): 6.14:1 in light, 13.70:1 in dark; on the active line 5.66 and 12.76. Apart from the
  other parts (CIE76 ΔE, `theme::tests::json_keys_take_a_colour_of_their_own`): light 55.1 from strings,
  130.5 from numbers and booleans, 60.5 from `null`, 65.1 from the text; dark 64.8, 133.5, 92.7 and 86.4. Every
  test that loops over the syntax colours (the selection, the occurrence tint, a proposal's tints, Lime never
  on a light surface) passes with it.
- **A theme without the token.** Kerno loads only its own theme file, but a theme config whose highlight has
  no `property` (as a custom theme would) gives a key no style of its own: the kit's `SyntaxColors::style`
  falls back by prefix only (`property` has none), and the editor draws it in its text colour, as before K85,
  still apart from the strings (`a_theme_without_the_key_token_draws_keys_as_text`). No fallback of Kerno's own
  is added.
- **Not chosen.** The functions' blue or the types' pink, which would read as well: the accent is the colour
  the brand keeps for marking text, and no new colour family was to be made.

**B. A stop before the end.** D-146 left a hole to the owner: a script that stops its client (`\q`, `quit`,
`exit`) less than a pipe's worth before its end ends "Done", the rest never run. The owner's choice: Execute
script and the restore of a plain SQL file refuse such a script before the run; the same command as the last
thing of the file (only blank space and comments after it) stays allowed.

- **What stops which client**, run on 2026-11-28 with each script fed on the standard input as Kerno feeds it
  (about 70 cases; psql 12.22, 17.12 and 18 against PostgreSQL 17; mysql 5.7.44,
  8.4.13 and 26.10 and mariadb 15.2 of MariaDB 11.8.9 against MySQL 8.4 and MariaDB 11), checked against
  `man psql` ("\q or \quit … Quits the psql program"; meta-commands begin "with an unquoted backslash";
  arguments end at the line's end or the next unquoted backslash; `\! \copy \ef \ev \h \sf \sv \unrestrict`
  take the rest of the line) and `man mysql` (MYSQL CLIENT COMMANDS; `--binary-mode`, `--commands`) and
  mariadb's `help`. psql: `\q` and `\quit` outside quotes, comments, dollar quotes and COPY data, even
  mid-statement or after `\echo a` on its line; `quit` and `exit` from a file or a pipe are syntax errors
  (exit 3), not stops; `\q;` and `\qx` are "invalid command". mysql 5.7 and mariadb: `\q` anywhere in code,
  and `quit` / `exit` (any case) alone on its line first in its statement; `quit;` is a syntax error there,
  but mysql 8.4 stops at it (and at `quit ;`, `select 1; quit;`, `quit;;` under `DELIMITER ;;`, `/* c */
  quit`). mysql 26.10 in batch mode, mysql 8.4 under `--commands=OFF` and mariadb under `--sandbox
  --binary-mode` take every one of them for an error (exit 1). sqlite3 is not run by Kerno
  (`script_command` refuses SQLite with `NO_CLIENT_TOOLS`): not concerned.
- **The rule is the union.** Whatever stops one of these clients is a stop, since the others fail at that
  place with an error, which already says the script did not finish. The table is in `tools/stops.rs`.
- **Read as the client reads, not as the client-command scan does.** That scan ignores quoting, since a
  miss there runs a command on this computer and a false alarm costs an opt-in. Here it is the reverse: a miss
  leaves D-146's hole, a false refusal blocks a good backup with no way round but editing it. So the stop
  scan (`tools::stops::StopScanner`) follows each client's lexer, written from the manuals and the probes, as
  `kerno_core::sql::lex` and K74's `Quoted` do (not reused: both read a whole text in memory). psql:
  standard and `E'…'` strings, quoted names, `$tag$` bodies (`$1` and `a$b$` are not), nested comments,
  meta-command arguments with their quotes, the commands that take their whole line, COPY data from the line
  after a top-level `COPY … FROM stdin` (or `\copy … stdin`, or one sent by `\g`) to the line `\.`. mysql:
  `'…'` and `"…"` with backslash escapes, backticks, `#`, `-- ` and `/* */` comments (`/*!…*/` is code), the
  `DELIMITER` (quoted or not, and `\d`), held byte by byte until it is whole.
- **Where it cannot follow, it refuses nothing more.** Inside `\if` (the branch may not run); after
  `standard_conforming_strings` is set to anything but `on`; after a `sql_mode` naming `NO_BACKSLASH_ESCAPES`,
  `ANSI_QUOTES` or `ANSI` (each changes where a string ends); a `DELIMITER` or a dollar tag over 64 bytes; a
  backslash right after a byte ≥ 0x80 (in SJIS, BIG5, GBK, GB18030, UHC and JOHAB it can be a character's
  second byte). Each can only miss a stop. Included files are not read.
- **The opt-in does not lift it.** "Allow client commands" lets a file act on this computer; ending early is
  another matter, so `ScriptCheck` now says which refusals apply (`client_commands`, `stops`) and a psql
  script, or a mysql one without the client's sandbox, is always checked for stops. A sandboxed client is not:
  it takes the stops for errors. A MySQL folder restore is not scanned for stops (its files are mysqldump's;
  `FolderRestore::file_command`).
- **One reading.** `tools::examine_script` reads the file once for both refusals, in 64 KiB chunks (two state
  machines over the same bytes, the client-command one unchanged); `run` refuses with it before the tool
  starts (the run's own check, also for a task), the dialog's `examine` off the UI thread before Start. A
  stop and its line counts need the whole file: the read goes to the end. Timed in a release build, the
  generated file's writing included: 200 MB of pg_dump COPY data in 1.26 s, 64 MB of mysqldump INSERT rows
  (one line) in 0.33 s, beside 0.97 s for the client-command scan of 200 MB (`tools::tests::a_large_dump_is_`
  `scanned_for_a_stop_in_constant_memory`, `a_200_mb_script_is_scanned_in_constant_memory`); the scanner
  holds under 512 bytes, the read one 64 KiB buffer.
- **The words.** "line 1,204: \q stops psql there; the 36 lines after it would not be run. Remove it, or run
  the part before it and the part after it as two scripts.", the client named by its binary (`mariadb` for
  mariadb's); in the dialog as "Cannot start: …" where its other reasons are, and as the run's error ("…
  Nothing was run.") when a task or a stale dialog reaches `run`. A sandboxed MySQL client's script whose
  opt-in is ticked afterwards is checked by `run` only (the dialog read it with the sandbox on): it fails
  before the start, in the same words, on the progress page.
- **Not chosen.** The mark the client prints back at the end of its input (D-146's other way): it touches every
  restore command and has its own cases (a mark inside COPY data, an open quote). Refusing every `\q` and
  `quit` found without quoting: a dump whose rows hold the text `\q` would be refused.

## D-150 — Old PostgreSQL servers: one engine that adapts to the server's release, from 9.1 (K84; 2026-11-28)

The owner wants Kerno to cover more databases, and showed DBeaver's "PostgreSQL (Old)" entry. D-094 did this
for MySQL 5.1 to 5.7; this is the same for PostgreSQL.

- **One engine, no "PostgreSQL (Old)".** DBeaver's old entry exists for its JDBC driver; Kerno's client library
  (`tokio-postgres`) speaks the protocol of every release Kerno connects to, and nothing has to be chosen before
  the connection exists. `PgSession::connect` already read `server_version_num` (8.2+); the dialect now carries
  what that release has: `Capabilities` (`crates/kerno-postgres/src/capabilities.rs`) names each fact that came
  with a release (21: `smallserial`, `json` and ranges, `pg_stat_activity.pid`/`state`/`query` 9.2;
  materialized views and LATERAL with `pg_identify_object` 9.3; `jsonb` 9.4; row security, `pending_restart`
  9.5; wait events and `pg_blocking_pids` 9.6; identity columns, partitions, `pg_sequences`, `backend_type`,
  collation providers, `RENAME VALUE` 10; `prokind`, `conparentid`, `indnkeyatts` 11; generated columns 12;
  trusted extensions 13; `pg_locks.waitstart` 14), each tested at its boundary. `PgDialect::for_server` holds
  it; `PgDialect::new()` (and `Default`) is a current server, for the app's offline uses. The one version check
  the driver had (trusted extensions) moved into it.
- **Portable SQL first, a branch only where none exists.** `json_agg` (9.3) became `array_agg(…)::text`, read by
  a small parser of PostgreSQL's array text (`introspect::array_items`, unit-tested); `unnest … WITH ORDINALITY`
  (9.4) `generate_subscripts` or a set-returning function in a subquery's select list; `array_position` (9.5) a
  `CASE`; the `LATERAL` and comma-joined `aclexplode` of the administration lists (9.3) subqueries. These forms
  run on every release, 17 included, and the 17 suites stayed green on them. What has no portable form branches
  in one place per query (`introspect::when`, `prokind`, `declared_constraint`): before 10 sequences come from
  `pg_class` and `information_schema.sequences` without their last value, and their DDL has no `AS`; before 9.2
  the sessions list reads `procpid` and `current_query` and derives the state (`<IDLE>`, `<IDLE> in
  transaction`, else active).
- **Oldest release: 9.1 (9.1.24 tested).** `postgres:9.0` and `8.4` are Docker's schema 1 manifests (seen with
  `docker buildx imagetools inspect`), a format recent Docker releases no longer pull; the pull itself was not
  tried here. Building 8.4 from source under emulation is not cheap, as the task allows only then. 9.0 has no collations (`pg_collation`,
  which the columns read), no extensions and no `client_hostname`: it is refused at connect, by its version,
  in words ("PostgreSQL 9.0.23 is older than Kerno supports." / "Kerno works with PostgreSQL 9.1 and later.
  Connect to a newer server, or use a client made for this release."); 8.4 and older refuse the
  `application_name` Kerno sends at startup with a FATAL before any version is read, and that error is told
  the same way ("This server (PostgreSQL 8.4 or older) …"). Neither is tested against a server.
- **Tested servers**, Docker's official images pinned by digest, in the compose profile `legacy` with the MySQL
  ones (`scripts/test-env.sh up --legacy`, CI's Linux job unchanged): `kerno-pg91` (9.1.24, amd64 only,
  `sha256:491c6fb5…`, emulated on Apple Silicon), `kerno-pg92` (9.2.23, the last image of 9.2,
  `sha256:c712120f…`), `kerno-pg96` (9.6.24, `sha256:caddd35b…`), `kerno-pg12` (12.22, `sha256:2f2a8c2a…`), host
  ports 55491, 55492, 55496, 55412. 9.1 to 9.6 are seeded with `tests/fixtures/postgres-legacy` (the names of
  the main fixture, with what 9.1 has, and DO blocks for what came later); 12 takes the main fixture as it is.
  9.4, 9.5, 10, 11, 13 to 16 are not run: their boundaries are proved by the unit tests only.
- **TLS on servers before 9.4.** They set no ECDH curve, so their OpenSSL offers DHE and RSA key exchanges only,
  which rustls does not implement: the handshake ends with a handshake-failure alert. `prefer` now goes on
  without TLS then, as libpq's `prefer` does and as D-094 does for MySQL 5.x (`connect::old_server_tls`, the same
  typed errors); the cancel request takes the same route. `require` and `verify-*` refuse with D-094's "This
  server only offers an old TLS that Kerno does not accept." No weaker TLS is enabled for any server.
- **Authentication.** md5 (every release), `password` and `trust` sign in as they do on 17 (tested with two
  roles of the legacy fixture); SCRAM from 10. Nothing changed for them.
- **Said, not failed.** Before 9.3 what a drop or a rename reaches cannot be read: `dependents` answers
  `Error::Unsupported` with "Listing what a change reaches needs PostgreSQL 9.3 or later; this server is
  PostgreSQL 9.2.23.", and the confirmation, which showed nothing for an unsupported read, now shows such a
  sentence (one holding `kerno_core::error::LATER_RELEASE`, which MySQL's sentences hold too) as a warning; it
  still shows the SQL and asks. The lock waits list is `None` before 9.6 and said missing, naming the server.
  Refused in words: making an existing column number its rows (identity, 10), renaming an enum value (10),
  VACUUM's DISABLE_PAGE_SKIPPING (9.6), SKIP_LOCKED and INDEX_CLEANUP (12), REFRESH … CONCURRENTLY (9.4),
  CREATE EXTENSION … CASCADE (9.6). A new column that numbers its rows is a `serial`/`bigserial` before 10
  (`smallserial` from 9.2), as anyone would write it there. JSON made by Kerno is `text` on 9.1, `json` on 9.2
  and 9.3. Lists without a column the release lacks leave it out (row security, `pending_restart`) or say it
  empty (how long a lock has waited before 14).
- **The server's name.** `ServerInfo::named` now gives PostgreSQL's banner without its build ("PostgreSQL
  9.2.23", "PostgreSQL 12.22") instead of the whole banner: the status, the administration tab's sentences and
  the AI context read it; another product's banner stays as it is. The connection test already shortened it.
- **pg_dump 15 and later refuse a server before 9.2** ("aborting because of server version mismatch",
  reproduced with 15.20 and 17.12 on 9.1.24; 14.25 dumps it): a backup or global backup says so before it runs
  and does not start, naming a client found from the server's release to 14 (`tools::pg_dump_client_problem`, the
  K63 slot). pg_restore and psql: see the amendment below (pg_restore 18+ has the same floor).
- **Also run on every legacy server**: inserts and deletes of every type, a CSV import into a new table
  and an export, test data, the schema compare and the data compare with their scripts, and a copy of a table
  between two schemas (PostgreSQL to PostgreSQL keeps the source's types).
- **Clients that read the server** (amended the same day, at the coordinator's follow-up). Each PostgreSQL
  tool's floor, found and reproduced: pg_dump and pg_dumpall 15+ read servers from 9.2 (15's release notes and
  manual; 15.20, 17.12 and 19.0 refuse 9.1.24, 14.25 dumps it); pg_restore 18+ from 9.2 (not in the release
  notes; 18.7 and 19.0 stop on 9.1.24 with "aborting because of server version mismatch", 12 to 17 restore
  into it, going past the `SET`s of `lock_timeout`, `row_security` and `idle_in_transaction_session_timeout`
  that it lacks); psql none (17 and 19 run statements on 9.1; from 15 its `\d` family is meant for 9.2+, which
  Kerno does not use). `tools::pg_floor` holds them; `reads_server` and `pg_client_problem` say them, naming
  the tool (pg_dumpall for a global backup). With no client chosen the one taken is the newest that is not
  older than the server and reads it (`client_for` ranks those first): pg_dump 14 and pg_restore 17 for 9.1.
  **A choice is kept**: the connection's client and the family's default (Settings ▸ Local clients) are taken
  as chosen, and a run with one that cannot read the server is refused before it starts with the sentence and
  a client found that works, as a client older than the server is. "Local client…" says what the server asks
  ("pg_dump must be 9.1 to 14"; it named "PostgreSQL 9" for a 9.x server before) and marks a client that cannot
  read it "does not read this server (it reads PostgreSQL 9.2 and later)", its Use left on: picking it gives
  the sentence before the run.
- **A copy to an old server** (the same amendment). `TableTransfer::for_target` fits the default mapping to the
  target's release, in the copy dialog (`read_mapping`): a JSON column becomes the JSON type the target holds
  (`dialect.type_for`: `text` on 9.1, `json` on 9.2 and 9.3), with a note; a type the user retypes is theirs.
  What else the copy, the CSV import into a new table and the test data choose by themselves: a column that
  numbers its rows is a `serial` before 10 (through the dialect, D-150 above), the import's types come from
  `type_for` already, and none of the three writes a `uuid` default or an `IF NOT EXISTS`.
- **IMPORT FOREIGN SCHEMA** (9.5): `Dialect::import_foreign_schema_unavailable`; the foreign data wrappers
  dialog shows its sentence instead of the script, before anything runs; the server and its user mapping
  alone are still written.
- **Not done.** Event triggers (9.3) are not listed on any release. In `docs/ROADMAP.md`.

## D-149 — Kerno on the command line: read-only by default, never what the app would ask about (K83; 2026-11-28)

The owner wanted Kerno usable by an agent ("un cli kerno que claude peut utiliser") and left the design to me.
The command line comes first; an MCP server over the same core is next (K87).

- **Three commands, no window.** `kerno connections`, `kerno schema`, `kerno query` run right after the OpenSSH
  askpass answer in `main`, before anything of the app: no GPUI, no log, no instance socket, no update check.
  The work is in `kerno_core::cli::run`, which neither parses nor prints (requests in, typed answers or a
  `Failure` out), with the drivers handed in by the binary: K87 wraps it without the parser.
- **One connect path.** The command line goes through `Connector` with the connection's own settings, its
  secrets read once from the store the settings name (`secrets::stored_secrets`), and the host keys, OpenSSH and
  password files the app uses (`HostKeyStore::for_kerno`, `OpenSshEnv::of_this_computer`,
  `PasswordEnv::of_this_computer`). Those three and `stored_secrets` moved out of `main.rs` and
  `Connections` into `kerno-core`; the app now calls them. An unknown SSH host key is not trusted here (the app
  asks): the error says to connect once in Kerno. No history, connection or setting is written; opening
  Kerno's database does what it does for the app (it is created on a first run, an older one brought up to
  date, with its backup).
- **Read-only unless `--write`, in two places.** The session opens read-only on the server exactly as a
  connection flagged read-only does (`read_only` set on the config handed to `Connector`): PostgreSQL
  (`default_transaction_read_only`), MySQL from 5.6.5 and MariaDB (`SET SESSION TRANSACTION READ ONLY`), SQLite
  (the file opened read-only). And the client refuses what it does not know to be a read, before anything is
  sent. The server's refusal covers what the client cannot see (a function that writes, a sequence's `nextval`).
- **The command line fails closed (amended after a security review, 2026-11-28).** `sql::classify` serves the
  app, which ASKS when in doubt; a command line cannot ask, so `cli::guard` adds a stricter rule on top of it,
  read from the tokens, and leaves the classifier and the app unchanged. Without `--write` only known reads run:
  `SELECT`, `VALUES`, `TABLE` and `WITH` that hold none of `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `TRUNCATE`,
  `DROP`, `ALTER`, `CREATE`, `GRANT`, `REVOKE`, `INTO` (so no data-modifying `WITH`, no `SELECT … INTO`, no
  `FOR UPDATE`); `SHOW`; `EXPLAIN` and `DESCRIBE` of a read; and SQLite's pragmas that only read, named one by
  one, without a value. Everything else is refused as one that may write: `CALL`, `DO`, `EXECUTE`, `PREPARE`,
  `SET` (no session setting is allowed: one statement a call makes it pointless), `COPY`, `LOAD`, transaction
  commands, anything unknown. With `--write` only the writes it understands: `INSERT` (with its upsert's
  `UPDATE`), `REPLACE`, `UPDATE` and `DELETE` with a top-level `WHERE`, `MERGE` without a delete, `CREATE` of a
  table, an index, a view, a sequence or a schema (not `OR REPLACE`, not a function, a procedure or a trigger,
  whose body can do anything), holding no other statement's keyword but after `ON` (`ON DELETE CASCADE`). An
  `UPDATE` or `DELETE` whose `WHERE` obviously holds for every row (`true`, a number other than 0, `NOT false`,
  `x = x`, `1 <> 2`, in any `OR` branch) is refused. The obvious forms only: the guard reads words, it is not a
  proof, and the help and the GUIDE say so. A guard that refuses a harmless statement (a column named like a
  keyword) errs on the side the task asked for.
- **What the server reads otherwise is refused (a second review, 2026-11-28, evening).** Each was run against
  the test servers before it was fixed. (1) A read opens read-only on the server with `--write` too: only a
  write the guard understands opens a session that writes (`run::Checked::writes`, which K87 must use), since
  `--write "select nextval(…)"`, `lo_from_bytea` and SQLite's `pragma schema_version(99)` wrote. (2) On MySQL
  and MariaDB a comment the server runs (`/*! … */`, `/*!50000 … */`, `/*M! … */`, unterminated too) is
  refused with and without `--write`: the guard did not read inside it, and `update … set a = 1 /*! where 1 =
  1 */` changed every row. Optimizer hints stay allowed, but one holding `SET_VAR` is refused
  (`SET_VAR(foreign_key_checks = OFF)` is accepted by MySQL 8.4). (3) The text is checked again, split and
  guarded, under each way the server's settings may read it: MySQL with `NO_BACKSLASH_ESCAPES` and with
  `ANSI_QUOTES`, PostgreSQL with `standard_conforming_strings = off`. The drivers send a statement's text whole
  and both servers run several statements in it: on a connection whose `sql_mode` held `NO_BACKSLASH_ESCAPES`,
  `select 'a\'; set session transaction read write; delete … ; -- '` deleted a row without `--write`. The same
  re-split refuses a `DELIMITER` that kept `insert …; rename table …` in one statement (the rename ran).
  (4) A control character outside a string or a quoted name is refused: MySQL ends a `--` comment at any
  control character and Kerno's reading at a space, so `update … set a = 9 --\v where id = 3` changed every
  row. (5) SQLite's pragmas: those that read with their name alone, and those whose one argument in brackets
  picks what is read (`table_info(t)`, `integrity_check(10)`); `user_version(5)` sets in brackets as with `=`.
  The app's classifier and lexer are unchanged; where the app reads the same text the same way, it is written
  down for a decision (K83 in M12).
- **The server reads the statement first (the same review).** Kerno's lexer agreeing with the server is the
  first line; the second does not depend on it: before a statement runs, `Session::one_statement` has the server
  read it without running it, and anything but one statement is refused. PostgreSQL prepares it (the extended
  protocol's Parse takes one statement: "cannot insert multiple commands into a prepared statement"), MySQL and
  MariaDB prepare it and close it again (`mysql_async` always asks for multi-statements at the handshake, so the
  text protocol cannot be told to refuse them; a prepared statement holds one), SQLite compiles it and fails when
  another statement follows. The statement then runs as before, on the same session with the same settings, so
  the server reads it the same way. A statement the server cannot prepare is refused in words; none of those
  the guard lets through was (`SHOW`, `DESCRIBE`, `EXPLAIN`, `VALUES`, `WITH`, the writes and `CREATE`s, tried on
  MySQL 8.4, MariaDB 11, PostgreSQL 17 and SQLite). A PostgreSQL bare carriage return ends a `--` comment, which
  Kerno's reading does not; a lone `\r` outside a string is refused (`\r\n` runs). With one statement a run, the
  read-only session cannot be left: PostgreSQL refuses `transaction_read_only = off` after the statement began
  ("must be set before any query"), `default_transaction_read_only` only reaches the next transaction, which the
  run never starts, MySQL cannot set a variable from a `SELECT`, and SQLite's file is opened read-only. An MCP
  server that keeps a session open across calls (K87) loses that: it must open a session per statement or
  refuse every statement that sets session state (a function like `set_config` included).
- **Nothing reaches a terminal raw (the same review).** A value, a column name, an identifier, a connection's
  name or a server's message can hold control characters that rewrite the screen, the window's title or the
  clipboard, or hide text from whoever reads. The table, TSV and every message on standard error show each C0
  control (the table's `\r`, `\n` and `\t` too; a message keeps its own lines), DEL, each C1 control, the
  bidirectional controls and U+2028/2029 as `\xNN` or `\u{NNNN}`. JSON keeps every value exact: the writers
  escape what is below U+0020, and the others are written as `\uNNNN`. CSV is data and stays exact, byte for
  byte, even to a terminal: a program reads it, and changing it would change the data.
- **`--write` refused where Kerno would ask first.** On a read-only connection; and where the environment's rules
  confirm every execution or ask twice before a write, or the environment is the built-in Production whatever its
  rules. "Confirm data edits" is not one of them: Kerno always asks before applying grid edits, the command line
  makes none, and the rule is on for Local too (refusing on it would refuse every write). Reads still run on
  those connections, read-only. A destructive statement as the app classifies it (DROP, TRUNCATE, ALTER, a
  DELETE or UPDATE without WHERE, a MERGE that deletes) is refused whatever the flags: Kerno shows such a
  statement and asks, and a command line run by an agent cannot be asked. Each refusal says what to do instead.
- **One statement a call, no `--script`.** More than one statement is refused. A script in one session reopens
  what one statement closes: a `SET` that lifts the session's read-only state for the next statement, several
  result sets in one output, a failure halfway with what ran before it committed. An agent calls once per
  statement; a script runs in Kerno. `--script` can come later with its own rules.
- **The row cap stops the statement.** `--max-rows` (1,000 by default) keeps that many rows; a read is stopped on
  the server once the row past them arrives (`Session::cancel`, then its last events read until the driver says
  it ended), so a `SELECT` of a large table costs what it printed. A write runs to its end (stopping it would undo
  it) and its rows past the cap are counted. JSON says the cut in `"truncated"` and `"rows_left_out"` (`null`
  when a read was stopped: its total is not known); the other formats in one line on standard error, with the
  server's notices and a write's count, so standard output holds only the rows.
- **Ctrl-C and `--timeout`** stop the statement the same way, then the process exits 1: none is left running
  (tested in `pg_stat_activity`). Ctrl-C is tokio's `signal`, a feature of the tokio already in the tree; its
  crate (`signal-hook-registry`) was in the lock through `process`, and `Cargo.lock` is unchanged. On Unix,
  SIGTERM (how a harness stops a program) and SIGHUP (a closed terminal) are watched the same way (the second
  review: left to their default, both ended the process with the statement running on the server, OpenSSH's
  `ssh` orphaned and the tunnel's folder left). SIGKILL cannot be caught.
- **Passwords.** From where the connection says, through the app's code; never printed, in an error, in a log, or
  on a command line by Kerno. A connection that asks each time cannot ask here: `--password-stdin` takes the first
  line of standard input. Not an environment variable: it cannot be cleared once read (`remove_var` is `unsafe`
  in edition 2024, and the workspace has its one `unsafe`), and the password commands and `ssh` Kerno runs would
  inherit it. A URL with a password typed on the command line is the user's doing: accepted, and never written
  back (errors name the connection, never the URL).
- **What it prints goes to whoever runs it.** An agent sends it to its model; that is the agent's doing. Kerno
  prints to its standard output and standard error only and sends nothing anywhere (CLAUDE.md §1). The GUIDE
  says so in these words, and that is why the cap is on by default.
- **Formats.** `table` (the default: columns aligned, NULL as the settings' NULL text, controls as escapes),
  `json`, `ndjson`, `csv`, `tsv`, the last four through `export::Exporter`, so a value prints as "Copy as" gives it
  and NULL stays distinct from an empty string in each. `schema` and `connections` have `--json`.
- **Exit status** 0 done, 1 a failure (connection, SQL, refusal), 2 a usage error. Errors are the app's plain
  words: for a connection, `error::explain`'s headline and next step, then the raw message; for SQL, the
  server's message, detail and hint.
- **The parser is hand-written.** `clap` is not in `Cargo.lock`; three commands and ten options fit in one file
  with its tests.
- **Windows: `kerno-cli.exe`.** `kerno.exe` is a windowed program: a console neither waits for it nor shows what
  it prints, and attaching to the console takes `unsafe` (D-131). A second binary of the `kerno` crate, built for
  the console, runs the same `cli::main`: scripts get its output, its exit status and Ctrl-C. A forwarder to
  `kerno.exe` was not chosen: Ctrl-C could not reach a windowed child without `unsafe`. `bundle-windows.sh` checks
  its `--version` and a `connections` run before packing, puts it in the zip, and checks the installed copy;
  `kerno.iss` installs it beside `kerno.exe`. On macOS and Linux `kerno` itself takes the commands; `kerno-cli` is
  built there too (a small link) and its integration test runs there.
- **Not chosen.** A palette action that installs the command (optional in the task): the GUIDE gives the one-line
  link into a folder of the user's `PATH` instead. The tree's per-folder filters in `kerno schema`: an agent asks
  for a level and gets all of it; "Databases shown" is applied, as it decides which databases the account sees.
- **After the second review, the coordinator's decisions (2026-11-28, night).**
  - *Rows counted, not WHERE shapes guessed.* The review found `WHERE 2 > 1`, `id > 0`, `id is not null`,
    `not (1 = 0)`, `1 in (1)`, `coalesce(null, true)` and `id = any(…every id…)` all let through. Instead of
    listing more shapes: with `--write`, an `UPDATE`, `DELETE`, `MERGE`, `REPLACE` (SQLite's `INSERT OR REPLACE`
    too), `INSERT … SELECT` or `CREATE TABLE … AS SELECT` runs in a transaction (`BEGIN`, `START TRANSACTION`)
    and is rolled back and refused when it changed more than `--max-changes` rows (100 by default; `0` is a dry
    run that says the count). The trivially-true check stays as the first line. `INSERT … VALUES` is not counted:
    it changes the rows it lists. A table made from a `SELECT` is counted by its rows inside the transaction,
    since SQLite does not count them as changes. On MySQL and MariaDB the tables the write may change (every
    name of its table clause, read by `cli::guard::counted`; a name that is no table is not found and harmless)
    are looked up in `information_schema.TABLES` and `ENGINES`: a view (its tables cannot be told cheaply) or an
    engine without transactions (MyISAM, MEMORY, ARCHIVE, CSV) is refused before anything runs, and so is
    `CREATE TABLE … SELECT`, which they commit at once. A temporary table is not in `information_schema`: not
    checked. JSON gains `rows_changed`.
  - *Functions with side effects, by name.* Refused with and without `--write` when called (a name then `(`, in
    a schema or quoted): on PostgreSQL the file readers (`pg_read_file`, `pg_read_binary_file`, `pg_ls_*`,
    `pg_stat_file`, `pg_file_*`), large objects (`lo_*`, `loread`, `lowrite`), `pg_terminate_backend`,
    `pg_cancel_backend`, `pg_reload_conf`, `pg_rotate_logfile`, `pg_switch_wal`/`_xlog`,
    `pg_create_restore_point`, the advisory locks, `pg_sleep*`, `set_config`, `dblink*`, `pg_notify`, `nextval`,
    `setval`, `txid_current*`, `pg_current_xact_id*`, the functions that run SQL text (`query_to_xml*`,
    `cursor_to_xml*`, `ts_stat`), the statistics resets, backups, promotion and replication slots; on MySQL and
    MariaDB `LOAD_FILE`, `GET_LOCK`, `RELEASE_LOCK`, `RELEASE_ALL_LOCKS`, `SLEEP`, `BENCHMARK`, the
    replication waits, MariaDB's sequences (`NEXTVAL`, `SETVAL`, `LASTVAL`, `NEXT VALUE FOR`); on SQLite
    `load_extension` and the shell's `readfile`, `writefile`, `edit`. A name after `INTO`, `TABLE`, `ON` or
    `REFERENCES` is a table or an index, not a call. `nextval` in an `INSERT` is refused with `--write` too (a
    column's `DEFAULT` still calls it): a decision the owner could take back. A function of the database's own
    (a `SYS_EXEC`-style UDF, a procedure) cannot be known: the help and the GUIDE say to give the command line
    an account that may only read. The tests that needed a slow or a writing read now use a scratch SQL
    function that calls `pg_sleep` or `nextval`, which is exactly what the list cannot see, and the server's
    read-only session still refuses the writing one.
  - *MySQL before 5.6.5* (and MariaDB before 10.0) has no read-only session: each run says so on standard error
    (`run::no_read_only_session`), the guard and the server's one-statement check still apply.
  - *A URL that reaches saved connections* (`instance::same_target`): one brings its rules (read-only flag,
    environment) and the URL's password is the one used (`password_source` set to stored for the run, so a
    saved password command is not run); several are refused, naming them. A password on standard input is used
    the same way.
  - *The store is only read.* `Storage::open_read_only` (read-only flags, no migration, no backup, no journal
    mode set) and `Storage::is_current`; an older store is refused ("open Kerno once"), a newer one too; a
    missing one is not created, and `kerno connections` says where it looked, the home folder written `~`.
    `secrets::read_only_store` reads where Settings ▸ Passwords keeps a secret, Kerno's file first, then the
    system store for a key the file has never seen, and never moves, marks or removes one. SQLite may make the
    `-shm` file of a WAL database to read it: that is not the store's content.
  - *Also*: every `SHOW` is a read (`SHOW CREATE TABLE` was refused for its `CREATE`); a `--database` that does
    not exist is named in the error; the `schema --table` header line escapes a break or a control character.
  - *Failing closed (the review of 720143e, four leads, each run on the servers first).* A name written with
    escapes (`U&"pg\005Fread_file"`, with `UESCAPE` too) read a file under `/tmp` past the list: such a name
    is refused outright on PostgreSQL; a quoted name is read as the server reads it (doubled quotes undone,
    case kept on PostgreSQL, folded elsewhere). A call after `ON` ran (`… join b on pg_read_file(…)`, `… on
    sleep(1)`): a table's own name is now told by the statement's shape (`INSERT INTO t (`, `CREATE TABLE t
    (`, `CREATE INDEX … ON t (`, `REFERENCES t (`), not by the word before it. `insert into t (select …)` and
    `create table … as (select …)` wrote 150 rows uncounted: every write is now counted in a transaction but a
    plain `INSERT … VALUES` (or `SET`, `DEFAULT VALUES`) with no query in it, whose rows are counted off the
    text (one bracket a row) and refused before it runs past the cap, and a `CREATE` that changes no row. A
    MyISAM table in brackets (`… join (t) …`) was said "rolled back" while its 150 changes stayed: MySQL's
    tables are read by a small parser of the table clause (`guard::factors`: names, aliases, joins and their
    conditions, index hints, partitions) that answers "not read" for brackets, a derived table or anything
    else, and a write whose tables are not all read, or one not found in `information_schema.TABLES` (names
    compared as `lower_case_table_names` says), is refused before it runs.
  - *Known limits, left as they are*: the table format draws NULL and the text `NULL` alike (JSON, CSV and TSV
    tell them apart); rows are kept before they are printed (`--max-rows 1000000` of the 1M-row table peaked at
    467 MB); a password command's standard error is printed, escaped, when it fails.

## D-148 — A time with a zone is read in the computer's zone, beside the value, never instead (K82; 2026-11-26)

The owner asked to see a time in his own zone in the value viewer when the value has a zone.

- **Only what names its offset.** A value counts when its text is a time with an offset or `Z` (`timestamptz`,
  `timetz`, a text, a JSON string), or an integer the Unix-time hint reads (UTC). A date and time without an
  offset has none, and nothing is offered: PostgreSQL's `timestamp`, MySQL's `DATETIME`, and MySQL's `TIMESTAMP`,
  which the server stores in UTC but prints in the session's zone without it (Kerno sets no `time_zone` unless the
  connection's options do, so that zone is the server's and the text cannot tell it). The type is not trusted:
  `TypeKind::Time` is `time`, `timetz` and MySQL's `TIME` (a duration) at once; the text decides.
- **Beside, never instead.** The stored text, the editor's text, Copy and the grid are unchanged. A switch under
  the value, "Times in my time zone (Europe/Paris)", off by default, kept in the settings (`local_times`), also
  in the palette and the Data menu; on, "In Europe/Paris: 2026-06-08 18:17:04.768895 +02:00" under a value, and
  under a document a list `path → time` (20 at most, then "and N more"; documents up to 1 MB are looked into).
  The switch shows only under a value that holds such a time: nowhere else would it mean anything. The kit's
  editor has no inlay text, so a time inside a document is not annotated in place.
- **The zone's rules, not today's offset.** Each instant takes the offset the zone gives at that instant (a June
  and a December date in Paris: +02:00 and +01:00). A time of day alone has no date: it takes today's offset and
  the line says "today's offset", as PostgreSQL itself does for `timetz`.
- **Two crates made direct, none added.** `chrono` (feature `clock`, no defaults) for the offsets, through its
  `Local` zone: the zone file's rules (TZif, with its rule for future years) on macOS and Linux, Windows' own rules
  for the year there. `iana-time-zone` for the zone's name (`TZ` or the `/etc/localtime` link on macOS and Linux;
  on Windows the system's zone mapped to its IANA name). Both were in `Cargo.lock` at these versions through GPUI;
  `Cargo.lock` only gains the two names under `kerno-core`. The task allowed one; the name and the rules come from
  different crates, and reading Windows' zone name without `iana-time-zone` is code of its own. If the name cannot
  be read the switch is disabled and says why; chrono alone would fall back to UTC silently.
- **chrono is unmaintained (RUSTSEC-2026-0543), by exception.** `deny.toml` fails an unmaintained crate only when
  Kerno depends on it directly; chrono now is. The advisory names no safe upgrade; its alternatives (jiff,
  `time`) are a new crate or have no zone rules. chrono is in every Kerno binary through GPUI already, and
  `kerno-core` uses only `Local`'s offset at an instant: `deny.toml` ignores the advisory with this reason. When
  GPUI drops chrono, K82 moves to jiff.
- **How each system is read.** The offsets: chrono's `Local`, on macOS and Linux the zone file `TZ` names, else
  `/etc/localtime` (TZif, its footer rule for years past its table); on Windows the system's zone rules for each
  year. The name: `TZ` when it is set (Unix; chrono reads it too, so the name and the rules agree), else
  `iana-time-zone`: macOS' system zone (`CFTimeZoneCopySystem`), Linux's `/etc/localtime` link (then
  `/etc/timezone`), Windows' zone as an IANA name (`Calendar.GetTimeZone`). On a CI runner the UI tests give their
  own zone (`LocalZone`), so they do not depend on the runner's, usually UTC.
- **The parser is Kerno's.** RFC 3339 has no `+00`, no time alone and no `+00:09:21`, PostgreSQL's spellings, so `local_time::parse` reads exactly what is listed in M12's K82 and refuses the rest
  without panicking (`24:00`, ` BC`, `infinity`, out-of-range fields; a leap second is kept as `:60`). Year 0 and
  year 9999 shown across a day keep chrono's ISO spelling (`-0001`, `+10000`).
- **Not chosen.** Converting in the session (`SET TIME ZONE`): it changes what every query returns, and Copy would
  copy something else. A setting to choose another zone: not asked here.

## D-147 — The value viewers are the kit's editor, in the SQL editor's colours (K81; 2026-11-26)

The owner asked for the data viewers to be coloured with the theme. The value panel (K17) already laid a value
out in the kit's `Editor` with its JSON highlighter; the viewer dialog drew a plain `div` on the muted surface
and the value editor a `Textarea`, which the kit does not highlight.

- **One way to draw a value.** The dialog and the value editor use the panel's editor (`viewer::value_editor`):
  the kit's tree-sitter JSON grammar, coloured by the theme's syntax tokens, the same ones the SQL editor reads,
  so a change of theme follows everywhere. No second highlighter. The dialog's editor is read only; its text can
  now be selected and copied in part (the `div` could not); Copy still copies the whole value (or the whole hex
  dump), not what the editor holds.
- **What each JSON part takes.** Strings `string`, numbers `number`, `true`/`false` `boolean`, keys `property`
  (the editor's text colour in both themes; K85 gave keys a colour of their own, D-151), punctuation the editor's
  text colour, `null` `constant`. The theme's
  `constant` was purple and is now `muted.foreground`, italic: the grid's NULL styling. No capture of the SQL
  grammar (tree-sitter-sequel) is `constant` or `property`, so the SQL editor does not change. A `punctuation`
  token was not added: the SQL editor's brackets and commas would change with it.
- **The surface.** The dialog's text drew on `muted.background`, where no test measured the syntax colours (the
  comment colour, 4.28:1 there in light). Every viewer now draws on `background`, the editor's own surface,
  where every syntax colour is tested. Ratios on it: keys 17.63 and 14.77:1 (light, dark), strings 6.26 and
  10.23, numbers and booleans 6.14 and 7.75, `null` 7.10 and 7.91, the hex view's dim level 4.89 and 5.00
  (`theme::tests::the_value_viewers_read_on_their_surface`).
- **The hex view.** Offsets and the ASCII gutter in `muted.foreground`, the bytes in the text colour, the
  gutter's unprintable bytes in `editor.line_number` (a level dimmer, still 4.5:1). The parts come from the bytes
  (`format::hex_parts`), since the dump writes a real `.` byte as it writes an unprintable one, and are painted as
  one decoration collection, again if the theme changes while the dialog is open.
- **Not highlighted.** XML and HTML: the kit has a grammar behind its `tree-sitter-html` feature, but the crate
  is not in `Cargo.lock` (no new dependency). SQL kept in a text column: guessing it from a name is too unsure.
  PostgreSQL arrays and composites: no grammar. The grid's cells: one line each, styled by type, as before.
- **Ligatures off** in every viewer: a value is shown as stored (`<=>` was drawn as one arrow in the hex
  gutter). The SQL editor keeps its setting.
- **Wrapping has a bound.** The kit's editor lays out every line of a wrapped text before its first paint:
  opening a 5 MB JSON document took 171–178 ms with the 256 kB shown wrapped, against 95–98 ms before K81 (debug
  build). Text over 64 kB (`WRAP_BYTES`) is drawn unwrapped, and the dialog's size line or the panel's status
  says "long lines are not wrapped at this size": opening is back to 95–100 ms, and the first frame and a scroll
  step are faster than before (1.5–2 ms and 4 ms against 12–15 and 19), since only the lines on screen are laid
  out. Highlighting itself costs nothing measurable on the first paint (the kit parses up to 256 kB with a 2 ms
  budget, then in the background).
- **Not chosen.** A highlighter of Kerno's own over `StyledText` in the dialog: a second highlighter, and no
  selection. Decorations over the JSON `null` literals instead of the `constant` token: more code for the same
  look, and a token keeps the panel, the dialog and the editor alike.

## D-146 — A client that ends well before the end of its input fails the run (K79; 2026-11-25)

K74's test `a_feed_that_fails_never_ends_the_child_s_input` failed on three CI runs (twice on Linux, once on
the macOS runner), never on the owner's Mac. Its second loop feeds a stand-in that reads the first part's 10
bytes and ends 0, then a part that cannot be read. On GitHub's Linux runner (K79's probe, run 45546772717, the
code of `main` with a print added) it failed 8 times in 200 alone, 28 in 200 beside the whole `tools::tests`
module, 175 in 200 beside four busy loops, every time the same way: the child had ended, its output pipes were
closed, the feed was still on its way to the next part (opening and reading are hops to Tokio's blocking pool),
and `tools::run` aborted it and returned the child's exit 0. The test was right; `run` was wrong.

- **The rule.** Once the child has ended, `run` waits for its feed, at most 2 s (`FEED_AFTER_EXIT`): with the
  child gone the feed ends at once (its next write fails) or reaches the part it cannot read, whose error then
  wins as K74's N1 wanted. Then, a child that ended **well** while some part of its input was not written whole
  (the feed counts the parts it finished) fails the run in plain words, `Error::Config`: "psql stopped reading
  before the end of /path/restore.sql and ended without an error: the rest of the script was not run." The file
  named is the part it stopped in (a text of Kerno's own, the folder restore's markers, by the file before it).
  A child that ended with a failure keeps its status: a client that stops on an ERROR (ON_ERROR_STOP) says so
  already. `Config` because the restore dialog shows it as it is; another kind would read "Nothing was run".
- **What a user could have seen.** A restore or "Execute script" said Done while the end of its file never ran,
  whenever the client stopped reading on its own and ended 0: psql's `\q` (the scan lets it through; run here:
  psql 14.25 on `kerno-postgres`, a script of `\q` followed by 2.4 MB, `Ok(exit 0)` before, the failure after);
  MariaDB's `quit` under `--sandbox` and any `quit` on a scan-only MySQL client, by the module's table (no such
  client here: not run). MySQL's 26.10 client under `--commands=OFF` takes `quit` for SQL: ERROR 1064, exit 1
  (run), not concerned.
- **The ceiling.** What the child left unread in the pipe, or read into its own buffer, is not seen: a stop
  with less than about a pipe's worth after it (64 KiB on Linux, plus the client's buffer) still ends Done
  (psql 14.25 with one statement after `\q`: `Ok(exit 0)` before and after). The whole fix is a mark the client
  must print back at the end of its input (psql `\echo`, a mysql `SELECT`, as the folder restore's
  `kerno-defined:N`), which touches the restore commands, not `run`, and has cases to decide (a mark inside COPY
  data, a `DELIMITER` left on, a quote left open, the mark in the log); or the scan could refuse `\q` and
  `quit`. Left to the owner, who chose the scan (K85, D-151): a plain script or SQL restore that stops its
  client before its end is now refused before the run, so the hole above is closed for every stop the scan
  can see. What it cannot see still ends Done when less than a pipe's worth follows it: a stop inside an
  included file (`\i`, `source`, not read), in a `\if` block (the branch may not run), or after the point
  where the scan cannot follow the client (`standard_conforming_strings` off, a `sql_mode` with
  `NO_BACKSLASH_ESCAPES` or `ANSI_QUOTES`, a delimiter too long to keep), and a server whose default
  `sql_mode` or `standard_conforming_strings` reads strings otherwise. A MySQL folder restore is not scanned
  for stops (its files are mysqldump's).
- **Not chosen.** Aborting the unfinished feed and taking it as "not fed whole" without waiting: a feed that has
  written everything but has not returned yet would fail a good restore on a loaded machine. Waiting without a
  bound: a grandchild of the client holding its input open would hold the run.

## D-145 — A backup that names its own database writes nothing there unless asked (K78; 2026-11-25)

The pass in the real app of 2026-11-25 restored a MariaDB folder backup (K63) into another database. A trigger
had been created with its database written out (`create trigger src.big_bi … on src.big …`); MariaDB keeps a
trigger's text as typed, and mysqldump wrote it so into `routines.sql`. The restore into “dst” ran `CREATE
TRIGGER src.big_bi` against the source, and failed only because the source still held it (ERROR 1359); the
views were then not loaded, and "Run the restore again" failed the same way each time.

- **Reproduced first.** `kerno-mysql/tests/folder_backup.rs`
  `a_backup_that_names_its_database_restores_nothing_into_it_by_default`, with the source's triggers dropped
  after the backup (so that no "already exists" hides the harm): on the base, the MariaDB restore into another
  database created both triggers in the source and ended "Done". MySQL 8.4 rewrites a trigger's header without
  its database (checked on the fixtures): there only bodies name the source.
- **What the manifest knows.** It names the database the backup was taken from (`Manifest::database`, written
  since K63): the restore compares it with the target, byte for byte (a name that differs only by case is
  another database on a server that tells case apart).
- **Read, not guessed.** `mysql_folder::find_naming` reads `routines.sql` and `views.sql` (64 MiB at most each,
  off the UI thread: in the wizard's `examine`, and again in `restore` before any client starts, so a task or
  a stale wizard never runs on an old reading) with K74's quote tracker, which now says what each byte is part
  of (`Quoted::walk`; `find_definition` uses it unchanged): statements are split as the mysql client splits
  them (quotes, comments, `DELIMITER` lines; `/*!…*/` is code), and in each the qualifier `src.` or
  `` `src`. `` is found in code and quoted names only. A statement whose own name (or a trigger's `ON` table) is
  qualified with the source, a `DROP` or `ALTER` of one, or `ALTER DATABASE src` (mysqldump writes it around a
  routine whose collation differs) would write into the source at the restore; a statement whose body alone
  names it acts on the source each time it runs. Names compare without case (the careful side: a false hit only
  leaves out a statement Kerno then names; a miss would write into the source).
- **Leaving out per statement, where safe.** Each statement that would write into the source is left out by its
  bytes, the client fed the rest of the file (`StdinPart` ranges, no temporary file, the user's SQL never
  rewritten), when it stands alone on its lines: its first line starts with it and its delimiter ends its last
  line (mysqldump writes each trigger, routine and event so, between `DELIMITER ;;` and `DELIMITER ;`, whose
  lines stay). Otherwise the whole file is left out, and said: a statement sharing its lines; a statement naming
  the source of a kind Kerno does not know (not CREATE / DROP / ALTER of a trigger, routine, event, view or
  database); any such statement in `views.sql` (mysqldump first writes a stand-in for each view, which would
  stay); a file that could not be read. The left-out bytes count as sent, so the progress still reaches its
  total.
- **Said, the safe way by default.** Before Start (the simple view, the wizard, the confirmation), one block:
  how many of each kind, the first three names, what they would do ("restored into “dst” as they are, they
  would be created in “src”, not in “dst”"), that Kerno leaves them out unless "Load them as written (they act
  on “src”)" is ticked, and how to have them (edit `routines.sql` and run it in “dst”, or restore into a
  database named “src”). The choice (`RestoreOptions::load_as_written`) is asked at each run, never kept in a
  task, reset for each file, and said in the confirmation; production and read-only go through the same
  confirmation as every restore. The end of the run names what was left out and why, or what was loaded into
  the source as written; bodies that only name the source are loaded and said once before and once at the end.
  After a stop, only the left-out part is said (what was to load as written may not have run).
- **The plain one-file restore** reads its first 4 KB already (K63's utf8mb4 check): the header comment
  `-- Host: … Database: src` names the database, and a `USE \`src\`;` there (`mysqldump --databases`) the one it
  selects. When either differs from the target, the wizard says so before the run, without counts: naming the
  statements means reading the whole file, minutes for a large dump. A dump made with `--skip-comments` has no
  header: nothing is said.
- **A failure after the tables** (every table and its rows in, the routines or the views failed) says so, at
  the line of the file itself (the left-out lines added back), names the statement there when it is one that
  names the source (MySQL 8.4's ERROR 1359 names no database; MariaDB's does, and its words are read too),
  says that a statement that creates what already exists stops a rerun at the same point, and that the rest can
  be run by itself once mended; never "Run the restore again" alone. A stop before the views says which of the
  backup's views the database already held (read with the tables after the stop): left as they were.
- **Two small things of the dialog.** "Save as task…" and "Save task" are disabled, with a tooltip saying why,
  whenever the settings could not be saved (they already refused on click with a notification); a folder
  restore's refused arguments now count among those reasons, as a saved task with them could never start. The
  run's log is a list of variable height (`ListState`) so that a long line wraps inside the box.
- **Limits.** A database named like one of the backup's tables or views makes `src.x` ambiguous (a database's
  table or a table's column): there a body counts only when `x` is one of the backup's tables or views, or the
  name has three parts; a column named like a table, or an alias named like the database, can still be taken for
  one (a body only: it is loaded either way, and the words may say one too many). Only MariaDB 11 and MySQL
  8.4 files written by mysqldump 26.10 were tried; `mariadb-dump`'s own files and the legacy servers were not.

**Amended after the independent review** (of 4243ce9; one blocking miss and five points, confirmed on MariaDB
11 and MySQL 8.4; fixed on top):

- **Double quotes** (M1, blocking). A trigger typed under `ANSI_QUOTES` as `create trigger "src"."t" …` is
  dumped as typed, after its `SET sql_mode = '…ANSI_QUOTES…'`, and the finder read `"src"` as a string: the
  default restore created it in the source. Now the finder follows the file's `SET sql_mode` assignments (set,
  kept in a variable, put back, `DEFAULT`; a mode it cannot read counts as having `ANSI_QUOTES`) and reads `"…"`
  as a name while `ANSI_QUOTES` (or `ANSI`) is on; in any mode, a double-quoted word just before or after a `.`
  (spaces and comments between) is a name, as a string could not stand there: when in doubt, a hit. A folder
  backup made with `--compatible=ansi` is refused since K74 (N2); an older one is read by the same rules.
  Strings are kept as words of their own, so that they never pass for a keyword or a definer.
- **A file that selects a database** (M2): `use src`, `connect src` at the start of a statement, and `\u`, `\r`
  anywhere in code make every unqualified statement after them act there. mysqldump writes none in a folder,
  so such a file was edited by hand: it is left out whole, the line named. Chosen over refusing the run: the
  tables load, and the words say what was left out. `connect` and `\r` were already refused in every file by
  the client-command check (K63); `use` in a table's file is not looked for (it would mean reading every row
  file a second time; mysqldump writes none there either).
- **A kind word as a name** (M3). The kind was the first kind word anywhere before `(`: `CREATE
  DEFINER=event@localhost TRIGGER src.x` was read as an event and its write missed. The head is now read word
  by word where each word stands: the verb, `OR REPLACE`, `ALGORITHM = …`, `DEFINER = user@host` (bare, quoted
  or `CURRENT_USER()`), `SQL SECURITY …`, `AGGREGATE`, the kind, `IF [NOT] EXISTS`, then a name; anything else
  (another kind, no name where it should be: `ALTER TABLE src.event …`) is of an unknown kind and, when it names
  the source, leaves its whole file out.
- **Case** (M4). The backup's database and the target are one database where the server folds names
  (`lower_case_table_names` 1 or 2): a restore into `SRC` of a backup of `src` leaves nothing out and says
  nothing. Where case counts, a qualifier `SRC.` is another database than `src`. The wizard passes the target
  server's rule (`RestoreOptions::names_fold`, read with the target's tables); not known, the careful side: two
  names that differ by case are two databases, and qualifiers match without case. The wizard reads the folder
  both ways once and shows the one the server's rule picks.
- **mysqldump's own `ALTER DATABASE`** (M5) around a routine whose collation is not its database's are still
  left out by default, but said for what they do: they would change the character set of “src”; the routine is
  then created with the target's own character set and collation; no advice to edit `routines.sql`.
- **Enabled events** (M6). An event whose body names the source runs against it on its schedule from the
  restore on, with no one running it. Chosen, as the review proposed: an enabled event whose body names the
  source is left out by default like a statement that writes into it (one alone on its lines, else its file),
  said before the run and at its end; a `DISABLE`d one (`DISABLE ON SLAVE` too) is loaded and said as a body.
- **Smaller points.** A rows client that stops reading before the end of its input (K79's failure) is said in
  its own words, not as "invalid connection settings" (P1); in the definitions' run that failure names the
  table whose part it stopped in (P2); "Nothing was run." follows a failure outside the tool only when no byte
  of the file had reached it; after that the tool was stopped part way and what ran is kept (P3). The driver
  test now also checks the target's view and events.

**Amended after the review's second run** (of a0f69df): a `USE` was caught only as the first word of a line;
`SELECT 1; use src`, `/* c */ use src;` and `/*!40000 USE src */;` switch the session too (checked by the
reviewer with the mysql client on MariaDB 11). Now any statement whose first word is `USE` or `CONNECT`,
wherever it stands on its line, leaves its file out whole as the `use` line does (N1). The client-command
check refuses `connect` only as a line's first word, so a `connect` after another statement on its line is
caught here. A `USE` of the target itself is not let through (N2, not taken): the file is left out all the
same, as what such a file selects later is not followed; mysqldump writes none in a folder, so only an edited
file meets it.

## D-144 — A connection opened again is a new tree; a lost tree read is read once more (K75; 2026-11-25)

The real-app pass of 2026-11-25 found the schema tree failing every read with "connection closed: the session
was closed" after the Read-only switch was used on an open connection, and Reconnect did not mend it. Reconnect,
the Read-only switch, saving an open connection and a lost connection close and open the connection in one
update; the tree learned of it only once its status read `Connecting`, and kept its closed sessions.

- **Where the fix is.** In the tree, not in each of the four ways in: the tree remembers the connection's own
  session it was read through, and a tree read through another one is read again from the databases. Not
  chosen: making the manager say "disconnected" between the two halves (every subscriber would see a connection
  closed by the user, the tree's row would close, the tabs would act as for a Disconnect), or forgetting the
  tree on `Connecting` (an automatic reconnection would then select the connection's row and take the
  selection away from where the user was, as a first connection does).
- **What the user sees.** The tree is read again from its databases, as after a Disconnect and Connect, and,
  since K77, put back where the user was (below); the tree's other choices (filters, which databases show) are
  settings and stay.
- **One more read, reads only.** A tree read whose session is closed or lost lets that session go and reads
  once more on a new one, without asking (CLAUDE.md §4 A5), and asks the manager to check the connection, as a
  query tab does. Only the tree's loads (schemas, objects, columns, extensions) read again: the confirmed
  statements of the tree go through the same function and are never run again. The list of databases is not
  read again: it always runs on a new session, so a failure there is the connection's, which the check finds.
- **The words.** `connection closed: …` is a kind of its own in `kerno_core::error::explain`, `Lost`: "The
  connection to “name” was lost." then "Reconnect it (its menu in the sidebar), then try again.", for servers
  and database files; one classification for every place that shows a connection's failure. A failure whose
  text names a cause (refused, timed out, a password) keeps that cause's words.
- **A data tab** drops a read started before its connection closed: it kept the session it was opening on the
  old connection, closed (seen in a test), or by the code, not seen, open but out of the connection's list and
  with its old settings. The administration tab does the same in a narrower window (read, not reproduced):
  left, its next read fails once and opens a new session.

**Amended by K77 (2026-11-25), after the second pass in the real app:** K75's "not chosen: keeping which
folders were open" lost the user's place at each Read-only switch. Now:

- **What is kept.** When the tree learns that the connection is opened again or lost, before its tree goes: the
  open nodes, taken from the model (not from the rows shown, which the filter cuts), each only under open ones;
  the selected row, or the one selected at the tree's last rebuild when the tree has already left the sidebar
  (a save's list change comes first); the scroll offset. Kept by connection outside the tree's browse, so a lost
  connection whose retry fails (the browse forgotten) keeps it; a Disconnect drops it: the user closed it.
- **How it comes back.** Lazily, the way an expand reads, on the new sessions: once the databases are listed and
  after each read, a node that is there opens (and is read when its children are not known), one whose parent
  is still read waits, one missing from a parent read since is gone, one under a failed read is dropped (its
  row says the failure, as today). Not chosen: reading every node again before showing the tree (a slow schema
  would hold the whole tree; a node gone would have to be told apart from one not read yet anyway), or showing
  the old tree until the new one is read (rows on closed sessions, with menus that would act on them).
- **The selected row** is selected again once its row is there, without scrolling to it, unless another row is
  selected by then; the scroll offset is put back at each change while the tree grows (the kit clamps it to the
  rows there). A click on a row ends both. A wheel scroll while it grows is overridden at the next change, a
  matter of the reads' time.
- **Only the reopenings.** Refresh and Try again read from scratch as before; the first connection selects the
  connection's row as before, except when a place is waiting to come back.

**Amended by K80 (2026-11-25), after the fourth pass in the real app:** K77's last point is reversed: a Refresh
closed every node under what it read (the connection's, a node's, the one Kerno does after a script that ended
well), where DBeaver keeps them open. Now:

- **One way to put back.** A connection's refresh (`reload`, and every caller that lists the databases again)
  takes where the user is, as a reconnection does; a node's refresh takes the open nodes under that node only,
  with the selected row and the scroll, into the same `Restore`, put back lazily by the same `advance_restore`.
  The model's own list of folders to reopen after a refresh (which reopened only folders read with their
  parent, and closed a table's columns) is removed. Not chosen: reading every open node again before showing
  the refreshed one (a slow node would hold the rest, as for K77).
- **A failed listing keeps the place.** A listing of the databases that fails or is stopped keeps what was to
  come back, without the scroll (put back at each change of the sidebar, it would fight the user while the row
  shows its failure); "Try again" or a Refresh then brings it back.
- **The selected row.** As K77: selected again once there, unless the user selected another row meanwhile. A
  node's refresh takes the row selected now, never the last one seen before (the tree is still in the sidebar),
  so a refresh with nothing selected selects nothing. The connection's menu Refresh selects the connection's
  row, as before.

## D-143 — A folder restore defines every table first, on one connection, then loads the rows side by side (K74; 2026-11-25)

The pass in the real app of 2026-11-25 restored a MySQL folder backup (K63, D-135) with "Faster" into a
database, then the same folder again into that database, now full: 1 run in 2 failed with "ERROR 1213 … at
line 22: Deadlock found when trying to get lock" on one of two tables linked by a foreign key. The message
called three tables "partly loaded"; one of them was empty, one held its old rows, and a trigger was gone.

- **The cause, measured.** Reproduced in `kerno-mysql/tests/folder_backup.rs` (a 20,000-row table with a
  trigger and a view, a parent with a UNIQUE column, a child with a foreign key to it; restored with 8 clients
  into an empty database, then again and again). Before the fix: MySQL 8.4 failed in 5 runs of 21, then 2 of 31,
  always ERROR 1213 at line 22 of the parent's or the child's file, which is that file's `DROP TABLE IF EXISTS`;
  MariaDB 11 failed in 11 of 31 with ERROR 1205 (lock wait timeout) at the same line of the parent's file; MySQL
  5.7 in none of 31. `SHOW ENGINE INNODB STATUS` showed no deadlock after a 1213: it is not InnoDB's row locks
  but the server's metadata locks, consistent with MySQL 8.0's locks that follow a foreign key to the parent
  and the child of a table being dropped or created (which 5.7 does not take). Restored into an empty database
  (each file's DROP then finds nothing), none failed in 93 runs (31 per server).
- **Dropping every table first is not enough** (tried first): MySQL 8.4 then passed 31 runs of 31, MariaDB failed
  2 of 31 with ERROR 1100 "Table 'small_b' was not locked with LOCK TABLES" in the parent's file: the child was
  created by another client between the parent's `LOCK TABLES … WRITE` and its INSERT. A table's definition
  running beside another table's load is the conflict, not the DROP alone.
- **Chosen: definitions first, one after the other, then the rows** (the task's first suggested shape; a retry
  of a file is not a fix, and running the tables linked by a foreign key one after the other would lose most of
  "Faster" on a schema where every table is linked). One `mysql` client gets, for every table in the
  manifest's order, its first file from the start to the end of its definition (the file's settings, its
  `DROP TABLE`, its `CREATE TABLE`), each followed by `SELECT 'kerno-defined:N'`, which the client prints back
  (`--unbuffered`), so Kerno knows which definitions ran also after a failure or a cancel. Then each first file
  is fed again without its definition (its settings, then its rows), N clients at once, its ranges after it, as
  before; the routines, triggers, events and views last, as before. No temporary file: the client's standard
  input is fed from parts of the files (`tools::StdinPart`). A failure in the definitions' run is said at the
  line of the table's own file.
- **Where a definition ends** is read, not guessed: from the first line starting `DROP TABLE `,
  `/*!40101 SET @saved_cs_client` or `CREATE TABLE ` to the line `/*!40101 SET character_set_client =
  @saved_cs_client */;` that mysqldump writes after a CREATE TABLE (`--skip-set-charset`, which leaves it out, is
  already refused). A file where it is not found (rows before a definition, no end line within 64 MiB; a
  `mariadb-dump` file, none tried here, that would end it otherwise) runs whole, on a client of its own
  (amended after the review, F2: first in the definitions' run): correct, only slower. Checked on files
  written by mysqldump
  26.10 from MySQL 8.4 and MariaDB 11 and 5.7.44 from 5.7 (`tests/fixtures/mysqldump/`: a partitioned table, an
  empty one, `--skip-comments`, no DROP TABLE, definitions only, `--replace`, `--insert-ignore`, a column
  comment that reads like a statement).
- **A backup of the rows only** has no definition: its files load side by side as before. A backup without
  DROP TABLE stops at the first CREATE of a table already there, before any row loads (what the wizard said
  already). A backup of the definitions only runs whole in the definitions' run. The plain one-file restore is
  not concerned: one client runs it in order.
- **What a stopped restore says is read from the database**: once every client has ended, one `mysql` client
  reads which of the backup's tables exist and which hold a row (`information_schema.TABLES`, then
  `EXISTS(SELECT 1 …)`, each read bounded to 30 s, `lock_wait_timeout` 10 s from 5.5.3). The message lists
  Loaded, Partly loaded (some of their rows), Empty now, Missing now, and "Not loaded, as they were before" for a
  table whose definition never ran; "Run the restore again: it drops each of the backup's tables and loads it
  from the start" (without DROP TABLE: drop the tables it created first). If the database cannot be read, the
  tables not finished are named as "may now be empty, partly loaded or missing", with why. A backup of the rows
  only keeps K63's words from the files' states (Kerno cannot tell its rows from those already there).
- **Said before it happens.** The wizard reads the target's tables when it opens and again after each run (the
  pass's wizard had read them while the database was empty, and Back kept that); Start waits for the read.
  With some of the backup's tables there: "A restore drops and replaces the backup's tables that “db” holds",
  then "“db” already holds 2 of the backup's 3 tables (…): each is dropped and replaced with the backup's table
  and rows; the tables only in “db” stay", and what a stopped restore leaves; the confirmation says it too
  ("dropping and replacing the backup's tables that the database holds", the same sentences), and the shown
  command says the definitions come first. Production and read-only go through the same confirmation as every
  restore. For a plain dump the wizard says that a dump with DROP TABLE statements replaces the tables it has,
  without naming them: naming them means reading the whole file, minutes for a large dump, each time it is
  chosen.
- **The Speed hint** of the MySQL backup said "with “Block writes” below" while that row shows only once
  "Faster" is ticked: unticked, it says "offered once this is ticked".
- **Cost.** The definitions now run one after the other where they ran N at once: a few milliseconds each on the
  test servers (the review measured 300 definitions one after the other: no cost seen; BENCH.md's K63 numbers
  were not taken again).

**Amended after the independent review of 2026-11-25** (two regressions against 2853007, fixed before the merge):

- **One file open at a time** (F1). The first version opened every part of the client's input before the
  child started: a restore of more than about 250 tables failed on macOS ("Too many open files"; an app
  started from Finder has 256). Now `tools::run` checks each file before the start (a missing one: nothing
  runs) and opens each part when the feed reaches it, then closes it; a part that cannot be read then kills
  the child and fails the run, never a script cut short. A definition counts as run only when its marker came
  back, even when the client exits 0. Lists of tables in a message stop at ten ("… and 15 more").
- **Quotes read, not guessed** (F2). mysqldump writes the newlines of a string as `\n` but a name's raw: a table
  or column named with a newline and the end line put the cut inside CREATE TABLE, and every run failed the
  same way. `find_definition` now follows backtick, single and double quotes (doubling and backslashes) and
  comments from the file's start, and takes a line for the definition's start or end only when it starts in
  code. A file whose definition is not found never goes into the shared definitions' run (a file cut inside a
  quote would swallow the next tables'): it runs whole, on a client of its own, after that run and before any
  rows.
- **What a cancel left** (F3): the dialog says it, as for a failure ("Cancelled: mysql was stopped. Loaded:
  none. Empty now: …"), not "what ran before it stopped is kept".
- **The client's output** (F4): Kerno reads it (the markers, the read of the database after a stop). The
  options that change it are refused for a folder restore before Start, in every spelling the client takes
  (`--table`, `--xml`, `--html`, `--vertical`, `--auto-vertical-output`, `--silent`, `--verbose`,
  `--column-type-info`, a prefix, `--loose-…`, `-t -X -H -E -s -v -m` among other letters). Stripping them
  from Kerno's own commands was not chosen: the user's other arguments (TLS, plugins) must reach every client.
- **Smaller points**: the failure is said by the client's last `ERROR …` line, not the last line it quoted (L1);
  a table found empty is "Empty now" whether or not its marker came back (L2); the definitions' bytes count in
  the progress, each byte of the folder once (L3); when the target cannot be read the wizard and the
  confirmation say one thing ("every table of the backup that exists there is dropped and replaced"), and a
  plain dump's confirmation no longer says "on top of" beside "replace"; names are compared without case only
  where the server's `lower_case_table_names` says so (L4); one entry per table of the manifest, a table
  without a file included (L5); the driver tests' guard kills only connections working in the databases the
  test named (L6).
- **Left**: L7, `--force` in the extra arguments makes `mysql` exit 0 after errors, so a file can "succeed"
  with statements that failed (as before K74, plain restore too); MariaDB's own `mariadb-dump` files not tried;
  the read of the database after a stop cannot itself be cancelled (two reads of 30 s at most, about 10 s in
  practice); `NO_BACKSLASH_ESCAPES` in the server's mode was reasoned about for the quote tracker, not run.

**Amended after the second review** (of d605bde):

- **A feed that fails keeps the client's input open until the client is killed** (N1). `feed` used to drop
  its pipe as it returned its error: the client saw the end of its input before `run` killed it, and could run
  a last statement cut short, or end with 0 so that `run`, whose `select!` was not biased, returned that status
  (a rows run whose second part could not be opened then said "Done" with an emptied table). Now the error
  comes back with the pipe, `run` kills the client and only then drops it; the `select!` is biased, the feed
  first, and a feed that failed as the client ended still wins.
- **`--compatible` refused for a folder backup** (N2): with `--compatible=ansi` mysqldump quotes names in
  double quotes, which the tracker reads with backslash escapes; a name holding `\"` and a newline could be
  cut wrong (the base failed on such a file too).
- **Options that print and stop** (N3): `--print-defaults`, `--version`/`-V`, `--help`/`-?`/`-I` make every
  MySQL / MariaDB tool exit 0 without running anything, so a restore or a backup said "Done" with nothing
  done. Refused for all of them in the shared list of the extra arguments, in every spelling.
- **Why Start cannot run, beside Start** (N4): a saved task whose arguments are refused now opened with Start
  disabled and the reason only by the field on the Settings page (in the simple view, nowhere). The reason now
  shows above the buttons wherever Start is (the simple view, the wizard's last page), as "Cannot start: …",
  for every reason `blocked()` gives.

## D-142 — The disk image's window: a layout written once by Finder and committed (K73; 2026-11-24)

The owner asked on 2026-11-16 (ROADMAP, "Limits found on the way") that the `.dmg` open on a window of its
own, and picked it for the next release. Finder keeps a folder's window (its size and bars, the icon size,
the background picture, each icon's place) in the folder's `.DS_Store`. Three ways to put that file in the
image:

- **Finder writes it at every build** (AppleScript on the mounted image, what `create-dmg` does). Not chosen:
  every build would need a Finder that answers and a shell allowed to control it. Whether a shell may
  control Finder cannot be checked without asking, and the question is a system dialog left on the screen
  until someone answers it; a local build would also open a Finder window each time. On GitHub's runner Finder answers (the whole generator takes about 10 s
  there), but it would be the one step of the release outside the script's control.
- **The file written without Finder** (the Python libraries behind `dmgbuild`, or a writer of our own). Not
  chosen: a Python package fetched on the release's path, or a few hundred lines writing two undocumented
  formats (Finder's store and the alias of the background picture).
- **Chosen: Finder writes it once, the file is committed.** `packaging/macos/make-dmg-layout.sh` mounts a
  scratch image holding the same names, `dmg-layout.applescript` arranges its window, and the `.DS_Store`
  Finder leaves is kept as `packaging/macos/dmg-window.dsstore`; the committed one was made on GitHub's
  `macos-15` runner by K73's probe workflow. `scripts/bundle-macos.sh` copies it into every image: no Finder
  at build time, the same layout from the runner and from a Mac. The generator refuses to run while a volume
  named Kerno is mounted, and gives up after two minutes with a plain message if Finder does not answer.
- **Why it stays right.** The file names `Kerno.app` and `Applications` with their places, the window, and
  the background through an alias and a bookmark that name the volume `Kerno` and the path
  `/.background/background.tiff`: nothing a build changes. Shown on the runner: images built afterwards by
  the script, each a new volume with new dates, open on the window with its background. Changing the window,
  the places or the picture's file name means running the generator again; changing the picture does not.
- **Its limit.** The picture is found through the volume's name. While another volume named Kerno is mounted
  (an older Kerno image left open), the new one mounts as "Kerno 1" and Finder looks for the picture on the
  other one: the window keeps its size and places but has no background. Seen on the owner's Mac, where an
  image of 0.1.0 was mounted; the same image under another volume name showed its background there (macOS
  27). Any layout Finder writes has this limit.
- **The picture.** `packaging/macos/dmg-background.svg`, 640 × 400: a grey-olive surface kept near a
  relative luminance of 0.18, so that Finder's labels keep about 4.5:1 whether it draws them black or white
  (in the dark appearance both were seen, on macOS 15 and 27); an arrow in lime made of the mark's parts
  (three disks and the chevron) between the two icons' places, and the lime mark below. The users' own
  Finder settings still apply on top (a tab bar or a path bar shown everywhere, file extensions shown).
  `render-background.swift` renders it with AppKit (no `rsvg-convert` on the runner or on the owner's Mac)
  into 1x and 2x PNGs, which are committed; the build joins them into a retina TIFF with `tiffutil`, part
  of macOS.
- **The volume icon** is `.VolumeIcon.icns` and the custom-icon flag on the volume's root, written as the
  `com.apple.FinderInfo` attribute with `xattr` (part of macOS; `SetFile` is a deprecated developer tool).
- **How the image is made.** `hdiutil create -srcfolder` leaves a `.DS_Store` of the source folder out and
  does not carry the root's flag, so the image is made read-write, completed while mounted out of Finder's
  sight (`-nobrowse`, so Finder never rewrites the layout), then converted to `UDZO` and verified. Each
  hdiutil step that creates, mounts, unmounts or converts keeps D-134's five tries. It adds about 8 s on the
  runner (15 s instead of 7).
- **No plain image shipped silently.** There is no fallback: a missing file stops the script, and the
  compressed image is then mounted read-only and checked as a user gets it: the layout byte for byte, the
  background, the volume icon and its flag, the app's signature, and its binary the one signed and launched
  before. Each miss fails the build with a line naming it. (A file that is not a valid store is removed from
  the volume by macOS itself; the byte check catches that too.)

## D-141 — Test data for a table: made here from a seed, exact about the table's rules (K72; 2026-11-24)

TOOL-23 of `docs/ROADMAP.md` ("Mock data generator"; the task named it TOOL-20, which is Dashboards), the
owner's pick for the next release. The AI assistant's "Generate test data…" (K53) writes what a model imagines;
this one is local, repeatable and checked against the table. DBeaver's mock data generator
(`ext.mockdata`) is not in the Community sources Kerno reads (`~/VM/refs/dbeaver` has no such plugin): nothing
was ported, `THIRD_PARTY_NOTICES.md` is unchanged, and the word lists were written for Kerno. Choices:

- **Where it is.** "Fill with test data…" in a table's menu of the tree, beside "Compare data with…" (not under
  Tools ▸, as the task said: SQLite has no Tools ▸, its client tools being absent, D-102, and `tools.rs` was
  another agent's ground tonight; Compare data is in that same group); in a data tab's menu (its tab in the
  strip, as K60); Server ▸ Tools ▸ Generate Test Data… and the palette, on the active data tab's table, else a
  notification that says where to start. It opens on a read-only connection (Open script runs nothing): only
  Insert is off there, with a line that says why. Not "Generate test data…", the task's words: that is K53's
  entry under AI ▸ of the same menu, and two entries of one name in one menu are one too many (the full
  suite's `ai_ask` test, which clicks K53's entry by its name, clicked this one). The palette's command and the
  dialog's title keep "Generate Test Data…" / "Generate test data for …"; the AI's command is "AI: Generate
  Test Data…".
- **One module in `kerno-core`** (`test_data.rs`), no trait change, no dependency. The random source is a
  counter-based SplitMix64 written there: each value is a pure function of the seed, a stream (the column, its
  NULLs, a foreign key), the row number and an attempt number. So the preview is exactly the first rows of the
  run, a batch boundary changes nothing, and changing one column's settings leaves the other columns' values as
  they were. The seed starts as six random digits (`getrandom`, already a dependency) and can be typed.
- **The guess** per column, from its type, its keys and its name: generated, identity and auto-increment
  columns are left to the server and cannot be changed (an identity written by hand would leave its sequence
  behind); a foreign key picks among the referenced table's keys; a whole-number column that is a unique key
  alone gets a sequence from the largest value there + 1; a text column named `email`, `first_name`,
  `last_name`/`surname`, `name`/`full_name`, `*phone*`, `city`, `*country*`, `url`/`website`, `username` gets
  that shape when the column holds at least the shape's usual width (else random words), `*uuid*`/`*guid*` a
  UUID; MariaDB's JSON (a long text checked by `json_valid`) JSON; otherwise the type's own kind. A column
  with a default can be left to it; a nullable column gets 10 % NULL unless it is part of a key. The settings
  of each kind are two fields (start and step, min and max, min and max length, from and to dates); its
  default range fits the type: 1 to 1,000 clamped to the type, 0.00 to 1,000.00 at the column's scale, 5 to
  40 characters within the column's length, 2020-01-01 to 2026-12-31, MySQL `YEAR` 2000 to 2030.
- **The type's bounds** are read from the type as the server prints it: the width of each integer
  (signed or unsigned; MySQL `YEAR` 1901-2155; SQLite's 64 bits), `numeric(p,s)` and `decimal(p,s)` (p up to
  38; past it, or without precision, ±10^37), `varchar(n)`/`char(n)` and MySQL `tinytext`, `binary(n)` exactly
  n, `varbinary(n)`, `bit(n)`, MySQL `TIMESTAMP` 1970-01-02 to 2038-01-18. A setting the column cannot hold is
  refused in words before a row is made, naming the column and its range.
- **Keys.** The unique sets are the primary key, the unique constraints and the unique indexes on plain
  columns without a predicate (a partial or expression index is said as a rule Kerno does not check). Before
  anything runs, the values a set can take are counted (a range's width, two booleans, the labels, the
  referenced keys, a key of several columns counted once); fewer than the rows asked is refused. While rows are
  made, each set's values are remembered and a row whose values are taken is drawn again (up to 100 times);
  text compares without case, as a `_ci` collation would. A unique text ends with a number counted from the
  table's row count + 1, so it never repeats and does not meet the rows already there; a sequence starts after
  the table's largest value. Amended by K76: every value of a unique set (UUIDs, random numbers, dates, the
  pairs of a junction table) is drawn for its row's number after the rows already in the table, so the same
  seed run twice on the same table no longer makes the first run's keys again (it did, and the server refused
  the second run).
- **Foreign keys.** The referenced table's distinct keys are read once, the first 10,000 in key order (said
  when there are more), and a row picks one; a key of several columns is picked whole. A table that references
  itself picks among the rows already there. An empty referenced table: the column is NULL when it may be,
  else refused before anything runs ("… has no rows … add rows there first").
- **What Kerno does not check**, listed under the columns: `CHECK` and exclusion constraints (with their
  text), partial or expression unique indexes; on SQLite, which lists no CHECK apart, a CHECK found in the
  table's SQL. A row that breaks one stops the insert and nothing is kept. SQLite has no enum type: a column
  held to a list by a CHECK is such a rule, left to its default or to the user's settings.
- **Values** are written by the dialect's own literal writer (`Dialect::literal`) from the server's text form:
  numbers bare, text quoted, bytes as the dialect's byte literal, booleans as `TRUE`/`FALSE`, times with
  `+00` where the type keeps a zone, arrays as PostgreSQL's array text with each element quoted, bits as a
  bit string (MySQL's `b'…'`). The lists of names, cities, countries and words were written for Kerno; mail
  addresses are on `example.com`, `.org` and `.net` (RFC 2606), phone numbers in the fictional 555-01xx range.
- **Bounds of a run.** 1 to 1,000,000 rows: Insert streams them in batches, but every row of a unique key is
  remembered to keep it unique (a few tens of megabytes at a million). "Open script" writes at most 10,000
  rows (about a megabyte or two of text; more would make the editor slow), refused beyond with Insert offered;
  it is written off the UI thread.
- **The two ways out.** "Open script" is the default button: the `INSERT` statements, 500 rows each (or about
  1 MiB of text), under a heading in comments (`compare::commented`, so a table name holding a line break
  cannot leave SQL out of its comment), in a new query tab on the table's connection, nothing run; the tab's
  own rules apply when it runs. "Insert…" goes through the confirmation every write goes through
  (`sql_confirm`, `writes: true`): the first statement with three rows and the count of the others, the
  environment's rules (production asks twice). Then one transaction on a session of its own, each batch under
  a savepoint; a batch the server refuses is tried again row by row to name the row; everything is rolled back
  and the row and the server's message shown. Cancel rolls back between batches and stops the running
  statement. Once in, the tree and an open data tab of the table are refreshed (as an import does).
- **Not in this version**: values read from a file or another table; CHECK rules read and kept; values tied
  across columns (a city of its country, an end after its start); saving the settings or a task; generated
  values for types Kerno has no kind for (geometry, ranges, `inet`, …: NULL where allowed, else refused in
  words); MySQL `TIMESTAMP` values are written as wall times in the session's zone.

**Amended by K76 (2026-11-25), after a pass in the real app:**

- **What the seed promises.** The dialog said "the same settings give the same rows"; a second run with the
  same seed inserted unique values that carried on after the rows already there ("…mo1" then "…m51"). That is
  right (a refusal would be worse), the sentence was not. It now says: the same settings give the same rows,
  except values that must be unique, which continue after the rows already in the table (the dialog, the
  script's heading, the guide). Made exact in the core: a column of a unique set draws its values for the
  row's number plus the table's row count (a sequence keeps its start, which is its setting), and only those
  columns are drawn again when a row repeats a key; every other value is the one an empty table would get.
  So on an empty table the same settings give the same rows, retries included, and on a table that holds
  them the same settings insert again.
- **The last settings per table** (connection, database, table) are kept in memory for the run of the app,
  never in the store: the rows, the seed, each column's kind, settings and NULL share. The dialog opens on
  them while the table has the same columns and each still accepts its kind, else on the guess. A setting left
  as it started takes the value it starts with now (a sequence from the largest key there now); one the user
  typed stays. New seed is the way to other rows.
- **SQLite's dates in text.** A SQLite text column whose default is a date or a time (`CURRENT_TIMESTAMP`,
  `CURRENT_DATE`, `CURRENT_TIME`, `datetime(…)`, `date(…)`, `time(…)`, a literal date) or whose name says so
  (`*_at`, `timestamp`; `*_date`, `date`; `time`) is guessed as a date and time, a date or a time of day, and
  left to its default when it has one; every SQLite text column offers those three kinds, written as SQLite's
  `CURRENT_TIMESTAMP` writes them. The default's entry keeps its K72 label, "Leave to the default"; no choice
  was added. Other engines are unchanged: their date columns have date types, and a column with a default is
  still guessed from its type there.
- **The layout** fits the window's smallest size (720 × 440): the column's name takes a fifth of a line and is
  cut first, the kind 220 points (its longest label whole), the settings what is left, NULL % 48 points; the
  body scrolls and the buttons stay in view. A disabled NULL % field is drawn as a disabled button is (the
  theme's muted background, its border at half), because the kit's disabled field looks enabled in the dark
  theme. The CHECK a note names stays the catalog's text, as the server prints it.
- **Tooltips over a dialog.** GPUI shows an element's `.tooltip(…)` after the pointer rests on it, and a click
  while it waits does not cancel it: a click on the tree's "N databases hidden" line opened the connection's
  dialog and the tooltip appeared over it, until the pointer left the line's place beneath. Kerno's tooltips
  on plain elements of the tree now come from one helper (`tip.rs`) whose view draws nothing once a dialog is
  open, and stays hidden after. It serves elements outside dialogs only (it would hide a tooltip inside one);
  the kit's buttons manage theirs. Converted: the six of the tree (`navigator/view.rs`); the other plain
  tooltips (tabs, grid cells, the status bar) open no dialog on a click and are left as they were.

**Amended by K77 (2026-11-25), after the second pass in the real app:**

- **A disabled NULL % field in dark** still read as enabled: K76's muted fill is the dialog's own colour in the
  dark theme. The request named the connection dialog's disabled fields, but that dialog has none (D-102 hides
  what does not apply); the reference taken is the kit's disabled button on the same line ("Made by the
  server"), whose text is the muted grey at half. The field's text is given that colour, which the kit's field
  dims again: fainter than the button's text (the "0" barely there in dark), on K76's fill and border, a look
  no other control has. Not chosen: the button's look exactly, which gives back K76's text, the one found too
  close to an enabled field. The other disabled fields of Kerno keep the kit's look (not part of the request).
- **A time of day by its name.** SQLite's text columns: `time`, `*_time` and `time_*` are a time of day, except
  `time_zone*`; checked first, `*_at`, `timestamp`, `datetime`, `date_time` (alone or after `_`) are a date and
  time, then `date` and `*_date` a date. Not widened to `date_*` or `timestamp_*` (`date_format` is no date).


## D-140 — The tests that failed now and then: fixed where the wrong thing happens (K71; 2026-11-24)

Seven tests failed now and then on GitHub's runners or on this Mac under load (K71). The rule taken: loop each
until it fails, read the code path, and fix the place that does the wrong thing; a test changes only when the
app was right and the test read a state before it was there. No longer timeout, no retry, no `#[ignore]`.

- **Four were the app.** A PostgreSQL `close` now counts as a cancel, so a statement whose describe step
  (where the server waits for the table's lock as it parses) was cancelled is not sent afterwards, to wait on
  the server unseen; every owner that stops work by closing its session gets it (`bridge::Stop`, the FK
  preview, the dialogs). A schema's listing on PostgreSQL leaves out the size of a table another session holds
  or asks an ACCESS EXCLUSIVE lock on, instead of waiting for it: the tree, the backup dialog and Copy tables
  no longer hang behind someone's long ALTER; the size is the only thing lost, and only while the lock lasts
  (a lock taken between the check and the size still waits: rare, marked in the code). A catalog read that
  fails because an object it listed was dropped meanwhile ("could not open relation with OID", "cache lookup
  failed") is read again, twice at most, outside a transaction block: the next snapshot no longer lists it.
  Reading a sequence's last value still waits for an `ALTER SEQUENCE` in progress: the tree keeps its Cancel
  and its 30 s bound for that, and its tests now hold such a sequence. The DBeaver import's
  preview judges what is already here from the store, which the previous import has written, not from the
  list in memory that reads it back a moment later. A run on several connections shows "Waiting for your
  confirmation" as soon as a target asks.
- **Three were the tests**, and wait now for the state they read: the update test for the new Kerno to have
  read the store; the folding test for the fold marks (the clock moved on for the kit's parse off the UI
  thread) and one click per fold, where it retried; the session owners test counts the transactions MySQL's
  SQL has open (`performance_schema`), not InnoDB's own object, which MySQL 8.4 keeps on an idle session after
  a read of `information_schema.TABLES`' sizes until that session's next statement. That one is the server's,
  not a transaction of Kerno's: in the app the connection's keep-alive (5 s) ends it; left as it is.
- **The proof is a loop, on both kinds of machine.** The probe workflow (`linux-tests-probe.yml`, on the
  branch `linux-tests` only, not merged) runs each test 30 to 100 times with a CPU hog per core on
  `ubuntu-24.04` with the containers, and the DBeaver import 100 times on `macos-15`; numbers in M12, K71.

## D-135 — A faster backup and restore for MySQL and MariaDB, and an old server's client said (K63; 2026-11-24)

A user's request relayed by the owner: PostgreSQL's backup got "Faster" in 2026.11.2 (K48, D-117), MySQL had
nothing, and the user's MySQL 5.1 database holds one table of several gigabytes. mysqldump reads with one
connection and has no parallel mode that writes a script (mysqlpump is gone from MySQL 8.4; `mariadb-dump
--parallel` needs `--tab`, files the server writes on its own disk): the parallelism is Kerno's own, with the
stock tools, on every supported version (`kerno_core::tools::mysql_folder`).

- **The folder.** One SQL file per table, `NNNN-<name>.sql` (the number keeps two names that clean to the
  same one apart, and `A` from `a` on a case-insensitive disk; the name keeps ASCII letters, digits, `_` and
  `-`), each written by its own `mysqldump` of that one table with `--skip-triggers`; a table cut into ranges
  is `NNNN-<name>.partNN.sql`, each `--where=…` and `--skip-add-locks`, the first with the table's
  definition, the others `--no-create-info`. Then `routines.sql` (`--no-create-info --no-data` with the routines, the
  triggers and, as asked, the events) and `views.sql` (the views, by one mysqldump, which orders views over
  views itself), in mysqldump's own order: a view may call a function. Last, `kerno-backup.json`: the
  manifest's format (1), the engine, the database, the server's and the client's versions, the content, the
  options, each table with its engine and files (and each range's condition), the files after the tables in
  their order. It is written only when every file is: a folder without it is an incomplete backup, which the
  restore refuses ("not a backup Kerno made"), as it refuses a manifest naming a file outside its folder.
  The triggers come with the routines, after every row is in, so none fires during the load.
- **One state, no flag**, as K48: "Faster" is `BackupFormat::Directory` with `MySqlBackup::jobs` at N (the
  machine's cores, 8 at most, shared with PostgreSQL); the wizard shows the Format ("Plain SQL" / "Folder, one
  file per table") and Jobs; a task keeps them; the way back to the simple view is not a hidden change.
  "Block writes" is the existing "Lock all tables" (`DumpMethod::LockAllTables`) of the folder backup: a global
  read lock for the whole dump, as mysqldump's own option means, held by Kerno for all the processes.
- **The ranges.** An InnoDB table of at least `RANGE_THRESHOLD` (32 MiB of `DATA_LENGTH`, measured: see
  BENCH.md) whose primary key is one integer column is cut into N ranges of equal key span between `MIN` and `MAX`, the
  first open below and the last open above: together they hold every integer once (tested as a property),
  so a row inserted during the backup below the minimum or above the maximum is in one of them. A sparse or
  skewed key gives ranges of unequal size: still correct, less gain. An empty table, a composite or
  non-integer key, or no key: one file by one process; a single very large table without such a key gains
  nothing, and the hint says so. The sizes are read with `information_schema_stats_expiry = 0` on MySQL 8.0.3
  and later, whose cached sizes would otherwise be up to a day old; InnoDB's own size estimate still lags a bulk
  load by a few seconds.
- **Inside a table, one moment; across tables, each its own** (amended after the review, F4: the first
  version let each range be its own snapshot, so a row whose key changed between two ranges' starts could be
  lost, or written twice; the owner refused that). The ranges of a table start together while Kerno's session
  holds `LOCK TABLES t READ`, released once every range's mysqldump has taken its snapshot: the signal is its
  `--verbose` line "Retrieving table structure for table", which follows its `START TRANSACTION WITH
  CONSISTENT SNAPSHOT` on every client tried (5.5 to 26.10, MariaDB's 11.8, on MySQL 5.1 to 8.4 and MariaDB
  11). Writers of that table wait for those few tens of milliseconds; 30 s without every signal releases the
  lock and fails the backup. A lock that does not come within 10 s, or is refused (no LOCK TABLES privilege),
  dumps that table whole by one process, and the log says so. Which tables are cut, by server version, engine
  and consistency, is the table of the bullet "Which tables are cut" below (amended after the second review,
  G1: the table lock gives one moment only where metadata locks exist). Across tables, each mysqldump reads at its own moment (an
  InnoDB table with `--single-transaction`, any other under `--lock-tables`): two tables are not read at the
  same instant, and the wizard says so in plain words. **"Block writes"** (off by default): Kerno's own session
  holds `FLUSH TABLES WITH READ LOCK`, taken before the catalog is read (F8, as `--lock-all-tables`), until the
  last mysqldump has ended, each mysqldump then with `--skip-lock-tables`. That session gets a long
  `wait_timeout` and a `lock_wait_timeout` of 10 s (5.5 on; Kerno's own timer on 5.1); its `CONNECTION_ID()` is
  checked every 2 s and at the end, and a lost session, another id or a failed `UNLOCK TABLES` fails the backup
  in plain words ("The lock that kept writes out was lost at 21:04:12 …") and removes the folder (F2). A lock
  that does not come within 10 s stops the start before any folder is made (F9); the confirmation names the
  statements running for 5 s or more, and says that a statement the lock waited behind can keep others waiting
  until it ends, even after Cancel. It needs RELOAD (read from `information_schema.USER_PRIVILEGES` for `CURRENT_USER()`;
  a privilege only an active MySQL 8 role gives is not seen, and the choice stays off): without it the choice
  says so and cannot be ticked, and a lock chosen in the wizard or a task refuses Start. Start shows the
  statement and asks first (a write in `sql_confirm`'s sense: twice on production), since every write of the
  whole server waits. Any end releases it: a test cancels mid-run and then writes, on 8.4 and 5.1, with
  Kerno's session still open; another writes during a run and lands only after `UNLOCK TABLES`.
- **What else each file carries.** `--set-gtid-purged=OFF` for a MySQL mysqldump from 5.6 (MariaDB's has no
  such option): on a server with GTIDs each file would set `GTID_PURGED` and the second could not; not tested
  against such a server (none in the compose file). The user's extra arguments may not set what the folder
  backup sets per file, in any spelling mysqldump takes (a prefix, a `skip-` or `loose-` form, a short letter):
  `where`, `tab`, `tables`, `no-data`, `no-create-info`, `single-transaction`, `lock-all-tables`,
  `lock-tables`, `add-locks`, `databases`, `all-databases`, `triggers`, `routines`, `events`, `xml`, `opt`,
  `set-gtid-purged` (F7; the general refusal list already covered `--result-file` / `-r`). Amended by the
  second review: see "The user's arguments" below.
- **utf8mb4** (F3). The tools talk `--default-character-set=utf8mb4` (dump, plain and folder, and the
  restore's client) when the server has it (5.5.3 on) and the client knows it (MySQL 5.5.3, MariaDB 5.5);
  accepted by 5.7.44, 26.10, 8.4.13 and MariaDB 11.8.9. Before, mysqldump 5.7 talked `utf8` and wrote a 4-byte
  character as `?` with exit 0: a fix of the plain backup too. On a server without utf8mb4 (5.1 to 5.5.2) the
  tool keeps its default: such a server holds no 4-byte character.
- **A named table that is gone** (F1): every table or view the settings name that the catalog does not hold
  stops the run before any mysqldump, each named, with what to do (pick them again); a name that differs
  only by case matches only where the server's `lower_case_table_names` says so. A panicked task of the pool
  is a failure of its file (F5); the plain backup fails on "it has no fields" too (F6).
- **Cancel and failure** stop every mysqldump (`tools::run`'s kill, every child awaited before anything is
  removed), release the lock, and remove only the folder this run made (`create_dir`: a folder already there
  is refused and never touched). "it has no fields" in a mysqldump's output is a failure even when it exits 0
  (the old client below, with `--skip-triggers`, exits 0 and writes no table).
- **A restore into a database that is not empty** is said before the run: the backup's tables it already
  holds are dropped and created again from the backup, its other tables stay (or, for a backup made without
  DROP TABLE statements, the restore stops at the first of them). Amended by the second review (G3): below;
  and by D-143 (K74): the definitions run first, one after the other, and the words say how many tables.
- **Which tables are cut** (amended after the second review, G1 and G7; the coordinator's two decisions):
  a table is cut only where every range reads one moment, otherwise it is read whole by one process.

  | Consistency | Server | InnoDB table | MyISAM, MEMORY, other | Why |
  |---|---|---|---|---|
  | Single transaction (default) | MySQL 5.5.3 and later, every MariaDB Kerno supports | cut, its ranges started under Kerno's `LOCK TABLES t READ` | whole, under `--lock-tables` | metadata locks: the table lock waits for a transaction that already wrote to `t`, and holds its COMMIT, until every range has its snapshot |
  | Single transaction | MySQL before 5.5.3 (5.1, 5.5.0 to 5.5.2) | whole, one snapshot | whole, under `--lock-tables` | no metadata locks: a transaction that already wrote to `t` can COMMIT under `LOCK TABLES t READ`, between two ranges' snapshots (a row doubled on 5.1, the reviewer's run) |
  | Block writes (`FLUSH TABLES WITH READ LOCK`) | every version | cut | cut (its ranges load one after the other) | nothing commits while the lock is held, the COMMIT of an open transaction included: every table is read at one moment, whatever its engine |
  | No locks | every version | whole | whole | the user asked for no lock at all, and a cut table needs one |

  So on 5.1 "Block writes" is what lets a large table be read on several connections, and the wizard's hint
  says so on such a server.
- **The scheduler** (G5): a table cut into N ranges starts once N processes are free (or none runs), and the
  single files behind it fill the free processes meanwhile. A second cut table waits until enough processes
  are free again, so its ranges still start together.
- **The watcher** (G4): the read lock's session is checked only once the catalog and the key bounds are read
  (Kerno sends nothing else on it meanwhile), one check at a time, never dropped half-way; a check that has
  not answered yet is no evidence: only an error or another connection's id is a lost lock. The last check
  waits 60 s: a session that does not answer by then fails the backup in words ("could not confirm …").
  Then the statement that does not answer is cancelled (the session's own `cancel()`, `KILL QUERY` from a
  connection of its own on MySQL) and `UNLOCK TABLES` sent, 10 s at most each, so that the run always ends and
  the session closes at once; closing it releases the lock in any case.
- **The user's arguments** (G2, G9, G10): the folder backup refuses, naming the argument and what it sets
  instead, the options it sets per file (`where`, `tab`, `tables`, `ignore-table`, `ignore-table-data`,
  `databases`, `all-databases`, `no-data`, `no-create-info`, `xml`, `single-transaction`, `lock-all-tables`,
  `lock-tables`, `add-locks`, `triggers`, `routines`, `events`, `set-gtid-purged`), what would undo the files'
  settings (`opt`, `compact`, `set-charset`, `add-drop-table`), the replication position (`source-data`,
  `master-data`, `dump-replica`, `dump-slave`, `apply-replica-statements`, `apply-slave-statements`,
  `include-source-host-port`, `include-master-host-port`: the folder backup does not write a replication
  position, with or without "Block writes", and each file would print its own; the plain backup is the way to
  seed a replica) and `flush-logs` (each file
  would flush the logs, and waits behind Kerno's table lock, 30 s, the reviewer's run). It takes
  `--set-gtid-purged=OFF` and `--skip-add-locks` as typed, drops `--skip-lock-tables` (it sets each file's
  locks) and reads `--skip-triggers` as the Triggers setting off. Both backups, plain and folder, refuse
  `--log-error` and `--verbose` turned off in any spelling: Kerno reads mysqldump's lines (a table it could not
  read, a range's snapshot). mysqldump 5.7.44, 26.10 and mariadb-dump 11.8 have no other option that sends
  those lines elsewhere or silences them.
- **"it has no fields"** (G6) fails a MySQL or MariaDB backup only, on mysqldump's own line ("-- Skipping dump
  data for table …, it has no fields"), not on the phrase in another line or another tool's output.
- **What a restore does to the tables already there** (G3) follows the backup's content: rows added (data
  only: a table that already holds some of them stops on a duplicate key, or ends with rows twice without a
  key), dropped and created again (all, with DROP TABLE), dropped and created again empty (definitions only,
  with DROP TABLE), or a stop at the first (no DROP TABLE). The wizard and the confirmation say it.
- **A plain backup in utf8mb4 into an older server** (G10): since F3, a backup of a 5.5.3 or later server
  starts with `SET NAMES utf8mb4`, which MySQL before 5.5.3 refuses (ERROR 1115, at the first statement). The
  restore wizard reads the file's first 4 KB: on such a server it says so before anything runs.
- **The restore.** The folder is offered by the restore as one backup (the open panel takes folders for
  MySQL too). "Faster: restore on N connections at once", off by default as PostgreSQL's: N `mysql` clients,
  one file each; a table's first file alone, then its ranges side by side when its engine at the backup
  (from the manifest) is InnoDB, one after the other otherwise (MyISAM, MEMORY: table locks); then the
  routines and the views, in order, by one client. Every file is checked for client commands before any
  client starts (the opt-in of a plain SQL file covers the folder; the refusal names the file). The faster
  loading is what mysqldump's header already sets (`UNIQUE_CHECKS=0`, `FOREIGN_KEY_CHECKS=0`, `DISABLE KEYS`
  for MyISAM): nothing that changes durability or needs SUPER (`sql_log_bin`, `innodb_flush_log_at_trx_commit`)
  was added. Measured to help: `--skip-add-locks` on the ranges (their restore 6.7 to 9.3 s against 16.3 to 29.6
  s with mysqldump's `LOCK TABLES … WRITE`, which makes the ranges of one table wait for each other).
- **A failed restore** stops (kills) the other clients, mid-file, says which table and the server's error with its line
  ("mysql failed on big 2/4: ERROR 1064 (42000) at line 38: …"), then what is loaded, partly loaded and not
  loaded, and that the routines and views did not run; what was loaded stays, as with a plain SQL file. A
  cancel says the same in the log.
- **An old server needs an old client** (the owner's "B2"). Reproduced on the legacy servers with every client
  at hand (Homebrew's 26.10 and 5.7.44; 8.4.13, MariaDB 11.8.9, 5.5 to 5.7 inside the `kerno-*` containers):
  MySQL's mysqldump 8.4 and 26.10 read no column of a 5.1 table (each table "has no fields", the file holds
  no table; exit 2 with the triggers, 0 without); MariaDB's mariadb-dump 11.8 does the same on 5.1 and fails
  on 5.5 and 5.6 (`GENERATION_EXPRESSION`) after writing a definition without its rows. These pairs, and
  only those (8.0 and MariaDB before 11.8 were not tried), are said before the run, Start refused, for the
  plain and the faster backup, with the way out: "Choose a MySQL 5.7 client (5.7.11 or later) with “Local
  client…”", naming one found that works. 5.7.11 and not "5.x": Kerno passes `--ssl-mode`, which 5.6's client
  takes only as `REQUIRED` and 5.5's does not have.
- **TLS on 5.1 and 5.5.** Those servers offer TLS 1.0 only, which the clients built with OpenSSL 3 refuse
  ("unsupported protocol"; 26.10 on 5.1 and 5.5, 5.7.44 on 5.1): a connection with "prefer" now runs every tool
  of the wizards (backup, restore, script) with `--ssl-mode=DISABLED` there, as the connection itself goes without TLS (K22). "require" and the
  "verify" modes are left as they are and fail with the tool's own message.
- **Measured** (BENCH.md, MySQL 8.4, 8 processes): the fixture's `kerno_analytics` (one table of 238 MB, cut)
  backed up in 0.81 to 0.83 s against 1.79 to 1.88 s and restored in 6.5 to 8.4 s against 14.3 to 17.1 s; eight
  tables of 30 MB (not cut) 0.98 to 1.23 s against 1.80 to 2.85 s, restored in 6.5 to 7.5 s against 14.8 to 17.2
  s; on 5.1, one run, 0.68 against 1.18 s and 3.69 against 7.20 s. The UI says no number: "Faster" and that one
  large table without a usable key is still read by one connection.
- **Not verified.** A server with GTIDs; MySQL's 8.0 clients and MariaDB's before 11.8 on the old servers; a
  connection through an SSH tunnel (each mysqldump gets its own forward, as a plain backup's tool does). A
  read-only connection may hold the read lock: its session refuses data writes (`SET SESSION TRANSACTION READ
  ONLY`), not `FLUSH TABLES WITH READ LOCK`, which writes nothing; not tested. The catalog and the lock are on
  Kerno's own session, as the connection's user, also when the tools run as another user. No pass in the real
  app; captures rendered offscreen.

## D-137 — Windows, step 3b: the test suites against real servers, and the app at work (K68; 2026-11-24)

The owner's pick "A3": the Windows preview had been launched once, never tested. This replaces "nobody has used
it" with what a runner can show; a person's use is still to come.

- **What is proved, and what is not.** GitHub's `windows-2025` runner runs `cargo test --workspace` against a
  PostgreSQL 17 and a MySQL 8.4 seeded as the `kerno-*` containers, and the packaged `kerno.exe` is driven
  there by keys for five pictures (`docs/screenshots/final/m12-windows-*.png`). Not on the runner: MariaDB, the
  SSH servers, the legacy MySQL servers (their tests skip as when a container is down), and a person.
- **The servers are the image's own**, initialised by `scripts/windows-test-servers.sh` with the containers'
  ports, role, password, options, certificates and seed: throwaway servers made for the tests, nothing
  downloaded. Two choices differ from a plain Windows install, to be the container's server: MySQL keeps
  names' case (`lower_case_table_names=2`; Windows' default 1 lowers them), and PostgreSQL's cluster is
  `en-US` (Windows' collation, which does not skip punctuation as glibc's does: the tests that relied on
  glibc's order now use names or an ICU collation that sort the same everywhere). MySQL runs as a Windows
  service: the runner stops what a step started when the step ends.
- **A finer switch than `KERNO_REQUIRE_CONTAINERS`.** `KERNO_REQUIRE_SERVERS=kerno-postgres,kerno-mysql`
  fails a test whose named server is down and lets the others skip: a server that failed to start fails the
  run instead of skipping 800 tests.
- **Windows defects fixed** (macOS and Linux unchanged): connection errors in Windows' own words (WSA codes
  10061, 11001, 11002, 11004, 10060, 10051, 10065) are told in plain words with their next step; MySQL's
  client version is the word after `Ver`, not a number of `mysql.exe`'s folder (`MySQL Server 8.4` gave 8.4.0
  for 8.4.13, and the client's own switch for client commands was left out); `--file=` and pg_restore's input
  drop `\\?\` before a drive letter (pg_dump's folder format writes `<folder>/toc.dat`, and pg_restore reads it,
  which that form refuses); the dialogs name
  `pg_dump`, not `pg_dump.exe`; Settings ▸ Passwords names Windows Credential Manager, the store `keyring`
  uses there, instead of the Secret Service.
- **A defect everywhere that Windows showed**: against a PostgreSQL server that runs on Windows, a cancel was
  reported as failed ("could not send the cancel request") although the statement stopped: that server ends
  the cancel connection with a reset, our end's FIN unread. Kerno waits for the server to close that connection
  (so that the cancel cannot hit the next statement); a reset on that read, after the request's bytes were
  written, now counts as the close, as libpq ignores that read's errors. An error before or while writing the
  request is still said. The client's system does not matter: a Kerno on macOS or Linux talking to a server on
  Windows had the same error. Worth a line in the release notes.
- **Tests made true on Windows, none weakened**: `tasklist` for a process's memory, the editor's Ctrl+Alt+Up /
  Down (the kit's Windows keys), Windows' words for a refused connection, the pipe of "another Kerno" served
  as a running one serves it, a URL handed over without its password (D-131), the port a server says for its
  own loopback, the PostgreSQL tools found where Kerno finds them. 17 tests whose stand-in client tools are
  `/bin/sh` scripts stop on Windows with a `SKIPPED` line saying so: Windows runs a client tool only as an
  `.exe`, and writing stand-ins as executables would take a compiled helper. K67's runner tests and the tests
  that use the installed client run Windows' real `pg_dump.exe`, `pg_restore.exe`, `psql.exe`,
  `mysqldump.exe` and `mysql.exe`.
- **Windows' defaults** are the Linux ones where the reason is the same: Ctrl for ⌘, Query History on
  Ctrl+Alt+E (Ctrl+Y is the text fields' Redo there too), Ctrl+Home; the kit adds cursors with Ctrl+Alt+Up /
  Down on Windows (Shift+Alt on Linux). `actions::HOST_OS` stays `Linux` on Windows: it only parses keys, the
  same for both, and the kit draws the Windows key "Win" on both.
- **Left as found**: no menu bar on Windows, as on Linux (GPUI draws none outside macOS; the toolbar and the
  palette hold every command); `actions::RECORD_RULE` calls the Windows key "Super", the Linux word.

## D-139 — Windows, step 3c: an installer for this user, and the update installed from the app (K70; 2026-11-24)

The owner's pick for the next release ("A4"): Windows gets what macOS and Linux have, an install and an update
from the app (CLAUDE.md §3 item 12), "as in the owner's other apps Recto and Vigie".

- **Inno Setup, as Recto and Vigie.** Both install on Windows with Inno Setup 6; GitHub's `windows-2025` image
  carries 6.7.1 (`C:\Program Files (x86)\Inno Setup 6\ISCC.exe`), so nothing is downloaded. One script,
  `packaging/windows/kerno.iss`, built by `scripts/bundle-windows.sh` from the zip's folder into
  `dist/Kerno-<version>-windows-x86_64-setup.exe`. WiX was not taken: an MSI per user is possible but more
  files and choices for the same result, and the owner's two apps already show Inno's path works.
- **Per user, never an administrator.** `PrivilegesRequired=lowest` without the override Recto allows, into
  `%LOCALAPPDATA%\Programs\Kerno` (`{userpf}`, fixed: the folder page is off, as Vigie's), a Start menu entry,
  an optional desktop shortcut (off), the uninstall entry under `HKCU` with the version and the publisher, the
  two licences on one page (both texts, written by the script), "Launch Kerno" at the end. Its `AppId` never
  changes: Windows knows the installed app by it. The installer and its uninstaller run with the rights of the
  user who starts them. Started by an administrator it installs into that administrator's profile, as any
  per-user installer does; Kerno itself never starts it from an elevated process (below).
- **Uninstalling keeps the data.** The uninstaller removes what the installer put (the folder, the shortcuts,
  the entry) and nothing else: Kerno's data is in `%APPDATA%\Kerno` (`directories`' roaming folder: `data` and
  `config`), saved passwords in Kerno's file there or in Credential Manager. Its last message says so when it
  runs with a window; the guide says it too.
- **Installing over a running Kerno.** Kerno holds no named mutex (Recto's and Vigie's `AppMutex`): making one
  takes `unsafe`. Instead `CloseApplications=yes` lets Windows' Restart Manager find the Kerno that uses
  `kerno.exe` and offer to close it; `RestartApplications=no`. `kerno.exe` is the first of Kerno's files replaced
  (Setup writes only its own uninstaller before it): when it cannot be (a Kerno that did not close), Setup
  stops before any other file of Kerno's changed. What Restart Manager does
  to a GPUI window, and the page that offers it, nobody has seen.
- **The update, Recto's sequence with a process instead of a mutex.** Check (unchanged), then the download of
  the installer and `SHA256SUMS` into a new folder (below), the SHA-256 checked before anything else: a
  missing line, a mismatch, an empty file delete the folder and offer the release page, as on macOS and
  Linux. Then the quit questions (open transactions, pending
  changes), the tabs and settings written, a note in the data folder (`update-pending.txt`: the version and the
  download's folder), and the installer started with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART
  /NOCLOSEAPPLICATIONS /relaunch=1 /pid=<this process> /kerno=<this kerno.exe> /LOG=<data>\update-setup.log`;
  with `TEMP` and `TMP` set to the download's own folder; Kerno quits. The installer waits for that process
  to end, however long (`OpenProcess` and `WaitForSingleObject` imported by Inno's Pascal script, not Rust
  code; a line in its log each minute), then up to 10 s for
  `{app}\kerno.exe` to be writable; another Kerno still running from there stops it before anything is
  replaced ("Another Kerno is still running from …"), it never closes one (an open transaction). Installed,
  it starts the new Kerno; not installed, it starts the Kerno that asked again (`/kerno`). At each start Kerno
  reads the note: this version or newer, the note and the download go silently; older, it says "Kerno X was
  not installed: its installer stopped before it finished … what it did is in <log>" (a notice that stays
  until closed), and the status bar offers the release page. The download stays while the installer runs
  (it reads its files from it) and goes at the next start; a note naming anything but a `kerno-update-*`
  folder of the downloads' folder removes nothing.
- **What is run is what was checked (a review finding).** On Windows a new folder gets only what its parent
  passes on (D-131), and `TEMP` may name a folder every account can write (`C:\Temp`, a RAM disk): another
  account could then swap the installer between its check and its start. So (1) the downloads go to
  `%LOCALAPPDATA%\Kerno\data\updates` (`directories`' local data folder, inside the profile, whatever
  `KERNO_DATA_DIR` says: that one is the user's choice and may be anywhere), a new `kerno-update-*` folder per
  download, removed at the next start; no such folder named by Windows means the release page; (2) right
  before the start, the installer is opened with the share mode "read" only (`OpenOptionsExt::share_mode`,
  safe std: while that handle lives nobody may write, rename or delete the file), checked again through that
  handle against the `SHA256SUMS` downloaded with it, and the handle is closed only once the installer's
  process exists (Windows opens the image for reading, which that share mode allows). A file someone else
  holds open for writing cannot be opened so: nothing runs, the release page is offered. Proved on the
  runner: from inside the start, a write and a delete of the installer are refused while it is held
  (`the_installer_is_held_shut_from_its_check_to_its_start`), and the real installer starts while held (the
  update check's cases 3 and 4). What is left: once Kerno has quit, Inno's `setup.tmp` reads its payload
  from the installer's file by path; only the user (the folder is in the profile) can swap it then. The note
  read at the next start is data, not code: written by another account (only possible with a
  `KERNO_DATA_DIR` it can write), it can make Kerno say "Kerno X.Y.Z was not installed" for a version it
  names (parsed as three numbers), with the log's path Kerno builds itself, and remove one `kerno-update-*`
  folder of the user's own downloads' folder; nothing is run from it. On macOS and Linux there is no such
  gap: the download's folder is made 0700 from its creation (`private::create_dir`, a fresh name that fails
  if it exists) in the system's temporary folder, so no other account can open, replace or rename anything
  in it; the flow there is unchanged.
- **A zip user** is updated the same way: a `kerno.exe` with `LICENSE-MIT` beside it (the zip's folder or the
  installed one) takes the installer, which installs for this user and starts the installed Kerno; the
  unpacked folder is left as it is, the user's. A bare build (`target\release\kerno.exe`) opens the release
  page.
- **Where Kerno differs from Recto.** No mutex (above); Recto refuses while another Recto window is open,
  Kerno lets the installer find it and stop; Recto writes nothing for a failed install, Kerno leaves the
  note and the installer's log and says it at the next start; Recto's network and SHA-256 are WinHTTP and
  BCrypt through `windows-sys` (`unsafe`), Kerno's are `System32\curl.exe` (K67) and `sha2`; Recto downloads
  into `%TEMP%`, Kerno into its local data folder, the installer held shut from its check to its start.
- **Elevation.** As Recto: a Kerno running with more than a standard user's rights never runs a downloaded
  installer, it opens the release page. Asking Windows takes `unsafe`, so Kerno reads
  `C:\Windows\System32\whoami.exe /groups /fo csv /nh` (one helper with K67's `curl.exe`,
  `kerno_core::tools::system_program`, only from `C:\Windows`: review V3 below; run through `System::output`,
  which starts it without a console window, K67's `no_console`) and decides by the integrity level's SID in the
  third column, never by its name, which Windows translates: Medium (`S-1-16-8192`) alone runs the installer;
  High (`S-1-16-12288`) and System (`S-1-16-16384`) open the release page (an elevated installer would run as
  the administrator, and a process of the user without those rights could swap the checked file before it
  runs); Low (`S-1-16-4096`) opens it too (a sandbox the installer could not write from); no level, two levels,
  an empty answer, a missing or failing `whoami.exe`: Kerno cannot tell, and opens the release page rather than
  run an installer. A per-user installer started from an elevated Kerno would install into whichever account is
  elevated, maybe another person's: that is what the check prevents. A machine-wide install does not exist
  (`lowest` without override); a `kerno.exe` copied by hand under `Program Files` with its licences is treated
  as a zip and gets a per-user install beside it. A per-user folder that cannot be written makes the installer
  fail: the note and the log say it at the next start.
- **An unsigned installer.** No certificate: SmartScreen says "Windows protected your PC" for a download it
  does not know, with "More info" then "Run anyway"; the guide says so (the README's line is the main
  session's). The installer Kerno downloads with `curl` carries no mark of the web, which is what SmartScreen
  looks at; whether it speaks there was not seen by anyone. The update's integrity
  rests on HTTPS to GitHub and the checksum from the same release, as on macOS and Linux: it catches
  a damaged or truncated download, not a compromised release. Signing remains the real answer.
- **How it is proved: GitHub's Windows runner** (the probe workflow of the branch `windows-installer`, not
  merged). `scripts/bundle-windows.sh` builds the zip and the installer, runs the installer silently for the
  runner's user, checks the files, the Start menu shortcut (its target) and the uninstall entry (version,
  publisher), launches the installed `kerno.exe` once (a picture), uninstalls silently and checks that the
  folder, the shortcut and the entry are gone and the data folder the launch made is still there.
  `scripts/windows-update-check.sh`, in a second job from those packages, points `github.com` at a fake release
  on its own runner (the hosts file and a self-signed certificate trusted for the step, restored by a step that
  always runs; nothing built under it is kept as a package), so Kerno's update code runs unchanged against
  `https://github.com/EvanPluchart/kerno/releases`. Its four cases: the shipped `kerno.exe`, elevated, keeps
  to the release page; a wrong `SHA256SUMS` line downloads and refuses, nothing kept, run or installed; another
  Kerno running from the install folder makes the installer stop before replacing anything, the old Kerno
  starts again and says why; and the update itself, from an installed 0.0.0 to this version with the shipped
  installer: the uninstall entry says the new version, `kerno.exe` is the shipped one byte for byte, the new
  Kerno is started, the note and the download are gone.
- **The binary that proved the update is not the shipped one.** GitHub's runner gives only an administrator
  (High: `whoami`, `runas /trustlevel` and a `/RL LIMITED` task all stay High), and nobody clicks there. The
  updating Kerno is therefore a second build with the cargo feature `test-update-without-click` (in no default,
  enabled by no other feature and by no script but the probe's, its code compiled out otherwise), which differs
  in three things: a found update is taken without the click on Update, it says it is 0.0.0, and it leaves the
  elevation check out. `scripts/bundle-windows.sh` refuses an executable that carries the feature. What it
  installs is the shipped installer unchanged; the shipped build's own refusal as administrator is case 1.
  **A standard user's update on a real Windows has been run by nobody**: the first check for the owner or a
  Windows user is to install 2026.11.x from the installer, as a standard (not elevated) user, and let it update
  to the next release from the app.
- **The release** needs the installer beside the zip: `release.yml`'s `windows` job uploads
  `dist/*-setup.exe` too, `publish` lists `Kerno-$VERSION-windows-x86_64-setup.exe` after the zip in
  `SHA256SUMS` (ten files in the draft), and `ci.yml`'s `windows-package` keeps it with the run. Without it in
  `SHA256SUMS`, a Windows Kerno refuses the update and opens the release page.

- **An independent review, and what it changed (V1 to V10).**
  - V1, the installer's own code: Inno's stub unpacks `is-*.tmp\<name>.tmp` into `TEMP` and runs it; the
    checksum and the held handle cover `setup.exe` only. The installer is now started with `TEMP` and `TMP`
    set to the download's private folder in the profile, for its process only (`Runner::start_with_temp`);
    the runner's log of a real update shows "Created protected temporary directory: …\kerno-update-…\is-….tmp"
    (before: `C:\Users\…\AppData\Local\Temp\is-….tmp`, an earlier run's log).
  - V2, `scripts/bundle-windows.sh`'s install check could open a developer's real data (`KERNO_DATA_DIR`
    inherited by the installed Kerno's launch). It now runs only on GitHub's runners or with
    `KERNO_INSTALL_CHECK=1` (elsewhere one line says it was skipped), and `scripts/windows-install-guard.sh`
    refuses it when `KERNO_DATA_DIR` is set, when `%APPDATA%\Kerno`, `%LOCALAPPDATA%\Kerno` or the install
    folder exists, when the uninstall entry exists or cannot be read, or when a `kerno.exe` runs; a failure
    uninstalls only what that run installed. Each refusal is made on the runner and seen refused.
  - V3, `SystemRoot`: a process of the same user can set it for the user's next programs, and a Kerno then
    started as administrator would run its `whoami.exe` (which answers "Medium") and, three seconds later,
    its `curl.exe`, elevated. Every program Windows ships is now taken only from `C:\Windows\System32`, and
    only when `SystemRoot` is exactly `C:\Windows` (any case, a trailing separator ignored):
    `kerno_core::tools::system_program(system_root, relative)` and `windows_program(relative)`. Anything
    else means no update check (silent, as offline) and Update opens the release page. A Windows installed
    elsewhere than `C:\Windows` (rare) gets no update from the app: the release page has it.
  - V4, leftovers: at each start on Windows every `kerno-update-*` folder of the downloads folder that is
    not in use goes (a failed install's, a declined download's); one still held by a running installer is
    tried again a minute later. The uninstaller removes `%LOCALAPPDATA%\Kerno\data\updates` too.
  - V5, offered again: a failed install said at a start is not offered again by the dialog in that run (the
    status bar item and "Check for updates" still do). A copy unpacked from the zip that finds Kerno
    installed in the profile at the version found (the uninstall entry's `DisplayVersion` through `reg.exe`,
    the installed `kerno.exe` in `%LOCALAPPDATA%\Programs\Kerno`) says "Kerno X is installed in your
    profile: start that one" with a Start it button, instead of installing it again.
  - V6, paths with a space and an accent: the update that fails and the one that succeeds are run on the
    runner with the install folder, the data folder and the downloads folder under "Jean Dupont Élodie"
    (the install folder by `/DIR=` at the first install of 0.0.0 only, which the update keeps; the downloads
    folder by `KERNO_TEST_DOWNLOADS_DIR`, read by the test build only). The installer used to give up after
    30 s of waiting for the Kerno that asked, then started it again while it was still quitting; it now
    waits as long as that Kerno takes (it has decided to quit; a Kerno hung there is ended by the user, and
    the update then goes on). Proved with a process that lives 45 s.
  - V7, what is left after the handle: the handle is released once the installer's process exists, before
    Inno's `setup.tmp` reads the payload from `setup.exe` by path; only the same user can replace it then
    (the folder is in the profile). The real answer is a signed installer.
  - V8, the release workflows: the main session's.
  - V9, the packaging refusal of the test build no longer rests on a log string alone: a test build's
    `--version` says `kerno <version>+test-update-without-click` (a unit test asserts it), which
    `scripts/bundle-windows.sh` refuses; the string check stays as a second one.
  - V10, a failure half-way through the copy: Inno does not put back the files it already replaced.
    `kerno.exe` is replaced first, so a failure on it leaves the old Kerno whole; a failure on a later file
    (disk full) leaves the new `kerno.exe` with some older documents, and the uninstall entry still at the
    old version. The new Kerno starts (the installer's `[Run]` does not run then: the old one is started
    again by `/kerno`, which is now the new `kerno.exe`) and, being that version, says nothing. Not
    observed: no test fills a disk.
  - On every system now: an update failure notice stays until closed (said at a start, it must not go
    before it is read); the release page clause "or Kerno running as administrator" shows on Windows only;
    the note of a Windows update is read only on Windows.
- **The second review (W1 to W4).**
  - W1, the `TEMP` the installer hands on: the Kerno it starts (the new one, or the old one again)
    inherited the installer's `TEMP` and `TMP`, the update's folder, which that Kerno then removes at its
    start, so its temporary files (the XLSX export's, every program it starts) would have had no folder
    for the whole session. Kerno now passes its own two in `KERNO_SETUP_TEMP` and `KERNO_SETUP_TMP`
    (`update::setup_env`; an unset or empty one is passed as absent), and `kerno.iss` puts them back with
    `SetEnvironmentVariableW` at `InitializeSetup`, after its stub has unpacked into the update's folder
    (V1 holds) and before anything starts Kerno; an absent one is removed, not set empty. Every Kerno logs
    its two at start ("temporary folders at start: TEMP=[…] TMP=[…]"); on the runner, in the failed
    update and in the successful one, the Kerno that asked and the Kerno the installer started logged the
    same, the user's, and a file can be made in that folder after the update's folder is gone.
  - W2, a sweep per user, not per Kerno: a folder is named `kerno-update-<pid>-<time>` by the Kerno that
    downloads into it; the sweep leaves it while `<pid>` is a running `kerno.exe` (`tasklist /fi "PID eq
    <pid>" /fo csv /nh`, from `C:\Windows\System32` only; this process counts as running; no answer from
    `tasklist` counts as running, so the folder stays). A pid reused by another program: the folder goes,
    rightly (its Kerno is gone). A pid reused by another `kerno.exe`: the folder stays until that one
    ends, then the next start removes it. Unit tests of the rule and of `tasklist`'s answer.
  - W3, no limit to the wait: the installer now waits up to 600 s (`/wait=<seconds>`) for the Kerno that
    asked; past that it installs nothing, writes "Kerno did not quit within 600 seconds: nothing was
    installed" in its log, does not start that Kerno a second time, and exits. Kerno's note stays, so
    that Kerno, once ended and started again, says the update was not installed and where the log is.
    On the runner with `/wait=20` and a process that lives 45 s.
  - W4, the failure notice ended "its release page has it": it now ends "Nothing was changed. You can
    download it from its release page: click “Release page” in the status bar."
  - X1, X2 (its last look): a timed check that finds the very version that failed leaves the item on
    "Release page", as the notice says (on every system: before, it went back to "Update" and offered the
    same failure again); a check asked for offers it again and closes the notice. A download folder older
    than 7 days goes whatever `tasklist` says, unless it is this process's.

## D-138 — Windows: the tunnel through the system's OpenSSH (K69; 2026-11-24)

The owner's pick "A5": on Windows a connection tunnels through `ssh.exe` as it does through `ssh` on macOS and
Linux since J2 (D-056). An independent review of the first version found twelve points (K69's R1 to R12 in
`docs/plans/M12.md`), its second reading seven more (S1 to S7), the runner two more (a chain's last `ssh.exe`,
a profile named with "É"); this is the decision as it stands after them.

**The security model, in one table.**

| What | How it is decided | Who can reach it / what proves it |
|---|---|---|
| The `ssh.exe` run | `C:\Windows\System32\OpenSSH\ssh.exe` when `SystemRoot` is exactly `C:\Windows`, then `C:\Program Files\OpenSSH\ssh.exe` when `ProgramFiles` is exactly `C:\Program Files` (`tools::system_program`, `openssh::installed_ssh`); never `PATH`. A jump host's `ssh.exe` is started by `ssh.exe` itself (`-J`): Windows' OpenSSH writes it as `"<argv[0]>" … -F <file> -W … <jump>`, `argv[0]` quoted (its `ssh.c`, the `WINDOWS` branch; the fall-back to a plain `ssh` is left out there), and `argv[0]` is the absolute path Kerno started (Rust writes the program as given) | Folders only administrators change; a value a process of the user's set (before Kerno is started as administrator) is not followed. A Windows installed elsewhere than `C:\Windows` gets no system OpenSSH ("Windows' OpenSSH client is not installed…", the built-in client). On the runner every `ssh.exe` of a tunnel, through a chain of two jump hosts and from a copy of OpenSSH under a folder with a space, is the chosen file by `Win32_Process.ExecutablePath`, each reading the tunnel's `-F` (S1) |
| The stream to PostgreSQL | One `ssh.exe -W host:port` per stream, its standard input and output | Nothing listens on the computer |
| The stream to MySQL/MariaDB, and the client tools (`pg_dump.exe`, `mysqldump.exe`, …) | `Tunnel::forward_once`: a loopback port that admits one connection, then the stream above | Any local account can connect to that port in the moment between Kerno opening it and the driver connecting (`ssh.rs`, unchanged since v1); the database's own login is still needed. `mysql_async` dials an address and takes no stream, and a tool is a separate program: neither can take the pipes |
| The tunnel's private folder | `AppPaths::local_data_dir()\ssh\kerno-ssh-<12 hex>` (`%LOCALAPPDATA%\Kerno\data\ssh`, in the profile), whatever `TEMP` and `KERNO_DATA_DIR` say; removed at the tunnel's end | The profile's access list: the user, SYSTEM, the administrators. Kerno holds its two files open with `FILE_SHARE_READ` while the tunnel lives: others may read them, not write or delete them |
| Its `config` (`-F`) | Kerno's own: `LogLevel INFO`, no password, no keyboard-interactive, `BatchMode no`, then `Include` of the user's file and the system's | `ssh.exe` runs in the folder's parent with `-F kerno-ssh-…/config`: OpenSSH writes `-F` unquoted in a jump host's command, and that relative path has no space whatever the profile's name |
| The questions (`SSH_ASKPASS`) | Kerno itself (`kerno.exe`, a windowed program), `SSH_ASKPASS_REQUIRE=force`, its path spelled in ASCII (relative to where `ssh.exe` runs when the profile's name has another letter; see below) | Over a named pipe (random name, local peers only, first instance) whose two ends prove they read the token in the folder's `ask` file (the running instance's handshake, D-131) before a byte crosses. The environment carries the file's path and the asking `ssh`'s number, never the token or the passphrase |
| Another account and the pipe | Each peer in a task of its own, at most 8 at once, the next one waiting its turn; a peer's nonce waited for 1 s, the whole exchange 10 s (the same on the instance's pipe, S2, which takes a place in a branch of its own so that its lines are read meanwhile, T5) | It can open the pipe for reading (a pipe's default access list) and take the 8 places a second at a time: a proved peer waits about a second, never dropped. It can neither receive the passphrase nor answer the helper (no proof) |
| The passphrase | From the secret store; tried on the key file first (`passphrase_opens`, ssh-key's `decrypt`) | Never in an argument, the environment or a log. Answered only while the asking `ssh` is still logging in: once its login line is seen, its later questions are refused. Kept in memory for the tunnel's life (each `ssh.exe` asks again) |
| A file named by a connection or a task | `local_path::resolve`: `~\` put under the home, then an allow-list: a drive's absolute path or `~\…`, no further `:`, no device name (`CON`, `NUL`, `COM1`…), no NUL | Checked where it is used: the three drivers' connect (TLS files, the SQLite database), the tools' TLS options and a task's output folder, backup file and script, the MySQL folder backup's folder (before it is made or its manifest read), both SSH clients' key, `ssh.exe`'s `-i` and `IdentityAgent` (a pipe of this computer), the password command's program, the `Include`s Kerno reads to list aliases; the dialog, the backup wizard (`~\` expanded before the folder is judged, S4) and the imports say it early |

**The forward.** A loopback `-L` would keep the shape of `openssh/unix.rs` (one login for every session) but
open a port every local account can reach while the tunnel is up, that a squatter can take between Kerno
picking it and `ssh` binding it, and whose readiness could only be checked by connecting to it. So each stream
is its own `ssh -W`. The price, said in the guide: one SSH login per session and per cancelled query (a jump
host doubles it), and each stream holds one `ssh.exe` and two blocking threads of the runtime (tokio 1.54
reads a child's pipes through its blocking pool, `process/windows.rs`). `Tunnel` and the drivers are
unchanged: `Forward::connect` returns a stream or an `SshError` on both systems.

**Knowing a stream is up.** `-o LogLevel=VERBOSE` on the outer `ssh.exe` only, which then prints OpenSSH's
login line, matched in its exact shapes (`Authenticated to <host> ([<address>]:<port>) using "<method>".`, or
`(via proxy)` behind a jump host; `openssh::is_login_line`). A server's banner can still print that very text:
the stream is then taken as up before the login ends; with the questions stopped once up, the server can only
make its own login fail, which it could anyway, and no secret moves. Until then a stream is not handed out,
and an `ssh.exe` that exits is explained from its messages and its own questions as on Unix
(`openssh::failure`). After it, a forward the server cannot open says nothing on Windows: Windows' OpenSSH
server takes it, then closes it, and `ssh -W` ends without a word (seen on the runner). A stream whose reader
sees its end before the database sent a byte (a database always speaks first or answers a login) counts as a
refused forward ("the SSH server closed the way to host:port before the database said anything"), which
`Connector::session` turns into `SshError::Forward`. `Forward::start` logs in once and keeps that stream 5 s
for the first connection (a timer retires it; a server closes a connection that says nothing: MySQL after
10 s), unless a forward failed since. `is_closed` is always false: no `ssh.exe` stands for the tunnel.

**The passphrase, per `ssh`.** Windows' std has no parent id, so the helper names the `ssh` that asks by the
number Kerno gave it (`KERNO_ASKPASS_SPAWN`); questions and what they told are kept per `ssh`
(`Observed`, R9). A passphrase Kerno verified on the key file answers every question for that key (a jump
host's `ssh` asks on its own); one it could not try (a PEM or PKCS#8 key) is given once per hop of a stream
(its `ssh` and one per jump host of the field: the jump host's `ssh` inherits the stream's number), and a
question beyond that says "the passphrase is wrong" (R8, S5). Limit: a jump host the user's config adds
(`ProxyJump` there, not in the field) is not counted, and a PEM key used on that hop too is then said wrong.
The key the question names is compared with `\` and `/` alike and ASCII case folded on Windows (S6:
`~/.ssh/id` expands to `C:\Users\x/.ssh/id`, and a jump host's `IdentityFile` may use either), exactly on
Unix.

**Too old.** An `ssh.exe` before 8.4 ignores `SSH_ASKPASS_REQUIRE` (8.4's release notes, as recalled): when
it fails and none of its questions reached Kerno, the failure says "This OpenSSH is too old to ask Kerno for a
passphrase: load the key in the agent, or use the built-in client" (`error::explain` tells it on Windows
only). Not proved end to end: the runner has 9.5, and an older `ssh.exe` could not be had without an unpinned
download. Windows 10 shipped 7.7 and later 8.1, as recalled.

**Every `ssh.exe` goes.** A jump host's `ssh.exe` outlived its parent on the runner (Windows stops no child
with its parent). With a chain of two jump hosts the innermost `ssh.exe` stayed, holding its connection to
the first jump host (seen on the runner, and again with the tree read whole first): a dropped stream closed
its pipes at once, the stream's `ssh.exe` saw its input end and left by itself, stopping only its own jump
host's `ssh.exe` (`TerminateProcess`, which leaves that one no time to stop its own); the innermost was then
under nothing. So a stream's pipes stay open until its tree is stopped (`Tree` holds them), and the tree is
read whole first, while every hop lives: System32's PowerShell lists the `ssh.exe` processes with their parent
and start time (`Get-CimInstance Win32_Process`), and the tree is every process whose parent is in it and that
started after that parent (Windows keeps a dead parent's id, which a later process may get; `openssh::tree`);
then System32's `taskkill /T /F` stops each, at a stream's drop, a failed start and a cancelled one (a second
of PowerShell, off the UI thread), and the pipes close. Any depth: a chain of three jump hosts is tested. The pids of the trees not stopped yet are listed (only while Kerno holds their handles, so no pid is
reused meanwhile), and the app's quit lists once and stops them all, waiting (`openssh::stop_all`, the list
locked across its kills, a stream's handle dropped under the same lock: S3). A middle hop that died on its own
before the stream ends leaves its own children out of the listing's tree. The listing and each `taskkill`
are given 5 s, then stopped (T2): a hung WMI service costs the quit 5 s, and the roots are stopped without the
listing, by `taskkill /T` alone. Kerno holds no handle on the hops, only on each stream's own `ssh.exe`: a
hop's pid that ended and was given to another process between the listing and its `taskkill` (a second at
most) would be stopped with it (T3, left: the window is that of `taskkill /T` itself). A crash stops nothing:
without a job object (it needs `unsafe`) the `ssh.exe` of the open sessions stay until their server closes
them or the user logs out, visible in Task Manager.

**A profile named with a letter beyond ASCII.** Windows' OpenSSH reads `SSH_ASKPASS` with the C runtime's
`getenv` (the ANSI code page) and starts it as UTF-8 (`posix_spawnp`, `CreateProcessW`), so a helper under
`C:\Users\Élodie\…` named no file: `CreateProcessW failed error:2`, then "Permission denied" (seen on the
runner, with the console helper and with the release `kerno.exe`). Only that variable: the command line
(`-i`, `-F`), the `Include`d files and `KERNO_ASKPASS` (read by Kerno from the wide environment) take any
letter. Kerno gives the helper's path as it is when it is ASCII; else relative to the folder `ssh.exe` runs in
(the tunnels' folder, which every hop inherits), which climbs out of the profile with `..`: an install in
`%LOCALAPPDATA%\Programs\Kerno` beside `%LOCALAPPDATA%\Kerno` is `..\..\..\Programs\Kerno\kerno.exe`
(`openssh::askpass_spelling`). When no ASCII spelling exists (the helper's own folders below the common one
have such a letter, or another drive), the tunnel still runs (an agent and a recorded host key ask nothing),
and a failure begins "Windows' OpenSSH cannot start Kerno's helper from a folder whose name has the letter
“É”.", with the next step: the agent (`ssh-add`), the built-in client, or a folder with plain letters. Nothing
is copied elsewhere (a folder other accounts can write would let them replace the helper).

**Which file a relative spelling starts (T1).** `CreateProcessW` without an application name looks for a
name that has no folder in it in the starting program's own folder first, then the current one (its
documentation, "If the file name does not contain a directory path…"); a third reading asked whether a name
such as `..\..\..\Programs\Kerno\kerno.exe` goes the same way, which from `C:\Windows\System32\OpenSSH` would
end at `C:\Programs\Kerno\kerno.exe`, a folder any account may make. Settled on the runner, not by reading
(`a_relative_helper_is_never_taken_from_ssh_exe_s_folder`): a copy of OpenSSH three folders deep, a working
helper planted at `<that copy's folder>\<the spelling>`, the real one absent: the login fails at
`CreateProcessW failed error:2` and the planted one never runs, for both shapes Kerno makes (`..\…` and `.\…`);
with the real one in place, under the folder `ssh.exe` runs in, it answers. So such a name is resolved
against the current folder only. The documentation found says it only for a name with no folder at all, so
the runner's test, not a page, is the proof of this rule; it runs at every push of the probe. Kerno therefore never gives a relative spelling that does not begin with `.\` or `..\` (a name like
`Kerno\kerno.exe` would be searched in `ssh.exe`'s folder first), and the test stays as the proof.

**Files of another computer.** On Windows a path such as `\\host\share\x` (any spelling: `//host`, `\/host`,
`\\?\UNC\…`, `\??\…`, a device path) is opened over SMB with the user's Windows credentials, by Kerno or by a
program it hands the path to. The allow-list above refuses too a rooted path without a drive (`\Users\…`, or a
macOS path from an export): when Kerno's working folder is a share, `\foo` names that share. A link on the
local disk that leads to a share is the machine owner's own doing and is followed. **A limit a user may hit**:
a SQLite database on a share is refused by its network name; mapping the share to a drive letter (which logs
in once, by the user's hand) makes it a drive path that passes. An imported task's files are shown in the
import's preview on every system ("Restores … into “shop”"): a task that restores a file of the sender's
choosing deserves a look before it is saved.

**What an imported connection can make `ssh.exe` do**: its host, user and jump hosts are `safe_ssh_word`s (K58,
unchanged); its key file (`-i`) and agent (`-o IdentityAgent=`) pass the checks above; `-F` is the tunnel's own
file; `UserKnownHostsFile`, `ProxyCommand` and the user's config are the user's, never a connection's.

**Not on Windows**: Pageant (PuTTY's agent; Windows' OpenSSH agent and 1Password's take its place);
ControlMaster (nothing relies on it). Not verified: whether a jump host's `ssh.exe` (started by `ssh.exe`, not
by Kerno, which sets `CREATE_NO_WINDOW` on its own) shows a console window on a person's screen.

**macOS and Linux.** Unchanged in behaviour: `openssh/unix.rs`'s shared parts moved to `openssh.rs`,
`tunnel_args` gives the same arguments (`Via::Socket`), the checks above are Windows-only at their call sites
or inside the functions; the too-old line is told on Windows only. The home is K67's `home::dir()`.

**Amended 2026-11-25, after the first run of the whole workspace's tests on Windows with K69 in.** The
allow-list refused `\\?\C:\…`, the spelling Windows gives a path made canonical: twelve UI tests that hand
the app such a path failed there, and so would any path Kerno or another program made canonical before
giving it. That spelling can only name a drive: it is accepted, in that exact form only (backslashes, then a
drive's absolute path, the same checks on the rest: no `:`, no device name), and `\\?\UNC\…`, a volume, a
device, `\\?\` twice and `//?/` stay refused. Unit-tested on every system; the Windows job of the CI is the
proof of the twelve.

## D-170 — SQL Server: a `sql_variant` value is never written or filtered as text (K88; 2026-11-30)

D-160's open values, answered under the owner's delegation (he can veto): **refuse filters and edits on
`sql_variant`; say the code-page fact in the guide.**

- **One predicate, in the dialect.** `Dialect::opaque_values(type_name)` (None by default; SQL Server's
  `sql_variant`) says why a column's values cannot be written back or compared as text. `edits::kept_type`
  refuses a text or bytes value there (NULL, the default and an SQL expression go through) and is called by
  every writer of a literal: pending edits' values and the values a row is found by (its key, or a keyless
  row's), Generate SQL ▸ SELECT … IN, a filter condition with a value (every operator but `IS [NOT] NULL`),
  and CSV import into an existing table. The grid asks the same predicate (`Grid::own_type`): Edit cell, Edit
  in value panel, Paste, Copy from row above/below, Filter by this value, Exclude, the Filter ▸ operators,
  Distinct values and Copy as ▸ SQL INSERT are greyed "(value keeps its own type)"; the cell editor does not
  open (the value viewer shows the value, the value panel is read-only with the sentence); a paste skips
  the column. Nothing is sent: the refusals come before any statement is written.
- **Not greyed, refused when used**: Duplicate row and Generate SQL ▸ INSERT / UPDATE / DELETE / SELECT by
  key, which go through `edit_statements` (the error names the column); a row whose `sql_variant` is NULL
  still duplicates. Test data already makes nothing but NULL or the default for a type it does not know.
- **Proved** on `kerno-mssql`: `ui_tests::mssql::a_sql_variant_value_is_never_written_or_filtered_as_text`
  (an `int`, a `datetime2`, a `varbinary`, a `uniqueidentifier`; their `BaseType` unchanged after typing,
  pasting, Copy as INSERT, Filter by this value; Set NULL applied; a `sql_variant` key's row never written)
  — seen failing with `kept_type` never refusing (the filter was sent) and with `Grid::own_type` always
  `None` (the entries not greyed); `kerno-mssql` `a_sql_variant_value_is_never_written_or_compared_as_text`;
  `query::grid::tests::other_engines_values_still_filter_and_edit` (`jsonb`, `json`, Oracle `NUMBER`).
- **Not done**: the copy to another connection is not checked; the query tab's "Filter by this value" on
  a result, run from the palette (its menu entry is greyed), is refused by the core and then silently not
  applied; the CSV import's refusal and Copy as INSERT from the palette (refused, logged, no notice) have no
  test of their own.

## D-171 — Redis and Valkey, part R3: the command console, on sessions that still only read (K90; 2026-12-01)

The plan's R3 (M13 ▸ Redis ▸ Parts, sketch B), wave 1 of "From preview to complete". Every session of a Redis
connection is still opened read-only (`Connections::connect`, untouched: R4 lifts it behind its asks). Every fact
below was asked of `kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0) by `ui_tests/redis.rs`.

- **A tab, its own connection.** `OpenTab::RedisConsole` (`redis/console.rs`), one per connection and database,
  on `KeyValue::console(db)`, opened on the first line run and closed with the tab (off the UI thread), or when
  the connection is closed or opened again (the console of the old session is closed; the next line opens one
  on the new session). The database picker opens a new console connection on the other database and closes
  the old one; Kerno never sends `SELECT` (proved: `CLIENT INFO` says `db=2`, the recorder has no `SELECT`).
  Entry points: a database's menu **New console** (no longer greyed), the toolbar's `Item::NewConsole` and the
  palette's `new_redis_console` (both shown for a Redis connection only; the SQL ones stay hidden there), and
  Cmd+T on a Redis connection (it said "no SQL editor"; `NO_SQL_EDITOR` is gone); the macOS menu bar's File ▸
  New Console, which on a SQL connection says to choose a Redis one. The palette and toolbar of a
  SQL connection are unchanged (`sql_surfaces_are_hidden_for_a_redis_connection`, and the toolbar, palette, tabs
  and query-tab UI suites).
- **The door, widened.** `Reader::open_console` returns `redis::ConsoleDoor`, which classifies every command on
  the server's table as read-only (whatever the session says) before any byte is sent: a read or a
  connection-local command runs; what the table makes ask (`EVAL_RO`, `EVALSHA_RO`, `FCALL_RO`, `KEYS`, `SORT_RO`)
  runs only once the user said yes in `sql_confirm` (the command shown, `writes: false`); anything else is
  refused. Two locks as before: the driver's console classifies again on its own read-only flag. The door test
  now also fails when a file outside `redis/mod.rs` names the core's `Console` (imported across lines too),
  `dyn Console` or `.console(` (seen failing with a comment naming `.console(` in `console.rs`). The recorder
  keeps a confirmed send as `Sent::Confirmed`, and `the_preview_sends_nothing_but_reads` accepts one only when
  the table makes it ask (seen failing with the door letting everything through).
- **Refusals in the classifier's words.** "Not sent: SET can change keys, the server or other clients, so this
  read-only connection does not send it (Kerno's own list, …). This version of Kerno only reads on Redis and
  Valkey: editing keys and commands that write are not in it." The second sentence is added only when it is the
  reason: `AUTH`, `RESET`, `SELECT`, `CLIENT REPLY`, `MONITOR`, the subscribe commands are refused on every
  connection, said alone. `BLPOP` and the other pops are on Kerno's list of writers (they remove what they
  return): refused here, their Stop is R4's (the plan's `a_blocking_command_is_stopped` on `BLPOP` is moved).
  `KEYS` is refused before any dialog where the environment asks twice before a write (the built-in production,
  or a user's environment with that rule), with "use the tree's filter, which scans"; an environment that
  confirms every run asks once before each run of the console.
- **The line editor.** One command per line, split by `keyvalue::cli_split` (redis-cli's quoting, `\xHH`),
  arguments sent as bytes, never text spliced into a command. Run line (Cmd+Enter: the cursor's line or the
  lines of the selection), Run all (Cmd+Shift+Enter), stop at the first failure unless "Continue on error"; a
  no to an ask ends the run. The command word of each line is tinted (a fill decoration, the editor's text kept
  as typed; set again on every change, a text set from outside included). Completion: command names with their
  arguments and summary, a container's subcommands, from `COMMAND DOCS` read once per session (through the
  reader, connection-local; cached by connection and session; a server without it completes the table's names only), and key
  names the tree has read in that database (`Database::names`), offered only where the table's key positions say
  a key goes; never a `KEYS` or a `SCAN` of its own. The line under the editor gives the cursor's command and its
  arguments.
- **Replies.** A tree of `RespValue` (`console::rows`): every RESP3 kind with its type and count, a map's key as
  the row's prefix, `inf`/`-inf`/`nan`, big numbers, verbatim texts one line a row, pushes, attributes, errors
  inside a reply in red; depth 0 and 1 open; the first 100 children of a node, then "Show 100 more (N not
  shown)"; a string's first 512 bytes, shown as the key browser shows bytes, then "N bytes not shown: copy it to
  get it whole". The reply itself is received whole by the crate (a 512 MB string is in memory, never laid out).
  Right-click copies a node as text, JSON (non-UTF-8 strings escaped, `inf` as text) or redis-cli arguments
  that read back as the same bytes. Each block has its time; Clear; newest at the bottom. An error reply shows
  the server's message and `error::explain`'s reading; for `NOPERM` the console gives its own next step
  (explain's speaks of connecting).
- **Stop** (Cmd+., the button shown while `ConsoleDoor::is_running`): no line after the one in flight, and
  `Console::stop`'s outcome said under its block: released (`XREAD BLOCK 0` as `kerno`), the connection closed
  (as `kerno_readonly`, refused `CLIENT UNBLOCK`; the next line opens a new one), a script killed at the busy
  threshold (a looping `EVAL_RO`, under 10 s on both), "cannot be stopped". The tree's connection answers while
  the console blocks (proved in the same test). A read released before it returned anything says "Stopped: nothing
  came back" and "The blocked command was released before it returned anything" (the core's sentence, which points
  to a reply, is kept for a command that did return). The console's connection is gone from the server's `CLIENT
  LIST` once its tab is closed with Cmd+W, also while `XREAD BLOCK 0` waits on it, and after the database picker
  moved it (`the_console_s_connection_is_closed_with_its_tab`); Cmd+Enter runs the cursor's line or the selection's
  lines and Cmd+Shift+Enter all, from the focused editor (`the_keyboard_runs_a_line_the_selection_and_all`).
- **History and passwords.** Each line run (refused ones too, with their reason) goes to the connection's history
  (`Storage::add_history`, the SQL tab's table) with status and duration; Cmd+Y or History narrows the library
  to the console's connection, and a Redis line picked there goes to that connection's console (the active one,
  else a new one), never to a query tab. Passwords (`keyvalue::mask_secrets`, after the coordinator's review of
  the first commit; fail closed): everything after the command `AUTH` and after any later `AUTH` or `AUTH2` word
  (`HELLO`, `MIGRATE`, Valkey's `CLUSTER MIGRATESLOTS`: the only commands with password arguments in both
  servers' `COMMAND DOCS`; a key or client named "auth" before it masks more, never less), `ACL SETUSER`'s `>`,
  `<`, `#`, `!` rules, and the value of any parameter naming `auth` or `pass` in `CONFIG SET`, `SENTINEL SET` and
  `SENTINEL CONFIG SET` (`primaryauth`, `auth-pass`, `sentinel-pass`, several pairs; `primaryuser` is a name).
  A line that does not split and may hold one (a word of it, quotes dropped and `\xHH` read, is such a command
  or names auth or pass) is replaced whole by `***`. The masked line is what the block shows, the history
  keeps (the server's message dropped when masking changed the line: an unknown command quotes its arguments)
  and the tab stores: **a typed password never reaches disk**; after a restart the line reads `AUTH "***" "***"`.
  The console logs no line (`tracing` gets only "not added to the history").
- **Restored after a restart** (`TabSnapshot::RedisConsole { target, text }`), not opened when the connection
  is gone. The status bar: the connection, `dbN`, the server from `HELLO`, "read-only preview".
- **Lost connection, slow server.** A line run while the connection is closed says "The connection is not open:
  connect it (its row in the sidebar), then run the line again."; a dropped console connection is said with the
  way back and reopened by the next line. Every send, Stop and close runs off the UI thread; a slow reply shows
  "Waiting for the server…" with its running time and Stop.
- **Choices the owner could undo.** `BLPOP` refused (D-169's list) rather than allowed as a read; refused lines
  kept in the history with their reason; a password line stored masked rather than dropped from the tab's text;
  an unreadable line that may hold one masked whole; `KEYS` refused on any environment that asks twice, not on
  the built-in production alone; the console's completion pops while typing (the SQL editor's setting).
- **Not done.** The value viewer is not reused for a long string node (copy it instead); no "Load the rest" of a
  cut string; Stop pressed in the instant before the command reaches the console's connection stops the run
  after it but not that command; the snapshot keeps the text, not the results; a network cut was not simulated
  (a closed connection was).
- **Checks run** (2026-12-01): fmt; clippy `-D warnings` on the workspace (all targets); `cargo deny check`;
  `kerno-core` 885 unit tests; `kerno-redis` 8 unit, `lying_table` 1, `read_sweep` 1, `redis` 14 (both servers
  required); the app's whole test binary 1,134/1,134 (the Redis UI module 27, the toolbar, tabs, palette and
  query-tab tests in it); `tests/cli.rs` 33/33, `tests/mcp.rs` 19/19. The toolbar's tests count 16 items and
  read the reasons of drawn items only; the menu bar holds New Console (`every_command_is_in_a_menu`).

## D-172 — SQL Server: copy of tables both ways, schema compare, data compare (K88 S5a; 2026-12-01)

Wave 1 of M13's "From preview to complete" for SQL Server (`docs/plans/M13.md`). The types' ranges and
precisions are Microsoft's documentation of each type, PostgreSQL's and MySQL's of theirs; DBeaver's
`DBStructUtils.mapTargetDataType` principles as D-063 (same engine keeps the type); nothing was ported.

- **The mapping** (`transfer::map_type`: `from_sql_server`, `to_sql_server`, `sql_server_to_itself`; the tables
  in `docs/GUIDE.md` ▸ SQL Server) keeps each type's range: SQL Server's `tinyint` is unsigned (MySQL `tinyint
  unsigned`, PostgreSQL `smallint`) and MySQL's signed `tinyint` becomes `smallint`; `money` is read exactly
  (the dialect's `select_column`, D-157) and is `numeric(19,4)`; a time keeps its precision up to the 6 digits
  the others hold. Text becomes `nvarchar`/`nchar` (every character whatever the target's collation), and a
  `varchar(n)` of characters `nvarchar(2n)`: SQL Server counts a character outside the BMP as two UTF-16 units
  (a `varchar(4)` of four emoji failed with 2628 in `nvarchar(4)`, the mutation of the test). JSON is
  `nvarchar(max)` with a note (SQL Server before 2025 has no JSON type; 2022 is the test server); unbounded
  `numeric` is `decimal(38,10)` with a note. **Refused in words**: `sql_variant` (D-170: each value's own
  type), `geometry` and `geography` (their WKT leaves out the SRID; PostgreSQL has no such type without
  PostGIS), PostgreSQL and MySQL bit strings (SQL Server's `bit` is a boolean), numerics past 38 digits, a scale
  past 30 towards MySQL, an alias type's columns other than text and integers (only its kind is known), and
  what PostgreSQL and MySQL already refused. `hierarchyid` goes as its text (`.ToString()`, which
  `hierarchyid::Parse` reads back); between two SQL Server databases its bytes, and `geography`'s, are copied
  as they are (tested). A row version is skipped like a computed column; both are listed in the report.
- **Values never changed without a word.** With SQL Server on a side, `fitted` checks each text value against
  its target column before it is written: a fraction of a second is **cut** to the column's digits (rounding
  turned `9999-12-31 23:59:59.9999999` into year 10000 on PostgreSQL, seen under the mutation); a `bit` target
  refuses anything but 0 and 1 (SQL Server stores 2 as 1); a `decimal` refuses digits past its scale (SQL Server
  rounds them); a `varchar`, `char` or `text` column in a code page refuses non-ASCII text unless it comes from a
  column of the same collation (SQL Server stores `?`); a single float's shortest text is written as its exact
  double for MySQL (`3.4028235e38` reads past `FLT_MAX`, 1264). A refused value fails its batch, the batches
  before it stay, as a failed batch. The report lists each conversion ("Converted: …"); into an existing table
  the lines are worked out from its columns (a cut, `datetime`'s 1/300 s, `smalldatetime`'s minute). A MySQL
  `FLOAT` going to SQL Server is read as `+ 0e0` (D-126). `ANSI_WARNINGS` is on in Kerno's sessions (the
  driver logs in as an ODBC client): an over-long text is refused by the server, never truncated (tested).
- **Writes.** Identities are written under `SET IDENTITY_INSERT … ON`, turned off after the table and also
  after a failure; SQL Server moves the identity past them. A created table keeps one identity (the first
  column that numbers rows). Kerno writes literals, not parameters, so the 2,100 parameters of a statement do
  not apply; SQL Server's limit is 1,000 row values per `INSERT` (10738): a larger batch is several `INSERT`s in
  its one transaction. The confirmation shows `IDENTITY_INSERT` on and off around the table it applies to.
- **Not built: a copy between SQL Server and SQLite.** The brief named SQLite; SQLite has no mapping to any
  other engine yet (D-102), so its copies are refused for every engine. Building one for SQL Server only would
  be a mapping of its own (declared types are free text, NUMERIC affinity would turn decimals into REAL): the
  owner may want it, for every engine at once.
- **Compares.** `compare::Family::SqlServer`: SQL Server compares with SQL Server only, as PostgreSQL and MySQL
  do with their own (D-103, D-126). Names compare without case (the default collation; a `_CS_` database is a
  `ponytail:` comment). The schema script ends every statement with `GO` and adds no `;` (a module keeps the
  text of its batch, `;` included: a second compare saw it); a trigger changed is dropped, `GO`, created. A
  foreign key's referenced table is spelled as the target spells it. The data compare orders a text key by the
  bytes of its UTF-8 text: `CAST(CAST(CONVERT(nvarchar(max), k, 121) COLLATE Latin1_General_100_BIN2_UTF8 AS
  varchar(max)) AS varbinary(max))` (style 121 is the driver's form of a time; a collation order failed with
  "another order" under the mutation; SQL Server's default collation holds an emoji equal to U+FFFD, so the
  test's key column has an `_SC` collation). Money is read exactly, the identity key is written under
  `IDENTITY_INSERT` in the script, `rowversion` and `sql_variant` columns are left out and said
  (`data_compare::left_out`: D-170's predicate, written in the core where no dialect is at hand). Binary keys
  that differ only by trailing zero bytes compare equal on SQL Server: such a pair would stop the compare.
- **Found, not fixed** (D-160's ground): on a connection that asks before a statement (production, careful),
  the one-statement check refuses a `CREATE VIEW` ("The server reads this as several statements…"): the
  schema compare's script with a view must be run on a connection that does not ask. The data compare's
  script (INSERT, UPDATE, DELETE) runs there, asked twice (tested).
- **Proved** against `kerno-mssql` with `kerno-postgres`, `kerno-mysql`, `kerno-mariadb`: extremes (min, max,
  NULL, empty, emoji, year 1, 7-digit fractions) round-trip PostgreSQL → SQL Server → PostgreSQL, MySQL and
  MariaDB → SQL Server → back, SQL Server → each engine → back and SQL Server → SQL Server, compared on a
  server value for value; the T-SQL schema script and the sync script run back and a second compare is empty.
  Each test was seen failing under a named mutation (K88 S5a's report).

## D-173 — Redis and Valkey, part R4: writes behind the app's confirmation, and edits in the key tab (K90; 2026-12-01)

The plan's R4 (M13 ▸ Redis ▸ Parts), wave 2 of "From preview to complete": D-164's forced read-only is lifted,
behind asks; from here the promise is every engine's: a read-only connection never writes, a write shows its
command and asks, production asks twice. Every fact below was asked of `kerno-redis` (Valkey 9.2.1) and
`kerno-redis8` (Redis 8.12.0) by `ui_tests/redis.rs` and `kerno-redis`'s tests, in database 3 on `kerno_test:*`
keys removed by the test that made them.

- **The switch.** `Connections::connect` no longer forces `read_only` for a non-SQL engine: a Redis session is
  read-only as the connection's saved switch says, as the SQL data tab reads it (a read-only environment starts
  new connections read-only, as for SQL). On a read-only session nothing changed: the allow-list, Kerno's list of
  writers (D-169) and `CLIENT NO-TOUCH on`. The dialog keeps R4's sentence alone ("Kerno refuses writes; for the
  server to refuse them too, connect as a user without write permission"); "nothing in this version writes" is
  gone. The status bar says "read-only" (no longer "read-only preview") and only when the switch is on. The
  Preview tag stays (wave 5).
- **The classifier on a read-write connection** (`CommandTable::classify`): a command of Kerno's list is never a
  `Read`, whatever the table says (a table that flags `SET` `readonly @read` made it a read before); a listed
  command whose first word changes the server rather than keys (`SERVER_WRITERS`: `ACL`, `CLIENT`, `CONFIG`,
  `CLUSTER`, `FUNCTION`, `SCRIPT`, `MODULE`, `DEBUG`, `SAVE`, `BGSAVE`, `SHUTDOWN`, `REPLICAOF`, `FLUSHALL`,
  `FLUSHDB`, `SWAPDB`, `MIGRATE`, `PUBLISH`, … every one also on the list, by test) is `Dangerous` with that
  reason; `WATCH` and `UNWATCH` are connection-local (still refused on a read-only connection and on a shared
  one). The driver's second lock (`kerno_redis::session::gate`): a `Write`, as a `Dangerous` command, is sent only
  with `confirmed` (it used to run), so the app's door is not the only guard.
- **One door, a token.** Reads keep their path (`Reader::run`, `run_many`, `scan`): judged on the read-only
  table on every connection, so a view can never write, read-write connection or not (the browsing recorder test
  now runs on a read-write connection). Anything else leaves only with a `redis::Yes`, a token whose fields and
  making are private to a module of `redis/mod.rs`; `redis::ask` is its one maker, inside `sql_confirm`'s run
  callback, which runs after the last click (production's second). It holds the exact argument lists it was
  shown for and is spent by `Reader::write`, `ConsoleDoor::write` or `ConsoleDoor::transaction`, which ask the
  gate again first (a yes never passes a refusal: a read-only connection sends no write whatever was asked).
  `ask` shows each command as `cli_line` and refuses to ask when the line does not read back (`cli_split`) as the
  bytes it stands for, so what is shown is what is sent; the one exception is a password, shown masked
  (`mask_secrets`), checked as its masked bytes. The door test also fails when a file outside `redis/mod.rs` holds
  `Yes {` (seen failing with a comment holding it in `console.rs`).
- **The ask.** Every write asks, on every environment: SQL's data edits always do
  (`EnvironmentRules::confirm_edits`: Kerno asks "whatever the value", CLAUDE.md §1), so a plain single-key write
  on a local connection asks too; the console follows the same rule rather than the query tab's (which runs a
  local `UPDATE` unasked): a Redis line has no transaction to roll back. `writes: true` for a write (production
  twice); a read the server counts as dangerous (`KEYS`, `SORT_RO`) and a read-only script on a read-only
  connection ask once, as reads. The console's ask says the server's own summary of the command (`COMMAND DOCS`)
  and why it asks; `RENAME` reads `EXISTS` on the new name first and says when it replaces a key (a failed read
  refuses the line).
- **The console writes.** Each line that writes asks on its own; a no ends the run (D-171's rule). One ask lists
  several commands only for a transaction: `MULTI` opens it in the tab (the status bar says "transaction open"),
  each line after it is checked by the door and kept, nothing sent; `EXEC` asks once with `MULTI`, the queued
  commands and `EXEC`, then sends them in one round trip (`Console::transaction`, new) on the console's
  connection; `DISCARD` drops them; a refused line discards them (as the server's `EXECABORT`). `WATCH` is sent at
  once; the driver remembers the connection it went on and refuses a transaction on another one (the connection
  was lost and reopened: the watch went with it). Closing the tab, its connection or Kerno with a transaction
  open asks (`Loss::Queued`, always asked, "Discard and close") and discards it; changing the tab's database
  discards it too. `BLPOP` and the other pops ask and are stopped as any blocked command (`CLIENT UNBLOCK`).
- **Edits in the key tab** (`redis/edit.rs`, new; `key_tab.rs`). An **Edit** menu in the tab's toolbar and a
  right-click menu on each row; each edit is one command from a small form (`EditForm`: names text or hex, values
  text, hex or JSON checked; a value that is not UTF-8 opens as hex and is sent as the bytes typed, never
  re-encoded), whose box shows the command; Review opens the ask. String: the whole value (`SET … KEEPTTL`), only
  when the whole string is on the page (up to 64 KiB). Hash: `HSETNX` (a field that exists: nothing written, said),
  `HSET`, `HDEL`. List: `LPUSH`/`RPUSH`, `LSET` at the row's index; **removal by position is not offered**, said
  why (no Redis command; `LSET` then `LREM` would be two commands, and the `MULTI` variant would remove a different
  item if the list changed meanwhile). Set: `SADD`, `SREM`. Sorted set: `ZADD NX`, `ZADD XX`, `ZREM`. Stream:
  `XADD` (fields typed `field=value`, text only), `XDEL`. JSON on Redis 8: `JSON.SET key $`. Every key: rename
  (`RENAMENX`; a 0 reply opens a second ask, `RENAME`, which replaces the other key), expiry (`EXPIRE` seconds,
  `EXPIREAT` a UTC date, `PERSIST`), duplicate (`COPY`, 0 said), delete (`UNLINK`). Where another client's change
  could be replaced (a hash field, a list index) the ask says the value Kerno read. After a write the tab reads the
  key again (a renamed key's tab follows it); a change to the key itself refreshes the tree's database too.
- **Edits in the tree.** A key's menu: Rename…, Set or remove the expiry…, Duplicate…, Delete (F2 and Delete do
  them); a database's **New key…** and a group's **New key here…** (the prefix filled in): a key of any type with
  its first value; Review reads `EXISTS` and refuses a taken name before any ask (a string's `SET … NX` and JSON's
  `NX` hold even if another client takes the name in between; the other types' first commands would add to an
  existing key of the same type: a race said here, not closed). A tree edit tells the open key tabs of its database
  to read again (`NavigatorEvent::RedisChanged`).
- **Refusals in words.** On a read-only connection every edit entry is greyed with its reason's first clause
  ("“name” is a read-only connection"), the tab's footer says the whole sentence and how to write, and a call
  past the menu is refused before any form. A user the server refuses (`kerno_readonly` on a read-write
  connection) gets its `NOPERM` in plain words, as the console says it.
- **Proof.** UI tests on both servers: `a_console_write_asks_then_sends_what_it_showed` (line shown, nothing
  before the yes, a no sends nothing, a binary key and value, `RENAME` over a taken key said, production twice
  with the key unchanged after the first click, `NOPERM` in words), `multi_and_exec_run_in_the_console`,
  `a_blocking_pop_is_stopped`, `each_edit_of_each_type_sends_the_command_it_shows` (each type's edits, the
  recorder against the line read back, the server's typed read, `KEEPTTL`'s TTL kept, `RENAMENX` then the second
  ask), `the_odd_key_is_edited_renamed_and_deleted_by_its_bytes`,
  `edits_are_refused_on_read_only_and_asked_twice_on_production`, `a_new_key_of_each_type_is_made_from_the_tree`;
  unit tests `redis::edit::tests` (every plan read back as its bytes, the odd key and every byte; hex, dates,
  menu reasons); the core's lying-table test now asks on read-write; `lying_table.rs` has a read-write session
  whose listener receives no writer before a yes; the driver's `a_dangerous_command_runs_only_once_the_user_said_yes`
  checks a plain `SET`. Mutations seen failing: the door's read-write gate letting a `Write` run (no dialog);
  the confirmation not told it writes (production asked once); a console line after `MULTI` not queued (it asked
  and was sent); Stop not knowing a blocking command (the pop never released); a known writer read as a read on
  read-write (the lying table's `SET` reached the listener, classify tests); the driver sending a write without
  `confirmed` (`SET` sent); `why_not` ignoring the switch (the form opened on a read-only connection); hex read as
  text (`"01 fe ff"` sent); the `EXISTS` check skipped (a taken name asked); `SET` without `KEEPTTL` and rename sent
  as `RENAME` (the shown line differed); a `Yes {` outside the door (the door test).
- **A yes that no longer holds** (after the coordinator's review): the connection made read-only, closed or
  opened again while a write's dialog is open refuses the write at the yes, in words (`edit::changed_since`, in
  `ask_and_write` and the console's two asks). Without it the write still failed (the old session was closed),
  but as a lost connection; seen failing that way. A console's open transaction is asked about when the tab
  closes whatever the close setting, when its connection is left and when Kerno quits
  (`tabs::tests::a_console_s_open_transaction_is_always_asked_about`, seen failing with the close filter as it
  was); `KEYS` is refused on a read-write production connection too (in the console write test).
- **The write-side sweep** the review asked for is `read_sweep` itself: it runs every command a READ-ONLY
  connection's classifier lets run, through a read-only console as `kerno`, and checks nothing changed; unchanged
  by R4 (Valkey 85 of 95 reads ran, Redis 8 135, as before), so no second sweep was added.
- **Choices the owner could undo.** Every write asks, the console's too, on a local connection (SQL's query tab
  does not); a line per ask, a transaction one ask; `MULTI` kept in Kerno until the confirmed `EXEC` rather than
  sent at once (queue-time errors such as a wrong number of arguments come back as `EXECABORT` at `EXEC`); no
  removal of a list item by position; stream fields typed as text in the form; a new key's name checked by a read
  before the ask (a race for non-string types); the read-write explanation of a dangerous read keeps the read-only
  wording; refusal reasons on a read-only connection end with how to write.
- **Not done.** No administration (R5). A string larger than one page is edited in the console only. Hash field
  TTLs are not edited. A tree edit's refresh reads the database's first page again (the pages read before are
  dropped). The pass by hand in the real window (wave 4) was not made.
- **Checks run** (2026-12-01): fmt; clippy `-D warnings` on the workspace (all targets); `cargo deny check`;
  `kerno-core` 885 unit tests; `kerno-redis` 8 unit, `lying_table` 1, `read_sweep` 1, `redis` 14, twice, both
  servers required; the app's whole test binary 1,145/1,145 (the Redis module 53 with its unit tests; the
  confirmation, query-tab, data-tab, tabs and toolbar tests in it); `tests/cli.rs` 33/33, `tests/mcp.rs` 19/19.

## D-174 — Oracle: copy of tables both ways, schema compare, data compare (K89 O5a; 2026-12-01)

Wave 2 of M13's "From preview to complete" for Oracle, built on D-172's code (one `map_type`, one `fitted`, one
compare family), not a second way. The types' ranges are Oracle's documentation and the other engines'; each
Oracle behaviour below was asked of `kerno-oracle` (23ai). Nothing was ported from DBeaver.

- **The mapping** (`transfer::oracle`: `from_oracle`, `to_oracle`, `oracle_to_itself`; the tables in
  `docs/GUIDE.md` ▸ Oracle). Oracle's types are read by a parser of their own (`NUMBER(*,0)`, `NUMBER(5,-2)`,
  `VARCHAR2(50 CHAR)`, `INTERVAL DAY(3) TO SECOND(6)`), not `split_type`. `NUMBER(p)` takes the integer type of
  its digits (`NUMBER(5)` passes `smallint`, `NUMBER(19)` `bigint`); a bare `NUMBER` and `FLOAT(b)` are exact
  decimals (`numeric`, MySQL `decimal(65,30)`, SQL Server `decimal(38,10)`, a value past refused). A `DATE`
  keeps its time; a zoned time is read with its zone to Oracle, the offset of its instant to PostgreSQL and SQL
  Server, its UTC instant to MySQL (never the driver's UTC text, D-155; the cast to `TIMESTAMP(9) WITH TIME
  ZONE` keeps nine digits: the default rounds to six, seen under the mutation). Intervals reach PostgreSQL as
  ISO 8601 durations (PostgreSQL read `-03 04:05:06.1` as `-3 days +04:05:06`: seen). `VARCHAR2(n CHAR)` is
  `nvarchar(2n)` on SQL Server (an emoji is two units there). Into Oracle text is `VARCHAR2(n CHAR)` up to 4,000
  (`MAX_STRING_SIZE = STANDARD`), else `CLOB`; `BOOLEAN` and `JSON` are lowered to `NUMBER(1)` and `CLOB` before
  23ai and 21c by the dialect's own types. **Refused in words**: objects and collections (their text is a
  constructor, SQL), `SDO_GEOMETRY` (its text forms leave out the SRID), `XMLTYPE` (the driver does not read
  it), `BFILE`, a vector outside Oracle, a time of day, a PostgreSQL interval, bit strings, more than 38 digits.
  Names: a plain lower-case name goes into Oracle in upper case, a plain upper-case Oracle name out of it in lower
  case (DBeaver does the same), shown and editable on the mapping page.
- **Values never changed without a word.** `fitted` runs with Oracle on a side: digits past an Oracle
  `NUMBER(p,s)` or past 38 significant digits of a bare `NUMBER` are refused (Oracle rounds both silently:
  seen), and so are digits past a PostgreSQL or MySQL scale coming from Oracle, a fraction going into a whole
  number, NaN and infinities into MySQL and SQL Server, a year before 1 leaving Oracle, a `BOOLEAN` that is not
  one; fractions are cut (`TIMESTAMP(3)` rounds `.12399`: seen). A `DATE` before 1582-10-15 is Julian in Oracle
  (`DATE '1582-10-15' - DATE '1582-10-04'` is 1): the same text names another day elsewhere, said in the
  mapping's note, not refused. A binary float leaving Oracle is written as its shortest exact text (MySQL read
  the 309 digits of the largest double as a decimal and rounded it: seen).
- **`''` is NULL in Oracle.** An empty text or empty bytes going into a `VARCHAR2`, `CHAR`, `NVARCHAR2` or `RAW`
  become NULL; the report's first lines count them per column. A `CLOB` or `BLOB` keeps an empty value
  (`EMPTY_CLOB()`, `EMPTY_BLOB()`: verified). **Before anything is written** (a count on the source, before the
  table is created): an empty value bound for a `NOT NULL` Oracle column, a value past 2,000 bytes for a `BLOB`
  (Kerno writes literals; a larger one needs `DBMS_LOB`), an Oracle LOB longer than the driver reads (16 MiB; a
  CLOB's length is in characters, so 4 Mi characters: a CLOB of 4 to 16 Mi plain characters is refused too, a
  `ponytail:`), and a value for a `GENERATED ALWAYS` identity of an existing table refuse the table in words. A
  per-value check stays behind them.
- **Writes.** A created identity is `GENERATED BY DEFAULT`, then moved past the copied values (`ALTER TABLE …
  MODIFY (… GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))`, in the confirmation; it needs the right
  to alter the table: KERNO lacks it in `KERNO_TEST`, so the tests copy into users that own their tables). Rows
  go 1,000 to an `INSERT` with 23ai's multi-row `VALUES` (2,500 rows copied in three batches, then a cancel
  between two batches: `rows_reach_oracle_in_batches_and_a_cancel_stops_between_them`), one a statement before
  23ai (not verified: no older image). Oracle's DDL commits: a created table stays when its copy fails.
- **Not built.** A copy between Oracle and SQLite (D-172's reason). A `BLOB` value past 2,000 bytes into Oracle
  (refused in words). The `existing` check of the copy compares table names without case, so `"orders"` and
  `ORDERS` are taken for one (it over-refuses, never overwrites).
- **Compares.** `compare::Family::Oracle`, with itself only; names compare as stored. `listing` reads packages
  (with their body). `retarget` replaces the always-quoted schema name `DBMS_METADATA` writes (on any engine that
  quotes with `"`). A constraint or a foreign key Oracle named (`SYS_C…`) is paired by its definition; a
  sequence's `START WITH` (its next value) is no difference. The script ends a PL/SQL unit with its `/` line and
  never writes `/;`. The data compare orders a text key by its UTF-8 bytes (`TO_CHAR(k) COLLATE BINARY`: an
  `NVARCHAR2` sorted in UTF-16 put an emoji before U+FFFD, the merge stopped under the mutation; a database in
  another character set stops the merge, never miscounts), reads a zoned time with its zone (the same instant at
  another offset is a difference), refuses a LOB longer than the driver reads, leaves an object column out and
  said (`data_compare::left_out`, read from its type's owner-qualified upper-case name), and writes no
  `OVERRIDING SYSTEM VALUE` (Oracle has none): a row whose key Oracle always makes is not written, said.
- **D-172's finding, fixed.** On a connection that asks before each statement, SQL Server's compare script
  stopped at its `CREATE VIEW` ("The server reads this as several statements"). The script was right, the check
  wrong: SHOWPLAN_XML lists a module's body after its `CREATE`/`ALTER`, one element per body statement, without
  `StatementText` and of the module's `CREATE/ALTER …` type (read on `kerno-mssql`: two for a view, three for a
  procedure of two statements). Those are now parts of the module; any other element still counts. On a careful
  Oracle connection the script runs its table changes and stops at its first PL/SQL unit, refused by D-155's rule
  (Oracle cannot read a block or a routine's `CREATE` without running it): kept, and said in the guide.
- **Proved** against `kerno-oracle` with `kerno-postgres`, `kerno-mysql`, `kerno-mariadb`, `kerno-mssql`:
  PostgreSQL → Oracle → PostgreSQL and Oracle → each engine → Oracle at the extremes, compared on the server;
  Oracle → Oracle with regions, intervals, a vector, 1E125 and 4712 BC; the refusals before anything is written;
  each compare's script run back and a second compare empty; the wizard and both tabs with Oracle picked. Each
  test was seen failing under a named mutation (K89 O5a's report).

## D-175 — Redis and Valkey, part R5: the administration tab (K90; 2026-12-01)

The plan's R5 (M13 ▸ Redis ▸ Parts), wave 3 of "From preview to complete". Every fact below was asked of
`kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0) by `ui_tests/redis.rs`, both servers required.

- **One tab, a Redis server's sub-tabs.** The SQL administration tab (`admin/tab.rs`) takes a Redis connection with
  five sub-tabs of its own (`REDIS_SECTIONS`): Server, Clients, Slow log, Configuration, Databases; its grid,
  filter, sort, copy, refresh and auto-refresh (Server and Clients), notices and look are the SQL tab's. Its reads
  and parsers are `redis/admin.rs`, which names no `KeyValue` (the door test). A Redis grid's columns named `…_us`,
  `…_ms`, `…_seconds` show as spans of time (`duration_text`); the SQL lists keep theirs (`waited_seconds`
  unchanged). Opened where SQL's is: the connection's menu (Open dashboard, on the menu itself since Tools ▸ is
  hidden), the toolbar's dashboard, the status bar's Administration and the palette, each hidden for Redis since
  D-164 (`StatusFacts::redis` is gone).
- **The door: exact shapes.** `allowed_admin` grows by `INFO everything`, `CLIENT LIST`, `SLOWLOG GET 128`, Valkey's
  `COMMANDLOG GET 128 slow|large-request|large-reply` and `CONFIG GET *`, beside D-164's `INFO keyspace` and
  `CONFIG GET databases`; `INFO` alone, another section, another count or kind, `CONFIG GET requirepass` or `*pass*`
  are refused (unit test, the near misses listed). `CLIENT ID` (this tab's connection) is a connection-local read
  through `Reader::run`. **The one write** is `CLIENT KILL ID <number>`, built only by `redis::client_kill(u64)`:
  `Reader::terminate` sends a `Yes` only when it holds exactly that one command (the id read back as itself: `007`
  is refused), then spends it as any write (the gate asked again: a read-only connection never sends it, the
  driver's lock behind). `allowed_admin` is not widened for it. The door test also fails on `"KILL"` or `b"kill"`
  spelled outside `redis/mod.rs`. `SLOWLOG RESET` is not offered (it would be a second shape; the console asks it).
- **Server.** `INFO everything` (the modules' sections included), kept as (section, field, value) lines in the
  server's order, never a map (Redis 8 has one `module:` line per module), unknown fields as they are; a field
  whose name says pass or auth is masked by the configuration's rule (Redis 8's `search_runtime_configurations`
  section carries a module's settings through `INFO`, past the Configuration view; found by the review before
  hand-back: none set on the test servers, so the unit test builds one, and the counters `acl_access_denied_auth`,
  `cmdstat_auth`, `errorstat_NOAUTH`, `errorstat_WRONGPASS`, `latency_percentiles_usec_auth` are masked too). On top:
  server and mode (`HELLO`'s name and version, `server_mode` on Valkey, `redis_mode` on Redis), uptime, clients
  (blocked ones said), memory used and peak, limit (`maxmemory 0` is "no limit") and eviction policy, operations
  per second, hit rate (cut to a tenth, not rounded: the capture showed "100.0 %" with 804 misses), role and
  replicas, last save ("none since the server started" when `rdb_saves` is 0, else its UTC time and status).
- **Clients.** `CLIENT LIST`'s `field=value` pairs: id, address, name, user, database, age, idle, flags in words
  (the servers' documented letters, an unknown one kept), the last command (`client|list` → `CLIENT LIST`), memory
  (`tot-mem`). This tab's own connection (its `CLIENT ID`) is marked as the SQL tab marks its session and cannot be
  terminated ("this tab's session"); a connection named `kerno` says "Kerno" under **Opened by**: any Kerno's (other
  windows, other instances, tests), never claimed as this window's. Its ask says what happens to the view using it.
  The ask: title, who (address, name, user), what the server does, `CLIENT KILL ID <id>` shown, `writes: true`
  (production twice), refused before any dialog on a read-only connection; after it, the reply's count says
  "Terminated client N." or "already gone", and the list is read again.
- **Slow log.** By position, at least four fields: id, time, duration (or size for Valkey's large logs), arguments,
  then address and name, then on Redis 8.10+ the original argument count and the CPU time (the plan said "8 on
  Redis" for the address and name: corrected, both servers put them 5th and 6th; `COMMAND DOCS slowlog|get`'s
  history names the two new fields). Each command is `mask_secrets` (the console's) then `cli_quote`; an argument
  the server cut (`… (N more bytes)`, `… (N more arguments)`) shows its kept part quoted, then "…(N more bytes)".
  Valkey (it has `COMMANDLOG`) reads `COMMANDLOG GET 128 <kind>`, a menu picks the kind; Redis `SLOWLOG GET 128`.
- **Configuration.** `CONFIG GET *` (map or flat pairs), sorted; a parameter whose name holds `pass` or `auth`
  (`names_a_secret`, now public: the console's one list) has a non-empty value replaced by `***` as it is parsed,
  so no grid, copy (Cmd+C, the cell menu) or label ever holds it; `tls-auth-clients` is masked too (fail closed).
  Read only: changing one is the console's `CONFIG SET`, asked.
- **Refusals.** `NOPERM` on a list becomes a notice: the driver's sentence (the user and the command), then "A user
  with +client|list, part of @admin sees this list: grant it to this user (ACL SETUSER <user> +client|list), or
  connect as a user who has it." (`+slowlog|get`, `+commandlog|get`, `+config|get`, `+info`). `kerno_readonly` has
  `+info` in the fixture, so its Server and Databases views are filled; the `+info` wording is unit-tested only. An
  `Unsupported` read of a Redis list is a failure, never "this server does not list its …" (a missing release).
- **Proof.** UI tests on both servers: `each_administration_view_is_filled_on_both_servers` (each entry point, each
  view; `requirepass`, really set on both servers, read past the app, shows `***` in the list and in a copy, and no
  recorded command or fixed read holds it), `each_refused_view_says_what_permission_gives_it` (`kerno_readonly`),
  `a_client_the_test_opened_is_terminated_after_the_ask` (a RESP connection of the test's own, named, alive until the
  yes and nothing recorded, then closed by the server and gone from the list; production asked twice and alive
  after the first click; read-only refused with no dialog; this tab's own refused; a Kerno connection's ask),
  `a_slow_command_shows_with_its_password_masked` (an `EVAL` of the test's own, its arguments ending `AUTH
  <secret>`, past the server's threshold read and never changed; the script shown cut; the secret in no row, copy
  or recorded command), `the_preview_sends_nothing_but_reads` (alone, read-write: every view and each of Valkey's
  logs opened, each R5 fixed read sent and allowed, nothing written), `sql_surfaces_are_hidden_for_a_redis_connection`
  (the four entries offered). Unit tests: `redis::admin::tests` (7: INFO and its figures, a secret in INFO, clients, slow log with
  `HELLO … AUTH`, `ACL SETUSER >pw`, `MIGRATE … AUTH2`, a cut password, configuration with `masterauth`,
  `primaryauth`, `tls-key-file-pass`, `tls-client-key-file-pass` set, keyspace, refusals),
  `redis::tests::only_the_preview_s_fixed_reads_are_sent` (widened), `the_one_write_of_the_administration_is_a_client_kill`,
  `only_the_reader_reaches_the_key_value_side` (widened).
- **Mutations seen failing**: the configuration's mask off ("kerno_test_pw" shown, unit and UI); `mask_secrets` left
  out of the slow log (the secret shown, unit and UI); `INFO` lines deduplicated as a map (1 module on Redis 8);
  `allowed_admin` taking any `CONFIG GET` pattern; the kill's id not read back (`007` passed); `b"KILL"` in
  `admin/tab.rs` (door test); the ask told it does not write (the kill recorded as a confirmed read, not a write);
  the refusal words for one view only (the refused views read as failures); the INFO mask off (unit and UI); the
  Server view reading `INFO keyspace` (the recorder test: no `INFO everything` sent).
- **Found in the test**: a script that times itself with `TIME` holds the server for the whole busy threshold (5 s:
  the time is frozen inside a script until then), and every other client got `BUSY` (two tests failed beside it).
  The test now loops plain Lua, doubling until the run takes twice the threshold (tens of ms a try).
- **Choices the owner could undo.** One tab for SQL and Redis rather than a Redis tab of its own; this tab's own
  connection refused (as SQL refuses its session) while other Kerno connections are allowed with a warning;
  "Kerno" from the client name only; `tls-auth-clients` masked by the shared rule; `SLOWLOG RESET` not offered;
  128 log entries; the hit rate cut, not rounded; an empty secret parameter shown empty.
- **Not done.** No `ACL LIST` view (M13 lists it "at most"); a key's memory stays in the key tab; no Redis 8 capture
  (Valkey's are the plan's); hostile `CLIENT LIST`/`INFO` texts (a fake server) not tried beyond the unit tests'
  hand-built replies; the pass by hand in the real window (wave 4).
- **Checks run** (2026-12-01): fmt; clippy `-D warnings` on the workspace (all targets); `cargo deny check`;
  `kerno-core` 894 unit tests; `kerno-redis` 8 unit, `lying_table` 1, `read_sweep` 1, `redis` 14, both servers
  required; the app's Redis tests 65/65 (both servers required), the SQL administration and shared surfaces
  (admin, sessions, toolbar, menus, tools menu, tabs, palette, status, sidebar) 112/112; `tests/cli.rs` 33/33,
  `tests/mcp.rs` 19/19.

## D-176 — SQL Server's client tools: sqlcmd, the server's own backup and restore, tasks, the DBeaver import (K88 S5b; 2026-12-01)

Wave 3 of M13's "From preview to complete" for SQL Server (`docs/plans/M13.md`, row S5): its tools built as
PostgreSQL's and MySQL's are (the wizards, the local clients, D-165's tasks). Microsoft's documentation of
`sqlcmd` (both programs), `sqlpackage` and `BACKUP`/`RESTORE` was read; DBeaver's `ext.mssql/plugin.xml` and
`SQLServerDataSource` for the import (Apache-2.0, read for which settings mean what; no code ported). What is
"verified" below was run against `kerno-mssql`'s ODBC sqlcmd 18.7.0001.1; the Go sqlcmd and sqlpackage are not
installed here and are written from their documentation only.

- **Local clients.** `ClientFamily::SqlServer` with `Tool::Sqlcmd`, `Tool::SqlPackage`, `Tool::Bcp`. Its tools
  are rarely in one folder (sqlcmd in mssql-tools18, sqlpackage alone): an install is one folder holding one or
  more of them, and `client_for` takes only an install that has the tool asked for. Each tool's version is read
  its own way (`tools::mssql::version_args`): the ODBC sqlcmd answers `--version` with "Unknown Option" (seen) and
  prints "Microsoft (R) SQL Server Command Line Tool" then "Version 18.7…" for `-?`; the Go one "Version: 1.8.2";
  `bcp -v`, `sqlpackage /Version`. The two sqlcmds are told apart by that line (`ToolVersion::go`) and the command
  is built for the one found. Homebrew's `sqlcmd` and `mssql-tools18` formulas, `/opt/mssql-tools18/bin` and PATH
  are looked in; Settings ▸ Local clients lists the family. A sqlpackage older than the server (its major / 10)
  is "another version" (a warning); sqlcmd and bcp read every server.
- **Execute script through sqlcmd.** `-S tcp:host,port` (`tcp:host\INSTANCE` through SQL Browser), `-U`, the TLS
  arguments below, then always `-X1` (no `!!`, no `ED`, no startup script, no environment variable in the script:
  verified that `$(SQLCMDPASSWORD)` is no longer substituted under it, while `$(HOME)` was without it), `-b` (stop
  at the first error with its exit status: verified, and that `:on error ignore` undoes it), `-I` (quoted
  identifiers, as SSMS; the Go one has them always), `-d database`, and the file: the ODBC one reads it on its
  standard input, fed and counted as psql's (verified; `-b` keeps its status there), the Go one by `-i` and the
  path as two words (its known issue). **The password** goes in `SQLCMDPASSWORD`, never `-P` (verified read under
  `-X1`); `SQLCMD*` and `OSQL*` variables of Kerno's own environment are removed from the child's. **Code page**:
  `-f`, UTF-8 by default; only pages whose bytes 0x00–0x7F are ASCII and whose other characters never use an ASCII
  byte (UTF-8, US-ASCII, Windows 1250–1258, ISO 8859-1 to -9, -13, -15, DOS 437 and 850), so the scan sees what
  sqlcmd decodes; the Go one reads UTF-8 only. **The scan** (`tools::mssql::scan`, every line, inside strings and
  comments too): `:r`, `:out`, `:error`, `:perftrace`, `:serverlist`, `:listvar`, `!!`, `ED` need the opt-in;
  `:exit`/`quit` before the end is refused (K85's rule; verified that `:EXIT` ends the run with status 0);
  `:on error ignore` and `:connect` are refused even with the opt-in; a NUL byte refuses the file (verified: 18.7
  does not guess UTF-16 without its mark and stops at the NUL, its standard-input run exiting 0); anything unusual
  before a command (a no-break space, a control character, another page's byte) is skipped, and each piece of a
  line cut by a lone carriage return is read (18.7 does neither: fail closed). **Extra arguments are an
  allow-list**: `-l`, `-t`, `-a` with a number as the next word, and `-e`; every other word is refused naming it
  (a `/` option, a Go long option, a cluster, a glued value, `-V` and `-m`, which change what counts as an error).
  A host, login, instance or database holding `; , = { } "` or a control character is refused (ODBC builds a
  connection string, sqlcmd splits lists), and a Go `-i` path with `,` or `"` (it reads a CSV list).

  | Kerno's TLS | ODBC sqlcmd | Go sqlcmd |
  |---|---|---|
  | disable | `-No` (its weakest: the login may still be encrypted) | `-Ndisable` |
  | prefer, require | `-Nm -C` (encrypted, any certificate) | `-Nm -C` |
  | verify-ca, verify-full | `-Nm` (the system's authorities and the host name; `-F host` through a tunnel) | `-Nm` (same) |
  | a CA file, a client certificate | refused in words (no CA option; `-J` pins the server's own certificate) | refused |

  An Entra ID token connection is refused (the ODBC sqlcmd reads a token only from a file). Refused on a
  read-only connection, asked twice on production (the wizard's existing rules).
- **The server's own backup and restore** (`server_backup_dialog.rs`, Tools ▸ "Back up on the server…" and
  "Restore on the server…" on a database): `BACKUP DATABASE [db] TO DISK = N'…' WITH [COPY_ONLY,] COMPRESSION |
  NO_COMPRESSION[, CHECKSUM], INIT | NOINIT, STATS = 5` and `RESTORE DATABASE [db] FROM DISK = N'…' WITH FILE = n[,
  MOVE N'…' TO N'…'…][, REPLACE][, CHECKSUM], RECOVERY, STATS = 5`: names bracketed, paths `N'…'` with quotes
  doubled, options from a fixed list. The dialog says first, in a framed sentence, that the file is written and
  read **on the server's disk, by the account the service runs as**; a path must be whole, and a network share
  (`\\host\share`, `//host/share`) is refused (another computer, which the service account would also send its
  login; a copy-only backup runs without `--write`, so a task file could otherwise send a database there). Defaults: copy only (a
  full backup would become the base of the server's own differential backups), checksum, added after the file's
  sets (`NOINIT`). **A copy-only backup that adds its set changes no backup chain and destroys nothing: it runs as
  a backup does; one that is not copy only, or replaces the file's sets, is a write** (confirmed as one, twice on
  production or under D-168's role; `--write` on the command line). Changed by D-186: every server backup is
  asked as a write (twice on production or under a role), and a copy-only one on production needs `--write` on
  the command line, where it then runs (D-165's one exception). Every server backup is refused on a read-only
  connection (it writes on the server): allowing the copy-only kind there is an option the owner could take, not
  taken. The restore reads `RESTORE HEADERONLY` (the newest full set taken, the others pickable), `FILELISTONLY`
  and the server's `InstanceDefaultDataPath`/`LogPath`; under another name than the set's database every file is
  moved there under the new name, each path checked to stay in its folder (separators either way, without case
  for a Windows path), and a name with `/`, `\`, `:`, a leading `.` or a control character is refused. An existing
  database needs "Replace" (`REPLACE`, destructive, asked twice on production). It runs on a session of Kerno's
  own in `master` (outside any transaction, never a query tab's); the driver gives no `STATS` message, so another
  session reads `sys.dm_exec_requests.percent_complete` every half second (a login without VIEW SERVER STATE sees
  only its own session there: no percent, "working…" shown; the test backups ended before the first reading, so a
  percent was never seen here); Cancel sends the driver's cancel (tested on a 30-second `WAITFOR`, ended as
  cancelled at once; a cancelled backup or restore itself was not). "In
  use" is said with what to do (close Kerno's tabs, end other sessions with the session manager): Kerno never sets
  `SINGLE_USER` on its own.
- **BACPAC is not offered.** sqlpackage takes a password or a token only on its command line (`/SourcePassword`,
  `/TargetPassword`, a connection string, `/AccessToken`; no environment variable and no response file in its
  documentation), where any local user reads it in the process list. `tools::mssql::bacpac_command` refuses every
  login with a password in words (tested), turns its usage data off (`DACFX_TELEMETRY_OPTOUT=1`: nothing leaves
  the computer) and refuses a value it would read as its own syntax; no wizard page is built on it. The owner
  could prefer an explicit opt-in.
- **bcp is detected, not run**: Kerno's export and CSV import already move a table's rows, with their checks.
- **Tasks and the command line** (D-165's shape): `execute_script` (its `code_page`, a SQL Server option refused
  elsewhere), `server_backup` (`database` and `path` required; `copy_only` and `checksum` on, `compression` and
  `replace_sets` off) and `server_restore` (`database` and `path` required; `set` the newest full one; `replace`
  and `checksum` off); a restore's moves are never kept, worked out at each run. The dump tools' kinds on SQL
  Server and the server kinds elsewhere are refused by name. `kerno task run` runs the server kinds in `master`
  with their percent lines and Ctrl-C; the guide's `tests/fixtures/tasks/mssql.json` is read by the plain reader
  and the engine-aware one, imported and dry-run by the command-line test. In the window a server task opens its
  dialog on its settings, run with its button (its confirmation); "Save as task…" and "Save task" there.
- **DBeaver import of SQL Server connections** (`dbeaver::map_sql_server`): providers `sqlserver` and `mssql`,
  any driver; `host\INSTANCE` or `instanceName` to the instance; TLS as `SQLServerDataSource` sets Microsoft's
  driver: encrypt (the SSL handler or the `encrypt` property) with `sslTrustServerCertificate` or
  `trustServerCertificate` is require, without it verify-full, encrypt off (DBeaver's default: the login only) is
  prefer with a note; a Java trust store and `hostNameInCertificate` are left out with a note; the password as for
  the other engines (only with "Also import the saved passwords"); Windows, NTLM, Kerberos (`integratedSecurity`)
  and the Entra ID models are imported with a note that Kerno cannot log in that way.
- **Not built**: BACPAC and `bcp` (above); maintenance entries (`UPDATE STATISTICS`, index rebuild: no dialect
  entry exists for SQL Server and the brief made them optional); a cancelled restore's "restoring" database is
  said, not cleaned.
- **Proved**: core unit tests for every builder (the whole argv and environment of each program and TLS level, the
  password only in `SQLCMDPASSWORD`, the scan, the allow-list, the code pages, detection from fake folders, the
  statements, the restore's paths) and the task file; `kerno-mssql/tests/tools.rs` runs the container's ODBC
  sqlcmd through a wrapper given to Kerno as a local client (the same path as an install: detection, command,
  standard-input feed, exit status) and the server's own backup and restore as `sa`; UI tests of the script wizard
  and of both server dialogs (`ui_tests/mssql_tools.rs`); each seen failing under a named mutation. **Only CI
  proves** the Go sqlcmd (not installed here) and sqlpackage's version on GitHub's Ubuntu runner
  (`sqlpackage_where_it_is_installed` prints `SKIPPED` here).

## D-177 — Oracle's client tools: sqlplus, Data Pump on the server, tasks, the DBeaver import (K89 O5b; 2026-12-07)

The last part of M13's "From preview to complete" for Oracle (`docs/plans/M13.md`, row O5): its tools built as the
other engines' are (the wizards, the local clients, D-165's tasks). Oracle's SQL*Plus User's Guide (23ai) and the
`DBMS_DATAPUMP` and `DBMS_STATS` references were read; DBeaver's `ext.oracle` (`OracleConstants`,
`OracleDataSourceProvider`, `OracleAuthModelDatabaseNative`, Apache-2.0) was ported for the import, as its module's
comment says. What is "checked" below was run against `kerno-oracle`'s own SQL*Plus 23.26.4 (`docker exec`, or
the app's run through a wrapper that execs it); SQLcl, `expdp` and `impdp` are not installed on this computer:
their test prints SKIPPED. No new dependency; `Cargo.lock` unchanged.

- **Local clients.** `ClientFamily::Oracle` with `Tool::Sqlplus`, `Tool::Sqlcl` (`sql`), `Tool::Expdp`,
  `Tool::Impdp`, found in Instant Client folders (`/opt/oracle/instantclient_*`, `/usr/lib/oracle/*/client64/bin`),
  Homebrew's SQLcl cask and PATH. A `sql` is SQLcl only beside its `lib/dbtools-sqlcl.jar` (another program has
  that name); otherwise it is neither listed nor asked for its version. Versions: `sqlplus -V`, `sql -V`, and
  `help=y` for Data Pump's clients (`expdp -V` answers LRM-00101). Only `sqlplus` runs.
- **Execute script through sqlplus.** `sqlplus -S -R 3 /nolog`, everything else on its standard input:
  `SET DEFINE OFF`, `SET EXITCOMMIT OFF`, `WHENEVER SQLERROR` and `OSERROR EXIT FAILURE ROLLBACK`, then
  `CONNECT user/"password"@"descriptor"[ AS SYSDBA|SYSOPER]`, then the go-on and substitution lines if ticked,
  then the file, then `.` and `PROMPT KERNO-END-OF-SCRIPT`. **The password** is only in that line: not in the
  arguments (the process list), the environment, the command shown, a log or a task. **The commit gate**:
  `EXIT SUCCESS COMMIT` is sent only once the end line was read and nothing before it stopped the run
  (`StdinPart::AwaitLine`); an `SP2-` line (a line sqlplus could not run and went on after), "Warning: … created
  with compilation errors" and a question (`Enter value for`) end the run, and with `EXITCOMMIT OFF` what was not
  committed is undone (the UI test's mutation: without Kerno's closing line the row is not there). `-R 3` turns
  off `HOST`, `@`, `@@`, `START`, `SPOOL`, `EDIT`, `GET`, `SAVE`, `STORE` and `login.sql` (checked: SP2-0738);
  "Run it anyway" drops it. The descriptor is the driver's own (`tools::oracle::descriptor`, moved from
  `kerno-oracle`'s `connect.rs`), so both reach one address the same way; an SSH tunnel's local port is a mark
  replaced at run time. `NLS_LANG` = `AMERICAN_AMERICA.<charset>`: `AL32UTF8` or a one-byte set; another set is
  refused (a command could be spelt in bytes the scan does not read). **TCPS**: sqlplus checks the certificate
  only against an auto-login wallet, `cwallet.sso` in the connection's wallet folder (`MY_WALLET_DIRECTORY`,
  `SSL_SERVER_DN_MATCH=YES`); without one, through an SSH tunnel, or with certificate files: refused in words.
  Not run against TCPS here (the test wallet has no `cwallet.sso`).
- **The scan: an allow-list, read as sqlplus reads.** After D-176's lesson (a sqlcmd command the scan did not
  know ran), a line at the command level must begin a statement (`SQL_STARTS`), a block (`DECLARE`, `BEGIN`,
  `CREATE [OR REPLACE] [NON]EDITIONABLE FUNCTION|PROCEDURE|PACKAGE|TRIGGER|TYPE`), a comment, `/`, `.`, `(`, or a
  SQL*Plus command of the 23ai list by its abbreviations; anything else is refused ("is neither a statement nor a
  SQL*Plus command Kerno knows"). Client commands need the opt-in. Refused whatever is ticked: `EXIT`/`QUIT`
  before the end, `CONNECT`, `DISCONNECT`, `COPY`, `ACCEPT`, `PAUSE`, `PASSWORD`, `ARGUMENT`, `STARTUP`,
  `SHUTDOWN`, `RECOVER`, `ARCHIVE`, a `WHENEVER` other than `EXIT FAILURE|WARNING|1..255 [COMMIT|ROLLBACK]` (`EXIT
  SQL.SQLCODE` ends with 0 when the number is a multiple of 256), and the `SET` options that change the syntax
  (`SQLTERMINATOR`, `BLOCKTERMINATOR`, `CMDSEP`, `SQLPREFIX`, `ESCAPE`, `CONCAT`, `SQLBLANKLINES`, `EXITCOMMIT`,
  `INSTANCE`; `DEFINE`, `SCAN`, `PAUSE` other than `OFF`; `SQLCASE` other than `MIXED`). Words are split as
  sqlplus splits them: `HO/bin/echo`, `@"f"`, `STAf`, `SPOf`, tab-led lines, `SET DEF"ON"`. A line ending in `-`
  continues: its next line is read as the same command. A statement ends at a `;` ending a line, a blank line, `/`
  or `.`; a block at `/` or `.`. **Comments** (the review of 3fac8fb, each form checked on the server): what
  follows `*/` on its line is a line of its own (`*/ HOST …`, `/* x */ HOST`, `/*x*/HOST` run); `/*x` and `/*+
  hint` open a comment as `/* ` does; a continued line never opens one (`PROMPT a -` then `/* x`: the next line
  runs); a `;` or `/` inside a comment within a statement or block ends it; `REMARK x -` swallows the next line,
  `-- x -` does not. A UTF-16 file, a NUL byte and a block still open at the end are refused.
- **No value Kerno writes changes how the login line is read** (the reviewer's note on e5aedb3, D-182): user (an
  ordinary name, or quoted without `"`, `/`, `@` or a control character), password (no `"`, no control
  character), host, service and SID (no `()='"\`, whitespace or control character), wallet folder (an allow-list
  of characters), role (SYSDBA or SYSOPER), charset (a list). Each field was tried with a line break, a carriage
  return, a lone `/`, `;`, a final `-`, `&`, a double and a single quote and a space: each is refused in words or
  stays inside the line's double quotes (`;` and `&` are inert there, `SET DEFINE OFF` first). Unit test
  `no_value_in_the_login_line_changes_how_sqlplus_reads_it`; server test
  `sqlplus_logs_in_with_a_password_full_of_syntax` (a user whose password is `k;e&y-/@x 'q' -` logs in through the
  real sqlplus).
- **Data Pump on the server.** `DBMS_DATAPUMP` blocks run on a session of Kerno's own: `OPEN`, the log `ADD_FILE`
  first (a refused dump file is still logged), the dump, `SCHEMA_LIST` / `NAME_EXPR` filters (names are refused
  rather than quoted unless plain: Data Pump reads its filters as SQL of its own), `INCLUDE_ROWS` /
  `INCLUDE_METADATA`, `COMPRESSION`, `VERSION`, `REUSE_DUMPFILES`; the import's `REMAP_SCHEMA`,
  `TABLE_EXISTS_ACTION`, and one `EXCLUDE_PATH_EXPR` list: `USER`, `SYSTEM_GRANT`, `ROLE_GRANT`, `DEFAULT_ROLE`,
  `TABLESPACE_QUOTA`, `PASSWORD_HISTORY`, `PROXY`, and `TRIGGER` with "Leave out triggers". A failure in the block
  runs `STOP_JOB(h, 1, 0)` in its handler, so a refused job leaves no master table. A second session reads the
  job's state and its log file back once the log exists and is this job's; Cancel sends `ATTACH` and
  `STOP_JOB(h, 1, 0)`, retried each tick until the server takes it: the job and its master table go, and the
  server deletes the part of the dump it wrote (the log stays). The dialog says first where the file goes (the
  server's disk, its account), lists `ALL_DIRECTORIES` with the user's rights, shows the block and confirms it (an
  import always; twice on production, a role, or a destructive `TABLE_EXISTS_ACTION`; an export when it replaces
  a file); a read-only connection opens neither dialog. Failures are said in words first (no Advanced Compression:
  ORA-00439; the file cannot be written or read; another schema needs `DATAPUMP_EXP|IMP_FULL_DATABASE`; a job of
  that name exists), then the server's text, the detail's repeat of the message said once (seen in the capture).
  The dialog's body scrolls (a finished job's log pushed the buttons out of the window).
- **What the round trip showed: Oracle's limits.** SHOP exported, imported into a scratch schema and compared (as
  SYSTEM: the copy's user cannot read SHOP's dictionary): same objects and row counts, with three things the remap
  does not do. Code that names `shop.` (views, a materialized view, triggers) keeps naming it, so the copy needs
  SHOP's own rights and rights on SHOP's tables, or the import ends with ORA-39082 compilation warnings; a trigger
  written `ON shop.orders` is made on the source's table (hence `skip_triggers`, used by the test); the
  materialized view's comment ("snapshot table for snapshot SHOP.PRODUCT_SALES") differs. Importing a domain into
  another schema needs `CREATE ANY DOMAIN` and `EXECUTE ANY DOMAIN` for the job's user (ORA-31685 otherwise). The
  GUIDE says these.
- **Tasks and `kerno task run`.** `execute_script` (Oracle's `charset`, `substitution`, `go_on_error`),
  `data_pump_export`, `data_pump_import` (with `skip_triggers`); a field of another engine refused as D-176's are;
  `tests/fixtures/tasks/oracle.json` is the GUIDE's example. From the command line a Data Pump task shows its block
  (`--dry-run` stops there) and streams the job's lines; from Tools ▸ Tasks it opens the dialog on its settings.
- **Analyze** is `DBMS_STATS` (DBeaver's "Gather statistics"): `CALL SYS.DBMS_STATS.GATHER_TABLE_STATS('S', 'T')`
  or `GATHER_SCHEMA_STATS('S')`. Checked: a scratch table gets `NUM_ROWS` 10; as `kerno` on `SHOP.ORDERS` the
  server answers ORA-20000 "insufficient privileges", shown as is.
- **The DBeaver import of Oracle connections.** Basic (host, port, service), SID (`@dbeaver-sid-service@` = SID, to
  Kerno's `sid` option), TNS (the alias read from the `tnsnames.ora` DBeaver names, through D-178's parser; Kerno
  keeps the host, port and service, not the alias, and says so; an alias that cannot be read is kept as the service
  with a note; a wallet folder beside it taken), a custom URL (through the dialog's parser, or noted),
  `oracle.logon-as` SYSDBA or SYSOPER kept and said in D-168's words ("Normal" ignored, other roles noted), OS
  authentication noted (Kerno cannot), `oracle.net.wallet_location` taken. The sample project's engine Kerno does
  not have is now Db2.
- **A driver fix found on the way** (f0506ce): the statement cache handed back a cursor Oracle had closed after
  an error raised during a fetch (a LOB read from a missing file); the next run of the same text failed with
  ORA-01002. Statements are no longer cached; `a_query_that_failed_while_fetching_runs_again` runs one three times.
- **Mutations**, each seen failing: `sqlplus_logs_in_on_its_input_and_the_password_is_nowhere_else` (`-R 3` left
  out; the CONNECT line made a plain text part); `no_value_in_the_login_line_changes_how_sqlplus_reads_it` (`plain`
  without its whitespace check; `connect_password` without its control check);
  `glued_and_continued_commands_are_read_as_sqlplus_reads_them` and `every_command_sqlplus_runs_is_found` (words
  split at spaces only; `SET` words split at spaces only; a continued line's next line read as a statement; the
  list of line starts left out); `what_follows_a_comment_is_read_as_sqlplus_reads_it` (the text after `*/` not
  read; a continued line opening a comment); `the_closing_words_wait_for_the_line_and_for_no_stop` (the gate
  always open: "after" printed; never open: the run hangs); `sqlplus_runs_a_script_with_the_login_on_its_input`
  (`SET DEFINE OFF` left out; `EXIT FAILURE` without `ROLLBACK`; the compilation watch left out);
  `sqlplus_logs_in_with_a_password_full_of_syntax` (`SET DEFINE OFF` after the CONNECT line);
  `a_schema_exported_and_imported_elsewhere_is_the_same` (the `REMAP_SCHEMA` step left out; the state line left
  out; the final log read left out); `a_cancelled_export_stops_the_job_on_the_server` (the stop never sent);
  `data_pump_refusals_are_said_in_words` (the ORA-31631 words removed); `analyze_gathers_statistics_or_says_why_not`
  (schema and table swapped); `oracle_connections_are_imported` (the provider left out; the SID left in the
  service; the alias never read); `a_query_that_failed_while_fetching_runs_again` (the statement kept in the
  cache); UI `data_pump_exports_and_imports_from_the_dialog` (the "own disk" sentence left out; the directories
  never read; the confirmation skipped; `TABLE_EXISTS_ACTION` left out of the block),
  `a_read_only_connection_opens_no_data_pump` (the read-only check left out), `oracle_s_script_runs_in_sqlplus`
  (the scan not read; the closing `EXIT SUCCESS COMMIT` left out). The new half of
  `data_pump_failures_are_said_in_words` (the detail's repeat) fails on the old code by construction; it was not
  run as a mutation.
- **Captures** (headless, light and dark, looked at): `docs/screenshots/final/m14-oracle-tools-pump-{export,
  confirm,done,import,import-confirm}-*`. Execute script's wizard, taken later with a client folder under `/tmp`:
  `docs/screenshots/final/m14-oracle-tools-script-*`.
- **Not done.** SQLcl, `expdp` and `impdp` found, not run (the server's Data Pump needs no client); moving a dump
  file between the server and this computer; sqlplus over TCPS against the server (no `cwallet.sso` in the test
  wallet; unit-tested refusals only); a schedule (DBeaver Community has none).
- **Open, for the owner.** "Leave out triggers" is off by default, so an import into another schema can make a
  trigger on the source's table: the dialog and the confirmation say so, and Kerno does not rewrite the code. The
  import never brings users and grants. The scan refuses any line at the command level it does not know, which can
  refuse a script sqlplus would run well (the message names the line): chosen over a list of known dangers.

## D-179 — Review of K90 R3, R4 and R5: Redis and Valkey writes attacked (2026-12-01)

An adversarial pass on the promises R3 to R5 made once Kerno could write to a Redis server: a read-only
connection never sends a write; nothing is sent before the user's last yes; what the confirmation shows is what
is sent; production asks twice; no password reaches the history, the disk, a log or the clipboard; the UI thread
never waits. Every fact was asked of `kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0) in database
3 on `kerno_test:*` keys, or of a RESP listener of the test's own. Worst first.

**What broke, fixed, each with a test seen failing under the named mutation:**

- **A yes spent after the environment came to ask twice.** `edit::changed_since` checked the read-only switch and
  the session, not the rules the dialog was asked under: a write asked once (local), its environment's rules then
  set to ask twice (Settings ▸ Environments; or another environment or role saved from another window, whose
  reconnect waits on its own question) was sent after one click. `edit::asks_twice` is read when the dialog opens
  and again at the yes (`settings_changed`); the console's two asks and the key edits use it. Test
  `a_yes_is_spent_once_and_only_where_it_was_given` (mutation: the rule made false: the `RPUSH` sent, `Int(2)`).
- **The administration's kill spent on another session.** `terminate_client` took the session `turn` gave at the
  yes, which opens a new one when the tab's was closed: a connection opened again while the kill was asked (after
  its host was edited: another server, where the same id is another client) received `CLIENT KILL ID n`. The kill
  is now spent only on the session its list was read from, after the settings check (same test; mutation: the
  session comparison made false: the test's own client killed, "Terminated client N.").
- **What a confirmation runs could be cut out of sight.** `sql_confirm`'s preview was 240 px high with its overflow
  hidden: a 40-command transaction showed its first dozen lines, `EXEC` 544 px below sight. The preview scrolls
  (`overflow_y_scroll`), for every engine. Test `a_long_confirmation_scrolls_to_its_last_line` (mutation:
  `overflow_hidden` as it was: the scroll moved nothing). No scrollbar is drawn: see the open questions. Headless
  captures, light and dark, looked at: `docs/screenshots/final/d179-confirm-long-top-*` and `-end-*` (`EXEC` in
  sight after the scroll), `d179-redis-escaped-fields-*` (a hash whose fields hold a zero-width space, a
  right-to-left override, a decomposed accent, and a value with a line feed, each escaped on its row).
- **A password reached the history four more ways.** A line pasted with a no-break space or typed with a vertical
  tab (`AUTH<nbsp>kerno<nbsp>pw`) is one word to the console's split (and no command to the server, asked past
  Kerno: "unknown command"): refused and kept as typed, in the history and the tab's stored text. Then the
  coordinator's review: such a space beside a password `mask_secrets` masks hid a second one (`CONFIG SET
  requirepass a<nbsp>masterauth pw` kept as `… "***" pw`). And an `ACL SETUSER` argument that is no rule (`on pw`,
  `"on >pw"` in one argument), which the server's error quotes back. Now a line holding a space the split does not
  take, near a word that may be a password's command or parameter, is masked whole, first and whatever
  `mask_secrets` finds (`odd_space_secret`); every console line goes through `mask_text` alone, as the stored text
  does; an `ACL SETUSER` argument that starts with no rule's mark and is no rule's word is masked. Tests
  `a_password_behind_an_odd_space_is_masked`, `an_odd_space_beside_a_masked_password_masks_the_line`,
  `an_acl_argument_that_is_no_rule_is_masked` (core) and `the_history_keeps_a_line_and_never_a_password` widened
  (app); mutations: the odd-space rule false, consulted only when `mask_secrets` found nothing, the ACL arm as it
  was (`hunter2` kept each time).
- **A write cut off was said "Not written".** An edit whose connection was lost, or whose reply could not be read,
  said "Not written: …": the server may have run it. `edit::failed_text` says Kerno cannot tell and to read the key
  again before trying again; the console's lost-connection words say the same of a line that writes. Unit tests
  `a_write_cut_off_is_said_unknown_never_failed`, `a_console_line_cut_off_is_said_unknown` (mutations: the
  `Closed | Protocol` arm removed; the console's sentence as it was).
- **Redirects and refusals of a server's role were raw.** `-MOVED 3999 host:port` read "3999 127.0.0.1:7001
  [MOVED]". `db_error` says, in words, the server's text kept as the detail: a cluster's other node (its address;
  Kerno does not follow redirects; nothing written here), a read-only replica, a server still loading, a busy
  script. `tests/lying_table.rs::a_write_refused_or_cut_off_is_sent_once_and_said`: the listener answers each with
  its error, and closes on another before any reply (`Error::Closed`); each write reached it exactly once: the
  driver (a plain `MultiplexedConnection`) never sends one again (mutation: the plain words taken out).
- **Key names that hide or turn text around.** `KeyName::display` escaped control characters only: a right-to-left
  override in a name turned around the sentence it sat in (an ask's explanation, a notification), a zero-width
  space made two keys look the same. A first, hand-made list was found short by the coordinator's review; the rule
  is turned round (`keyvalue::shows_plainly`): a text shows as it is only when no character is Cc, Cf, Zl, Zp, Co,
  Cs or Cn, none is Default_Ignorable_Code_Point, no space is other than U+0020, no combining mark stands alone (at
  the start or after a space), and the text is NFC (`é` as one code point and as `e` with its accent differ on
  screen); otherwise every byte that is not printable ASCII is escaped. Unicode's data from `icu_properties` and
  `icu_normalizer` 2.4, already in the lock through `url`'s `idna`, now direct dependencies of `kerno-core`
  (`icu_normalizer` without its default UTF-16 features, which would have added two packages): the lock gains two
  edges and no package; `cargo deny` clean. The same function draws the tree, the key tab's title, its rows
  (`cell`: fields, members, values; a line feed reads `\n`), stream group names, and the console's strings, simple
  replies and error texts. Copies (as JSON, the value, the value viewer) stay raw. Tests
  `a_key_name_that_hides_or_reorders_text_is_escaped`, `only_what_is_clearly_visible_shows_plainly` (core; with
  the hand-made list all 17 hostile names showed plainly), `a_row_and_a_console_reply_draw_bytes_as_a_key_name`
  (app; mutation: `cell` as it was).

**What held** (by test where one exists, else by reading):

- **The token.** A yes is spent by the tab that asked (its closure holds its reader); a console's database cannot
  change while a line is asked (`set_database` refuses during a run); a reconnect or the read-only switch while
  asked refuses the write (D-173, and above); the dialog closed by Escape is `declined`; Enter never runs a
  confirmation (`on_ok` false) and a focused button runs on key-up, once per press, held or not (GPUI's keyboard
  click). **Two clicks before the closed dialog is drawn again send once**: dispatched in one frame, the second
  reaches nothing (GPUI drops the closed dialog's listeners); kept as a check in the yes test.
- **The driver's second lock.** No app file but `redis/mod.rs` sends with `confirmed` (the door test); `run_many`
  checks every command before any is sent; a transaction's `MULTI`, commands and `EXEC` are each gated again in the
  driver; the console refuses `MULTI` twice, `EXEC`/`DISCARD` with arguments and `WATCH` inside; `EXEC` cannot be
  queued (it asks); a line that does not split is never sent.
- **The classifier on read-write**, by each server's own table
  (`tests/redis.rs::every_command_the_review_named_asks_on_a_read_write_connection`, nothing sent): `COPY` and
  `RESTORE … REPLACE`, `SORT` and `GEORADIUS … STORE`, `BITOP`, `MOVE`, `RENAME`, `FUNCTION LOAD REPLACE`,
  `FUNCTION FLUSH`, an `EVAL` calling `FLUSHALL`, `SCRIPT FLUSH`, `ACL SETUSER`, `REPLICAOF`, `SLAVEOF`,
  `FAILOVER`, `SHUTDOWN`, `DEBUG`, `CONFIG SET dir` and `dbfilename`, `SAVE`, `BGSAVE`, `FLUSHALL`, `SWAPDB`,
  `CLIENT KILL` and `PUBLISH` are `Write` or `Dangerous` (asked; production twice); `OBJECT FREQ` is a read.
- **Shown is sent** for the key tab's JSON document: re-indented token by token (`pretty_json`: key order, `1.0`,
  big integers kept), sent as typed, only parsed to check it. `SET … KEEPTTL` needs Redis 6; Kerno's floor is
  Redis 7 (a table without key specifications trusts nothing). "Copy as redis-cli commands", read back by
  `cli_split` and run under another name, gives the same `DUMP` (string, hash, list, set; a sorted set the same
  members and scores) and keeps the time to live, odd bytes and `inf`, `-inf`, `1e300` scores included
  (`a_key_copied_as_commands_comes_back_the_same`).
- **Secrets elsewhere**: the console logs no line; a reply goes to its block only (not to the history nor the
  restored tab; to the clipboard only on the user's copy). A connection's password and the URL forms: none of
  D-167's code changed.
- **M13's "Safety rules"**, bullet by bullet: the read-only allow-list behind Kerno's list (D-169's tests and the
  lying table, green); the commands refused on every connection (`always_refused`, unchanged, D-171's tests);
  `MULTI`/`EXEC` only on a console's connection (the shared reader classifies as read-only: refused); the asks
  (above, by each server's table); `KEYS` refused on production (D-173's test); no pending edits (each edit one
  command). `ACL_WORDS` is the rule words of both servers' ACL documentation, not read from a server (`COMMAND
  DOCS` lists no rule words): a word it lacks is masked, never shown, so a miss over-masks only.

**Open product questions** (described, not decided):

1. *The confirmation over-masks.* `mask_secrets` masks every argument after any word `auth`/`auth2` (D-171's fail
   closed), and the confirmation shows the masked line: `DEL auth k1 k2` asks as `DEL auth "***" "***"`, `HSET h
   auth x role admin` as `HSET h auth "***" "***" "***"` (the key tab's form on a field named `auth` too): the user
   confirms keys and values they cannot see. Options: (a) in the confirmation, mask only the commands that take a
   password (`AUTH`, `HELLO`, `MIGRATE`, `CLUSTER MIGRATESLOTS`, `ACL SETUSER`, `CONFIG SET`, `SENTINEL`), what is
   kept staying fail closed; (b) show the confirmation unmasked (it is on screen only), mask only what is kept;
   (c) keep it. *Decided (D-180):* masks by each command's shape, everywhere (confirmation, history, stored text);
   fail closed only where Kerno cannot know the shape; the dialog says when it hides a password. Built.
2. *A console reply holds secrets.* `CONFIG GET requirepass`, `ACL LIST`/`ACL GETUSER` (hashes), `INFO` (a module's
   settings), `HELLO`: the reply tree shows them and Copy puts them on the clipboard, while the administration
   masks by name. Options: mask `CONFIG GET` pairs by `names_a_secret` in the tree with a "show" toggle, or keep
   (the user asked). `CONFIG GET` on read-write also asks as a write ("Send this write?", production twice): it
   is `@admin @dangerous` and refused on read-only, so the gate gives `writes: true`. *Decided (D-180):* replies
   keep what the server sent (the user asked); a dangerous command that changes nothing asks as what it is, never
   as a write, and is recorded as a read. Built; the console's proof against the servers not run (Docker down).
3. *`EVAL_RO`/`FCALL_RO` run unasked on a read-write connection*, as M13's "Safety rules" chose (the server refuses
   their writes), while a read-only connection asks for the busy-loop risk, which is the same on both. Options:
   ask on both, or keep. *Decided (D-180):* ask on both. Built.
4. *An edit on a value that changed.* The ask says the value Kerno read; the edit is one command on the key as it
   is: `SET … KEEPTTL` replaces a key whose type another client changed meanwhile, `HSET`/`LSET` replace another
   client's change; the tab reads again after, the dialog's words then out of date. Options: `WATCH` + a read +
   `MULTI`/`EXEC` (refuse when changed), a Lua compare-and-set (a script: asked as such), or keep. *Decided
   (D-180):* `WATCH`, the read, `MULTI`/`EXEC`, on a connection of its own. Built.
5. *Production's two clicks can be one double-click* (two clicks about 100 ms apart, a frame between): arm, then
   run. Options: ignore a run-click within some ms of arming, move the button, type the connection's name, or keep.
   *Decided (D-180):* the armed button takes no click for 600 ms, drawn disabled, every engine. Built.
6. *`CONFIG SET dir` / `dbfilename`*, the classic way to write a file on the server, is asked (twice on
   production), not refused. Options: refuse both in Kerno, or keep. *Decided (D-180):* kept as asked, with a
   sentence on what the server does on its machine (a fixed list). Built.
7. *Look-alike letters* (`user:а` Cyrillic and `user:a`) show alike. Options: escape a name that mixes scripts
   (`unicode-script` is in the lock), a "show bytes" toggle in the tree, or keep. *Decided (D-180):* kept as
   letters, said in the guide.
8. *The scrolling preview draws no scrollbar*: the user may not see there is more. Options: the kit's `Scrollbar`,
   or a line "N lines: scroll to read them all". *Decided (D-180):* both, every engine. Built.

**A slow server** (held, D-167's "not tried"): `a_slow_server_never_holds_the_window` runs the app against a RESP
listener of the test's own whose `GET` takes 2 s: running the line returns at once with the line in flight, Stop
ends the run, Cmd+W with a line in flight closes the tab at once and the console's connection is seen closed by
the listener; each line reached it once. Seen passing only (no fix).

**Not tried, by name:** a hostile fake server's
scan (a cursor that never ends, the same page for ever, a 10 MiB page) and a reply of the wrong shape to each
command the app sends; the memory proofs (a 512 MB string, a 1,000,000-field hash, a 10,000,000-item list, a
console reply of 1,000,000 items); a key whose type changes between `TYPE` and the read; `MOVED`/`ASK` through the
app's edit path (the driver's words are tested, the edit's words by unit test); an `EVAL` whose script text holds a
password (`redis.call('AUTH', …)`: not masked; the server refuses `AUTH` in scripts); every `CONFIG GET` parameter
and `INFO` field of both servers listed against the masks, a module's own configuration; `AUTH` inside a
transaction or a script in the slow log; paste, drag and drop and the palette on a read-only connection beyond
D-173's tests; 10,000 queued lines; the app quitting with a dialog open (by reading: the callback never runs).

**Checks run** (2026-12-01): fmt; clippy `-D warnings` on the workspace (all targets); `cargo deny check`;
`kerno-core` 909 unit tests (2 ignored) and its integration binaries (`ai` 7, `openssh` 15, `password` 2,
`sql_hard_inputs` 47, `ssh` 11, `windows` 3), twice; `kerno-redis` 8 unit, `lying_table` 2, `read_sweep` 1, `redis`
15, twice, both servers required; the app's test binary in pieces: its unit tests 307/307, `ui_tests::redis`
43/43, `ui_tests::critique` 85/85, the other UI tests 749/749 (1,184 in all); `tests/cli.rs` 33/33,
`tests/mcp.rs` 19/19. One run of the administration tests failed once in SQL Server's
`the_admin_tab_lists_and_terminates_sessions` (another agent works on that server); it passed alone and in the
whole binary: no code of this change runs there.

## D-178 — Oracle's connection side complete: users who log in, TCPS proved, wallets, `tnsnames.ora`, an expired password (K89 O5c; 2026-12-01)

The five points between Oracle and "complete" on the connection side (M13 ▸ From preview to complete), and the
three D-166 had not tried. Each test below ran green against `kerno-oracle` (Oracle AI Database Free 23.26.4)
before 20:14 on 2026-12-01, and where a mutation is named it was seen failing under it; the tests named "not run
under a mutation" were not; after that the Docker daemon stopped answering
(every container, every agent's), so what came after is said as not run.

- **`tnsnames.ora` aliases** (`kerno_core::tnsnames`, the environment a value: `TnsEnv`). The file Oracle's
  client reads (`TNS_ADMIN`, then `ORACLE_HOME/network/admin`, then `~/.tnsnames.ora`), or one the user picks;
  `IFILE` (relative to the including file, 8 deep, a loop refused), `#` comments, entries over several lines,
  `A, B = (…)`, names without case. Each alias's descriptor goes through the **existing**
  `parse_oracle_connect_string`, so D-166's refusals hold (several addresses, a failover list, a key Kerno does not
  read); an alias defined twice is refused naming both places; a value that is not a descriptor is refused; a
  file over 1 MiB, brackets 32 deep or never closed are refused. **Decided**: `SSL_SERVER_DN_MATCH=yes` (Oracle
  Cloud's files have it) is accepted as what the driver always does, `no` refused (killed by that arm removed). Unit tests:
  `tnsnames::tests::*` (`aliases_are_read_with_their_descriptors` and `hostile_files_are_read_safely` killed by the
  comments not stripped; `what_cannot_be_used_is_refused_in_words` was committed red, its line numbers wrong,
  and fixed after: its mutation run counts for nothing); the dialog's menu beside Host (Oracle only),
  `ui_tests::oracle::a_tnsnames_alias_fills_the_fields_and_a_refused_one_says_why` (killed by `pick_alias` not
  filling the form). Found while testing: a long refusal under Host widened the row past the dialog
  (`min_w_0`), and the line saying where the aliases come from pushed Read-only out of reach when no file was
  found (said only when there is a file now).
- **A user who logs in.** `kerno_oracle::create_user_sql(&NewUser)` and `alter_user_sql(&UserChange)` write each
  statement twice: `run` with the password, `shown` with `IDENTIFIED BY "***"`; `CreateUser`, `NewUser` and
  `UserChange` have a `Debug` without it. The form (`oracle_user.rs`, **Create user…** on the database and on a
  schema, **Change user…** on a schema, Oracle's menus only: `actions_for`): name, password twice, default and
  temporary tablespace from `USER_TABLESPACES`, a quota, ten privileges and roles, locked, expired; the change:
  new password, lock or unlock, expire, a quota. Its preview and the confirmation (`Statement::Fixed(shown)`) hold
  `***`; the confirmation's run gets the statements with the password, run one after the other on one session
  (`execute_all`). Drop is the schema's existing **Drop with cascade…** (`DROP USER … CASCADE`). Tests:
  `dialect::tests::a_user_s_password_is_never_in_what_is_shown` (killed by `CreateUser`'s `Debug` showing `run`);
  `tests/oracle/users.rs::a_user_made_by_the_form_logs_in_within_its_rights` (not run under a mutation) (its quota refuses rows, ORA-01536,
  its missing `CREATE VIEW` refuses a view, locked refused, unlocked with a new password logs in);
  `ui_tests::oracle::the_user_form_makes_a_user_who_logs_in_and_never_shows_its_password` (production: asked
  twice, nothing on the server after the first click; the form's preview and the confirmation's hold `***` and
  not the password, and no history entry holds it (notifications cannot be read by a test: their text was read in
  the code); the user logs in and creates a table; Change user locks it, then a new password unlocks it), killed by
  the preview built from `run` and by `execute_all` given `shown` (the server then made a user whose password is
  `***`: Oracle takes it, so the mutation is a real leak path, now tested);
  `navigator::actions::tests::oracle_menus_have_its_users_and_no_other_engine_s_do` (not run under a mutation). Logs: read in
  the code, not captured: the navigator's writes are not in the history and nothing in the path logs a statement.
- **TCPS proved.** The slim image has no Java, so `orapki` cannot run: `scripts/test-env.sh` writes the server's
  auto-login wallet itself (a server certificate for `DNS:localhost` only, signed by the test CA; `ewallet.p12`
  with `openssl pkcs12`; `cwallet.sso` = Oracle's 77-byte header, the PKCS #12 password DES-CBC encrypted, then the
  same PKCS #12; format from the open-source ssoDecrypt's reader, tried on the server first).
  `tests/fixtures/oracle-tcps/tcps.sh` (the image's startdb hook: every start, and again in place) runs a second
  listener, `KERNO_TCPS`, with its own Oracle Net files, TCPS on 2484 (host 52484), `FREEPDB1` and `FREE` registered
  statically; it ends by logging in as KERNO over TCPS and fails the start otherwise. The first listener and the
  database's files are untouched. Recreated from this branch at 19:40: healthy in 42 s, fixture present. Tests
  (`tests/oracle/tls.rs`): **D-155 was right, and more**: require, verify-ca and verify-full each refuse
  `127.0.0.1` (the certificate names `localhost`), a CA that signed nothing, and no CA at all (require is not
  "encrypt without checking"); `stop_over_tcps_is_cancel_sql_or_the_words_to_disconnect` (KERNO: the words; the
  session closes at once and the server ends it when the sleep does; SYSTEM: `CANCEL SQL`, ORA-01013, same
  session; not run under a mutation). The levels' test was killed by require mapped to plain TCP. **TCPS through an SSH tunnel stays refused**: the driver takes
  the TLS server name from the address it dials (the tunnel's entrance), and `SSL_SERVER_CERT_DN` is parsed by
  oracledb but never used in its check (`transport.rs`); building it would need the driver to take a name apart
  from the address. A client certificate on the listener: not asked (`SSL_CLIENT_AUTHENTICATION=FALSE`), see
  wallets.
- **Wallets.** oracledb reads one file, `<folder>/ewallet.pem`; an encrypted PKCS #8 key in it is opened with
  `set_wallet_password`; when it holds a key, its certificates are the client's chain and **only the web's
  authorities** are trusted for the server (`transport.rs` `populate`). So: a **Wallet folder** field and a
  **Wallet password** on Oracle's TLS tab; the folder is the `wallet` option (exported, not a secret, `~`
  expanded), given to the driver as it is (never copied); the password is a fourth secret of a connection
  (`wallet-password` in the secret store, `Secrets::wallet_password`, `ConnectParams::wallet_password`), sent only
  with a folder. A folder with only `ewallet.p12` or `cwallet.sso` is refused naming the file and `openssl pkcs12
  -in ewallet.p12 -out ewallet.pem`; a folder beside the CA or client files, on a plain-TCP level, missing, or a
  password without a folder: refused. Tests: `connect::tests::a_wallet_folder_is_read_as_it_is_or_refused_in_words`;
  `tls::a_wallet_folder_is_read_and_its_password_used` (a CA-only `ewallet.pem` connects, the folder unchanged; a
  client wallet with an encrypted key, made by `test-env.sh`, refused with a wrong or no password in the driver's
  words, and with the right one fails on the server's certificate: **mutual TLS with a private CA is not possible
  with this driver**, said in the dialog), killed by the password not passed;
  `ui_tests::oracle::a_wallet_folder_on_the_tls_tab_is_kept_and_connects` (the option saved, the password in the
  secret store only, not in the settings nor an export; connects over TCPS), killed by the option not written.
  Adding the field touched every `ConnectParams` and `Secrets` literal (other engines' tests and tools included:
  `None`).
- **An expired password.** oracledb sends a new password in the login (`set_new_password`, `AUTH_NEWPASSWORD`).
  `kerno_oracle::change_expired_password(params, new)` logs in once that way (through the relay or the tunnel) and
  closes; the manager asks on ORA-28001 (`InputRequest::NewPassword`), changes it, then connects with the new one
  and saves it where the old was (as a password typed at a prompt). ORA-28002 is no error to the driver: after an
  Oracle connect the app reads `USER_USERS` (`PASSWORD_EXPIRY_SQL`) and warns once with the day when it says
  `EXPIRED(GRACE)`. ORA-28001's words now say a new one is asked. Tests:
  `tests/oracle/users.rs::{an_expired_password_is_changed_as_the_user_logs_in,
  a_password_in_its_grace_period_logs_in_and_says_when_it_expires}` (a profile with a one-second life; not run
  under a mutation);
  `ui_tests::oracle::{an_expired_password_is_changed_when_connecting,
  a_password_in_its_grace_period_is_said_after_connecting}`, killed by the ORA-28001 arm removed and by the
  expiry check not called.
- **D-166's three.** `ui_tests::oracle::a_tab_whose_session_was_killed_runs_again` (`ALTER SYSTEM KILL SESSION`
  as SYSTEM: the tab runs on a new session, the connection stays); `ui_tests::multi_run::an_oracle_target_runs_beside_postgresql`;
  `ui_tests::ai::the_context_of_an_oracle_connection_holds_names_only` (names Oracle, its schemas and
  `SAMPLE_TYPES`; no password, `IDENTIFIED BY`, `VALUES '`, `PASSWORD`; the body is the preview). These changed no
  code: regression tests, not run under a mutation.
- **Captures** (headless, light and dark, looked at): `docs/screenshots/final/m14-oracle-connect-{alias-picker,
  alias-refused,alias-filled,tls-wallet}-*`. Not taken (they need the server, down): the user form with its masked
  preview, its confirmation, the expired-password question.
- **Not done, Docker down after 20:14**: the Oracle driver suite whole, twice (run by part only, once: `users::`,
  `tls::`, `connection_failures…`, `tcps_on_the_plain_port…`; its unit tests whole), the app's oracle and
  connections UI modules whole (each test of this part was run alone and passed before then), the three captures
  above, the `~` expansion of the wallet folder against the server (unit-tested only, after 20:30), CI's run of
  the new compose service
  (`ci.yml` unchanged: it runs `scripts/test-env.sh up … --oracle`, which now generates the wallet and starts the
  TCPS listener; not run on Linux here). A fresh volume (re-seed and TCPS together) was not tried: only a new
  container on the existing volume and the script run again in place.
- **Taken later (D-177's session, server up):** the three captures above, headless, light and dark, looked at:
  `docs/screenshots/final/m14-oracle-connect-{user-form,user-confirm,expired}-*`.
- **Open, for the owner.** The wallet password is a fourth key per connection in the secret store, read with the
  others (a missing key: no keychain prompt, read once). `cwallet.sso` could be read by Kerno (its format is now
  known) but is not: it would mean parsing PKCS #12 with a new dependency. The navigator's "Create schema" keeps
  `NO AUTHENTICATION` beside "Create user…".

## D-180 — Redis and Valkey after the review: D-179's eight questions decided and built (K90; 2026-12-01)

The owner's delegation decided D-179's eight open questions (he can veto); each answer is written under its
question in D-179. What was built, how it was proved, and what could not be: **the Docker daemon hung at about
20:16** (no container answered and both Redis seeds were gone; only the owner may restart it), so every proof
against `kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0) dates from before then, and what came
after was proved without a server or is said "not run".

1. **The confirmation shows the command as it is sent.** `mask_secrets` reads each command's shape: `AUTH` (all),
   `HELLO` (after its `AUTH`, from its first argument), `MIGRATE` (by its shape only when port, database and
   time-out are numbers, then after `AUTH`/`AUTH2` up to `KEYS`, the password itself hidden whatever it is; else
   after its first `AUTH` word), Valkey's `CLUSTER MIGRATESLOTS` (the two words after `AUTH`, whatever they are,
   then up to the next `SLOTSRANGE`), `ACL SETUSER` (as D-179, its user's position too), `CONFIG SET`, `SENTINEL`
   and `FT.CONFIG SET` (the word after any argument naming a password, without pairing; only the reading
   subcommands left alone), a script body naming `auth` or `pass` (`EVAL`, `EVAL_RO`, `SCRIPT LOAD`, `FUNCTION
   LOAD`) masked whole. Every other command both servers list (`KNOWN_COMMANDS`, 477 names, both servers'
   `COMMAND LIST`) is shown as typed; a command neither lists, `MODULE` and a script's own arguments stay fail
   closed. `COMMAND DOCS` is not read at run time: a test checks that the commands whose documented arguments
   name a password are exactly `AUTH`, `HELLO`, `MIGRATE` (and `CLUSTER MIGRATESLOTS` on Valkey). The dialog adds
   "The password is hidden here; it is sent as you typed it." One D-171 expectation and one D-175 one changed by
   design: the keys after `MIGRATE … KEYS` are no longer masked. Tests: core
   `only_a_command_that_takes_a_password_is_masked`, `a_malformed_line_of_a_password_command_stays_masked` (the
   coordinator's review: 15 of its 19 lines shown by the first version), every D-171/D-179 masking test green;
   driver `the_masks_know_every_command_and_every_password_argument` (both servers, before 20:16); UI
   `the_confirmation_shows_the_command_as_it_is_sent` (both servers, before 20:16; seen failing with the shape's
   match taken out).
2. **A read is never asked as a write.** `CommandTable::changes_nothing` (no known writer, no script, no `write`
   flag or `@write`, keys only read): the gate asks such a dangerous command (`CONFIG GET`, `ACL LIST`, `ACL
   GETUSER`, `SLOWLOG GET`, `KEYS`) as an administration command, `writes: false` (one ask on production,
   recorded as `Confirmed`). Replies stay as the server sent them; a reply goes to no history, stored text or log
   (by reading: the history and `stored_text` take the masked line; the console logs no line). Test:
   `what_changes_nothing_and_what_the_server_does_on_its_machine` (recorded tables, no server; seen failing with
   `changes_nothing` reading Kerno's list alone). **Proved on both servers through the app on 2026-12-07
   (D-181):** the ask and the reply's absence from the history and the stored text.
3. **`EVAL_RO`, `EVALSHA_RO`, `FCALL_RO` ask on read-write too**, with the busy-loop reason, as no write. Tests:
   the classifier's table and `refusals_say_why_and_shared_connections_stay_free` (seen failing with the arm
   taken out). Proved in the app on both servers on 2026-12-07 (D-181).
4. **An edit writes only if the value is still the one shown.** `Reader::write_if_unchanged` opens a console
   connection of its own: `WATCH` the key(s), the guard's reads (type, then `GET`, `HGET`, `LINDEX`, `ZSCORE`
   compared as a number, `SISMEMBER`, `XRANGE id id`, `EXISTS`), `UNWATCH` and "Changed since Kerno read it, so
   nothing was written: it now holds “…”" when one differs, else `MULTI`, the one command, `EXEC`; a nil `EXEC`
   is the same refusal, never the command's reply; the connection is closed on every way out. On set a string,
   change or remove a hash field, set a list item, change a score, remove a set or sorted-set member or a stream
   entry, rename (and `RENAME` over a taken name, both keys watched), TTL, delete, the JSON document, from the tab
   and the tree; a new key's `EXISTS` inside the lock. The recorder has `Sent::Lock`. Tests: UI
   `an_edit_of_a_value_changed_since_it_was_read_writes_nothing` and `each_edit_of_each_type_sends_the_command_
   it_shows` (both servers, before 20:16); unit `a_nil_exec_is_a_change_never_the_command_s_reply` (seen failing
   with the nil arm made `Written(Nil)`), `a_guard_compares_what_the_dialog_showed`,
   `a_changed_key_is_said_with_what_it_holds_now`. The UI test's own mutation (the comparison made true), not
   run then, was run with both servers up on 2026-12-07 (D-181): it fails.
5. **Production's second yes needs a second gesture**, every engine: `sql_confirm::ARM_PAUSE` 600 ms (macOS's
   default double-click interval is 0.5 s), the button drawn disabled and `confirm` refusing meanwhile. Tests:
   `production_s_second_click_needs_a_second_gesture` (PostgreSQL) and `production_s_second_yes_takes_a_second_
   gesture` (both Redis servers): a click at once, Space, Enter and a click 50 ms short are not taken, one after
   runs once (seen failing with the guard and the disabled state taken out). The fixture's click waits out the
   pause and turns motion off once time has passed (a dialog closed later would otherwise linger in its exit).
   The confirmation-heavy UI modules passed with it before 20:16.
6. **What makes the server write a file or load code** (`CONFIG SET dir`/`dbfilename`/`appendfilename`/
   `appenddirname`, `SAVE`, `BGSAVE`, `BGREWRITEAOF`, `DEBUG`, `MODULE LOAD`/`LOADEX`, `REPLICAOF`/`SLAVEOF` a
   host): still asked, one sentence more (`server_side_effect`). Tested by the same classifier test, and in the
   app on both servers on 2026-12-07 (D-181).
7. **Look-alike letters**: kept as letters, said in the guide.
8. **A confirmation taller than its box shows that it scrolls**, every engine: the kit's scrollbar always drawn,
   and "N more lines below: scroll to read them all" from the scroll position (by the lines' average height: a
   long wrapped line makes it count fewer). Test: `a_confirmation_taller_than_its_box_says_it_scrolls` (no
   server; seen failing with its condition false). Captures, headless, looked at:
   `docs/screenshots/final/m14-redis-safe-scroll-*`, `-armed-*` (the button in its pause), `-armed-ready-*`.

**The attacks D-179 did not try:**

- *A scan whose cursor never moves* (the server answering the cursor sent): broke by reading (the tree would read
  the same page for ever, Stop the only way out); fixed in `RedisTree::page`: stopped, said, the keys kept.
  Unit test `a_scan_whose_cursor_does_not_move_stops` (seen failing with the check out). A cursor that moves
  through empty pages for ever still reads on, with Stop between pages (a `MATCH` on a large database does
  that legitimately). Not driven through a GPUI test with a fake server.
- *A 512 MB string*: held by reading (the key tab reads `STRLEN`, then 64 KiB `GETRANGE` pages; an edit is
  offered only when the whole value is on the page, and its guard's `GET` is then at most 64 KiB). Not proved
  by a fake server.
- **Not done** (Docker down, or time): the rest of the hostile server (0 keys per page for ever beyond the
  above, a 10 MiB page, a cursor that is not a number, a reply of the wrong shape to each command); the memory
  proofs of a 1,000,000-field hash, a 10,000,000-item list and a 1,000,000-item console reply, and the bound on
  a console reply (the reply is still received whole; only its drawing is cut); a key whose type changes between
  `TYPE` and the read or between pages (an edit's own change is now caught by item 4); `MOVED` and the refusals
  through the UI's edit path; `AUTH` inside a transaction or a script in the slow log; the table of every
  `CONFIG GET *` parameter and `INFO` field of both servers against the masks, and Redis 8's modules'
  configuration; paste, drag and drop, the palette and every shortcut on a read-only connection; 10,000 queued
  lines in a `MULTI`.

**Checks run** (2026-12-01): fmt; clippy `-D warnings` on the workspace (all targets) after each commit;
`cargo deny check` (clean); `kerno-core`'s `keyvalue` unit tests 20/20; `kerno-redis` unit tests 9/9 and
`lying_table` 2/2 (its fake server); the app's unit tests of `redis::` and `sql_confirm::` and the scroll test
35/35; before 20:16, `ui_tests::redis` (with the new tests), `environments`, `backup_simple` and the
confirmation-heavy modules (257 of 258 then: the one `backup_simple` failure fixed and re-run). **Not run:** the
`kerno-core` and `kerno-redis` suites twice, the whole app binary, `tests/cli.rs`, `tests/mcp.rs`: the servers
they need are behind the hung Docker daemon. The Redis part of these ran on 2026-12-07 (D-181); the SQL servers'
part still waits for them.

## D-181 — Redis and Valkey: D-180 proved on the servers, and the attacks it left (K90; 2026-12-07)

D-180 was merged with part of it "written, not run against the servers" (the Docker daemon hung at 20:16 on
2026-12-01). On 2026-12-07 `kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0) were up with their seed
(and no other test server, on purpose: the owner was importing data on this Mac). First what was merged unproved,
run on main's code; then the attacks D-180 lists as not done. Every fix has its test, seen failing under the named
mutation (a temporary switch in the code, taken out before each commit).

**1. Proved on the servers.**

- The suites at the base (765b68a): `kerno-core` unit 933/933 (2 ignored), twice; `kerno-redis` unit 9, `redis`
  16 (the SSH tunnel part of `tls_is_kerno_s_own_and_checks_what_each_level_promises` skipped: `kerno-ssh` down),
  `lying_table` 2, `read_sweep` 1, twice each; the app's unit tests 312/312; `ui_tests::redis` 47/47; the other UI
  modules 847/847, of which 604 printed a SKIPPED line for a SQL server that was down (PostgreSQL 505 lines, MySQL
  58, SQL Server 30, Oracle 26, MariaDB 15, the legacy ones 32): the confirmation, tabs, admin, query-tab and
  data-tab tests that need PostgreSQL or MySQL (D-180's item 5 changed `sql_confirm` for every engine) still have
  to run with those servers up, `production_s_second_click_needs_a_second_gesture` (PostgreSQL) among them.
- Items 2, 3 and 6 through the app on both servers, read-write, local and production
  (`reads_scripts_and_server_side_effects_ask_as_what_they_are`): `CONFIG GET` and `ACL LIST` ask "changes nothing,
  but it is an administration command", never with a write's words nor armed (production: its run ask, then this
  one, no second click), are recorded as a read's yes, and their reply reaches no history entry and not the stored
  text; `EVAL_RO` asks on read-write with the busy-loop reason, a no sends nothing, a yes runs it; `CONFIG SET dir`,
  `SAVE`, `BGSAVE`, `BGREWRITEAOF`, `DEBUG`, `MODULE LOAD`, `REPLICAOF` ask with their sentence, all declined (the
  servers' configuration never changed), none sent. Seen failing with the gate's `changes_nothing` arm out, with
  `EVAL_RO` read as a read on read-write (D-173's rule), and with `server_side_effect` answering `None`. A first
  mutation (the core's read-only-script arm alone) did not fail: the app's gate asks such a script with its
  read-only reason anyway, the arm is a second lock. No log line holds a reply (by reading: the console logs none).
- Item 4: `an_edit_of_a_value_changed_since_it_was_read_writes_nothing`, green on both servers, failed with the
  guard's comparison made true (the other client's value replaced; the refusal never came).
- `ui_tests::redis` 48/48 then.

**2. The attacks.** A RESP server of the tests' own (`Fake`, replacing D-179's `Slow`) answers Kerno's connect with
Valkey 9.2.1's saved command table, so every command is classified as on the real server, then each test's own
answers.

- *A hostile scan* (driver and tree). Broke three ways, fixed: a reply of the wrong shape or a cursor that is not
  a number made an error holding the whole reply's debug text (a 10 MiB line on screen); a page of 200,000 names
  was held and 400,000 `TYPE`/`PTTL` pipelined; empty pages whose cursor moves on read on for ever, Stop the only
  way out. Now `RespValue::shape` says a reply by its kind and size; a `SCAN` page of more than ten times its
  `COUNT` is refused before any type is asked (`PAGE_OVERSHOOT`); one "Load more" reads at most 256 pages
  (`PAGES_PER_LOAD`), then pauses, says so and offers Load more again (a `MATCH` on a large database reads many
  empty pages legitimately). Stop proved between slow pages. Tests `a_hostile_scan_and_a_replica_s_refusal_are_said_
  in_words` (driver), `a_load_more_pauses_after_its_pages`, `a_hostile_scan_stops_in_words` (GPUI): seen failing
  with the cap out, the bound out.
- *The key tab against a hostile server.* Broke: a page larger than asked was held whole, a cursor that was not a
  number ended the paging silently, a wrong shape showed as an empty page, `WRONGTYPE` was said raw. Each page is
  now checked (`GETRANGE` at most 64 KiB, `LRANGE` 1,000, `ZRANGE`, `XREVRANGE`, `TS.RANGE`, `HSCAN`/`SSCAN` a
  numeric cursor and at most ten pages: a small hash comes whole whatever `COUNT` says); a JSON document is checked
  against the limit by its length too, not only by `MEMORY USAGE`; the server's type and encoding words are kept
  to 2,048 bytes. Test `the_key_tab_holds_a_page_whatever_the_server_says`: seen failing with the page check out
  (5,000 items held) and with `WRONGTYPE` raw.
- *Memory.* A 512 MB string (the fake says `STRLEN`) is read 64 KiB at a time, last page by offset, never `GET`, no
  whole-value edit offered; a 1,000,000-field hash and a 10,000,000-item list hold one page of 1,000 (same test).
  The console kept a whole reply and cut only its drawing; it now keeps at most 100,000 items and 8 MB of strings
  of a reply (`KEPT_ITEMS`, `KEPT_BYTES`), chosen off the UI thread, every kind of reply named in the cut (no
  catch-all: an attribute-wrapped reply passed whole in the first version, the coordinator's review), and the
  block says what it kept and to narrow the command; a frame builds rows only for the children shown (it built a
  row for each of a million). A server's error text is kept to 2,048 bytes (`RespValue::error_text`, in the
  driver's `db_error` and wherever the app builds one), in the block, the history and every message. **Limit,
  said:** the client library reads a reply whole before Kerno sees it (`redis` 1.8.3 grows its buffer with what
  arrives, it allocates nothing from an announced length): a 1 GB reply passes through memory once; what stays is
  bounded. Tests `the_console_keeps_a_bounded_reply`, `a_wrapped_reply_and_a_long_error_are_bounded` (an
  attribute around a million items, a 10 MiB error line), `an_attribute_nested_in_a_map_is_cut` (unit: its reply
  and its own attributes huge): seen failing with the bound out, the attribute passed whole (200,001 items kept),
  the error text kept whole.
- *A key whose type changes* after `TYPE` or between two pages: "This key changed type while Kerno read it…
  Refresh"; while its tab is open, the next read says the same, and an edit is refused by D-180's lock.
- *`MOVED`, `ASK`, `READONLY`, `LOADING`, `BUSY` through the UI's edit path*, the fake answering as a server does
  (`MOVED`/`ASK` at `WATCH`, `LOADING`/`BUSY` at the guard's first read since `WATCH` passes both, `READONLY` when
  the write is queued, then `EXECABORT`). Broke for the replica: "Transaction discarded because of previous
  errors" was said. The driver now says a queued command's own refusal when `EXEC` aborts, in the edit's lock and
  the console's transactions. Test `an_edit_refused_by_the_server_s_role_is_said_in_words` (a failed edit's words
  are recorded for the tests, `record::Said`): seen failing with the queued refusal not looked for.
- *Passwords.* `AUTH` inside a transaction or a script as a slow log can show it (fake replies; the real servers
  write `(redacted)` and refuse `AUTH` in scripts): masked, held
  (`a_password_inside_a_transaction_or_a_script_is_masked_in_the_slow_log`). The table of every `CONFIG GET *`
  parameter and `INFO everything` field of both servers against the mask (`every_parameter_and_field_that_names_a_
  secret_is_masked`; seen failing with the mask reading `pass` only): below. Nothing showed. The slow-log test
  was seen failing with `mask_secrets` left out of `logged_command`.
- *Read-only.* Three writes pasted into the console and run, then every palette command of a Redis connection
  (169) and every default shortcut (112), on the console and on a key tab, each followed by Enter and Escape: no
  write reached the fake, and the sweep ran the console's lines again, each refused
  (`a_read_only_connection_sends_no_write_from_any_key_or_command`). Held. The test itself broke first: it focused
  the console without making its tab active, and after a split or a duplicate a run went to another tab, so the
  sweep ran nothing (it now activates each tab by its entity and asserts the console ran). Seen failing: the paste
  asks instead of refusing with the read-only door open. With the three read-only checks opened together (the
  door, the core's writer list and the table's allow-list), the confirmation still held: a write waits for the
  user's yes, and Enter on it declines. The sweep's own "no write received" assertion never failed under any of
  these mutations; its strength is the paste's and the "every line the sweep ran was refused" checks. Each check
  alone was not mutated. The fakes now hold the servers' shared lock: their writes,
  recorded as Valkey, reached `the_preview_sends_nothing_but_reads` (run alone, it reads the recorder) once.
- *10,000 lines queued in a `MULTI`.* Broke: the console took each line by calling itself, and 10,000 queued lines
  overflowed the stack (the app would have crashed). Lines are now taken in a loop. They ask once and are sent
  once, in one transaction (2.2 s to queue and ask, 3.3 s sent and answered, debug build; the queueing runs on the
  UI thread). Test `ten_thousand_queued_lines_ask_once_and_are_sent_once`: seen failing (stack overflow) with the
  recursion back.

**The mask table** (both servers, 833 rows on Valkey 9.2.1, 1,074 on Redis 8.12.0; names only, never values):

| List | Name | Holds | Shown |
| --- | --- | --- | --- |
| config | `requirepass` | the default user's password | masked |
| config | `masterauth`, Valkey's `primaryauth` | the primary's password | masked once set (empty here) |
| config | `tls-key-file-pass`, `tls-client-key-file-pass`, Valkey's `tls-alt-key-file-pass` | a private key's passphrase | masked once set (empty here) |
| config | `tls-auth-clients`, `tls-auth-clients-user` | a setting, no secret | masked (the name says `auth`: over-masked) |
| config | `masteruser`, `primaryuser` | a user name | shown (empty here) |
| config | `aclfile`, `tls-key-file`, `tls-client-key-file`, `tls-alt-key-file`, `tls-cert-file`, `tls-ca-cert-file`, `tls-dh-params-file`, `dir`, `dbfilename`, `logfile` | the path of a file that holds a secret or data | shown: a path, not the secret |
| config | Redis 8's modules (`search-*` 70-odd, `ts-*`, `bf-*`, `cf-*`, `json-*`), `search-ext-load`, `search-friso-ini` | settings and paths | shown: none holds a password |
| info | `cmdstat_auth`, `errorstat_NOAUTH`, `errorstat_WRONGPASS`, `latency_percentiles_usec_auth`, `acl_access_denied_auth` | counters | masked (over-masked, as D-175 chose) |
| info | every other field of every section, Redis 8's modules' included | figures, names, paths | shown |

Every name that says `pass`, `auth`, `secret`, `token` or `cred` is masked, and no shown value holds a test password
(`requirepass` is `kerno_test_pw` on both servers).

**Not done.** The SQL servers' UI tests (down on purpose); drag and drop on a read-only connection (no drop target
takes a Redis command); a key name of 10 MiB in the tree (held, drawn whole: rare, a label cut would be the fix); a
`BF.INFO` of a hostile size (a map, not paged); the app quitting with a dialog open (by reading, as D-179).

**Done since** (D-184 says how and why):

- *The UI thread with 10,000 queued lines:* the console draws its newest 200 lines' blocks, the earlier ones said
  and offered; a frame went from 350 ms to 22 ms (debug). `ten_thousand_queued_lines_ask_once_and_are_sent_once`.
- *A key name of 10 MiB:* drawn cut past 1,024 bytes, the bytes left out said, in the tree, a tab's title, the
  dialogs, notifications and the console's completion; a console line and a confirmation's line past 4,096 bytes;
  copied and sent whole.
  `a_key_name_of_ten_mebibytes_is_drawn_cut`.
- *A `BF.INFO` of a hostile size:* more than 64 fields refused in words; each field, value and time-series sample
  drawn up to 1,024 bytes. `a_module_read_of_a_hostile_size_is_refused_or_cut`.
- *Drag and drop on a read-only connection:* no drop target sends a command. The app's drop targets are a tab
  dropped on the tab bar or a pane (it moves the tab), a connection dropped on a folder (it moves the saved
  connection) and the kit's table header (it reorders columns); the kit's editor takes no drop, of text or of a
  file. Nothing to test with the recorder.
- *Quitting with a confirmation open:* `quitting_with_a_confirmation_open_sends_nothing` (local, and production
  armed): the quit happens, the fake received no write.
- *The reply read whole by the client library:* `redis` 1.8.3 offers no maximum reply size and no streaming
  read (its parser takes a bulk string's announced length from a buffer that grows with what arrives;
  `pipeline_buffer_size` counts requests, not bytes): said in one sentence in the guide's console part.

**Checks run** (2026-12-07, at aeef867): the app's Redis tests (`redis` filter: unit and `ui_tests::redis`)
90/90; `kerno-core` unit 934/934 (2 ignored); `kerno-redis` unit 9, `redis` 17, `lying_table` 3, `read_sweep` 1;
`cargo fmt --check` clean; `cargo clippy --workspace --all-targets -D warnings` clean; `cargo deny check`: bans,
licences and sources ok, advisories fail on `serde_json` < 1.0.157 (RUSTSEC-2026-0649, -0650, published that
day; the lockfile is unchanged since D-180: fixed on main by `cargo update -p serde_json`, 1.0.157, which the merge brings).

## D-182 — Review of K88 S5 and K89 O5: SQL Server's and Oracle's copies, compares and tools attacked (2026-12-07)

An adversarial review of D-172, D-174, D-176 and D-178 at f608537, against `kerno-mssql` (ODBC sqlcmd 18.7 in the
container), `kerno-oracle`, `kerno-postgres`, `kerno-mysql` and `kerno-mariadb`. D-177 (Oracle's `sqlplus` and Data
Pump) was not in the base: its attacks are left to its own review. Every fix has its test, seen failing under the
named mutation (a temporary switch in the code, taken out before each commit).

**Broke, fixed.**

- **A schema-compare script ran a statement the source chose on the target** (`sql::split::breaks_inside`,
  `compare::batch_line_inside`). SQL Server keeps `CREATE PROCEDURE p AS SELECT 1\nGO\nSELECT 2` as one procedure
  (`GO` is an alias there; seen on `kerno-mssql` with `sp_executesql`), and Oracle keeps a module that does not
  compile, its text as written (seen on 23ai: `BEGIN NULL; END;\n/\nCREATE TABLE …` stored INVALID, and `GET_DDL`
  gives it back so). The query tab splits at those lines, so the script ran the module's first half, then the
  tail as a statement of its own, on the target. A definition with such a line inside its code is now a note in
  the script, not written: any `GO` line with code after it; a `/` line except where `GET_DDL` joins the parts of
  one object (before the body of the same type or package, once; before the trigger's last `ALTER TRIGGER <same
  name> ENABLE|DISABLE;`, nothing after). A first fix (e5aedb3) let `CREATE`, `ALTER` and `GRANT` pass after a `/`
  line; the coordinator's review found it, and through the app on `kerno-oracle` that rule created
  `<target>.MARK` (`ui_tests::compare::an_oracle_module_with_a_slash_line_in_its_code_is_not_written`, which also
  applies a real package, type and trigger). In a string or a comment the lines end nothing (the lexer's tokens,
  q-quotes included): tested. Killed by the check answering `None` and by e5aedb3's word list.
- **A copy cut numbers in silence** (`transfer::fitted`, `transfer/oracle.rs::number_change`). Appended into an
  existing column, SQL Server stored a float's 1.5 as 1 in an `int` and PostgreSQL's `1e-05` as 0.00 in a
  `decimal(10,2)` (seen on `kerno-mssql`: `INSERT … VALUES (1.5, 1e-05)`); PostgreSQL stores 1.5 and 2.5 as 2 in an
  `integer` and `1e-05` as 0.00 (seen on `kerno-postgres`), and an exponent hid digits from Oracle's scale check. A float's exponent is now written out as text
  (no digit changes) before the checks, and the whole-number and scale checks run with SQL Server or Oracle on
  either side. Tests: `transfer::tests::a_number_the_target_would_cut_is_refused_both_ways` and
  `oracle::tests::a_number_oracle_would_round_is_found` (killed by the whole-number check gated on Oracle again,
  and by the exponent left as it was); `ui_tests::transfer::a_float_sql_server_would_cut_is_refused_in_an_append`
  (both tables refused, nothing written; under the gate mutation "2 written").
- **sqlcmd ran client commands the scan let through** (`tools/mssql.rs::command_of`). 18.7 reads a colon command
  glued to its argument: `:r/x.sql`, `:r"x.sql"`, `:R"…"`, `:r-x`, `:r$(F)`, `:out/x`, `:OUT"x"`, `:out'x'`,
  `:Error"x"`, `:perftrace/x` all ran (files read and written by the run); the scan wanted a space after the name.
  After a colon, only a letter or a digit continues a name now (`:rx`, `:r1`, `:r_x`, `:r.x` reach the server as
  T-SQL: refusing them costs nothing). Killed by the old rule. Held: `$(CMD)` at the start of a line is never a
  command (sqlcmd reads commands before it substitutes); abbreviations (`:o`, `:err`, `:conn`, `:q`) are not
  commands; `:on error ignore` in any spelling is refused.
- **A server backup path named another computer** (`tools/mssql.rs::check_server_path`; found by reading Windows'
  path rules, the test server runs Linux: nothing ran on Windows). `/\host\share\x.bak` passed
  (Windows reads `/` as `\`); then, after the coordinator's review, the check was found to be a list of spellings:
  `C:\Backup\NUL`, `D:\Backup\x.bak:hidden`, `C:x`, `\??\UNC\…` and `/??/UNC/…` passed. A drive's path now goes
  through `local_path::is_local_file`'s allow-list, a path rooted at `/` is judged as that drive's (`?`, `*`
  refused). Killed by the old checks.
- **`tnsnames.ora`** (`tnsnames::read_file`). An `IFILE` naming a device passed the size check (a device says
  length 0: `/dev/zero` would be read without end, a pipe would block); the first fix checked the kind on the path
  and read the path again. The file is now opened once, its handle must be a file, and no more than 1 MiB is read
  whatever its size said (the devices seen on macOS). An `IFILE` is judged on Windows (by reading its rules) by `local_path::is_local_file` (`include_refusal`, pure,
  tested on every system): on the path as written, and on where a relative one leads from the including file's
  folder (one beside a file the user keeps on a share stays on that share). Killed by the handle's check removed,
  the read's bound removed, and the refusal always `None`.
- **The DBeaver import's file** (`dbeaver::read_file`, the same pattern): opened once, a file, at most 64 MiB.
- **A schema-compare script changed a type without a word** (`compare::table_diff`). SQL Server's `ALTER COLUMN`
  rounded a decimal's scale, a `datetime2`'s fraction and a float made `real` (seen); the script now says before
  each type change that the server converts the values and a narrower type can round or cut them. Killed by the
  note removed.
- **The data compare said "the same rows"** (`data_compare_tab.rs`) when a column was left out (a row version, a
  `sql_variant`, an Oracle object, one not ticked), which may differ. The notice now names the columns compared:
  "The two tables hold the same rows in the columns compared (id, name, …)". Killed by the old words
  (`ui_tests::data_compare::tables_with_the_same_rows_say_so`).

**Held** (tried, no change): a copy's refusal before anything is written, and a refused batch leaving the earlier
ones (the existing tests); `IDENTITY_INSERT` turned off after a failure and a cancel; a read-only target refused
before any statement; the server backup and restore refused on read-only, a restore always a write, `--write` and
the environment's refusal in `kerno task run`; the password of sqlcmd only in `SQLCMDPASSWORD`, shown `•••`; a
data-compare key only one the target holds unique; Oracle's `NUMBER` read as plain digits (no exponent), so its
values meet the scale checks.

**Open, for the owner** (described, not decided).

- The copy-only server backup without `--write` (D-176): it reads every used page of the database (I/O on the
  server for its length), writes a file on the server's disk the size of the data (less with compression), and
  each run adds a set to the file (`NOINIT`): a scheduled task fills the disk. By Microsoft's documentation it
  takes no lock that blocks writers (not measured). Options: keep; ask `--write` on production; refuse `NOINIT` growth past a size.
  **D-186**: asked as a write in the window (twice on production); `--write` on production from the command line,
  where it then runs (D-165's one exception); the growth is said, `INIT` never chosen by Kerno.
- A restore with "Replace" ticked into a database that does not exist writes `REPLACE`, which also lifts SQL
  Server's check against overwriting files that are not the database's (a detached database's files at the same
  path). Options: write `REPLACE` only when the database exists (recommended); keep. **D-186**: only when it
  exists, read on the server at Start.
- A SQL Server source is read at the default isolation: while the copy writes a batch, the server stays blocked
  sending the next rows and keeps the lock of the row or page it stopped at; a writer of that page waits for the
  next batch. Not measured. **D-186**: measured; a writer of that page waits for one batch, a change of the
  table's structure for the whole read (with `READ_COMMITTED_SNAPSHOT`, only the latter); no change, the guide says
  it.
- A schema-compare script's narrowed type is said, not asked as destructive: the query tab asks as for any write.
- Other source text pasted into a compare script as written (Oracle's `CHECK` conditions and column defaults keep
  their line breaks) can hold a `/` line too, but only as a division in an expression that must be valid: what
  follows starts with an operand and holds no `;`, so it runs as one statement that fails. Not changed; the
  "Show DDL" and source-editor paths run text the user sees, on the server it came from.

**Not tried**: D-177 (`sqlplus`, Data Pump: not in the base); the Go `sqlcmd` (the scan's fix was proved with ODBC
18.7 only); a Windows server (the path rules are read, not run); a session time zone other than UTC, NUL bytes in
text and LOBs past 16 MiB in a copy; a case-sensitive (`_CS_`) SQL Server collation in the data compare. (Tried in
D-186.)

**Checks run** (2026-12-07, at 8a5b536): `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`
and `cargo deny check` clean; `kerno-core` unit 939/939 (2 ignored) and its integration tests (ai 7, openssh 15,
password 2, sql_hard_inputs 47, ssh 11, windows 3), twice; `kerno-mssql` unit 31, compare 2, dialect 10,
introspect 5, mssql 17, tools 4, twice; `kerno-oracle` unit 36, lifetime 1, oracle 51, twice; the app's UI
modules transfer 25, compare 11, data_compare 11, tool_wizards 15, tools_menu 3, backup_simple 10, tasks 5,
mssql_tools 3, mssql 22, dbeaver_import 8, tool_passwords 1, oracle 21 of 22; `tests/cli.rs` 33, `tests/mcp.rs`
19. The one failure, `ui_tests::oracle::an_oracle_connection_is_made_tested_and_opened` (line 244, "Stop needs the
ALTER SYSTEM privilege" not painted), fails the same way alone; neither the test nor the dialog changed since the
base (the sentence came with D-178): left to D-178's owner.

## D-184 — Redis and Valkey: what D-181 left, bounded where it is drawn (K90; 2026-12-07)

D-181 left six points. Each fix has its test, seen failing under the named mutation (a temporary switch in the
code, taken out before the commit). Fake servers only: no command reached `kerno-redis` or `kerno-redis8`.

**1. The UI thread with 10,000 lines queued in a `MULTI`.** Measured (debug build, probes in the test): the loop
that takes the lines is linear, 117 ms for 10,000 (about 12 µs a line: split, mask, gate, block, history entry
handed to the background executor); it was not the 2.2 s. A frame was: the console laid out every block of every
line run, 10,002 here, 350 ms a frame (33 ms building the elements, the rest layout and paint), and every frame
after the run too, for as long as the tab was shown. Decided: the console draws its newest 200 blocks
(`BLOCKS_SHOWN`); above them a button says how many earlier lines are not drawn and shows 200 more (the pattern of a
reply's "Show 100 more"). The blocks are kept as before. After: a frame 22 ms with the ask open, 10 to 17 ms after
the run; queued and asked 1.4 s, of which the loop is 117 ms (the rest, not measured part by part, holds the
confirmation of 10,002 lines and the 10,000 history inserts, which the test's executor runs on its one thread and
the app on the background executor). The loop stays on the UI thread:
linear and 117 ms in debug, it is not worth a second thread. The test bounds a count, not a time (blocks painted
at most 200 with 10,001 queued; at most 400 after one "show more"): a time bound would flake on this shared
machine. Seen failing with every block drawn (10,000 painted).

**2. A key name of 10 MiB.** `redis::label` draws at most 1,024 bytes of a name (`NAME_SHOWN`), a character cut in
two left out whole, then "… (N bytes not shown)": the tree's rows (groups and keys), a key tab's title (and so the
tab bar and the close and quit questions that list titles), the value viewer's header, a stream group's name, every
dialog and notification that says a name (`edit::shown`), the console's `RENAME` ask, the key names the console's
completion offers (it inserts them whole); the tab bar's tooltip is the title. The history list was already bounded:
a line of it is cut at 160 characters with "…" (`library::one_line`), without the count. The console's own line
above its reply and each command of a confirmation are cut past 4,096 bytes (`LINE_SHOWN`). This narrows D-179's
"what is run can all be read" for a line of more than 4 KiB: the check that what is shown reads back as what is sent
still runs on the whole lines; only what is drawn is cut, and says so. What stays whole: what is sent, "Copy name",
"Copy name for redis-cli", the filter's match (on the whole name, nothing drawn), and the name field of the rename
and duplicate forms (an editor, where the user edits the whole name: a 10 MiB name there is the kit's editor's to
hold). A tree row is truncated to the sidebar's width, as any long row (by reading: `.truncate()`), so the count
said may be out of sight there (a tab's title too, in the tab bar); the dialogs and the notifications show it. Test
`a_key_name_of_ten_mebibytes_is_drawn_cut` (a fake whose scan gives one name of 10 MiB and 11 bytes): the tree's
label ends with the count, is under 2 KiB and is painted (the row records its label for the tests since this
change); the key tab's title (as Kerno hands it to the tab bar) ends with its count; no text the window paints and
records for the tests reaches 8 KiB, with the tree, the key tab, the delete's confirmation, then a console line
naming the key shown; "Copy name" copies every byte; the declined delete sends nothing; the console's completion
offers the name cut and inserts it whole; the console's `GET` sends it whole. Seen failing with `label` returning
the whole name, with the confirmation's lines drawn whole (`LINE_SHOWN` out of `ask`), and with the console's line
drawn whole. The completion's cut was not mutated.

**3. Module reads of a hostile size.** The key tab reads `JSON.GET` (bounded since D-181), `TS.RANGE` (a page of
1,000, bounded), `VCARD` (an integer) and `BF.INFO`. `BF.INFO` answers five fields: a reply of more than 64
(`INFO_FIELDS`) is refused in words by its shape and size, never held; each field and value, and each time-series
sample, is drawn through `label`. Test `a_module_read_of_a_hostile_size_is_refused_or_cut` (a fake with Redis
8.12.0's saved command table): 100,000 fields refused ("a map of 100,000 …"), a 10 MiB `Size` drawn cut. Seen
failing with the field count's check out and with the fields drawn whole.

**4. Drag and drop on a read-only connection.** No drop target sends a command (D-181's "done since").

**5. Quitting with a confirmation open.** `quitting_with_a_confirmation_open_sends_nothing`: a console's `SET`
asked, on local and on production with its second click armed; Quit through the app-wide handler a dialog's
keyboard reaches; the quit is requested and the fake received no write. Held: nothing to fix. The test's own
strength was checked with a click on the confirmation's button before its Quit: the `SET` reached the fake and the
test failed.

**6. The reply read whole.** `redis` 1.8.3 (its pinned source read): no maximum reply size, no streaming read; a
reply passes through memory once. The guide says what Kerno bounds (what it keeps and draws) and what it cannot.

**Checks run** (2026-12-07 and 08): the app's Redis tests (`redis` filter: unit and `ui_tests::redis`) 93/93, no
`SKIPPED` line; `kerno-core` unit 934/934 (2 ignored); `kerno-redis` unit 9, `redis` 17, `lying_table` 3,
`read_sweep` 1, twice each (both servers up); `cargo fmt --check` clean; `cargo clippy --workspace --all-targets
-D warnings` clean; `cargo deny check`: advisories, bans, licences and sources ok. The commits were split by hunk;
each was not built alone.
they need are behind the hung Docker daemon.

## D-185 — Review of D-177: Oracle's client tools attacked (2026-12-07)

An adversarial review of sqlplus's Execute script, Data Pump on the server, tasks and the DBeaver import, each
attack tried against `kerno-oracle` (SQL\*Plus 23.26.4 in the container) or in a unit test, worst first. What
broke is fixed with a test seen failing first (the mutation named in each test's comment); what is a product
choice is left open below.

1. **The site profile undid Kerno's settings.** `$ORACLE_HOME/sqlplus/admin/glogin.sql` runs before Kerno's
   first line and again after each login, and `-R 3` does not turn it off. A profile with `SET CMDSEP ON` cut
   the CONNECT line at a `;` of the password and printed the rest in an SP2-0734 line, into the run's log;
   after the login it turned `DEFINE`, `CMDSEP`, `AUTOCOMMIT` and `WHENEVER … CONTINUE` back on, so
   `PROMPT a;DISCONNECT` ran DISCONNECT where the scan saw a prompt. Now `SET DEFINE OFF` and `SET CMDSEP OFF`
   come before CONNECT and every setting the scan relies on is set again after it (`BEFORE_LOGIN`,
   `AFTER_LOGIN`, with a unit test that each setting the scan refuses is in the second). Server test with a
   profile of its own (a scratch `ORACLE_HOME` of symlinks in the container).
2. **A line sqlplus ignores desynced the scan.** A line longer than 4998 bytes is ignored whole (SP2-0027):
   a statement it opened never opens and the next line runs as a command where the scan read statement text.
   Refused in every mode (2498 bytes before 12.2 or when the version was not read). Measured on 23.26.4: the
   limit counts bytes (AL32UTF8), a trailing `\r` is not counted (Kerno counts it: one byte too strict), and
   it is checked on the line as written: a line pushed past it by `&` substitution is kept whole and fails
   when it runs (SP2-0341, the statement not run), the next line staying in the statement as the scan reads
   it; DEFINE took a 1,000-byte value, so 240 is not this version's limit. Proved on 23.26.4 only: an older
   client (19c, 21c Instant Client) may measure the line after substitution, which was not run here.
3. **PING and OERR were read as harmless.** PING reaches any host and port from this computer; restricted mode
   refuses both (SP2-0738): client commands now, asked like HOST.
4. **A Data Pump job was left running unsaid.** Escape, the backdrop or the close button closed the dialog while
   its job ran on the server; now `may_close` refuses with a notification while it runs (the footer's Close is
   not drawn then), and a dialog dropped anyway (its window closed) sets its cancel so the run stops the job:
   that last path is not proved by a test, and quitting the app may end the runtime before `STOP_JOB` is sent.
   A run that failed otherwise (its session lost) asks the server (`job_left`, at most 15 s) and says what is
   left: a job still executing with the statement that stops it (proved on the server), one its session left
   before it started (UNDEFINED, which `ATTACH` answers ORA-31626: seen) with the `DROP TABLE` of its master
   table (the words unit-tested; the drop itself not run on the server). The dialog and `kerno task run` both
   say it. Server test: SYSTEM ends Kerno's two sessions once the export executes.
5. **The DBeaver import opened folders of another computer.** `@dbeaver-tns-path@` was read (`tnsnames.ora`)
   and stated (`ewallet.pem`, `cwallet.sso`) while the preview was drawn, before `local_path` judged it, and
   `oracle.net.wallet_location` was kept as the wallet option unjudged; on Windows a `\\host\share` folder
   logs in there. Both now pass `local_path` first, a refused one said as a note; sqlplus's TCPS wallet folder
   too, before its `cwallet.sso` is looked for (that test runs on Windows only).
6. **A custom URL's password was shown.** The import's note echoed DBeaver's URL whole, and a thin URL may hold
   `user/password@` (which the parser refuses): only what follows the last `@` is said.

**Held:** the password is in no argument, environment, process list or shown command, and ECHO ON does not
echo CONNECT; `ORACLE_PATH`, `SQLPATH`, `TWO_TASK`, `LOCAL`, `ORACLE_SID` and `NLS_LANG` are stripped, and
`login.sql` is not read from the working folder; SET abbreviations match sqlplus's; `@` and HOST inside a
statement do not run; CREATE TYPE and `BEGIN;` open PL/SQL mode; FEEDBACK OFF hides no compilation warning;
Data Pump's job, directory and file names take safe characters only; a read-only connection opens neither Data
Pump dialog, the CLI refuses an export on one and needs `--write` for an import; Analyze is a write; SQLcl is
never run.

**Open (product choices, not taken):**
- *The log file.* Every run writes `<file stem>.log` with `reusefile`: an import of `x.dmp` overwrites the log
  of the export that made it. Options: (a) keep it (DBeaver's and `impdp`'s default); (b) `<stem>-import.log`
  for imports; (c) a timestamp in every log's name. Recommended: (b), one line, both logs kept.
  → D-187: (b), named before the run; a log of that name there is said and replaced (as Data Pump does).
- *The log read back.* The whole log is read with `TO_CLOB` every second, unbounded; a long import's log grows
  to megabytes. Options: read from the last offset (`DBMS_LOB.SUBSTR` past what was read), or cap the
  shown log at its last 1 MiB. Recommended: the offset.
  → D-187: read from the last offset, 64 KB a read, followed at its end; 400 lines shown, the rest counted.
- *The end mark.* Read in the code, not tried on the server: a script that prints `KERNO-END-OF-SCRIPT`
  itself (`PROMPT KERNO-END-OF-SCRIPT`) releases `EXIT SUCCESS COMMIT` before Kerno's own mark is seen, so
  that run loses the gate's check that sqlplus reached the script's end at the command level. sqlplus reads
  its input in order and `EXITCOMMIT` is off, so no harm was shown; the check is simply not made. Recommended:
  a random mark per run (one line).
  → D-187: a random mark per run; the hole was real (a row committed after a failed compile), now tested.
- *Triggers on a remapped import.* The CLI's announce line does not say that triggers fire when
  `skip_triggers` is off; the dialog's confirmation does.
  → D-187: the CLI says the dialog's sentence (and what TABLE_EXISTS_ACTION does) before it runs.

**For D-182's areas (named, not changed):** `tnsnames::read_file` has no bound on a special file
(`/dev/zero`) given as the top file.

Commits: 943b7c52 (1, 2, 3), 103ff2ef (2's substitution measure), efd82411 (4), 9e49b84f (5), 2606eac3 (6).

## D-183 — The Preview tags of SQL Server, Oracle, and Redis and Valkey: removal written and held; docs and stated limits (M13 wave 5; 2026-12-08)

M13's "From preview to complete" (the owner, 2026-12-01) removes an engine's **Preview** tag on a rule, not on a
feeling. Wave 5 writes the removal, the docs (S6, O6, R6), the limits said in the app and the captures, in commits
that merge apart. **The tags are not removed on main by this decision**: three conditions are left, and none holds
for any of the three engines on 2026-12-08.

1. **The reviews' verdicts.** D-182 (SQL Server's and Oracle's copies, compares and tools): SQL Server keeps its
   tag until what D-182 could not try has run (the Go `sqlcmd`, which CI's Ubuntu runner has, and a Windows
   server). D-185 (Oracle's tools) has not given its verdict. D-181: Redis and Valkey are fit once a person has
   tried them by hand.
2. **The whole check green on GitHub's three systems**, on the commit that is released.
3. **A pass by hand in the real app** on each engine. None has been made (the previews had none either).

An engine whose three conditions hold loses its tag; the others keep it. The owner decides (`TODO(owner pass)` in
`docs/release-notes/v2026.12.1.md`).

**The removal, in commits of their own.** `feat(connections): … lose the Preview tag` removes
`engine_logo::is_preview` and the dialog's `preview_tag` (all three at once: no engine is left with the tag, so the
code goes rather than an empty list); the three dialog tests no longer look for it; the new
`ui_tests::connection_feedback::no_engine_is_offered_as_a_preview` sees every card of `Engine::ALL` drawn and none
with D-158's `engine-preview-<engine>` element, seen failing with the tag drawn again on Oracle's card. Its limit: a
plain "Preview" string drawn without that id and without `test_text` is not recorded by the kit's test support;
only the capture would show it. `docs: … once the Preview tags are gone` goes with it: the guide's headings and
the READMEs without "(preview)" (the old `#…-preview` anchors kept for the 2026.11.7 notes' links), the
`m14-engines` captures and their FEATURES row. To hold the tags, leave out those two commits; to remove one
engine's tag only, `is_preview` comes back with that engine's arms left out. Windows stays a preview (its README
lines, the install tables, the release workflow): untouched.

**Every stated limit said where a user looks.** Already in the app and kept as it was: Windows authentication and
Kerberos (`SQL_LOGIN_ONLY` under the password menu, and its disabled item), the server's `PRINT` messages
(`Dialect::unshown_messages`, said in the messages of a run that holds one), Redis Cluster and Sentinel (refused at
connect in words, `error::explain`), a cancelled SQL Server restore that leaves a database "restoring" (the restore
dialog), Redis on the command line and `kerno mcp` (refused in words), a copy with SQLite (refused in words,
`transfer.rs`), `bcp` (Settings ▸ Local clients lists it as found). Added:

- No vendor logo: the engine card's cylinder says why on hover and to a screen reader (`engine_logo::no_logo`, the
  glyph's tooltip and description). Test `an_engine_without_its_logo_says_why_on_its_card`, seen failing with
  `no_logo` answering `None` for Oracle.
- BACPAC (D-176): SQL Server's backup dialog says it is not offered and why (`server_backup_dialog::NO_BACPAC`),
  asserted in `sql_server_backs_up_and_restores_on_its_own_disk` (needs `kerno-mssql`), seen failing with the
  sentence not drawn.
- Wording that still said "preview" of an engine: a large JSON value's sentence in the Redis key tab, the Redis
  driver's crate doc ("not offered to users yet"); the engine picker's no-match sentence now names Oracle; the
  About window names every engine.
- The engine picker: Redis's card (with its subtitle) was taller than SQL Server's and Oracle's beside it, seen in
  the capture: the rows stretch their cards to one height.

**Docs that hold whether the tag stays or goes.** GUIDE: SQL Server's "Not there yet" completed (Kerberos,
`RAISERROR` below 11, `bcp`, the maintenance entries); the three intros list what each does and point at the end
of their part for what it does not; Redis's says it edits and has the administration. Oracle's "Not there yet" and
tools part are D-177's. READMEs (en, fr, es, ko): Redis no longer "keys browsed and read only"; "Version
2026.11.7" kept. ROADMAP: the three under "Built for 2026.12.1" with the three conditions, what is left of each
under item 4. ARCHITECTURE: eight crates, the key-value trait beside the driver trait, the Redis `Reader` that sends
a write only with the user's `Yes`. THIRD_PARTY_NOTICES: the DBeaver classes the SQL Server and Oracle drivers were
checked against (each file already named them; Oracle's tools of D-177 are not listed here). FEATURES: a row per
driver (K88 S0–S3, K89 O0–O3, K90 R0–R1) and this decision's. The 2026.12.1 notes, a draft: the tag, D-185, the
pass by hand and the CI as `TODO` lines.

**Captures.** `docs/screenshots/final/m14-engines-light.png` and `-dark.png`: the engine picker without the tags,
drawn headless with Metal by a temporary harness (`gpui::HeadlessAppContext`, `gpui_apple`'s text system and
headless renderer, a dev-dependency never committed). The older `m13-mssql-picker`, `m13-oracle-picker` and
`m13-redis-dialog` captures show the tag; they stay as the record of D-158, D-163 and D-164.

**Not done here.** The three conditions above; `tools::NO_SQL_SERVER_TOOLS` and `NO_ORACLE_TOOLS`, whose words
("does not run … yet") are stale but sit in D-177's files; the doc places listed in PROGRESS that wait for D-185.

**Checks run** (2026-12-08, on this branch, base f608537): `cargo fmt --check` clean; `cargo clippy --workspace
--all-targets -D warnings` clean; `cargo deny check` ok. The app's tests by filter: `connections::`,
`ui_tests::connection_feedback`, `engine_logo`, `brand::`, `server_backup_dialog` 41/42; `ui_tests::mssql` (with
`mssql_tools`) 26/26 on `kerno-mssql`; `redis` 90/90 on both Redis servers; `tests/cli.rs` 33/33, `tests/mcp.rs`
19/19. The one failure, `each_secret_is_read_once_per_run`, is not this decision's: it counts 3 secrets and a
connection has 4 since D-178 added `wallet-password` (main's test at f4b92656 still expects 3; not run there). Not run, at the
coordinator's word: `ui_tests::oracle*` and the Oracle driver suite (another agent held the shared Data Pump
names). The three new tests' mutations were each seen failing.

## D-186 — D-182's open questions decided and built, and the attacks it left (2026-12-08)

Decided under the owner's delegation (he can veto), on D-182's base (183bfa2e). Every fix has its test, seen
failing before the fix or under the named mutation.

**The three questions.**

- **`REPLACE` only over a database the server holds** (`tools/mssql.rs::server_restore_sql`,
  `database_exists`). Seen on `kerno-mssql`: restoring into a new name with `MOVE` onto a detached database's files
  fails with error 3142 without `REPLACE`, and overwrites them with it. Whether the database exists is read on the
  server again when Start is pressed (not when the file was read), so the statement the confirmation shows is the
  one sent; `kerno task run` reads it the same way. Tests: the unit test (mutation: `options.replace` alone), and
  `ui_tests::mssql_tools::sql_server_backs_up_and_restores_on_its_own_disk` (the copy dropped, then made, behind
  the open dialog).
- **Every server backup is a write** (`server_backup_dialog.rs`; D-176 changed): the window asks it as one, twice
  on production or under a role, copy only or not; it says under the "replace" box that each backup added makes
  the file grow on the server's disk and that Kerno never replaces the sets on its own. From the command line a
  copy-only backup added to its file needs `--write` on production and then runs there: **the one exception to
  D-165's refusal of writes on production** (the coordinator's decision, the owner can veto it), because it
  changes no database and no backup chain, and backing production up from a scheduled command is the task's main
  use. A restore, a backup that is not copy only (it resets the differential base) or that replaces its file's
  sets, and every other write stay refused on production with `--write`. Its announcement says the statement, the
  server path and that the file grows. Tests: `ui_tests::mssql_tools::a_copy_only_server_backup_asks_twice_on_production`
  (mutation: the old `writes`), `tests/cli.rs::the_guide_s_task_files_import_and_build_their_commands` (mutations:
  `server_file_on_production` always false, the exception dropped).
- **What a copy holds on a SQL Server source**, measured on `kerno-mssql` (a throwaway probe, not kept): a cross
  join read with `MAXDOP 1` and the client paused 4 s, as while a batch is written. Under READ COMMITTED (locking)
  the server waits in `ASYNC_NETWORK_IO` holding a shared `PAGE` lock on the page it reached and the table's
  `OBJECT IS`: a write on another page went through in 70 ms, one on the held page timed out after 2 s (1222)
  until the client read on (then 60 ms), `ALTER TABLE` timed out. With `READ_COMMITTED_SNAPSHOT` on, only the
  `OBJECT Sch-S` is held: every write went through, `ALTER TABLE` timed out. A copy of 100,000 rows in batches of
  1,000 saw the same locks (the slowest writer 341 ms; Docker's proxy buffered about 10 MB, so the stalls were
  short). A writer waits for one batch, never for the whole copy; a change of the table's structure waits for its
  whole read. No change; the guide says it.

**The main session's question on `breaks_inside`**, proved on `kerno-oracle` (23ai; `split.rs` unit test and
`ui_tests::compare::a_fake_body_in_an_oracle_package_spec_runs_nothing_on_the_target`, mutation `depth = 0`): a
package spec whose stored text holds a `/` line and a body of its own, then the real body, is a note (two bodies);
without a real body the fake one is written as the package's body, one `CREATE` of the same package per part (the
target then has a valid body where the source's spec is INVALID: separate `PACKAGE_SPEC` and `PACKAGE_BODY` reads
would avoid it, not done); a body part that goes on after its `END;` (`CREATE TABLE`, `GRANT`) stays one statement
up to the next `/` line, which Oracle stores as the body's source, INVALID (ORA-24344), running neither.

**The attacks D-182 did not try.**

- **Session time zones: broke, fixed** (`transfer::run`). A MySQL `TIMESTAMP` is read and written in the
  session's zone, which a connection's `time_zone` option or init SQL sets: copied from +05:30 to -03:00, 12:00 UTC
  arrived as 20:30 UTC (MySQL 8.4 and MariaDB 11). The copy's own MySQL and MariaDB sessions are put in UTC; a
  `TIMESTAMP` now leaves for another engine as its time in UTC (it was the source session's wall clock: the note
  and the guide changed). Test: `kerno-mysql` `transfer::a_timestamp_keeps_its_instant_between_sessions_of_other_zones`.
  Held: Oracle's `WITH LOCAL TIME ZONE` through a copy and a data compare whose sessions sit at +05:30 and -03:00,
  the script run at +09:00 (`oracle::compare::a_local_time_zone_keeps_its_instant_between_sessions_of_other_zones`);
  the MySQL data compare forces UTC and writes it in its script (D-126's test at +05:00). PostgreSQL's
  `timestamptz` is read `AT TIME ZONE 'UTC'` across engines and with its offset to PostgreSQL, and SQL Server has
  no session zone: held by construction, not run under other zones.
- **NUL in text**: held, one message fixed. SQL Server's collations, all but the binary ones, ignore NUL
  (`a<NUL>b` is `ab`): the data compare's matching, then the target's own reading of the keys, updates the
  target's `ab` to the source's spelling with its NUL (`kerno-mssql`
  `compare::keys_are_matched_by_their_characters_whatever_the_collation`). To MySQL a NUL is kept (hexadecimal
  literal). PostgreSQL's text cannot hold one: nothing was written, but the copy said only "connection closed:
  error encoding message to server: string contains embedded null" (the driver's refusal); it now refuses the
  batch in words before sending it, and says to remove the character or copy the column to `bytea`
  (`ui_tests::transfer::a_nul_in_text_reaches_mysql_and_is_refused_by_postgresql`, mutation: the check removed).
- **`_CS_` collations: broke, fixed** (`compare::read`, `Side::names_with_case`). D-172 compared every SQL Server
  name without case: in a case-sensitive database, where `Item` and `ITEM` are two tables, the source's `ITEM` was
  taken for the target's `Item`, so the script's changes for one went onto the other. The compare reads each
  side's database collation; `_CS` or `_BIN` on either side matches names as written (D-172's `ponytail:` gone).
  Test: `kerno-mssql` `compare::a_case_sensitive_database_keeps_names_that_differ_by_case_apart` (failed before).
  Held: the data compare in a `_CS_` key into a target key without case (`a` beside `A`: held and said).
- **A LOB of 64 MiB: broke, fixed** (`transfer.rs::past_sql_server_batch`, `BATCH_TEXT`; `data_compare::script`).
  Copied to SQL Server a 64 MiB `varbinary` is 128 Mi hexadecimal characters, 256 MiB of UTF-16, past SQL
  Server's batch size (65,536 packets of 4 KiB): the server closed the connection ("No more packets in the wire").
  Such a row is now refused in words before it is sent, with its batch: the bound is an `INSERT` of more than
  134,217,728 UTF-16 code units (268,435,456 bytes, 65,536 packets of 4,096 bytes), so a `varbinary` value of
  about 64 MiB (67,108,864 bytes less the statement's other characters) or an `nvarchar(max)` of 128 Mi
  characters. The copy's report says it and names what to use instead (a backup and restore, or `bcp`); the
  guide's SQL Server copy paragraph says the same. A batch is also written once its literals reach 16 MiB,
  so large values do not gather a batch's worth in memory. The data compare reads the value whole; a difference in
  its last byte is found and not kept (past its 64 MiB of rows), and its script said "Nothing to change: the rows
  compared are the same on both sides": it now says the differences were found and not kept. Measured (debug
  build): the compare grew 325 MiB, the copy 381 MiB. Test: `kerno-mssql`
  `compare::a_value_of_64_mib_is_copied_and_compared_within_a_bound`.
- **`uniqueidentifier` key order**: held. SQL Server sorts a GUID by its last six bytes first; the compare orders
  it by its text on both sides (`keys_are_matched_by_their_characters_whatever_the_collation`, five GUIDs that
  differ in each group).
- **`tnsnames.ora` given as a pipe** (the other review's question): broke, fixed. The top-level file goes through
  the same `read_bounded` as an include, which opened the path before it looked at its kind: a FIFO held the read
  without end. The kind is asked of the path first, then of the open handle (`/dev/null`, `/dev/zero` and a FIFO,
  top-level and included; the test fails in 5 s instead of hanging when the old order comes back).

**The Go sqlcmd in CI.** No test runs the Go `sqlcmd` against a server: every server test of the tools
(`kerno-mssql` `tests/tools.rs`, `ui_tests::mssql_tools`) runs the container's ODBC `sqlcmd` 18.7 through a wrapper,
on every runner with the container. What CI's Ubuntu runner runs that concerns the Go one is unit tests of what
Kerno builds for it (`tools::mssql::tests::each_tool_s_version_is_read_and_the_two_sqlcmds_told_apart`,
`sql_server_s_clients_are_found_in_their_own_folders`, `sqlcmd_s_command_for_each_program_and_tls_level`,
`a_named_instance_a_code_page_and_what_is_refused`, `nothing_of_the_user_s_is_split_by_the_tool`), and the one
installed-client test, `sqlpackage_where_it_is_installed` (sqlpackage, not sqlcmd).

**Not done**: D-177's tools and a Windows server (not this review's); PostgreSQL's and SQL Server's zoned types
under non-UTC sessions (by construction above); LOBs into MySQL past `max_allowed_packet` (the server's refusal);
separate Oracle `PACKAGE_SPEC`/`PACKAGE_BODY` reads. The server backup dialog's captures were taken later, headless,
light and dark: `docs/screenshots/final/m14-mssql-tools-server-backup-{backup,production,restore-new}-*`.

## D-187 — What D-185 left on Oracle's client tools, decided and proved (2026-12-08)

D-185's four open questions decided as it recommended, and its unproved paths tried on `kerno-oracle`
(SQL\*Plus 23.26.4, Oracle Free 23ai). Each fix has a test seen failing under the mutation its comment names.

1. **An import's own log.** An import writes `<file stem>-import.log`, an export `<file stem>.log` as before:
   the import of `x.dmp` no longer replaces the log of the export that made it. Tried on the server: Data
   Pump replaces a log of that name whatever `REUSEFILE` says (1, 0 and NULL all replaced it; none appended,
   none refused), so Kerno keeps that and says it: the dialog names the log under the file field and in the
   confirmation, and both it and `kerno task run` ask the server first (`DBMS_LOB.FILEEXISTS`, at most 15 s)
   and add "A file of that name is there: Data Pump replaces it." Server test: after the round trip the
   export's log holds no import job, `x-import.log` holds the import's.
2. **The log read from where the last read stopped.** Each second one PL/SQL block reads the log as a BFILE
   (`DBMS_LOB.SUBSTR` on a BFILE in SQL needs it open, ORA-22289: seen; `FILEOPEN`, `READ`, `FILECLOSE`, the
   bytes printed in hex through `DBMS_OUTPUT`), from the offset Kerno kept, at most 64 KB a read; a log that
   grows faster is followed at its end and the bytes passed over are said as a line. A log of that name from
   an earlier job (its head does not name this job) is never read as this one's. The dialog keeps the newest
   400 lines and says how many came before. Counted, not timed: a unit test of a 500 MiB log fetches at most
   11 × 64 KB; a 40,000-line slow log is passed whole, each line once. Server test on a real file of 20,000
   lines: two reads of 64 KB, twelve more reads of the unchanged file fetch nothing (and leave no file open),
   1,000 lines appended cost their 16,000 bytes.
3. **The end mark, random per run.** The hole was real: on the old code a script that printed
   `KERNO-END-OF-SCRIPT` itself, then created a procedure with compilation errors, then inserted a row, ended
   with the row committed (seen: count 1), because the early mark released `EXIT SUCCESS COMMIT`. Each run now
   ends on `KERNO-END-OF-SCRIPT-<32 hex digits from getrandom>`; the same script fails on the compile and
   commits nothing. What else the gate reads from the output only stops a run: a script that prints an
   `SP2-0000:` look-alike (`PROMPT SP2-…`) ends as a failure with nothing committed (tested): fail-closed.
4. **The CLI says what an import will do.** `kerno task run` of an import says the dialog's own sentence
   (`tools::oracle::import_words`, shared): what a table that exists becomes, that its rows are lost when it
   is replaced or emptied, and, when triggers are kept and the schema remapped, that a trigger written ON the
   source schema's table is made on that table. An import still needs `--write`. CLI test with `--dry-run`.

**Proved, not changed before:**
- *A dialog dropped mid-job stops its job.* UI test: the export of ANALYTICS running, the dialog closed and
  released: the job and its master table are gone from the server within a minute and its log never says
  "successfully completed" (mutation: `Drop` sets no cancel, the export runs to its end).
- *Quitting mid-job.* What the other engines do: a client tool (pg_dump, mysqldump, sqlcmd, sqlplus) is a child
  started with `kill_on_drop`, and its dialog's `Drop` sets its cancel; nothing asks at quit. GPUI gives
  `on_app_quit` handlers a 200 ms window, so Kerno does not count on sending `STOP_JOB` there (not measured).
  Now Quit (the menu bar, Cmd+Q, the window's close) asks while a Data Pump job runs: **Stop it and quit**
  (Kerno stops the job, quits once it stopped, at most 30 s, else stays and says so), **Keep it running and
  quit** (the dialog, when dropped, then sends no stop), **Cancel**. UI tests through the app-wide quit
  handler: Cancel keeps the app and the job; Stop it and quit ends the job (gone, log not completed) and quits;
  Keep: the dialog dropped, the job still executing five seconds later, and still after SYSTEM killed every
  session of Kerno's (by `sid,serial#`). Not provable headless: the process's end itself (`cx.quit()` does
  nothing in tests), imitated by ending Kerno's sessions on the server.
- *What a failed run says is left.* A job whose session dies before `START_JOB` stays DEFINING about thirty
  seconds, then the server removes it; Kerno now says so, and the stop it gives removes it at once (server
  test). A job left NOT RUNNING (stopped keeping its master table) is removed by the `DROP TABLE … PURGE` Kerno
  gives, name quoted as Kerno writes it (server test).

**Found drawing the screens (main session), fixed here:** the Data Pump confirmation named the connection by
its id in its production title, band and sentence (now its name; UI test); Oracle's Execute script said its
file is "run by the mysql client" (now sqlplus; the match has an arm per engine) and a PostgreSQL archive or a
folder given to Oracle or SQL Server was refused in MySQL's or pg_dump's words (now each engine's; unit test).

**Choices the owner may undo:** a log of the import's name already there is replaced, not refused (Data Pump's
behaviour, said before the run); a fast log is followed at its end, its middle not shown; Stop it and quit waits
30 s; after Keep it running, a quit then cancelled at the tabs' question leaves the dialog marked to keep its
job.

Commits: 79a6a069 (3, the jobs left), 15c142dd (1, 2, 4, quit, drop, the drawn defects).

## D-188 — The Go sqlcmd run against a server: no `-X` for it, its client commands always refused (2026-12-08)

D-182 kept SQL Server's Preview tag until the Go `sqlcmd` had run; D-186 found that no test ran it against a
server. The owner had it installed (`brew install sqlcmd`, go-sqlcmd 1.11.0), and a server test now runs it:
`kerno-mssql` `tests/tools.rs`, `execute_script_runs_through_the_go_sqlcmd_where_it_is_installed` (the program
itself against `kerno-mssql`'s port, behind a wrapper that only writes its arguments down; `SKIPPED` where no Go
`sqlcmd` is found).

**What its first run found.** Execute script never worked with the Go `sqlcmd` and a password. Kerno gave both
programs `-X1`. Under `-X` the Go one reads no environment variable, `SQLCMDPASSWORD` included (its source,
`cmd/sqlcmd/sqlcmd.go` at v1.11.0: `useEnvVars()` is `DisableCmd == nil`, and the password is taken from `-P`
or from the environment only then); it then asks a terminal for the password, and a run with none ends on
"liner: function not supported in this terminal", exit 1, nothing run. The ODBC one under `-X1` still reads
the password (D-176, verified then). The unit tests could not see it: they check the words of the command.

**Decided.** The Go one is run without `-X` (the password stays in the environment, never `-P`), and what
`-X1` kept from a script is kept by Kerno:
- `!!` and `ED` (a program started on this computer): with the Go one, the script check refuses every client
  command before anything runs, **also when the user allows client commands**. The allowance cannot be kept for
  it: an allowed `:r` reads a file Kerno does not check, and nothing would stop a `!!` there. The refusal says
  so and names the way out (Microsoft's ODBC `sqlcmd`, chosen with "Local client…"), where `-X1` stays and the
  allowance with it.
- The startup script (`SQLCMDINI`) and the other `SQLCMD…` variables: `tools::run` already removes every
  inherited `SQLCMD…` and `OSQL…` variable from the child (D-176); Kerno sets `SQLCMDPASSWORD` alone.
- The password as a scripting variable: `$(SQLCMDPASSWORD)` is not one of the Go one's (its
  `InitializeVariables` reads a fixed list from the environment, the password not in it; read, not attacked).

**Not chosen.** Refusing the Go `sqlcmd` whole: it is what Homebrew installs and what Kerno's own "not found"
words name, so Execute script would have had no client on most Macs. `-P`: the password in the list of running
programs. A pseudo-terminal to answer its question: one more `unsafe` or a new dependency.

**Proved** (go-sqlcmd 1.11.0 on macOS against SQL Server 2022): a script runs to its end in the database
chosen, non-ASCII text intact, a `:setvar` variable substituted; a failed statement stops the run with its exit
status and nothing after it runs; a `:r` is refused before anything runs; a `!!touch` line is refused with
client commands allowed, its file never made and nothing of the script run; the password is in no argument and
no `-X` is given. Mutations run: `-X1` given to the Go one (the run ends on liner's words); the allowance
followed for the Go one (the script runs, exit 0). Unit: the Go command's words, and its check's
`client_commands` whatever is asked.

**Not tried**: the Go `sqlcmd` on Linux and on Windows (CI's runners run the test where they have one); a
version of it other than 1.11.0; TLS levels other than the test server's (`-Nm -C`); the script check against
the Go one's own reading of a line (its command expressions were read, `commands.go`: a superset is refused, as
for the ODBC one; no attack was run on it). An adversarial review of this by an agent that wrote none of it is
owed before SQL Server's tag goes.

**Choice the owner may undo:** with the Go `sqlcmd`, a script with client commands is never run.

## D-189 — Review of D-188: what Kerno checks against what the Go sqlcmd reads (2026-12-08)

An adversarial review of D-188 at 3996e278, by an agent that wrote none of it, with the Go `sqlcmd` itself
(go-sqlcmd 1.11.0, Homebrew's, on macOS) against `kerno-mssql`, its source read at tag `v1.11.0`
(`pkg/sqlcmd/batch.go`, `parse.go`, `commands.go`, `sqlcmd.go`, `variables.go`, `cmd/sqlcmd/sqlcmd.go`,
`cmd/modern/main.go`), and the ODBC 18.7 one in the container where a comparison was needed. Every fix has its
test, seen failing under the named mutation (a temporary switch in the code, taken out before the commit).

**Broke, fixed.**

- **A script read the whole environment, the password included.** D-188 said `$(SQLCMDPASSWORD)` is not one of
  the Go one's variables; it is read anyway: `Sqlcmd::resolveVariable` falls back to `os.LookupEnv` for any
  name it does not know unless `-X` is given, and `-X` is what Kerno had to drop. `SELECT '$(SQLCMDPASSWORD)'`
  returned the password, `$(HOME)` the home folder, `GO $(N)` ran a batch `N` times from the environment,
  `EXIT(SELECT '$(SQLCMDPASSWORD)')` too (seen). A cleared environment would not do: the password must be in it.
  The Go one now runs with `-x` (`--disable-variable-substitution`): seen to stop every substitution, in SQL
  text, strings, bracketed names, `GO`'s count and `EXIT`'s query, while the login still reads
  `SQLCMDPASSWORD`. The guarantee is the tool's: `the_go_sqlcmd_gives_a_script_no_environment_variable` runs the
  script with Kerno's check removed and finds no password. A script holding `$(` would then reach the server as
  written, so the scan refuses it for the Go one, allowance or not, in words that name the ODBC `sqlcmd` as the
  way out (`:setvar` has no use with the Go one now). Unit: `the_go_sqlcmd_reads_no_variable`. Mutations: `-x`
  not given (the password and the home folder come back); the scan's `$(` finding switched off (the `$(Two)`
  script wrote its first row, then the server refused `$(Two)`).
- **`on error ignore` without its colon undid `-b`.** The Go one's expression is `:?ON ERROR`; `command_of`
  knew `on` only after a colon. A file `on error ignore` / `SELECT 1/0;` / `GO` / `INSERT …` / `GO` went past
  the failure, wrote the row and ended with status 0 (seen). The ODBC 18.7 one sends that line to the server
  ("Incorrect syntax near the keyword 'on'", exit 1). Now `on error` with or without a colon is refused unless
  `exit` follows, for both programs; `ON a.id = …`, `ON error_log.id`, `ON errors` pass. Tests:
  `on_error_without_its_colon_is_never_run` and `on_error_ignore_without_its_colon_is_refused_for_the_go_sqlcmd`.
  Mutation: the `on` arm back behind the colon's gate. The other colon-optional expressions (`EXIT`, `QUIT`,
  `!!`, `ED`, `RESET`) were already read without a colon.
- **`~/.sqlcmd/sqlconfig` replaced the connection's password.** Outside its modern sub-commands the Go one runs
  `initializeEnvVars`: when that file exists and `SQLCMDUSER` is empty, it sets `SQLCMDUSER` and
  `SQLCMDPASSWORD` from the current context. Kerno removes every inherited `SQLCMD…` variable, so the
  configuration's password, another server's, was sent to the server Kerno named (seen: a connection with a
  wrong password logged in with the configuration's). Kerno now sets `SQLCMDUSER` to the login for the Go one,
  and refuses a connection without a login for it (an empty variable counts as unset). Tests:
  `the_go_sqlcmd_logs_in_with_the_connection_s_password_only` (the wrapper gives the program a home of the
  test's own), `the_login_and_password_are_the_connection_s`. Mutations: no `SQLCMDUSER` (the run logs in and
  ends well); the empty-login refusal taken out.
- **A script path with a line break opened another file.** pflag reads `-i` as one CSV record: `a.sql⏎x`
  opened `a.sql` (seen: Kerno checked one file, the program ran the other, a `!!touch` included). A control
  character in the Go one's path is refused, as a comma and a quote were (`mssql::check_go_input`). Tests:
  `a_go_script_path_with_a_line_break_is_refused` (unit and server). Mutation: the control-character test taken
  out (the witness file was made). A lone carriage return was seen read as part of the name.
- **The file could change between the check and the run.** The Go one opens the path itself after Kerno's
  check; a file put in its place in between ran unchecked (the test's wrapper moves a `!!touch` file over the
  script after the check). The ODBC one had the same window (Kerno's feed opens the path again), with `-X1`
  behind it but not against `:r` or `:out`. `tools::run` now copies a `sqlcmd` script into a folder of its own
  under the temporary folder (0700, the file 0600, `private`), checks the copy, gives the copy to the tool
  (`-i` or the feed) and removes it when the run ends; the refusals still name the user's file. Test:
  `the_go_sqlcmd_reads_the_bytes_kerno_checked`. Mutation: the copy taken out (the witness file was made). Cost:
  the script's size again on the temporary folder's disk while it runs. Not changed: psql's, mysql's and
  sqlplus's scripts are still read again by path after their check (the same window, found by reading).
- **A command spelt with a letter that folds.** The Go one's `(?i)` folds as Unicode does: `ſ` (U+017F) and
  `K` (U+212A) are the only letters outside ASCII that fold onto A–Z (Go's `unicode.SimpleFold`, run).
  `:LIſTVAR` ran as `:LISTVAR` (seen), a client command the scan missed. `command_of` folds the two first. Test:
  `a_command_spelt_with_a_letter_that_folds_is_seen`. Mutation: the fold taken out.
- **A connection without a password.** Both programs then ask a terminal Kerno does not give them. The Go one
  ends on "liner: function not supported in this terminal" (exit 1, nothing run); the ODBC one prints
  "Password:" and takes the script's first line for the password (seen in the container: a first line that
  was the password logged in, ran nothing and exited 0; another failed the login). Refused before the run for
  both, in words. Test: `the_login_and_password_are_the_connection_s`. Mutation: the refusal taken out.

**Held** (tried, no change).

- What may stand before a command for the Go one: only spaces and tabs, a UTF-8 byte-order mark at the start
  of the file, and a NUL on an earlier line does not stop it (each seen running `!!touch`); a vertical tab, a
  form feed, U+0085, U+2028, a byte-order mark inside the file, a no-break space, a lone carriage return, `$(A)`
  or a comment before it, a NUL on the same line: not run (seen). Kerno refuses every one of these and a
  command on a last line without its line end; it refuses a file holding a NUL
  (`what_stands_before_a_command_hides_nothing`; mutation: only spaces and tabs skipped before a command, the
  vertical tab's case fails). `readCommand` matches from the line's start to its first
  control character, so nothing after a control character, a quote, a comment or a variable reference starts a
  command; commands are not read inside a multi-line string or comment, where Kerno reads every line.
- `r` and `out` without a colon are T-SQL for it (seen by the main session). `:LIST` and `:XML` only print;
  `:HELP`, `:PERFTRACE` and `:SERVERLIST` are not the Go one's commands (sent to the server).
- Decoding: the Go one reads a UTF-16 file with its byte-order mark (`BOMOverride`), which Kerno refuses, as a
  UTF-16 file without one (its NUL bytes); invalid UTF-8 becomes U+FFFD there, which Kerno skips before a
  command.
- The arguments: a login starting with `-` is taken as `-U`'s value (`-Q`, `-iother.sql`, `-v`, `-xyz`: login
  failed); `-h` and `-help` are rewritten by `preprocessHelpFlags` to `-?` and `--help` even as values, which
  fails the login or the file (exit 1); `-X` as a login fails. A `-i` path starting with `-` is opened as a file;
  spaces, `;`, `~` and globs are kept as written. `-l 30 -t 600 -a 4096 -e` after `-i` leave the file in place
  (seen).
- `-b`: a failed statement in the last batch without `GO`, `RAISERROR` of severity 16, and `EXIT()` after a
  failure all end with status 1; `RAISERROR` of severity 10 is a message, not an error. `:setvar
  SQLCMDERRORLEVEL 17` hides the failure's message but both programs still exit 1 (seen); the run then fails
  without its words. `:on error ignore` with its colon was already refused.
- The password: in no argument; no output line holds it once `-x` is given; `:listvar` (refused) does not list
  it; the trace file is a flag only (`--trace-file`), and no variable turns it on.
- `is_database_variable` removes every `SQLCMD…` name the Go one reads (`SQLCMDINI`, `SQLCMDEDITOR`,
  `SQLCMDUSEAAD`, `SQLCMDCOLORSCHEME`, `SQLCMD_LANG`, `SQLCMDCLIENTID`…), any case on Windows (read: Go's and
  Rust's environment calls are case-blind there).

**Not changed, for the owner.**

- Nothing in the Go one stands behind Kerno's check against `!!` and `ED`: its only switch, `-X`, also stops it
  reading the password. The check is a superset of 1.11.0's expressions (read, and the spellings above run); a
  later version could read a line differently. Option: accept only the Go versions a test has run (1.11.x),
  refusing others in words; not done.
- `GODEBUG` and the other Go runtime variables of Kerno's own environment reach the Go one (one could relax its
  TLS checks); Kerno's environment is the user's. Not removed.

**Not tried**: the Go `sqlcmd` on Linux and on Windows (read: the same code paths; on Windows `!!` runs through
`COMSPEC`, refused anyway; with no console, `CREATE_NO_WINDOW`, its password question was not run); a Go
version other than 1.11.0; a symlink swapped at the path (the copy reads what the path names at the check,
once); an Entra ID connection (refused before).

**Verdict on D-188.** With these fixes, Execute script may ship with the Go `sqlcmd` without `-X`, for
go-sqlcmd 1.11.0: the environment and the configuration file no longer reach a script or the login, the bytes
run are the bytes checked, and the check reads every line 1.11.0 reads as a command, as proved here. Its one
remaining dependence, the check alone against `!!` and `ED`, is the choice D-188 made, and this review found it
holding for that version.

**Choices the owner may undo:** no script through either `sqlcmd` for a connection without a password, a SQL
login with an empty password included; with the Go one, any `$(` in a script refused, in a comment too; a
private copy of the script for both programs, its size again on the temporary folder's disk during the run.

**Checks run** (2026-12-08, on this branch): `cargo fmt --check`; `cargo clippy --workspace --all-targets -D
warnings` clean; `cargo deny --offline check` clean; `kerno-core` unit 977/977 (2 ignored; the TLS test of
`kerno-redis` needs `tests/fixtures/generated`, linked for the run); `kerno-mssql` unit 31, compare 5, dialect
10, introspect 5, mssql 17, tools 10 (the six Go tests ran, not skipped); `ui_tests::mssql_tools` 4/4;
`tests/cli.rs` 34, `tests/mcp.rs` 19.

## D-190 — A Redis key browser read again is put back once, then left to the user (2026-12-08)

The owner's report of 2026-12-08: with two key browsers open one under the other, an empty gap under "… keys
seen so far" and the second connection gone from view.

**Found.** (1) The gap is the "Load more" row, its id built by hand as `line:more␟<db>` where `tree::parse`
reads `line:more␟rdb:<db>`: the row parsed to nothing and was drawn empty, on every Redis connection. Its id is
made by the helper of the other lines now. (2) A key browser read again (Refresh, Reconnect, a lost connection
back) gets K77's put-back (`Restore`: the selected row, the scroll), which a SQL tree ends as its nodes come back
(`advance_restore`). The key browser never called it: the put-back never ended, the connection stayed
"settling", and `sync` set the saved scroll again at every change of the sidebar, each page of a scan among them.
A user who scrolled with the wheel (a click clears the put-back, a wheel does not) was thrown back there.

**Decided.** Once a key browser's databases are listed, `set_redis_loaded` ends its put-back as a SQL tree's
ends: the row selected and the scroll put back once, then dropped. A listing that fails keeps the put-back for
the next try without the scroll, as K80 does for a SQL tree. The open databases and prefix groups of a key
browser are not put back (it has no `Restore.open` of its own): the connection's database opens by itself as on
a first connect.

**Proved**: `every_row_shown_reads_back_from_its_id` (unit), `two_key_browsers_one_under_the_other_paint_every_row`
and `a_key_browser_read_again_leaves_the_scroll_to_the_user` (UI, Valkey and Redis 8), each seen failing under
its mutation. The failed-listing branch has no test of its own.

**Not proved**: that the put-back is what took the second connection from the owner's view; the tree's rows
were all there and reachable in every order tried. The other likely reading is the plain one: opening the first
key browser pushed the second, named alike, below the window.

## D-191 — SQL Server, Oracle and Redis show their logos (the owner, 2026-12-08)

The owner tried the three engines by hand and asked for their logos, "as for MySQL, MariaDB and PostgreSQL". Told
again what Y8 and M13's "Logos" table had found (Microsoft: logos only under an express licence; Oracle: only
with written authorisation; Redis: a policy that allows the name and says nothing of the logo; SQL Server and
Oracle gone from Simple Icons), his answer: DBeaver shows these logos, Kerno can do the same, and a logo is taken
away if its vendor asks. This undoes Y8 (his yes of 2026-11-29 to a neutral glyph), D-158's, D-163's and D-164's
glyph and D-183's tooltip saying why there was none; it is D-019's MySQL decision made for three more engines.

- **Files.** `crates/kerno/assets/engines/sqlserver.svg` (Simple Icons 12.4.0, the last tag with it),
  `oracle.svg` (Simple Icons 13.21.0; absent from 14.0.0), `redis.svg` (Simple Icons 16.40.0), byte for byte,
  with their checksums and the vendors' trademark notices in `THIRD_PARTY_NOTICES.md`.
- **Drawing.** Single-colour marks, each in the one colour Simple Icons records for its brand (`#CC2927`,
  `#F80000`, `#FF4438`) rather than in the text colour as MariaDB's and SQLite's: Oracle's "O" in the text colour
  reads as a plain ring. No colour is invented.
- **Valkey** has no file: Redis and Valkey are one engine in Kerno (D-162), shown with Redis's mark; Valkey's own
  logo would need the app to know which of the two a connection talks to before it connects. Not done, said to
  the owner.
- **Removed.** `engine_logo::neutral_glyph`, `engine_logo::no_logo`, the card's tooltip and its test
  (`an_engine_without_its_logo_says_why_on_its_card`): nothing draws a cylinder for an engine any more.
- **Fallback**, as D-019's: delete an engine's file and give its arm of `engine_logo` the kit's `Database` glyph.
- **Owed:** the captures of `docs/screenshots/final/` that show one of the three engines still show the
  cylinder; they are redrawn with the next series.

## D-192 — A Keys tab per Redis database, its keys beside the chosen value (the owner, 2026-12-08; K90 R7)

The owner tried Redis by hand and was "not a fan" of browsing it through the sidebar's tree; he wanted "a more
graphical interface, easier to navigate". Shown three shapes, he chose one tab per database: a search and type
chips over the list of keys on the left, the chosen key's value on the right, "one click to go from a key to the
next". The tree stays as it is: this tab is the easy way in, not a replacement. RedisInsight's code was not read
(not open source); nothing in the tab comes from another client.

**Kept as planned**

- `crates/kerno/src/redis/keys_tab.rs`, a tab kind beside the key tab and the console (`OpenTab::RedisKeys`,
  `TabSnapshot::RedisKeys`), titled "db0 · Keys", with the engine's logo, the connection's marks and the key tab's
  status bar.
- Opened by a double click or Enter on a database (the chevron and Left/Right still expand it), Browse keys first
  in a database's menu and in a connection's (its default database), the palette's and the File menu's Browse Keys
  (`browse_redis_keys`), and once by a connect made by hand (Connect, double click, Save and connect) when no tab of
  that connection is open: the connection manager marks such a connect (`take_by_hand`); a reconnect by itself or
  the restore at start does not open one.
- The search sent to the server as `SCAN … MATCH` (`literal_pattern` as written, the glob with Pattern), 300 ms
  after typing stops or on Enter; a new search or chip drops the scan before it (a generation, as the tree's).
- Type chips sent as `SCAN … TYPE`: `KeyValue::scan` takes an optional type, `kerno-redis` sends it, and the door
  builds it only from the six core types (`scan_args`), so no text a user typed can ride on it.
- The tree's scan model split from its prefix grouping (`tree::Scan`: pages merged by name, a key seen twice
  shown once, generations, refusals, the 256-page bound) and used by both; the tree's tests stay green.
- A virtual list (`uniform_list`) in bytewise order; a badge per type with its colours in `theme.rs`, light and
  dark, text at WCAG AA on its fill (`theme::tests::key_badges_meet_wcag`); the TTL ticking.
- The count line ("1,000 of 100,029 keys read", "N found so far", "Scan complete: N keys", "No key matches"), Load
  more, Stop, the pause line, an error with Retry.
- The right pane is a `KeyTab` entity reused for each chosen key (`KeyTab::open_key` drops the read before); the
  arrows choose after 150 ms of rest, so fast arrows send one read; Enter or a double click opens the key in its
  own tab; the row's menu is the tree's key menu, greyed with the tree's reasons, with F2 and Delete.
- Writes as everywhere: shown, asked, production twice. After a write from this tab, the key tab or the tree,
  the change is read from the command sent and the server's reply (`keys_tab::change_of`: a refused `RENAMENX`
  changes nothing, an `UNLINK` of a missing key is gone all the same) and given to the tree and to every open Keys
  tab of the database; the list follows without a scan and a deleted chosen key gives its place to the next row
  (the one before at the end).
- Toolbar New key…, Refresh, New console, the same on a right-click on the tab's empty space.
- The split is the kit's `h_resizable`; its width one setting for every Keys tab (`redis_keys_width`, 240 to
  640 points, 360 by default); the value pane keeps 320 points.
- ⌘F (`search_redis_keys`, in the Keys tab's key context) and `/` focus the search; Down goes to the list; Esc
  clears the search, then gives the keyboard to the list; Tab moves on (`focus_next`); every control has its
  accessible name and tooltip.

**Changed, and why**

- **Other** cannot be asked of the server as one type: its chip shows once a module's type was read and picks
  from the keys read, and the count line says so. The plan allowed it.
- **A restored tab reads when it is drawn.** A Keys tab restored as the active one was never activated, so it
  never read; its render now asks for the read once it is hidden no longer. (The key tab's own restore was left
  as it was.)
- **A filter that leaves the chosen key out forgets it**, and the value pane empties: a value beside a list that
  no longer holds its key read as a fault in the captures.
- **The key tab's view goes back to Text for each key**: the JSON view chosen for one string carried to the next.
- **The tree says "1 key"**, not "1 keys" (the same `keys` helper as the tab's).

**Not built** (decided with the plan): a prefix-grouped view inside the tab (the tree has it), choosing several
keys at once, bulk delete, a chart of memory by prefix, Cluster and Sentinel.

**Not proved**: the Tab order through the chips and the value pane (only the search and the list are tested); a
narrow window, never drawn; the tab driven by hand in the real app (no window was opened: the owner was using the
Mac).

## D-193 — The Preview tags go from SQL Server, Oracle, and Redis and Valkey (the owner, 2026-12-08)

**Decision (the owner's, in so many words, after his own pass by hand in a test build on macOS):** the three
engines lose their Preview tag in 2026.12.1. The commit that held the removal (D-183) is reverted: the engine
picker draws their cards as every other engine's, the READMEs and the guide lose "(preview)" (the old
`#…-preview` anchors stay for the 2026.11.7 notes' links), `no_engine_is_offered_as_a_preview` is back.

**D-183's three conditions, as they stand on this day**

1. *The reviews' verdicts.* Oracle: D-185 judged it fit. Redis and Valkey: D-181 judged them fit once a person
   had tried them by hand, which the owner did. SQL Server: D-182 kept its tag until the Go `sqlcmd` and a Windows
   server had run. The Go `sqlcmd` has (D-188, D-189); **a SQL Server on Windows has not**. The owner lifts the tag
   knowing it; the release notes say what was not tried.
2. *The whole check on GitHub's three systems*: run on the commit that holds this decision before anything is
   tagged; the release notes are written from its result.
3. *A pass by hand in the real app*: the owner's, on macOS, on the seven test servers, in the test builds of
   2026-12-08. It found the logos missing (D-191), the Redis tree's two faults (D-190), the scrollbar over the
   tree's hints, and that the tree alone was a poor way into Redis (D-192). No pass by hand on Linux or Windows.

**Merged since D-183 was written, and part of what loses the tag:** D-191 (the vendors' logos: the plain
cylinder and its tooltip are gone, so the revert keeps D-191's `engine_logo.rs` and drops the test of that
tooltip), D-192 (the Keys tab).

**Captures.** `m14-engines-light.png` and `-dark.png` drawn again headless: the picker with the three logos and
no tag. `m14-engines-held-*` (the picker with the tags) removed.

## D-194 — The SQL Server test image is CU27 GDR2: Microsoft took CU28 back (2026-12-08)

**What happened.** The first push of the day's work failed on GitHub's Linux runner before any test: `docker
compose` could not pull `mcr.microsoft.com/mssql/server:2022-latest@sha256:4525e3ef…` ("manifest unknown"). The
registry no longer has that digest, has no `2022-CU28-*` tag at all, and `2022-latest` now names CU27 GDR2. The
image pinned since K88 (16.0.4325, CU28) was withdrawn by its vendor.

**Decision.** Pin `2022-CU27-GDR2-ubuntu-22.04@sha256:11927f5e…` (16.0.4315.2): a tag of one build, not the
rolling `2022-latest`, with its digest. Kerno uses nothing newer than SQL Server 2016 SP1, so the update level
changes nothing it relies on.

**Proof.** `kerno-mssql` recreated on the new image over its existing data volume (the server started, the
fixture database was there); the `kerno-mssql` crate's tests and the `kerno` bin's `mssql` tests pass on it
(78 and 26). The two plan files of `crates/kerno-mssql/tests/explain/` still say build 16.0.4325.4: they are
recorded plans read by the parser's tests, not compared with the server.

**What this teaches.** A digest is not forever at a vendor's registry. When a pull fails with "manifest unknown",
look at the registry's tags before the code.

## D-195 — What GitHub's first check of 2026.12.1 found: one fault and five tests of one system (2026-12-08)

The check of `5e98d1e5` on GitHub's runners failed six tests that pass on the Mac this was written on.

- **A fault: a Data Pump job cancelled while it is still being defined ended as an error.** The stop reached the
  job before the block had started it; the block then failed with ORA-31626 ("job does not exist"), and
  `run_data_pump` returned that error before it looked at the stop. A cancel that stopped the job now ends as
  `Cancelled`, whatever the block said. Seen on the Linux runner, where the test's three seconds were not enough
  for the job to start. `a_cancel_asked_at_once_ends_as_cancelled_too` asks the cancel before the job exists; on a
  fast server it passes with or without the fix (seen here), so the runner's slow server is its proof.
- **Words: a folder picked as a DBeaver export is said "not a file" on Windows too.** Windows refuses to open a
  folder ("Access is denied"), which was said in place of it: the kind is now checked before the file is opened,
  and again on the open handle.
- **Three tests that named Unix paths** (`/ca.pem`, `/keys/w`, a temporary folder standing for another
  computer's): on Windows the rule of D-185 refuses the first two as another computer's and lets the third
  through as this computer's. Each now names a path of the system it runs on; nothing changes in the app.
- **A test helper that raced the server**: a Redis connect was marked "by hand" by a double click and unmarked
  right after; when the server answered at once, the Keys tab of the default database had opened in between
  (D-192). A connect that is not by hand is now started as one.

**What this teaches.** A local check on one Mac proves one system. Push earlier in a wave: the three engines'
last 178 commits met Windows and a slow Linux server for the first time on the day of the release.
