//! Stop on Oracle (K89, D-155), against `kerno-oracle`: the interrupt marker
//! Kerno's relay writes (KERNO holds no `ALTER SYSTEM`) during running SQL,
//! a large fetch, a large statement being sent, twice, idle and racing the
//! natural end; a wait cut by closing the connection and a new one opened;
//! `CANCEL SQL` for a user who may; fifty statements through the relay as a
//! direct connection gives them; the relay through an SSH tunnel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::common::*;
use kerno_core::config::{ConnectParams, SshAuth};
use kerno_core::exec::{self, ExecEvent, Execution, RowLimit};
use kerno_core::ssh::{Tunnel, TunnelRequest};
use kerno_core::{Error, Session, testing};

/// A cross join of the million rows with itself: seconds of CPU.
const SPIN: &str = "SELECT COUNT(*) FROM analytics.big_table a CROSS JOIN analytics.big_table b \
                    WHERE a.id + b.id < 0";

/// Waits until the session `sid` runs a statement on the server.
async fn running(sid: &str) {
    until(
        "the statement running on the server",
        Duration::from_secs(20),
        || activity(sid).starts_with("ACTIVE"),
    )
    .await;
}

/// How an execution ended, and the notices it gave.
async fn ended(execution: &mut Execution) -> (kerno_core::Result<()>, Vec<String>) {
    let mut notices = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(70), execution.next()).await {
            Err(_) => panic!("the execution did not end"),
            Ok(Some(ExecEvent::Finished(result))) => return (result, notices),
            Ok(Some(ExecEvent::Notice(notice))) => notices.push(notice.message),
            Ok(Some(_)) => {}
            Ok(None) => return (Ok(()), notices),
        }
    }
}

/// Runs `sql`, cancels once it runs on the server, and says how long the
/// cancel took to end it.
async fn cancelled(
    session: &Arc<dyn Session>,
    sql: &str,
) -> (kerno_core::Result<()>, Vec<String>, Duration) {
    let sid = sid(session).await;
    let mut execution = exec::run(session.clone(), sql.into(), RowLimit::All);
    running(&sid).await;
    let asked = Instant::now();
    session.cancel().await.unwrap();
    let (result, notices) = ended(&mut execution).await;
    (result, notices, asked.elapsed())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_marker_stops_running_sql_and_the_session_goes_on() {
    if !ready() {
        return;
    }
    let session = open().await;
    let before = sid(&session).await;
    let (result, _, took) = cancelled(&session, SPIN).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    // The same session, usable at once: the marker was taken by the call.
    assert_eq!(sid(&session).await, before);
    assert_eq!(
        one(&session, "SELECT 'next' FROM dual").await.as_deref(),
        Some("next")
    );
    // Twice in a row, and once more when nothing runs.
    let (result, _, _) = cancelled(&session, SPIN).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    session.cancel().await.unwrap();
    session.cancel().await.unwrap();
    assert_eq!(
        one(&session, "SELECT 'idle' FROM dual").await.as_deref(),
        Some("idle")
    );
    assert_eq!(sid(&session).await, before);
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_marker_stops_a_large_fetch() {
    if !ready() {
        return;
    }
    let session = open().await;
    let before = sid(&session).await;
    let mut execution = exec::run(
        session.clone(),
        "SELECT * FROM analytics.big_table ORDER BY id".into(),
        RowLimit::All,
    );
    let mut rows = 0;
    while rows < 20_000 {
        if let Some(ExecEvent::Rows(batch)) = execution.next().await {
            rows += batch.row_count();
        }
    }
    session.cancel().await.unwrap();
    let (result, _) = ended(&mut execution).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(sid(&session).await, before);
    assert_eq!(
        one(&session, "SELECT 'after the fetch' FROM dual")
            .await
            .as_deref(),
        Some("after the fetch")
    );
    // A fetch the server is working on (each row counts 200,000 others):
    // only the marker stops it there, in the same session (without it the
    // grace would close the connection and a new session would answer).
    let slow = "SELECT a.id, (SELECT COUNT(*) FROM analytics.big_table b \
                WHERE b.id <= 200000 AND b.id + a.id > a.id) AS n \
                FROM analytics.big_table a ORDER BY a.id";
    let mut execution = exec::run(session.clone(), slow.into(), RowLimit::All);
    while !matches!(execution.next().await, Some(ExecEvent::Rows(_))) {}
    running(&before).await;
    let asked = Instant::now();
    session.cancel().await.unwrap();
    let (result, _) = ended(&mut execution).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(sid(&session).await, before);
    // A consumer that stops asking, then cancels: no fetch is under way, and
    // the session's own wait for rows stops (the marker is taken after).
    let mut execution = exec::run(
        session.clone(),
        "SELECT * FROM analytics.big_table ORDER BY id".into(),
        RowLimit::Rows(100),
    );
    while !matches!(execution.next().await, Some(ExecEvent::Rows(_))) {}
    session.cancel().await.unwrap();
    let (result, _) = ended(&mut execution).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(
        one(&session, "SELECT 'still' FROM dual").await.as_deref(),
        Some("still")
    );
    session.close().await;
}

/// A statement of several megabytes is sent in many packets: after a Stop
/// while it is under way the session answers the next statement, whatever
/// the server made of it. That the marker waits for a packet's end is the
/// relay's unit test (`a_marker_waits_for_the_packet_the_client_is_sending`):
/// this one does not tell the two apart (a marker written inside a packet
/// still passed it once, D-155).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_a_large_statement_is_sent_leaves_the_session_usable() {
    if !ready() {
        return;
    }
    let session = open().await;
    let comment = "x".repeat(32 * 1024 * 1024);
    let sql = format!("BEGIN NULL; /* {comment} */ END;");
    let mut outcomes = Vec::new();
    for delay in [1u64, 2, 3, 5, 8, 13] {
        let mut execution = exec::run(session.clone(), sql.clone(), RowLimit::All);
        // The run starts on the session's thread; the statement is then
        // being written to the relay.
        tokio::time::sleep(Duration::from_millis(delay)).await;
        session.cancel().await.unwrap();
        let (result, _) = ended(&mut execution).await;
        outcomes.push(format!("{delay} ms: {result:?}"));
        assert!(
            matches!(result, Ok(()) | Err(Error::Cancelled)),
            "{outcomes:?}"
        );
        assert_eq!(
            one(&session, "SELECT 'usable' FROM dual").await.as_deref(),
            Some("usable"),
            "{outcomes:?}"
        );
    }
    eprintln!("{outcomes:?}");
    session.close().await;
}

/// A Stop that crosses the statement's own end: the marker then reaches an
/// idle session, which would fail the next statement once; the session
/// takes it first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_racing_the_natural_end_fails_nothing_after() {
    if !ready() {
        return;
    }
    let session = open().await;
    let mut cancelled = 0;
    for round in 0..30u64 {
        let mut execution = exec::run(
            session.clone(),
            "SELECT COUNT(*) FROM shop.order_items".into(),
            RowLimit::All,
        );
        tokio::time::sleep(Duration::from_micros(round * 300)).await;
        session.cancel().await.unwrap();
        let (result, _) = ended(&mut execution).await;
        cancelled += usize::from(result.is_err());
        assert!(
            matches!(result, Ok(()) | Err(Error::Cancelled)),
            "{round}: {result:?}"
        );
        assert_eq!(
            one(&session, "SELECT 'clean' FROM dual").await.as_deref(),
            Some("clean"),
            "round {round}"
        );
    }
    eprintln!("{cancelled} of 30 cancelled");
    session.close().await;
}

