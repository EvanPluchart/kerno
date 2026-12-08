//! Copying tables with their data to another connection (CLAUDE.md §4 J13,
//! DBeaver #17767): the copy itself across PostgreSQL, MySQL and MariaDB
//! (here, where both drivers are), and the wizard end to end.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use kerno_core::transfer::{
    self, IfExists, TableStatus, TableTransfer, TransferEvent, TransferMode, TransferPlan,
    TransferReport,
};
use kerno_core::{Driver as _, Session};

use super::tool_wizards::paints;
use super::*;
use crate::navigator::actions::ToolEntry;
use crate::transfer_dialog::{self, TransferDialog};

// The copy, without the window ----------------------------------------------

/// Runs `work` on a runtime of its own, as the app's bridge does.
fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(work)
}

async fn session(engine: Engine) -> Arc<dyn Session> {
    let params = testing::params(engine);
    match engine {
        Engine::Postgres => kerno_postgres::PostgresDriver.connect(&params).await,
        Engine::MySql | Engine::MariaDb => kerno_mysql::MysqlDriver.connect(&params).await,
        Engine::SqlServer => kerno_mssql::MssqlDriver.connect(&params).await,
        kerno_core::Engine::Sqlite | kerno_core::Engine::Oracle | kerno_core::Engine::Redis => {
            unreachable!("these tests run on PostgreSQL, MySQL, MariaDB and SQL Server")
        }
    }
    .expect("the test server")
}

/// A session of the SQL Server test server opened on `database` (D-157:
/// a session per database).
async fn mssql_on(database: &str) -> Arc<dyn Session> {
    let mut params = testing::params(Engine::SqlServer);
    params.database = Some(database.into());
    kerno_mssql::MssqlDriver
        .connect(&params)
        .await
        .expect("the test server")
}

/// Every row `sql` returns on `session`.
async fn rows(session: &Arc<dyn Session>, sql: &str) -> Vec<Vec<Option<String>>> {
    kerno_core::exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .results
        .last()
        .map(|result| result.rows())
        .unwrap_or_default()
}

/// The default plan for `tables` of `source`, into `schema` of `target`.
async fn plan_for(
    source: &Arc<dyn Session>,
    target: &Arc<dyn Session>,
    tables: &[TableRef],
    schema: &str,
) -> TransferPlan {
    let mut transfers = Vec::new();
    for table in tables {
        let structure = source.table_structure(table).await.unwrap();
        transfers.push(
            TableTransfer::new(source.engine(), target.engine(), table.clone(), &structure)
                .for_target(target.dialect()),
        );
    }
    TransferPlan::new(transfers, schema)
}

/// Copies `plan` and says how fast it went, in rows per second.
async fn copy(
    source: &Arc<dyn Session>,
    target: &Arc<dyn Session>,
    plan: TransferPlan,
    cancel: Arc<AtomicBool>,
    progress: impl Fn(TransferEvent) + Send + Sync + 'static,
) -> TransferReport {
    transfer::run(source.clone(), target.clone(), plan, progress, cancel)
        .await
        .expect("the copy starts")
}

fn rate(report: &TransferReport) -> f64 {
    let table = &report.tables[0];
    table.written as f64 / table.elapsed.as_secs_f64()
}

const PG_TYPES: &str = "kerno_test_transfer_types";

/// A PostgreSQL table with one column per mapped type, a row of values and
/// a row of NULLs.
fn typed_source() -> Scratch {
    Scratch::new(
        Engine::Postgres,
        &[&format!("DROP SCHEMA IF EXISTS {PG_TYPES} CASCADE")],
        &[
            &format!("CREATE SCHEMA {PG_TYPES}"),
            &format!("CREATE TYPE {PG_TYPES}.mood AS ENUM ('sad', 'happy')"),
            &format!(
                "CREATE TABLE {PG_TYPES}.typed (
                    id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                    c_smallint smallint, c_integer integer, c_bigint bigint,
                    c_numeric numeric(12,3), c_real real, c_double double precision,
                    c_bool boolean, c_varchar varchar(40), c_char char(4), c_text text,
                    c_bytea bytea, c_date date, c_time time, c_ts timestamp,
                    c_tstz timestamptz, c_uuid uuid, c_json jsonb,
                    c_enum {PG_TYPES}.mood, c_bit bit(4))"
            ),
            &format!(
                "INSERT INTO {PG_TYPES}.typed (c_smallint, c_integer, c_bigint, c_numeric, \
                 c_real, c_double, c_bool, c_varchar, c_char, c_text, c_bytea, c_date, c_time, \
                 c_ts, c_tstz, c_uuid, c_json, c_enum, c_bit) VALUES (-12, 2147483647, \
                 -9223372036854775808, 12345.678, 1.5, 2.25, true, 'it''s \"quoted\" \\ back', \
                 'ab', E'line1\\nline2 café', '\\xdeadbeef00', '2024-02-29', '13:37:42.123456', \
                 '2024-02-29 13:37:42.123456', '2024-02-29 13:37:42.123456+02', \
                 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '{{\"a\": 1, \"b\": [true, null]}}', \
                 'happy', B'1010')"
            ),
            &format!("INSERT INTO {PG_TYPES}.typed DEFAULT VALUES"),
        ],
    )
}

/// DBeaver #17767: every mapped PostgreSQL type, and NULLs, reach MySQL,
/// MariaDB and PostgreSQL with their values.
#[test]
fn postgres_types_and_nulls_are_copied_to_mysql_mariadb_and_postgres() {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let _source = typed_source();
    let table = TableRef::new(PG_TYPES, "typed");
    for (engine, target_schema) in [
        (Engine::MySql, "kerno_test_transfer_my"),
        (Engine::MariaDb, "kerno_test_transfer_maria"),
    ] {
        if !testing::available(engine) {
            continue;
        }
        let _target = Scratch::new(
            engine,
            &[&format!("DROP DATABASE IF EXISTS {target_schema}")],
            &[&format!("CREATE DATABASE {target_schema}")],
        );
        let table = table.clone();
        block_on(async move {
            let (source, target) = (session(Engine::Postgres).await, session(engine).await);
            let plan = plan_for(&source, &target, &[table], target_schema).await;
            assert_eq!(plan.problems(), Vec::<String>::new());
            let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            assert_eq!(report.written(), 2);
            let read = rows(
                &target,
                &format!(
                    "SELECT id, c_smallint, c_integer, c_bigint, c_numeric, c_real, c_double, \
                     c_bool, c_varchar, c_char, c_text, HEX(c_bytea), c_date, c_time, c_ts, \
                     c_tstz, c_uuid, JSON_EXTRACT(c_json, '$.b[0]'), c_enum, BIN(c_bit) \
                     FROM {target_schema}.typed ORDER BY id"
                ),
            )
            .await;
            let expected: Vec<Option<String>> = [
                "1",
                "-12",
                "2147483647",
                "-9223372036854775808",
                "12345.678",
                "1.5",
                "2.25",
                "1",
                "it's \"quoted\" \\ back",
                "ab",
                "line1\nline2 café",
                "DEADBEEF00",
                "2024-02-29",
                "13:37:42.123456",
                "2024-02-29 13:37:42.123456",
                // Converted to UTC.
                "2024-02-29 11:37:42.123456",
                "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
                "true",
                "happy",
                "1010",
            ]
            .iter()
            .map(|value| Some(value.to_string()))
            .collect();
            assert_eq!(read[0], expected, "{engine:?}");
            assert_eq!(read[1][0].as_deref(), Some("2"));
            assert!(
                read[1][1..].iter().all(Option::is_none),
                "{engine:?}: {:?}",
                read[1]
            );
            source.close().await;
            target.close().await;
        });
    }

    // PostgreSQL to PostgreSQL: the same rows, types kept, and the identity
    // goes on after the copied ids.
    let _target = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_transfer_pg CASCADE"],
        &["CREATE SCHEMA kerno_test_transfer_pg"],
    );
    block_on(async move {
        let (source, target) = (
            session(Engine::Postgres).await,
            session(Engine::Postgres).await,
        );
        let plan = plan_for(&source, &target, &[table], "kerno_test_transfer_pg").await;
        let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let differ = rows(
            &target,
            &format!(
                "SELECT count(*) FROM (SELECT * FROM {PG_TYPES}.typed EXCEPT ALL \
                 SELECT * FROM kerno_test_transfer_pg.typed) d"
            ),
        )
        .await;
        assert_eq!(differ[0][0].as_deref(), Some("0"));
        let next = rows(
            &target,
            "INSERT INTO kerno_test_transfer_pg.typed (c_text) VALUES ('next') RETURNING id",
        )
        .await;
        assert_eq!(next[0][0].as_deref(), Some("3"));
        source.close().await;
        target.close().await;
    });
}

const MY_TYPES: &str = "kerno_test_transfer_mysrc";

/// DBeaver #17767: every mapped MySQL type, and NULLs, reach PostgreSQL.
#[test]
fn mysql_types_and_nulls_are_copied_to_postgres() {
    if !testing::available(Engine::MySql) || !testing::available(Engine::Postgres) {
        return;
    }
    let _source = Scratch::new(
        Engine::MySql,
        &[&format!("DROP DATABASE IF EXISTS {MY_TYPES}")],
        &[
            &format!("CREATE DATABASE {MY_TYPES}"),
            &format!(
                "CREATE TABLE {MY_TYPES}.typed (
                    id int AUTO_INCREMENT PRIMARY KEY, c_tiny tinyint, c_bool tinyint(1),
                    c_small smallint unsigned, c_medium mediumint, c_int int unsigned,
                    c_big bigint unsigned, c_dec decimal(10,2), c_float float, c_double double,
                    c_bit bit(4), c_char char(3), c_varchar varchar(50), c_text mediumtext,
                    c_bin varbinary(8), c_blob blob, c_date date, c_time time(3),
                    c_dt datetime(6), c_ts timestamp NULL, c_json json,
                    c_enum enum('a','bb'), c_set set('x','y'), c_year year)"
            ),
            &format!(
                "INSERT INTO {MY_TYPES}.typed (c_tiny, c_bool, c_small, c_medium, c_int, c_big, \
                 c_dec, c_float, c_double, c_bit, c_char, c_varchar, c_text, c_bin, c_blob, \
                 c_date, c_time, c_dt, c_ts, c_json, c_enum, c_set, c_year) VALUES (-5, 1, \
                 65535, -8388608, 4294967295, 18446744073709551615, 12.34, 1.5, 2.25, b'1010', \
                 'ab', 'it''s a \\\\ x', 'multi\\nline é', X'0001ff', X'deadbeef', '2024-02-29', \
                 '13:37:42.123', '2024-02-29 13:37:42.123456', '2024-02-29 13:37:42', \
                 '{{\"a\": 1}}', 'bb', 'x,y', 2024)"
            ),
            &format!("INSERT INTO {MY_TYPES}.typed () VALUES ()"),
        ],
    );
    let _target = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_transfer_frommy CASCADE"],
        &["CREATE SCHEMA kerno_test_transfer_frommy"],
    );
    block_on(async {
        let (source, target) = (
            session(Engine::MySql).await,
            session(Engine::Postgres).await,
        );
        let table = TableRef::new(MY_TYPES, "typed");
        let plan = plan_for(&source, &target, &[table], "kerno_test_transfer_frommy").await;
        assert_eq!(plan.problems(), Vec::<String>::new());
        let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let read = rows(
            &target,
            "SELECT id::text, c_tiny::text, c_bool::text, c_small::text, c_medium::text, \
             c_int::text, c_big::text, c_dec::text, c_float::text, c_double::text, \
             c_bit::text, rtrim(c_char), c_varchar, c_text, encode(c_bin, 'hex'), \
             encode(c_blob, 'hex'), c_date::text, c_time::text, c_dt::text, c_ts::text, \
             c_json->>'a', c_enum, c_set, c_year::text \
             FROM kerno_test_transfer_frommy.typed ORDER BY id",
        )
        .await;
        let expected: Vec<Option<String>> = [
            "1",
            "-5",
            "true",
            "65535",
            "-8388608",
            "4294967295",
            "18446744073709551615",
            "12.34",
            "1.5",
            "2.25",
            "1010",
            "ab",
            "it's a \\ x",
            "multi\nline é",
            "0001ff",
            "deadbeef",
            "2024-02-29",
            "13:37:42.123",
            "2024-02-29 13:37:42.123456",
            "2024-02-29 13:37:42",
            "1",
            "bb",
            "x,y",
            "2024",
        ]
        .iter()
        .map(|value| Some(value.to_string()))
        .collect();
        assert_eq!(read[0], expected);
        assert_eq!(read[1][0].as_deref(), Some("2"));
        assert!(read[1][1..].iter().all(Option::is_none), "{:?}", read[1]);
        source.close().await;
        target.close().await;
    });
}

const PG_BIG: &str = "kerno_test_transfer_big";

fn big_source() -> Scratch {
    Scratch::new(
        Engine::Postgres,
        &[&format!("DROP SCHEMA IF EXISTS {PG_BIG} CASCADE")],
        &[
            &format!("CREATE SCHEMA {PG_BIG}"),
            &format!(
                "CREATE TABLE {PG_BIG}.lines (id integer PRIMARY KEY, label text, \
                 amount numeric(10,2), at timestamp)"
            ),
            &format!(
                "INSERT INTO {PG_BIG}.lines SELECT n, 'line ' || n, n / 100.0, \
                 timestamp '2024-01-01' + n * interval '1 minute' \
                 FROM generate_series(1, 50000) AS n"
            ),
        ],
    )
}

