//! Legacy PostgreSQL servers (K84): 9.1, 9.2, 9.6 and 12, reached by the
//! same driver as 17, which reads the server's version at connect and
//! adapts (`Capabilities`). Every test runs once per legacy container that
//! is up (`scripts/test-env.sh up --legacy`): 9.1 to 9.6 on the fixture of
//! `tests/fixtures/postgres-legacy`, 12 on that of `kerno-postgres`; scratch
//! schemas are named `kerno_test_k84_*` and dropped at the end, and again at
//! the start (what a failed run left). Skipped with a message when the
//! containers are down.

mod common;

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;

use common::{exec_ok, run, scalar};
use kerno_core::config::{ConnectParams, ConnectionConfig, Engine, Secret, TlsConfig, TlsMode};
use kerno_core::error::{FailureKind, OLD_SERVER_TLS};
use kerno_core::exec::{self, ExecEvent, RowLimit};
use kerno_core::maintenance::{Maintenance, VacuumOptions};
use kerno_core::schema::{
    Change, ColumnGeneration, ObjectRef, RelationKind, RoutineKind, TableRef, Tie, TypeShape,
};
use kerno_core::sql::{CellValue, RowChange, apply_edits, edit_statements};
use kerno_core::table_draft::{AutoIncrement, ColumnDraft, TableChange, TableDraft};
use kerno_core::{AdminView, Error, Session, TxState, TypeKind, testing};

/// The legacy servers that are up, each with a session on `kerno`.
async fn servers() -> Vec<(&'static str, ConnectParams, Arc<dyn Session>)> {
    let mut found = Vec::new();
    for (name, params) in testing::legacy_postgres() {
        let session = common::connect(&params)
            .await
            .unwrap_or_else(|error| panic!("connect to {name}: {error}"));
        found.push((name, params, session));
    }
    found
}

/// `(major, minor)` of the session's server: `(9, 2)`, `(12, 22)`.
fn release(session: &Arc<dyn Session>) -> (u32, u32) {
    let (major, minor, _) = session.server().version_number;
    (major, minor)
}

/// Whether the server is seeded with the legacy fixture (9.x) or with
/// kerno-postgres's (12).
fn legacy_fixture(session: &Arc<dyn Session>) -> bool {
    release(session) < (10, 0)
}

