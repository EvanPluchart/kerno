//! SQL Server in the app, as a preview (K88 S4, D-158): the dialog, the
//! tree, queries, plans, edits, structure and the admin tab, against
//! `kerno-mssql` (`scripts/test-env.sh up --mssql`); each test skips with
//! its `SKIPPED` line when the container is down. Scratch objects live in
//! `kerno_test_*` databases, dropped by the test that made them.

use super::tool_wizards::paints;
use super::*;
use crate::connections::manager::LoginRights;

/// The test server's login that may only read `kerno` (01_setup.sql).
const READER: &str = "kerno_reader";

/// The plan's acceptance 1: SQL Server's card says Preview; the dialog has
/// the instance field (filled from `host\INSTANCE`), the TLS words of
/// D-154 and the read-only limit; the database list is the server's; the
/// test names SQL Server; saving and connecting opens the tree on the
/// login's database. Mutations: `Engine::ALL` without SQL Server (no
/// card), `split_instance` not called (the host keeps `\SQLEXPRESS`), the
/// read-only sentence not drawn.
#[gpui_kit::test]
fn a_sql_server_connection_is_made_tested_and_opened(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let app = open(cx, memory_storage());
    app.press(cx, &["secondary-n"]);
    assert!(app.has(cx, "engine-preview-sqlserver"), "marked Preview");
    assert!(!app.has(cx, "engine-preview-postgres"));
    app.click(cx, "engine-sqlserver");
    assert!(app.has(cx, "conn-instance"));
    assert!(paints(
        &app,
        cx,
        "Windows authentication and Kerberos are not available"
    ));

    // `host\INSTANCE` typed in Host is split into the two fields.
    app.click(cx, "conn-host");
    app.press(cx, &["secondary-a", "backspace"]);
    app.type_text(cx, "127.0.0.1\\SQLEXPRESS");
    // A port other than 1433 is the instance's own: SQL Browser is not
    // asked (the test server has none), the name is kept.
    for (field, text) in [
        ("conn-port", testing::port(Engine::SqlServer).to_string()),
        ("conn-user", "kerno".to_string()),
        ("conn-password", testing::DB_PASSWORD.to_string()),
    ] {
        app.click(cx, field);
        app.press(cx, &["secondary-a", "backspace"]);
        app.type_text(cx, &text);
    }

    // Read-only: the limit of a server without read-only sessions.
    assert!(!app.has(cx, "conn-read-only-limit"));
    app.click(cx, "conn-read-only");
    assert!(app.has(cx, "conn-read-only-limit"));
    assert!(paints(&app, cx, "SQL Server has no read-only session"));

    // The TLS tab says what SQL Server's driver does with each level.
    app.click_label(cx, "SSL / TLS");
    assert!(paints(&app, cx, "holds one certificate"));
    app.click_label(cx, "verify-ca");
    assert!(paints(&app, cx, "verify-ca is verify-full here"));
    app.click_label(cx, "disable");
    assert!(paints(&app, cx, "is sent unencrypted"));
    app.click_label(cx, "General");

    // The Database field lists the server's databases.
    app.click(cx, "conn-database-load");
    app.wait_until(cx, "the server's databases", |app, cx| {
        app.has(cx, "conn-database-list")
    });
    app.click(cx, "conn-database-list");
    assert!(menu_entry(&app, cx, "kerno").is_some());
    app.press(cx, &["escape"]);

    app.click(cx, "conn-test");
    app.wait_until(cx, "the test", |app, cx| {
        assert!(!app.has(cx, "conn-test-failed"), "the test failed");
        app.has(cx, "conn-test-passed")
    });
    assert!(paints(&app, cx, "SQL Server"));
    app.click(cx, "conn-save-connect");
    app.wait_until(cx, "the connection", |app, cx| {
        let listed = cx.update(|cx| !app.connections.read(cx).saved().is_empty());
        listed && matches!(app.status(cx, 0), Status::Connected { .. })
    });
    let stored = app.storage.connections().unwrap();
    assert_eq!(stored[0].config.engine, Engine::SqlServer);
    assert!(stored[0].config.read_only);
    assert_eq!(stored[0].config.host, "127.0.0.1");
    assert_eq!(
        stored[0].config.options.get("instance").map(String::as_str),
        Some("SQLEXPRESS")
    );
    // The login's database first, marked; the others under it, closed.
    app.wait_until(cx, "the databases", |app, cx| app.tree(cx).len() > 1);
    assert_eq!(app.tree(cx)[0].trim(), "kerno", "{:#?}", app.tree(cx));
    // The `kerno` login owns its database: the careful connection says so
    // once.
    app.wait_until(cx, "the warning about the login", |app, cx| {
        notification_count(app, cx) == 1
    });
    assert_eq!(
        writes_because(&app, cx).as_deref(),
        Some("is a member of db_owner")
    );
}

/// What the check of the first connection's login found (D-158).
fn writes_because(app: &Fixture, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| {
        let connections = app.connections.read(cx);
        let id = &connections.saved()[0].id;
        match connections.login_rights(id, None)? {
            LoginRights::Writes(right) => Some(right.clone()),
            LoginRights::Unknown => Some("unknown".into()),
        }
    })
}

