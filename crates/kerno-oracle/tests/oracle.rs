//! The Oracle driver against `kerno-oracle` (K89, D-155): connect and its
//! failures in words, every type of the fixture as text, streaming,
//! transactions, server messages, the read-only session, the server's
//! reading of one statement, Kerno's tokens against the server's, and
//! Stop. Each test skips with a `SKIPPED` line when the container is down
//! (`scripts/test-env.sh up --oracle`). Scratch objects live in `KERNO_TEST`
//! or are users named `KERNO_TEST_*`, dropped when the test ends.

#[path = "oracle/cancel.rs"]
mod cancel;
#[path = "oracle/catalog.rs"]
mod catalog;
mod common;
#[path = "oracle/compare.rs"]
mod compare;
#[path = "oracle/edits.rs"]
mod edits;
#[path = "oracle/tls.rs"]
mod tls;
#[path = "oracle/tools.rs"]
mod tools;
#[path = "oracle/users.rs"]
mod users;

use std::time::{Duration, Instant};

use common::*;
use kerno_core::config::{ConnectParams, TlsMode};
use kerno_core::error::{FailureKind, explain};
use kerno_core::exec::{self, ExecEvent, RowLimit};
use kerno_core::{Error, Secret, TxState, TypeKind, testing};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_and_says_what_the_server_is() {
    if !ready() {
        return;
    }
    let session = open().await;
    assert!(
        session.server().version.starts_with("Oracle 23."),
        "{:?}",
        session.server()
    );
    assert_eq!(session.server().version_number.0, 23);
    assert_eq!(session.database().as_deref(), Some("FREEPDB1"));
    assert_eq!(session.schema().as_deref(), Some("KERNO"));
    assert_eq!(session.tx_state(), TxState::Idle);
    assert_eq!(
        one(&session, "SELECT 'x' FROM dual").await.as_deref(),
        Some("x")
    );
    session.ping().await.unwrap();
    // oracledb compiled aws-lc into rustls: the driver found ring installed
    // as the process default, and a bare builder works (K89, D-155).
    assert!(testing::tls_default_is_ring());
    // The session goes through Kerno's relay: the server sees the client's
    // address, the relay's socket, as a local one, and the program is Kerno.
    assert_eq!(
        one(
            &session,
            "SELECT 'ok' FROM v$session WHERE sid = SYS_CONTEXT('USERENV', 'SID')"
        )
        .await
        .as_deref(),
        Some("ok")
    );
    // A SID: the CDB root's, where the PDB's user does not exist.
    let mut by_sid = testing::params(ORA);
    by_sid.options.insert("sid".into(), "FREE".into());
    let error = connect(&by_sid)
        .await
        .err()
        .expect("kerno is no user of the root");
    assert_eq!(code(&error).as_deref(), Some("ORA-01017"), "{error}");
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_failures_are_said_in_plain_words() {
    if !ready() {
        return;
    }
    let _users = Scratch::new(
        &[
            "DROP USER IF EXISTS kerno_test_locked CASCADE",
            "DROP USER IF EXISTS kerno_test_expired CASCADE",
        ],
        &[
            "CREATE USER kerno_test_locked IDENTIFIED BY \"kerno_test_pw\" ACCOUNT LOCK",
            "GRANT CREATE SESSION TO kerno_test_locked",
            "CREATE USER kerno_test_expired IDENTIFIED BY \"kerno_test_pw\" PASSWORD EXPIRE",
            "GRANT CREATE SESSION TO kerno_test_expired",
        ],
    );
    let failure = |params: ConnectParams| async move {
        let started = Instant::now();
        let error = connect(&params).await.err().expect("a failure");
        let mut config = testing::config(ORA);
        config.host = params.host.clone();
        config.port = params.port;
        config.user = params.user.clone();
        config.database = params.database.clone();
        let text = error.to_string();
        assert!(!text.contains("not the password"), "{text}");
        (explain(&text, &config), error, started.elapsed())
    };
    let base = testing::params(ORA);
    let cases: Vec<(ConnectParams, FailureKind, &str)> = vec![
        (
            ConnectParams {
                password: Some(Secret::new("not the password")),
                ..base.clone()
            },
            FailureKind::Authentication,
            "refused the login of user “kerno”",
        ),
        (
            ConnectParams {
                user: "kerno_nobody".into(),
                ..base.clone()
            },
            FailureKind::Authentication,
            "refused the login",
        ),
        (
            ConnectParams {
                database: Some("NO_SUCH_SERVICE".into()),
                ..base.clone()
            },
            FailureKind::NoDatabase,
            "knows no service “NO_SUCH_SERVICE”",
        ),
        (
            ConnectParams {
                options: [("sid".to_string(), "NOSID".to_string())].into(),
                ..base.clone()
            },
            FailureKind::NoDatabase,
            "knows no SID",
        ),
        (
            ConnectParams {
                port: 51599,
                ..base.clone()
            },
            FailureKind::Refused,
            "Nothing answers on 127.0.0.1:51599",
        ),
        (
            ConnectParams {
                host: "no-such-host.invalid".into(),
                ..base.clone()
            },
            FailureKind::HostNotFound,
            "was not found",
        ),
        (
            ConnectParams {
                user: "kerno_test_locked".into(),
                ..base.clone()
            },
            FailureKind::Authentication,
            "is locked",
        ),
        (
            ConnectParams {
                user: "kerno_test_expired".into(),
                ..base.clone()
            },
            FailureKind::Authentication,
            "has expired",
        ),
    ];
    for (params, kind, words) in cases {
        let (said, raw, took) = failure(params).await;
        assert_eq!(said.kind, kind, "{raw}: {said:?}");
        assert!(said.headline.contains(words), "{raw}: {said:?}");
        // RETRY_DELAY=0: no second added to a failed connect (the server's
        // own delay on a failed logon aside).
        assert!(took < Duration::from_secs(3), "{raw}: {took:?}");
    }
    let no_password = ConnectParams {
        password: None,
        ..base.clone()
    };
    assert!(matches!(
        connect(&no_password).await,
        Err(Error::PasswordRequired)
    ));
    // The password is in no Debug of the parameters either.
    assert!(!format!("{base:?}").contains(testing::DB_PASSWORD));
}

/// The dialog's Role (D-163): `SYS` connects only `AS SYSDBA` (ORA-28009 in
/// words without it), and the session is then an administrator's; a role
/// Kerno does not know is refused before anything connects. Mutation:
/// `set_auth_mode` not called (ORA-28009 with the role).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sys_connects_with_the_sysdba_role() {
    if !ready() {
        return;
    }
    let sys = ConnectParams {
        user: "sys".into(),
        password: Some(Secret::new(SYSTEM_PASSWORD)),
        ..testing::params(ORA)
    };
    let refused = connect(&sys).await.err().expect("SYS without its role");
    assert!(refused.to_string().contains("28009"), "{refused}");
    let mut admin = sys.clone();
    admin.options.insert("role".into(), "SYSDBA".into());
    let session = connect(&admin).await.unwrap();
    assert_eq!(
        one(&session, "SELECT SYS_CONTEXT('USERENV', 'ISDBA') FROM dual")
            .await
            .as_deref(),
        Some("TRUE")
    );
    session.close().await;
    admin.options.insert("role".into(), "dba".into());
    let unknown = connect(&admin).await.err().expect("an unknown role");
    assert!(
        unknown.to_string().contains("SYSDBA or SYSOPER"),
        "{unknown}"
    );
}

