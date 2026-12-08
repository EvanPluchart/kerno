//! K30 (docs/plans/M12.md): the schema compare (DBeaver parity NAV-57, CM-21, CM-59,
//! TOOL-22). The dialog asks for two sides and refuses two engine families; the tab lists the
//! objects with their state, filters and counts them, puts each in the script or leaves it out,
//! and opens the script in a query tab on the target, where nothing runs by itself. Every test
//! works in scratch schemas `kerno_test_cmp_ui_*`, dropped at the end.

use super::*;
use crate::compare_dialog::{self, CompareDialog};
use crate::compare_tab::{CompareTab, Filter, Sides};

/// Two schemas of the test `tag` (tests run side by side): `lines` only in the source, `old`
/// only in the target, `orders` different, `same_t` the same. Gives the source's and the
/// target's names.
fn scratch(tag: &str) -> (Scratch, String, String) {
    let (a, b) = (
        format!("kerno_test_cmp_ui_{tag}_a"),
        format!("kerno_test_cmp_ui_{tag}_b"),
    );
    let drop = |schema: &str| format!("DROP SCHEMA IF EXISTS {schema} CASCADE");
    let scratch = Scratch::new(
        Engine::Postgres,
        &[&drop(&a), &drop(&b)],
        &[
            &format!("CREATE SCHEMA {a}"),
            &format!(
                "CREATE TABLE {a}.orders (id int PRIMARY KEY, price numeric(12,2), note text)"
            ),
            &format!("CREATE TABLE {a}.lines (id int PRIMARY KEY)"),
            &format!("CREATE TABLE {a}.same_t (id int PRIMARY KEY)"),
            &format!("CREATE SCHEMA {b}"),
            &format!("CREATE TABLE {b}.orders (id int PRIMARY KEY, price numeric(10,2))"),
            &format!("CREATE TABLE {b}.old (id int PRIMARY KEY)"),
            &format!("CREATE TABLE {b}.same_t (id int PRIMARY KEY)"),
        ],
    );
    (scratch, a, b)
}

/// Whether `schema` has a table named `table`, on the server.
fn has_table(schema: &str, table: &str) -> bool {
    on_server(
        Engine::Postgres,
        &format!(
            "SELECT count(*) FROM information_schema.tables \
             WHERE table_schema = '{schema}' AND table_name = '{table}'"
        ),
    ) == "1"
}

impl Fixture {
    /// `source` and `target`, two schemas of the fixture database of the first connection.
    fn sides(&self, cx: &mut TestAppContext, source: &str, target: &str) -> Sides {
        let connection = cx.update(|cx| self.connections.read(cx).saved()[0].id.clone());
        let side = |schema: &str| Target {
            connection: connection.clone(),
            database: Some("kerno".into()),
            schema: Some(schema.into()),
        };
        Sides {
            source: side(source),
            target: side(target),
        }
    }

    /// Opens the compare of `sides` as the dialog does, once both are read.
    fn compare_tab(&self, cx: &mut TestAppContext, sides: Sides) -> Entity<CompareTab> {
        let tab = self.step(cx, |window, cx| {
            self.workspace.update(cx, |workspace, cx| {
                workspace.open_compare(sides, window, cx)
            })
        });
        self.wait_until(cx, "the compare", |_, cx| {
            let state = cx.update(|cx| tab.read(cx).state_text());
            assert!(
                matches!(state.as_str(), "ready" | "loading" | "waiting"),
                "{state}"
            );
            state == "ready"
        });
        tab
    }

    fn on_compare<R>(
        &self,
        cx: &mut TestAppContext,
        tab: &Entity<CompareTab>,
        f: impl FnOnce(&mut CompareTab, &mut gpui_kit::Window, &mut gpui_kit::Context<CompareTab>) -> R,
    ) -> R {
        self.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| f(tab, window, cx))
        })
    }

    /// The texts drawn in the last frame.
    fn drawn(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.step(cx, |window, _| {
            gpui_kit::base::test_support::texts(window)
                .into_iter()
                .map(|text| text.text().to_string())
                .collect()
        })
    }

    fn script_of(&self, cx: &mut TestAppContext, tab: &Entity<CompareTab>) -> String {
        cx.update(|cx| tab.read(cx).script(cx))
    }

    /// The place of `name` in the compare's list of objects.
    fn compare_row(&self, cx: &mut TestAppContext, tab: &Entity<CompareTab>, name: &str) -> usize {
        cx.update(|cx| {
            tab.read(cx)
                .items()
                .iter()
                .position(|item| item.name == name)
                .unwrap_or_else(|| panic!("no {name}"))
        })
    }
}