/// Read-only, honestly (D-158): a careful connection reads the login's
/// rights at connect; the `kerno` login (it owns its database) is warned
/// about once, the login that may only read is not; a connection that is
/// not careful reads nothing. Mutations: `check_rights` not called (no
/// warning for `kerno`), the query's `db_owner` line removed (no warning),
/// `rights_said` not set (a second warning after a reconnect), the rights
/// kept when the connection is saved again (the reader still warned about).
#[gpui_kit::test]
fn a_careful_connection_says_when_its_login_can_write(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let careful = ConnectionConfig {
        read_only: true,
        ..testing::config(Engine::SqlServer)
    };
    let app = connected_as(cx, careful.clone());
    app.wait_until(cx, "the warning", |app, cx| {
        notification_count(app, cx) == 1
    });
    assert_eq!(
        writes_because(&app, cx).as_deref(),
        Some("is a member of db_owner")
    );
    // The status bar keeps saying it once the notice is gone.
    app.press(cx, &["secondary-t"]);
    assert!(
        app.status_says(cx, "read-only, but the login can write"),
        "{:?}",
        app.status_bar(cx)
    );
    // A reconnection does not say it again.
    let id = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    app.step(cx, |_, cx| {
        app.connections
            .update(cx, |connections, cx| connections.disconnect(&id, cx))
    });
    let before = notification_count(&app, cx);
    app.step(cx, |_, cx| {
        app.connections
            .update(cx, |connections, cx| connections.connect(&id, cx))
    });
    app.wait_until(cx, "the connection", |app, cx| {
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
    std::thread::sleep(Duration::from_millis(800));
    cx.run_until_parked();
    assert!(notification_count(&app, cx) <= before);

    // The connection edited to the login that may only read: read again,
    // nothing kept from the other login.
    app.step(cx, |_, cx| {
        app.connections
            .update(cx, |connections, cx| connections.disconnect(&id, cx))
    });
    let edited = ConnectionConfig {
        user: READER.into(),
        ..careful.clone()
    };
    app.step(cx, |_, cx| {
        app.connections.update(cx, |connections, cx| {
            connections.save(Some(id.clone()), edited, testing::secrets(), None, true, cx)
        })
    });
    app.wait_until(cx, "the reader's connection", |app, cx| {
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
    std::thread::sleep(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(writes_because(&app, cx), None);
    assert!(
        app.status_bar(cx).contains(&"read-only".to_string()),
        "{:?}",
        app.status_bar(cx)
    );

    // The login that may only read: nothing to say.
    let reader = connected_as(
        cx,
        ConnectionConfig {
            user: READER.into(),
            ..careful
        },
    );
    std::thread::sleep(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(notification_count(&reader, cx), 0);
    assert_eq!(writes_because(&reader, cx), None);
    reader.press(cx, &["secondary-t"]);
    assert!(
        reader.status_bar(cx).contains(&"read-only".to_string()),
        "{:?}",
        reader.status_bar(cx)
    );

    // Production asks twice before a write: careful too.
    let production = connected_as(
        cx,
        ConnectionConfig {
            environment: "production".into(),
            ..testing::config(Engine::SqlServer)
        },
    );
    production.wait_until(cx, "the warning", |app, cx| {
        notification_count(app, cx) == 1
    });
    // A local connection reads nothing.
    let local = connected(cx, Engine::SqlServer);
    std::thread::sleep(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(notification_count(&local, cx), 0);
}

/// The plan's acceptance 3: a running `WAITFOR` is cancelled within
/// seconds, the tab says so, the messages say what went with the old
/// connection (D-154: tiberius-ng cannot reuse it), and the session runs
/// the next statement. A run with `PRINT` gets one message saying that
/// `PRINT` is not shown yet. Mutations: `unshown_messages` answering `None`
/// (no message), the note pushed for every statement (two).
#[gpui_kit::test]
fn a_running_query_is_cancelled(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let app = connected(cx, Engine::SqlServer);
    app.run_in_new_tab(cx, "WAITFOR DELAY '00:01:07'", "secondary-enter");
    app.wait_until(cx, "the statement to start", |app, cx| {
        app.running(cx) && running_on_server(Engine::SqlServer, "00:01:07")
    });
    let started = std::time::Instant::now();
    app.press(cx, &["secondary-."]);
    app.wait_until(cx, "the cancellation", |app, cx| !app.running(cx));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(app.outcomes(cx), ["cancelled"]);
    let tab = app.tab(cx);
    let messages = cx.update(|cx| tab.read(cx).messages());
    assert!(
        messages
            .iter()
            .any(|message| message.contains("new connection")),
        "{messages:?}"
    );
    app.run_in_new_tab(cx, "SELECT 7 AS seven", "secondary-enter");
    app.wait_until(cx, "the next statement", |app, cx| {
        app.outcomes(cx) == ["1 rows"]
    });
    let tab = app.tab(cx);
    assert!(
        cx.update(|cx| tab.read(cx).messages()).is_empty(),
        "no PRINT, no note"
    );

    // A `PRINT` shows nothing: its run's messages say why, once.
    app.run_in_new_tab(cx, "PRINT 'hello';\nPRINT 'again'", "secondary-shift-enter");
    app.wait_until(cx, "the print", |app, cx| {
        !app.running(cx) && app.outcomes(cx).len() == 2
    });
    let tab = app.tab(cx);
    let messages = cx.update(|cx| tab.read(cx).messages());
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("PRINT messages"), "{messages:?}");
    assert!(app.status_says(cx, "1 message"), "{:?}", app.status_bar(cx));
}

/// D-158, on every engine: a Stop pressed as soon as a statement was asked
/// for, before it reached the server, stops it (it is not left to run its
/// four seconds while the tab says cancelled). Mutation: the tab's
/// `stop_flag` never asked.
#[gpui_kit::test]
fn a_stop_pressed_before_the_statement_starts_stops_it(cx: &mut TestAppContext) {
    for (engine, slow) in [
        (Engine::SqlServer, "WAITFOR DELAY '00:00:04'"),
        (Engine::Postgres, "select pg_sleep(4)"),
        (Engine::MySql, "select sleep(4)"),
        (Engine::MariaDb, "select sleep(4)"),
    ] {
        if !testing::available(engine) {
            continue;
        }
        let app = connected(cx, engine);
        app.press(cx, &["secondary-t"]);
        app.type_text(cx, slow);
        let started = std::time::Instant::now();
        app.press(cx, &["secondary-enter"]);
        app.press(cx, &["secondary-."]);
        app.wait_until(cx, "the end", |app, cx| {
            !app.running(cx) && !app.outcomes(cx).is_empty()
        });
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{engine:?}: {:?}",
            started.elapsed()
        );
        // MySQL's SLEEP ends early with its row when cancelled.
        assert_eq!(
            app.outcomes(cx).last().map(String::as_str),
            Some("cancelled"),
            "{engine:?}"
        );
        app.press(cx, &["secondary-a"]);
        app.type_text(cx, "select 5");
        app.press(cx, &["secondary-enter"]);
        app.wait_until(cx, "the next statement", |app, cx| {
            app.outcomes(cx) == ["1 rows"]
        });
    }
}

/// The review of D-158's Stop (D-160): on SQLite a Stop pressed at once
/// stops a long statement too; on PostgreSQL a Stop pressed after a run
/// ended does not cancel the next run, and a Stop during the second
/// statement of a script keeps the first one's rows and never sends the
/// third. Mutation: the tab's `stop_flag` kept asked from one run to the
/// next (the next run is cancelled).
#[gpui_kit::test]
fn a_stop_stops_its_own_run_and_nothing_after(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = super::sqlite::fixture_file(dir.path());
    let app = connected_as(cx, super::sqlite::file_config(&file));
    app.press(cx, &["secondary-t"]);
    app.type_text(
        cx,
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 300000000) \
         SELECT count(*) FROM c",
    );
    let started = std::time::Instant::now();
    app.press(cx, &["secondary-enter"]);
    app.press(cx, &["secondary-."]);
    app.wait_until(cx, "the end", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(app.outcomes(cx), ["cancelled"]);

    if !testing::available(Engine::Postgres) {
        return;
    }
    let app = connected(cx, Engine::Postgres);
    app.run_in_new_tab(cx, "select 1 as one", "secondary-enter");
    app.wait_until(cx, "the first run", |app, cx| {
        app.outcomes(cx) == ["1 rows"]
    });
    app.press(cx, &["secondary-."]);
    cx.run_until_parked();
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, "select pg_sleep(0.5), 2 as two");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the next run", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert_eq!(
        app.outcomes(cx),
        ["1 rows"],
        "a Stop after the end stops nothing"
    );

    app.press(cx, &["secondary-a"]);
    app.type_text(
        cx,
        "select 1 as first;\nselect pg_sleep(30);\ncreate table kerno_test_d160_never (a int);",
    );
    app.press(cx, &["secondary-shift-enter"]);
    app.wait_until(cx, "the second statement on the server", |app, cx| {
        app.running(cx) && running_on_server(Engine::Postgres, "pg_sleep(30)")
    });
    app.press(cx, &["secondary-."]);
    app.wait_until(cx, "the script's end", |app, cx| !app.running(cx));
    assert_eq!(app.outcomes(cx), ["1 rows", "cancelled"]);
    assert_eq!(app.result(cx, 0, 1).1, [[Some("1".to_string())]]);
    assert_eq!(
        on_server(
            Engine::Postgres,
            "select count(*) from pg_class where relname = 'kerno_test_d160_never'"
        ),
        "0"
    );
    // The Stop of that run is not the next one's.
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, "select 5 as five");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the run after the stopped script", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert_eq!(app.outcomes(cx), ["1 rows"]);
}

/// D-158: the estimated plan runs nothing, so a read-only connection and
/// production show it for a read and for a write; the actual plan runs the
/// statement and follows its class: a read runs, a write is refused on a
/// read-only connection and asked twice on production. The plan's prefix
/// is Kerno's: typed by the user it is refused, plan or no plan. Mutations:
/// `plan_class` keeping the estimated plan's write (refused), the check
/// reading the prefixed text (refused unchecked by the server's check).
#[gpui_kit::test]
fn plans_on_a_careful_connection_follow_what_they_run(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let read = "SELECT c.email, o.id FROM shop.customers c JOIN shop.orders o \
                ON o.customer_id = c.id WHERE o.status = N'paid'";
    let write = "DELETE FROM shop.reviews WHERE id = -1";
    let count = "SELECT COUNT(*) FROM shop.reviews";
    let before = on_server(Engine::SqlServer, count);
    let app = connected_as(
        cx,
        ConnectionConfig {
            read_only: true,
            ..testing::config(Engine::SqlServer)
        },
    );
    let plan = |app: &Fixture, cx: &mut TestAppContext, sql: &str, keys: &str| {
        app.run_in_new_tab(cx, sql, keys);
        app.wait_until(cx, "the plan", |app, cx| {
            !app.outcomes(cx).is_empty() && !app.running(cx)
        });
        // The actual plan of a read comes after the read's rows.
        app.outcomes(cx).pop().unwrap()
    };
    for sql in [read, write] {
        let outcome = plan(&app, cx, sql, "secondary-e");
        assert!(outcome.starts_with("plan, "), "estimated {sql}: {outcome}");
    }
    let outcome = plan(&app, cx, read, "secondary-shift-e");
    assert!(outcome.starts_with("plan, "), "actual read: {outcome}");
    let outcome = plan(&app, cx, write, "secondary-shift-e");
    assert_eq!(outcome, "failed []", "actual write on read-only");
    // Typed, the prefix opens no door: run as a script, or one statement
    // (T-SQL needs no `;`) run or explained.
    let script = format!("SET SHOWPLAN_XML ON;\n{write}");
    let outcome = plan(&app, cx, &script, "secondary-shift-enter");
    assert!(outcome.starts_with("failed"), "script: {outcome}");
    let typed = format!("SET SHOWPLAN_XML ON {write}");
    for keys in ["secondary-enter", "secondary-e", "secondary-shift-e"] {
        let outcome = plan(&app, cx, &typed, keys);
        assert!(outcome.starts_with("failed"), "{keys}: {outcome}");
    }
    assert_eq!(on_server(Engine::SqlServer, count), before);

    let production = connected_as(
        cx,
        ConnectionConfig {
            environment: "production".into(),
            ..testing::config(Engine::SqlServer)
        },
    );
    let outcome = plan(&production, cx, write, "secondary-e");
    assert!(
        outcome.starts_with("plan, "),
        "estimated on production: {outcome}"
    );
    production.run_in_new_tab(cx, write, "secondary-shift-e");
    production.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
    production.press(cx, &["escape"]);
}

/// D-160: only SQL Server's estimated plan runs nothing. PostgreSQL's
/// planner runs an `IMMUTABLE` function it folds (here `nextval`), MariaDB's
/// `EXPLAIN` the stored function of a `WHERE` (here an `INSERT`): on
/// production their estimated plan is asked before it is sent, as the
/// statement would be, and declined it writes nothing. Mutation: the tab
/// ignoring `estimated_plan_runs_nothing` (D-158's exemption on every engine:
/// no confirmation, the function runs).
#[gpui_kit::test]
fn an_estimated_plan_that_may_run_a_function_is_asked_on_production(cx: &mut TestAppContext) {
    let cases = [
        (
            Engine::Postgres,
            [
                "DROP SCHEMA IF EXISTS kerno_test_d160 CASCADE",
                "CREATE SCHEMA kerno_test_d160",
                "CREATE SEQUENCE kerno_test_d160.s",
                "CREATE FUNCTION kerno_test_d160.f() RETURNS int IMMUTABLE LANGUAGE plpgsql \
                 AS $$ BEGIN PERFORM nextval('kerno_test_d160.s'); RETURN 1; END $$",
            ],
            "DROP SCHEMA IF EXISTS kerno_test_d160 CASCADE",
            "SELECT kerno_test_d160.f()",
            "SELECT is_called::text FROM kerno_test_d160.s",
        ),
        (
            Engine::MariaDb,
            [
                "DROP DATABASE IF EXISTS kerno_test_d160",
                "CREATE DATABASE kerno_test_d160",
                "CREATE TABLE kerno_test_d160.log (a int)",
                "CREATE FUNCTION kerno_test_d160.f() RETURNS int DETERMINISTIC \
                 BEGIN INSERT INTO kerno_test_d160.log VALUES (1); RETURN 1; END",
            ],
            "DROP DATABASE IF EXISTS kerno_test_d160",
            "SELECT * FROM kerno_test_d160.log WHERE a = kerno_test_d160.f()",
            "SELECT COUNT(*) FROM kerno_test_d160.log",
        ),
    ];
    for (engine, setup, drop, explained, count) in cases {
        if !testing::available(engine) {
            continue;
        }
        let _scratch = Scratch::new(engine, &[drop], &setup);
        let before = on_server(engine, count);
        let production = connected_as(
            cx,
            ConnectionConfig {
                environment: "production".into(),
                ..testing::config(engine)
            },
        );
        production.run_in_new_tab(cx, explained, "secondary-e");
        production.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
        production.press(cx, &["escape"]);
        cx.run_until_parked();
        assert!(!production.has(cx, "sql-confirm"), "{engine:?}");
        assert_eq!(on_server(engine, count), before, "{engine:?}: declined");
    }
}

/// D-160: the data tab's raw `WHERE` stays one condition. T-SQL needs no
/// `;` between statements, so a filter that closed Kerno's parenthesis
/// (`1=1) INSERT … SELECT … WHERE (1=1`) made the page's read three
/// statements, and a read-only connection (no read-only session on SQL
/// Server) ran the `INSERT`. Mutation: the parenthesis check of
/// `Filter::where_sql` removed (the row lands in `dbo.log`).
#[gpui_kit::test]
fn a_raw_filter_cannot_close_its_condition(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_d160_filter";
    let _scratch = scratch_database(
        database,
        &[
            "CREATE TABLE dbo.items (id int NOT NULL PRIMARY KEY)",
            "INSERT INTO dbo.items VALUES (1), (2)",
            "CREATE TABLE dbo.log (a int)",
        ],
    );
    let app = connected_as(
        cx,
        ConnectionConfig {
            read_only: true,
            ..on_scratch(database)
        },
    );
    app.open_table(cx, "dbo", "items", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–2 of 2");
    // Pasted (or taken from the filter history): typed, the editor would
    // close each parenthesis it opens.
    let filter = |app: &Fixture, cx: &mut TestAppContext, raw: &str| {
        let tab = app.data(cx);
        let raw = raw.to_string();
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| {
                let filter = kerno_core::browse::Filter {
                    conditions: Vec::new(),
                    raw,
                };
                tab.set_filter(filter, window, cx)
            })
        });
    };
    filter(
        &app,
        cx,
        "1=1) INSERT INTO dbo.log VALUES (1) SELECT * FROM dbo.items WHERE (1=1",
    );
    app.wait_until(cx, "the filter's end", |app, cx| {
        let state = app.data_state(cx);
        state != "loading" && state != "Rows 1–2 of 2"
    });
    let count = on_database(
        Engine::SqlServer,
        Some(database),
        "SELECT COUNT(*) FROM dbo.log",
    );
    assert_eq!(count, "0", "{}", app.data_state(cx));
    assert!(
        app.data_state(cx).contains("one condition"),
        "{}",
        app.data_state(cx)
    );
    // A condition with its own parentheses is still one.
    filter(&app, cx, "(id = 1) OR (id IN (SELECT 2))");
    app.wait_until(cx, "the rows kept", |app, cx| {
        app.data_state(cx) == "Rows 1–2 of 2"
    });
}

