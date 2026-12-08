//! The schema compare and the data compare with SQL Server on both sides
//! (K88 S5a, D-172), against `kerno-mssql`: two scratch databases with known
//! differences are compared, the script is run on the target the way the
//! query tab runs it (split on `;` and `GO`), and a second compare finds
//! nothing left. Each test skips when the container is down; its scratch
//! databases (`kerno_test_*`) are dropped also when a check fails.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kerno_core::compare::{self, Item, State};
use kerno_core::config::ConnectParams;
use kerno_core::data_compare::{self, Limits, Outcome, Request, Shape};
use kerno_core::exec;
use kerno_core::schema::TableRef;
use kerno_core::sql::{LexRules, split_statements};
use kerno_core::{Driver, Engine, Session, testing};
use kerno_mssql::MssqlDriver;

const MS: Engine = Engine::SqlServer;

async fn open_on(database: &str) -> Arc<dyn Session> {
    let params = ConnectParams {
        database: Some(database.into()),
        ..testing::params(MS)
    };
    MssqlDriver
        .connect(&params)
        .await
        .expect("connect to kerno-mssql")
}

async fn run(session: &Arc<dyn Session>, sql: &str) {
    exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Runs a script the way the query tab does: split on `;` and `GO` under
/// T-SQL's rules, one statement at a time.
async fn run_script(session: &Arc<dyn Session>, script: &str) {
    for span in split_statements(script, LexRules::MSSQL) {
        let sql = span.text(script);
        if let Err(error) = exec::collect(session.clone(), sql).await {
            panic!("{sql}: {error}\nin\n{script}");
        }
    }
}

/// Makes the scratch databases `names` empty, runs `checks`, then drops
/// them whether the checks passed or panicked (a panic is raised again).
async fn in_scratch(names: &[&str], checks: impl Future<Output = ()> + Send + 'static) {
    let drop = |name: &str| {
        assert!(name.starts_with("kerno_test_"), "{name}");
        format!(
            "USE kerno; IF DB_ID(N'{name}') IS NOT NULL BEGIN \
             ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
             DROP DATABASE [{name}]; END"
        )
    };
    let admin = open_on("kerno").await;
    for name in names {
        run(&admin, &drop(name)).await;
        run(&admin, &format!("CREATE DATABASE [{name}]")).await;
    }
    let outcome = tokio::spawn(checks).await;
    for name in names {
        run(&admin, &drop(name)).await;
    }
    admin.close().await;
    if let Err(failed) = outcome {
        std::panic::resume_unwind(failed.into_panic());
    }
}

// The schema compare -------------------------------------------------------------

const SOURCE: &str = "kerno_test_cmp_ms_a";
const TARGET: &str = "kerno_test_cmp_ms_b";

/// The model: keys, defaults, a check, an index, foreign keys, a view, a
/// function, a procedure and a trigger, every constraint named (SQL Server
/// names the others at random).
const SOURCE_SETUP: &[&str] = &[
    "CREATE TABLE dbo.customers (id int IDENTITY(1, 1) NOT NULL \
     CONSTRAINT customers_pkey PRIMARY KEY, email nvarchar(320) NOT NULL \
     CONSTRAINT customers_email_key UNIQUE, active bit NOT NULL \
     CONSTRAINT customers_active_df DEFAULT 1)",
    "CREATE TABLE dbo.orders (id int IDENTITY(1, 1) NOT NULL CONSTRAINT orders_pkey PRIMARY KEY, \
     customer_id int NOT NULL CONSTRAINT orders_customer_fk REFERENCES dbo.customers (id), \
     price decimal(12, 2) NOT NULL CONSTRAINT orders_price_df DEFAULT 0, \
     note nvarchar(200) NULL, CONSTRAINT orders_price_check CHECK (price >= 0))",
    "CREATE INDEX orders_customer_idx ON dbo.orders (customer_id)",
    "CREATE TABLE dbo.lines (id int NOT NULL CONSTRAINT lines_pkey PRIMARY KEY, \
     order_id int NOT NULL CONSTRAINT lines_order_fk REFERENCES dbo.orders (id))",
    "CREATE VIEW dbo.big_orders AS SELECT id, customer_id FROM dbo.orders WHERE customer_id > 100",
    "CREATE FUNCTION dbo.twice(@value int) RETURNS int AS BEGIN RETURN @value * 2; END",
    "CREATE PROCEDURE dbo.touch AS BEGIN SET NOCOUNT ON; SELECT 1 AS one; END",
    "CREATE TRIGGER dbo.orders_touch ON dbo.orders AFTER INSERT AS BEGIN SET NOCOUNT ON; END",
];

/// The target, unlike the model in each way the script must change.
const TARGET_SETUP: &[&str] = &[
    "CREATE TABLE dbo.Customers (id int IDENTITY(1, 1) NOT NULL \
     CONSTRAINT customers_pkey PRIMARY KEY, email nvarchar(320) NULL, active bit NOT NULL \
     CONSTRAINT customers_active_df DEFAULT 0)",
    "CREATE TABLE dbo.orders (id int IDENTITY(1, 1) NOT NULL CONSTRAINT orders_pkey PRIMARY KEY, \
     customer_id int NOT NULL, price decimal(10, 2) NOT NULL \
     CONSTRAINT orders_price_df DEFAULT 0, legacy nvarchar(10) NULL, \
     CONSTRAINT orders_price_check CHECK (price > 0))",
    "CREATE VIEW dbo.big_orders AS SELECT id, customer_id FROM dbo.orders WHERE customer_id > 50",
    "CREATE TRIGGER dbo.orders_touch ON dbo.orders AFTER UPDATE AS BEGIN SET NOCOUNT ON; END",
    "CREATE TABLE dbo.old_stuff (id int NOT NULL CONSTRAINT old_stuff_pkey PRIMARY KEY)",
    "CREATE VIEW dbo.old_view AS SELECT 1 AS one",
];

async fn read(session: &Arc<dyn Session>) -> compare::Side {
    compare::load(session.clone(), "dbo", |_| {}, &AtomicBool::new(false))
        .await
        .unwrap_or_else(|error| panic!("{error}"))
}

async fn compared(source: &Arc<dyn Session>, target: &Arc<dyn Session>) -> Vec<Item> {
    let (a, b) = (read(source).await, read(target).await);
    compare::compare(&a, &b, source.dialect(), target.dialect())
}

fn states(items: &[Item]) -> Vec<(String, State)> {
    items
        .iter()
        .map(|item| (item.name.clone(), item.state))
        .collect()
}

/// D-172: tables, columns, defaults, keys, indexes, foreign keys, checks,
/// views and modules by their text are compared between two SQL Server
/// databases, names without case (`Customers` is `customers`); the T-SQL
/// script, each statement in a batch of its own, brings the target to the
/// source, and a second compare is empty. Mutations: `Family::of` without
/// SQL Server (refused), names compared with case (`Customers` only in the
/// target), the script without `GO` (CREATE VIEW must be alone, 111).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_t_sql_script_brings_the_target_to_the_source() {
    if !testing::available(MS) {
        return;
    }
    assert_eq!(compare::refusal(MS, MS), None);
    in_scratch(&[SOURCE, TARGET], async {
        let (source, target) = (open_on(SOURCE).await, open_on(TARGET).await);
        for sql in SOURCE_SETUP {
            run(&source, sql).await;
        }
        for sql in TARGET_SETUP {
            run(&target, sql).await;
        }
        let items = compared(&source, &target).await;
        use State::*;
        assert_eq!(
            states(&items),
            [
                ("customers".into(), Different),
                ("lines".into(), OnlyInSource),
                ("old_stuff".into(), OnlyInTarget),
                ("orders".into(), Different),
                ("big_orders".into(), Different),
                ("old_view".into(), OnlyInTarget),
                ("twice".into(), OnlyInSource),
                ("touch".into(), OnlyInSource),
                ("orders_touch on orders".into(), Different),
            ],
            "{items:#?}"
        );
        let orders = items.iter().find(|item| item.name == "orders").unwrap();
        for difference in [
            "column `legacy` is only in the target",
            "column `note` is missing in the target",
            "index `orders_customer_idx` is missing in the target",
            "foreign key `orders_customer_fk` is missing in the target",
        ] {
            assert!(
                orders.differences.iter().any(|d| d == difference),
                "{difference} in {:#?}",
                orders.differences
            );
        }
        assert!(
            orders
                .differences
                .iter()
                .any(|d| d.starts_with("column `price`")),
            "{:#?}",
            orders.differences
        );

        let script = compare::script(&items, |_| true, true);
        assert!(script.contains("\nGO\n"), "{script}");
        run_script(&target, &script).await;
        let items = compared(&source, &target).await;
        let left: Vec<_> = items
            .iter()
            .filter(|item| item.state != State::Same)
            .map(|item| (item.name.clone(), item.differences.clone()))
            .collect();
        assert!(left.is_empty(), "{left:#?}\n{script}");
        assert_eq!(
            compare::script(&items, |_| true, true),
            "-- Nothing to change: the objects picked are the same on both sides.\n"
        );
        source.close().await;
        target.close().await;
    })
    .await;
}