/// 50,000 rows in batches of 1,000, to every engine; the rates are
/// printed (`--nocapture`).
#[test]
fn fifty_thousand_rows_are_copied_in_batches_to_every_engine() {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let _source = big_source();
    let table = TableRef::new(PG_BIG, "lines");
    let targets = [
        (Engine::Postgres, "kerno_test_transfer_bigpg"),
        (Engine::MySql, "kerno_test_transfer_bigmy"),
        (Engine::MariaDb, "kerno_test_transfer_bigmaria"),
    ];
    for (engine, schema) in targets {
        if !testing::available(engine) {
            continue;
        }
        let _target = match engine {
            Engine::Postgres => Scratch::new(
                engine,
                &[&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")],
                &[&format!("CREATE SCHEMA {schema}")],
            ),
            _ => Scratch::new(
                engine,
                &[&format!("DROP DATABASE IF EXISTS {schema}")],
                &[&format!("CREATE DATABASE {schema}")],
            ),
        };
        let table = table.clone();
        block_on(async move {
            let (source, target) = (session(Engine::Postgres).await, session(engine).await);
            let plan = plan_for(&source, &target, &[table], schema).await;
            let batches = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let counted = batches.clone();
            let report = copy(&source, &target, plan, Arc::default(), move |event| {
                if matches!(event, TransferEvent::Rows { .. }) {
                    counted.fetch_add(1, Ordering::Relaxed);
                }
            })
            .await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            assert_eq!(report.tables[0].written, 50_000);
            assert_eq!(batches.load(Ordering::Relaxed), 50);
            let check = rows(
                &target,
                &format!("SELECT COUNT(*), SUM(id) FROM {schema}.lines"),
            )
            .await;
            assert_eq!(check[0][0].as_deref(), Some("50000"));
            assert_eq!(check[0][1].as_deref(), Some("1250025000"));
            eprintln!(
                "PostgreSQL → {}: 50,000 rows in {:.2} s, {:.0} rows/s",
                engine.label(),
                report.tables[0].elapsed.as_secs_f64(),
                rate(&report)
            );
            source.close().await;
            target.close().await;
        });
    }

    // MySQL to PostgreSQL, 50,000 rows made by a cross join of digits.
    if !testing::available(Engine::MySql) {
        return;
    }
    let digits = "(SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
                  UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
                  UNION ALL SELECT 8 UNION ALL SELECT 9)";
    let _source = Scratch::new(
        Engine::MySql,
        &["DROP DATABASE IF EXISTS kerno_test_transfer_bigsrc"],
        &[
            "CREATE DATABASE kerno_test_transfer_bigsrc",
            "CREATE TABLE kerno_test_transfer_bigsrc.lines (id int PRIMARY KEY, \
             label varchar(40), amount decimal(10,2))",
            &format!(
                "INSERT INTO kerno_test_transfer_bigsrc.lines SELECT id, CONCAT('line ', id), \
                 id / 100 FROM (SELECT 1 + a.n + b.n * 10 + c.n * 100 + d.n * 1000 + \
                 e.n * 10000 AS id FROM {digits} a, {digits} b, {digits} c, {digits} d, \
                 {digits} e WHERE e.n < 5) ids"
            ),
        ],
    );
    let _target = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_transfer_bigfrommy CASCADE"],
        &["CREATE SCHEMA kerno_test_transfer_bigfrommy"],
    );
    block_on(async {
        let (source, target) = (
            session(Engine::MySql).await,
            session(Engine::Postgres).await,
        );
        let table = TableRef::new("kerno_test_transfer_bigsrc", "lines");
        let plan = plan_for(&source, &target, &[table], "kerno_test_transfer_bigfrommy").await;
        let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let check = rows(
            &target,
            "SELECT COUNT(*), SUM(id) FROM kerno_test_transfer_bigfrommy.lines",
        )
        .await;
        assert_eq!(check[0][0].as_deref(), Some("50000"));
        assert_eq!(check[0][1].as_deref(), Some("1250025000"));
        eprintln!(
            "MySQL → PostgreSQL: 50,000 rows in {:.2} s, {:.0} rows/s",
            report.tables[0].elapsed.as_secs_f64(),
            rate(&report)
        );
        source.close().await;
        target.close().await;
    });
}

/// A cancel stops between two batches: what was written stays, nothing
/// more is, and the target session is left out of any transaction.
#[test]
fn a_cancel_stops_the_copy_between_two_batches() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::MySql) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_transfer_cancel CASCADE"],
        &[
            "CREATE SCHEMA kerno_test_transfer_cancel",
            "CREATE TABLE kerno_test_transfer_cancel.lines AS \
             SELECT n AS id, 'line ' || n AS label FROM generate_series(1, 50000) AS n",
        ],
    );
    let _target = Scratch::new(
        Engine::MySql,
        &["DROP DATABASE IF EXISTS kerno_test_transfer_cancelmy"],
        &["CREATE DATABASE kerno_test_transfer_cancelmy"],
    );
    block_on(async {
        let (source, target) = (
            session(Engine::Postgres).await,
            session(Engine::MySql).await,
        );
        let table = TableRef::new("kerno_test_transfer_cancel", "lines");
        let plan = plan_for(&source, &target, &[table], "kerno_test_transfer_cancelmy").await;
        let cancel = Arc::new(AtomicBool::new(false));
        let asked = cancel.clone();
        // Cancelled once the first batch is written.
        let report = copy(&source, &target, plan, cancel, move |event| {
            if matches!(event, TransferEvent::Rows { .. }) {
                asked.store(true, Ordering::Release);
            }
        })
        .await;
        let table = &report.tables[0];
        assert_eq!(table.status, TableStatus::Cancelled, "{}", report.text());
        assert_eq!(table.written, 1_000);
        let count = rows(
            &target,
            "SELECT COUNT(*) FROM kerno_test_transfer_cancelmy.lines",
        )
        .await;
        assert_eq!(count[0][0].as_deref(), Some("1000"));
        assert_eq!(target.tx_state(), kerno_core::TxState::Idle);
        source.close().await;
        target.close().await;
    });
}

