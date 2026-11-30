//! Reading Oracle's catalog (K89, part O2, D-161): the database, its
//! schemas (users), the objects of a schema, the structure of a table, what
//! completion needs and what a change reaches.
//!
//! Written from Oracle's documentation of the `ALL_*` views (every view a user
//! may read, each row one the user may see), checked against DBeaver
//! Community's `org.jkiss.dbeaver.ext.oracle` (`OracleSchema`,
//! `OracleTableBase`, `OracleTableColumn`, `OracleUtils`; Apache-2.0): the
//! type text of a column (`NUMBER(p,s)`, `VARCHAR2(n CHAR|BYTE)`) is written as
//! `OracleTableColumn` does. Every view is named under `SYS` (D-161: a user's
//! schema cannot stand in for it). Nothing here needs Oracle after 12c but the
//! 23ai columns, read only on 23ai (`DOMAIN_OWNER`, `DOMAIN_NAME`,
//! `VECTOR_INFO`, `READ_ONLY`): 19c is not excluded, and was never run.

use std::collections::BTreeMap;

use kerno_core::dialect::Dialect;
use kerno_core::schema::{
    Change, ColumnGeneration, ColumnInfo, ConstraintInfo, ConstraintKind, DatabaseInfo, Dependent,
    ForeignKeyInfo, IndexInfo, InvalidObject, ObjectRef, PackageInfo, RelationInfo, RelationKind,
    RoutineInfo, RoutineKind, SchemaInfo, SchemaObjects, SequenceInfo, SynonymInfo, TableRef,
    TableStructure, Tie, TriggerInfo, TypeInfo, TypeShape,
};
use kerno_core::sql::{Catalog, CatalogColumn, CatalogForeignKey, CatalogRelation, CatalogSchema};
use kerno_core::{DbError, Error, Result, TypeKind};

use crate::dialect::{OracleDialect, PACKAGE};
use crate::session::{OracleSession, Row};

const D: OracleDialect = OracleDialect { major: 23 };

