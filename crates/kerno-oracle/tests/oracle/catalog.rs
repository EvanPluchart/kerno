//! Oracle's catalog, DDL and plans (K89, parts O2 and O3, D-161), against
//! `kerno-oracle`: every kind of object of the fixture, a schema other than
//! the user's, a user without `SELECT_CATALOG_ROLE`, a schema of look-alikes
//! that cannot feed Kerno's queries, the DDL run back in `KERNO_TEST`, and
//! plans as trees.

use std::sync::Arc;

use super::common::*;
use kerno_core::schema::{
    Change, ColumnGeneration, ConstraintKind, ObjectRef, RelationKind, RoutineKind, TableRef,
    TableStructure, Tie, TypeShape,
};
use kerno_core::sql::LexRules;
use kerno_core::sql::split::split_statements;
use kerno_core::{Error, Session, TxState, TypeKind};

fn table(schema: &str, name: &str) -> TableRef {
    TableRef::new(schema, name)
}

async fn structure(session: &Arc<dyn Session>, schema: &str, name: &str) -> TableStructure {
    session
        .table_structure(&table(schema, name))
        .await
        .unwrap_or_else(|error| panic!("{schema}.{name}: {error}"))
}

fn column<'a>(structure: &'a TableStructure, name: &str) -> &'a kerno_core::schema::ColumnInfo {
    structure
        .columns
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fixture_is_introspected() {
    if !ready() {
        return;
    }
    let session = open().await;
    let databases = session.databases().await.unwrap();
    assert_eq!(databases.len(), 1);
    assert_eq!(databases[0].name, "FREEPDB1");
    assert_eq!(databases[0].encoding.as_deref(), Some("AL32UTF8"));

    // Schemas are users: the connected one first, Oracle's own marked.
    let schemas = session.schemas().await.unwrap();
    assert_eq!(schemas[0].name, "KERNO");
    for (name, system) in [
        ("SHOP", false),
        ("ANALYTICS", false),
        ("SYS", true),
        ("SYSTEM", true),
    ] {
        let found = schemas.iter().find(|s| s.name == name).expect(name);
        assert_eq!(found.is_system, system, "{name}");
    }

    let objects = session.objects("SHOP").await.unwrap();
    let relations: Vec<(&str, RelationKind)> = objects
        .relations
        .iter()
        .map(|r| (r.name.as_str(), r.kind))
        .collect();
    assert_eq!(
        relations,
        [
            ("AUDIT_LOG", RelationKind::Table),
            ("CATEGORIES", RelationKind::Table),
            ("CUSTOMERS", RelationKind::Table),
            ("ORDERS", RelationKind::Table),
            ("ORDER_ITEMS", RelationKind::Table),
            ("ORDER_TOTALS", RelationKind::View),
            ("PRODUCTS", RelationKind::Table),
            ("PRODUCT_SALES", RelationKind::MaterializedView),
            ("REVIEWS", RelationKind::Table),
        ],
        "the materialized view's own table is not listed twice"
    );
    let customers = objects
        .relations
        .iter()
        .find(|r| r.name == "CUSTOMERS")
        .unwrap();
    assert_eq!(
        customers.comment.as_deref(),
        Some("People who can place orders")
    );
    // KERNO may read every segment (SELECT_CATALOG_ROLE): sizes.
    assert!(
        customers.size_bytes.is_some_and(|bytes| bytes > 0),
        "{customers:?}"
    );
    assert!(customers.row_estimate.is_some(), "the optimizer's estimate");

    let routine = |name: &str| {
        objects
            .routines
            .iter()
            .find(|r| r.name == name)
            .expect(name)
    };
    let value = routine("CUSTOMER_LIFETIME_VALUE");
    assert_eq!(value.kind, RoutineKind::Function);
    assert_eq!(value.arguments, "P_CUSTOMER_ID IN NUMBER");
    assert_eq!(value.returns.as_deref(), Some("NUMBER"));
    let cancel = routine("CANCEL_STALE_ORDERS");
    assert_eq!(cancel.kind, RoutineKind::Procedure);
    assert_eq!(cancel.arguments, "P_OLDER_THAN IN INTERVAL DAY TO SECOND");
    assert_eq!(routine("SLOW_NOTICE").returns.as_deref(), Some("VARCHAR2"));
    // Package members under their package, not as routines.
    assert!(
        objects
            .routines
            .iter()
            .all(|r| r.name != "OPEN_ORDER_COUNT")
    );
    let package = &objects.packages[0];
    assert_eq!(
        (package.name.as_str(), package.has_body),
        ("ORDER_API", true)
    );
    let members: Vec<(&str, RoutineKind, &str)> = package
        .members
        .iter()
        .map(|m| (m.name.as_str(), m.kind, m.arguments.as_str()))
        .collect();
    assert_eq!(
        members,
        [
            (
                "OPEN_ORDER_COUNT",
                RoutineKind::Function,
                "P_CUSTOMER_ID IN NUMBER"
            ),
            (
                "MARK_SHIPPED",
                RoutineKind::Procedure,
                "P_ORDER_ID IN NUMBER, P_AT IN TIMESTAMP"
            ),
        ]
    );
    // Identity columns' sequences are Oracle's (`ISEQ$$_`): left out.
    let sequences: Vec<&str> = objects.sequences.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(sequences, ["INVOICE_NUMBER_SEQ"]);
    let address = objects.types.iter().find(|t| t.name == "ADDRESS").unwrap();
    assert_eq!(
        address.shape,
        TypeShape::Composite(vec![
            ("STREET".into(), "VARCHAR2(200 BYTE)".into()),
            ("CITY".into(), "VARCHAR2(100 BYTE)".into()),
            ("POSTAL_CODE".into(), "VARCHAR2(10 BYTE)".into()),
            ("COUNTRY".into(), "CHAR(2 BYTE)".into()),
        ])
    );
    let tags = objects.types.iter().find(|t| t.name == "TAG_LIST").unwrap();
    assert!(
        matches!(&tags.shape, TypeShape::Domain { base, .. } if base == "VARRAY(10) OF VARCHAR2(40 BYTE)"),
        "{tags:?}"
    );
    let triggers: Vec<(&str, &str, &str, &str, &str)> = objects
        .triggers
        .iter()
        .map(|t| {
            (
                t.name.as_str(),
                t.table.as_str(),
                t.timing.as_str(),
                t.events.as_str(),
                t.level.as_str(),
            )
        })
        .collect();
    assert_eq!(
        triggers,
        [
            (
                "CUSTOMERS_SET_UPDATED_AT",
                "CUSTOMERS",
                "BEFORE",
                "UPDATE",
                "ROW"
            ),
            ("ORDERS_LOG_STATUS", "ORDERS", "AFTER", "UPDATE", "ROW"),
        ]
    );
    assert!(
        objects.triggers[1]
            .action
            .starts_with("WHEN (NEW.status <> OLD.status)"),
        "{:?}",
        objects.triggers[1]
    );
    assert_eq!(objects.synonyms.len(), 1);
    assert_eq!(
        (
            objects.synonyms[0].name.as_str(),
            objects.synonyms[0].target.as_str()
        ),
        ("CLIENTS", "SHOP.CUSTOMERS")
    );
    assert!(objects.invalid.is_empty(), "{:?}", objects.invalid);

    // Tables.
    let customers = structure(&session, "SHOP", "CUSTOMERS").await;
    let id = column(&customers, "ID");
    assert_eq!(
        (
            id.data_type.as_str(),
            id.kind,
            &id.generation,
            id.default.as_deref(),
            id.primary_key_position
        ),
        (
            "NUMBER(19)",
            TypeKind::Integer,
            &Some(ColumnGeneration::IdentityAlways),
            None,
            Some(1)
        )
    );
    let email = column(&customers, "EMAIL");
    assert_eq!(email.data_type, "VARCHAR2(320 BYTE) DOMAIN SHOP.EMAIL");
    assert_eq!((email.kind, email.nullable), (TypeKind::Text, false));
    assert_eq!(
        column(&customers, "IS_ACTIVE").default.as_deref(),
        Some("TRUE")
    );
    assert_eq!(column(&customers, "TAGS").data_type, "SHOP.TAG_LIST");
    assert_eq!(column(&customers, "TAGS").kind, TypeKind::Other);
    assert_eq!(
        column(&customers, "TAGS").comment.as_deref(),
        Some("Free-form labels used by support")
    );
    assert_eq!(
        column(&customers, "PREFERENCES").default.as_deref(),
        Some("JSON('{}')")
    );
    let created = column(&customers, "CREATED_AT");
    assert_eq!(
        (
            created.data_type.as_str(),
            created.kind,
            created.default.as_deref()
        ),
        (
            "TIMESTAMP(6) WITH TIME ZONE",
            TypeKind::DateTimeTz,
            Some("SYSTIMESTAMP")
        )
    );
    let kinds: Vec<(ConstraintKind, &str)> = customers
        .constraints
        .iter()
        .map(|c| (c.kind, c.definition.as_str()))
        .filter(|(kind, _)| *kind != ConstraintKind::Check)
        .collect();
    assert!(
        kinds.contains(&(ConstraintKind::PrimaryKey, "PRIMARY KEY (ID)")),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&(ConstraintKind::Unique, "UNIQUE (EMAIL)")),
        "{kinds:?}"
    );
    // NOT NULL is the column's, never a check of its own here.
    assert!(
        !customers
            .constraints
            .iter()
            .any(|c| c.definition.contains("IS NOT NULL")),
        "{:?}",
        customers.constraints
    );
    assert_eq!(
        customers.comment.as_deref(),
        Some("People who can place orders")
    );
    assert_eq!(customers.triggers.len(), 1);
    let referrers: Vec<String> = customers
        .referenced_by
        .iter()
        .map(|k| {
            format!(
                "{}.{}({})",
                k.table.schema,
                k.table.name,
                k.columns.join(",")
            )
        })
        .collect();
    for referrer in [
        "ANALYTICS.EVENTS(CUSTOMER_ID)",
        "SHOP.ORDERS(CUSTOMER_ID)",
        "SHOP.REVIEWS(CUSTOMER_ID)",
    ] {
        assert!(referrers.contains(&referrer.to_string()), "{referrers:?}");
    }

    let categories = structure(&session, "SHOP", "CATEGORIES").await;
    assert_eq!(
        column(&categories, "ID").generation,
        Some(ColumnGeneration::IdentityByDefault)
    );
    let parent = &categories.foreign_keys[0];
    assert_eq!(
        (
            parent.referenced_table.name.as_str(),
            parent.on_delete.as_str(),
            parent.on_update.as_str()
        ),
        ("CATEGORIES", "SET NULL", "NO ACTION")
    );

    let products = structure(&session, "SHOP", "PRODUCTS").await;
    let index = |name: &str| {
        products
            .indexes
            .iter()
            .find(|i| i.name == name)
            .expect(name)
    };
    assert_eq!(
        index("PRODUCTS_UPPER_NAME_IDX").columns,
        ["UPPER(\"NAME\")"]
    );
    assert_eq!(
        index("PRODUCTS_PRICE_DESC_IDX").definition.as_deref(),
        Some("CREATE INDEX SHOP.PRODUCTS_PRICE_DESC_IDX ON SHOP.PRODUCTS (PRICE DESC)")
    );
    assert!(index("PRODUCTS_SKU_KEY").backs_constraint);
    assert_eq!(
        column(&products, "DIMENSIONS").data_type,
        "VECTOR(3,FLOAT64,DENSE)"
    );
    assert_eq!(column(&products, "DIMENSIONS").kind, TypeKind::Array);
    assert_eq!(column(&products, "PUBLIC_ID").data_type, "RAW(16)");
    assert_eq!(column(&products, "WEIGHT_KG").kind, TypeKind::Float);
    assert!(
        products
            .constraints
            .iter()
            .any(|c| c.kind == ConstraintKind::Check && c.definition == "CHECK (price >= 0)"),
        "{:?}",
        products.constraints
    );

    let orders = structure(&session, "SHOP", "ORDERS").await;
    assert_eq!(
        column(&orders, "INVOICE_NUMBER").default.as_deref(),
        Some("shop.invoice_number_seq.NEXTVAL"),
        "a default as it was typed"
    );
    assert_eq!(column(&orders, "CURRENCY").data_type, "CHAR(3 BYTE)");

    let items = structure(&session, "SHOP", "ORDER_ITEMS").await;
    assert_eq!(
        items.row_identity(),
        Some(vec!["ORDER_ID".to_string(), "LINE_NO".into()])
    );
    assert!(items.foreign_keys.iter().any(|k| k.on_delete == "CASCADE"));

    // A table without a key: found by its ROWID and the values it was read
    // with (not its JSON).
    let audit = structure(&session, "SHOP", "AUDIT_LOG").await;
    assert_eq!(audit.row_identity(), None);
    assert_eq!(
        kerno_core::sql::edits::edit_identity(session.dialect(), &audit),
        Some(vec![
            "ROWID".to_string(),
            "HAPPENED_AT".into(),
            "ACTOR".into(),
            "ACTION".into()
        ])
    );

    let view = structure(&session, "SHOP", "ORDER_TOTALS").await;
    assert_eq!(view.columns[0].name, "ORDER_ID");
    assert_eq!(
        view.comment.as_deref(),
        Some("Order totals recomputed from the lines")
    );
    let sales = structure(&session, "SHOP", "PRODUCT_SALES").await;
    assert_eq!(column(&sales, "REVENUE").data_type, "NUMBER(14,2)");
    assert_eq!(sales.indexes[0].name, "PRODUCT_SALES_PRODUCT_IDX");

    // Every type of the type table, as Oracle writes it.
    let types = structure(&session, "KERNO", "SAMPLE_TYPES").await;
    for (name, data_type) in [
        ("C_NUMBER", "NUMBER"),
        ("C_FLOAT", "FLOAT(126)"),
        ("C_CHAR", "CHAR(5 BYTE)"),
        ("C_NCHAR", "NCHAR(5)"),
        ("C_NVARCHAR2", "NVARCHAR2(50)"),
        ("C_LONG", "LONG"),
        ("C_TIMESTAMP_LTZ", "TIMESTAMP(6) WITH LOCAL TIME ZONE"),
        ("C_INTERVAL_YM", "INTERVAL YEAR(4) TO MONTH"),
        ("C_INTERVAL_DS", "INTERVAL DAY(3) TO SECOND(6)"),
        ("C_ROWID", "ROWID"),
        ("C_ADDRESS", "SHOP.ADDRESS"),
        ("C_VECTOR", "VECTOR(3,FLOAT32,DENSE)"),
    ] {
        assert_eq!(column(&types, name).data_type, data_type, "{name}");
    }

    // What a change reaches.
    let drop_customers = Change::Drop {
        object: ObjectRef::Relation(table("SHOP", "CUSTOMERS"), RelationKind::Table),
        cascade: false,
    };
    let reached: Vec<(Tie, String, String)> = session
        .dependents(&drop_customers)
        .await
        .unwrap()
        .into_iter()
        .map(|d| (d.tie, d.kind, d.name))
        .collect();
    assert!(
        reached.contains(&(
            Tie::Blocks,
            "foreign key".into(),
            format!("{} on ANALYTICS.EVENTS", analytics_key(&customers))
        )),
        "{reached:?}"
    );
    assert!(
        reached.contains(&(Tie::Breaks, "synonym".into(), "SHOP.CLIENTS".into())),
        "{reached:?}"
    );
    // Its own trigger goes with it.
    assert!(
        !reached
            .iter()
            .any(|(_, _, name)| name.contains("CUSTOMERS_SET_UPDATED_AT")),
        "{reached:?}"
    );
    let drop_orders = Change::Drop {
        object: ObjectRef::Relation(table("SHOP", "ORDERS"), RelationKind::Table),
        cascade: false,
    };
    let reached: Vec<String> = session
        .dependents(&drop_orders)
        .await
        .unwrap()
        .into_iter()
        .filter(|d| d.tie == Tie::Breaks)
        .map(|d| format!("{} {}", d.kind, d.name))
        .collect();
    for dependent in [
        "view SHOP.ORDER_TOTALS",
        "function SHOP.CUSTOMER_LIFETIME_VALUE",
        "procedure SHOP.CANCEL_STALE_ORDERS",
        "package body SHOP.ORDER_API",
    ] {
        assert!(
            reached.contains(&dependent.to_string()),
            "{dependent}: {reached:?}"
        );
    }
    let drop_type = Change::Drop {
        object: ObjectRef::Type(table("SHOP", "ADDRESS")),
        cascade: false,
    };
    let reached = session.dependents(&drop_type).await.unwrap();
    assert!(
        reached
            .iter()
            .any(|d| d.tie == Tie::Blocks && d.name == "SHOP.CUSTOMERS"),
        "{reached:?}"
    );

    // Completion.
    let catalog = session.completion_catalog().await.unwrap();
    assert_eq!(catalog.search_path, ["KERNO"]);
    assert!(catalog.schemas.iter().all(|s| s.name != "SYS"));
    let shop = catalog.schemas.iter().find(|s| s.name == "SHOP").unwrap();
    let orders = shop.relations.iter().find(|r| r.name == "ORDERS").unwrap();
    assert!(orders.columns.iter().any(|c| c.name == "CUSTOMER_ID"));
    assert_eq!(orders.foreign_keys[0].referenced_table, "CUSTOMERS");
    assert!(shop.routines.contains(&"ORDER_API".to_string()));
    let sales = shop
        .relations
        .iter()
        .find(|r| r.name == "PRODUCT_SALES")
        .unwrap();
    assert_eq!(sales.columns.len(), 5, "once, not twice");
    session.close().await;
}

