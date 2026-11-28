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

/// K84: with no client chosen, a backup of PostgreSQL 9.1 takes the newest
/// client that reads it (a stand-in 14.99, not the 99.0 beside it nor any
/// real one of this computer, 15 and later of which refuse 9.1); "Local
/// client…" says the server asks for 9.1 to 14 and marks the 99.0 in words,
/// its Use still on; picked for the connection, it gives the sentence before
/// the run. Mutation: `client_for`'s suitability left out of the rank: the
/// 99.0 is taken.
#[gpui_kit::test]
fn an_old_postgresql_server_takes_a_client_that_reads_it(cx: &mut TestAppContext) {
    use kerno_core::tools::ClientFamily;
    let Some(config) = legacy_postgres("kerno-pg91") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let fake = |name: &str, version: &str| {
        super::tool_wizards::fake_client(&root, name, ClientFamily::Postgres, version, "exit 0")
    };
    let old = fake("old", "pg_dump (PostgreSQL) 14.99");
    let new = fake("new", "pg_dump (PostgreSQL) 99.0");
    let app = connected_as(cx, config);
    cx.update(|cx| {
        AppState::update_settings(cx, |settings| {
            settings.client_folders.push(old.clone());
            settings.client_folders.push(new.clone());
        })
    });
    let dialog = app.backup_dialog(cx, "kerno", false).expect("the wizard");
    let state = app.wait_backup(cx, &dialog, &["ready", "old client"]);
    assert!(
        state.starts_with("ready: ") && state.contains(&old.display().to_string()),
        "{state}"
    );
    app.tap(cx, "backup-local-client");
    assert_eq!(
        app.label_of(cx, "client-server"),
        "Server: PostgreSQL 9.1. pg_dump must be 9.1 to 14."
    );
    let rows = cx.update(|cx| dialog.read(cx).client_rows(cx));
    let row = |dir: &Path| {
        let found = rows.iter().find(|(found, ..)| found == dir).unwrap();
        (found.1, found.2)
    };
    assert_eq!(row(&old), (None, true));
    assert_eq!(
        row(&new),
        (
            Some("does not read this server (it reads PostgreSQL 9.2 and later)"),
            true
        )
    );
    app.tap(cx, "backup-close");

    // Picked for the connection: said before the run.
    let id = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    app.step(cx, |_, cx| {
        app.connections.update(cx, |connections, cx| {
            connections.set_client_dir(&id, Some(new.clone()), cx)
        })
    });
    let dialog = app.backup_dialog(cx, "kerno", false).expect("the wizard");
    let state = app.wait_backup(cx, &dialog, &["ready", "old client"]);
    assert!(
        state.starts_with("old client: This pg_dump (99.0) reads servers from PostgreSQL 9.2 on")
            && state.contains(&format!("the one in {} (14.99) works.", old.display())),
        "{state}"
    );
}

/// K84: the global backup's sentence names its tool, pg_dumpall. Mutation:
/// `pg_client_problem` writing "pg_dump" whatever the tool.
#[gpui_kit::test]
fn an_old_postgresql_server_s_global_backup_names_pg_dumpall(cx: &mut TestAppContext) {
    use crate::backup_dialog::Mode;
    use kerno_core::tools::ClientFamily;
    let Some(config) = legacy_postgres("kerno-pg91") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let new = super::tool_wizards::fake_client(
        &root,
        "new",
        ClientFamily::Postgres,
        "pg_dumpall (PostgreSQL) 17.12",
        "exit 0",
    );
    let app = connected_as(cx, config);
    app.use_client(cx, ClientFamily::Postgres, &new);
    let dialog = app
        .wizard(cx, "kerno", Mode::GlobalBackup)
        .expect("the wizard");
    let state = app.wait_backup(cx, &dialog, &["ready", "old client"]);
    assert!(
        state.starts_with("old client: This pg_dumpall (17.12) reads servers from PostgreSQL 9.2"),
        "{state}"
    );
    assert!(!cx.update(|cx| dialog.read(cx).ready_to_start(cx)));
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

/// Runs `sql` on the legacy PostgreSQL server of `params`, on a session of
/// its own thread (a test that failed still cleans up).
fn on_legacy(params: &kerno_core::config::ConnectParams, sql: &str) {
    use kerno_core::Driver as _;
    let (params, sql) = (params.clone(), sql.to_string());
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let session = kerno_postgres::PostgresDriver
                .connect(&params)
                .await
                .unwrap();
            kerno_core::exec::collect(session.clone(), &sql)
                .await
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
            session.close().await;
        })
    })
    .join()
    .unwrap();
}

