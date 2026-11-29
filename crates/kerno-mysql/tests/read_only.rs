//! K86, second pass (D-152), against MySQL 8.4, MariaDB 11 and the legacy
//! MySQL 5.5 to 5.7 servers: a session opened read-only keeps itself so
//! after each way of turning its read-only mode off, sent to the session
//! itself past the app's own refusal; and what the server reads otherwise
//! through its two protocols.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{exec_ok, run, scalar};
use kerno_core::config::ConnectParams;
use kerno_core::{Error, Session, testing};

/// A test's scratch database, dropped when it ends, also when it fails.
struct Scratch(ConnectParams, &'static str);

impl Drop for Scratch {
    fn drop(&mut self) {
        let (params, database) = (self.0.clone(), self.1);
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                if let Ok(session) = common::connect(&params).await {
                    let _ = run(&session, &format!("DROP DATABASE IF EXISTS {database}")).await;
                    session.close().await;
                }
            });
        })
        .join();
    }
}

/// MySQL 8.4, MariaDB 11, and the legacy servers from 5.5 (5.1 is left to
/// its own suites).
fn servers() -> Vec<(String, ConnectParams)> {
    let mut servers: Vec<(String, ConnectParams)> = common::engines()
        .into_iter()
        .map(|engine| (engine.label().to_string(), testing::params(engine)))
        .collect();
    servers.extend(
        testing::legacy_mysql()
            .into_iter()
            .filter(|(name, _)| *name != "kerno-mysql51")
            .map(|(name, params)| (name.to_string(), params)),
    );
    servers
}

/// A fresh scratch database with a one-row table `t`.
async fn scratch(session: &Arc<dyn Session>, database: &str) {
    for sql in [
        format!("DROP DATABASE IF EXISTS {database}"),
        format!("CREATE DATABASE {database}"),
        format!("CREATE TABLE {database}.t (id int)"),
        format!("INSERT INTO {database}.t VALUES (1)"),
    ] {
        exec_ok(session, &sql).await;
    }
}

fn count(database: &str) -> String {
    format!("SELECT COUNT(*) FROM {database}.t")
}

