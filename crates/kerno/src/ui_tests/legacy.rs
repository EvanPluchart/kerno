//! K22, legacy MySQL servers in the app (docs/plans/M12.md): the server named
//! with its product, a read-only connection to a server without read-only
//! sessions warned about, and a plan the server cannot give said before
//! anything runs. On `kerno-mysql55` (`scripts/test-env.sh up --legacy`).
//! K84, legacy PostgreSQL servers: the connection test on 9.1, the server
//! named and what 9.2 lacks said, on `kerno-pg91` and `kerno-pg92`.

use super::*;

/// K22: on MySQL 5.5.62 the status says "MySQL 5.5.62"; a read-only
/// connection opens with one warning (the server has no read-only sessions
/// before 5.6.5); Explain is refused with a notification and runs nothing
/// (no JSON plan before 5.6.5). Mutations: the `Warned` event not emitted
/// (no notification arrives), the guard of `QueryTab::explain` removed (the
/// statement runs and fails on the server).
#[gpui_kit::test]
fn a_legacy_server_is_named_warned_about_and_spared_a_plan_it_lacks(cx: &mut TestAppContext) {
    let Some((_, params)) = testing::legacy_mysql()
        .into_iter()
        .find(|(name, _)| *name == "kerno-mysql55")
    else {
        return;
    };
    let app = connected_as(
        cx,
        ConnectionConfig {
            port: params.port,
            read_only: true,
            ..testing::config(Engine::MySql)
        },
    );
    match app.status(cx, 0) {
        Status::Connected { version } => assert_eq!(version, "MySQL 5.5.62"),
        other => panic!("{other:?}"),
    }
    app.wait_until(cx, "the read-only warning", |app, cx| {
        notification_count(app, cx) == 1
    });

    app.press(cx, &["secondary-t"]);
    app.type_text(cx, "SELECT * FROM kerno.orders");
    app.step(cx, |window, cx| {
        window.dispatch_action(Box::new(actions::ExplainStatement), cx)
    });
    assert_eq!(notification_count(&app, cx), 2);
    assert!(!app.running(cx));
    assert!(app.outcomes(cx).is_empty(), "{:?}", app.outcomes(cx));

    // Asked while the connection is closed: the tab connects first, then
    // says the same and runs nothing.
    let id = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    app.step(cx, |_, cx| {
        app.connections
            .update(cx, |connections, cx| connections.disconnect(&id, cx))
    });
    app.wait_until(cx, "the connection to close", |app, cx| {
        matches!(app.status(cx, 0), Status::Disconnected)
    });
    app.step(cx, |window, cx| {
        window.dispatch_action(Box::new(actions::ExplainAnalyze), cx)
    });
    app.wait_until(cx, "the connection and the notice", |app, cx| {
        matches!(app.status(cx, 0), Status::Connected { .. }) && notification_count(app, cx) >= 4
    });
    assert!(!app.running(cx));
    assert!(app.outcomes(cx).is_empty(), "{:?}", app.outcomes(cx));
}

/// The real-app pass of 2026-11-20: on MySQL 5.1 the Locks list said "not supported by this
/// database: the locks of this server The account may lack the privilege…": two sentences run
/// together, and the account blamed for what the release does not have. It now says the server
/// has no such list, names the server, and offers nothing to retry. Fails with `failed` keeping
/// an unsupported list as a failure.
#[gpui_kit::test]
fn a_list_an_old_server_does_not_have_is_said_as_missing(cx: &mut TestAppContext) {
    let Some((_, params)) = testing::legacy_mysql()
        .into_iter()
        .find(|(name, _)| *name == "kerno-mysql51")
    else {
        return;
    };
    let app = connected_as(
        cx,
        ConnectionConfig {
            port: params.port,
            ..testing::config(Engine::MySql)
        },
    );
    app.dispatch(cx, actions::OpenLockManager);
    app.wait_until(cx, "the locks answered", |app, cx| {
        let tab = app.admin(cx);
        cx.update(|cx| tab.read(cx).state(crate::admin::tab::Pane::Locks)) == "missing"
    });
    assert!(app.has(
        cx,
        ("admin-missing", crate::admin::tab::Pane::Locks as usize)
    ));
    assert!(!app.has(cx, ("admin-error", crate::admin::tab::Pane::Locks as usize)));
}

/// K84: the legacy PostgreSQL server `name` that is up, as the settings of
/// a saved connection, or `None` (after a `SKIPPED` line).
fn legacy_postgres(name: &str) -> Option<ConnectionConfig> {
    let (_, params) = testing::legacy_postgres()
        .into_iter()
        .find(|(legacy, _)| *legacy == name)?;
    Some(ConnectionConfig {
        port: params.port,
        ..testing::config(Engine::Postgres)
    })
}