/// Runs `body` with the scratch schemas `kerno_test_k84_<test>` made on the
/// server of `params`, then drops them on a session of its own, whether
/// `body` passed or panicked (a panic inside a transaction leaves the
/// test's session unusable).
async fn in_scratch<F: Future<Output = ()>>(
    params: &ConnectParams,
    tests: &[&str],
    body: impl FnOnce(Vec<String>) -> F,
) {
    let schemas: Vec<String> = (tests.iter())
        .map(|test| format!("kerno_test_k84_{test}"))
        .collect();
    let admin = common::connect(params).await.unwrap();
    let cleanup: Vec<String> = (schemas.iter())
        .map(|schema| format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .collect();
    for (sql, schema) in cleanup.iter().zip(&schemas) {
        exec_ok(&admin, sql).await;
        exec_ok(&admin, &format!("CREATE SCHEMA {schema}")).await;
    }
    let outcome = AssertUnwindSafe(body(schemas)).catch_unwind().await;
    let mut left = Vec::new();
    for sql in &cleanup {
        if let Err(error) = run(&admin, sql).await {
            left.push(format!("{sql}: {error}"));
        }
    }
    admin.close().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(
        left.is_empty(),
        "the scratch schemas were not dropped: {left:?}"
    );
}

/// K84: an old server connects, says what it is ("PostgreSQL 9.2.23"), and
/// what every session runs works there: the version, the isolation level, a
/// backslash in a literal, the application name (9.0), text that is not
/// ASCII; the "password" and "trust" methods sign in as md5 does.
/// Mutation: `named` giving the banner back: the name holds the build.
#[tokio::test]
async fn a_legacy_server_connects_and_runs_what_every_session_runs() {
    for (name, params, session) in servers().await {
        eprintln!("--- {name}: {}", session.server().version);
        let server = session.server().clone();
        assert_eq!(session.engine(), Engine::Postgres);
        let expected = name.trim_start_matches("kerno-pg");
        let (major, minor, patch) = server.version_number;
        let named = if major >= 10 {
            assert_eq!(major.to_string(), expected, "{name}");
            format!("PostgreSQL {major}.{minor}")
        } else {
            assert_eq!(format!("{major}{minor}"), expected, "{name}");
            format!("PostgreSQL {major}.{minor}.{patch}")
        };
        assert_eq!(server.named(Engine::Postgres), named);
        assert_eq!(session.database().as_deref(), Some("kerno"));
        assert_eq!(session.schema().as_deref(), Some("public"));
        session.ping().await.unwrap();
        assert_eq!(
            scalar(&session, session.dialect().isolation_sql()).await,
            "read committed"
        );
        assert_eq!(
            scalar(&session, "SELECT current_setting('application_name')").await,
            "Kerno"
        );
        for text in [r"C:\temp\new", "caf\u{e9} \\ Gr\u{fc}\u{df}e"] {
            let sql = format!("SELECT {}", session.dialect().quote_string(text));
            assert_eq!(scalar(&session, &sql).await, text, "{name}: {sql}");
        }
        let text = scalar(&session, "SELECT c_text FROM public.all_types WHERE id = 1").await;
        assert!(text.contains("caf\u{e9}"), "{name}: {text}");
        if legacy_fixture(&session) {
            for (user, password) in [
                ("kerno_plain", Some("kerno_plain_pw")),
                ("kerno_trust", None),
            ] {
                let other = common::connect(&ConnectParams {
                    user: user.into(),
                    password: password.map(Secret::new),
                    ..params.clone()
                })
                .await
                .unwrap_or_else(|error| panic!("{name}: {user}: {error}"));
                assert_eq!(scalar(&other, "SELECT current_user").await, user);
                other.close().await;
            }
        }
        session.close().await;
    }
}

/// K84: a read-only connection opens on every legacy server, and the server
/// refuses a write itself (`default_transaction_read_only`, older than 9.1).
#[tokio::test]
async fn a_read_only_connection_is_read_only() {
    for (name, params, _) in servers().await {
        eprintln!("--- {name}");
        let session = common::connect(&ConnectParams {
            read_only: true,
            ..params.clone()
        })
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(session.dialect().read_only_session_sql().is_some());
        let error = common::db_error(
            &session,
            "INSERT INTO shop.audit_log (happened_at, actor, action) VALUES (now(), 'k84', 'x')",
        )
        .await;
        assert_eq!(error.code.as_deref(), Some("25006"), "{name}");
        session.close().await;
    }
}

fn tls(mode: TlsMode) -> TlsConfig {
    TlsConfig {
        mode,
        ca_file: Some(testing::generated("tls/ca.crt")),
        ..TlsConfig::default()
    }
}

/// K84: TLS on the legacy servers. From 9.4 a server offers ECDHE and is
/// used as 17 is, verified against the test CA; before, it offers DHE and
/// RSA key exchanges only, which rustls refuses: `prefer` goes on without
/// TLS (and its cancel request with it), the other modes say why in plain
/// words. Mutation: `old_server_tls` answering false: `prefer` fails on 9.1
/// and 9.2 with the handshake's own error.
#[tokio::test]
async fn an_old_tls_is_left_by_prefer_and_explained_by_the_strict_modes() {
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let with = |mode| ConnectParams {
            tls: tls(mode),
            ..params.clone()
        };
        let preferred = common::connect(&with(TlsMode::Prefer))
            .await
            .unwrap_or_else(|error| panic!("{name}: prefer: {error}"));
        let mut sleep = exec::run(
            preferred.clone(),
            "SELECT pg_sleep(60)".into(),
            RowLimit::All,
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        preferred.cancel().await.unwrap();
        let cancelled = loop {
            match common::next_event(&mut sleep).await {
                Some(ExecEvent::Finished(result)) => break result,
                Some(_) => {}
                None => panic!("{name}: ended without Finished"),
            }
        };
        assert!(cancelled.is_err(), "{name}: the sleep was not cancelled");
        let ecdhe = release(&session) >= (9, 4);
        if ecdhe {
            assert_eq!(
                scalar(
                    &preferred,
                    "SELECT ssl FROM pg_catalog.pg_stat_ssl WHERE pid = pg_backend_pid()"
                )
                .await,
                "t",
                "{name}: prefer used TLS"
            );
        }
        preferred.close().await;
        for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
            match common::connect(&with(mode)).await {
                Ok(strict) => {
                    assert!(ecdhe, "{name}: {mode:?} connected");
                    strict.close().await;
                }
                Err(error) => {
                    assert!(!ecdhe, "{name}: {mode:?}: {error}");
                    assert!(matches!(error, Error::Tls(_)), "{name}: {error:?}");
                    assert!(error.to_string().contains(OLD_SERVER_TLS), "{error}");
                    let explained = kerno_core::error::explain(
                        &error.to_string(),
                        &ConnectionConfig::new(Engine::Postgres),
                    );
                    assert_eq!(explained.kind, FailureKind::Tls);
                    assert!(explained.next_step.contains("prefer"), "{explained:?}");
                }
            }
        }
        session.close().await;
    }
}

