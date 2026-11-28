# Launch checklist

Steps for the owner, done by hand. Nothing here has been done yet. Every figure quoted comes from
[BENCH.md](BENCH.md); none is about another product.

## 1. GitHub settings

About text (286 characters; the limit is 350):

> Native, open-source SQL client for PostgreSQL, MySQL, MariaDB and SQLite, written in Rust with GPUI. An
> alternative to DBeaver and TablePlus with a schema tree, SQL editor, data editing, backup and
> administration, for macOS, Linux and Windows (preview). MIT or Apache-2.0, no telemetry.

Twenty topics. The seven already set are among them, so adding these gives exactly twenty, GitHub's maximum:
`sql-client`, `database-client`, `database-gui`, `sql-editor`, `database`, `postgresql`, `mysql`, `mariadb`,
`sqlite`, `rust`, `gpui`, `desktop-app`, `macos`, `linux`, `windows`, `open-source`, `dbeaver-alternative`,
`tableplus-alternative`, `sql`, `database-management`.

- [ ] Apply both with one command:

  ```sh
  gh repo edit EvanPluchart/kerno \
    --description "Native, open-source SQL client for PostgreSQL, MySQL, MariaDB and SQLite, written in Rust with GPUI. An alternative to DBeaver and TablePlus with a schema tree, SQL editor, data editing, backup and administration, for macOS, Linux and Windows (preview). MIT or Apache-2.0, no telemetry." \
    --homepage "https://evanpluchart.github.io/kerno/" \
    --add-topic sql-client,database-client,database-gui,sql-editor,database,postgresql,mysql,mariadb,sqlite,rust,gpui,desktop-app,macos,linux,windows,open-source,dbeaver-alternative,tableplus-alternative,sql,database-management
  ```

- [ ] Social preview: Settings ▸ General ▸ Social preview ▸ Edit ▸ Upload an image, and pick the landing page's
  `og.png` (1200×630, `site/img/og.png` on the `kerno-site` branch). Links to the repository then show it on
  Slack, Discord, Mastodon, X and the like.

## 2. Search engines

The site is a GitHub Pages project site, `https://evanpluchart.github.io/kerno/`. Crawlers read `robots.txt`
only at the root of a host, here `https://evanpluchart.github.io/robots.txt`, which belongs to the user site
`EvanPluchart/evanpluchart.github.io` and not to this project. The `Sitemap:` line in the project's own
`robots.txt` is never read, so the sitemap has to be submitted by hand.