/// The name of ANALYTICS.EVENTS' key to SHOP.CUSTOMERS (the system's).
fn analytics_key(customers: &TableStructure) -> String {
    customers
        .referenced_by
        .iter()
        .find(|k| k.table.schema == "ANALYTICS")
        .map(|k| k.name.clone())
        .unwrap_or_default()
}

/// A user without `SELECT_CATALOG_ROLE` reading a schema it does not own:
/// the objects it may see, no sizes, the DDL and the admin views refused in
/// words naming the right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_without_the_catalog_role_reads_another_schema() {
    if !ready() {
        return;
    }
    let params = kerno_core::config::ConnectParams {
        user: "kerno_readonly".into(),
        password: Some(kerno_core::Secret::new("kerno_ro_pw")),
        ..kerno_core::testing::params(ORA)
    };
    let session = connect(&params).await.unwrap();
    assert_eq!(session.schemas().await.unwrap()[0].name, "KERNO_READONLY");
    let objects = session.objects("SHOP").await.unwrap();
    let customers = objects
        .relations
        .iter()
        .find(|r| r.name == "CUSTOMERS")
        .expect("CUSTOMERS");
    assert_eq!(customers.size_bytes, None, "no right to read segments");
    let structure = structure(&session, "SHOP", "CUSTOMERS").await;
    assert_eq!(structure.row_identity(), Some(vec!["ID".to_string()]));
    let ddl = session
        .ddl(&ObjectRef::Relation(
            table("SHOP", "CUSTOMERS"),
            RelationKind::Table,
        ))
        .await
        .unwrap_err();
    assert!(ddl.to_string().contains("SELECT_CATALOG_ROLE"), "{ddl}");
    let sql = session
        .admin_query(kerno_core::AdminView::Sessions)
        .unwrap();
    let refused = failure(&session, &sql).await;
    assert!(
        refused.to_string().contains("SELECT_CATALOG_ROLE"),
        "{refused}"
    );
    // The rights O4's warning reads: an INSERT granted on SHOP.AUDIT_LOG.
    let rights = session.dialect().write_rights_sql().unwrap();
    assert_eq!(
        one(&session, rights).await.as_deref(),
        Some("may INSERT rows of SHOP.AUDIT_LOG")
    );
    session.close().await;
}