fn text(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn opt(row: &Row, index: usize) -> Option<String> {
    row.get(index)
        .cloned()
        .flatten()
        .map(|value| value.trim_end().to_string())
        .filter(|value| !value.is_empty())
}

fn number(row: &Row, index: usize) -> Option<i64> {
    row.get(index)?.as_deref()?.trim().parse().ok()
}

fn yes(row: &Row, index: usize) -> bool {
    matches!(row.get(index).and_then(Option::as_deref), Some("YES" | "Y"))
}

fn not_found(what: &str) -> Error {
    Error::Db(Box::new(DbError::message(format!("{what} does not exist"))))
}

/// Binds of one schema, or a schema and a name.
fn binds(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// A column's type as Oracle writes it, from `ALL_TAB_COLS` or
/// `ALL_ARGUMENTS`: from `index`, the type, its owner, the length, the
/// precision, the scale, the length in characters and `CHAR_USED` (`C` or
/// `B`). Lengths are written with their unit (`VARCHAR2(50 BYTE)`): what the
/// session's `NLS_LENGTH_SEMANTICS` would otherwise decide (as
/// `DBMS_METADATA` writes them).
fn type_text(row: &Row, index: usize) -> String {
    let data_type = text(row, index);
    if let Some(owner) = opt(row, index + 1) {
        return format!("{}.{}", D.quote_ident(&owner), D.quote_ident(&data_type));
    }
    let (length, precision, scale, chars) = (
        number(row, index + 2),
        number(row, index + 3),
        number(row, index + 4),
        number(row, index + 5).unwrap_or(0),
    );
    let unit = match row.get(index + 6).and_then(Option::as_deref) {
        Some("C") => "CHAR",
        _ => "BYTE",
    };
    match data_type.as_str() {
        "NUMBER" => match (precision, scale) {
            (None, None) => "NUMBER".into(),
            (None, Some(0)) => "NUMBER(*,0)".into(),
            (None, Some(scale)) => format!("NUMBER(*,{scale})"),
            (Some(precision), Some(0) | None) => format!("NUMBER({precision})"),
            (Some(precision), Some(scale)) => format!("NUMBER({precision},{scale})"),
        },
        "FLOAT" => match precision {
            Some(precision) => format!("FLOAT({precision})"),
            None => "FLOAT".into(),
        },
        "VARCHAR2" | "CHAR" => format!("{data_type}({chars} {unit})"),
        "NVARCHAR2" | "NCHAR" => format!("{data_type}({chars})"),
        "RAW" | "UROWID" => match length {
            Some(length) => format!("{data_type}({length})"),
            None => data_type,
        },
        _ => data_type,
    }
}

/// The kind of values of an Oracle type (as written by [`type_text`]).
pub(crate) fn kind(data_type: &str) -> TypeKind {
    let upper = data_type.to_ascii_uppercase();
    let base = crate::dialect::base_type(&upper);
    match base.as_str() {
        "NUMBER" if upper.contains(",0)") || (upper.contains('(') && !upper.contains(',')) => {
            TypeKind::Integer
        }
        "NUMBER" | "FLOAT" => TypeKind::Decimal,
        "BINARY_FLOAT" | "BINARY_DOUBLE" => TypeKind::Float,
        "BOOLEAN" => TypeKind::Boolean,
        "CHAR" | "NCHAR" | "VARCHAR2" | "NVARCHAR2" | "LONG" | "CLOB" | "NCLOB" => TypeKind::Text,
        "RAW" | "LONG RAW" | "BLOB" => TypeKind::Binary,
        "DATE" | "TIMESTAMP" => TypeKind::DateTime,
        "TIMESTAMP WITH TIME ZONE" | "TIMESTAMP WITH LOCAL TIME ZONE" => TypeKind::DateTimeTz,
        "INTERVAL DAY TO SECOND" | "INTERVAL YEAR TO MONTH" => TypeKind::Interval,
        "JSON" => TypeKind::Json,
        "VECTOR" => TypeKind::Array,
        _ => TypeKind::Other,
    }
}

pub(crate) async fn databases(session: &OracleSession) -> Result<Vec<DatabaseInfo>> {
    let rows = session
        .query(
            "SELECT SYS_CONTEXT('USERENV', 'CON_NAME'), (SELECT value FROM SYS.NLS_DATABASE_PARAMETERS \
             WHERE parameter = 'NLS_CHARACTERSET') FROM SYS.DUAL"
                .into(),
            Vec::new(),
        )
        .await?;
    let (name, encoding) = rows
        .first()
        .map(|row| (text(row, 0), opt(row, 1)))
        .unwrap_or_default();
    if name != "CDB$ROOT" {
        return Ok(vec![DatabaseInfo {
            name,
            encoding,
            ..DatabaseInfo::default()
        }]);
    }
    // The root of a container database: its pluggable databases, when the
    // user may read `V$PDBS`; else the root alone.
    let pdbs = session
        .catalog(vec![(
            "SELECT name, open_mode FROM SYS.V_$PDBS ORDER BY name".into(),
            Vec::new(),
        )])
        .await?
        .pop()
        .and_then(Result::ok)
        .unwrap_or_default();
    let mut databases = vec![DatabaseInfo {
        name: name.clone(),
        encoding: encoding.clone(),
        is_system: true,
        ..DatabaseInfo::default()
    }];
    databases.extend(pdbs.iter().map(|row| DatabaseInfo {
        name: text(row, 0),
        encoding: encoding.clone(),
        is_system: text(row, 0) == "PDB$SEED",
        can_connect: text(row, 1).starts_with("READ"),
        ..DatabaseInfo::default()
    }));
    Ok(databases)
}

/// The users, the connected one first, then the others, then Oracle's own
/// (`ORACLE_MAINTAINED`, 12c and later), marked system.
pub(crate) async fn schemas(session: &OracleSession) -> Result<Vec<SchemaInfo>> {
    let rows = session
        .query(
            "SELECT username, oracle_maintained FROM SYS.ALL_USERS \
             ORDER BY CASE WHEN username = SYS_CONTEXT('USERENV', 'SESSION_USER') THEN 0 ELSE 1 END, \
             CASE oracle_maintained WHEN 'Y' THEN 1 ELSE 0 END, username"
                .into(),
            Vec::new(),
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| SchemaInfo {
            name: text(row, 0),
            owner: None,
            is_system: yes(row, 1),
            comment: None,
        })
        .collect())
}

/// The sizes of a schema's tables: each table's segment, its indexes' and
/// its LOBs' (`DBA_SEGMENTS` with `SELECT_CATALOG_ROLE`, `USER_SEGMENTS` for
/// the user's own schema; `None` otherwise, said by the admin view).
fn sizes_sql(dba: bool) -> String {
    let (segments, lobs, indexes, owner) = match dba {
        true => (
            "SYS.DBA_SEGMENTS",
            "SYS.DBA_LOBS",
            "SYS.DBA_INDEXES",
            "s.owner = :1 AND",
        ),
        false => ("SYS.USER_SEGMENTS", "SYS.USER_LOBS", "SYS.USER_INDEXES", ""),
    };
    let join = |table: &str| match dba {
        true => format!("{table}.owner = s.owner AND"),
        false => String::new(),
    };
    format!(
        "SELECT NVL(l.table_name, NVL(i.table_name, s.segment_name)), TO_CHAR(SUM(s.bytes)) \
         FROM {segments} s \
         LEFT JOIN {lobs} l ON {} (l.segment_name = s.segment_name OR l.index_name = s.segment_name) \
         LEFT JOIN {indexes} i ON {} i.index_name = s.segment_name AND l.table_name IS NULL \
         WHERE {owner} s.segment_name NOT LIKE 'BIN$%' \
         GROUP BY NVL(l.table_name, NVL(i.table_name, s.segment_name))",
        join("l"),
        join("i")
    )
}

pub(crate) async fn objects(session: &OracleSession, schema: &str) -> Result<SchemaObjects> {
    let one = binds(&[schema]);
    let queries = vec![
        // 0: tables, views and materialized views (not a view's container
        // table, a nested table, an index-organised table's overflow or the
        // recycle bin).
        (
            "SELECT o.object_name, o.object_type, TO_CHAR(t.num_rows), c.comments \
             FROM SYS.ALL_OBJECTS o \
             LEFT JOIN SYS.ALL_TABLES t ON t.owner = o.owner AND t.table_name = o.object_name \
             LEFT JOIN SYS.ALL_TAB_COMMENTS c ON c.owner = o.owner AND c.table_name = o.object_name \
             WHERE o.owner = :1 AND o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') \
               AND o.secondary = 'N' AND o.object_name NOT LIKE 'BIN$%' \
               AND (o.object_type <> 'TABLE' OR (t.nested = 'NO' AND NVL(t.iot_type, '-') <> 'IOT_OVERFLOW' \
                 AND NOT EXISTS (SELECT 1 FROM SYS.ALL_MVIEWS m \
                   WHERE m.owner = o.owner AND m.mview_name = o.object_name))) \
             ORDER BY o.object_name"
                .to_string(),
            one.clone(),
        ),
        // 1: standalone routines and packages.
        (
            "SELECT o.object_name, o.object_type, p.pipelined, p.aggregate FROM SYS.ALL_OBJECTS o \
             LEFT JOIN SYS.ALL_PROCEDURES p ON p.owner = o.owner AND p.object_name = o.object_name \
               AND p.procedure_name IS NULL AND p.object_type IN ('FUNCTION', 'PROCEDURE') \
             WHERE o.owner = :1 AND o.object_type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE', 'PACKAGE BODY') \
             ORDER BY o.object_name, o.object_type"
                .into(),
            one.clone(),
        ),
        // 2: the members of packages, overloads apart.
        (
            "SELECT object_name, procedure_name, overload, pipelined FROM SYS.ALL_PROCEDURES \
             WHERE owner = :1 AND object_type = 'PACKAGE' AND procedure_name IS NOT NULL \
             ORDER BY object_name, subprogram_id"
                .into(),
            one.clone(),
        ),
        // 3: their arguments (position 0: a function's result).
        (
            "SELECT package_name, object_name, overload, argument_name, TO_CHAR(position), in_out, \
                    data_type, type_owner, type_name, TO_CHAR(data_length), TO_CHAR(data_precision), \
                    TO_CHAR(data_scale), TO_CHAR(char_length), char_used \
             FROM SYS.ALL_ARGUMENTS WHERE owner = :1 AND data_level = 0 \
             ORDER BY package_name, object_name, overload, sequence"
                .into(),
            one.clone(),
        ),
        // 4: sequences, not those of identity columns (`ISEQ$$_`: Oracle's,
        // dropped with their column).
        (
            "SELECT s.sequence_name, TO_CHAR(s.min_value), TO_CHAR(s.max_value), \
                    TO_CHAR(s.increment_by), s.cycle_flag FROM SYS.ALL_SEQUENCES s \
             WHERE s.sequence_owner = :1 AND NOT EXISTS (SELECT 1 FROM SYS.ALL_TAB_IDENTITY_COLS i \
               WHERE i.owner = s.sequence_owner AND i.sequence_name = s.sequence_name) \
             ORDER BY s.sequence_name"
                .into(),
            one.clone(),
        ),
        // 5: types.
        (
            "SELECT type_name, typecode FROM SYS.ALL_TYPES WHERE owner = :1 ORDER BY type_name"
                .into(),
            one.clone(),
        ),
        // 6: object types' attributes.
        (
            "SELECT type_name, attr_name, attr_type_name, attr_type_owner, TO_CHAR(length), \
                    TO_CHAR(precision), TO_CHAR(scale), TO_CHAR(length), char_used \
             FROM SYS.ALL_TYPE_ATTRS WHERE owner = :1 ORDER BY type_name, attr_no"
                .into(),
            one.clone(),
        ),
        // 7: collections.
        (
            "SELECT type_name, coll_type, TO_CHAR(upper_bound), elem_type_name, elem_type_owner, \
                    TO_CHAR(length), TO_CHAR(precision), TO_CHAR(scale), TO_CHAR(length), char_used \
             FROM SYS.ALL_COLL_TYPES WHERE owner = :1"
                .into(),
            one.clone(),
        ),
        // 8: the triggers of the schema's tables and views.
        (
            triggers_sql("ALL_TRIGGERS", "tr.owner = :1 AND tr.table_owner = :2"),
            binds(&[schema, schema]),
        ),
        // 9: synonyms.
        (
            "SELECT synonym_name, table_owner, table_name, db_link FROM SYS.ALL_SYNONYMS \
             WHERE owner = :1 ORDER BY synonym_name"
                .into(),
            one.clone(),
        ),
        // 10: what does not compile.
        (
            "SELECT object_type, object_name FROM SYS.ALL_OBJECTS \
             WHERE owner = :1 AND status = 'INVALID' ORDER BY object_name, object_type"
                .into(),
            one.clone(),
        ),
        // 11: sizes, with the right to read every segment.
        (sizes_sql(true), one.clone()),
        // 12: sizes of the user's own schema.
        (sizes_sql(false), Vec::new()),
        // 13: package bodies and what does not compile, as a user with
        // `SELECT_CATALOG_ROLE` sees them: `ALL_OBJECTS` shows another
        // user's package body only to who may change or debug it.
        (
            "SELECT object_type, object_name, status FROM SYS.DBA_OBJECTS WHERE owner = :1 \
             AND (object_type = 'PACKAGE BODY' OR status = 'INVALID')"
                .into(),
            one.clone(),
        ),
        // 14: the triggers, as a user with `SELECT_CATALOG_ROLE` sees them.
        (
            triggers_sql("DBA_TRIGGERS", "tr.owner = :1 AND tr.table_owner = :2"),
            binds(&[schema, schema]),
        ),
    ];
    let mut results: Vec<Result<Vec<Row>>> = session.catalog(queries).await?;
    let dba_triggers = results.pop().unwrap_or_else(|| Ok(Vec::new()));
    let mut results = results.into_iter();
    let mut next = || results.next().unwrap_or_else(|| Ok(Vec::new()));
    let relations = next()?;
    let routines = next()?;
    let members = next()?;
    let arguments = next()?;
    let sequences = next()?;
    let types = next()?;
    let attributes = next()?;
    let collections = next()?;
    let trigger_rows = either(dba_triggers, next())?;
    let synonyms = next()?;
    let mut invalid = next()?;
    let dba_sizes = next();
    let own_sizes = next();
    let seen_by_dba = next().unwrap_or_default();
    for row in seen_by_dba.iter().filter(|row| text(row, 2) == "INVALID") {
        let row: Row = row[..2].to_vec();
        if !invalid.contains(&row) {
            invalid.push(row);
        }
    }
    invalid.sort_by_key(|row| (text(row, 1), text(row, 0)));
    let routines: Vec<Row> = (routines.iter().cloned())
        .chain(
            (seen_by_dba.iter())
                .filter(|row| text(row, 0) == "PACKAGE BODY")
                .map(|row| vec![Some(text(row, 1)), Some("PACKAGE BODY".to_string())]),
        )
        .collect();
    let sizes: BTreeMap<String, u64> = match (dba_sizes, own_sizes) {
        (Ok(rows), _) => rows,
        (Err(_), Ok(rows)) if schema == session.user() => rows,
        _ => Vec::new(),
    }
    .iter()
    .filter_map(|row| Some((text(row, 0), u64::try_from(number(row, 1)?).ok()?)))
    .collect();
    let signatures = signatures(&arguments);
    let routine = |name: &str, package: Option<&str>, overload: Option<String>, pipelined: bool| {
        let key = (
            package.map(str::to_string),
            name.to_string(),
            overload.clone(),
        );
        let signature = signatures.get(&key).cloned().unwrap_or_default();
        RoutineInfo {
            name: name.into(),
            kind: match signature.returns {
                Some(_) => RoutineKind::Function,
                None => RoutineKind::Procedure,
            },
            arguments: signature.arguments,
            returns: signature.returns,
            language: Some(
                if pipelined {
                    "PL/SQL PIPELINED"
                } else {
                    "PL/SQL"
                }
                .into(),
            ),
            identity_arguments: match (package, overload) {
                (Some(_), Some(overload)) => overload,
                _ => String::new(),
            },
            comment: None,
        }
    };
    let mut standalone = Vec::new();
    let mut packages: Vec<PackageInfo> = Vec::new();
    for row in &routines {
        let name = text(row, 0);
        match text(row, 1).as_str() {
            "PACKAGE" => packages.push(PackageInfo {
                name: name.clone(),
                has_body: false,
                members: members
                    .iter()
                    .filter(|member| text(member, 0) == name)
                    .map(|member| {
                        routine(
                            &text(member, 1),
                            Some(&name),
                            opt(member, 2),
                            yes(member, 3),
                        )
                    })
                    .collect(),
            }),
            "PACKAGE BODY" => {
                if let Some(package) = packages.iter_mut().find(|p| p.name == name) {
                    package.has_body = true;
                }
            }
            _ => {
                let mut info = routine(&name, None, None, yes(row, 2));
                if yes(row, 3) {
                    info.kind = RoutineKind::Aggregate;
                }
                standalone.push(info);
            }
        }
    }
    Ok(SchemaObjects {
        relations: relations
            .iter()
            .map(|row| {
                let name = text(row, 0);
                RelationInfo {
                    kind: match text(row, 1).as_str() {
                        "VIEW" => RelationKind::View,
                        "MATERIALIZED VIEW" => RelationKind::MaterializedView,
                        _ => RelationKind::Table,
                    },
                    // The optimizer's statistic: an estimate of the last
                    // time the table was analysed, NULL when never.
                    row_estimate: number(row, 2).and_then(|rows| u64::try_from(rows).ok()),
                    size_bytes: sizes.get(&name).copied(),
                    comment: opt(row, 3),
                    engine: None,
                    is_partition: false,
                    name,
                }
            })
            .collect(),
        routines: standalone,
        sequences: sequences
            .iter()
            .map(|row| SequenceInfo {
                name: text(row, 0),
                data_type: Some("NUMBER".into()),
                // Oracle keeps no start value it would show (`LAST_NUMBER`
                // is the next one cached to disk, not the last handed out).
                start: None,
                increment: opt(row, 3),
                min: opt(row, 1),
                max: opt(row, 2),
                last_value: None,
                cycles: yes(row, 4),
                owned_by: None,
            })
            .collect(),
        types: types
            .iter()
            .map(|row| {
                let name = text(row, 0);
                let shape = match text(row, 1).as_str() {
                    "OBJECT" => TypeShape::Composite(
                        (attributes.iter())
                            .filter(|attribute| text(attribute, 0) == name)
                            .map(|attribute| (text(attribute, 1), attribute_type(attribute, 2)))
                            .collect(),
                    ),
                    "COLLECTION" => match collections.iter().find(|c| text(c, 0) == name) {
                        Some(collection) => TypeShape::Domain {
                            base: format!(
                                "{} OF {}",
                                match (text(collection, 1).as_str(), opt(collection, 2)) {
                                    ("VARYING ARRAY", Some(bound)) => format!("VARRAY({bound})"),
                                    _ => "TABLE".into(),
                                },
                                attribute_type(collection, 3)
                            ),
                            checks: Vec::new(),
                        },
                        None => TypeShape::Other,
                    },
                    _ => TypeShape::Other,
                };
                TypeInfo {
                    name,
                    shape,
                    comment: None,
                }
            })
            .collect(),
        triggers: triggers(&trigger_rows),
        events: Vec::new(),
        synonyms: synonyms
            .iter()
            .map(|row| SynonymInfo {
                name: text(row, 0),
                target: {
                    let target = match opt(row, 1) {
                        Some(owner) => format!("{owner}.{}", text(row, 2)),
                        None => text(row, 2),
                    };
                    match opt(row, 3) {
                        Some(link) => format!("{target}@{link}"),
                        None => target,
                    }
                },
            })
            .collect(),
        packages,
        invalid: invalid
            .iter()
            .map(|row| InvalidObject {
                kind: text(row, 0),
                name: text(row, 1),
            })
            .collect(),
    })
}

/// An attribute's or an element's type: from `index`, its name and owner,
/// then the sizes as [`type_text`] reads them.
fn attribute_type(row: &Row, index: usize) -> String {
    let mut parts: Row = vec![
        row.get(index).cloned().flatten(),
        row.get(index + 1).cloned().flatten(),
    ];
    parts.extend((index + 2..index + 7).map(|at| row.get(at).cloned().flatten()));
    // `ALL_TYPE_ATTRS` gives lengths in bytes, and an owner for Oracle's
    // own types too (`SYS` for `VARCHAR2`): left out but for object types.
    if parts[1]
        .as_deref()
        .is_some_and(|owner| owner == "SYS" || owner.is_empty())
    {
        parts[1] = None;
    }
    type_text(&parts, 0)
}

/// A routine's arguments and result, as `ALL_ARGUMENTS` gives them.
#[derive(Debug, Clone, Default)]
struct Signature {
    arguments: String,
    returns: Option<String>,
}

/// The signatures of every routine in `rows` (query 3 of [`objects`]),
/// by package, name and overload.
fn signatures(rows: &[Row]) -> BTreeMap<(Option<String>, String, Option<String>), Signature> {
    let mut found: BTreeMap<(Option<String>, String, Option<String>), Signature> = BTreeMap::new();
    for row in rows {
        let key = (opt(row, 0), text(row, 1), opt(row, 2));
        let signature = found.entry(key).or_default();
        // A routine without arguments has one row of no type.
        let Some(_) = opt(row, 6) else { continue };
        let ty = argument_type(row);
        if number(row, 4) == Some(0) && opt(row, 3).is_none() {
            signature.returns = Some(ty);
            continue;
        }
        let argument = format!(
            "{} {} {ty}",
            opt(row, 3).unwrap_or_default(),
            text(row, 5).replace("/", " ")
        );
        if !signature.arguments.is_empty() {
            signature.arguments.push_str(", ");
        }
        signature.arguments.push_str(argument.trim());
    }
    found
}

/// An argument's type: a type of the database's own with its owner, else
/// Oracle's name for it (`NUMBER`, `INTERVAL DAY TO SECOND`): arguments
/// carry no size.
fn argument_type(row: &Row) -> String {
    match (opt(row, 7), opt(row, 8)) {
        (Some(owner), Some(name)) => format!("{}.{}", D.quote_ident(&owner), D.quote_ident(&name)),
        _ => text(row, 6),
    }
}

/// Triggers of `view` (`ALL_TRIGGERS`, or `DBA_TRIGGERS`) with the filter
/// `filter` on `tr`: name, table, type, events, status, body, `WHEN` clause.
/// `ALL_TRIGGERS` shows another user's triggers only to who may change them
/// (`CREATE ANY TRIGGER`): a user with `SELECT_CATALOG_ROLE` reads them from
/// `DBA_TRIGGERS` ([`either`]).
fn triggers_sql(view: &str, filter: &str) -> String {
    format!(
        "SELECT tr.trigger_name, tr.table_name, tr.trigger_type, tr.triggering_event, tr.status, \
                tr.trigger_body, tr.when_clause FROM SYS.{view} tr \
         WHERE {filter} AND tr.base_object_type IN ('TABLE', 'VIEW') ORDER BY tr.trigger_name"
    )
}

/// The `DBA_` view's rows when the user may read it, else the `ALL_` one's.
fn either(dba: Result<Vec<Row>>, all: Result<Vec<Row>>) -> Result<Vec<Row>> {
    dba.or(all)
}

/// `BEFORE EACH ROW` is timing `BEFORE`, level `ROW`; `INSTEAD OF`,
/// `COMPOUND` are their own timings.
fn triggers(rows: &[Row]) -> Vec<TriggerInfo> {
    rows.iter()
        .map(|row| {
            let kind = text(row, 2);
            let (timing, level) = match kind.split_once(' ') {
                Some((timing, rest)) if timing == "BEFORE" || timing == "AFTER" => (
                    timing.to_string(),
                    if rest.contains("ROW") {
                        "ROW"
                    } else {
                        "STATEMENT"
                    },
                ),
                // `INSTEAD OF` fires for each row of the view.
                _ => (
                    kind.clone(),
                    if kind.contains("ROW") || kind == "INSTEAD OF" {
                        "ROW"
                    } else {
                        "STATEMENT"
                    },
                ),
            };
            let body = text(row, 5).trim().to_string();
            TriggerInfo {
                name: text(row, 0),
                table: text(row, 1),
                timing,
                events: text(row, 3).trim().to_string(),
                level: level.into(),
                enabled: text(row, 4) == "ENABLED",
                action: match opt(row, 6) {
                    Some(when) => format!("WHEN ({}) {body}", when.trim()),
                    None => body,
                },
            }
        })
        .collect()
}

/// `NO ACTION` for Oracle's default; `CASCADE` and `SET NULL` as written.
fn delete_rule(rule: &str) -> String {
    match rule {
        "" => "NO ACTION".into(),
        rule => rule.to_string(),
    }
}

pub(crate) async fn table_structure(
    session: &OracleSession,
    table: &TableRef,
) -> Result<TableStructure> {
    let pair = binds(&[&table.schema, &table.name]);
    let late = session.dialect_major() >= 23;
    let columns_sql = format!(
        "SELECT c.column_name, c.data_type, c.data_type_owner, TO_CHAR(c.data_length), \
                TO_CHAR(c.data_precision), TO_CHAR(c.data_scale), TO_CHAR(c.char_length), \
                c.char_used, c.nullable, c.data_default, c.hidden_column, c.virtual_column, \
                c.identity_column, c.default_on_null, c.collation, {domain}, i.generation_type, \
                cc.comments \
         FROM SYS.ALL_TAB_COLS c \
         LEFT JOIN SYS.ALL_TAB_IDENTITY_COLS i ON i.owner = c.owner AND i.table_name = c.table_name \
           AND i.column_name = c.column_name \
         LEFT JOIN SYS.ALL_COL_COMMENTS cc ON cc.owner = c.owner AND cc.table_name = c.table_name \
           AND cc.column_name = c.column_name \
         WHERE c.owner = :1 AND c.table_name = :2 AND c.user_generated = 'YES' \
         ORDER BY NVL(c.column_id, 100000 + c.internal_column_id)",
        domain = if late {
            "c.domain_owner, c.domain_name, c.vector_info"
        } else {
            "NULL, NULL, NULL"
        },
    );
    let queries = vec![
        (
            "SELECT o.object_type, COALESCE(m.comments, c.comments) FROM SYS.ALL_OBJECTS o \
             LEFT JOIN SYS.ALL_TAB_COMMENTS c ON c.owner = o.owner AND c.table_name = o.object_name \
             LEFT JOIN SYS.ALL_MVIEW_COMMENTS m ON m.owner = o.owner AND m.mview_name = o.object_name \
             WHERE o.owner = :1 AND o.object_name = :2 \
               AND o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') \
             ORDER BY CASE o.object_type WHEN 'TABLE' THEN 1 ELSE 0 END"
                .to_string(),
            pair.clone(),
        ),
        (columns_sql, pair.clone()),
        (
            "SELECT constraint_name, constraint_type, search_condition, r_owner, r_constraint_name, \
                    delete_rule, index_name, generated FROM SYS.ALL_CONSTRAINTS \
             WHERE owner = :1 AND table_name = :2 AND constraint_type IN ('P', 'U', 'C', 'R') \
             ORDER BY constraint_name"
                .into(),
            pair.clone(),
        ),
        (
            "SELECT constraint_name, column_name FROM SYS.ALL_CONS_COLUMNS \
             WHERE owner = :1 AND table_name = :2 ORDER BY constraint_name, position"
                .into(),
            pair.clone(),
        ),
        // The columns each foreign key refers to.
        (
            "SELECT f.constraint_name, r.owner, r.table_name, rc.column_name \
             FROM SYS.ALL_CONSTRAINTS f \
             JOIN SYS.ALL_CONSTRAINTS r ON r.owner = f.r_owner AND r.constraint_name = f.r_constraint_name \
             JOIN SYS.ALL_CONS_COLUMNS rc ON rc.owner = r.owner AND rc.constraint_name = r.constraint_name \
             WHERE f.owner = :1 AND f.table_name = :2 AND f.constraint_type = 'R' \
             ORDER BY f.constraint_name, rc.position"
                .into(),
            pair.clone(),
        ),
        // The foreign keys of other tables that refer to this one.
        (
            "SELECT f.constraint_name, f.owner, f.table_name, f.delete_rule, fc.column_name, \
                    rc.column_name \
             FROM SYS.ALL_CONSTRAINTS r \
             JOIN SYS.ALL_CONSTRAINTS f ON f.r_owner = r.owner AND f.r_constraint_name = r.constraint_name \
             JOIN SYS.ALL_CONS_COLUMNS fc ON fc.owner = f.owner AND fc.constraint_name = f.constraint_name \
             JOIN SYS.ALL_CONS_COLUMNS rc ON rc.owner = r.owner AND rc.constraint_name = r.constraint_name \
               AND rc.position = fc.position \
             WHERE r.owner = :1 AND r.table_name = :2 AND r.constraint_type IN ('P', 'U') \
               AND f.constraint_type = 'R' \
             ORDER BY f.owner, f.table_name, f.constraint_name, fc.position"
                .into(),
            pair.clone(),
        ),
        (
            "SELECT index_name, index_type, uniqueness, visibility, owner FROM SYS.ALL_INDEXES \
             WHERE table_owner = :1 AND table_name = :2 AND index_type NOT IN ('LOB', 'IOT - TOP') \
             ORDER BY index_name"
                .into(),
            pair.clone(),
        ),
        (
            "SELECT ic.index_name, ic.column_name, ic.descend, e.column_expression \
             FROM SYS.ALL_IND_COLUMNS ic \
             LEFT JOIN SYS.ALL_IND_EXPRESSIONS e ON e.index_owner = ic.index_owner \
               AND e.index_name = ic.index_name AND e.column_position = ic.column_position \
             WHERE ic.table_owner = :1 AND ic.table_name = :2 \
             ORDER BY ic.index_name, ic.column_position"
                .into(),
            pair.clone(),
        ),
        (
            triggers_sql("ALL_TRIGGERS", "tr.table_owner = :1 AND tr.table_name = :2"),
            pair.clone(),
        ),
        (
            triggers_sql("DBA_TRIGGERS", "tr.table_owner = :1 AND tr.table_name = :2"),
            pair.clone(),
        ),
    ];
    let mut results: Vec<Result<Vec<Row>>> = session.catalog(queries).await?;
    let dba_triggers = results.pop().unwrap_or_else(|| Ok(Vec::new()));
    let mut results = results.into_iter();
    let mut next = || results.next().unwrap_or_else(|| Ok(Vec::new()));
    let object = next()?;
    let Some(object) = object.first() else {
        return Err(not_found(&format!(
            "table or view {}.{}",
            table.schema, table.name
        )));
    };
    let column_rows = next()?;
    let constraint_rows = next()?;
    let constraint_columns = next()?;
    let referenced = next()?;
    let incoming = next()?;
    let index_rows = next()?;
    let index_columns = next()?;
    let trigger_rows = either(dba_triggers, next())?;
    let columns_of = |name: &str| -> Vec<String> {
        (constraint_columns.iter())
            .filter(|row| text(row, 0) == name)
            .map(|row| text(row, 1))
            .collect()
    };
    let primary: Vec<String> = constraint_rows
        .iter()
        .find(|row| text(row, 1) == "P")
        .map(|row| columns_of(&text(row, 0)))
        .unwrap_or_default();
    let columns: Vec<ColumnInfo> = column_rows
        .iter()
        .map(|row| {
            let name = text(row, 0);
            let mut data_type = match opt(row, 17) {
                // 23ai: `VECTOR(3,FLOAT64,DENSE)`.
                Some(vector) if text(row, 1) == "VECTOR" => vector,
                _ => type_text(row, 1),
            };
            if let (Some(owner), Some(domain)) = (opt(row, 15), opt(row, 16)) {
                data_type.push_str(&format!(
                    " DOMAIN {}.{}",
                    D.quote_ident(&owner),
                    D.quote_ident(&domain)
                ));
            }
            let default = opt(row, 9);
            let generation = if yes(row, 12) {
                Some(match text(row, 18).as_str() {
                    "ALWAYS" => ColumnGeneration::IdentityAlways,
                    _ => ColumnGeneration::IdentityByDefault,
                })
            } else if yes(row, 11) {
                default.clone().map(ColumnGeneration::Virtual)
            } else {
                None
            };
            ColumnInfo {
                kind: kind(&data_type),
                nullable: text(row, 8) != "N",
                // An identity's default is its sequence, a virtual column's
                // its expression: neither is a default to write. A default
                // `ON NULL` keeps those words, which a column's definition
                // takes as they are.
                default: match generation {
                    Some(_) => None,
                    None if yes(row, 13) => default.map(|d| format!("ON NULL {d}")),
                    None => default,
                },
                generation,
                on_update: None,
                // `INVISIBLE` (12c): left out of `SELECT *`.
                invisible: yes(row, 10),
                primary_key_position: primary
                    .iter()
                    .position(|column| *column == name)
                    .and_then(|at| u32::try_from(at + 1).ok()),
                comment: opt(row, 19),
                collation: opt(row, 14).filter(|c| c != "USING_NLS_COMP"),
                enum_values: Vec::new(),
                data_type,
                name,
            }
        })
        .collect();
    let indexes = indexes(table, &index_rows, &index_columns, &constraint_rows);
    let mut constraints = Vec::new();
    let mut foreign_keys = Vec::new();
    for row in &constraint_rows {
        let name = text(row, 0);
        let names = columns_of(&name);
        let list = names
            .iter()
            .map(|c| D.quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        match text(row, 1).as_str() {
            "P" => constraints.push(ConstraintInfo {
                name,
                kind: ConstraintKind::PrimaryKey,
                definition: format!("PRIMARY KEY ({list})"),
                columns: names,
            }),
            "U" => constraints.push(ConstraintInfo {
                name,
                kind: ConstraintKind::Unique,
                definition: format!("UNIQUE ({list})"),
                columns: names,
            }),
            "C" => {
                let condition = text(row, 2).trim().to_string();
                // Oracle keeps a column's NOT NULL as a check of its own
                // (`"C" IS NOT NULL`, named by the system): it is the
                // column's `nullable`, not a constraint to show twice.
                let not_null = text(row, 7) == "GENERATED NAME"
                    && names.len() == 1
                    && condition == format!("\"{}\" IS NOT NULL", names[0]);
                if !not_null {
                    constraints.push(ConstraintInfo {
                        name,
                        kind: ConstraintKind::Check,
                        definition: format!("CHECK ({condition})"),
                        columns: names,
                    });
                }
            }
            _ => {
                let target: Vec<&Row> = referenced.iter().filter(|r| text(r, 0) == name).collect();
                let referenced_table = target
                    .first()
                    .map(|r| TableRef::new(text(r, 1), text(r, 2)))
                    .unwrap_or_else(|| TableRef::new("", ""));
                foreign_keys.push(ForeignKeyInfo {
                    name,
                    table: table.clone(),
                    columns: names,
                    referenced_table,
                    referenced_columns: target.iter().map(|r| text(r, 3)).collect(),
                    on_update: "NO ACTION".into(),
                    on_delete: delete_rule(&text(row, 5)),
                });
            }
        }
    }
    let mut referenced_by: Vec<ForeignKeyInfo> = Vec::new();
    for row in &incoming {
        let key = (text(row, 1), text(row, 2), text(row, 0));
        match referenced_by.last_mut() {
            Some(last)
                if (
                    last.table.schema.clone(),
                    last.table.name.clone(),
                    last.name.clone(),
                ) == key =>
            {
                last.columns.push(text(row, 4));
                last.referenced_columns.push(text(row, 5));
            }
            _ => referenced_by.push(ForeignKeyInfo {
                name: key.2,
                table: TableRef::new(key.0, key.1),
                columns: vec![text(row, 4)],
                referenced_table: table.clone(),
                referenced_columns: vec![text(row, 5)],
                on_update: "NO ACTION".into(),
                on_delete: delete_rule(&text(row, 3)),
            }),
        }
    }
    Ok(TableStructure {
        columns,
        indexes,
        constraints,
        foreign_keys,
        referenced_by,
        triggers: triggers(&trigger_rows),
        comment: opt(object, 1),
    })
}

/// The indexes of a table, each with its `CREATE INDEX` (`UNIQUE`,
/// `BITMAP`, an expression for a function-based column, `DESC`,
/// `INVISIBLE`). A descending column is an expression to Oracle (`"PRICE"`
/// in `ALL_IND_EXPRESSIONS`), written back as the column and `DESC`.
fn indexes(table: &TableRef, rows: &[Row], columns: &[Row], constraints: &[Row]) -> Vec<IndexInfo> {
    rows.iter()
        .map(|row| {
            let name = text(row, 0);
            let kind = text(row, 1);
            let unique = text(row, 2) == "UNIQUE";
            let backing: Vec<&Row> = constraints
                .iter()
                .filter(|c| text(c, 6) == name && matches!(text(c, 1).as_str(), "P" | "U"))
                .collect();
            let parts: Vec<String> = columns
                .iter()
                .filter(|c| text(c, 0) == name)
                .map(|c| {
                    let descending = text(c, 2) == "DESC";
                    let expression = opt(c, 3).map(|e| e.trim().to_string());
                    let part = match expression {
                        // `"PRICE"` for a descending column: the column.
                        Some(e)
                            if e.starts_with('"')
                                && e.ends_with('"')
                                && e.matches('"').count() == 2 =>
                        {
                            D.quote_ident(e.trim_matches('"'))
                        }
                        Some(e) => e,
                        None => D.quote_ident(&text(c, 1)),
                    };
                    if descending {
                        format!("{part} DESC")
                    } else {
                        part
                    }
                })
                .collect();
            let bitmap = kind.contains("BITMAP");
            let invisible = text(row, 3) == "INVISIBLE";
            let definition = format!(
                "CREATE {}INDEX {}.{} ON {} ({}){}",
                if bitmap {
                    "BITMAP "
                } else if unique {
                    "UNIQUE "
                } else {
                    ""
                },
                D.quote_ident(&text(row, 4)),
                D.quote_ident(&name),
                D.table_name(table),
                parts.join(", "),
                if invisible { " INVISIBLE" } else { "" }
            );
            IndexInfo {
                columns: parts
                    .iter()
                    .map(|p| p.trim_end_matches(" DESC").trim_matches('"').to_string())
                    .collect(),
                unique,
                primary: backing.iter().any(|c| text(c, 1) == "P"),
                backs_constraint: !backing.is_empty(),
                method: match (invisible, kind.to_ascii_lowercase()) {
                    (true, kind) => format!("{kind}, invisible"),
                    (false, kind) => kind,
                },
                predicate: None,
                definition: Some(definition),
                name,
            }
        })
        .collect()
}

/// Every schema but Oracle's own, with its tables, views and their columns,
/// foreign keys and routine names; unqualified names are looked up in the
/// current schema (then in public synonyms, which completion does not list).
pub(crate) async fn completion_catalog(session: &OracleSession) -> Result<Catalog> {
    let mine = "SELECT username FROM SYS.ALL_USERS WHERE oracle_maintained = 'N' \
                OR username = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')";
    let queries = vec![
        (mine.to_string(), Vec::new()),
        (
            format!(
                "SELECT c.owner, c.table_name, o.object_type, c.column_name, c.data_type \
                 FROM SYS.ALL_TAB_COLUMNS c JOIN SYS.ALL_OBJECTS o ON o.owner = c.owner \
                   AND o.object_name = c.table_name AND o.object_type IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW') \
                 WHERE c.owner IN ({mine}) ORDER BY c.owner, c.table_name, o.object_type, c.column_id"
            ),
            Vec::new(),
        ),
        (
            format!(
                "SELECT owner, object_name FROM SYS.ALL_OBJECTS \
                 WHERE object_type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE') AND owner IN ({mine})"
            ),
            Vec::new(),
        ),
        (
            format!(
                "SELECT f.owner, f.table_name, f.constraint_name, fc.column_name, r.owner, \
                        r.table_name, rc.column_name \
                 FROM SYS.ALL_CONSTRAINTS f \
                 JOIN SYS.ALL_CONSTRAINTS r ON r.owner = f.r_owner AND r.constraint_name = f.r_constraint_name \
                 JOIN SYS.ALL_CONS_COLUMNS fc ON fc.owner = f.owner AND fc.constraint_name = f.constraint_name \
                 JOIN SYS.ALL_CONS_COLUMNS rc ON rc.owner = r.owner AND rc.constraint_name = r.constraint_name \
                   AND rc.position = fc.position \
                 WHERE f.constraint_type = 'R' AND f.owner IN ({mine}) \
                 ORDER BY f.owner, f.table_name, f.constraint_name, fc.position"
            ),
            Vec::new(),
        ),
        (
            "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM SYS.DUAL".into(),
            Vec::new(),
        ),
    ];
    let mut results = session.catalog(queries).await?.into_iter();
    let mut next = || results.next().unwrap_or_else(|| Ok(Vec::new()));
    let (schemas, columns, routines, keys, current) = (next()?, next()?, next()?, next()?, next()?);
    type Assembly = BTreeMap<String, (BTreeMap<String, CatalogRelation>, Vec<String>)>;
    let mut assembly: Assembly = BTreeMap::new();
    for row in &schemas {
        assembly.entry(text(row, 0)).or_default();
    }
    for row in &columns {
        let Some((relations, _)) = assembly.get_mut(&text(row, 0)) else {
            continue;
        };
        let kind = match text(row, 2).as_str() {
            "VIEW" => RelationKind::View,
            "MATERIALIZED VIEW" => RelationKind::MaterializedView,
            _ => RelationKind::Table,
        };
        let relation = relations
            .entry(text(row, 1))
            .or_insert_with(|| CatalogRelation {
                name: text(row, 1),
                kind,
                columns: Vec::new(),
                foreign_keys: Vec::new(),
            });
        // A materialized view comes twice (it and its table): once.
        if relation.kind != kind {
            continue;
        }
        relation.columns.push(CatalogColumn {
            name: text(row, 3),
            data_type: text(row, 4),
        });
    }
    let mut last: Option<(String, String, String)> = None;
    for row in &keys {
        let key = (text(row, 0), text(row, 1), text(row, 2));
        let Some(relation) = assembly
            .get_mut(&key.0)
            .and_then(|(relations, _)| relations.get_mut(&key.1))
        else {
            continue;
        };
        if last.as_ref() != Some(&key) {
            relation.foreign_keys.push(CatalogForeignKey {
                columns: Vec::new(),
                referenced_schema: text(row, 4),
                referenced_table: text(row, 5),
                referenced_columns: Vec::new(),
            });
            last = Some(key);
        }
        if let Some(foreign) = relation.foreign_keys.last_mut() {
            foreign.columns.push(text(row, 3));
            foreign.referenced_columns.push(text(row, 6));
        }
    }
    for row in &routines {
        if let Some((_, names)) = assembly.get_mut(&text(row, 0)) {
            names.push(text(row, 1));
        }
    }
    Ok(Catalog {
        schemas: assembly
            .into_iter()
            .map(|(name, (relations, mut routines))| {
                routines.sort();
                routines.dedup();
                CatalogSchema {
                    name,
                    relations: relations.into_values().collect(),
                    routines,
                }
            })
            .collect(),
        search_path: current
            .first()
            .map(|row| text(row, 0))
            .into_iter()
            .collect(),
    })
}

/// The owner, name and `ALL_DEPENDENCIES` type of what `object` names.
fn dependency_target(object: &ObjectRef) -> Option<(String, String, &'static str)> {
    Some(match object {
        ObjectRef::Relation(table, kind) => (
            table.schema.clone(),
            table.name.clone(),
            match kind {
                RelationKind::View => "VIEW",
                RelationKind::MaterializedView => "MATERIALIZED VIEW",
                _ => "TABLE",
            },
        ),
        ObjectRef::Routine {
            schema,
            name,
            kind,
            identity_arguments,
        } => (
            schema.clone(),
            name.clone(),
            match (identity_arguments.as_str(), kind) {
                (PACKAGE, _) => "PACKAGE",
                (_, RoutineKind::Procedure) => "PROCEDURE",
                _ => "FUNCTION",
            },
        ),
        ObjectRef::Sequence(sequence) => {
            (sequence.schema.clone(), sequence.name.clone(), "SEQUENCE")
        }
        ObjectRef::Type(ty) => (ty.schema.clone(), ty.name.clone(), "TYPE"),
        _ => return None,
    })
}

/// What else a drop or a rename reaches (C11), from the catalog alone:
/// - the foreign keys of other tables block a table's drop (`CASCADE
///   CONSTRAINTS` would drop them);
/// - what depends on it (`ALL_DEPENDENCIES`: views, routines, packages,
///   triggers of other tables, synonyms) stays and stops working (Oracle
///   marks it `INVALID`, and tries to compile it again at its next use);
///   a table's own triggers go with it;
/// - a type used by tables or other types blocks its drop (ORA-02303
///   without `FORCE`);
/// - a `TRUNCATE … CASCADE` (12c) empties the tables whose keys refer to it
///   `ON DELETE CASCADE`.
pub(crate) async fn dependents(session: &OracleSession, change: &Change) -> Result<Vec<Dependent>> {
    if let Change::TruncateCascade(table) = change {
        let rows = session
            .query(
                "SELECT f.owner || '.' || f.table_name FROM SYS.ALL_CONSTRAINTS f \
                 JOIN SYS.ALL_CONSTRAINTS r ON r.owner = f.r_owner AND r.constraint_name = f.r_constraint_name \
                 WHERE r.owner = :1 AND r.table_name = :2 AND f.constraint_type = 'R' \
                   AND f.delete_rule = 'CASCADE' AND NOT (f.owner = :3 AND f.table_name = :4)"
                    .into(),
                binds(&[&table.schema, &table.name, &table.schema, &table.name]),
            )
            .await?;
        return Ok(sorted(
            rows.iter()
                .map(|row| Dependent {
                    kind: "table".into(),
                    name: text(row, 0),
                    tie: Tie::Emptied,
                })
                .collect(),
        ));
    }
    let (object, cascade, rename) = match change {
        Change::Drop { object, cascade } => (object, *cascade, false),
        Change::Rename(object) => (object, false, true),
        _ => {
            return Err(Error::Unsupported(
                "reading what depends on this object".into(),
            ));
        }
    };
    let Some((owner, name, kind)) = dependency_target(object) else {
        return Err(Error::Unsupported(
            "reading what depends on this object".into(),
        ));
    };
    // Oracle binds a SQL statement's placeholders by position, every
    // occurrence its own: each is given.
    let target = binds(&[&owner, &name, kind, &owner, &name]);
    // `ALL_DEPENDENCIES` and `ALL_TRIGGERS` hide another user's package
    // bodies and triggers from who may not change them: the `DBA_` views
    // when the user may read them ([`either`]).
    let depending = |prefix: &str| {
        format!(
            "SELECT d.type, d.owner, d.name, tr.table_owner, tr.table_name FROM SYS.{prefix}_DEPENDENCIES d \
             LEFT JOIN SYS.{prefix}_TRIGGERS tr ON d.type = 'TRIGGER' AND tr.owner = d.owner \
               AND tr.trigger_name = d.name \
             WHERE d.referenced_owner = :1 AND d.referenced_name = :2 AND d.referenced_type = :3 \
               AND NOT (d.owner = :4 AND d.name = :5)"
        )
    };
    let queries = vec![
        (depending("DBA"), target.clone()),
        (depending("ALL"), target.clone()),
        (
            "SELECT f.constraint_name, f.owner, f.table_name FROM SYS.ALL_CONSTRAINTS f \
             JOIN SYS.ALL_CONSTRAINTS r ON r.owner = f.r_owner AND r.constraint_name = f.r_constraint_name \
             WHERE r.owner = :1 AND r.table_name = :2 AND :3 = 'TABLE' AND f.constraint_type = 'R' \
               AND NOT (f.owner = :4 AND f.table_name = :5)"
                .into(),
            target.clone(),
        ),
        (
            "SELECT owner, synonym_name FROM SYS.ALL_SYNONYMS \
             WHERE table_owner = :1 AND table_name = :2 AND db_link IS NULL"
                .into(),
            binds(&[&owner, &name]),
        ),
    ];
    let mut results = session.catalog(queries).await?.into_iter();
    let mut next = || results.next().unwrap_or_else(|| Ok(Vec::new()));
    let depending = either(next(), next())?;
    let (keys, synonyms) = (next()?, next()?);
    let drop_table = !rename && kind == "TABLE";
    let mut found = Vec::new();
    for row in &depending {
        let ty = text(row, 0);
        // A table's own triggers go with its drop.
        if drop_table
            && ty == "TRIGGER"
            && opt(row, 3) == Some(owner.clone())
            && opt(row, 4) == Some(name.clone())
        {
            continue;
        }
        let tie = match ty.as_str() {
            "TABLE" | "TYPE" if kind == "TYPE" && !rename => Tie::Blocks,
            _ => Tie::Breaks,
        };
        let name = match (ty.as_str(), opt(row, 3), opt(row, 4)) {
            ("TRIGGER", Some(table_owner), Some(table)) => {
                format!("{}.{} on {table_owner}.{table}", text(row, 1), text(row, 2))
            }
            _ => format!("{}.{}", text(row, 1), text(row, 2)),
        };
        found.push(Dependent {
            kind: ty.to_lowercase(),
            name,
            tie,
        });
    }
    if drop_table {
        found.extend(keys.iter().map(|row| Dependent {
            kind: "foreign key".into(),
            name: format!("{} on {}.{}", text(row, 0), text(row, 1), text(row, 2)),
            tie: if cascade { Tie::Dropped } else { Tie::Blocks },
        }));
    }
    found.extend(synonyms.iter().map(|row| Dependent {
        kind: "synonym".into(),
        name: format!("{}.{}", text(row, 0), text(row, 1)),
        tie: Tie::Breaks,
    }));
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
    fn types_are_written_as_oracle_writes_them() {
        let ty = |values: &[Option<&str>]| type_text(&row(values), 0);
        let n = None;
        assert_eq!(
            ty(&[Some("NUMBER"), n, Some("22"), Some("10"), Some("2"), n, n]),
            "NUMBER(10,2)"
        );
        assert_eq!(
            ty(&[Some("NUMBER"), n, Some("22"), Some("19"), Some("0"), n, n]),
            "NUMBER(19)"
        );
        assert_eq!(ty(&[Some("NUMBER"), n, Some("22"), n, n, n, n]), "NUMBER");
        assert_eq!(
            ty(&[Some("NUMBER"), n, Some("22"), n, Some("0"), n, n]),
            "NUMBER(*,0)"
        );
        assert_eq!(
            ty(&[Some("FLOAT"), n, Some("22"), Some("126"), n, n, n]),
            "FLOAT(126)"
        );
        assert_eq!(
            ty(&[
                Some("VARCHAR2"),
                n,
                Some("200"),
                n,
                n,
                Some("50"),
                Some("C")
            ]),
            "VARCHAR2(50 CHAR)"
        );
        assert_eq!(
            ty(&[Some("CHAR"), n, Some("5"), n, n, Some("5"), Some("B")]),
            "CHAR(5 BYTE)"
        );
        assert_eq!(
            ty(&[
                Some("NVARCHAR2"),
                n,
                Some("100"),
                n,
                n,
                Some("50"),
                Some("C")
            ]),
            "NVARCHAR2(50)"
        );
        assert_eq!(ty(&[Some("RAW"), n, Some("16"), n, n, n, n]), "RAW(16)");
        assert_eq!(
            ty(&[Some("ADDRESS"), Some("SHOP"), n, n, n, n, n]),
            "SHOP.ADDRESS"
        );
        assert_eq!(
            ty(&[Some("Mixed"), Some("SHOP"), n, n, n, n, n]),
            "SHOP.\"Mixed\""
        );
        assert_eq!(kind("NUMBER(19)"), TypeKind::Integer);
        assert_eq!(kind("NUMBER(*,0)"), TypeKind::Integer);
        assert_eq!(kind("NUMBER(10,2)"), TypeKind::Decimal);
        assert_eq!(kind("NUMBER"), TypeKind::Decimal);
        assert_eq!(
            kind("TIMESTAMP(6) WITH LOCAL TIME ZONE"),
            TypeKind::DateTimeTz
        );
        assert_eq!(kind("VARCHAR2(320 BYTE) DOMAIN SHOP.EMAIL"), TypeKind::Text);
        assert_eq!(kind("SHOP.ADDRESS"), TypeKind::Other);
    }
}
