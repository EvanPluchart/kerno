//! Reading SQL Server's catalog (K88, part S2): databases, schemas, the
//! objects of a schema, the structure of a table, what completion needs and
//! what a change reaches.
//!
//! Written from Microsoft's documentation of the catalog views (`sys.objects`,
//! `sys.columns`, `sys.indexes`, `sys.key_constraints`, `sys.foreign_keys`,
//! `sys.triggers`, `sys.sql_modules`, `sys.extended_properties`,
//! `sys.sql_expression_dependencies`, `sys.partitions`,
//! `sys.allocation_units`), checked against DBeaver Community's
//! `org.jkiss.dbeaver.ext.mssql` (`SQLServerSchema`, `SQLServerTableBase`,
//! `SQLServerUtils.prepareTableStatisticLoadStatement`; Apache-2.0).
//!
//! Every view is named with the session's database, `[db].sys.…`, never the
//! current one implicitly: what is read is the database the session says it
//! is in ([`Session::database`]), after a `USE` or a reconnect too. Another
//! database is read through a session opened on it, as the navigator does for
//! PostgreSQL (one session per database: `has_schemas` is true). Functions
//! that answer for the current database only (`OBJECT_ID` with two parts,
//! `SCHEMA_NAME`, `TYPE_NAME`, `OBJECT_DEFINITION`) are not used; joins on the
//! views are. Nothing here is newer than SQL Server 2012 (`sys.sequences`);
//! aggregation is done here rather than with `STRING_AGG` (2017).

use std::collections::{BTreeMap, BTreeSet};

use kerno_core::dialect::Dialect;
use kerno_core::schema::{
    Change, ColumnGeneration, ColumnInfo, ConstraintInfo, ConstraintKind, DatabaseInfo, Dependent,
    ForeignKeyInfo, IndexInfo, ObjectRef, RelationInfo, RelationKind, RoutineInfo, RoutineKind,
    SchemaInfo, SchemaObjects, SequenceInfo, SynonymInfo, TableRef, TableStructure, Tie,
    TriggerInfo, TypeInfo, TypeShape,
};
use kerno_core::sql::{Catalog, CatalogColumn, CatalogForeignKey, CatalogRelation, CatalogSchema};
use kerno_core::{DbError, Error, Result, Session, TypeKind};

use crate::dialect::MssqlDialect;
use crate::session::MssqlSession;

const D: MssqlDialect = MssqlDialect;

pub(crate) type Row = Vec<Option<String>>;

