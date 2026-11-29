//! K86, second pass (D-152): a session opened read-only keeps itself so.
//! Each way of turning its read-only mode off is sent to the session itself,
//! past the app's own refusal: the session sets it back and says so, and the
//! server still refuses a write after each. Against PostgreSQL 17 and 9.1.

mod common;

use std::time::{Duration, Instant};

use common::{db_error, exec_ok, run, scalar};
use kerno_core::config::ConnectParams;
use kerno_core::{Error, Session, testing};

/// A test's scratch schema (and the role setting the first test makes),
/// undone when it ends, also when it fails.
struct Scratch(ConnectParams, &'static str);

impl Drop for Scratch {
    fn drop(&mut self) {
        let (params, schema) = (self.0.clone(), self.1);
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                if let Ok(session) = common::connect(&params).await {
                    for sql in [
                        format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
                        "ALTER ROLE kerno IN DATABASE kerno RESET default_transaction_read_only"
                            .into(),
                    ] {
                        let _ = run(&session, &sql).await;
                    }
                    session.close().await;
                }
            });
        })
        .join();
    }
}

/// The servers to try: 17 and the oldest supported release.
fn servers() -> Vec<(&'static str, ConnectParams)> {
    let mut servers = Vec::new();
    if testing::available(common::ENGINE) {
        servers.push(("kerno-postgres", testing::params(common::ENGINE)));
    }
    servers.extend(
        testing::legacy_postgres()
            .into_iter()
            .filter(|(name, _)| *name == "kerno-pg91"),
    );
    servers
}

/// The statement failed as a session that was left and set back fails.
fn was_set_back(outcome: kerno_core::Result<kerno_core::exec::Collected>, what: &str) {
    match outcome {
        Err(Error::ReadOnly(why)) if why.contains("Kerno turned it back on") => {}
        other => panic!("{what}: {other:?}"),
    }
}