/// Append adds rows to a table that exists; a batch the target refuses is
/// rolled back whole, the batches before it stay, and the report gives the
/// error and the batch's first row.
#[test]
fn append_adds_rows_and_a_failing_batch_is_rolled_back() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::MySql) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_transfer_append CASCADE"],
        &[
            "CREATE SCHEMA kerno_test_transfer_append",
            "CREATE TABLE kerno_test_transfer_append.lines (id integer PRIMARY KEY, label text)",
            "INSERT INTO kerno_test_transfer_append.lines \
             SELECT n, 'line ' || n FROM generate_series(1, 5000) AS n",
        ],
    );
    let _target = Scratch::new(
        Engine::MySql,
        &["DROP DATABASE IF EXISTS kerno_test_transfer_appendmy"],
        &[
            "CREATE DATABASE kerno_test_transfer_appendmy",
            "CREATE TABLE kerno_test_transfer_appendmy.lines (id int PRIMARY KEY, \
             label varchar(40), note varchar(10) DEFAULT 'kept')",
            "CREATE TABLE kerno_test_transfer_appendmy.clash (id int PRIMARY KEY, \
             label varchar(40))",
            // Batch 3 (rows 2001 to 3000) holds an id that is there already.
            "INSERT INTO kerno_test_transfer_appendmy.clash VALUES (2500, 'there before')",
        ],
    );
    block_on(async {
        let (source, target) = (
            session(Engine::Postgres).await,
            session(Engine::MySql).await,
        );
        let table = TableRef::new("kerno_test_transfer_append", "lines");
        let mut plan = plan_for(
            &source,
            &target,
            std::slice::from_ref(&table),
            "kerno_test_transfer_appendmy",
        )
        .await;
        plan.mode = TransferMode::Append;
        let report = copy(&source, &target, plan.clone(), Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let check = rows(
            &target,
            "SELECT COUNT(*), MIN(note) FROM kerno_test_transfer_appendmy.lines",
        )
        .await;
        assert_eq!(check[0][0].as_deref(), Some("5000"));
        // Columns the copy does not write keep their default.
        assert_eq!(check[0][1].as_deref(), Some("kept"));

        plan.tables[0].target_name = "clash".into();
        let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
        let outcome = &report.tables[0];
        match &outcome.status {
            TableStatus::Failed { error, first_row } => {
                assert!(error.contains("Duplicate entry"), "{error}");
                assert_eq!(first_row.as_deref(), Some("(2001, 'line 2001')"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(outcome.written, 2_000);
        let check = rows(
            &target,
            "SELECT COUNT(*), MAX(id) FROM kerno_test_transfer_appendmy.clash",
        )
        .await;
        // Batches 1 and 2, and the row that was there: batch 3 left nothing.
        assert_eq!(check[0][0].as_deref(), Some("2001"));
        assert_eq!(check[0][1].as_deref(), Some("2500"));
        assert_eq!(target.tx_state(), kerno_core::TxState::Idle);

        // In Create mode a table that exists stops the copy, or is skipped.
        let mut create = plan_for(&source, &target, &[table], "kerno_test_transfer_appendmy").await;
        let report = copy(&source, &target, create.clone(), Arc::default(), |_| {}).await;
        assert!(matches!(
            report.tables[0].status,
            TableStatus::Failed { .. }
        ));
        create.if_exists = IfExists::Skip;
        let report = copy(&source, &target, create, Arc::default(), |_| {}).await;
        assert!(matches!(report.tables[0].status, TableStatus::Skipped(_)));
        assert_eq!(report.written(), 0);
        source.close().await;
        target.close().await;
    });
}

// The wizard -------------------------------------------------------------------

/// The app with two saved connections, the first connected: the source,
/// then the target.
fn two_connections(
    cx: &mut TestAppContext,
    source: ConnectionConfig,
    target: ConnectionConfig,
) -> Fixture {
    let storage = memory_storage();
    let ids = [
        storage.save_connection(None, &source).unwrap(),
        storage.save_connection(None, &target).unwrap(),
    ];
    let app = open(cx, storage);
    let secrets = cx.update(|cx| AppState::get(cx).secrets.clone());
    for id in &ids {
        kerno_core::secrets::save_secrets(secrets.as_ref(), id, &testing::secrets()).unwrap();
    }
    app.step(cx, |window, cx| {
        window.double_click(("connection", 0usize), cx)
    });
    app.wait_until(cx, "the source connection", |app, cx| {
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
    app
}

impl Fixture {
    /// Opens the copy of `tables` of the first connection's database, or
    /// of every table of `schema` when there are none.
    fn transfer_dialog(
        &self,
        cx: &mut TestAppContext,
        schema: Option<&str>,
        tables: Vec<TableRef>,
    ) -> Entity<TransferDialog> {
        let target = Target {
            schema: schema.map(str::to_string),
            ..self.target(cx, None)
        };
        let connections = self.connections.clone();
        self.step(cx, move |window, cx| {
            transfer_dialog::open(connections, target, tables, window, cx)
        })
        .expect("the copy dialog")
    }

    fn transfer_state(&self, cx: &mut TestAppContext, dialog: &Entity<TransferDialog>) -> String {
        cx.update(|cx| dialog.read(cx).state(cx))
    }

    fn wait_transfer(
        &self,
        cx: &mut TestAppContext,
        dialog: &Entity<TransferDialog>,
        start: &str,
    ) -> String {
        self.wait_until(
            cx,
            &format!("the copy dialog to show {start:?}"),
            |app, cx| app.transfer_state(cx, dialog).starts_with(start),
        );
        self.transfer_state(cx, dialog)
    }

    /// Waits until the dialog's state is `state`.
    fn wait_transfer_exactly(
        &self,
        cx: &mut TestAppContext,
        dialog: &Entity<TransferDialog>,
        state: &str,
    ) {
        self.wait_until(
            cx,
            &format!("the copy dialog to be at {state:?}"),
            |app, cx| app.transfer_state(cx, dialog) == state,
        );
    }

    /// The SQL the confirmation shows.
    fn confirmation_sql(&self, cx: &mut TestAppContext) -> String {
        self.step(cx, |window, _| {
            gpui_kit::base::test_support::texts(window)
                .into_iter()
                .map(|text| text.text().to_string())
                // The confirmation's: the wizard's own preview has no INSERT.
                .find(|text| text.starts_with("CREATE TABLE") && text.contains("INSERT INTO"))
                .unwrap_or_default()
        })
    }
}

/// D-168: in the list of connections to copy to, a connection AS SYSDBA
/// carries its role's badge, its label saying what the role means; the
/// source carries none. The Oracle row is not clicked (nothing connects as
/// SYS). Mutation: the row's `role_badge` call removed (no badge).
#[gpui_kit::test]
fn a_target_with_a_role_is_badged_in_the_list(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let mut admin = testing::config(Engine::Oracle);
    admin.options.insert("role".into(), "sysdba".into());
    let app = two_connections(cx, testing::config(Engine::Postgres), admin);
    let dialog = app.transfer_dialog(cx, None, vec![TableRef::new("shop", "customers")]);
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    assert!(app.has(cx, ("transfer-target", 1usize)));
    assert!(!app.has(cx, ("transfer-role", 0usize)), "the source");
    assert_eq!(
        app.label_of(cx, ("transfer-role", 1usize)),
        kerno_core::environment::role_note("SYSDBA")
    );
}

/// DBeaver #17767: the wizard end to end, PostgreSQL to MySQL; a column
/// without a MySQL counterpart blocks Start until it is skipped.
#[gpui_kit::test]
fn the_wizard_copies_tables_to_another_connection(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::MySql) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_ui_transfer_src CASCADE"],
        &[
            "CREATE SCHEMA kerno_ui_transfer_src",
            "CREATE TABLE kerno_ui_transfer_src.t (id integer PRIMARY KEY, name text, tags text[])",
            "INSERT INTO kerno_ui_transfer_src.t VALUES (1, 'a', '{x}'), (2, NULL, NULL), \
             (3, 'c', '{}')",
        ],
    );
    let _target = Scratch::new(
        Engine::MySql,
        &["DROP DATABASE IF EXISTS kerno_ui_transfer_dst"],
        &["CREATE DATABASE kerno_ui_transfer_dst"],
    );
    let app = two_connections(
        cx,
        testing::config(Engine::Postgres),
        testing::config(Engine::MySql),
    );
    let dialog = app.transfer_dialog(cx, None, vec![TableRef::new("kerno_ui_transfer_src", "t")]);
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    assert_eq!(
        app.transfer_state(cx, &dialog),
        "target: Choose the connection to copy to."
    );
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    app.replace_text(cx, "transfer-schema-field", "kerno_ui_transfer_dst");
    assert_eq!(app.transfer_state(cx, &dialog), "target");
    app.click(cx, "transfer-next");
    let blocked = app.wait_transfer(cx, &dialog, "mapping: t: `tags text[]`");
    assert_eq!(
        blocked,
        "mapping: t: `tags text[]` has no MySQL equivalent: skip the column or type a target type."
    );
    // Start does nothing while the column blocks it.
    app.click(cx, "transfer-start");
    assert!(!app.has(cx, "sql-confirm"));
    app.click(cx, ("transfer-skip", 2usize));
    assert_eq!(app.transfer_state(cx, &dialog), "mapping");
    app.click(cx, "transfer-start");
    let sql = app.confirmation_sql(cx);
    assert!(
        sql.starts_with("CREATE TABLE `kerno_ui_transfer_dst`.`t` (\n    `id` int NOT NULL,")
            && sql.contains("`name` longtext NULL")
            && !sql.contains("tags")
            && sql.contains("INSERT INTO `kerno_ui_transfer_dst`.`t` (`id`, `name`) VALUES (…)"),
        "{sql}"
    );
    // Nothing is written before the confirmation.
    assert_eq!(
        on_server(
            Engine::MySql,
            "SELECT COUNT(*) FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = 'kerno_ui_transfer_dst'"
        ),
        "0"
    );
    app.click(cx, "sql-confirm");
    let done = app.wait_transfer(cx, &dialog, "copied");
    assert!(done.contains("3 rows read, 3 written"), "{done}");
    let report = cx.update(|cx| dialog.read(cx).report()).expect("a report");
    assert_eq!(report.written(), 3);
    assert_eq!(report.tables[0].status, TableStatus::Copied);
    assert_eq!(
        on_server(
            Engine::MySql,
            "SELECT COUNT(*) FROM kerno_ui_transfer_dst.t"
        ),
        "3"
    );
    assert!(app.has(cx, "transfer-report"));
    app.click(cx, "transfer-copy-report");
    assert!(app.clipboard(cx).is_some_and(|text| {
        text.starts_with("kerno_ui_transfer_src.t → kerno_ui_transfer_dst.t: copied.")
    }));
}

/// A production target asks twice before anything is written; a read-only
/// one is refused before the mapping.
#[gpui_kit::test]
fn a_production_target_asks_twice_and_a_read_only_one_is_refused(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &[
            "DROP SCHEMA IF EXISTS kerno_ui_transfer_prod_src CASCADE",
            "DROP SCHEMA IF EXISTS kerno_ui_transfer_prod_dst CASCADE",
        ],
        &[
            "CREATE SCHEMA kerno_ui_transfer_prod_src",
            "CREATE SCHEMA kerno_ui_transfer_prod_dst",
            "CREATE TABLE kerno_ui_transfer_prod_src.t (id serial PRIMARY KEY, name text)",
            "INSERT INTO kerno_ui_transfer_prod_src.t (name) VALUES ('a'), ('b')",
        ],
    );
    let mut production = testing::config(Engine::Postgres);
    production.name = "prod copy".into();
    production.environment = kerno_core::environment::PRODUCTION.into();
    let app = two_connections(cx, testing::config(Engine::Postgres), production);
    // Opened on a schema: its tables are ticked.
    let dialog = app.transfer_dialog(cx, Some("kerno_ui_transfer_prod_src"), Vec::new());
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    app.replace_text(cx, "transfer-schema-field", "kerno_ui_transfer_prod_dst");
    app.click(cx, "transfer-next");
    app.wait_transfer_exactly(cx, &dialog, "mapping");
    app.click(cx, "transfer-start");
    assert!(app.has(cx, "sql-production"));
    // The first click arms, the second copies.
    app.click(cx, "sql-confirm");
    assert!(app.has(cx, "sql-confirm"));
    assert_eq!(
        on_server(
            Engine::Postgres,
            "SELECT count(*) FROM pg_tables WHERE schemaname = 'kerno_ui_transfer_prod_dst'"
        ),
        "0"
    );
    app.click(cx, "sql-confirm");
    app.wait_transfer(cx, &dialog, "copied");
    assert_eq!(
        on_server(
            Engine::Postgres,
            "SELECT string_agg(name, ',' ORDER BY id) FROM kerno_ui_transfer_prod_dst.t"
        ),
        "a,b"
    );
    app.click(cx, "transfer-close");

    // A read-only target: refused in step 2, the mapping never read.
    cx.update(|cx| {
        app.connections.update(cx, |connections, cx| {
            let id = connections.saved()[1].id.clone();
            connections.set_read_only(&id, true, cx)
        })
    });
    let dialog = app.transfer_dialog(
        cx,
        None,
        vec![TableRef::new("kerno_ui_transfer_prod_src", "t")],
    );
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    assert_eq!(
        app.transfer_state(cx, &dialog),
        "target: “prod copy” is a read-only connection: nothing can be written to it."
    );
    app.click(cx, "transfer-next");
    assert!(app.transfer_state(cx, &dialog).starts_with("target:"));
}

/// The entry points: Tools ▸ on a table and on a schema of the tree, and
/// the command palette's command.
#[gpui_kit::test]
fn copy_tables_opens_from_tools_and_from_the_palette(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let _scratch = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_ui_transfer_menu CASCADE"],
        &[
            "CREATE SCHEMA kerno_ui_transfer_menu",
            "CREATE TABLE kerno_ui_transfer_menu.a (n int)",
            "CREATE TABLE kerno_ui_transfer_menu.b (n int)",
        ],
    );
    let app = connected(cx, Engine::Postgres);
    let table = ["kerno", "kerno_ui_transfer_menu", "Tables", "a"];
    app.open_path(cx, &table);
    // A real right-click on the table, Tools ▸, the entry.
    let row = app.tree_row(cx, &table);
    app.right_click(cx, ("node", row), None);
    click_menu_entry(&app, cx, "Tools");
    click_menu_entry(&app, cx, "Copy tables to another connection…");
    assert!(app.has(cx, "transfer-dialog"));
    // The reading ends, then nothing blocks: a reading that failed is said
    // with its reason (the server's, under a loaded machine), not waited out.
    let blocked = |app: &Fixture, cx: &mut TestAppContext| {
        app.step(cx, |window, _| {
            let id = gpui_kit::ElementId::from("transfer-blocked");
            gpui_kit::base::test_support::texts(window)
                .into_iter()
                .find(|text| text.path().contains(&id))
                .map(|text| text.text().to_string())
        })
    };
    app.wait_until(cx, "the tables read", |app, cx| {
        blocked(app, cx).as_deref() != Some("Reading the tables…")
    });
    assert_eq!(blocked(&app, cx), None, "the table is ticked");
    app.click(cx, "transfer-close");
    assert!(!app.has(cx, "transfer-dialog"));

    // On the schema: its tables ticked.
    let row = app.tree_row(cx, &["kerno", "kerno_ui_transfer_menu"]);
    let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
    app.step(cx, |window, cx| {
        navigator.update(cx, |navigator, cx| {
            let id = navigator.id_at(row, cx);
            navigator.perform_tool(ToolEntry::CopyTables, &id, window, cx)
        })
    });
    assert!(app.has(cx, "transfer-dialog"));
    app.click(cx, "transfer-close");

    // The palette's command, on the active connection.
    app.dispatch(cx, crate::actions::CopyTables);
    assert!(app.has(cx, "transfer-dialog"));
}

/// The plan and the `CREATE` preview of the mapping page are worked out
/// when an input changes (a column skipped, a field typed, the target), not
/// at every frame, as `TasksView::reload` since M10 (DBeaver #17767).
#[gpui_kit::test]
fn the_mapping_page_builds_its_plan_once_per_change(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &[
            "DROP SCHEMA IF EXISTS kerno_ui_transfer_frames CASCADE",
            "DROP SCHEMA IF EXISTS kerno_ui_transfer_frames_dst CASCADE",
        ],
        &[
            "CREATE SCHEMA kerno_ui_transfer_frames",
            "CREATE SCHEMA kerno_ui_transfer_frames_dst",
            "CREATE TABLE kerno_ui_transfer_frames.t (id integer PRIMARY KEY, name text)",
        ],
    );
    let app = two_connections(
        cx,
        testing::config(Engine::Postgres),
        testing::config(Engine::Postgres),
    );
    let dialog = app.transfer_dialog(
        cx,
        None,
        vec![TableRef::new("kerno_ui_transfer_frames", "t")],
    );
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    app.replace_text(cx, "transfer-schema-field", "kerno_ui_transfer_frames_dst");
    app.click(cx, "transfer-next");
    app.wait_transfer_exactly(cx, &dialog, "mapping");
    assert!(super::tool_wizards::paints(&app, cx, "\"name\" text"));
    let builds = |cx: &mut TestAppContext| cx.update(|cx| dialog.read(cx).plan_builds());
    let before = builds(cx);
    for _ in 0..5 {
        app.step(cx, |window, _| window.refresh());
    }
    assert_eq!(builds(cx), before, "frames build nothing");
    // A column skipped: built again.
    app.click(cx, ("transfer-skip", 1usize));
    app.step(cx, |window, _| window.refresh());
    let after = builds(cx);
    assert!(after > before, "{before} → {after}");
    assert!(!super::tool_wizards::paints(&app, cx, "\"name\" text"));
    for _ in 0..5 {
        app.step(cx, |window, _| window.refresh());
    }
    assert_eq!(builds(cx), after, "frames build nothing");
}

// SQL Server on either side (D-172) ----------------------------------------------

const PG_EXTREMES: &str = "kerno_test_xfer_pgx";

/// The SQL Server scratch database `name`, dropped at the end.
fn mssql_scratch(name: &str, setup: &[&str]) -> Scratch {
    super::mssql::scratch_database(name, setup)
}

/// D-172: every type PostgreSQL gives SQL Server, at its extremes (min,
/// max, NULL, the empty string and bytes, a character outside the BMP, the
/// year 1), goes to SQL Server and back unchanged; the identity goes on
/// after the copied ids; the target refuses an over-long text instead of
/// cutting it (ANSI_WARNINGS on). Mutations: `to_sql_server`'s varchar as
/// `nvarchar(n)` (the emoji row fails, 2628), `IDENTITY_INSERT` never
/// turned on (544). An XML declaration naming UTF-8 is taken as it is (no 9402).
#[test]
fn postgres_extremes_go_to_sql_server_and_back_unchanged() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::SqlServer) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &[
            &format!("DROP SCHEMA IF EXISTS {PG_EXTREMES} CASCADE"),
            "DROP SCHEMA IF EXISTS kerno_test_xfer_pgback CASCADE",
        ],
        &[
            &format!("CREATE SCHEMA {PG_EXTREMES}"),
            "CREATE SCHEMA kerno_test_xfer_pgback",
            &format!("CREATE TYPE {PG_EXTREMES}.mood AS ENUM ('sad', 'happy')"),
            &format!(
                "CREATE TABLE {PG_EXTREMES}.typed (
                    id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                    c_smallint smallint, c_integer integer, c_bigint bigint,
                    c_numeric numeric(38,10), c_free numeric, c_real real,
                    c_double double precision, c_bool boolean, c_varchar varchar(4),
                    c_char char(4), c_text text, c_bytea bytea, c_date date, c_time time,
                    c_ts timestamp, c_tstz timestamptz, c_uuid uuid, c_json jsonb,
                    c_xml xml, c_enum {PG_EXTREMES}.mood)"
            ),
            &format!(
                "INSERT INTO {PG_EXTREMES}.typed (c_smallint, c_integer, c_bigint, c_numeric, \
                 c_free, c_real, c_double, c_bool, c_varchar, c_char, c_text, c_bytea, c_date, \
                 c_time, c_ts, c_tstz, c_uuid, c_json, c_xml, c_enum) VALUES \
                 (-32768, -2147483648, -9223372036854775808, \
                  -9999999999999999999999999999.9999999999, -123.4567890123, -3.4028235e38, \
                  -1.7976931348623157e308, false, '😀😀😀😀', 'é', '', '\\x', '0001-01-01', \
                  '00:00:00', '0001-01-01 00:00:00', '0001-01-01 00:00:00+00', \
                  '00000000-0000-0000-0000-000000000000', '{{}}', '<a/>', 'sad'), \
                 (32767, 2147483647, 9223372036854775807, \
                  9999999999999999999999999999.9999999999, 0.1234567890, 3.4028235e38, \
                  1.7976931348623157e308, true, 'abcd', 'abcd', E'line1\\nline2 😀 it''s', \
                  '\\xdeadbeef00', '9999-12-31', '23:59:59.999999', \
                  '9999-12-31 23:59:59.999999', '9999-12-31 23:59:59.999999+00', \
                  'ffffffff-ffff-ffff-ffff-ffffffffffff', '{{\"a\": [1, \"😀\"], \"b\": null}}', \
                  '<?xml version=\"1.0\" encoding=\"UTF-8\"?><r a=\"1\">x &amp; 😀</r>', 'happy')"
            ),
            &format!("INSERT INTO {PG_EXTREMES}.typed DEFAULT VALUES"),
        ],
    );
    let database = "kerno_test_xfer_pg2ms";
    let _target = mssql_scratch(database, &[]);
    block_on(async move {
        let (postgres, sql_server) = (session(Engine::Postgres).await, mssql_on(database).await);
        let table = TableRef::new(PG_EXTREMES, "typed");
        let plan = plan_for(&postgres, &sql_server, &[table], "dbo").await;
        assert_eq!(plan.problems(), Vec::<String>::new());
        let report = copy(&postgres, &sql_server, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        assert_eq!(report.written(), 3);
        // What changes on the way is said: JSON as text, the zone at UTC.
        let text = report.text();
        assert!(
            text.contains("Converted: `c_json` jsonb → nvarchar(max)"),
            "{text}"
        );
        assert!(text.contains("stored at UTC"), "{text}");

        // On SQL Server itself: the emoji whole, the year 1, the identity.
        let read = rows(
            &sql_server,
            "SELECT c_varchar, CONVERT(varchar(30), c_ts, 121), c_real, \
             CAST(c_xml AS nvarchar(max)), SESSIONPROPERTY('ANSI_WARNINGS') \
             FROM dbo.typed ORDER BY id",
        )
        .await;
        assert_eq!(read[0][0].as_deref(), Some("😀😀😀😀"));
        assert_eq!(read[0][1].as_deref(), Some("0001-01-01 00:00:00.000000"));
        assert_eq!(read[1][2].as_deref(), Some("3.4028235e38"));
        assert_eq!(read[1][3].as_deref(), Some("<r a=\"1\">x &amp; 😀</r>"));
        assert_eq!(read[0][4].as_deref(), Some("1"), "ANSI_WARNINGS");
        let next = rows(
            &sql_server,
            "INSERT INTO dbo.typed (c_text) OUTPUT inserted.id VALUES (N'next')",
        )
        .await;
        assert_eq!(next[0][0].as_deref(), Some("4"));
        let refused = kerno_core::exec::collect(
            sql_server.clone(),
            "UPDATE dbo.typed SET c_varchar = N'123456789' WHERE id = 1",
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(refused.contains("truncated"), "{refused}");
        kerno_core::exec::collect(sql_server.clone(), "DELETE FROM dbo.typed WHERE id = 4")
            .await
            .unwrap();

        // And back: compared in PostgreSQL, value for value.
        let back = plan_for(
            &sql_server,
            &postgres,
            &[TableRef::new("dbo", "typed")],
            "kerno_test_xfer_pgback",
        )
        .await;
        assert_eq!(back.problems(), Vec::<String>::new());
        let report = copy(&sql_server, &postgres, back, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        // The XML declaration is SQL Server's to drop: it keeps none.
        let columns = "id, c_smallint, c_integer, c_bigint, c_numeric::numeric, \
                       c_free::numeric, c_real, c_double, c_bool, c_varchar::text, \
                       c_char::text, c_text, c_bytea, c_date, c_time, c_ts, c_tstz, c_uuid, \
                       c_json::jsonb, \
                       regexp_replace(c_xml::text, '^<\\?xml[^>]*\\?>', ''), c_enum::text";
        for (a, b) in [
            (PG_EXTREMES, "kerno_test_xfer_pgback"),
            ("kerno_test_xfer_pgback", PG_EXTREMES),
        ] {
            let differ = rows(
                &postgres,
                &format!(
                    "SELECT count(*) FROM (SELECT {columns} FROM {a}.typed EXCEPT ALL \
                     SELECT {columns} FROM {b}.typed) d"
                ),
            )
            .await;
            assert_eq!(differ[0][0].as_deref(), Some("0"), "{a} against {b}");
        }
        postgres.close().await;
        sql_server.close().await;
    });
}

/// D-172: MySQL's and MariaDB's types at their extremes go to SQL Server
/// and back unchanged (a FLOAT read whole, a signed tinyint as smallint, an
/// unsigned bigint as decimal(20,0), the year 1); a tinyint(1) holding 2,
/// which a bit would store as 1, is refused in words. Mutations: the FLOAT
/// read without `+ 0e0` (6 digits: the floats differ), `fitted`'s bit rule
/// off (the 2 copied as 1).
#[test]
fn mysql_and_mariadb_extremes_go_to_sql_server_and_back_unchanged() {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let columns = "id, c_tiny, c_utiny, c_bool, c_small, c_medium, c_int, c_big, c_ubig, c_dec, \
                   c_float + 0e0, c_double, c_char, c_varchar, c_text, HEX(c_bin), \
                   HEX(c_varbin), HEX(c_blob), c_date, c_time, c_dt, c_ts, \
                   CAST(c_json AS CHAR), c_enum, c_set, c_year";
    for (engine, source_db, back_db, middle) in [
        (
            Engine::MySql,
            "kerno_test_xfer_mysrc",
            "kerno_test_xfer_myback",
            "kerno_test_xfer_my2ms",
        ),
        (
            Engine::MariaDb,
            "kerno_test_xfer_mariasrc",
            "kerno_test_xfer_mariaback",
            "kerno_test_xfer_maria2ms",
        ),
    ] {
        if !testing::available(engine) {
            continue;
        }
        let _source = Scratch::new(
            engine,
            &[
                &format!("DROP DATABASE IF EXISTS {source_db}"),
                &format!("DROP DATABASE IF EXISTS {back_db}"),
            ],
            &[
                &format!("CREATE DATABASE {source_db} CHARACTER SET utf8mb4"),
                &format!("CREATE DATABASE {back_db} CHARACTER SET utf8mb4"),
                &format!(
                    "CREATE TABLE {source_db}.typed (id int AUTO_INCREMENT PRIMARY KEY, \
                     c_tiny tinyint, c_utiny tinyint unsigned, c_bool tinyint(1), \
                     c_small smallint unsigned, c_medium mediumint, c_int int unsigned, \
                     c_big bigint, c_ubig bigint unsigned, c_dec decimal(38,10), c_float float, \
                     c_double double, c_char char(3), c_varchar varchar(4), c_text mediumtext, \
                     c_bin binary(4), c_varbin varbinary(8), c_blob blob, c_date date, \
                     c_time time(6), c_dt datetime(6), c_ts timestamp(6) NULL, c_json json, \
                     c_enum enum('a','bb'), c_set set('x','y'), c_year year)"
                ),
                &format!(
                    "INSERT INTO {source_db}.typed (c_tiny, c_utiny, c_bool, c_small, c_medium, \
                     c_int, c_big, c_ubig, c_dec, c_float, c_double, c_char, c_varchar, c_text, \
                     c_bin, c_varbin, c_blob, c_date, c_time, c_dt, c_ts, c_json, c_enum, c_set, \
                     c_year) VALUES \
                     (-128, 0, 0, 0, -8388608, 0, -9223372036854775808, 0, \
                      -9999999999999999999999999999.9999999999, -1.17549435e-38, \
                      -1.7976931348623157e308, '', '😀😀😀😀', '', X'00000000', X'', X'', \
                      '0001-01-01', '00:00:00', '0001-01-01 00:00:00', '2000-01-01 00:00:00', \
                      '{{}}', 'a', '', 1901), \
                     (127, 255, 1, 65535, 8388607, 4294967295, 9223372036854775807, \
                      18446744073709551615, 9999999999999999999999999999.9999999999, \
                      1.2345678, 1.7976931348623157e308, 'abc', 'abcd', 'multi\\nline é 😀', \
                      X'ffffffff', X'deadbeef00', X'deadbeef', '9999-12-31', \
                      '23:59:59.999999', '9999-12-31 23:59:59.999999', \
                      '2038-01-19 03:14:07.999999', '{{\"a\": [1, \"😀\"]}}', 'bb', 'x,y', \
                      2155)"
                ),
                &format!("INSERT INTO {source_db}.typed () VALUES ()"),
                &format!("CREATE TABLE {source_db}.flags (id int PRIMARY KEY, f tinyint(1))"),
                &format!("INSERT INTO {source_db}.flags VALUES (1, 1), (2, 2)"),
            ],
        );
        let _middle = mssql_scratch(middle, &[]);
        block_on(async move {
            let (mysql, sql_server) = (session(engine).await, mssql_on(middle).await);
            let plan = plan_for(
                &mysql,
                &sql_server,
                &[TableRef::new(source_db, "typed")],
                "dbo",
            )
            .await;
            assert_eq!(plan.problems(), Vec::<String>::new());
            let report = copy(&mysql, &sql_server, plan, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            let middle_rows = rows(
                &sql_server,
                "SELECT c_tiny, c_varchar, CONVERT(varchar(10), c_date, 121) FROM dbo.typed \
                 ORDER BY id",
            )
            .await;
            assert_eq!(middle_rows[0][0].as_deref(), Some("-128"));
            assert_eq!(middle_rows[0][1].as_deref(), Some("😀😀😀😀"));
            assert_eq!(middle_rows[0][2].as_deref(), Some("0001-01-01"));

            let back = plan_for(
                &sql_server,
                &mysql,
                &[TableRef::new("dbo", "typed")],
                back_db,
            )
            .await;
            assert_eq!(back.problems(), Vec::<String>::new());
            let report = copy(&sql_server, &mysql, back, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            let read = |db: &str| format!("SELECT {columns} FROM {db}.typed ORDER BY id");
            let (before, after) = (
                rows(&mysql, &read(source_db)).await,
                rows(&mysql, &read(back_db)).await,
            );
            assert_eq!(before.len(), 3);
            assert_eq!(after, before, "{engine:?}");

            // A bit holds 0 and 1: the 2 is refused, never stored as 1.
            let flags = plan_for(
                &mysql,
                &sql_server,
                &[TableRef::new(source_db, "flags")],
                "dbo",
            )
            .await;
            let report = copy(&mysql, &sql_server, flags, Arc::default(), |_| {}).await;
            match &report.tables[0].status {
                TableStatus::Failed { error, .. } => {
                    assert!(error.contains("column `f`: the value 2"), "{error}")
                }
                other => panic!("{engine:?}: {other:?}"),
            }
            let copied = rows(&sql_server, "SELECT COUNT(*) FROM dbo.flags").await;
            assert_eq!(copied[0][0].as_deref(), Some("0"));
            mysql.close().await;
            sql_server.close().await;
        });
    }
}

/// D-172: a batch of more rows than SQL Server takes in one `VALUES`
/// (1,000) is written as several `INSERT`s in its transaction. Mutation:
/// `SQL_SERVER_ROWS` as `usize::MAX` (error 10738).
#[test]
fn a_batch_past_a_thousand_rows_is_split_for_sql_server() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::SqlServer) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_xfer_pgbig CASCADE"],
        &[
            "CREATE SCHEMA kerno_test_xfer_pgbig",
            "CREATE TABLE kerno_test_xfer_pgbig.lines AS \
             SELECT n AS id, 'line ' || n AS label FROM generate_series(1, 2500) AS n",
        ],
    );
    let database = "kerno_test_xfer_big2ms";
    let _target = mssql_scratch(database, &[]);
    block_on(async move {
        let (postgres, sql_server) = (session(Engine::Postgres).await, mssql_on(database).await);
        let mut plan = plan_for(
            &postgres,
            &sql_server,
            &[TableRef::new("kerno_test_xfer_pgbig", "lines")],
            "dbo",
        )
        .await;
        plan.batch_rows = 2_500;
        let report = copy(&postgres, &sql_server, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let count = rows(&sql_server, "SELECT COUNT(*), MAX(label) FROM dbo.lines").await;
        assert_eq!(count[0][0].as_deref(), Some("2500"));
        assert_eq!(count[0][1].as_deref(), Some("line 999"));
        assert_eq!(sql_server.tx_state(), kerno_core::TxState::Idle);
        postgres.close().await;
        sql_server.close().await;
    });
}

/// D-182: floats appended into SQL Server's existing exact columns. SQL
/// Server cut 1.5 to 1 in an `int` and stored PostgreSQL's `1e-05` as 0.00
/// in a `decimal(10,2)`, without a word: each is refused now, and the batch
/// leaves nothing. Mutation: `fitted`'s whole-number check gated on Oracle
/// again (the `int` row is written as 1).
#[test]
fn a_float_sql_server_would_cut_is_refused_in_an_append() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::SqlServer) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_r_xfer_num CASCADE"],
        &[
            "CREATE SCHEMA kerno_test_r_xfer_num",
            "CREATE TABLE kerno_test_r_xfer_num.whole (id integer, n double precision)",
            "INSERT INTO kerno_test_r_xfer_num.whole VALUES (1, 2), (2, 1.5)",
            "CREATE TABLE kerno_test_r_xfer_num.tiny (id integer, n double precision)",
            "INSERT INTO kerno_test_r_xfer_num.tiny VALUES (1, 0.25), (2, 0.00001)",
        ],
    );
    let database = "kerno_test_r_xfer_num";
    let _target = mssql_scratch(
        database,
        &[
            "CREATE TABLE dbo.whole (id int, n int)",
            "CREATE TABLE dbo.tiny (id int, n decimal(10, 2))",
        ],
    );
    block_on(async move {
        let (postgres, sql_server) = (session(Engine::Postgres).await, mssql_on(database).await);
        let tables = [
            TableRef::new("kerno_test_r_xfer_num", "whole"),
            TableRef::new("kerno_test_r_xfer_num", "tiny"),
        ];
        let mut plan = plan_for(&postgres, &sql_server, &tables, "dbo").await;
        plan.mode = TransferMode::Append;
        plan.on_error = transfer::OnError::SkipTable;
        let report = copy(&postgres, &sql_server, plan, Arc::default(), |_| {}).await;
        for (outcome, why) in report
            .tables
            .iter()
            .zip(["not a whole number", "digits after"])
        {
            match &outcome.status {
                TableStatus::Failed { error, .. } => assert!(error.contains(why), "{error}"),
                other => panic!("{other:?}: {}", report.text()),
            }
            assert_eq!(outcome.written, 0);
        }
        let left = rows(
            &sql_server,
            "SELECT (SELECT COUNT(*) FROM dbo.whole), (SELECT COUNT(*) FROM dbo.tiny)",
        )
        .await;
        assert_eq!(left[0], [Some("0".into()), Some("0".into())]);
        postgres.close().await;
        sql_server.close().await;
    });
}