pub(crate) fn text(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

/// A value that is neither NULL nor empty.
pub(crate) fn opt(row: &Row, index: usize) -> Option<String> {
    row.get(index)
        .cloned()
        .flatten()
        .filter(|value| !value.is_empty())
}

pub(crate) fn number(row: &Row, index: usize) -> Option<i64> {
    row.get(index)?.as_deref()?.parse().ok()
}

/// A `sys.objects` type: `char(2)`, `U ` for a table.
pub(crate) fn code(row: &Row, index: usize) -> String {
    text(row, index).trim_end().to_string()
}

/// A `bit` column: `1` is true.
pub(crate) fn flag(row: &Row, index: usize) -> bool {
    row.get(index).and_then(Option::as_deref) == Some("1")
}

pub(crate) fn lit(value: &str) -> String {
    D.quote_string(value)
}

pub(crate) fn not_found(what: &str) -> Error {
    Error::Db(Box::new(DbError::message(format!("{what} does not exist"))))
}

/// The session's database, quoted, for `[db].sys.…`.
pub(crate) fn db(session: &MssqlSession) -> Result<String> {
    session
        .database()
        .map(|name| D.quote_ident(&name))
        .ok_or_else(|| Error::Closed("the session is in no database".into()))
}

/// `MS_Description`, the comment of SQL Server's tools (SSMS, DBeaver), of
/// the object `major` (a schema id for class 3) and its column `minor`.
fn comment(db: &str, class: u8, major: &str, minor: &str) -> String {
    format!(
        "(SELECT CAST(ep.value AS nvarchar(max)) FROM {db}.sys.extended_properties ep \
         WHERE ep.class = {class} AND ep.major_id = {major} AND ep.minor_id = {minor} \
         AND ep.name = N'MS_Description')"
    )
}

/// The schemas SQL Server makes in every database: `sys`,
/// `INFORMATION_SCHEMA`, `guest`, and one per fixed database role
/// (`db_owner`…, ids from 16384). `dbo` is the user's default and is not one.
fn is_system_schema(name: &str, id: i64) -> bool {
    id >= 16_384 || ["sys", "INFORMATION_SCHEMA", "guest"].contains(&name)
}

/// The type of a column, parameter or alias type as T-SQL writes it:
/// `nvarchar(200)`, `decimal(10, 2)`, `datetimeoffset(3)`, `varbinary(max)`,
/// `[shop].[email]` for a type of the database's own. The parts are, from
/// `index`: the type's name, its schema, whether it is user-defined, and the
/// max length (bytes, -1 for `max`), precision and scale of the column.
pub(crate) fn type_text(row: &Row, index: usize) -> String {
    let name = text(row, index);
    if flag(row, index + 2) {
        return format!(
            "{}.{}",
            D.quote_ident(&text(row, index + 1)),
            D.quote_ident(&name)
        );
    }
    let (length, precision, scale) = (
        number(row, index + 3).unwrap_or(0),
        number(row, index + 4).unwrap_or(0),
        number(row, index + 5).unwrap_or(0),
    );
    let sized = |units: i64| {
        if length == -1 {
            format!("{name}(max)")
        } else {
            format!("{name}({})", length / units)
        }
    };
    match name.as_str() {
        "varchar" | "char" | "varbinary" | "binary" => sized(1),
        "nvarchar" | "nchar" => sized(2),
        "decimal" | "numeric" => format!("{name}({precision}, {scale})"),
        "datetime2" | "time" | "datetimeoffset" => format!("{name}({scale})"),
        // `timestamp` is the old name of `rowversion`, the one in the docs now.
        "timestamp" => "rowversion".into(),
        _ => name,
    }
}

/// The columns [`type_text`] reads for the type `t` (and its schema `ts`)
/// of the object `c` (a column or parameter).
fn type_columns(c: &str) -> String {
    format!("t.name, ts.name, t.is_user_defined, {c}.max_length, {c}.precision, {c}.scale")
}

/// The kind of values of the system type `name` (an alias type's base).
pub(crate) fn kind(name: &str) -> TypeKind {
    match name {
        "bit" => TypeKind::Boolean,
        "tinyint" | "smallint" | "int" | "bigint" => TypeKind::Integer,
        "real" | "float" => TypeKind::Float,
        "decimal" | "numeric" | "money" | "smallmoney" => TypeKind::Decimal,
        "date" => TypeKind::Date,
        "time" => TypeKind::Time,
        "datetime" | "datetime2" | "smalldatetime" => TypeKind::DateTime,
        "datetimeoffset" => TypeKind::DateTimeTz,
        "uniqueidentifier" => TypeKind::Uuid,
        // The CLR types come as their bytes (D-154).
        "binary" | "varbinary" | "image" | "timestamp" | "rowversion" | "hierarchyid"
        | "geometry" | "geography" => TypeKind::Binary,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" | "sysname" => TypeKind::Text,
        _ => TypeKind::Other,
    }
}

pub(crate) async fn databases(session: &MssqlSession) -> Result<Vec<DatabaseInfo>> {
    // Sizes from `sys.master_files`, which a login sees only with
    // `VIEW ANY DEFINITION`, `CREATE DATABASE` or `ALTER ANY DATABASE`:
    // otherwise NULL, said as unknown.
    let rows = &session
        .catalog(
            "SELECT d.name, SUSER_SNAME(d.owner_sid), d.collation_name, d.database_id, \
                    d.state_desc, HAS_DBACCESS(d.name), \
                    (SELECT SUM(CAST(f.size AS bigint)) * 8192 FROM sys.master_files f \
                     WHERE f.database_id = d.database_id) \
             FROM sys.databases d",
        )
        .await?[0];
    let current = session.database();
    let mut databases: Vec<DatabaseInfo> = rows
        .iter()
        .map(|row| {
            let online = text(row, 4) == "ONLINE";
            DatabaseInfo {
                name: text(row, 0),
                owner: opt(row, 1),
                encoding: None,
                collation: opt(row, 2),
                size_bytes: number(row, 6).and_then(|bytes| u64::try_from(bytes).ok()),
                // master, tempdb, model, msdb.
                is_system: number(row, 3).is_some_and(|id| id <= 4),
                comment: None,
                allows_connections: online,
                can_connect: online && number(row, 5) == Some(1),
            }
        })
        .collect();
    databases.sort_by(|a, b| {
        let first = |d: &DatabaseInfo| Some(&d.name) != current.as_ref();
        (first(a), a.is_system, &a.name).cmp(&(first(b), b.is_system, &b.name))
    });
    Ok(databases)
}

pub(crate) async fn schemas(session: &MssqlSession) -> Result<Vec<SchemaInfo>> {
    let db = db(session)?;
    let sql = format!(
        "SELECT s.name, p.name, s.schema_id, {} \
         FROM {db}.sys.schemas s \
         LEFT JOIN {db}.sys.database_principals p ON p.principal_id = s.principal_id \
         ORDER BY s.name",
        comment(&db, 3, "s.schema_id", "0")
    );
    Ok(session.catalog(&sql).await?[0]
        .iter()
        .map(|row| SchemaInfo {
            is_system: is_system_schema(&text(row, 0), number(row, 2).unwrap_or(0)),
            name: text(row, 0),
            owner: opt(row, 1),
            comment: opt(row, 3),
        })
        .collect())
}

/// The `sys.objects` types of procedures and functions, T-SQL's and CLR's.
const ROUTINES: &str = "('P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT', 'AF')";

/// `FROM [db].sys.objects o JOIN schemas s` and the schema's filter.
fn in_schema(db: &str, schema: &str) -> String {
    format!(
        "FROM {db}.sys.objects o JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         WHERE s.name = {} AND o.is_ms_shipped = 0",
        lit(schema)
    )
}

/// Rows and bytes of a table or indexed view: the heap or clustered
/// index's rows (`sys.partitions`), every page of every index, LOB and
/// row-overflow data included (`sys.allocation_units`, whose container is
/// the partition for LOB data and the heap or B-tree otherwise).
fn rows_and_bytes(db: &str, object: &str) -> String {
    format!(
        "(SELECT SUM(p.rows) FROM {db}.sys.partitions p \
          WHERE p.object_id = {object} AND p.index_id IN (0, 1)), \
         (SELECT SUM(a.total_pages) * 8192 FROM {db}.sys.partitions p \
          JOIN {db}.sys.allocation_units a \
            ON a.container_id = CASE WHEN a.type = 2 THEN p.partition_id ELSE p.hobt_id END \
          WHERE p.object_id = {object})"
    )
}

/// Triggers on tables and views, with the filter `filter` on `tr`, `o`
/// (the table) and `s` (its schema): the trigger, its table, its events.
fn triggers_sql(db: &str, filter: &str) -> String {
    format!(
        "SELECT tr.object_id, tr.name, o.name, tr.is_instead_of_trigger, tr.is_disabled, \
                m.definition \
         FROM {db}.sys.triggers tr \
         JOIN {db}.sys.objects o ON o.object_id = tr.parent_id \
         JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         LEFT JOIN {db}.sys.sql_modules m ON m.object_id = tr.object_id \
         WHERE tr.parent_class = 1 AND {filter} ORDER BY tr.name; \
         SELECT te.object_id, te.type_desc FROM {db}.sys.trigger_events te \
         JOIN {db}.sys.triggers tr ON tr.object_id = te.object_id \
         JOIN {db}.sys.objects o ON o.object_id = tr.parent_id \
         JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         WHERE tr.parent_class = 1 AND {filter}"
    )
}

/// The triggers [`triggers_sql`]'s two results describe. T-SQL triggers
/// fire once per statement, after it or instead of it.
fn triggers(rows: &[Row], events: &[Row]) -> Vec<TriggerInfo> {
    let mut by_trigger: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    const ORDER: [&str; 3] = ["INSERT", "UPDATE", "DELETE"];
    for row in events {
        if let Some(at) = ORDER.iter().position(|event| *event == text(row, 1)) {
            by_trigger.entry(text(row, 0)).or_default().insert(at);
        }
    }
    rows.iter()
        .map(|row| TriggerInfo {
            name: text(row, 1),
            table: text(row, 2),
            timing: if flag(row, 3) { "INSTEAD OF" } else { "AFTER" }.into(),
            events: (by_trigger.get(&text(row, 0)).into_iter().flatten())
                .map(|&at| ORDER[at])
                .collect::<Vec<_>>()
                .join(" OR "),
            level: "STATEMENT".into(),
            enabled: !flag(row, 4),
            action: text(row, 5).trim().to_string(),
        })
        .collect()
}

pub(crate) async fn objects(session: &MssqlSession, schema: &str) -> Result<SchemaObjects> {
    let db = db(session)?;
    let from = in_schema(&db, schema);
    let filter = format!("s.name = {}", lit(schema));
    let sql = format!(
        "SELECT o.name, o.type, {comment}, {sizes} {from} AND o.type IN ('U', 'V') \
         ORDER BY o.name; \
         \
         SELECT o.name, o.type, o.object_id {from} AND o.type IN {ROUTINES} ORDER BY o.name; \
         \
         SELECT o.object_id, p.parameter_id, p.name, {types}, p.is_output \
         FROM {db}.sys.parameters p \
         JOIN {db}.sys.objects o ON o.object_id = p.object_id \
         JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         JOIN {db}.sys.types t ON t.user_type_id = p.user_type_id \
         JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
         WHERE {filter} AND o.is_ms_shipped = 0 AND o.type IN {ROUTINES} \
         ORDER BY o.object_id, p.parameter_id; \
         \
         SELECT sq.name, t.name, ts.name, t.is_user_defined, t.max_length, sq.precision, \
                sq.scale, CAST(sq.start_value AS nvarchar(64)), \
                CAST(sq.increment AS nvarchar(64)), CAST(sq.minimum_value AS nvarchar(64)), \
                CAST(sq.maximum_value AS nvarchar(64)), CAST(sq.current_value AS nvarchar(64)), \
                sq.is_cycling \
         FROM {db}.sys.sequences sq JOIN {db}.sys.schemas s ON s.schema_id = sq.schema_id \
         JOIN {db}.sys.types t ON t.user_type_id = sq.user_type_id \
         JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
         WHERE {filter} ORDER BY sq.name; \
         \
         SELECT t.name, t.is_table_type, t.is_assembly_type, b.name, N'sys', 0, t.max_length, \
                t.precision, t.scale, {type_comment}, t.is_nullable \
         FROM {db}.sys.types t JOIN {db}.sys.schemas s ON s.schema_id = t.schema_id \
         LEFT JOIN {db}.sys.types b ON b.user_type_id = t.system_type_id \
         WHERE t.is_user_defined = 1 AND {filter} ORDER BY t.name; \
         \
         SELECT tt.name, c.name, {column_types} \
         FROM {db}.sys.table_types tt JOIN {db}.sys.schemas s ON s.schema_id = tt.schema_id \
         JOIN {db}.sys.columns c ON c.object_id = tt.type_table_object_id \
         JOIN {db}.sys.types t ON t.user_type_id = c.user_type_id \
         JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
         WHERE {filter} ORDER BY tt.name, c.column_id; \
         \
         {triggers}; \
         \
         SELECT sn.name, sn.base_object_name \
         FROM {db}.sys.synonyms sn JOIN {db}.sys.schemas s ON s.schema_id = sn.schema_id \
         WHERE {filter} ORDER BY sn.name",
        comment = comment(&db, 1, "o.object_id", "0"),
        sizes = rows_and_bytes(&db, "o.object_id"),
        types = type_columns("p"),
        column_types = type_columns("c"),
        type_comment = comment(&db, 6, "t.user_type_id", "0"),
        triggers = triggers_sql(&db, &filter),
    );
    let results = session.catalog(&sql).await?;
    let [
        relations,
        routines,
        parameters,
        sequences,
        types,
        table_type_columns,
        trigger_rows,
        trigger_events,
        synonyms,
    ] = results.as_slice()
    else {
        return Err(Error::Protocol(format!(
            "the catalog of schema {schema} came in {} results instead of 9",
            results.len()
        )));
    };
    Ok(SchemaObjects {
        relations: relations
            .iter()
            .map(|row| RelationInfo {
                name: text(row, 0),
                // An indexed view stays a view: SQL Server keeps it up to
                // date itself, there is nothing to refresh.
                kind: if code(row, 1) == "U" {
                    RelationKind::Table
                } else {
                    RelationKind::View
                },
                row_estimate: number(row, 3).and_then(|rows| u64::try_from(rows).ok()),
                size_bytes: number(row, 4).and_then(|bytes| u64::try_from(bytes).ok()),
                comment: opt(row, 2),
                engine: None,
                is_partition: false,
            })
            .collect(),
        routines: self::routines(routines, parameters),
        sequences: sequences
            .iter()
            .map(|row| SequenceInfo {
                name: text(row, 0),
                data_type: Some(type_text(row, 1)),
                start: opt(row, 7),
                increment: opt(row, 8),
                min: opt(row, 9),
                max: opt(row, 10),
                last_value: opt(row, 11),
                cycles: flag(row, 12),
                owned_by: None,
            })
            .collect(),
        types: user_types(types, table_type_columns),
        triggers: self::triggers(trigger_rows, trigger_events),
        events: Vec::new(),
        synonyms: synonyms
            .iter()
            .map(|row| SynonymInfo {
                name: text(row, 0),
                target: text(row, 1),
            })
            .collect(),
        packages: Vec::new(),
        invalid: Vec::new(),
    })
}

/// Procedures and functions, with their parameters (`@id bigint`,
/// `@total decimal(12, 2) OUTPUT`); a scalar function's return type is its
/// parameter 0, a table-valued one returns `TABLE`. T-SQL has no
/// overloading: nothing tells routines of one name apart.
fn routines(rows: &[Row], parameters: &[Row]) -> Vec<RoutineInfo> {
    let mut by_routine: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for row in parameters {
        by_routine.entry(text(row, 0)).or_default().push(row);
    }
    rows.iter()
        .map(|row| {
            let kind = code(row, 1);
            let params = by_routine.get(&text(row, 2)).cloned().unwrap_or_default();
            let returns = match kind.as_str() {
                "FN" | "FS" => params
                    .iter()
                    .find(|p| number(p, 1) == Some(0))
                    .map(|p| type_text(p, 3)),
                "IF" | "TF" | "FT" => Some("TABLE".to_string()),
                _ => None,
            };
            let arguments = params
                .iter()
                .filter(|p| number(p, 1) != Some(0))
                .map(|p| {
                    let output = if flag(p, 9) { " OUTPUT" } else { "" };
                    format!("{} {}{output}", text(p, 2), type_text(p, 3))
                })
                .collect::<Vec<_>>()
                .join(", ");
            RoutineInfo {
                name: text(row, 0),
                kind: match kind.as_str() {
                    "P" | "PC" => RoutineKind::Procedure,
                    "AF" => RoutineKind::Aggregate,
                    _ => RoutineKind::Function,
                },
                arguments,
                returns,
                language: Some(
                    if matches!(kind.as_str(), "PC" | "FS" | "FT" | "AF") {
                        "CLR"
                    } else {
                        "T-SQL"
                    }
                    .into(),
                ),
                identity_arguments: String::new(),
                comment: None,
            }
        })
        .collect()
}

/// Alias types are domains over their base type (`CREATE TYPE … FROM`),
/// table types composites of their columns, CLR types the rest.
fn user_types(rows: &[Row], table_columns: &[Row]) -> Vec<TypeInfo> {
    rows.iter()
        .map(|row| {
            let name = text(row, 0);
            let shape = if flag(row, 1) {
                TypeShape::Composite(
                    (table_columns.iter())
                        .filter(|column| text(column, 0) == name)
                        .map(|column| (text(column, 1), type_text(column, 2)))
                        .collect(),
                )
            } else if flag(row, 2) {
                TypeShape::Other
            } else {
                TypeShape::Domain {
                    base: type_text(row, 3),
                    checks: Vec::new(),
                }
            };
            TypeInfo {
                name,
                shape,
                comment: opt(row, 9),
            }
        })
        .collect()
}

/// The object id of a table or view, for `DECLARE @id int = …`.
fn object_id_sql(db: &str, table: &TableRef) -> String {
    format!(
        "(SELECT o.object_id FROM {db}.sys.objects o \
          JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
          WHERE s.name = {} AND o.name = {} AND o.type IN ('U', 'V'))",
        lit(&table.schema),
        lit(&table.name)
    )
}