/// D-160: SQL Server's dozen system schemas of every database (`sys`,
/// `INFORMATION_SCHEMA`, `guest`, the fixed roles') are folded under one
/// "System schemas" node after the user's, and open from there. Mutation:
/// `schema_nodes` listing them beside the user's (as before).
#[gpui_kit::test]
fn the_system_schemas_are_folded_under_one_node(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let app = connected(cx, Engine::SqlServer);
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "shop")
    });
    let rows: Vec<String> = app.tree(cx).iter().map(|r| r.trim().to_string()).collect();
    assert!(
        !rows.iter().any(|row| row == "sys" || row == "db_owner"),
        "{rows:?}"
    );
    let system = rows
        .iter()
        .find(|row| row.starts_with("System schemas"))
        .unwrap_or_else(|| panic!("{rows:?}"))
        .clone();
    let at = |name: &str| rows.iter().position(|row| row.starts_with(name));
    assert!(at("shop") < at("System schemas"), "{rows:?}");
    app.toggle(cx, &["kerno", &system]);
    app.wait_until(cx, "the system schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "sys")
    });
    app.toggle(cx, &["kerno", &system, "sys"]);
    app.wait_until(cx, "the objects of sys", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Views"))
    });
}

/// D-160: a table of a system schema is still revealed in the tree (link
/// with editor, a foreign key's table, "show in tree"), through the "System
/// schemas" folder: PostgreSQL's `pg_catalog.pg_class`, and on SQL Server a
/// table of `guest` (the catalog leaves out `sys`'s own views, which are
/// the server's). Mutation: `relation_path` building the id without the
/// folder (the reveal finds nothing).
#[gpui_kit::test]
fn a_table_of_a_system_schema_is_revealed_through_its_folder(cx: &mut TestAppContext) {
    let database = "kerno_test_d160_reveal";
    let cases: [(Engine, Option<&str>, &str, &str); 2] = [
        (Engine::Postgres, None, "pg_catalog", "pg_class"),
        (
            Engine::SqlServer,
            Some(database),
            "guest",
            "kerno_test_items",
        ),
    ];
    for (engine, scratch, schema, table) in cases {
        if !testing::available(engine) {
            continue;
        }
        let _scratch = scratch.map(|name| {
            scratch_database(
                name,
                &["CREATE TABLE guest.kerno_test_items (id int PRIMARY KEY)"],
            )
        });
        let config = match scratch {
            Some(name) => on_scratch(name),
            None => testing::config(engine),
        };
        let root = config.database.clone().unwrap_or_default();
        let app = connected_as(cx, config);
        app.wait_until(cx, "the schemas", |app, cx| {
            app.tree(cx)
                .iter()
                .any(|row| row.trim().starts_with("System schemas"))
        });
        let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
        let connection = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
        let target = Target {
            connection,
            database: None,
            schema: None,
        };
        let revealed = TableRef::new(schema, table);
        app.step(cx, |_, cx| {
            navigator.update(cx, |navigator, cx| {
                navigator.reveal(&target, &revealed, RelationKind::Table, cx)
            })
        });
        let path = [root.as_str(), "System schemas", schema, "Tables", table];
        app.wait_until(cx, "the revealed table", |app, cx| {
            app.shows(cx, &path) && app.selected_row(cx) == Some(app.tree_row(cx, &path))
        });
    }
}

