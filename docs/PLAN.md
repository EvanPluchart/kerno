# Plan

Milestones follow CLAUDE.md §7. Status: `todo`, `doing`, `done`. A milestone is `done` only when its
checks ran and passed; the evidence is in `PROGRESS.md`.

| #  | Milestone                                                                 | Status |
| -- | ------------------------------------------------------------------------- | ------ |
| 0  | Environment, pinned GPUI hello window, workspace, licences, containers, fixtures, local check script | done  |
| 1  | Driver trait, PostgreSQL and MySQL/MariaDB drivers with tests              | done   |
| 2  | App shell: window, sidebar, tabs, theme tokens, command palette, storage, secrets, Tokio bridge | done  |
| 3  | Connections (§4 A)                                                         | done   |
| 4  | Schema navigator (§4 B)                                                    | done   |
| 5  | SQL editor, results grid, history, saved queries (§4 C, D)                 | done (Part 4 tab-close confirmations `5864bc9`, Ctrl+Space and catalog refresh `89cdd60`, `2b0f3bf`; the final captures come with milestone 10) |
| 6  | Table data view and editing (§4 E)                                         | done (lists for boolean and enum cells, paste, Delete, Cmd+Z, estimated and exact counts `e13ec36`, editing a query result `409c4fc`) |
| 7  | Structure (§4 F)                                                           | done (the table form tested end to end on three engines: `every_change_of_the_form_is_previewed_confirmed_and_applied`, `4718b0f`) |
| 8  | Import, export, backup, administration (§4 G, H)                           | done (import cancel, production confirmation and the per-engine sentence tested; tool wizards, local clients and saved tasks, `bcea39f`, `d67e131`) |
| 9  | Performance pass, `docs/BENCH.md`                                          | done (bench mode and `scripts/bench.sh`; `docs/BENCH.md` on the final code: start-up 279 ms, idle RSS 148.4 MB bundled / 150.5 MB bare, first rows 2 to 7 ms, scroll 8.35 ms, 1M × 20 in 340 MB) |
| 10 | Polish: UX pass with screenshots, icon, states, keyboard, settings, packaging, Linux build, README, docs | done (four visual passes, the owner's test of 2026-11-13 in thirteen items, 98 final captures in light and dark, local check and release scripts, bundles, docs; the final verification is in `docs/PROGRESS.md`) |
| 11 | v1.1: what competitors' users ask for (CLAUDE.md §4 J, goal in `docs/GOAL-2.md`) | done (J1 to J19 in fifteen parts, `docs/plans/M11.md`; captures, bench, check and release on the final code; the verification is in `docs/PROGRESS.md`; idle memory is on the 150 MB line, see there) |
| 13 | New engines: SQL Server, Oracle, Cassandra, Redis (the owner's request of 2026-11-28) | todo (feasibility and plan in `plans/M13.md`; nothing starts before the owner's answers listed there) |
| —  | Owner feedback of 2026-11-13: context menus and DBeaver parity (`plans/CTX.md`, `plans/PARITY-GAPS.md`) | done: CTX Parts 0 to 3 and PARITY-GAPS G1 to G17 are delivered; `DBEAVER-PARITY.md` has 330 rows done and 93 on the roadmap, none left as a gap; the debt of tests (G18) is closed except the rows `FEATURES.md` still marks "no test" |
| —  | Owner's test of 2026-11-13, afternoon (`CLAUDE.md` §3 items 1 to 13; `plans/M10.md` Parts 9 to 14) | built: one sidebar tree, dots instead of bars, plain-words connection errors, the server's databases and the default one first, secrets read once per run, user environments that tint the chrome, folder colours and icons, the app icon of the bare binary, tool wizards with local clients, the Tools submenu, foreign data wrappers and saved tasks, the main toolbar with isolation levels, the update check and verified install, the local checks and release scripts (`scripts/check.sh`, `scripts/release.sh`); decisions D-042 to D-050; the first look at the new screens produced the list of Part 15 |

## Implementation plans (owner request of 2026-11-12, CLAUDE.md §7 "Model budget")

`docs/plans/README.md` holds what every plan shares; `docs/plans/M5.md` to `M10.md` hold the remaining work
of each milestone, split into parts. The main session plans, reviews and commits; each part is implemented
by a subagent (`opus`, effort high; `sonnet` or `haiku` for mechanical work), at most two at once. If the
main session stops, the work continues from these files.

## Owner feedback of 2026-11-13 (spec commit `6100e4f`)

After testing a release build: (1) a double click or Enter on a table opens its data, as DBeaver; the
chevron and the arrow keys expand; a setting chooses data / structure / expand — `plans/CTX.md` Part 0, done; (2) context menus on every surface (sidebar, folders, connections, tab bar, editor, grids, status
bar), connection folders and drag and drop — `plans/CTX.md` Parts 1 to 3, all done; (3) DBeaver Community is the
primary reference: `docs/DBEAVER-PARITY.md` is built from its source and its gaps become plan parts —
`plans/PARITY.md`. GOAL criterion 2 requires both.

## How each feature is built

For every feature of §4, in this order:

1. Read how DBeaver Community and Beekeeper Studio do it, in the clones under `~/VM/refs/` (outside this
   repository). Rules, from CLAUDE.md §1:
   - DBeaver (Apache-2.0): its logic may be ported to Rust. A Kerno file that ports non-trivial DBeaver logic
     names the source file in a comment, and `THIRD_PARTY_NOTICES.md` lists DBeaver with its notice.
   - Beekeeper Studio (GPL-3.0): read for behaviour and UX only, then write from that understanding. No
     line-by-line translation. `src-commercial/` is never opened (the clone excludes it from the checkout).
   - Catalog queries are written from the engine documentation; the references are a completeness check.
2. Write the core logic test-first in `kerno-core` or the driver crate.
3. Build the view on `gpui-component` parts; add the GPUI UI test for the flow.
4. Run the release app against the `kerno-*` containers, capture the window, look at it, fix, recapture.
5. Add the row to `docs/FEATURES.md` (status, covering test, screenshot).

## Open points

- The reliability of the test suite: the rules are in `plans/README.md`, "Reliability of the suite". One test,
  `every_owner_of_a_session_closes_it_when_it_goes_away`, failed about once in forty full runs before the cancel
  fix (`a4bcda5`) and has not failed in the thirty-odd full runs since; it prints what it saw if it ever does.
- Nothing is open for either goal: the final verifications of `docs/GOAL.md` and of `docs/GOAL-2.md` (v1.1)
  are in `docs/PROGRESS.md`, each with what remains short of ideal. After v1.1 the main one is idle memory:
  149.9 MB at the median in `Kerno.app` against a target of 150, 152.1 MB for the bare binary; the 16 MB that
  could be returned needs a second `unsafe` call, the owner's decision (`docs/BENCH.md`).
- The checks run locally: `scripts/check.sh`, and `scripts/release.sh` for a release (criterion 8).

- `mysql` and `mysqldump` were thought missing: they are installed (Homebrew `mysql-client`, keg-only, not
  on `$PATH`); the backup tools find them in their fallback directories. Nothing to ask the owner.
- Done on 2026-11-13: `cargo deny check` is clean with no ignored advisory (russh built without its `rsa`
  feature; RSA key files and RSA-only host keys are refused by the built-in client, see DECISIONS D-013; the OpenSSH client of v1.1 handles both, D-056).