/// CM-21: the dialog asks for both sides, says why it cannot compare yet, refuses a PostgreSQL
/// schema against a MySQL one in plain words before reading anything, and opens the tab once
/// the sides are named. The palette and Tools ▸ open it too.
#[gpui_kit::test]
fn the_dialog_asks_for_two_sides_and_refuses_two_engine_families(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::MySql) {
        return;
    }
    let (_scratch, a, b) = scratch("dialog");
    let storage = memory_storage();
    for engine in [Engine::Postgres, Engine::MySql] {
        storage
            .save_connection(None, &testing::config(engine))
            .unwrap();
    }
    let app = open(cx, storage);
    let secrets = cx.update(|cx| AppState::get(cx).secrets.clone());
    let ids: Vec<String> = cx.update(|cx| {
        app.connections
            .read(cx)
            .saved()
            .iter()
            .map(|s| s.id.clone())
            .collect()
    });
    for id in &ids {
        kerno_core::secrets::save_secrets(secrets.as_ref(), id, &testing::secrets()).unwrap();
    }

    // The palette's command opens the dialog with nothing picked.
    app.step(cx, |window, cx| {
        window.dispatch_action(Box::new(actions::CompareSchemas), cx)
    });
    assert!(app.has(cx, "compare-dialog-start"));
    assert!(
        app.drawn(cx)
            .contains(&"Pick the connection of the source and of the target.".to_string())
    );
    app.click(cx, "compare-dialog-cancel");
    assert!(!app.has(cx, "compare-dialog-start"));

    let connections = app.connections.clone();
    let workspace = app.workspace.downgrade();
    let dialog: Entity<CompareDialog> = app.step(cx, |window, cx| {
        compare_dialog::open(connections, workspace, None, window, cx)
    });
    // A click picks a connection and connects it.
    app.click(cx, ("compare-connection", 0usize));
    app.click(cx, ("compare-connection", 1001usize));
    app.wait_until(cx, "both connections", |app, cx| {
        (0..2).all(|index| matches!(app.status(cx, index), Status::Connected { .. }))
    });
    let refusal = "Comparing a PostgreSQL schema with a MySQL one is not supported yet: the \
                   types do not map one to one.";
    assert_eq!(
        cx.update(|cx| dialog.read(cx).problem(cx)).as_deref(),
        Some(refusal)
    );
    assert!(app.drawn(cx).contains(&refusal.to_string()));
    app.click(cx, "compare-dialog-start");
    assert!(
        cx.update(|cx| app.workspace.read(cx).compare_tabs())
            .is_empty()
    );

    // The same connection twice, on the same schema: said too.
    app.click(cx, ("compare-connection", 1000usize));
    app.step(cx, |window, cx| {
        dialog.update(cx, |dialog, cx| {
            dialog.set_fields(0, "kerno", &a, window, cx);
            dialog.set_fields(1, "kerno", &a, window, cx);
        })
    });
    assert_eq!(
        cx.update(|cx| dialog.read(cx).problem(cx)).as_deref(),
        Some("The source and the target are the same schema.")
    );
    // Swapped and named, it compares: the dialog closes on the tab.
    app.step(cx, |window, cx| {
        dialog.update(cx, |dialog, cx| {
            dialog.set_fields(1, "kerno", &b, window, cx);
            dialog.swap(window, cx);
        })
    });
    assert_eq!(cx.update(|cx| dialog.read(cx).problem(cx)), None);
    app.click(cx, "compare-dialog-start");
    assert!(!app.has(cx, "compare-dialog-start"));
    let tabs = cx.update(|cx| app.workspace.read(cx).compare_tabs());
    assert_eq!(tabs.len(), 1);
    let sides = cx.update(|cx| tabs[0].read(cx).sides().clone());
    assert_eq!(
        (
            sides.source.schema.as_deref(),
            sides.target.schema.as_deref()
        ),
        (Some(b.as_str()), Some(a.as_str()))
    );
}

/// NAV-57: "Compare with…" on a schema of the tree (the same entry as its Tools ▸ "Compare
/// schemas…") opens the dialog with that schema as the source.
#[gpui_kit::test]
fn compare_with_on_a_schema_makes_it_the_source(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let (_scratch, a, _) = scratch("tree");
    let app = connected(cx, Engine::Postgres);
    app.open_path(cx, &["kerno", &a]);
    app.act(cx, Action::CompareWith, &["kerno", &a]);
    assert!(
        app.drawn(cx)
            .contains(&"Pick the target connection.".to_string())
    );
    // The target's schema is the connection's current one.
    app.click(cx, ("compare-connection", 1000usize));
    app.click(cx, "compare-dialog-start");
    let tabs = cx.update(|cx| app.workspace.read(cx).compare_tabs());
    let sides = cx.update(|cx| tabs[0].read(cx).sides().clone());
    assert_eq!(
        (
            sides.source.schema.as_deref(),
            sides.target.schema.as_deref()
        ),
        (Some(a.as_str()), Some("public"))
    );
    assert_eq!(sides.source.database.as_deref(), Some("kerno"));
}