/// D-160: a login that may impersonate a user who can write can write
/// (`EXECUTE AS USER` then an `INSERT` landed on the test server), and the
/// check said nothing of it. Mutation: the IMPERSONATE line of
/// `write_rights_sql` removed (no warning).
#[gpui_kit::test]
fn a_login_that_may_impersonate_a_writer_is_said_to_write(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_d160_rights";
    let _scratch = scratch_database(
        database,
        &[
            &format!("CREATE USER {READER} FOR LOGIN {READER}"),
            "CREATE USER kerno_test_owner WITHOUT LOGIN",
            "ALTER ROLE db_owner ADD MEMBER kerno_test_owner",
            &format!("GRANT IMPERSONATE ON USER::kerno_test_owner TO {READER}"),
        ],
    );
    let app = connected_as(
        cx,
        ConnectionConfig {
            user: READER.into(),
            read_only: true,
            ..on_scratch(database)
        },
    );
    app.wait_until(cx, "the warning", |app, cx| {
        notification_count(app, cx) == 1
    });
    assert_eq!(
        writes_because(&app, cx).as_deref(),
        Some("may act as another user (IMPERSONATE)")
    );
}

/// D-160: on a careful connection the login's rights are read in every
/// database a session opens on, not only the connection's. The reader may
/// only read `kerno` (nothing said) and may write in a scratch database:
/// opening that database in the tree says so, naming it, and the status bar
/// follows the active tab's database. Mutations: `open_session` not reading
/// the rights (no warning), the status bar reading the connection's own
/// database (a tab on the scratch database says plain "read-only").
#[gpui_kit::test]
fn the_login_s_rights_are_read_in_each_database(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_d160_writes";
    let _scratch = scratch_database(
        database,
        &[
            &format!("CREATE USER {READER} FOR LOGIN {READER}"),
            &format!("ALTER ROLE db_datawriter ADD MEMBER {READER}"),
        ],
    );
    let app = connected_as(
        cx,
        ConnectionConfig {
            user: READER.into(),
            read_only: true,
            ..testing::config(Engine::SqlServer)
        },
    );
    app.wait_until(cx, "the databases", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == database)
    });
    std::thread::sleep(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(notification_count(&app, cx), 0, "kerno is read only");
    app.toggle(cx, &[database]);
    app.wait_until(cx, "the warning about the other database", |app, cx| {
        notification_count(app, cx) == 1
    });
    let rights = |database: Option<&str>| {
        cx.update(|cx| {
            let connections = app.connections.read(cx);
            let id = connections.saved()[0].id.clone();
            connections.login_rights(&id, database).cloned()
        })
    };
    assert_eq!(
        rights(Some(database)),
        Some(LoginRights::Writes("is a member of db_datawriter".into()))
    );
    assert_eq!(rights(None), None);
    // The status bar says what the active tab's database allows.
    app.act(cx, Action::NewQueryHere, &[database]);
    app.wait_until(cx, "the tab on the other database", |app, cx| {
        app.status_says(cx, database)
    });
    assert!(
        app.status_says(cx, "read-only, but the login can write"),
        "{:?}",
        app.status_bar(cx)
    );
    app.act(cx, Action::NewQueryHere, &["kerno"]);
    app.wait_until(cx, "the tab on kerno", |app, cx| {
        app.status_says(cx, "kerno")
    });
    assert!(
        app.status_bar(cx).contains(&"read-only".to_string()),
        "{:?}",
        app.status_bar(cx)
    );
}

/// D-160: a `USE` typed in a tab moves its session to another database:
/// the login's rights are read there, once, and the status bar follows.
/// Mutation: `follow_session` not asking for the rights (no warning).
#[gpui_kit::test]
fn a_use_in_a_tab_reads_the_rights_of_its_new_database(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_d160_use";
    let _scratch = scratch_database(
        database,
        &[
            &format!("CREATE USER {READER} FOR LOGIN {READER}"),
            &format!("ALTER ROLE db_datawriter ADD MEMBER {READER}"),
        ],
    );
    let app = connected_as(
        cx,
        ConnectionConfig {
            user: READER.into(),
            read_only: true,
            ..testing::config(Engine::SqlServer)
        },
    );
    app.run_in_new_tab(cx, "SELECT 1 AS one", "secondary-enter");
    app.wait_until(cx, "the first run", |app, cx| {
        app.outcomes(cx) == ["1 rows"]
    });
    cx.run_until_parked();
    assert_eq!(notification_count(&app, cx), 0, "kerno is read only");
    assert!(
        app.status_bar(cx).contains(&"read-only".to_string()),
        "{:?}",
        app.status_bar(cx)
    );
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, &format!("USE {database}"));
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the warning about the new database", |app, cx| {
        notification_count(app, cx) == 1
    });
    app.wait_until(cx, "the status bar", |app, cx| {
        app.status_says(cx, "read-only, but the login can write")
    });
}

/// The review's part 2 (D-160): the server ends the tab's session (`KILL`
/// from a second one); the next run says the connection was lost, and the
/// one after works on a new session.
#[gpui_kit::test]
fn a_session_the_server_killed_is_said_and_replaced(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let app = connected(cx, Engine::SqlServer);
    app.run_in_new_tab(cx, "SELECT @@SPID AS spid", "secondary-enter");
    app.wait_until(cx, "the session's id", |app, cx| {
        app.outcomes(cx) == ["1 rows"]
    });
    let spid = app.result(cx, 0, 1).1[0][0].clone().unwrap();
    on_server(Engine::SqlServer, &format!("KILL {spid}"));
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the run on the killed session", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    let tab = app.tab(cx);
    let failures = cx.update(|cx| tab.read(cx).failures());
    assert!(
        failures.len() == 1 && failures[0].starts_with("The connection closed"),
        "{failures:?}"
    );
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the run on a new session", |app, cx| {
        !app.running(cx) && app.outcomes(cx) == ["1 rows"]
    });
}

/// A scratch database of one test: made empty, dropped at the end whether
/// the test passed or not (its sessions closed first).
pub(super) fn scratch_database(name: &str, setup: &[&str]) -> Scratch {
    assert!(name.starts_with("kerno_test_"), "{name}");
    let drop = format!(
        "IF DB_ID(N'{name}') IS NOT NULL BEGIN \
         ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
         DROP DATABASE [{name}]; END"
    );
    let create = format!("CREATE DATABASE [{name}]");
    let scratch = Scratch::new(Engine::SqlServer, &[&drop], &[&create]);
    for sql in setup {
        on_database(Engine::SqlServer, Some(name), sql);
    }
    scratch
}

/// A connection to the test server opened on `database`.
pub(super) fn on_scratch(database: &str) -> ConnectionConfig {
    ConnectionConfig {
        database: Some(database.into()),
        ..testing::config(Engine::SqlServer)
    }
}