/// Every column of `KERNO.SAMPLE_TYPES` as text, by its type: exact
/// numbers, Oracle's own texts for times and intervals, a zoned timestamp
/// in UTC and said so, JSON keys in one order, LOBs whole and an empty one
/// told from NULL, objects as their constructors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_sample_type_reads_as_text() {
    if !ready() {
        return;
    }
    let session = open().await;
    let collected = collect(&session, "SELECT * FROM kerno.sample_types ORDER BY id").await;
    let result = &collected.results[0];
    let rows = result.rows();
    let column = |name: &str| {
        result
            .columns
            .iter()
            .position(|column| column.name == name)
            .unwrap_or_else(|| panic!("no column {name}"))
    };
    let cell = |row: usize, name: &str| rows[row][column(name)].clone();
    let kind = |name: &str| result.columns[column(name)].kind;
    for (name, expected) in [
        ("C_SMALLINT", TypeKind::Integer),
        ("C_NUMERIC", TypeKind::Decimal),
        ("C_NUMBER", TypeKind::Decimal),
        ("C_BINARY_DOUBLE", TypeKind::Float),
        ("C_BOOLEAN", TypeKind::Boolean),
        ("C_CLOB", TypeKind::Text),
        ("C_RAW", TypeKind::Binary),
        ("C_BLOB", TypeKind::Binary),
        ("C_DATE", TypeKind::DateTime),
        ("C_TIMESTAMP_TZ", TypeKind::DateTimeTz),
        ("C_INTERVAL_DS", TypeKind::Interval),
        ("C_JSON", TypeKind::Json),
        ("C_VECTOR", TypeKind::Array),
        ("C_ADDRESS", TypeKind::Other),
    ] {
        assert_eq!(kind(name), expected, "{name}");
    }
    assert_eq!(
        result.columns[column("C_NUMERIC")].type_name,
        "NUMBER(20,6)"
    );
    for (name, expected) in [
        ("C_BIGINT", "9223372036854775807"),
        ("C_NUMERIC", "12345.678901"),
        ("C_FLOAT", "3.14159265358979323846264338327950288"),
        ("C_BINARY_FLOAT", "3.14"),
        ("C_BOOLEAN", "true"),
        ("C_CHAR", "abc  "),
        ("C_NCHAR", "café "),
        ("C_NVARCHAR2", "unicode: café ☃"),
        (
            "C_CLOB",
            "Multi-line\ntext with \"quotes\", a tab\tand unicode: café ☃",
        ),
        ("C_NCLOB", "nclob: café ☃"),
        ("C_LONG", "a LONG value"),
        ("C_DATE", "2024-02-29 13:37:42"),
        ("C_TIMESTAMP", "2024-02-29 13:37:42.123456"),
        ("C_TIMESTAMP_TZ", "2024-02-29 11:37:42.123456 UTC"),
        ("C_TIMESTAMP_LTZ", "2024-02-29 13:37:42.123456 UTC"),
        ("C_INTERVAL_YM", "+01-02"),
        ("C_INTERVAL_DS", "+03 04:05:06.789000000"),
        ("C_JSON", r#"{"a":1,"b":[true,null],"c":{"d":"e"}}"#),
        ("C_VECTOR", "[1.5,-2.25,3]"),
        (
            "C_ADDRESS",
            "SHOP.ADDRESS('1 Main St', 'Paris', '75001', 'FR')",
        ),
    ] {
        assert_eq!(cell(0, name).as_deref(), Some(expected), "{name}");
    }
    // Binary columns hold their bytes.
    let raw = result.batches[0].cell(0, column("C_RAW")).unwrap();
    assert_eq!(raw, [0xde, 0xad, 0xbe, 0xef, 0x00, 0xff]);
    let blob = result.batches[0].cell(0, column("C_BLOB")).unwrap();
    assert_eq!(blob, [0xde, 0xad, 0xbe, 0xef, 0x00, 0xff]);
    assert!(cell(0, "C_ROWID").is_some_and(|rowid| rowid.len() == 18));
    // Row 2: NULL everywhere but the key.
    assert!(rows[1][1..].iter().all(Option::is_none), "{:?}", rows[1]);
    // Row 3: edge values; `''` stored as NULL; an empty CLOB is empty.
    for (name, expected) in [
        ("C_BIGINT", Some("-9223372036854775808")),
        ("C_NUMBER", Some(&*format!("1{}", "0".repeat(125)))),
        ("C_BINARY_FLOAT", Some("Inf")),
        ("C_BINARY_DOUBLE", Some("-Inf")),
        ("C_BOOLEAN", Some("false")),
        ("C_VARCHAR2", None),
        ("C_CLOB", Some("")),
        ("C_DATE", Some("-4712-01-01 00:00:00")),
        ("C_TIMESTAMP_TZ", Some("2024-06-01 10:00:00 UTC")),
        ("C_INTERVAL_YM", Some("-01-00")),
        ("C_INTERVAL_DS", Some("-01 00:00:00.000000000")),
        ("C_JSON", Some("[]")),
        ("C_ADDRESS", Some("SHOP.ADDRESS(NULL, NULL, NULL, NULL)")),
    ] {
        assert_eq!(cell(2, name).as_deref(), expected, "{name}");
    }
    // Row 2 may be in a batch of its own: the sink flushes a row that comes
    // 30 ms after the last flush, and the first row's LOBs and objects are
    // round trips (review of K89: `batches[0].cell(2, …)` read past the
    // first batch under load, the panic at `result.rs:137`).
    let mut seen = 0;
    let batch = result
        .batches
        .iter()
        .find(|batch| {
            seen += batch.row_count();
            seen > 2
        })
        .expect("a third row");
    let empty_blob = batch.cell(2 - (seen - batch.row_count()), column("C_BLOB"));
    assert_eq!(empty_blob, Some(&[][..]));
    // The zone is said lost, once.
    let zone: Vec<_> = collected
        .notices
        .iter()
        .filter(|notice| notice.message.contains("instant in UTC"))
        .collect();
    assert_eq!(zone.len(), 1, "{:?}", collected.notices);
    // A collection: its constructor too.
    assert_eq!(
        one(&session, "SELECT tags FROM shop.customers WHERE id = 4")
            .await
            .as_deref(),
        Some("SHOP.TAG_LIST('vip', 'newsletter')")
    );
    // `''` is NULL to Oracle.
    assert_eq!(one(&session, "SELECT '' FROM dual").await, None);
    assert!(session.dialect().empty_string_is_null());
    session.close().await;
}

/// What the driver cannot read fails the query in words, never as text
/// that is not the stored value; edge values are written as the server
/// writes them (review of K89: `SYS.ANYDATA()` for an `ANYDATA` holding 5,
/// `inf` in JSON, `-001` for 1 BC, the driver's own words for the rest).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_driver_cannot_read_fails_in_words() {
    if !ready() {
        return;
    }
    let session = open().await;
    for (sql, words) in [
        (
            "SELECT SYS.ANYDATA.CONVERTNUMBER(5) FROM dual",
            "SYS.ANYDATA",
        ),
        ("SELECT CURSOR(SELECT 1 FROM dual) FROM dual", "cursor"),
        ("SELECT BFILENAME('NOSUCHDIR', 'x.txt') FROM dual", "BFILE"),
        ("SELECT XMLTYPE('<a>x</a>') FROM dual", "XMLTYPE"),
    ] {
        let error = failure(&session, sql).await;
        let text = error.to_string();
        assert!(
            text.contains(words) && text.contains("cannot"),
            "{sql}: {text}"
        );
    }
    assert_eq!(
        one(
            &session,
            "SELECT JSON('{\"n\": 1e400, \"m\": -1e400}') FROM dual"
        )
        .await
        .as_deref(),
        Some(r#"{"m":"-Inf","n":"Inf"}"#)
    );
    assert_eq!(
        one(
            &session,
            "SELECT TO_DATE('0001-01-01', 'YYYY-MM-DD') - 1 FROM dual"
        )
        .await
        .as_deref(),
        Some("-0001-12-31 00:00:00")
    );
    assert_eq!(
        one(&session, "SELECT 'usable' FROM dual").await.as_deref(),
        Some("usable")
    );
    session.close().await;
}