/// D-186: a NUL in a text value (SQL Server holds one) reaches MySQL as it
/// is; PostgreSQL's text cannot hold it, and the copy says so before it sends
/// the batch, nothing written. Before, the copy said only "connection closed:
/// error encoding message to server: string contains embedded null" (the
/// mutation: the check removed).
#[test]
fn a_nul_in_text_reaches_mysql_and_is_refused_by_postgresql() {
    let engines = [Engine::Postgres, Engine::MySql, Engine::SqlServer];
    if !engines.iter().all(|engine| testing::available(*engine)) {
        return;
    }
    let name = "kerno_test_f_nul";
    let _source = mssql_scratch(
        name,
        &[
            "CREATE TABLE dbo.t (id int PRIMARY KEY, v nvarchar(10))",
            "INSERT INTO dbo.t VALUES (1, N'ok'), (2, N'a' + NCHAR(0) + N'b')",
        ],
    );
    let _postgres = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_f_nul CASCADE"],
        &["CREATE SCHEMA kerno_test_f_nul"],
    );
    let _mysql = Scratch::new(
        Engine::MySql,
        &["DROP DATABASE IF EXISTS kerno_test_f_nul"],
        &["CREATE DATABASE kerno_test_f_nul"],
    );
    block_on(async move {
        let sql_server = mssql_on(name).await;
        let tables = [TableRef::new("dbo", "t")];
        let mysql = session(Engine::MySql).await;
        let plan = plan_for(&sql_server, &mysql, &tables, name).await;
        let report = copy(&sql_server, &mysql, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let held = rows(&mysql, "SELECT HEX(v) FROM kerno_test_f_nul.t WHERE id = 2").await;
        assert_eq!(held, [[Some("610062".to_string())]]);

        let postgres = session(Engine::Postgres).await;
        let plan = plan_for(&sql_server, &postgres, &tables, name).await;
        let report = copy(&sql_server, &postgres, plan, Arc::default(), |_| {}).await;
        let outcome = &report.tables[0];
        match &outcome.status {
            TableStatus::Failed { error, .. } => {
                assert!(error.contains("NUL character"), "{error}")
            }
            other => panic!("{other:?}: {}", report.text()),
        }
        assert_eq!(outcome.written, 0, "{}", report.text());
        let left = rows(&postgres, "SELECT COUNT(*) FROM kerno_test_f_nul.t").await;
        assert_eq!(left, [[Some("0".to_string())]]);
        for session in [sql_server, mysql, postgres] {
            session.close().await;
        }
    });
}

const MS_SOURCE: &str = "kerno_test_xfer_mssrc";

