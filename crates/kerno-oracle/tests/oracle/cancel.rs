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

/// Which way bytes went through the [`Tee`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    ToServer,
    ToClient,
}

/// What a [`Tee`] read, in the order it read it.
type TeeLog = Arc<std::sync::Mutex<Vec<(Way, Vec<u8>)>>>;

/// A TCP tee between Kerno's relay and the server: it forwards both ways
/// as it reads, and keeps what it read, in the order it was read (review of
/// K89: the server takes a marker written inside a packet as well as one
/// between two, so only the bytes themselves prove where it was written).
struct Tee {
    port: u16,
    log: TeeLog,
    /// While set, nothing is forwarded either way: a server that stopped
    /// answering, its connections still open.
    stalled: Arc<std::sync::atomic::AtomicBool>,
    /// Once set, an interrupt marker goes to the server before the next
    /// bytes of the session's: a break left over from an earlier Stop, which
    /// lands on the next statement (review of K89).
    inject: Arc<std::sync::atomic::AtomicBool>,
}

impl Tee {
    fn start() -> Tee {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = TeeLog::default();
        let stalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let inject = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (shared, stall, injecting) = (log.clone(), stalled.clone(), inject.clone());
        std::thread::spawn(move || {
            // Every connection is forwarded; only the first one, the
            // session's, is kept in the log.
            for (at, client) in listener.incoming().enumerate() {
                let Ok(client) = client else {
                    return;
                };
                let server =
                    std::net::TcpStream::connect(("127.0.0.1", testing::port(ORA))).unwrap();
                let pump =
                    |mut from: std::net::TcpStream, mut to: std::net::TcpStream, way: Way| {
                        let (log, stall) = (shared.clone(), stall.clone());
                        let injecting = injecting.clone();
                        std::thread::spawn(move || {
                            use std::io::{Read as _, Write as _};
                            let mut buffer = vec![0u8; 64 * 1024];
                            loop {
                                let read = match from.read(&mut buffer) {
                                    Ok(0) | Err(_) => break,
                                    Ok(read) => read,
                                };
                                while stall.load(std::sync::atomic::Ordering::Acquire) {
                                    std::thread::sleep(Duration::from_millis(20));
                                }
                                // The session was idle: these bytes start a
                                // packet, and the marker goes before them.
                                if at == 0
                                    && way == Way::ToServer
                                    && injecting.swap(false, std::sync::atomic::Ordering::AcqRel)
                                {
                                    let marker = [0, 0, 0, 11, 12, 0, 0, 0, 1, 0, 3];
                                    log.lock().unwrap().push((way, marker.to_vec()));
                                    if to.write_all(&marker).is_err() {
                                        break;
                                    }
                                }
                                if at == 0 {
                                    log.lock().unwrap().push((way, buffer[..read].to_vec()));
                                }
                                if to.write_all(&buffer[..read]).is_err() {
                                    break;
                                }
                            }
                            let _ = to.shutdown(std::net::Shutdown::Write);
                        })
                    };
                pump(
                    client.try_clone().unwrap(),
                    server.try_clone().unwrap(),
                    Way::ToServer,
                );
                pump(server, client, Way::ToClient);
            }
        });
        Tee {
            port,
            log,
            stalled,
            inject,
        }
    }

