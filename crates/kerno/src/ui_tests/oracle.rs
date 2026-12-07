//! Oracle in the app, as a preview (K89 O4, D-163): the dialog, the rights
//! of a careful connection, Stop, plans, the tree, edits, structure and the
//! admin tab, against `kerno-oracle` (`scripts/test-env.sh up --oracle`);
//! each test skips when the container is down. Scratch objects live in
//! `KERNO_TEST` or are users named `KERNO_TEST_*`, dropped by the test that
//! made them, also when it fails; the fixture (`SHOP`, `ANALYTICS`,
//! `KERNO.SAMPLE_TYPES`) is never written.

use super::tool_wizards::paints;
use super::*;
use crate::connections::manager::LoginRights;

const ORA: Engine = Engine::Oracle;

/// The fixture's user that may only read `SHOP` (and insert into
/// `SHOP.AUDIT_LOG`, which the fixture grants it).
const READER: (&str, &str) = ("kerno_readonly", "kerno_ro_pw");

/// The compose file's `ORACLE_PASSWORD` (SYS and SYSTEM of the test server).
const SYSTEM_PASSWORD: &str = "kerno_test_pw";

/// Runs `sql` as SYSTEM through Kerno's own driver; `Err` with the server's
/// words when it fails.
pub(super) fn as_system(sql: &str) -> Result<String, String> {
    use kerno_core::Driver as _;
    let sql = sql.to_string();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let params = kerno_core::config::ConnectParams {
                user: "system".into(),
                password: Some(Secret::new(SYSTEM_PASSWORD)),
                ..testing::params(ORA)
            };
            let session = kerno_oracle::OracleDriver
                .connect(&params)
                .await
                .map_err(|error| error.to_string())?;
            let collected = kerno_core::exec::collect(session.clone(), sql).await;
            session.close().await;
            let collected = collected.map_err(|error| error.to_string())?;
            Ok(collected
                .results
                .last()
                .and_then(|result| result.rows().first().and_then(|row| row.first().cloned()))
                .flatten()
                .unwrap_or_default())
        })
    })
    .join()
    .expect("the statement ran")
}

/// Users and objects of one test made as SYSTEM, dropped when it ends,
/// whether it passed or not (errors of the cleanup ignored: an earlier run
/// may have left nothing).
pub(super) struct SystemScratch(Vec<String>);