// The data compare -----------------------------------------------------------------

const ROWS_A: &str = "kerno_test_dcmp_ms_a";
const ROWS_B: &str = "kerno_test_dcmp_ms_b";

/// Both sides' tables: an identity key, a text key held unique, money, a
/// 7-digit time, an offset, a bit, bytes, and the two columns the compare
/// leaves out (a sql_variant and a row version).
const ROWS_TABLES: &[&str] = &[
    "CREATE TABLE dbo.items (id int IDENTITY(1, 1) NOT NULL CONSTRAINT items_pkey PRIMARY KEY, \
     code nvarchar(20) NOT NULL, price money NOT NULL, at datetime2(7) NULL, \
     at_tz datetimeoffset(7) NULL, flag bit NULL, data varbinary(8) NULL, v sql_variant NULL, \
     rv rowversion)",
    "CREATE TABLE dbo.words (word nvarchar(20) COLLATE Latin1_General_100_CI_AS_SC NOT NULL \
     CONSTRAINT words_pkey PRIMARY KEY, \
     n int NULL)",
];

/// The rows of side `a` (the source) or the target.
fn rows_of(source: bool) -> Vec<String> {
    let items = "INSERT INTO dbo.items (id, code, price, at, at_tz, flag, data, v) VALUES";
    // The largest money, and one less on the target: the driver's float
    // reads both as ≈922337203685477.6 (D-156).
    let top = if source {
        "922337203685477.5807"
    } else {
        "922337203685477.5806"
    };
    let mut rows = vec![
        "SET IDENTITY_INSERT dbo.items ON".to_string(),
        format!(
            "{items} (1, N'one', {top}, '2024-01-01 10:00:00.1234567', \
             '2024-01-01 10:00:00 +01:00', 1, 0x0001, CAST(1 AS sql_variant)), \
             (2, N'two', -922337203685477.5808, NULL, NULL, 0, NULL, NULL)"
        ),
    ];
    rows.push(if source {
        format!(
            "{items} (3, N'three', 3.5, '2024-01-01 10:00:00.1234567', NULL, NULL, NULL, \
             CAST(N'x' AS sql_variant)), (4, N'four', 4, NULL, NULL, NULL, 0xFF, NULL)"
        )
    } else {
        // Row 3 differs in price and by the last digit of its time (and in
        // its sql_variant, which is not compared); 4 is missing; 6 is extra.
        format!(
            "{items} (3, N'three', 3.25, '2024-01-01 10:00:00.1234568', NULL, NULL, NULL, \
             CAST(2 AS sql_variant)), (6, N'six', 6, NULL, NULL, 1, NULL, NULL)"
        )
    });
    rows.push("SET IDENTITY_INSERT dbo.items OFF".into());
    // Keys in UTF-8 byte order on both sides: B, Z, a, a (tab), "a ", é,
    // U+FFFD, then the emoji; the target lacks the emoji and has its own.
    let words = |extra: &str| {
        format!(
            "INSERT INTO dbo.words (word, n) VALUES (N'a', 1), (N'B', 2), (N'é', 3), (N'Z', 4), \
             (N'a ' + N'x', 5), (N'a' + NCHAR(9), 6), (NCHAR(65533), 7), {extra}"
        )
    };
    rows.push(if source {
        words("(NCHAR(55357) + NCHAR(56832), 8)")
    } else {
        words("(N'zz', 9)")
    });
    rows
}

