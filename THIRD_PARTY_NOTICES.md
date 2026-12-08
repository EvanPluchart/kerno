# Third-party notices

Kerno is licensed under MIT OR Apache-2.0. It includes or builds on the work below. The licences of every
Rust dependency are checked with `cargo deny check` (see `deny.toml`).

## Bundled fonts

Both typefaces are embedded in the application binary, unmodified, under the SIL Open Font License 1.1.
The licence texts ship next to the font files.

| Typeface | Version | Source | Licence text |
| --- | --- | --- | --- |
| Inter (Regular, Italic, Medium, SemiBold) | 4.1 | https://github.com/rsms/inter/releases/tag/v4.1 | `crates/kerno/assets/fonts/inter/LICENSE.txt` |
| JetBrains Mono (Regular, Italic, Bold) | 2.304 | https://github.com/JetBrains/JetBrainsMono/releases/tag/v2.304 | `crates/kerno/assets/fonts/jetbrains-mono/OFL.txt` |

Copyright 2016 The Inter Project Authors. Copyright 2020 The JetBrains Mono Project Authors.

Kerno's wordmark (`assets/brand/kerno-wordmark.svg` and the horizontal lockups) is Inter SemiBold converted
to outlines, under the same licence.

A schema document exported as PDF (K32) embeds subsets of Inter Regular, Inter SemiBold and JetBrains Mono
Regular, reduced to the glyphs it shows, as the licence allows for documents; the subsets keep the fonts'
copyright notice.

SHA-256 of the release archives the files were taken from:

- `Inter-4.1.zip`: `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`
- `JetBrainsMono-2.304.zip`: `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf`

## Icons