/// The query tab speaks T-SQL (D-158): `GO` ends a batch and each batch
/// has its result; a failure is marked on its line; `@n` is a variable of
/// the batch, never a parameter asked for; manual commit opens a
/// transaction the status bar shows (`@@TRANCOUNT`), with savepoints,
/// rolled back and committed; completion knows the catalog. Mutations:
/// `go_batches` off in `LexRules::MSSQL` (one batch, a syntax error), the
/// dialect's `begin_sql` a no-op (no transaction open).
#[gpui_kit::test]
fn the_query_tab_speaks_t_sql(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_s4_query";
    let _scratch = scratch_database(database, &["CREATE TABLE dbo.entries (id int PRIMARY KEY)"]);
    let count = || {
        on_database(
            Engine::SqlServer,
            Some(database),
            "SELECT COUNT(*) FROM dbo.entries",
        )
    };
    let app = connected_as(cx, on_scratch(database));

    app.press(cx, &["secondary-t"]);
    app.type_text(
        cx,
        "SELECT 1 AS one\nGO\nSELECT 2 AS two\nGO 2\nSELECT 3 AS three",
    );
    app.press(cx, &["secondary-shift-enter"]);
    app.wait_until(cx, "the batches", |app, cx| {
        !app.running(cx) && app.outcomes(cx).len() == 3
    });
    assert_eq!(app.outcomes(cx), ["1 rows", "1 rows", "1 rows"]);

    app.run_in_new_tab(cx, "DECLARE @n int = 4\nSELECT @n AS n", "secondary-enter");
    assert!(!app.has(cx, "params-run"), "a variable is not asked for");
    app.wait_until(cx, "the batch", |app, cx| app.outcomes(cx) == ["1 rows"]);
    assert_eq!(app.result(cx, 0, 1).1[0], cells(&["4"]));

    app.run_in_new_tab(
        cx,
        "SELECT 1 AS one\nSELECT nope FROM dbo.entries",
        "secondary-enter",
    );
    app.wait_until(cx, "the failure", |app, cx| {
        app.outcomes(cx)
            .last()
            .is_some_and(|outcome| outcome == "failed [207]")
    });
    let tab = app.tab(cx);
    assert_eq!(cx.update(|cx| tab.read(cx).error_marks(cx)), 1);

    let open = |app: &Fixture, cx: &mut TestAppContext| app.status_says(cx, "transaction open");
    app.press(cx, &["secondary-t"]);
    let tab = app.tab(cx);
    cx.update(|cx| tab.update(cx, |tab, cx| tab.set_manual_commit(true, cx)));
    app.type_text(cx, "INSERT INTO dbo.entries VALUES (1)");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the insert", |app, cx| {
        open(app, cx) && !app.running(cx)
    });
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, "SAVE TRANSACTION kerno_s4");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the savepoint", |app, cx| {
        app.outcomes(cx) == ["done"] && !app.running(cx)
    });
    assert!(open(&app, cx));
    app.click(cx, "tab-rollback");
    app.wait_until(cx, "the rollback", |app, cx| !open(app, cx));
    assert_eq!(count(), "0");
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, "INSERT INTO dbo.entries VALUES (2)");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the insert", |app, cx| {
        open(app, cx) && !app.running(cx)
    });
    app.click(cx, "tab-commit");
    app.wait_until(cx, "the commit", |app, cx| !open(app, cx));
    assert_eq!(count(), "1");

    super::new_tab_with_catalog(&app, cx);
    let found = super::labels(super::proposals(&app, cx, "SELECT * FROM dbo.|"));
    assert!(found.iter().any(|label| label == "entries"), "{found:?}");
}

/// The plan's acceptance 2, first half: the tree has DBeaver's shape (the
/// login's database first, its schemas, the folders of SQL Server's kinds
/// and no materialized views), a synonym opens what it stands for, the
/// menu's entries that do not apply are refused in words, and a query
/// returns rows. Mutations: `hidden_folders` hiding nothing (a
/// "Materialized views" folder), the synonyms group not built (no
/// "Synonyms"), `drops_with_cascade` true (Drop with cascade offered),
/// the tab's `search_path` sent although T-SQL has none (the run in a
/// schema fails).
#[gpui_kit::test]
fn the_fixture_is_browsed_queried_and_edited(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let app = connected(cx, Engine::SqlServer);
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "shop")
    });
    assert_eq!(app.tree(cx)[0].trim(), "kerno", "{:#?}", app.tree(cx));
    app.toggle(cx, &["kerno", "shop"]);
    app.wait_until(cx, "the folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Synonyms"))
    });
    let folders: Vec<String> = app
        .tree(cx)
        .iter()
        .filter(|row| row.starts_with("    ") && !row.starts_with("      "))
        .map(|row| row.trim().split(' ').next().unwrap_or_default().to_string())
        .collect();
    for folder in [
        "Tables",
        "Views",
        "Functions",
        "Procedures",
        "Sequences",
        "Synonyms",
        "Types",
        "Triggers",
    ] {
        assert!(folders.iter().any(|f| f == folder), "{folder}: {folders:?}");
    }
    assert!(!app.tree(cx).iter().any(|row| row.contains("Materialized")));
    // No PostgreSQL extensions either.
    assert!(!app.tree(cx).iter().any(|row| row.trim() == "Extensions"));

    app.toggle(cx, &["kerno", "shop", "Synonyms"]);
    let synonym = ["kerno", "shop", "Synonyms", "clients"];
    assert_eq!(app.why_not(cx, Action::OpenData, &synonym), None);
    app.act(cx, Action::OpenData, &synonym);
    app.wait_until(cx, "the customers", |app, cx| {
        app.titles(cx)
            .iter()
            .any(|title| title.contains("customers"))
    });

    app.toggle(cx, &["kerno", "shop", "Tables"]);
    app.toggle(cx, &["kerno", "shop", "Views"]);
    let customers = ["kerno", "shop", "Tables", "customers"];
    assert!(app.why_not(cx, Action::DropCascade, &customers).is_some());
    assert_eq!(app.why_not(cx, Action::Drop, &customers), None);
    assert_eq!(
        app.why_not(
            cx,
            Action::Rename,
            &["kerno", "shop", "Views", "product_sales"]
        ),
        Some(kerno_mssql::MODULE_RENAME)
    );
    assert_eq!(app.why_not(cx, Action::Rename, &customers), None);
    assert!(
        app.why_not(cx, Action::CreateEnum, &["kerno", "shop", "Types"])
            .is_some()
    );
    assert!(
        app.why_not(cx, Action::Rename, &["kerno", "shop"])
            .is_some()
    );

    app.run_in_new_tab(
        cx,
        "SELECT TOP (3) email FROM shop.customers ORDER BY id",
        "secondary-enter",
    );
    app.wait_until(cx, "the rows", |app, cx| app.outcomes(cx) == ["3 rows"]);

    // A tab given a schema still runs: T-SQL has no session schema, the
    // tab's orders completion only (no `search_path` sent).
    assert_eq!(
        app.why_not(cx, Action::SetDefault, &["kerno", "shop"]),
        None
    );
    app.act(cx, Action::SetDefault, &["kerno", "shop"]);
    let tab = app.tab(cx);
    let schema = cx.update(|cx| {
        tab.read(cx)
            .target()
            .and_then(|target| target.schema.clone())
    });
    assert_eq!(schema.as_deref(), Some("shop"));
    app.click(cx, "query-editor");
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, "SELECT 1 AS one");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the run in the schema", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert_eq!(app.outcomes(cx), ["1 rows"]);
}