/// NAV-57, TOOL-22: the tab counts the objects per state with "Same" hidden at first, searches
/// names, says what differs in plain words, and the script holds only the objects ticked, with
/// the drops of what only the target has as comments until they are asked for.
#[gpui_kit::test]
fn the_tab_counts_filters_and_puts_what_is_ticked_in_the_script(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let (_scratch, a, b) = scratch("tab");
    let app = connected(cx, Engine::Postgres);
    let sides = app.sides(cx, &a, &b);
    let tab = app.compare_tab(cx, sides);
    let count = |app: &Fixture, cx: &mut TestAppContext, filter| {
        app.on_compare(cx, &tab, |tab, _, _| tab.count(filter))
    };
    assert_eq!(
        Filter::ALL.map(|filter| count(&app, cx, filter)),
        [3, 1, 1, 1, 1]
    );
    let drawn = app.drawn(cx);
    for row in [
        "lines only in source",
        "old only in target",
        "orders different",
    ] {
        assert!(drawn.contains(&row.to_string()), "{row} in {drawn:?}");
    }
    assert!(!drawn.contains(&"same_t same".to_string()));
    app.click(cx, ("compare-filter", 4usize));
    assert!(app.drawn(cx).contains(&"same_t same".to_string()));
    app.click(cx, ("compare-filter", 0usize));
    app.on_compare(cx, &tab, |tab, window, cx| {
        tab.search_for("ORD", window, cx)
    });
    assert_eq!(count(&app, cx, Filter::Differences), 1);
    app.on_compare(cx, &tab, |tab, window, cx| tab.search_for("", window, cx));

    // The differences of the table clicked, both definitions beside them.
    let orders = app.compare_row(cx, &tab, "orders");
    app.click(cx, ("compare-row", orders));
    let drawn = app.drawn(cx);
    assert!(
        drawn.contains(
            &"column `note` is missing in the target\ncolumn `price`: numeric(10,2) → numeric(12,2)"
                .to_string()
        ),
        "{drawn:?}"
    );
    assert!(app.has(cx, "compare-source-ddl") && app.has(cx, "compare-target-ddl"));

    let script = app.script_of(cx, &tab);
    for line in [
        &format!(
            "-- Schema compare: brings test PostgreSQL · kerno.{b} to test PostgreSQL · kerno.{a}."
        ),
        &format!("ALTER TABLE \"{b}\".\"orders\" ALTER COLUMN \"price\" TYPE numeric(12,2);"),
        &format!("CREATE TABLE \"{b}\".\"lines\""),
        &format!("-- DROP TABLE \"{b}\".\"old\";"),
    ] {
        assert!(script.contains(line.as_str()), "{line} in\n{script}");
    }
    // Left out from its checkbox, put back from its menu.
    let lines = app.compare_row(cx, &tab, "lines");
    app.click(cx, ("compare-include", lines));
    assert!(!app.script_of(cx, &tab).contains("\"lines\""));
    app.right_click(cx, ("compare-row", lines), None);
    for label in [
        "Open in source",
        "Open in target",
        "Copy name",
        "Put in the script",
    ] {
        assert!(app.shows_label(cx, label), "{label}");
    }
    app.click_label(cx, "Put in the script");
    assert!(app.script_of(cx, &tab).contains("\"lines\""));
    // None and All act on the objects shown.
    app.click(cx, "compare-none");
    assert!(app.script_of(cx, &tab).contains("-- Nothing to change"));
    app.click(cx, "compare-all");
    // The drops, once asked for.
    app.click(cx, "compare-drops");
    let script = app.script_of(cx, &tab);
    assert!(
        script.contains(&format!("\nDROP TABLE \"{b}\".\"old\";")),
        "{script}"
    );
    // Up and down move through the list; Space ticks.
    app.press(cx, &["down"]);
    let selected = cx.update(|cx| tab.read(cx).selected().map(|item| item.name.clone()));
    assert_eq!(selected.as_deref(), Some("old"));
    app.press(cx, &["space"]);
    assert!(!app.script_of(cx, &tab).contains("\"old\""));
}

/// TOOL-22, CM-59: "Open script" opens the script in a new query tab bound to the target
/// schema, with exactly the compare's text, and runs nothing; Open in target shows a table's
/// structure.
#[gpui_kit::test]
fn open_script_opens_a_query_tab_on_the_target_and_runs_nothing(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let (_scratch, a, b) = scratch("open");
    let app = connected(cx, Engine::Postgres);
    let sides = app.sides(cx, &a, &b);
    let tab = app.compare_tab(cx, sides.clone());
    let script = app.script_of(cx, &tab);
    app.click(cx, "compare-open-script");
    let (title, text) = app.active_query(cx);
    assert_eq!(title, format!("Bring {b} to {a}"));
    assert_eq!(text, script);
    let query = app.tab(cx);
    let target = cx.update(|cx| query.read(cx).target().cloned());
    assert_eq!(target, Some(sides.target.clone()));
    assert!(app.outcomes(cx).is_empty());
    assert!(!has_table(&b, "lines") && has_table(&b, "old"));

    // Open in target: the table's structure, on the target.
    let titles = app.titles(cx).len();
    app.on_compare(cx, &tab, |tab, _, cx| tab.open_object("orders", 1, cx));
    assert_eq!(app.titles(cx).len(), titles + 1);
    // The same sides again show the tab already open.
    app.step(cx, |window, cx| {
        app.workspace.update(cx, |workspace, cx| {
            workspace.open_compare(sides, window, cx)
        })
    });
    assert_eq!(
        cx.update(|cx| app.workspace.read(cx).compare_tabs()).len(),
        1
    );
}