/// What [`read_table`] knows of a column beyond its [`ColumnInfo`], for
/// scripting the table.
#[derive(Debug, Clone, Default)]
pub(crate) struct ColumnExtra {
    /// The name of its default's constraint.
    pub(crate) default_name: Option<String>,
    /// `IDENTITY(seed, increment)`.
    pub(crate) identity: Option<(String, String)>,
}

/// A table or view as its catalog describes it.
#[derive(Debug, Clone)]
pub(crate) struct Table {
    pub(crate) structure: TableStructure,
    /// One per column, in order.
    pub(crate) columns: Vec<ColumnExtra>,
}

/// Foreign keys whose `side` (`parent` or `referenced`) is the object @id.
fn foreign_keys_sql(db: &str, side: &str) -> String {
    format!(
        "SELECT fk.object_id, fk.name, ps.name, po.name, rs.name, ro.name, \
                fk.update_referential_action_desc, fk.delete_referential_action_desc \
         FROM {db}.sys.foreign_keys fk \
         JOIN {db}.sys.objects po ON po.object_id = fk.parent_object_id \
         JOIN {db}.sys.schemas ps ON ps.schema_id = po.schema_id \
         JOIN {db}.sys.objects ro ON ro.object_id = fk.referenced_object_id \
         JOIN {db}.sys.schemas rs ON rs.schema_id = ro.schema_id \
         WHERE fk.{side}_object_id = @id ORDER BY fk.name; \
         SELECT fkc.constraint_object_id, pc.name, rc.name \
         FROM {db}.sys.foreign_key_columns fkc \
         JOIN {db}.sys.foreign_keys fk ON fk.object_id = fkc.constraint_object_id \
         JOIN {db}.sys.columns pc ON pc.object_id = fkc.parent_object_id \
           AND pc.column_id = fkc.parent_column_id \
         JOIN {db}.sys.columns rc ON rc.object_id = fkc.referenced_object_id \
           AND rc.column_id = fkc.referenced_column_id \
         WHERE fk.{side}_object_id = @id ORDER BY fkc.constraint_object_id, fkc.constraint_column_id"
    )
}