async fn rows_plan(
    source: &Arc<dyn Session>,
    target: &Arc<dyn Session>,
    table: &str,
) -> (data_compare::Plan, data_compare::Shape) {
    let table = TableRef::new("dbo", table);
    let a = source.table_structure(&table).await.unwrap();
    let b = target.table_structure(&table).await.unwrap();
    let shape = Shape::of(&a, &b).unwrap();
    let request = Request {
        source: table.clone(),
        target: table,
        key: shape.keys[0].clone(),
        columns: shape
            .shared
            .iter()
            .filter(|column| column.refused.is_none())
            .map(|column| column.name.clone())
            .collect(),
    };
    (data_compare::Plan::new(&request, &a, &b).unwrap(), shape)
}

async fn rows_compared(plan: &data_compare::Plan) -> Outcome {
    let sessions = [open_on(ROWS_A).await, open_on(ROWS_B).await];
    let outcome = data_compare::run(
        sessions.clone(),
        plan,
        Limits::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .await
    .unwrap_or_else(|error| panic!("{}: {error}", plan.source.name));
    for session in sessions {
        session.close().await;
    }
    outcome
}

/// Each difference as `mark key changed-columns`.
fn summary(plan: &data_compare::Plan, outcome: &Outcome) -> Vec<String> {
    outcome
        .rows
        .iter()
        .map(|row| {
            let (side, at) = match row.source {
                Some(at) => (0, at),
                None => (1, row.target.expect("a row on one side")),
            };
            let changed: Vec<&str> = row
                .changed
                .iter()
                .map(|&index| plan.columns[index as usize].name.as_str())
                .collect();
            format!(
                "{} {} {}",
                row.difference.mark().0,
                outcome.kept[side].text(at, 0).unwrap(),
                changed.join(",")
            )
            .trim_end()
            .to_string()
        })
        .collect()
}

/// D-172: the rows of two SQL Server tables are compared by the target's
/// key, in the UTF-8 byte order both sides are read in (a key of text, its
/// trailing space and tab and a character outside the BMP included); money
/// to its last digit and a time to its 7th; the three kinds of difference;
/// the sql_variant and the row version left out and said; the script, run
/// as the query tab runs it, makes a second compare empty (an identity key
/// written under IDENTITY_INSERT). Mutations: the text key ordered by the
/// column's collation (the merge stops: another order), money read as the
/// driver's float (the largest money is `≈` and compared different),
/// IDENTITY_INSERT left out of the script (544).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rows_of_two_sql_server_tables_are_compared_and_synced() {
    if !testing::available(MS) {
        return;
    }
    assert_eq!(data_compare::refusal(MS, MS), None);
    in_scratch(&[ROWS_A, ROWS_B], async {
        let (source, target) = (open_on(ROWS_A).await, open_on(ROWS_B).await);
        for sql in ROWS_TABLES {
            run(&source, sql).await;
            run(&target, sql).await;
        }
        for sql in rows_of(true) {
            run(&source, &sql).await;
        }
        for sql in rows_of(false) {
            run(&target, &sql).await;
        }

        let (items, shape) = rows_plan(&source, &target, "items").await;
        let left_out: Vec<(&str, &str)> = shape
            .shared
            .iter()
            .filter_map(|column| Some((column.name.as_str(), column.refused.as_deref()?)))
            .collect();
        assert_eq!(left_out.len(), 2, "{left_out:?}");
        assert!(left_out[0].0 == "v" && left_out[0].1.contains("sql_variant"));
        assert!(left_out[1].0 == "rv" && left_out[1].1.contains("row version"));
        let found = rows_compared(&items).await;
        assert_eq!(
            summary(&items, &found),
            ["≠ 1 price", "≠ 3 price,at", "+ 4", "− 6"],
            "{found:?}"
        );
        assert_eq!(found.counts.same, 1);

        let (words, _) = rows_plan(&source, &target, "words").await;
        let found_words = rows_compared(&words).await;
        assert_eq!(
            summary(&words, &found_words),
            ["− zz", "+ 😀"],
            "{found_words:?}"
        );
        assert_eq!(found_words.counts.same, 7);

        for (plan, outcome) in [(&items, &found), (&words, &found_words)] {
            let script = data_compare::script(plan, outcome, target.dialect(), true).unwrap();
            run_script(&target, &script).await;
            let again = rows_compared(plan).await;
            assert!(
                again.rows.is_empty(),
                "{script}\n{:?}",
                summary(plan, &again)
            );
        }
        source.close().await;
        target.close().await;
    })
    .await;
}