/// The SQL Server source of [`sql_server_extremes_reach_every_engine`]:
/// one column per type, a row of minimums, one of maximums, one of NULLs.
fn sql_server_source() -> Scratch {
    mssql_scratch(
        MS_SOURCE,
        &[
            "CREATE TABLE dbo.typed (id int IDENTITY(1, 1) PRIMARY KEY, c_tiny tinyint, \
             c_small smallint, c_int int, c_big bigint, c_bit bit, c_dec decimal(38, 10), \
             c_money money, c_smallmoney smallmoney, c_real real, c_float float, \
             c_char char(4), c_nchar nchar(4), c_varchar varchar(10), c_nvarchar nvarchar(10), \
             c_nmax nvarchar(max), c_text text, c_ntext ntext, c_bin binary(4), \
             c_varbin varbinary(8), c_vmax varbinary(max), c_image image, c_date date, \
             c_time time(7), c_dt datetime, c_dt2 datetime2(7), c_sdt smalldatetime, \
             c_dto datetimeoffset(7), c_guid uniqueidentifier, c_xml xml, c_hid hierarchyid, \
             c_computed AS (c_int * 2), c_rv rowversion, c_variant sql_variant, \
             c_geo geography)",
            "INSERT INTO dbo.typed (c_tiny, c_small, c_int, c_big, c_bit, c_dec, c_money, \
             c_smallmoney, c_real, c_float, c_char, c_nchar, c_varchar, c_nvarchar, c_nmax, \
             c_text, c_ntext, c_bin, c_varbin, c_vmax, c_image, c_date, c_time, c_dt, c_dt2, \
             c_sdt, c_dto, c_guid, c_xml, c_hid, c_variant, c_geo) VALUES \
             (0, -32768, -2147483648, -9223372036854775808, 0, \
              -9999999999999999999999999999.9999999999, -922337203685477.5808, \
              -214748.3648, -3.4028235e38, -1.7976931348623157e308, '', N'', '', N'😀', N'', \
              '', N'', 0x00000000, 0x, 0x, 0x, '0001-01-01', '00:00:00', \
              '1753-01-01 00:00:00', '0001-01-01 00:00:00', '1900-01-01 00:00', \
              '0001-01-01 00:00:00 -14:00', '00000000-0000-0000-0000-000000000000', N'', \
              hierarchyid::GetRoot(), CAST(42 AS sql_variant), geography::Point(48.85, 2.35, 4326)), \
             (255, 32767, 2147483647, 9223372036854775807, 1, \
              9999999999999999999999999999.9999999999, 922337203685477.5807, 214748.3647, \
              3.4028235e38, 1.7976931348623157e308, 'abcd', N'é😀', 'abc', \
              N'😀😀😀😀😀', N'line1' + NCHAR(10) + N'😀', 'x', N'é', 0xFFFFFFFF, \
              0xDEADBEEF00, 0xDEADBEEF, 0x01, '9999-12-31', '23:59:59.9999999', \
              '9999-12-31 23:59:59.997', '9999-12-31 23:59:59.9999999', \
              '2079-06-06 23:59', '9999-12-31 23:59:59.9999999 +14:00', \
              'FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF', N'<r a=\"1\">x &amp; 😀</r>', \
              hierarchyid::Parse('/1/2.5/3/'), CAST(N'text' AS sql_variant), NULL)",
            "INSERT INTO dbo.typed DEFAULT VALUES",
        ],
    )
}

/// What a round trip of [`sql_server_source`] through another engine is
/// compared on, in SQL Server: each column as text, a time cut to the 6
/// digits the other engine holds, a datetimeoffset as its UTC instant (the
/// offset is not kept), what T-SQL cannot compare (`text`, `image`, `xml`)
/// cast. `back` reads the table that came back, where a hierarchyid is its
/// text already.
fn compared(back: bool) -> String {
    let hid = if back {
        "CAST(c_hid AS nvarchar(max))"
    } else {
        "c_hid.ToString()"
    };
    format!(
        "id, c_tiny, c_small, c_int, c_big, c_bit, c_dec, c_money, c_smallmoney, c_real, \
         c_float, RTRIM(c_char), RTRIM(c_nchar), c_varchar, c_nvarchar, c_nmax, \
         CAST(c_text AS nvarchar(max)), CAST(c_ntext AS nvarchar(max)), \
         CAST(c_bin AS varbinary(4)), c_varbin, c_vmax, CAST(c_image AS varbinary(max)), \
         c_date, LEFT(CONVERT(varchar(30), c_time, 121), 15), CONVERT(varchar(30), c_dt, 121), \
         LEFT(CONVERT(varchar(30), c_dt2, 121), 26), LEFT(CONVERT(varchar(30), c_sdt, 120), 19), \
         LEFT(CONVERT(varchar(40), SWITCHOFFSET(c_dto, '+00:00'), 121), 26), \
         LOWER(CAST(c_guid AS nvarchar(36))), CAST(c_xml AS nvarchar(max)), {hid}"
    )
}

/// D-172: every SQL Server type at its extremes reaches PostgreSQL, MySQL,
/// MariaDB and another SQL Server database: sql_variant and geography are
/// refused in words until skipped (SQL Server to SQL Server copies the
/// geography), the computed column and the row version are left out and
/// said, 7-digit fractions are cut (never rounded into the next day), money
/// is exact to its last digit, a hierarchyid goes as its text; each round
/// trip back compares equal in SQL Server. Mutations: `select_sql` without
/// the dialect's money reading (the `≈` value fails), `cut_fraction`
/// keeping every digit (PostgreSQL rounds 23:59:59.9999999 to 24:00:00),
/// the `SWITCHOFFSET` to MySQL left out (the offset's wall clock).
#[test]
fn sql_server_extremes_reach_every_engine() {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let _source = sql_server_source();
    let source_table = TableRef::new("dbo", "typed");
    // Skips what has no form on the target, after checking it is refused.
    let refused_then_skipped = |plan: &mut TransferPlan, refused: &[&str]| {
        let problems = plan.problems().join("\n");
        for column in refused {
            assert!(problems.contains(&format!("`{column} ")), "{problems}");
        }
        for column in &mut plan.tables[0].columns {
            if refused.contains(&column.source.name.as_str()) {
                column.skip = true;
            }
        }
        assert_eq!(plan.problems(), Vec::<String>::new());
        let skipped: Vec<&str> = plan.tables[0]
            .columns
            .iter()
            .filter(|column| column.skip)
            .map(|column| column.source.name.as_str())
            .collect();
        assert!(skipped.contains(&"c_computed") && skipped.contains(&"c_rv"));
    };

    // To another SQL Server database: everything but the sql_variant, the
    // identity's values kept.
    let copy_db = "kerno_test_xfer_ms2ms";
    let _copy = mssql_scratch(copy_db, &[]);
    let table = source_table.clone();
    block_on(async move {
        let (source, target) = (mssql_on(MS_SOURCE).await, mssql_on(copy_db).await);
        let mut plan = plan_for(&source, &target, &[table], "dbo").await;
        refused_then_skipped(&mut plan, &["c_variant"]);
        let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let text = report.text();
        assert!(
            text.contains("column c_computed (generated column"),
            "{text}"
        );
        assert!(text.contains("column c_rv (row version"), "{text}");
        assert!(text.contains("column c_variant"), "{text}");
        let same = format!("{}, c_geo.STAsText(), c_geo.STSrid", compared(false));
        let differ = rows(
            &target,
            &format!(
                "SELECT {same} FROM {MS_SOURCE}.dbo.typed EXCEPT \
                 SELECT {same} FROM {copy_db}.dbo.typed"
            ),
        )
        .await;
        assert!(differ.is_empty(), "{differ:?}");
        source.close().await;
        target.close().await;
    });

    // To PostgreSQL, MySQL and MariaDB, and back into SQL Server.
    for (engine, place, back_db) in [
        (
            Engine::Postgres,
            "kerno_test_xfer_ms2pg",
            "kerno_test_xfer_pgms",
        ),
        (
            Engine::MySql,
            "kerno_test_xfer_ms2my",
            "kerno_test_xfer_myms",
        ),
        (
            Engine::MariaDb,
            "kerno_test_xfer_ms2maria",
            "kerno_test_xfer_mariams",
        ),
    ] {
        if !testing::available(engine) {
            continue;
        }
        let _middle = if engine == Engine::Postgres {
            Scratch::new(
                engine,
                &[&format!("DROP SCHEMA IF EXISTS {place} CASCADE")],
                &[&format!("CREATE SCHEMA {place}")],
            )
        } else {
            Scratch::new(
                engine,
                &[&format!("DROP DATABASE IF EXISTS {place}")],
                &[&format!("CREATE DATABASE {place} CHARACTER SET utf8mb4")],
            )
        };
        let _back = mssql_scratch(back_db, &[]);
        let table = source_table.clone();
        block_on(async move {
            let (source, middle) = (mssql_on(MS_SOURCE).await, session(engine).await);
            let mut plan = plan_for(&source, &middle, &[table], place).await;
            refused_then_skipped(&mut plan, &["c_variant", "c_geo"]);
            let report = copy(&source, &middle, plan, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            let text = report.text();
            assert!(
                text.contains("`c_dt2` datetime2(7) → ") && text.contains("cut to 6 digits"),
                "{text}"
            );
            // The cut, on the other engine itself: never the next day.
            let cut = rows(
                &middle,
                &format!("SELECT c_dt2, c_time, c_money FROM {place}.typed ORDER BY id"),
            )
            .await;
            assert_eq!(cut[1][0].as_deref(), Some("9999-12-31 23:59:59.999999"));
            assert_eq!(cut[1][1].as_deref(), Some("23:59:59.999999"));
            assert_eq!(cut[1][2].as_deref(), Some("922337203685477.5807"));

            let back_session = mssql_on(back_db).await;
            let back = plan_for(
                &middle,
                &back_session,
                &[TableRef::new(place, "typed")],
                "dbo",
            )
            .await;
            assert_eq!(back.problems(), Vec::<String>::new(), "{engine:?}");
            let report = copy(&middle, &back_session, back, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            let differ = rows(
                &back_session,
                &format!(
                    "SELECT {} FROM {MS_SOURCE}.dbo.typed EXCEPT \
                     SELECT {} FROM {back_db}.dbo.typed",
                    compared(false),
                    compared(true)
                ),
            )
            .await;
            assert!(differ.is_empty(), "{engine:?}: {differ:?}");
            source.close().await;
            middle.close().await;
            back_session.close().await;
        });
    }
}

/// D-172: a copy to SQL Server cancelled during a table with an identity
/// stops between two batches, leaves no transaction open and turns
/// `IDENTITY_INSERT` off: the next table with an identity is copied on the
/// same session. Mutation: the `OFF` skipped when the table ended early
/// (the second copy fails, 8107).
#[test]
fn a_cancelled_copy_to_sql_server_turns_identity_insert_off() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::SqlServer) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_test_xfer_mscancel CASCADE"],
        &[
            "CREATE SCHEMA kerno_test_xfer_mscancel",
            "CREATE TABLE kerno_test_xfer_mscancel.first (id integer GENERATED ALWAYS AS \
             IDENTITY PRIMARY KEY, label text)",
            "INSERT INTO kerno_test_xfer_mscancel.first (label) \
             SELECT 'line ' || n FROM generate_series(1, 5000) AS n",
            "CREATE TABLE kerno_test_xfer_mscancel.second (id integer GENERATED ALWAYS AS \
             IDENTITY PRIMARY KEY, label text)",
            "INSERT INTO kerno_test_xfer_mscancel.second (label) VALUES ('a'), ('b')",
        ],
    );
    let database = "kerno_test_xfer_mscancel";
    let _target = mssql_scratch(database, &[]);
    block_on(async move {
        let (postgres, sql_server) = (session(Engine::Postgres).await, mssql_on(database).await);
        let table = |name: &str| TableRef::new("kerno_test_xfer_mscancel", name);
        let plan = plan_for(&postgres, &sql_server, &[table("first")], "dbo").await;
        let cancel = Arc::new(AtomicBool::new(false));
        let asked = cancel.clone();
        let report = copy(&postgres, &sql_server, plan, cancel, move |event| {
            if matches!(event, TransferEvent::Rows { .. }) {
                asked.store(true, Ordering::Release);
            }
        })
        .await;
        assert_eq!(
            report.tables[0].status,
            TableStatus::Cancelled,
            "{}",
            report.text()
        );
        assert_eq!(report.tables[0].written, 1_000);
        assert_eq!(sql_server.tx_state(), kerno_core::TxState::Idle);

        let plan = plan_for(&postgres, &sql_server, &[table("second")], "dbo").await;
        let report = copy(&postgres, &sql_server, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let ids = rows(&sql_server, "SELECT MIN(id), MAX(id) FROM dbo.second").await;
        assert_eq!(ids[0], [Some("1".to_string()), Some("2".to_string())]);
        postgres.close().await;
        sql_server.close().await;
    });
}