/// The plan's acceptance 2, second half (D-158), in a database of the
/// test's own: an edit's `WHERE` carries the row version, so a row another
/// session changed since it was read is changed by no statement and the
/// apply says so; identity, computed and row-version cells take no value;
/// a table without a key is read-only and says that nothing orders its
/// rows. Mutations: `row_identity` in place of `edit_key` (the stale edit
/// applies), the sentence about the order removed.
#[gpui_kit::test]
fn the_data_tab_edits_with_the_row_version(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_s4_edit";
    let _scratch = scratch_database(
        database,
        &[
            "CREATE TABLE dbo.items (id int NOT NULL PRIMARY KEY, name nvarchar(20) NOT NULL, \
             price money NULL, n int IDENTITY(1, 1), doubled AS (id * 2), rv rowversion)",
            "INSERT INTO dbo.items (id, name, price) VALUES (1, N'one', 1.5), (2, N'two', 2.25)",
            "CREATE TABLE dbo.loose (a int, b nvarchar(10))",
            "INSERT INTO dbo.loose VALUES (1, N'x'), (1, N'x')",
        ],
    );
    let on = |sql: &str| on_database(Engine::SqlServer, Some(database), sql);
    let app = connected_as(cx, on_scratch(database));
    app.open_table(cx, "dbo", "items", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–2 of 2");
    assert!(!app.has(cx, "data-read-only"));

    // Identity, computed and row-version cells take nothing.
    for column in [4, 5, 6] {
        app.type_in_cell(cx, 0, column, "7", "enter");
        assert_eq!(app.pending(cx), 0, "column {column}");
    }
    app.type_in_cell(cx, 0, 2, "uno", "enter");
    assert_eq!(app.pending(cx), 1);
    let tab = app.data(cx);
    let (_, statements) = cx.update(|cx| tab.read(cx).pending_sql(cx)).unwrap();
    assert!(
        statements[0]
            .starts_with("UPDATE [dbo].[items] SET [name] = N'uno' WHERE [id] = 1 AND [rv] = 0x"),
        "{statements:?}"
    );
    app.click(cx, "data-apply");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the applied edit", |app, cx| app.pending(cx) == 0);
    assert_eq!(on("SELECT name FROM dbo.items WHERE id = 1"), "uno");

    // Another session changes row 2: the edit of what was read changes
    // nothing, and says why.
    on("UPDATE dbo.items SET price = 9 WHERE id = 2");
    app.type_in_cell(cx, 1, 2, "dos", "enter");
    app.click(cx, "data-apply");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the refused edit", |app, cx| {
        let tab = app.data(cx);
        cx.update(|cx| tab.read(cx).apply_error().is_some())
    });
    let error = cx.update(|cx| tab.read(cx).apply_error().map(str::to_string));
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("modified or deleted by someone else")),
        "{error:?}"
    );
    assert_eq!(on("SELECT name FROM dbo.items WHERE id = 2"), "two");

    app.open_table(cx, "dbo", "loose", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–2 of 2");
    let tab = app.data(cx);
    let reason = cx.update(|cx| tab.read(cx).read_only_reason(cx)).unwrap();
    assert!(reason.contains("no primary key"), "{reason}");
    assert!(reason.contains("Nothing orders its rows"), "{reason}");
    assert!(app.has(cx, "data-read-only"));
}

/// D-158: the structure tab of a SQL Server table (columns, DDL), and its
/// form on production: a column is not moved (said in words), and a
/// dropped default, two statements for the server (`DECLARE @drop …
/// EXEC (@drop)`), is applied once confirmed twice: the form's statements
/// are Kerno's own, shown and confirmed, and never go through the check of
/// typed text. The same text typed in a query tab on production gets that
/// check, which refuses it. Mutation: the explanation chosen by engine
/// again (SQL Server said to apply each statement at once).
#[gpui_kit::test]
fn the_structure_tab_and_its_form_alter_a_table(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_s4_form";
    let _scratch = scratch_database(
        database,
        &["CREATE TABLE dbo.items (id int NOT NULL PRIMARY KEY, \
           name nvarchar(20) NULL CONSTRAINT items_name_df DEFAULT N'x', qty int NULL)"],
    );
    let default = || {
        on_database(
            Engine::SqlServer,
            Some(database),
            "SELECT COUNT(*) FROM sys.default_constraints WHERE parent_object_id = OBJECT_ID(N'dbo.items')",
        )
    };
    let app = connected_as(
        cx,
        ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..on_scratch(database)
        },
    );
    app.open_structure(cx, "dbo", "items", RelationKind::Table);
    app.wait_for_structure(cx);
    let names = app.structure_column(cx, List::Columns, 1);
    assert!(names.iter().any(|name| name == "name"), "{names:?}");
    let ddl = app.structure_ddl(cx);
    assert!(ddl.contains("CREATE TABLE [dbo].[items]"), "{ddl}");
    assert!(ddl.contains("items_name_df"), "{ddl}");

    app.click(cx, "structure-edit");
    app.wait_for_editor(cx);
    let editor = app.editor(cx);
    let refused = cx.update(|cx| editor.read(cx).reorder_refused(cx));
    assert!(refused.is_some_and(|why| why.contains("cannot move a column")));
    app.fill_in(cx, ("column-default", 1usize), "");
    let sql = app
        .editor_sql(cx)
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    assert!(
        sql.contains("DECLARE @drop") && sql.contains("EXEC (@drop)"),
        "{sql}"
    );
    app.click(cx, "editor-apply");
    assert!(app.has(cx, "sql-production"));
    assert!(paints(&app, cx, "These statements run in one transaction"));
    app.click(cx, "sql-confirm");
    assert_eq!(default(), "1", "one click runs nothing");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the default dropped", |_, _| default() == "0");

    // Typed, the same text is checked as any other.
    on_database(
        Engine::SqlServer,
        Some(database),
        "ALTER TABLE dbo.items ADD CONSTRAINT items_qty_df DEFAULT 0 FOR qty",
    );
    let typed = "DECLARE @drop nvarchar(max) = (SELECT N'ALTER TABLE dbo.items DROP CONSTRAINT ' \
                 + QUOTENAME(name) FROM sys.default_constraints WHERE name = N'items_qty_df') \
                 EXEC (@drop)";
    app.run_in_new_tab(cx, typed, "secondary-enter");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
    for _ in 0..3 {
        if app.has(cx, "sql-confirm") {
            app.click(cx, "sql-confirm");
        }
    }
    app.wait_until(cx, "the refusal", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert!(
        app.outcomes(cx)[0].starts_with("failed"),
        "{:?}",
        app.outcomes(cx)
    );
    assert_eq!(default(), "1");
}

/// D-158: the administration tab of SQL Server: sessions (a sleeping one
/// hidden with "Hide sleeping"), locks, roles, sizes and settings read; no
/// "Cancel query" (T-SQL cannot stop another session's statement alone);
/// "Terminate" shows `KILL <id>`, confirmed, and ends the session; a `KILL`
/// the server refuses says the server's words. Mutations: the Cancel
/// button kept (`cancels` true), `is_idle` without SQL Server's `sleeping`.
#[gpui_kit::test]
fn the_admin_tab_lists_and_terminates_sessions(cx: &mut TestAppContext) {
    use crate::admin::tab::{LOCKS, Pane, ROLES, SETTINGS, SIZES, Signal};
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let mut sleeper = Sleeper::start(Engine::SqlServer, "kerno_ui_mssql_admin");
    let app = connected(cx, Engine::SqlServer);
    app.dispatch(cx, actions::OpenAdmin);
    app.wait_admin(cx, Pane::Sessions);
    assert!(app.has(cx, "admin-terminate"));
    assert!(
        !app.has(cx, "admin-cancel"),
        "no cancel of another's statement"
    );
    let rows = app.admin_rows_until(cx, Pane::Sessions, "the sleeper", |rows| {
        rows.iter().any(|row| row[0] == sleeper.id)
    });
    assert!(
        rows.iter()
            .any(|row| row.iter().any(|cell| cell == "sleeping")),
        "{rows:?}"
    );
    app.on_admin(cx, |tab, _, cx| tab.set_hide_idle(true, cx));
    let (headers, shown) = app.admin_shown(cx, Pane::Sessions);
    let state = headers.iter().position(|header| header == "State").unwrap();
    assert!(
        shown.iter().all(|row| row[state] != "sleeping"),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|row| row[0] == sleeper.id),
        "the sleeper runs"
    );
    app.on_admin(cx, |tab, _, cx| tab.set_hide_idle(false, cx));

    let (_, rows) = app.admin_shown(cx, Pane::Sessions);
    let row = rows.iter().position(|row| row[0] == sleeper.id).unwrap();
    app.click(cx, ("admin-sessions-cell", row << 12));
    app.click(cx, "admin-terminate");
    assert_eq!(app.admin_asked(cx), Some(format!("KILL {}", sleeper.id)));
    app.click(cx, "sql-confirm");
    let ended = super::sleeper_ended(&app, cx, &mut sleeper);
    assert!(ended.is_err(), "{ended:?}");

    // A session the server will not end: its words. A system session the
    // server lists at this moment (SPID 1 is not always one).
    let system = system_session();
    let named = format!("Session {system}:");
    app.on_admin(cx, |tab, window, cx| {
        tab.ask(Signal::Terminate, system.clone(), window, cx)
    });
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the refusal", |app, cx| {
        app.admin_message(cx)
            .is_some_and(|(_, text)| text.contains(&named))
    });
    let (failed, text) = app.admin_message(cx).unwrap();
    assert!(failed && text.contains(&named), "{text}");
    assert!(text.contains("user processes"), "{text}");

    for (section, panes) in [
        (LOCKS, &[Pane::Locks][..]),
        (ROLES, &[Pane::Roles, Pane::Grants]),
        (SIZES, &[Pane::Databases, Pane::Tables]),
        (SETTINGS, &[Pane::Settings]),
    ] {
        app.on_admin(cx, |tab, window, cx| tab.select(section, window, cx));
        for pane in panes {
            app.wait_admin(cx, *pane);
        }
    }
    let (_, roles) = app.admin_shown(cx, Pane::Roles);
    assert!(roles.iter().any(|role| role[0] == "kerno"), "{roles:?}");
    let (_, settings) = app.admin_shown(cx, Pane::Settings);
    assert!(
        settings
            .iter()
            .any(|row| row.iter().any(|cell| cell.contains("max server memory"))),
        "{settings:?}"
    );
}