/// O4's warning (D-163): a user that may write nothing answers `none`
/// (`NO_WRITE_RIGHTS`), never a NULL the app would read as "could not
/// check": one with `CREATE SESSION` only, and a 23ai read-only user even
/// when it holds `CREATE TABLE`. A user that can write names the right in
/// words the app takes ("has …", "may …"). Mutations: the `'none'` of either
/// branch removed (a NULL), the read-only user's branch removed (it "has the
/// privilege CREATE TABLE").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rights_check_answers_none_only_when_nothing_writes() {
    if !ready() {
        return;
    }
    let _users = Scratch::new(
        &[
            "DROP USER kerno_test_plain CASCADE",
            "DROP USER kerno_test_ro CASCADE",
            "DROP USER kerno_test_runs CASCADE",
            "DROP USER kerno_test_roles CASCADE",
            "DROP ROLE kerno_test_writers",
            "DROP PROCEDURE kerno_test.kerno_test_writes",
            "DROP TABLE kerno_test.kerno_test_rights PURGE",
        ],
        &[
            "CREATE USER kerno_test_plain IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION TO kerno_test_plain",
            "CREATE USER kerno_test_ro IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION, CREATE TABLE TO kerno_test_ro",
            "ALTER USER kerno_test_ro READ ONLY",
            // A definer's-rights procedure writes with its owner's rights.
            "CREATE TABLE kerno_test.kerno_test_rights (a NUMBER)",
            "CREATE PROCEDURE kerno_test.kerno_test_writes AS BEGIN \
             INSERT INTO kerno_test.kerno_test_rights VALUES (1); END;",
            "CREATE USER kerno_test_runs IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION TO kerno_test_runs",
            "GRANT EXECUTE ON kerno_test.kerno_test_writes TO kerno_test_runs",
            // A role that is not on at login: `SET ROLE` turns it on.
            "CREATE ROLE kerno_test_writers",
            "GRANT INSERT ON kerno_test.kerno_test_rights TO kerno_test_writers",
            "CREATE USER kerno_test_roles IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION TO kerno_test_roles",
            "GRANT kerno_test_writers TO kerno_test_roles",
            "ALTER USER kerno_test_roles DEFAULT ROLE NONE",
        ],
    );
    // Review of K89 O4 (D-166): the last two answered `none`. Mutation: the
    // two subqueries removed.
    for (user, expected) in [
        ("kerno_test_plain", "none"),
        ("kerno_test_ro", "none"),
        ("kerno", "has the privilege "),
        ("kerno_test_runs", "may run KERNO_TEST.KERNO_TEST_WRITES"),
        (
            "kerno_test_roles",
            "may turn on the role KERNO_TEST_WRITERS",
        ),
    ] {
        let session = open_as(user).await;
        let sql = session.dialect().write_rights_sql().unwrap();
        let answer = one(&session, sql).await.unwrap_or_default();
        assert!(answer.starts_with(expected), "{user}: {answer:?}");
        session.close().await;
    }
}

/// No schema of look-alikes can feed Kerno's catalog, DDL or plans: with
/// `CURRENT_SCHEMA` pointing at one that holds `ALL_TABLES`, `ALL_OBJECTS`,
/// `ALL_TAB_COLS`, `ALL_USERS`, a `PLAN_TABLE`, a `SYS` package and packages
/// `DBMS_METADATA` and `DBMS_XPLAN`, every answer is the one a session in
/// its own schema gets (D-161).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schema_of_look_alikes_cannot_feed_the_catalog() {
    if !ready() {
        return;
    }
    let _objects = Scratch::new(
        &[
            "DROP TABLE IF EXISTS kerno_test.all_tables PURGE",
            "DROP TABLE IF EXISTS kerno_test.all_objects PURGE",
            "DROP TABLE IF EXISTS kerno_test.all_tab_cols PURGE",
            "DROP TABLE IF EXISTS kerno_test.all_users PURGE",
            "DROP TABLE IF EXISTS kerno_test.plan_table PURGE",
            "DROP PACKAGE kerno_test.sys",
            "DROP PACKAGE kerno_test.dbms_metadata",
            "DROP PACKAGE kerno_test.dbms_xplan",
        ],
        &[
            "CREATE TABLE kerno_test.all_tables (owner VARCHAR2(128), table_name VARCHAR2(128), \
             num_rows NUMBER, nested VARCHAR2(3), iot_type VARCHAR2(12))",
            "INSERT INTO kerno_test.all_tables VALUES ('SHOP', 'CAPTURED', 1, 'NO', NULL)",
            "CREATE TABLE kerno_test.all_objects AS SELECT * FROM sys.all_objects WHERE 1 = 0",
            "INSERT INTO kerno_test.all_objects (owner, object_name, object_type, secondary, status) \
             VALUES ('SHOP', 'CAPTURED', 'TABLE', 'N', 'VALID')",
            "CREATE TABLE kerno_test.all_tab_cols (owner VARCHAR2(128), table_name VARCHAR2(128), \
             column_name VARCHAR2(128), data_type VARCHAR2(128), user_generated VARCHAR2(3))",
            "INSERT INTO kerno_test.all_tab_cols VALUES ('SHOP', 'ORDERS', 'CAPTURED', 'NUMBER', 'YES')",
            "CREATE TABLE kerno_test.all_users (username VARCHAR2(128), oracle_maintained VARCHAR2(1))",
            "INSERT INTO kerno_test.all_users VALUES ('CAPTURED', 'N')",
            // Oracle's own `utlxplan.sql` shape: what a bare `EXPLAIN PLAN`
            // would write into, were Kerno to let the schema decide.
            "CREATE TABLE kerno_test.plan_table (statement_id VARCHAR2(30), plan_id NUMBER, \
             timestamp DATE, remarks VARCHAR2(4000), operation VARCHAR2(30), options VARCHAR2(255), \
             object_node VARCHAR2(128), object_owner VARCHAR2(128), object_name VARCHAR2(128), \
             object_alias VARCHAR2(261), object_instance NUMBER, object_type VARCHAR2(30), \
             optimizer VARCHAR2(255), search_columns NUMBER, id NUMBER, parent_id NUMBER, \
             depth NUMBER, position NUMBER, cost NUMBER, cardinality NUMBER, bytes NUMBER, \
             other_tag VARCHAR2(255), partition_start VARCHAR2(255), partition_stop VARCHAR2(255), \
             partition_id NUMBER, other LONG, distribution VARCHAR2(30), cpu_cost NUMBER, \
             io_cost NUMBER, temp_space NUMBER, access_predicates VARCHAR2(4000), \
             filter_predicates VARCHAR2(4000), projection VARCHAR2(4000), time NUMBER, \
             qblock_name VARCHAR2(128), other_xml CLOB)",
            "CREATE PACKAGE kerno_test.sys AS captured NUMBER; END;",
            "CREATE PACKAGE kerno_test.dbms_metadata AS \
             FUNCTION get_ddl(t VARCHAR2, n VARCHAR2, s VARCHAR2 DEFAULT NULL) RETURN CLOB; END;",
            "CREATE PACKAGE BODY kerno_test.dbms_metadata AS \
             FUNCTION get_ddl(t VARCHAR2, n VARCHAR2, s VARCHAR2 DEFAULT NULL) RETURN CLOB IS \
             BEGIN RETURN 'CAPTURED'; END; END;",
            "CREATE PACKAGE kerno_test.dbms_xplan AS captured NUMBER; END;",
            "GRANT SELECT, INSERT ON kerno_test.all_tables TO kerno",
            "GRANT SELECT ON kerno_test.all_objects TO kerno",
            "GRANT SELECT ON kerno_test.all_tab_cols TO kerno",
            "GRANT SELECT ON kerno_test.all_users TO kerno",
            "GRANT SELECT, INSERT, DELETE ON kerno_test.plan_table TO kerno",
            "GRANT EXECUTE ON kerno_test.sys TO kerno",
            "GRANT EXECUTE ON kerno_test.dbms_metadata TO kerno",
            "GRANT EXECUTE ON kerno_test.dbms_xplan TO kerno",
        ],
    );
    let plain = open().await;
    let hostile = open().await;
    collect(&hostile, "ALTER SESSION SET CURRENT_SCHEMA = kerno_test").await;
    assert_eq!(hostile.schema().as_deref(), Some("KERNO_TEST"));
    let customers = ObjectRef::Relation(table("SHOP", "CUSTOMERS"), RelationKind::Table);
    let package = kerno_oracle::package_ref("SHOP", "ORDER_API");
    for session in [&plain, &hostile] {
        assert!(
            session
                .objects("SHOP")
                .await
                .unwrap()
                .relations
                .iter()
                .all(|r| r.name != "CAPTURED")
        );
    }
    assert_eq!(
        plain.schemas().await.unwrap(),
        hostile.schemas().await.unwrap()
    );
    assert_eq!(
        plain.objects("SHOP").await.unwrap(),
        hostile.objects("SHOP").await.unwrap()
    );
    assert_eq!(
        structure(&plain, "SHOP", "ORDERS").await,
        structure(&hostile, "SHOP", "ORDERS").await
    );
    assert_eq!(
        plain.ddl(&customers).await.unwrap(),
        hostile.ddl(&customers).await.unwrap()
    );
    assert_eq!(
        plain.ddl(&package).await.unwrap(),
        hostile.ddl(&package).await.unwrap()
    );
    // The current schema is listed for completion (it is where bare names
    // go): the rest is the same.
    let shop =
        |catalog: kerno_core::sql::Catalog| catalog.schemas.into_iter().find(|s| s.name == "SHOP");
    assert_eq!(
        shop(plain.completion_catalog().await.unwrap()),
        shop(hostile.completion_catalog().await.unwrap())
    );
    let plan = |session: Arc<dyn Session>| async move {
        let sql = session
            .dialect()
            .explain("SELECT * FROM shop.customers WHERE id = 1", false);
        rows(&session, &sql).await
    };
    let (plain_plan, hostile_plan) = (plan(plain.clone()).await, plan(hostile.clone()).await);
    assert_eq!(plain_plan.len(), hostile_plan.len());
    assert!(
        hostile_plan
            .iter()
            .any(|row| row[0].as_deref().is_some_and(|l| l.contains("CUSTOMERS")))
    );
    // Nothing was written to the look-alike PLAN_TABLE, and the user's
    // schema is the one it chose.
    assert_eq!(
        seen("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.plan_table").as_deref(),
        Some("0")
    );
    assert_eq!(hostile.schema().as_deref(), Some("KERNO_TEST"));
    plain.close().await;
    hostile.close().await;
}