impl SystemScratch {
    pub(super) fn new(cleanup: &[&str], setup: &[&str]) -> Self {
        for sql in cleanup {
            let _ = as_system(sql);
        }
        for sql in setup {
            as_system(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        Self(cleanup.iter().map(|sql| sql.to_string()).collect())
    }
}

impl Drop for SystemScratch {
    fn drop(&mut self) {
        for sql in &self.0 {
            let owned = sql.clone();
            // A killed session goes a moment after the kill returns: the
            // drop of its user is tried again (ORA-01940 meanwhile).
            let done = std::thread::spawn(move || {
                (0..20).any(|_| {
                    let dropped = as_system(&owned);
                    if dropped.as_ref().is_err_and(|e| e.contains("01940")) {
                        std::thread::sleep(Duration::from_millis(300));
                        return false;
                    }
                    true
                })
            })
            .join();
            if !matches!(done, Ok(true)) {
                eprintln!("cleanup did not run: {sql}");
            }
        }
    }
}

/// A scratch user named `KERNO_TEST_*` that may log in, with `grants`.
pub(super) fn scratch_user(name: &str, grants: &[&str]) -> SystemScratch {
    // Its sessions end first: the app's close their connections on their
    // own time, and a user with a session is not dropped (ORA-01940).
    let drop = format!(
        "BEGIN FOR s IN (SELECT sid, serial# AS serial FROM v$session \
         WHERE username = UPPER('{name}')) LOOP EXECUTE IMMEDIATE \
         'ALTER SYSTEM KILL SESSION ''' || s.sid || ',' || s.serial || ''' IMMEDIATE'; \
         END LOOP; EXECUTE IMMEDIATE 'DROP USER {name} CASCADE'; END;"
    );
    let mut setup = vec![
        format!("CREATE USER {name} IDENTIFIED BY \"kerno_test_pw\""),
        format!("GRANT CREATE SESSION TO {name}"),
    ];
    setup.extend(grants.iter().map(|grant| grant.replace("{user}", name)));
    let setup: Vec<&str> = setup.iter().map(String::as_str).collect();
    SystemScratch::new(&[&drop], &setup)
}

/// The test connection as `user`.
pub(super) fn as_user(user: &str, password: &str) -> (ConnectionConfig, Secrets) {
    (
        ConnectionConfig {
            user: user.into(),
            ..testing::config(ORA)
        },
        Secrets {
            password: Some(Secret::new(password)),
            ..Secrets::default()
        },
    )
}

/// Opens the app on the test server with `config` and `secrets`, connected.
pub(super) fn connected_with(
    cx: &mut TestAppContext,
    config: ConnectionConfig,
    secrets: Secrets,
) -> Fixture {
    let storage = memory_storage();
    let id = storage.save_connection(None, &config).unwrap();
    let app = open(cx, storage);
    let store = cx.update(|cx| AppState::get(cx).secrets.clone());
    kerno_core::secrets::save_secrets(store.as_ref(), &id, &secrets).unwrap();
    app.step(cx, |window, cx| {
        window.double_click(("connection", 0usize), cx)
    });
    app.wait_until(cx, "the connection", |app, cx| {
        assert!(
            !matches!(app.status(cx, 0), Status::Failed { .. }),
            "{:?}",
            app.status(cx, 0)
        );
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
    app
}

/// What the check of the first connection's user found (D-163).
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

/// Waits a little for a check that should say nothing.
fn settle(cx: &mut TestAppContext) {
    std::thread::sleep(Duration::from_millis(1200));
    cx.run_until_parked();
}

/// The plan's O4 (D-163): Oracle's card says Preview and has no logo of
/// Oracle's; the dialog asks for a service name or a SID, offers the
/// SYSDBA and SYSOPER roles, reads a JDBC URL and a connect descriptor, says
/// what its TLS levels do and what a read-only connection is; the test names
/// Oracle; saving and connecting opens the tree on the pluggable database.
/// Mutations: `Engine::ALL` without Oracle (no card), the descriptor parser
/// not called (the paste fills nothing), the read-only sentence not drawn,
/// the SID kept in the Database field (the SID connection fails).
#[gpui_kit::test]
fn an_oracle_connection_is_made_tested_and_opened(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let app = open(cx, memory_storage());
    app.press(cx, &["secondary-n"]);
    assert!(app.has(cx, "engine-preview-oracle"), "marked Preview");
    assert!(app.has(cx, "engine-preview-sqlserver"));
    app.click(cx, "engine-oracle");
    assert!(app.has(cx, "conn-oracle-target"));
    assert!(app.has(cx, "conn-oracle-role"));
    assert!(
        !app.has(cx, "conn-database-load"),
        "no list before a service"
    );
    assert!(paints(
        &app,
        cx,
        "A tnsnames.ora alias fills the fields from the menu beside Host"
    ));

    // A connect descriptor naming a service fills the fields (a JDBC URL
    // with a SID: the form's unit test).
    app.click(cx, "conn-url");
    app.type_text(
        cx,
        &format!(
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT={}))\
             (CONNECT_DATA=(SERVICE_NAME={})))",
            testing::port(ORA),
            testing::ORACLE_SERVICE
        ),
    );
    app.press(cx, &["enter"]);
    assert!(paints(&app, cx, "Filled from the URL"));
    for (field, text) in [
        ("conn-user", "kerno".to_string()),
        ("conn-password", testing::DB_PASSWORD.to_string()),
    ] {
        app.click(cx, field);
        app.press(cx, &["secondary-a", "backspace"]);
        app.type_text(cx, &text);
    }

    // Read-only: what it is on Oracle, in one sentence.
    assert!(!app.has(cx, "conn-read-only-limit"));
    app.click(cx, "conn-read-only");
    assert!(app.has(cx, "conn-read-only-limit"));
    assert!(paints(
        &app,
        cx,
        "A read-only Oracle connection is Kerno's refusal"
    ));
    assert!(paints(&app, cx, "The guarantee is a read-only user"));

    // The TLS tab says what Oracle's driver does with each level.
    app.click_label(cx, "SSL / TLS");
    app.click_label(cx, "prefer");
    assert!(paints(&app, cx, "prefer has nothing to try first"));
    app.click_label(cx, "verify-ca");
    assert!(paints(
        &app,
        cx,
        "require and verify-ca are verify-full here"
    ));
    assert!(paints(&app, cx, "is added to the public authorities"));
    assert!(paints(&app, cx, "Stop needs the ALTER SYSTEM privilege"));
    app.click_label(cx, "disable");
    app.click_label(cx, "General");

    app.click(cx, "conn-test");
    app.wait_until(cx, "the test", |app, cx| {
        assert!(!app.has(cx, "conn-test-failed"), "the test failed");
        app.has(cx, "conn-test-passed")
    });
    assert!(paints(&app, cx, "Oracle"));
    app.click(cx, "conn-save-connect");
    app.wait_until(cx, "the connection", |app, cx| {
        let listed = cx.update(|cx| !app.connections.read(cx).saved().is_empty());
        listed && matches!(app.status(cx, 0), Status::Connected { .. })
    });
    let stored = app.storage.connections().unwrap();
    let config = &stored[0].config;
    assert_eq!(config.engine, ORA);
    assert!(config.read_only);
    assert_eq!(config.database.as_deref(), Some(testing::ORACLE_SERVICE));
    assert_eq!(
        (config.host.as_str(), config.port),
        ("127.0.0.1", testing::port(ORA))
    );
    assert!(!config.options.contains_key("sid"));
    app.wait_until(cx, "the tree", |app, cx| app.tree(cx).len() > 1);
    assert_eq!(
        app.tree(cx)[0].trim(),
        testing::ORACLE_SERVICE,
        "{:#?}",
        app.tree(cx)
    );
}

/// The form keeps a SID and a role in options of their own, refuses them
/// among the free options, and a SID connection connects (to the root
/// container, whose service is `FREE`). Mutation: the SID left in the
/// Database field (the descriptor names a service `FREE`, which the
/// listener does not have).
#[gpui_kit::test]
fn a_sid_connection_connects_and_its_options_are_the_form_s(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let mut form = crate::connections::form::ConnectionForm::new(ORA);
    form.host = "127.0.0.1".into();
    form.port = testing::port(ORA).to_string();
    form.user = "kerno".into();
    form.password = testing::DB_PASSWORD.into();
    form.database = "FREE".into();
    form.oracle_sid = true;
    form.role = "SYSDBA".into();
    let (config, _) = form.build().unwrap();
    assert_eq!(config.database, None);
    assert_eq!(config.options.get("sid").map(String::as_str), Some("FREE"));
    assert_eq!(
        config.options.get("role").map(String::as_str),
        Some("sysdba")
    );
    let back = crate::connections::form::ConnectionForm::from_saved(&config, &Secrets::default());
    assert_eq!(
        (back.database.as_str(), back.oracle_sid, back.role.as_str()),
        ("FREE", true, "SYSDBA")
    );
    assert!(back.options.is_empty(), "{}", back.options);
    let mut typed = back.clone();
    typed.options = "sid=OTHER".into();
    assert!(typed.build().is_err());
    let mut empty = back.clone();
    empty.database.clear();
    assert!(empty.build().is_err());

    // KERNO is a local user of the pluggable database: on the root's SID
    // the listener answers and the login is refused in words, which proves
    // the SID went into the descriptor (a service FREE does not exist).
    let (mut sid, _) = {
        let mut plain = back.clone();
        plain.role.clear();
        plain.build().unwrap()
    };
    sid.name = "sid".into();
    let storage = memory_storage();
    let id = storage.save_connection(None, &sid).unwrap();
    let app = open(cx, storage);
    let store = cx.update(|cx| AppState::get(cx).secrets.clone());
    kerno_core::secrets::save_secrets(store.as_ref(), &id, &testing::secrets()).unwrap();
    app.step(cx, |window, cx| {
        window.double_click(("connection", 0usize), cx)
    });
    app.wait_until(cx, "the attempt", |app, cx| {
        matches!(
            app.status(cx, 0),
            Status::Failed { .. } | Status::Connected { .. }
        )
    });
    let Status::Failed { message } = app.status(cx, 0) else {
        panic!("KERNO is no user of the root container");
    };
    assert!(message.contains("01017"), "{message}");
    assert!(!message.contains("not registered"), "{message}");
}

/// Read-only, honestly (D-155, D-163): a careful connection reads its
/// user's rights at connect. KERNO (it holds CREATE privileges) is warned
/// about once, in words that say the read-only session stops less than it
/// sounds; the fixture's reader is warned too (an INSERT granted on
/// SHOP.AUDIT_LOG); a 23ai read-only user is not, nor a user with nothing
/// but CREATE SESSION; a connection that is not careful reads nothing.
/// Mutations: the driver's `'none'` removed (the read-only user is "could
/// not check"), the app's prefixes without "has " (KERNO is "could not
/// check"); the words are `rights_message`'s unit test.
#[gpui_kit::test]
fn a_careful_connection_says_when_its_user_can_write(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _ro = scratch_user(
        "kerno_test_ro",
        &[
            "GRANT CREATE TABLE TO {user}",
            "ALTER USER {user} READ ONLY",
        ],
    );
    let _plain = scratch_user("kerno_test_plain", &[]);
    let careful = |user: &str, password: &str| {
        let (config, secrets) = as_user(user, password);
        (
            ConnectionConfig {
                read_only: true,
                ..config
            },
            secrets,
        )
    };
    let (config, secrets) = careful("kerno", testing::DB_PASSWORD);
    let app = connected_with(cx, config, secrets);
    app.wait_until(cx, "the warning", |app, cx| {
        notification_count(app, cx) == 1
    });
    let right = writes_because(&app, cx).unwrap_or_default();
    assert!(right.starts_with("has the privilege "), "{right}");
    app.press(cx, &["secondary-t"]);
    assert!(
        app.status_says(cx, "read-only, but the user can write"),
        "{:?}",
        app.status_bar(cx)
    );

    let (config, secrets) = careful(READER.0, READER.1);
    let reader = connected_with(cx, config, secrets);
    reader.wait_until(cx, "the reader's warning", |app, cx| {
        notification_count(app, cx) == 1
    });
    assert_eq!(
        writes_because(&reader, cx).as_deref(),
        Some("may INSERT rows of SHOP.AUDIT_LOG")
    );

    for user in ["kerno_test_ro", "kerno_test_plain"] {
        let (config, secrets) = careful(user, "kerno_test_pw");
        let quiet = connected_with(cx, config, secrets);
        settle(cx);
        assert_eq!(notification_count(&quiet, cx), 0, "{user}");
        assert_eq!(writes_because(&quiet, cx), None, "{user}");
    }

    // Production asks twice before a write: careful too; local is not.
    let (config, secrets) = as_user("kerno", testing::DB_PASSWORD);
    let production = connected_with(
        cx,
        ConnectionConfig {
            environment: "production".into(),
            ..config.clone()
        },
        secrets.clone(),
    );
    production.wait_until(cx, "the warning", |app, cx| {
        notification_count(app, cx) == 1
    });
    let local = connected_with(cx, config, secrets);
    settle(cx);
    assert_eq!(notification_count(&local, cx), 0);
}

/// Stop (D-161, D-163): in the user's open transaction, a statement that
/// waits reads the Stop only when the wait ends; the tab says "Stopping…",
/// shows Oracle's notice while the statement goes on, and offers
/// "Disconnect this tab", which says what is lost and, confirmed, frees the
/// tab at once; the next statement runs on a new connection, where the
/// uncommitted row is not. Mutations: `offers_disconnect` always false (no
/// button), `disconnect_tab` running `close_session` (it waits behind the
/// statement: the run does not end).
#[gpui_kit::test]
fn a_stop_oracle_has_not_read_offers_to_disconnect_the_tab(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    // A run just before this one left its disconnected session asleep on
    // the server for up to 25 s, its insert's lock on the table held: the
    // drop waits for it (ORA-00054), else the create below fails.
    let waited = std::time::Instant::now();
    while as_system("DROP TABLE kerno_test.kerno_test_stop PURGE")
        .is_err_and(|error| error.contains("ORA-00054"))
        && waited.elapsed() < Duration::from_secs(40)
    {
        std::thread::sleep(Duration::from_secs(1));
    }
    let _table = SystemScratch::new(
        &["DROP TABLE kerno_test.kerno_test_stop PURGE"],
        &["CREATE TABLE kerno_test.kerno_test_stop (id NUMBER)"],
    );
    let app = connected_as(
        cx,
        ConnectionConfig {
            auto_commit: Some(false),
            ..testing::config(ORA)
        },
    );
    app.run_in_new_tab(
        cx,
        "INSERT INTO kerno_test.kerno_test_stop VALUES (1);\n\
         BEGIN DBMS_SESSION.SLEEP(25); END;\n/\n",
        "secondary-shift-enter",
    );
    app.wait_until(cx, "the sleep to start", |app, cx| {
        app.running(cx) && running_on_server(ORA, "SLEEP(25)")
    });
    app.press(cx, &["secondary-."]);
    let tab = app.tab(cx);
    assert!(cx.update(|cx| tab.read(cx).stopping()), "Stopping…");
    app.wait_until(cx, "the offer to disconnect", |app, cx| {
        app.has(cx, "tab-disconnect")
    });
    app.wait_until(cx, "Oracle's notice", |_, cx| {
        cx.update(|cx| tab.read(cx).messages())
            .iter()
            .any(|message| message.contains("Oracle has not stopped this statement yet"))
    });
    assert!(app.running(cx), "the statement goes on");
    app.click(cx, "tab-disconnect");
    assert!(paints(&app, cx, "its uncommitted changes are lost"));
    let started = std::time::Instant::now();
    app.click(cx, "disconnect-confirm");
    app.wait_until(cx, "the tab to be free", |app, cx| !app.running(cx));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert!(!app.has(cx, "tab-disconnect"));
    let messages = cx.update(|cx| tab.read(cx).messages());
    assert!(
        messages
            .iter()
            .any(|message| message.contains("This tab was disconnected")),
        "{messages:?}"
    );
    // Nothing of the transaction was committed.
    assert_eq!(
        as_system("SELECT COUNT(*) FROM kerno_test.kerno_test_stop").unwrap(),
        "0"
    );
}

/// The tree (D-163), DBeaver's shape: the pluggable database, its schemas
/// (KERNO's first), Oracle's own folded; under a schema Packages (each with
/// its routines), Synonyms, no Extensions; an invalid package or view is
/// marked and compiled again from its menu, in a query tab where the errors
/// show with their line; a drop says Oracle's words (`CASCADE CONSTRAINTS`,
/// the recycle bin); renames, cascades of other kinds and a new database are
/// refused in Oracle's words. Mutations: the Packages folder not built, the
/// mark not set (no Compile), `drop_cascade_sql` left at the default
/// (` CASCADE` after a table), the compare's refusal naming SQL Server.
#[gpui_kit::test]
fn the_tree_shows_packages_marks_what_does_not_compile_and_speaks_oracle(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _objects = SystemScratch::new(
        &[
            "DROP PACKAGE kerno.kerno_test_pkg",
            "DROP VIEW kerno.kerno_test_bad_v",
            "DROP TABLE kerno_test.kerno_test_items PURGE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_items (id NUMBER PRIMARY KEY, name VARCHAR2(20))",
            "CREATE PACKAGE kerno.kerno_test_pkg AS PROCEDURE ping; FUNCTION two RETURN NUMBER; END;",
            "CREATE PACKAGE BODY kerno.kerno_test_pkg AS PROCEDURE ping IS BEGIN missing_thing; END; \
             FUNCTION two RETURN NUMBER IS BEGIN RETURN 2; END; END;",
            "CREATE FORCE VIEW kerno.kerno_test_bad_v AS SELECT * FROM kerno_test.kerno_test_nothing",
        ],
    );
    let app = connected(cx, ORA);
    let db = testing::ORACLE_SERVICE;
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "SHOP")
    });
    let tree = app.tree(cx);
    assert_eq!(tree[1].trim(), "KERNO", "{tree:#?}");
    assert!(
        tree.iter()
            .any(|row| row.trim().starts_with("System schemas")),
        "{tree:#?}"
    );
    assert!(
        app.why_not(cx, Action::CreateDatabase, &[db])
            .is_some_and(|why| why.contains("administrator"))
    );
    app.toggle(cx, &[db, "SHOP"]);
    app.wait_until(cx, "the folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Packages"))
    });
    let tree = app.tree(cx);
    for folder in [
        "Tables",
        "Views",
        "Materialized views",
        "Packages",
        "Synonyms",
        "Types",
    ] {
        assert!(
            tree.iter().any(|row| row.trim().starts_with(folder)),
            "{folder}: {tree:#?}"
        );
    }
    assert!(!tree.iter().any(|row| row.trim().starts_with("Extensions")));
    app.toggle(cx, &[db, "SHOP", "Packages"]);
    app.toggle(cx, &[db, "SHOP", "Packages", "ORDER_API"]);
    let members = app
        .tree(cx)
        .iter()
        .filter(|row| row.starts_with("        ") && row.contains('('))
        .count();
    assert!(members >= 1, "{:#?}", app.tree(cx));

    app.toggle(cx, &[db, "KERNO"]);
    app.wait_until(cx, "KERNO's folders", |app, cx| {
        app.tree(cx)
            .iter()
            .filter(|row| row.trim().starts_with("Packages"))
            .count()
            == 2
    });
    app.toggle(cx, &[db, "KERNO", "Packages"]);
    app.toggle(cx, &[db, "KERNO", "Views"]);
    app.toggle(cx, &[db, "KERNO_TEST"]);
    app.wait_until(cx, "the scratch folders", |app, cx| {
        app.tree(cx)
            .iter()
            .filter(|row| row.trim().starts_with("Tables"))
            .count()
            == 3
    });
    app.toggle(cx, &[db, "KERNO_TEST", "Tables"]);
    let package = [db, "KERNO", "Packages", "KERNO_TEST_PKG"];
    let view = [db, "KERNO", "Views", "KERNO_TEST_BAD_V"];
    let table = [db, "KERNO_TEST", "Tables", "KERNO_TEST_ITEMS"];
    let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
    for path in [&package, &view] {
        let row = app.tree_row(cx, path);
        let hint = cx.update(|cx| navigator.read(cx).hint_at(row, cx));
        assert_eq!(hint.as_deref(), Some("invalid"), "{path:?}");
    }
    let row = app.tree_row(cx, &table);
    assert_eq!(cx.update(|cx| navigator.read(cx).hint_at(row, cx)), None);
    assert_eq!(app.why_not(cx, Action::Compile, &package), None);
    app.act(cx, Action::Compile, &package);
    app.wait_until(cx, "the compile", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    let tab = app.tab(cx);
    let messages = cx.update(|cx| tab.read(cx).messages());
    assert!(
        messages
            .iter()
            .any(|message| message.contains("MISSING_THING")),
        "{messages:?} {:?} {:?} {:?}",
        app.outcomes(cx),
        cx.update(|cx| tab.read(cx).failures()),
        app.active_query(cx)
    );
    assert!(
        messages.iter().any(|message| message.contains("line ")),
        "{messages:?}"
    );

    // Oracle's words for what goes along, and what it cannot do.
    assert_eq!(app.why_not(cx, Action::DropCascade, &table), None);
    assert_eq!(
        app.why_not(cx, Action::DropCascade, &view),
        Some(kerno_oracle::NO_CASCADE)
    );
    assert_eq!(
        app.why_not(cx, Action::Rename, &view),
        Some(kerno_oracle::RENAME_BY_OWNER)
    );
    app.act(cx, Action::DropCascade, &table);
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
    assert!(paints(&app, cx, "CASCADE CONSTRAINTS"));
    assert!(paints(&app, cx, "keeps the table in the recycle bin"));
    app.press(cx, &["escape"]);
    // Compared with another Oracle schema since D-174.
    assert_eq!(
        app.why_not(cx, Action::CompareWith, &[db, "KERNO_TEST"]),
        None
    );
}