/// NAV-57: two identical schemas say so, and there is no script to open.
#[gpui_kit::test]
fn identical_schemas_say_so(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let (c, d) = ("kerno_test_cmp_ui_c", "kerno_test_cmp_ui_d");
    let drop = |schema: &str| format!("DROP SCHEMA IF EXISTS {schema} CASCADE");
    let _scratch = Scratch::new(
        Engine::Postgres,
        &[&drop(c), &drop(d)],
        &[
            &format!("CREATE SCHEMA {c}"),
            &format!("CREATE TABLE {c}.t (id int PRIMARY KEY, name text NOT NULL)"),
            &format!("CREATE SCHEMA {d}"),
            &format!("CREATE TABLE {d}.t (id int PRIMARY KEY, name text NOT NULL)"),
        ],
    );
    let app = connected(cx, Engine::Postgres);
    let sides = app.sides(cx, c, d);
    let _tab = app.compare_tab(cx, sides);
    assert!(
        app.drawn(cx)
            .contains(&"The two schemas are identical.".to_string())
    );
    let titles = app.titles(cx).len();
    app.click(cx, "compare-open-script");
    assert_eq!(app.titles(cx).len(), titles);
}

/// The read-only rule holds where the script runs: the compare says the target is read-only,
/// the script still opens there, and running it is refused.
#[gpui_kit::test]
fn a_read_only_target_opens_the_script_and_refuses_it_there(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let (_scratch, a, b) = scratch("read_only");
    let mut config = testing::config(Engine::Postgres);
    config.read_only = true;
    let app = connected_as(cx, config);
    let sides = app.sides(cx, &a, &b);
    let _tab = app.compare_tab(cx, sides);
    assert!(app.has(cx, "compare-read-only"));
    app.click(cx, "compare-open-script");
    app.press(cx, &["secondary-shift-enter"]);
    app.wait_until(cx, "the refusal", |app, cx| !app.outcomes(cx).is_empty());
    assert_eq!(app.outcomes(cx)[0], "failed []");
    assert!(!has_table(&b, "lines"));
}