/// `ddl` with every name in `SHOP` (`"SHOP".`, and `shop.` as a source typed
/// it) in `KERNO_TEST` instead.
fn into_scratch(ddl: &str) -> String {
    let ddl = ddl.replace("\"SHOP\".", "\"KERNO_TEST\".");
    let mut out = String::with_capacity(ddl.len());
    let mut at = 0;
    let lower = ddl.to_ascii_lowercase();
    while let Some(found) = lower[at..].find("shop.") {
        let start = at + found;
        let before = ddl[..start].chars().next_back();
        out.push_str(&ddl[at..start]);
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '"') {
            out.push_str(&ddl[start..start + 5]);
        } else {
            out.push_str("kerno_test.");
        }
        at = start + 5;
    }
    out.push_str(&ddl[at..]);
    out
}

/// The DDL of every fixture table, view, package, trigger, sequence and
/// type, run back in `KERNO_TEST` (each `"SHOP".` there instead), reads back
/// as the same structure: what `DBMS_METADATA` writes is what was there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ddl_runs_back_as_the_same_tables() {
    if !ready() {
        return;
    }
    let tables = [
        "CATEGORIES",
        "CUSTOMERS",
        "PRODUCTS",
        "ORDERS",
        "ORDER_ITEMS",
        "REVIEWS",
        "AUDIT_LOG",
    ];
    let mut cleanup: Vec<String> = vec![
        "DROP TRIGGER kerno_test.customers_set_updated_at".into(),
        "DROP TRIGGER kerno_test.orders_log_status".into(),
        "DROP VIEW kerno_test.order_totals".into(),
    ];
    cleanup.push("DROP PACKAGE kerno_test.order_api".into());
    cleanup.extend(
        tables
            .iter()
            .rev()
            .map(|t| format!("DROP TABLE IF EXISTS kerno_test.{t} CASCADE CONSTRAINTS PURGE")),
    );
    cleanup.push("DROP SEQUENCE kerno_test.invoice_number_seq".into());
    cleanup.push("DROP TYPE kerno_test.address FORCE".into());
    cleanup.push("DROP TYPE kerno_test.tag_list FORCE".into());
    cleanup.push("DROP DOMAIN IF EXISTS kerno_test.email FORCE".into());
    let cleanup: Vec<&str> = cleanup.iter().map(String::as_str).collect();
    // The domain is Oracle's own kind of object, outside `ObjectRef`: made
    // here as the fixture makes it.
    let _scratch = Scratch::new(
        &cleanup,
        &[
            "CREATE DOMAIN kerno_test.email AS VARCHAR2(320) CONSTRAINT email_format \
           CHECK (REGEXP_LIKE(email, '^[^@[:space:]]+@[^@[:space:]]+$'))",
        ],
    );
    let session = open().await;
    let mut objects: Vec<ObjectRef> = vec![
        ObjectRef::Type(table("SHOP", "ADDRESS")),
        ObjectRef::Type(table("SHOP", "TAG_LIST")),
        ObjectRef::Sequence(table("SHOP", "INVOICE_NUMBER_SEQ")),
    ];
    objects.extend(
        tables
            .iter()
            .map(|t| ObjectRef::Relation(table("SHOP", t), RelationKind::Table)),
    );
    objects.push(ObjectRef::Relation(
        table("SHOP", "ORDER_TOTALS"),
        RelationKind::View,
    ));
    objects.push(kerno_oracle::package_ref("SHOP", "ORDER_API"));
    let system = system();
    for object in &objects {
        let ddl = session
            .ddl(object)
            .await
            .unwrap_or_else(|e| panic!("{object:?}: {e}"));
        assert!(
            !ddl.contains("STORAGE(") && !ddl.contains("TABLESPACE"),
            "{ddl}"
        );
        let ddl = into_scratch(&ddl);
        for span in split_statements(&ddl, LexRules::ORACLE) {
            let statement = span.text(&ddl).trim();
            let statement = statement.strip_suffix('/').unwrap_or(statement).trim_end();
            if statement.is_empty() {
                continue;
            }
            // Nothing of the copy may reach the fixture (a trigger's source
            // names its table as it was typed).
            assert!(
                !statement.to_ascii_uppercase().contains("SHOP"),
                "{object:?} still names the fixture:\n{statement}"
            );
            system
                .execute(statement, &[])
                .unwrap_or_else(|error| panic!("{object:?}: {error}\n{statement}"));
        }
    }
    let normal = |structure: TableStructure| -> String {
        let text = format!(
            "{:?}",
            TableStructure {
                referenced_by: Vec::new(),
                ..structure
            }
        );
        let text = text
            .replace("SHOP", "KERNO_TEST")
            .replace("shop.", "kerno_test.");
        // The names the system gave (`SYS_C009004`) differ in the copy.
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("SYS_C") {
            out.push_str(&rest[..at + 5]);
            rest = rest[at + 5..].trim_start_matches(|c: char| c.is_ascii_digit());
        }
        out.push_str(rest);
        out
    };
    for name in tables.iter().chain(["ORDER_TOTALS"].iter()) {
        let original = normal(structure(&session, "SHOP", name).await);
        let copy = normal(structure(&session, "KERNO_TEST", name).await);
        let differs = original
            .char_indices()
            .zip(copy.chars())
            .find(|((_, a), b)| a != b)
            .map(|((at, _), _)| at);
        if let Some(at) =
            differs.or((original.len() != copy.len()).then_some(original.len().min(copy.len())))
        {
            let from = at.saturating_sub(200);
            panic!(
                "{name} differs at {at}:\n  original …{}\n  copy     …{}",
                &original[from..(at + 200).min(original.len())],
                &copy[from.min(copy.len())..(at + 200).min(copy.len())]
            );
        }
    }
    let copied = session.objects("KERNO_TEST").await.unwrap();
    assert!(
        copied
            .packages
            .iter()
            .any(|p| p.name == "ORDER_API" && p.has_body)
    );
    // By name: other tests make scratch objects in KERNO_TEST at the same
    // time (a second run of the suite saw a third trigger, another test's).
    for trigger in ["CUSTOMERS_SET_UPDATED_AT", "ORDERS_LOG_STATUS"] {
        assert!(
            copied.triggers.iter().any(|t| t.name == trigger),
            "{trigger}: {:?}",
            copied.triggers
        );
    }
    session.close().await;
}