/// A statement that waits (`DBMS_SESSION.SLEEP`, a row lock) reads the
/// marker only when the wait ends: past the grace, Kerno closes the
/// connection and opens a new one, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_is_cut_and_the_connection_replaced() {
    if !ready() {
        return;
    }
    let session = open().await;
    let old = sid(&session).await;
    let serial = one(
        &session,
        "SELECT serial# FROM v$session WHERE sid = SYS_CONTEXT('USERENV', 'SID')",
    )
    .await;
    let (result, notices, took) = cancelled(&session, "BEGIN DBMS_SESSION.SLEEP(60); END;").await;
    // The old session, sleeping on, is the server's to end; the test ends it.
    if let Some(serial) = serial {
        as_system(&format!(
            "ALTER SYSTEM KILL SESSION '{old},{serial}' IMMEDIATE"
        ));
    }
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(
        took < kerno_oracle::WAIT_GRACE + Duration::from_secs(5),
        "{took:?}"
    );
    assert!(
        notices
            .iter()
            .any(|n| n.contains("was waiting on the server")),
        "{notices:?}"
    );
    let new = sid(&session).await;
    assert_ne!(new, old);
    assert_eq!(
        one(&session, "SELECT 'new' FROM dual").await.as_deref(),
        Some("new")
    );
    session.close().await;
}