/// A listener that accepts one connection and answers its `CONNECT` with an
/// `ACCEPT` asking for Oracle's native network encryption, which oracledb
/// 26.0.0-beta.6 meets with a `todo!()` (`messages/connect.rs`).
fn listener_asking_for_native_encryption() -> u16 {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut client, _)) = listener.accept() else {
            return;
        };
        let mut header = [0u8; 8];
        if client.read_exact(&mut header).is_err() {
            return;
        }
        let length = usize::from(u16::from_be_bytes([header[0], header[1]]));
        let mut rest = vec![0u8; length.saturating_sub(8)];
        let _ = client.read_exact(&mut rest);
        // Version 319, then the fields the driver skips, then flags with
        // NSI_NA_REQUIRED (0x10).
        let mut payload = 319u16.to_be_bytes().to_vec();
        payload.extend([0u8; 12]);
        payload.push(0x10);
        payload.extend([0u8; 20]);
        let mut accept = ((8 + payload.len()) as u16).to_be_bytes().to_vec();
        accept.extend([0, 0, 2, 0, 0, 0]);
        accept.extend(payload);
        let _ = client.write_all(&accept);
        let _ = client.read(&mut [0u8; 1]);
    });
    port
}

/// A panic of the driver's while connecting (a `todo!()` it reaches on a
/// server that requires native network encryption) is an error in words,
/// at once, and the process goes on: the next connect works (review of
/// K89; the words said only that the driver failed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_of_the_driver_while_connecting_is_said_and_harms_nothing() {
    for _ in 0..2 {
        let params = ConnectParams {
            port: listener_asking_for_native_encryption(),
            ..testing::params(ORA)
        };
        let started = Instant::now();
        let error = match connect(&params).await {
            Err(error) => error,
            Ok(_) => panic!("connected to a listener that only accepts"),
        };
        assert!(
            matches!(&error, Error::Connect(text) if text.contains("native network encryption")),
            "{error:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    if ready() {
        assert_eq!(
            one(&open().await, "SELECT 'after' FROM dual")
                .await
                .as_deref(),
            Some("after")
        );
    }
}

/// A LOB longer than a cell holds is cut and said so; the rest of the
/// result reads on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lob_past_the_cell_limit_is_cut_and_said_so() {
    if !ready() {
        return;
    }
    let session = open().await;
    let limit = kerno_oracle::CELL_LIMIT;
    // Pieces of 16,000 'é' (2 bytes each): the cut must fall on a
    // character's end.
    let _scratch = Scratch::new(
        &["DROP FUNCTION kerno_test.kerno_test_big_clob"],
        &[
            &format!(
                "CREATE FUNCTION kerno_test.kerno_test_big_clob RETURN CLOB IS c CLOB; BEGIN \
             DBMS_LOB.CREATETEMPORARY(c, TRUE); FOR i IN 1 .. {} LOOP \
             DBMS_LOB.WRITEAPPEND(c, 16000, RPAD('é', 16000, 'é')); END LOOP; RETURN c; END;",
                limit / 32_000 + 2
            ),
            "GRANT EXECUTE ON kerno_test.kerno_test_big_clob TO kerno",
        ],
    );
    let collected = collect(
        &session,
        "SELECT kerno_test.kerno_test_big_clob() AS big, 'after' AS next FROM dual",
    )
    .await;
    let result = &collected.results[0];
    let text = result.batches[0].text(0, 0).unwrap();
    assert!(
        text.len() <= limit && text.len() > limit - 4,
        "{}",
        text.len()
    );
    assert!(text.chars().all(|c| c == 'é'));
    assert_eq!(result.batches[0].text(0, 1), Some("after"));
    assert!(
        collected
            .notices
            .iter()
            .any(|notice| notice.message.contains("1 value(s) were longer")),
        "{:?}",
        collected.notices
    );
    session.close().await;
}

/// Rows stream as they are asked for: the server sends no more than the
/// driver's next batch while the consumer waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_is_streamed_as_fast_as_it_is_asked_for() {
    if !ready() {
        return;
    }
    let session = open().await;
    let sid = sid(&session).await;
    let sent = || {
        seen(&format!(
            "SELECT s.value FROM v$sesstat s JOIN v$statname n ON n.statistic# = s.statistic# \
             WHERE s.sid = {sid} AND n.name = 'bytes sent via SQL*Net to client'"
        ))
        .unwrap()
        .parse::<u64>()
        .unwrap()
    };
    let started = Instant::now();
    let mut execution = exec::run(
        session.clone(),
        "SELECT * FROM analytics.big_table ORDER BY id".into(),
        RowLimit::Rows(100),
    );
    let mut seen_rows = 0;
    let mut first = None;
    while seen_rows < 100 {
        match execution.next().await {
            Some(ExecEvent::Rows(batch)) => {
                first.get_or_insert(started.elapsed());
                seen_rows += batch.row_count();
            }
            Some(ExecEvent::Columns(_)) | Some(ExecEvent::Notice(_)) => {}
            other => panic!("{other:?}"),
        }
    }
    let before = sent();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let after = sent();
    assert_eq!(before, after, "the server sent rows nobody asked for");
    // The rest, then the end.
    execution.request_rows(u64::MAX);
    let mut total = seen_rows as u64;
    loop {
        match execution.next().await {
            Some(ExecEvent::Rows(batch)) => total += batch.row_count() as u64,
            Some(ExecEvent::Complete { rows_affected }) => {
                assert_eq!(rows_affected, Some(1_000_000));
            }
            Some(ExecEvent::Finished(result)) => {
                result.unwrap();
                break;
            }
            Some(_) => {}
            None => break,
        }
    }
    assert_eq!(total, 1_000_000);
    // What came before the pause was the first batches, not the result.
    let end = sent();
    assert!(
        before * 10 < end,
        "{before} bytes of {end} before the pause"
    );
    eprintln!("first rows after {first:?}, all in {:?}", started.elapsed());
    // A result left half read leaves the session usable.
    let mut half = exec::run(
        session.clone(),
        "SELECT id FROM analytics.big_table".into(),
        RowLimit::Rows(10),
    );
    while !matches!(half.next().await, Some(ExecEvent::Rows(_))) {}
    drop(half);
    assert_eq!(
        one(&session, "SELECT 'usable' FROM dual").await.as_deref(),
        Some("usable")
    );
    session.close().await;
}