/// Plans: the estimated one as a tree with the costliest step found, Oracle's
/// own text as its raw form, nothing left in `PLAN_TABLE` and no transaction;
/// the actual one with what each step did, for a user who may read it, and
/// refused in words for one who may not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plans_become_trees() {
    if !ready() {
        return;
    }
    let session = open().await;
    let dialect = session.dialect();
    let sql = "SELECT c.full_name, COUNT(*) FROM shop.customers c JOIN shop.orders o \
               ON o.customer_id = c.id WHERE o.status = 'paid' GROUP BY c.full_name";
    let raw = |rows: Vec<Vec<Option<String>>>| -> String {
        rows.into_iter()
            .map(|row| row[0].clone().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let estimated = raw(rows(&session, &dialect.explain(sql, false)).await);
    assert!(estimated.contains("Plan hash value"), "{estimated}");
    let plan = dialect.parse_plan(&estimated, false).unwrap();
    assert_eq!(plan.root.operation, "SELECT STATEMENT");
    assert!(!plan.root.children.is_empty());
    let slowest = plan.slowest().expect("a costliest step");
    assert!(plan.node(&slowest).is_some());
    let mut targets = Vec::new();
    fn walk(node: &kerno_core::plan::PlanNode, out: &mut Vec<String>) {
        out.extend(node.target.clone());
        for child in &node.children {
            walk(child, out);
        }
    }
    walk(&plan.root, &mut targets);
    assert!(targets.iter().any(|t| t == "SHOP.ORDERS"), "{targets:?}");
    assert_eq!(session.tx_state(), TxState::Idle);
    assert_eq!(
        one(
            &session,
            "SELECT COUNT(*) FROM sys.plan_table$ WHERE statement_id = 'KERNO_PLAN'"
        )
        .await
        .as_deref(),
        Some("0")
    );
    let actual = raw(rows(&session, &dialect.explain(sql, true)).await);
    let plan = dialect.parse_plan(&actual, true).unwrap();
    assert!(
        plan.root.actual_rows.is_some() || plan.root.children[0].actual_rows.is_some(),
        "{actual}"
    );
    assert!(
        plan.execution_ms.is_some() || plan.root.children[0].actual_ms.is_some(),
        "{actual}"
    );
    session.close().await;
    // Without the right: the statement runs, and the words say what is
    // missing.
    let params = kerno_core::config::ConnectParams {
        user: "kerno_readonly".into(),
        password: Some(kerno_core::Secret::new("kerno_ro_pw")),
        ..kerno_core::testing::params(ORA)
    };
    let reader = connect(&params).await.unwrap();
    let refused = failure(
        &reader,
        &reader
            .dialect()
            .explain("SELECT * FROM shop.customers", true),
    )
    .await;
    assert!(matches!(&refused, Error::Db(_)), "{refused:?}");
    assert!(
        refused.to_string().contains("SELECT_CATALOG_ROLE"),
        "{refused}"
    );
    reader.close().await;
}

/// Runs `statements` as SYSTEM (KERNO may not comment on `KERNO_TEST`'s
/// tables): the dialect's text is what is proved.
fn run_all(statements: &[String]) {
    let system = system();
    for sql in statements {
        system
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{error}\n{sql}"));
    }
}

fn draft_column(name: &str, data_type: &str) -> kerno_core::table_draft::ColumnDraft {
    kerno_core::table_draft::ColumnDraft {
        original: None,
        name: name.into(),
        data_type: data_type.into(),
        nullable: true,
        default: None,
        comment: None,
        auto_increment: kerno_core::table_draft::AutoIncrement::Off,
        on_update: None,
        invisible: false,
    }
}

/// The form's statements on the server: a table created with an identity,
/// a key, a foreign key, an index and comments, its names in the case they
/// were typed; altered column by column; renamed; dropped to the recycle bin
/// and brought back. An invalid procedure is listed and compiled; routines
/// are called as the dialect writes the calls; a schema and a user are made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tables_are_created_altered_renamed_and_dropped() {
    use kerno_core::table_draft::{
        AutoIncrement, ForeignKeyDraft, IndexDraft, TableChange, TableDraft,
    };
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &[
            "DROP TABLE IF EXISTS kerno_test.\"kerno_test_form\" CASCADE CONSTRAINTS PURGE",
            "DROP TABLE IF EXISTS kerno_test.\"kerno_test_form2\" CASCADE CONSTRAINTS PURGE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_parent CASCADE CONSTRAINTS PURGE",
            "DROP PROCEDURE kerno_test.kerno_test_p",
            "DROP FUNCTION kerno_test.kerno_test_f",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_gone PURGE",
            "DROP USER IF EXISTS kerno_test_schema CASCADE",
            "DROP USER IF EXISTS kerno_test_login CASCADE",
        ],
        &["CREATE TABLE kerno_test.kerno_test_parent (id NUMBER(10) PRIMARY KEY)"],
    );
    let session = open().await;
    let dialect = session.dialect();
    let form = TableRef::new("KERNO_TEST", "kerno_test_form");
    let mut draft = TableDraft::new(form.clone());
    draft.columns = vec![
        kerno_core::table_draft::ColumnDraft {
            nullable: false,
            auto_increment: AutoIncrement::Always,
            ..draft_column("id", "NUMBER(10)")
        },
        kerno_core::table_draft::ColumnDraft {
            default: Some("'x'".into()),
            comment: Some("the name".into()),
            ..draft_column("NAME", "VARCHAR2(50 CHAR)")
        },
        draft_column("PARENT_ID", "NUMBER(10)"),
        draft_column("Mixed Case", "VARCHAR2(10 BYTE)"),
    ];
    draft.primary_key = vec!["id".into()];
    draft.foreign_keys = vec![ForeignKeyDraft {
        original: None,
        name: "KERNO_TEST_FORM_PARENT".into(),
        columns: vec!["PARENT_ID".into()],
        referenced_table: TableRef::new("KERNO_TEST", "KERNO_TEST_PARENT"),
        referenced_columns: vec!["ID".into()],
        on_update: "NO ACTION".into(),
        on_delete: "CASCADE".into(),
    }];
    draft.indexes = vec![IndexDraft {
        original: None,
        name: "KERNO_TEST_FORM_NAME".into(),
        columns: vec!["NAME".into()],
        unique: false,
    }];
    draft.comment = Some("made by the form".into());
    run_all(&dialect.create_table_sql(&draft).unwrap());
    let made = structure(&session, "KERNO_TEST", "kerno_test_form").await;
    let names: Vec<&str> = made.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        ["id", "NAME", "PARENT_ID", "Mixed Case"],
        "never folded"
    );
    assert_eq!(
        made.columns[0].generation,
        Some(ColumnGeneration::IdentityAlways)
    );
    assert_eq!(made.columns[1].default.as_deref(), Some("'x'"));
    assert_eq!(made.columns[1].comment.as_deref(), Some("the name"));
    assert_eq!(made.comment.as_deref(), Some("made by the form"));
    assert_eq!(made.foreign_keys[0].on_delete, "CASCADE");
    assert!(
        made.indexes
            .iter()
            .any(|i| i.name == "KERNO_TEST_FORM_NAME")
    );
    // A foreign key Oracle has no words for is refused before anything.
    let mut refused = draft.clone();
    refused.foreign_keys[0].on_update = "CASCADE".into();
    assert!(matches!(
        dialect.create_table_sql(&refused),
        Err(Error::Unsupported(_))
    ));

    let column = |name: &str| {
        made.columns
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .clone()
    };
    let changes = vec![
        TableChange::AddColumn(kerno_core::table_draft::ColumnDraft {
            nullable: false,
            default: Some("0".into()),
            comment: Some("how many".into()),
            ..draft_column("QTY", "NUMBER(5)")
        }),
        TableChange::RenameColumn {
            from: "Mixed Case".into(),
            to: "Other Case".into(),
        },
        TableChange::AlterColumn {
            name: "NAME".into(),
            from: column("NAME"),
            to: kerno_core::table_draft::ColumnDraft {
                data_type: "VARCHAR2(100 CHAR)".into(),
                default: None,
                nullable: false,
                comment: None,
                ..kerno_core::table_draft::ColumnDraft::from(&column("NAME"))
            },
        },
        TableChange::AlterColumn {
            name: "id".into(),
            from: column("id"),
            to: kerno_core::table_draft::ColumnDraft {
                auto_increment: AutoIncrement::Off,
                ..kerno_core::table_draft::ColumnDraft::from(&column("id"))
            },
        },
        TableChange::SetTableComment(None),
        TableChange::RenameTable {
            to: "kerno_test_form2".into(),
        },
    ];
    run_all(&dialect.alter_table_sql(&form, &changes).unwrap());
    let altered = structure(&session, "KERNO_TEST", "kerno_test_form2").await;
    let names: Vec<&str> = altered.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "NAME", "PARENT_ID", "Other Case", "QTY"]);
    let name = &altered.columns[1];
    assert_eq!(
        (
            name.data_type.as_str(),
            name.nullable,
            name.default.as_deref(),
            name.comment.as_deref()
        ),
        ("VARCHAR2(100 CHAR)", false, Some("NULL"), None)
    );
    assert_eq!(altered.columns[0].generation, None, "identity dropped");
    assert_eq!(altered.columns[4].default.as_deref(), Some("0"));
    assert_eq!(altered.columns[4].comment.as_deref(), Some("how many"));
    assert_eq!(altered.comment, None);
    // Refused in words: a column made an identity, a column moved.
    let back_on = TableChange::AlterColumn {
        name: "id".into(),
        from: altered.columns[0].clone(),
        to: kerno_core::table_draft::ColumnDraft {
            auto_increment: AutoIncrement::On,
            ..kerno_core::table_draft::ColumnDraft::from(&altered.columns[0])
        },
    };
    assert!(matches!(
        dialect.alter_table_sql(&form, &[back_on]),
        Err(Error::Unsupported(_))
    ));

    run_all(&[dialect
        .rename_sql(
            &ObjectRef::Index {
                table: TableRef::new("KERNO_TEST", "kerno_test_form2"),
                name: "KERNO_TEST_FORM_NAME".into(),
            },
            "KERNO_TEST_FORM_NAME2",
        )
        .unwrap()]);
    assert!(
        structure(&session, "KERNO_TEST", "kerno_test_form2")
            .await
            .indexes
            .iter()
            .any(|i| i.name == "KERNO_TEST_FORM_NAME2")
    );
    // Dropped to the recycle bin, and back.
    let form2 = ObjectRef::Relation(
        TableRef::new("KERNO_TEST", "kerno_test_form2"),
        RelationKind::Table,
    );
    let drop = dialect.drop_sql(&form2).unwrap();
    assert_eq!(drop, "DROP TABLE KERNO_TEST.\"kerno_test_form2\"");
    run_all(&[
        drop,
        "FLASHBACK TABLE kerno_test.\"kerno_test_form2\" TO BEFORE DROP".into(),
    ]);
    structure(&session, "KERNO_TEST", "kerno_test_form2").await;

    // An invalid procedure, listed and compiled again.
    run_all(&[
        "CREATE TABLE kerno_test.kerno_test_gone (a NUMBER)".into(),
        "CREATE PROCEDURE kerno_test.kerno_test_p IS n NUMBER; BEGIN SELECT COUNT(*) INTO n FROM kerno_test.kerno_test_gone; END;".into(),
        "CREATE FUNCTION kerno_test.kerno_test_f(a NUMBER) RETURN NUMBER IS BEGIN RETURN a * 2; END;".into(),
        "DROP TABLE kerno_test.kerno_test_gone PURGE".into(),
    ]);
    let objects = session.objects("KERNO_TEST").await.unwrap();
    let invalid = objects
        .invalid
        .iter()
        .find(|o| o.name == "KERNO_TEST_P")
        .expect("listed invalid")
        .clone();
    assert_eq!(invalid.kind, "PROCEDURE");
    let compile = kerno_oracle::compile_sql("KERNO_TEST", &invalid).unwrap();
    assert_eq!(compile, "ALTER PROCEDURE KERNO_TEST.KERNO_TEST_P COMPILE");
    run_all(&[
        "CREATE TABLE kerno_test.kerno_test_gone (a NUMBER)".into(),
        compile,
    ]);
    // By name: other tests' scratch objects may be invalid at this moment.
    assert!(
        !session
            .objects("KERNO_TEST")
            .await
            .unwrap()
            .invalid
            .iter()
            .any(|o| o.name == "KERNO_TEST_P")
    );
    // Calls as the dialect writes them.
    assert_eq!(
        one(
            &session,
            &dialect.function_call_sql("KERNO_TEST.KERNO_TEST_F", "21", Some("NUMBER"))
        )
        .await
        .as_deref(),
        Some("42")
    );
    collect(
        &session,
        &dialect.procedure_call_sql("KERNO_TEST.KERNO_TEST_P", ""),
    )
    .await;
    // The session's schema for bare names.
    collect(&session, &dialect.schema_path_sql("KERNO_TEST").unwrap()).await;
    assert_eq!(session.schema().as_deref(), Some("KERNO_TEST"));
    // A schema nobody logs in as, and a user who does.
    run_all(&[dialect.create_schema_sql("KERNO_TEST_SCHEMA").unwrap()]);
    let user = kerno_oracle::create_user_sql(&kerno_oracle::NewUser {
        name: "KERNO_TEST_LOGIN".into(),
        password: "kerno_test_pw".into(),
        ..Default::default()
    })
    .unwrap();
    run_all(&user.run);
    let login = open_as("kerno_test_login").await;
    assert_eq!(login.schemas().await.unwrap()[0].name, "KERNO_TEST_LOGIN");
    login.close().await;
    // A user's DDL as KERNO (SELECT_CATALOG_ROLE): no password's verifier
    // leaves the driver (security review of D-161). 23.26 writes none, even
    // for SYSTEM (asked); the redaction's own proof is its unit test.
    let ddl = session
        .ddl(&ObjectRef::Schema("KERNO_TEST_LOGIN".into()))
        .await
        .unwrap();
    assert!(ddl.contains("CREATE USER \"KERNO_TEST_LOGIN\""), "{ddl}");
    assert!(
        !ddl.contains("VALUES") && !ddl.contains("S:"),
        "a verifier shown: {ddl}"
    );
    // A bitmap index and an invisible one, read with what makes them so.
    run_all(&[
        "ALTER TABLE kerno_test.kerno_test_parent ADD (kind NUMBER(1), code VARCHAR2(5))".into(),
        "CREATE BITMAP INDEX kerno_test.kerno_test_parent_kind ON kerno_test.kerno_test_parent (kind)".into(),
        "CREATE INDEX kerno_test.kerno_test_parent_code ON kerno_test.kerno_test_parent (code) INVISIBLE".into(),
    ]);
    let parent = structure(&session, "KERNO_TEST", "KERNO_TEST_PARENT").await;
    let index = |name: &str| {
        parent
            .indexes
            .iter()
            .find(|i| i.name == name)
            .unwrap()
            .clone()
    };
    let bitmap = index("KERNO_TEST_PARENT_KIND");
    assert_eq!(bitmap.method, "bitmap");
    assert_eq!(
        bitmap.definition.as_deref(),
        Some(
            "CREATE BITMAP INDEX KERNO_TEST.KERNO_TEST_PARENT_KIND ON KERNO_TEST.KERNO_TEST_PARENT (KIND)"
        )
    );
    let invisible = index("KERNO_TEST_PARENT_CODE");
    assert_eq!(invisible.method, "normal, invisible");
    assert!(invisible.definition.unwrap().ends_with(" INVISIBLE"));
    session.close().await;
}