/// D-172: the wizard with SQL Server as the target, a production one: its
/// Database and Schema fields (a session per database), the mapping in
/// T-SQL types, a column without a counterpart blocking Start until
/// skipped, the confirmation with the `IDENTITY_INSERT` the copy runs,
/// asked twice; a read-only SQL Server target refused before anything is
/// read. Mutations: `has_schemas` without SQL Server (no Database field,
/// the tables go to the login's database), `statements` without its
/// `IDENTITY_INSERT` lines.
#[gpui_kit::test]
fn the_wizard_copies_to_a_sql_server_production_database(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::SqlServer) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_ui_xfer_ms_src CASCADE"],
        &[
            "CREATE SCHEMA kerno_ui_xfer_ms_src",
            "CREATE TABLE kerno_ui_xfer_ms_src.t (id integer GENERATED ALWAYS AS IDENTITY \
             PRIMARY KEY, name varchar(40), at timestamptz, addr inet)",
            "INSERT INTO kerno_ui_xfer_ms_src.t (name, at, addr) VALUES \
             ('a 😀', '2024-02-29 13:37:42.123456+02', '10.0.0.1'), (NULL, NULL, NULL)",
        ],
    );
    let database = "kerno_test_ui_xfer_ms";
    let _target = mssql_scratch(database, &[]);
    // The connection opens in `kerno`: the Database field picks the scratch one.
    let mut production = testing::config(Engine::SqlServer);
    production.name = "prod sql server".into();
    production.environment = kerno_core::environment::PRODUCTION.into();
    let app = two_connections(cx, testing::config(Engine::Postgres), production);
    let dialog = app.transfer_dialog(cx, None, vec![TableRef::new("kerno_ui_xfer_ms_src", "t")]);
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    // A database and its schema, as for PostgreSQL.
    app.replace_text(cx, "transfer-database", database);
    app.click(cx, "transfer-next");
    let blocked = app.wait_transfer(cx, &dialog, "mapping: t: `addr inet`");
    assert_eq!(
        blocked,
        "mapping: t: `addr inet` has no SQL Server equivalent: skip the column or type a target \
         type."
    );
    app.click(cx, ("transfer-skip", 3usize));
    assert_eq!(app.transfer_state(cx, &dialog), "mapping");
    assert!(paints(&app, cx, "nvarchar(80)"));
    assert!(paints(&app, cx, "datetimeoffset(6)"));
    app.click(cx, "transfer-start");
    assert!(app.has(cx, "sql-production"));
    let sql = app.confirmation_sql(cx);
    assert!(
        sql.starts_with("CREATE TABLE [dbo].[t] (\n    [id] int IDENTITY(1, 1) NOT NULL,")
            && sql.contains("SET IDENTITY_INSERT [dbo].[t] ON")
            && sql.contains("INSERT INTO [dbo].[t] ([id], [name], [at]) VALUES (…)")
            && sql.contains("SET IDENTITY_INSERT [dbo].[t] OFF"),
        "{sql}"
    );
    // The first click arms, the second copies.
    app.click(cx, "sql-confirm");
    assert!(app.has(cx, "sql-confirm"));
    app.click(cx, "sql-confirm");
    let done = app.wait_transfer(cx, &dialog, "copied");
    assert!(done.contains("2 rows read, 2 written"), "{done}");
    assert!(done.contains("Converted: `at`"), "{done}");
    assert_eq!(
        on_database(
            Engine::SqlServer,
            Some(database),
            "SELECT name FROM dbo.t WHERE id = 1"
        ),
        "a 😀"
    );
    app.click(cx, "transfer-close");

    // A read-only SQL Server target: refused in step 2.
    cx.update(|cx| {
        app.connections.update(cx, |connections, cx| {
            let id = connections.saved()[1].id.clone();
            connections.set_read_only(&id, true, cx)
        })
    });
    let dialog = app.transfer_dialog(cx, None, vec![TableRef::new("kerno_ui_xfer_ms_src", "t")]);
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    assert_eq!(
        app.transfer_state(cx, &dialog),
        "target: “prod sql server” is a read-only connection: nothing can be written to it."
    );
}

/// D-172: the wizard opened on a SQL Server database copies its tables
/// elsewhere: its schemas listed, a sql_variant refused in words until
/// skipped, a row version left out and said. Mutation: the source's
/// Schemas column only for PostgreSQL (no schema to tick).
#[gpui_kit::test]
fn the_wizard_copies_from_sql_server(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::SqlServer) {
        return;
    }
    let database = "kerno_test_ui_xfer_ms_src";
    let _source = mssql_scratch(
        database,
        &[
            "CREATE TABLE dbo.t (id int NOT NULL PRIMARY KEY, label nvarchar(10), \
             v sql_variant, rv rowversion)",
            "INSERT INTO dbo.t (id, label, v) VALUES (1, N'one', CAST(1 AS sql_variant))",
        ],
    );
    let _target = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_ui_xfer_from_ms CASCADE"],
        &["CREATE SCHEMA kerno_ui_xfer_from_ms"],
    );
    let app = two_connections(
        cx,
        super::mssql::on_scratch(database),
        testing::config(Engine::Postgres),
    );
    let dialog = app.transfer_dialog(cx, Some("dbo"), Vec::new());
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.wait_until(cx, "the source's schemas", |app, cx| {
        app.has(cx, ("transfer-schema-name", 0usize))
    });
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    app.replace_text(cx, "transfer-schema-field", "kerno_ui_xfer_from_ms");
    app.click(cx, "transfer-next");
    let blocked = app.wait_transfer(cx, &dialog, "mapping: t: `v sql_variant`");
    assert!(blocked.contains("keeps its own type"), "{blocked}");
    app.click(cx, ("transfer-skip", 2usize));
    assert_eq!(app.transfer_state(cx, &dialog), "mapping");
    app.click(cx, "transfer-start");
    app.click(cx, "sql-confirm");
    let done = app.wait_transfer(cx, &dialog, "copied");
    assert!(done.contains("1 rows read, 1 written"), "{done}");
    assert!(done.contains("column rv (row version"), "{done}");
    assert_eq!(
        on_server(
            Engine::Postgres,
            "SELECT label FROM kerno_ui_xfer_from_ms.t WHERE id = 1"
        ),
        "one"
    );
}

// Oracle (K89 O5a, D-174) ----------------------------------------------------

/// The password of every scratch Oracle user of these tests.
const ORA_PASSWORD: &str = "kerno_test_pw";

/// A scratch Oracle user named `KERNO_TEST_*` that owns the tables it gets:
/// it may create tables (identities included) in its own schema.
fn oracle_user(name: &str) -> super::oracle::SystemScratch {
    super::oracle::scratch_user(
        name,
        &[
            "GRANT CREATE TABLE, CREATE SEQUENCE TO {user}",
            "ALTER USER {user} QUOTA UNLIMITED ON users",
        ],
    )
}

/// A session of the Oracle test server as the scratch user `user`.
async fn oracle_as(user: &str) -> Arc<dyn Session> {
    let params = kerno_core::config::ConnectParams {
        user: user.into(),
        password: Some(Secret::new(ORA_PASSWORD)),
        ..testing::params(Engine::Oracle)
    };
    kerno_oracle::OracleDriver
        .connect(&params)
        .await
        .expect("the test server")
}