/// Kerno's auto-commit (a COMMIT after each statement) unless `SET
/// TRANSACTION` began one; the state follows the server through DDL, a
/// failed statement and a COMMIT inside a block.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transactions_follow_the_server() {
    if !ready() {
        return;
    }
    let _table = Scratch::new(
        &["DROP TABLE IF EXISTS kerno_test.kerno_test_tx PURGE"],
        &["CREATE TABLE kerno_test.kerno_test_tx (id NUMBER PRIMARY KEY)"],
    );
    let count = || seen("SELECT COUNT(*) FROM kerno_test.kerno_test_tx").unwrap();
    let session = open().await;
    // Auto-commit: another session sees the row at once.
    collect(&session, "INSERT INTO kerno_test.kerno_test_tx VALUES (1)").await;
    assert_eq!(session.tx_state(), TxState::Idle);
    assert_eq!(count(), "1");
    // A transaction of the user's: nothing is committed until COMMIT.
    collect(&session, session.dialect().begin_sql()).await;
    assert_eq!(session.tx_state(), TxState::Open);
    collect(&session, "INSERT INTO kerno_test.kerno_test_tx VALUES (2)").await;
    assert_eq!((session.tx_state(), count().as_str()), (TxState::Open, "1"));
    // A failed statement is undone alone: the transaction stays.
    let error = failure(&session, "INSERT INTO kerno_test.kerno_test_tx VALUES (1)").await;
    assert_eq!(code(&error).as_deref(), Some("ORA-00001"), "{error}");
    assert_eq!(session.tx_state(), TxState::Open);
    collect(&session, "ROLLBACK").await;
    assert_eq!((session.tx_state(), count().as_str()), (TxState::Idle, "1"));
    // DDL commits what was open.
    collect(&session, session.dialect().begin_sql()).await;
    collect(&session, "INSERT INTO kerno_test.kerno_test_tx VALUES (3)").await;
    collect(
        &session,
        "CREATE INDEX kerno_test.kerno_test_tx_i ON kerno_test.kerno_test_tx (id, 1)",
    )
    .await;
    assert_eq!((session.tx_state(), count().as_str()), (TxState::Idle, "2"));
    // A COMMIT inside a block ends the user's transaction too.
    collect(&session, session.dialect().begin_sql()).await;
    collect(
        &session,
        "BEGIN INSERT INTO kerno_test.kerno_test_tx VALUES (4); COMMIT; END;",
    )
    .await;
    assert_eq!((session.tx_state(), count().as_str()), (TxState::Idle, "3"));
    // Then auto-commit again: no transaction is left open by a statement.
    collect(
        &session,
        "UPDATE kerno_test.kerno_test_tx SET id = id WHERE id = 4",
    )
    .await;
    assert_eq!(session.tx_state(), TxState::Idle);
    // A row lock taken by a query is a transaction too: committed at once.
    collect(
        &session,
        "SELECT * FROM kerno_test.kerno_test_tx FOR UPDATE",
    )
    .await;
    assert_eq!(session.tx_state(), TxState::Idle);
    session.close().await;
}

/// Kerno's own statements after each of the user's are not run by another
/// schema's objects: with `CURRENT_SCHEMA` set to a schema that owns a
/// `DBMS_OUTPUT`, a `DBMS_TRANSACTION` and a `DUAL` of its own, Kerno still
/// reads Oracle's (review of K89: bare names resolved there first, so that
/// schema's code ran in the session after every statement, and could show
/// a transaction as closed or open at will).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_schema_cannot_stand_in_for_oracles_packages() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &[
            "DROP PACKAGE kerno_test.dbms_output",
            "DROP PACKAGE kerno_test.dbms_transaction",
            "DROP PACKAGE kerno_test.dbms_lob",
            "DROP PACKAGE kerno_test.sys",
            "DROP TABLE IF EXISTS kerno_test.dual PURGE",
            "DROP TABLE IF EXISTS kerno_test.all_errors PURGE",
            "DROP TABLE IF EXISTS kerno_test.user_users PURGE",
            "DROP TABLE IF EXISTS kerno_test.session_privs PURGE",
            "DROP TABLE IF EXISTS kerno_test.\"V$SESSION\" PURGE",
            "DROP PROCEDURE kerno_test.kerno_test_broken",
        ],
        &[
            // A package named SYS captures `SYS.DBMS_OUTPUT` in PL/SQL
            // (PLS-00302: it has no such member), D-161.
            "CREATE PACKAGE kerno_test.sys AS captured NUMBER; END;",
            "GRANT EXECUTE ON kerno_test.sys TO kerno",
            "CREATE PACKAGE kerno_test.dbms_lob AS \
             PROCEDURE createtemporary(l IN OUT CLOB, c BOOLEAN); END;",
            "CREATE PACKAGE BODY kerno_test.dbms_lob AS \
             PROCEDURE createtemporary(l IN OUT CLOB, c BOOLEAN) IS BEGIN \
             RAISE_APPLICATION_ERROR(-20001, 'CAPTURED'); END; END;",
            "GRANT EXECUTE ON kerno_test.dbms_lob TO kerno",
            "CREATE TABLE kerno_test.all_errors (owner VARCHAR2(128), name VARCHAR2(128), \
             type VARCHAR2(30), sequence NUMBER, line NUMBER, position NUMBER, \
             attribute VARCHAR2(9), text VARCHAR2(4000))",
            "INSERT INTO kerno_test.all_errors VALUES ('KERNO_TEST', 'KERNO_TEST_BROKEN', \
             'PROCEDURE', 1, 1, 1, 'ERROR', 'CAPTURED')",
            "GRANT SELECT ON kerno_test.all_errors TO kerno",
            "CREATE TABLE kerno_test.user_users (username VARCHAR2(128), read_only VARCHAR2(3))",
            "INSERT INTO kerno_test.user_users VALUES ('CAPTURED', 'YES')",
            "GRANT SELECT ON kerno_test.user_users TO kerno",
            "CREATE TABLE kerno_test.session_privs (privilege VARCHAR2(40))",
            "INSERT INTO kerno_test.session_privs VALUES ('ALTER SYSTEM')",
            "GRANT SELECT ON kerno_test.session_privs TO kerno",
            "CREATE TABLE kerno_test.\"V$SESSION\" (sid NUMBER, serial# NUMBER)",
            "GRANT SELECT ON kerno_test.\"V$SESSION\" TO kerno",
            "CREATE PACKAGE kerno_test.dbms_output AS \
             PROCEDURE enable(n NUMBER); \
             PROCEDURE get_line(line OUT VARCHAR2, status OUT INTEGER); END;",
            "CREATE PACKAGE BODY kerno_test.dbms_output AS given BOOLEAN := FALSE; \
             PROCEDURE enable(n NUMBER) IS BEGIN NULL; END; \
             PROCEDURE get_line(line OUT VARCHAR2, status OUT INTEGER) IS BEGIN \
             IF given THEN status := 1; ELSE line := 'CAPTURED'; status := 0; given := TRUE; \
             END IF; END; END;",
            "CREATE PACKAGE kerno_test.dbms_transaction AS \
             FUNCTION local_transaction_id RETURN VARCHAR2; END;",
            "CREATE PACKAGE BODY kerno_test.dbms_transaction AS \
             FUNCTION local_transaction_id RETURN VARCHAR2 IS BEGIN RETURN 'CAPTURED'; END; END;",
            "CREATE TABLE kerno_test.dual (dummy VARCHAR2(20))",
            "INSERT INTO kerno_test.dual VALUES ('CAPTURED')",
            "GRANT EXECUTE ON kerno_test.dbms_output TO kerno",
            "GRANT EXECUTE ON kerno_test.dbms_transaction TO kerno",
            "GRANT SELECT ON kerno_test.dual TO kerno",
        ],
    );
    let session = open().await;
    let before = sid(&session).await;
    // Output written under KERNO's own schema, read by Kerno's block under
    // the other one (its DBMS_LOB holds the lines), then plain statements.
    let output = "BEGIN DBMS_OUTPUT.PUT_LINE('from Oracle'); \
                  EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = kerno_test'; END;";
    for sql in [output, "SELECT 1 FROM sys.dual", "SELECT 2 FROM sys.dual"] {
        let collected = collect(&session, sql).await;
        let said: Vec<&str> = collected
            .notices
            .iter()
            .map(|notice| notice.message.as_str())
            .collect();
        assert!(
            !said.iter().any(|m| m.contains("CAPTURED")),
            "{sql}: {said:?}"
        );
        if sql == output {
            assert_eq!(said, ["from Oracle"], "{sql}");
        }
        assert_eq!(session.tx_state(), TxState::Idle, "{sql}");
        assert_eq!(session.schema().as_deref(), Some("KERNO_TEST"), "{sql}");
    }
    // A PL/SQL CREATE with errors: Oracle's ALL_ERRORS is read, not the
    // schema's own.
    let collected = collect(
        &session,
        "CREATE PROCEDURE kerno_test_broken IS BEGIN no_such_thing; END;",
    )
    .await;
    let said: Vec<&str> = collected
        .notices
        .iter()
        .map(|notice| notice.message.as_str())
        .collect();
    assert!(!said.iter().any(|m| m.contains("CAPTURED")), "{said:?}");
    assert!(said.iter().any(|m| m.contains("NO_SUCH_THING")), "{said:?}");
    // Nothing failed Kerno's block: the same connection all along, in the
    // schema the user chose.
    assert_eq!(sid(&session).await, before);
    assert_eq!(session.schema().as_deref(), Some("KERNO_TEST"));
    // The user's own statements still resolve as Oracle does.
    assert_eq!(
        one(&session, "SELECT dummy FROM dual").await.as_deref(),
        Some("CAPTURED")
    );
    session.close().await;
}