/// The data tab (D-161, D-163): a table without a key is edited through
/// its ROWID, said in the tab; the ROWID is read but never shown; the edit's
/// `WHERE` names the ROWID and the values the row was read with; an empty
/// text is written NULL. A table with a key is matched by its key alone.
/// Mutations: `row_order` without `keyless_identity` (read-only, "no primary
/// key"), `with_locator` not called (a third column shown), the identity
/// note not drawn.
#[gpui_kit::test]
fn a_table_without_a_key_is_edited_through_its_rowid(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _table = SystemScratch::new(
        &["DROP TABLE kerno_test.kerno_test_loose PURGE"],
        &[
            "CREATE TABLE kerno_test.kerno_test_loose (a NUMBER, b VARCHAR2(10))",
            "INSERT INTO kerno_test.kerno_test_loose VALUES (1, 'x')",
            "INSERT INTO kerno_test.kerno_test_loose VALUES (2, 'y')",
        ],
    );
    let app = connected(cx, ORA);
    app.open_table(cx, "KERNO_TEST", "KERNO_TEST_LOOSE", RelationKind::Table);
    app.wait_for_rows(cx, "Rows 1–2 of 2");
    assert!(!app.has(cx, "data-read-only"));
    assert!(app.has(cx, "data-identity-note"));
    let rows = app.data_rows(cx);
    assert!(rows.iter().all(|row| row.len() <= 3), "{rows:?}");
    assert!(
        !rows.iter().flatten().any(|cell| cell.starts_with("AAA")),
        "the ROWID is not shown: {rows:?}"
    );
    // Rows come in ROWID order, which is not the order of the inserts when
    // other tests write at the same time (seen under parallel runs).
    let first = rows
        .iter()
        .position(|row| row.iter().any(|cell| cell == "x"))
        .expect("the row of 'x'");
    app.type_in_cell(cx, first, 2, "z", "enter");
    app.type_in_cell(cx, 1 - first, 2, "", "enter");
    assert_eq!(app.pending(cx), 2);
    let tab = app.data(cx);
    let (_, mut statements) = cx.update(|cx| tab.read(cx).pending_sql(cx)).unwrap();
    // In the rows' order: the `'z'` one first, whichever row it is.
    statements.sort_by_key(|statement| !statement.contains("'z'"));
    assert!(
        statements[0].starts_with("UPDATE KERNO_TEST.KERNO_TEST_LOOSE SET B = 'z' WHERE ROWID = '"),
        "{statements:?}"
    );
    assert!(
        statements[0].ends_with("AND A = 1 AND B = 'x'"),
        "{statements:?}"
    );
    assert!(statements[1].contains("SET B = NULL"), "{statements:?}");
    app.click(cx, "data-apply");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the applied edits", |app, cx| app.pending(cx) == 0);
    assert_eq!(
        as_system("SELECT b FROM kerno_test.kerno_test_loose WHERE a = 1").unwrap(),
        "z"
    );
    assert_eq!(
        as_system("SELECT NVL(b, 'null') FROM kerno_test.kerno_test_loose WHERE a = 2").unwrap(),
        "null"
    );
}