    /// Puts an interrupt marker before the next bytes the session sends.
    fn inject_marker(&self) {
        self.inject
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Stops forwarding (`true`), or forwards again.
    fn stall(&self, stalled: bool) {
        self.stalled
            .store(stalled, std::sync::atomic::Ordering::Release);
    }

    /// The packets the relay sent the server, read with a framer of the
    /// test's own: 2-byte lengths until the server's `ACCEPT` (type 2) went
    /// the other way, 4-byte after. Panics on a length or a type no TNS
    /// stream has: a marker written inside a packet shifts every length
    /// after it.
    fn packets_to_server(&self) -> Vec<(u8, Vec<u8>)> {
        let log = self.log.lock().unwrap();
        let (mut packets, mut pending, mut wide) = (Vec::new(), Vec::<u8>::new(), false);
        let mut answer = Vec::<u8>::new();
        for (way, bytes) in log.iter() {
            if *way == Way::ToClient {
                // The server's answers before its accept: narrow packets.
                if !wide {
                    answer.extend(bytes);
                    while answer.len() >= 8 {
                        let length = usize::from(u16::from_be_bytes([answer[0], answer[1]]));
                        if answer.len() < length {
                            break;
                        }
                        wide |= answer[4] == 2;
                        answer.drain(..length);
                    }
                }
                continue;
            }
            pending.extend(bytes);
            while pending.len() >= 8 {
                let length = match wide {
                    true => u32::from_be_bytes([pending[0], pending[1], pending[2], pending[3]])
                        as usize,
                    false => usize::from(u16::from_be_bytes([pending[0], pending[1]])),
                };
                let kind = pending[4];
                assert!(
                    (8..=2 * 1024 * 1024).contains(&length) && [1, 6, 12, 14].contains(&kind),
                    "packet {} to the server: length {length}, type {kind}: the stream is \
                     misframed (wide {wide})",
                    packets.len()
                );
                if pending.len() < length {
                    break;
                }
                packets.push((kind, pending[8..length].to_vec()));
                pending.drain(..length);
            }
        }
        assert!(
            pending.is_empty(),
            "{} bytes left after the last packet",
            pending.len()
        );
        packets
    }

    /// How many bytes went to the server so far.
    fn sent(&self) -> usize {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|(way, _)| *way == Way::ToServer)
            .map(|(_, bytes)| bytes.len())
            .sum()
    }

    /// How many interrupt markers (type 12, data `1 0 3`) went to the server.
    fn interrupts(&self) -> usize {
        self.packets_to_server()
            .iter()
            .filter(|(kind, data)| *kind == 12 && data.as_slice() == [1, 0, 3])
            .count()
    }
}

