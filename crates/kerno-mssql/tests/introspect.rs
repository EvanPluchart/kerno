//! SQL Server's catalog against `kerno-mssql` (K88, part S2): every object
//! kind of the fixture, the structure of its tables, completion, what a drop
//! or a rename reaches, and the tree of a database other than `kerno`. Each
//! test skips with a `SKIPPED` line when the container is down.

use std::sync::Arc;

use kerno_core::config::ConnectParams;
use kerno_core::exec;
use kerno_core::schema::{
    Change, ColumnGeneration, ConstraintKind, Dependent, ObjectRef, RelationKind, RoutineKind,
    TableRef, Tie, TypeShape,
};
use kerno_core::{Driver, Engine, Session, TypeKind, testing};
use kerno_mssql::MssqlDriver;

const MS: Engine = Engine::SqlServer;

async fn open_on(database: Option<&str>) -> Arc<dyn Session> {
    let params = ConnectParams {
        database: database.map(str::to_string),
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

fn names<T>(items: &[T], name: impl Fn(&T) -> &str) -> Vec<&str> {
    items.iter().map(name).collect()
}

/// Leaves out what other tests make: everything of theirs is `kerno_test_*`.
fn fixture(names: Vec<&str>) -> Vec<&str> {
    names
        .into_iter()
        .filter(|name| !name.starts_with("kerno_test_") && !name.starts_with("kerno_ui_"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fixture_is_introspected() {
    if !testing::available(MS) {
        return;
    }
    let session = open_on(None).await;

    // Databases: the session's first, the four system ones marked.
    let databases = session.databases().await.unwrap();
    assert_eq!(databases[0].name, "kerno");
    assert_eq!(databases[0].owner.as_deref(), Some("kerno"));
    assert!(databases[0].can_connect && !databases[0].is_system);
    assert!(databases[0].collation.is_some());
    let system: Vec<&str> = (databases.iter().filter(|d| d.is_system))
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(system, ["master", "model", "msdb", "tempdb"]);
    // `model` takes no connection from a login that is not a user there.
    let model = databases.iter().find(|d| d.name == "model").unwrap();
    assert!(model.allows_connections && !model.can_connect);

    // Schemas: the fixture's three, SQL Server's own apart.
    let schemas = session.schemas().await.unwrap();
    let user = fixture(
        (schemas.iter().filter(|s| !s.is_system))
            .map(|s| s.name.as_str())
            .collect(),
    );
    assert_eq!(user, ["analytics", "dbo", "shop"]);
    for name in [
        "sys",
        "INFORMATION_SCHEMA",
        "guest",
        "db_owner",
        "db_datareader",
    ] {
        let schema = schemas.iter().find(|s| s.name == name).unwrap();
        assert!(schema.is_system, "{name}");
    }
    let shop = schemas.iter().find(|s| s.name == "shop").unwrap();
    assert_eq!(
        shop.comment.as_deref(),
        Some("Orders, customers and the product catalogue")
    );
    assert_eq!(shop.owner.as_deref(), Some("dbo"));

    // Every kind of object of `shop`.
    let objects = session.objects("shop").await.unwrap();
    let relations: Vec<(&str, RelationKind)> = (objects.relations.iter())
        .map(|r| (r.name.as_str(), r.kind))
        .collect();
    use RelationKind::{Table, View};
    assert_eq!(
        relations,
        [
            ("audit_log", Table),
            ("categories", Table),
            ("customers", Table),
            ("order_items", Table),
            ("order_totals", View),
            ("orders", Table),
            ("product_sales", View),
            ("products", Table),
            ("reviews", Table),
        ]
    );
    let relation = |name: &str| objects.relations.iter().find(|r| r.name == name).unwrap();
    assert_eq!(relation("customers").row_estimate, Some(500));
    assert_eq!(relation("orders").row_estimate, Some(5000));
    assert!(relation("orders").size_bytes.unwrap() > 8192 * 10);
    assert_eq!(
        relation("customers").comment.as_deref(),
        Some("People who can place orders")
    );
    assert_eq!(
        relation("order_totals").comment.as_deref(),
        Some("Order totals recomputed from the lines")
    );
    // A plain view has no rows of its own; the indexed one has.
    assert_eq!(relation("order_totals").row_estimate, None);
    assert!(relation("product_sales").row_estimate.is_some());

    let routines: Vec<(&str, RoutineKind, &str, Option<&str>)> = (objects.routines.iter())
        .map(|r| {
            (
                r.name.as_str(),
                r.kind,
                r.arguments.as_str(),
                r.returns.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        routines,
        [
            (
                "cancel_stale_orders",
                RoutineKind::Procedure,
                "@older_than_days int",
                None
            ),
            (
                "customer_lifetime_value",
                RoutineKind::Function,
                "@customer_id bigint",
                Some("decimal(14, 2)")
            ),
            (
                "orders_of",
                RoutineKind::Function,
                "@customer_id bigint",
                Some("TABLE")
            ),
            ("slow_notice", RoutineKind::Procedure, "@seconds int", None),
        ]
    );
    assert!(
        (objects.routines.iter())
            .all(|r| r.language.as_deref() == Some("T-SQL") && r.identity_arguments.is_empty())
    );

    let sequence = &objects.sequences[0];
    assert_eq!(objects.sequences.len(), 1);
    assert_eq!(sequence.name, "invoice_number_seq");
    assert_eq!(sequence.data_type.as_deref(), Some("bigint"));
    assert_eq!(sequence.start.as_deref(), Some("1000"));
    assert_eq!(sequence.increment.as_deref(), Some("1"));
    assert_eq!(sequence.max.as_deref(), Some("9223372036854775807"));
    assert!(!sequence.cycles);

    let types: Vec<(&str, &TypeShape)> = (objects.types.iter())
        .map(|t| (t.name.as_str(), &t.shape))
        .collect();
    assert_eq!(
        types,
        [
            (
                "email",
                &TypeShape::Domain {
                    base: "nvarchar(320)".into(),
                    checks: Vec::new()
                }
            ),
            (
                "order_lines",
                &TypeShape::Composite(vec![
                    ("product_id".into(), "bigint".into()),
                    ("quantity".into(), "int".into()),
                ])
            ),
        ]
    );

    let triggers: Vec<(&str, &str, &str, &str, &str, bool)> = (objects.triggers.iter())
        .map(|t| {
            (
                t.name.as_str(),
                t.table.as_str(),
                t.timing.as_str(),
                t.events.as_str(),
                t.level.as_str(),
                t.enabled,
            )
        })
        .collect();
    assert_eq!(
        triggers,
        [
            (
                "customers_set_updated_at",
                "customers",
                "AFTER",
                "UPDATE",
                "STATEMENT",
                true
            ),
            (
                "orders_log_status",
                "orders",
                "AFTER",
                "UPDATE",
                "STATEMENT",
                true
            ),
        ]
    );
    assert!(
        objects.triggers[1]
            .action
            .contains("INSERT INTO shop.audit_log")
    );
    assert_eq!(objects.synonyms.len(), 1);
    assert_eq!(objects.synonyms[0].name, "clients");
    assert_eq!(objects.synonyms[0].target, "[shop].[customers]");
    assert!(objects.events.is_empty());

    let analytics = session.objects("analytics").await.unwrap();
    assert_eq!(
        names(&analytics.relations, |r| &r.name),
        ["big_table", "events"]
    );
    // The million rows, from the estimate: nothing is counted.
    assert_eq!(analytics.relations[0].row_estimate, Some(1_000_000));
    let dbo = session.objects("dbo").await.unwrap();
    // The seed's own marker beside the types' table.
    assert_eq!(
        fixture(names(&dbo.relations, |r| &r.name)),
        ["all_types", "kerno_seed_done"]
    );
    assert!(session.objects("no_such_schema").await.unwrap() == Default::default());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_structure_of_each_kind_of_table_is_read() {
    if !testing::available(MS) {
        return;
    }
    let session = open_on(None).await;
    let customers = session
        .table_structure(&TableRef::new("shop", "customers"))
        .await
        .unwrap();
    let column = |name: &str| customers.columns.iter().find(|c| c.name == name).unwrap();
    assert_eq!(
        names(&customers.columns, |c| &c.name),
        [
            "id",
            "email",
            "full_name",
            "phone",
            "is_active",
            "tags",
            "preferences",
            "created_at",
            "updated_at"
        ]
    );
    let id = column("id");
    assert_eq!(
        (id.data_type.as_str(), id.kind, id.nullable),
        ("bigint", TypeKind::Integer, false)
    );
    assert_eq!(id.generation, Some(ColumnGeneration::IdentityAlways));
    assert_eq!(id.primary_key_position, Some(1));
    // A column of an alias type is that type, of its base's kind; the type
    // brings its NOT NULL.
    let email = column("email");
    assert_eq!(
        (email.data_type.as_str(), email.kind, email.nullable),
        ("[shop].[email]", TypeKind::Text, false)
    );
    assert_eq!(column("full_name").data_type, "nvarchar(200)");
    assert_eq!(column("phone").data_type, "varchar(32)");
    assert!(column("phone").nullable);
    // Defaults as the server keeps them.
    assert_eq!(column("is_active").default.as_deref(), Some("((1))"));
    assert_eq!(column("tags").default.as_deref(), Some("(N'[]')"));
    assert_eq!(column("tags").data_type, "nvarchar(max)");
    assert_eq!(
        column("created_at").default.as_deref(),
        Some("(sysdatetimeoffset())")
    );
    assert_eq!(column("created_at").data_type, "datetimeoffset(3)");
    assert_eq!(column("created_at").kind, TypeKind::DateTimeTz);
    assert_eq!(
        column("tags").comment.as_deref(),
        Some("Free-form labels used by support")
    );
    assert_eq!(
        customers.comment.as_deref(),
        Some("People who can place orders")
    );
    // Collations are said only where they differ from the database's.
    assert!(customers.columns.iter().all(|c| c.collation.is_none()));

    let constraints: Vec<(&str, ConstraintKind, &str)> = (customers.constraints.iter())
        .map(|c| (c.name.as_str(), c.kind, c.definition.as_str()))
        .collect();
    assert_eq!(
        constraints,
        [
            (
                "customers_email_key",
                ConstraintKind::Unique,
                "UNIQUE NONCLUSTERED ([email])"
            ),
            (
                "customers_pkey",
                ConstraintKind::PrimaryKey,
                "PRIMARY KEY CLUSTERED ([id])"
            ),
            (
                "customers_preferences_json",
                ConstraintKind::Check,
                "CHECK (isjson([preferences])=(1))"
            ),
        ]
    );
    assert_eq!(customers.constraints[2].columns, ["preferences"]);
    let indexes: Vec<(&str, &str, bool, bool, bool)> = (customers.indexes.iter())
        .map(|i| {
            (
                i.name.as_str(),
                i.method.as_str(),
                i.unique,
                i.primary,
                i.backs_constraint,
            )
        })
        .collect();
    assert_eq!(
        indexes,
        [
            ("customers_email_key", "NONCLUSTERED", true, false, true),
            ("customers_pkey", "CLUSTERED", true, true, true),
        ]
    );
    let mut referencing: Vec<(&str, &str)> = (customers.referenced_by.iter())
        .map(|k| (k.name.as_str(), k.table.schema.as_str()))
        .collect();
    referencing.sort();
    assert_eq!(
        referencing,
        [
            ("events_customer_fkey", "analytics"),
            ("orders_customer_fkey", "shop"),
            ("reviews_customer_fkey", "shop"),
        ]
    );
    let events = (customers.referenced_by.iter())
        .find(|k| k.name == "events_customer_fkey")
        .unwrap();
    assert_eq!(events.on_delete, "SET NULL");
    assert_eq!(events.on_update, "NO ACTION");
    assert_eq!(
        names(&customers.triggers, |t| &t.name),
        ["customers_set_updated_at"]
    );
    assert_eq!(customers.row_identity(), Some(vec!["id".to_string()]));

    // A filtered index with a descending key; a key and checks of their own.
    let products = session
        .table_structure(&TableRef::new("shop", "products"))
        .await
        .unwrap();
    let filtered = (products.indexes.iter())
        .find(|i| i.name == "products_active_price_idx")
        .unwrap();
    assert_eq!(filtered.columns, ["price"]);
    assert_eq!(filtered.predicate.as_deref(), Some("([discontinued]=(0))"));
    assert_eq!(
        filtered.definition.as_deref(),
        Some(
            "CREATE NONCLUSTERED INDEX [products_active_price_idx] ON [shop].[products] \
             ([price] DESC) WHERE ([discontinued]=(0))"
        )
    );
    assert_eq!(
        (products.columns.iter())
            .find(|c| c.name == "public_id")
            .map(|c| (c.data_type.as_str(), c.kind)),
        Some(("uniqueidentifier", TypeKind::Uuid))
    );
    let category = &products.foreign_keys[0];
    assert_eq!(products.foreign_keys.len(), 1);
    assert_eq!(
        (
            category.name.as_str(),
            &category.columns,
            &category.referenced_table,
            &category.referenced_columns,
        ),
        (
            "products_category_fkey",
            &vec!["category_id".to_string()],
            &TableRef::new("shop", "categories"),
            &vec!["id".to_string()],
        )
    );

    // A composite key; a cascade.
    let items = session
        .table_structure(&TableRef::new("shop", "order_items"))
        .await
        .unwrap();
    assert_eq!(
        items.row_identity(),
        Some(vec!["order_id".to_string(), "line_no".to_string()])
    );
    let order = (items.foreign_keys.iter())
        .find(|k| k.name == "order_items_order_fkey")
        .unwrap();
    assert_eq!(order.on_delete, "CASCADE");

    // A row version, checked by every edit; a default from a sequence.
    let orders = session
        .table_structure(&TableRef::new("shop", "orders"))
        .await
        .unwrap();
    let version = orders.columns.last().unwrap();
    assert_eq!(
        (
            version.name.as_str(),
            version.data_type.as_str(),
            version.kind
        ),
        ("row_version", "rowversion", TypeKind::Binary)
    );
    assert_eq!(version.generation, Some(ColumnGeneration::RowVersion));
    assert_eq!(
        orders.edit_key(),
        Some(vec!["id".to_string(), "row_version".to_string()])
    );
    assert_eq!(
        (orders.columns.iter())
            .find(|c| c.name == "invoice_number")
            .and_then(|c| c.default.as_deref()),
        Some("(NEXT VALUE FOR [shop].[invoice_number_seq])")
    );
    // A self-reference is both a key of the table and one to it.
    let categories = session
        .table_structure(&TableRef::new("shop", "categories"))
        .await
        .unwrap();
    assert!(
        (categories.referenced_by.iter()).any(|k| k.name == "categories_parent_fkey")
            && (categories.foreign_keys.iter()).any(|k| k.name == "categories_parent_fkey")
    );

    // No key: read-only in the data view.
    let audit = session
        .table_structure(&TableRef::new("shop", "audit_log"))
        .await
        .unwrap();
    assert_eq!(audit.row_identity(), None);
    assert!(audit.indexes.is_empty());

    // Every common type's kind.
    let all = session
        .table_structure(&TableRef::new("dbo", "all_types"))
        .await
        .unwrap();
    let kinds: Vec<(&str, &str, TypeKind)> = (all.columns.iter().skip(1))
        .map(|c| (c.name.as_str(), c.data_type.as_str(), c.kind))
        .collect();
    use TypeKind::*;
    assert_eq!(
        kinds,
        [
            ("c_bit", "bit", Boolean),
            ("c_tinyint", "tinyint", Integer),
            ("c_smallint", "smallint", Integer),
            ("c_int", "int", Integer),
            ("c_bigint", "bigint", Integer),
            ("c_decimal", "decimal(20, 6)", Decimal),
            ("c_numeric", "numeric(10, 0)", Decimal),
            ("c_money", "money", Decimal),
            ("c_smallmoney", "smallmoney", Decimal),
            ("c_real", "real", Float),
            ("c_float", "float", Float),
            ("c_char", "char(5)", Text),
            ("c_varchar", "varchar(50)", Text),
            ("c_varchar_max", "varchar(max)", Text),
            ("c_nchar", "nchar(5)", Text),
            ("c_nvarchar", "nvarchar(50)", Text),
            ("c_nvarchar_max", "nvarchar(max)", Text),
            ("c_text", "text", Text),
            ("c_ntext", "ntext", Text),
            ("c_binary", "binary(4)", Binary),
            ("c_varbinary", "varbinary(16)", Binary),
            ("c_varbinary_max", "varbinary(max)", Binary),
            ("c_image", "image", Binary),
            ("c_date", "date", Date),
            ("c_time", "time(7)", Time),
            ("c_time3", "time(3)", Time),
            ("c_datetime", "datetime", DateTime),
            ("c_datetime2", "datetime2(7)", DateTime),
            ("c_smalldatetime", "smalldatetime", DateTime),
            ("c_datetimeoffset", "datetimeoffset(7)", DateTimeTz),
            ("c_uniqueidentifier", "uniqueidentifier", Uuid),
            ("c_xml", "xml", Other),
            ("c_sql_variant", "sql_variant", Other),
            ("c_hierarchyid", "hierarchyid", Binary),
            ("c_geometry", "geometry", Binary),
            ("c_geography", "geography", Binary),
            ("c_rowversion", "rowversion", Binary),
        ]
    );

    // A view's columns; an unknown table is said so.
    let totals = session
        .table_structure(&TableRef::new("shop", "order_totals"))
        .await
        .unwrap();
    assert_eq!(
        names(&totals.columns, |c| &c.name),
        [
            "order_id",
            "customer_id",
            "status",
            "placed_at",
            "line_count",
            "computed_total"
        ]
    );
    let missing = session
        .table_structure(&TableRef::new("shop", "no_such_table"))
        .await
        .unwrap_err();
    assert!(missing.to_string().contains("does not exist"), "{missing}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_knows_every_user_schema() {
    if !testing::available(MS) {
        return;
    }
    let session = open_on(None).await;
    let catalog = session.completion_catalog().await.unwrap();
    assert_eq!(catalog.search_path, ["dbo"]);
    let schema_names = fixture(names(&catalog.schemas, |s| &s.name));
    assert_eq!(schema_names, ["analytics", "dbo", "shop"]);
    let shop = catalog.schemas.iter().find(|s| s.name == "shop").unwrap();
    let orders = shop.relations.iter().find(|r| r.name == "orders").unwrap();
    assert_eq!(orders.kind, RelationKind::Table);
    assert_eq!(orders.columns[0].name, "id");
    assert_eq!(orders.columns[0].data_type, "bigint");
    assert_eq!(orders.foreign_keys.len(), 1);
    assert_eq!(orders.foreign_keys[0].referenced_table, "customers");
    let totals = shop
        .relations
        .iter()
        .find(|r| r.name == "order_totals")
        .unwrap();
    assert_eq!(totals.kind, RelationKind::View);
    assert_eq!(
        shop.routines,
        [
            "cancel_stale_orders",
            "customer_lifetime_value",
            "orders_of",
            "slow_notice"
        ]
    );
}

fn said(found: &[Dependent]) -> Vec<(Tie, &str, &str)> {
    found
        .iter()
        .map(|d| (d.tie, d.kind.as_str(), d.name.as_str()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_drop_or_a_rename_reaches_is_read_from_the_catalog() {
    if !testing::available(MS) {
        return;
    }
    let session = open_on(None).await;
    let table = |name: &str| ObjectRef::Relation(TableRef::new("shop", name), RelationKind::Table);
    let drop = |object| Change::Drop {
        object,
        cascade: false,
    };
    // The indexed view is bound to the table and blocks the drop, as the
    // keys of other tables do; the table's own checks go with it.
    let products = session.dependents(&drop(table("products"))).await.unwrap();
    assert_eq!(
        said(&products),
        [
            (
                Tie::Blocks,
                "foreign key",
                "order_items_product_fkey on shop.order_items"
            ),
            (
                Tie::Blocks,
                "foreign key",
                "reviews_product_fkey on shop.reviews"
            ),
            (Tie::Blocks, "view", "shop.product_sales"),
        ]
    );
    // The synonym breaks; the table's own trigger and check go with it.
    let customers = session.dependents(&drop(table("customers"))).await.unwrap();
    assert_eq!(
        said(&customers),
        [
            (
                Tie::Blocks,
                "foreign key",
                "events_customer_fkey on analytics.events"
            ),
            (
                Tie::Blocks,
                "foreign key",
                "orders_customer_fkey on shop.orders"
            ),
            (
                Tie::Blocks,
                "foreign key",
                "reviews_customer_fkey on shop.reviews"
            ),
            (Tie::Breaks, "synonym", "shop.clients"),
        ]
    );
    // A rename breaks what names the table, its own trigger included (the
    // checks name its columns only).
    let renamed = session
        .dependents(&Change::Rename(table("customers")))
        .await
        .unwrap();
    assert_eq!(
        said(&renamed),
        [
            (Tie::Breaks, "synonym", "shop.clients"),
            (
                Tie::Breaks,
                "trigger",
                "customers_set_updated_at on shop.customers"
            ),
        ]
    );
    let orders = session
        .dependents(&Change::Rename(table("orders")))
        .await
        .unwrap();
    assert_eq!(
        said(&orders),
        [
            (Tie::Breaks, "function", "shop.customer_lifetime_value"),
            (Tie::Breaks, "function", "shop.orders_of"),
            (Tie::Breaks, "procedure", "shop.cancel_stale_orders"),
            (Tie::Breaks, "view", "shop.order_totals"),
        ]
    );
    // A sequence a default draws from; a type a column has.
    let sequence = session
        .dependents(&drop(ObjectRef::Sequence(TableRef::new(
            "shop",
            "invoice_number_seq",
        ))))
        .await
        .unwrap();
    assert_eq!(
        said(&sequence),
        [(Tie::Blocks, "default", "orders_invoice_df on shop.orders")]
    );
    let email = session
        .dependents(&drop(ObjectRef::Type(TableRef::new("shop", "email"))))
        .await
        .unwrap();
    assert_eq!(
        said(&email),
        [(Tie::Blocks, "column", "shop.customers.email")]
    );
    // T-SQL has no TRUNCATE … CASCADE.
    assert!(
        session
            .dependents(&Change::TruncateCascade(TableRef::new("shop", "orders")))
            .await
            .is_err()
    );
}

/// The scratch database of [`a_second_database_is_read_by_a_session_on_it`].
const TREE: &str = "kerno_test_k88_tree";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_database_is_read_by_a_session_on_it() {
    if !testing::available(MS) {
        return;
    }
    let home = open_on(None).await;
    let drop = scratch_drop(TREE);
    run(&home, &drop).await;
    run(&home, &format!("CREATE DATABASE [{TREE}]")).await;
    let checks = tokio::spawn({
        let home = home.clone();
        async move {
            let other = open_on(Some(TREE)).await;
            run(&other, "CREATE SCHEMA sales").await;
            run(
                &other,
                "CREATE TABLE sales.leads (id int NOT NULL CONSTRAINT leads_pkey PRIMARY KEY, \
             name nvarchar(80) NULL)",
            )
            .await;
            let listed = home.databases().await.unwrap();
            let tree = listed.iter().find(|d| d.name == TREE).unwrap();
            assert!(tree.can_connect && !tree.is_system);
            assert_eq!(tree.owner.as_deref(), Some("kerno"));
            // Its session lists it first; the other session's lists stay its own.
            assert_eq!(other.databases().await.unwrap()[0].name, TREE);
            let schemas = other.schemas().await.unwrap();
            assert!(schemas.iter().any(|s| s.name == "sales" && !s.is_system));
            assert!(
                !home
                    .schemas()
                    .await
                    .unwrap()
                    .iter()
                    .any(|s| s.name == "sales")
            );
            let objects = other.objects("sales").await.unwrap();
            assert_eq!(names(&objects.relations, |r| &r.name), ["leads"]);
            assert_eq!(objects.relations[0].row_estimate, Some(0));
            let leads = other
                .table_structure(&TableRef::new("sales", "leads"))
                .await
                .unwrap();
            assert_eq!(leads.row_identity(), Some(vec!["id".to_string()]));
            assert!(
                home.table_structure(&TableRef::new("sales", "leads"))
                    .await
                    .is_err()
            );
            // A session follows its `USE`: the catalog is the new database's.
            run(&home, &format!("USE [{TREE}]")).await;
            assert_eq!(home.database().as_deref(), Some(TREE));
            assert_eq!(
                names(&home.objects("sales").await.unwrap().relations, |r| &r.name),
                ["leads"]
            );
            run(&home, "USE kerno").await;
            other.close().await;
        }
    });
    let outcome = checks.await;
    // Dropped also when a check failed.
    run(&home, &drop).await;
    if let Err(failed) = outcome {
        std::panic::resume_unwind(failed.into_panic());
    }
}

/// Drops the scratch database `name` when it is there, closing its other
/// sessions first, from `kerno` (a session cannot drop the database it is in).
fn scratch_drop(name: &str) -> String {
    format!(
        "USE kerno; IF DB_ID(N'{name}') IS NOT NULL BEGIN \
         ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
         DROP DATABASE [{name}]; END"
    )
}