The interface icons are the Lucide set (ISC licence, https://lucide.dev), bundled through the
`gpui-kit-assets` crate.

## Database engine logos

Kerno shows the logo of a database engine next to its name (engine picker, saved connections) to identify
the engine a connection talks to. This is nominative use: the logos are not part of Kerno's own branding,
and their presence does not mean that their owners endorse, sponsor or are affiliated with Kerno. The files
in `crates/kerno/assets/engines/` are byte-for-byte what the sources below serve; Kerno scales them and does
not alter them.

| File | Mark | Taken from | SHA-256 |
| --- | --- | --- | --- |
| `postgresql.svg` | PostgreSQL elephant ("Slonik"), official three-colour artwork | https://wiki.postgresql.org/images/a/a4/PostgreSQL_logo.3colors.svg (listed on https://wiki.postgresql.org/wiki/Logo) | `51f93e19516081fc7d6fe6ab9bbab07abe5f7819e28016eefacea6dea691bc54` |
| `mysql.svg` | MySQL logo (dolphin and wordmark), official colours | https://www.mysql.com/common/logos/mysql-logo.svg (the artwork of https://www.mysql.com/about/legal/logos.html) | `974bf440a8a42e7783d3896cf9b326f3d73bc7305a27febf45cef0e91b53e595` |
| `mariadb.svg` | MariaDB sea lion, single colour | Simple Icons 15.22.0, `icons/mariadb.svg` (https://simpleicons.org, artwork files released under CC0-1.0) | `477435746bb2024048c7b71529f615fb70d7e679618f37bac49f78fd07e67dfe` |
| `sqlite.svg` | SQLite feather, single colour | Simple Icons 15.22.0, `icons/sqlite.svg` (https://raw.githubusercontent.com/simple-icons/simple-icons/15.22.0/icons/sqlite.svg, artwork files released under CC0-1.0) | `71d4153bc9661dfe6b92dad70f737ec2b6c7c839311e502b4ca66fe664fe12b6` |
| `sqlserver.svg` | Microsoft SQL Server mark, single colour | Simple Icons 12.4.0, `icons/microsoftsqlserver.svg` (https://raw.githubusercontent.com/simple-icons/simple-icons/12.4.0/icons/microsoftsqlserver.svg; Simple Icons dropped the mark in 13.0.0; artwork files released under CC0-1.0) | `a6c3517a8bce0273d95f51d530d3b28231a60fe27a6423b8cd5eb74484aad9be` |
| `oracle.svg` | Oracle "O", single colour | Simple Icons 13.21.0, `icons/oracle.svg` (https://raw.githubusercontent.com/simple-icons/simple-icons/13.21.0/icons/oracle.svg; absent from Simple Icons 14.0.0; artwork files released under CC0-1.0) | `d355bd1561de9aea08928e662bdce5b4834f0dcb6096aa0b04b4eed23fc1fcb9` |
| `redis.svg` | Redis mark, single colour | Simple Icons 16.40.0, `icons/redis.svg` (https://raw.githubusercontent.com/simple-icons/simple-icons/16.40.0/icons/redis.svg, artwork files released under CC0-1.0) | `428b86deb14c8bdacdcdf75987fe454f367bcd078a7e4ae3f84de29aa5bdf136` |

**SQL Server, Oracle and Redis: decided by the owner on 2026-12-08** (D-191, as MySQL on 2026-11-12). Microsoft
allows its logos and product icons only under an express licence, Oracle allows its logo only with its written
authorisation, and Redis's trademark policy allows the name to say that a tool works with Redis but says nothing
that allows its logo. Until 2026-12-08 Kerno drew a neutral cylinder for the three. The owner's decision, knowing
these policies: show each engine's mark as DBeaver and the other database clients do in their pickers, to say
which server a connection talks to, and take it away if its vendor asks; the fallback is removing that engine's
file and its arm in `crates/kerno/src/engine_logo.rs`. Valkey has no file of its own: in Kerno Redis and Valkey
are one engine, shown with Redis's mark and named "Redis and Valkey" on the engine's card.

The PostgreSQL and MySQL logos keep their official colours. The MariaDB and SQLite marks are single-colour and
are drawn in one flat colour, dark on light surfaces and light on dark ones, as the vendors' own black and
reversed variants are. The SQL Server, Oracle and Redis marks are single-colour too, each drawn in the one colour
Simple Icons records for its brand (`#CC2927`, `#F80000`, `#FF4438`).

Trademark notices:

- Postgres, PostgreSQL and the Slonik Logo are trademarks or registered trademarks of the PostgreSQL
  Community Association of Canada, and used with their permission. Policy:
  https://www.postgresql.org/about/policies/trademarks/
- MySQL is a registered trademark of Oracle and/or its affiliates. Logo policy:
  https://www.mysql.com/about/legal/logos.html
- MariaDB is a registered trademark of MariaDB plc or its affiliates. Logo page: https://mariadb.com/about-us/logos/
- SQLite is a registered trademark of Hipp, Wyrick & Company, Inc. The SQLite source code itself is in the
  public domain (https://www.sqlite.org/copyright.html); Kerno embeds it through `libsqlite3-sys`.
- Microsoft and SQL Server are trademarks of the Microsoft group of companies. Trademark guidelines:
  https://www.microsoft.com/en-us/legal/intellectualproperty/trademarks
- Oracle is a registered trademark of Oracle and/or its affiliates. Logo policy:
  https://www.oracle.com/legal/logos.html
- Redis is a registered trademark of Redis Ltd. Any rights therein are reserved to Redis Ltd. Trademark policy:
  https://redis.io/legal/trademark-policy/
- Valkey is a trademark of LF Projects, LLC.

## UI framework

- GPUI, by Zed Industries (Apache-2.0), consumed as the `gpui-pre` snapshot crates.
- GPUI Kit / gpui-component, by Longbridge (Apache-2.0).

## Redis client

- `redis` 1.8.3 (https://github.com/redis-rs/redis-rs), Copyright (c) 2022 by redis-rs contributors,
  BSD-3-Clause: the Redis and Valkey driver's protocol client (K90).
- `xxhash-rust` 0.8.21 (https://github.com/DoumanAsh/xxhash-rust), by Douman, Boost Software License 1.0
  (BSL-1.0): an unconditional dependency of `redis`. The BSL asks that its notice travel with the source,
  not with a binary.

## Recto and Vigie

The update check and install (`crates/kerno-core/src/update.rs`, `crates/kerno/src/update.rs`,
`crates/kerno/src/workspace/updates.rs`) reuse code and rules of two applications by the same author,
both under the MIT licence:

- **Recto** (https://github.com/EvanPluchart/recto), Copyright (c) 2026 Evan Pluchart: `Version`, `newer`,
  `checksum_for` and `release_page` (`crates/recto-core/src/update.rs`), the timing and the update button
  (`crates/recto-app/src/update/mod.rs`, `crates/recto-app/src/viewer/update.rs`).
- **Vigie** (https://github.com/EvanPluchart/vigie), Copyright (c) 2026 Evan Pluchart: the "Check for updates"
  setting and the manual check (`crates/vigie-app/src/update.rs`).

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the
following conditions: The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR
ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## Reference implementations

Kerno was written with two open-source database clients as references for behaviour. No code, icon,
screenshot, name, colour or wording of either is included.

- **DBeaver Community** (https://github.com/dbeaver/dbeaver), Copyright DBeaver Corp and others, licensed
  under the Apache License, Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0). Kerno files that follow
  DBeaver's logic say so in a comment naming the DBeaver source file. At present:
  - `crates/kerno-postgres/src/ddl.rs`: the order of the parts of a reconstructed table script follows
    `SQLTableManager.java`.
  - `crates/kerno-core/src/transfer.rs`: the principles of the type mapping of the data transfer between
    connections follow `DBStructUtils.mapTargetDataType`, `JDBCSQLDialect.convertExternalDataType` and
    `PostgreDialect.convertExternalDataType` (the same kind of server keeps the type, a `varchar` without a
    length becomes the target's long text, `json` and `jsonb` become `jsonb` on PostgreSQL).
  - `crates/kerno-mysql/src/capabilities.rs`: the list of what depends on the MySQL or MariaDB server's
    version follows the version gates of `MySQLDataSource.java`, `MySQLUtils.java` and
    `MySQLPlanAnalyser.java` (K22).
  - `crates/kerno-core/src/dbeaver.rs`: reading DBeaver's project export (K41) follows
    `ProjectExportWizard.java` (the archive's layout), `DataSourceSerializerModern.java` and
    `DataSourceParser.java` (the connections, folders, connection types, network handlers and saved
    credentials), `DefaultValueEncryptor.java` and `BaseProjectImpl.java` (the credentials file's cipher, its
    key and the script bindings of `project-metadata.json`), `SSHUtils.java` (an SSH tunnel's jump servers,
    K58); a SQL Server connection's providers and settings follow `ext.mssql/plugin.xml` and
    `SQLServerDataSource.java` (K88).
  - `crates/kerno-mssql/src/introspect.rs`: the catalog queries were checked against `SQLServerSchema`,
    `SQLServerTableBase` and `SQLServerUtils.prepareTableStatisticLoadStatement` (K88).
  - `crates/kerno-mssql/src/dialect.rs`: renames through `sp_rename` and comments through `MS_Description`
    follow `SQLServerTableColumnManager`, `SQLServerBaseTableManager` and
    `SQLServerUtils.getCommentProcedureName`; `crates/kerno-mssql/src/ddl.rs`: a module's source as
    `SQLServerUtils.extractSource` reads it; `crates/kerno-mssql/src/admin.rs`: sessions and their requests
    as `SQLServerSessionManager` reads them (K88).
  - `crates/kerno-oracle/src/introspect.rs`: the catalog queries were checked against `OracleSchema`,
    `OracleTableBase`, `OracleTableColumn` and `OracleUtils`, and a column's type text is written as
    `OracleTableColumn` writes it (K89).
  - `crates/kerno-oracle/src/ddl.rs`: an object's DDL from `DBMS_METADATA` as `OracleUtils.getDDL` reads it;
    `crates/kerno-oracle/src/plan.rs`: plans as `OracleExecutionPlan` reads them;
    `crates/kerno-oracle/src/admin.rs`: sessions and locks as `OracleServerSessionManager` and
    `OracleLockManager` read them; `crates/kerno-oracle/src/dialect.rs`: a table without a key edited through
    its `ROWID`, as DBeaver's `oracle.support.rowid` option does (K89).
- **Beekeeper Studio** (https://github.com/beekeeper-studio/beekeeper-studio, GPL-3.0) was read to understand
  behaviour and user experience only. None of its code was translated or copied, and its commercially
  licensed directories were never opened.

## Test servers

The legacy MySQL test containers of K22 (`docker-compose.yml`, profile `legacy`) run Oracle's MySQL Community
Server 5.1.73, 5.5.62, 5.6.51 and 5.7.44 (GPL-2.0): the official Docker images for 5.5 to 5.7, and for 5.1 an
image built locally by `tests/fixtures/mysql51/Dockerfile` from Oracle's archived binaries. They are used by the
tests only: no part of them is in Kerno, and the image of 5.1 is never published.
