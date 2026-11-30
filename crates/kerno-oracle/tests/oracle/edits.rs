//! Pending edits on Oracle (K89, part O3, D-161), against `kerno-oracle`:
//! rows read as the table view reads them, written back by every kind of
//! key (`RAW(16)`, composite, `NUMBER`, `DATE`, `TIMESTAMP WITH TIME ZONE`,
//! blank-padded `CHAR`), a table without a key through its `ROWID`, applied
//! atomically and rolled back, inside the user's transaction through a
//! savepoint, under hostile `NLS_*` settings, the server the judge.

use std::sync::Arc;

use super::common::*;
use kerno_core::browse::{Filter, Page, page_sql};
use kerno_core::schema::{ColumnGeneration, TableRef, TableStructure};
use kerno_core::sql::edits::{
    CellValue, RowChange, apply_edits, apply_edits_in_transaction, edit_identity, edit_statements,
};
use kerno_core::{Session, TxState, TypeKind};

/// The rows of `table` as the table view reads them, each value as the
/// pending edit gets it, by column name (the row locator included).
async fn read(
    session: &Arc<dyn Session>,
    table: &TableRef,
    structure: &TableStructure,
) -> Vec<Vec<(String, CellValue)>> {
    let identity = edit_identity(session.dialect(), structure).unwrap_or_default();
    let sql = page_sql(
        session.dialect(),
        &structure.columns,
        Page {
            table,
            filter: &Filter::default(),
            sort: None,
            identity: &identity,
            limit: 1000,
            offset: 0,
        },
    )
    .unwrap();
    let collected = collect(session, &sql).await;
    let result = &collected.results[0];
    let mut rows = Vec::new();
    for batch in &result.batches {
        for row in 0..batch.row_count() {
            rows.push(
                result
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(at, column)| {
                        let value = match batch.cell(row, at) {
                            None => CellValue::Null,
                            Some(bytes) if column.kind == TypeKind::Binary => {
                                CellValue::Bytes(bytes.to_vec())
                            }
                            Some(bytes) => CellValue::Text(String::from_utf8_lossy(bytes).into()),
                        };
                        (column.name.clone(), value)
                    })
                    .collect(),
            );
        }
    }
    rows
}

/// The key of `row` for an edit.
fn key(row: &[(String, CellValue)], identity: &[String]) -> Vec<(String, CellValue)> {
    identity
        .iter()
        .map(|name| {
            row.iter()
                .find(|(column, _)| column == name)
                .cloned()
                .unwrap_or_else(|| panic!("{name} was not read"))
        })
        .collect()
}