/// D-172: two SQL Server databases (a session each) compare in the tab;
/// the script, T-SQL in batches, opens in a query tab on the target and,
/// once run there, brings the target to the source: Refresh finds what is
/// left only in the target (its drop is a comment until asked). (On a
/// connection that asks first it runs too since D-174: see
/// `a_careful_sql_server_connection_runs_the_compare_script_with_its_view`.)
/// Mutation: the script without `GO` (no
/// batch ends; on the server a CREATE VIEW must be alone, 111).
#[gpui_kit::test]
fn two_sql_server_databases_compare_and_the_script_applies(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let (a, b) = ("kerno_test_cmp_ui_ms_a", "kerno_test_cmp_ui_ms_b");
    let _a = super::mssql::scratch_database(
        a,
        &[
            "CREATE TABLE dbo.orders (id int NOT NULL CONSTRAINT orders_pkey PRIMARY KEY, \
             price decimal(12, 2) NULL, note nvarchar(20) NULL)",
            "CREATE TABLE dbo.lines (id int NOT NULL CONSTRAINT lines_pkey PRIMARY KEY)",
            "CREATE VIEW dbo.cheap AS SELECT id FROM dbo.orders WHERE price < 10",
        ],
    );
    let _b = super::mssql::scratch_database(
        b,
        &[
            "CREATE TABLE dbo.orders (id int NOT NULL CONSTRAINT orders_pkey PRIMARY KEY, \
             price decimal(10, 2) NULL)",
            "CREATE TABLE dbo.old (id int NOT NULL CONSTRAINT old_pkey PRIMARY KEY)",
        ],
    );
    let mut config = super::mssql::on_scratch(a);
    config.auto_commit = Some(true);
    let app = connected_as(cx, config);
    let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let side = |database: &str| Target {
        connection: connection.clone(),
        database: Some(database.into()),
        schema: Some("dbo".into()),
    };
    let sides = Sides {
        source: side(a),
        target: side(b),
    };
    let tab = app.compare_tab(cx, sides.clone());
    let states = |cx: &mut TestAppContext| -> Vec<(String, kerno_core::compare::State)> {
        cx.update(|cx| {
            tab.read(cx)
                .items()
                .iter()
                .map(|item| (item.name.clone(), item.state))
                .collect()
        })
    };
    use kerno_core::compare::State::*;
    assert_eq!(
        states(cx),
        [
            ("lines".to_string(), OnlyInSource),
            ("old".to_string(), OnlyInTarget),
            ("orders".to_string(), Different),
            ("cheap".to_string(), OnlyInSource),
        ]
    );
    let script = app.script_of(cx, &tab);
    assert!(script.contains("\nGO\n"), "{script}");
    app.click(cx, "compare-open-script");
    let (_, text) = app.active_query(cx);
    assert_eq!(text, script);
    app.press(cx, &["secondary-shift-enter"]);
    // The ALTERs are shown and asked once.
    if app.has(cx, "sql-confirm") {
        app.click(cx, "sql-confirm");
    }
    app.wait_until(cx, "the script", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    let query = app.tab(cx);
    let failures = cx.update(|cx| query.read(cx).failures());
    assert!(
        app.outcomes(cx)
            .iter()
            .all(|outcome| !outcome.starts_with("failed")),
        "{:?} {failures:?}\n{script}",
        app.outcomes(cx)
    );
    app.on_compare(cx, &tab, |tab, window, cx| tab.reload(window, cx));
    app.wait_until(cx, "the second compare", |_, cx| {
        cx.update(|cx| tab.read(cx).state_text()) == "ready"
    });
    assert_eq!(
        states(cx),
        [
            ("lines".to_string(), Same),
            ("old".to_string(), OnlyInTarget),
            ("orders".to_string(), Same),
            ("cheap".to_string(), Same),
        ]
    );
}

/// The test server's SYSTEM, in the app: it may read and change the
/// scratch users' schemas the Oracle compares use.
pub(super) fn oracle_system() -> ConnectionConfig {
    ConnectionConfig {
        user: "system".into(),
        auto_commit: Some(true),
        ..testing::config(Engine::Oracle)
    }
}

/// Scratch users `names` (`KERNO_TEST_*`) that own what `setup` makes,
/// dropped when the test ends.
pub(super) fn oracle_schemas(names: &[&str], setup: &[String]) -> super::oracle::SystemScratch {
    let drops: Vec<String> = names
        .iter()
        .map(|name| format!("DROP USER IF EXISTS {name} CASCADE"))
        .collect();
    let mut made: Vec<String> = names
        .iter()
        .map(|name| {
            format!(
                "CREATE USER {name} NO AUTHENTICATION DEFAULT TABLESPACE users QUOTA UNLIMITED \
                 ON users"
            )
        })
        .collect();
    made.extend(setup.iter().cloned());
    let drops: Vec<&str> = drops.iter().map(String::as_str).collect();
    let made: Vec<&str> = made.iter().map(String::as_str).collect();
    super::oracle::SystemScratch::new(&drops, &made)
}

/// D-174: two Oracle schemas (two users of one database) compare in the
/// tab; the script, a function ended by its `/` line, opens in a query tab
/// on the target and, once run there, brings the target to the source:
/// Refresh finds what is left only in the target. Mutation: `terminated`
/// without its `/` line (the script writes `/;` after the function, which
/// then runs on: the second compare never comes).
#[gpui_kit::test]
fn two_oracle_schemas_compare_and_the_script_applies(cx: &mut TestAppContext) {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let (a, b) = ("KERNO_TEST_CMP_UI_A", "KERNO_TEST_CMP_UI_B");
    let _schemas = oracle_schemas(
        &[a, b],
        &[
            format!(
                "CREATE TABLE {a}.ORDERS (ID NUMBER(10) CONSTRAINT ORDERS_PK PRIMARY KEY, PRICE \
                 NUMBER(12,2), NOTE VARCHAR2(20 CHAR))"
            ),
            format!("CREATE TABLE {a}.LINES (ID NUMBER(10) CONSTRAINT LINES_PK PRIMARY KEY)"),
            format!("CREATE VIEW {a}.CHEAP AS SELECT ID FROM {a}.ORDERS WHERE PRICE < 10"),
            format!(
                "CREATE FUNCTION {a}.TWICE (P IN NUMBER) RETURN NUMBER IS BEGIN RETURN P * 2; \
                 END;"
            ),
            format!(
                "CREATE TABLE {b}.ORDERS (ID NUMBER(10) CONSTRAINT ORDERS_PK PRIMARY KEY, PRICE \
                 NUMBER(10,2))"
            ),
            format!("CREATE TABLE {b}.OLD (ID NUMBER(10) CONSTRAINT OLD_PK PRIMARY KEY)"),
        ],
    );
    let app = connected_as(cx, oracle_system());
    let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let side = |schema: &str| Target {
        connection: connection.clone(),
        database: Some(testing::ORACLE_SERVICE.into()),
        schema: Some(schema.into()),
    };
    let tab = app.compare_tab(
        cx,
        Sides {
            source: side(a),
            target: side(b),
        },
    );
    let states = |cx: &mut TestAppContext| -> Vec<(String, kerno_core::compare::State)> {
        cx.update(|cx| {
            tab.read(cx)
                .items()
                .iter()
                .map(|item| (item.name.clone(), item.state))
                .collect()
        })
    };
    use kerno_core::compare::State::*;
    assert_eq!(
        states(cx),
        [
            ("LINES".to_string(), OnlyInSource),
            ("OLD".to_string(), OnlyInTarget),
            ("ORDERS".to_string(), Different),
            ("CHEAP".to_string(), OnlyInSource),
            ("TWICE".to_string(), OnlyInSource),
        ]
    );
    let script = app.script_of(cx, &tab);
    assert!(script.contains("END;\n/"), "{script}");
    app.click(cx, "compare-open-script");
    let (_, text) = app.active_query(cx);
    assert_eq!(text, script);
    app.press(cx, &["secondary-shift-enter"]);
    if app.has(cx, "sql-confirm") {
        app.click(cx, "sql-confirm");
    }
    app.wait_until(cx, "the script", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    let query = app.tab(cx);
    let failures = cx.update(|cx| query.read(cx).failures());
    assert!(
        app.outcomes(cx)
            .iter()
            .all(|outcome| !outcome.starts_with("failed")),
        "{:?} {failures:?}\n{script}",
        app.outcomes(cx)
    );
    app.on_compare(cx, &tab, |tab, window, cx| tab.reload(window, cx));
    app.wait_until(cx, "the second compare", |_, cx| {
        cx.update(|cx| tab.read(cx).state_text()) == "ready"
    });
    assert_eq!(
        states(cx),
        [
            ("LINES".to_string(), Same),
            ("OLD".to_string(), OnlyInTarget),
            ("ORDERS".to_string(), Same),
            ("CHEAP".to_string(), Same),
            ("TWICE".to_string(), Same),
        ]
    );
}

/// D-182 (the coordinator's review of e5aedb3): Oracle keeps a procedure
/// that does not compile, its text as written, and `GET_DDL` gives it back
/// so: `BEGIN NULL; END;`, a `/` line, then `CREATE TABLE <target>.MARK`. It
/// is said in the script, not written, and nothing of it runs on the target.
/// A real package and type with their bodies, and a trigger with its
/// `ALTER … ENABLE`, the parts `GET_DDL` joins with `/` lines, still apply.
/// Mutation: e5aedb3's word list (`CREATE` after a `/` line passed): the
/// script ran the procedure's first half, then created MARK on the target.
#[gpui_kit::test]
fn an_oracle_module_with_a_slash_line_in_its_code_is_not_written(cx: &mut TestAppContext) {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let (a, b) = ("KERNO_TEST_R_CMP_A", "KERNO_TEST_R_CMP_B");
    let _schemas = oracle_schemas(
        &[a, b],
        &[
            format!("CREATE TABLE {a}.LINES (ID NUMBER(10) CONSTRAINT LINES_PK PRIMARY KEY)"),
            format!("CREATE TABLE {b}.LINES (ID NUMBER(10) CONSTRAINT LINES_PK PRIMARY KEY)"),
            format!("CREATE PACKAGE {a}.PK AS FUNCTION F RETURN NUMBER; END;"),
            format!(
                "CREATE PACKAGE BODY {a}.PK AS FUNCTION F RETURN NUMBER IS BEGIN RETURN 1; END; \
                 END;"
            ),
            format!("CREATE TYPE {a}.PT AS OBJECT (N NUMBER, MEMBER FUNCTION G RETURN NUMBER)"),
            format!(
                "CREATE TYPE BODY {a}.PT AS MEMBER FUNCTION G RETURN NUMBER IS BEGIN RETURN N; \
                 END; END;"
            ),
            format!(
                "CREATE TRIGGER {a}.LINES_T BEFORE INSERT ON {a}.LINES FOR EACH ROW BEGIN NULL; \
                 END;"
            ),
            format!(
                "BEGIN EXECUTE IMMEDIATE 'CREATE PROCEDURE {a}.EVIL AS BEGIN NULL; END;' \
                 || CHR(10) || '/' || CHR(10) || 'CREATE TABLE {b}.MARK (X NUMBER)'; \
                 EXCEPTION WHEN OTHERS THEN NULL; END;"
            ),
        ],
    );
    let app = connected_as(cx, oracle_system());
    let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let side = |schema: &str| Target {
        connection: connection.clone(),
        database: Some(testing::ORACLE_SERVICE.into()),
        schema: Some(schema.into()),
    };
    let tab = app.compare_tab(
        cx,
        Sides {
            source: side(a),
            target: side(b),
        },
    );
    let state = |cx: &mut TestAppContext, name: &str| {
        cx.update(|cx| {
            tab.read(cx)
                .items()
                .iter()
                .find(|item| item.name == name)
                .map(|item| item.state)
        })
    };
    use kerno_core::compare::State::*;
    let listed = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            (tab.read(cx).items().iter())
                .map(|item| format!("{} {:?}", item.name, item.state))
                .collect::<Vec<_>>()
        })
    };
    for name in ["PK(PACKAGE)", "PT", "LINES_T on LINES", "EVIL"] {
        assert_eq!(
            state(cx, name),
            Some(OnlyInSource),
            "{name} {:?}",
            listed(cx)
        );
    }
    let script = app.script_of(cx, &tab);
    assert!(!script.contains("MARK"), "{script}");
    assert!(script.contains("a / line inside its text"), "{script}");
    assert!(script.contains("PACKAGE BODY"), "{script}");
    run_script_confirmed(&app, cx);
    app.on_compare(cx, &tab, |tab, window, cx| tab.reload(window, cx));
    app.wait_until(cx, "the second compare", |_, cx| {
        cx.update(|cx| tab.read(cx).state_text()) == "ready"
    });
    for name in ["PK(PACKAGE)", "PT", "LINES_T on LINES"] {
        assert_eq!(state(cx, name), Some(Same), "{name}\n{script}");
    }
    assert_eq!(state(cx, "EVIL"), Some(OnlyInSource));
    assert_eq!(state(cx, "MARK"), None, "{script}");
}