/// K84: results stream, and a running statement is cancelled by a cancel
/// request, on every legacy server.
#[tokio::test]
async fn results_stream_and_a_statement_is_cancelled() {
    for (name, _, session) in servers().await {
        eprintln!("--- {name}");
        let collected = run(&session, "SELECT g FROM generate_series(1, 20000) g")
            .await
            .unwrap();
        let rows: usize = collected.results[0]
            .batches
            .iter()
            .map(|batch| batch.row_count())
            .sum();
        assert_eq!(rows, 20000, "{name}");

        let mut execution = exec::run(session.clone(), "SELECT pg_sleep(60)".into(), RowLimit::All);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        session.cancel().await.unwrap();
        loop {
            match common::next_event(&mut execution).await {
                Some(ExecEvent::Finished(result)) => {
                    let error = result.unwrap_err();
                    assert_eq!(error.db().and_then(|db| db.code.as_deref()), Some("57014"));
                    break;
                }
                Some(_) => {}
                None => panic!("{name}: ended without Finished"),
            }
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        assert_eq!(scalar(&session, "SELECT 1").await, "1");
        session.close().await;
    }
}

/// K84: the navigator's reads work on every legacy server and list what the
/// release has: materialized views from 9.3, json from 9.2, jsonb from 9.4,
/// sequences without pg_sequences before 10 (their last value unread),
/// routines without `prokind` before 11, a table's structure, the completion
/// catalog, the extensions, and every DDL. Mutations: `json_agg` in place of
/// `array_agg` in the enum labels (9.1 and 9.2: "function json_agg does not
/// exist"); `prokind` set on every server ("column p.prokind does not
/// exist" on 9.x); `sequence_catalog` set ("relation pg_sequences does not
/// exist").
#[tokio::test]
async fn the_catalog_is_read_on_every_legacy_server() {
    for (name, _, session) in servers().await {
        eprintln!("--- {name}");
        let databases = session.databases().await.unwrap();
        assert!(
            databases
                .iter()
                .any(|d| d.name == "kerno" && d.size_bytes.is_some())
        );
        assert!(databases.iter().any(|d| d.name == "kerno_other"));
        let schemas = session.schemas().await.unwrap();
        assert!(schemas.iter().any(|s| s.name == "shop" && !s.is_system));

        let objects = common::fixture_objects(session.objects("shop").await.unwrap());
        let relation = |table: &str| objects.relations.iter().find(|r| r.name == table);
        assert_eq!(relation("orders").unwrap().kind, RelationKind::Table);
        assert_eq!(relation("order_totals").unwrap().kind, RelationKind::View);
        assert!(objects.relations.iter().all(|r| !r.is_partition));
        assert_eq!(
            relation("product_sales").map(|r| r.kind),
            (release(&session) >= (9, 3)).then_some(RelationKind::MaterializedView),
            "{name}"
        );
        let routine = |routine: &str| objects.routines.iter().find(|r| r.name == routine);
        let lifetime = routine("customer_lifetime_value").unwrap();
        assert_eq!(lifetime.kind, RoutineKind::Function);
        assert_eq!(lifetime.returns.as_deref(), Some("numeric"));
        assert_eq!(lifetime.identity_arguments, "p_customer_id bigint");
        if legacy_fixture(&session) {
            assert_eq!(
                routine("text_concat").unwrap().kind,
                RoutineKind::Aggregate,
                "{name}"
            );
        } else {
            assert_eq!(
                routine("cancel_stale_orders").unwrap().kind,
                RoutineKind::Procedure
            );
        }
        let invoices = (objects.sequences.iter())
            .find(|s| s.name == "invoice_number_seq")
            .unwrap();
        assert_eq!(invoices.start.as_deref(), Some("1000"), "{name}");
        assert_eq!(invoices.increment.as_deref(), Some("1"));
        assert_eq!(invoices.data_type.as_deref(), Some("bigint"));
        let status = objects
            .types
            .iter()
            .find(|t| t.name == "order_status")
            .unwrap();
        assert!(
            matches!(&status.shape, TypeShape::Enum(labels) if labels[0] == "pending" && labels.len() == 6),
            "{name}: {:?}",
            status.shape
        );
        let address = objects.types.iter().find(|t| t.name == "address").unwrap();
        assert!(
            matches!(&address.shape, TypeShape::Composite(fields) if fields[3] == ("country".to_string(), "character(2)".to_string())),
            "{name}: {:?}",
            address.shape
        );
        let email = objects.types.iter().find(|t| t.name == "email").unwrap();
        assert!(
            matches!(&email.shape, TypeShape::Domain { base, checks } if base == "text" && checks.len() == 1),
            "{name}: {:?}",
            email.shape
        );
        assert_eq!(objects.triggers.len(), 2, "{name}");

        let products = session
            .table_structure(&TableRef::new("shop", "products"))
            .await
            .unwrap();
        assert_eq!(products.columns[0].name, "id");
        assert_eq!(products.columns[0].primary_key_position, Some(1));
        let sku = products
            .indexes
            .iter()
            .find(|i| i.name == "products_sku_key")
            .unwrap();
        assert!(sku.unique && sku.backs_constraint);
        assert_eq!(sku.columns, ["sku"]);
        let partial = (products.indexes.iter())
            .find(|i| i.name == "products_active_price_idx")
            .unwrap();
        assert_eq!(partial.predicate.as_deref(), Some("NOT discontinued"));
        assert_eq!(products.foreign_keys.len(), 1);
        assert_eq!(products.foreign_keys[0].columns, ["category_id"]);
        assert_eq!(products.foreign_keys[0].referenced_table.name, "categories");
        assert!(
            products
                .constraints
                .iter()
                .any(|c| c.name == "products_stock_check")
        );
        let items = session
            .table_structure(&TableRef::new("shop", "order_items"))
            .await
            .unwrap();
        let key: Vec<_> = (items.columns.iter())
            .filter_map(|c| Some((c.primary_key_position?, c.name.as_str())))
            .collect();
        assert_eq!(key, [(1, "order_id"), (2, "line_no")], "{name}");
        let customers = session
            .table_structure(&TableRef::new("shop", "customers"))
            .await
            .unwrap();
        let id = &customers.columns[0];
        let numbering = if legacy_fixture(&session) {
            ColumnGeneration::AutoIncrement
        } else {
            ColumnGeneration::IdentityAlways
        };
        assert_eq!(id.generation, Some(numbering), "{name}");
        assert_eq!(
            customers.comment.as_deref(),
            Some("People who can place orders")
        );
        let all_types = session
            .table_structure(&TableRef::new("public", "all_types"))
            .await
            .unwrap();
        let has = |column: &str| all_types.columns.iter().any(|c| c.name == column);
        assert_eq!(has("c_json"), release(&session) >= (9, 2), "{name}");
        assert_eq!(has("c_int4range"), release(&session) >= (9, 2), "{name}");
        assert_eq!(has("c_jsonb"), release(&session) >= (9, 4), "{name}");
        let mood = all_types
            .columns
            .iter()
            .find(|c| c.name == "c_enum")
            .unwrap();
        assert_eq!(mood.enum_values, ["sad", "ok", "happy"]);

        let catalog = session.completion_catalog().await.unwrap();
        assert!(catalog.schemas.iter().any(|s| {
            s.name == "shop"
                && s.relations
                    .iter()
                    .any(|r| r.name == "orders" && !r.foreign_keys.is_empty())
        }));
        assert!(catalog.search_path.iter().any(|s| s == "public"), "{name}");
        let extensions = session.extensions().await.unwrap();
        let hstore = extensions.iter().find(|e| e.name == "hstore").unwrap();
        assert!(hstore.installed_version.is_some() && !hstore.versions.is_empty());

        let shop = |t: &str| TableRef::new("shop", t);
        for object in [
            ObjectRef::Relation(shop("products"), RelationKind::Table),
            ObjectRef::Relation(shop("order_totals"), RelationKind::View),
            ObjectRef::Routine {
                schema: "shop".into(),
                name: "customer_lifetime_value".into(),
                kind: RoutineKind::Function,
                identity_arguments: "p_customer_id bigint".into(),
            },
            ObjectRef::Sequence(shop("invoice_number_seq")),
            ObjectRef::Type(shop("order_status")),
            ObjectRef::Type(shop("address")),
            ObjectRef::Type(shop("email")),
            ObjectRef::Trigger {
                table: shop("orders"),
                name: "orders_log_status".into(),
            },
            ObjectRef::Index {
                table: shop("products"),
                name: "products_sku_key".into(),
            },
            ObjectRef::Schema("shop".into()),
            ObjectRef::Database("kerno".into()),
        ] {
            let ddl = session
                .ddl(&object)
                .await
                .unwrap_or_else(|error| panic!("{name}: {object:?}: {error}"));
            assert!(ddl.contains("CREATE"), "{name}: {ddl}");
        }
        if release(&session) >= (9, 3) {
            let matview = session
                .ddl(&ObjectRef::Relation(
                    shop("product_sales"),
                    RelationKind::MaterializedView,
                ))
                .await
                .unwrap();
            assert!(matview.contains("WITH DATA"), "{name}: {matview}");
        }
        // Before 10 a sequence is a bigint and `CREATE SEQUENCE` has no AS.
        let sequence = session
            .ddl(&ObjectRef::Sequence(shop("invoice_number_seq")))
            .await
            .unwrap();
        assert!(sequence.contains("START WITH 1000"), "{sequence}");
        assert_eq!(sequence.contains("AS bigint"), !legacy_fixture(&session));
        let table = session
            .ddl(&ObjectRef::Relation(shop("customers"), RelationKind::Table))
            .await
            .unwrap();
        // The DDL runs on the server it was read from, under another name,
        // in a transaction rolled back: nothing of the fixture is touched.
        let copy = table
            .replace("\"shop\".\"customers\"", "kerno_test_k84_ddl.customers")
            .replace("shop.customers", "kerno_test_k84_ddl.customers")
            .replace("shop.email", "text");
        assert!(
            !copy.contains("customers\"") && !copy.contains(" shop.c"),
            "{copy}"
        );
        exec_ok(&session, "BEGIN").await;
        exec_ok(&session, "CREATE SCHEMA kerno_test_k84_ddl").await;
        let outcome = run(&session, &copy).await;
        exec_ok(&session, "ROLLBACK").await;
        outcome.unwrap_or_else(|error| panic!("{name}: {error}\n{copy}"));

        let dialect = session.dialect();
        let products = shop("products");
        for sql in [
            dialect
                .properties_sql(&products, RelationKind::Table)
                .unwrap(),
            dialect.database_properties_sql("kerno").unwrap(),
            dialect.database_options_sql().unwrap().to_string(),
            dialect.schema_properties_sql("shop").unwrap(),
            dialect.estimated_rows_sql(&products),
        ] {
            run(&session, &sql)
                .await
                .unwrap_or_else(|error| panic!("{name}: {sql}: {error}"));
        }
        session.close().await;
    }
}

/// K84: every type an old server has is read and written back through the
/// edit statements, in a transaction: an update of every column, an insert
/// of a whole row, its delete.
#[tokio::test]
async fn every_type_round_trips_through_an_edit() {
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let session = &session;
        in_scratch(&params, &["types"], |schemas| async move {
            every_type_in(name, session, &schemas[0]).await;
        })
        .await;
        session.close().await;
    }
}