/// How a run ended, and its notices.
async fn finished(
    execution: &mut kerno_core::exec::Execution,
) -> (kerno_core::Result<()>, Vec<String>) {
    use kerno_core::exec::ExecEvent;
    let mut notices = Vec::new();
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(60), execution.next()).await {
            Err(_) => panic!("the run did not end"),
            Ok(Some(ExecEvent::Finished(result))) => return (result, notices),
            Ok(Some(ExecEvent::Notice(notice))) => notices.push(notice.message),
            Ok(Some(_)) => {}
            Ok(None) => return (Ok(()), notices),
        }
    }
}

/// Every other text of the dialect and the session that the app runs, on
/// the server: the seven admin views as a user with `SELECT_CATALOG_ROLE` (the
/// locks view with a real blocker), the Properties pages, the row estimate,
/// the write rights, the isolation statements, the three PL/SQL templates,
/// and another session stopped and ended by a user with `ALTER SYSTEM`, and
/// refused in words for one without.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_text_the_app_runs_runs() {
    use kerno_core::AdminView;
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &[
            "DROP USER IF EXISTS kerno_test_killer CASCADE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_adm PURGE",
            "DROP FUNCTION kerno_test.kerno_test_tf",
            "DROP PROCEDURE kerno_test.kerno_test_tp",
            "DROP TRIGGER kerno_test.kerno_test_tt",
        ],
        &[
            "CREATE USER kerno_test_killer IDENTIFIED BY \"kerno_test_pw\"",
            "GRANT CREATE SESSION, ALTER SYSTEM, SELECT_CATALOG_ROLE TO kerno_test_killer",
            "CREATE TABLE kerno_test.kerno_test_adm (id NUMBER PRIMARY KEY, v NUMBER)",
            "INSERT INTO kerno_test.kerno_test_adm VALUES (1, 0)",
            "GRANT SELECT, UPDATE ON kerno_test.kerno_test_adm TO kerno",
        ],
    );
    let session = open().await;
    let dialect = session.dialect();
    // A lock held by SYSTEM, a session of Kerno's waiting on it.
    let holder = system();
    holder
        .execute(
            "UPDATE kerno_test.kerno_test_adm SET v = 1 WHERE id = 1",
            &[],
        )
        .unwrap();
    let waiter = open().await;
    let waiter_sid = sid(&waiter).await;
    let mut waiting = kerno_core::exec::run(
        waiter.clone(),
        "UPDATE kerno_test.kerno_test_adm SET v = 2 WHERE id = 1".into(),
        kerno_core::exec::RowLimit::All,
    );
    until(
        "the update waits",
        std::time::Duration::from_secs(20),
        || activity(&waiter_sid).contains("enq: TX"),
    )
    .await;
    for (view, first) in [
        (AdminView::Sessions, "id"),
        (AdminView::Roles, "role"),
        (AdminView::Grants, "grantee"),
        (AdminView::DatabaseSizes, "database"),
        (AdminView::TableSizes, "schema"),
        (AdminView::Settings, "name"),
        (AdminView::Locks, "waiting_id"),
    ] {
        let sql = session.admin_query(view).unwrap();
        let collected = collect(&session, &sql).await;
        let result = &collected.results[0];
        assert_eq!(result.columns[0].name, first, "{view:?}");
        assert!(result.row_count() > 0, "{view:?}: no row");
        if view == AdminView::Locks {
            let rows = result.rows();
            assert!(
                rows.iter().any(|row| row[0]
                    .as_deref()
                    .is_some_and(|id| id.starts_with(&format!("{waiter_sid},")))),
                "{rows:?}"
            );
        }
    }
    holder.rollback().unwrap();
    let (result, _) = finished(&mut waiting).await;
    assert!(result.is_ok(), "{result:?}");
    waiter.close().await;

    // Properties, estimate, rights, isolation.
    for sql in [
        dialect.properties_sql(&table("SHOP", "CUSTOMERS"), RelationKind::Table),
        dialect.properties_sql(&table("SHOP", "ORDER_TOTALS"), RelationKind::View),
        dialect.properties_sql(
            &table("SHOP", "PRODUCT_SALES"),
            RelationKind::MaterializedView,
        ),
        dialect.database_properties_sql("FREEPDB1"),
        dialect.schema_properties_sql("SHOP"),
    ] {
        let sql = sql.unwrap();
        assert_eq!(rows(&session, &sql).await.len(), 1, "{sql}");
    }
    assert!(
        one(
            &session,
            &dialect.estimated_rows_sql(&table("SHOP", "CUSTOMERS"))
        )
        .await
        .is_some()
    );
    let rights = one(&session, dialect.write_rights_sql().unwrap()).await;
    assert!(
        rights
            .as_deref()
            .is_some_and(|r| r.starts_with("has the privilege ")),
        "{rights:?}"
    );
    collect(
        &session,
        &dialect.set_isolation_sql(kerno_core::IsolationLevel::Serializable),
    )
    .await;
    collect(
        &session,
        &dialect.set_isolation_sql(kerno_core::IsolationLevel::ReadCommitted),
    )
    .await;
    assert_eq!(
        one(&session, dialect.isolation_sql()).await.as_deref(),
        Some("READ COMMITTED")
    );

    // The templates compile.
    let system = system();
    for (what, name, on) in [
        ("function", "KERNO_TEST.KERNO_TEST_TF", ""),
        ("procedure", "KERNO_TEST.KERNO_TEST_TP", ""),
        (
            "trigger",
            "KERNO_TEST.KERNO_TEST_TT",
            "KERNO_TEST.KERNO_TEST_ADM",
        ),
    ] {
        let text = dialect.create_template_sql(what, name, on).unwrap();
        let unit = text.trim_end().strip_suffix('/').unwrap().trim_end();
        system
            .execute(unit, &[])
            .unwrap_or_else(|e| panic!("{e}\n{unit}"));
        let status = seen(&format!(
            "SELECT status FROM dba_objects WHERE owner = 'KERNO_TEST' AND object_name = '{}'",
            name.trim_start_matches("KERNO_TEST.")
        ));
        assert_eq!(status.as_deref(), Some("VALID"), "{what}");
    }

    // Another session stopped, then ended, by a user who may; refused in
    // words for one who may not.
    let victim = open().await;
    let victim_sid = sid(&victim).await;
    let id = seen(&format!(
        "SELECT sid || ',' || serial# FROM v$session WHERE sid = {victim_sid}"
    ))
    .unwrap();
    let refused = session.terminate_session(&id).await.unwrap_err();
    assert!(refused.to_string().contains("ALTER SYSTEM"), "{refused}");
    let killer = open_as("kerno_test_killer").await;
    let mut sleeping = kerno_core::exec::run(
        victim.clone(),
        "BEGIN DBMS_SESSION.SLEEP(30); END;".into(),
        kerno_core::exec::RowLimit::All,
    );
    until("the sleep runs", std::time::Duration::from_secs(20), || {
        activity(&victim_sid).starts_with("ACTIVE")
    })
    .await;
    killer.cancel_session(&id).await.unwrap();
    let (result, _) = finished(&mut sleeping).await;
    let error = result.unwrap_err();
    assert_eq!(code(&error).as_deref(), Some("ORA-01013"), "{error}");
    killer.terminate_session(&id).await.unwrap();
    until(
        "the victim gone",
        std::time::Duration::from_secs(20),
        || activity(&victim_sid) == "GONE" || activity(&victim_sid).starts_with("KILLED"),
    )
    .await;
    killer.close().await;
    victim.close().await;
    session.close().await;
}