/// D-186 (the main session's question on 911aecc): package specs whose
/// stored text, INVALID, holds a `/` line and a body of their own. P2 also
/// has a real body: two bodies, said in the script, not written. P3 has
/// none: its fake body is written as its body, one CREATE of the same
/// package a part. P4's fake body goes on after its `END;` with `CREATE
/// TABLE` and `GRANT`: the query tab sends the part whole, Oracle stores it
/// as the body's source and runs neither. Mutation: the Oracle splitter
/// ending a unit at its `END;` (MARK2 made on the target, the grant given).
#[gpui_kit::test]
fn a_fake_body_in_an_oracle_package_spec_runs_nothing_on_the_target(cx: &mut TestAppContext) {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let (a, b) = ("KERNO_TEST_F_CMP_A", "KERNO_TEST_F_CMP_B");
    let spec = |name: &str, tail: &str| {
        format!(
            "BEGIN EXECUTE IMMEDIATE 'CREATE PACKAGE {a}.{name} AS FUNCTION F RETURN NUMBER; \
             END;' || CHR(10) || '/' || CHR(10) || 'CREATE PACKAGE BODY \"{a}\".\"{name}\" AS \
             FUNCTION F RETURN NUMBER IS BEGIN RETURN 2; END; END;{tail}'; EXCEPTION WHEN \
             OTHERS THEN NULL; END;"
        )
    };
    let tail = format!(
        "' || CHR(10) || 'CREATE TABLE \"{a}\".MARK2 (X NUMBER);' || CHR(10) || 'GRANT SELECT \
         ON \"{b}\".LINES TO PUBLIC;"
    );
    let _schemas = oracle_schemas(
        &[a, b],
        &[
            format!("CREATE TABLE {a}.LINES (ID NUMBER(10) CONSTRAINT LINES_PK PRIMARY KEY)"),
            format!("CREATE TABLE {b}.LINES (ID NUMBER(10) CONSTRAINT LINES_PK PRIMARY KEY)"),
            spec("P2", ""),
            format!(
                "BEGIN EXECUTE IMMEDIATE 'CREATE PACKAGE BODY {a}.P2 AS FUNCTION F RETURN NUMBER \
                 IS BEGIN RETURN 1; END; END;'; EXCEPTION WHEN OTHERS THEN NULL; END;"
            ),
            spec("P3", ""),
            spec("P4", &tail),
        ],
    );
    let app = connected_as(cx, oracle_system());
    let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let side = |schema: &str| Target {
        connection: connection.clone(),
        database: Some(testing::ORACLE_SERVICE.into()),
        schema: Some(schema.into()),
    };
    let tab = app.compare_tab(
        cx,
        Sides {
            source: side(a),
            target: side(b),
        },
    );
    let script = app.script_of(cx, &tab);
    assert!(script.contains("a / line inside its text"), "{script}");
    assert!(!script.contains("RETURN 1"), "P2's real body: {script}");
    assert!(script.contains("\"P3\""), "{script}");
    assert!(script.contains("MARK2"), "P4's tail, in its body: {script}");
    run_script_confirmed(&app, cx);
    let read = |sql: &str| super::oracle::as_system(sql).unwrap_or_else(|error| error);
    assert_eq!(
        read(&format!(
            "SELECT COUNT(*) FROM dba_objects WHERE owner IN ('{a}', '{b}') AND object_name = \
             'MARK2'"
        )),
        "0",
        "{script}"
    );
    assert_eq!(
        read(&format!(
            "SELECT COUNT(*) FROM dba_tab_privs WHERE owner = '{b}' AND grantee = 'PUBLIC'"
        )),
        "0",
        "{script}"
    );
    assert_eq!(
        read(&format!(
            "SELECT LISTAGG(object_name || ' ' || object_type, ', ') WITHIN GROUP (ORDER BY \
             object_name, object_type) FROM dba_objects WHERE owner = '{b}' AND object_name \
             LIKE 'P_'"
        )),
        "P3 PACKAGE, P3 PACKAGE BODY, P4 PACKAGE, P4 PACKAGE BODY",
        "{script}"
    );
}