async fn every_type_in(name: &str, session: &Arc<dyn Session>, schema: &str) {
    {
        let schema = schema.to_string();
        exec_ok(
            session,
            &format!("CREATE TABLE {schema}.all_types (LIKE public.all_types INCLUDING ALL)"),
        )
        .await;
        exec_ok(
            session,
            &format!("INSERT INTO {schema}.all_types SELECT * FROM public.all_types"),
        )
        .await;
        let table = TableRef::new(schema.clone(), "all_types");
        let structure = session.table_structure(&table).await.unwrap();
        let read = |id: u32| {
            let session = session.clone();
            let schema = schema.clone();
            async move {
                let collected = run(
                    &session,
                    &format!("SELECT * FROM {schema}.all_types WHERE id = {id}"),
                )
                .await
                .unwrap();
                let result = &collected.results[0];
                let batch = &result.batches[0];
                result
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(index, column)| {
                        let value = match batch.cell(0, index) {
                            None => CellValue::Null,
                            Some(bytes) if column.kind == TypeKind::Binary => {
                                CellValue::Bytes(bytes.to_vec())
                            }
                            Some(bytes) => {
                                CellValue::Text(String::from_utf8(bytes.to_vec()).unwrap())
                            }
                        };
                        (column.name.clone(), value)
                    })
                    .collect::<Vec<_>>()
            }
        };
        for source in [1, 3] {
            let original = read(source).await;
            let set: Vec<(String, CellValue)> = (original.iter())
                .filter(|(n, _)| n != "id")
                .cloned()
                .collect();
            let changes = [RowChange::Update {
                key: vec![("id".into(), CellValue::Text("2".into()))],
                set,
            }];
            let statements =
                edit_statements(session.dialect(), &table, &structure.columns, &changes).unwrap();
            apply_edits(session, &statements)
                .await
                .unwrap_or_else(|failure| panic!("{name}: {failure}\n{}", statements.join("\n")));
            let copied = read(2).await;
            assert_eq!(&copied[1..], &original[1..], "{name}: row {source}");
            assert_eq!(session.tx_state(), TxState::Idle);
        }
        // A whole row inserted, then deleted by its key.
        let original = read(1).await;
        let values: Vec<(String, CellValue)> = (original.iter().cloned())
            .map(|(n, v)| {
                let v = if n == "id" {
                    CellValue::Text("4".into())
                } else {
                    v
                };
                (n, v)
            })
            .collect();
        let key = vec![("id".into(), CellValue::Text("4".into()))];
        for (changes, rows) in [
            (vec![RowChange::Insert { values }], "4"),
            (vec![RowChange::Delete { key }], "3"),
        ] {
            let statements =
                edit_statements(session.dialect(), &table, &structure.columns, &changes).unwrap();
            apply_edits(session, &statements)
                .await
                .unwrap_or_else(|failure| panic!("{name}: {failure}\n{}", statements.join("\n")));
            let count = format!("SELECT count(*) FROM {schema}.all_types");
            assert_eq!(scalar(session, &count).await, rows, "{name}");
            if rows == "4" {
                assert_eq!(
                    &read(4).await[1..],
                    &original[1..],
                    "{name}: the inserted row"
                );
            }
        }
    }
}