/// A view's rows are read as they come, never by a `ROWID` Oracle refuses
/// to give for a view with `GROUP BY` (ORA-01446) or a join without a
/// key-preserved table (ORA-01445): the tab showed the server's error
/// instead of the rows (review of K89 O4, D-166). Mutation: `row_order`
/// taking the dialect's keyless identity whatever the kind.
#[gpui_kit::test]
fn a_view_without_a_rowid_shows_its_rows(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _objects = SystemScratch::new(
        &[
            "DROP VIEW kerno_test.kerno_test_grouped",
            "DROP TABLE kerno_test.kerno_test_grouping PURGE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_grouping (a NUMBER)",
            "INSERT INTO kerno_test.kerno_test_grouping VALUES (1)",
            "INSERT INTO kerno_test.kerno_test_grouping VALUES (1)",
            "INSERT INTO kerno_test.kerno_test_grouping VALUES (2)",
            "CREATE VIEW kerno_test.kerno_test_grouped AS \
             SELECT a, COUNT(*) n FROM kerno_test.kerno_test_grouping GROUP BY a",
        ],
    );
    let app = connected(cx, ORA);
    app.open_table(cx, "KERNO_TEST", "KERNO_TEST_GROUPED", RelationKind::View);
    app.wait_for_rows(cx, "Rows 1–2 of 2");
    assert!(!app.has(cx, "data-identity-note"));
    let rows = app.data_rows(cx);
    assert!(rows.iter().all(|row| row.len() <= 3), "{rows:?}");
}

/// The structure tab and its form (D-161, D-163): Oracle's DDL commits
/// before and after itself, and the confirmation says so before the user
/// confirms; a column is not moved (said); a new table starts with Oracle's
/// own integer, not `bigint`. Mutations: the confirmation's explanation
/// left to the generic words, the new table's `bigint` kept.
#[gpui_kit::test]
fn the_structure_form_says_a_change_cannot_be_undone(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _table = SystemScratch::new(
        &["DROP TABLE kerno_test.kerno_test_form PURGE"],
        &["CREATE TABLE kerno_test.kerno_test_form (id NUMBER PRIMARY KEY, qty NUMBER)"],
    );
    let app = connected(cx, ORA);
    app.open_structure(cx, "KERNO_TEST", "KERNO_TEST_FORM", RelationKind::Table);
    app.wait_for_structure(cx);
    let ddl = app.structure_ddl(cx);
    assert!(
        ddl.contains("CREATE TABLE \"KERNO_TEST\".\"KERNO_TEST_FORM\""),
        "{ddl}"
    );
    app.click(cx, "structure-edit");
    app.wait_for_editor(cx);
    let editor = app.editor(cx);
    let refused = cx.update(|cx| editor.read(cx).reorder_refused(cx));
    assert!(refused.is_some_and(|why| why.contains("cannot move a column")));
    app.fill_in(cx, ("column-default", 1usize), "0");
    let sql = app
        .editor_sql(cx)
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    assert!(sql.contains("MODIFY"), "{sql}");
    app.click(cx, "editor-apply");
    assert!(paints(&app, cx, "a structure change cannot be undone"));
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the default", |_, _| {
        as_system(
            "SELECT COUNT(*) FROM dba_tab_columns WHERE owner = 'KERNO_TEST' \
             AND table_name = 'KERNO_TEST_FORM' AND column_name = 'QTY' \
             AND data_default IS NOT NULL",
        )
        .is_ok_and(|n| n == "1")
    });
    // A new table's first column is Oracle's integer.
    app.toggle(cx, &[testing::ORACLE_SERVICE, "KERNO_TEST"]);
    app.wait_until(cx, "the folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Tables"))
    });
    app.act(
        cx,
        Action::CreateTable,
        &[testing::ORACLE_SERVICE, "KERNO_TEST", "Tables"],
    );
    app.wait_for_editor(cx);
    app.fill_in(cx, "editor-name", "KERNO_TEST_NEW");
    let sql = app
        .editor_sql(cx)
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    assert!(sql.contains("ID NUMBER(19)"), "{sql}");
    assert!(!sql.contains("bigint"), "{sql}");
}