/// A Stop while a statement of several megabytes is sent, in many packets:
/// every byte the server got is whole TNS packets, the marker one of them
/// (the tee's own framer reads the stream); the session is the same one
/// after, its connection never replaced; and a CLOB the statement writes
/// is either absent or whole, never torn (review of K89: the test before
/// passed with a marker written inside a packet, the connection dropped and
/// a new one opened in its place).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_a_large_statement_is_sent_writes_the_marker_between_packets() {
    if !ready() {
        return;
    }
    let _table = Scratch::new(
        &["DROP TABLE IF EXISTS kerno_test.kerno_test_lob PURGE"],
        &["CREATE TABLE kerno_test.kerno_test_lob (round NUMBER PRIMARY KEY, body CLOB)"],
    );
    let tee = Tee::start();
    let params = ConnectParams {
        port: tee.port,
        ..testing::params(ORA)
    };
    let session = connect(&params).await.expect("connect through the tee");
    let before = sid(&session).await;
    // 64 pieces of 32,000 characters, each piece its own: 2 MB of text,
    // after a comment of 12 MB, so that the Stops land while it is sent.
    let piece = |n: usize| -> String {
        let seed = format!("{n:05}abcdefghijklmnopqrstuvwxyz");
        seed.chars().cycle().take(32_000).collect()
    };
    let pieces = 64;
    let comment = "x".repeat(12 * 1024 * 1024);
    let expected: String = (0..pieces).map(piece).collect();
    let block = |round: u64| -> String {
        let mut sql =
            format!("DECLARE c CLOB; BEGIN /* {comment} */ DBMS_LOB.CREATETEMPORARY(c, TRUE);\n");
        for n in 0..pieces {
            sql.push_str(&format!(
                "DBMS_LOB.WRITEAPPEND(c, 32000, '{}');\n",
                piece(n)
            ));
        }
        sql.push_str(&format!(
            "INSERT INTO kerno_test.kerno_test_lob VALUES ({round}, c); END;"
        ));
        sql
    };
    let mut outcomes = Vec::new();
    // Stops each time the tee has seen another 2 MB of the statement go by
    // (the relay is then in the middle of sending it), six in a statement,
    // the first one later in each round.
    for round in 0..12u64 {
        let sql = block(round);
        let base = tee.sent();
        let mut execution = exec::run(session.clone(), sql, RowLimit::All);
        let start = Instant::now();
        let first = (round as usize % 4) * 512 * 1024;
        for stop in 0..6 {
            let mark = base + first + stop * 2 * 1024 * 1024;
            while tee.sent() < mark && start.elapsed() < Duration::from_secs(30) {
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
            session.cancel().await.unwrap();
        }
        let delay = first;
        let (result, notices) = ended(&mut execution).await;
        outcomes.push(format!("after {} MB: {result:?}", delay >> 20));
        assert!(
            matches!(result, Ok(()) | Err(Error::Cancelled)),
            "{outcomes:?} {notices:?}"
        );
        assert!(
            !notices.iter().any(|n| n.contains("opened a new one")),
            "the connection was replaced: {outcomes:?} {notices:?}"
        );
        assert_eq!(sid(&session).await, before, "{outcomes:?}");
        // Absent, or whole.
        let length = seen(&format!(
            "SELECT MAX(TO_CHAR(DBMS_LOB.GETLENGTH(body))) FROM kerno_test.kerno_test_lob \
             WHERE round = {round}"
        ));
        if let Some(length) = length {
            assert_eq!(length, expected.len().to_string(), "{outcomes:?}");
            let stored: String = system()
                .query_row(
                    &format!("SELECT body FROM kerno_test.kerno_test_lob WHERE round = {round}"),
                    &[],
                )
                .unwrap()
                .get::<String>(0)
                .unwrap();
            assert!(stored == expected, "round {round}: a torn CLOB");
        }
    }
    eprintln!("{outcomes:?}");
    // Every byte the server got is whole packets, the markers among them.
    let markers = tee.interrupts();
    assert!(
        outcomes.iter().any(|o| o.contains("Cancelled")) && markers > 0,
        "no Stop reached the statement ({markers} markers): {outcomes:?}"
    );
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

/// A server that stops answering (the tee forwards nothing more, its
/// connections open) while a user who may run `ALTER SYSTEM` stops a
/// statement and then disconnects: `close` returns at once and the run
/// ends, no thread left waiting (review of K89: the `CANCEL SQL` of the
/// side connection waited for ever, holding the lock that the statement's
/// end waits for, and `close` waited on the side connection's).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_stops_answering_holds_no_thread() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &["DROP USER IF EXISTS kerno_test_staller CASCADE"],
        &[
            "CREATE USER kerno_test_staller IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION, ALTER SYSTEM TO kerno_test_staller",
        ],
    );
    let tee = Tee::start();
    let params = ConnectParams {
        port: tee.port,
        user: "kerno_test_staller".into(),
        ..testing::params(ORA)
    };
    let session = connect(&params).await.expect("connect through the tee");
    // A first Stop opens the side connection, through the tee too.
    let (result, _, _) = cancelled(&session, "BEGIN DBMS_SESSION.SLEEP(30); END;").await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    tee.stall(true);
    let mut execution = exec::run(session.clone(), "SELECT 1 FROM dual".into(), RowLimit::All);
    tokio::time::sleep(Duration::from_millis(300)).await;
    session.cancel().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    // `close` from a thread of its own, so that a close that waits shows.
    let (closed, done) = std::sync::mpsc::channel();
    let (closing, runtime) = (session.clone(), tokio::runtime::Handle::current());
    std::thread::spawn(move || {
        runtime.block_on(closing.close());
        let _ = closed.send(());
    });
    let waited = done.recv_timeout(Duration::from_secs(3));
    // The server still says nothing: the run ends all the same, the side
    // connection's call bounded, nothing reopened for a closed session.
    let ended = tokio::time::timeout(Duration::from_secs(12), ended(&mut execution)).await;
    tee.stall(false);
    assert!(waited.is_ok(), "close waited on the stopped server");
    assert!(ended.is_ok(), "the run did not end");
}