/// `NO_ACTION` → `NO ACTION`.
fn action(desc: &str) -> String {
    desc.replace('_', " ")
}

fn foreign_keys(keys: &[Row], columns: &[Row]) -> Vec<ForeignKeyInfo> {
    keys.iter()
        .map(|row| {
            let mine: Vec<&Row> = columns.iter().filter(|c| c[0] == row[0]).collect();
            ForeignKeyInfo {
                name: text(row, 1),
                table: TableRef::new(text(row, 2), text(row, 3)),
                columns: mine.iter().map(|c| text(c, 1)).collect(),
                referenced_table: TableRef::new(text(row, 4), text(row, 5)),
                referenced_columns: mine.iter().map(|c| text(c, 2)).collect(),
                on_update: action(&text(row, 6)),
                on_delete: action(&text(row, 7)),
            }
        })
        .collect()
}

pub(crate) async fn table_structure(
    session: &MssqlSession,
    table: &TableRef,
) -> Result<TableStructure> {
    Ok(read_table(session, table).await?.structure)
}

/// Everything about a table or view, in one round trip.
pub(crate) async fn read_table(session: &MssqlSession, table: &TableRef) -> Result<Table> {
    let db = db(session)?;
    let sql = format!(
        "DECLARE @id int = {object}; \
         SELECT o.type, {comment}, \
                (SELECT d.collation_name FROM sys.databases d WHERE d.name = {db_name}) \
         FROM {db}.sys.objects o WHERE o.object_id = @id; \
         \
         SELECT c.column_id, c.name, {types}, \
                CASE WHEN t.is_user_defined = 0 THEN t.name ELSE b.name END, c.is_nullable, dc.name, dc.definition, \
                c.is_identity, CAST(ic.seed_value AS nvarchar(64)), \
                CAST(ic.increment_value AS nvarchar(64)), cc.definition, cc.is_persisted, \
                c.collation_name, {column_comment}, \
                (SELECT k.key_ordinal FROM {db}.sys.indexes i \
                 JOIN {db}.sys.index_columns k ON k.object_id = i.object_id \
                   AND k.index_id = i.index_id \
                 WHERE i.object_id = @id AND i.is_primary_key = 1 AND k.column_id = c.column_id) \
         FROM {db}.sys.columns c \
         JOIN {db}.sys.types t ON t.user_type_id = c.user_type_id \
         JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
         LEFT JOIN {db}.sys.types b ON b.user_type_id = c.system_type_id \
         LEFT JOIN {db}.sys.default_constraints dc ON dc.object_id = c.default_object_id \
         LEFT JOIN {db}.sys.identity_columns ic ON ic.object_id = c.object_id \
           AND ic.column_id = c.column_id \
         LEFT JOIN {db}.sys.computed_columns cc ON cc.object_id = c.object_id \
           AND cc.column_id = c.column_id \
         WHERE c.object_id = @id ORDER BY c.column_id; \
         \
         SELECT i.index_id, i.name, i.type_desc, i.is_unique, i.is_primary_key, \
                i.is_unique_constraint, i.filter_definition \
         FROM {db}.sys.indexes i WHERE i.object_id = @id AND i.index_id > 0 \
           AND i.is_hypothetical = 0 ORDER BY i.name; \
         SELECT k.index_id, c.name, k.is_descending_key, k.is_included_column \
         FROM {db}.sys.index_columns k JOIN {db}.sys.columns c ON c.object_id = k.object_id \
           AND c.column_id = k.column_id \
         WHERE k.object_id = @id ORDER BY k.index_id, k.key_ordinal, k.index_column_id; \
         \
         SELECT kc.name, kc.type, kc.unique_index_id FROM {db}.sys.key_constraints kc \
         WHERE kc.parent_object_id = @id ORDER BY kc.name; \
         SELECT cc.name, cc.definition, c.name FROM {db}.sys.check_constraints cc \
         LEFT JOIN {db}.sys.columns c ON c.object_id = cc.parent_object_id \
           AND c.column_id = cc.parent_column_id \
         WHERE cc.parent_object_id = @id ORDER BY cc.name; \
         \
         {outgoing}; {incoming}; \
         {triggers}",
        object = object_id_sql(&db, table),
        comment = comment(&db, 1, "@id", "0"),
        db_name = lit(&session.database().unwrap_or_default()),
        types = type_columns("c"),
        column_comment = comment(&db, 1, "@id", "c.column_id"),
        outgoing = foreign_keys_sql(&db, "parent"),
        incoming = foreign_keys_sql(&db, "referenced"),
        triggers = triggers_sql(&db, "tr.parent_id = @id"),
    );
    let results = session.catalog(&sql).await?;
    let [
        object,
        columns,
        indexes,
        index_columns,
        keys,
        checks,
        out_keys,
        out_columns,
        in_keys,
        in_columns,
        trigger_rows,
        trigger_events,
    ] = results.as_slice()
    else {
        return Err(Error::Protocol(format!(
            "the catalog of {}.{} came in {} results instead of 12",
            table.schema,
            table.name,
            results.len()
        )));
    };
    let Some(object) = object.first() else {
        return Err(not_found(&format!(
            "table or view {}.{}",
            table.schema, table.name
        )));
    };
    let database_collation = opt(object, 2);
    let mut extras = Vec::with_capacity(columns.len());
    let columns: Vec<ColumnInfo> = columns
        .iter()
        .map(|row| {
            let base = text(row, 8);
            let generation = if flag(row, 12) {
                Some(ColumnGeneration::IdentityAlways)
            } else if let Some(expression) = opt(row, 15) {
                Some(if flag(row, 16) {
                    ColumnGeneration::Stored(expression)
                } else {
                    ColumnGeneration::Virtual(expression)
                })
            } else if base == "timestamp" {
                Some(ColumnGeneration::RowVersion)
            } else {
                None
            };
            extras.push(ColumnExtra {
                default_name: opt(row, 10),
                identity: flag(row, 12).then(|| (text(row, 13), text(row, 14))),
            });
            ColumnInfo {
                name: text(row, 1),
                data_type: type_text(row, 2),
                kind: kind(&base),
                nullable: flag(row, 9),
                default: opt(row, 11),
                generation,
                on_update: None,
                invisible: false,
                primary_key_position: number(row, 19).and_then(|at| u32::try_from(at).ok()),
                comment: opt(row, 18),
                collation: opt(row, 17).filter(|c| Some(c) != database_collation.as_ref()),
                enum_values: Vec::new(),
            }
        })
        .collect();
    let index_list = self::indexes(table, indexes, index_columns);
    let key_columns = |index_id: &str| -> Vec<String> {
        (index_columns.iter())
            .filter(|c| text(c, 0) == index_id && !flag(c, 3))
            .map(|c| text(c, 1))
            .collect()
    };
    let mut constraints: Vec<ConstraintInfo> = keys
        .iter()
        .map(|row| {
            let index = indexes.iter().find(|i| i[0] == row[2]);
            let columns = key_columns(&text(row, 2));
            let (kind, words) = if code(row, 1) == "PK" {
                (ConstraintKind::PrimaryKey, "PRIMARY KEY")
            } else {
                (ConstraintKind::Unique, "UNIQUE")
            };
            let clustering = index.map(|i| text(i, 2)).unwrap_or_default();
            ConstraintInfo {
                name: text(row, 0),
                kind,
                definition: format!(
                    "{words} {clustering} ({})",
                    key_list(index_columns, &text(row, 2))
                ),
                columns,
            }
        })
        .collect();
    constraints.extend(checks.iter().map(|row| ConstraintInfo {
        name: text(row, 0),
        kind: ConstraintKind::Check,
        columns: opt(row, 2).into_iter().collect(),
        definition: format!("CHECK {}", text(row, 1)),
    }));
    Ok(Table {
        structure: TableStructure {
            columns,
            indexes: index_list,
            constraints,
            foreign_keys: foreign_keys(out_keys, out_columns),
            referenced_by: foreign_keys(in_keys, in_columns),
            triggers: triggers(trigger_rows, trigger_events),
            comment: opt(object, 1),
        },
        columns: extras,
    })
}