/// Every kind of key: each row's value changed through its key read as the
/// table view reads it, all at once in one transaction; a batch whose last
/// statement matches nothing changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edits_by_every_kind_of_key_apply_atomically_and_roll_back() {
    if !ready() {
        return;
    }
    let tables = [
        (
            "KERNO_TEST_K_RAW",
            "CREATE TABLE kerno_test.kerno_test_k_raw (id RAW(16) PRIMARY KEY, v VARCHAR2(20))",
            "INSERT INTO kerno_test.kerno_test_k_raw SELECT SYS_GUID(), 'v' || LEVEL FROM dual CONNECT BY LEVEL <= 3",
        ),
        (
            "KERNO_TEST_K_PAIR",
            "CREATE TABLE kerno_test.kerno_test_k_pair (n NUMBER(10,2), d DATE, v VARCHAR2(20), \
             PRIMARY KEY (n, d))",
            "INSERT INTO kerno_test.kerno_test_k_pair SELECT LEVEL + 0.25, \
             DATE '2024-02-29' + LEVEL + 13 / 24 + 37 / 1440 + 42 / 86400, 'v' FROM dual CONNECT BY LEVEL <= 3",
        ),
        // A zoned timestamp cannot be a key in Oracle (ORA-02329): it is
        // matched as a value of a table found by its ROWID.
        (
            "KERNO_TEST_K_TZ",
            "CREATE TABLE kerno_test.kerno_test_k_tz (t TIMESTAMP(9) WITH TIME ZONE, v VARCHAR2(20))",
            "INSERT ALL INTO kerno_test.kerno_test_k_tz VALUES (TIMESTAMP '2024-02-29 13:37:42.123456789 +02:00', 'v') \
             INTO kerno_test.kerno_test_k_tz VALUES (TIMESTAMP '2024-07-01 12:00:00 Europe/Paris', 'v') \
             INTO kerno_test.kerno_test_k_tz VALUES (TIMESTAMP '1999-12-31 23:59:59 -05:30', 'v') SELECT * FROM dual",
        ),
        (
            "KERNO_TEST_K_CHAR",
            "CREATE TABLE kerno_test.kerno_test_k_char (c CHAR(5) PRIMARY KEY, v VARCHAR2(20))",
            "INSERT ALL INTO kerno_test.kerno_test_k_char VALUES ('abc', 'v') \
             INTO kerno_test.kerno_test_k_char VALUES ('é', 'v') SELECT * FROM dual",
        ),
    ];
    let cleanup: Vec<String> = tables
        .iter()
        .map(|(name, _, _)| format!("DROP TABLE IF EXISTS kerno_test.{name} PURGE"))
        .collect();
    let cleanup: Vec<&str> = cleanup.iter().map(String::as_str).collect();
    let mut setup = Vec::new();
    for (_, create, insert) in &tables {
        setup.push(*create);
        setup.push(*insert);
    }
    let _scratch = Scratch::new(&cleanup, &setup);
    let session = open().await;
    for (name, _, _) in tables {
        let table = TableRef::new("KERNO_TEST", name);
        let structure = session.table_structure(&table).await.unwrap();
        let identity = edit_identity(session.dialect(), &structure).unwrap();
        let rows = read(&session, &table, &structure).await;
        assert!(rows.len() >= 2, "{name}");
        let changes: Vec<RowChange> = rows
            .iter()
            .map(|row| RowChange::Update {
                key: key(row, &identity),
                set: vec![("V".into(), CellValue::Text("changed".into()))],
            })
            .collect();
        let statements =
            edit_statements(session.dialect(), &table, &structure.columns, &changes).unwrap();
        // One that matches nothing after the good ones: nothing is kept.
        let mut failing = statements.clone();
        failing.push(format!(
            "UPDATE kerno_test.{name} SET v = 'never' WHERE 1 = 0"
        ));
        let failure = apply_edits(&session, &failing).await.unwrap_err();
        assert_eq!(
            failure.statement,
            Some(statements.len()),
            "{name}: {failure}"
        );
        let changed =
            format!("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.{name} WHERE v = 'changed'");
        assert_eq!(seen(&changed).as_deref(), Some("0"), "{name}: rolled back");
        apply_edits(&session, &statements)
            .await
            .unwrap_or_else(|failure| panic!("{name}: {failure}\n{statements:#?}"));
        assert_eq!(
            seen(&changed),
            Some(rows.len().to_string()),
            "{name}: every row matched by its key\n{statements:#?}"
        );
        assert_eq!(session.tx_state(), TxState::Idle);
    }
    // A CHAR key matches as Oracle compares it, blank-padded both ways.
    assert_eq!(
        seen("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.kerno_test_k_char WHERE c = 'abc'")
            .as_deref(),
        Some("1")
    );
    session.close().await;
}