/// K84: every administration list runs on every legacy server, without
/// what its release lacks (`procpid` and `current_query` before 9.2, no wait
/// events before 9.6, no lock waits list before 9.6, no `backend_type`
/// before 10, no `waitstart` before 14); a session is cancelled and ended.
/// Mutations: `activity_state` set on every server (9.1: "column a.pid does
/// not exist"); `lock_wait_start` set (9.6 and 12: "column l.waitstart does
/// not exist"); the Grants list of before K84, `aclexplode` beside its table
/// in FROM (9.1, 9.2: "function expression in FROM cannot refer to other
/// relations of same query level").
#[tokio::test]
async fn the_administration_lists_run_on_every_legacy_server() {
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let other = common::connect(&params).await.unwrap();
        let id = scalar(&other, "SELECT pg_backend_pid()").await;
        for view in [
            AdminView::Sessions,
            AdminView::Roles,
            AdminView::Grants,
            AdminView::DatabaseSizes,
            AdminView::TableSizes,
            AdminView::Settings,
            AdminView::Locks,
        ] {
            let Some(sql) = session.admin_query(view) else {
                assert!(
                    view == AdminView::Locks && release(&session) < (9, 6),
                    "{name}: no {view:?}"
                );
                continue;
            };
            let collected = run(&session, &sql)
                .await
                .unwrap_or_else(|error| panic!("{name}: {view:?}: {error}"));
            let rows = collected.results[0].rows();
            assert!(
                view == AdminView::Locks || !rows.is_empty(),
                "{name}: {view:?} is empty"
            );
            if view == AdminView::Sessions {
                let row = (rows.iter())
                    .find(|row| row[0].as_deref() == Some(id.as_str()))
                    .unwrap_or_else(|| panic!("{name}: the other session is not listed"));
                assert_eq!(row[5].as_deref(), Some("idle"), "{name}: {row:?}");
                assert_eq!(row[3].as_deref(), Some("Kerno"), "{name}: {row:?}");
            }
        }
        session.cancel_session(&id).await.unwrap();
        session.terminate_session(&id).await.unwrap();
        let mut gone = None;
        for _ in 0..50 {
            gone = other.gone().await;
            if gone.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            gone.is_some(),
            "{name}: the ended session is not seen as gone"
        );
        session.close().await;
    }
}

/// K84: a plan in JSON on every release (9.0), with its execution time
/// ("Total Runtime" before 9.4). Mutation: the "Total Runtime" fallback
/// removed: no execution time on 9.1 and 9.2.
#[tokio::test]
async fn plans_are_read_on_every_legacy_server() {
    for (name, _, session) in servers().await {
        eprintln!("--- {name}");
        let dialect = session.dialect();
        assert_eq!(dialect.explain_unavailable(true), None);
        for analyze in [false, true] {
            let sql = dialect.explain("SELECT * FROM shop.orders WHERE id = 1", analyze);
            let output = scalar(&session, &sql).await;
            let plan = dialect
                .parse_plan(&output, analyze)
                .unwrap_or_else(|error| panic!("{name}: {error}\n{output}"));
            assert!(!plan.root.operation.is_empty(), "{name}");
            if analyze {
                assert!(plan.execution_ms.is_some(), "{name}: {output}");
                assert!(plan.root.actual_rows.is_some(), "{name}");
            }
        }
        session.close().await;
    }
}

/// K84: what a drop or a rename reaches is read from 9.3 (LATERAL,
/// `pg_identify_object`); before, it is said in words naming both
/// releases, never a syntax error. Mutation: the gate of `dependents`
/// removed: 9.1 and 9.2 answer with the server's syntax error.
#[tokio::test]
async fn what_a_drop_reaches_or_words_where_the_server_cannot_say() {
    for (name, _, session) in servers().await {
        eprintln!("--- {name}");
        let drop = Change::Drop {
            object: ObjectRef::Relation(TableRef::new("shop", "orders"), RelationKind::Table),
            cascade: false,
        };
        match session.dependents(&drop).await {
            Ok(found) => {
                assert!(release(&session) >= (9, 3), "{name}");
                assert!(
                    found.iter().any(|d| d.tie == Tie::Blocks
                        && d.kind == "foreign key"
                        && d.name.contains("order_items")),
                    "{name}: {found:?}"
                );
                assert!(
                    found
                        .iter()
                        .any(|d| d.kind == "view" && d.name == "shop.order_totals"),
                    "{name}: {found:?}"
                );
            }
            Err(Error::Unsupported(message)) => {
                assert!(release(&session) < (9, 3), "{name}: {message}");
                let version = session.server().named(Engine::Postgres);
                assert!(
                    message.contains("PostgreSQL 9.3 or later") && message.contains(&version),
                    "{message}"
                );
            }
            Err(other) => panic!("{name}: {other}"),
        }
        session.close().await;
    }
}