/// The query tab (D-155, D-163): a script with a PL/SQL block ended by its
/// `/` line, `DBMS_OUTPUT` in the messages, a `CREATE PROCEDURE` that does
/// not compile said with its line, several results, an error marked; the
/// schema picker enters a schema with `CURRENT_SCHEMA` (PostgreSQL's
/// `search_path` was sent before). Mutation: Oracle's `working_schema_sql`
/// removed (the default sends `SET search_path`, the tab fails).
#[gpui_kit::test]
fn the_query_tab_speaks_pl_sql(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _scratch = SystemScratch::new(&["DROP PROCEDURE kerno_test.kerno_test_broken"], &[]);
    let app = connected(cx, ORA);
    app.run_in_new_tab(
        cx,
        "BEGIN\n  DBMS_OUTPUT.PUT_LINE('hello from the block');\nEND;\n/\n\
         CREATE OR REPLACE PROCEDURE kerno_test.kerno_test_broken IS\nBEGIN\n  nothing_here;\nEND;\n/\n\
         SELECT 1 AS one FROM dual;\nSELECT 2 AS two FROM dual;\n",
        "secondary-shift-enter",
    );
    app.wait_until(cx, "the script", |app, cx| {
        !app.running(cx) && app.outcomes(cx).len() == 4
    });
    let outcomes = app.outcomes(cx);
    assert_eq!(&outcomes[2..], ["1 rows", "1 rows"], "{outcomes:?}");
    let tab = app.tab(cx);
    let messages = cx.update(|cx| tab.read(cx).messages());
    assert!(
        messages.iter().any(|m| m.contains("hello from the block")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("line 3") && m.contains("NOTHING_HERE")),
        "{messages:?}"
    );

    // The schema picker: the tab's session works in SHOP.
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "SHOP")
    });
    app.act(cx, Action::SetDefault, &[testing::ORACLE_SERVICE, "SHOP"]);
    app.click(cx, "query-editor");
    app.press(cx, &["secondary-a"]);
    app.type_text(cx, "SELECT COUNT(*) AS n FROM customers");
    app.press(cx, &["secondary-enter"]);
    app.wait_until(cx, "the run in SHOP", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert_eq!(app.outcomes(cx), ["1 rows"]);
    assert_eq!(app.result(cx, 0, 1).1, vec![vec![Some("500".to_string())]]);

    // An error is marked where the server says.
    app.run_in_new_tab(cx, "SELECT no_such_column FROM dual", "secondary-enter");
    app.wait_until(cx, "the failure", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert!(
        app.outcomes(cx)[0].starts_with("failed"),
        "{:?}",
        app.outcomes(cx)
    );
}

/// Plans (D-161, D-163): `EXPLAIN PLAN` writes `PLAN_TABLE`, so on a
/// read-only connection it is refused as the write it is, and on production
/// it is asked first; on a local connection the plan is a tree. The actual
/// plan of a user without `SELECT_CATALOG_ROLE` is refused in words naming
/// it. Mutation: Oracle's `estimated_plan_runs_nothing` true (the plan runs
/// on the read-only connection).
#[gpui_kit::test]
fn explain_plan_is_the_write_it_is(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let read = "SELECT c.email FROM shop.customers c WHERE c.id < 10";
    let plan = |app: &Fixture, cx: &mut TestAppContext, keys: &str| {
        app.run_in_new_tab(cx, read, keys);
        app.wait_until(cx, "the plan", |app, cx| {
            app.has(cx, "sql-confirm") || (!app.outcomes(cx).is_empty() && !app.running(cx))
        });
        match app.has(cx, "sql-confirm") {
            true => "asked".to_string(),
            false => app.outcomes(cx).pop().unwrap(),
        }
    };
    let local = connected(cx, ORA);
    let outcome = plan(&local, cx, "secondary-e");
    assert!(outcome.starts_with("plan, "), "local: {outcome}");
    let read_only = connected_as(
        cx,
        ConnectionConfig {
            read_only: true,
            ..testing::config(ORA)
        },
    );
    let outcome = plan(&read_only, cx, "secondary-e");
    assert!(outcome.starts_with("failed"), "read-only: {outcome}");
    let production = connected_as(
        cx,
        ConnectionConfig {
            environment: "production".into(),
            ..testing::config(ORA)
        },
    );
    assert_eq!(plan(&production, cx, "secondary-e"), "asked");
    production.press(cx, &["escape"]);
    let (config, secrets) = as_user(READER.0, READER.1);
    let reader = connected_with(cx, config, secrets);
    let outcome = plan(&reader, cx, "secondary-shift-e");
    assert!(outcome.starts_with("failed"), "reader: {outcome}");
    let tab = reader.tab(cx);
    let messages = format!("{:?}", cx.update(|cx| tab.read(cx).failures()));
    assert!(messages.contains("SELECT_CATALOG_ROLE"), "{messages}");
}

/// The administration tab (D-161, D-163): sessions, locks, roles, sizes and
/// settings read as KERNO (`SELECT_CATALOG_ROLE`); Terminate shows Oracle's
/// `ALTER SYSTEM KILL SESSION` and asks; without `ALTER SYSTEM` the server's
/// refusal is said; a user without the catalog role is refused in words
/// naming it. Mutation: the admin refusal's words (the driver's
/// `admin::refusal`) not applied.
#[gpui_kit::test]
fn the_admin_tab_reads_and_says_what_is_missing(cx: &mut TestAppContext) {
    use crate::admin::tab::{LOCKS, Pane, ROLES, SETTINGS, SIZES, Signal};
    if !testing::available(ORA) {
        return;
    }
    let app = connected(cx, ORA);
    app.dispatch(cx, actions::OpenAdmin);
    app.wait_admin(cx, Pane::Sessions);
    let (headers, rows) = app.admin_shown(cx, Pane::Sessions);
    assert!(!rows.is_empty(), "{headers:?}");
    assert!(app.has(cx, "admin-terminate"));
    // Oracle folds an unquoted alias to upper case: the tab found none of
    // its own columns (this session's mark, the state) before D-163.
    let state = headers
        .iter()
        .position(|h| h == "State")
        .expect("{headers:?}");
    assert!(
        rows.iter().any(|row| row[state] == "idle"),
        "the tab's idle peers: {rows:?}"
    );
    app.on_admin(cx, |tab, _, cx| tab.set_hide_idle(true, cx));
    let (_, shown) = app.admin_shown(cx, Pane::Sessions);
    assert!(shown.iter().all(|row| row[state] != "idle"), "{shown:?}");
    app.on_admin(cx, |tab, _, cx| tab.set_hide_idle(false, cx));
    // Another of KERNO's sessions: the navigator's own is the tab's peer.
    let id = rows
        .iter()
        .map(|row| row[0].clone())
        .find(|id| id.contains(','))
        .expect("a sid,serial");
    app.on_admin(cx, |tab, window, cx| {
        tab.ask(Signal::Terminate, id.clone(), window, cx)
    });
    if app.has(cx, "sql-confirm") {
        assert!(
            app.admin_asked(cx)
                .is_some_and(|sql| sql.starts_with("ALTER SYSTEM KILL SESSION")),
            "{:?}",
            app.admin_asked(cx)
        );
        app.press(cx, &["escape"]);
    }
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
    let (config, secrets) = as_user(READER.0, READER.1);
    let reader = connected_with(cx, config, secrets);
    reader.dispatch(cx, actions::OpenAdmin);
    let tab = reader.admin(cx);
    reader.wait_until(cx, "the refusal", |_, cx| {
        cx.update(|cx| tab.read(cx).state(Pane::Sessions))
            .starts_with("failed")
    });
    let state = cx.update(|cx| tab.read(cx).state(Pane::Sessions));
    assert!(state.contains("SELECT_CATALOG_ROLE"), "{state}");
}

/// What the other surfaces do with Oracle (D-163): a table is exported to
/// CSV (a keyless one without its ROWID); test data, the schema document and
/// the ER diagram are offered; the client tools (O5), the copy to another
/// connection and the compares are absent or refused in Oracle's words.
/// Mutation: the export reading the keyless table with its locator (a third
/// column in the file).
#[gpui_kit::test]
fn the_other_surfaces_work_or_say_why(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let _tables = SystemScratch::new(
        &[
            "DROP TABLE kerno_test.kerno_test_people PURGE",
            "DROP TABLE kerno_test.kerno_test_bare PURGE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_people (id NUMBER PRIMARY KEY, name VARCHAR2(40))",
            "INSERT INTO kerno_test.kerno_test_people VALUES (1, 'Ada')",
            "INSERT INTO kerno_test.kerno_test_people VALUES (2, 'a, \"quoted\" one')",
            "CREATE TABLE kerno_test.kerno_test_bare (a NUMBER, b VARCHAR2(5))",
            "INSERT INTO kerno_test.kerno_test_bare VALUES (1, 'x')",
        ],
    );
    let app = connected(cx, ORA);
    let dir = tempfile::tempdir().unwrap();
    for (table, file, expected) in [
        (
            "KERNO_TEST_PEOPLE",
            "people.csv",
            "ID,NAME\r\n1,Ada\r\n2,\"a, \"\"quoted\"\" one\"\r\n",
        ),
        ("KERNO_TEST_BARE", "bare.csv", "A,B\r\n1,x\r\n"),
    ] {
        app.open_table(cx, "KERNO_TEST", table, RelationKind::Table);
        app.wait_until(cx, "the rows", |app, cx| {
            app.data_state(cx).starts_with("Rows 1")
        });
        let tab = app.data(cx);
        let dialog = app
            .step(cx, |window, cx| {
                tab.update(cx, |tab, cx| tab.export(window, cx))
            })
            .expect("the export dialog");
        let path = dir.path().join(file);
        app.export_to(cx, &path);
        assert!(
            cx.update(|cx| dialog.read(cx).state()).starts_with("done"),
            "{table}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected, "{table}");
        app.click(cx, "export-close");
    }

    let db = testing::ORACLE_SERVICE;
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "KERNO_TEST")
    });
    app.toggle(cx, &[db, "KERNO_TEST"]);
    app.wait_until(cx, "the folders", |app, cx| {
        app.tree(cx)
            .iter()
            .any(|row| row.trim().starts_with("Tables"))
    });
    app.toggle(cx, &[db, "KERNO_TEST", "Tables"]);
    let people = [db, "KERNO_TEST", "Tables", "KERNO_TEST_PEOPLE"];
    let row = app.tree_row(cx, &people);
    let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
    let tools = cx.update(|cx| navigator.read(cx).tool_menu_at(row, cx));
    // Tables are copied since D-174, exported on the server and analyzed
    // (DBMS_STATS) since D-177.
    assert_eq!(
        tools,
        [
            "Export on the server (Data Pump)…, Copy tables to another connection…",
            "Analyze…",
            "Open dashboard, Session manager, Lock manager",
            "Create new task…, Tasks",
        ]
    );
    // The compares work here since D-174.
    for (action, path) in [
        (Action::GenerateTestData, &people[..]),
        (Action::ViewDiagram, &[db, "KERNO_TEST"][..]),
        (Action::ExportSchema, &[db, "KERNO_TEST"][..]),
        (Action::ImportCsv, &people[..]),
        (Action::CompareData, &people[..]),
        (Action::CompareWith, &[db, "KERNO_TEST"][..]),
    ] {
        assert_eq!(app.why_not(cx, action, path), None, "{action:?}");
    }
    let row = app.tree_row(cx, &[db, "KERNO_TEST"]);
    let tools = cx.update(|cx| navigator.read(cx).tool_menu_at(row, cx));
    // A schema's tools since D-177: sqlplus, Data Pump, DBMS_STATS.
    assert_eq!(
        tools,
        [
            "Execute script…, Export on the server (Data Pump)…, Import on the server (Data \
             Pump)…, Copy tables to another connection…, Compare schemas…",
            "Analyze…",
            "Open dashboard, Session manager, Lock manager",
            "Create new task…, Tasks",
        ]
    );
}

/// `user` on the test server, with `role` (none, SYSDBA), in the local
/// environment.
fn as_admin(user: &str, role: Option<&str>) -> (ConnectionConfig, Secrets) {
    let (mut config, secrets) = as_user(user, SYSTEM_PASSWORD);
    if let Some(role) = role {
        config.options.insert("role".into(), role.into());
    }
    config.environment = kerno_core::environment::LOCAL.into();
    (config, secrets)
}

/// The rows of the scratch table, asked of the server.
fn sysdba_rows(table: &str) -> String {
    as_system(&format!("SELECT COUNT(*) FROM kerno_test.{table}")).unwrap()
}

