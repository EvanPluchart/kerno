//! The SQL Server driver against `kerno-mssql` (K88): connect at every TLS
//! level, the fixture's types, streaming without reading ahead, cancel,
//! transactions, the server's count of statements, the command line's
//! guard. Each test skips with a `SKIPPED` line when the container is down
//! (`scripts/test-env.sh up --mssql`). Scratch tables are `#temp` tables of
//! the test's own session: the server drops them with it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kerno_core::cli::run::{self, Failure, QueryRequest, Refusal};
use kerno_core::config::{ConnectParams, TlsMode};
use kerno_core::error::{FailureKind, explain};
use kerno_core::exec::{self, ExecEvent, RowLimit};
use kerno_core::{Driver, Engine, Error, Secret, Session, TxState, TypeKind, testing};
use kerno_mssql::MssqlDriver;

const MS: Engine = Engine::SqlServer;

async fn connect(params: &ConnectParams) -> kerno_core::Result<Arc<dyn Session>> {
    MssqlDriver.connect(params).await
}

async fn open() -> Arc<dyn Session> {
    connect(&testing::params(MS))
        .await
        .expect("connect to kerno-mssql")
}

/// Every row of the first result of `sql`.
async fn rows(session: &Arc<dyn Session>, sql: &str) -> Vec<Vec<Option<String>>> {
    let collected = exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    collected
        .results
        .first()
        .map(|result| result.rows())
        .unwrap_or_default()
}