/// Runs each of `sql` as SYSTEM, failing the test on an error.
fn as_system(sql: &[&str]) {
    for sql in sql {
        super::oracle::as_system(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

const PG_ORA: &str = "kerno_test_xfer_pgora";

/// D-174: every type PostgreSQL gives Oracle, at its extremes, goes to
/// Oracle and back unchanged; the names folded to Oracle's upper case and
/// back; the identity goes on after the copied ids (`START WITH LIMIT
/// VALUE`); an empty text in a CLOB and empty bytes in a BLOB stay empty,
/// and an empty text in a VARCHAR2 becomes NULL, counted in the report's
/// first line. Mutations: the `EMPTY_CLOB()` of `tuple` left out (the
/// CLOB's '' comes back NULL), the identity statement left out (the next id
/// is 1), the empty count left out (no "stored as NULL" line).
#[test]
fn postgres_extremes_go_to_oracle_and_back_unchanged() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::Oracle) {
        return;
    }
    let back_schema = "kerno_test_xfer_orapgback";
    let _source = Scratch::new(
        Engine::Postgres,
        &[
            &format!("DROP SCHEMA IF EXISTS {PG_ORA} CASCADE"),
            &format!("DROP SCHEMA IF EXISTS {back_schema} CASCADE"),
        ],
        &[
            &format!("CREATE SCHEMA {PG_ORA}"),
            &format!("CREATE SCHEMA {back_schema}"),
            &format!("CREATE TYPE {PG_ORA}.mood AS ENUM ('sad', 'happy')"),
            &format!(
                "CREATE TABLE {PG_ORA}.typed (
                    id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                    c_smallint smallint, c_integer integer, c_bigint bigint,
                    c_numeric numeric(38,10), c_free numeric, c_real real,
                    c_double double precision, c_bool boolean, c_varchar varchar(4),
                    c_char char(4), c_text text, c_bytea bytea, c_date date,
                    c_ts timestamp, c_tstz timestamptz, c_uuid uuid, c_json jsonb,
                    c_enum {PG_ORA}.mood, c_empty varchar(10))"
            ),
            &format!(
                "INSERT INTO {PG_ORA}.typed (c_smallint, c_integer, c_bigint, c_numeric, c_free, \
                 c_real, c_double, c_bool, c_varchar, c_char, c_text, c_bytea, c_date, c_ts, \
                 c_tstz, c_uuid, c_json, c_enum, c_empty) VALUES \
                 (-32768, -2147483648, -9223372036854775808, \
                  -9999999999999999999999999999.9999999999, -123.4567890123, -3.4028235e38, \
                  -1.7976931348623157e308, false, '😀😀😀😀', 'é', '', '\\x', '0001-01-01', \
                  '0001-01-01 00:00:00', '0001-01-01 00:00:00+00', \
                  '00000000-0000-0000-0000-000000000000', '{{}}', 'sad', ''), \
                 (32767, 2147483647, 9223372036854775807, \
                  9999999999999999999999999999.9999999999, 1e125, 3.4028235e38, \
                  1.7976931348623157e308, true, 'abcd', 'abcd', E'line1\\nline2 😀 it''s', \
                  '\\xdeadbeef00', '9999-12-31', '9999-12-31 23:59:59.999999', \
                  '9999-12-31 23:59:59.999999+00', 'ffffffff-ffff-ffff-ffff-ffffffffffff', \
                  '{{\"a\": [1, \"😀\"], \"b\": null}}', 'happy', 'x'), \
                 (NULL, NULL, NULL, NULL, 1e-130, 'NaN', '-Infinity', NULL, NULL, NULL, NULL, \
                  NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"
            ),
            &format!("INSERT INTO {PG_ORA}.typed DEFAULT VALUES"),
        ],
    );
    let user = "kerno_test_xora_pg";
    let _user = oracle_user(user);
    let schema = user.to_ascii_uppercase();
    block_on(async move {
        let (postgres, oracle) = (session(Engine::Postgres).await, oracle_as(user).await);
        let plan = plan_for(
            &postgres,
            &oracle,
            &[TableRef::new(PG_ORA, "typed")],
            &schema,
        )
        .await;
        assert_eq!(plan.problems(), Vec::<String>::new());
        // The names Oracle stores without quotes, shown before the run.
        assert_eq!(plan.tables[0].target_name, "TYPED");
        assert_eq!(plan.tables[0].columns[1].target_name, "C_SMALLINT");
        let statements =
            transfer::statements(&plan, oracle.dialect(), &[]).expect("the statements");
        assert!(
            statements
                .iter()
                .any(|sql| sql.contains("START WITH LIMIT VALUE")),
            "{statements:?}"
        );
        let report = copy(&postgres, &oracle, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        assert_eq!(report.written(), 4);
        let text = report.text();
        let first = text
            .lines()
            .find(|line| line.contains("Converted:"))
            .unwrap_or_default();
        assert!(
            first.contains(
                "`c_empty` character varying(10) → VARCHAR2(10 CHAR): 1 empty value(s) stored \
                 as NULL"
            ),
            "{text}"
        );

        // On Oracle itself: the emoji whole, the CLOB's and BLOB's empty
        // values kept, the empty VARCHAR2 NULL.
        let read = rows(
            &oracle,
            "SELECT C_VARCHAR, NVL2(C_TEXT, DBMS_LOB.GETLENGTH(C_TEXT), -1), \
             NVL2(C_BYTEA, DBMS_LOB.GETLENGTH(C_BYTEA), -1), NVL(C_EMPTY, 'null'), \
             TO_CHAR(C_DATE, 'YYYY-MM-DD HH24:MI:SS') FROM TYPED ORDER BY ID",
        )
        .await;
        assert_eq!(read[0][0].as_deref(), Some("😀😀😀😀"));
        assert_eq!(read[0][1].as_deref(), Some("0"));
        assert_eq!(read[0][2].as_deref(), Some("0"));
        assert_eq!(read[0][3].as_deref(), Some("null"));
        assert_eq!(read[0][4].as_deref(), Some("0001-01-01 00:00:00"));
        assert_eq!(read[3][1].as_deref(), Some("-1"), "NULL stays NULL");
        kerno_core::exec::collect(oracle.clone(), "INSERT INTO TYPED (C_TEXT) VALUES ('next')")
            .await
            .unwrap();
        let next = rows(&oracle, "SELECT MAX(ID) FROM TYPED").await;
        assert_eq!(
            next[0][0].as_deref(),
            Some("5"),
            "the identity moved past 4"
        );
        kerno_core::exec::collect(oracle.clone(), "DELETE FROM TYPED WHERE ID = 5")
            .await
            .unwrap();

        // And back, the names folded to lower case: compared in
        // PostgreSQL, value for value, the empty text aside.
        let back = plan_for(
            &oracle,
            &postgres,
            &[TableRef::new(&schema, "TYPED")],
            back_schema,
        )
        .await;
        assert_eq!(back.problems(), Vec::<String>::new());
        assert_eq!(back.tables[0].target_name, "typed");
        let report = copy(&oracle, &postgres, back, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        let columns = "id, c_smallint, c_integer, c_bigint, c_numeric::numeric, \
                       c_free::numeric, c_real, c_double, c_bool, c_varchar::text, \
                       c_char::text, c_text, c_bytea, c_date::date, c_ts, c_tstz, \
                       c_uuid::text, c_json::jsonb, c_enum::text";
        for (a, b) in [(PG_ORA, back_schema), (back_schema, PG_ORA)] {
            let differ = rows(
                &postgres,
                &format!(
                    "SELECT count(*) FROM (SELECT {columns} FROM {a}.typed EXCEPT ALL \
                     SELECT {columns} FROM {b}.typed) d"
                ),
            )
            .await;
            assert_eq!(differ[0][0].as_deref(), Some("0"), "{a} against {b}");
        }
        let empty = rows(
            &postgres,
            &format!("SELECT count(*) FROM {back_schema}.typed WHERE c_empty IS NULL"),
        )
        .await;
        assert_eq!(empty[0][0].as_deref(), Some("3"));
        postgres.close().await;
        oracle.close().await;
    });
}

/// The Oracle source of [`oracle_extremes_reach_every_engine`], in the
/// scratch user `schema`: each type at its least and greatest, and NULLs.
fn oracle_samples(schema: &str) {
    as_system(&[
        &format!(
            "CREATE TABLE {schema}.SAMPLES (ID NUMBER(10) GENERATED BY DEFAULT AS IDENTITY \
             PRIMARY KEY, N5 NUMBER(5), N10 NUMBER(10), N19 NUMBER(19), N20_6 NUMBER(20,6), \
             BF BINARY_FLOAT, BD BINARY_DOUBLE, BOOL BOOLEAN, CHR CHAR(5), NCHR NCHAR(5), \
             VC VARCHAR2(10 CHAR), NVC NVARCHAR2(10), CL CLOB, RW RAW(16), BL BLOB, DT DATE, \
             TS TIMESTAMP(6), TZ TIMESTAMP(6) WITH TIME ZONE, \
             LTZ TIMESTAMP(6) WITH LOCAL TIME ZONE, JS JSON)"
        ),
        &format!(
            "INSERT INTO {schema}.SAMPLES VALUES (1, -99999, -9999999999, -9999999999999999999, \
             -99999999999999.999999, -3.4028235E38F, -1.7976931348623157E308D, FALSE, 'a', \
             UNISTR('\\00E9'), RPAD(UNISTR('\\D83D\\DE00'), 20, UNISTR('\\D83D\\DE00')), \
             UNISTR('\\D83D\\DE00\\D83D\\DE00\\D83D\\DE00\\D83D\\DE00\\D83D\\DE00'), \
             TO_CLOB('line1' || CHR(10) || 'line2 ') || UNISTR('\\D83D\\DE00') || ' it''s', \
             HEXTORAW('00'), TO_BLOB(HEXTORAW('DEADBEEF00')), DATE '0001-01-01', \
             TIMESTAMP '0001-01-01 00:00:00', TIMESTAMP '0001-01-01 00:00:00 +00:00', \
             TIMESTAMP '0001-01-02 00:00:00 +00:00', JSON('{{}}'))"
        ),
        &format!(
            "INSERT INTO {schema}.SAMPLES VALUES (2, 99999, 9999999999, 9999999999999999999, \
             99999999999999.999999, 3.4028235E38F, 1.7976931348623157E308D, TRUE, 'abcde', \
             'abcde', 'abcdefghij', 'x', EMPTY_CLOB(), \
             HEXTORAW('FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF'), EMPTY_BLOB(), \
             CAST(TIMESTAMP '9999-12-31 23:59:59' AS DATE), \
             TIMESTAMP '9999-12-31 23:59:59.999999', \
             TIMESTAMP '9999-12-30 23:59:59.999999 Europe/Paris', \
             TIMESTAMP '9999-12-30 23:59:59.999999 +02:00', \
             JSON('{{\"a\":[1,\"' || UNISTR('\\D83D\\DE00') || '\"],\"b\":null}}'))"
        ),
        &format!("INSERT INTO {schema}.SAMPLES (ID) VALUES (3)"),
    ]);
}

/// What tells two rows of `SAMPLES` apart, for the one that came back
/// through `engine` as `back`: every column null-safe, LOBs by
/// `DBMS_LOB.COMPARE`, JSON by `JSON_EQUAL`, the zoned times by their
/// instant (MySQL keeps it as a plain UTC time). Counts the rows joined,
/// then those that differ.
fn samples_differ(engine: Engine, back: &str) -> String {
    let same = |test: String, column: &str| {
        format!("({test} OR (a.{column} IS NULL AND b.{column} IS NULL))")
    };
    let mut tests: Vec<String> = [
        "N5", "N10", "N19", "N20_6", "BF", "BD", "BOOL", "CHR", "NCHR", "VC", "NVC", "DT", "TS",
    ]
    .iter()
    .map(|column| same(format!("a.{column} = b.{column}"), column))
    .collect();
    // PostgreSQL's bytea comes back a BLOB.
    tests.push(same(
        if engine == Engine::Postgres {
            "DBMS_LOB.COMPARE(TO_BLOB(a.RW), b.RW) = 0".into()
        } else {
            "a.RW = b.RW".into()
        },
        "RW",
    ));
    for column in ["CL", "BL"] {
        tests.push(same(
            format!("DBMS_LOB.COMPARE(a.{column}, b.{column}) = 0"),
            column,
        ));
    }
    tests.push(same("JSON_EQUAL(a.JS, b.JS)".into(), "JS"));
    for column in ["TZ", "LTZ"] {
        let theirs = if matches!(engine, Engine::MySql | Engine::MariaDb) {
            format!("b.{column}")
        } else {
            format!("SYS_EXTRACT_UTC(b.{column})")
        };
        tests.push(same(
            format!("SYS_EXTRACT_UTC(a.{column}) = {theirs}"),
            column,
        ));
    }
    // Then each test's own count, to name what differs.
    let each: Vec<String> = tests
        .iter()
        .map(|test| {
            format!(
                "'{}: ' || SUM(CASE WHEN {test} THEN 0 ELSE 1 END)",
                &test[1..12]
            )
        })
        .collect();
    format!(
        "SELECT COUNT(*), SUM(CASE WHEN {} THEN 0 ELSE 1 END), {} FROM SAMPLES a JOIN {back} b \
         ON a.ID = b.ID",
        tests.join(" AND "),
        each.join(", ")
    )
}

/// D-174: every Oracle type the others hold, at its extremes (the year 1
/// and 9999, the binary floats' largest, a VARCHAR2 of ten emoji, an
/// NVARCHAR2 of five, an empty CLOB and BLOB, a zone by its region), reaches
/// PostgreSQL, MySQL, MariaDB and SQL Server and comes back into Oracle
/// unchanged, compared on Oracle. Mutations: `VARCHAR2(n CHAR)` to SQL
/// Server as `nvarchar(n)` (ten emoji refused there, 2628); before the
/// fix, a binary float to MySQL written as Oracle's driver prints it (the
/// largest double came back another value).
#[test]
fn oracle_extremes_reach_every_engine() {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let user = "kerno_test_xora_all";
    let _user = oracle_user(user);
    let schema = user.to_ascii_uppercase();
    oracle_samples(&schema);
    for (engine, place, back) in [
        (Engine::Postgres, "kerno_test_xfer_ora2pg", "BACK_PG"),
        (Engine::MySql, "kerno_test_xfer_ora2my", "BACK_MY"),
        (Engine::MariaDb, "kerno_test_xfer_ora2maria", "BACK_MARIA"),
        (Engine::SqlServer, "kerno_test_xfer_ora2ms", "BACK_MS"),
    ] {
        if !testing::available(engine) {
            continue;
        }
        let _middle = match engine {
            Engine::Postgres => Scratch::new(
                engine,
                &[&format!("DROP SCHEMA IF EXISTS {place} CASCADE")],
                &[&format!("CREATE SCHEMA {place}")],
            ),
            Engine::SqlServer => mssql_scratch(place, &[]),
            _ => Scratch::new(
                engine,
                &[&format!("DROP DATABASE IF EXISTS {place}")],
                &[&format!("CREATE DATABASE {place} CHARACTER SET utf8mb4")],
            ),
        };
        let schema = schema.clone();
        block_on(async move {
            let oracle = oracle_as(user).await;
            let (middle, at) = match engine {
                Engine::SqlServer => (mssql_on(place).await, "dbo"),
                _ => (session(engine).await, place),
            };
            let plan = plan_for(&oracle, &middle, &[TableRef::new(&schema, "SAMPLES")], at).await;
            assert_eq!(plan.problems(), Vec::<String>::new(), "{engine:?}");
            let report = copy(&oracle, &middle, plan, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            assert_eq!(report.written(), 3);
            let text = report.text();
            assert!(text.contains("Converted: `DT` DATE → "), "{text}");

            let mut back_plan =
                plan_for(&middle, &oracle, &[TableRef::new(at, "samples")], &schema).await;
            back_plan.tables[0].target_name = back.into();
            assert_eq!(back_plan.problems(), Vec::<String>::new(), "{engine:?}");
            let report = copy(&middle, &oracle, back_plan, Arc::default(), |_| {}).await;
            assert!(report.succeeded(), "{engine:?}: {}", report.text());
            let differ = rows(&oracle, &samples_differ(engine, back)).await;
            assert_eq!(
                (differ[0][0].as_deref(), differ[0][1].as_deref()),
                (Some("3"), Some("0")),
                "{engine:?}: {:?}",
                &differ[0][2..]
            );
            oracle.close().await;
            middle.close().await;
        });
    }
}

/// D-174: between two Oracle schemas every type keeps its type and value:
/// a zone by its region, both intervals, a vector, nine digits of a second,
/// a NUMBER of 1E125 and 1E-130, the binary floats' NaN and infinities, a
/// date of 4712 BC. To PostgreSQL the same values arrive as numeric,
/// interval, a cut timestamp and NaN; the year before 1 is refused there
/// in words. Mutations: the zoned time read by the driver (its region
/// lost: `TZR` differs), `interval_for_postgres` not used (PostgreSQL
/// refuses `-01-02`).
#[test]
fn oracle_to_oracle_keeps_every_type_and_postgres_gets_what_it_holds() {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let (from_user, to_user) = ("kerno_test_xora_src", "kerno_test_xora_dst");
    let (_from, _to) = (oracle_user(from_user), oracle_user(to_user));
    let (from, to) = (from_user.to_ascii_uppercase(), to_user.to_ascii_uppercase());
    as_system(&[
        &format!(
            "CREATE TABLE {from}.ODD (ID NUMBER(10) PRIMARY KEY, TZ TIMESTAMP(9) WITH TIME ZONE, \
             YM INTERVAL YEAR(4) TO MONTH, DS INTERVAL DAY(3) TO SECOND(9), V VECTOR(3, FLOAT32), \
             TS TIMESTAMP(9), N NUMBER, F FLOAT(126), BF BINARY_FLOAT, BD BINARY_DOUBLE)"
        ),
        &format!(
            "INSERT INTO {from}.ODD VALUES (1, TIMESTAMP '2024-02-29 13:37:42.123456789 \
             Europe/Paris', INTERVAL '-1-2' YEAR(4) TO MONTH, \
             INTERVAL '-3 04:05:06.123456789' DAY(3) TO SECOND(9), TO_VECTOR('[1.5,-2.25,3]'), \
             TIMESTAMP '9999-12-31 23:59:59.999999999', 1E125, 1E-130, BINARY_FLOAT_NAN, \
             -BINARY_DOUBLE_INFINITY)"
        ),
        &format!("INSERT INTO {from}.ODD (ID) VALUES (2)"),
        &format!("CREATE TABLE {from}.OLD (ID NUMBER(10) PRIMARY KEY, D DATE)"),
        &format!("INSERT INTO {from}.OLD VALUES (1, DATE '-4712-01-01')"),
    ]);
    let place = "kerno_test_xfer_oraodd";
    let _postgres = testing::available(Engine::Postgres).then(|| {
        Scratch::new(
            Engine::Postgres,
            &[&format!("DROP SCHEMA IF EXISTS {place} CASCADE")],
            &[&format!("CREATE SCHEMA {place}")],
        )
    });
    block_on(async move {
        let source = oracle_as(from_user).await;
        let target = oracle_as(to_user).await;
        let tables = [TableRef::new(&from, "ODD"), TableRef::new(&from, "OLD")];
        let plan = plan_for(&source, &target, &tables, &to).await;
        assert_eq!(plan.problems(), Vec::<String>::new());
        let report = copy(&source, &target, plan, Arc::default(), |_| {}).await;
        assert!(report.succeeded(), "{}", report.text());
        // Both users' tables are read by SYSTEM.
        let same = format!(
            "SELECT COUNT(*) FROM {from}.ODD a JOIN {to}.ODD b ON a.ID = b.ID WHERE \
             (TO_CHAR(a.TZ, 'YYYY-MM-DD HH24:MI:SS.FF9 TZR') = TO_CHAR(b.TZ, 'YYYY-MM-DD \
             HH24:MI:SS.FF9 TZR') AND a.YM = b.YM AND a.DS = b.DS AND VECTOR_DISTANCE(a.V, b.V, EUCLIDEAN) \
             = 0 AND a.TS = b.TS AND a.N = b.N AND a.F = b.F AND a.BF = b.BF AND a.BD = b.BD) \
             OR (a.ID = 2 AND b.TZ IS NULL AND b.N IS NULL)"
        );
        let shown = super::oracle::as_system(&format!(
            "SELECT TO_CHAR(a.TZ,'YYYY-MM-DD HH24:MI:SS.FF9 TZR')||'|'||TO_CHAR(b.TZ,'YYYY-MM-DD HH24:MI:SS.FF9 TZR')||'|'||a.YM||'|'||b.YM||'|'||a.DS||'|'||b.DS||'|'||TO_CHAR(a.TS)||'|'||TO_CHAR(b.TS)||'|'||TO_CHAR(a.N)||'|'||TO_CHAR(b.N)||'|'||TO_CHAR(a.F)||'|'||TO_CHAR(b.F)||'|'||TO_CHAR(a.BF)||'|'||TO_CHAR(b.BF)||'|'||TO_CHAR(a.BD)||'|'||TO_CHAR(b.BD)||'|'||VECTOR_DISTANCE(a.V,b.V) FROM {from}.ODD a JOIN {to}.ODD b ON a.ID = b.ID WHERE a.ID = 1"
        ));
        assert_eq!(
            super::oracle::as_system(&same).as_deref(),
            Ok("2"),
            "{shown:?}"
        );
        assert_eq!(
            super::oracle::as_system(&format!("SELECT TO_CHAR(D, 'SYYYY-MM-DD') FROM {to}.OLD"))
                .as_deref(),
            Ok("-4712-01-01")
        );

        if testing::available(Engine::Postgres) {
            let postgres = session(Engine::Postgres).await;
            let mut plan = plan_for(&source, &postgres, &tables, place).await;
            plan.on_error = transfer::OnError::SkipTable;
            // A vector has no PostgreSQL type (without pgvector): refused,
            // then skipped.
            let problems = plan.problems().join("\n");
            assert!(problems.contains("`V VECTOR"), "{problems}");
            for column in &mut plan.tables[0].columns {
                column.skip |= column.source.name == "V";
            }
            let report = copy(&source, &postgres, plan, Arc::default(), |_| {}).await;
            let text = report.text();
            assert!(
                matches!(report.tables[0].status, TableStatus::Copied),
                "{text}"
            );
            assert!(
                text.contains("the date -4712-01-01 00:00:00 is before the year 1"),
                "{text}"
            );
            assert!(text.contains("cut to 6 digits"), "{text}");
            let read = rows(
                &postgres,
                &format!(
                    "SELECT (tz AT TIME ZONE 'UTC')::text, ym::text, ds::text, ts::text, \
                     n::text, f::text, bf::text, bd::text FROM {place}.odd WHERE id = 1"
                ),
            )
            .await;
            let expected: Vec<Option<String>> = [
                "2024-02-29 12:37:42.123456".to_string(),
                "-1 years -2 mons".into(),
                "-3 days -04:05:06.123456".into(),
                "9999-12-31 23:59:59.999999".into(),
                format!("1{}", "0".repeat(125)),
                format!("0.{}1", "0".repeat(129)),
                "NaN".into(),
                "-Infinity".into(),
            ]
            .into_iter()
            .map(Some)
            .collect();
            assert_eq!(read[0], expected);
            postgres.close().await;
        }
        source.close().await;
        target.close().await;
    });
}

/// D-174: what Oracle would change or Kerno cannot write is refused before
/// anything is written: an empty text bound for a NOT NULL column (Oracle
/// stores it as NULL), bytes past what an Oracle literal holds, a value for
/// an identity Oracle always makes; the table is not even created. A
/// MySQL `tinyint(1)` holding 2 is refused for a BOOLEAN. Mutations: the
/// pre-scan's NOT NULL check off (the server's ORA-01400 once the table
/// is created), its byte check off (the batch fails with "invalid number").
#[test]
fn what_oracle_would_change_is_refused_before_anything_is_written() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::Oracle) {
        return;
    }
    let place = "kerno_test_xfer_pgoraref";
    let _source = Scratch::new(
        Engine::Postgres,
        &[&format!("DROP SCHEMA IF EXISTS {place} CASCADE")],
        &[
            &format!("CREATE SCHEMA {place}"),
            &format!(
                "CREATE TABLE {place}.named (id integer PRIMARY KEY, name varchar(10) NOT NULL)"
            ),
            &format!("INSERT INTO {place}.named VALUES (1, 'a'), (2, ''), (3, '')"),
            &format!("CREATE TABLE {place}.blobs (id integer PRIMARY KEY, data bytea)"),
            &format!(
                "INSERT INTO {place}.blobs VALUES (1, '\\x00'), \
                 (2, decode(repeat('ab', 2001), 'hex'))"
            ),
            &format!("CREATE TABLE {place}.always_t (id integer PRIMARY KEY, label text)"),
            &format!("INSERT INTO {place}.always_t VALUES (1, 'one')"),
        ],
    );
    let user = "kerno_test_xora_ref";
    let _user = oracle_user(user);
    let schema = user.to_ascii_uppercase();
    as_system(&[&format!(
        "CREATE TABLE {schema}.ALWAYS_T (ID NUMBER GENERATED ALWAYS AS IDENTITY, LABEL CLOB)"
    )]);
    let owner = schema.clone();
    block_on(async move {
        let (postgres, oracle) = (session(Engine::Postgres).await, oracle_as(user).await);
        let tables = [TableRef::new(place, "named"), TableRef::new(place, "blobs")];
        let mut plan = plan_for(&postgres, &oracle, &tables, &owner).await;
        plan.on_error = transfer::OnError::SkipTable;
        let report = copy(&postgres, &oracle, plan, Arc::default(), |_| {}).await;
        let text = report.text();
        assert!(
            text.contains(
                "failed: nothing written: 2 empty value(s) of `name` would go into `NAME`, \
                 which is NOT NULL"
            ),
            "{text}"
        );
        assert!(
            text.contains("1 value(s) of `data` have more than 2,000 bytes"),
            "{text}"
        );
        let created = rows(
            &oracle,
            "SELECT COUNT(*) FROM USER_TABLES WHERE TABLE_NAME <> 'ALWAYS_T'",
        )
        .await;
        assert_eq!(created[0][0].as_deref(), Some("0"), "nothing created");

        let mut plan = plan_for(
            &postgres,
            &oracle,
            &[TableRef::new(place, "always_t")],
            &owner,
        )
        .await;
        plan.mode = TransferMode::Append;
        let report = copy(&postgres, &oracle, plan, Arc::default(), |_| {}).await;
        let text = report.text();
        assert!(
            text.contains("column `ID` is GENERATED ALWAYS AS IDENTITY: Oracle takes no value"),
            "{text}"
        );
        postgres.close().await;
        oracle.close().await;
    });
    if testing::available(Engine::MySql) {
        let place = "kerno_test_xfer_myoraref";
        let _source = Scratch::new(
            Engine::MySql,
            &[&format!("DROP DATABASE IF EXISTS {place}")],
            &[
                &format!("CREATE DATABASE {place}"),
                &format!("CREATE TABLE {place}.flags (id int PRIMARY KEY, flag tinyint(1))"),
                &format!("INSERT INTO {place}.flags VALUES (1, 1), (2, 2)"),
            ],
        );
        block_on(async move {
            let (mysql, oracle) = (session(Engine::MySql).await, oracle_as(user).await);
            let plan = plan_for(&mysql, &oracle, &[TableRef::new(place, "flags")], &schema).await;
            let report = copy(&mysql, &oracle, plan, Arc::default(), |_| {}).await;
            let text = report.text();
            assert!(
                text.contains("the value 2 is not 0 or 1: an Oracle BOOLEAN holds true and false"),
                "{text}"
            );
            mysql.close().await;
            oracle.close().await;
        });
    }
}

/// D-174: the wizard copies to an Oracle production schema: the schema
/// field starts at the connected user's (as Oracle stores it), the mapping
/// shows the names Oracle will store and its types, the confirmation is
/// asked twice and shows the identity moved past the copied values, the
/// report says first how many empty texts became NULL. A read-only Oracle
/// target is refused before the mapping. Mutation: the empty count off (no
/// "stored as NULL").
#[gpui_kit::test]
fn the_wizard_copies_to_an_oracle_production_schema(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::Oracle) {
        return;
    }
    let _source = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_ui_xfer_ora_src CASCADE"],
        &[
            "CREATE SCHEMA kerno_ui_xfer_ora_src",
            "CREATE TABLE kerno_ui_xfer_ora_src.orders (id integer GENERATED ALWAYS AS \
             IDENTITY PRIMARY KEY, name varchar(40), placed_at timestamptz, paid boolean)",
            "INSERT INTO kerno_ui_xfer_ora_src.orders (name, placed_at, paid) VALUES \
             ('a 😀', '2024-02-29 13:37:42.123456+02', true), ('', NULL, false)",
        ],
    );
    let user = "kerno_test_ui_xora";
    let _user = oracle_user(user);
    let mut production = ConnectionConfig {
        user: user.into(),
        ..testing::config(Engine::Oracle)
    };
    production.name = "prod oracle".into();
    production.environment = kerno_core::environment::PRODUCTION.into();
    let app = two_connections(cx, testing::config(Engine::Postgres), production);
    let dialog = app.transfer_dialog(
        cx,
        None,
        vec![TableRef::new("kerno_ui_xfer_ora_src", "orders")],
    );
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    // One field, the schema, at the user's own.
    assert!(!app.has(cx, "transfer-database"));
    assert_eq!(app.transfer_state(cx, &dialog), "target");
    app.click(cx, "transfer-next");
    app.wait_transfer_exactly(cx, &dialog, "mapping");
    for shown in [
        "ORDERS",
        "PLACED_AT",
        "VARCHAR2(40 CHAR)",
        "TIMESTAMP(6) WITH TIME ZONE",
        "BOOLEAN",
    ] {
        assert!(paints(&app, cx, shown), "{shown}");
    }
    app.click(cx, "transfer-start");
    assert!(app.has(cx, "sql-production"));
    let sql = app.confirmation_sql(cx);
    let schema = user.to_ascii_uppercase();
    assert!(
        sql.starts_with(&format!(
            "CREATE TABLE {schema}.ORDERS (\n    ID NUMBER(10)"
        )) && sql.contains(&format!(
            "INSERT INTO {schema}.ORDERS (ID, NAME, PLACED_AT, PAID)"
        )) && sql.contains("START WITH LIMIT VALUE"),
        "{sql}"
    );
    app.click(cx, "sql-confirm");
    assert!(app.has(cx, "sql-confirm"));
    app.click(cx, "sql-confirm");
    let done = app.wait_transfer(cx, &dialog, "copied");
    assert!(done.contains("2 rows read, 2 written"), "{done}");
    assert!(
        done.contains("Converted: `name` character varying(40) → VARCHAR2(40 CHAR): 1 empty"),
        "{done}"
    );
    assert_eq!(
        super::oracle::as_system(&format!(
            "SELECT NAME || '|' || TO_CHAR(SYS_EXTRACT_UTC(PLACED_AT), 'HH24:MI:SS.FF6') \
             FROM {schema}.ORDERS WHERE ID = 1"
        ))
        .as_deref(),
        Ok("a 😀|11:37:42.123456")
    );
    app.click(cx, "transfer-close");

    // A read-only Oracle target: refused in step 2.
    cx.update(|cx| {
        app.connections.update(cx, |connections, cx| {
            let id = connections.saved()[1].id.clone();
            connections.set_read_only(&id, true, cx)
        })
    });
    let dialog = app.transfer_dialog(
        cx,
        None,
        vec![TableRef::new("kerno_ui_xfer_ora_src", "orders")],
    );
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    assert_eq!(
        app.transfer_state(cx, &dialog),
        "target: “prod oracle” is a read-only connection: nothing can be written to it."
    );
}