#[tokio::test]
async fn a_read_only_session_turns_its_read_only_mode_back_on() {
    const DATABASE: &str = "kerno_test_k86b_ro";
    for (name, params) in servers() {
        eprintln!("--- {name}");
        let _scratch = Scratch(params.clone(), DATABASE);
        let plain = common::connect(&params).await.unwrap();
        scratch(&plain, DATABASE).await;
        let read_only = ConnectParams {
            read_only: true,
            ..params.clone()
        };
        let session = common::connect(&read_only).await.unwrap();
        let insert = format!("INSERT INTO {DATABASE}.t VALUES (2)");
        if session.dialect().read_only_session_sql().is_none() {
            // MySQL before 5.6.5 has no read-only sessions: the server takes
            // the write, and there is nothing to check or set back. The app's
            // own refusal is all there is, as it warns (K22).
            exec_ok(&session, &insert).await;
            assert_eq!(scalar(&plain, &count(DATABASE)).await, "2", "{name}");
            continue;
        }
        let (major, minor, patch) = session.server().version_number;
        let mariadb = session
            .server()
            .version
            .to_ascii_lowercase()
            .contains("mariadb");
        let variable = if mariadb || (major, minor, patch) >= (5, 7, 20) {
            "transaction_read_only"
        } else {
            "tx_read_only"
        };
        exec_ok(
            &plain,
            &format!(
                "CREATE FUNCTION {DATABASE}.leave() RETURNS int DETERMINISTIC NO SQL BEGIN \
                 SET @@session.{variable} = 0; RETURN 1; END"
            ),
        )
        .await;
        let refused = |after: String| {
            let (session, insert, name) = (session.clone(), insert.clone(), name.clone());
            async move {
                let error = common::db_error(&session, &insert).await;
                assert_eq!(
                    error.code.as_deref(),
                    Some("1792 (25006)"),
                    "{name}: after {after}"
                );
            }
        };
        let set_back =
            |outcome: kerno_core::Result<kerno_core::exec::Collected>, what: &str| match outcome {
                Err(Error::ReadOnly(why)) if why.contains("Kerno turned it back on") => {}
                other => panic!("{name}: {what}: {other:?}"),
            };

        // Each way the session can be left: told, and set back.
        for leave in [
            format!("SELECT {DATABASE}.leave()"),
            format!("SET @@session.{variable} = 0"),
            format!("SET SESSION {variable} = OFF"),
            "SET SESSION TRANSACTION READ WRITE".into(),
        ] {
            set_back(run(&session, &leave).await, &leave);
            refused(leave).await;
        }
        // The next transaction only: no variable shows it, so the session
        // makes its next transaction read-only after every statement.
        for next in [
            "SET TRANSACTION READ WRITE".to_string(),
            format!("SET @@{variable} = 0"),
        ] {
            match run(&session, &next).await {
                Ok(_) => {}
                outcome => set_back(outcome, &next),
            }
            refused(next).await;
        }
        exec_ok(&session, "SET autocommit = 0").await;
        refused("SET autocommit = 0".into()).await;
        exec_ok(&session, "ROLLBACK").await;
        exec_ok(&session, "SET TRANSACTION READ WRITE").await;
        refused("SET autocommit = 0; SET TRANSACTION READ WRITE".into()).await;
        exec_ok(&session, "ROLLBACK").await;
        exec_ok(&session, "SET autocommit = 1").await;
        // Inside a transaction: it stays read-only, and so does the session
        // after it.
        exec_ok(&session, "START TRANSACTION").await;
        let leave = format!("SET @@session.{variable} = 0");
        set_back(run(&session, &leave).await, &leave);
        refused(format!("START TRANSACTION; {leave}")).await;
        exec_ok(&session, "COMMIT").await;
        refused(format!("{leave}; COMMIT")).await;

        // A result let go before its end (the statement is killed): the
        // next statement finds the session left, sets it back and is not
        // run. A recursive WITH needs MySQL 8.0 or MariaDB 10.2.
        if major >= 8 || mariadb {
            let mut execution = kerno_core::exec::run(
                session.clone(),
                format!(
                    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE \
                     x < 200) SELECT {DATABASE}.leave() FROM n a, n b"
                ),
                kerno_core::exec::RowLimit::Rows(10),
            );
            assert_eq!(common::read_rows(&mut execution, 10).await, (10, false));
            drop(execution);
            match run(&session, "SELECT 1").await {
                Err(Error::ReadOnly(why)) if why.contains("did not run this one") => {}
                other => panic!("{name}: after a result let go: {other:?}"),
            }
            refused("a result let go".into()).await;
        }

        // What the check costs on this computer (D-152 gives the numbers).
        let each = |session: Arc<dyn Session>| async move {
            let started = Instant::now();
            for _ in 0..1000 {
                exec_ok(&session, "SELECT 1").await;
            }
            started.elapsed() / 1000
        };
        let (on_plain, on_read_only) = (each(plain.clone()).await, each(session.clone()).await);
        eprintln!("{name}: SELECT 1 takes {on_plain:?} plain, {on_read_only:?} read-only");
        assert!(
            on_read_only < on_plain + Duration::from_millis(20),
            "{name}"
        );
        assert_eq!(
            scalar(&plain, &count(DATABASE)).await,
            "1",
            "{name}: written"
        );
        session.close().await;
        plain.close().await;
    }
}