/// Runs an `INSERT` into the scratch table in a new tab.
fn insert_in_new_tab(app: &Fixture, cx: &mut TestAppContext, table: &str) {
    app.run_in_new_tab(
        cx,
        &format!("INSERT INTO kerno_test.{table} (id) VALUES (1)"),
        "secondary-enter",
    );
    cx.run_until_parked();
}

/// The scratch table the writes go to, dropped at the end.
fn sysdba_scratch(table: &str) -> SystemScratch {
    SystemScratch::new(
        &[&format!("DROP TABLE kerno_test.{table} PURGE")],
        &[&format!("CREATE TABLE kerno_test.{table} (id NUMBER)")],
    )
}

/// The owner's answer to D-166 (D-168): a connection AS SYSDBA is named with
/// its role wherever it is named (the sidebar's row, its tab, the status
/// bar, the toolbar's picker), the badge's tooltip says what it means; and in
/// the local environment a write asks twice, as production does, saying
/// why, and nothing reaches the server before the second yes. Mutations:
/// `EnvironmentRules::with_role` a no-op (the insert runs unasked), the
/// sidebar's badge not drawn.
#[gpui_kit::test]
fn a_sysdba_connection_is_named_with_its_role_and_asks_writes_twice(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    const T: &str = "kerno_test_sysdba";
    let _scratch = sysdba_scratch(T);
    let (config, secrets) = as_admin("sys", Some("SYSDBA"));
    let app = connected_with(cx, config, secrets);
    let note = "Connected AS SYSDBA: every right on this database, whatever the user's own.";
    assert_eq!(app.label_of(cx, ("connection-role", 0usize)), note);

    insert_in_new_tab(&app, cx, T);
    assert!(app.has(cx, "sql-production"), "asked twice");
    assert_eq!(sysdba_rows(T), "0", "asked first: nothing sent");
    assert_eq!(app.label_of(cx, "sql-production"), "AS SYSDBA");
    assert!(
        (0..3usize).any(|tab| app.has(cx, ("tab-role", tab))),
        "the tab"
    );
    assert!(app.has(cx, "status-connection-role"), "the status bar");
    assert!(app.has(cx, "toolbar-role"), "the toolbar's picker");
    // The first yes arms it; still nothing sent.
    app.click(cx, "sql-confirm");
    assert!(app.has(cx, "sql-production"));
    std::thread::sleep(Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(sysdba_rows(T), "0", "armed: nothing sent");
    // The second runs it.
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the insert", |app, cx| {
        !app.running(cx) && !app.outcomes(cx).is_empty()
    });
    assert_eq!(app.outcomes(cx), ["done, 1 affected"]);
    assert_eq!(sysdba_rows(T), "1");
}

/// D-168: the dialog says what a role is under the Role menu once one is
/// picked, and says nothing once it is cleared. No server. Mutations: the
/// sentence never drawn (not shown after SYSDBA), its condition always true
/// (still shown after None).
#[gpui_kit::test]
fn the_dialog_says_what_a_role_is_once_picked(cx: &mut TestAppContext) {
    let app = open(cx, memory_storage());
    app.press(cx, &["secondary-n"]);
    app.click(cx, "engine-oracle");
    assert!(!app.has(cx, "conn-oracle-role-note"), "no role yet");
    app.click(cx, "conn-oracle-role");
    app.click_label(cx, "SYSDBA");
    assert!(
        app.has(cx, "conn-oracle-role-note"),
        "{}",
        app.situation(cx)
    );
    assert!(paints(
        &app,
        cx,
        "Connected AS SYSDBA: every right on this database, whatever the user's own. \
         Every write on it is asked twice, as on production, whatever its environment."
    ));
    app.click(cx, "conn-oracle-role");
    app.click_label(cx, "None");
    assert!(!app.has(cx, "conn-oracle-role-note"), "cleared");
}

/// D-168: beside SYSDBA, Production and "connected", a connection's name
/// keeps its room in the sidebar's row at the default width (it shrank to
/// four letters). Mutation: the name's least width back to none.
#[gpui_kit::test]
fn a_badged_connection_s_name_keeps_its_letters(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let (mut config, secrets) = as_admin("sys", Some("SYSDBA"));
    config.name = "Orders warehouse, nightly reporting replica".into();
    config.environment = "production".into();
    let app = connected_with(cx, config, secrets);
    assert!(app.has(cx, ("connection-role", 0usize)));
    assert!(app.has(cx, ("connection-env", 0usize)));
    let width = app.step(cx, |window, _| {
        window.find(("connection-name", 0usize)).bounds().size.width
    });
    assert!(width >= px(64.), "{width:?}");
}

/// D-168: SYSTEM without a role has no badge and its write in the local
/// environment runs unasked; PostgreSQL's and MySQL's rows, tabs, status
/// bar and toolbar carry no badge either. Mutation: `role()` true for every
/// connection (badges everywhere, the insert asked).
#[gpui_kit::test]
fn without_a_role_nothing_is_badged_or_asked(cx: &mut TestAppContext) {
    if testing::available(ORA) {
        const T: &str = "kerno_test_norole";
        let _scratch = sysdba_scratch(T);
        let (config, secrets) = as_admin("system", None);
        let app = connected_with(cx, config, secrets);
        assert!(!app.has(cx, ("connection-role", 0usize)));
        insert_in_new_tab(&app, cx, T);
        assert!(!app.has(cx, "sql-production"), "not asked");
        app.wait_until(cx, "the insert", |app, cx| {
            !app.running(cx) && !app.outcomes(cx).is_empty()
        });
        assert_eq!(sysdba_rows(T), "1", "run unasked");
        assert!(!(0..3usize).any(|tab| app.has(cx, ("tab-role", tab))));
        assert!(!app.has(cx, "status-connection-role"));
        assert!(!app.has(cx, "toolbar-role"));
    }
    for engine in [Engine::Postgres, Engine::MySql] {
        if !testing::available(engine) {
            continue;
        }
        let app = connected(cx, engine);
        app.run_in_new_tab(cx, "SELECT 1", "secondary-enter");
        app.wait_until(cx, "the run", |app, cx| {
            !app.running(cx) && !app.outcomes(cx).is_empty()
        });
        assert!(!app.has(cx, ("connection-role", 0usize)), "{engine:?}");
        assert!(
            !(0..3usize).any(|tab| app.has(cx, ("tab-role", tab))),
            "{engine:?}"
        );
        assert!(!app.has(cx, "status-connection-role"), "{engine:?}");
        assert!(!app.has(cx, "toolbar-role"), "{engine:?}");
    }
}

/// D-178: Oracle's Host has a menu of the aliases of the `tnsnames.ora`
/// Oracle's own client would read (here `TNS_ADMIN`'s, a file of the
/// test's); a picked alias fills host, port, SID and TLS through the parser
/// a pasted descriptor goes through, and names the connection; an alias that
/// parser refuses is refused under Host, in its words, and changes nothing.
/// PostgreSQL's dialog has no such menu. No server needed. Mutation:
/// `pick_alias` not filling the form (`apply_url` skipped).
#[gpui_kit::test]
fn a_tnsnames_alias_fills_the_fields_and_a_refused_one_says_why(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("tnsnames.ora"),
        "# The test's own file\n\
         KERNO_TLS =\n\
         \x20 (DESCRIPTION =\n\
         \x20   (ADDRESS = (PROTOCOL = TCPS)(HOST = db.example)(PORT = 2484))\n\
         \x20   (CONNECT_DATA = (SID = FREE))\n\
         \x20 )\n\
         KERNO_TWO = (DESCRIPTION=(ADDRESS_LIST=(ADDRESS=(PROTOCOL=TCP)(HOST=a)(PORT=1521))\n\
         \x20 (ADDRESS=(PROTOCOL=TCP)(HOST=b)(PORT=1521)))(CONNECT_DATA=(SERVICE_NAME=s)))\n",
    )
    .unwrap();
    let app = open(cx, memory_storage());
    let env = kerno_core::tnsnames::TnsEnv {
        tns_admin: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    cx.update(|cx| {
        app.connections
            .update(cx, |connections, _| connections.set_tns_env(env))
    });
    app.press(cx, &["secondary-n"]);
    app.click(cx, "engine-postgres");
    assert!(
        !app.has(cx, "conn-oracle-alias"),
        "PostgreSQL has no aliases"
    );
    app.click(cx, "engine-oracle");
    app.wait_until(cx, "the aliases", |app, cx| paints(app, cx, "2 aliases in"));

    app.click(cx, "conn-oracle-alias");
    app.click_label(cx, "KERNO_TWO");
    assert!(
        paints(&app, cx, "The alias “KERNO_TWO” cannot be used"),
        "{}",
        app.situation(cx)
    );

    app.click(cx, "conn-oracle-alias");
    app.click_label(cx, "KERNO_TLS");
    assert!(!paints(&app, cx, "cannot be used"), "the error goes");
    app.click(cx, "conn-user");
    app.type_text(cx, "kerno");
    app.click(cx, "conn-save");
    app.wait_until(cx, "the saved connection", |app, _| {
        app.storage.connections().unwrap().len() == 1
    });
    let saved = app.first_stored();
    assert_eq!(
        (
            saved.name.as_str(),
            saved.host.as_str(),
            saved.port,
            saved.options.get("sid").map(String::as_str),
            saved.tls.mode,
        ),
        (
            "KERNO_TLS",
            "db.example",
            2484,
            Some("FREE"),
            kerno_core::TlsMode::VerifyFull
        )
    );
}