/// A table without a key: its rows found by their `ROWID` and the values
/// they were read with; one another session changed since is matched by
/// nothing, and the apply says so. `''` written is NULL, as Oracle stores
/// it; an insert of nothing gives every column its default; identity and
/// virtual columns are said generated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_table_without_a_key_is_edited_through_its_rowid() {
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &["DROP TABLE IF EXISTS kerno_test.kerno_test_k_none PURGE"],
        &[
            "CREATE TABLE kerno_test.kerno_test_k_none (a VARCHAR2(10), n NUMBER, j JSON, \
             id NUMBER GENERATED ALWAYS AS IDENTITY, twice NUMBER AS (n * 2), \
             d VARCHAR2(10) DEFAULT 'dflt')",
            "INSERT INTO kerno_test.kerno_test_k_none (a, n, j) VALUES ('x', 1, JSON('{\"b\":1,\"a\":2}'))",
            "INSERT INTO kerno_test.kerno_test_k_none (a, n, j) VALUES ('x', 1, JSON('{}'))",
        ],
    );
    let session = open().await;
    let table = TableRef::new("KERNO_TEST", "KERNO_TEST_K_NONE");
    let structure = session.table_structure(&table).await.unwrap();
    let column = |name: &str| structure.columns.iter().find(|c| c.name == name).unwrap();
    assert_eq!(
        column("ID").generation,
        Some(ColumnGeneration::IdentityAlways)
    );
    assert_eq!(
        column("TWICE").generation,
        Some(ColumnGeneration::Virtual("\"N\"*2".into()))
    );
    let identity = edit_identity(session.dialect(), &structure).unwrap();
    assert_eq!(identity, ["ROWID", "A", "N", "ID", "TWICE", "D"]);
    let rows = read(&session, &table, &structure).await;
    assert_eq!(rows.len(), 2);
    // JSON as the server keeps it (`JSON_SERIALIZE`), its keys' order kept.
    assert!(
        rows.iter()
            .any(|row| row.contains(&("J".into(), CellValue::Text("{\"b\":1,\"a\":2}".into())))),
        "{rows:?}"
    );
    // Two rows equal in every compared value: each found by its ROWID.
    let update = RowChange::Update {
        key: key(&rows[0], &identity),
        set: vec![("A".into(), CellValue::Text(String::new()))],
    };
    let statements = edit_statements(
        session.dialect(),
        &table,
        &structure.columns,
        std::slice::from_ref(&update),
    )
    .unwrap();
    assert!(
        statements[0].contains("SET A = NULL WHERE ROWID = '"),
        "{statements:?}"
    );
    apply_edits(&session, &statements).await.unwrap();
    assert_eq!(
        seen("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.kerno_test_k_none WHERE a IS NULL")
            .as_deref(),
        Some("1")
    );
    // The other row, changed by another session since it was read: no
    // statement matches it.
    let other = system();
    other
        .execute(
            "UPDATE kerno_test.kerno_test_k_none SET n = 5 WHERE a = 'x'",
            &[],
        )
        .unwrap();
    other.commit().unwrap();
    let stale = RowChange::Update {
        key: key(&rows[1], &identity),
        set: vec![("A".into(), CellValue::Text("y".into()))],
    };
    let statements =
        edit_statements(session.dialect(), &table, &structure.columns, &[stale]).unwrap();
    let failure = apply_edits(&session, &statements).await.unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("modified or deleted by someone else"),
        "{failure}"
    );
    // An insert of nothing: every column its default.
    let insert = edit_statements(
        session.dialect(),
        &table,
        &structure.columns,
        &[RowChange::Insert { values: Vec::new() }],
    )
    .unwrap();
    apply_edits(&session, &insert).await.unwrap();
    assert_eq!(
        seen("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.kerno_test_k_none WHERE d = 'dflt' AND a IS NULL AND n IS NULL").as_deref(),
        Some("1")
    );
    session.close().await;
}

/// Inside the user's transaction an apply goes through a savepoint (Oracle
/// has `SAVEPOINT` and `ROLLBACK TO`, no `RELEASE`): a failure takes back the
/// apply only, the work before it kept, nothing committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_apply_in_the_users_transaction_goes_back_to_its_savepoint() {
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &["DROP TABLE IF EXISTS kerno_test.kerno_test_k_save PURGE"],
        &[
            "CREATE TABLE kerno_test.kerno_test_k_save (id NUMBER PRIMARY KEY, v VARCHAR2(10))",
            "INSERT INTO kerno_test.kerno_test_k_save VALUES (1, 'a')",
        ],
    );
    let session = open().await;
    collect(&session, session.dialect().begin_sql()).await;
    collect(
        &session,
        "INSERT INTO kerno_test.kerno_test_k_save VALUES (2, 'before')",
    )
    .await;
    let good = "UPDATE kerno_test.kerno_test_k_save SET v = 'b' WHERE id = 1".to_string();
    let bad = "UPDATE kerno_test.kerno_test_k_save SET v = 'c' WHERE id = 99".to_string();
    let failure = apply_edits_in_transaction(&session, &[good.clone(), bad])
        .await
        .unwrap_err();
    assert_eq!(failure.statement, Some(1));
    assert_eq!(session.tx_state(), TxState::Open);
    assert_eq!(
        rows(
            &session,
            "SELECT id, v FROM kerno_test.kerno_test_k_save ORDER BY id"
        )
        .await,
        [
            vec![Some("1".into()), Some("a".into())],
            vec![Some("2".into()), Some("before".into())],
        ]
    );
    apply_edits_in_transaction(&session, &[good]).await.unwrap();
    assert_eq!(
        seen("SELECT v FROM kerno_test.kerno_test_k_save WHERE id = 1").as_deref(),
        Some("a")
    );
    collect(&session, "COMMIT").await;
    assert_eq!(
        seen("SELECT v FROM kerno_test.kerno_test_k_save WHERE id = 1").as_deref(),
        Some("b")
    );
    session.close().await;
}

