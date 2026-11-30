//! SQL Server in the app, as a preview (K88 S4, D-158): the dialog, the
//! tree, queries, plans, edits, structure and the admin tab, against
//! `kerno-mssql` (`scripts/test-env.sh up --mssql`); each test skips with
//! its `SKIPPED` line when the container is down. Scratch objects live in
//! `kerno_test_*` databases, dropped by the test that made them.

use super::tool_wizards::paints;
use super::*;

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
        connections.writes_because(id).map(str::to_string)
    })
}

/// Read-only, honestly (D-158): a careful connection reads the login's
/// rights at connect; the `kerno` login (it owns its database) is warned
/// about once, the login that may only read is not; a connection that is
/// not careful reads nothing. Mutations: `check_rights` not called (no
/// warning for `kerno`), the query's `db_owner` line removed (no warning),
/// `rights_said` not set (a second warning after a reconnect).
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
/// connection (D-154: tiberius-ng cannot reuse it), say once that `PRINT`
/// is not shown, and the session runs the next statement. Mutation:
/// `unshown_messages` answering `None` (no note).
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
    cx.update(|cx| tab.update(cx, |tab, cx| tab.show_messages(cx)));
    assert!(app.has(cx, "messages-unshown"));
    app.run_in_new_tab(cx, "SELECT 7 AS seven", "secondary-enter");
    app.wait_until(cx, "the next statement", |app, cx| {
        app.outcomes(cx) == ["1 rows"]
    });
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

/// A scratch database of one test: made empty, dropped at the end whether
/// the test passed or not (its sessions closed first).
fn scratch_database(name: &str, setup: &[&str]) -> Scratch {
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
fn on_scratch(database: &str) -> ConnectionConfig {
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