/// Drops the scratch user `name` (its sessions killed first), when the test
/// ends and before it starts.
fn dropped_user(name: &str) -> SystemScratch {
    let drop = format!(
        "BEGIN FOR s IN (SELECT sid, serial# AS serial FROM v$session \
         WHERE username = UPPER('{name}')) LOOP EXECUTE IMMEDIATE \
         'ALTER SYSTEM KILL SESSION ''' || s.sid || ',' || s.serial || ''' IMMEDIATE'; \
         END LOOP; EXECUTE IMMEDIATE 'DROP USER {name} CASCADE'; END;"
    );
    SystemScratch::new(&[&drop], &[])
}

/// Whether `user` logs in with `password` through Kerno's own driver: `Ok`
/// with what it could do, else the server's words.
fn logs_in(user: &str, password: &str, sql: &str) -> Result<String, String> {
    use kerno_core::Driver as _;
    let (user, password, sql) = (user.to_string(), password.to_string(), sql.to_string());
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let params = kerno_core::config::ConnectParams {
                user,
                password: Some(Secret::new(password)),
                ..testing::params(ORA)
            };
            let session = kerno_oracle::OracleDriver
                .connect(&params)
                .await
                .map_err(|error| error.to_string())?;
            let done = kerno_core::exec::collect(session.clone(), sql).await;
            session.close().await;
            done.map(|_| "ok".to_string())
                .map_err(|error| error.to_string())
        })
    })
    .join()
    .expect("the login ran")
}

/// D-178, the form for a user who logs in: from the database's menu, on a
/// production connection as SYSTEM; the password typed twice (a difference
/// said), the default tablespace from the server's list, a quota, a
/// privilege ticked, then the preview and the confirmation (asked twice on
/// production) write `IDENTIFIED BY "***"`, and nothing painted, no history
/// entry and no notification holds the password; the user then logs in and
/// creates a table in its quota. From its schema's menu, "Change user…"
/// locks the account (the login refused, ORA-28000), then gives a new
/// password and unlocks it (the new one logs in, the old one no more).
/// PostgreSQL's menu has no such entry. Mutations: the preview built from
/// `run` instead of `shown` (the password painted), `execute_all` running
/// the shown statements (the login refused: the password is `***`).
#[gpui_kit::test]
fn the_user_form_makes_a_user_who_logs_in_and_never_shows_its_password(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    const USER: &str = "KERNO_TEST_FORM";
    const PASSWORD: &str = "Kerno_form_pw_7";
    const NEW: &str = "Kerno_new_pw_8";
    let _user = dropped_user(USER);
    let (mut config, secrets) = as_admin("system", None);
    config.environment = "production".into();
    let app = connected_with(cx, config, secrets);
    let db = testing::ORACLE_SERVICE;
    app.wait_until(cx, "the schemas", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "SHOP")
    });
    assert_eq!(app.why_not(cx, Action::CreateUser, &[db]), None);
    app.act(cx, Action::CreateUser, &[db]);
    app.wait_until(cx, "the form", |app, cx| app.has(cx, "user-form"));
    app.wait_until(cx, "the tablespaces", |app, cx| !app.has(cx, "user-status"));
    for (field, text) in [
        ("user-name", USER),
        ("user-password", PASSWORD),
        ("user-password-again", "not the same"),
    ] {
        app.click(cx, field);
        app.type_text(cx, text);
    }
    assert!(paints(&app, cx, "The two passwords differ."));
    app.click(cx, "user-password-again");
    app.press(cx, &["secondary-a", "backspace"]);
    app.type_text(cx, PASSWORD);
    app.click(cx, "user-default-tablespace");
    app.click_label(cx, "USERS");
    app.click(cx, "user-quota");
    app.type_text(cx, "10M");
    app.click(cx, "user-grant-CREATE TABLE");
    let shown = "CREATE USER KERNO_TEST_FORM IDENTIFIED BY \"***\" DEFAULT TABLESPACE USERS \
                 QUOTA 10M ON USERS";
    assert!(paints(&app, cx, shown), "{}", app.situation(cx));
    assert!(paints(
        &app,
        cx,
        "GRANT CREATE SESSION, CREATE TABLE TO KERNO_TEST_FORM"
    ));
    assert!(!paints(&app, cx, PASSWORD));
    app.click(cx, "user-review");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
    assert!(paints(&app, cx, shown));
    assert!(!paints(&app, cx, PASSWORD));
    // Production asks twice; nothing is sent before the second yes.
    app.click(cx, "sql-confirm");
    assert!(app.has(cx, "sql-production"));
    assert_eq!(
        as_system(&format!(
            "SELECT COUNT(*) FROM dba_users WHERE username = '{USER}'"
        ))
        .unwrap(),
        "0"
    );
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the user", |_, _| {
        as_system(&format!(
            "SELECT COUNT(*) FROM dba_sys_privs WHERE grantee = '{USER}'"
        ))
        .is_ok_and(|count| count == "2")
    });
    let idle = |app: &Fixture, cx: &mut TestAppContext| {
        !cx.update(|cx| app.workspace.read(cx).navigator(cx).read(cx).writing())
    };
    app.wait_until(cx, "the end of the write", idle);
    assert_eq!(
        logs_in(USER, PASSWORD, "CREATE TABLE kerno_test_form_t (id NUMBER)"),
        Ok("ok".to_string())
    );
    assert!(!paints(&app, cx, PASSWORD));
    assert!(
        app.storage
            .history(None, "", 1000)
            .unwrap()
            .iter()
            .all(|entry| !entry.sql.contains(PASSWORD)),
        "a password in the history"
    );

    // Its schema's menu changes it: locked, then a new password, unlocked.
    let schema = [db, USER];
    app.wait_until(cx, "its schema", |app, cx| {
        cx.update(|cx| {
            app.workspace
                .read(cx)
                .navigator(cx)
                .read(cx)
                .row_of(&schema, cx)
                .is_some()
        })
    });
    assert_eq!(app.why_not(cx, Action::AlterUser, &schema), None);
    app.act(cx, Action::AlterUser, &schema);
    app.wait_until(cx, "the lock form", |app, cx| app.has(cx, "user-form"));
    assert!(paints(&app, cx, "Nothing to change yet."));
    app.click_label(cx, "Locked");
    assert!(paints(&app, cx, "ALTER USER KERNO_TEST_FORM ACCOUNT LOCK"));
    app.click(cx, "user-review");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
    app.click(cx, "sql-confirm");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the lock", |_, _| {
        logs_in(USER, PASSWORD, "SELECT 1 FROM dual").is_err_and(|e| e.contains("locked"))
    });
    app.wait_until(cx, "the end of the lock", idle);

    app.act(cx, Action::AlterUser, &schema);
    app.wait_until(cx, "the password form", |app, cx| app.has(cx, "user-form"));
    for field in ["user-password", "user-password-again"] {
        app.click(cx, field);
        app.type_text(cx, NEW);
    }
    app.click_label(cx, "Unlocked");
    let changed = "ALTER USER KERNO_TEST_FORM IDENTIFIED BY \"***\" ACCOUNT UNLOCK";
    assert!(paints(&app, cx, changed));
    assert!(!paints(&app, cx, NEW));
    app.click(cx, "user-review");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-confirm"));
    assert!(paints(&app, cx, changed) && !paints(&app, cx, NEW));
    app.click(cx, "sql-confirm");
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the new password", |_, _| {
        logs_in(USER, NEW, "SELECT 1 FROM dual").is_ok()
    });
    assert!(logs_in(USER, PASSWORD, "SELECT 1 FROM dual").is_err());
    assert!(!paints(&app, cx, NEW));
}