/// A user who may run `ALTER SYSTEM`: Stop is `CANCEL SQL` from a side
/// connection, which stops waits too (a sleep, a row lock), and keeps the
/// session; a cancel racing the end fails nothing after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_sql_stops_waits_for_a_user_who_may() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &[
            "DROP USER IF EXISTS kerno_test_canceller CASCADE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_lock PURGE",
        ],
        &[
            "CREATE USER kerno_test_canceller IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION, ALTER SYSTEM TO kerno_test_canceller",
            "CREATE TABLE kerno_test.kerno_test_lock (id NUMBER PRIMARY KEY, n NUMBER)",
            "INSERT INTO kerno_test.kerno_test_lock VALUES (1, 0)",
            "GRANT SELECT, UPDATE ON kerno_test.kerno_test_lock TO kerno_test_canceller",
        ],
    );
    let session = open_as("kerno_test_canceller").await;
    let before = sid(&session).await;
    let (result, notices, took) = cancelled(&session, "BEGIN DBMS_SESSION.SLEEP(60); END;").await;
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "{result:?} {notices:?}"
    );
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(sid(&session).await, before);
    // A row lock held by another session.
    let holder = system();
    holder
        .execute(
            "UPDATE kerno_test.kerno_test_lock SET n = 1 WHERE id = 1",
            &[],
        )
        .unwrap();
    let (result, _, took) = cancelled(
        &session,
        "UPDATE kerno_test.kerno_test_lock SET n = 2 WHERE id = 1",
    )
    .await;
    holder.rollback().unwrap();
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(sid(&session).await, before);
    // Racing the natural end, ten times: the next statement always runs.
    for round in 0..10u64 {
        let mut execution = exec::run(
            session.clone(),
            "SELECT COUNT(*) FROM dual".into(),
            RowLimit::All,
        );
        tokio::time::sleep(Duration::from_millis(round)).await;
        session.cancel().await.unwrap();
        let (result, _) = ended(&mut execution).await;
        assert!(
            matches!(result, Ok(()) | Err(Error::Cancelled)),
            "{round}: {result:?}"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            one(&session, "SELECT 'clean' FROM dual").await.as_deref(),
            Some("clean"),
            "{round}"
        );
    }
    session.close().await;
}

/// Fifty statements of every kind through the relay give what a direct
/// connection of oracledb's gives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fifty_statements_through_the_relay_match_a_direct_connection() {
    if !ready() {
        return;
    }
    let session = open().await;
    let direct = direct("kerno", testing::DB_PASSWORD);
    let statements: Vec<String> = (1..=50)
        .map(|n| match n % 5 {
            0 => format!("SELECT id, email FROM shop.customers WHERE id <= {n} ORDER BY id"),
            1 => format!(
                "SELECT COUNT(*) FROM analytics.big_table WHERE id <= {}",
                n * 1000
            ),
            2 => format!("SELECT RPAD('x', {}, 'y') FROM dual", n * 300),
            3 => format!("SELECT name FROM shop.products WHERE id = {n}"),
            _ => format!("SELECT SUM(quantity) FROM shop.order_items WHERE order_id <= {n}"),
        })
        .collect();
    for sql in &statements {
        let relayed = rows(&session, sql).await;
        let mut straight = Vec::new();
        for row in direct.query(sql, &[]).unwrap() {
            let row = row.unwrap();
            let cells: Vec<Option<String>> = (0..row.columns().len())
                .map(|at| row.get::<Option<String>>(at).unwrap())
                .collect();
            straight.push(cells);
        }
        assert_eq!(relayed, straight, "{sql}");
    }
    session.close().await;
}

/// Through an SSH tunnel the relay is in front of the tunnel's entrance:
/// queries run, and the marker stops running SQL as on plain TCP.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relay_works_through_an_ssh_tunnel() {
    if !ready() || !testing::ssh_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host_keys = testing::trusted_host_keys(dir.path().join("known_hosts")).await;
    let ssh = testing::ssh(SshAuth::Password);
    let secrets = testing::secrets();
    let tunnel = Arc::new(
        Tunnel::open(TunnelRequest {
            ssh: &ssh,
            password: secrets.ssh_password.as_ref(),
            key_passphrase: secrets.ssh_key_passphrase.as_ref(),
            known_hosts: &host_keys.known_hosts,
            learn_into: host_keys.learn_into.as_deref(),
            trusted_fingerprint: host_keys.trusted_fingerprint.as_deref(),
        })
        .await
        .expect("open the tunnel"),
    );
    let params = ConnectParams {
        host: testing::service_name(ORA).into(),
        port: 1521,
        tunnel: Some(tunnel.clone()),
        ..testing::params(ORA)
    };
    let session = connect(&params).await.expect("connect through the tunnel");
    assert_eq!(
        one(&session, "SELECT COUNT(*) FROM shop.customers")
            .await
            .as_deref(),
        Some("500")
    );
    let (result, _, took) = cancelled(&session, SPIN).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(
        one(&session, "SELECT 'tunnelled' FROM dual")
            .await
            .as_deref(),
        Some("tunnelled")
    );
    session.close().await;
}