/// A Stop racing the natural end of a write, for each way of stopping (the
/// marker for KERNO, `CANCEL SQL` for a user who may): the write is either
/// committed and said done, or undone and said cancelled; the next
/// statement runs at once, in the same session, and nothing is left open
/// (review of K89: a break that came after the end landed on Kerno's own
/// block, its commit, or the user's next statement).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_racing_a_write_commits_it_or_undoes_it() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &[
            "DROP USER IF EXISTS kerno_test_racer CASCADE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_race PURGE",
        ],
        &[
            "CREATE USER kerno_test_racer IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION, ALTER SYSTEM TO kerno_test_racer",
            "CREATE TABLE kerno_test.kerno_test_race (id NUMBER PRIMARY KEY, n NUMBER)",
            "INSERT INTO kerno_test.kerno_test_race VALUES (1, 0)",
            "GRANT SELECT, UPDATE ON kerno_test.kerno_test_race TO kerno_test_racer",
            "GRANT SELECT ON analytics.big_table TO kerno_test_racer",
        ],
    );
    let stored = || {
        seen("SELECT TO_CHAR(n) FROM kerno_test.kerno_test_race WHERE id = 1")
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    // A write of a tenth of a second or so, so that the Stops below fall
    // during it, at its end and after.
    let write = "UPDATE kerno_test.kerno_test_race SET n = n + 1 WHERE id = 1 \
                 AND (SELECT COUNT(*) FROM analytics.big_table a CROSS JOIN analytics.big_table b \
                 WHERE a.id <= 200 AND b.id <= 5000 AND a.id + b.id < 0) = 0";
    for user in ["kerno", "kerno_test_racer"] {
        let session = open_as(user).await;
        let before = sid(&session).await;
        let timed = Instant::now();
        collect(&session, write).await;
        let took = timed.elapsed();
        let mut expected = stored();
        let mut cancelled = 0;
        for round in 0..40u32 {
            let mut execution = exec::run(session.clone(), write.into(), RowLimit::All);
            // From two thirds of its time to a third past its end.
            tokio::time::sleep(took * (80 + round) / 120).await;
            session.cancel().await.unwrap();
            let (result, notices) = ended(&mut execution).await;
            match &result {
                Ok(()) => expected += 1,
                Err(Error::Cancelled) => cancelled += 1,
                Err(error) => panic!("{user} round {round}: {error:?} {notices:?}"),
            }
            assert_eq!(
                one(&session, "SELECT 'clean' FROM dual").await.as_deref(),
                Some("clean"),
                "{user} round {round}"
            );
            assert_eq!(sid(&session).await, before, "{user} round {round}");
            assert_eq!(
                session.tx_state(),
                kerno_core::TxState::Idle,
                "{user} round {round}"
            );
            assert_eq!(stored(), expected, "{user} round {round}: {result:?}");
        }
        eprintln!("{user}: {cancelled} of 40 cancelled (the write takes {took:?})");
        session.close().await;
    }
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
        notices.iter().any(|n| n.contains("had not stopped")),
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
/// connection of oracledb's gives, and so do a hundred thousand rows
/// fetched in thousands of packets (review of K89: the fifty small results
/// alone let a relay that changed a byte of a large read pass).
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
        .chain([
            "SELECT id, hash, username, TO_CHAR(amount), TO_CHAR(day, 'YYYY-MM-DD') \
             FROM analytics.big_table WHERE id <= 100000 ORDER BY id"
                .to_string(),
        ])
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
        assert!(!relayed.is_empty(), "{sql}");
        assert!(relayed == straight, "{sql}: the relayed rows differ");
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

/// A Stop never throws away an open transaction by itself (D-161): a wait
/// stopped inside the user's own transaction keeps its connection past the
/// grace and says once that Oracle has not stopped it yet; Oracle reads the
/// marker only after the wait, so the block finishes, said too, in the same
/// session, the transaction and its rows still there; only a close of the
/// session (the app's "Disconnect") gives it up, and the server rolls it
/// back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_never_throws_away_an_open_transaction() {
    if !ready() {
        return;
    }
    let _table = Scratch::new(
        &["DROP TABLE IF EXISTS kerno_test.kerno_test_keep PURGE"],
        &["CREATE TABLE kerno_test.kerno_test_keep (id NUMBER PRIMARY KEY)"],
    );
    let count = || seen("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.kerno_test_keep");
    let session = open().await;
    let before = sid(&session).await;
    collect(&session, session.dialect().begin_sql()).await;
    collect(
        &session,
        "INSERT INTO kerno_test.kerno_test_keep VALUES (1)",
    )
    .await;
    assert_eq!(session.tx_state(), kerno_core::TxState::Open);
    let mut execution = exec::run(
        session.clone(),
        "BEGIN INSERT INTO kerno_test.kerno_test_keep VALUES (3); DBMS_SESSION.SLEEP(7); END;"
            .into(),
        RowLimit::All,
    );
    running(&before).await;
    let asked = Instant::now();
    session.cancel().await.unwrap();
    // Past the grace: said once, and nothing replaced.
    let mut said = Vec::new();
    let result = loop {
        match tokio::time::timeout(Duration::from_secs(20), execution.next()).await {
            Ok(Some(ExecEvent::Notice(notice))) => said.push((asked.elapsed(), notice.message)),
            Ok(Some(ExecEvent::Finished(result))) => break result,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => panic!("the run did not end: {said:?}"),
        }
    };
    let took = asked.elapsed();
    assert!(result.is_ok(), "{result:?} {said:?}");
    assert!(
        said.iter()
            .any(|(_, m)| m.contains("ran this statement to its end")),
        "{said:?}"
    );
    let stopping: Vec<_> = said
        .iter()
        .filter(|(_, message)| message.contains("has not stopped this statement yet"))
        .collect();
    assert_eq!(stopping.len(), 1, "{said:?}");
    assert!(
        stopping[0].0 >= kerno_oracle::WAIT_GRACE && stopping[0].0 < Duration::from_secs(6),
        "said at {:?}",
        stopping[0].0
    );
    assert!(
        !said.iter().any(|(_, m)| m.contains("opened a new one")),
        "{said:?}"
    );
    // The wait ended on its own (7 s); the marker came after, taken by Kerno.
    assert!(took >= Duration::from_secs(5), "{took:?}");
    assert_eq!(sid(&session).await, before, "the connection was replaced");
    assert_eq!(session.tx_state(), kerno_core::TxState::Open);
    assert_eq!(
        one(&session, "SELECT COUNT(*) FROM kerno_test.kerno_test_keep")
            .await
            .as_deref(),
        Some("2")
    );
    assert_eq!(count().as_deref(), Some("0"), "uncommitted");
    // A second Stop, then the user disconnects: the run ends at once, and
    // the server rolls the open transaction back.
    collect(
        &session,
        "INSERT INTO kerno_test.kerno_test_keep VALUES (2)",
    )
    .await;
    let mut execution = exec::run(
        session.clone(),
        "BEGIN DBMS_SESSION.SLEEP(30); END;".into(),
        RowLimit::All,
    );
    running(&before).await;
    session.cancel().await.unwrap();
    tokio::time::sleep(kerno_oracle::WAIT_GRACE + Duration::from_millis(500)).await;
    assert!(activity(&before).starts_with("ACTIVE"), "still waiting");
    let closing = Instant::now();
    session.close().await;
    let (result, _) = ended(&mut execution).await;
    assert!(
        closing.elapsed() < Duration::from_secs(3),
        "{:?}",
        closing.elapsed()
    );
    assert!(result.is_err(), "{result:?}");
    // The old server session sleeps on, then rolls back and goes: the test
    // ends it now, as the server does at the end of its wait.
    if let Some(serial) = seen(&format!(
        "SELECT TO_CHAR(serial#) FROM v$session WHERE sid = {before}"
    )) {
        as_system(&format!(
            "ALTER SYSTEM KILL SESSION '{before},{serial}' IMMEDIATE"
        ));
    }
    until("the old session gone", Duration::from_secs(20), || {
        activity(&before) == "GONE"
    })
    .await;
    assert_eq!(count().as_deref(), Some("0"), "rolled back");
}