// D-186: case-sensitive databases, NUL and uniqueidentifier keys --------------------

const CS_A: &str = "kerno_test_f_cs_a";
const CS_B: &str = "kerno_test_f_cs_b";

/// One test at a time in `CS_A` and `CS_B`: two tests share the names, and
/// the test threads run them together.
static CASE_SENSITIVE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Makes `CS_A` and `CS_B` case sensitive (`_CS_`), then runs `checks`.
async fn in_case_sensitive(checks: impl Future<Output = ()> + Send + 'static) {
    let _one_at_a_time = CASE_SENSITIVE.lock().await;
    in_scratch(&[CS_A, CS_B], async {
        let admin = open_on("kerno").await;
        for name in [CS_A, CS_B] {
            let sql = format!("ALTER DATABASE [{name}] COLLATE Latin1_General_100_CS_AS");
            run(&admin, &sql).await;
        }
        admin.close().await;
        checks.await;
    })
    .await;
}

/// D-186: in a case-sensitive database (`_CS_`) `Item` and `ITEM` are two
/// tables: the compare reads the database's collation and matches names as
/// written there, so `ITEM` is only in the source and the target's `Item`,
/// the same on both sides, keeps its column and its row. Mutation: names
/// matched without case whatever the collation (D-172's rule).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_case_sensitive_database_keeps_names_that_differ_by_case_apart() {
    if !testing::available(MS) {
        return;
    }
    in_case_sensitive(async {
        let (source, target) = (open_on(CS_A).await, open_on(CS_B).await);
        run(&source, "CREATE TABLE dbo.Item (a int NOT NULL)").await;
        run(&source, "CREATE TABLE dbo.ITEM (b int NOT NULL)").await;
        run(&target, "CREATE TABLE dbo.Item (a int NOT NULL)").await;
        run(&target, "INSERT INTO dbo.Item VALUES (1)").await;
        let items = compared(&source, &target).await;
        let mut found = states(&items);
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            found,
            [
                ("ITEM".into(), State::OnlyInSource),
                ("Item".into(), State::Same)
            ],
            "{items:#?}"
        );
        let script = compare::script(&items, |_| true, true);
        run_script(&target, &script).await;
        let left: Vec<_> = compared(&source, &target)
            .await
            .into_iter()
            .filter(|item| item.state != State::Same)
            .map(|item| item.name)
            .collect();
        assert!(left.is_empty(), "{left:?}\n{script}");
        let kept = exec::collect(target.clone(), "SELECT a FROM dbo.Item").await;
        assert_eq!(kept.unwrap().results[0].row_count(), 1, "{script}");
        source.close().await;
        target.close().await;
    })
    .await;
}

