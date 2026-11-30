//! SQL Server's dialect against `kerno-mssql` (K88, part S3): the DDL of
//! every fixture table run back on an empty database, table changes, plans,
//! pending edits by every kind of key, the admin views and `KILL`. Each test
//! skips with a `SKIPPED` line when the container is down. Scratch objects
//! are databases or schemas named `kerno_test_k88_*`, dropped also when a
//! check fails.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use kerno_core::config::ConnectParams;
use kerno_core::exec;
use kerno_core::pending::Pending;
use kerno_core::schema::{ObjectRef, RelationKind, RoutineKind, TableRef, TableStructure};
use kerno_core::sql::{
    CellValue, LexRules, apply_edits, apply_edits_in_transaction, classify, edit_statements,
    split_statements,
};
use kerno_core::table_draft::{
    AutoIncrement, ColumnDraft, ForeignKeyDraft, IndexDraft, TableChange, TableDraft,
};
use kerno_core::{AdminView, Driver, Engine, Error, ResultStore, Session, TxState, testing};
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

/// Every row of the last result of `sql`.
async fn rows(session: &Arc<dyn Session>, sql: &str) -> Vec<Vec<Option<String>>> {
    let collected = exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    (collected.results.last())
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

/// Runs `checks`, then `cleanup` on a fresh session, whether the checks
/// passed or panicked; a panic is then raised again.
async fn then_clean(cleanup: String, checks: impl Future<Output = ()> + Send + 'static) {
    let outcome = tokio::spawn(checks).await;
    let session = open_on(None).await;
    run(&session, &cleanup).await;
    session.close().await;
    if let Err(failed) = outcome {
        std::panic::resume_unwind(failed.into_panic());
    }
}

/// Drops the scratch database `name` when it is there, its other sessions
/// closed first, from `kerno` (a session cannot drop the database it is in).
fn drop_database(name: &str) -> String {
    format!(
        "USE kerno; IF DB_ID(N'{name}') IS NOT NULL BEGIN \
         ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
         DROP DATABASE [{name}]; END"
    )
}

/// Runs a script the way the editor does: split on `;` and `GO` under
/// T-SQL's rules, one statement at a time.
async fn run_script(session: &Arc<dyn Session>, script: &str) {
    for span in split_statements(script, LexRules::MSSQL) {
        run(session, span.text(script)).await;
    }
}

/// What a table's structure says, without what the server numbers or names
/// differently on each database: nothing (everything is compared), except
/// that the foreign keys are put in a stable order.
fn comparable(mut structure: TableStructure) -> TableStructure {
    structure.referenced_by.sort_by(|a, b| a.name.cmp(&b.name));
    structure.foreign_keys.sort_by(|a, b| a.name.cmp(&b.name));
    structure
}

const DDL: &str = "kerno_test_k88_ddl";

/// The fixture's tables, in an order their foreign keys allow.
const TABLES: [(&str, &str); 11] = [
    ("shop", "customers"),
    ("shop", "categories"),
    ("shop", "products"),
    ("shop", "audit_log"),
    ("shop", "orders"),
    ("shop", "order_items"),
    ("shop", "reviews"),
    ("analytics", "events"),
    ("analytics", "big_table"),
    ("dbo", "all_types"),
    ("dbo", "kerno_seed_done"),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ddl_of_every_fixture_table_rebuilds_it_on_an_empty_database() {
    if !testing::available(MS) {
        return;
    }
    let home = open_on(None).await;
    run(&home, &drop_database(DDL)).await;
    run(&home, &format!("CREATE DATABASE [{DDL}]")).await;
    then_clean(drop_database(DDL), async move {
        let empty = open_on(Some(DDL)).await;
        for schema in ["shop", "analytics"] {
            let ddl = home.ddl(&ObjectRef::Schema(schema.into())).await.unwrap();
            assert_eq!(
                ddl,
                format!("CREATE SCHEMA [{schema}] AUTHORIZATION [dbo];")
            );
            run_script(&empty, &ddl).await;
        }
        // What the tables need: the type of a column, the sequence of a
        // default.
        let email = home
            .ddl(&ObjectRef::Type(TableRef::new("shop", "email")))
            .await
            .unwrap();
        assert_eq!(
            email,
            "CREATE TYPE [shop].[email] FROM nvarchar(320) NOT NULL;"
        );
        let lines = home
            .ddl(&ObjectRef::Type(TableRef::new("shop", "order_lines")))
            .await
            .unwrap();
        assert_eq!(
            lines,
            "CREATE TYPE [shop].[order_lines] AS TABLE (\n    [product_id] bigint NOT NULL,\n    \
             [quantity] int NOT NULL\n);"
        );
        let sequence = home
            .ddl(&ObjectRef::Sequence(TableRef::new(
                "shop",
                "invoice_number_seq",
            )))
            .await
            .unwrap();
        assert!(
            sequence.starts_with(
                "CREATE SEQUENCE [shop].[invoice_number_seq] AS bigint START WITH 1000 \
                 INCREMENT BY 1 MINVALUE -9223372036854775808 MAXVALUE 9223372036854775807 \
                 NO CYCLE"
            ),
            "{sequence}"
        );
        for ddl in [email, lines, sequence] {
            run_script(&empty, &ddl).await;
        }
        for (schema, name) in TABLES {
            let table = ObjectRef::Relation(TableRef::new(schema, name), RelationKind::Table);
            let ddl = home.ddl(&table).await.unwrap();
            run_script(&empty, &ddl).await;
        }
        // Read once every table exists: the keys to each are there too.
        for (schema, name) in TABLES {
            let table = TableRef::new(schema, name);
            let was = home.table_structure(&table).await.unwrap();
            let now = empty.table_structure(&table).await.unwrap();
            assert_eq!(comparable(now), comparable(was), "{schema}.{name}");
        }
        let orders = home
            .ddl(&ObjectRef::Relation(
                TableRef::new("shop", "orders"),
                RelationKind::Table,
            ))
            .await
            .unwrap();
        for part in [
            "[id] bigint IDENTITY(1, 1) NOT NULL",
            "[status] varchar(16) NOT NULL CONSTRAINT [orders_status_df] DEFAULT ('pending')",
            "[row_version] rowversion NOT NULL",
            "CONSTRAINT [orders_pkey] PRIMARY KEY CLUSTERED ([id])",
            "CONSTRAINT [orders_customer_fkey] FOREIGN KEY ([customer_id]) REFERENCES \
             [shop].[customers] ([id]) ON DELETE NO ACTION ON UPDATE NO ACTION",
            "CREATE NONCLUSTERED INDEX [orders_status_placed_idx] ON [shop].[orders] \
             ([status], [placed_at] DESC);",
            // SQL Server keeps `CREATE OR ALTER` as `CREATE` and spaces.
            "\nGO\nCREATE   TRIGGER shop.orders_log_status ON shop.orders",
        ] {
            assert!(orders.contains(part), "{part}\n{orders}");
        }

        // Views (the indexed one with its index), routines, triggers: their
        // source, which runs as it is.
        for view in ["order_totals", "product_sales"] {
            let ddl = home
                .ddl(&ObjectRef::Relation(
                    TableRef::new("shop", view),
                    RelationKind::View,
                ))
                .await
                .unwrap();
            run_script(&empty, &ddl).await;
            let table = TableRef::new("shop", view);
            assert_eq!(
                empty.table_structure(&table).await.unwrap(),
                home.table_structure(&table).await.unwrap(),
                "{view}"
            );
        }
        let routine = |name: &str, kind| ObjectRef::Routine {
            schema: "shop".into(),
            name: name.into(),
            kind,
            identity_arguments: String::new(),
        };
        for (name, kind) in [
            ("customer_lifetime_value", RoutineKind::Function),
            ("orders_of", RoutineKind::Function),
            ("cancel_stale_orders", RoutineKind::Procedure),
            ("slow_notice", RoutineKind::Procedure),
        ] {
            let ddl = home.ddl(&routine(name, kind)).await.unwrap();
            let keyword = match kind {
                RoutineKind::Procedure => "PROCEDURE",
                _ => "FUNCTION",
            };
            assert!(
                ddl.contains(&format!("CREATE   {keyword} shop.{name}")),
                "{ddl}"
            );
            run_script(&empty, &ddl).await;
        }
        let trigger = home
            .ddl(&ObjectRef::Trigger {
                table: TableRef::new("shop", "customers"),
                name: "customers_set_updated_at".into(),
            })
            .await
            .unwrap();
        assert!(
            trigger.starts_with("CREATE   TRIGGER shop.customers_set_updated_at"),
            "{trigger}"
        );
        let index = home
            .ddl(&ObjectRef::Index {
                table: TableRef::new("shop", "products"),
                name: "products_active_price_idx".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            index,
            "CREATE NONCLUSTERED INDEX [products_active_price_idx] ON [shop].[products] \
             ([price] DESC) WHERE ([discontinued]=(0));"
        );
        let key = home
            .ddl(&ObjectRef::Index {
                table: TableRef::new("shop", "customers"),
                name: "customers_email_key".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            key,
            "ALTER TABLE [shop].[customers] ADD CONSTRAINT [customers_email_key] \
             UNIQUE NONCLUSTERED ([email]);"
        );
        // The schema's objects are the same, each kind of them.
        let names = |objects: &kerno_core::schema::SchemaObjects| {
            (
                (objects.relations.iter())
                    .map(|r| (r.name.clone(), r.kind))
                    .collect::<Vec<_>>(),
                (objects.routines.iter())
                    .map(|r| (r.name.clone(), r.arguments.clone(), r.returns.clone()))
                    .collect::<Vec<_>>(),
                objects.types.clone(),
                objects.triggers.clone(),
                (objects.sequences.iter())
                    .map(|s| s.name.clone())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            names(&empty.objects("shop").await.unwrap()),
            names(&home.objects("shop").await.unwrap())
        );
        // A database's own statement.
        assert_eq!(
            home.ddl(&ObjectRef::Database(DDL.into())).await.unwrap(),
            format!("CREATE DATABASE [{DDL}] COLLATE SQL_Latin1_General_CP1_CI_AS;")
        );
        empty.close().await;
    })
    .await;
}

/// What the fixture has none of: computed columns stored and not, an index
/// with included columns, a column of its own collation, a GUID key with
/// its default, a binary key, a disabled trigger, a comment on a column.
const ODD_TABLE: &str = "\
CREATE TABLE odd.shapes (
    id uniqueidentifier NOT NULL CONSTRAINT shapes_pkey PRIMARY KEY NONCLUSTERED
        CONSTRAINT shapes_id_df DEFAULT NEWSEQUENTIALID(),
    code binary(16) NOT NULL CONSTRAINT shapes_code_key UNIQUE CLUSTERED,
    w int NOT NULL,
    h int NOT NULL,
    area AS (w * h) PERSISTED NOT NULL,
    perimeter AS (2 * (w + h)),
    label nvarchar(40) COLLATE French_CI_AS NULL,
    note varchar(max) NULL
)";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_table_with_every_odd_column_is_scripted_back_the_same() {
    if !testing::available(MS) {
        return;
    }
    const DB: &str = "kerno_test_k88_odd";
    let home = open_on(None).await;
    run(&home, &drop_database(DB)).await;
    run(&home, &format!("CREATE DATABASE [{DB}]")).await;
    then_clean(drop_database(DB), async move {
        let session = open_on(Some(DB)).await;
        run(&session, "CREATE SCHEMA odd").await;
        run(&session, ODD_TABLE).await;
        run(
            &session,
            "CREATE INDEX shapes_by_area ON odd.shapes (area DESC, w) INCLUDE (label, note)",
        )
        .await;
        run(
            &session,
            "CREATE TRIGGER odd.shapes_noop ON odd.shapes AFTER DELETE AS SET NOCOUNT ON",
        )
        .await;
        run(&session, "DISABLE TRIGGER odd.shapes_noop ON odd.shapes").await;
        run(
            &session,
            "EXEC sys.sp_addextendedproperty N'MS_Description', N'It''s the label', \
             N'SCHEMA', N'odd', N'TABLE', N'shapes', N'COLUMN', N'label'",
        )
        .await;
        let table = TableRef::new("odd", "shapes");
        let was = session.table_structure(&table).await.unwrap();
        let column = |name: &str| was.columns.iter().find(|c| c.name == name).unwrap().clone();
        assert_eq!(
            column("area").generation,
            Some(kerno_core::schema::ColumnGeneration::Stored(
                "([w]*[h])".into()
            ))
        );
        assert_eq!(
            column("perimeter").generation,
            Some(kerno_core::schema::ColumnGeneration::Virtual(
                "((2)*([w]+[h]))".into()
            ))
        );
        assert_eq!(column("label").collation.as_deref(), Some("French_CI_AS"));
        assert_eq!(column("label").comment.as_deref(), Some("It's the label"));
        let index = (was.indexes.iter())
            .find(|i| i.name == "shapes_by_area")
            .unwrap();
        assert_eq!(index.columns, ["area", "w"]);
        assert_eq!(
            index.definition.as_deref(),
            Some(
                "CREATE NONCLUSTERED INDEX [shapes_by_area] ON [odd].[shapes] ([area] DESC, [w]) \
                 INCLUDE ([label], [note])"
            )
        );
        assert!(!was.triggers[0].enabled);
        let ddl = session
            .ddl(&ObjectRef::Relation(table.clone(), RelationKind::Table))
            .await
            .unwrap();
        run(&session, "DROP TABLE odd.shapes").await;
        run_script(&session, &ddl).await;
        assert_eq!(session.table_structure(&table).await.unwrap(), was, "{ddl}");
        session.close().await;
    })
    .await;
}

fn draft_column(name: &str, data_type: &str, nullable: bool) -> ColumnDraft {
    ColumnDraft {
        original: None,
        name: name.into(),
        data_type: data_type.into(),
        nullable,
        default: None,
        comment: None,
        auto_increment: AutoIncrement::Off,
        on_update: None,
        invisible: false,
    }
}

/// Runs `statements` as the structure editor does: in one transaction.
async fn apply_ddl(session: &Arc<dyn Session>, statements: &[String]) {
    run(session, "BEGIN TRANSACTION").await;
    for sql in statements {
        if let Err(error) = exec::collect(session.clone(), sql.as_str()).await {
            let _ = exec::collect(session.clone(), "IF @@TRANCOUNT > 0 ROLLBACK").await;
            panic!("{sql}: {error}");
        }
    }
    run(session, "COMMIT").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tables_are_created_altered_renamed_and_dropped() {
    if !testing::available(MS) {
        return;
    }
    const DB: &str = "kerno_test_k88_alter";
    let home = open_on(None).await;
    run(&home, &drop_database(DB)).await;
    run(&home, &format!("CREATE DATABASE [{DB}]")).await;
    then_clean(drop_database(DB), async move {
        let session = open_on(Some(DB)).await;
        let d = session.dialect();
        run(&session, &d.create_schema_sql("s").unwrap()).await;
        // Created: identity, a default, comments, a key to another table.
        let mut parent = TableDraft::new(TableRef::new("s", "parents"));
        parent
            .columns
            .push(draft_column("code", "nvarchar(10)", false));
        apply_ddl(&session, &d.create_table_sql(&parent).unwrap()).await;
        let mut draft = TableDraft::new(TableRef::new("s", "kids"));
        draft.comment = Some("Children".into());
        draft.columns.push(ColumnDraft {
            default: Some("0".into()),
            comment: Some("how many".into()),
            ..draft_column("n", "int", false)
        });
        draft
            .columns
            .push(draft_column("parent_id", "bigint", true));
        draft.indexes.push(IndexDraft {
            original: None,
            name: "kids_n".into(),
            columns: vec!["n".into()],
            unique: false,
        });
        draft.foreign_keys.push(ForeignKeyDraft {
            original: None,
            name: "kids_parent".into(),
            columns: vec!["parent_id".into()],
            referenced_table: TableRef::new("s", "parents"),
            referenced_columns: vec!["id".into()],
            on_update: "NO ACTION".into(),
            on_delete: "SET NULL".into(),
        });
        apply_ddl(&session, &d.create_table_sql(&draft).unwrap()).await;
        let table = TableRef::new("s", "kids");
        let created = session.table_structure(&table).await.unwrap();
        assert_eq!(created.comment.as_deref(), Some("Children"));
        let n = created
            .columns
            .iter()
            .find(|c| c.name == "n")
            .unwrap()
            .clone();
        assert_eq!(n.default.as_deref(), Some("((0))"));
        assert_eq!(n.comment.as_deref(), Some("how many"));
        assert_eq!(
            created.columns[0].generation,
            Some(kerno_core::schema::ColumnGeneration::IdentityAlways)
        );
        assert_eq!(created.foreign_keys[0].on_delete, "SET NULL");

        // Altered, in the order the editor gives: an index dropped (SQL
        // Server refuses a type change under an index), a type change over a
        // default, NULL, a comment changed and one set twice, a column added
        // and renamed.
        let changes = vec![
            TableChange::DropIndex("kids_n".into()),
            TableChange::AlterColumn {
                name: "n".into(),
                from: n.clone(),
                to: ColumnDraft {
                    data_type: "bigint".into(),
                    nullable: true,
                    comment: Some("how many now".into()),
                    ..ColumnDraft::from(&n)
                },
            },
            TableChange::AddColumn(ColumnDraft {
                default: Some("N'x'".into()),
                ..draft_column("tag", "nvarchar(5)", false)
            }),
            TableChange::RenameColumn {
                from: "parent_id".into(),
                to: "mother]id".into(),
            },
            TableChange::SetTableComment(Some("Kids".into())),
        ];
        apply_ddl(&session, &d.alter_table_sql(&table, &changes).unwrap()).await;
        let altered = session.table_structure(&table).await.unwrap();
        let column = |name: &str| altered.columns.iter().find(|c| c.name == name).cloned();
        let n = column("n").unwrap();
        assert_eq!(
            (
                n.data_type.as_str(),
                n.nullable,
                n.default.as_deref(),
                n.comment.as_deref()
            ),
            ("bigint", true, Some("((0))"), Some("how many now"))
        );
        assert_eq!(column("tag").unwrap().default.as_deref(), Some("(N'x')"));
        assert!(column("mother]id").is_some() && column("parent_id").is_none());
        assert!(altered.indexes.iter().all(|i| i.name != "kids_n"));
        assert_eq!(altered.comment.as_deref(), Some("Kids"));
        let changes = vec![
            TableChange::DropColumn("tag".into()),
            TableChange::AlterColumn {
                name: "n".into(),
                from: n.clone(),
                to: ColumnDraft {
                    default: None,
                    comment: None,
                    ..ColumnDraft::from(&n)
                },
            },
            TableChange::SetTableComment(None),
            TableChange::DropForeignKey("kids_parent".into()),
            TableChange::RenameTable {
                to: "children".into(),
            },
        ];
        apply_ddl(&session, &d.alter_table_sql(&table, &changes).unwrap()).await;
        let renamed = session
            .table_structure(&TableRef::new("s", "children"))
            .await
            .unwrap();
        assert_eq!(
            (renamed.columns.iter())
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "n", "mother]id"]
        );
        let n = &renamed.columns[1];
        assert_eq!((n.default.as_deref(), n.comment.as_deref()), (None, None));
        assert_eq!(renamed.comment, None);
        assert!(renamed.foreign_keys.is_empty());

        // Renamed and dropped: each kind of object.
        let children = TableRef::new("s", "children");
        run(&session, "CREATE INDEX by_n ON s.children (n)").await;
        run(&session, "CREATE SEQUENCE s.numbers").await;
        run(&session, "CREATE TYPE s.code FROM nvarchar(8) NULL").await;
        let index = ObjectRef::Index {
            table: children.clone(),
            name: "by_n".into(),
        };
        for (object, to) in [
            (index, "by_count"),
            (
                ObjectRef::Sequence(TableRef::new("s", "numbers")),
                "counter",
            ),
            (ObjectRef::Type(TableRef::new("s", "code")), "short_code"),
        ] {
            run(&session, &d.rename_sql(&object, to).unwrap()).await;
        }
        let after = session.objects("s").await.unwrap();
        assert_eq!(after.sequences[0].name, "counter");
        assert_eq!(after.types[0].name, "short_code");
        for object in [
            ObjectRef::Index {
                table: children.clone(),
                name: "by_count".into(),
            },
            ObjectRef::Sequence(TableRef::new("s", "counter")),
            ObjectRef::Type(TableRef::new("s", "short_code")),
        ] {
            run(&session, &d.drop_sql(&object).unwrap()).await;
        }
        run(&session, &d.truncate_sql(&children)).await;
        for object in [
            ObjectRef::Relation(children, RelationKind::Table),
            ObjectRef::Relation(TableRef::new("s", "parents"), RelationKind::Table),
            ObjectRef::Schema("s".into()),
        ] {
            run(&session, &d.drop_sql(&object).unwrap()).await;
        }
        assert!(
            session
                .schemas()
                .await
                .unwrap()
                .iter()
                .all(|s| s.name != "s")
        );
        session.close().await;
    })
    .await;
}

/// The review of K88 (D-160): the structure editor's statements skip the
/// check of typed text, so a hostile name of the user's must stay a name.
/// A schema, table, column, index, foreign key and comment named with `'`,
/// `]`, `[`, a space, `.`, `;`, `--`, `/*` and a `GO` line are created,
/// altered (a default dropped by its name and added again around a type
/// change, a rename, a comment set and removed), the catalog shows exactly
/// that, and a sentinel table is untouched. Mutation: `quote_ident` without
/// doubling `]` (the statements fail or reach another object).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hostile_names_stay_names_in_the_editor_s_statements() {
    if !testing::available(MS) {
        return;
    }
    const DB: &str = "kerno_test_d160_names";
    let home = open_on(None).await;
    run(&home, &drop_database(DB)).await;
    run(&home, &format!("CREATE DATABASE [{DB}]")).await;
    then_clean(drop_database(DB), async move {
        let session = open_on(Some(DB)).await;
        let d = session.dialect();
        run(&session, "CREATE TABLE dbo.sentinel (id int PRIMARY KEY)").await;
        run(&session, "INSERT INTO dbo.sentinel VALUES (1), (2)").await;
        let hostile = |base: &str| format!("{base} ']x[ .;--/* \nGO\n DROP TABLE dbo.sentinel --");
        let schema = hostile("s");
        run(&session, &d.create_schema_sql(&schema).unwrap()).await;
        let mut parent = TableDraft::new(TableRef::new(&schema, &hostile("p")));
        parent
            .columns
            .push(draft_column(&hostile("code"), "int", false));
        parent.primary_key = vec![hostile("code")];
        apply_ddl(&session, &d.create_table_sql(&parent).unwrap()).await;
        let table = TableRef::new(&schema, &hostile("t"));
        let column = hostile("c");
        let mut draft = TableDraft::new(table.clone());
        draft.comment = Some(hostile("it's ours"));
        draft.columns.push(ColumnDraft {
            default: Some("0".into()),
            comment: Some(hostile("note")),
            ..draft_column(&column, "int", false)
        });
        draft
            .columns
            .push(draft_column(&hostile("ref"), "int", true));
        draft.indexes.push(IndexDraft {
            original: None,
            name: hostile("i"),
            columns: vec![hostile("ref")],
            unique: false,
        });
        draft.foreign_keys.push(ForeignKeyDraft {
            original: None,
            name: hostile("fk"),
            columns: vec![hostile("ref")],
            referenced_table: parent.table.clone(),
            referenced_columns: vec![hostile("code")],
            on_update: "NO ACTION".into(),
            on_delete: "NO ACTION".into(),
        });
        apply_ddl(&session, &d.create_table_sql(&draft).unwrap()).await;
        let created = session.table_structure(&table).await.unwrap();
        let c = (created.columns.iter())
            .find(|c| c.name == column)
            .unwrap()
            .clone();
        assert_eq!(c.comment.as_deref(), Some(hostile("note").as_str()));
        assert_eq!(
            created.comment.as_deref(),
            Some(hostile("it's ours").as_str())
        );
        assert!(created.indexes.iter().any(|i| i.name == hostile("i")));
        assert!(created.foreign_keys.iter().any(|f| f.name == hostile("fk")));
        // A type change over the default (dropped by its name, added again),
        // a comment removed, a rename.
        let changes = vec![
            TableChange::AlterColumn {
                name: column.clone(),
                from: c.clone(),
                to: ColumnDraft {
                    data_type: "bigint".into(),
                    comment: None,
                    ..ColumnDraft::from(&c)
                },
            },
            TableChange::RenameColumn {
                from: column.clone(),
                to: hostile("renamed"),
            },
            TableChange::SetTableComment(None),
        ];
        apply_ddl(&session, &d.alter_table_sql(&table, &changes).unwrap()).await;
        let altered = session.table_structure(&table).await.unwrap();
        let renamed = (altered.columns.iter())
            .find(|c| c.name == hostile("renamed"))
            .unwrap_or_else(|| panic!("{:?}", altered.columns));
        assert_eq!(
            (
                renamed.data_type.as_str(),
                renamed.default.as_deref(),
                renamed.comment.as_deref()
            ),
            ("bigint", Some("((0))"), None)
        );
        assert_eq!(altered.comment, None);
        // Dropping the default alone: `DECLARE @drop … EXEC (@drop)`.
        let changes = vec![TableChange::AlterColumn {
            name: hostile("renamed"),
            from: renamed.clone(),
            to: ColumnDraft {
                default: None,
                ..ColumnDraft::from(renamed)
            },
        }];
        apply_ddl(&session, &d.alter_table_sql(&table, &changes).unwrap()).await;
        let dropped = session.table_structure(&table).await.unwrap();
        assert!(dropped.columns.iter().all(|c| c.default.is_none()));
        // Nothing else was touched.
        assert_eq!(
            one(&session, "SELECT COUNT(*) FROM dbo.sentinel")
                .await
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            one(&session, "SELECT COUNT(*) FROM sys.tables")
                .await
                .as_deref(),
            Some("3")
        );
        session.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plans_become_trees_with_the_costliest_node_marked() {
    if !testing::available(MS) {
        return;
    }
    let session = open_on(None).await;
    let d = session.dialect();
    let sql = "SELECT c.full_name, COUNT(*) AS n FROM shop.orders o \
               JOIN shop.customers c ON c.id = o.customer_id WHERE o.status = 'paid' \
               GROUP BY c.full_name";
    // Estimated: compiled, not run; one cell of XML.
    let output = one(&session, &d.explain(sql, false)).await.unwrap();
    let plan = d.parse_plan(&output, false).unwrap();
    assert_eq!(plan.root.operation, "SELECT");
    assert!(plan.root.estimated_cost.unwrap() > 0.0);
    let slowest = plan.slowest().unwrap();
    let node = plan.node(&slowest).unwrap();
    assert!(
        node.estimated_cost.is_some() && node.actual_ms.is_none(),
        "{node:?}"
    );
    assert!(plan.root.children[0].actual_rows.is_none());
    // The setting is off again: a plain statement gives its rows.
    assert_eq!(one(&session, "SELECT 41 + 1").await.as_deref(), Some("42"));

    // Actual: the statement runs, its rows first, the plan last.
    let collected = exec::collect(session.clone(), d.explain(sql, true))
        .await
        .unwrap();
    assert_eq!(collected.results.len(), 2);
    assert!(collected.results[0].row_count() > 0);
    let output = collected.results[1].rows()[0][0].clone().unwrap();
    let plan = d.parse_plan(&output, true).unwrap();
    let mut actual = Vec::new();
    let mut stack = vec![&plan.root];
    while let Some(node) = stack.pop() {
        actual.extend(node.actual_rows);
        stack.extend(&node.children);
    }
    assert!(!actual.is_empty());
    assert!(plan.execution_ms.is_some());
    assert!(plan.slowest().is_some());
    assert_eq!(rows(&session, "SELECT 1 UNION ALL SELECT 2").await.len(), 2);

    // An estimated plan of a write runs nothing.
    run(
        &session,
        "CREATE TABLE #kerno_plan (a int); INSERT INTO #kerno_plan VALUES (1), (2)",
    )
    .await;
    let output = one(&session, &d.explain("DELETE FROM #kerno_plan", false))
        .await
        .unwrap();
    assert_eq!(
        d.parse_plan(&output, false).unwrap().root.operation,
        "DELETE"
    );
    assert_eq!(
        one(&session, "SELECT COUNT(*) FROM #kerno_plan")
            .await
            .as_deref(),
        Some("2")
    );
    // A failing statement leaves the setting off too.
    assert!(
        exec::collect(
            session.clone(),
            d.explain("SELECT * FROM no_such_table", true)
        )
        .await
        .is_err()
    );
    assert_eq!(rows(&session, "SELECT 1").await, [[Some("1".to_string())]]);
}

/// D-156 review: a plan's text opens no door. What the app sends for a plan
/// is read as the statement it wraps: a write is a write (STATISTICS XML
/// runs it), a read-only connection refuses it before anything is sent; on a
/// careful connection the server's check refuses every text that sets how
/// statements are read, the plan's own and the same typed by the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_s_text_gets_past_no_guard_and_its_setting_never_outlives_it() {
    if !testing::available(MS) {
        return;
    }
    let session = open_on(None).await;
    let d = session.dialect();
    for analyze in [false, true] {
        let wrapped = classify(
            &d.explain("DELETE FROM shop.audit_log", analyze),
            d.lex_rules(),
        );
        assert!(
            wrapped.writes && wrapped.destructive,
            "{analyze}: {wrapped:?}"
        );
        let typed = format!(
            "SET {} ON; UPDATE shop.orders SET notes = N'x' WHERE id = 1",
            if analyze {
                "STATISTICS XML"
            } else {
                "SHOWPLAN_XML"
            }
        );
        assert!(classify(&typed, d.lex_rules()).writes, "{typed}");
        for text in [d.explain("SELECT 1", analyze), typed] {
            let refused = session.one_statement(&text).await.unwrap_err();
            assert!(
                refused.to_string().contains("changes how SQL Server reads"),
                "{refused}"
            );
        }
    }
    // A read's plan is no write, estimated or actual.
    for analyze in [false, true] {
        let read = classify(&d.explain("SELECT 1", analyze), d.lex_rules());
        assert!(!read.writes, "{analyze}: {read:?}");
    }
    assert_eq!(
        one(
            &session,
            "SELECT COUNT(*) FROM shop.orders WHERE notes = N'x'"
        )
        .await
        .as_deref(),
        Some("0")
    );

    // Cancelled while it runs: the setting goes with the statement.
    let spid = one(&session, "SELECT @@SPID").await.unwrap();
    let watcher = open_on(None).await;
    let mut running = exec::run(
        session.clone(),
        d.explain("WAITFOR DELAY '00:00:20'", true),
        kerno_core::exec::RowLimit::All,
    );
    let mut on_server = false;
    for _ in 0..100 {
        let waiting = one(
            &watcher,
            &format!(
                "SELECT COUNT(*) FROM sys.dm_exec_requests WHERE session_id = {spid} \
                      AND wait_type = 'WAITFOR'"
            ),
        )
        .await;
        if waiting.as_deref() == Some("1") {
            on_server = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(on_server, "the WAITFOR never ran");
    session.cancel().await.unwrap();
    let mut outcome = None;
    while let Some(event) = running.next().await {
        if let kerno_core::exec::ExecEvent::Finished(result) = event {
            outcome = Some(result);
        }
    }
    assert!(
        matches!(outcome, Some(Err(Error::Cancelled))),
        "{outcome:?}"
    );
    let after = exec::collect(session.clone(), "SELECT 1").await.unwrap();
    assert_eq!(after.results.len(), 1, "a plan came back after the cancel");
    watcher.close().await;
}

/// The one row of a Properties query, each value with its column's name.
async fn named(session: &Arc<dyn Session>, sql: String) -> Vec<(String, Option<String>)> {
    let collected = exec::collect(session.clone(), sql.as_str()).await.unwrap();
    let result = &collected.results[0];
    let row = result.rows().into_iter().next().unwrap();
    (result.columns.iter().map(|c| c.name.clone()))
        .zip(row)
        .collect()
}

/// The Properties pages; a database created with a collation, renamed and
/// dropped by the dialect's statements; a table without any key paged in no
/// given order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn properties_databases_and_a_table_without_a_key() {
    if !testing::available(MS) {
        return;
    }
    const FIRST: &str = "kerno_test_k88_db";
    const SECOND: &str = "kerno_test_k88_db2";
    let home = open_on(None).await;
    for name in [FIRST, SECOND] {
        run(&home, &drop_database(name)).await;
    }
    let cleanup = format!("{}; {}", drop_database(FIRST), drop_database(SECOND));
    then_clean(cleanup, async move {
        let d = home.dialect();
        let value = |fields: &[(String, Option<String>)], name: &str| {
            fields
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, v)| v.clone())
        };
        let table = TableRef::new("shop", "customers");
        let fields = named(
            &home,
            d.properties_sql(&table, RelationKind::Table).unwrap(),
        )
        .await;
        assert_eq!(value(&fields, "Kind").as_deref(), Some("USER_TABLE"));
        assert_eq!(value(&fields, "Estimated rows").as_deref(), Some("500"));
        assert_eq!(value(&fields, "Heap").as_deref(), Some("0"));
        assert_eq!(
            value(&fields, "Comment").as_deref(),
            Some("People who can place orders")
        );
        let view = TableRef::new("shop", "product_sales");
        let fields = named(&home, d.properties_sql(&view, RelationKind::View).unwrap()).await;
        assert_eq!(value(&fields, "Schema bound").as_deref(), Some("1"));
        let fields = named(&home, d.schema_properties_sql("shop").unwrap()).await;
        assert_eq!(value(&fields, "Owner").as_deref(), Some("dbo"));
        assert_eq!(value(&fields, "Tables").as_deref(), Some("7"));
        assert_eq!(value(&fields, "Views").as_deref(), Some("2"));
        assert_eq!(value(&fields, "Routines").as_deref(), Some("4"));

        let options = kerno_core::dialect::DatabaseOptions {
            collation: Some("French_CI_AS".into()),
            ..Default::default()
        };
        run(&home, &d.create_database_with_sql(FIRST, &options).unwrap()).await;
        let fields = named(&home, d.database_properties_sql(FIRST).unwrap()).await;
        assert_eq!(value(&fields, "Collation").as_deref(), Some("French_CI_AS"));
        assert_eq!(value(&fields, "Owner").as_deref(), Some("kerno"));
        run(
            &home,
            &d.rename_sql(&ObjectRef::Database(FIRST.into()), SECOND)
                .unwrap(),
        )
        .await;
        let names: Vec<String> = (home.databases().await.unwrap().into_iter())
            .map(|db| db.name)
            .filter(|name| name.starts_with("kerno_test_k88_db"))
            .collect();
        assert_eq!(names, [SECOND]);
        run(
            &home,
            &d.drop_sql(&ObjectRef::Database(SECOND.into())).unwrap(),
        )
        .await;
        assert!(
            home.databases()
                .await
                .unwrap()
                .iter()
                .all(|db| db.name != SECOND)
        );

        // No key and no sort: an order of the server's choosing, which may
        // differ from one page to the next; a sort orders the pages.
        let audit = TableRef::new("shop", "audit_log");
        let structure = home.table_structure(&audit).await.unwrap();
        let page = |sort| {
            kerno_core::browse::page_sql(
                d,
                &structure.columns,
                kerno_core::browse::Page {
                    table: &audit,
                    filter: &kerno_core::browse::Filter::default(),
                    sort,
                    identity: &[],
                    limit: 50,
                    offset: 50,
                },
            )
            .unwrap()
        };
        let unordered = page(None);
        assert_eq!(
            unordered,
            "SELECT * FROM [shop].[audit_log]\nORDER BY (SELECT NULL) OFFSET 50 ROWS FETCH NEXT \
             50 ROWS ONLY"
        );
        let sorted = page(Some(("happened_at", true)));
        assert_eq!(
            sorted,
            "SELECT * FROM [shop].[audit_log]\nORDER BY [happened_at] DESC\nOFFSET 50 ROWS FETCH \
             NEXT 50 ROWS ONLY"
        );
        for sql in [unordered, sorted] {
            run(&home, &sql).await;
        }
    })
    .await;
}

const EDITS: &str = "kerno_test_k88_edits";

/// The page `SELECT * FROM table ORDER BY …` reads, as the grid holds it.
async fn page(session: &Arc<dyn Session>, table: &str, order: &str) -> ResultStore {
    let collected = exec::collect(
        session.clone(),
        format!("SELECT * FROM {EDITS}.{table} ORDER BY {order}"),
    )
    .await
    .unwrap();
    let result = collected.results.into_iter().next().unwrap();
    let mut store = ResultStore::new(result.columns);
    for batch in result.batches {
        store.push(batch);
    }
    store
}

/// The statements `pending` becomes for `table`, keyed as an edit is.
async fn statements(
    session: &Arc<dyn Session>,
    table: &str,
    store: &ResultStore,
    pending: &Pending,
) -> Vec<String> {
    let table = TableRef::new(EDITS, table);
    let structure = session.table_structure(&table).await.unwrap();
    let key = structure.edit_key().unwrap();
    let changes = pending.changes(store, &key).unwrap();
    edit_statements(session.dialect(), &table, &structure.columns, &changes).unwrap()
}

fn column(store: &ResultStore, name: &str) -> usize {
    (store.columns().iter())
        .position(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edits_by_every_kind_of_key_apply_atomically_and_roll_back() {
    if !testing::available(MS) {
        return;
    }
    let setup = open_on(None).await;
    let drop = format!(
        "IF SCHEMA_ID(N'{EDITS}') IS NOT NULL BEGIN \
         DROP TABLE IF EXISTS {EDITS}.guid_keyed, {EDITS}.composite, {EDITS}.bin_keyed, \
           {EDITS}.numbered, {EDITS}.log; \
         DROP SCHEMA {EDITS}; END"
    );
    run(&setup, &drop).await;
    run(&setup, &format!("CREATE SCHEMA {EDITS}")).await;
    for sql in [
        format!(
            "CREATE TABLE {EDITS}.guid_keyed (id uniqueidentifier NOT NULL \
             CONSTRAINT guid_pkey PRIMARY KEY DEFAULT NEWID(), name nvarchar(50) NULL, \
             seen datetime NULL, active bit NULL, rv rowversion)"
        ),
        format!(
            "CREATE TABLE {EDITS}.composite (a int NOT NULL, b nvarchar(10) NOT NULL, \
             v int NULL, CONSTRAINT composite_pkey PRIMARY KEY (a, b))"
        ),
        format!(
            "CREATE TABLE {EDITS}.bin_keyed (id binary(16) NOT NULL CONSTRAINT bin_pkey \
             PRIMARY KEY, v int NULL)"
        ),
        format!(
            "CREATE TABLE {EDITS}.numbered (id int IDENTITY(1, 1) NOT NULL \
             CONSTRAINT numbered_pkey PRIMARY KEY, v int NULL)"
        ),
        format!("CREATE TABLE {EDITS}.log (what nvarchar(10) NOT NULL)"),
        format!(
            "CREATE TRIGGER {EDITS}.numbered_log ON {EDITS}.numbered AFTER INSERT, UPDATE, \
             DELETE AS BEGIN SET NOCOUNT ON; INSERT INTO {EDITS}.log (what) \
             SELECT N'new' FROM inserted UNION ALL SELECT N'old' FROM deleted; END"
        ),
        format!(
            "INSERT INTO {EDITS}.guid_keyed (id, name) VALUES \
             ('6F9619FF-8B86-D011-B42D-00C04FC964FF', N'first'), \
             ('00000000-0000-0000-0000-000000000002', N'second')"
        ),
        format!("INSERT INTO {EDITS}.composite VALUES (1, N'a', 10), (1, N'b', 20), (2, N'a', 30)"),
        format!(
            "INSERT INTO {EDITS}.bin_keyed VALUES \
             (0x000102030405060708090a0b0c0d0e0f, 1), (0xff000000000000000000000000000002, 2)"
        ),
        format!("INSERT INTO {EDITS}.numbered (v) VALUES (1), (2)"),
    ] {
        run(&setup, &sql).await;
    }
    then_clean(drop, async move {
        let session = open_on(None).await;
        // Whatever the session reads dates as, a pending edit writes the
        // same date.
        run(&session, "SET LANGUAGE british; SET DATEFORMAT ydm").await;

        // A GUID key, checked with its row version.
        let store = page(&session, "guid_keyed", "name").await;
        let mut pending = Pending::default();
        pending.set(
            &store,
            0,
            column(&store, "seen"),
            CellValue::Text("2024-02-13 10:11:12.123".into()),
        );
        pending.set(
            &store,
            0,
            column(&store, "active"),
            CellValue::Text("true".into()),
        );
        pending.delete(store.row_count(), [1]);
        let new = pending.add_row(&store);
        pending.set(
            &store,
            new,
            column(&store, "name"),
            CellValue::Text("third".into()),
        );
        let sql = statements(&session, "guid_keyed", &store, &pending).await;
        assert!(
            sql.iter()
                .all(|s| !s.starts_with("INSERT") || !s.contains("[rv]")),
            "{sql:?}"
        );
        assert!(
            sql[0].starts_with("DELETE") && sql[0].contains("AND [rv] = 0x"),
            "{sql:?}"
        );
        apply_edits(&session, &sql)
            .await
            .unwrap_or_else(|failure| panic!("{failure}\n{}", sql.join("\n")));
        assert_eq!(session.tx_state(), TxState::Idle);
        let after = rows(
            &session,
            &format!(
                "SELECT name, CONVERT(nvarchar(30), seen, 121), active FROM {EDITS}.guid_keyed \
                 ORDER BY name"
            ),
        )
        .await;
        let text = |v: &str| Some(v.to_string());
        assert_eq!(
            after,
            [
                vec![text("first"), text("2024-02-13 10:11:12.123"), text("1")],
                vec![text("third"), None, None],
            ]
        );

        // A row changed since it was read is changed by no edit: its version
        // moved.
        let store = page(&session, "guid_keyed", "name").await;
        let other = open_on(None).await;
        run(
            &other,
            &format!("UPDATE {EDITS}.guid_keyed SET name = N'touched' WHERE name = N'first'"),
        )
        .await;
        for delete in [false, true] {
            let mut pending = Pending::default();
            if delete {
                pending.delete(store.row_count(), [0]);
            } else {
                pending.set(
                    &store,
                    0,
                    column(&store, "name"),
                    CellValue::Text("mine".into()),
                );
            }
            let sql = statements(&session, "guid_keyed", &store, &pending).await;
            let failure = apply_edits(&session, &sql).await.unwrap_err();
            assert!(
                failure
                    .to_string()
                    .contains("modified or deleted by someone else"),
                "{failure}"
            );
        }
        assert_eq!(
            one(
                &session,
                &format!("SELECT COUNT(*) FROM {EDITS}.guid_keyed WHERE name = N'touched'")
            )
            .await
            .as_deref(),
            Some("1")
        );

        // A composite key: all of it in the WHERE.
        let store = page(&session, "composite", "a, b").await;
        let mut pending = Pending::default();
        pending.set(&store, 1, column(&store, "v"), CellValue::Text("21".into()));
        pending.delete(store.row_count(), [2]);
        let new = pending.add_row(&store);
        for (name, value) in [("a", "3"), ("b", "c"), ("v", "40")] {
            pending.set(
                &store,
                new,
                column(&store, name),
                CellValue::Text(value.into()),
            );
        }
        let sql = statements(&session, "composite", &store, &pending).await;
        assert!(sql[1].ends_with("WHERE [a] = 1 AND [b] = N'b'"), "{sql:?}");
        apply_edits(&session, &sql).await.unwrap();
        assert_eq!(
            rows(
                &session,
                &format!("SELECT a, b, v FROM {EDITS}.composite ORDER BY a, b")
            )
            .await,
            [
                vec![text("1"), text("a"), text("10")],
                vec![text("1"), text("b"), text("21")],
                vec![text("3"), text("c"), text("40")],
            ]
        );

        // A binary key, as its bytes.
        let store = page(&session, "bin_keyed", "id").await;
        let mut pending = Pending::default();
        pending.set(&store, 1, column(&store, "v"), CellValue::Text("22".into()));
        pending.delete(store.row_count(), [0]);
        let new = pending.add_row(&store);
        pending.set(
            &store,
            new,
            column(&store, "id"),
            CellValue::Bytes(vec![0xab; 16]),
        );
        let sql = statements(&session, "bin_keyed", &store, &pending).await;
        assert!(
            sql[0].ends_with("WHERE [id] = 0x000102030405060708090a0b0c0d0e0f"),
            "{sql:?}"
        );
        apply_edits(&session, &sql).await.unwrap();
        assert_eq!(
            rows(
                &session,
                &format!(
                    "SELECT CONVERT(varchar(40), id, 1), v FROM {EDITS}.bin_keyed ORDER BY id"
                )
            )
            .await,
            [
                vec![text("0xABABABABABABABABABABABABABABABAB"), None],
                vec![text("0xFF000000000000000000000000000002"), text("22")],
            ]
        );

        // An identity is left to the server; a trigger's own writes do not
        // count as the edit's rows.
        let store = page(&session, "numbered", "id").await;
        let mut pending = Pending::default();
        let new = pending.add_row(&store);
        pending.set(
            &store,
            new,
            column(&store, "v"),
            CellValue::Text("3".into()),
        );
        pending.set(&store, 0, column(&store, "v"), CellValue::Text("10".into()));
        pending.delete(store.row_count(), [1]);
        let sql = statements(&session, "numbered", &store, &pending).await;
        assert_eq!(
            sql.last().unwrap(),
            &format!("INSERT INTO [{EDITS}].[numbered] ([v]) VALUES (3)")
        );
        apply_edits(&session, &sql).await.unwrap();
        assert_eq!(
            rows(
                &session,
                &format!("SELECT id, v FROM {EDITS}.numbered ORDER BY id")
            )
            .await,
            [vec![text("1"), text("10")], vec![text("3"), text("3")]]
        );
        assert_eq!(
            one(&session, &format!("SELECT COUNT(*) FROM {EDITS}.log"))
                .await
                .as_deref(),
            Some("6")
        );

        // Atomic: the second statement fails (a key that exists), the first
        // is undone.
        let store = page(&session, "composite", "a, b").await;
        let mut pending = Pending::default();
        pending.set(&store, 0, column(&store, "v"), CellValue::Text("99".into()));
        let new = pending.add_row(&store);
        for (name, value) in [("a", "1"), ("b", "b")] {
            pending.set(
                &store,
                new,
                column(&store, name),
                CellValue::Text(value.into()),
            );
        }
        let sql = statements(&session, "composite", &store, &pending).await;
        let failure = apply_edits(&session, &sql).await.unwrap_err();
        assert_eq!(failure.statement, Some(1), "{failure}");
        assert_eq!(session.tx_state(), TxState::Idle);
        assert_eq!(
            one(
                &session,
                &format!("SELECT v FROM {EDITS}.composite WHERE a = 1 AND b = N'a'")
            )
            .await
            .as_deref(),
            Some("10")
        );

        // Inside a transaction of the user's: back to the savepoint, the
        // transaction and its earlier work kept.
        run(&session, "BEGIN TRANSACTION").await;
        run(
            &session,
            &format!("UPDATE {EDITS}.composite SET v = 11 WHERE a = 1 AND b = N'a'"),
        )
        .await;
        let failure = apply_edits_in_transaction(&session, &sql)
            .await
            .unwrap_err();
        assert_eq!(failure.statement, Some(1), "{failure}");
        assert_eq!(session.tx_state(), TxState::Open);
        assert_eq!(
            one(
                &session,
                &format!("SELECT v FROM {EDITS}.composite WHERE a = 1 AND b = N'a'")
            )
            .await
            .as_deref(),
            Some("11")
        );
        let fine = statements(&session, "composite", &store, &{
            let mut pending = Pending::default();
            pending.set(&store, 0, column(&store, "v"), CellValue::Text("12".into()));
            pending
        })
        .await;
        apply_edits_in_transaction(&session, &fine).await.unwrap();
        assert_eq!(session.tx_state(), TxState::Open);
        run(&session, "ROLLBACK").await;
        assert_eq!(
            one(
                &session,
                &format!("SELECT v FROM {EDITS}.composite WHERE a = 1 AND b = N'a'")
            )
            .await
            .as_deref(),
            Some("10")
        );
        other.close().await;
        session.close().await;
    })
    .await;
}

/// D-156: money is read exactly by the table view (as `decimal(19, 4)`),
/// so the largest and smallest money values are keys an edit matches; a
/// value shown rounded is refused before anything runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn money_keys_are_matched_exactly_and_a_rounded_one_is_refused() {
    if !testing::available(MS) {
        return;
    }
    const MONEY: &str = "kerno_test_k88_money";
    let setup = open_on(None).await;
    let drop = format!(
        "IF SCHEMA_ID(N'{MONEY}') IS NOT NULL BEGIN DROP TABLE IF EXISTS {MONEY}.priced; \
         DROP SCHEMA {MONEY}; END"
    );
    run(&setup, &drop).await;
    run(&setup, &format!("CREATE SCHEMA {MONEY}")).await;
    run(
        &setup,
        &format!(
            "CREATE TABLE {MONEY}.priced (price money NOT NULL PRIMARY KEY, small smallmoney \
             NULL, v int NULL); INSERT INTO {MONEY}.priced VALUES \
             (922337203685477.5807, 214748.3647, 1), (-922337203685477.5808, -214748.3648, 2), \
             (1.0001, 0.0001, 3)"
        ),
    )
    .await;
    then_clean(drop, async move {
        let session = open_on(None).await;
        let table = TableRef::new(MONEY, "priced");
        let structure = session.table_structure(&table).await.unwrap();
        let key = structure.edit_key().unwrap();
        let sql = kerno_core::browse::page_sql(
            session.dialect(),
            &structure.columns,
            kerno_core::browse::Page {
                table: &table,
                filter: &kerno_core::browse::Filter::default(),
                sort: None,
                identity: &key,
                limit: 100,
                offset: 0,
            },
        )
        .unwrap();
        assert!(
            sql.starts_with(
                "SELECT CONVERT(decimal(19, 4), [price]) AS [price], \
             CONVERT(decimal(19, 4), [small]) AS [small], [v] FROM"
            ),
            "{sql}"
        );
        let collected = exec::collect(session.clone(), sql.as_str()).await.unwrap();
        let result = collected.results.into_iter().next().unwrap();
        let mut store = ResultStore::new(result.columns);
        for batch in result.batches {
            store.push(batch);
        }
        assert_eq!(store.text(0, 0), Some("-922337203685477.5808"));
        assert_eq!(store.text(2, 0), Some("922337203685477.5807"));
        assert_eq!(store.text(2, 1), Some("214748.3647"));
        let mut pending = Pending::default();
        pending.set(&store, 0, 2, CellValue::Text("20".into()));
        pending.set(&store, 2, 2, CellValue::Text("10".into()));
        pending.set(&store, 2, 1, CellValue::Text("-214748.3648".into()));
        let changes = pending.changes(&store, &key).unwrap();
        let statements =
            edit_statements(session.dialect(), &table, &structure.columns, &changes).unwrap();
        assert!(
            statements
                .iter()
                .any(|s| s.ends_with("WHERE [price] = 922337203685477.5807")),
            "{statements:?}"
        );
        apply_edits(&session, &statements)
            .await
            .unwrap_or_else(|failure| panic!("{failure}\n{}", statements.join("\n")));
        assert_eq!(
            rows(
                &session,
                &format!(
                    "SELECT CONVERT(varchar(40), price, 2), CONVERT(varchar(40), small, 2), v \
                     FROM {MONEY}.priced ORDER BY price"
                )
            )
            .await,
            [
                ["-922337203685477.5808", "-214748.3648", "20"].map(|v| Some(v.to_string())),
                ["1.0001", "0.0001", "3"].map(|v| Some(v.to_string())),
                ["922337203685477.5807", "-214748.3648", "10"].map(|v| Some(v.to_string())),
            ]
        );
        // A key the driver showed rounded: refused in words, nothing sent.
        let rounded = [kerno_core::sql::RowChange::Delete {
            key: vec![("price".into(), CellValue::Text("≈922337203685477.6".into()))],
        }];
        let refused =
            edit_statements(session.dialect(), &table, &structure.columns, &rounded).unwrap_err();
        assert!(refused.to_string().contains("shown rounded"), "{refused}");
        session.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_admin_views_read_and_kill_ends_a_session_of_ours() {
    if !testing::available(MS) {
        return;
    }
    const LOCKS: &str = "kerno_test_k88_locks";
    let setup = open_on(None).await;
    let drop = format!(
        "IF SCHEMA_ID(N'{LOCKS}') IS NOT NULL BEGIN DROP TABLE IF EXISTS {LOCKS}.held; \
         DROP SCHEMA {LOCKS}; END"
    );
    run(&setup, &drop).await;
    run(&setup, &format!("CREATE SCHEMA {LOCKS}")).await;
    run(
        &setup,
        &format!("CREATE TABLE {LOCKS}.held (id int PRIMARY KEY, v int); INSERT INTO {LOCKS}.held VALUES (1, 1)"),
    )
    .await;
    then_clean(drop, async move {
        let admin = open_on(None).await;
        for view in [
            AdminView::Sessions,
            AdminView::Roles,
            AdminView::Grants,
            AdminView::DatabaseSizes,
            AdminView::TableSizes,
            AdminView::Settings,
            AdminView::Locks,
        ] {
            let sql = admin.admin_query(view).unwrap();
            // The grid runs them as the user's statements: reads.
            assert!(!classify(&sql, LexRules::MSSQL).writes, "{view:?}");
            exec::collect(admin.clone(), sql.as_str())
                .await
                .unwrap_or_else(|error| panic!("{view:?}: {error}"));
        }
        let me = one(&admin, "SELECT @@SPID").await.unwrap();
        let sessions = rows(&admin, &admin.admin_query(AdminView::Sessions).unwrap()).await;
        let mine = sessions
            .iter()
            .find(|row| row[0].as_deref() == Some(me.as_str()))
            .unwrap();
        assert_eq!(mine[1].as_deref(), Some("kerno"));
        let sizes = rows(&admin, &admin.admin_query(AdminView::TableSizes).unwrap()).await;
        assert!(sizes.iter().any(|row| row[0].as_deref() == Some("shop")
            && row[1].as_deref() == Some("orders")
            && row[2].as_deref() == Some("5000")));
        let settings = rows(&admin, &admin.admin_query(AdminView::Settings).unwrap()).await;
        assert!(
            settings
                .iter()
                .any(|row| row[0].as_deref() == Some("max server memory (MB)"))
        );

        // A session holding a row, another waiting for it: the lock list
        // names both; KILL ends the waiting one.
        let holder = open_on(None).await;
        let waiter = open_on(None).await;
        let holding = one(&holder, "SELECT @@SPID").await.unwrap();
        let waiting = one(&waiter, "SELECT @@SPID").await.unwrap();
        run(
            &holder,
            &format!("BEGIN TRANSACTION; UPDATE {LOCKS}.held SET v = 2 WHERE id = 1"),
        )
        .await;
        let blocked = tokio::spawn({
            let waiter = waiter.clone();
            async move {
                exec::collect(
                    waiter,
                    format!("UPDATE {LOCKS}.held SET v = 3 WHERE id = 1"),
                )
                .await
            }
        });
        let locks = admin.admin_query(AdminView::Locks).unwrap();
        let mut seen = None;
        for _ in 0..100 {
            let found = rows(&admin, &locks).await;
            if let Some(row) = found
                .iter()
                .find(|row| row[0].as_deref() == Some(waiting.as_str()))
            {
                seen = Some(row.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let row = seen.expect("the waiting session in the lock list");
        assert_eq!(row[8].as_deref(), Some(holding.as_str()), "{row:?}");
        assert!(admin.terminate_session("not a number").await.is_err());
        admin.terminate_session(&waiting).await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(30), blocked)
            .await
            .expect("the killed session's statement ends")
            .unwrap();
        assert!(ended.is_err(), "{ended:?}");
        assert!(matches!(
            admin.cancel_session(&holding).await,
            Err(Error::Unsupported(_))
        ));
        run(&holder, "ROLLBACK").await;
        holder.close().await;
        admin.close().await;
    })
    .await;
}