/// The lowest system session the server lists now (`is_user_process = 0`):
/// one `KILL` refuses with "Only user processes can be killed".
fn system_session() -> String {
    use kerno_core::Driver as _;
    std::thread::spawn(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let session = kerno_mssql::MssqlDriver
                    .connect(&testing::params(Engine::SqlServer))
                    .await
                    .unwrap();
                let sql = "SELECT TOP 1 CAST(session_id AS varchar(10)) FROM sys.dm_exec_sessions \
                           WHERE is_user_process = 0 ORDER BY session_id";
                let id = kerno_core::exec::collect(session.clone(), sql)
                    .await
                    .unwrap()
                    .results[0]
                    .rows()[0][0]
                    .clone()
                    .expect("a system session");
                session.close().await;
                id
            })
    })
    .join()
    .unwrap()
}

/// D-158: what the other surfaces do with SQL Server. A table is exported
/// to CSV; a CSV file is imported into it (a batch under T-SQL's savepoint)
/// and into a new table, in one transaction; the compares, the client tools
/// (S5) and the copy to another connection are refused or absent, in words;
/// the test data generator reads the table. Mutations: the import's
/// savepoint written as `SAVEPOINT` again (the import fails), the compare's
/// refusal removed (the entry offered).
#[gpui_kit::test]
fn the_other_surfaces_work_or_say_why(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_s4_more";
    let _scratch = scratch_database(
        database,
        &[
            "CREATE TABLE dbo.people (id int PRIMARY KEY, name nvarchar(40), age int)",
            "INSERT INTO dbo.people VALUES (1, N'Ada', 36), (2, N'a, \"quoted\" one', NULL)",
        ],
    );
    let on = |sql: &str| on_database(Engine::SqlServer, Some(database), sql);
    let app = connected_as(cx, on_scratch(database));
    let dir = tempfile::tempdir().unwrap();

    // Export.
    app.open_table(cx, "dbo", "people", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–2 of 2");
    let tab = app.data(cx);
    let dialog = app
        .step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.export(window, cx))
        })
        .expect("the export dialog");
    let csv = dir.path().join("people.csv");
    app.export_to(cx, &csv);
    assert_eq!(cx.update(|cx| dialog.read(cx).state()), "done: 2 rows");
    assert_eq!(
        std::fs::read_to_string(&csv).unwrap(),
        "id,name,age\r\n1,Ada,36\r\n2,\"a, \"\"quoted\"\" one\",\r\n"
    );
    app.click(cx, "export-close");

    // Import, into the table and into a new one.
    let file = dir.path().join("more.csv");
    std::fs::write(&file, "id,name,age\n3,Grace,45\n4,Linus,\n").unwrap();
    let dialog = app
        .import_dialog(cx, "dbo", Some(TableRef::new("dbo", "people")))
        .expect("the import dialog");
    app.import_file(cx, &dialog, &file);
    assert_eq!(app.run_import(cx, &dialog), "done: 2 rows");
    assert_eq!(on("SELECT COUNT(*) FROM dbo.people"), "4");
    app.click(cx, "import-close");
    let file = dir.path().join("Prices.csv");
    std::fs::write(&file, "code,price\nA1,1.5\nB2,2\n").unwrap();
    let dialog = app
        .import_dialog(cx, "dbo", None)
        .expect("the import dialog");
    app.import_file(cx, &dialog, &file);
    assert_eq!(app.run_import(cx, &dialog), "done: 2 rows");
    assert_eq!(on("SELECT COUNT(*) FROM dbo.prices"), "2");
    app.click(cx, "import-close");

    // Refused, or absent, in words.
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "dbo")
    });
    app.toggle(cx, &[database, "dbo"]);
    app.wait_until(cx, "the folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Tables"))
    });
    app.toggle(cx, &[database, "dbo", "Tables"]);
    let people = [database, "dbo", "Tables", "people"];
    // The compares and the copy of tables work here since D-172.
    assert_eq!(
        app.why_not(cx, Action::CompareWith, &[database, "dbo"]),
        None
    );
    assert_eq!(app.why_not(cx, Action::CompareData, &people), None);
    let row = app.tree_row(cx, &people);
    let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
    let tools = cx.update(|cx| navigator.read(cx).tool_menu_at(row, cx));
    // K88 S5b: a table's tools are the copy, the dashboard and the tasks;
    // its backup is the database's, on the server.
    assert_eq!(
        tools,
        [
            "Copy tables to another connection…",
            "Open dashboard, Session manager, Lock manager",
            "Create new task…, Tasks"
        ]
    );
    assert_eq!(app.why_not(cx, Action::GenerateTestData, &people), None);
    assert_eq!(
        app.why_not(cx, Action::ExportSchema, &[database, "dbo"]),
        None
    );
    assert_eq!(
        app.why_not(cx, Action::ViewDiagram, &[database, "dbo"]),
        None
    );
}

/// D-158: what the tree's statements to complete open on SQL Server is
/// T-SQL the server compiles (`one_statement` reads it without running
/// it): the generated SELECT, INSERT, UPDATE and DELETE of a table, the call
/// of a procedure, of a scalar function and of a table-valued one (D-160),
/// and the CREATE templates of the folders. Mutations: the dialect's
/// routine call as `CALL`, every function's as `SELECT * FROM` or as
/// `SELECT f(…)` (`returns` ignored), the T-SQL templates not used
/// (PL/pgSQL); the server refuses each.
#[gpui_kit::test]
fn the_tree_s_statements_are_t_sql_the_server_reads(cx: &mut TestAppContext) {
    use kerno_core::Driver as _;
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let app = connected(cx, Engine::SqlServer);
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "shop")
    });
    app.toggle(cx, &["kerno", "shop"]);
    app.wait_until(cx, "the folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Procedures"))
    });
    app.toggle(cx, &["kerno", "shop", "Tables"]);
    app.toggle(cx, &["kerno", "shop", "Procedures"]);
    let procedure = app
        .tree(cx)
        .iter()
        .skip_while(|row| row.trim() != "Procedures 1" && !row.trim().starts_with("Procedures"))
        .nth(1)
        .map(|row| row.trim().to_string())
        .unwrap();
    let customers = ["kerno", "shop", "Tables", "customers"];
    let mut opened = Vec::new();
    let mut open = |app: &Fixture, cx: &mut TestAppContext, action: Action, path: &[&str]| {
        let before = app.titles(cx).len();
        app.act(cx, action, path);
        app.wait_until(cx, "the statement's tab", |app, cx| {
            app.titles(cx).len() == before + 1
        });
        // Kerno's own `:name` parameters, which it asks for before a run,
        // are given a value here.
        let mut sql = app.active_query(cx).1;
        let mut occurrences: Vec<_> =
            kerno_core::sql::params::find_params(&sql, kerno_core::sql::LexRules::MSSQL)
                .into_iter()
                .flat_map(|param| param.occurrences)
                .collect();
        occurrences.sort_by_key(|range| std::cmp::Reverse(range.start));
        for range in occurrences {
            sql.replace_range(range, "NULL");
        }
        opened.push((format!("{action:?}"), sql));
    };
    for template in [
        Template::Select,
        Template::Insert,
        Template::Update,
        Template::Delete,
    ] {
        open(&app, cx, Action::Generate(template), &customers);
    }
    open(
        &app,
        cx,
        Action::GenerateCall,
        &["kerno", "shop", "Procedures", &procedure],
    );
    // A scalar function's call, as a value.
    app.toggle(cx, &["kerno", "shop", "Functions"]);
    app.wait_until(cx, "the functions", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("customer_lifetime_value"))
    });
    let function = app
        .tree(cx)
        .iter()
        .map(|row| row.trim().to_string())
        .find(|row| row.starts_with("customer_lifetime_value"))
        .unwrap();
    open(
        &app,
        cx,
        Action::GenerateCall,
        &["kerno", "shop", "Functions", &function],
    );
    // A table-valued one's, as rows: `SELECT f(…)` is refused (D-160).
    let table_valued = app
        .tree(cx)
        .iter()
        .map(|row| row.trim().to_string())
        .find(|row| row.starts_with("orders_of"))
        .unwrap();
    open(
        &app,
        cx,
        Action::GenerateCall,
        &["kerno", "shop", "Functions", &table_valued],
    );
    for (action, folder) in [
        (Action::CreateView, "Views"),
        (Action::CreateFunction, "Functions"),
        (Action::CreateProcedure, "Procedures"),
        (Action::CreateSequence, "Sequences"),
    ] {
        open(&app, cx, action, &["kerno", "shop", folder]);
    }
    // A trigger on a table of its own.
    app.toggle(cx, &customers);
    app.wait_until(cx, "the table's folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Indexes"))
    });
    open(
        &app,
        cx,
        Action::CreateTrigger,
        &[&customers[..], &["Triggers"]].concat(),
    );
    let checked = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let session = kerno_mssql::MssqlDriver
                    .connect(&testing::params(Engine::SqlServer))
                    .await
                    .unwrap();
                let mut refused = Vec::new();
                for (action, sql) in opened {
                    if let Err(error) = session.one_statement(&sql).await {
                        refused.push(format!("{action}: {error}\n{sql}"));
                    }
                }
                session.close().await;
                refused
            })
    })
    .join()
    .unwrap();
    assert!(checked.is_empty(), "{}", checked.join("\n\n"));
}