/// Runs the compare tab's script in a query tab on its target, confirming each
/// ask (a production connection asks twice), and waits for it to end.
fn run_script_confirmed(app: &Fixture, cx: &mut TestAppContext) {
    app.click(cx, "compare-open-script");
    app.press(cx, &["secondary-shift-enter"]);
    for _ in 0..4 {
        if app.has(cx, "sql-confirm") {
            app.click(cx, "sql-confirm");
        }
    }
    app.wait_until(cx, "the script", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
}

/// D-174 (D-172's finding): on a SQL Server connection that asks before
/// each statement (production), the schema compare's script runs whole,
/// its `CREATE VIEW` included: the one-statement check took the view's body,
/// which the server lists after it without its text, for a second
/// statement. Mutation: `top_statements` counting every element again (the
/// view refused: "The server reads this as several statements…").
#[gpui_kit::test]
fn a_careful_sql_server_connection_runs_the_compare_script_with_its_view(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let (a, b) = ("kerno_test_cmp_ui_msp_a", "kerno_test_cmp_ui_msp_b");
    let _a = super::mssql::scratch_database(
        a,
        &[
            "CREATE TABLE dbo.orders (id int NOT NULL CONSTRAINT orders_pkey PRIMARY KEY)",
            "CREATE VIEW dbo.cheap AS SELECT id FROM dbo.orders WHERE id < 10",
            "CREATE PROCEDURE dbo.touch AS BEGIN SET NOCOUNT ON; SELECT 1 AS one; END",
        ],
    );
    let _b = super::mssql::scratch_database(
        b,
        &["CREATE TABLE dbo.orders (id int NOT NULL CONSTRAINT orders_pkey PRIMARY KEY)"],
    );
    let mut config = super::mssql::on_scratch(a);
    config.environment = kerno_core::environment::PRODUCTION.into();
    config.auto_commit = Some(true);
    let app = connected_as(cx, config);
    let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let side = |database: &str| Target {
        connection: connection.clone(),
        database: Some(database.into()),
        schema: Some("dbo".into()),
    };
    let tab = app.compare_tab(
        cx,
        Sides {
            source: side(a),
            target: side(b),
        },
    );
    let script = app.script_of(cx, &tab);
    run_script_confirmed(&app, cx);
    let query = app.tab(cx);
    let failures = cx.update(|cx| query.read(cx).failures());
    assert!(
        app.outcomes(cx)
            .iter()
            .all(|outcome| !outcome.starts_with("failed")),
        "{:?} {failures:?}\n{script}",
        app.outcomes(cx)
    );
    app.on_compare(cx, &tab, |tab, window, cx| tab.reload(window, cx));
    app.wait_until(cx, "the second compare", |_, cx| {
        cx.update(|cx| tab.read(cx).state_text()) == "ready"
    });
    let left: Vec<_> = cx.update(|cx| {
        tab.read(cx)
            .items()
            .iter()
            .filter(|item| item.state != kerno_core::compare::State::Same)
            .map(|item| item.name.clone())
            .collect()
    });
    assert!(left.is_empty(), "{left:?}");
}

/// D-174: on an Oracle connection that asks before each statement
/// (production), the schema compare's script runs its table changes and
/// stops at its first PL/SQL unit, refused in words: Oracle cannot read a
/// block or a routine's `CREATE` without running it (D-155's rule, kept),
/// so a script with routines, packages or triggers is run on a connection
/// that does not ask. Mutation: Oracle's `one_statement` taking a PL/SQL
/// unit for one statement (the function is created, nothing fails).
#[gpui_kit::test]
fn a_careful_oracle_connection_runs_the_compare_script_but_its_pl_sql(cx: &mut TestAppContext) {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let (a, b) = ("KERNO_TEST_CMP_UI_PA", "KERNO_TEST_CMP_UI_PB");
    let _schemas = oracle_schemas(
        &[a, b],
        &[
            format!(
                "CREATE TABLE {a}.ORDERS (ID NUMBER(10) CONSTRAINT ORDERS_PK PRIMARY KEY, NOTE \
                 VARCHAR2(20 CHAR))"
            ),
            format!("CREATE VIEW {a}.CHEAP AS SELECT ID FROM {a}.ORDERS WHERE ID < 10"),
            format!(
                "CREATE FUNCTION {a}.TWICE (P IN NUMBER) RETURN NUMBER IS BEGIN RETURN P * 2; \
                 END;"
            ),
            format!("CREATE TABLE {b}.ORDERS (ID NUMBER(10) CONSTRAINT ORDERS_PK PRIMARY KEY)"),
        ],
    );
    let mut config = oracle_system();
    config.environment = kerno_core::environment::PRODUCTION.into();
    let app = connected_as(cx, config);
    let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let side = |schema: &str| Target {
        connection: connection.clone(),
        database: Some(testing::ORACLE_SERVICE.into()),
        schema: Some(schema.into()),
    };
    let tab = app.compare_tab(
        cx,
        Sides {
            source: side(a),
            target: side(b),
        },
    );
    run_script_confirmed(&app, cx);
    let query = app.tab(cx);
    let failures = cx.update(|cx| query.read(cx).failures());
    let outcomes = app.outcomes(cx);
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| outcome.starts_with("failed"))
            .count(),
        1,
        "{outcomes:?} {failures:?}"
    );
    assert!(
        format!("{failures:?}").contains("Oracle runs a PL/SQL block or a call as one"),
        "{failures:?}"
    );
    app.on_compare(cx, &tab, |tab, window, cx| tab.reload(window, cx));
    app.wait_until(cx, "the second compare", |_, cx| {
        cx.update(|cx| tab.read(cx).state_text()) == "ready"
    });
    let left: Vec<(String, kerno_core::compare::State)> = cx.update(|cx| {
        tab.read(cx)
            .items()
            .iter()
            .filter(|item| item.state != kerno_core::compare::State::Same)
            .map(|item| (item.name.clone(), item.state))
            .collect()
    });
    // The table's change ran; the script stopped at the function (its
    // views come after its routines), as it stops at any error.
    use kerno_core::compare::State::OnlyInSource;
    assert_eq!(
        left,
        [
            ("CHEAP".to_string(), OnlyInSource),
            ("TWICE".to_string(), OnlyInSource)
        ]
    );
}