/// D-186: keys are matched by their exact characters, then as the target's
/// collation holds them: a source key in `_CS_` holding `a` and `A` into a
/// target key without case holding `A` (`a` is held: no statement, said),
/// and one with a NUL, which every collation but a binary one ignores
/// (`a<NUL>b` is the target's `ab`: updated to the source's spelling, NUL
/// kept); a uniqueidentifier key, which SQL Server sorts by its last bytes
/// first, compared in the order of its text. The script runs whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys_are_matched_by_their_characters_whatever_the_collation() {
    if !testing::available(MS) {
        return;
    }
    in_case_sensitive(async {
        let (source, target) = (open_on(CS_A).await, open_on(CS_B).await);
        let k = |collation: &str| {
            format!(
                "CREATE TABLE dbo.k (k nvarchar(10) COLLATE {collation} NOT NULL PRIMARY KEY, \
                 n int NOT NULL)"
            )
        };
        let g = "CREATE TABLE dbo.g (id uniqueidentifier NOT NULL PRIMARY KEY, n int NOT NULL)";
        let guids = [
            "00000000-0000-0000-0000-000000000002",
            "00000000-0000-0000-0001-000000000000",
            "00000000-0000-0001-0000-000000000000",
            "00000001-0000-0000-0000-000000000000",
            "FFFFFFFF-0000-0000-0000-000000000001",
        ];
        let all: Vec<String> = guids.iter().map(|id| format!("('{id}', 1)")).collect();
        let theirs = format!(
            "('{}', 1), ('{}', 1), ('{}', 2), ('{}', 1)",
            guids[0], guids[2], guids[3], guids[4]
        );
        for sql in [
            k("Latin1_General_100_CS_AS"),
            "INSERT INTO dbo.k VALUES (N'a', 1), (N'A', 2), (N'a' + NCHAR(0) + N'b', 3), \
             (N'z', 4)"
                .into(),
            g.into(),
            format!("INSERT INTO dbo.g VALUES {}", all.join(", ")),
        ] {
            run(&source, &sql).await;
        }
        for sql in [
            k("Latin1_General_100_CI_AS"),
            "INSERT INTO dbo.k VALUES (N'A', 2), (N'ab', 3), (N'z', 5)".into(),
            g.into(),
            format!("INSERT INTO dbo.g VALUES {theirs}"),
        ] {
            run(&target, &sql).await;
        }
        let plan_of = |table: &'static str| {
            let (source, target) = (source.clone(), target.clone());
            async move {
                let at = TableRef::new("dbo", table);
                let a = source.table_structure(&at).await.unwrap();
                let b = target.table_structure(&at).await.unwrap();
                let shape = Shape::of(&a, &b).unwrap();
                let request = Request {
                    source: at.clone(),
                    target: at,
                    key: shape.keys[0].clone(),
                    columns: shape.shared.iter().map(|c| c.name.clone()).collect(),
                };
                data_compare::Plan::new(&request, &a, &b).unwrap()
            }
        };
        let rows_of = |plan: &data_compare::Plan| {
            let plan = plan.clone();
            async move {
                let sessions = [open_on(CS_A).await, open_on(CS_B).await];
                let outcome = data_compare::run(
                    sessions.clone(),
                    &plan,
                    Limits::default(),
                    |_| {},
                    &AtomicBool::new(false),
                )
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", plan.source.name));
                for session in sessions {
                    session.close().await;
                }
                outcome
            }
        };

        let g = plan_of("g").await;
        let found = rows_of(&g).await;
        let lines: Vec<String> = summary(&g, &found)
            .iter()
            .map(|l| l.to_lowercase())
            .collect();
        assert_eq!(
            lines,
            [
                "+ 00000000-0000-0000-0001-000000000000",
                "≠ 00000001-0000-0000-0000-000000000000 n"
            ]
        );
        let script = data_compare::script(&g, &found, target.dialect(), true).unwrap();
        run_script(&target, &script).await;
        assert!(rows_of(&g).await.rows.is_empty(), "{script}");

        let k = plan_of("k").await;
        let found = rows_of(&k).await;
        assert_eq!(summary(&k, &found), ["+ a", "≠ a\u{0}b", "≠ z n"]);
        let flags: Vec<(bool, bool)> = found.rows.iter().map(|r| (r.held, r.respelled)).collect();
        assert_eq!(flags, [(true, false), (false, true), (false, false)]);
        let script = data_compare::script(&k, &found, target.dialect(), true).unwrap();
        run_script(&target, &script).await;
        let held = exec::collect(target.clone(), "SELECT k, n FROM dbo.k ORDER BY n").await;
        let held = held.unwrap().results[0].rows();
        let text = |k: &str, n: &str| vec![Some(k.to_string()), Some(n.to_string())];
        assert_eq!(
            held,
            [text("A", "2"), text("a\u{0}b", "3"), text("z", "4")],
            "{script}"
        );
        source.close().await;
        target.close().await;
    })
    .await;
}