/// D-170: a `sql_variant` keeps each value's own base type, which a literal
/// would change to `nvarchar`. In the data tab its cells take no typed or
/// pasted value, filter on no value, copy as no INSERT, and a row found by
/// such a value (its key) is never written: each refused before anything
/// is sent, the base type of every row unchanged. Set NULL goes through
/// (NULL has no base type). Mutations: `Grid::own_type` always `None` (the
/// typed value becomes a pending edit), `kept_type` always `Ok` (the filter
/// and the key's edit are sent).
#[gpui_kit::test]
fn a_sql_variant_value_is_never_written_or_filtered_as_text(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_d170_variant";
    let _scratch = scratch_database(
        database,
        &[
            "CREATE TABLE dbo.vals (id int NOT NULL PRIMARY KEY, v sql_variant NULL)",
            "INSERT INTO dbo.vals VALUES (1, CAST(CAST(42 AS int) AS sql_variant)), \
             (2, CAST(CAST('2024-05-06 07:08:09.1234567' AS datetime2) AS sql_variant)), \
             (3, CAST(CAST(0x0102 AS varbinary(2)) AS sql_variant)), \
             (4, CAST(CAST('6F9619FF-8B86-D011-B42D-00C04FC964FF' AS uniqueidentifier) \
             AS sql_variant))",
            "CREATE TABLE dbo.keyed (v sql_variant NOT NULL PRIMARY KEY, n int NULL)",
            "INSERT INTO dbo.keyed VALUES (CAST(7 AS int), 1)",
        ],
    );
    let on = |sql: &str| on_database(Engine::SqlServer, Some(database), sql);
    let types = || {
        on(
            "SELECT STRING_AGG(CONCAT(id, ':', CAST(SQL_VARIANT_PROPERTY(v, 'BaseType') AS \
             nvarchar(20))), ',') WITHIN GROUP (ORDER BY id) FROM dbo.vals",
        )
    };
    assert_eq!(types(), "1:int,2:datetime2,3:varbinary,4:uniqueidentifier");
    let app = connected_as(cx, on_scratch(database));
    app.open_table(cx, "dbo", "vals", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–4 of 4");
    let tab = app.data(cx);
    let grid = cx.update(|cx| tab.read(cx).grid()).unwrap();

    // The menu greys what writes or compares a value, and says why.
    select_cell(&app, cx, &grid, (0, 2));
    let entries = cx.update(|cx| {
        let table = grid.read(cx);
        let facts = table
            .delegate()
            .cell_facts(0, 2, false, true, table.selection(), cx);
        crate::query::grid::cell_menu(&facts)
    });
    let flat = format!("{entries:?}");
    for greyed in [
        "FilterByValue, Some(\"value keeps its own type\")",
        "EditCell, Some(\"value keeps its own type\")",
        "Paste, Some(\"value keeps its own type\")",
        "CopyAs(SqlInsert), Some(\"value keeps its own type\")",
        "SetNull, None",
    ] {
        assert!(flat.contains(greyed), "{greyed}: {flat}");
    }

    // Typed, pasted: no pending value; the editor says why.
    for row in 0..4 {
        app.type_in_cell(cx, row, 2, "43", "enter");
        assert_eq!(app.pending(cx), 0, "row {row}");
    }
    select_cell(&app, cx, &grid, (0, 2));
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("43".into()));
    app.on_data(cx, |tab, window, cx| tab.paste(window, cx));
    assert_eq!(app.pending(cx), 0);
    let why = cx
        .update(|cx| grid.read(cx).delegate().editable(0, 2))
        .unwrap_err();
    assert!(why.contains("CAST(42 AS int)"), "{why}");

    // Copy as INSERT: refused, nothing copied.
    let copied = cx.update(|cx| {
        let table = grid.read(cx);
        let selected = table.delegate().selected(table.selection()).unwrap();
        table.delegate().copy_text(
            &selected,
            crate::query::grid::CopyFormat::SqlInsert,
            &kerno_mssql::MssqlDialect,
            kerno_core::schema::TableRef::new("dbo", "vals"),
        )
    });
    assert!(copied.is_err_and(|error| error.to_string().contains("sql_variant")));

    // Filter by this value: refused in the tab, the page not read.
    app.on_data(cx, |tab, window, cx| {
        tab.perform(
            crate::query::grid::GridAction::FilterByValue,
            0,
            2,
            window,
            cx,
        )
    });
    app.wait_until(cx, "the refused filter", |app, cx| {
        app.data_state(cx).contains("sql_variant")
    });

    // Set NULL: written as NULL, which has no base type.
    app.on_data(cx, |tab, window, cx| {
        tab.set_filter(Default::default(), window, cx)
    });
    app.wait_for_rows(cx, "Rows 1–4 of 4");
    let grid = cx.update(|cx| tab.read(cx).grid()).unwrap();
    select_cell(&app, cx, &grid, (2, 2));
    app.on_data(cx, |tab, window, cx| {
        tab.perform(crate::query::grid::GridAction::SetNull, 2, 2, window, cx)
    });
    assert_eq!(app.pending(cx), 1);
    let (_, statements) = cx.update(|cx| tab.read(cx).pending_sql(cx)).unwrap();
    assert_eq!(
        statements,
        ["UPDATE [dbo].[vals] SET [v] = NULL WHERE [id] = 3"]
    );
    app.click(cx, "data-apply");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the applied NULL", |app, cx| app.pending(cx) == 0);
    assert_eq!(types(), "1:int,2:datetime2,3:,4:uniqueidentifier");

    // A row found by its sql_variant key: no statement is written.
    app.open_table(cx, "dbo", "keyed", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–1 of 1");
    app.type_in_cell(cx, 0, 2, "2", "enter");
    assert_eq!(app.pending(cx), 1);
    let tab = app.data(cx);
    let error = cx.update(|cx| tab.read(cx).pending_sql(cx)).unwrap_err();
    assert!(error.to_string().contains("Column “v”."), "{error}");
    let grid = cx.update(|cx| tab.read(cx).grid()).unwrap();
    let select_in = cx.update(|cx| {
        grid.read(cx)
            .delegate()
            .rows_sql(kerno_core::sql::generate::RowSql::SelectIn, &[0])
    });
    assert!(select_in.is_err_and(|error| error.to_string().contains("sql_variant")));
    app.click(cx, "data-apply");
    assert!(
        !app.has(cx, "sql-confirm"),
        "nothing to confirm: nothing written"
    );
    assert_eq!(
        on(
            "SELECT CONCAT(n, ':', CAST(SQL_VARIANT_PROPERTY(v, 'BaseType') AS nvarchar(20))) \
            FROM dbo.keyed"
        ),
        "1:int"
    );
}