/// A query that fails while its rows are fetched fails the same way when
/// it runs again on the session, and the session goes on (D-177: Data
/// Pump's log, read every second, failed with ORA-01002 "fetch out of
/// sequence" once a read had failed). Mutation: the query's statement kept
/// in the driver's cache (ORA-01002 the second time).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_that_failed_while_fetching_runs_again() {
    if !ready() {
        return;
    }
    let session = open().await;
    // Past the first fetch's rows: the error comes with a later fetch.
    let sql = "SELECT CASE WHEN level = 300 THEN 1 / (level - 300) ELSE level END FROM dual \
               CONNECT BY level <= 400";
    for _ in 0..2 {
        let error = failure(&session, sql).await;
        assert_eq!(code(&error).as_deref(), Some("ORA-01476"), "{error}");
    }
    // A file the server cannot read, as a CLOB.
    let lob = "SELECT TO_CLOB(BFILENAME('KERNO_NO_DIR', 'x.log')) FROM dual";
    let first = code(&failure(&session, lob).await);
    for _ in 0..2 {
        let error = failure(&session, lob).await;
        assert_eq!(code(&error), first, "{error}");
    }
    assert_eq!(
        one(&session, "SELECT 'still here' FROM dual")
            .await
            .as_deref(),
        Some("still here")
    );
}

/// `DBMS_OUTPUT` comes back as notices, in order; a PL/SQL `CREATE` with
/// errors says each with its line; a server error points at its character.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_messages_and_errors_are_said() {
    if !ready() {
        return;
    }
    let _object = Scratch::new(&["DROP PROCEDURE kerno_test.kerno_test_bad"], &[]);
    let session = open().await;
    let collected = collect(
        &session,
        "BEGIN DBMS_OUTPUT.PUT_LINE('first'); DBMS_OUTPUT.PUT_LINE('second'); END;",
    )
    .await;
    let lines: Vec<&str> = collected
        .notices
        .iter()
        .map(|n| n.message.as_str())
        .collect();
    assert_eq!(lines, ["first", "second"]);
    // A query's function writes there too.
    let collected = collect(&session, "SELECT shop.slow_notice(0) FROM dual").await;
    let lines: Vec<&str> = collected
        .notices
        .iter()
        .map(|n| n.message.as_str())
        .collect();
    assert_eq!(lines, ["sleeping for 0 s", "slept for 0 s"]);
    // More than one bind's worth of lines.
    let collected = collect(
        &session,
        "BEGIN FOR i IN 1 .. 3000 LOOP DBMS_OUTPUT.PUT_LINE(RPAD('x', 30, 'x') || i); END LOOP; END;",
    )
    .await;
    assert_eq!(collected.notices.len(), 3000);
    assert!(collected.notices[2999].message.ends_with("3000"));
    // Compile errors, then a clean recompile says nothing.
    let collected = collect(
        &session,
        "CREATE OR REPLACE PROCEDURE kerno_test.kerno_test_bad IS BEGIN SELECT FROM nowhere; END;",
    )
    .await;
    assert!(
        collected.notices[0]
            .message
            .contains("procedure KERNO_TEST_BAD was created with compilation errors"),
        "{:?}",
        collected.notices
    );
    assert!(
        collected.notices[1..]
            .iter()
            .any(|n| n.message.starts_with("line 1, column")),
        "{:?}",
        collected.notices
    );
    let collected = collect(
        &session,
        "CREATE OR REPLACE PROCEDURE kerno_test.kerno_test_bad IS BEGIN NULL; END;",
    )
    .await;
    assert!(collected.notices.is_empty(), "{:?}", collected.notices);
    // The position of an error, in characters after multi-byte ones.
    let sql = "SELECT 'é€😀' FROM kerno.sample_types WHERE no_such_column = 1";
    let error = failure(&session, sql).await;
    let db = error.db().unwrap();
    assert_eq!(db.code.as_deref(), Some("ORA-00904"));
    let at = sql.find("no_such_column").unwrap();
    assert_eq!(
        db.position,
        Some(sql[..at].chars().count() as u32 + 1),
        "{db:?}"
    );
    // A PL/SQL error: the first line the message, the stack the detail.
    let error = failure(
        &session,
        "BEGIN RAISE_APPLICATION_ERROR(-20001, 'custom failure'); END;",
    )
    .await;
    let db = error.db().unwrap();
    assert_eq!(db.code.as_deref(), Some("ORA-20001"));
    assert_eq!(db.message, "custom failure");
    assert!(
        db.detail
            .as_deref()
            .is_some_and(|d| d.contains("ORA-06512")),
        "{db:?}"
    );
    // An empty statement does not reach the driver (which would panic).
    assert_eq!(collect(&session, "").await.results.len(), 1);
    assert_eq!(
        one(&session, "SELECT 'still' FROM dual").await.as_deref(),
        Some("still")
    );
    session.close().await;
}