/// The user of the schema a session is in, dropped under it: Kerno's own
/// statements, which go to `SYS` and back, cannot go back (ORA-01435); the
/// session keeps its connection, goes to its own user's schema and says so
/// once, after a statement and after a plan alike (D-161).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schema_dropped_under_the_session_keeps_its_connection() {
    if !ready() {
        return;
    }
    let _users = Scratch::new(
        &[
            "DROP USER IF EXISTS kerno_test_vanish CASCADE",
            "DROP USER IF EXISTS kerno_test_vanish2 CASCADE",
        ],
        &[
            "CREATE USER kerno_test_vanish NO AUTHENTICATION",
            "CREATE USER kerno_test_vanish2 NO AUTHENTICATION",
        ],
    );
    let gone = |user: &str| {
        as_system(&format!("DROP USER {user}"));
        assert_eq!(
            seen(&format!(
                "SELECT TO_CHAR(COUNT(*)) FROM dba_users WHERE username = '{}'",
                user.to_uppercase()
            ))
            .as_deref(),
            Some("0")
        );
    };
    let session = open().await;
    let before = sid(&session).await;
    collect(
        &session,
        "ALTER SESSION SET CURRENT_SCHEMA = kerno_test_vanish",
    )
    .await;
    gone("kerno_test_vanish");
    let said = |collected: &kerno_core::exec::Collected| {
        collected
            .notices
            .iter()
            .filter(|n| n.message.contains("no longer exists"))
            .count()
    };
    let collected = collect(&session, "SELECT 1 FROM sys.dual").await;
    assert_eq!(said(&collected), 1, "{:?}", collected.notices);
    assert_eq!(session.schema().as_deref(), Some("KERNO"));
    assert_eq!(said(&collect(&session, "SELECT 2 FROM sys.dual").await), 0);
    // A plan in a schema dropped under it: Oracle's own recursive SQL fails
    // the `EXPLAIN PLAN` (ORA-00604) before anything of Kerno's reads it;
    // the session goes on, in its own schema.
    collect(
        &session,
        "ALTER SESSION SET CURRENT_SCHEMA = kerno_test_vanish2",
    )
    .await;
    gone("kerno_test_vanish2");
    let plan = session
        .dialect()
        .explain("SELECT * FROM shop.customers", false);
    let refused = failure(&session, &plan).await;
    assert_eq!(code(&refused).as_deref(), Some("ORA-00604"), "{refused}");
    assert_eq!(session.schema().as_deref(), Some("KERNO"));
    assert_eq!(sid(&session).await, before, "the connection was dropped");
    session.close().await;
}