/// K84: what the structure editor and the tools write for an old server.
/// Before 10 a new column that numbers its rows is a `serial` (no identity
/// columns), and making an existing one do so is refused in words; a
/// value of an enum is renamed from 10 and added on every release; JSON is
/// `text` on 9.1, `json` on 9.2 and 9.3, `jsonb` from 9.4; VACUUM's
/// SKIP_LOCKED is refused before 12. Mutations: `as_serial` returning the
/// column as it is (9.x: an identity column is written); the gate of
/// `rename_enum_value_sql` removed (9.x: the rename is written).
#[tokio::test]
async fn the_structure_editor_writes_what_the_server_takes() {
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let session = &session;
        in_scratch(&params, &["alter"], |schemas| async move {
            structure_editor_in(name, session, &schemas[0]).await;
        })
        .await;
        session.close().await;
    }
}

async fn structure_editor_in(name: &str, session: &Arc<dyn Session>, schema: &str) {
    {
        let schema = schema.to_string();
        let dialect = session.dialect();
        let identity = release(session) >= (10, 0);
        let column = |name: &str, data_type: &str, auto_increment: bool| ColumnDraft {
            original: None,
            name: name.into(),
            data_type: data_type.into(),
            nullable: !auto_increment,
            default: None,
            comment: None,
            auto_increment: if auto_increment {
                AutoIncrement::On
            } else {
                AutoIncrement::Off
            },
            on_update: None,
            invisible: false,
        };
        let json = dialect.type_for(TypeKind::Json);
        let expected = match release(session) {
            (9, 1) => "text",
            (9, 2..=3) => "json",
            _ => "jsonb",
        };
        assert_eq!(json, expected, "{name}");
        let table = TableRef::new(schema.clone(), "t");
        let draft = TableDraft {
            table: table.clone(),
            comment: None,
            columns: vec![
                column("id", "bigint", true),
                column("a", "integer", false),
                column("doc", json, false),
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            primary_key: vec!["id".into()],
        };
        let statements = dialect.create_table_sql(&draft).unwrap();
        assert_eq!(
            statements[0].contains("bigserial"),
            !identity,
            "{statements:?}"
        );
        for sql in &statements {
            exec_ok(session, sql).await;
        }
        let structure = session.table_structure(&table).await.unwrap();
        let generation = if identity {
            ColumnGeneration::IdentityByDefault
        } else {
            ColumnGeneration::AutoIncrement
        };
        assert_eq!(structure.columns[0].generation, Some(generation), "{name}");

        let added = dialect
            .alter_table_sql(
                &table,
                &[TableChange::AddColumn(column("n", "integer", true))],
            )
            .unwrap();
        for sql in &added {
            exec_ok(session, sql).await;
        }
        let a = structure
            .columns
            .iter()
            .find(|c| c.name == "a")
            .unwrap()
            .clone();
        let mut numbered = ColumnDraft::from(&a);
        numbered.auto_increment = AutoIncrement::On;
        numbered.nullable = false;
        let turned_on = dialect.alter_table_sql(
            &table,
            &[TableChange::AlterColumn {
                name: "a".into(),
                from: a,
                to: numbered,
            }],
        );
        match turned_on {
            Ok(statements) => {
                assert!(identity, "{name}: {statements:?}");
                for sql in &statements {
                    exec_ok(session, sql).await;
                }
            }
            Err(Error::Unsupported(message)) => {
                assert!(!identity, "{name}: {message}");
                assert!(message.contains("PostgreSQL 10 or later"), "{message}");
            }
            Err(other) => panic!("{name}: {other}"),
        }

        let ty = TableRef::new(schema.clone(), "mood");
        exec_ok(
            session,
            &dialect
                .create_enum_sql(&ty, &["sad".into(), "ok".into()])
                .unwrap(),
        )
        .await;
        exec_ok(
            session,
            &dialect.add_enum_value_sql(&ty, "happy", None).unwrap(),
        )
        .await;
        match dialect.rename_enum_value_sql(&ty, "ok", "fine") {
            Ok(sql) => {
                assert!(identity, "{name}");
                exec_ok(session, &sql).await;
            }
            Err(Error::Unsupported(message)) => {
                assert!(!identity, "{name}");
                assert!(message.contains("PostgreSQL 10 or later"), "{message}");
            }
            Err(other) => panic!("{name}: {other}"),
        }

        let vacuum = |skip_locked| {
            Maintenance::Vacuum(VacuumOptions {
                analyze: true,
                skip_locked,
                ..VacuumOptions::default()
            })
        };
        let target = ObjectRef::Relation(table.clone(), RelationKind::Table);
        let plain = dialect.maintenance_sql(&vacuum(false), &target).unwrap();
        exec_ok(session, &plain.sql).await;
        match dialect.maintenance_sql(&vacuum(true), &target) {
            Ok(sql) => {
                assert!(release(session) >= (12, 0), "{name}");
                exec_ok(session, &sql.sql).await;
            }
            Err(Error::Unsupported(message)) => {
                assert!(release(session) < (12, 0), "{name}");
                assert!(message.contains("PostgreSQL 12 or later"), "{message}");
            }
            Err(other) => panic!("{name}: {other}"),
        }
    }
}

/// K84: a CSV imported into a new table, its types as the dialect gives them
/// for that release (JSON as `text` on 9.1, `json` on 9.2), then exported.
#[tokio::test]
async fn a_csv_import_and_an_export_run_on_every_legacy_server() {
    use kerno_core::export::{DelimitedOptions, ExportFormat};
    use kerno_core::export_file::{Encoding, ExportJob, export_to_file};
    use kerno_core::import::{CsvOptions, ImportJob, ImportReport, Target, import_csv, preview};
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let session = &session;
        in_scratch(&params, &["import"], |schemas| async move {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rows.csv");
            std::fs::write(
                &path,
                "id,amount,flag,day,doc\n1,12.50,true,2024-02-29,\"{\"\"a\"\": 1}\"\n\
                 2,,false,,\n3,-0.5,true,1999-12-31,[]\n",
            )
            .unwrap();
            let options = CsvOptions {
                delimiter: ',',
                header: true,
                null_text: String::new(),
                encoding: Encoding::Utf8,
            };
            let preview = preview(&path, &options, 50).unwrap();
            assert_eq!(preview.guessed[4], TypeKind::Json, "{name}");
            let columns: Vec<(String, String)> = (preview.headers.iter())
                .zip(&preview.guessed)
                .map(|(n, kind)| (n.clone(), session.dialect().type_for(*kind).to_string()))
                .collect();
            let table = TableRef::new(schemas[0].clone(), "imported");
            let job = ImportJob {
                path: path.clone(),
                options,
                target: Target::New {
                    table: table.clone(),
                    columns,
                },
                mapping: preview.headers.iter().cloned().map(Some).collect(),
                batch_rows: 2,
            };
            let report = import_csv(session.clone(), Vec::new(), job, |_| {}, Arc::default())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(
                report,
                ImportReport {
                    inserted: 3,
                    failed: None
                }
            );
            let doc = session.table_structure(&table).await.unwrap().columns[4].clone();
            assert_eq!(
                doc.data_type,
                session.dialect().type_for(TypeKind::Json),
                "{name}"
            );
            let out = dir.path().join("out.csv");
            let job = ExportJob {
                sql: format!("SELECT * FROM {}.imported ORDER BY id", schemas[0]),
                format: ExportFormat::Delimited(DelimitedOptions::csv()),
                encoding: Encoding::Utf8,
                path: out.clone(),
            };
            let progress = export_to_file(session.clone(), job, |_| {}, Arc::default())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(progress.rows, 3, "{name}");
            let written = std::fs::read_to_string(&out).unwrap();
            assert!(written.starts_with("id,amount,flag,day,doc"), "{written}");
            assert!(written.contains("2024-02-29"), "{written}");
        })
        .await;
        session.close().await;
    }
}