const LOB_A: &str = "kerno_test_f_lob_a";
const LOB_B: &str = "kerno_test_f_lob_b";

/// `body`'s value and the most this process's resident memory grew while
/// it ran, in MiB (sampled every 100 ms).
async fn peak_growth_mib<T>(body: impl Future<Output = T>) -> (T, u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let before = testing::resident_kb();
    let peak = Arc::new(AtomicU64::new(before));
    let done = Arc::new(AtomicBool::new(false));
    let sampler = std::thread::spawn({
        let (peak, done) = (peak.clone(), done.clone());
        move || {
            while !done.load(Ordering::Acquire) {
                peak.fetch_max(testing::resident_kb(), Ordering::AcqRel);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    });
    let value = body.await;
    done.store(true, Ordering::Release);
    sampler.join().unwrap();
    (
        value,
        peak.load(Ordering::Acquire).saturating_sub(before) / 1024,
    )
}

/// D-186: a value of 64 MiB (`varbinary(max)`). The copy to another SQL
/// Server database refuses it in words: its INSERT would be 256 MiB of
/// UTF-16 text, past the server's batch size, which closed the connection
/// ("No more packets in the wire"); the row of 32 MiB before it is in that
/// refused batch (batches are written at 16 MiB of text), the first row is
/// written. The compare reads it whole: the same on both sides, then
/// differing in its last byte, which it finds and does not keep (past its
/// 64 MiB of kept rows; the script says so). The memory each costs is
/// printed (`--nocapture`) and bounded. Mutation: the batch-size check off
/// (the connection closed, a raw message).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_value_of_64_mib_is_copied_and_compared_within_a_bound() {
    use kerno_core::transfer::{self, TableStatus, TableTransfer, TransferPlan};
    if !testing::available(MS) {
        return;
    }
    in_scratch(&[LOB_A, LOB_B], async {
        let (source, target) = (open_on(LOB_A).await, open_on(LOB_B).await);
        let big = |byte: &str, size: u32| {
            format!("CAST(REPLICATE(CAST('{byte}' AS varchar(max)), {size}) AS varbinary(max))")
        };
        run(
            &source,
            "CREATE TABLE dbo.big (id int NOT NULL PRIMARY KEY, v varbinary(max) NULL)",
        )
        .await;
        run(
            &source,
            &format!(
                "INSERT INTO dbo.big VALUES (1, 0x01), (2, {}), (3, {})",
                big("b", 32 << 20),
                big("a", 64 << 20)
            ),
        )
        .await;
        let at = TableRef::new("dbo", "big");
        // The target's table made by the server itself.
        let made = format!(
            "SELECT * INTO dbo.big FROM {LOB_A}.dbo.big; \
             ALTER TABLE dbo.big ADD PRIMARY KEY (id)"
        );
        run(&target, &made).await;
        let a = source.table_structure(&at).await.unwrap();
        let b = target.table_structure(&at).await.unwrap();
        let shape = Shape::of(&a, &b).unwrap();
        let request = Request {
            source: at.clone(),
            target: at.clone(),
            key: shape.keys[0].clone(),
            columns: vec!["v".into()],
        };
        let plan = data_compare::Plan::new(&request, &a, &b).unwrap();
        let cancel = AtomicBool::new(false);
        let compare = || {
            data_compare::run(
                [source.clone(), target.clone()],
                &plan,
                Limits::default(),
                |_| {},
                &cancel,
            )
        };
        run(
            &target,
            "UPDATE dbo.big SET v = SUBSTRING(v, 1, 67108863) + 0x62 WHERE id = 3",
        )
        .await;
        let (differing, compare_mib) = peak_growth_mib(compare()).await;
        let differing = differing.unwrap();
        assert_eq!(differing.counts.differences(), 1);
        assert!(differing.rows.is_empty() && !differing.complete);
        let script = data_compare::script(&plan, &differing, target.dialect(), true).unwrap();
        assert!(
            script.contains("The 1 differences found were not kept"),
            "{script}"
        );
        run(
            &target,
            &format!(
                "UPDATE dbo.big SET v = (SELECT v FROM {LOB_A}.dbo.big WHERE id = 3) WHERE id = 3"
            ),
        )
        .await;
        let same = compare().await.unwrap();
        assert!(same.rows.is_empty() && same.complete);

        // The copy, into a schema of its own.
        run(&target, "CREATE SCHEMA copied").await;
        let structure = source.table_structure(&at).await.unwrap();
        let table = TableTransfer::new(MS, MS, at, &structure);
        let (report, copy_mib) = peak_growth_mib(transfer::run(
            source.clone(),
            target.clone(),
            TransferPlan::new(vec![table], "copied"),
            |_| {},
            Arc::default(),
        ))
        .await;
        let report = report.unwrap();
        let outcome = &report.tables[0];
        let refused = matches!(
            &outcome.status,
            TableStatus::Failed { error, .. } if error.contains("too large to send to SQL Server")
        );
        assert!(refused && outcome.written == 1, "{report:?}");
        // The target session is still usable.
        run(&target, "SELECT COUNT(*) FROM copied.big").await;
        eprintln!("64 MiB value: compare grew {compare_mib} MiB, copy grew {copy_mib} MiB");
        assert!(
            copy_mib < 1024 && compare_mib < 1024,
            "{copy_mib} {compare_mib}"
        );
        source.close().await;
        target.close().await;
    })
    .await;
}