/// The two protocols read a text otherwise (K86): the prepared one refuses
/// what the text one runs as two statements, a comment the server runs
/// ending at the `*/` outside its strings; and kinds of statements it
/// cannot prepare at all are told apart from a refusal.
#[tokio::test]
async fn the_server_runs_what_it_refuses_to_prepare() {
    const DATABASE: &str = "kerno_test_k86b_protocols";
    for engine in common::engines() {
        let params = testing::params(engine);
        let _scratch = Scratch(params.clone(), DATABASE);
        let session = common::session(engine).await;
        scratch(&session, DATABASE).await;
        // Before K86's second pass Kerno read this as one SELECT (the
        // comment ending inside `'*/'`, the rest one string): the server
        // refuses to prepare it ("syntax error", 1064), which the app took
        // for "it will fail when run too".
        let hidden = format!("select 1 /*! , '*/' */ ; insert into {DATABASE}.t values (9); -- '");
        match session.one_statement(&hidden).await {
            Ok(false) => {}
            Err(Error::Db(error))
                if error.code.as_deref().is_some_and(|c| c.starts_with("1064")) => {}
            other => panic!("{engine:?}: {other:?}"),
        }
        assert_eq!(scalar(&session, &count(DATABASE)).await, "1");
        // The text protocol runs both.
        run(&session, &hidden).await.unwrap();
        assert_eq!(scalar(&session, &count(DATABASE)).await, "2", "{engine:?}");
        // A `;` in the code of such a comment ends no statement: the server
        // reads the whole text as one, and refuses it.
        let inside = format!("select 1 /*! , '*/' ; insert into {DATABASE}.t values (9); -- ' */");
        let error = common::db_error(&session, &inside).await;
        assert!(
            error.code.as_deref().is_some_and(|c| c.starts_with("1064")),
            "{error:?}"
        );
        assert_eq!(scalar(&session, &count(DATABASE)).await, "2", "{engine:?}");
        // How a comment it runs, or skips, ends.
        let columns = |sql: &'static str| {
            let session = session.clone();
            async move {
                let collected = run(&session, sql).await.unwrap();
                let result = collected.results.into_iter().next().unwrap();
                let rows = result.rows();
                (result.columns.len(), rows[0].last().cloned().flatten())
            }
        };
        assert_eq!(
            columns("select 1 /*! , '*/' */ as b").await,
            (2, Some("*/".into()))
        );
        assert_eq!(
            columns("select 1 /*!50000 , '*/' */ as b").await,
            (2, Some("*/".into()))
        );
        assert_eq!(
            columns("select 1 /*!99999 , 'x*/ as b").await,
            (1, Some("1".into()))
        );
        assert_eq!(
            columns("select 1 /*! , 2 -- */\n */ as b").await,
            (2, Some("2".into()))
        );
        // A `?` Kerno did not fill in: the prepared protocol takes it, the
        // text one refuses it, nothing runs.
        let marker = format!("insert into {DATABASE}.t values (?)");
        assert!(matches!(session.one_statement(&marker).await, Ok(true)));
        let error = common::db_error(&session, &marker).await;
        assert!(
            error.code.as_deref().is_some_and(|c| c.starts_with("1064")),
            "{error:?}"
        );
        assert_eq!(scalar(&session, &count(DATABASE)).await, "2", "{engine:?}");
        // The kinds of statement Kerno sends, read by the server: one, or
        // "cannot read this kind before it runs" (D-152 lists them), never
        // a refusal. Nothing runs.
        let mut unpreparable = Vec::new();
        for kind in [
            "USE kerno".to_string(),
            "SHOW TABLES".into(),
            "SET @kerno_test_k86b_protocols = 1".into(),
            "BEGIN".into(),
            "START TRANSACTION".into(),
            "COMMIT".into(),
            "SAVEPOINT a".into(),
            format!("LOCK TABLES {DATABASE}.t READ"),
            "UNLOCK TABLES".into(),
            format!("CALL {DATABASE}.no_such_procedure()"),
            format!("CREATE TABLE {DATABASE}.u (id int)"),
            format!("DROP TABLE {DATABASE}.t"),
            "EXPLAIN SELECT 1".into(),
            format!("ANALYZE TABLE {DATABASE}.t"),
            format!("OPTIMIZE TABLE {DATABASE}.t"),
            format!("CREATE PROCEDURE {DATABASE}.p() BEGIN SELECT 1; SELECT 2; END"),
            "DO 1".into(),
        ] {
            match session.one_statement(&kind).await {
                Ok(true) => {}
                Err(Error::Unsupported(_)) => unpreparable.push(kind.clone()),
                // A procedure that does not exist is refused by its name.
                Err(Error::Db(error)) if kind.starts_with("CALL") => {
                    assert!(error.message.contains("does not exist"), "{error:?}")
                }
                other => panic!("{engine:?}: {kind}: {other:?}"),
            }
        }
        eprintln!("{engine:?} cannot prepare: {unpreparable:?}");
        if engine == kerno_core::config::Engine::MySql {
            for kind in ["USE kerno", "BEGIN"] {
                assert!(unpreparable.iter().any(|k| k == kind), "{kind}");
            }
        }
        assert_eq!(scalar(&session, &count(DATABASE)).await, "2", "{engine:?}");
        session.close().await;
    }
}