/// K84: test data fills a table with a key, a unique column, an enum and a
/// foreign key on every release, and keeps every rule.
#[tokio::test]
async fn test_data_fills_a_table_on_every_legacy_server() {
    use kerno_core::test_data::{self, Plan, Settings};
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let session = &session;
        in_scratch(&params, &["test_data"], |schemas| async move {
            let s = &schemas[0];
            for sql in [
                format!("CREATE TYPE {s}.mood AS ENUM ('sad', 'ok', 'happy')"),
                format!(
                    "CREATE TABLE {s}.parent (id integer PRIMARY KEY, code text UNIQUE NOT NULL)"
                ),
                format!("INSERT INTO {s}.parent SELECT n, 'p' || n FROM generate_series(1, 5) n"),
                format!(
                    "CREATE TABLE {s}.child (id serial PRIMARY KEY, email varchar(120) NOT NULL \
                     UNIQUE, price numeric(8,2), flag boolean NOT NULL, born date, \
                     at timestamptz, u uuid NOT NULL, mood {s}.mood NOT NULL, tags text[], \
                     data bytea, parent_id integer NOT NULL REFERENCES {s}.parent (id))"
                ),
            ] {
                exec_ok(session, &sql).await;
            }
            let facts = test_data::read(session.clone(), &TableRef::new(s.clone(), "child"))
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let settings = Settings {
                rows: 200,
                seed: 84,
                columns: test_data::guess(&facts),
            };
            let plan = Plan::new(&facts, &settings).unwrap();
            let report = test_data::insert(session.clone(), plan, |_| {}, Arc::default())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(report.failed, None, "{name}");
            assert_eq!(report.inserted, 200, "{name}");
            let count = format!("SELECT count(DISTINCT email) FROM {s}.child");
            assert_eq!(scalar(session, &count).await, "200", "{name}");
        })
        .await;
        session.close().await;
    }
}