/// Drops a scratch schema of a legacy server when it goes, also on a panic.
struct LegacyScratch(kerno_core::config::ConnectParams, &'static str);

impl Drop for LegacyScratch {
    fn drop(&mut self) {
        on_legacy(
            &self.0,
            &format!("DROP SCHEMA IF EXISTS {} CASCADE", self.1),
        );
    }
}

/// K84: a table copied from MySQL to each old PostgreSQL server, mapped as
/// the copy dialog maps it (`read_mapping`): its JSON column becomes the
/// JSON type the target's release holds (`text` on 9.1, `json` on 9.2,
/// `jsonb` from 9.4) with a note, its AUTO_INCREMENT key a `serial` before
/// 10, and every row arrives. Mutation: `for_target` left out of
/// `read_mapping`: 9.1 is mapped `jsonb`, which it does not have.
#[test]
fn a_mysql_table_is_copied_to_every_old_postgresql_server() {
    use kerno_core::Driver as _;
    use kerno_core::transfer::{self, TransferPlan};
    if !testing::available(Engine::MySql) {
        return;
    }
    const SOURCE: &str = "kerno_test_k84_from";
    const TARGET: &str = "kerno_test_k84_to";
    let _source = Scratch::new(
        Engine::MySql,
        &[&format!("DROP DATABASE IF EXISTS {SOURCE}")],
        &[
            &format!("CREATE DATABASE {SOURCE}"),
            &format!(
                "CREATE TABLE {SOURCE}.t (id int AUTO_INCREMENT PRIMARY KEY, doc json, \
                 name varchar(20) NOT NULL)"
            ),
            &format!(
                "INSERT INTO {SOURCE}.t (doc, name) VALUES ('{{\"a\": [1, \"x\"]}}', 'one'), \
                 (NULL, 'two')"
            ),
        ],
    );
    for (name, params) in testing::legacy_postgres() {
        eprintln!("--- {name}");
        on_legacy(&params, &format!("DROP SCHEMA IF EXISTS {TARGET} CASCADE"));
        on_legacy(&params, &format!("CREATE SCHEMA {TARGET}"));
        let _target = LegacyScratch(params.clone(), TARGET);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let source = kerno_mysql::MysqlDriver
                .connect(&testing::params(Engine::MySql))
                .await
                .unwrap();
            let target = kerno_postgres::PostgresDriver
                .connect(&params)
                .await
                .unwrap();
            let (transfers, _) = crate::transfer_dialog::read_mapping(
                &*source,
                &*target,
                Engine::MySql,
                Engine::Postgres,
                vec![TableRef::new(SOURCE, "t")],
                TARGET,
            )
            .await
            .unwrap();
            let (major, minor, _) = target.server().version_number;
            let expected = match (major, minor) {
                (9, 1) => "text",
                (9, 2..=3) => "json",
                _ => "jsonb",
            };
            let doc = (transfers[0].columns.iter())
                .find(|column| column.source.name == "doc")
                .unwrap();
            assert_eq!(doc.target_type, expected, "{name}");
            assert_eq!(
                doc.note.is_some(),
                expected != "jsonb",
                "{name}: {:?}",
                doc.note
            );
            let plan = TransferPlan::new(transfers, TARGET);
            let report =
                transfer::run(source.clone(), target.clone(), plan, |_| {}, Arc::default())
                    .await
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(report.succeeded(), "{name}: {}", report.text());
            let read = kerno_core::exec::collect(
                target.clone(),
                &format!("SELECT id::text, doc::text, name FROM {TARGET}.t ORDER BY id"),
            )
            .await
            .unwrap()
            .results
            .remove(0)
            .rows();
            assert_eq!(read.len(), 2, "{name}");
            assert_eq!(read[0][2].as_deref(), Some("one"));
            assert!(
                read[0][1]
                    .as_deref()
                    .is_some_and(|doc| doc.contains("\"a\"")),
                "{name}: {read:?}"
            );
            assert_eq!(read[1][1], None);
            let structure = target
                .table_structure(&TableRef::new(TARGET, "t"))
                .await
                .unwrap();
            let numbering = if major >= 10 {
                kerno_core::schema::ColumnGeneration::IdentityByDefault
            } else {
                kerno_core::schema::ColumnGeneration::AutoIncrement
            };
            assert_eq!(structure.columns[0].generation, Some(numbering), "{name}");
            source.close().await;
            target.close().await;
        });
    }
}