/// D-174: the wizard opened on an Oracle schema copies its tables to
/// PostgreSQL: its schemas (users) listed, an object column refused in words
/// until skipped, the names folded to lower case. Mutation: `has_schemas`
/// without Oracle (no Schemas column to pick from).
#[gpui_kit::test]
fn the_wizard_copies_from_oracle(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::Oracle) {
        return;
    }
    let user = "kerno_test_ui_xora_src";
    let _user = oracle_user(user);
    let schema = user.to_ascii_uppercase();
    as_system(&[
        &format!("CREATE TYPE {schema}.SPOT AS OBJECT (X NUMBER, Y NUMBER)"),
        &format!(
            "CREATE TABLE {schema}.ITEMS (ID NUMBER(10) PRIMARY KEY, LABEL VARCHAR2(10 CHAR), \
             AMOUNT NUMBER(12,2), WHERE_TO {schema}.SPOT)"
        ),
        &format!("INSERT INTO {schema}.ITEMS (ID, LABEL, AMOUNT) VALUES (1, 'one', 12.5)"),
    ]);
    let _target = Scratch::new(
        Engine::Postgres,
        &["DROP SCHEMA IF EXISTS kerno_ui_xfer_from_ora CASCADE"],
        &["CREATE SCHEMA kerno_ui_xfer_from_ora"],
    );
    let source = ConnectionConfig {
        user: user.into(),
        ..testing::config(Engine::Oracle)
    };
    let app = two_connections(cx, source, testing::config(Engine::Postgres));
    let dialog = app.transfer_dialog(cx, Some(&schema), Vec::new());
    app.wait_transfer_exactly(cx, &dialog, "tables");
    app.wait_until(cx, "the source's schemas", |app, cx| {
        app.has(cx, ("transfer-schema-name", 0usize))
    });
    app.click(cx, "transfer-next");
    app.click(cx, ("transfer-target", 1usize));
    app.wait_until(cx, "the target connection", |app, cx| {
        matches!(app.status(cx, 1), Status::Connected { .. })
    });
    app.replace_text(cx, "transfer-schema-field", "kerno_ui_xfer_from_ora");
    app.click(cx, "transfer-next");
    app.wait_until(cx, "the mapping", |app, cx| {
        let state = app.transfer_state(cx, &dialog);
        state.starts_with("mapping") && !state.contains("Reading")
    });
    let blocked = app.transfer_state(cx, &dialog);
    assert!(
        blocked.starts_with("mapping: ITEMS: `WHERE_TO") && blocked.contains("constructor"),
        "{blocked}"
    );
    app.click(cx, ("transfer-skip", 3usize));
    assert_eq!(app.transfer_state(cx, &dialog), "mapping");
    assert!(paints(&app, cx, "numeric(12,2)"));
    app.click(cx, "transfer-start");
    app.click(cx, "sql-confirm");
    let done = app.wait_transfer(cx, &dialog, "copied");
    assert!(done.contains("1 rows read, 1 written"), "{done}");
    assert_eq!(
        on_server(
            Engine::Postgres,
            "SELECT label || ' ' || amount FROM kerno_ui_xfer_from_ora.items"
        ),
        "one 12.50"
    );
}

/// D-174: 2,500 rows reach Oracle in batches of 1,000, each one 23ai
/// multi-row `INSERT … VALUES` of 1,000 rows in its own transaction (the
/// server takes it: the claim of D-174 run here); a copy cancelled once the
/// first batch is written stops there and leaves no transaction open on the
/// target. Mutation: the cancel check of `write` left out (every row of the
/// second table written).
#[test]
fn rows_reach_oracle_in_batches_and_a_cancel_stops_between_them() {
    if !testing::available(Engine::Postgres) || !testing::available(Engine::Oracle) {
        return;
    }
    let place = "kerno_test_xfer_pgorabatch";
    let _source = Scratch::new(
        Engine::Postgres,
        &[&format!("DROP SCHEMA IF EXISTS {place} CASCADE")],
        &[
            &format!("CREATE SCHEMA {place}"),
            &format!(
                "CREATE TABLE {place}.lines AS SELECT n AS id, 'line ' || n AS label \
                 FROM generate_series(1, 2500) AS n"
            ),
            &format!(
                "CREATE TABLE {place}.more AS SELECT n AS id, 'line ' || n AS label \
                 FROM generate_series(1, 5000) AS n"
            ),
        ],
    );
    let user = "kerno_test_xora_batch";
    let _user = oracle_user(user);
    let schema = user.to_ascii_uppercase();
    block_on(async move {
        let (postgres, oracle) = (session(Engine::Postgres).await, oracle_as(user).await);
        let plan = plan_for(
            &postgres,
            &oracle,
            &[TableRef::new(place, "lines")],
            &schema,
        )
        .await;
        assert_eq!(plan.batch_rows, 1_000);
        let batches = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = batches.clone();
        let report = copy(&postgres, &oracle, plan, Arc::default(), move |event| {
            if let TransferEvent::Rows { written, .. } = event {
                seen.lock().unwrap().push(written);
            }
        })
        .await;
        assert!(report.succeeded(), "{}", report.text());
        assert_eq!(*batches.lock().unwrap(), [1_000, 2_000, 2_500]);
        let count = rows(&oracle, "SELECT COUNT(*), SUM(ID) FROM LINES").await;
        assert_eq!(count[0][0].as_deref(), Some("2500"));
        assert_eq!(count[0][1].as_deref(), Some("3126250"));

        let plan = plan_for(&postgres, &oracle, &[TableRef::new(place, "more")], &schema).await;
        let cancel = Arc::new(AtomicBool::new(false));
        let asked = cancel.clone();
        let report = copy(&postgres, &oracle, plan, cancel, move |event| {
            if matches!(event, TransferEvent::Rows { .. }) {
                asked.store(true, Ordering::Release);
            }
        })
        .await;
        let table = &report.tables[0];
        assert_eq!(table.status, TableStatus::Cancelled, "{}", report.text());
        assert_eq!(table.written, 1_000);
        let count = rows(&oracle, "SELECT COUNT(*) FROM MORE").await;
        assert_eq!(count[0][0].as_deref(), Some("1000"));
        assert_eq!(oracle.tx_state(), kerno_core::TxState::Idle);
        postgres.close().await;
        oracle.close().await;
    });
}