/// `[a] DESC, [b]`: the key columns of the index `index_id`.
fn key_list(columns: &[Row], index_id: &str) -> String {
    (columns.iter())
        .filter(|c| text(c, 0) == index_id && !flag(c, 3))
        .map(|c| {
            let desc = if flag(c, 2) { " DESC" } else { "" };
            format!("{}{desc}", D.quote_ident(&text(c, 1)))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The indexes of a table, each with its `CREATE INDEX`: key columns with
/// their order, `INCLUDE`d columns, the filter. A primary key or unique
/// constraint's index goes with its constraint. XML, spatial and full-text
/// indexes are listed without a statement (ponytail: script them when
/// someone has one to recreate).
fn indexes(table: &TableRef, indexes: &[Row], columns: &[Row]) -> Vec<IndexInfo> {
    indexes
        .iter()
        .map(|row| {
            let id = text(row, 0);
            let method = text(row, 2);
            let unique = flag(row, 3);
            let mine = || columns.iter().filter(|c| text(c, 0) == id);
            let included: Vec<String> = mine()
                .filter(|c| flag(c, 3))
                .map(|c| D.quote_ident(&text(c, 1)))
                .collect();
            let predicate = opt(row, 6);
            let definition = matches!(
                method.as_str(),
                "CLUSTERED" | "NONCLUSTERED" | "CLUSTERED COLUMNSTORE" | "NONCLUSTERED COLUMNSTORE"
            )
            .then(|| {
                let keys = key_list(columns, &id);
                let mut sql = format!(
                    "CREATE {}{method} INDEX {} ON {}",
                    if unique { "UNIQUE " } else { "" },
                    D.quote_ident(&text(row, 1)),
                    D.table_name(table)
                );
                if method == "CLUSTERED COLUMNSTORE" {
                    return sql;
                }
                if method == "NONCLUSTERED COLUMNSTORE" {
                    // A columnstore's columns are all included ones.
                    sql.push_str(&format!(" ({})", included.join(", ")));
                    return sql;
                }
                sql.push_str(&format!(" ({keys})"));
                if !included.is_empty() {
                    sql.push_str(&format!(" INCLUDE ({})", included.join(", ")));
                }
                if let Some(predicate) = &predicate {
                    sql.push_str(&format!(" WHERE {predicate}"));
                }
                sql
            });
            IndexInfo {
                name: text(row, 1),
                columns: mine().filter(|c| !flag(c, 3)).map(|c| text(c, 1)).collect(),
                unique,
                primary: flag(row, 4),
                backs_constraint: flag(row, 4) || flag(row, 5),
                method,
                predicate,
                definition,
            }
        })
        .collect()
}

pub(crate) async fn completion_catalog(session: &MssqlSession) -> Result<Catalog> {
    let db = db(session)?;
    let sql = format!(
        "SELECT s.name, s.schema_id FROM {db}.sys.schemas s; \
         SELECT s.name, o.name, o.type, c.name, {types} \
         FROM {db}.sys.objects o JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         LEFT JOIN {db}.sys.columns c ON c.object_id = o.object_id \
         LEFT JOIN {db}.sys.types t ON t.user_type_id = c.user_type_id \
         LEFT JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
         WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 ORDER BY o.object_id, c.column_id; \
         SELECT s.name, o.name \
         FROM {db}.sys.objects o JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         WHERE o.type IN {ROUTINES} AND o.is_ms_shipped = 0; \
         SELECT fk.object_id, fk.name, ps.name, po.name, rs.name, ro.name, \
                fk.update_referential_action_desc, fk.delete_referential_action_desc \
         FROM {db}.sys.foreign_keys fk \
         JOIN {db}.sys.objects po ON po.object_id = fk.parent_object_id \
         JOIN {db}.sys.schemas ps ON ps.schema_id = po.schema_id \
         JOIN {db}.sys.objects ro ON ro.object_id = fk.referenced_object_id \
         JOIN {db}.sys.schemas rs ON rs.schema_id = ro.schema_id; \
         SELECT fkc.constraint_object_id, pc.name, rc.name \
         FROM {db}.sys.foreign_key_columns fkc \
         JOIN {db}.sys.columns pc ON pc.object_id = fkc.parent_object_id \
           AND pc.column_id = fkc.parent_column_id \
         JOIN {db}.sys.columns rc ON rc.object_id = fkc.referenced_object_id \
           AND rc.column_id = fkc.referenced_column_id \
         ORDER BY fkc.constraint_object_id, fkc.constraint_column_id; \
         SELECT SCHEMA_NAME()",
        types = type_columns("c"),
    );
    let results = session.catalog(&sql).await?;
    let [
        schemas,
        columns,
        routines,
        keys,
        key_columns,
        default_schema,
    ] = results.as_slice()
    else {
        return Err(Error::Protocol(
            "the completion catalog came in pieces it does not have".into(),
        ));
    };
    type Assembly = BTreeMap<String, (BTreeMap<String, CatalogRelation>, BTreeSet<String>)>;
    let mut assembly: Assembly = BTreeMap::new();
    for row in schemas {
        if !is_system_schema(&text(row, 0), number(row, 1).unwrap_or(0)) {
            assembly.entry(text(row, 0)).or_default();
        }
    }
    for row in columns {
        let Some((relations, _)) = assembly.get_mut(&text(row, 0)) else {
            continue;
        };
        let relation = relations
            .entry(text(row, 1))
            .or_insert_with(|| CatalogRelation {
                name: text(row, 1),
                kind: if code(row, 2) == "U" {
                    RelationKind::Table
                } else {
                    RelationKind::View
                },
                columns: Vec::new(),
                foreign_keys: Vec::new(),
            });
        if let Some(column) = opt(row, 3) {
            relation.columns.push(CatalogColumn {
                name: column,
                data_type: type_text(row, 4),
            });
        }
    }
    for key in foreign_keys(keys, key_columns) {
        if let Some((relations, _)) = assembly.get_mut(&key.table.schema)
            && let Some(relation) = relations.get_mut(&key.table.name)
        {
            relation.foreign_keys.push(CatalogForeignKey {
                columns: key.columns,
                referenced_schema: key.referenced_table.schema,
                referenced_table: key.referenced_table.name,
                referenced_columns: key.referenced_columns,
            });
        }
    }
    for row in routines {
        if let Some((_, names)) = assembly.get_mut(&text(row, 0)) {
            names.insert(text(row, 1));
        }
    }
    // Unqualified names are looked up in the user's default schema, then
    // in `dbo`.
    let mut search_path: Vec<String> = default_schema
        .first()
        .and_then(|row| opt(row, 0))
        .into_iter()
        .collect();
    if !search_path.iter().any(|schema| schema == "dbo") {
        search_path.push("dbo".into());
    }
    Ok(Catalog {
        schemas: assembly
            .into_iter()
            .map(|(name, (relations, routines))| CatalogSchema {
                name,
                relations: relations.into_values().collect(),
                routines: routines.into_iter().collect(),
            })
            .collect(),
        search_path,
    })
}

/// The object id of what `object` names, as T-SQL finds it (`NULL` when
/// there is none), with the `sys.objects` types it may have.
fn target_id(db: &str, object: &ObjectRef) -> Option<String> {
    let (schema, name, types) = match object {
        ObjectRef::Relation(table, _) => (&table.schema, &table.name, "('U', 'V')"),
        ObjectRef::Routine { schema, name, .. } => (schema, name, ROUTINES),
        ObjectRef::Sequence(sequence) => (&sequence.schema, &sequence.name, "('SO')"),
        _ => return None,
    };
    Some(format!(
        "(SELECT o.object_id FROM {db}.sys.objects o \
          JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
          WHERE s.name = {} AND o.name = {} AND o.type IN {types})",
        lit(schema),
        lit(name)
    ))
}

/// The word for an object of the `sys.objects` type `code`.
fn kind_word(code: &str) -> &'static str {
    match code.trim() {
        "U" => "table",
        "V" => "view",
        "P" | "PC" => "procedure",
        "FN" | "IF" | "TF" | "FS" | "FT" | "AF" => "function",
        "TR" => "trigger",
        "D" => "default",
        "C" => "check constraint",
        "F" => "foreign key",
        "SN" => "synonym",
        _ => "object",
    }
}

/// What else a drop or a rename reaches (C11), from the catalog alone:
/// - foreign keys of other tables block a table's drop;
/// - an object bound to the schema (`WITH SCHEMABINDING`: an indexed view, a
///   computed column or a check using a function, a default using a
///   sequence) blocks a drop and a rename;
/// - the other modules naming it (`sys.sql_expression_dependencies`) break,
///   and so do the synonyms pointing at it (`sys.synonyms`);
/// - the columns and parameters of a type block its drop.
///
/// T-SQL has no `CASCADE`: nothing is ever dropped along.
pub(crate) async fn dependents(session: &MssqlSession, change: &Change) -> Result<Vec<Dependent>> {
    let db = db(session)?;
    let object = match change {
        Change::Drop { object, .. } | Change::Rename(object) => object,
        _ => {
            return Err(Error::Unsupported(
                "reading what depends on this object".into(),
            ));
        }
    };
    if let ObjectRef::Type(ty) = object {
        let sql = format!(
            "DECLARE @type int = (SELECT t.user_type_id FROM {db}.sys.types t \
               JOIN {db}.sys.schemas s ON s.schema_id = t.schema_id \
               WHERE s.name = {} AND t.name = {}); \
             SELECT N'column', s.name + N'.' + o.name + N'.' + c.name FROM {db}.sys.columns c \
             JOIN {db}.sys.objects o ON o.object_id = c.object_id \
             JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id WHERE c.user_type_id = @type \
             UNION ALL \
             SELECT N'parameter', s.name + N'.' + o.name + N' ' + p.name \
             FROM {db}.sys.parameters p JOIN {db}.sys.objects o ON o.object_id = p.object_id \
             JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id WHERE p.user_type_id = @type",
            lit(&ty.schema),
            lit(&ty.name)
        );
        let rows = &session.catalog(&sql).await?[0];
        return Ok(sorted(
            rows.iter()
                .map(|row| Dependent {
                    kind: text(row, 0),
                    name: text(row, 1),
                    tie: Tie::Blocks,
                })
                .collect(),
        ));
    }
    let Some(target) = target_id(&db, object) else {
        return Err(Error::Unsupported(
            "reading what depends on this object".into(),
        ));
    };
    let base = match object {
        ObjectRef::Relation(table, _) | ObjectRef::Sequence(table) => {
            format!(
                "{}.{}",
                D.quote_ident(&table.schema),
                D.quote_ident(&table.name)
            )
        }
        ObjectRef::Routine { schema, name, .. } => {
            format!("{}.{}", D.quote_ident(schema), D.quote_ident(name))
        }
        _ => String::new(),
    };
    let drop_table = matches!(
        change,
        Change::Drop {
            object: ObjectRef::Relation(_, RelationKind::Table),
            ..
        }
    );
    let sql = format!(
        "DECLARE @id int = {target}; \
         SELECT o.type, s.name, o.name, d.is_schema_bound_reference, \
                p.name, ps.name, p.type \
         FROM {db}.sys.sql_expression_dependencies d \
         JOIN {db}.sys.objects o ON o.object_id = d.referencing_id \
         JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         LEFT JOIN {db}.sys.objects p ON p.object_id = o.parent_object_id \
         LEFT JOIN {db}.sys.schemas ps ON ps.schema_id = p.schema_id \
         WHERE d.referenced_id = @id AND d.referencing_id <> @id \
           AND d.referencing_class = 1 AND {own}; \
         SELECT fk.name, s.name, o.name FROM {db}.sys.foreign_keys fk \
         JOIN {db}.sys.objects o ON o.object_id = fk.parent_object_id \
         JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
         WHERE fk.referenced_object_id = @id AND fk.parent_object_id <> @id AND {drop_table}; \
         SELECT s.name, sn.name, sn.base_object_name FROM {db}.sys.synonyms sn \
         JOIN {db}.sys.schemas s ON s.schema_id = sn.schema_id",
        drop_table = if drop_table { "1 = 1" } else { "1 = 0" },
        // A table's own checks, defaults and triggers go with it when it is
        // dropped; a rename leaves its triggers' text naming the old name.
        own = if matches!(change, Change::Rename(_)) {
            "(o.parent_object_id <> @id OR o.type = 'TR')"
        } else {
            "o.parent_object_id <> @id"
        },
    );
    let results = session.catalog(&sql).await?;
    let [modules, keys, synonyms] = results.as_slice() else {
        return Err(Error::Protocol("dependents came in pieces".into()));
    };
    let mut found: Vec<Dependent> = Vec::new();
    for row in modules {
        let code = self::code(row, 0);
        // A default, a check, a trigger or a computed column belongs to a
        // table: named with it.
        let name = match opt(row, 4) {
            Some(parent) => format!("{} on {}.{parent}", text(row, 2), text(row, 5)),
            None => format!("{}.{}", text(row, 1), text(row, 2)),
        };
        found.push(Dependent {
            kind: kind_word(&code).into(),
            name,
            tie: if flag(row, 3) {
                Tie::Blocks
            } else {
                Tie::Breaks
            },
        });
    }
    found.extend(keys.iter().map(|row| Dependent {
        kind: "foreign key".into(),
        name: format!("{} on {}.{}", text(row, 0), text(row, 1), text(row, 2)),
        tie: Tie::Blocks,
    }));
    // A synonym names its target in one to four parts: `[shop].[customers]`
    // or with the database first; the last two say which object.
    found.extend(
        synonyms
            .iter()
            .filter(|row| {
                let target = text(row, 2);
                !base.is_empty() && (target == base || target.ends_with(&format!(".{base}")))
            })
            .map(|row| Dependent {
                kind: "synonym".into(),
                name: format!("{}.{}", text(row, 0), text(row, 1)),
                tie: Tie::Breaks,
            }),
    );
    // One module may reference an object several times (each column).
    found.dedup();
    Ok(sorted(found))
}

fn sorted(mut found: Vec<Dependent>) -> Vec<Dependent> {
    found.sort_by(|a, b| (a.tie, &a.kind, &a.name).cmp(&(b.tie, &b.kind, &b.name)));
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(values: &[Option<&str>]) -> Row {
        values.iter().map(|v| v.map(str::to_string)).collect()
    }

    #[test]
    fn types_are_written_as_t_sql_writes_them() {
        let ty = |values: &[Option<&str>]| type_text(&row(values), 0);
        let system = |name, length, precision, scale| {
            ty(&[
                Some(name),
                Some("sys"),
                Some("0"),
                Some(length),
                Some(precision),
                Some(scale),
            ])
        };
        assert_eq!(system("nvarchar", "400", "0", "0"), "nvarchar(200)");
        assert_eq!(system("nvarchar", "-1", "0", "0"), "nvarchar(max)");
        assert_eq!(system("varchar", "32", "0", "0"), "varchar(32)");
        assert_eq!(system("varbinary", "-1", "0", "0"), "varbinary(max)");
        assert_eq!(system("binary", "16", "0", "0"), "binary(16)");
        assert_eq!(system("decimal", "9", "10", "2"), "decimal(10, 2)");
        assert_eq!(
            system("datetimeoffset", "10", "34", "3"),
            "datetimeoffset(3)"
        );
        assert_eq!(system("time", "5", "16", "7"), "time(7)");
        assert_eq!(system("timestamp", "8", "0", "0"), "rowversion");
        assert_eq!(system("bigint", "8", "19", "0"), "bigint");
        assert_eq!(
            ty(&[Some("e]mail"), Some("shop"), Some("1"), None, None, None]),
            "[shop].[e]]mail]"
        );
    }

    #[test]
    fn system_schemas_are_sql_server_s_own() {
        for (name, id) in [
            ("sys", 4),
            ("INFORMATION_SCHEMA", 3),
            ("guest", 2),
            ("db_owner", 16384),
        ] {
            assert!(is_system_schema(name, id), "{name}");
        }
        for (name, id) in [("dbo", 1), ("shop", 5)] {
            assert!(!is_system_schema(name, id), "{name}");
        }
    }
}