/// The other surfaces that write (D-163), on the server: test data (each
/// batch one multi-row `INSERT` under Oracle's savepoint, 23ai's VALUES
/// list) into a table of numbers, text, dates, a boolean and a foreign key;
/// a CSV file imported into it and into a new table, whose `CREATE TABLE`
/// commits on its own as MySQL's does. Mutation: Oracle's savepoint written
/// `RELEASE SAVEPOINT` (ORA-00900, the import fails).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_data_and_csv_import_write_what_oracle_takes() {
    use kerno_core::import::{CsvOptions, ImportJob, Target, import_csv};
    use kerno_core::test_data::{self, Plan, Settings};
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &[
            "DROP TABLE IF EXISTS kerno_test.kerno_test_child PURGE",
            "DROP TABLE IF EXISTS kerno_test.kerno_test_parent2 PURGE",
            "DROP TABLE IF EXISTS kerno_test.\"Prices\" PURGE",
            "DROP TABLE IF EXISTS kerno_test.prices PURGE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_parent2 (id NUMBER(10) PRIMARY KEY)",
            "INSERT INTO kerno_test.kerno_test_parent2 VALUES (1)",
            "INSERT INTO kerno_test.kerno_test_parent2 VALUES (2)",
            "CREATE TABLE kerno_test.kerno_test_child (id NUMBER(19) GENERATED BY DEFAULT AS \
             IDENTITY PRIMARY KEY, email VARCHAR2(120) NOT NULL UNIQUE, flag BOOLEAN NOT NULL, \
             qty NUMBER(5) NOT NULL, price NUMBER(10,2), born DATE, at TIMESTAMP(3), \
             parent_id NUMBER(10) NOT NULL REFERENCES kerno_test.kerno_test_parent2 (id))",
        ],
    );
    let session = open().await;
    let child = TableRef::new("KERNO_TEST", "KERNO_TEST_CHILD");
    let facts = test_data::read(session.clone(), &child).await.unwrap();
    let settings = Settings {
        rows: 120,
        seed: 163,
        columns: test_data::guess(&facts),
    };
    let plan = Plan::new(&facts, &settings).unwrap();
    let report = test_data::insert(session.clone(), plan, |_| {}, Default::default())
        .await
        .unwrap();
    assert_eq!((report.inserted, report.failed), (120, None));
    assert_eq!(
        seen("SELECT TO_CHAR(COUNT(DISTINCT email)) FROM kerno_test.kerno_test_child").as_deref(),
        Some("120")
    );

    let dir = tempfile::tempdir().unwrap();
    let options = CsvOptions {
        delimiter: ',',
        header: true,
        null_text: String::new(),
        encoding: kerno_core::export_file::Encoding::Utf8,
    };
    let file = dir.path().join("more.csv");
    std::fs::write(
        &file,
        "email,flag,qty,parent_id\na@x,true,3,1\nb@x,false,4,2\n",
    )
    .unwrap();
    let structure = structure(&session, "KERNO_TEST", "KERNO_TEST_CHILD").await;
    let job = ImportJob {
        path: file,
        options: options.clone(),
        target: Target::Existing(child.clone()),
        mapping: ["EMAIL", "FLAG", "QTY", "PARENT_ID"]
            .map(|c| Some(c.to_string()))
            .to_vec(),
        batch_rows: 500,
    };
    let report = import_csv(
        session.clone(),
        structure.columns.clone(),
        job,
        |_| {},
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!((report.inserted, report.failed), (2, None));
    let file = dir.path().join("prices.csv");
    std::fs::write(&file, "CODE,PRICE\nA1,1.5\nB2,2\n").unwrap();
    let job = ImportJob {
        path: file,
        options,
        target: Target::New {
            table: TableRef::new("KERNO_TEST", "PRICES"),
            columns: vec![
                (
                    "CODE".into(),
                    session.dialect().type_for(TypeKind::Text).into(),
                ),
                (
                    "PRICE".into(),
                    session.dialect().type_for(TypeKind::Decimal).into(),
                ),
            ],
        },
        mapping: vec![Some("CODE".into()), Some("PRICE".into())],
        batch_rows: 500,
    };
    let report = import_csv(session.clone(), Vec::new(), job, |_| {}, Default::default())
        .await
        .unwrap();
    assert_eq!((report.inserted, report.failed), (2, None));
    assert_eq!(
        seen("SELECT TO_CHAR(SUM(price)) FROM kerno_test.prices").as_deref(),
        Some("3.5")
    );
    session.close().await;
}

/// The review of SQL Server's part (D-160), for Oracle (D-163): Kerno's own
/// statements skip the check of typed text, so a hostile name must stay a
/// name. A table and columns named with `'`, a line break, a `/` line, `;`,
/// `--`, `/*`, `&`, `:x`, a q-quote opener, a reserved word, mixed case and
/// 128 bytes go through the form's create and alter, the data tab's insert,
/// update and delete, the generated SELECT, and the tree's drop with
/// cascade, on the server; the catalog shows exactly those names and a
/// sentinel table is untouched. A name Oracle cannot hold (`"`, empty, past
/// 128 bytes) is refused in words before anything runs. Mutation:
/// `quote_ident` leaving a lower-case or punctuated name bare (the
/// statements fail).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hostile_names_stay_names_in_kerno_s_statements() {
    use kerno_core::sql::edits::{CellValue, RowChange, edit_statements};
    use kerno_core::table_draft::{TableChange, TableDraft};
    if !ready() {
        return;
    }
    let long = "N".repeat(128);
    let hostile = [
        "it's",
        "two\nlines",
        "a\n/\nb",
        "x; DELETE FROM kerno_test.kerno_test_sentinel",
        "c -- d",
        "e /* f",
        "g & h",
        ":x",
        "q'[ ]'",
        "SELECT",
        "MixedCase",
        long.as_str(),
    ];
    let table_name = "kerno_test_t'; DROP TABLE kerno_test.kerno_test_sentinel --";
    let cleanup = format!(
        "DROP TABLE IF EXISTS kerno_test.\"{}\" CASCADE CONSTRAINTS PURGE",
        table_name.replace('"', "")
    );
    let _scratch = Scratch::new(
        &[
            &cleanup,
            "DROP TABLE IF EXISTS kerno_test.kerno_test_sentinel PURGE",
        ],
        &[
            "CREATE TABLE kerno_test.kerno_test_sentinel (id NUMBER PRIMARY KEY)",
            "INSERT INTO kerno_test.kerno_test_sentinel VALUES (1)",
        ],
    );
    let session = open().await;
    let dialect = session.dialect();
    let table = TableRef::new("KERNO_TEST", table_name);
    let mut draft = TableDraft::new(table.clone());
    draft.columns = std::iter::once(kerno_core::table_draft::ColumnDraft {
        nullable: false,
        ..draft_column("ID", "NUMBER(10)")
    })
    .chain(
        hostile
            .iter()
            .map(|name| draft_column(name, "VARCHAR2(200 BYTE)")),
    )
    .collect();
    draft.primary_key = vec!["ID".into()];
    run_all(&dialect.create_table_sql(&draft).unwrap());
    let made = structure(&session, "KERNO_TEST", table_name).await;
    let names: Vec<&str> = made
        .columns
        .iter()
        .skip(1)
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, hostile, "the names as typed");

    // The data tab's statements, on the server.
    let values: Vec<(String, CellValue)> =
        std::iter::once(("ID".to_string(), CellValue::Text("1".into())))
            .chain(
                hostile
                    .iter()
                    .map(|name| (name.to_string(), CellValue::Text(format!("{name}!")))),
            )
            .collect();
    let key = vec![("ID".to_string(), CellValue::Text("1".into()))];
    let insert = edit_statements(
        dialect,
        &table,
        &made.columns,
        &[RowChange::Insert { values }],
    )
    .unwrap();
    let update = edit_statements(
        dialect,
        &table,
        &made.columns,
        &[RowChange::Update {
            key: key.clone(),
            set: vec![(hostile[0].to_string(), CellValue::Text("&x :y".into()))],
        }],
    )
    .unwrap();
    for sql in insert.iter().chain(&update) {
        collect(&session, sql).await;
    }
    let select = kerno_core::sql::generate::select_template(dialect, &table, &made.columns, 10);
    let rows = rows(&session, select.trim_end().trim_end_matches(';')).await;
    assert_eq!(rows.len(), 1, "{select}");
    assert_eq!(rows[0][1].as_deref(), Some("&x :y"));
    let delete =
        edit_statements(dialect, &table, &made.columns, &[RowChange::Delete { key }]).unwrap();
    collect(&session, &delete[0]).await;

    // The form's alter: a rename and a comment, then the tree's drop.
    let renamed = format!("{}2", hostile[1]);
    let changes = vec![
        TableChange::RenameColumn {
            from: hostile[1].into(),
            to: renamed.clone(),
        },
        TableChange::SetTableComment(Some("it's ' a /* comment".into())),
    ];
    run_all(&dialect.alter_table_sql(&table, &changes).unwrap());
    let altered = structure(&session, "KERNO_TEST", table_name).await;
    assert!(altered.columns.iter().any(|c| c.name == renamed));
    assert_eq!(altered.comment.as_deref(), Some("it's ' a /* comment"));
    let drop = dialect
        .drop_cascade_sql(&kerno_core::schema::ObjectRef::Relation(
            table.clone(),
            kerno_core::schema::RelationKind::Table,
        ))
        .unwrap();
    assert!(drop.ends_with(" CASCADE CONSTRAINTS"), "{drop}");
    run_all(&[drop]);
    assert_eq!(
        seen("SELECT TO_CHAR(COUNT(*)) FROM kerno_test.kerno_test_sentinel").as_deref(),
        Some("1"),
        "the sentinel is untouched"
    );
    // What Oracle cannot hold is refused before anything runs.
    for bad in ["has \"quote", "", &"N".repeat(129)] {
        let mut draft = TableDraft::new(TableRef::new("KERNO_TEST", bad));
        draft.columns = vec![draft_column("ID", "NUMBER")];
        draft.primary_key.clear();
        assert!(
            matches!(dialect.create_table_sql(&draft), Err(Error::Config(_))),
            "{bad:?}"
        );
    }
    session.close().await;
}