Google Search Console (<https://search.google.com/search-console>):

- [ ] Add property ▸ **URL prefix** ▸ `https://evanpluchart.github.io/kerno/`. A Domain property is not possible:
  it needs DNS access to `github.io`.
- [ ] Verify, either way:
  - HTML file: download `google<code>.html`, put it in `site/` on the `kerno-site` branch, run
    `scripts/site-publish.sh` (it exists on the local `kerno-site` branch, not on `main`) and push `gh-pages`. It is then served at
    `https://evanpluchart.github.io/kerno/google<code>.html`; click Verify. Leave the file there for good.
  - HTML tag: add the `<meta name="google-site-verification" …>` line to the `<head>` of `site/index.html`,
    publish the same way, click Verify.
- [ ] Sitemaps ▸ add `https://evanpluchart.github.io/kerno/sitemap.xml` ▸ Submit.
- [ ] URL inspection ▸ `https://evanpluchart.github.io/kerno/` ▸ Request indexing. The repository itself is
  not your property in Search Console; Google crawls GitHub on its own.

Bing Webmaster Tools (<https://www.bing.com/webmasters>):

- [ ] Sign in, Import from Google Search Console, pick the property. That carries the verification and the
  sitemap.

What to expect: the page is usually indexed within days and then found by its name ("Kerno database client").
Generic queries such as "native SQL client" or "DBeaver alternative" are crowded; Kerno ranks for them only
once other sites link to it, which is what sections 3 and 4 are for. Search Console ▸ Performance shows the
queries that bring visitors after a few weeks.

## 3. Listings

### AlternativeTo (<https://alternativeto.net>)

- [ ] Sign in, Add application:
  - Name: Kerno. Website: `https://evanpluchart.github.io/kerno/`. Source: `https://github.com/EvanPluchart/kerno`.
  - Platforms: Mac, Linux, Windows. License: Free, Open Source.
  - Categories: Development, Database tools (pick the closest the form offers).
  - Tags: sql-client, database-gui, postgresql, mysql, mariadb, sqlite, rust.
  - Short description: "Native, open-source SQL client for PostgreSQL, MySQL, MariaDB and SQLite, written in
    Rust."
  - Description: "Kerno is a desktop database client built in Rust with GPUI. It has a schema tree, a SQL editor
    with schema-aware completion, EXPLAIN plans as a tree, a result grid that streams and scrolls a million
    rows, data editing applied in one transaction, a table structure editor, ER diagrams, backup and restore
    through pg_dump and mysqldump, and an administration view. It runs on macOS (Apple silicon) and Linux, with
    a Windows preview. It sends no telemetry. MIT or Apache-2.0."
  - Screenshots: three or four from `docs/screenshots/final/` (`query-results-*`, `explain-plan-*`,
    `table-data-pending-edits-*`).
- [ ] Once it is accepted, list it from its page as an alternative to DBeaver, TablePlus, Beekeeper Studio and
  DataGrip (the site's own button names may differ).

### Awesome lists

Each takes one pull request per item. Read the list's CONTRIBUTING (or README) on the day you open it: these
notes were read on 2026-11-28 and rules change.

- [ ] **awesome-rust** (`rust-unofficial/awesome-rust`), section Applications ▸ Database, alphabetical.
  CONTRIBUTING accepts `(stars > 50 | downloads > 2000)` on crates.io, or another popularity measure of the
  same level, stated in the pull request. Kerno is not on crates.io, so wait for 50 stars, or give the release
  download counts in the PR
  (`gh api repos/EvanPluchart/kerno/releases --jq '[.[].assets[].download_count] | add'`). It also asks for
  the CI badge after the description when the project has a CI build; `.github/workflows/ci.yml` exists, so
  add its badge if it runs on `main`. Line, in its template:

  ```
  * [EvanPluchart/kerno](https://github.com/EvanPluchart/kerno) - Native SQL client for PostgreSQL, MySQL, MariaDB and SQLite, built with GPUI
  ```

- [ ] **awesome-postgres** (`dhamaniasad/awesome-postgres`), section GUI, alphabetical. Its rules ask for
  software that is already recognized and adopted, and code that has run in some production environment;
  format `[item](link) - description.`, description not capitalized, no superlatives. No
  number is given: judge the timing yourself.

  ```
  * [Kerno](https://github.com/EvanPluchart/kerno) - native, open-source SQL client written in Rust, for PostgreSQL, MySQL, MariaDB and SQLite.
  ```

- [ ] **awesome-mysql** (`shlomi-noach/awesome-mysql`), section GUI, alphabetical (`utf8_general_ci`). Same
  recognition rule; a project that is not yet in production use but has traction or substance may go under
  `## Incubating` instead. Format as above.

  ```
  - [Kerno](https://github.com/EvanPluchart/kerno) - native, open-source SQL client for MySQL, MariaDB, PostgreSQL and SQLite, written in Rust.
  ```

- [ ] **awesome-sqlite** (`planetopendata/awesome-sqlite`), section SQLite Admin Tools ▸ Desktop, after the
  "Major" entries. No CONTRIBUTING file; the README invites pull requests. Last pushed 2026-08, so a
  reply may be slow.

  ```
  - [Kerno](https://github.com/EvanPluchart/kerno) - Open-source desktop SQL client for SQLite, PostgreSQL, MySQL and MariaDB, written in Rust. macOS, Linux, Windows (preview).
  ```

- [ ] **awesome-mac** (`jaywcjlove/awesome-mac`), section Developer Tools ▸ Databases, alphabetical.
  `docs/CONTRIBUTING.md` asks for one item per pull request, title casing, a one-sentence description, and
  the same entry in `README-zh.md`, `README-ja.md` and `README-ko.md` (there is also a `README-pt.md`). No star
  threshold is written there.

  ```
  * [Kerno](https://evanpluchart.github.io/kerno/) - Native SQL client for PostgreSQL, MySQL, MariaDB and SQLite. [![Open-Source Software][OSS Icon]](https://github.com/EvanPluchart/kerno) ![Freeware][Freeware Icon] ![Native App][Native Icon]
  ```

### Package managers

- [ ] Homebrew tap: [packaging/homebrew/README.md](../packaging/homebrew/README.md).
- [ ] AUR `kerno-bin`: [packaging/aur/README.md](../packaging/aur/README.md).
- [ ] Add the two install lines to the README's Install section once they work.

## 4. Posts

One at a time, a few days apart, on a weekday morning (US time) for Hacker News. Stay to answer for the first
hours. Read each subreddit's rules on self-promotion before posting (sidebar and wiki); some limit how often a
project's author may post about it.

Before posting, decide whether to say how the code was written (agents working under your review, as
`CLAUDE.md` §7 describes). People ask, and an answer given up front reads better than one given later.

### Show HN

Title (no superlatives, under 80 characters):

> Show HN: Kerno, an open-source native SQL client written in Rust

URL: `https://github.com/EvanPluchart/kerno`

First comment, by you:

> I built Kerno because I wanted a database client that opens at once and stays responsive with large
> results, with roughly what DBeaver covers: schema tree, SQL editor, data editing, structure editor, backup,
> administration. It connects to PostgreSQL, MySQL, MariaDB and SQLite.
>
> How it is built: Rust, with GPUI (the UI framework of the Zed editor) and the gpui-component widgets. The
> drivers are tokio-postgres, mysql_async and rusqlite, behind one driver trait. GPUI has its own executors,
> so there is one Tokio runtime with three worker threads, and one module bridges it to the UI: the UI thread
> never waits on the network or the disk. Results stream in and the grid draws only the visible rows and
> columns. Values are kept in compact column batches instead of a string per cell, so a million rows of 20
> columns take 340 MB.
>
> Measured on an Apple M3 Pro (method in https://github.com/EvanPluchart/kerno/blob/main/docs/BENCH.md): 264 ms cold start to a usable window (median of 30
> launches), about 150 MB with one connection and a query tab open, first rows on screen 3 to 6 ms after the
> server starts sending, 8.4 ms a frame scrolling 1,000,000 rows on a 120 Hz display, and 1.44 s to fetch
> those 1,000,000 rows from PostgreSQL.
>
> It sends no telemetry. The one request it makes on its own is an update check to GitHub's releases page,
> which can be turned off.
>
> The limits: I am one person. The macOS build is for Apple silicon and not notarized, so macOS asks you to
> confirm on first launch. Windows is a preview: its tests run on Windows, but nobody has used it by hand on a
> Windows desktop yet, and the files are not signed. SQL Server, Oracle, ClickHouse and DuckDB are not there
> yet, nor is a visual query builder; SQLite has no backup or restore in Kerno yet. The roadmap is in
> docs/ROADMAP.md.
>
> MIT or Apache-2.0. I'd like to hear what breaks, especially on Linux and Windows.

### r/rust

Title:

> Kerno: a desktop database client in Rust and GPUI, and what it took to keep the UI thread free

Body:

> Kerno is an open-source SQL client (PostgreSQL, MySQL, MariaDB, SQLite) built on GPUI and gpui-component.
> A few things that may interest people building GPUI apps:
>
> - GPUI runs its own executors and the database drivers need Tokio. Kerno starts one multi-threaded Tokio
>   runtime (three workers) and keeps the whole bridge in one module: `spawn` runs a future on Tokio and hands
>   back a GPUI task the view awaits. Nothing on the UI thread waits on I/O.
> - Result sets stream into column batches with compact storage (17 bytes a cell for a 1,000,000 × 20 table)
>   and the grid lays out only what is visible. Scrolling that million-row result runs at 8.4 ms a frame on a
>   120 Hz display.
> - Every query can be cancelled: PostgreSQL's cancel request, `KILL QUERY` on a side connection for MySQL,
>   SQLite's interrupt.
> - One driver trait covers execution, cancel, transactions, introspection, DDL and dialect details; each
>   engine is its own crate.
>
> Figures and method (Apple M3 Pro): https://github.com/EvanPluchart/kerno/blob/main/docs/BENCH.md It runs on macOS (Apple silicon) and Linux, with a Windows
> preview. MIT or Apache-2.0. Questions about GPUI are welcome.
>
> https://github.com/EvanPluchart/kerno

### r/PostgreSQL

Title:

> Kerno, a free open-source PostgreSQL client for macOS and Linux (Windows preview)

Body:

> I've been building Kerno, a desktop client for PostgreSQL (MySQL, MariaDB and SQLite too). What it does for
> PostgreSQL work:
>
> - EXPLAIN and EXPLAIN ANALYZE drawn as a tree with cost, rows and time per node, the slowest one marked.
> - Table data editing that shows the exact SQL and applies it in one transaction; a failure rolls everything
>   back and keeps your edits.
> - Completion that knows schemas, tables, columns and foreign keys.
> - Backup and restore wizards on your own `pg_dump`, `pg_restore` and `psql`; a `pg_dump` older than the
>   server is refused with the reason, before it runs.
> - A sessions and locks view, roles and grants, sizes, server settings.
> - Connections tagged by environment: a production connection tints the window and asks twice before any
>   write; a connection can be read-only on the server too.
> - SSH tunnels through your own OpenSSH config, `~/.pgpass` support.
>
> It is a native app (Rust), opens in 264 ms on an M3 Pro and sends no telemetry. One developer, builds
> not notarized or signed, Windows still a preview. Free, MIT or Apache-2.0. Feedback on what you'd miss
> coming from psql, pgAdmin or DBeaver is what I'm after.
>
> https://evanpluchart.github.io/kerno/

## 5. After each release

- [ ] Homebrew tap: bump `version` and `sha256` (two lines in [packaging/homebrew/README.md](../packaging/homebrew/README.md)).
- [ ] AUR: bump `pkgver`, `updpkgsums`, regenerate `.SRCINFO` ([packaging/aur/README.md](../packaging/aur/README.md)).
- [ ] Copy both back to `packaging/` here.
- [ ] Landing page (`site/` on `kerno-site`): the version, the systems and packages, the dmg size, and any
  figure that BENCH.md changed; then `scripts/site-publish.sh`, push `gh-pages`, and bump `<lastmod>` in
  `sitemap.xml`.
- [ ] If the About text names something the release changed (a new engine, Windows out of preview), update it.
