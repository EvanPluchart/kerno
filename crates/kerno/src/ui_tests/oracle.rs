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
fn as_system(sql: &str) -> Result<String, String> {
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
struct SystemScratch(Vec<String>);

impl SystemScratch {
    fn new(cleanup: &[&str], setup: &[&str]) -> Self {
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
            if std::thread::spawn(move || as_system(&owned))
                .join()
                .is_err()
            {
                eprintln!("cleanup did not run: {sql}");
            }
        }
    }
}

/// A scratch user named `KERNO_TEST_*` that may log in, with `grants`.
fn scratch_user(name: &str, grants: &[&str]) -> SystemScratch {
    let drop = format!("DROP USER {name} CASCADE");
    let mut setup = vec![
        format!("CREATE USER {name} IDENTIFIED BY \"kerno_test_pw\""),
        format!("GRANT CREATE SESSION TO {name}"),
    ];
    setup.extend(grants.iter().map(|grant| grant.replace("{user}", name)));
    let setup: Vec<&str> = setup.iter().map(String::as_str).collect();
    SystemScratch::new(&[&drop], &setup)
}

/// The test connection as `user`.
fn as_user(user: &str, password: &str) -> (ConnectionConfig, Secrets) {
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
fn connected_with(cx: &mut TestAppContext, config: ConnectionConfig, secrets: Secrets) -> Fixture {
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
        "Wallets and tnsnames.ora aliases are not read"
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