/// K84: the data compare finds the rows that differ between two tables of
/// an old server and its script makes them equal; the schema compare finds
/// what differs between two schemas and its script brings the target to the
/// source.
#[tokio::test]
async fn the_compares_run_on_every_legacy_server() {
    use kerno_core::compare::{self, State};
    use kerno_core::data_compare::{self, Limits, Plan, Request, Shape};
    use kerno_core::sql::split_statements;
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let session = &session;
        let params = &params;
        in_scratch(params, &["cmp_a", "cmp_b"], |schemas| async move {
            let (a, b) = (&schemas[0], &schemas[1]);
            for sql in [
                format!(
                    "CREATE TABLE {a}.t (id integer PRIMARY KEY, name text NOT NULL, note text)"
                ),
                format!("CREATE INDEX t_name_idx ON {a}.t (name)"),
                format!("CREATE VIEW {a}.v AS SELECT id, name FROM {a}.t"),
                format!("CREATE TABLE {b}.t (id integer PRIMARY KEY, name text)"),
                format!("INSERT INTO {a}.t VALUES (1, 'one', 'n'), (2, 'two', NULL)"),
                format!("INSERT INTO {b}.t VALUES (1, 'uno'), (3, 'three')"),
            ] {
                exec_ok(session, &sql).await;
            }
            // The rows first, on the columns both tables have.
            let (source, target) = (TableRef::new(a.clone(), "t"), TableRef::new(b.clone(), "t"));
            let sa = session.table_structure(&source).await.unwrap();
            let sb = session.table_structure(&target).await.unwrap();
            let shape = Shape::of(&sa, &sb).unwrap();
            let request = Request {
                source,
                target,
                key: shape.keys[0].clone(),
                columns: shape.shared.iter().map(|c| c.name.clone()).collect(),
            };
            let plan = Plan::new(&request, &sa, &sb).unwrap();
            let compare_rows = || async {
                let sessions = [
                    common::connect(params).await.unwrap(),
                    common::connect(params).await.unwrap(),
                ];
                let outcome = data_compare::run(
                    sessions.clone(),
                    &plan,
                    Limits::default(),
                    |_| {},
                    &AtomicBool::new(false),
                )
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
                for side in sessions {
                    side.close().await;
                }
                outcome
            };
            let found = compare_rows().await;
            assert_eq!(
                found.rows.len(),
                3,
                "{name}: one changed, one added, one removed"
            );
            let script = data_compare::script(&plan, &found, session.dialect(), true).unwrap();
            for statement in split_statements(&script, session.dialect().lex_rules()) {
                exec_ok(session, statement.text(&script)).await;
            }
            assert!(compare_rows().await.rows.is_empty(), "{name}: {script}");

            // Then the schemas, each read on a session that is in it.
            let read = |schema: String| async move {
                let side = common::connect(params).await.unwrap();
                exec_ok(&side, &format!("SET search_path TO {schema}, public")).await;
                let loaded = compare::load(side.clone(), &schema, |_| {}, &AtomicBool::new(false))
                    .await
                    .unwrap_or_else(|error| panic!("{schema}: {error}"));
                (side, loaded)
            };
            let compared = || async {
                let (source, a_side) = read(a.clone()).await;
                let (target, b_side) = read(b.clone()).await;
                let items = compare::compare(&a_side, &b_side, source.dialect(), target.dialect());
                source.close().await;
                target.close().await;
                items
            };
            let items = compared().await;
            let state = |object: &str| {
                (items.iter())
                    .find(|item| item.name == object)
                    .map(|item| item.state)
            };
            assert_eq!(state("t"), Some(State::Different), "{name}: {items:#?}");
            assert_eq!(state("v"), Some(State::OnlyInSource), "{name}");
            let script = compare::script(&items, |_| true, true);
            let runner = common::connect(params).await.unwrap();
            exec_ok(&runner, &format!("SET search_path TO {b}, public")).await;
            for statement in split_statements(&script, runner.dialect().lex_rules()) {
                let sql = statement.text(&script);
                if let Err(error) = run(&runner, sql).await {
                    panic!("{name}: {sql}: {error}\nin\n{script}");
                }
            }
            runner.close().await;
            let left: Vec<_> = (compared().await.into_iter())
                .filter(|item| item.state != State::Same)
                .map(|item| (item.name, item.differences))
                .collect();
            assert!(left.is_empty(), "{name}: {left:#?}\n{script}");
        })
        .await;
        session.close().await;
    }
}

/// K84: the copy of a table to another schema of the same old server (the
/// data transfer, J13) creates it with the server's types and copies every
/// row.
#[tokio::test]
async fn a_table_is_copied_on_every_legacy_server() {
    use kerno_core::transfer::{self, TableTransfer, TransferPlan};
    for (name, params, session) in servers().await {
        eprintln!("--- {name}");
        let session = &session;
        let params = &params;
        in_scratch(params, &["copy_a", "copy_b"], |schemas| async move {
            let (a, b) = (&schemas[0], &schemas[1]);
            exec_ok(
                session,
                &format!(
                    "CREATE TABLE {a}.t (id serial PRIMARY KEY, name text NOT NULL, \
                     price numeric(8,2), at timestamptz, u uuid, data bytea, tags text[])"
                ),
            )
            .await;
            exec_ok(
                session,
                &format!(
                    "INSERT INTO {a}.t (name, price, at, u, data, tags) \
                     SELECT 'n' || g, g * 1.5, '2024-01-01 00:00:00+00', \
                            md5(g::text)::uuid, decode(md5(g::text), 'hex'), ARRAY['x', 'y'] \
                     FROM generate_series(1, 250) g"
                ),
            )
            .await;
            let source = TableRef::new(a.clone(), "t");
            let structure = session.table_structure(&source).await.unwrap();
            let table = TableTransfer::new(Engine::Postgres, Engine::Postgres, source, &structure);
            let plan = TransferPlan::new(vec![table], b.clone());
            let (from, to) = (
                common::connect(params).await.unwrap(),
                common::connect(params).await.unwrap(),
            );
            let report = transfer::run(from.clone(), to.clone(), plan, |_| {}, Arc::default())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(report.succeeded(), "{name}: {report:?}");
            from.close().await;
            to.close().await;
            let same = format!(
                "SELECT count(*) FROM {a}.t s JOIN {b}.t d ON d.id = s.id \
                 AND d.name = s.name AND d.price = s.price AND d.u = s.u AND d.data = s.data \
                 AND d.tags = s.tags"
            );
            assert_eq!(scalar(session, &same).await, "250", "{name}");
        })
        .await;
        session.close().await;
    }
}
