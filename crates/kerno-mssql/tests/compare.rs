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
use kerno_core::exec;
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
