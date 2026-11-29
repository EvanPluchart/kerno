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