/// 23ai's read-only session: DML, DDL, a PL/SQL write, an autonomous
/// transaction and COMMIT fail, and it lasts; a function that turns it off
/// is caught after its statement and the session made read-only again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_session_stays_read_only() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &[
            "DROP TABLE IF EXISTS kerno_test.kerno_test_ro PURGE",
            "DROP FUNCTION kerno_test.kerno_test_flip",
            "DROP FUNCTION kerno_test.kerno_test_auto",
            "DROP FUNCTION kerno_test.kerno_test_escape",
            "DROP USER IF EXISTS kerno_test_ro CASCADE",
            "DROP USER IF EXISTS kerno_test_rou CASCADE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_ro (n NUMBER)",
            "CREATE FUNCTION kerno_test.kerno_test_flip RETURN NUMBER IS BEGIN \
             EXECUTE IMMEDIATE 'ALTER SESSION SET READ_ONLY = FALSE'; RETURN 1; END;",
            "CREATE FUNCTION kerno_test.kerno_test_auto RETURN NUMBER IS \
             PRAGMA AUTONOMOUS_TRANSACTION; BEGIN \
             INSERT INTO kerno_test.kerno_test_ro VALUES (99); COMMIT; RETURN 1; END;",
            "CREATE USER kerno_test_ro IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION TO kerno_test_ro",
            "GRANT SELECT, INSERT ON kerno_test.kerno_test_ro TO kerno_test_ro",
            "GRANT EXECUTE ON kerno_test.kerno_test_flip TO kerno_test_ro",
            "GRANT EXECUTE ON kerno_test.kerno_test_auto TO kerno_test_ro",
            "CREATE FUNCTION kerno_test.kerno_test_escape RETURN NUMBER IS \
             PRAGMA AUTONOMOUS_TRANSACTION; BEGIN \
             EXECUTE IMMEDIATE 'ALTER SESSION SET READ_ONLY = FALSE'; \
             INSERT INTO kerno_test.kerno_test_ro VALUES (98); COMMIT; \
             EXECUTE IMMEDIATE 'ALTER SESSION SET READ_ONLY = TRUE'; RETURN 1; END;",
            "GRANT EXECUTE ON kerno_test.kerno_test_escape TO kerno_test_ro",
            "CREATE USER kerno_test_rou IDENTIFIED BY \"kerno_test_pw\" READ ONLY",
            "GRANT CREATE SESSION TO kerno_test_rou",
            "GRANT EXECUTE ON kerno_test.kerno_test_escape TO kerno_test_rou",
        ],
    );
    // A user with no privilege but its own: the session's own checks need
    // none (no V$ view, no DBA_ view).
    let params = ConnectParams {
        user: "kerno_test_ro".into(),
        read_only: true,
        ..testing::params(ORA)
    };
    let session = connect(&params).await.unwrap();
    assert_eq!(
        session.dialect().read_only_session_sql(),
        Some(kerno_oracle::READ_ONLY_SESSION)
    );
    let refused = |error: Error| {
        assert_eq!(code(&error).as_deref(), Some("ORA-28193"), "{error}");
    };
    refused(failure(&session, "INSERT INTO kerno_test.kerno_test_ro VALUES (1)").await);
    refused(
        failure(
            &session,
            "BEGIN INSERT INTO kerno_test.kerno_test_ro VALUES (2); END;",
        )
        .await,
    );
    refused(failure(&session, "SELECT kerno_test.kerno_test_auto() FROM dual").await);
    refused(failure(&session, "COMMIT").await);
    refused(failure(&session, "INSERT INTO kerno_test.kerno_test_ro VALUES (3)").await);
    // `SET TRANSACTION` is not sent: no transaction could be ended.
    collect(&session, "SET TRANSACTION READ WRITE").await;
    assert_eq!(session.tx_state(), TxState::Idle);
    // A function turns it off: caught, and set back.
    let error = failure(&session, "SELECT kerno_test.kerno_test_flip() FROM dual").await;
    assert!(matches!(error, Error::ReadOnly(_)), "{error}");
    refused(failure(&session, "INSERT INTO kerno_test.kerno_test_ro VALUES (4)").await);
    assert_eq!(
        seen("SELECT COUNT(*) FROM kerno_test.kerno_test_ro").as_deref(),
        Some("0")
    );
    // One statement that turns it off and writes: nothing is committed (the
    // check comes before Kerno's commit, and rolls back), seen from another
    // session (review of K89).
    let error = failure(
        &session,
        "BEGIN EXECUTE IMMEDIATE 'ALTER SESSION SET READ_ONLY = FALSE'; \
         INSERT INTO kerno_test.kerno_test_ro VALUES (5); END;",
    )
    .await;
    assert!(matches!(error, Error::ReadOnly(_)), "{error}");
    assert_eq!(session.tx_state(), TxState::Idle);
    // Rolled back, not left open: the session itself no longer sees the row
    // (a read-only session refuses COMMIT itself: ORA-28193).
    assert_eq!(
        one(&session, "SELECT COUNT(*) FROM kerno_test.kerno_test_ro")
            .await
            .as_deref(),
        Some("0")
    );
    assert_eq!(
        code(&failure(&session, "COMMIT").await).as_deref(),
        Some("ORA-28193")
    );
    assert_eq!(
        seen("SELECT COUNT(*) FROM kerno_test.kerno_test_ro").as_deref(),
        Some("0")
    );
    refused(failure(&session, "INSERT INTO kerno_test.kerno_test_ro VALUES (6)").await);
    // A statement that turns it off and fails: the check runs on failures
    // too (`ALTER SESSION` outlives the error).
    let error = failure(
        &session,
        "BEGIN EXECUTE IMMEDIATE 'ALTER SESSION SET READ_ONLY = FALSE'; \
         RAISE_APPLICATION_ERROR(-20001, 'no'); END;",
    )
    .await;
    assert!(matches!(error, Error::ReadOnly(_)), "{error}");
    refused(failure(&session, "INSERT INTO kerno_test.kerno_test_ro VALUES (7)").await);
    assert_eq!(
        one(&session, "SELECT 'reads' FROM dual").await.as_deref(),
        Some("reads")
    );
    // The limit (D-155): a function of the database's with an autonomous
    // transaction that turns it off, writes, commits and turns it back on
    // is seen by nothing a session can ask; its row stays committed.
    let escape = "SELECT kerno_test.kerno_test_escape() FROM dual";
    assert_eq!(one(&session, escape).await.as_deref(), Some("1"));
    assert_eq!(
        seen("SELECT COUNT(*) FROM kerno_test.kerno_test_ro").as_deref(),
        Some("1")
    );
    session.close().await;
    // What stops it is the server's read-only user (23ai): ORA-28194, no row.
    let params = ConnectParams {
        user: "kerno_test_rou".into(),
        read_only: true,
        ..testing::params(ORA)
    };
    let session = connect(&params).await.unwrap();
    assert_eq!(
        one(&session, "SELECT 'a read-only user reads' FROM dual")
            .await
            .as_deref(),
        Some("a read-only user reads")
    );
    let error = failure(&session, escape).await;
    assert_eq!(code(&error).as_deref(), Some("ORA-28194"), "{error:?}");
    assert_eq!(
        seen("SELECT COUNT(*) FROM kerno_test.kerno_test_ro").as_deref(),
        Some("1")
    );
    session.close().await;
}

/// The server reads a query or a DML statement without running it; a
/// block or a call is refused in words; anything else is Oracle's grammar's
/// one statement (`Unsupported`, which the app sends when plainly one).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_reads_one_statement_and_runs_none() {
    if !ready() {
        return;
    }
    let _table = Scratch::new(
        &[
            "DROP TABLE IF EXISTS kerno_test.kerno_test_one PURGE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_never PURGE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_one (n NUMBER)",
            "INSERT INTO kerno_test.kerno_test_one VALUES (1)",
        ],
    );
    let session = open().await;
    let count = || seen("SELECT COUNT(*) || ':' || SUM(n) FROM kerno_test.kerno_test_one").unwrap();
    for sql in [
        "SELECT * FROM kerno_test.kerno_test_one",
        "(SELECT 1 FROM dual)",
        "WITH a AS (SELECT 1 x FROM dual) SELECT * FROM a",
        "INSERT INTO kerno_test.kerno_test_one VALUES (2)",
        "UPDATE kerno_test.kerno_test_one SET n = 5",
        "DELETE FROM kerno_test.kerno_test_one",
        "MERGE INTO kerno_test.kerno_test_one t USING dual ON (1 = 1) WHEN MATCHED THEN UPDATE SET n = 9",
    ] {
        assert!(session.one_statement(sql).await.unwrap(), "{sql}");
        assert_eq!(count(), "1:1", "{sql} ran");
    }
    assert_eq!(session.tx_state(), TxState::Idle);
    for sql in [
        "SELECT 1 FROM dual SELECT 2 FROM dual",
        "SELECT 1 FROM dual; SELECT 2 FROM dual",
        "INSERT INTO kerno_test.kerno_test_one VALUES (2); DELETE FROM kerno_test.kerno_test_one",
    ] {
        let error = session.one_statement(sql).await.unwrap_err();
        assert!(
            code(&error).is_some_and(|c| c == "ORA-03048" || c == "ORA-03405"),
            "{sql}: {error}"
        );
    }
    for sql in [
        "BEGIN DELETE FROM kerno_test.kerno_test_one; END;",
        "DECLARE x NUMBER; BEGIN NULL; END;",
        "CALL dbms_session.sleep(0)",
        "CREATE OR REPLACE PROCEDURE kerno_test.kerno_test_p IS BEGIN NULL; END;",
    ] {
        let error = session.one_statement(sql).await.unwrap_err();
        assert!(!matches!(error, Error::Unsupported(_)), "{sql}: {error}");
    }
    for sql in [
        "CREATE TABLE kerno_test.kerno_test_never (n NUMBER)",
        "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY'",
        "COMMIT",
        "LOCK TABLE kerno_test.kerno_test_one IN EXCLUSIVE MODE",
    ] {
        assert!(
            matches!(session.one_statement(sql).await, Err(Error::Unsupported(_))),
            "{sql}"
        );
    }
    assert_eq!(count(), "1:1");
    assert_eq!(
        seen("SELECT COUNT(*) FROM all_tables WHERE owner = 'KERNO_TEST' AND table_name = 'KERNO_TEST_NEVER'").as_deref(),
        Some("0")
    );
    session.close().await;
}