/// A break that lands on a write in the user's own transaction (one left
/// over from an earlier Stop: review of K89) fails it; what the server kept
/// of it stays in the transaction, and Kerno says what it can know of it
/// (D-161): exactly when the user may read `V$TRANSACTION` (KERNO, through
/// `SELECT_CATALOG_ROLE`), "cannot tell" otherwise. The session's own count
/// is the truth the notice is held to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_write_in_the_users_transaction_says_what_it_left() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &[
            "DROP USER IF EXISTS kerno_test_writer CASCADE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_kept PURGE",
        ],
        &[
            "CREATE USER kerno_test_writer IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION TO kerno_test_writer",
            "CREATE TABLE kerno_test.kerno_test_kept (who VARCHAR2(30), id NUMBER)",
            "GRANT SELECT, INSERT ON kerno_test.kerno_test_kept TO kerno_test_writer",
        ],
    );
    let mut outcomes = Vec::new();
    for user in ["kerno", "kerno_test_writer"] {
        let tee = Tee::start();
        let params = ConnectParams {
            port: tee.port,
            user: user.into(),
            ..testing::params(ORA)
        };
        let session = connect(&params).await.expect("connect through the tee");
        let count = |id: u32| {
            format!(
                "SELECT COUNT(*) FROM kerno_test.kerno_test_kept WHERE who = '{user}' AND id = {id}"
            )
        };
        collect(&session, session.dialect().begin_sql()).await;
        collect(
            &session,
            &format!("INSERT INTO kerno_test.kerno_test_kept VALUES ('{user}', 1)"),
        )
        .await;
        tee.inject_marker();
        let mut execution = exec::run(
            session.clone(),
            format!("INSERT INTO kerno_test.kerno_test_kept VALUES ('{user}', 2)"),
            RowLimit::All,
        );
        let (result, notices) = ended(&mut execution).await;
        let error = result.expect_err("the break failed the write");
        assert_eq!(code(&error).as_deref(), Some("ORA-01013"), "{error:?}");
        assert_eq!(session.tx_state(), kerno_core::TxState::Open, "{user}");
        let kept = one(&session, &count(2)).await.as_deref() == Some("1");
        let says_kept = notices
            .iter()
            .any(|n| n.contains("after the server had run it"));
        let says_unknown = notices.iter().any(|n| n.contains("cannot tell"));
        if user == "kerno" {
            assert_eq!(says_kept, kept, "{user}: kept {kept}, {notices:?}");
            assert!(!says_unknown, "{notices:?}");
        } else {
            assert!(says_unknown && !says_kept, "{user}: {notices:?}");
        }
        // The first row is still the transaction's.
        assert_eq!(one(&session, &count(1)).await.as_deref(), Some("1"));
        if user == "kerno" {
            // What the notice reads: the undo records grow with a write the
            // server keeps, and not with one it undoes.
            let undo = "SELECT t.used_urec FROM v$transaction t, v$session s \
                        WHERE s.taddr = t.addr AND s.sid = SYS_CONTEXT('USERENV', 'SID')";
            let number = |text: Option<String>| text.unwrap().parse::<u64>().unwrap();
            let start = number(one(&session, undo).await);
            failure(
                &session,
                &format!("INSERT INTO kerno_test.kerno_test_kept VALUES ('{user}', 1 / 0)"),
            )
            .await;
            assert_eq!(number(one(&session, undo).await), start, "undone");
            collect(
                &session,
                &format!("INSERT INTO kerno_test.kerno_test_kept VALUES ('{user}', 3)"),
            )
            .await;
            assert!(number(one(&session, undo).await) > start, "kept");
        }
        outcomes.push((user, kept));
        collect(&session, "ROLLBACK").await;
        session.close().await;
    }
    eprintln!("kept by the server: {outcomes:?}");
}