/// D-178, a wallet folder on Oracle's TLS tab: typed with its password, the
/// connection keeps the folder as its `wallet` option and the password in
/// the secret store only (not in the saved settings nor in an export), and it
/// connects over TCPS (`kerno-oracle`'s listener) trusting the wallet's
/// certificate; PostgreSQL's TLS tab has no wallet. Mutation: `build` not
/// writing the `wallet` option (the connection fails on the server's
/// certificate).
#[gpui_kit::test]
fn a_wallet_folder_on_the_tls_tab_is_kept_and_connects(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    if std::net::TcpStream::connect(("127.0.0.1", testing::ORACLE_TCPS_PORT)).is_err() {
        eprintln!("SKIPPED: kerno-oracle has no TCPS listener: scripts/test-env.sh up --oracle");
        return;
    }
    const SECRET: &str = "kerno_wallet_secret";
    let wallet = tempfile::tempdir().unwrap();
    std::fs::copy(
        testing::generated("tls/ca.crt"),
        wallet.path().join("ewallet.pem"),
    )
    .unwrap();
    let app = open(cx, memory_storage());
    app.press(cx, &["secondary-n"]);
    app.click(cx, "engine-postgres");
    app.click_label(cx, "SSL / TLS");
    assert!(!app.has(cx, "conn-wallet"), "PostgreSQL has no wallet");
    app.click_label(cx, "General");
    app.click(cx, "engine-oracle");
    let port = testing::ORACLE_TCPS_PORT.to_string();
    for (field, text) in [
        ("conn-name", "through a wallet"),
        ("conn-host", "localhost"),
        ("conn-port", port.as_str()),
        ("conn-user", "kerno"),
        ("conn-password", testing::DB_PASSWORD),
        ("conn-database", testing::ORACLE_SERVICE),
    ] {
        app.click(cx, field);
        app.press(cx, &["secondary-a", "backspace"]);
        app.type_text(cx, text);
    }
    app.click_label(cx, "SSL / TLS");
    app.click_label(cx, "verify-full");
    assert!(paints(&app, cx, "a wallet folder that holds ewallet.pem"));
    app.click(cx, "conn-wallet");
    app.type_text(cx, &wallet.path().display().to_string());
    app.click(cx, "conn-wallet-password");
    app.type_text(cx, SECRET);
    app.click(cx, "conn-save");
    app.wait_until(cx, "the saved connection", |app, _| {
        app.storage.connections().unwrap().len() == 1
    });
    let saved = app.storage.connections().unwrap()[0].clone();
    assert_eq!(
        saved.config.options.get("wallet").map(String::as_str),
        Some(wallet.path().display().to_string().as_str())
    );
    let exported =
        kerno_core::config::export_connections(std::slice::from_ref(&saved.config)).unwrap();
    assert!(!exported.contains(SECRET), "{exported}");
    assert!(
        !serde_json::to_string(&saved.config)
            .unwrap()
            .contains(SECRET)
    );
    let store = cx.update(|cx| AppState::get(cx).secrets.clone());
    let kept = kerno_core::secrets::load_secrets(store.as_ref(), &saved.id).unwrap();
    assert_eq!(
        kept.wallet_password.as_ref().map(Secret::expose),
        Some(SECRET)
    );
    app.step(cx, |window, cx| {
        window.double_click(("connection", 0usize), cx)
    });
    app.wait_until(cx, "the connection over TCPS", |app, cx| {
        assert!(
            !matches!(app.status(cx, 0), Status::Failed { .. }),
            "{:?}",
            app.status(cx, 0)
        );
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
}

/// D-178, ORA-28001 in the app: connecting as a user whose password has
/// expired asks for a new one in plain words; the new one is sent with the
/// old in the login, the connection opens, keeps the new password in the
/// secret store, and the server takes the new one only. Mutation: the
/// failure arm of `finish_attempt` for ORA-28001 removed (the connection
/// fails, nothing is asked).
#[gpui_kit::test]
fn an_expired_password_is_changed_when_connecting(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    const USER: &str = "KERNO_TEST_UIRENEW";
    let _user = dropped_user(USER);
    as_system(&format!(
        "CREATE USER {USER} IDENTIFIED BY \"Old_pw_1\" PASSWORD EXPIRE"
    ))
    .unwrap();
    as_system(&format!("GRANT CREATE SESSION TO {USER}")).unwrap();
    let (config, secrets) = as_user(USER, "Old_pw_1");
    let storage = memory_storage();
    let id = storage.save_connection(None, &config).unwrap();
    let app = open(cx, storage);
    let store = cx.update(|cx| AppState::get(cx).secrets.clone());
    kerno_core::secrets::save_secrets(store.as_ref(), &id, &secrets).unwrap();
    app.step(cx, |window, cx| {
        window.double_click(("connection", 0usize), cx)
    });
    app.wait_until(cx, "the question", |app, cx| app.has(cx, "secret-input"));
    assert!(
        paints(&app, cx, "has expired. Type a new one"),
        "{}",
        app.situation(cx)
    );
    app.click(cx, "secret-input");
    app.type_text(cx, "New_pw_2");
    app.click(cx, "secret-ok");
    app.wait_until(cx, "the connection", |app, cx| {
        assert!(
            !matches!(app.status(cx, 0), Status::Failed { .. }),
            "{:?}",
            app.status(cx, 0)
        );
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
    app.wait_until(cx, "the new password kept", |_, _| {
        kerno_core::secrets::load_secrets(store.as_ref(), &id)
            .unwrap()
            .password
            .is_some_and(|password| password.expose() == "New_pw_2")
    });
    assert_eq!(
        logs_in(USER, "New_pw_2", "SELECT 1 FROM dual"),
        Ok("ok".to_string())
    );
    assert!(logs_in(USER, "Old_pw_1", "SELECT 1 FROM dual").is_err());
}

/// D-178, ORA-28002 in the app: a password in its grace period logs in, and
/// the app says once, after connecting, that it has expired and the day it
/// stops working. Mutation: `check_password_expiry` not called.
#[gpui_kit::test]
fn a_password_in_its_grace_period_is_said_after_connecting(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    const USER: &str = "KERNO_TEST_UIGRACE";
    let _profile = SystemScratch::new(&["DROP PROFILE kerno_test_uigrace CASCADE"], &[]);
    let _user = dropped_user(USER);
    for sql in [
        "CREATE PROFILE kerno_test_uigrace LIMIT PASSWORD_LIFE_TIME 1/86400 \
         PASSWORD_GRACE_TIME 3"
            .to_string(),
        format!("CREATE USER {USER} IDENTIFIED BY \"Grace_pw_1\" PROFILE kerno_test_uigrace"),
        format!("GRANT CREATE SESSION TO {USER}"),
    ] {
        as_system(&sql).unwrap();
    }
    std::thread::sleep(Duration::from_millis(2500));
    let (config, secrets) = as_user(USER, "Grace_pw_1");
    let storage = memory_storage();
    let id = storage.save_connection(None, &config).unwrap();
    let app = open(cx, storage);
    let store = cx.update(|cx| AppState::get(cx).secrets.clone());
    kerno_core::secrets::save_secrets(store.as_ref(), &id, &secrets).unwrap();
    let warned = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let seen = warned.clone();
    cx.update(|cx| {
        cx.subscribe(&app.connections, move |_, event, _| {
            if let crate::connections::manager::ConnectionsEvent::Warned { message } = event {
                seen.borrow_mut().push(message.clone());
            }
        })
        .detach()
    });
    app.step(cx, |window, cx| {
        window.double_click(("connection", 0usize), cx)
    });
    app.wait_until(cx, "the warning", |_, _| !warned.borrow().is_empty());
    let said = warned.borrow().join("\n");
    assert!(
        said.contains(
            "“KERNO_TEST_UIGRACE” has expired and is in its grace period: it stops \
                       working on 20"
        ),
        "{said}"
    );
    assert!(matches!(app.status(cx, 0), Status::Connected { .. }));
}

/// D-166 "Not tried", D-178: an administrator kills a tab's session from a
/// second session (`ALTER SYSTEM KILL SESSION … IMMEDIATE`, as SYSTEM): the
/// connection stays, and the tab runs again on a new session, at its next
/// statement or the one after (the first may be told the session is gone).
#[gpui_kit::test]
fn a_tab_whose_session_was_killed_runs_again(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    const OWN: &str = "SELECT sid || ',' || serial# FROM v$session \
                       WHERE sid = SYS_CONTEXT('USERENV', 'SID')";
    let app = connected(cx, ORA);
    let ran = |app: &Fixture, cx: &mut TestAppContext| {
        app.wait_until(cx, "the run", |app, cx| {
            !app.running(cx) && !app.outcomes(cx).is_empty()
        });
    };
    app.run_in_new_tab(cx, OWN, "secondary-enter");
    ran(&app, cx);
    let first = app.result(cx, 0, 1).1[0][0].clone().unwrap();
    as_system(&format!("ALTER SYSTEM KILL SESSION '{first}' IMMEDIATE")).unwrap();
    let mut again = None;
    for _ in 0..3 {
        app.click(cx, "query-editor");
        app.press(cx, &["secondary-a"]);
        app.type_text(cx, OWN);
        app.press(cx, &["secondary-enter"]);
        ran(&app, cx);
        let tab = app.tab(cx);
        if cx.update(|cx| tab.read(cx).failures()).is_empty() {
            again = app.result(cx, 0, 1).1[0][0].clone();
            break;
        }
    }
    let again = again.expect("the tab ran again");
    assert_ne!(again, first, "a new session");
    assert!(matches!(app.status(cx, 0), Status::Connected { .. }));
}