/// The literals Kerno writes mean the same under any `NLS_*` setting: with
/// a session set to a German calendar day-month order, a decimal comma, a
/// Persian calendar's neighbour settings and odd timestamp masks, every value
/// written lands as written, read back from a session with Oracle's
/// defaults by explicit masks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn literals_mean_the_same_under_hostile_nls_settings() {
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &["DROP TABLE IF EXISTS kerno_test.kerno_test_k_nls PURGE"],
        &[
            "CREATE TABLE kerno_test.kerno_test_k_nls (id NUMBER PRIMARY KEY, n NUMBER(20,6), \
           f BINARY_DOUBLE, g BINARY_FLOAT, d DATE, t TIMESTAMP(9), tz TIMESTAMP(9) WITH TIME ZONE, \
           ltz TIMESTAMP(6) WITH LOCAL TIME ZONE, ym INTERVAL YEAR(4) TO MONTH, \
           ds INTERVAL DAY(3) TO SECOND(9), r RAW(16), s VARCHAR2(40), ns NVARCHAR2(40), b BOOLEAN)",
        ],
    );
    let session = open().await;
    for setting in [
        "ALTER SESSION SET NLS_LANGUAGE = 'GERMAN'",
        "ALTER SESSION SET NLS_TERRITORY = 'GERMANY'",
        "ALTER SESSION SET NLS_NUMERIC_CHARACTERS = ',.'",
        "ALTER SESSION SET NLS_DATE_FORMAT = 'DD.MM.RR HH:MI'",
        "ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'DD/MON/RR HH.MI.SSXFF AM'",
        "ALTER SESSION SET NLS_TIMESTAMP_TZ_FORMAT = 'MM-DD-YYYY TZH HH24'",
        "ALTER SESSION SET NLS_CALENDAR = 'Persian'",
        "ALTER SESSION SET TIME_ZONE = '+09:00'",
    ] {
        collect(&session, setting).await;
    }
    let table = TableRef::new("KERNO_TEST", "KERNO_TEST_K_NLS");
    let structure = session.table_structure(&table).await.unwrap();
    let text = |value: &str| CellValue::Text(value.into());
    let values = vec![
        ("ID".to_string(), text("1")),
        ("N".into(), text("-12345.678901")),
        ("F".into(), text("0.1")),
        ("G".into(), text("-Inf")),
        ("D".into(), text("2024-02-29 13:37:42")),
        ("T".into(), text("-0001-12-31 23:59:59.123456789")),
        ("TZ".into(), text("2024-07-01 12:00:00.5 EUROPE/PARIS")),
        ("LTZ".into(), text("2024-02-29 11:37:42 UTC")),
        ("YM".into(), text("-01-02")),
        ("DS".into(), text("+03 04:05:06.789000001")),
        ("R".into(), CellValue::Bytes(vec![0xde, 0xad, 0xbe, 0xef])),
        ("S".into(), text("it's")),
        ("NS".into(), text("é€😀\\")),
        ("B".into(), text("true")),
    ];
    let statements = edit_statements(
        session.dialect(),
        &table,
        &structure.columns,
        &[RowChange::Insert { values }],
    )
    .unwrap();
    apply_edits(&session, &statements)
        .await
        .unwrap_or_else(|failure| panic!("{failure}\n{statements:?}"));
    let got = seen(
        "SELECT TO_CHAR(n, 'FM999999999990.000000', 'NLS_NUMERIC_CHARACTERS=''.,''') || '|' || \
                TO_CHAR(f) || '|' || TO_CHAR(g) || '|' || \
                TO_CHAR(d, 'YYYY-MM-DD HH24:MI:SS', 'NLS_CALENDAR=GREGORIAN') || '|' || \
                TO_CHAR(t, 'SYYYY-MM-DD HH24:MI:SS.FF9') || '|' || \
                TO_CHAR(tz, 'YYYY-MM-DD HH24:MI:SS.FF3 TZR') || '|' || \
                TO_CHAR(SYS_EXTRACT_UTC(ltz), 'YYYY-MM-DD HH24:MI:SS') || '|' || \
                TO_CHAR(ym) || '|' || TO_CHAR(ds) || '|' || RAWTOHEX(r) || '|' || s || '|' || \
                ASCIISTR(ns) || '|' || CASE WHEN b THEN 'T' ELSE 'F' END \
         FROM kerno_test.kerno_test_k_nls WHERE id = 1",
    )
    .unwrap();
    assert_eq!(
        got,
        // 0.1 as a binary double is 0.1000000000000000055…: `TO_CHAR`
        // writes it so, as it does any double read from `0.1`.
        "-12345.678901|1.0000000000000001E-001|-Inf|2024-02-29 13:37:42|\
         -0001-12-31 23:59:59.123456789|2024-07-01 12:00:00.500 EUROPE/PARIS|\
         2024-02-29 11:37:42|-0001-02|+003 04:05:06.789000001|DEADBEEF|it's|\
         \\00E9\\20AC\\D83D\\DE00\\005C|T",
        "{statements:?}"
    );
    session.close().await;
}