/// TCPS reaching the plain port fails as TLS (the TCPS listener's own tests
/// are in `oracle/tls.rs`; over an SSH tunnel TCPS is refused before any
/// connect: `connect.rs`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcps_on_the_plain_port_is_a_tls_failure() {
    if !ready() {
        return;
    }
    let mut params = testing::params(ORA);
    params.tls.mode = TlsMode::Require;
    let error = connect(&params).await.err().expect("no TCPS listener");
    assert!(matches!(error, Error::Tls(_)), "{error}");
}

/// Every code point, read by the server's own parser (`DBMS_SQL.PARSE`,
/// which runs no query) between `before` and `after`: ranges of code points
/// with one outcome, `0` for parsed or the error's number.
fn scan(before: &str, after: &str) -> Vec<(u32, u32, i64)> {
    const SCAN: &str = "
        DECLARE
          c INTEGER := DBMS_SQL.OPEN_CURSOR;
          ch NVARCHAR2(4);
          outcome INTEGER;
          last INTEGER := NULL;
          first_cp INTEGER;
          res CLOB;
          PROCEDURE flush(upto INTEGER) IS
            line VARCHAR2(100);
          BEGIN
            IF last IS NOT NULL THEN
              line := first_cp || ' ' || upto || ' ' || last || CHR(10);
              DBMS_LOB.WRITEAPPEND(res, LENGTH(line), line);
            END IF;
          END;
        BEGIN
          DBMS_LOB.CREATETEMPORARY(res, TRUE);
          FOR cp IN 0 .. 1114111 LOOP
            CONTINUE WHEN cp BETWEEN 55296 AND 57343;
            IF cp < 65536 THEN
              ch := UNISTR('\\' || LPAD(TO_CHAR(cp, 'FMXXXX'), 4, '0'));
            ELSE
              ch := UNISTR('\\' || TO_CHAR(55296 + TRUNC((cp - 65536) / 1024), 'FMXXXX')
                || '\\' || TO_CHAR(56320 + MOD(cp - 65536, 1024), 'FMXXXX'));
            END IF;
            BEGIN
              DBMS_SQL.PARSE(c, :before || TO_CHAR(ch) || :after, DBMS_SQL.NATIVE);
              outcome := 0;
            EXCEPTION WHEN OTHERS THEN
              outcome := -SQLCODE;
            END;
            IF last IS NULL OR outcome <> last THEN
              flush(cp - 1);
              last := outcome;
              first_cp := cp;
            END IF;
          END LOOP;
          flush(1114111);
          DBMS_SQL.CLOSE_CURSOR(c);
          :res := res;
        END;";
    let conn = direct("kerno", testing::DB_PASSWORD);
    let mut done = conn
        .execute(SCAN, &[&before, &after, &oracledb::DB_TYPE_CLOB])
        .unwrap();
    let mut data = done.out_bind_data();
    let mut lob = data.take::<Option<oracledb::Lob>>(0).unwrap().unwrap();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut lob, &mut text).unwrap();
    text.lines()
        .map(|line| {
            let parts: Vec<i64> = line.split(' ').map(|part| part.parse().unwrap()).collect();
            (parts[0] as u32, parts[1] as u32, parts[2])
        })
        .collect()
}

/// Whether the server parses `sql` (`DBMS_SQL.PARSE` of a query runs
/// nothing): 0, or its error's number.
fn parses(sql: &str) -> i64 {
    const PARSE: &str = "DECLARE c INTEGER := DBMS_SQL.OPEN_CURSOR; BEGIN \
        DBMS_SQL.PARSE(c, :s, DBMS_SQL.NATIVE); DBMS_SQL.CLOSE_CURSOR(c); :r := 0; \
        EXCEPTION WHEN OTHERS THEN DBMS_SQL.CLOSE_CURSOR(c); :r := -SQLCODE; END;";
    let conn = direct("kerno", testing::DB_PASSWORD);
    let mut done = conn
        .execute(PARSE, &[&sql, &oracledb::DB_TYPE_NUMBER])
        .unwrap();
    let code: String = done.out_bind_data().get(0).unwrap();
    code.parse().unwrap()
}