async fn one(session: &Arc<dyn Session>, sql: &str) -> Option<String> {
    rows(session, sql)
        .await
        .into_iter()
        .next()?
        .into_iter()
        .next()?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_in_the_clear_and_at_every_tls_level() {
    if !testing::available(MS) {
        return;
    }
    let encrypted = "SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID";
    let ca = testing::generated("tls/ca.crt");
    for (mode, ca_file, expected) in [
        (TlsMode::Disable, None, "FALSE"),
        (TlsMode::Prefer, None, "TRUE"),
        (TlsMode::Require, None, "TRUE"),
        (TlsMode::VerifyCa, Some(ca.clone()), "TRUE"),
        (TlsMode::VerifyFull, Some(ca.clone()), "TRUE"),
    ] {
        let mut params = testing::params(MS);
        params.tls.mode = mode;
        params.tls.ca_file = ca_file;
        let session = connect(&params)
            .await
            .unwrap_or_else(|error| panic!("{mode:?}: {error}"));
        assert_eq!(
            one(&session, encrypted).await.as_deref(),
            Some(expected),
            "{mode:?}"
        );
        assert!(
            session.server().version.starts_with("SQL Server 16."),
            "{:?}",
            session.server()
        );
        assert_eq!(session.server().version_number.0, 16);
        assert_eq!(session.database().as_deref(), Some("kerno"));
        session.close().await;
    }
    // A certificate no trusted authority signed is refused, at either level.
    for mode in [TlsMode::VerifyCa, TlsMode::VerifyFull] {
        let mut params = testing::params(MS);
        params.tls.mode = mode;
        params.tls.ca_file = Some(testing::generated("tls/wrong-ca.crt"));
        let refused = connect(&params)
            .await
            .err()
            .expect("a certificate of another CA");
        assert!(matches!(refused, Error::Tls(_)), "{mode:?}: {refused}");
        let config = testing::config(MS);
        assert_eq!(
            explain(&refused.to_string(), &config).kind,
            FailureKind::Tls
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_failures_are_said_in_plain_words() {
    if !testing::available(MS) {
        return;
    }
    let failure = |params: ConnectParams| async move {
        let error = connect(&params).await.err().expect("a failure");
        let mut config = testing::config(MS);
        config.host = params.host.clone();
        config.port = params.port;
        config.database = params.database.clone();
        (explain(&error.to_string(), &config), error)
    };
    let wrong = ConnectParams {
        password: Some(Secret::new("not the password")),
        ..testing::params(MS)
    };
    let (said, raw) = failure(wrong).await;
    assert_eq!(said.kind, FailureKind::Authentication, "{raw}");
    assert_eq!(
        said.headline,
        "The server refused the login of user “kerno”."
    );
    let missing = ConnectParams {
        database: Some("kerno_test_k88_none".into()),
        ..testing::params(MS)
    };
    let (said, raw) = failure(missing).await;
    assert_eq!(said.kind, FailureKind::NoDatabase, "{raw}");
    assert_eq!(
        said.headline,
        "The server could not open database “kerno_test_k88_none” for user “kerno”."
    );
    let refused = ConnectParams {
        port: 1,
        ..testing::params(MS)
    };
    assert_eq!(failure(refused).await.0.kind, FailureKind::Refused);
    let unknown = ConnectParams {
        host: "kerno-no-such-host.invalid".into(),
        ..testing::params(MS)
    };
    assert_eq!(failure(unknown).await.0.kind, FailureKind::HostNotFound);
    let asks = ConnectParams {
        password: None,
        ..testing::params(MS)
    };
    assert!(matches!(connect(&asks).await, Err(Error::PasswordRequired)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_fixture_type_reads_as_the_server_prints_it() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let collected = exec::collect(session.clone(), "SELECT * FROM dbo.all_types ORDER BY id")
        .await
        .unwrap();
    let result = &collected.results[0];
    let names: Vec<(&str, &str, TypeKind)> = (result.columns.iter())
        .map(|column| (column.name.as_str(), column.type_name.as_str(), column.kind))
        .collect();
    let column = |name: &str| {
        names
            .iter()
            .position(|(column, ..)| *column == name)
            .unwrap_or_else(|| panic!("no column {name}"))
    };
    let cell = |row: usize, name: &str| {
        let batch = &result.batches[0];
        batch.cell(row, column(name)).map(<[u8]>::to_vec)
    };
    let text =
        |row: usize, name: &str| cell(row, name).map(|bytes| String::from_utf8(bytes).unwrap());
    let x9000 = "x".repeat(9000);
    let long = format!("long {}", "é".repeat(5000));
    let expected: &[(&str, &str, TypeKind, &str)] = &[
        ("c_bit", "bit", TypeKind::Boolean, "1"),
        ("c_tinyint", "tinyint", TypeKind::Integer, "255"),
        ("c_smallint", "smallint", TypeKind::Integer, "-32768"),
        ("c_int", "int", TypeKind::Integer, "2147483647"),
        (
            "c_bigint",
            "bigint",
            TypeKind::Integer,
            "9223372036854775807",
        ),
        (
            "c_decimal",
            "decimal",
            TypeKind::Decimal,
            "12345678901234.123456",
        ),
        ("c_numeric", "numeric", TypeKind::Decimal, "42"),
        ("c_money", "money", TypeKind::Decimal, "12345.6789"),
        // A nullable smallmoney comes as `money` of 4 bytes: tiberius passes
        // on the family, not the length.
        ("c_smallmoney", "money", TypeKind::Decimal, "-214748.3648"),
        ("c_real", "real", TypeKind::Float, "1.5"),
        ("c_float", "float", TypeKind::Float, "3.141592653589793"),
        ("c_char", "char", TypeKind::Text, "abc  "),
        ("c_varchar", "varchar", TypeKind::Text, "varchar text"),
        ("c_varchar_max", "varchar", TypeKind::Text, &x9000),
        ("c_nchar", "nchar", TypeKind::Text, "é    "),
        ("c_nvarchar", "nvarchar", TypeKind::Text, "nvarchar ☃"),
        ("c_nvarchar_max", "nvarchar", TypeKind::Text, &long),
        ("c_text", "text", TypeKind::Text, "old text"),
        ("c_ntext", "ntext", TypeKind::Text, "old ntext é"),
        ("c_date", "date", TypeKind::Date, "2023-01-31"),
        ("c_time", "time", TypeKind::Time, "13:45:30.1234567"),
        ("c_time3", "time", TypeKind::Time, "23:59:59.999"),
        (
            "c_datetime",
            "datetime",
            TypeKind::DateTime,
            "2023-01-31 13:45:30.997",
        ),
        (
            "c_datetime2",
            "datetime2",
            TypeKind::DateTime,
            "2023-01-31 13:45:30.1234567",
        ),
        (
            "c_smalldatetime",
            "smalldatetime",
            TypeKind::DateTime,
            "2023-01-31 13:45:00",
        ),
        (
            "c_datetimeoffset",
            "datetimeoffset",
            TypeKind::DateTimeTz,
            "2023-01-31 13:45:30.1234567 +01:00",
        ),
        (
            "c_uniqueidentifier",
            "uniqueidentifier",
            TypeKind::Uuid,
            "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
        ),
        (
            "c_xml",
            "xml",
            TypeKind::Other,
            "<order id=\"1\"><item>coffee</item></order>",
        ),
        ("c_sql_variant", "sql_variant", TypeKind::Other, "42"),
    ];
    for (name, type_name, kind, value) in expected {
        assert_eq!(names[column(name)].1, *type_name, "{name}");
        assert_eq!(names[column(name)].2, *kind, "{name}");
        assert_eq!(text(0, name).as_deref(), Some(*value), "{name}");
    }
    // Binary columns hold the bytes themselves.
    for (name, bytes) in [
        ("c_binary", &[0xDE, 0xAD, 0xBE, 0xEF][..]),
        ("c_varbinary", &[0x00, 0xFF, 0x10]),
        ("c_varbinary_max", &[1, 2, 3, 4, 5]),
        ("c_image", &[0x89, 0x50, 0x4E, 0x47]),
    ] {
        assert_eq!(names[column(name)].2, TypeKind::Binary, "{name}");
        assert_eq!(cell(0, name).as_deref(), Some(bytes), "{name}");
    }
    // The CLR types and rowversion: their serialised bytes, as the server
    // sends them (their text needs `.ToString()` in the query).
    for name in ["c_hierarchyid", "c_geometry", "c_geography", "c_rowversion"] {
        assert_eq!(names[column(name)].2, TypeKind::Binary, "{name}");
        assert!(
            cell(0, name).is_some_and(|bytes| !bytes.is_empty()),
            "{name}"
        );
    }
    assert_eq!(cell(0, "c_rowversion").map(|bytes| bytes.len()), Some(8));
    // Row 2: NULL everywhere it could be.
    for (name, ..) in &names {
        let empty = matches!(*name, "id" | "c_rowversion");
        assert_eq!(cell(1, name).is_none(), !empty, "{name}");
    }
    // Row 3: the other ends, and empty is not NULL.
    for (name, value) in [
        ("c_bit", "0"),
        ("c_tinyint", "0"),
        ("c_smallint", "32767"),
        ("c_int", "-2147483648"),
        ("c_bigint", "-9223372036854775808"),
        ("c_decimal", "-0.000001"),
        ("c_numeric", "0"),
        ("c_real", "-1.5"),
        ("c_float", "1e-300"),
        ("c_varchar", ""),
        ("c_nvarchar", ""),
        ("c_date", "0001-01-01"),
        ("c_time", "00:00:00.0000000"),
        ("c_datetime", "1753-01-01 00:00:00.000"),
        ("c_datetime2", "9999-12-31 23:59:59.9999999"),
        ("c_datetimeoffset", "2023-06-01 00:30:00.0000000 -05:30"),
        ("c_sql_variant", "variant text"),
    ] {
        assert_eq!(text(2, name).as_deref(), Some(value), "{name}");
    }
    assert_eq!(cell(2, "c_varbinary"), Some(Vec::new()));
    // The dates the server writes itself agree.
    let server = rows(
        &session,
        "SELECT CONVERT(nvarchar(40), c_datetime, 121), CONVERT(nvarchar(40), c_datetimeoffset, 121), \
         CONVERT(nvarchar(40), c_time, 121) FROM dbo.all_types WHERE id = 1",
    )
    .await;
    assert_eq!(
        server[0],
        [
            text(0, "c_datetime"),
            text(0, "c_datetimeoffset"),
            text(0, "c_time")
        ]
    );
    session.close().await;
}

/// The session id of `session` (`@@SPID`).
async fn spid(session: &Arc<dyn Session>) -> String {
    one(session, "SELECT CAST(@@SPID AS varchar(10))")
        .await
        .unwrap()
}

/// What another session sees `spid` doing: its command and wait.
async fn request(watcher: &Arc<dyn Session>, spid: &str) -> Option<(String, String)> {
    let found = rows(
        watcher,
        &format!(
            "SELECT command, ISNULL(wait_type, '') FROM sys.dm_exec_requests WHERE session_id = {spid}"
        ),
    )
    .await;
    let row = found.into_iter().next()?;
    Some((row[0].clone()?, row[1].clone()?))
}

/// Waits until `check` holds, for at most `limit`.
async fn until(what: &str, limit: Duration, mut check: impl AsyncFnMut() -> bool) {
    let started = Instant::now();
    while !check().await {
        assert!(
            started.elapsed() < limit,
            "{what} did not happen in {limit:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Runs `sql` on `session` until it waits on the server, cancels it, and
/// returns what the execution said: its notices and its outcome.
async fn cancelled(
    session: &Arc<dyn Session>,
    watcher: &Arc<dyn Session>,
    sql: &str,
) -> (Vec<String>, kerno_core::Result<()>) {
    let spid = spid(session).await;
    let mut execution = exec::run(session.clone(), sql.into(), RowLimit::All);
    until(
        "the wait on the server",
        Duration::from_secs(10),
        async || {
            request(watcher, &spid)
                .await
                .is_some_and(|(command, _)| command == "WAITFOR")
        },
    )
    .await;
    let asked = Instant::now();
    session.cancel().await.unwrap();
    let mut notices = Vec::new();
    let mut outcome = None;
    while let Some(event) = execution.next().await {
        match event {
            ExecEvent::Notice(notice) => notices.push(notice.message),
            ExecEvent::Finished(result) => outcome = Some(result),
            _ => {}
        }
    }
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    // Stopped on the server, not left to run.
    until(
        "the wait gone from the server",
        Duration::from_secs(10),
        async || request(watcher, &spid).await.is_none(),
    )
    .await;
    (notices, outcome.expect("an end"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_wait_stops_on_the_server_and_the_session_goes_on() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let watcher = open().await;
    let (notices, outcome) = cancelled(&session, &watcher, "WAITFOR DELAY '00:01:00'").await;
    assert!(matches!(outcome, Err(Error::Cancelled)), "{outcome:?}");
    // tiberius-ng 0.13.2 cannot reuse the connection after a cancel: the
    // session opened another, and says what went with the first.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("opened a new connection"),
        "{notices:?}"
    );
    assert!(!notices[0].contains("rolled back"), "{notices:?}");
    assert_eq!(one(&session, "SELECT 1").await.as_deref(), Some("1"));
    assert_eq!(session.tx_state(), TxState::Idle);
    // In the database it was in.
    exec::collect(session.clone(), "USE master").await.unwrap();
    let (_, outcome) = cancelled(&session, &watcher, "WAITFOR DELAY '00:01:00'").await;
    assert!(matches!(outcome, Err(Error::Cancelled)), "{outcome:?}");
    assert_eq!(
        one(&session, "SELECT DB_NAME()").await.as_deref(),
        Some("master")
    );
    assert_eq!(session.database().as_deref(), Some("master"));
    // An open transaction is said lost.
    exec::collect(session.clone(), "BEGIN TRANSACTION")
        .await
        .unwrap();
    assert_eq!(session.tx_state(), TxState::Open);
    let (notices, _) = cancelled(&session, &watcher, "WAITFOR DELAY '00:01:00'").await;
    assert!(
        notices[0].contains("The open transaction was rolled back."),
        "{notices:?}"
    );
    assert_eq!(session.tx_state(), TxState::Idle);
    assert_eq!(
        one(&session, "SELECT @@TRANCOUNT").await.as_deref(),
        Some("0")
    );
    // A cancel with nothing running does nothing.
    session.cancel().await.unwrap();
    assert_eq!(one(&session, "SELECT 2").await.as_deref(), Some("2"));
    session.close().await;
    watcher.close().await;
}

/// Reads events until `rows` rows came or the result ended.
async fn read_rows(execution: &mut exec::Execution, rows: usize) -> (Vec<String>, bool) {
    let mut seen = Vec::new();
    let mut ended = false;
    while seen.len() < rows && !ended {
        match tokio::time::timeout(Duration::from_secs(30), execution.next())
            .await
            .expect("an event")
        {
            Some(ExecEvent::Rows(batch)) => {
                for row in 0..batch.row_count() {
                    seen.push(batch.text(row, 0).unwrap().to_string());
                }
            }
            Some(ExecEvent::Complete { .. } | ExecEvent::Finished(_)) | None => ended = true,
            Some(_) => {}
        }
    }
    (seen, ended)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_is_streamed_as_fast_as_it_is_asked_for() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let watcher = open().await;
    let spid = spid(&session).await;
    // In a transaction, which leaving the result loses (said below).
    exec::collect(session.clone(), "BEGIN TRANSACTION")
        .await
        .unwrap();
    let mut execution = exec::run(
        session.clone(),
        "SELECT id, hash FROM analytics.big_table ORDER BY id".into(),
        RowLimit::Rows(100),
    );
    let (first, ended) = read_rows(&mut execution, 100).await;
    assert_eq!((first.len(), ended), (100, false));
    assert_eq!((first[0].as_str(), first[99].as_str()), ("1", "100"));
    // Nothing more comes without demand.
    let idle = tokio::time::timeout(Duration::from_millis(500), execution.next()).await;
    assert!(idle.is_err(), "an event without demand: {idle:?}");
    // The server waits for Kerno to read: its sends block.
    until(
        "the server waiting on the network",
        Duration::from_secs(20),
        async || {
            request(&watcher, &spid)
                .await
                .is_some_and(|(_, wait)| wait == "ASYNC_NETWORK_IO")
        },
    )
    .await;
    execution.request_rows(100);
    let (next, _) = read_rows(&mut execution, 100).await;
    assert_eq!((next[0].as_str(), next[99].as_str()), ("101", "200"));
    // Leaving it stops it on the server; the session goes on (on a new
    // connection, see the cancel test), and the next statement says what the
    // old one took with it, since nobody heard it when it went.
    drop(execution);
    until(
        "the statement gone from the server",
        Duration::from_secs(10),
        async || request(&watcher, &spid).await.is_none(),
    )
    .await;
    let next = exec::collect(session.clone(), "SELECT 3").await.unwrap();
    assert_eq!(next.results[0].rows(), [[Some("3".to_string())]]);
    assert_eq!(next.notices.len(), 1, "{:?}", next.notices);
    let said = &next.notices[0].message;
    assert!(said.contains("opened a new connection"), "{said}");
    assert!(
        said.contains("The open transaction was rolled back."),
        "{said}"
    );
    assert_eq!(session.tx_state(), TxState::Idle);
    let again = exec::collect(session.clone(), "SELECT 4").await.unwrap();
    assert!(again.notices.is_empty(), "said once: {:?}", again.notices);
    session.close().await;
    watcher.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transactions_are_followed_through_trancount() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let run = async |sql: &str| {
        exec::collect(session.clone(), sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        session.tx_state()
    };
    assert_eq!(session.tx_state(), TxState::Idle);
    assert_eq!(run("BEGIN TRANSACTION").await, TxState::Open);
    assert_eq!(run("BEGIN TRAN").await, TxState::Open);
    assert_eq!(run("COMMIT").await, TxState::Open, "one level left");
    assert_eq!(run("COMMIT").await, TxState::Idle);
    // A transaction doomed in a batch is rolled back by the server when the
    // batch ends (3998): it never outlives its batch as a failed one.
    assert_eq!(run("BEGIN TRANSACTION").await, TxState::Open);
    let doomed = "SET XACT_ABORT ON; BEGIN TRY SELECT 1 / 0; END TRY \
                  BEGIN CATCH SELECT XACT_STATE(); END CATCH";
    let error = exec::collect(session.clone(), doomed)
        .await
        .expect_err("3998");
    assert_eq!(
        error.db().and_then(|db| db.code.as_deref()),
        Some("3998"),
        "{error}"
    );
    assert_eq!(session.tx_state(), TxState::Idle);
    assert_eq!(run("SET XACT_ABORT OFF").await, TxState::Idle);
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_results_and_the_database_follow_each_statement() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let counts = async |sql: &str| -> Vec<(usize, Option<u64>)> {
        let collected = exec::collect(session.clone(), sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        (collected.results.iter())
            .map(|result| (result.row_count(), result.rows_affected))
            .collect()
    };
    assert_eq!(
        counts("CREATE TABLE #k88 (id int PRIMARY KEY, a int)").await,
        [(0, Some(0))]
    );
    assert_eq!(
        counts("INSERT INTO #k88 VALUES (1, 0), (2, 0), (3, 0)").await,
        [(0, Some(3))]
    );
    assert_eq!(
        counts("UPDATE #k88 SET a = 1 WHERE id > 1").await,
        [(0, Some(2))]
    );
    assert_eq!(
        counts("DELETE FROM #k88 WHERE id = 9").await,
        [(0, Some(0))]
    );
    assert_eq!(
        counts("SELECT * FROM #k88; SELECT 1 WHERE 1 = 0").await,
        [(3, Some(3)), (0, Some(0))]
    );
    // A result with its columns and no row still says its columns.
    let empty = exec::collect(session.clone(), "SELECT id, a FROM #k88 WHERE id = 9")
        .await
        .unwrap();
    assert_eq!(empty.results[0].columns.len(), 2);
    assert_eq!(empty.results[0].columns[0].type_name, "int");
    // USE moves the session.
    counts("USE master").await;
    assert_eq!(session.database().as_deref(), Some("master"));
    counts("USE kerno").await;
    assert_eq!(session.database().as_deref(), Some("kerno"));
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_points_at_its_line_and_the_session_goes_on() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let sql = "SELECT 1\nSELECT * FROM kerno_test_k88_missing";
    let error = exec::collect(session.clone(), sql)
        .await
        .expect_err("an error");
    let db = error.db().unwrap_or_else(|| panic!("{error}"));
    assert_eq!(db.code.as_deref(), Some("208"));
    assert!(db.message.contains("kerno_test_k88_missing"), "{db:?}");
    assert_eq!(db.position, Some(10), "the start of line 2");
    assert_eq!(one(&session, "SELECT 4").await.as_deref(), Some("4"));
    // An error in a procedure the text calls: its line is the procedure's,
    // not the text's (review of K88, D-156: it pointed at line 2 here).
    exec::collect(
        session.clone(),
        "CREATE PROCEDURE #kerno_test_k88_fails AS\nSELECT 1\nSELECT 1/0",
    )
    .await
    .unwrap();
    let error = exec::collect(
        session.clone(),
        "SELECT 1\nSELECT 2\nEXEC #kerno_test_k88_fails",
    )
    .await
    .expect_err("an error");
    let db = error.db().unwrap_or_else(|| panic!("{error}"));
    assert_eq!(db.code.as_deref(), Some("8134"));
    assert_eq!(db.position, None, "{db:?}");
    assert!(
        db.detail.as_deref().is_some_and(|d| d.ends_with("line 3")),
        "{db:?}"
    );
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_counts_the_statements_of_a_text_and_runs_none() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    exec::collect(
        session.clone(),
        "CREATE TABLE #k88_one (id int); INSERT INTO #k88_one VALUES (1)",
    )
    .await
    .unwrap();
    for sql in [
        "SELECT id FROM #k88_one WHERE id > 0",
        "SELECT N'a; DELETE FROM #k88_one' AS x",
        "SELECT 1 /* /* */ DELETE FROM #k88_one */",
        "SELECT 1 -- DELETE FROM #k88_one",
        "IF 1 = 1 SELECT 1 ELSE DELETE FROM #k88_one",
        "EXEC sp_who",
        // A module and its body are one statement: the server lists the
        // body's statements after it, without their text (D-174; they made
        // a careful connection refuse the schema compare's CREATE VIEW).
        "CREATE VIEW dbo.kerno_test_one_v AS SELECT 1 AS a",
        "CREATE VIEW dbo.kerno_test_one_v AS SELECT 1 AS a;",
        "CREATE PROCEDURE dbo.kerno_test_one_p AS BEGIN SELECT 1; DELETE FROM #k88_one; END",
        "CREATE FUNCTION dbo.kerno_test_one_f() RETURNS int AS BEGIN RETURN 1; END",
    ] {
        assert!(session.one_statement(sql).await.unwrap(), "{sql}");
    }
    let created = exec::collect(
        session.clone(),
        "SELECT COUNT(*) FROM sys.objects WHERE name LIKE 'kerno_test_one_%'",
    )
    .await
    .unwrap();
    assert_eq!(
        created.results.last().unwrap().rows()[0][0].as_deref(),
        Some("0"),
        "nothing was created"
    );
    for sql in [
        "SELECT 1 DELETE FROM #k88_one",
        "SELECT 1; DELETE FROM #k88_one",
        "SELECT 'a' UPDATE #k88_one SET id = 2",
        "SELECT 1 -- x\r DELETE FROM #k88_one",
        "SELECT 1 /* x */ USE master",
    ] {
        assert!(!session.one_statement(sql).await.unwrap(), "{sql:?}");
    }
    // What the server cannot compile is its error, not "several".
    assert!(
        session
            .one_statement("SELECT FROM WHERE 1 +")
            .await
            .is_err()
    );
    assert!(session.one_statement("SET SHOWPLAN_XML OFF").await.is_err());
    // Nothing of it ran: no wait, no change, no move.
    let started = Instant::now();
    assert!(
        session
            .one_statement("WAITFOR DELAY '00:00:30'")
            .await
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(session.one_statement("USE master").await.unwrap());
    assert_eq!(
        one(&session, "SELECT DB_NAME()").await.as_deref(),
        Some("kerno")
    );
    assert_eq!(
        rows(&session, "SELECT id FROM #k88_one").await,
        [[Some("1".to_string())]]
    );
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_line_runs_one_read_and_says_there_is_no_read_only_session() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    // No read-only session on the server: said, and the MCP server, which
    // asks the same function, runs no query here (K87's rule).
    let said = run::no_read_only_session(&session, false).expect("said");
    assert!(said.starts_with("SQL Server 16."), "{said}");
    assert!(said.contains("has no read-only sessions"), "{said}");
    assert_eq!(run::no_read_only_session(&session, true), None);
    let request = |sql: &str| QueryRequest {
        sql: sql.into(),
        max_rows: 10,
        deadline: None,
        changes: run::statement(sql, MS, false).unwrap().changes,
        max_changes: 0,
        max_bytes: None,
    };
    // Kerno reads it as one read; the server says how many there are.
    for sql in ["SELECT 1 AS one", "SELECT 1 AS one SELECT 2 AS two"] {
        assert!(run::statement(sql, MS, false).is_ok(), "{sql}");
    }
    let read = run::query(
        &session,
        &request("SELECT 1 AS one"),
        std::future::pending(),
    )
    .await
    .unwrap();
    assert_eq!((read.columns[0].name.as_str(), read.kept), ("one", 1));
    let two = run::query(
        &session,
        &request("SELECT 1 AS one SELECT 2 AS two"),
        std::future::pending(),
    )
    .await;
    assert!(
        matches!(two, Err(Failure::Refused(Refusal::Several(_)))),
        "{two:?}"
    );
    session.close().await;
}

/// Review of K88 (D-156): Kerno ends tokens where SQL Server does. The
/// server skips every control character and the twenty spaces of
/// `TSQL_SPACES` between tokens, ends a number at its first letter and takes
/// a currency sign for money: a text it reads as ONE statement that writes
/// (`SELECT … INTO`, `NEXT VALUE FOR`) was a read to Kerno, which a read-only
/// connection and the command line then ran, the server's count being one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kerno_ends_tokens_where_the_server_does() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let rules = session.dialect().lex_rules();
    let mut spaces: Vec<char> = (0u8..=0x20).map(char::from).collect();
    spaces.extend(kerno_core::sql::TSQL_SPACES);
    for space in spaces {
        let sql = format!("SELECT 1 AS a{space}SELECT 2 AS b");
        let two = session.one_statement(&sql).await;
        assert!(
            matches!(two, Ok(false)),
            "U+{:04X}: {two:?}",
            u32::from(space)
        );
        assert!(
            kerno_core::sql::split_statements(&sql, rules).len() == 1
                && classify_reads_two(&sql, rules),
            "U+{:04X}",
            u32::from(space)
        );
    }
    // Not spaces to the server: part of a name, or not SQL at all.
    for other in ['é', '\u{feff}', '\u{7f}'] {
        let sql = format!("SELECT 1 AS a{other}SELECT 2 AS b");
        assert!(
            !matches!(session.one_statement(&sql).await, Ok(false)),
            "{other:?}"
        );
    }
    for sql in [
        "SELECT b = 1INTO #kerno_test_k88",
        "SELECT b = 1.5e+INTO #kerno_test_k88",
        "SELECT b = 0x01INTO #kerno_test_k88",
        "SELECT b = €1INTO #kerno_test_k88",
        "SELECT 1 AS b\u{a0}INTO #kerno_test_k88",
        "SELECT NEXT\u{2028}VALUE FOR shop.invoice_number_seq AS n",
    ] {
        assert!(session.one_statement(sql).await.unwrap(), "one: {sql:?}");
        assert!(kerno_core::sql::classify(sql, rules).writes, "{sql:?}");
        assert!(run::statement(sql, MS, false).is_err(), "{sql:?}");
    }
    // A label's colon: `l:DELETE` is a label and a DELETE, never the
    // parameter `:DELETE` (the label is in no plan: one statement).
    exec::collect(session.clone(), "CREATE TABLE #kerno_test_k88 (a int)")
        .await
        .unwrap();
    for (sql, statements) in [
        ("l:DELETE FROM #kerno_test_k88", true),
        ("SELECT 1 AS a l:DELETE FROM #kerno_test_k88", false),
    ] {
        assert_eq!(session.one_statement(sql).await.unwrap(), statements);
        assert!(kerno_core::sql::classify(sql, rules).destructive, "{sql}");
    }
    // `0xDELETE` is `0xDE` named `LETE`: one read, to both.
    let sql = "SELECT 0xDELETE FROM shop.customers";
    assert!(session.one_statement(sql).await.unwrap());
    assert!(!kerno_core::sql::classify(sql, rules).writes);
    session.close().await;
}

/// Review of K88 (D-156): SQL Server goes on with a batch after most errors,
/// and tiberius gives the first error after the whole response. What ran after
/// it is shown, its last result whole (its row was dropped); a user's `SET
/// NOEXEC ON` stops the session's own reading of the state, which is kept
/// (an open transaction was said to be closed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_ran_after_an_error_and_the_state_under_noexec_are_kept() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    exec::collect(
        session.clone(),
        "CREATE TABLE #kerno_test_k88 (a int) INSERT INTO #kerno_test_k88 VALUES (1)",
    )
    .await
    .unwrap();
    let sql = "SELECT 1 AS a\nSELECT 1/0 AS b\nUPDATE #kerno_test_k88 SET a = 2\nSELECT 3 AS c";
    let mut execution = exec::run(session.clone(), sql.into(), RowLimit::All);
    let (mut columns, mut rows, mut error) = (Vec::new(), 0, None);
    while let Some(event) = execution.next().await {
        match event {
            ExecEvent::Columns(cols) => columns.push(cols[0].name.clone()),
            ExecEvent::Rows(batch) => rows += batch.row_count(),
            ExecEvent::Finished(result) => error = result.err(),
            _ => {}
        }
    }
    assert_eq!(columns, ["a", "b", "c"]);
    assert_eq!(rows, 2, "the rows of a and c");
    let error = error.expect("the error");
    assert_eq!(error.db().and_then(|db| db.code.as_deref()), Some("8134"));
    assert_eq!(
        one(&session, "SELECT a FROM #kerno_test_k88")
            .await
            .as_deref(),
        Some("2")
    );
    exec::collect(session.clone(), "BEGIN TRAN").await.unwrap();
    for sql in ["SET NOEXEC ON", "SELECT 1", "SET NOEXEC OFF"] {
        exec::collect(session.clone(), sql).await.unwrap();
        assert_eq!(session.tx_state(), TxState::Open, "{sql}");
        assert_eq!(session.database().as_deref(), Some("kerno"), "{sql}");
    }
    exec::collect(session.clone(), "ROLLBACK").await.unwrap();
    assert_eq!(session.tx_state(), TxState::Idle);
    session.close().await;
}

/// Review of K88 (D-156): on a careful connection the server reads a text
/// before it runs; a cancel asked meanwhile was dropped (nothing was
/// "running"), the text then ran whole and the app called it cancelled. It
/// now ends the check with `Cancelled`, which the app shows without sending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_the_server_reads_the_text_stops_it() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    // A text the server takes a while to compile: one statement.
    let values: Vec<String> = (0..150_000).map(|i| i.to_string()).collect();
    let slow = format!("SELECT 1 AS a WHERE 1 IN ({})", values.join(","));
    let started = Instant::now();
    assert!(session.one_statement(&slow).await.unwrap());
    let took = started.elapsed();
    assert!(
        took > Duration::from_millis(200),
        "too quick to race: {took:?}"
    );
    let checking = {
        let (session, slow) = (session.clone(), slow.clone());
        tokio::spawn(async move { session.one_statement(&slow).await })
    };
    tokio::time::sleep(took / 4).await;
    session.cancel().await.unwrap();
    let checked = checking.await.unwrap();
    assert!(matches!(checked, Err(Error::Cancelled)), "{checked:?}");
    // Nothing ran: the session goes on.
    assert!(session.one_statement("SELECT 1").await.unwrap());
    session.close().await;
}

/// Review of K88 (D-156): a value Kerno cannot show exactly says so. tiberius
/// gives `money` as a float: past about 5.5·10¹¹ it is shown `≈`; a binary
/// value inside a `sql_variant` (a column of kind Other) as `0x…`, not as its
/// bytes read for text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_value_kerno_cannot_show_exactly_says_so() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let row = rows(
        &session,
        "SELECT CAST(922337203685477.5807 AS money), CAST(-922337203685477.5808 AS money), \
         CAST(123456789012.3456 AS money), CAST(214748.3647 AS smallmoney), \
         CAST(0x0102 AS sql_variant), CAST(N'x' AS sql_variant)",
    )
    .await;
    let text: Vec<&str> = row[0].iter().map(|v| v.as_deref().unwrap()).collect();
    assert_eq!(
        text,
        [
            "≈922337203685477.6",
            "≈-922337203685477.6",
            "123456789012.3456",
            "214748.3647",
            "0x0102",
            "x"
        ]
    );
    session.close().await;
}

/// Whether Kerno sees the second `SELECT` of `sql` as a word of its own.
fn classify_reads_two(sql: &str, rules: kerno_core::sql::LexRules) -> bool {
    kerno_core::sql::lex(sql, rules)
        .iter()
        .filter(|token| &sql[token.range.clone()] == "SELECT")
        .count()
        == 2
}

/// The attention a cancel sends may cross the end of the statement: the
/// server acknowledges one sent with nothing running, and the connection
/// goes on (what the session relies on, K88).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attention_with_nothing_running_is_acknowledged() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    // Through the session: a statement asked to stop as it ends.
    let mut execution = exec::run(session.clone(), "SELECT 5".into(), RowLimit::All);
    session.cancel().await.unwrap();
    while execution.next().await.is_some() {}
    assert_eq!(one(&session, "SELECT 6").await.as_deref(), Some("6"));
    session.close().await;
    // On the wire: tiberius's own client, the result read whole first.
    let params = testing::params(MS);
    let mut config = tiberius::Config::new();
    config.host(&params.host);
    config.port(params.port);
    config.encryption(tiberius::EncryptionLevel::NotSupported);
    config.authentication(tiberius::AuthMethod::sql_server(
        &params.user,
        testing::DB_PASSWORD,
    ));
    let tcp = tokio::net::TcpStream::connect((params.host.as_str(), params.port))
        .await
        .unwrap();
    let mut client = tiberius::Client::connect(config, Compat(tcp))
        .await
        .unwrap();
    client
        .simple_query("SELECT 7")
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), client.cancel_query())
        .await
        .expect("acknowledged")
        .unwrap();
    let row = client
        .simple_query("SELECT 8")
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap();
    assert_eq!(row.and_then(|row| row.get::<i32, _>(0)), Some(8));
}

/// The futures I/O traits over a Tokio stream, for tiberius's own client.
struct Compat(tokio::net::TcpStream);

impl futures_util::io::AsyncRead for Compat {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let mut read = tokio::io::ReadBuf::new(buf);
        std::task::ready!(tokio::io::AsyncRead::poll_read(
            std::pin::Pin::new(&mut self.0),
            cx,
            &mut read
        ))?;
        std::task::Poll::Ready(Ok(read.filled().len()))
    }
}

impl futures_util::io::AsyncWrite for Compat {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(std::pin::Pin::new(&mut self.0), cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(std::pin::Pin::new(&mut self.0), cx)
    }

    fn poll_close(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(std::pin::Pin::new(&mut self.0), cx)
    }
}

/// D-158: a stop asked before a statement starts sends nothing. Asked
/// before the driver is called, `exec::run_until` sends nothing; asked
/// while the statement waits for its session (here behind a running
/// `WAITFOR`), the driver reads it once the session is its own, where its
/// cancel would have found nothing running. The row the stopped `INSERT`
/// would add is never there. Mutations: the check of `run_until` removed
/// (the first `INSERT` runs), the driver's `stop_asked` check removed (the
/// second runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_asked_before_the_statement_starts_sends_nothing() {
    if !testing::available(MS) {
        return;
    }
    let session = open().await;
    let watcher = open().await;
    // A global temporary table: it outlives the connection the session
    // replaces after a cancel, as long as the watcher holds it.
    let table = "##kerno_test_s4_stop";
    exec::collect(watcher.clone(), format!("CREATE TABLE {table} (n int)"))
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} VALUES (1)");
    let ended = async |mut execution: exec::Execution| {
        let mut outcome = None;
        while let Some(event) = execution.next().await {
            if let ExecEvent::Finished(result) = event {
                outcome = Some(result);
            }
        }
        outcome.expect("an end")
    };

    let stop = exec::StopFlag::default();
    stop.ask();
    let outcome = ended(exec::run_until(
        session.clone(),
        insert.clone(),
        RowLimit::All,
        stop,
    ))
    .await;
    assert!(matches!(outcome, Err(Error::Cancelled)), "{outcome:?}");

    // Behind a statement that holds the session.
    let spid = spid(&session).await;
    let waiting = exec::run(
        session.clone(),
        "WAITFOR DELAY '00:00:03'".into(),
        RowLimit::All,
    );
    until(
        "the wait on the server",
        Duration::from_secs(10),
        async || request(&watcher, &spid).await.is_some(),
    )
    .await;
    let stop = exec::StopFlag::default();
    let queued = exec::run_until(session.clone(), insert.clone(), RowLimit::All, stop.clone());
    // Past `run_until`'s own check: the driver waits for its session.
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop.ask();
    assert!(ended(waiting).await.is_ok());
    let outcome = ended(queued).await;
    assert!(matches!(outcome, Err(Error::Cancelled)), "{outcome:?}");
    assert_eq!(
        one(&watcher, &format!("SELECT COUNT(*) FROM {table}"))
            .await
            .as_deref(),
        Some("0")
    );
    // The session goes on.
    assert_eq!(one(&session, "SELECT 3").await.as_deref(), Some("3"));
    session.close().await;
    watcher.close().await;
}

/// D-158: test data inserted into a SQL Server table: T-SQL's savepoint
/// (`SAVE TRANSACTION`, no release), the literals of its types (bit,
/// `datetimeoffset`, `uniqueidentifier`, `tinyint` from 0, money) and a
/// foreign key to a parent table. In a database of the test's own, dropped at
/// the end (and first, after a run that died). Mutation: the insertion's
/// savepoint written as `SAVEPOINT` again (the server refuses it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_data_is_inserted_with_t_sql_s_savepoints_and_literals() {
    use kerno_core::schema::TableRef;
    use kerno_core::test_data::{self, Plan, Settings};
    if !testing::available(MS) {
        return;
    }
    let database = "kerno_test_s4_testdata";
    let drop = format!(
        "IF DB_ID(N'{database}') IS NOT NULL BEGIN \
         ALTER DATABASE [{database}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
         DROP DATABASE [{database}]; END"
    );
    let admin = open().await;
    exec::collect(admin.clone(), drop.clone()).await.unwrap();
    exec::collect(admin.clone(), format!("CREATE DATABASE [{database}]"))
        .await
        .unwrap();
    let mut params = testing::params(MS);
    params.database = Some(database.into());
    let session = connect(&params).await.unwrap();
    for sql in [
        "CREATE TABLE dbo.parent (id int PRIMARY KEY, code nvarchar(10) NOT NULL UNIQUE)",
        "INSERT INTO dbo.parent VALUES (1, N'a'), (2, N'b'), (3, N'c')",
        "CREATE TABLE dbo.child (id int IDENTITY PRIMARY KEY, email nvarchar(120) NOT NULL \
         UNIQUE, flag bit NOT NULL, small tinyint NOT NULL, at datetimeoffset(3), \
         u uniqueidentifier NOT NULL, price money, born date, \
         parent_id int NOT NULL REFERENCES dbo.parent (id), rv rowversion)",
    ] {
        exec::collect(session.clone(), sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let outcome = async {
        let facts = test_data::read(session.clone(), &TableRef::new("dbo", "child")).await?;
        let settings = Settings {
            rows: 150,
            seed: 158,
            columns: test_data::guess(&facts),
        };
        let plan = Plan::new(&facts, &settings).map_err(kerno_core::Error::Config)?;
        test_data::insert(session.clone(), plan, |_| {}, Arc::default()).await
    }
    .await;
    let counted = one(&session, "SELECT COUNT(DISTINCT email) FROM dbo.child").await;
    let small = one(&session, "SELECT MIN(small) FROM dbo.child").await;
    session.close().await;
    exec::collect(admin.clone(), drop).await.unwrap();
    admin.close().await;
    let report = outcome.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(report.failed, None);
    assert_eq!(report.inserted, 150);
    assert_eq!(counted.as_deref(), Some("150"));
    assert!(small.is_some_and(|small| small.parse::<i32>().unwrap() >= 0));
}