#[tokio::test]
async fn a_read_only_session_turns_its_read_only_mode_back_on() {
    const SCHEMA: &str = "kerno_test_k86b_ro";
    for (name, params) in servers() {
        eprintln!("--- {name}");
        let _scratch = Scratch(params.clone(), SCHEMA);
        let plain = common::connect(&params).await.unwrap();
        for sql in [
            format!("DROP SCHEMA IF EXISTS {SCHEMA} CASCADE"),
            format!("CREATE SCHEMA {SCHEMA}"),
            format!("CREATE TABLE {SCHEMA}.t (id int)"),
            format!("INSERT INTO {SCHEMA}.t VALUES (1)"),
            // A function of the user's own that leaves the read-only mode.
            format!(
                "CREATE FUNCTION {SCHEMA}.leave() RETURNS int LANGUAGE plpgsql AS $$ BEGIN \
                 PERFORM set_config('default_transaction_read_only', 'off', false); RETURN 1; \
                 END $$"
            ),
            format!(
                "CREATE FUNCTION {SCHEMA}.leave_session() RETURNS int LANGUAGE plpgsql AS $$ \
                 BEGIN EXECUTE 'SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE'; \
                 RETURN 1; END $$"
            ),
        ] {
            exec_ok(&plain, &sql).await;
        }
        let read_only = ConnectParams {
            read_only: true,
            ..params.clone()
        };
        let session = common::connect(&read_only).await.unwrap();
        let insert = format!("INSERT INTO {SCHEMA}.t VALUES (2)");
        let refused = |session: std::sync::Arc<dyn Session>, after: String| {
            let insert = insert.clone();
            async move {
                let error = db_error(&session, &insert).await;
                assert_eq!(
                    error.code.as_deref(),
                    Some("25006"),
                    "{name}: after {after}"
                );
            }
        };

        // Each way the session can be left: told, and set back.
        for leave in [
            format!("SELECT {SCHEMA}.leave()"),
            format!("SELECT {SCHEMA}.leave_session()"),
            "select set_config('default_transaction_' || 'read_only', 'off', false)".into(),
            "select pg_catalog . \"set_config\" ('default_transaction_read_only', 'off', false)"
                .into(),
            "SET default_transaction_read_only = off".into(),
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE".into(),
        ] {
            was_set_back(run(&session, &leave).await, &leave);
            refused(session.clone(), leave).await;
        }
        // What the server's own rules keep read-only (the session's value
        // comes from its start, a role's defaults only at login), checked
        // all the same.
        for kept in [
            "RESET default_transaction_read_only",
            "RESET ALL",
            "DISCARD ALL",
            "SET ROLE NONE",
            "SET SESSION AUTHORIZATION DEFAULT",
        ] {
            exec_ok(&session, kept).await;
            refused(session.clone(), kept.into()).await;
        }
        // Inside a transaction: the transaction itself, and the session
        // after it, whether it commits or rolls back. The check after BEGIN
        // runs no query in the block: its isolation can still be chosen.
        exec_ok(&session, "BEGIN").await;
        exec_ok(&session, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").await;
        exec_ok(&session, "ROLLBACK").await;
        exec_ok(&session, "BEGIN").await;
        was_set_back(
            run(&session, "SET TRANSACTION READ WRITE").await,
            "SET TRANSACTION READ WRITE",
        );
        refused(session.clone(), "SET TRANSACTION READ WRITE".into()).await;
        exec_ok(&session, "ROLLBACK").await;
        for end in ["COMMIT", "ROLLBACK"] {
            exec_ok(&session, "BEGIN").await;
            let leave = format!("SELECT {SCHEMA}.leave()");
            was_set_back(run(&session, &leave).await, &leave);
            assert_eq!(
                scalar(&session, "SELECT current_setting('transaction_read_only')").await,
                "on"
            );
            exec_ok(&session, end).await;
            refused(session.clone(), format!("{leave}; {end}")).await;
        }
        // A result let go before its end: the server finishes it in the
        // block, and the next statement finds the session left, sets it
        // back and is not run.
        exec_ok(&session, "BEGIN").await;
        let mut execution = kerno_core::exec::run(
            session.clone(),
            format!("SELECT {SCHEMA}.leave() FROM generate_series(1, 20000)"),
            kerno_core::exec::RowLimit::Rows(10),
        );
        assert_eq!(common::read_rows(&mut execution, 10).await, (10, false));
        drop(execution);
        match run(&session, "SELECT 1").await {
            Err(Error::ReadOnly(why)) if why.contains("did not run this one") => {}
            other => panic!("{name}: after a result let go: {other:?}"),
        }
        assert_eq!(
            scalar(&session, "SHOW default_transaction_read_only").await,
            "on"
        );
        exec_ok(&session, "COMMIT").await;
        refused(session.clone(), "a result let go".into()).await;
        // A default set on the role is read at the next login, after the
        // session's own setting: still read-only.
        exec_ok(
            &plain,
            "ALTER ROLE kerno IN DATABASE kerno SET default_transaction_read_only = off",
        )
        .await;
        let again = common::connect(&read_only).await.unwrap();
        refused(again.clone(), "ALTER ROLE … SET".into()).await;
        again.close().await;

        // What the check costs on this computer (D-152 gives the numbers).
        let each = |session: std::sync::Arc<dyn Session>| async move {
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
            scalar(&plain, &format!("SELECT count(*) FROM {SCHEMA}.t")).await,
            "1",
            "{name}: written"
        );
        session.close().await;
        plain.close().await;
    }
}

/// The kinds of statement Kerno sends, read by the server before they run
/// (K86): PostgreSQL parses every kind it runs, so on a careful connection
/// none is sent unread; nothing runs.
#[tokio::test]
async fn the_server_reads_every_kind_of_statement_first() {
    const SCHEMA: &str = "kerno_test_k86b_kinds";
    for (name, params) in servers() {
        let _scratch = Scratch(params.clone(), SCHEMA);
        let session = common::connect(&params).await.unwrap();
        for sql in [
            format!("DROP SCHEMA IF EXISTS {SCHEMA} CASCADE"),
            format!("CREATE SCHEMA {SCHEMA}"),
            format!("CREATE TABLE {SCHEMA}.t (id int)"),
            format!("CREATE TABLE {SCHEMA}.v (id int)"),
        ] {
            exec_ok(&session, &sql).await;
        }
        for kind in [
            "BEGIN".to_string(),
            "COMMIT".into(),
            "SET search_path = public".into(),
            "SHOW search_path".into(),
            format!("EXPLAIN SELECT * FROM {SCHEMA}.t"),
            format!("VACUUM {SCHEMA}.t"),
            format!("ANALYZE {SCHEMA}.t"),
            format!("COPY {SCHEMA}.t TO STDOUT"),
            "LISTEN kerno_test_k86b_kinds".into(),
            format!("LOCK TABLE {SCHEMA}.t IN ACCESS SHARE MODE"),
            format!("CREATE TABLE {SCHEMA}.u (id int)"),
            format!("DROP TABLE {SCHEMA}.t"),
            "DO $$ BEGIN PERFORM 1; END $$".into(),
            "DISCARD ALL".into(),
        ] {
            match session.one_statement(&kind).await {
                Ok(true) => {}
                other => panic!("{name}: {kind}: {other:?}"),
            }
        }
        // A `$1` Kerno did not fill in: Parse takes it where it can tell
        // its type, the simple protocol refuses it; nothing runs.
        let marker = format!("INSERT INTO {SCHEMA}.v VALUES ($1)");
        assert!(
            matches!(session.one_statement(&marker).await, Ok(true)),
            "{name}"
        );
        assert!(run(&session, &marker).await.is_err(), "{name}");
        let typed = session.one_statement("SELECT $1").await;
        eprintln!("{name}: SELECT $1 read first: {typed:?}");
        assert!(run(&session, "SELECT $1").await.is_err(), "{name}");
        assert_eq!(
            scalar(&session, &format!("SELECT count(*) FROM {SCHEMA}.v")).await,
            "0"
        );
        // A refused Parse aborts the open block, and the session says so.
        exec_ok(&session, "BEGIN").await;
        assert!(session.one_statement("select * fro t").await.is_err());
        assert_eq!(session.tx_state(), kerno_core::TxState::Failed, "{name}");
        exec_ok(&session, "ROLLBACK").await;
        assert_eq!(
            scalar(&session, &format!("SELECT count(*) FROM {SCHEMA}.t")).await,
            "0"
        );
        session.close().await;
    }
}
