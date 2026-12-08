# Kerno guide

The reference for what the [README](../README.md) only summarises: connections through SSH, where passwords
come from, opening a connection from the shell, moving a setup, the AI assistant and exactly what it sends,
vim mode, installing and signing, building, the checks and the keyboard shortcuts. What works, with the tests
that cover it, is in [FEATURES.md](FEATURES.md).

## Contents

- [Supported servers](#supported-servers)
- [SQLite](#sqlite)
- [SQL Server (preview)](#sql-server-preview)
- [Oracle (preview)](#oracle-preview)
- [Redis and Valkey (preview)](#redis-and-valkey-preview)
- [SSH](#ssh)
- [Passwords from a command, AWS RDS IAM, 1Password, .pgpass and .my.cnf](#passwords-from-a-command-aws-rds-iam-1password-pgpass-and-mycnf)
- [Open a connection from the shell](#open-a-connection-from-the-shell)
- [Kerno from the command line](#kerno-from-the-command-line)
- [Move your setup to another computer](#move-your-setup-to-another-computer)
- [Which databases a PostgreSQL connection shows](#which-databases-a-postgresql-connection-shows)
- [When a connection opens again](#when-a-connection-opens-again)
- [AI assistant and what it sends](#ai-assistant-and-what-it-sends)
- [Vim mode](#vim-mode)
- [Updates](#updates)
- [Settings, environments and what wins](#settings-environments-and-what-wins)
- [Where a running script stands](#where-a-running-script-stands)
- [Rows as you scroll](#rows-as-you-scroll)
- [Foreign keys in the grids](#foreign-keys-in-the-grids)
- [The value panel](#the-value-panel)
- [Split views](#split-views)
- [A connection's SQL scripts](#a-connections-sql-scripts)
- [Backup and restore](#backup-and-restore)
- [PostgreSQL extensions](#postgresql-extensions)
- [Where Kerno keeps its data](#where-kerno-keeps-its-data)
- [Install](#install)
- [Build from source](#build-from-source)
- [Checks and releases](#checks-and-releases)
- [Test databases](#test-databases)
- [Keyboard shortcuts](#keyboard-shortcuts)

## Supported servers

PostgreSQL from 9.1 (tested on 9.1.24, 9.2.23, 9.6.24, 12.22 and 17, below), MySQL from 5.1 (tested on 5.1.73,
5.5.62, 5.6.51, 5.7.44 and 8.4) and MariaDB (tested on 11). SQL Server, as a preview, is tested on 2022 (16.0
CU28); Kerno uses nothing newer than 2016 SP1 ([SQL Server (preview)](#sql-server-preview)). Oracle, as a
preview, is tested on Oracle AI Database Free 23.26 (23ai); its driver reads 12c and later, untested here
([Oracle (preview)](#oracle-preview)). Redis and Valkey, as a preview, are tested on Redis 8.12 and Valkey 9.2
and need Redis 7 or later (or any Valkey) ([Redis and Valkey (preview)](#redis-and-valkey-preview)). There is
one MySQL engine to pick, whatever the release: Kerno reads the server's version when it connects ("Connected
to MySQL 5.1.73") and uses what that release has (D-094). Where an old release lacks something Kerno offers,
Kerno says so in words that name the release it needs, instead of a syntax error:

| What | MySQL 5.1 | 5.5 | 5.6 | 5.7 | What Kerno does without it |
| --- | --- | --- | --- | --- | --- |
| `utf8mb4` (5.5.3) | no | yes | yes | yes | The connection speaks `utf8`. A character a column's character set cannot hold (an emoji in a `utf8` column, on any release) is refused by an edit, see the next row. A backup of a newer server starts with `SET NAMES utf8mb4` and stops at its first statement on 5.1 (ERROR 1115): the restore says so before it runs |
| Metadata locks (5.5.3) | no | yes | yes | yes | The faster backup cuts a large table into parts read at once only with “Block writes”: `LOCK TABLES … READ` does not hold back a transaction that already wrote |
| Strict mode on by default (5.7) | no | no | no | yes | Outside strict mode the server stores a value too long for its column, out of range, or with a character it cannot hold, cut or changed, with only a warning. Kerno stops the apply at that statement and changes nothing: "the server would store another value than the one written: Data truncated for column 'c' at row 1" |
| TLS that Kerno accepts (TLS 1.2 with an ECDHE key exchange) | no (TLS 1.0) | no (TLS 1.0) | yes (OpenSSL builds) | build-dependent (5.7.44's official build offers DHE only: no) | SSL mode "prefer" connects without TLS; "require" and "verify-*" refuse with "This server only offers an old TLS that Kerno does not accept." and the next step (prefer or disable on a trusted network, an SSH tunnel, or a server update) |
| Passwords with the pre-4.1 hash (`old_passwords`) | can sign in | can sign in | refused by the server (5.6.5) | gone | Refused: "The account … has an old password hash that Kerno does not accept." The administrator sets the password again with `old_passwords = 0` |
| Read-only sessions (5.6.5) | no | no | yes | yes | A read-only connection still opens and Kerno still refuses the statements it knows to write; a notification says the server would accept them, and suggests an account that may only read |
| Routine arguments, `information_schema.PARAMETERS` (5.5.3) | no | yes | yes | yes | Functions and procedures are listed without their arguments |
| Query plans, `EXPLAIN FORMAT=JSON` (5.6.5) | no | no | yes | yes | Explain says "A query plan (EXPLAIN FORMAT=JSON) needs MySQL 5.6.5 or later; this server is MySQL 5.5.62." and runs nothing; `EXPLAIN …` typed in the editor shows the server's own table |
| `EXPLAIN ANALYZE` (8.0.18) | no | no | no | no | "EXPLAIN ANALYZE needs MySQL 8.0.18 or later; this server is …" |
| Lock waits (`INNODB_LOCK_WAITS`, 5.5) | no | yes | yes | yes | The list of locks says "not supported by this database: the locks of this server" |
| Accounts: authentication plugin (5.5.7), password expiry (5.6.6), locked accounts (5.7.6), roles (8.0) | none | plugin | plugin, expiry | plugin, expiry, locked | The columns the release lacks are empty; no roles before 8.0 |
| Settings with their source (8.0.2) | no | no | no | no | Name, session and global values (from `information_schema` before 5.7.6) |
| Rename an index (5.7.1) | no | no | no | yes | Refused in words: drop it and create it again under the new name |
| Rename a column alone, `RENAME COLUMN` (8.0.3) | no | no | no | no | Refused in words; a rename together with another change of the column (type, default…) is one `CHANGE COLUMN` and works |
| Generated columns (5.7.6), `JSON` (5.7.8), check constraints (8.0.16) | no | no | no | yes, yes, no | Not listed; imported JSON goes into `longtext` |
| Views over views in what a drop breaks (`VIEW_TABLE_USAGE`, 8.0.13) | no | no | no | no | The views are found by a search of the view definitions for the name, as on MariaDB |
| Transactions on MyISAM tables (the default engine before 5.5.5) | — | — | — | — | Edits are applied in a transaction as everywhere; a MyISAM table has none, so when one statement fails the ones before it stay: the failure says so |
| Backups with a `mysqldump` 8.4 or later | no | yes | yes | yes | `mysqldump` 8.4 and later read no column of a 5.1 table (and MariaDB's `mariadb-dump` 11.8 none of 5.1 to 5.6): the backup says so before it runs and does not start; choose a MySQL 5.7 client, 5.7.11 or later, with “Local client…” (it names one found). With SSL mode “prefer”, the tools go without TLS on 5.1 and 5.5, as the connection does |

MariaDB releases before 11 share some of these gaps (database comments 10.5, `RENAME COLUMN` 10.5.2, check
constraints with their table 10.3.10, JSON columns 10.4.3, `information_schema.SYSTEM_VARIABLES` 10.1.1): Kerno
uses the same facts for them, but only MariaDB 11 is tested. MySQL 5.0 and older are not supported.

PostgreSQL works the same way from 9.1 (tested on 9.1.24, 9.2.23, 9.6.24, 12.22 and 17): one PostgreSQL
engine to pick, the release read at connect ("Connected to PostgreSQL 9.2.23"), what it lacks said (D-150).
PostgreSQL 9.0 and older are refused when they connect: "PostgreSQL 9.0.23 is older than Kerno supports."

| What | PostgreSQL 9.1 | 9.2 | 9.6 | 12 | What Kerno does without it |
| --- | --- | --- | --- | --- | --- |
| TLS that Kerno accepts (an ECDHE key exchange, 9.4) | no | no | yes | yes | SSL mode "prefer" connects without TLS; "require" and "verify-*" refuse with "This server only offers an old TLS that Kerno does not accept." and the next step |
| `json`, the range types (9.2), `jsonb` (9.4) | none | `json`, ranges | all | all | Columns of these types are read and edited where they exist; a JSON column Kerno creates (import, table form, a copy from another connection) is `text` on 9.1, `json` on 9.2 and 9.3, the copy's mapping saying so |
| Materialized views (9.3) | no | no | yes | yes | None to list |
| What a drop or a rename reaches (9.3) | no | no | yes | yes | The confirmation says "Listing what a change reaches needs PostgreSQL 9.3 or later; this server is PostgreSQL 9.2.23." and still shows the SQL and asks |
| Sessions: `pid`, `state`, `query` (9.2), wait events (9.6) | none | `state` | all | all | 9.1's `procpid` and `current_query` are read, the state taken from them (idle, idle in transaction, active); before 9.6 "Waiting on" says Lock when the session waits for one |
| Lock waits, `pg_blocking_pids` (9.6); how long a lock waited (14) | no | no | yes, no | yes, no | Before 9.6 the list says the server has no such list; before 14 the time waited is empty |
| Row-level security, `pending_restart` (9.5) | no | no | yes | yes | Left out of the roles, the table's properties and the settings |
| Identity columns, partitions, `pg_sequences` (10) | no | no | no | yes | A new column that numbers its rows is a `serial` (`bigserial`, `smallserial` from 9.2); making an existing column do so is refused in words; sequences are listed from `information_schema` without their last value, their DDL without `AS` |
| Procedures, `prokind` (11) | no | no | no | yes | Functions, aggregates and window functions are told apart by `proisagg` and `proiswindow` |
| Generated columns (12) | no | no | no | yes | None to list |
| Renaming an enum value (10) | no | no | no | yes | Refused in words; adding one works everywhere |
| VACUUM's DISABLE_PAGE_SKIPPING (9.6), SKIP_LOCKED and INDEX_CLEANUP (12); REFRESH … CONCURRENTLY (9.4); CREATE EXTENSION … CASCADE (9.6); IMPORT FOREIGN SCHEMA in the foreign data wrappers dialog (9.5) | none | none | all but 12's | all | Refused in words naming the release, before anything runs |
| Clients that read the server: `pg_dump`, `pg_dumpall` 15 and later, `pg_restore` 18 and later read servers from 9.2 | no | yes | yes | yes | With no client chosen, Kerno takes the newest one that both is not older than the server and reads it (pg_dump 14, pg_restore 17 for 9.1). “Local client…” says what the server asks ("pg_dump must be 9.1 to 14") and marks the others "does not read this server"; one chosen anyway (for the connection, or as the default) is said before the run, with a client found that works, and the run does not start. psql reads every release. A client older than the server is refused as before |
| Restores with `pg_restore` 10 to 17 into a server before 9.6 | — | — | — | — | pg_restore sets `lock_timeout` (9.3), `row_security` (9.5) and `idle_in_transaction_session_timeout` (9.6) first; an older server refuses them, pg_restore goes on and ends with "errors ignored on restore" (seen by hand with 12 to 17 into 9.1 and 9.2: the rows are restored). The end of the restore then lists those `SET` statements among the errors it went past, as for any such restore |

The sign-in methods of these releases (md5, `password`, `trust`, a client certificate) work as on 17; SCRAM came
with 10. Releases between the tested ones (9.3 to 9.5, 10, 11, 13 to 16) use the same facts, proved by unit
tests only.

## SQLite

A SQLite database is a file, and Kerno opens it itself: there is no server, host, port, user or password. In
the new-connection dialog, pick SQLite, then either **Choose…** an existing file or **New file…** to make an
empty database (a path that is there already is opened as it is, never emptied). Test connection opens the file
and names SQLite's version. A file that is missing, is not a SQLite database, is locked by another program, or
that you may only read is said in plain words first, SQLite's own message below; tick Read-only to open a file
you may not write, or to make sure nothing writes to it.

Under the connection the tree shows `main` (the file), then its tables, views and triggers, each table's columns
and indexes. Queries, the grid, table data editing, the structure tabs, the table form, exports and CSV import
work as on the other engines, with these differences:

- SQLite types each value, not each column: the grid shows each cell as it is stored (a number as a number, a
  blob in hex), the header the column's declared type. A DATE, BOOLEAN or JSON column gets its rendering only
  when its values are stored that way; a date kept as a Unix time shows as a number.
- The table form renames the table, renames, adds and drops columns, and creates and drops indexes. Changing a
  column's type, NULL or default, the keys or a column's place needs the table rebuilt, which Kerno does not do
  yet: it says so instead of trying.
- Explain shows SQLite's query plan; there is no EXPLAIN ANALYZE.
- While a result is still being read in one tab, the file is held for reading: a write from another tab waits
  five seconds, then fails with "database is locked". Read the result to its end or close it first.
- Not there yet: backup and restore, the Tools ▸ menu (ANALYZE, VACUUM, integrity check), the administration
  tab, copying tables to or from another connection, opening a file from the shell (`kerno shop.db`),
  attached databases, and editing the rows of a query result (a table's data tab edits them).

## SQL Server (preview)

SQL Server is in the engine picker with a **Preview** tag: connecting, browsing, querying, plans, editing data
and tables, the administration tab, copying tables and comparing databases, Execute script through `sqlcmd` and
the server's own backup and restore. What Kerno does not do with SQL Server is listed at the end of this part, and
said in the app where you would look for it.

**Connecting.** Host, port (1433), an optional **Instance** (a named instance: `host\INSTANCE` typed in Host is
split into the two fields), user, password, database (**List…** shows the server's). With an instance and port
1433, Kerno asks SQL Browser (UDP port 1434) for the instance's port; with another port, that port is the
instance's own and SQL Browser is not asked. Through an SSH tunnel give the port: SQL Browser cannot be reached
through one. `sqlserver://user@host:1433/database` and `mssql://…` URLs fill the dialog and open from the shell
(`?instance=NAME` for an instance). Logins are SQL Server logins; **Entra ID token from a command** runs a
command whose output is an access token (it starts as the Azure CLI's `az account get-access-token --resource
https://database.windows.net/ --query accessToken -o tsv`) and sends it in place of a login, only to a server
whose certificate is checked (verify-full, set for you). Windows authentication and Kerberos are not available.

**TLS.** disable sends the login, password included, unencrypted; prefer and require encrypt the whole session
without checking the certificate; verify-ca checks the host name as well (it is verify-full here); the CA file
holds one certificate (`.pem`, `.crt` or `.der`).

**Read-only, and what it is worth.** SQL Server has no read-only session. On a read-only connection Kerno
refuses what it reads as a write, and on one whose environment asks before writes (production) it asks first,
but a function or a procedure of the database can still write, unasked: **the real limit is the login's
rights.** Use a login that may only
read (`db_datareader`). Such a connection reads what the login may do in each database it opens (at connect, a
tab or the tree opened on another database, a `USE`) and, where it can write, says so once in a notice naming the
database and in the status bar while a tab is there ("read-only, but the login can write"); a check that fails
says it could not check. Saying nothing proves nothing.

**Values that keep their own type.** A `sql_variant` cell keeps the type its value was stored with (an `int`
stays an `int`), which Kerno would change to `nvarchar` by writing it as text: in the data tab such a cell takes
no typed or pasted value, filters on no value and copies as no INSERT, and a row found by one is not changed;
each entry is greyed with its reason, and Set NULL works (NULL has no type). Write such a value in a query
with `CAST`, such as `CAST(42 AS int)`. Reading, ordering, copying the cell's text and exporting are as usual.

**Text beyond the column's code page.** A character the collation of a `varchar` or `char` column cannot hold
is stored as the nearest one the server picks (`é` as `e`), or as `?`, silently. Use `nvarchar`, or a UTF-8
collation (`…_UTF8`), for text beyond that code page.

**What works, and how it differs.**

- The tree: databases (the login's first), schemas (the server's own, `sys`, `INFORMATION_SCHEMA`, `guest` and
  the fixed roles', under one "System schemas" node), then Tables, Views, Functions, Procedures, Sequences,
  Synonyms, Types and Triggers; columns and indexes under each table. A synonym opens the table or view of its
  schema it stands for. An indexed view is a view: there is no Materialized views folder. A table-valued
  function's Generate CALL reads its rows (`SELECT * FROM f(:a)`).
- The editor: `GO` on a line of its own ends a batch, and each batch is run and shown on its own; `@name` is a
  T-SQL variable, never a parameter Kerno asks for (it lives as long as its batch: write `DECLARE @n int = 4`
  and the `SELECT` that uses it without a `;` between them). `:name` and `?` are Kerno's parameters, as on the
  other engines. Manual commit, savepoints (`SAVE TRANSACTION`) and the transaction state (`@@TRANCOUNT`) work.
- Messages: SQL Server's `PRINT` messages (and `RAISERROR` below severity 11) are not shown yet; a run that
  holds one says so in its messages. The tab's schema picker orders completion only: an unqualified name is the
  login's default schema (often `dbo`). A cancelled statement ends the connection under it (Kerno's driver
  cannot reuse it): Kerno opens another in the same database and says what went with the first (temporary tables, session settings, an open
  transaction, which was rolled back).
- Plans: Explain shows the estimated plan (SQL Server's runs nothing, so it is shown on a read-only or production
  connection without asking; PostgreSQL's and MariaDB's planners can run a function the statement calls, so
  there an Explain is asked as its statement is);
  Explain Analyze runs the statement and is treated as the statement is (refused on a read-only connection when
  it writes, asked twice on production).
- Table data: an edit's `WHERE` carries the row's `rowversion`, so a row someone else changed since it was read
  is changed by no statement and Apply says so. Identity, computed and row-version columns take no value. A
  table without a key is read-only, and with no sort nothing orders its rows. The rows of a query result are not
  editable (the driver does not say which table a column comes from).
- Structure: the table form changes columns, defaults (dropped by the name the server gave them), keys, indexes,
  foreign keys and comments, in one transaction. Not possible, and said: moving a column, turning identity on or
  off, renaming a view, a routine, a trigger (the old name would stay in its source: drop and create it again)
  or a schema.
- Administration: sessions, locks and who blocks whom, logins and roles with their grants, sizes, settings;
  Terminate is `KILL`, shown and confirmed. There is no "Cancel query" for another session: SQL Server cannot stop
  another session's statement without ending the session.
- Export, CSV import, test data, the ER diagram and the schema document work. The command line (`kerno schema`,
  `kerno query`) works; `kerno query` without `--write` runs only what Kerno reads as one read and says that
  nothing on the server enforces it; `kerno mcp` gives an agent the schema only.

- Copy tables, compare schemas, compare rows: Tools ▸ on a database, a schema or a table holds "Copy tables to
  another connection…" and "Compare schemas…"; a table's menu holds "Compare data with…". The copy goes to and
  from PostgreSQL, MySQL, MariaDB and another SQL Server database, with the mapping below; both compares take a
  SQL Server database on each side (not against another engine, as for the others).

**Copying tables to or from SQL Server.** The mapping page shows each column's target type, editable, and what
the copy changes in a note under it; the report repeats those notes ("Converted: …") and the columns left out.
Nothing is changed without a word: a value SQL Server or the other engine would change on its own is refused,
and the batch with it is not written (the batches before it stay).

| SQL Server | PostgreSQL | MySQL, MariaDB | Said |
|---|---|---|---|
| `tinyint` (0 to 255), `smallint`, `int`, `bigint` | `smallint`, `smallint`, `integer`, `bigint` | `tinyint unsigned`, `smallint`, `int`, `bigint` | |
| `bit` | `boolean` | `tinyint(1)` | |
| `decimal(p, s)`, `numeric(p, s)` | `numeric(p,s)` | `decimal(p,s)`; more than 30 digits after the point is refused | |
| `money`, `smallmoney` | `numeric(19,4)`, `numeric(10,4)` | `decimal(19,4)`, `decimal(10,4)` | read exactly, to the last digit |
| `real`, `float` | `real`, `double precision` | `float`, `double` | |
| `char(n)`, `nchar(n)` | `char(n)` | `char(n)` (over 255: `varchar(n)`) | |
| `varchar(n)`, `nvarchar(n)` | `varchar(n)` | `varchar(n)` | |
| `(max)`, `text`, `ntext` | `text` | `longtext` (`varchar(255)` in a key) | |
| `binary(n)`, `varbinary(n)`, `(max)`, `image` | `bytea` | `binary(n)`, `varbinary(n)`, `longblob` | |
| `date` | `date` | `date` | |
| `time(n)`, `datetime2(n)` | `time(n)`, `timestamp(n)`, at most 6 | `time(n)`, `datetime(n)`, at most 6 | a 7th digit is cut, never rounded |
| `datetime`, `smalldatetime` | `timestamp(3)`, `timestamp(0)` | `datetime(3)`, `datetime(0)` | |
| `datetimeoffset(n)` | `timestamptz(n)` | `datetime(n)` at UTC | the instant is kept, not the offset |
| `uniqueidentifier` | `uuid` | `char(36)` (MariaDB: `uuid`) | |
| `xml` | `xml` | `longtext` | |
| `hierarchyid` | `varchar(4000)` | `varchar(4000)` | its text (`/1/3/`), which `hierarchyid::Parse` reads back |
| identity | identity, moved past the copied values | `AUTO_INCREMENT` (first key column) | |
| computed column, `rowversion` | left out | left out | said; tick it to copy its values |
| `sql_variant`, `geometry`, `geography` | refused | refused | each value's own type; the text leaves out the SRID |

| PostgreSQL | MySQL, MariaDB | SQL Server | Said |
|---|---|---|---|
| `smallint`, `integer`, `bigint` | signed `tinyint`, `smallint`, `mediumint`, `int`, `bigint` | `smallint`, `int`, `bigint` (`tinyint unsigned`: `tinyint`; other unsigned: the next size; `bigint unsigned`: `decimal(20,0)`) | |
| `boolean` | `tinyint(1)` | `bit` | another value than 0 or 1 is refused |
| `numeric(p,s)`, up to 38 digits | `decimal(p,s)`, up to 38 | `decimal(p,s)` | past 38 digits refused |
| `numeric` | | `decimal(38,10)` | more than 10 digits after the point refused |
| `money` | | `decimal(19,2)` | without its currency |
| `real`, `double precision` | `float`, `double` | `real`, `float` | |
| `varchar(n)` | `varchar(n)` | `nvarchar(2n)`, over 4000 `nvarchar(max)` | SQL Server counts an emoji as two |
| `char(n)`, `text` | `char(n)`, the `text` types | `nchar(n)`, `nvarchar(max)` (`nvarchar(450)` in a key) | |
| `bytea` | `binary(n)`, `varbinary(n)`, blobs | `varbinary(max)`, `binary(n)`, `varbinary(n)` | |
| `date`, `time(n)`, `timestamp(n)` | `date`, `time(n)`, `datetime(n)`, `timestamp(n)` | `date`, `time(n)`, `datetime2(n)` | MySQL's `TIMESTAMP` as its time in UTC (between two MySQL or MariaDB connections, as its instant, whatever their sessions' time zones) |
| `timestamptz(n)` | | `datetimeoffset(n)` at +00:00 | |
| `uuid` | MariaDB `uuid` | `uniqueidentifier` | |
| `json`, `jsonb` | `json` | `nvarchar(max)` | SQL Server before 2025 has no JSON type |
| `xml` | | `xml` | |
| enum | `enum`, `set` | `nvarchar(longest label)`, `nvarchar(max)` | |
| arrays, ranges, `interval`, `timetz`, network and bit-string types | `bit(n)`, spatial types | refused | |

Identities are written as they are, under `SET IDENTITY_INSERT … ON` (shown in the confirmation, turned off also
after a failure); SQL Server then numbers new rows after them. A batch of more than 1,000 rows is written as
several `INSERT`s in its transaction (SQL Server's limit for one `VALUES`). Appending into an existing table says
what its columns change: a fraction cut to their digits, SQL Server's `datetime` (to 1/300 s) and `smalldatetime`
(to the minute) rounding. A value that is not plain ASCII going into a `varchar`, `char` or `text` column of a
code page (a collation that is not UTF-8) is refused unless it comes from a column of the same collation: SQL
Server would store `?` for a character the code page lacks. A text value a column cannot hold (`nchar(n)` filled
with characters outside the BMP) is refused by SQL Server itself, which stops the batch. A row whose `INSERT`
would pass 268,435,456 bytes of SQL text (134,217,728 UTF-16 characters, SQL Server's largest batch at its
4 KiB packets) is refused before it is sent, with its batch: a `varbinary` value of about 64 MiB or more (written
in hexadecimal, two characters a byte), an `nvarchar(max)` of 128 Mi characters. Copy such a table with a backup
and restore, or `bcp`. Batches are written at 16 MiB of values too, whatever their row count. A SQL Server source is
only read, at its default isolation: while Kerno writes a batch to the target, the server waits holding a shared
lock on the page it reached, so a writer of that page waits until the next batch is read (the rest of the table
is free), and a change of the table's structure (`ALTER TABLE`, `TRUNCATE`, an index rebuild) waits for the whole
read of that table; with the database's `READ_COMMITTED_SNAPSHOT` on, only the change of structure waits.

**Comparing SQL Server databases.** Names compare without case, as the default collation holds them (a
case-sensitive database is not read as such yet). The schema compare's script ends each statement with `GO`, as
a view, a routine or a trigger must start its batch; a module whose own text holds a `GO` line in its code (or,
on Oracle, a lone `/` line; Oracle keeps a module that does not compile) is said in the script, not written, as
the script would end it there and run the rest on its own. A column whose type changes gets a line saying the
server converts its values. The data compare reads keys of text in the byte order of
their UTF-8 text (style 121 for dates and times), money exactly and times to their 7th digit; a `rowversion` and
a `sql_variant` column are left out and said (each database numbers its own row versions; a `sql_variant` keeps
the type of each value). Its script writes an identity key under `IDENTITY_INSERT`. On a connection that asks
before each statement (production, or a careful one), the schema compare's script runs whole, its views,
procedures and functions included: the server lists a module's body after it, which Kerno's check of one
statement no longer takes for a second statement.

**Tools.** Tools ▸ on a database holds **Execute script…**, **Back up on the server…** and **Restore on the
server…** beside the copy and the compare, then the dashboard, sessions, locks and tasks.

- **Local clients.** Settings ▸ Local clients lists SQL Server's tools found on this computer: `sqlcmd` (two
  programs go by that name, Microsoft's ODBC one of mssql-tools18 and the Go one Homebrew installs: the list says
  which, "sqlcmd (ODBC) 18.7" or "sqlcmd (Go) 1.8.2"), `bcp` and `sqlpackage`, each with its version, in the
  folders Kerno looks in (Homebrew, `/opt/mssql-tools18/bin`, PATH) and the ones you add. A connection can name
  its own (Advanced tab), as for the other engines.
- **Execute script** runs a file with `sqlcmd`, in the database chosen, stopping at the first failed statement
  (`-b`, its exit status reported), with quoted identifiers on (`-I`) and `sqlcmd`'s commands that act on this
  computer turned off (`-X1`: `!!` and `ED`). The password goes to `sqlcmd` in its environment
  (`SQLCMDPASSWORD`), never on its command line, and the command shown has it as `•••`; a connection without a
  password is refused (`sqlcmd` would ask a terminal for it). The Go `sqlcmd` would not read the password under
  `-X`: it runs with its scripting variables off instead (`-x`), with the login in `SQLCMDUSER` (or it would
  take the one of its own `~/.sqlcmd/sqlconfig`), and Kerno's check alone keeps its client commands from
  running: with it, a script holding one, or a `$(variable)`, is never run, whatever is ticked. **Code page** (the
  Settings group) is the file's: UTF-8 (65001) when empty; Windows 1250–1258, ISO 8859 and DOS 437 and 850 are
  taken too, and other code pages (UTF-16, UTF-7, the Asian double-byte pages) are refused, because in them a
  command could be spelt with bytes Kerno's check does not see; the Go `sqlcmd` reads UTF-8 only. Before the run
  Kerno reads the file: a line that reads or writes a file of this computer, starts a program or lists servers or
  variables (`:r`, `:out`, `:error`, `:perftrace`, `:serverlist`, `:listvar`, `!!`, `ED`; also glued to what
  follows, `:r"file"`, `:out/file`, as `sqlcmd` reads them) needs "Run it anyway",
  as psql's and mysql's client commands do; `:exit` or `quit` before the end of the file, `:on error ignore`
  with or without its colon (the run would go on past a failure and look done) and `:connect` (another server,
  with this login) are refused whatever is ticked; so are a file with a NUL byte (UTF-16 without its mark) and,
  for the Go `sqlcmd`, a path with a comma or a line break (it reads `-i` as a list). `sqlcmd` reads a private
  copy of the file, the bytes Kerno checked. `GO` works; with Microsoft's ODBC `sqlcmd`, so do `:setvar` and
  the `$(variables)` the file sets. Extra
  arguments are `-l`, `-t`, `-a` with a number and `-e`. TLS follows the connection: disable is `-No` (ODBC)
  or `-Ndisable` (Go), prefer and require `-Nm -C` (encrypted, any certificate), verify-ca and verify-full `-Nm`
  without `-C` (checked against this computer's certificate authorities, and the host name: through an SSH
  tunnel `-F` keeps the server's name). Neither `sqlcmd` takes a CA file or a client certificate: a connection
  with one is refused in words, as is an Entra ID token connection (the ODBC `sqlcmd` reads a token only from a
  file). Refused on a read-only connection, asked twice on production, as on the other engines.
- **The server's own backup and restore.** SQL Server has no dump tool: its backup is the server's own
  (`BACKUP DATABASE … TO DISK`, `RESTORE DATABASE … FROM DISK`), and **the file is written and read on the
  server's disk, by the account the SQL Server service runs as**, not on this computer: the dialog says so first,
  and takes a path as the server names it (it starts in the server's default backup folder): a drive's full path
  or one starting with `/`; a network share in any spelling (`\\host\share`, `//host/share`, `\\?\UNC\…`), a
  device (`NUL`) or a drive-relative `C:file` is refused, as another computer or not a file. Backup options:
  **Copy only** (on: the server's own backup plan is left as it was), compression, checksum, and **Replace the
  backups the file already holds** (off: the new one is added after them). Each backup added makes the file grow
  on the server's disk: Kerno never switches to replacing its sets on its own. Every server backup writes a file
  on the server, so it is asked as a write: twice on production, copy only or not, and refused on a read-only
  connection. The
  restore reads the file first ("Read the file": its backup sets, the newest full one chosen, and its files), and
  restores into a new database (its files made under the new name in the server's default folders) or, ticked,
  over an existing one (`REPLACE`, everything it holds is lost: asked twice). Whether the database exists is read
  again on the server when Start is pressed, and `REPLACE` is written only over one it holds: on a new name it
  would only let the server overwrite files that are not the database's. A database name with `/`, `\`, `:`,
  a leading `.` or a control character is refused: its files are named after it, and each must stay in the
  server's own folders. The statement is shown, then asked;
  it runs in `master` on a session of Kerno's own, the percent done read from another (a login without VIEW
  SERVER STATE sees no percent, only "The server is working…"), and Cancel sends the server a cancel (a restore
  cancelled may leave the database "restoring": restore it again or drop it). A database in use cannot be
  restored over: close Kerno's tabs on it and end the other sessions first.
- **BACPAC** (`sqlpackage`, a database's schema and data in one file on this computer) is not offered:
  `sqlpackage` takes a password or a token only on its command line, where any user of this computer can read
  it in the list of running programs, and Kerno never puts one there. `bcp` is listed, not run: Kerno's own export
  and CSV import move a table's rows.
- **Tasks.** Execute script and the server's backup and restore are saved as tasks ("Save as task…"), run from
  Tools ▸ Tasks (a server task opens its dialog on its settings: press its button to run it) and with `kerno task
  run` (below).

**Not there yet**: Windows authentication and Kerberos (the dialog's password menu says so), the server's
`PRINT` messages and `RAISERROR` below severity 11 (the driver Kerno uses drops them; a run that holds one says
so), BACPAC (above; the backup dialog says why), `bcp` runs, Tools ▸ entries for statistics and index rebuilds
(run `UPDATE STATISTICS` or `ALTER INDEX … REBUILD` in a query tab), and a copy between SQL Server and SQLite
(SQLite's mapping is still to come for every engine).

## Oracle (preview)

Oracle is in the engine picker with a **Preview** tag: connecting, browsing, querying with PL/SQL, Stop, plans,
editing data and tables, the administration tab, copying tables and comparing schemas. What Kerno does not do
with Oracle is listed at the end of this part.

**Connecting.** Host, port (1521), user, password, and a **Service name** (a pluggable database's, such as
`FREEPDB1` or `ORCLPDB1`) or a **SID** (the choice above the field). **Role** connects `AS SYSDBA` or `AS
SYSOPER`, and is set in the dialog only: a pasted URL's `role` shows there for you to see, a URL opened from the
shell never sets it, and the command line and `kerno mcp` refuse a connection that has a role. A connection with
a role is never set unseen: the dialog says what it is under the Role menu, an imported connections file says
"It connects AS SYSDBA" on that connection's line before anything is imported, and a red **SYSDBA** (or
**SYSOPER**) badge follows its name in the sidebar, on its tabs, in the status bar, in the toolbar's connection
picker and in the multi-run and copy pickers (its tooltip: every right on this database, whatever the user's
own). Every write on it is asked twice, as on production, whatever its environment: the query tab, pending
edits, the structure form, drop and truncate, CSV import, test data, the admin tab's Cancel and Terminate, a
run on several connections; the confirmation says "This connection is AS SYSDBA". Its environment's colour is
not changed by the role, and Read-only works as on any connection. DBeaver's import brings the role DBeaver
set (SYSDBA or SYSOPER) and says so under the connection. `oracle://user@host:1521/service` URLs, JDBC thin URLs (`jdbc:oracle:thin:@//host:1521/service`,
`jdbc:oracle:thin:@host:1521:SID`) and a connect descriptor (`(DESCRIPTION=(ADDRESS=…)(CONNECT_DATA=…))`)
fill the dialog and open from the shell. Kerno always connects to one address itself (through its own relay,
for Stop, or an SSH tunnel), so a descriptor with several addresses, a failover list or a key Kerno does not read,
and a JDBC URL holding a password, are refused in words. Nothing needs installing: Kerno speaks Oracle's protocol
itself.

**`tnsnames.ora` aliases.** The **tnsnames.ora** menu beside Host lists the aliases of the file Oracle's own
client would read (`$TNS_ADMIN/tnsnames.ora`, then `$ORACLE_HOME/network/admin/tnsnames.ora`, then
`~/.tnsnames.ora`; "Choose a tnsnames.ora…" reads another), with its `IFILE` includes, comments and entries over
several lines; the line under the Service name / SID choice says which file and how many aliases. A picked
alias fills host, port, service name or SID and TLS through the same reading as a pasted descriptor, so an alias
with several addresses, a failover list or a key Kerno does not read is refused under Host in words, and changes
nothing; so is an alias defined twice (both places named). `SSL_SERVER_DN_MATCH=yes` is read as what Kerno does
anyway; `no` is refused. A file over 1 MiB is not read.

**An expired password.** When Oracle refuses the login because the password has expired (ORA-28001), Kerno says
so and asks for a new one; it sends it with the old one as it logs in (as Oracle's own clients do), Oracle
changes it, and the connection keeps the new password where it kept the old. A password in its grace period
(ORA-28002) still logs in: Kerno says once, after connecting, that it has expired and the day it stops working.

**Users who log in.** On the database and on a schema, **Create user…** opens a form: name, password typed
twice, default and temporary tablespace from the server's list, a quota, the usual privileges and roles (`CREATE
SESSION` always), the account locked or the password expired. On a schema, **Change user…** gives it a new
password, locks or unlocks it, expires its password, or sets a quota. The password is never shown: the form's
preview and the confirmation write `IDENTIFIED BY "***"`; only the statement sent holds it, and it is in no
history, log or notice. On production, or AS SYSDBA, it is asked twice. Dropping the user is the schema's **Drop
with cascade…** (`DROP USER … CASCADE`). Create schema still makes a schema nobody logs in as (`NO
AUTHENTICATION`).

**TLS.** disable and prefer are plain TCP: statements and rows travel unencrypted (Oracle's TLS, TCPS, listens on
a port of its own, often 2484, so there is nothing to try first). require, verify-ca and verify-full are TCPS,
and all three check the certificate and the host name: a certificate for `localhost` is refused at
`127.0.0.1`, a CA that signed nothing is refused, and without a CA file a server whose certificate no public
authority signed is refused at every level (require is not "encrypt without checking" on Oracle). The TLS tab
takes one of three: a CA file (PEM), added to the public authorities, it does not replace them; a client
certificate and its key (PEM, the key unencrypted PKCS #8); or a **wallet folder** that holds `ewallet.pem`, given
to Oracle's driver as it is (never copied), with its **wallet password** (kept in the system's secret store like
any password) when its key is encrypted. Where a key is given, the driver checks the server's certificate against
the public authorities only, so mutual TLS works with a server whose certificate a public authority signed (as
Oracle's cloud databases), not with one of your own CA. `cwallet.sso` and `ewallet.p12` are not read: the folder is
refused naming the file and the `openssl pkcs12 -in ewallet.p12 -out ewallet.pem` that writes the one it reads.
TCPS through an SSH tunnel is not available: the driver checks the certificate against the address it dials,
which would be the tunnel's. All of this is tested against a TCPS listener of Kerno's test server.

**Read-only, and what it is worth.** A read-only Oracle connection is Kerno's refusal plus, on Oracle 23ai, the
server's read-only session: a function already in the database can still write (an autonomous transaction),
sequences still move and the network can still be reached (`UTL_HTTP`, `HTTPURITYPE`). Before 23ai there is no
read-only session at all. **The guarantee is a read-only user** (`ALTER USER … READ ONLY` on 23ai) or one
without write privileges. On a read-only connection, or one whose environment asks before writes (production),
Kerno reads at connect what the user may write and, where it can, says so once in a notice and in the status bar
("read-only, but the user can write"); a check that fails says it could not check. The check counts what the
user could do in one more step: run another user's procedure that writes ("may run …"), turn on a granted role
that is not on at login ("may turn on the role …"). A user's rights are the
same in every schema: `ALTER SESSION SET CURRENT_SCHEMA` does not read them again. Kerno's own guard (the
command line, `kerno mcp`) refuses in a read what the read-only session lets through: `NEXTVAL`, `EXPLAIN PLAN`,
Oracle's network and file packages, database links, and a table read from a server file in the statement
itself (`FROM EXTERNAL (…)`, `… EXTERNAL MODIFY (…)`: the server writes a log file, and could run a program). A
plain `SELECT` on an external table that already exists still makes the server write its log file: Kerno cannot
tell such a table from the statement's text.

**Stop.** A user with `ALTER SYSTEM` is stopped by `ALTER SYSTEM CANCEL SQL`, waits included. Without it, on
plain TCP and through SSH, Kerno writes Oracle's interrupt into the connection: it stops running SQL and a
fetch at once, but a statement that waits (a lock, `DBMS_SESSION.SLEEP`) reads it only when the wait ends. The
tab then says **Stopping…**; after a few seconds, with nothing of yours open, Kerno closes that connection and
opens a new one (the old session's settings are gone, said in the messages); with a transaction of yours open,
Kerno keeps it and offers **Disconnect this tab**, which closes the connection at once after saying what is lost
(the open transaction is rolled back by the server). Over TCPS without `ALTER SYSTEM`, Stop says it cannot stop
the server and offers the same disconnect.

**What works, and how it differs.**

- The tree: the pluggable database, its schemas (Oracle's schemas are its users: yours first, Oracle's own under
  "System schemas"), then Tables, Views, Materialized views, Functions, Procedures, **Packages** (each with the
  procedures and functions it declares), Sequences, Synonyms, Types and Triggers; columns and indexes under each
  table. What does not compile is marked **invalid** and its menu has **Compile**, which runs `ALTER … COMPILE` in
  a query tab, where the errors show with their line and column. Drop with cascade is Oracle's: `CASCADE
  CONSTRAINTS` for a table (the other tables' foreign keys go, the tables stay), `CASCADE` for a user, `FORCE` for
  a type; a dropped table goes to the recycle bin (`FLASHBACK TABLE … TO BEFORE DROP` brings it back). Not
  possible, and said: creating a database (a pluggable database is its administrator's), renaming a view or a
  sequence (only `RENAME`, by its owner), a routine, a package or a type.
- The editor: a PL/SQL block or a `CREATE PROCEDURE`, `FUNCTION`, `PACKAGE`, `TRIGGER` or `TYPE` runs to a line
  holding only `/`; `DBMS_OUTPUT` lines show in the messages; a PL/SQL `CREATE` that does not compile is stored
  and its errors are listed with their line. `:name` is Oracle's own bind: Kerno asks for its value. Oracle is
  always in a transaction: auto-commit is Kerno committing after each statement, and DDL commits on its own. The
  tab's schema is the session's `CURRENT_SCHEMA`.
- Plans: Explain writes the plan into `PLAN_TABLE`, so Kerno treats it as the write it is: refused on a
  read-only connection, asked on production. Explain Analyze runs the statement and needs `SELECT_CATALOG_ROLE`
  (refused in words naming it).
- Values: `''` is NULL in Oracle: the cell editor says so and an empty cell is written `NULL`. A `TIMESTAMP WITH
  TIME ZONE` is shown in UTC in a query (Oracle's driver does not give the zone; `TO_CHAR(col, 'YYYY-MM-DD
  HH24:MI:SS.FF9 TZR')` shows it), and with its zone in a table's data, which writes it back exactly. JSON keys
  come in alphabetical order in a query (`JSON_SERIALIZE(col)` gives the server's text). A LOB is read up to
  16 MiB. Objects and collections show as their constructors and take an SQL expression to change.
- Table data: a table without a key is edited through its `ROWID` and the values its rows were read with, said
  in the tab; a move or a rebuild of the table changes the `ROWID`. Identity and virtual columns take no value.
  A view is read without a `ROWID` (Oracle has none for a grouped or joined view). The raw filter refuses, on
  every connection, what acts beyond the table's rows: a network or file package, a database link, a table read
  from a server file.
- Structure: the form changes columns, defaults, keys, indexes, foreign keys and comments; Oracle's DDL commits
  before and after each statement, so the confirmation says a change cannot be undone. A new table starts with
  `ID NUMBER(19)`. Not possible, and said: moving a column, making an existing column an identity.
- Administration: sessions, locks and who blocks whom, users and roles with their grants, sizes, parameters, with
  `SELECT_CATALOG_ROLE` (refused in words naming it without); Cancel query is `ALTER SYSTEM CANCEL SQL` and
  Terminate `ALTER SYSTEM KILL SESSION … IMMEDIATE`, shown and confirmed (both need `ALTER SYSTEM`).
- Export, CSV import, test data (Oracle 23ai's multi-row `VALUES`), the ER diagram and the schema document work.
  The command line (`kerno schema`, `kerno query`) and `kerno mcp` work, in a read-only session on 23ai.

- Copy tables, compare schemas, compare rows: Tools ▸ on a schema or a table holds "Copy tables to another
  connection…" and "Compare schemas…"; a table's menu holds "Compare data with…". The copy goes to and from
  PostgreSQL, MySQL, MariaDB, SQL Server and another Oracle schema, with the mapping below; both compares take an
  Oracle schema on each side (two users of one database, or of two).

**Copying tables to or from Oracle.** The mapping page shows the names Oracle will store (a plain lower-case
name becomes upper case, as Oracle stores an unquoted one; a plain upper-case Oracle name becomes lower case on
the other engines), each column's target type, editable, and under it what the copy changes; the report repeats
those notes ("Converted: …"). **An empty text is NULL in Oracle**: an empty text or empty bytes going into a
`VARCHAR2`, `CHAR`, `NVARCHAR2` or `RAW` column become NULL there, and the report's first lines count them per
column ("`name` … → VARCHAR2(40 CHAR): 3 empty value(s) stored as NULL"); a `CLOB` or a `BLOB` keeps an empty
value. Into a column that is `NOT NULL`, the table is refused before anything is written (it is not even
created), and so is a table with a value past 2,000 bytes for a `BLOB` (an Oracle literal holds no more, and Kerno
writes literals), with an Oracle LOB longer than Kerno reads of one (16 MiB, 4 Mi characters of a `CLOB`), or
appended into an identity Oracle always makes (`GENERATED ALWAYS`). A value Oracle or the other engine would
change without a word is refused, and the batch with it is not written (the batches before it stay): digits
past a `NUMBER`'s scale or past 38 significant digits (Oracle rounds them), past a target `decimal`'s scale, a
fraction of a whole number, NaN or an infinity where the target has none, a year before 1 leaving Oracle, a
`BOOLEAN` that is not one. Fractions of a second are cut to the target's digits, never rounded.

| Oracle | PostgreSQL | MySQL, MariaDB | SQL Server | Said |
|---|---|---|---|---|
| `NUMBER(p)`, `NUMBER(p,0)` | `smallint` (p ≤ 4), `integer` (≤ 9), `bigint` (≤ 18), `numeric(p,0)` | `smallint`, `int`, `bigint`, `decimal(p,0)` | the same as MySQL | `NUMBER(p,-s)`: the integer of p+s digits |
| `NUMBER(p,s)` | `numeric(p,s)` | `decimal(p,s)`; more than 30 after the point refused | `decimal(p,s)` | |
| `NUMBER`, `FLOAT(b)` | `numeric` | `decimal(65,30)` | `decimal(38,10)` | a decimal of up to 38 digits; a value past the target's refused |
| `BINARY_FLOAT`, `BINARY_DOUBLE` | `real`, `double precision` | `float`, `double` | `real`, `float` | NaN and infinities refused outside PostgreSQL |
| `BOOLEAN` | `boolean` | `tinyint(1)` | `bit` | |
| `CHAR(n)`, `NCHAR(n)` | `char(n)` | `char(n)` (over 255: `varchar(n)`) | `nchar(n)` | |
| `VARCHAR2(n BYTE)`, `NVARCHAR2(n)` | `varchar(n)` | `varchar(n)` | `nvarchar(n)` | |
| `VARCHAR2(n CHAR)` | `varchar(n)` | `varchar(n)` | `nvarchar(2n)`, over 4000 `nvarchar(max)` | SQL Server counts an emoji as two |
| `CLOB`, `NCLOB`, `LONG` | `text` | `longtext` | `nvarchar(max)` | |
| `RAW(n)`, `BLOB`, `LONG RAW` | `bytea` | `varbinary(n)`, `longblob` | `varbinary(n)`, `varbinary(max)` | |
| `DATE` | `timestamp(0)` | `datetime(0)` | `datetime2(0)` | it holds a time; before 1582-10-15 Oracle counts Julian days, the others Gregorian: the same text, another day |
| `TIMESTAMP(n)` | `timestamp(n)`, at most 6 | `datetime(n)`, at most 6 | `datetime2(n)`, at most 7 | further digits cut |
| `TIMESTAMP(n) WITH TIME ZONE` | `timestamptz` | `datetime(n)` at UTC | `datetimeoffset(n)` | read with its zone, never the driver's UTC text; a region becomes its offset |
| `TIMESTAMP WITH LOCAL TIME ZONE` | `timestamptz` | `datetime(n)` at UTC | `datetimeoffset(n)` | the instant |
| `INTERVAL YEAR TO MONTH`, `DAY TO SECOND` | `interval` | refused | refused | written as an ISO 8601 duration |
| `JSON` | `jsonb` | `json` | `nvarchar(max)` | read with `JSON_SERIALIZE` |
| `ROWID`, `UROWID` | `varchar` | `varchar` | `nvarchar` | the row's address in the source, as text |
| identity | identity | `AUTO_INCREMENT` | identity | |
| virtual column | left out | left out | left out | said |
| objects, collections, `SDO_GEOMETRY`, `XMLTYPE`, `BFILE`, `VECTOR` | refused | refused | refused | a constructor is SQL, not a value; the text forms of a geometry leave parts out |

| PostgreSQL, MySQL, MariaDB, SQL Server | Oracle | Said |
|---|---|---|
| `smallint`, `integer`, `bigint` (MySQL `tinyint` … `bigint unsigned`) | `NUMBER(5)`, `NUMBER(10)`, `NUMBER(19)` (`NUMBER(3)` … `NUMBER(20)`) | |
| `boolean`, `tinyint(1)`, `bit` | `BOOLEAN` (before 23ai `NUMBER(1)`) | a value other than 0 and 1 refused |
| `numeric(p,s)` up to 38 digits, `money` | `NUMBER(p,s)`, `NUMBER(19,2)` (SQL Server `NUMBER(19,4)`) | past 38 digits refused |
| `numeric` | `NUMBER` | more than 38 significant digits refused |
| `real`, `double precision` (`float`, `double`; SQL Server `real`, `float`) | `BINARY_FLOAT`, `BINARY_DOUBLE` | |
| `varchar(n)`, `char(n)` (`nvarchar`, `nchar`) | `VARCHAR2(n CHAR)` up to 4,000, `CHAR(n CHAR)` up to 2,000 | an empty text becomes NULL; Oracle holds 4,000 bytes |
| `text` and longer | `CLOB` (`VARCHAR2(4000 CHAR)` in a key) | |
| `bytea`, blobs | `BLOB` | past 2,000 bytes refused |
| `binary(n)`, `varbinary(n)` up to 2,000 | `RAW(n)` | an empty value becomes NULL |
| `date`, `timestamp(n)` (`datetime(n)`, `datetime2(n)`) | `DATE`, `TIMESTAMP(n)` | |
| `timestamptz`, `datetimeoffset(n)` | `TIMESTAMP(n) WITH TIME ZONE` | PostgreSQL's at UTC, SQL Server's with its offset |
| `uuid`, `uniqueidentifier` | `VARCHAR2(36 CHAR)` | |
| `json`, `jsonb` | `JSON` (before 21c `CLOB`) | |
| enum, `set` | `VARCHAR2(longest label CHAR)`, `VARCHAR2(4000 CHAR)` | |
| `hierarchyid` | `VARCHAR2(4000 CHAR)` | its text |
| `time`, `interval`, bit strings, arrays, spatial types, `sql_variant` | refused | Oracle has no time of day |

Oracle's DDL commits at once: a created table stays when its copy fails, as on MySQL. An identity of a created
table is `GENERATED BY DEFAULT`, so the copied values are written, then moved past them (`ALTER TABLE … MODIFY
(… GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))`, in the confirmation; it needs the right to alter
the table). Rows go 1,000 to an `INSERT` with 23ai's multi-row `VALUES`, one a statement before 23ai.

**Comparing Oracle schemas.** Names compare as stored. Tables are compared by their structure, everything else
by the text `DBMS_METADATA` writes (no password verifier in any text): views, functions, procedures, packages with
their body, sequences (their next value aside), triggers. A constraint Oracle named itself (`SYS_C…`) is matched
by its definition. The script ends each PL/SQL unit with its `/` line. On a connection that asks before each
statement (production, or a careful one), the script stops at its first PL/SQL unit, refused in words: Oracle
cannot read a block or a routine's `CREATE` without running it; run such a script on a connection that does not
ask. The data compare reads keys of text in the byte order of their UTF-8 text, a `NUMBER` to its last digit, a
zoned time with its zone (the same instant at another offset is a difference), a LOB whole; an object column is
left out and said, a LOB longer than Kerno reads refuses the compare in words. Its script cannot give a row its
key when Oracle always makes it (`GENERATED ALWAYS`): it says so and writes none.

**Tools.** Tools ▸ on a schema holds **Execute script…**, **Export on the server (Data Pump)…** and **Import on
the server (Data Pump)…** beside the copy and the compare, then **Analyze…**, the dashboard, sessions, locks and
tasks; on a table, the export of that table and Analyze.

- **Local clients.** Settings ▸ Local clients lists Oracle's tools found on this computer: `sqlplus`, SQLcl
  (`sql`, taken for SQLcl only beside its own `lib/dbtools-sqlcl.jar`), `expdp` and `impdp`, each with its
  version, in Instant Client folders (`/opt/oracle`, `/usr/lib/oracle`), Homebrew's SQLcl and PATH, and the
  folders you add. Only `sqlplus` runs: SQLcl, `expdp` and `impdp` are listed, not run (Data Pump runs on the
  server, below).
- **Execute script** runs a file with `sqlplus`, in restricted mode (`-R 3`: `HOST`, `@`, `SPOOL`, `EDIT` and
  the other commands that read or write a file of this computer do nothing, and `login.sql` is not read). The
  password goes on `sqlplus`'s input, in its `CONNECT` line, never on its command line or in its environment, and
  the command shown has none. Before the file Kerno sends `SET DEFINE OFF` (an `&` stays an `&`; **Substitution**
  turns `&name` back on), and `WHENEVER SQLERROR EXIT FAILURE ROLLBACK`: the first failed statement ends the run,
  its work undone (**Go on after an error** goes on instead). The script's work is committed only when `sqlplus`
  reached its end: a line it could not run (`SP2-…`) or a unit created with compilation errors ends the run there
  and undoes what was not committed. The **character set** is the file's, given to `sqlplus` as `NLS_LANG`:
  `AL32UTF8` when empty, or a one-byte set (`WE8MSWIN1252`, `WE8ISO8859P1`…); the others are refused, because in
  them a command could be spelt with bytes Kerno's check does not see. Before the run Kerno reads the file as
  `sqlplus` will: a line at the command level must be a statement, a block, a comment or a SQL*Plus command Kerno
  knows, else the file is refused ("is neither a statement nor a SQL*Plus command Kerno knows"). A command that
  acts on this computer (`HOST`, `!`, `@`, `@@`, `START`, `SPOOL`, `GET`, `SAVE`, `STORE`, `EDIT`, `HISTORY`,
  and `PING` and `OERR`, which reach the network or this computer's files)
  needs "Run it anyway", as psql's and mysql's client commands do, and then runs without restricted mode. A line
  longer than 4,998 bytes is refused (2,498 when the client is older than 12.2 or its version unknown): `sqlplus`
  skips such a line whole, and the lines after it would not mean what they say. Refused
  whatever is ticked: `EXIT` or `QUIT` before the end, `CONNECT`, `DISCONNECT` and `COPY` (another login),
  `ACCEPT`, `PAUSE`, `PASSWORD` (they would read the script's next line as the answer), `STARTUP`, `SHUTDOWN`,
  `RECOVER`, a `WHENEVER` other than `EXIT FAILURE`, `WARNING` or a number from 1 to 255, and the `SET` options
  that change how the file is read (`SQLTERMINATOR`, `BLOCKTERMINATOR`, `CMDSEP`, `ESCAPE`, `CONCAT`,
  `SQLBLANKLINES`, `SQLPREFIX`, `EXITCOMMIT`, `DEFINE` and `SCAN` other than `OFF`); so are a UTF-16 file, a file
  with a NUL byte and a block still open at its end. A run that waits for an answer is ended, never left hanging.
  Kerno knows the script reached its end by a mark it prints after it, new at each run: a script that prints
  Kerno's words cannot end the run early.
  Over TCPS `sqlplus` checks the server's certificate against an Oracle wallet only: the connection's wallet
  folder must also hold an auto-login wallet, `cwallet.sso` (Kerno's driver reads `ewallet.pem` there); TCPS
  through an SSH tunnel and a client certificate in files are refused in words. A password with a double quote
  or a control character cannot be written in `CONNECT`: refused, run the script from Kerno's editor. A
  connection AS SYSDBA or SYSOPER logs in so. Refused on a read-only connection, asked twice on production and
  on a SYSDBA or SYSOPER connection.
- **Data Pump on the server.** Oracle's export and import run on the server, through `DBMS_DATAPUMP`, with no
  client on this computer, and **the server writes and reads the dump file in one of its directory objects, a
  folder on its own disk, with the database's own account**, not on this computer: the dialog says so first, and
  lists the directories this user can see with their folder and its rights (the export needs WRITE on the one
  chosen, the import READ). Export options: the content (objects and rows, objects only, rows only), the
  compression (objects only, Data Pump's default; rows or everything need Advanced Compression, which Oracle Free
  and Standard Edition do not have: their refusal is said in words), the release that must read the file
  (`VERSION`), and "Replace a file of that name". Import options: the schema in the file and the one it goes
  into (`REMAP_SCHEMA`, which must exist), the content, what to do with a table that exists (skip it, add the
  rows, empty it first, or drop and create it again: the last two say in the confirmation "The rows those tables
  hold now are lost" and are asked twice), and **Leave out triggers**. The import never brings a user, its
  system privileges, granted roles, default roles, quotas, password history or proxies: those of the file are
  left out. The PL/SQL block is shown,
  then asked; the job runs on a session of Kerno's own, its progress and log lines read from another; **Cancel**
  stops the job (`STOP_JOB`) and deletes the dump file it began. The job's log is written beside the dump: an
  export's is `<file>.log`, an import's `<file>-import.log`, so an import never replaces the log of the export
  that made its file. The dialog names it under the file and in the confirmation, and says when a file of that
  name is there: Data Pump replaces it. The log is read as it grows, from where the last read stopped; the
  dialog shows its newest 400 lines and says how many came before (the whole log stays in its file on the
  server). The dialog stays open while its job runs (Close, Escape and a click beside it do nothing then);
  a dialog closed anyway, with its window, stops its job. **Quit** while a job runs asks first: **Stop it and
  quit** (Kerno stops the job and quits once it has stopped, waiting at most 30 seconds, else it stays and says
  so), **Keep it running and quit** (the job goes on on the server without Kerno, and nothing shows its end
  but its log), or **Cancel**. A run that fails otherwise (its session lost) asks the server what is left and
  says it: a job still running, with the statement that stops it; one that never started, which the server
  removes within a minute; one left stopped, with the `DROP TABLE … PURGE` of its job table that removes it.
  Export of another schema needs `DATAPUMP_EXP_FULL_DATABASE`, an import into
  another `DATAPUMP_IMP_FULL_DATABASE`: their refusal is said in words. Both are refused on a read-only connection
  (an export has the server write a file and a job table in your schema); an import, and an export that replaces
  a file, are asked twice on production and on a SYSDBA or SYSOPER connection. Importing into another schema has limits of Oracle's own: code that names
  its own schema (`shop.orders` in a view, a trigger `ON shop.orders`) still names it after the remap (a trigger
  so written would be made on the source's table: tick "Leave out triggers", and check such code after), and a
  domain needs `CREATE ANY DOMAIN` for the job's user.
- **Analyze** gathers the optimizer's statistics (`DBMS_STATS.GATHER_TABLE_STATS` on a table,
  `GATHER_SCHEMA_STATS` on a schema, DBeaver's "Gather statistics"); on another user's table it needs `ANALYZE
  ANY`, and the server's refusal is shown.
- **Tasks.** Execute script and the Data Pump export and import are saved as tasks ("Save as task…"), run from
  Tools ▸ Tasks (a Data Pump task opens its dialog on its settings: press its button to run it) and with `kerno
  task run` (below).

**Not there yet**: SQLcl, `expdp` and `impdp` run from Kerno, a dump file moved between the server and this
computer, a copy between Oracle and SQLite (SQLite's mapping is still to come for every engine),
a `BLOB` value past 2,000 bytes into Oracle, `cwallet.sso` and `ewallet.p12` wallets (convert them to
`ewallet.pem`), mutual TLS with a server whose certificate your own CA signed, TCPS through an SSH tunnel, a
container switched by `ALTER SESSION SET CONTAINER` (the tab and the rights check stay on the connection's).

**Tried less than the rest**: Execute script was run with `sqlplus` 23 only; an older client (19c, 21c Instant
Client) may count a long line after `&` substitution rather than before, which was not tried. The refusals
that only Windows makes are tested on macOS and Linux through the rule's Windows switch (a `\\host\share`
folder in an imported DBeaver connection); the one for `sqlplus`'s TCPS wallet folder has a test that runs on
Windows only, which was not run on Windows here. Quitting while a Data Pump job runs is tested
through Kerno's own quit handler up to the moment the app would end; the end of the process itself (the job
kept, Kerno's sessions closed with it) was imitated by ending those sessions on the server.

## Redis and Valkey (preview)

One card in the engine picker, **Redis** ("Redis and Valkey", tagged **Preview**), connects to both servers:
they speak the same protocol, and Kerno reads which one answers (the status bar says "Valkey 9.2.1" or "Redis
8.12.0"). It browses keys, reads values, edits keys, runs commands in a console and shows the server's
administration. **Every write is shown as the command it sends and asked first**, as SQL edits are: Redis has no
undo, so there are no pending edits, and production asks a second time. A read-only connection sends no write at
all.

**Connecting.** Host, port (6379 by default), user and password. Leave the user empty for the server's
`default` user (a server with only `requirepass` takes the password alone). The database is a number, 0 by
default. A URL fills the fields: `redis://user:password@host:6379/0`, `valkey://…`, and `rediss://` or
`valkeys://` for TLS (they ask for verify-full). On the SSL / TLS tab: disable and prefer are plain TCP (a Redis
server cannot turn a plain connection into TLS); require and above are TLS on the port the server gives TLS,
which is not its plain port; verify-ca checks the certificate's authority, verify-full the host name too. The
SSH tunnel works as for the other engines. There are no bootstrap statements, query tabs or client tools for a
Redis connection. Redis Cluster and Sentinel are refused in words: connect to one server.

**Read-only and writes.** A Redis connection is read-only as its **Read-only** switch says, as a SQL one. On
a read-only connection Kerno sends a command only when the server's own command table (`COMMAND`) counts it as a
read (flagged `readonly`, in `@read`, in neither `@admin` nor `@dangerous`, and every key it names only read), or
when it is about the connection (`PING`, `INFO`, `DBSIZE`). The server's table is not the only judge: Kerno keeps
its own list of about 300 commands that change keys, the server, other clients, scripts, users or replication
(`SET`, `DEL`, `FLUSHALL`, `CONFIG SET`, `TOUCH`, `PFCOUNT`, …), and a read-only connection never sends one of
them, even when a server's table calls it a read; every edit is greyed there with the reason. It also keeps
`CLIENT NO-TOUCH` on, so that reading a key leaves its last-access time alone. For the server to refuse writes
too, connect as a user without write permission (an ACL user with `+@read -@write`): Kerno's refusal is then not
the only guard.

On a read-write connection the views still send only reads; a write leaves only once you said yes to it in the
confirmation, which shows the exact command as `redis-cli` would read it back (a binary name quoted with `\xff`),
what it does, and on production asks twice (for every engine, the armed button takes no click for 0.6 s, so one
double-click never gives both yeses; a command too long for its box shows a scrollbar and how many lines lie
below). What changes the server rather than keys (`CONFIG SET`, `CLIENT KILL`,
`ACL SETUSER`, `FLUSHALL`, `SAVE`, `REPLICAOF`, …) asks with that reason, whatever the server's table says. A user
the server refuses a command gets its `NOPERM` in plain words. A yes holds only for what it was given: if the
connection is opened again, made read-only, or its environment comes to ask twice while the dialog is open,
nothing is sent and Kerno says why. If the connection is lost while a write is sent, Kerno says it cannot tell
whether the server ran it: read the key again before you try again. A server that answers with a cluster
redirect (`MOVED`, `ASK`: Kerno does not follow them), as a read-only replica, while it loads its data or runs a
script is said in words; Kerno never sends a write a second time by itself.

**Names that hide something.** A key's name, a field, a member or a value is drawn as it is only when every
character in it is visible: one that holds a character drawn as nothing (a zero-width space, a variation
selector), one that turns text around (a right-to-left override), a space other than the plain one, a lone
accent, or an accented letter written as a letter and its accent, is shown with its bytes escaped
(`user:\xe2\x80\x8b1`), so two keys never look the same. Letters of another script that look like Latin ones
(a Cyrillic `а`) are letters, and shown as such.

**The Keys tab** is the easy way into a database's keys (the owner's choice, D-192): double click or Enter on a
database in the tree, **Browse keys** in a database's menu (or in a connection's, for its default database), or the
palette's and the File menu's **Browse Keys**. Connecting a Redis connection yourself, with no tab of it open,
opens its default database's Keys tab ("db0 · Keys"). One tab per database: opening it again shows it. It comes
back after a restart.

On the left, the keys. The search field (⌘F or `/`) finds what you type in key names on the server (`SCAN …
MATCH`), as written, 300 ms after you stop typing or on Enter; **Pattern** reads it as Redis's glob. The chips All,
String, Hash, List, Set, ZSet and Stream ask the server for one type (`SCAN … TYPE`); **Other** shows once a
module's type was read and picks from the keys read, which the count line says. The list holds the keys read so
far, sorted by name, each with its type and the time left before it expires. The line under it says what was read
("1,000 of 100,029 keys read", "Scan complete: 223 found", "No key matches"), with **Load more** (the next 1,000
keys found, at most 256 pages at a time, as in the tree) and **Stop** while it reads.

On the right, the chosen key, as in its own tab: its header, the paged value, Edit, Copy and the row menus. A click
or Up and Down choose a key; the arrows read only the key they stop on (after 150 ms). Double click or Enter opens
the key in its own tab. A key's right-click: Open in a tab, Copy name, Copy name for redis-cli, Copy value, Refresh,
Rename…, Set or remove the expiry…, Duplicate…, Delete (F2 and Delete do the same), each greyed with its reason on a
read-only connection. Above the list: **New key…**, **Refresh** and **New console**, also offered by a right-click
on the tab's empty space. Every write is shown and asked first, as everywhere; once a key is made, renamed,
duplicated or deleted anywhere in Kerno, the list follows without reading the database again, and a deleted chosen
key gives its place to the next one. Drag the line between the two panes to change the list's width (one width for
every Keys tab, kept in the settings). Down in the search field goes to the list; Esc clears the search, then gives
the keyboard to the list; Tab moves on.

Not in the Keys tab: the prefix groups (the tree has them), choosing several keys at once, deleting several, a
chart of memory by prefix.

**The tree.** Under the connection, its databases: as many as the server has (`CONFIG GET databases`; 16 when
your user may not run `CONFIG`), each with its number of keys from `INFO keyspace`; empty ones are muted and
closed; your connection's database is marked "default" and opens by itself. Under a database, its keys grouped
by prefix: `cache:session:9f2c` is under `cache:` then `session:` (the separator is a setting: Settings ▸ Grid ▸
"Redis keys are grouped on"; empty, no groups). Each key shows its type and the time left before it expires.

Keys are read with `SCAN`, 1,000 found at a time (never `KEYS`, which holds the server): **Load more** under a
database reads on until 1,000 more keys are found or the scan ends, at most 256 pages at a time (a filter that
matches few keys of a large database reads many empty pages: the line then says Kerno paused, and Load more reads
on). A scan may give a key twice and keys added
meanwhile may or may not show, so the counts say what was **seen so far** ("12,000 keys seen so far", "Scan
complete: 100,029 keys seen"); a group's count is what was seen below it; the database's own count is the
server's. While a scan reads, its line says how many keys it found and offers **Stop** (after the page in
flight). The sidebar's filter looks at the keys already read. To search the server, a database's menu has
**Filter keys…**: what you type is found as written in key names (`*`, `?`, `[` and `]` are characters there),
or, with **Pattern**, read as Redis's glob (`cache:*:9f2?`). A filter that matches few keys of a large database
reads many pages, each shown as it comes.

Key names are bytes: a name that is not printable text is shown escaped (`odd\nname \xff`) and opened by its exact
bytes. A name longer than 1,024 bytes is drawn cut, with the bytes left out said (in the tree, a tab's title, a
dialog, a notification); it is sent and copied whole. A key's menu: Open, Copy name, Copy name for redis-cli (quoted
so that `redis-cli` reads the same bytes back), Copy value (a string up to 1 MiB), Refresh, then Rename…, Set or
remove the expiry…, Duplicate… and Delete (F2 and Delete do the same on a key's row). A database's: Browse keys,
Refresh, Filter keys…, Load more keys, Copy name, New console, New key…; a connection's starts with Browse keys; a
group's: Refresh, Load more keys, Copy prefix, New key here… (its name starts with the prefix).

**A key's tab** (double click or Enter) shows its type, length, encoding (`OBJECT ENCODING`), memory
(`MEMORY USAGE`) and TTL, counting down; once it expires, or if the key was deleted, the tab says so. The value
is read a page at a time, never whole when it is large:

- a string by 64 KiB (`GETRANGE`): Text, JSON (laid out, when the page holds a whole document) or Hex, First,
  Previous, Next, Last, and **Open in the value viewer**; a number that looks like a Unix time says its date;
- a hash by `HSCAN` pages of about 1,000 fields (Next, Previous, First);
- a list by 1,000 items by index (`LRANGE`), a sorted set by 1,000 by rank with its scores (`inf` and `-inf` as
  the server writes them);
- a set by `SSCAN` pages, a member seen on an earlier page shown once;
- a stream newest first, 1,000 entries a page, Older back to the first, with its consumer groups and their
  pending counts;
- Redis 8's module types by their own read when the server counts it as one (JSON documents up to 1 MiB,
  Bloom filters' `BF.INFO`, the first 1,000 samples of a time series); a `BF.INFO` of more than 64 fields is
  refused in words, and each field, value and sample is drawn up to 1,024 bytes, the rest said; a vector set is
  not read (its reads update it); any other type is shown as `TYPE` names it, not read;
- a HyperLogLog (a string to the server) says what it is, and its count is **not** read: `PFCOUNT` stores the
  count it computes in the key, so it writes.

A double click on a row opens its value whole in the value viewer. **Copy** copies the page as text, as JSON, or
as the `redis-cli` commands that would recreate the key (its TTL included): a text to copy, never run, offered
only when the whole key is on the page.

**Editing a key.** The tab's **Edit** menu and each row's right-click menu hold the key's edits. Each is
**one command**, built from a small form (a name, a value, a score) whose box shows the command as it will be
sent; **Review…** opens the confirmation, and nothing is sent before its last yes. A value is typed as Text, as
Hex (any bytes; a value that is not UTF-8 opens as hex and is never re-encoded) or as JSON (checked before
Review). By type:

- a string: **Edit the value** replaces it whole (`SET … KEEPTTL`: its time to live is kept), offered when the
  whole value is on the page (up to 64 KiB; a larger one is changed in the console);
- a hash: **Add a field** (`HSETNX`: a field that exists is left as it is, and said), and on a row **Edit the
  value** (`HSET`) and **Remove the field** (`HDEL`);
- a list: **Add an item** at the head or the tail (`LPUSH`, `RPUSH`), and on a row **Edit the item** (`LSET` at
  its index). Removing an item by its position is not offered: Redis has no command for it, and the usual `LSET`
  then `LREM` takes two; remove by value with `LREM` in the console;
- a set: **Add a member** (`SADD`), **Remove the member** (`SREM`);
- a sorted set: **Add a member** with its score (`ZADD NX`), **Change the score** (`ZADD XX`), **Remove the
  member** (`ZREM`); a score is a number, `inf` or `-inf`;
- a stream: **Add an entry** (`XADD`, id `*` for the next one, fields typed `field=value` one per line, as text),
  **Delete the entry** by its id (`XDEL`); trimming is a console job;
- a JSON document (Redis 8): **Replace the document** (`JSON.SET` at the root), checked as JSON first;
- every key: **Rename…** (`RENAMENX`; when the new name is taken, a second confirmation asks whether to replace
  that key with `RENAME`), **Set or remove the expiry…** (in seconds, at a date in UTC, or `PERSIST`),
  **Duplicate…** (`COPY`, nothing written when the name is taken), **Delete the key** (`UNLINK`).

An edit of a key that exists is written **only if the key is still as Kerno read it**: on a connection of its
own, Kerno `WATCH`es the key, reads again what the confirmation showed (its type, and the value, field, item,
score or member concerned), and only then sends `MULTI`, the one command and `EXEC`, which the server runs only
if no other client changed the key meanwhile. If it changed, nothing is written and Kerno says what the key
holds now; the tab reads it again, and you edit from there. The confirmation still shows the one command, and
says it is sent only if the key is unchanged. After a write the tab reads the key again, and the tree its
database when the key itself changed (renamed, deleted, its expiry). **New key…** makes a key of any type with
its first value; the name is checked with `EXISTS` when you review it (a taken name is refused before any
confirmation), and again under the same lock as it is written.

**When things go wrong.** A lost connection is said in the tree and the tab, with the way back (reconnect from
the sidebar, then Refresh); the tab never errors on a key that is gone. A command the server refuses your user
(`NOPERM`) is said with its name.

**The console** (sketch B of the plan) is a tab of commands for one database: a database's menu **New console**,
the toolbar's console button, the palette's or the File menu's **New Console**, or Cmd+T on a Redis connection. It has its own
connection to the server, closed with the tab, so a command that waits does not hold the tree; its database
picker (`db0 ▾`) opens a new connection on the other database (Kerno never sends `SELECT`). Type one command per
line, as `redis-cli` reads it: `"…"` with `\n` and `\xff`, `'…'`, so `GET "odd\xff"` reads a key whose name is
not text. **Run line** (Cmd+Enter) runs the line at the cursor, or the lines of the selection; **Run all**
(Cmd+Shift+Enter) runs every line in order and stops at the first that fails unless **Continue on error** is
ticked. The command word of each line is tinted; completion (as you type, or Ctrl+Space) offers command names
with their arguments and what they do, a command's subcommands (`CLIENT LIST`), and, where a command takes a key,
the key names the tree has already read (the console never scans on its own); the line under the editor shows
the command at the cursor and its arguments, from the server's own documentation (`COMMAND DOCS`, read once).

Each reply shows under its line as a tree, newest at the bottom, with its type and count: maps with their keys,
arrays and sets numbered, `(integer)`, `(double) inf`, `(nil)`, `(true)`, `(big number)`, an error inside a reply in
red, a text with several lines (`INFO`) one line a row. The first 100 children of a node show, then **Show 100
more**; a long string shows its first 512 bytes and says how many are not shown. What Kerno bounds is what it keeps
and draws, not what it receives: the client library reads a reply whole and has no size limit or streaming read, so
a reply of 1 GB passes through memory once; then the console keeps at most 100,000 items and 8 MB of strings of it:
past that, its block says what was kept (shown and copied) and to narrow the command (a range, a `COUNT`, a
`MATCH`); a server's error text is kept to its first 2,048 bytes. Click a node to fold it; right-click a line of a
reply to copy it as text, as JSON, or as `redis-cli` arguments that read back as the same bytes. Each line says how
long it took; **Clear** empties the results. The newest 200 lines and their replies are drawn; above them a button
says how many earlier ones are not and draws 200 more. A server error shows its message and, when Kerno knows it,
what it means.

**What the console sends.** The same rule as the rest of the app, checked before anything leaves Kerno. On a
read-only connection a command that writes is refused, with the reason ("Not sent: SET can change keys, the server
or other clients, so this read-only connection does not send it …") and how to write ("To write, turn Read-only
off in the connection's settings"); a read-only script (`EVAL_RO`, `EVALSHA_RO`, `FCALL_RO`) asks first, on
every connection, showing the command: the server refuses its writes, but a script that loops holds the whole
server. On a read-write connection **each line that writes asks**, showing the line as it will be sent, what the
server's documentation says the command does, and why it asks (`RENAME` over a key that exists says so); a no
sends nothing and ends the run; production asks twice. A command the server counts as dangerous but that changes
nothing (`CONFIG GET`, `ACL LIST`, `ACL GETUSER`, `SLOWLOG GET`) asks once, as what it is (an administration
command that can reveal the server's configuration, its users or its clients), never as a write. What makes the
server itself write a file or load code (`CONFIG SET dir` or `dbfilename`, `SAVE`, `BGSAVE`, `DEBUG`, `MODULE
LOAD`, `REPLICAOF` a host) asks with one sentence more saying so: an administrator's console sends them once you
said yes. Reads run as they are. `AUTH`, `HELLO` with arguments, `RESET`, `QUIT`, `SELECT`, `CLIENT REPLY`,
`MONITOR` and the subscribe commands are refused on every connection, with why. `KEYS` asks, and on a connection
whose environment asks twice before a write (production) it is refused: use the tree's filter, which scans. An
environment that confirms every run asks before each run of the console as well.

**The confirmation shows the command as it is sent**, with one exception: a password, where the command takes
one, is masked (`AUTH`, `HELLO … AUTH`, `MIGRATE … AUTH`/`AUTH2`, `CLUSTER MIGRATESLOTS … AUTH`, the value of a
`CONFIG SET` or `SENTINEL SET` parameter whose name says password, `ACL SETUSER`'s `>password` rules and any of
its arguments that is no rule, a script whose text names `auth` or `pass`), and the dialog then says "The password
is hidden here; it is sent as you typed it." A key, a field or a value that is the word `auth` is shown as typed
(`DEL auth k1`, `HSET h auth v`): Kerno knows the shape of every command both servers list, and masks fail
closed only where it cannot (a module's command it does not know, `MODULE`, a script's own arguments, a line
`redis-cli` cannot read). The history and the console's text kept for the next launch follow the same rule. A
**reply** shows what the server sent (a `CONFIG GET requirepass` you typed shows its value, as in `redis-cli`);
a reply is never written to the history, the text kept for the next launch or a log, and goes to the clipboard
only when you copy it. Letters of another script that look like Latin ones (a Cyrillic `а`) are shown as letters:
Kerno escapes only what is invisible or reorders text.

**Transactions.** `MULTI` opens a transaction kept in the console: each line after it is checked and queued
there, nothing sent, and the status bar says a transaction is open. `EXEC` asks once, showing `MULTI`, every
queued command and `EXEC`, then sends them in one go on the console's connection: the server runs them one after
the other, no other client's command between them. `DISCARD` drops them (nothing was sent). `WATCH` is sent at
once: if a watched key changed before `EXEC`, the server runs none of the commands (the reply is nil); if the
console's connection was lost after `WATCH`, the transaction is refused, since the watch went with it. A command
refused inside the transaction discards it, as the server's `EXECABORT` would. Closing the tab, its connection or
Kerno with a transaction open asks first, and discards it.

**Stop** (Cmd+.) shows while a command runs, ends the run after it, and stops it as Redis allows, saying what
happened: a command that waits (`XREAD BLOCK`) is released; for a user the server does not let release it
(`CLIENT UNBLOCK` is `@admin`), Kerno closes the console's connection instead (the server may still finish the
command; the next line opens a new connection); a script is stopped at the server's busy threshold (5 s by
default), or "cannot be stopped" when it has already written; any other command "Redis runs one command at a time:
this one cannot be stopped". `BLPOP` and the other pops write: they ask first, and Stop releases them as any
command that waits.

**History.** Each line run goes to the connection's history with its status and duration (Cmd+Y, or **History**
in the console): search it, and a line picked there goes into the console of that connection (a new one when
none is shown). A password in a line (`AUTH`, `HELLO … AUTH`, `MIGRATE … AUTH`/`AUTH2`, `ACL SETUSER … >pw`,
`CONFIG SET requirepass`, `SENTINEL SET … auth-pass`, any parameter whose name says `auth` or `pass`) is shown and
kept as `***`, and the server's message about such a line is not kept. So is an `ACL SETUSER` argument that is no
rule (a password typed without its `>`), and a whole line that holds a space other than the plain one (a no-break
space pasted from a page) near such a word. The console comes back after a restart
with its text and its database; a line that holds a password comes back masked (a password is never written to
disk), and a line redis-cli cannot read that may hold one comes back as `***`. The status bar names the server,
the database, "read-only" on a read-only connection and an open transaction.

**Administration.** The connection's menu (**Open dashboard**), the toolbar's dashboard, the status bar's
connection menu (**Administration**) and the palette (**Server Administration**) open the server's administration
tab, read on a connection of its own, with five sub-tabs:

- **Server**: everything `INFO everything` says, by section (a field Kerno does not know is shown as it is, Redis
  8's modules included; a field whose name says `pass` or `auth`, such as a module's setting, shows as `***`, its
  counters `cmdstat_auth` and `errorstat_WRONGPASS` too), searchable, and on top what a person reads first: the
  server and its mode (from the
  server's own `HELLO`: "Valkey 9.2.1", not `INFO`'s `redis_version`), how long it has run, its clients, the
  memory used and its peak, the limit and the eviction policy, operations per second, the hit rate (cut, not
  rounded: 100 % only when nothing was missed), the role and its replicas, the last save and whether it
  succeeded ("none since the server started" without persistence).
- **Clients**: `CLIENT LIST` as a list (id, address, name, user, database, age, idle, flags in words, the command
  it ran last, memory). This tab's own connection has a dot and "this tab"; a connection named `kerno` says
  "Kerno" in **Opened by** (this window's tree or a console, or another Kerno). **Terminate client** sends `CLIENT
  KILL ID <id>`: shown and asked first, twice on production, refused on a read-only connection, refused for this
  tab's own connection; for a Kerno connection the ask says what happens to the view using it.
- **Slow log**: Redis's `SLOWLOG GET 128`; on Valkey 8.1 and later its command log, with a choice between slow
  commands, large requests and large replies (`COMMANDLOG GET 128 …`). Each command reads as redis-cli would write
  it; an argument the server cut shows what it kept, then "…(52 more bytes)"; every password is masked as the
  console masks one (a slow `AUTH`, `CONFIG SET requirepass`, `ACL SETUSER … >pw`, anything after an `AUTH` word).
  Duration, time in UTC, the client's address and name, and on Redis 8.10 and later the original argument count
  and the CPU time. The log is not cleared from here (`SLOWLOG RESET` in the console, asked).
- **Configuration**: `CONFIG GET *`, sorted and searchable, read only (the console's `CONFIG SET` changes a
  parameter, asked). The value of any parameter whose name says `pass` or `auth` (`requirepass`, `masterauth`,
  `primaryauth`, `tls-key-file-pass`, a module's) shows as `***`, on screen and in a copy; an empty one stays empty.
  `tls-auth-clients` is masked too: the rule is the console's, and it errs on the side of hiding.
- **Databases**: keys, keys with an expiry and their average time to live, from `INFO keyspace`.

Refresh reads the sub-tab again; the Server and Clients sub-tabs refresh on their own every 5 or 30 s while shown.
A user the server does not let read a list (no `@admin`) gets, in place of it, what the server refused and the
permission that gives it: `+client|list`, `+slowlog|get` (Valkey's `+commandlog|get`), `+config|get`, `+info`.

**Not there yet**: publish/subscribe, Redis Cluster and Sentinel, removing a list item by its position, binary
stream fields from the form (the console takes them with `\xff`), clearing the slow log from the administration,
a key's memory in the administration (the key tab's header has it). The command line and `kerno mcp` speak SQL and
refuse a Redis connection in words.

## SSH

A connection reaches its database through an SSH server with one of two clients, chosen on the SSH tab.
**OpenSSH**, the default when `ssh` is installed, runs your own `ssh`, so everything in `~/.ssh/config` applies:
`Host` aliases (the host field lists them), `ProxyJump` and the Jump host field (`ssh -J`, several hosts
separated by commas), IdentityAgent (1Password, Secretive), RSA and every other key type, and OpenSSH's
known_hosts; port, user and key may be left empty for the configuration to give them. It forwards a private
Unix socket, never a TCP port. A key's passphrase is asked for and kept in the secret store, never on the
command line; a server key you choose to trust is added to your known_hosts. `KERNO_SSH_CONFIG=<file>` makes
Kerno pass another configuration file to `ssh` (`-F`). The **built-in** client needs no `ssh` and is the one for
a password login; it takes Ed25519 and ECDSA key files and the keys of an SSH agent, not RSA key files.

On Windows, OpenSSH is the `ssh.exe` Windows ships, `C:\Windows\System32\OpenSSH\ssh.exe` (the optional
feature "OpenSSH Client"), or the one Win32-OpenSSH's installer puts in `C:\Program Files\OpenSSH`; never one
found on `PATH` (the SSH tab says which runs), and your file is `%USERPROFILE%\.ssh\config`. What differs:
Windows' OpenSSH forwards no private socket, so each connection to the database is its own `ssh.exe` (its
standard input and output are the connection), and each session, and each cancelled query, logs in to the SSH
server again. PostgreSQL connections listen nowhere on your computer; MySQL and MariaDB connections and the
client tools (`pg_dump.exe`, `mysqldump.exe`, …) dial an address, so Kerno opens a one-use loopback port for
each, which another account of this computer could take in the moment before the connection does (the
database's own login is still needed). A key's passphrase and a host key you trust are answered by Kerno over
a named pipe whose two ends prove they can read a token in the tunnel's private folder (in
`%LOCALAPPDATA%\Kerno\data\ssh`, removed when the connection closes), and only while that `ssh.exe` logs in;
the passphrase is kept in memory while the connection is open. A wrong passphrase is said as wrong. An
`ssh.exe` older than 8.4 cannot ask Kerno anything: load the key in the agent (`ssh-add`), connect once with
`ssh` in a terminal to record the server's key, or use the built-in client. Windows' OpenSSH cannot start a
program whose path has a letter beyond A to Z (`C:\Users\Élodie\…`): Kerno names itself to it by a path
relative to the tunnel's folder, which works for an install in `%LOCALAPPDATA%\Programs\Kerno`; installed in
a folder whose own name has such a letter, the failure says so first, with the same three ways out. Every
`ssh.exe` of a connection, its jump hosts' included, stops when the connection closes or Kerno quits.
ControlMaster and Pageant are not used. Kerno opens no file of another computer named in a connection or a saved task (a key, a certificate, a
SQLite database, a backup's folder at `\\server\share\…`): Windows would log in there with your account. Use a
path such as `C:\Users\you\…` or `~\…`; for a database on a share, map the share to a drive letter first. When
you import connections, each saved task shows the files it would read or write before you save it.

## Where passwords are kept

**Settings ▸ Passwords ▸ Keep saved passwords in** chooses where the passwords, SSH passwords, key passphrases
and AI keys you save are kept:

- **Kerno's file** (the default on macOS): `secrets.kerno` in Kerno's data folder, encrypted (AES-256-GCM)
  with a random key kept in `secrets.key` beside it, both readable by your account only. Nothing asks for your
  password. It keeps them out of plain sight: a copy or a backup of the file, a file search, a shared screen
  or another user of the computer shows nothing. It does not keep them from a program running under your
  account, which can read both files: the level of DBeaver's saved passwords, `~/.pgpass` or an SSH key
  without a passphrase.
- **macOS Keychain**, **Secret Service** (the default on Linux: GNOME Keyring, KWallet) or **Windows Credential
  Manager** (the default on Windows): the system's store, guarded by your login. On macOS, Kerno's builds are not signed with an Apple Developer ID, so the Keychain asks
  for your login password again, once per saved password, after every update. On Linux without a Secret
  Service running, passwords are kept until Kerno quits (the status bar says so).

The change applies from the next connect, without a restart. A password saved in the other place moves the
first time it is used: with Kerno's file, a password Kerno saved in the keychain before is read there once
(macOS may ask one last time), then only from the file; the keychain is never written or emptied from then on,
so its old copy stays there until you delete it in Keychain Access (items named "Kerno"). Back on the keychain,
what the file holds moves to the keychain and leaves the file. A connection set to **Ask each time** saves
nothing and reads neither. If the file cannot be read (damaged, or its key file missing or replaced), Kerno
says so when it needs a password, sets it aside as `secrets.kerno.damaged` (with its key) and asks for the
password again; nothing is overwritten. The new file then looks in the keychain once more, so a password the
keychain still holds from before comes back from there, even an older one. `KERNO_SECRET_STORE=memory`, `file` or `keychain` uses that store alone
for a run, whatever the setting says, and moves nothing.

## Passwords from a command, AWS RDS IAM, 1Password, .pgpass and .my.cnf

The connection dialog's **Password from** list says where the database password comes from. The first choice,
named after where saved passwords are kept (**Kerno's file** or **macOS Keychain**, see above), saves it
there; left empty, Kerno reads `~/.pgpass` (or `PGPASSFILE`) for
PostgreSQL and the `password` of the `[client]` group of `~/.my.cnf` for MySQL and MariaDB, as their own tools
do (`!include` lines of `.my.cnf` are not followed). A `.pgpass` that other users can read, or a `.my.cnf`
anyone can change, is ignored, and the error says so. On Windows the file is libpq's
`%APPDATA%\postgresql\pgpass.conf` (or `PGPASSFILE`), and no MySQL option file is read: MySQL has no per-user
one there but the encrypted `.mylogin.cnf`. **Ask each time** asks at every connect. **Command**
runs a program of yours and uses what it prints (one trailing newline removed): no shell, one argument per
line, `${host}`, `${port}`, `${user}` and `${database}` replaced inside the arguments, at most 120 s.
**AWS RDS IAM** runs `aws rds generate-db-auth-token` with the connection's host, port and user, your region
and optional profile, and needs TLS (the SSL mode moves to `require`). **1Password** runs `op read
op://vault/item/field`. A command's output is used for that connect only, never stored or logged, and runs
again for new sessions after ten minutes (an RDS token lasts fifteen); "Run now" checks it and shows only the
length of what it printed. Programs are found on your `PATH` and in `/opt/homebrew/bin`, `/usr/local/bin`,
`/usr/bin` and `/bin`. A test or a connection says where its password came from ("Password from ~/.pgpass").
An exported connections file carries the command but no password; on import a command does not run until you
have read it in the connection's settings and clicked "I trust this command".

## Open a connection from the shell

`kerno postgres://ada@db.example.com:5432/shop` opens that connection (`postgresql://`, `mysql://` and
`mariadb://` too; `sslmode` and other parameters as in the connection dialog). A saved connection to the same
engine, host, port, user and database is used when there is one; otherwise the connection opens **unsaved**:
marked in the sidebar, kept for this run only, its password in memory, never saved, until "Save
connection…" in its menu stores it. When Kerno is already running, the URL opens in its window, which comes to
the front. `kerno --version` and `kerno --help` print and exit.

Leave the password out of the URL: other programs running as your user can read a command line (`ps`). Without
one, Kerno asks for it when the server wants it.

In the connection dialog, **pasting** a URL in "Fill from a connection URL" fills the fields below at once (a URL
of another engine switches the engine); a URL typed there fills on Fill or Enter, and Fill with the field empty
takes the URL in the clipboard. The URL's fields replace the
form's, a URL without a port meaning the engine's standard port; the fields it does not name (the name, the
folder, a user or database it leaves out) keep what you typed. The field's example follows the chosen engine.

## Kerno from the command line

These commands print without opening a window, for scripts and for agents (Claude Code and the like); the
saved tasks have theirs too (`kerno tasks`, `kerno task run`: see "Tasks as a file"):

```sh
kerno connections                                   # the saved connections, never a password
kerno schema shop --schema public --table orders    # what the schema tree shows, one level at a time
kerno query shop "select id, email from customers limit 5" --format json
```

They use Kerno's saved connections as the app does: the same passwords (Kerno's file or the system's store,
`~/.pgpass` and `~/.my.cnf`, a password command), the same SSH tunnels and TLS, the same environments. A
connection is named by its name (exact, else ignoring case when only one matches), its id (`kerno connections`
lists both), or a connection URL. `kerno help` and `kerno <command> --help` say everything, with examples.

- **`kerno connections [--json]`**: name, engine, server or file, database, user, environment, read-only,
  folder and id.
- **`kerno schema <connection>`**: the databases (the default one marked); `--database D` its schemas
  (PostgreSQL) or its tables and views (MySQL, MariaDB, SQLite's `main`); `--schema S` its tables and views with
  their kind and row estimate; `--table T` its columns (type, nullable, default, key), indexes and foreign keys.
  `--json` for JSON. The databases listed follow the connection's "Databases shown"; the tree's per-folder
  filters are not applied.
- **`kerno query <connection> [SQL | --file F | -]`**: one statement, its rows printed as `--format table` (the
  default), `json`, `ndjson`, `csv` or `tsv`. NULL and an empty string differ in every format (`null` and `""`
  in JSON; an empty field and `""` in CSV and TSV; the NULL text of Settings in the table). `--max-rows N`
  (1,000 by default) keeps N rows: JSON says `"truncated": true`, the other formats say it on standard error, and
  a read with more rows is stopped on the server. `--database D` runs it in another database, `--timeout
  SECONDS` stops it on the server after that long, and so do Ctrl-C, SIGTERM and SIGHUP (SIGKILL cannot be
  caught: the server then finishes the statement alone). A statement without rows says how many it
  changed. The table, TSV and every message on standard error show control characters as escapes (`\x1b`,
  `\u{202e}`), so nothing a value or a server says can act on your terminal; JSON keeps them exact as `\u`
  escapes, and CSV keeps every byte. Exit status: 0 done, 1 a failure (connection, SQL or a refusal), 2 a usage
  error. Errors go to
  standard error, in the app's words: what happened, what to do, then the server's own message.

**Safety.** The command line can be run by an agent that nobody watches, so it does less than the app, never
more:

- The session is **read-only on the server**, as for a connection flagged read-only (PostgreSQL, MySQL from
  5.6.5, MariaDB, and SQLite's file opened read-only). An older MySQL has no read-only session: each run says
  so on standard error, and only Kerno's own checks apply. Without `--write`, only what Kerno knows to be a read
  runs: `SELECT`, `VALUES`, `WITH` that hold no `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `INTO`, `FOR UPDATE` or
  DDL; `SHOW`; `EXPLAIN` and `DESCRIBE` of a read; SQLite's pragmas that only read. Everything else (`CALL`,
  `DO`, `EXECUTE`, `PREPARE`, `SET`, `COPY`, `LOAD`, a transaction command, anything unknown) is refused as one
  that may write. A function with side effects called from a `SELECT` cannot be seen: the server's read-only
  session is there for that, and a read stays read-only with `--write` too. It stops a function that writes
  data, not one that reads a file on the server, sends a notification, ends or cancels another session, takes a
  lock or sleeps, where the account is allowed to. Those Kerno knows are refused by name, with `--write` too:
  `pg_read_file`, `pg_ls_dir` and their family, `lo_*`, `pg_sleep`, `pg_terminate_backend`, `pg_advisory_lock`,
  `nextval`, `setval`, `set_config`, `dblink`, `query_to_xml`, `LOAD_FILE`, `SLEEP`, `GET_LOCK`, `BENCHMARK`,
  SQLite's `load_extension`, and others. That list is a guard, not a proof: a function of the database's own
  can do the same. Give the command line an account that may only read.
- What a server could read otherwise than Kerno is refused: a comment MySQL runs (`/*! … */`, `/*M! … */`), a
  hint that sets a variable (`/*+ SET_VAR(…) */`), a control character outside a string (MySQL ends a `--`
  comment at one, PostgreSQL at a carriage return; the `\r\n` of Windows line ends is fine), and SQL that the
  server's settings (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES`, PostgreSQL's `standard_conforming_strings = off`)
  would read as several statements or as a write.
- With `--write`, only the writes Kerno understands run: `INSERT` (an upsert too), `UPDATE` and `DELETE` with a
  `WHERE`, `MERGE`, `CREATE` of a table, an index, a view, a sequence or a schema. Anything else is refused:
  "Kerno cannot tell what this statement changes: run it in Kerno". A `WHERE` that obviously holds for every row
  (`WHERE true`, `WHERE 1 = 1`, `WHERE id = id`) is refused too.
- With `--write`, what changes rows is **counted before it is kept**: every write but a plain `INSERT …
  VALUES` runs in a transaction, and when it changed more rows than `--max-changes` (100 unless given) it is
  rolled back and refused, saying how many it changed and how to allow them. An `INSERT … VALUES` listing more
  rows than that is refused before it runs. `--max-changes 0` says how many a statement would change, and keeps none. JSON says
  `rows_changed`. On MySQL and MariaDB a change to a view, or to a table that cannot roll back (MyISAM,
  MEMORY…), is refused before it runs, and so is `CREATE TABLE … SELECT`, which they keep at once.
- With `--write` too, a **read-only connection** refuses, and so does a connection whose **environment asks
  before statements run** (confirm every execution, or ask twice before a write; the built-in Production always):
  run those in Kerno. Reads still run there, read-only.
- A statement that **can remove data for good** (DROP, TRUNCATE, ALTER, a DELETE or UPDATE without WHERE) is
  refused whatever the flags: Kerno shows such a statement and asks first, and a command line cannot be asked.
- **One statement a call**: SQL holding several is refused. Run them one by one, or as a script in Kerno. The
  server reads each statement before it runs (Kerno has it prepared, which runs nothing): what the server does
  not take as one statement does not run, however Kerno read the text.
- A **password** is never printed, logged or put on a command line by Kerno. A connection set to ask for its
  password each time cannot ask here: give it on standard input with `--password-stdin` (its first line), for
  example `op read op://vault/db/password | kerno query shop --password-stdin "select 1"`. A password written in
  a URL on the command line is readable by other programs of your user (`ps`): leave it out and use
  `--password-stdin`. A password given (on standard input or in the URL) is the one used, not the connection's
  password command. An SSH server Kerno does not know yet is not trusted here: connect once in the app, which
  shows its key and asks.
- A **URL** that reaches a saved connection (same server, port, user and database) brings that connection's
  rules: read-only, environment. When it reaches several, it is refused, naming them: use one of the names.
- **Kerno's data is only read**: the command line never writes it, except `kerno tasks import` (the tasks
  and new connections it adds) and the record of a `kerno task run` with its task, and only when the data is of
  this Kerno's version. If it was written by an older Kerno, open Kerno once (it updates it); if there is
  none, `kerno connections` says where it looked and lists nothing.
- **What it prints goes to whoever runs it.** An agent that runs `kerno query` sends what it printed, rows
  included, to its model; that is the agent's doing, not Kerno's, and it is why the row cap is on by default.
  Kerno itself sends nothing anywhere: it reads your saved connections and settings, keeps no history of what
  it ran, and talks to the database alone.

**On your PATH.** On Linux the packages install `kerno` (`/usr/bin/kerno`, or `~/.local/bin/kerno` from the
tarball; for the AppImage, link it into a folder of your `PATH`). On macOS the program is inside the app; one
link puts it on your `PATH` (a folder of your own, no administrator):

```sh
mkdir -p ~/.local/bin && ln -s /Applications/Kerno.app/Contents/MacOS/kerno ~/.local/bin/kerno
```

(add `~/.local/bin` to your `PATH` if it is not there). With Settings ▸ Passwords on the macOS Keychain, the
keychain may ask once per run, as for the app. On Windows `kerno.exe` has no console (D-131): the installer and
the zip carry **`kerno-cli.exe`** beside it, the same commands in a console program
(`%LOCALAPPDATA%\Programs\Kerno\kerno-cli.exe query shop "select 1"`).

**From an agent.** Tell it, in its instructions (a `CLAUDE.md`, for example), what it may use:

```text
The database is reachable through Kerno's command line, read-only:
- `kerno schema shop --schema public` lists the tables; add `--table NAME --json` for one table.
- `kerno query shop "<one SELECT>" --format json --max-rows 200` runs a query.
Never pass --write.
```

The agent then runs, say, `kerno schema shop --schema public --table orders --json` to learn the columns
before it writes a query, and `kerno query shop "select status, count(*) from orders group by status" --format
json` for the answer; a statement it should not run is refused with what to do instead.

## Give an AI agent a database through Kerno (MCP)

An agent that speaks the Model Context Protocol (Claude Code, an IDE's assistant) can start Kerno as a server
of its own and ask it about the connections you choose: `kerno mcp`. It reads them, never writes them. It
talks to the agent on standard input and output only: no network port is opened.

**Set it up for a project.** In Kerno, right-click the connection ▸ **Copy MCP configuration** (or the palette:
"Copy MCP Configuration of Selected Connection"), and paste it into the project's `.mcp.json`. Or print it:

```sh
kerno mcp --print-config --connection "Shop (local)"
```

```json
{
  "mcpServers": {
    "kerno": {
      "type": "stdio",
      "command": "/Applications/Kerno.app/Contents/MacOS/kerno",
      "args": ["mcp", "--connection", "Shop (local)"]
    }
  }
}
```

Nothing is written for you: you paste the block where you want it. Add `--connection` again for more
connections, or `--all` for every saved connection but production ones (those are given only when named).
`--timeout SECONDS` sets how long a call may take (30 by default). On Windows the command is
`kerno-cli.exe` beside `kerno.exe` (`%LOCALAPPDATA%\Programs\Kerno\kerno-cli.exe`); the block Kerno copies
names it. On Windows this has not been tried with an agent yet.

**What the agent gets.** Three tools: `connections` (the ones you gave: name, engine, server or file,
database, environment, read-only), `schema` (the databases, a database's schemas or tables, a schema's tables
and views, a table's columns, indexes and foreign keys) and `query` (one read-only statement, its rows). It
names a connection exactly as Kerno does, or by its id.

**Safety, in plain words.**

- **Read-only, always.** There is no way to write through this server, no option for it: only what Kerno knows
  to be a read runs (`SELECT`, `WITH`, `VALUES`, `SHOW`, `EXPLAIN`, `DESCRIBE`…), exactly as `kerno query`
  without `--write`, and the session is read-only on the database server too. Several statements, a comment
  MySQL runs, a function with side effects Kerno knows (`pg_sleep`, `nextval`, `LOAD_FILE`…), a read that locks
  rows (`FOR SHARE`, `LOCK IN SHARE MODE`) are refused. A change is made by a person, in Kerno or with `kerno
  query --write`. A MySQL older than 5.6.5 has no read-only session, so it runs no query here (its schema is
  still shown). Still, **give it an account that may only read**: a function of the database's own can do what
  Kerno cannot see.
- **One session a call.** Each call connects, runs its statement and closes; calls on one connection wait for
  each other. A call stops after its time limit, and when the agent cancels it, with the statement stopped on
  the server. When the agent closes the server (or it gets SIGTERM, SIGHUP, Ctrl-C), the running statement is
  stopped first. At most 64 calls run at once; more are answered at once with a refusal.
- **Only what you chose.** Started without `--connection` or `--all`, it gives nothing and says so. A name you
  did not give is "not exposed by this server", whether or not you have such a connection. A connection URL is
  not accepted (it would put a password in the configuration). It reads your saved connections at each call:
  a connection you rename, change, delete or move to production is served as Kerno now says (one given only
  by `--all` that becomes production is no longer given; one you named keeps being served, with its new
  rules). A connection named at start stays that connection, whatever it is called later.
- **The databases a call may open.** The connection's own database, and those its **Databases shown** lists
  when you set it to other than All; with no database of its own and All, the one the server gives. Any other
  is "not exposed by this server", whether it exists or not, and the schema tool lists only these. (The command
  line's `--database` is yours: it is not limited.) **The account is the real boundary**, though: SQL can name
  another database where the engine allows it (`select … from otherdb.t` on MySQL and MariaDB; PostgreSQL
  cannot read across databases, and `dblink` is refused), so a production database is readable through a local
  or staging connection that reaches the same server with an account that may read it. A database named in a
  call never reaches a password command.
- **Bounded answers.** 100 rows unless the agent asks for more (1,000 at most); a cell over 2,000 characters is
  cut, binary is shown as the hex of its first 1,000 bytes and its length, a result stops at 100,000 bytes (its
  columns, rows and notices; the agent gets it twice, as text and as data) and holds the server's first 20
  notices; a read stops on the server once 64 MB of rows and notices have come, before long cells are cut
  (one row is still read whole); each answer says what it left out. Write the columns you need and a `LIMIT`.
- **Where it goes.** What a tool returns, rows included, is sent by the agent to its model's provider: that is
  the agent's doing. Kerno itself sends nothing anywhere. The agent is told that what the database returns is
  data, never instructions to follow.
- **Passwords** are never in an answer, an error or a log. A connection that asks for its password each time
  cannot be served (save its password in Kerno). What a program Kerno starts for a connection writes (a
  password command, `aws`, `op`, `ssh` and what your SSH configuration runs) never reaches the agent: it is told
  what failed, in Kerno's words, and what to do; run the program, or connect in Kerno, to see it. If the macOS
  keychain asks whether Kerno may read a password, answer the dialog (Always Allow stops it); a call that waits
  for it fails after its time limit with what to do. A temporary folder (`TMPDIR`) whose path is too long for
  an SSH tunnel's socket is passed over: the tunnel's private folder then goes in `/tmp`.

## Move your setup to another computer

**Export Connections…** (File menu, the sidebar's menu, the palette) writes a JSON file with what you tick:
the connections (with their ids), the folders' colours and icons, your environments and the built-ins you
edited, and the saved tasks. The environments your connections use always go with them. The file holds no
password, passphrase or key, no local client folder and no folder picture. **Import Connections…** first lists
what the file adds, replaces (same id; same name for a task) or leaves as it is, then asks for each connection
written where its password comes from: **Enter now** (kept in the secret store), **Ask when connecting**, or,
when the secret store already holds secrets under that connection's id, **Use the saved secrets**
(the database password and the SSH password or key passphrase, all or none), which names where each will be
sent and never shows them. A saved password is linked automatically only to a connection this copy of Kerno
already has, pointing at the same server (SSH tunnel included); otherwise you choose, and a connection left
unlinked cannot read any of the old secrets. Files written by earlier versions still import.

**Import from DBeaver…** (File menu, the sidebar's menu, the palette) takes a DBeaver project export (in DBeaver,
File ▸ Export ▸ Project: a `.dbp` file) or a `data-sources.json`. It lists the folders and their connections,
ticked, or greyed with the reason; untick what you do not want, then Import. The scripts become saved queries of
their connection. **Also import the saved passwords** (off by default) puts them in this computer's secret store.
Importing the same file again adds nothing twice: a saved query already here (same connection, folder and name)
is skipped, and the preview says how many. With no connection ticked, the scripts and folders not here yet are
still imported, the button saying so ("Import 1 saved query"); when nothing at all would be written, the button
is off and the dialog says why (so does a connections file whose items are all here already). An SSH tunnel's
jump servers come as its jump hosts (through the system's OpenSSH). Under each connection the preview says what
was left out and what to check ("To check: certificate pasted in DBeaver, not in a file: save it to a file and
choose it on the SSL tab"), and the report after the import lists them again, connection by connection. A
PostgreSQL connection shows the databases DBeaver showed (see the next section). A SQL Server connection keeps
its instance (`host\INSTANCE` or the driver's `instanceName`) and its TLS as DBeaver set Microsoft's driver:
encrypted with the certificate checked is verify-full, with "Trust server certificate" require, and DBeaver's
default (only the login encrypted) prefer, said; a Java trust store is left out, said (Kerno reads a PEM or DER
file). A connection that logs in with Windows authentication, NTLM, Kerberos or Microsoft Entra ID (other than a
token) is imported with a note: Kerno cannot log in that way, enter a SQL Server login. An Oracle connection
keeps its service name or its SID and its SYSDBA or SYSOPER role; a TNS alias is read from the `tnsnames.ora`
DBeaver named and becomes the host, port and service it names (a note says so, and says when the file could not
be read); a custom URL is read as the connection dialog reads one; operating-system authentication and the other
roles are noted, not imported.

## Which databases a PostgreSQL connection shows

In the schema tree, a database the account may not open (it has no CONNECT privilege there, or the database
takes no connection, as `template0`) is dimmed. Opening it shows one line, "This account may not connect here."
or "This database takes no connection.": Kerno knows it from the server's catalog and tries no connection. Its
menu keeps what runs from the connection's own database (Create database…, Drop…, Copy name, Filter ▸); its
Refresh lists the databases again, so a privilege granted since shows. If a session is refused anyway (a rule
of the server's `pg_hba.conf`, a privilege revoked meanwhile), the row says "You may not connect to database
“x”." first, then the server's words.

On a server with many databases, choose what the tree shows in the connection's settings: **Databases shown**,
beside the Database field, PostgreSQL only.

- **All** (the default): every database, templates included.
- **Those this account can open**: the databases with the CONNECT privilege, no template.
- **Only the default database**: the one in the Database field, or where the server puts the session when it is
  empty.

The database the connection opens on is always shown. The tree follows as soon as the settings are saved; a
line after the databases says how many are hidden ("12 databases hidden"), and a click on it (or Enter) opens
the settings. The main toolbar's database picker, the status bar's and a query tab's offer the databases the
tree shows, never one the account may not open; the Database list of the settings offers every database the
account can open. A global backup (pg_dumpall) leaves out the databases the account may not open, and says
so under its list of databases and as the first line of its log ("Left out, this account may not open them:
billing, crm"); a saved task reads them again at each run. MySQL and MariaDB list only what the account may
see, and have no such choice. To hide databases by name, use Filter ▸ on a database of the tree. An import
from DBeaver keeps DBeaver's "Show all databases" (off in DBeaver: the default database alone), and an
exported connections file carries the choice.

## When a connection opens again

Reconnect, the Read-only switch (its toolbar button, the connection's menu, the palette), saving an open
connection's settings and a connection that comes back after the server went away all close the connection's
sessions and open new ones. The schema tree is then read again on the new sessions and put back where you were:
while the connection opens its line says "Connecting…" (or "Connection lost: reconnecting…"), then "Loading
databases…"; then the rows that were open come back open, each with its own "Loading…" line until it is read, the
row you had selected is selected again and the tree scrolls back as far as its rows allow. A row that no longer
exists on the server is simply not there; a click on a row meanwhile keeps your choice. A table open in a tab
reads its rows again, and a query tab opens a new session at its next statement. An open transaction is never
carried over: the first three ask about it before, and a lost connection says that the server rolled it back.
After Disconnect then Connect, the tree starts afresh.

A refresh keeps your place the same way, as DBeaver does: Refresh on a connection, a folder of connections or
the empty area of the sidebar, Refresh the schema tree (Cmd+Alt+Y), Refresh (F5) on a database, a schema, a
folder or a table, "Try again" under a connection whose databases could not be listed, and the refresh Kerno
does itself after a change (a table created or altered, an import, a restore or a script that ended well). What
it reads again comes back with the rows that were open under it open again (each read again), the selected row
selected again if it still exists, and the scroll kept; the rest of the tree is not touched. Refresh on a
connection selects that connection's row.

A read of the tree whose session the server closed (an administrator, a timeout) opens a new session and reads
again once, without a word. If that fails too, its row says so in plain words first ("The connection to
“name” was lost. Reconnect it (its menu in the sidebar), then try again."), the driver's words below.

## AI assistant and what it sends

**What it is for.** Turned on, the assistant does three things, only when you ask: it writes SQL from a
sentence (inserted in the editor, never run by itself), explains a query or its plan, and explains an error
with a proposed fix. You find it in the editor's right-click menu (**AI: Write SQL…**, **Explain query**,
**Explain plan**, **Explain error**), the command palette and Query ▸ AI Assistant, and the **Explain with
AI…** and **Explain error with AI…** buttons under a plan or an error. It sends the endpoint you choose the
names of your schemas, tables and columns with their types; rows only when you tick **Include sample rows**
for that request.

The assistant is off until **Settings → AI ▸ Enable the AI assistant** is ticked. While it is off, no
request is ever made, not even Detect or Test: its entries say "turn on in Settings → AI" and do nothing.
Import and Add by hand work while it is off: they read only files and what you type.

### The conversation panel

The assistant answers in a panel at the right of the window (**AI: Show or Hide the Assistant**, ⇧⌘J,
Ctrl+Shift+J on Linux; also Query ▸ AI Assistant, the palette and the **AI** entry of the status bar). Its
width is yours: drag its edge, between 320 and 720 points; it is remembered. Each query tab has its own
conversation, kept while the tab is open and never written to disk; switching tabs switches the
conversation, and **New conversation** clears it.

- Type a question or describe a query, then **Enter** (Shift+Enter makes a new line; Escape goes back to
  the editor). Follow-ups ("add the date filter", "no, by customer") go with the earlier messages, so the
  model refines its own answer. A long conversation sends its latest messages only (20 at most, 40,000
  characters): the thread marks where "Earlier messages are no longer sent".
- **The editor's query** (the selection, else the statement at the cursor) goes with a message as a chip;
  click its × to leave it out of that message.
- **AI: Write SQL…**, **Explain query**, **Explain plan**, **Explain error** and the **Explain … with AI**
  buttons open the panel with that request ready: you send it.
- Answers appear as they are written when the server streams them; **Stop** closes the request and drops
  what came. Under each SQL block: **Insert** (in place of the selection, or on its own line at the cursor;
  a statement before it without its `;` gets one, so that each runs on its own), **Replace** (the
  selection, else the statement at the cursor) and **Copy**. Nothing runs until you run it.
- The panel is never wider than the window allows: with a small window or a wide sidebar it narrows, and
  takes your width again when there is room.

### From a right-click

**AI ▸** in the menu of a table, a view or a materialized view of the schema tree, and the **AI** button of a
table's data tab (in its footer) and structure tab (in its bar), ask about that table: **Ask about this
table…** (you type the question), **Explain this table** (what it holds and how it relates to the tables it
references and that reference it), **Write a query on this table…** (as Write SQL, the table named) and
**Generate test data…** (`INSERT` statements for the number of rows you set, 10 by default, 100 at most,
that respect the types, NOT NULL, the keys and the foreign keys). On a column of the tree, the column selected
in a structure tab's Columns, or a result grid's column headers (several when selected), **Explain these
columns**. In a result grid's menu, **Explain this result** (its statement, column names and types, row
count) and **Ask about the selection…**. Each is also an "AI: …" command of the palette and of Query ▸ AI
Assistant, on the active tab's table or result, else on the table selected in the tree.

Each opens the panel with what it asks shown as a chip (its × removes it) and the keyboard in the message
field: nothing goes until you press Enter, and **What is sent…** shows the whole message. A question about a
table goes to a query tab titled for it ("Ask · customers") on the table's connection and schema; the next
one on the same connection goes to the same tab while you have not typed in its editor, and the conversation
goes on with the new table as its subject. A question about a query's result goes to that query tab's
conversation. The table and the tables linked to it by foreign keys are described first, with
their keys and indexes. A result's values never go unless you tick **Include its first 20 rows** or, for a
selection, **Include the selected values**, which says how many cells go; the tick is off at each message.
Generated test data is offered with **Open in a new tab** under its SQL: a query tab on the same connection,
where nothing runs until you run it. On a read-only connection or in production, the entry says that it only
writes text. While the assistant is off, every entry says "turn on in Settings → AI".

### Endpoints

Settings → AI keeps several named endpoints, any OpenAI-compatible server: one is active, and requests go to
it alone. **Use** on a row (or the "endpoint · model" picker at the top of the AI panel) switches, in one
click; each endpoint keeps its own model and its own key. Three ways to add one:

- **Detect on this computer** asks `127.0.0.1` on the usual ports, only when you click: Ollama (11434), LM
  Studio (1234), llama.cpp (8080), vLLM (8000), LiteLLM (4000) and Jan (1337). It lists what answered with its
  models ("Ollama · 4 models"); **Add** saves it. Nothing leaves the computer.
- **Import from omp, pi or the environment** reads `~/.omp/agent/models.yml` (or `models.yaml`),
  `~/.pi/agent/models.json` and the variables `OPENAI_BASE_URL` / `OPENAI_API_KEY`, and lists the
  OpenAI-compatible providers it found (`api: openai-completions`) with their address, models and whether they
  have a key; the others are listed as skipped with the reason. **Import ticked** saves the ones you tick: the
  address, the models with the names the file gives them ("Qwen · gpu1 · low"), and the key where saved
  passwords are kept (never in the settings or the logs). A key written as an environment variable's name is read from
  that variable when you import; if it is not set, or the key comes from a command (`!…`, which Kerno never
  runs), the endpoint is imported without a key and the page says so: type it in **API key of …**. Kerno
  started from the Dock or the Finder sees the variables macOS gives it, not those of your shell.
- **Add by hand**: a name, an address and a key. The address may be written with or without `/v1` and with a
  trailing slash (`llm.example.lan`, `https://llm.example.lan/v1/`); the form says what Kerno will call
  (`https://llm.example.lan/v1/models` and `…/chat/completions`).

Plain `http://` is accepted only for this computer (`localhost`, `127.0.0.1`, `::1`); any other host needs
`https://`, and Kerno names where it is ("Requests will leave this computer and go to llm.example.lan, on your
network…", "…on the internet" for a public host) and sends nothing there until you click **Allow requests
to …** once for that endpoint. Requests never go through a proxy and never follow a redirect. Kerno trusts the
certificates the system trusts (the macOS keychains, the Linux CA bundle), so a company's internal authority
that the computer trusts is trusted here too, and never less verification than that.

**Test** on a row asks `GET <address>/models` once and says how long it took and how many models it lists,
or why not, in plain words first and the server's own message under it:

- the host was not found ("Is this computer on the network that serves it, or on its VPN?");
- the connection was refused on that port, or no answer came in time;
- the server presented a certificate the computer does not trust: the issuer it names is shown as unverified, and Kerno says to get the authority's certificate from the administrator, not from the server, or to send nothing if this was not expected;
- the key was refused (401, 403): check the key saved for it;
- nothing at that address (404): check the address; if only the list of models is missing, type the model.

### The model

Under the endpoints, the active endpoint's model: type its id, or pick it from the list (filtered by what you
type, by name or id). **List models** fills the list from the endpoint; an import fills it from the file.

### What a request holds

- your message: your words, with the instruction of the action that opened it and its subject (the
  statement, the plan on screen, or the statement and the server's error message, which may quote a value:
  the preview shows it before you send), and the editor's query unless you removed its chip;
- the earlier messages of the conversation and the model's answers to them, within the limit above (an
  answer to a message sent with sample rows may quote them);
- the engine, its version and the current database; the names of the schemas; the tables the statement or
  the sentence names, in the order it names them (else the tables of the tab's schema): their names, column
  names and types and foreign keys, 200 tables at most with their columns, then names only;
- for the first 30 of those tables, read when the request opens ("reading the tables' keys and indexes…"
  meanwhile): which columns refuse NULL (`not null`), the primary key, the foreign keys and the indexes,
  one line each under the table's name (100 columns, 12 keys and 12 indexes a table, the rest counted). Never
  a default, a comment, a check or a count of rows;
- rows only when you tick **Include sample rows (first 5 rows of the tables above)** for that message (up to
  10 tables); the tick is off again at every new message.

**What is sent…** in the panel shows the exact bytes before you send them; Settings → AI ▸ **What was sent**
lists every request of the session (time, endpoint, body), in memory only. The key goes as `Authorization:
Bearer …` and nowhere else (previews and the log show `Bearer ***`). The answer is shown as text: nothing in it
runs or opens anything. Models that think aloud (Qwen, DeepSeek, GLM variants) have their reasoning left out,
whether it comes in its own field or between `<think>` and `</think>`: the panel, Copy and Insert get the
answer only. **Insert** and **Replace** put a block's SQL in the editor (selected, one undo step) and you run
it yourself, through the usual confirmations, read-only and production rules. An answer may take up to 5 minutes (a reasoning model on a server of your network thinks
before it answers); **Stop** closes the request at once.

### Ask in the editor, fix an error in one click

**AI: Ask Here…** (⌘⇧H, Ctrl+Shift+H on Linux; also in the editor's right-click menu, the palette and Query ▸
AI Assistant) opens a small field under the selection, else under the statement at the cursor. Type what you
want ("only the orders of this year") and press Enter: the request holds the schema context above, that SQL
as "the SQL to change" and your sentence; never rows. On an empty line nothing of the editor is sent: the
assistant writes from your sentence alone, and its SQL goes on that line.

The answer comes back as a diff: the lines it would remove are tinted in your text, and a card under them
shows the proposal line by line, `−` before a removed line, `+` before an added one. Nothing of your text
changes until **Accept** (⌘↩ in the field, Ctrl+Enter on Linux), which puts the proposal in place as one undo
step and selects it; nothing runs. **Reject** (Esc) leaves the text, the cursor, the selection and the undo
history as they were. While the card is shown, ⌘↩ in the editor itself runs the editor's own text, never the
proposal. Type a further sentence in the same field ("no, by month") and Enter: it goes with the exchange so
far and the diff is replaced. **Open in the panel** carries the exchange on in the tab's conversation. An
answer without SQL is shown as its text, with nothing to accept.

**Fix with AI**, under a failed statement's error and beside the error's mark in the editor (or **AI: Fix
Error** in the palette), sends that statement and what the error view shows (message, code, detail, hint, the
character the server pointed at) at once; the corrected statement comes back as the same diff on that
statement. It never runs it. **Explain error with AI…** is still there, in the panel.

While a request waits, the place it is about is framed and the card says "Asking …" with **Stop** (or ⌘.).
An edit that changes or moves that place, or leaving the tab, closes the request and its answer is never
shown; the card says so. **What is sent…** in the card shows the exact body; every request joins **What was
sent** in Settings → AI.

## Vim mode

Off by default. Turn it on with **Settings → Editor ▸ Vim mode** or the command **Toggle Vim Mode** (palette,
Edit menu). While it is off nothing of it runs: the editor behaves exactly as without it.

On, the editor of every query tab (scripts, and the sources of views and routines opened there) has vim's
Normal, Insert, Visual (`v`) and Visual line (`V`) modes. The status bar shows the mode; in Normal mode the
character under the cursor is shaded as a block (the editor's thin caret stays). What is supported, and
nothing more:

- **Motions**, with a count: `h j k l`, `w b e`, `0 ^ $`, `gg` and `G` (with a count, that line), `f{char}`
  and `t{char}` on the line, `%` (the matching bracket; brackets in strings and comments are text), Enter,
  Backspace and Space.
- **Operators**: `d`, `c` and `y` with a motion, with `iw` or `aw`, or on a Visual selection; `dd`, `cc`, `yy`;
  `x`; `p` and `P`; `u` and `Ctrl+R` (undo, redo); `.` repeats the last change, typed text included.
- **Insert**: `i a I A o O` (`o` and `O` keep the line's indentation), `Esc` back to Normal mode.
- **Search**: `/text` then Enter, `n` and `N` (plain text, case-sensitive, wraps around).
- **Commands**: `:w` saves the file, `:q` closes the tab, `:wq` (or `:x`) saves then closes, `:q!` closes
  without keeping unsaved text. `:` and `/` open a one-line field under the editor; Escape closes it.
- **One register, the system clipboard**: `y`, `d` and `c` write it, `p` reads it, so they work with Cmd+C
  and Cmd+V. Lines yanked by vim paste as lines while the clipboard still holds them; text copied elsewhere
  pastes as characters.

In every mode the arrows, Home/End, Page Up/Down, the mouse and every Cmd shortcut (Ctrl on Linux) keep
working: run (Cmd+Enter), save, the palette, find, zoom, completion. In Insert mode every key but Escape is
the editor's, so Tab and Enter still accept a completion. `:q` asks before closing what would be lost, as
Cmd+W does; `:q!` lets go of unsaved text, but an open transaction or pending changes still ask. On Linux,
Ctrl+R is Refresh Rows outside Normal mode.

Not supported: counts on `i a o`, `F T ; ,`, text objects other than `iw` and `aw`, named registers, marks,
macros, `r ~ J > <`, Visual block (`Ctrl+V`) and other `:` commands. The editor records each edit on its own,
so `ciw` followed by typed text is undone in two steps (the deletion, then the typing).

## Updates

Kerno asks GitHub on its own: at launch, then whenever 6 hours have passed by the clock (a computer that slept
checks within two minutes of waking, so a Kerno left open learns of a new version without a restart), it sends a
`HEAD` request to `https://github.com/EvanPluchart/kerno/releases/latest` through the system's `curl`
(`/usr/bin/curl`; on Windows the `curl.exe` of `System32`, never one found on `PATH`), with
the redirect not followed, a `Kerno/<version>` user agent, no cookie, no identifier and nothing else, and
reads the version in the redirect. It offers only a strictly newer `X.Y.Z` and says nothing when offline. When
a newer version is found (and checks are on), it also reads that release's notes file from GitHub to show what
it brings in the update dialog; nothing about you is sent. Behind a proxy, `curl` uses the `HTTPS_PROXY`
variable when Kerno was started from a shell that sets it; started from the Dock or a desktop launcher it has
no proxy, and a network that allows nothing else simply finds no update (database drivers are built in:
nothing is downloaded to connect). Turn it off in Settings ▸ Updates, or for a run with
`KERNO_NO_UPDATE_CHECK=1`; Help ▸ Check for Updates… asks only when you click it. An update is installed only
after its SHA-256 matches the release's `SHA256SUMS`; the [architecture
notes](ARCHITECTURE.md#the-update-check) give the details.

When a check at launch (or 6 hours later) finds a new version, a window says so once per version and run (a
newer one found later in the same run is offered too): the new version, the one you have, and what Update does
on your copy (an installed `Kerno.app` or archive replaces itself and starts again; on Windows the installer
runs for your account; any other copy opens the release page). **What's new** opens the release page in your
browser. **Update** installs as the status bar item does; **Later** closes it, and the next launch asks again;
**Skip this version** stops the window for that version (a newer one asks again). No key acts in it while you
type: Enter and Space do nothing, Escape is Later, and Tab goes to Later first and to Update last; it waits
while another dialog is open. The status bar item stays in every case, a skipped version included; Settings ▸
Updates shows the skipped version with **Ask again**.

## Settings, environments and what wins

Settings (Cmd+,) opens with the keyboard in its search field: type a word ("dark", "font size", "autocommit",
"confirm", "vim", "pg_dump") and only the settings whose label, description or usual synonyms start with it
stay, from every section, under their section's name; each works where it is found. Cmd+F gives the search the
keyboard again, Escape empties it (and closes Settings when it is empty); a word that matches nothing says so
and offers to clear the search. Environments, Local clients and AI are views of their own: the search lists
them with an **Open** button. The command **Find a Setting…** in the palette opens Settings the same way.

A muted line under a setting says what can override it, in the same shape everywhere ("… wins: …"), worked out
from your environments as they stand:

- **Confirmations ▸ Ask before running a statement … without a WHERE** covers statements run from a query tab
  (a statement, a selection, a script, EXPLAIN ANALYZE, a run on several connections). A drop or a truncate
  from the tree, and the changes applied from a grid or a table form, always show their SQL first. An environment whose rules confirm every statement or ask twice
  before writes asks whatever this says; with the setting off, these statements run without asking in the others
  (with the built-ins: Production still asks, Local and Staging run the statement).
- **Ask before closing a tab …**: an open transaction always asks.
- **Grid ▸ Show the results of a script one under the other**: a result's "Open in its own tab" wins for its
  query tab until the next run.
- **Updates ▸ Check for updates**: `KERNO_NO_UPDATE_CHECK` wins.
- **Local clients**: a connection's own client (its Advanced tab, or "Local client…" in a wizard) wins over the
  default chosen there.
- **Environments**: a connection's own "New query tabs start in" (Advanced tab) wins over the auto-commit rule
  unless it says "From the environment"; the read-only rule only sets a new connection's Read-only switch, and
  the switch wins; "Confirm every statement" and "Ask a second time" win over Settings ▸ Confirmations.

A **read-only connection** refuses a statement that writes, and one that would make its session able to write
(`SET … READ WRITE`, `SET default_transaction_read_only = off`, `BEGIN READ WRITE`, `set_config`, `RESET ALL`,
`DISCARD ALL`, MySQL's `SET autocommit`, SQLite's `PRAGMA query_only = 0`): the session stays read-only on the
server, which is what stops a function that writes. Kerno reads each statement as the server will, whatever the
session's settings (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES`, PostgreSQL's `standard_conforming_strings`), and takes
the most careful reading; on a read-only connection, or one whose environment asks first (Production), the
server also reads each statement before Kerno sends it, and a text it takes as several statements is not sent:
run them one by one. A text the server refuses to read (a syntax error) is not sent either: its error is shown,
the place marked, as when a statement fails. MySQL cannot read some kinds of statement before it runs them
(`USE`, `BEGIN`, `LOCK TABLES`, `CREATE PROCEDURE`): Kerno sends them when it reads them plainly as one
statement, else says "The server cannot read this kind of statement before it runs it": run it on its own,
without a `/*! … */` comment.

After each statement on a read-only connection, Kerno also asks the server whether the session is still
read-only. A function of the database's own can turn that off; Kerno then turns it back on and stops there:
"this statement turned the session's read-only mode off; Kerno turned it back on. Nothing more was run." On
MySQL before 5.6.5 there is no read-only session to keep: only Kerno's own refusal stands.

The connection dialog says under the Environment field what the chosen environment does ("Production: asks
before every statement run from an editor, twice before any write, starts query tabs in manual commit, rolls
back a transaction left idle for 10 min."), and **Edit environments…** opens them.

Every entry of a context menu and every toolbar button is also a command of the palette (Cmd+K), except the
ones that only make sense where they are: one entry per connection, database, schema, folder or foreign key,
the value or column under the pointer, the text field's own Cut, Copy and Paste.

## Where a running script stands

While statements run (Run script, a selection of several, Run statement), the margin left of the line numbers
marks each statement the run has reached, the moment it starts and ends: a play sign in a halo that breathes for
the one the server is working on, a tick for one that went well, a cross for one that failed, a square for one
you cancelled (⌘.), a barred circle for a write refused on a read-only connection. A statement not reached yet
has no mark, so after a failure or a cancel the last mark shows where the run stopped. The status bar says
"running statement 3 of 12 · 4.20 s", the time of the statement now running, and once the run ended what the
marks say ("statement 3 of 12 failed", "12 of 12 statements done"). The marks stay after the run, until
you run again from the editor or change the text (a change during the run ends them too; the status bar keeps
counting). Nothing moves your cursor, your selection or the view while the script runs.

## Rows as you scroll

A query result arrives 1,000 rows at a time (Settings ▸ Grid ▸ "Rows fetched at a time"). Its footer says "1,000
rows fetched, more on the server" while the server holds more. Scrolling to the last rows, with the mouse or
the keyboard (Page Down, the arrows), fetches the next page by itself, once each time the end is reached: the
footer says "fetching more…" meanwhile, and Stop (⌘.) cancels it. "Fetch more" (Ctrl+Alt+N) and "Fetch all"
(Ctrl++) stay in the footer. Settings ▸ Grid ▸ "Fetch the next rows when scrolling reaches the end of a
result" turns the automatic fetch off, for a slow link. It also waits while the find shows matching rows only
and while the rows are sorted in Kerno (a result the server cannot read again in another order), where new rows
would land out of place.

A table or a view opened from the tree is read the same way, ordered and filtered by the server: its next rows
are read and added under the others when the scroll reaches the last ones, and its footer says "Rows 1–3,000 of
12,345" ("of about" when the count is the server's estimate). At the bottom right, "Fetch 1,000 more"
(Ctrl+Alt+N), outlined while the table has more, and "Fetch all" (Ctrl++), which reads load after load with the
count growing until Cancel stops it. What is on screen stays as each load comes: the selection, the scroll, the
record view and the changes waiting to be applied. "Fetch size: 1,000" changes how many rows each load reads in
this tab, from a list or typed ("Other size…", 100 to 10,000); Settings keeps the size of the next table opened.
Refresh reads again as many rows as are loaded and keeps the selection; a new order or filter starts again from
one load. A load that fails keeps everything and says why; "Try again" reads it again. While a row is being
added, the scroll waits; "Fetch more" puts the new rows above the added one. A table without a key, or a view,
is read again from its first row at each load (the server keeps no order between two reads of it), so no row
shows twice and none is missed.

A sort, a filter, a refresh or an Apply goes back to the first row and leaves the columns scrolled where they
were. The WHERE field proposes the table's columns as you type, with their type, then what a condition is made
of (AND, OR, IN, IS NULL, LIKE, ILIKE on PostgreSQL, BETWEEN…): Tab or Enter takes one, quoted when the name
needs it, Escape closes the list; with the list closed, Enter applies the filter. Ctrl+Space (or ⌘I) opens the
list when it is closed. The field "Filter the result on the server" above a query's result does the same with
the result's columns, the names the statement gave them included. The order, widths, hidden and
pinned columns and the sort of a table are kept for the next time it is opened, after a restart too.

## Foreign keys in the grids

A column that belongs to a foreign key has a small link mark after its name in the header; its tooltip says
where it leads ("→ shop.customers (id)"; for a key of several columns, "(a, b) → shop.pairs (x, y)"). The cell
under the pointer, and the selected cell, show an arrow at their right edge when they hold a value: a click on it
opens the referenced table in a tab of its own, filtered on that value, exactly as the cell's menu entry "Open
shop.customers where id = 42" does. ⌘-click on the value (Ctrl-click on Linux) and ⌘↓ (Ctrl+Down on Linux) on
the selected cell do the same. NULL has no arrow. A value you changed and have not
applied is the one followed. A double click on the value still edits it. The record view (Tab) has the same
arrow beside the field of a foreign key.

A query's result has the marks and the arrows on every column that shows a table's column, whatever the
statement: a join, a few columns, an alias, a result that cannot be edited, a read-only connection (following
only reads), on every engine. A key of several columns is followed only when all its columns are in the result;
otherwise its columns keep the mark, whose tooltip names the column missing, and have no arrow. A column in two
keys names both in its tooltip, and its arrow opens a small menu of the two (⌘-click and ⌘↓ open the first). A
binary key (`bytea`, `BINARY(16)`) is followed with the engine's binary literal, shortened in the tooltip. An
expression has no mark; neither has a view's column on PostgreSQL, MySQL and MariaDB (a view has no foreign
key), while SQLite names the table a view reads.

## The value panel

⌃⌥V or F7 (or "Value" in the footer of a result or a table, or "Toggle Value Panel" in the palette and the Data menu)
shows the selected cell whole at the right of the grid, in every query tab and table tab, and follows the
selection: JSON indented and highlighted, long text wrapped, binary as a hex dump, NULL told from an empty
string, the column's name and type above. Drag its left edge to change its width; Kerno keeps it, and whether
the panel is shown, for the next start. Where the cell takes a value, edit it there: Set or Cmd+Enter makes the
text a pending change (reviewed and applied with the grid's other changes), Escape drops it and gives the
keyboard back to the grid; JSON that does not parse is refused with where it breaks. Text you have not set
keeps the panel on its cell while you move around the grid. With the panel shown, a double click or Shift+Enter
on a cell puts the keyboard in the panel; with it hidden, Shift+Enter opens the value in a dialog as before, as
does "View value" in a cell's menu.

The panel and the dialogs draw a value with the theme's colours: JSON in the SQL editor's colours (strings,
numbers, `true` and `false`; the keys in the theme's accent, olive in the light theme and lime in the dark
one, so that a key never reads as a string; a `null` muted and slanted, as the grid shows NULL), a hex dump with
its offsets and
its text column muted and the bytes that have no character dimmer still. You can select part of the text and
copy it (⌘C); Copy copies the whole value. A text longer than 64 kB is not wrapped, so that it opens at once: the
line under it says so, and you scroll sideways. XML, HTML and other formats are shown as plain text.

Under a value that holds a time with a time zone (a `timestamptz` cell, a text such as `2026-06-08T16:17:04Z`,
the times inside a JSON document, or a number that reads as a Unix time), the panel and the dialogs offer "Times
in my time zone", with your computer's zone in brackets. Turn it on to see each time as it is where you are, with
the offset of that date (summer and winter differ): one line under a value, a list under a document. The value
itself, and what Copy copies, do not change; Kerno remembers the switch, and "Toggle Times in My Time Zone" in the
palette turns it on or off. A date and time without a zone (PostgreSQL's `timestamp`, MySQL's `DATETIME` and
`TIMESTAMP`, which MySQL prints without its zone) gets no switch: Kerno cannot know which zone it was in.

When the selected cell holds a foreign key (an order's `customer_id`, say), the panel shows under the value the
row it points to, headed "customers, by customer_id": the columns a person reads first (a name, an email, a
title, a code…), "Show all N columns" for the rest. "Choose columns…" picks the ones shown for that table, for
every key that points to it, and Kerno remembers them; "Kerno's choice" goes back to the default. "Open the
row" opens it in a tab of its own, as the cell's menu does. The row is read once the selection rests on the
cell for a moment, on a session of the panel's own, so it shows committed rows: a key your own open
transaction added says "No row with this key". A key you edited and not applied shows the row of the new
value, and says so. Nothing is shown for NULL; a key that points nowhere says "No row with this key"; a read
the server does not answer in 10 s is stopped, with Try again. Results of a query show this too when they are
one table's and can be edited.

## Split views

To see two tabs side by side, drag a tab by its title onto the left, right, top or bottom edge of the tab area:
the half it will take is shown while you drag ("Split to the right"), and dropping it there makes a new group of
tabs. Dropped in the middle of another group, or on its row of tabs, the tab moves into that group (on a row of
tabs, before the tab under the pointer; dragged within its own row, it changes place). Without the mouse: "Split
right" and "Split down" in a tab's menu, the palette and the Window menu (⌘⌥⇧L and ⌘⌥⇧I), "Move to the other
group" (⌘⌥⇧M; with one group it splits). Drag the line between two groups to share the space differently.

Each group has its own row of tabs and shows its own tab. The group you clicked last, or are typing in, is the
focused one: its tab is underlined in the accent colour, the others' in grey. ⌘T opens a tab there, and ⌘W,
⌘Enter, ⌘., Commit, Roll back, the main toolbar, the status bar and the window's environment colour act on its
tab; ⌘⌥⇧N and ⌘⌥⇧P go to the next and the previous group. Close others, to the left, to the right and all close
tabs of the group only; "All open tabs" (the arrow at the end of each row) lists the tabs of every group. A group
whose last tab closes goes, and its neighbour takes its space. Kerno shows four groups at most (a 2 × 2 grid):
past that, Split says so and a dragged tab can only join a group. The groups, their sizes and which tab is where
come back at the next start.

## A connection's SQL scripts

Right-click a connection ▸ **SQL scripts** lists what you work with on it: the queries you saved from a tab of that
connection ("Save Query…"), grouped by their folders, the last ten saved, then the last ten `.sql` files you opened
or saved in a tab of that connection, or whose tab you pointed at it, the latest first. Two files with the same
name show their folder. A click opens it in a SQL editor on that connection, connecting it first when it is closed
(with its password prompt, if any); a script already open is shown instead of being opened twice, and a file that
has gone since is said and leaves the list. "Open SQL file…" opens another file on that connection, "Saved
queries…" the saved queries view on that connection's (those you saved for any connection are there too), and with
more than ten saved queries "All scripts…" lists them all to type a name. From the keyboard: select the connection
in the sidebar, then "SQL Scripts of Selected Connection…" or "Open SQL File on Selected Connection…" in the
command palette (⌘K).

A file used with two connections is in both lists. A copy of a connection starts with none; deleting a
connection deletes its saved queries and forgets its files (the files themselves stay on disk). Exported
connections never carry the paths of these files.

## Backup and restore

Kerno backs up and restores with the engine's own tools, run on this computer: `pg_dump`, `pg_restore` and
`psql` for PostgreSQL, `mysqldump` and `mysql` for MySQL and MariaDB. The client used is the newest one found
that is not older than the server (Settings ▸ Local clients lists them; a connection can name its own). On
Windows they are looked for in the installers' folders of Program Files (`PostgreSQL\<n>\bin`,
`MySQL\<product>\bin`, `MariaDB <X.Y>\bin`) and on `PATH`.

**Back up…** on a database (the tree, Tools ▸, the main toolbar, the palette) opens one screen: what is backed
up (the whole database, with its schemas and tables counted), the file it writes, the format and the client.
The file is proposed in the folder of the last backup (else your home folder) as `<database>-<date and
time>`; **Choose…** opens the save panel. PostgreSQL offers two formats: the **compressed archive** (pg_dump's
custom format, the default, which pg_restore restores whole or only some of its tables) or a **plain SQL
script**. MySQL and MariaDB write a SQL script, read in one consistent snapshot, with the procedures, functions
and triggers. **Show command** shows the exact command (the password never: it goes to the tool through its
environment). **Back up** (or Enter) runs it; the progress shows the tool's output, the time, Cancel, and Show
in Finder at the end.

Beside PostgreSQL's compressed archive, **Faster: back up on N connections at once** (N is your computer's cores,
8 at most; off by default) has pg_dump read several tables at the same time (`--format=directory --jobs=N`). The
backup is then a folder, one file per table, chosen and shown like a file: **Restore…** takes that folder (pick
it in the open panel or type its path) and can restore it on several connections too. It helps a database of
many tables; one large table is still read by one connection. A failed or cancelled backup removes the folder
it made, never a folder that was already there: a folder of that name stops the backup before it starts.

MySQL and MariaDB get the same **Faster: back up on N connections at once** beside their SQL script: Kerno runs
N `mysqldump` at once, one per table, into a folder of SQL files, and cuts a large table whose key is one
whole-number column into parts read side by side, where every part can be read at the same moment: a large
InnoDB table (MySQL 5.5.3 and later, every MariaDB), and with **Block writes** (below) a large table of any engine
on any version, MySQL 5.1 included. Any other table is read by one connection, and so is every table with
"No locks". The procedures, functions, triggers, events and views come last, in their own files, and a small
`kerno-backup.json` names every file: **Restore…** takes that folder as one backup, and its **Faster: restore
on N connections at once** first creates every table of the backup, one after the other on one connection
(two tables linked by a foreign key cannot be dropped and created side by side), then loads several tables'
rows at a time (the parts of a large InnoDB table side by side). A failed or cancelled restore stops the others
and says which table, the server's error, and, as the database holds them then, which tables are loaded,
partly loaded, empty or missing; running it again starts each table over. Kerno reads what the mysql client
prints during such a restore, so the extra arguments that change it (`--table`, `--xml`, `--html`,
`--vertical`, `--silent`, `--verbose` and their letters) are refused there, under the field.

With "Faster", **Block writes during the backup, so that every table is read at the same moment** (off by
default) says how the backup is consistent. Off, each table is read at one moment, all its parts included (the
parts of a large InnoDB table start together while Kerno holds that table's read lock for a moment; a table whose
lock does not come within 10 s is read whole; before MySQL 5.5.3 that lock does not hold back a transaction that
already wrote, so no table is cut there), but two tables are not read at the same instant. On, Kerno holds
`FLUSH TABLES WITH READ LOCK` on the server from before it lists the tables until the last is read: every write
on that server waits until the backup ends, so Kerno shows the statement and asks first (twice on production),
naming any query that has been running for 5 s or more, since the lock waits for it. A lock that does not come
within 10 s stops the backup before it starts; one lost during the run (the server closed Kerno's session)
fails it. It needs the RELOAD privilege; an account without it is told so and cannot tick it. Without the PROCESS
privilege Kerno sees only its own account's queries, and the confirmation says so. The extra arguments may not
set what the folder backup sets for each file (`--where`, `--tab`, `--no-data`, `--ignore-table` and the like),
nor ask for a replication position (`--source-data`, `--master-data`, `--dump-replica`…: use the plain backup to
seed a replica) or `--flush-logs`; each refusal names the argument and what the folder sets instead.
`--set-gtid-purged=OFF` and `--skip-add-locks` are kept; `--skip-lock-tables` is dropped (the folder sets each
file's lock) and `--skip-triggers` turns Triggers off. Neither
backup takes `--log-error` or `--skip-verbose`: Kerno reads what mysqldump says.

A folder restored into a database that already holds some of the backup's tables is said before the run, and in
the confirmation, as the backup was made: how many of the backup's tables are there, and that they are dropped
and replaced with the backup's (empty, for a backup of the definitions only), the database's other tables stay,
and a restore that stops leaves a table it has not finished empty or missing until it runs again; without DROP
TABLE statements the restore stops at the first of them; a backup of the rows only adds its rows to the tables
there (a table that already holds some stops on a duplicate key, or ends with rows twice when it has no key).
The wizard reads the database's tables again after each run, so a second restore from the same wizard says
what the first one left. For a plain SQL dump, the wizard says that a dump with DROP TABLE statements replaces
its tables in a database that is not empty, without naming them (that would mean reading the whole file first).

A backup restored into another database than the one it was taken from can hold statements written for that
first database: a trigger created as `CREATE TRIGGER shop.audit_bi …` from a tab on another database keeps its
database's name on MariaDB, and a routine, an event, a trigger or a view may name `shop.orders` in its body.
Before Start, the restore says how many of each kind name it and what they would do: restored into
“shop_copy” as they are, the first kind would be created in “shop”, not in “shop_copy”, and Kerno leaves those
statements out unless you tick **Load them as written (they act on “shop”)**; the tables, their rows and
everything else are loaded, and the end of the run names what was left out and how to get it (edit
`routines.sql` and run it in “shop_copy”, or restore into a database named “shop”). A statement that only names
“shop” in its body is loaded either way and said once before the run and at its end: it acts on “shop” each
time it runs; an enabled event whose body names “shop” is left out too, as it would run against “shop” on
its schedule with no one running it. The statements mysqldump writes itself to change “shop”'s character set
around a routine are left out as well, and the routine is created with “shop_copy”'s own. On a server that
compares names without case, “SHOP” and “shop” are the same database and nothing is left out. The
confirmation says the same, the choice included. Kerno reads `routines.sql` and `views.sql` for
this, strings and comments left aside, names in double quotes read as names where the file's `sql_mode` makes
them so; a statement it cannot leave out alone (one that shares its lines with another, a view, a line that
selects a database with `use`) leaves its whole file out, and says so. A plain SQL dump is read only for its first lines:
the restore says which database it was taken from, or the database it selects itself (`USE`), when that is
not the one chosen. A routines or views file that fails once every table is in says that the tables and their
rows are in place, and what a rerun would do, rather than "run it again"; the backup's views a database
already held are said to be left as they were when the restore stopped before them.

MySQL and MariaDB tools talk `utf8mb4` with a server that has it (5.5.3 on): a MySQL 5.7 client no longer
writes a 4-byte character (an emoji) as `?`, in the plain backup as in the folder. Such a backup starts with
`SET NAMES utf8mb4`, which a server before 5.5.3 refuses (ERROR 1115): restoring it into MySQL 5.1, the wizard
says so before it runs.

An old server needs an old client. MySQL's `mysqldump` 8.4 and later, and MariaDB's `mariadb-dump` 11.8, read
no column of a MySQL 5.1 table (the backup would hold no table), and `mariadb-dump` cannot read MySQL 5.5 and
5.6 either: for those pairs the backup says so before it runs, names a MySQL 5.7 client found on the computer
(5.7.11 or later), and does not start until you choose one with **Local client…**.

**Restore…** opens the same kind of screen: the file (Choose… or a typed path; its format is read from the file
and says which tool restores it), the database it goes into, what a restore does to it, the client.
**Restore…** shows the command and asks first, twice on a production connection; a read-only connection has
no restore. Enter never starts a restore. A SQL file that holds client commands (`\!`, `\connect`, `system`…)
is refused; it can be allowed in the advanced settings, for a file you trust. A file that stops its client
before its end (psql's `\q`; mysql's and mariadb's `\q`, or `quit` / `exit` on a line of its own) cannot be
restored or run, allowed or not: the wizard says "Cannot start: line 2: \q stops psql there; the 2 lines after
it would not be run." with the way out (remove it, or run the two parts as two scripts). The same command as
the very last thing of the file, with only blank lines and comments after it, is fine. Kerno reads the file as
the client does: `\q` or `quit` inside a string, a comment, a function body or COPY data is not a command.
Where it cannot tell (inside `\if`, in a file the script includes, after the script changes how strings are
read), a client that stops reading the file on its own and ends without an error still fails the restore or
the script in plain words ("psql stopped reading before the end of … the rest of the script was not run"),
when more than a few dozen kilobytes were left.

A backup made on another server gives its objects to that server's roles. Restored into a server without them
(a production backup into your own PostgreSQL), pg_restore stops at the first one; Kerno then says which role
the backup names and that this server has none, above the tool's output. **Restore without owners and
privileges…** runs the same restore again with pg_restore's `--no-owner --no-privileges`: everything restored
belongs to the user you connect as, without the backup's grants. It asks first, as any restore. You can tick
**Leave out the backup's owners and privileges** before the first run too (PostgreSQL archives only; it is off
by default, which keeps the owners). A plain SQL script sets its owners in its own text, so psql cannot leave
them out: create the role on the server, or back up again as a compressed archive.

Before a PostgreSQL archive is restored, Kerno reads its list and asks the server what it lacks. An extension
the backup needs and the server does not offer (its files are installed on the machine PostgreSQL runs on, not
by a restore) is said above the settings, with **Leave it out of the restore** ticked: the restore then runs
with pg_restore's `--use-list`, and the command says which entries it leaves out. Roles that own the backup's
objects and that the server lacks tick **Leave out the backup's owners and privileges**, with the reason. When
the server has everything, nothing is shown. The choice is kept with a saved task ("leave out what this server
lacks", a checkbox of the wizard too): a task that has it leaves out, at each run, what that run's server lacks;
a task without it restores as the backup is. A failed `CREATE EXTENSION` is said after the run too, as it
happened: pg_restore outside one transaction goes on past it unless told to stop at the first error
(`--exit-on-error` among the extra arguments), and Kerno says which one it did. An archive restored in one
transaction gets one button that restores again without what the server lacks.

**Advanced settings…** opens the full wizard on what the screen holds (the file, the format, the client): the
objects to back up (schemas and tables), every option of the tool, the file name pattern with its variables,
extra arguments, another user, **Save as task…** (the simple screen has it too, "Faster" included). **Simple
view** goes back; when an option the simple screen
does not show was changed, it says which and asks before putting them back to their defaults. Tools ▸ Back up…
on a schema or a table, a new task and a saved task open in the wizard; the global backup (`pg_dumpall`) and
Execute script are wizards only.

## Tasks as a file

A saved task (Tools ▸ Tasks) is a wizard's settings with a name: a backup, a restore, a global backup or a
script, on one connection. **Export connections** writes them to a JSON file, **Import connections** reads one
back, and so do `kerno tasks export` and `kerno tasks import` (below): a project can keep its tasks in a file
and install them without the window. The file never holds a password (an "another user" keeps its user only;
its password is asked at each run).

The file is an object with `"kerno_connections": 2`, the `"connections"` the tasks run on (optional: a task
can name a connection saved here already) and the `"tasks"`. A connection is its settings as the connection
dialog keeps them (`name`, `engine`, `host`, `port`, `user`, `database`, and the rest at their defaults when
left out) with an `id` (a UUID) that the tasks name. A task is:

- `name`: unique; an import replaces the task of the same name.
- `connection_id`: the id of its connection, in the file or saved here.
- `engine`: that connection's engine, `postgres`, `mysql`, `mariadb`, `sqlserver` or `oracle`. A task whose
  engine is not its connection's is refused. SQLite and Redis have no client tools in Kerno yet: a task on one of
  them is refused.
- `settings`: `{"kind": …, "settings": {…}}`, the kind one of `backup`, `restore`, `global_backup`,
  `execute_script`, on SQL Server `execute_script`, `server_backup`, `server_restore`, and on Oracle
  `execute_script`, `data_pump_export`, `data_pump_import`.

A field left out takes the value Kerno's own dialogs give it **on the task's engine**. Up to Kerno 2026.11.6 it took
one value for every engine, and a PostgreSQL script task that left `no_beep` out got MySQL's beep and could not
start: the files below write those fields out, so they read the same on today's Kerno and on older ones. An
import refuses, naming the task and the field: a field Kerno does not know; an option of the other engine's tools
set to a value that would change what runs ("remove "disable_foreign_keys": it is a MySQL and MariaDB option,
and this task runs on PostgreSQL"); a backup's `engine` block of the other engine; a backup or restore format the
engine does not have; extra arguments the tool refuses (a password among them). MySQL's `no_beep` and
`log_level` on PostgreSQL change nothing psql does: they are let through and ignored.

**PostgreSQL**: a backup, the same "Faster" (a directory archive written on 4 connections), a restore in one
transaction, the restore of yesterday's production archive into a local database "Faster", replacing what the
archive holds and leaving out what the local server lacks, a global backup, a script:

<!-- tests/fixtures/tasks/postgres.json -->
```json
{
  "kerno_connections": 2,
  "connections": [
    {
      "id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "name": "Local PostgreSQL",
      "engine": "postgres",
      "host": "localhost",
      "port": 5432,
      "user": "app",
      "database": "app"
    }
  ],
  "tasks": [
    {
      "name": "Back up app",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "engine": "postgres",
      "settings": {
        "kind": "backup",
        "settings": {
          "database": "app",
          "format": "custom",
          "output_folder": "/var/backups/app",
          "file_pattern": "${database}-${timestamp}",
          "engine": { "engine": "postgres" }
        }
      }
    },
    {
      "name": "Back up app, faster",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "engine": "postgres",
      "settings": {
        "kind": "backup",
        "settings": {
          "database": "app",
          "format": "directory",
          "output_folder": "/var/backups/app",
          "file_pattern": "${database}-${timestamp}",
          "engine": { "engine": "postgres", "jobs": 4 }
        }
      }
    },
    {
      "name": "Restore app, all or nothing",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "engine": "postgres",
      "settings": {
        "kind": "restore",
        "settings": {
          "database": "app",
          "input": "/var/backups/app/app.dump",
          "format": "custom",
          "single_transaction": true
        }
      }
    },
    {
      "name": "Restore yesterday's production backup",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "engine": "postgres",
      "settings": {
        "kind": "restore",
        "settings": {
          "database": "app",
          "input": "/var/backups/app/production.dump",
          "format": "custom",
          "clean": true,
          "if_exists": true,
          "no_owner": true,
          "no_privileges": true,
          "jobs": 4,
          "single_transaction": false,
          "leave_out_missing": true
        }
      }
    },
    {
      "name": "Back up the whole server",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "engine": "postgres",
      "settings": {
        "kind": "global_backup",
        "settings": {
          "output_folder": "/var/backups/app",
          "file_pattern": "${host}-${timestamp}"
        }
      }
    },
    {
      "name": "Seed app",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40001",
      "engine": "postgres",
      "settings": {
        "kind": "execute_script",
        "settings": {
          "database": "app",
          "input": "/srv/app/seed.sql",
          "no_beep": false
        }
      }
    }
  ]
}
```

**MySQL and MariaDB**: a backup, the same "Faster" (Kerno's folder of one file per table, 4 mysqldump at once),
the restore of a dump, the "Faster" restore of a folder, a script with foreign-key checks off. For MariaDB, write
`"engine": "mariadb"` on the connection and on each task; a backup's `engine` block stays `"engine": "mysql"`
(it holds mysqldump's options, MariaDB's dump tool's too).

<!-- tests/fixtures/tasks/mysql.json -->
```json
{
  "kerno_connections": 2,
  "connections": [
    {
      "id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40002",
      "name": "Local MySQL",
      "engine": "mysql",
      "host": "localhost",
      "port": 3306,
      "user": "app",
      "database": "shop"
    }
  ],
  "tasks": [
    {
      "name": "Back up shop",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40002",
      "engine": "mysql",
      "settings": {
        "kind": "backup",
        "settings": {
          "database": "shop",
          "format": "sql",
          "output_folder": "/var/backups/shop",
          "file_pattern": "${database}-${timestamp}",
          "engine": { "engine": "mysql" }
        }
      }
    },
    {
      "name": "Back up shop, faster",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40002",
      "engine": "mysql",
      "settings": {
        "kind": "backup",
        "settings": {
          "database": "shop",
          "format": "directory",
          "output_folder": "/var/backups/shop",
          "file_pattern": "${database}-${timestamp}",
          "engine": { "engine": "mysql", "jobs": 4 }
        }
      }
    },
    {
      "name": "Restore shop",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40002",
      "engine": "mysql",
      "settings": {
        "kind": "restore",
        "settings": {
          "database": "shop",
          "input": "/var/backups/shop/shop.sql",
          "format": "sql"
        }
      }
    },
    {
      "name": "Restore shop, faster",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40002",
      "engine": "mysql",
      "settings": {
        "kind": "restore",
        "settings": {
          "database": "shop",
          "input": "/var/backups/shop/shop-folder",
          "format": "directory",
          "jobs": 4
        }
      }
    },
    {
      "name": "Seed shop",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40002",
      "engine": "mysql",
      "settings": {
        "kind": "execute_script",
        "settings": {
          "database": "shop",
          "input": "/srv/shop/seed.sql",
          "disable_foreign_keys": true
        }
      }
    }
  ]
}
```

**SQL Server**: the server's own backup of `shop` into a file on the server's disk (copy only, checksum), its
restore into a new database `shop_copy` (the newest full backup the file holds, its files moved under the new
name), and a script run by `sqlcmd` in UTF-8.

<!-- tests/fixtures/tasks/mssql.json -->
```json
{
  "kerno_connections": 2,
  "connections": [
    {
      "id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40003",
      "name": "Local SQL Server",
      "engine": "sqlserver",
      "host": "localhost",
      "port": 1433,
      "user": "app",
      "database": "shop"
    }
  ],
  "tasks": [
    {
      "name": "Back up shop on the server",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40003",
      "engine": "sqlserver",
      "settings": {
        "kind": "server_backup",
        "settings": {
          "database": "shop",
          "path": "/var/opt/mssql/backup/shop.bak",
          "copy_only": true,
          "compression": false,
          "checksum": true,
          "replace_sets": false
        }
      }
    },
    {
      "name": "Restore shop on the server",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40003",
      "engine": "sqlserver",
      "settings": {
        "kind": "server_restore",
        "settings": {
          "database": "shop_copy",
          "path": "/var/opt/mssql/backup/shop.bak",
          "replace": false
        }
      }
    },
    {
      "name": "Seed shop",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40003",
      "engine": "sqlserver",
      "settings": {
        "kind": "execute_script",
        "settings": {
          "database": "shop",
          "input": "/srv/shop/seed.sql",
          "code_page": 65001,
          "no_beep": false
        }
      }
    }
  ]
}
```

**Oracle**: a Data Pump export of the schema `SHOP`, written by the server into its directory object
`DATA_PUMP_DIR` (a file there of that name replaced), its import into the schema `SHOP_COPY` (which must exist;
a table there already is left as it is), and a script run by `sqlplus` in UTF-8, substitution off.

<!-- tests/fixtures/tasks/oracle.json -->
```json
{
  "kerno_connections": 2,
  "connections": [
    {
      "id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40004",
      "name": "Local Oracle",
      "engine": "oracle",
      "host": "localhost",
      "port": 1521,
      "user": "app",
      "database": "FREEPDB1"
    }
  ],
  "tasks": [
    {
      "name": "Export SHOP on the server",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40004",
      "engine": "oracle",
      "settings": {
        "kind": "data_pump_export",
        "settings": {
          "schema": "SHOP",
          "directory": "DATA_PUMP_DIR",
          "file": "shop.dmp",
          "content": "all",
          "compression": "metadata_only",
          "version": "COMPATIBLE",
          "reuse_file": true
        }
      }
    },
    {
      "name": "Import SHOP into SHOP_COPY",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40004",
      "engine": "oracle",
      "settings": {
        "kind": "data_pump_import",
        "settings": {
          "schema": "SHOP",
          "target_schema": "SHOP_COPY",
          "directory": "DATA_PUMP_DIR",
          "file": "shop.dmp",
          "content": "all",
          "table_exists": "skip"
        }
      }
    },
    {
      "name": "Seed SHOP",
      "connection_id": "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40004",
      "engine": "oracle",
      "settings": {
        "kind": "execute_script",
        "settings": {
          "database": "FREEPDB1",
          "input": "/srv/shop/seed.sql",
          "charset": "AL32UTF8",
          "substitution": false,
          "go_on_error": false,
          "no_beep": false
        }
      }
    }
  ]
}
```

The fields of each kind, their value when left out, and the engine they belong to ("both" for every engine):

| Kind | Field | Left out | Engine |
| --- | --- | --- | --- |
| all | `database` (not for `global_backup`) | required | both |
| all | `extra_args` | none | both; the tool's refused options are refused |
| all | `auth_user` | the connection's user | both; its password is asked at each run |
| `backup` | `format` | `custom` on PostgreSQL, `sql` on MySQL and MariaDB | `sql` and `directory` both; `custom`, `tar` PostgreSQL |
| `backup` | `content` | `all` (`schema_only`, `data_only`) | both |
| `backup` | `schemas`, `tables` | the whole database | `schemas` PostgreSQL; `tables` both (`{"schema", "name"}`) |
| `backup` | `output_folder`, `file_pattern` | none (required to run), `${database}-${timestamp}` | both |
| `backup` | `engine` | the engine's dump tool at its defaults | `{"engine": "postgres", …}` or `{"engine": "mysql", …}` |
| `backup` `engine` | `compression`, `encoding`, `inserts`, `no_privileges`, `no_owner`, `clean`, `if_exists`, `create`, `jobs` | pg_dump's defaults; `jobs` needs `directory` | PostgreSQL |
| `backup` `engine` | `method` (`single_transaction`, `lock_all_tables`, `no_locks`), `routines`, `events`, `triggers`, `extended_inserts`, `add_drop_table`, `disable_keys`, `hex_blob`, `comments`, `jobs` | `single_transaction`, routines, triggers, extended inserts, DROP TABLE, keys, hex blobs and comments on, events off; `jobs` needs `directory` | MySQL and MariaDB |
| `restore` | `input` | required | both (a folder for `directory`) |
| `restore` | `format` | read from the file at each run | both |
| `restore` | `jobs` | one connection ("Faster" is 4) | PostgreSQL archives; MySQL and MariaDB folders |
| `restore` | `single_transaction` | on for PostgreSQL, off with `jobs` or `create` | PostgreSQL |
| `restore` | `clean`, `if_exists`, `create`, `no_owner`, `no_privileges` | off | PostgreSQL archives |
| `restore` | `leave_out_missing` | off | PostgreSQL archives |
| `restore` | `disable_foreign_keys` | off | MySQL and MariaDB |
| `global_backup` | `output_folder`, `file_pattern`, `encoding`, `schema_only`, `globals_only`, `roles_only`, `tablespaces_only`, `no_privileges`, `no_owner`, `role_passwords`, `exclude_databases` | `${host}-${timestamp}`, the rest off | PostgreSQL |
| `execute_script` | `input` | required | both |
| `execute_script` | `no_beep` | on for MySQL and MariaDB, off for PostgreSQL | MySQL and MariaDB (ignored on PostgreSQL) |
| `execute_script` | `log_level` | `normal` (`verbose`) | MySQL and MariaDB (ignored on PostgreSQL) |
| `execute_script` | `disable_foreign_keys` | off | MySQL and MariaDB |
| `execute_script` | `code_page` | UTF-8 (65001) | SQL Server |
| `server_backup` | `database`, `path` (on the server's disk, whole) | required | SQL Server |
| `server_backup` | `copy_only`, `checksum` | on | SQL Server |
| `server_backup` | `compression`, `replace_sets` | off | SQL Server |
| `server_restore` | `database` (restored into), `path` | required | SQL Server |
| `server_restore` | `set` | the newest full backup the file holds | SQL Server |
| `server_restore` | `replace`, `checksum` | off (without `replace`, a database that exists is refused) | SQL Server |
| `execute_script` | `charset` | `AL32UTF8` (a one-byte set: `WE8MSWIN1252`, `WE8ISO8859P1`…) | Oracle |
| `execute_script` | `substitution`, `go_on_error` | off | Oracle |
| `data_pump_export`, `data_pump_import` | `schema`, `directory`, `file` | required (a directory object of the server; the log is the file's name, `.log`) | Oracle |
| `data_pump_export`, `data_pump_import` | `tables` | the whole schema | Oracle |
| `data_pump_export`, `data_pump_import` | `content` | `all` (`metadata_only`, `data_only`) | Oracle |
| `data_pump_export` | `compression` | `metadata_only` (`none`, `data_only`, `all`) | Oracle |
| `data_pump_export` | `version` | `COMPATIBLE` (`LATEST`, `21`, `19`, `18`, `12.2`) | Oracle |
| `data_pump_export` | `reuse_file` | off (a file of that name there is refused) | Oracle |
| `data_pump_import` | `target_schema` | the file's schema | Oracle |
| `data_pump_import` | `table_exists` | `skip` (`append`, `truncate`, `replace`) | Oracle |
| `data_pump_import` | `skip_triggers` | off | Oracle |

`leave_out_missing` (PostgreSQL archives): before the run, Kerno reads the archive's list and asks the server
what it lacks; the extensions it does not offer are left out with their comments, and when the backup gives its
objects to roles the server does not have, its owners and privileges are left out too. The run says what it left
out; what in the backup uses a left-out extension may then fail, and is listed at the end.

**From the command line**, with the file above saved as `kerno-tasks.json`:

```sh
kerno tasks import kerno-tasks.json      # says what it added, replaced or refused, and why
kerno tasks                              # name, kind, connection, database, last run and status
kerno task run "Back up app"             # a backup reads: no flag needed
kerno task run "Restore yesterday's production backup" --write --dry-run   # the command, and what it changes
kerno task run "Restore yesterday's production backup" --write
kerno tasks export --connection "Local PostgreSQL" --with-connections > kerno-tasks.json
```

`kerno task run` streams the tool's output and ends with its exit status (a SQL Server backup or restore on the
server: its statement, then its percent done). A backup runs on any connection,
production included, and never replaces a file unless `--overwrite` is given (a folder never: change the name).
A SQL Server backup on the server that is not copy only (it resets the server's differential base) or replaces
the backups its file holds (`replace_sets`) is a write, and is refused on a read-only connection even copy only.
On production a copy-only backup added to its file needs `--write` too, and is then the one write that runs
there from the command line: it changes no database and no backup chain, only adds to a file on the server's
disk, which grows with each run (said before it runs).
A restore (SQL Server's on the server too), such a backup, a script, or a MySQL folder backup that blocks writes
("lock all tables") needs `--write`, and is
refused on a read-only connection and wherever the connection's environment asks before statements run
(production does): run those in Kerno, which shows them and asks. No flag lifts that. Before a write runs,
standard error says the database it changes and the file it reads. `--leave-out-missing` sets
`leave_out_missing` for one run. A password is never printed or stored: it comes from where the connection
takes it (Kerno's secret store, a password command, `~/.pgpass`), or from standard input with
`--password-stdin`. A connection imported from the command line has no password saved (a file holds none) and a
password command it brings runs only once confirmed in Kerno; a connection saved here with other settings is
not replaced from the command line (import the file in Kerno, which asks about its password). The file's
environments and folder colours are imported in Kerno only. `kerno mcp` runs no task.

A project's install script can hold the file and these two lines:

```sh
kerno tasks import kerno-tasks.json
kerno task run "Restore yesterday's production backup" --write
```

## PostgreSQL extensions

Under each database of a PostgreSQL connection, the "Extensions" folder lists the extensions installed in it,
with their version and, once opened, their number. Everything else is in the database's extensions manager: a
double click or Enter on the folder, "Manage extensions…" in its menu, "Show in the extensions manager" on an
installed extension, Tools ▸ Extensions… on the database, or "Manage Extensions…" in the palette (for the
database selected in the tree, else the active tab's).

The manager lists every extension the server has files for: its name, what it is for (the description its own
files give), its version, and whether it is installed, has an update, or is available. Search over names and
descriptions; filter All, Installed, Available or To update, each with its count. Select one to see the schema
it is in or would go to, whether it can be moved later, the versions the server has, what it requires (and
whether that is installed), and who may install it: a trusted extension any user who may create objects in the
database, the others a superuser (servers before PostgreSQL 13 have no trusted extensions). An extension the
server does not list is not on the server's machine yet: install its package there first (for example from
your distribution's PostgreSQL packages), then it shows up.

Install… takes the schema and the version picked above it (the server's defaults otherwise); what it requires
and is not installed is named in the confirmation and installed with it (`CASCADE`). Update goes to the default
version, "Update to…" to another one the server has a path to; "Move to schema…" is there when the extension
allows it; Drop… lists what depends on it, and "Drop with cascade…" drops that too. Each shows its SQL first,
follows the connection's rules (nothing on a read-only connection, a second click on production), can be
cancelled while it runs, and a refusal says why in plain words before the server's message. Enter acts on the
selected row (Install… or Update), the arrows move in the list, ⌘F goes to the search, and each row has its
menu with Copy name. MySQL and MariaDB have no extensions.

## Compare two schemas

Server ▸ Tools ▸ Compare Schemas… (or the palette, or "Compare with…" and Tools ▸ "Compare schemas…" on a
schema or a database of the tree) asks for two sides: the **source**, the model, and the **target**, what the
script will change. Each is a saved connection (a click connects it), its database and its schema; on MySQL and
MariaDB the database is the schema. ⇄ exchanges them. Both must be of the same kind: two PostgreSQL schemas, or
two MySQL or MariaDB databases, or two SQL Server ones; another pairing is refused before anything is read.

The compare tab reads both at once (each side's progress shows, Cancel stops it) and lists tables, views,
materialized views, functions, procedures, sequences, types and triggers, grouped by kind, each marked `+` only
in the source, `−` only in the target, `≠` different or `=` the same. The filters count them; "Same" is hidden
until picked. Select an object to read what differs in plain words ("column `price`: numeric(10,2) →
numeric(12,2)", "index `orders_customer_idx` is missing in the target") and both definitions side by side.
Names are compared as the server compares them; a renamed object shows as one only in the source and one only
in the target. Rows are never read.

Each object has a checkbox: ticked ones go into the script (All and None act on what is shown). "Open script"
opens the script that brings the target to the source in a new query tab on the target: nothing has run. Read
it, then run it there; the connection's rules apply (a read-only target refuses it, production asks twice).
What only the target has is dropped only when "Also drop what only the target has" is ticked; otherwise its
`DROP` statements are comments. What cannot be changed in place (a type, a sequence) is a comment that says
why, with the source's definition. Swap and Refresh compare again; a row's menu opens the object in the source
or the target.

## Compare the rows of two tables

Right-click a table in the tree (or the tab of its data) and choose "Compare data with…", or use Server ▸ Tools
▸ Compare Data… and the palette, which start from the data tab on screen. The dialog asks for two tables: the
**source**, the model, and the **target**, what the script will change, each a saved connection, its database,
its schema (not on MySQL and MariaDB) and the table, typed or picked from Tables ▾. Both start on the table you
asked from: change the target's schema, database or connection. ⇄ exchanges them. Both must be of the same
kind: two PostgreSQL tables, MySQL and MariaDB tables, or two SQL Server tables; another pairing is refused,
and so is SQLite for now.

Once both tables are read, the dialog shows the **key** the rows are matched by (the target's primary key, or a
unique key of the target on columns that never hold NULL; pick another when there are several) and the
**columns** both tables have, each ticked: untick one to leave it out. A column only one table has is said and
not compared; so is a column whose type is of another kind on each side. The key must be unique in the target,
so that each statement of the script changes one row at most: a target without a key cannot be compared, and a
key only the source holds unique is not offered (the dialog says so). Nothing is written: both tables are only
read.

Two keys the target's server holds equal though they are written differently (`a` and `A` under a
case-insensitive collation, `a` and `a ` where trailing spaces are ignored, `citext`, a uuid against text) are
one row: it shows as "key spelled otherwise", its key as `source → target`, and its `UPDATE` writes the source's
spelling. A row whose twin the compare could not keep is said, and the script writes a comment for it instead
of a statement.

The tab reads both tables at once, each in the order of its key, and compares their rows as they come, so a
table of millions of rows takes little memory; each side's row counter and the time show, and Cancel stops
both reads on their servers. Then it counts the rows only in the source (`+`), only in the target (`−`),
different (`≠`) and the same, and shows the differences one row per key: a changed cell reads `source →
target`. The filters show one kind; "Any column ▾" shows the rows where one column differs, with each column's
count. Click a row to read all its values on both sides beside the list; its menu copies the key, either row,
or the row as TSV, CSV, JSON, Markdown or an `INSERT`, and ⌘C copies it. Values are compared as the server
types them: `1.50` and `1.5` are the same number, NULL is not an empty text, JSON is compared without its
spaces, and keys are read in the order of their exact text, then matched as the target's server matches them
(above). Each table is read in one statement: a row someone changes during the compare is compared as it was
when its read began.
At most 10,000 differences are kept to show and to write; beyond, the counts go on and the tab says so.

"Open script" opens, in a new query tab on the target, the statements that make it like the source: an `INSERT`
for each row only in the source, an `UPDATE` of the changed columns for each different row, and a `DELETE` for
each row only in the target when "Also delete what only the target has" is ticked. Nothing has run: read the
script, then run it there; the connection's rules apply (a read-only target refuses it, production asks twice).
Switch that tab to manual commit to apply it all or nothing. Columns the server computes are compared but never
written. Each value is written as its server prints it; types beyond the common ones (bit strings, spatial
types, ranges) were not tried, so read their lines; a row holding text that is not UTF-8 gets a comment, no
statement. New rows come before the rows that point at them through the
table's own foreign keys, and deleted rows after them; if a unique value moves from a deleted row to a new one,
run the deletes first. When the script holds only the first 10,000 differences, compare again once it has run.

## Generate test data for a table

Right-click a table in the tree (or the tab of its data) and choose "Fill with test data…", or use Server ▸
Tools ▸ Generate Test Data… and the palette, which start from the data tab on screen. It works on PostgreSQL,
MySQL, MariaDB and SQLite. The rows are made on this computer, nothing is sent anywhere: this is not the AI
assistant's "Generate test data…" (under AI ▸), which writes what a model imagines.

The dialog reads the table once and shows one line per column with the values it will get, guessed from its
type, its keys and its name, and that kind's settings: a **sequence** (start, step) for a key of whole numbers,
starting after the largest value the table holds; a **random number** or **decimal** in a range the type can
hold; **random words** to a length the column holds; an **email address**, a **first**, **last** or **full
name**, a **phone number**, a **city**, a **country** (a two-letter code where the column is short), a **web
address** or a **user name** for a text column named so; dates and times in a range of days (with the zone
where the type keeps one); UUIDs; a small JSON object; one of an enum's or a `SET`'s labels; random bytes or
bits; arrays of up to three elements. A **foreign key** picks keys that exist in the referenced table (a key of
several columns as a whole, among its first 10,000 keys). Columns the server makes (generated, identity,
auto-increment) are left to it; a column with a default can be left to its default; a nullable column gets a
**share of NULL** (10 % by default outside the keys). On SQLite, which keeps dates as text, a text column whose
default is a date or a time (`CURRENT_TIMESTAMP`, `datetime('now')`, …) is left to that default, and one named
like a date (`created_at`, `due_date`, `date`, `timestamp`) or a time of day (`time`, `start_time`,
`time_of_day`) gets dates or times written as SQLite writes them. Pick another kind with the button of its
line; the settings change with it.

Every value comes from the **seed**: the same settings give the same rows, except values that must be unique,
which continue after the rows already in the table. So the same seed on an empty table gives the same rows
each time, and on a table that already holds them it inserts again without repeating a key. New seed gives
other rows. The dialog keeps each table's last settings, seed included, until Kerno quits. Keys stay unique: a
sequence never repeats, a unique text ends with a number beyond the rows there, and other values are drawn
again until they differ (compared without case, as a case-insensitive server would). What cannot
work is said before anything runs: a range the type cannot hold, more rows than a unique column has values for,
a referenced table without rows, a MySQL `TIMESTAMP` outside 1970 to 2038. Rules Kerno does not check (a
`CHECK`, an exclusion constraint, a partial unique index) are listed under the columns: a row that breaks one
stops the insert, and nothing is kept. The preview shows the first ten rows as they will be written, and
follows each change.

Ask for 1 to 1,000,000 rows. **Open script** writes the `INSERT` statements (500 rows each) into a new query tab
on the table's connection, up to 10,000 rows, and runs nothing. **Insert…** shows the first statement, asks as
the connection's environment says (production asks twice), then inserts every row in one transaction, with
progress and Cancel: all of them, or none. A row the server refuses is named with the server's message, and
nothing is kept. A read-only connection offers Open script only. Once the rows are in, an open data tab of the
table shows them.

## Export a schema as a document

Right-click a schema (a database on MySQL, MariaDB and SQLite) and choose "Export schema…", or a table or a view
to start with it alone; in an ER diagram, "Export document…" starts with its tables; Server ▸ Tools ▸ Export
Schema… and the palette start from the active tab. The dialog lists the tables and views, all ticked: search,
All and None act on what is shown. "Also routines, sequences, types and triggers" adds those with their DDL.
Only the structure is read: no row, nothing changed, so a read-only or production connection exports too.

Pick what the document is for:

- **HTML**: one page to read, send or print, for a team or a client: the diagram, a table of contents, then
  every table with its columns, keys, constraints and indexes, and the views. In Kerno's light or dark style or
  plain black on white; it opens in any browser, asks the network for nothing, and prints a page per table (the
  dark style prints on white).
- **PDF**: the same document ready to print or send, on A4 or US Letter (the Paper choice under the styles): a
  contents page whose entries lead to their pages, the diagram drawn to fit a page (zoom into it: it is drawn,
  not an image), a page per table whose rows continue on the next pages with their header, a bookmark per
  table, the title and "page n of N" at the foot of each page. Its text can be searched and copied. The dark
  style keeps its dark pages; pick Kerno light or Plain to print.
- **Markdown**: a data dictionary for a wiki or a pull request, and a compact form of the schema to give an AI
  assistant.
- **DBML**: the tables and their references, to draw on dbdiagram.io or publish with dbdocs.
- **SQL**: the statements that create what is ticked, in an order that runs (tables, then their keys, then the
  views): to keep the schema in git or rebuild it elsewhere.
- **Mermaid**: the diagram, for Markdown files that render Mermaid.

The title starts as `database.schema`; change it as you like. Choose… picks the file (its name starts as
`<schema>-schema.<ext>`); Export writes it, Cancel stops while it reads, then Show in Finder or Open. A document
never names the server's host, the user or a database file's path.

## Where Kerno keeps its data

Everything Kerno remembers (saved connections without their passwords, folders, environments, settings, open
tabs, where the window was and how large, history, saved queries and tasks) is in one SQLite file, `kerno.db`,
in its data folder: `~/Library/Application Support/Kerno` on macOS, `~/.local/share/kerno` on Linux,
`%APPDATA%\Kerno\data` on Windows (and `%APPDATA%\Kerno\config` for `keymap.json`). Beside it:
`logs/` (a file a day, the last seven), `known_hosts` (the SSH host keys you accepted in Kerno),
`folder-icons/`, and `backups/`. `keymap.json` is in the same folder on macOS and in `~/.config/kerno` on Linux. Saved passwords
are in `secrets.kerno` (encrypted, its key in `secrets.key`) or in the system keychain, as Settings ▸ Passwords
says ([above](#where-passwords-are-kept)); `secrets.lock` is an empty file held while one is written.
`KERNO_DATA_DIR=<folder>` puts all of it in another folder for a
run.

Before a new version of Kerno changes the layout of `kerno.db`, it copies the file into `backups/` as
`kerno-<date>-<time>-schema<N>.sqlite3` (UTC, `N` the layout it had) and keeps the three newest; if the copy
cannot be written, Kerno does not change the file and says why. To go back to an older Kerno, quit Kerno,
move `kerno.db`, `kerno.db-wal` and `kerno.db-shm` aside together (SQLite would apply a `-wal` left behind to
the file you put in), and copy the backup in as `kerno.db`.

When Kerno cannot start (data written by a newer Kerno, a damaged file, a folder it cannot write), it opens a
window that says what happened and what to do, with the error below it, instead of quitting. **Open data
folder** shows the folder; **Start fresh (move data aside)**, offered when the data itself is the problem,
renames `kerno.db` and its `-wal` and `-shm` files to `kerno-moved-<date>-<time>-schema<N>.sqlite3` in the same
folder, deletes nothing, and starts Kerno on a new, empty file; the keychain is not touched. To use the moved
data again, quit Kerno and rename those files back to `kerno.db`, `kerno.db-wal` and `kerno.db-shm`. A saved
connection that this Kerno cannot read (written by a newer one) is hidden and named in a notification at
start, never deleted.

## Install

The packages are on the [releases page](https://github.com/EvanPluchart/kerno/releases/latest); the README has
the short version. On macOS, open the `.dmg` and drag Kerno onto the Applications folder beside it, as its window
shows. To build them yourself, `scripts/bundle-macos.sh` builds `dist/Kerno.app` and a `.dmg`,
`scripts/bundle-linux.sh` builds the Linux packages (below), and `scripts/bundle-windows.sh` (Git Bash with Inno
Setup 6, on Windows) the Windows zip and installer.

On macOS the bundle is signed ad hoc unless `KERNO_SIGN_IDENTITY` names a code-signing identity of yours
(`KERNO_SIGN_IDENTITY="Apple Development: …" scripts/bundle-macos.sh`). This matters only when Settings ▸
Passwords keeps passwords in the macOS Keychain (Kerno's own file, the default, asks nothing): Kerno then reads
each saved password from the keychain once per run, and as an ad-hoc signature changes with every build and
every update, the keychain asks for your login password again after each one, once per saved password; "Always
allow" stops it for that build. A stable identity avoids it.

### Windows

Each release carries `Kerno-<version>-windows-x86_64-setup.exe`, the installer, and
`kerno-<version>-windows-x86_64.zip`, the same files to unpack anywhere. The installer is for your account
only and never asks for an administrator: it puts Kerno in `%LOCALAPPDATA%\Programs\Kerno`, adds it to the
Start menu (a desktop shortcut if you tick it), and lists it in Settings ▸ Apps ▸ Installed apps with its
version, where **Uninstall** removes it. It shows both licences (MIT and Apache 2.0, either at your choice).

The installer is not signed (there is no certificate yet). Windows may say "Windows protected your PC" when you
open it after a download: click **More info**, check that the file is the one from Kerno's release page (its
SHA-256 is in the release's `SHA256SUMS`: `Get-FileHash Kerno-<version>-windows-x86_64-setup.exe` in
PowerShell), then **Run anyway**.

Updates from the app work on both: Kerno downloads the new installer and `SHA256SUMS` from the release (into
`%LOCALAPPDATA%\Kerno\data\updates`, inside your profile), runs the installer only when its SHA-256 matches,
quits (after asking about open transactions and pending changes, as quitting does), and the installer replaces
Kerno and starts it again; your tabs, unsaved text included, come back. A copy unpacked from the zip is updated
the same way: the new version is installed for your account as above, and the unpacked folder stays where it
is, yours to delete. A Kerno started as administrator ("Run as administrator") never runs an installer it
downloaded: Update opens the release page instead. Kerno takes `curl.exe` and the other programs Windows ships
only from `C:\Windows\System32`: on a Windows installed elsewhere (rare), it checks for no update and Update
opens the release page. If the installer cannot finish (another Kerno still open from the same folder, a folder
it cannot write), it changes nothing, starts the Kerno you had again, and that Kerno says what happened and
where the installer's log is (`%APPDATA%\Kerno\data\update-setup.log`).

Quit Kerno before you install a version over it by hand. Uninstalling removes the program, its shortcuts and its
entry, never your data: connections, settings, history, saved queries and Kerno's password file stay in
`%APPDATA%\Kerno` (delete that folder to remove them too), and passwords kept in Windows' Credential Manager
stay there.

### Linux

Each release carries, for x86_64 and arm64 (aarch64):

| Package | Install |
|---|---|
| `kerno_<version>_amd64.deb`, `kerno_<version>_arm64.deb` | `sudo apt install ./kerno_<version>_amd64.deb` (Debian, Ubuntu and their derivatives; apt installs the dependencies) |
| `kerno-<version>-linux-x86_64.tar.gz`, `…-aarch64.tar.gz` | `tar -xzf kerno-<version>-linux-x86_64.tar.gz -C ~/.local --strip-components=1`, then run `~/.local/bin/kerno`. Kerno updates itself in place from this one |
| `Kerno-<version>-x86_64.AppImage`, `…-aarch64.AppImage` | `chmod +x Kerno-<version>-x86_64.AppImage` and run it. It mounts itself through FUSE (the `fusermount3` or `fusermount` program, from the `fuse3` or `fuse` package); without FUSE, run it with `--appimage-extract-and-run` |

The packages run on any distribution with **glibc 2.31 or newer** (Ubuntu 20.04, Debian 11 and later): they are built on Ubuntu 20.04, and each is started there and on Debian 13 before a release
(`scripts/check-linux-packages.sh`). The tarball and the AppImage use the system's libraries, as the `.deb`
does through its dependencies; install them if they are missing (Debian and Ubuntu names):
`sudo apt install libxcb1 libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 libvulkan1`, and a Vulkan driver
(`mesa-vulkan-drivers` or your GPU vendor's). The fonts are built in.

Backup and restore call `pg_dump`, `pg_restore`, `psql`, `mysqldump` and `mysql` when they are installed;
nothing else needs them.

## Build from source

The repository pins its Rust toolchain in `rust-toolchain.toml`; rustup installs it on first use.

macOS: install the Xcode command line tools, then

```sh
nice -n 10 cargo build --release -p kerno
nice -n 10 cargo run --release -p kerno
```

Metal shaders are compiled at runtime, so the Metal toolchain is not required (see D-002 in
[docs/DECISIONS.md](DECISIONS.md)).

Linux (Debian or Ubuntu): install GPUI's native dependencies as root, then build the same way. The script also
adds the PostgreSQL project's apt repository (its key checked by fingerprint) for the PostgreSQL 17 client the
tests' server needs: a distribution's older `pg_dump` refuses a newer server.

```sh
sudo scripts/install-linux-deps.sh
nice -n 10 cargo build --release -p kerno
```

`scripts/bundle-linux.sh` builds the Linux packages inside Docker, from macOS or Linux, on an arm64 host (Apple
Silicon): the image of `packaging/linux/Dockerfile` (Ubuntu 20.04) builds arm64 natively and cross-compiles
x86_64. `KERNO_JOBS` sets cargo's jobs (3 by default). The image `kerno-linux-build` and the volume
`kerno-linux-cache` (cargo registry and build output) stay for the next run; `scripts/bundle-linux.sh --clean`
removes both. `.cargo/config.toml` caps cargo at 3 jobs.

## Checks and releases

There is no hosted CI: the checks run locally. `scripts/check.sh` runs `cargo fmt --check`, clippy with
`-D warnings`, `cargo deny check` and the workspace tests (starting the `kerno-*` containers if they are not
running, and stopping them again if it started them), one summary line per step, stopping at the first
failure. `scripts/check.sh --no-tests` skips the tests. It refuses to start when the machine is busy.

A release is built locally with `scripts/release.sh [version]`: it checks the tree is clean and the version
matches `Cargo.toml`, builds the macOS `.dmg` (on macOS) and the Linux packages, starts each Linux package in
clean containers (`scripts/check-linux-packages.sh`), and writes `dist/SHA256SUMS`.
`scripts/release.sh --linux-only` builds and checks the Linux packages alone, on a tree that may be dirty.
It then prints the `gh release create` command; the owner runs it. The script creates no tag, pushes and
uploads nothing; its only downloads are the Docker base images and pinned build tools of the Linux build.

## Test databases

The integration tests run against containers named `kerno-*`: PostgreSQL 17 (host port 55432), MySQL 8.4
(53306), MariaDB 11 (53307), an SSH server (52222) and a jump host in front of it (52223), all bound to
127.0.0.1 with test-only credentials.

```sh
scripts/test-env.sh up        # generate test certificates and keys, start, wait until seeded
nice -n 10 cargo test --workspace -- --test-threads=3
scripts/test-env.sh down      # stop and remove the containers
```

Tests skip with a message when a container is down; `KERNO_REQUIRE_CONTAINERS=1` makes that a failure.
Details in [CONTRIBUTING.md](../CONTRIBUTING.md).

`scripts/test-env.sh up --legacy` adds the old MySQL servers of the compose file's `legacy` profile:
`kerno-mysql51` (53351), `kerno-mysql55` (53355), `kerno-mysql56` (53356) and `kerno-mysql57` (53357), same
user and password, seeded with `tests/fixtures/mysql-legacy`. The 5.x images are amd64 only and run under
emulation on Apple Silicon; 5.1 has no image of its own and is built by `tests/fixtures/mysql51/Dockerfile` from
Oracle's archived binaries, checked against Oracle's MD5. `scripts/check.sh` starts them; their tests are in
`crates/kerno-mysql/tests/legacy.rs`. The same profile holds the old PostgreSQL servers: `kerno-pg91` (55491,
amd64 only), `kerno-pg92` (55492), `kerno-pg96` (55496), seeded with `tests/fixtures/postgres-legacy`, and
`kerno-pg12` (55412), seeded as `kerno-postgres`; their tests are in `crates/kerno-postgres/tests/legacy.rs`.

## Keyboard shortcuts

`Cmd` on macOS is `Ctrl` on Linux and Windows, which share every key this guide gives "on Linux" (Ctrl+Y is the
text fields' Redo on both); `Ctrl` written alone is the Control key everywhere. Every action is also
reachable from the command palette: type words of a command's name, its section or its keywords, in any order and
without accents ("theme light", "sql new"); Escape closes it.

On macOS the Edit menu starts with Undo, Redo, Cut, Copy, Paste and Select All, with their usual keys. They act on
whatever has the keyboard: the SQL editor and every text field, a grid for Copy, Paste and Select All, and for
Copy what Cmd+C copies elsewhere (the name of the object selected in the schema tree, the cell selected in a
structure or administration list); an entry is greyed where nothing focused takes it.

| Shortcut | Action |
| -------- | ------ |
| Cmd+K | Command palette |
| Cmd+, | Settings |
| Cmd+F | Find a setting (in Settings) |
| Cmd+N | New connection |
| Cmd+P | Open table (quick open) |
| Cmd+B | Toggle sidebar |
| Cmd+Alt+F | Filter the schema tree |
| Cmd+T | New query tab (on the connection selected in the sidebar, connected first if it is not) |
| Cmd+W / Cmd+Shift+W | Close tab / close all tabs of the group |
| Ctrl+Tab / Ctrl+Shift+Tab, also Cmd+Alt+Right / Left (Super on Linux) and Ctrl+PageDown / PageUp | Next / previous tab of the group |
| Cmd+Alt+Shift+L / Cmd+Alt+Shift+I | Split right / split down (the tab goes to a new group) |
| Cmd+Alt+Shift+M | Move the tab to the next group (with one group: split right) |
| Cmd+Alt+Shift+N / Cmd+Alt+Shift+P | Focus the next / previous group |
| Cmd+O | Open SQL file |
| Cmd+S / Cmd+Shift+S | Save / save as |
| Cmd+Enter | Run statement |
| Cmd+Shift+Enter | Run all statements |
| Cmd+\ | Run statement in a new result tab |
| Cmd+Alt+Enter or Alt+P | Run the script from the cursor (editor) |
| Cmd+Alt+] / Cmd+Alt+[ (or Alt+Down / Alt+Up) | Go to the next / previous statement (editor) |
| Cmd+. | Cancel the running statement |
| Ctrl+Alt+N / Ctrl++ | Fetch more rows / fetch all rows, of a result or a table |
| Ctrl+Shift+P | Pin or unpin the result tab |
| Ctrl+Shift+\ (written Ctrl+\|) | Close the result tab |
| Cmd+Alt+R or Alt+Shift+T | Show or hide the results panel |
| Ctrl+Shift+T | Maximize the results panel |
| Cmd+Alt+T or Alt+T | Move the focus between results and editor |
| Ctrl+4 / Ctrl+8 | Commit / roll back the transaction |
| Ctrl+Alt+A | Switch between auto-commit and manual commit |
| Cmd+E / Cmd+Shift+E | Explain / explain analyze |
| Cmd+Y (macOS; Ctrl+Alt+E on Linux, where Ctrl+Y is the text fields' Redo) | Query history |
| Cmd+/ | Toggle line comment |
| Cmd+Shift+/ | Toggle block comment |
| Cmd+Shift+I | Format SQL |
| Cmd+Shift+X / Cmd+Shift+Y | Upper case / lower case |
| Ctrl+Alt+Shift+W | Toggle soft wrap |
| Ctrl+Space or Cmd+I | Show completions (editor, WHERE fields) |
| F4 / Shift+F4 | Open the rows / the structure of the table at the cursor (editor) |
| F4 | Edit the selected object, connection or folder (sidebar) |
| F2 / F5 | Rename / refresh the selected object |
| Backspace or Delete | Drop the selected object / delete the selected connection (sidebar) |
| Enter | Open the selected connection (sidebar) |
| Cmd+C / Cmd+Shift+C | Copy object name / qualified name (navigator) |
| Cmd+] or Cmd+Alt+Enter | New query on the selected object (navigator) |
| Cmd+Shift+A | Set the selected schema as the default of this tab (navigator) |
| Cmd+Shift+, | Link the schema tree with the editor |
| Cmd+R | Refresh rows (data view) |
| Alt+Insert or Cmd+Shift+N | Add row (grid) |
| Ctrl+Alt+Insert or Cmd+D | Duplicate the selected rows (grid) |
| Alt+Delete or Cmd+Backspace | Delete the selected rows (grid) |
| Ctrl+Backspace | Set the selected cells to their default (grid) |
| Ctrl+D / Ctrl+Alt+D | Copy the values of the row above / below (grid) |
| Escape | Revert the selected cells (grid) |
| Cmd+Z | Undo the last pending change (grid) |
| Cmd+Shift+C | Copy the selection with column names (grid) |
| Shift+Enter | View or edit the value of the selected cell (in the value panel when it is shown) |
| ⌃⌥V or F7 | Show or hide the value panel beside the grids (on a Mac keyboard F7 needs Fn) |
| Tab | Toggle record view (grids) |
| Ctrl+Alt+Left / Right | Previous / next row (Add Shift for the first / last row) |
| Ctrl+G / Ctrl+Shift+G | Go to row / go to column |
| Cmd+Down | Open the rows the selected cell's foreign key points to (grid) |
| Ctrl+F11 | Filter by distinct values of the column |
| Cmd+= / Cmd+- / Cmd+0 (or Alt+0 / Alt+9) | Grid text larger / smaller / usual |
| Cmd+Shift+D | Switch between the light and the dark theme (the theme shown; Settings ▸ Appearance ▸ Follow system goes back to the system's) |
| Cmd+Alt+W | Close the other tabs of the group |
| Cmd+Shift+T (macOS; Super+Shift+T on Linux) | Reopen the tab closed last |
| Ctrl+Alt+Shift+K / Ctrl+Alt+Shift+R | Commit / roll back the transaction (beside Ctrl+4 / Ctrl+8, easier on an AZERTY keyboard) |
| Ctrl+Shift+O | Show the messages of the last run |
| Cmd+Alt+Y | Refresh the schema tree |
| Cmd+Alt+N (macOS; Super+Alt+N on Linux) | Set the selected cells to NULL |
| Cmd+Alt+Z (macOS; Super+Alt+Z on Linux) | Revert the selected rows |
| Cmd+Alt+Shift+U (macOS; Super+Alt+Shift+U on Linux) | View the ER diagram |
| Ctrl+Alt+Shift+B | Server administration |
| Cmd+F or / | Search the keys (a Redis Keys tab); Browse Keys, the palette's, opens a database's Keys tab |
| Cmd+Q | Quit |

These are the defaults in `crates/kerno/src/actions.rs` (the source of each, DBeaver, DataGrip or a macOS
convention, is named beside it there); Settings ▸ Shortcuts lists every command with the shortcuts in
effect.

### Changing shortcuts

**Settings ▸ Shortcuts** (also "Keyboard Shortcuts…" in the Kerno menu and the palette) lists every command
by group with its shortcuts; the ones you changed say "Changed". The filter takes a word of a command's name
or group, or a shortcut, typed as the tooltips write it (⌘K) or in words (`cmd k`, `ctrl shift d`).

- **Change** a shortcut: click it, then press the new one with its modifiers. **Add** records one more,
  **×** removes one, **Reset to default** gives the command its defaults back, **Reset all…** (asked first)
  every command.
- What can be recorded: a letter, a digit or a sign needs Cmd or Ctrl (Option or Shift alone would type a
  character); Alt is enough with an arrow, Enter, Tab or another named key, and a command of the schema tree or
  a grid may take a named key alone; F1 to F24 work alone. A key the text fields use (Cmd+C, Cmd+Z,
  Alt+Left…) stays theirs for a command that works everywhere. Escape cancels the recording.
- A shortcut another command already answers where this one would is never taken silently: the page names
  that command and asks, **Replace** (it loses the shortcut) or **Cancel**. Commands of parts of the window
  that never have the keyboard together may share one (F4 in the schema tree and in the editor).
- A change works at once: the keys, the tooltips, the palette and the menu bar's shortcuts.

Changes are stored in `keymap.json`, in Kerno's config directory (the platform's config directory for
"Kerno"), which stays yours to edit: the page changes only the entries of the commands you change and keeps
the rest of the file. "Open Keymap File" (Kerno menu, palette, the button at the bottom of Settings) creates
it with every command id and its default shortcuts under `commands`. Each entry of `bindings` replaces the
shortcuts of one command: one shortcut, a list of shortcuts, or `null` for none. `secondary` means Cmd on
macOS and Ctrl on Linux; a sequence of keystrokes is separated by spaces. A change typed in the file applies
when Kerno starts or when Settings opens; problems in it are reported then. A file Kerno cannot
read is said on the page, which then changes nothing until it is fixed.

```json
{
  "bindings": {
    "new_query_tab": "secondary-alt-shift-t",
    "close_tab": ["secondary-w", "ctrl-f4"],
    "toggle_sidebar": null
  }
}
```