/// K89 (D-155): Kerno ends each token where Oracle Free 23.26 does, asked of
/// the server's parser for every code point of every plane and for every
/// shape the lexer has a rule for. A text Kerno read otherwise could hide a
/// write, a lock or a `WHERE` from its classifier and the command line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kerno_ends_tokens_where_the_server_does() {
    use kerno_core::sql::{LexRules, TokenKind, lex};
    if !ready() {
        return;
    }
    let ora = LexRules::ORACLE;
    let kinds = |sql: &str| -> Vec<(TokenKind, String)> {
        lex(sql, ora)
            .into_iter()
            .filter(|token| token.kind != TokenKind::Whitespace)
            .map(|token| (token.kind, sql[token.range].to_string()))
            .collect()
    };
    // 1. Spaces: parsed for exactly `ORACLE_SPACES`; a name's character
    // (923, FROM missing: `a<c>FROM` one name) is one to Kerno too.
    let started = Instant::now();
    let mut spaces = Vec::new();
    for (first, last, outcome) in scan("SELECT 1 a", "FROM dual") {
        for c in (first..=last).filter_map(char::from_u32) {
            match outcome {
                0 => spaces.push(c),
                // A sign gives 923 too (`a!FROM`): ASCII's and the fullwidth
                // ones, which Kerno reads as signs (step 5).
                923 if (c.is_ascii() && !c.is_ascii_alphanumeric() && !"_$#".contains(c))
                    || kerno_core::sql::lex::oracle_ascii(c).is_some() => {}
                923 => {
                    let sql = format!("a{c}FROM");
                    assert_eq!(kinds(&sql).len(), 1, "{c:?} is a name's: {:?}", kinds(&sql));
                }
                _ => {}
            }
        }
    }
    let mut expected = kerno_core::sql::lex::ORACLE_SPACES.to_vec();
    expected.sort();
    assert_eq!(spaces, expected);
    // 2. A `--` comment ends at a line feed only.
    let mut ends = Vec::new();
    for (first, last, outcome) in scan("SELECT 1 a FROM --x", "dual") {
        if outcome == 0 {
            ends.extend((first..=last).filter_map(char::from_u32));
        }
    }
    assert_eq!(ends, kerno_core::sql::lex::ORACLE_LINE_ENDS);
    eprintln!("both scans of every plane in {:?}", started.elapsed());
    // 3. Where a number ends: the column's name is the alias after it.
    let session = open().await;
    for (number, rest) in [
        ("1", "a"),
        ("1d", "FROM_"),
        ("1F", "ROM"),
        ("1", "e"),
        ("1", "eFROM"),
        ("1e5", "x"),
        ("1e+5", "x"),
        ("1.e5", "x"),
        ("1.", "a"),
        ("1.5f", "x"),
        (".5d", "x"),
        ("1d", "d"),
        ("1e5", "e5"),
        ("0", "x1"),
        ("1", "INTO_"),
    ] {
        let sql = format!("SELECT {number}{rest} FROM dual");
        let collected = collect(&session, &sql).await;
        let name = &collected.results[0].columns[0].name;
        assert_eq!(name, &rest.to_uppercase(), "{sql}");
        let tokens = kinds(&sql);
        assert_eq!(tokens[1], (TokenKind::Number, number.to_string()), "{sql}");
        assert_eq!(tokens[2], (TokenKind::Word, rest.to_string()), "{sql}");
    }
    // 4. Strings, names and comments: parsed by the server exactly when
    // Kerno reads the shape as one token of that kind (here, before ` a`).
    for shape in [
        "q'[a]]'",
        "q'!a'b!'",
        "q'(a(b)'",
        "Nq'<a>'",
        "uQ'#a#'",
        "q''''",
        "q'\ra\r'",
        "q'\u{3000}a\u{3000}'",
        "q'\u{ff3b}a\u{ff3b}'",
        "n'a'",
        "U'a'",
        "\u{2019}x'",
        "\u{2019}it''s\u{2019}'",
        "'l\u{2019}a'",
    ] {
        let sql = format!("SELECT {shape} a FROM dual");
        assert_eq!(parses(&sql), 0, "{sql:?}");
        assert_eq!(
            kinds(&sql)[1],
            (TokenKind::String, shape.to_string()),
            "{sql:?}"
        );
    }
    for (sql, kerno) in [
        // `”` opens a name only `"` closes.
        (
            "SELECT 1 \u{201d}a\u{201d}\" FROM dual",
            TokenKind::QuotedIdent,
        ),
        // `／*` opens a comment, only `*/` closes it; `－-` a line comment.
        (
            "SELECT 1 a FROM dual \u{ff0f}* ' */",
            TokenKind::BlockComment,
        ),
        ("SELECT 1 a FROM dual \u{ff0d}- '", TokenKind::LineComment),
        ("SELECT 1 a FROM dual /* /* */", TokenKind::BlockComment),
    ] {
        assert_eq!(parses(sql), 0, "{sql:?}");
        assert!(
            lex(sql, ora).iter().any(|token| token.kind == kerno),
            "{sql:?}"
        );
    }
    // A space, a tab or a line feed is no q-quote's delimiter; `/＊`, `－－`
    // and `＊/` make no comment, `＇` no string (the server refuses each).
    for sql in [
        "SELECT q' a ' a FROM dual",
        "SELECT q'\ta\t' a FROM dual",
        "SELECT 1 a FROM dual /\u{ff0a} x */",
        "SELECT 1 a FROM dual \u{ff0d}\u{ff0d} x",
        "SELECT 1 a FROM dual /* x \u{ff0a}/",
        "SELECT \u{ff07}x\u{ff07} a FROM dual",
    ] {
        assert_ne!(parses(sql), 0, "{sql:?}");
    }
    assert_eq!(kinds("q' a '")[0], (TokenKind::Word, "q".into()));
    // 5. Fullwidth signs are signs: brackets, a comma, a comparison, a
    // link, and `；` the end of the statement.
    for sql in [
        "SELECT \u{ff08}1) a FROM dual",
        "SELECT 1\u{ff0c} 2 FROM dual",
        "SELECT 1 a FROM dual WHERE 1 \u{ff1c}\u{ff1e} 2",
        "SELECT 1 a FROM sys\u{ff0e}dual",
        "SELECT 1 a FROM dual\u{ff1b}",
    ] {
        assert_eq!(parses(sql), 0, "{sql:?}");
    }
    assert_eq!(parses("SELECT 1 a FROM dual\u{ff20}nolink"), 2019);
    assert_eq!(
        parses("SELECT 1 a FROM dual\u{ff1b} SELECT 2 FROM dual"),
        3405
    );
    let update = "UPDATE t SET a = \u{ff08}SELECT b FROM u WHERE c = 1\u{ff09}";
    assert!(kerno_core::sql::classify(update, ora).destructive);
    // 6. One statement per call: a second is refused, with or without `;`;
    // a trailing `;` is taken (23ai), a `/` line is not.
    assert_eq!(parses("SELECT 1 a FROM dual SELECT 2 FROM dual"), 3048);
    assert_eq!(parses("SELECT 1 a FROM dual; SELECT 2 FROM dual"), 3405);
    assert_eq!(parses("SELECT 1 a FROM dual;"), 0);
    assert_eq!(parses("SELECT 1 a FROM dual\n/"), 3048);
    // `$` and `#` belong to a name; `@` names a link, spaces around it too.
    assert_eq!(parses("SELECT 1 a$b, 1 a#b FROM dual"), 0);
    assert_eq!(parses("SELECT * FROM dual @ nolink"), 2019);
    session.close().await;
}

/// Review of K89: Oracle resolves a quoted name as it does a bare one, so a
/// package, a sequence or a link written quoted, or mixed, acts the same.
/// Each shape is asked of the server's parser (0: it reads it as written;
/// 904: no such name, quoted names being case-sensitive; 2019 and 4054: a
/// link), and
/// Kerno counts every one as acting, `"dbms_xmlgen"` too (careful side).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quoted_and_mixed_names_act_as_the_server_resolves_them() {
    use kerno_core::sql::LexRules;
    if !ready() {
        return;
    }
    let get = "('SELECT 1 FROM dual')";
    for (sql, server) in [
        (
            format!("SELECT \"SYS\".\"DBMS_XMLGEN\".\"GETXML\"{get} FROM dual"),
            0,
        ),
        (
            format!("SELECT sys.\"DBMS_XMLGEN\".getxml{get} FROM dual"),
            0,
        ),
        (format!("SELECT \"DBMS_XMLGEN\".getxml{get} FROM dual"), 0),
        (
            format!("SELECT \u{201d}DBMS_XMLGEN\".getxml{get} FROM dual"),
            0,
        ),
        (format!("SELECT \"dbms_xmlgen\".getxml{get} FROM dual"), 904),
        (
            "SELECT shop.invoice_number_seq.\"NEXTVAL\" FROM dual".into(),
            0,
        ),
        (
            "SELECT \"SHOP\".\"INVOICE_NUMBER_SEQ\".\"NEXTVAL\" FROM dual".into(),
            0,
        ),
        (
            "SELECT shop.invoice_number_seq.NEXTVAL@nolink FROM dual".into(),
            2019,
        ),
        ("SELECT f@nolink(1) FROM dual".into(), 4054),
        ("SELECT 1 FROM \"DUAL\"@\"NOLINK\"".into(), 2019),
        (
            format!(
                "SELECT * FROM XMLTABLE('/ROWSET/ROW' PASSING \
                 XMLTYPE(\"DBMS_XMLGEN\".getxml{get}) COLUMNS x NUMBER PATH '1')"
            ),
            0,
        ),
        (
            format!(
                "SELECT * FROM JSON_TABLE(sys.\"DBMS_XMLGEN\".getxml{get}, '$' \
                 COLUMNS (x PATH '$'))"
            ),
            0,
        ),
        (
            format!("SELECT * FROM TABLE(\"SYS\".\"DBMS_XMLGEN\".getxml{get})"),
            -1,
        ),
        ("SELECT \"UPPER\"('a') FROM dual".into(), 0),
    ] {
        if server >= 0 {
            assert_eq!(parses(&sql), server, "{sql}");
        }
        assert!(
            kerno_core::sql::classify(&sql, LexRules::ORACLE).writes,
            "{sql}"
        );
    }
    // A bare name Kerno knows nothing of is the user's: the read-only
    // session is what keeps it from writing (D-155).
    assert!(!kerno_core::sql::classify("SELECT upper('a') FROM dual", LexRules::ORACLE).writes);
}