/// K84: on PostgreSQL 9.1.24 the connection test of a new connection says
/// "Connected to PostgreSQL 9.1.24" with SSL mode "prefer": the server's TLS
/// (no ECDHE before 9.4) is left for a plain connection, as libpq does.
/// Mutation: kerno-postgres's `old_server_tls` answering false: the test
/// fails with the TLS handshake's error.
#[gpui_kit::test]
fn an_old_postgresql_server_passes_the_connection_test(cx: &mut TestAppContext) {
    let Some(config) = legacy_postgres("kerno-pg91") else {
        return;
    };
    let app = open(cx, memory_storage());
    app.press(cx, &["secondary-n"]);
    app.click(cx, "conn-url");
    app.type_text(
        cx,
        &format!(
            "postgres://kerno:{}@127.0.0.1:{}/kerno?sslmode=prefer",
            testing::DB_PASSWORD,
            config.port
        ),
    );
    app.press(cx, &["enter"]);
    app.click(cx, "conn-test");
    app.wait_until(cx, "the connection test", |app, cx| {
        assert!(!app.has(cx, "conn-test-failed"), "{}", app.situation(cx));
        app.has(cx, "conn-test-passed")
    });
    let passed = super::shortcuts::text_of(&app, cx, "conn-test-passed");
    assert!(
        passed.starts_with("Connected to PostgreSQL 9.1.24 · "),
        "{passed}"
    );
}

/// K84: pg_dump 15 and later stop at once on a server before 9.2. On
/// PostgreSQL 9.1.24 with a pg_dump 17 the backup says so before it runs,
/// naming the 14 found, and does not start; with that one it is ready.
/// Mutation: the dialog's `pg_dump_client_problem` call removed: ready with
/// the 17.
#[gpui_kit::test]
fn an_old_postgresql_server_needs_a_pg_dump_that_reads_it(cx: &mut TestAppContext) {
    use kerno_core::tools::ClientFamily;
    let Some(config) = legacy_postgres("kerno-pg91") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let fake = |name: &str, version: &str| {
        super::tool_wizards::fake_client(&root, name, ClientFamily::Postgres, version, "exit 0")
    };
    let old = fake("old", "pg_dump (PostgreSQL) 14.25");
    let new = fake("new", "pg_dump (PostgreSQL) 17.12");
    let app = connected_as(cx, config);
    app.use_client(cx, ClientFamily::Postgres, &old);
    app.use_client(cx, ClientFamily::Postgres, &new);
    let dialog = app.simple_dialog(cx, "kerno", false).expect("the backup");
    let state = app.wait_backup(cx, &dialog, &["ready", "old client"]);
    let said = format!(
        "This pg_dump (17.12) reads servers from PostgreSQL 9.2 on: it would stop at once on \
         PostgreSQL 9.1.24. Choose a client from 9.1 to 14 with “Local client…”: the one in {} \
         (14.25) works.",
        old.display()
    );
    assert_eq!(state, format!("old client: {said}"));
    assert!(!cx.update(|cx| dialog.read(cx).ready_to_start(cx)));
    app.use_client(cx, ClientFamily::Postgres, &old);
    app.tap(cx, "backup-close");
    let dialog = app.simple_dialog(cx, "kerno", false).expect("the backup");
    let state = app.wait_backup(cx, &dialog, &["ready", "old client"]);
    assert!(state.starts_with("ready: "), "{state}");
}

/// K84: on PostgreSQL 9.2.23 the status names the server "PostgreSQL
/// 9.2.23" (not its whole banner); a drop's confirmation, which cannot list
/// what the drop reaches before 9.3, says so in words naming both releases
/// instead of showing nothing (it is not confirmed); the lock waits list,
/// which needs 9.6, is said to be missing, naming the server. Mutation:
/// `Reached::Unread` keeping no sentence: the confirmation shows no list.
#[gpui_kit::test]
fn an_old_postgresql_server_is_named_and_what_it_lacks_said(cx: &mut TestAppContext) {
    let Some(config) = legacy_postgres("kerno-pg92") else {
        return;
    };
    let app = connected_as(cx, config);
    match app.status(cx, 0) {
        Status::Connected { version } => assert_eq!(version, "PostgreSQL 9.2.23"),
        other => panic!("{other:?}"),
    }
    let path = ["kerno", "shop", "Tables", "orders"];
    app.open_path(cx, &path);
    app.act(cx, Action::Drop, &path);
    app.wait_until(cx, "the drop's confirmation", |app, cx| {
        app.has(cx, "sql-reach")
    });
    assert_eq!(
        app.label_of(cx, "sql-reach"),
        "Listing what a change reaches needs PostgreSQL 9.3 or later; this server is \
         PostgreSQL 9.2.23."
    );
    app.press(cx, &["escape"]);
    app.wait_until(cx, "the confirmation to close", |app, cx| {
        !app.has(cx, "sql-reach")
    });

    app.dispatch(cx, actions::OpenLockManager);
    app.wait_until(cx, "the locks answered", |app, cx| {
        let tab = app.admin(cx);
        cx.update(|cx| tab.read(cx).state(crate::admin::tab::Pane::Locks)) == "missing"
    });
    assert!(!app.has(cx, ("admin-error", crate::admin::tab::Pane::Locks as usize)));
    assert!(app.has(
        cx,
        ("admin-missing", crate::admin::tab::Pane::Locks as usize)
    ));
    // The notice names the server as the status does.
    let tab = app.admin(cx);
    assert_eq!(
        cx.update(|cx| tab.read(cx).server_name(cx)),
        "PostgreSQL 9.2.23"
    );
}
