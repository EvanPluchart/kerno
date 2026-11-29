//! Rebuilding `CREATE` statements (K88, part S3). SQL Server has no `SHOW
//! CREATE`: views, routines and triggers are their source as the server
//! keeps it (`sys.sql_modules.definition`, DBeaver Community's
//! `SQLServerUtils.extractSource`), and a table is scripted from the catalog,
//! complete enough that its script run on an empty database reads back as
//! the same structure: columns (identity, computed, collation, defaults
//! with their constraints' names), keys, checks, foreign keys, indexes with
//! their included columns and filters, comments, then its triggers, each in
//! a batch of its own after a `GO` (a trigger must start its batch). Not
//! scripted: partitioning, compression, filegroups, `WITH NOCHECK`, sparse,
//! masked and temporal columns (ponytail: add each when a table has one).

use kerno_core::dialect::Dialect;
use kerno_core::schema::{ColumnGeneration, ConstraintKind, ObjectRef, RelationKind, TableRef};
use kerno_core::{DbError, Error, Result};

use crate::dialect::MssqlDialect;
use crate::introspect::{self, Table, db, flag, lit, number, opt, text, type_text};
use crate::session::MssqlSession;

const D: MssqlDialect = MssqlDialect;

pub(crate) async fn ddl(session: &MssqlSession, object: &ObjectRef) -> Result<String> {
    match object {
        ObjectRef::Relation(table, RelationKind::View | RelationKind::MaterializedView) => {
            view(session, table).await
        }
        ObjectRef::Relation(table, _) => {
            let read = introspect::read_table(session, table).await?;
            Ok(table_script(table, &read))
        }
        ObjectRef::Routine { schema, name, .. } => {
            module_source(session, schema, name, "routine").await
        }
        ObjectRef::Trigger { table, name } => {
            module_source(session, &table.schema, name, "trigger").await
        }
        ObjectRef::Sequence(sequence) => self::sequence(session, sequence).await,
        ObjectRef::Type(ty) => user_type(session, ty).await,
        ObjectRef::Index { table, name } => {
            let read = introspect::read_table(session, table).await?;
            let structure = &read.structure;
            let index = (structure.indexes.iter())
                .find(|index| &index.name == name)
                .ok_or_else(|| introspect::not_found(&format!("index “{name}”")))?;
            if index.backs_constraint
                && let Some(constraint) = structure.constraints.iter().find(|c| &c.name == name)
            {
                return Ok(format!(
                    "ALTER TABLE {} ADD CONSTRAINT {} {};",
                    D.table_name(table),
                    D.quote_ident(name),
                    constraint.definition
                ));
            }
            index
                .definition
                .clone()
                .map(|sql| format!("{sql};"))
                .ok_or_else(|| {
                    Error::Unsupported(format!("scripting a {} index", index.method.to_lowercase()))
                })
        }
        ObjectRef::Schema(name) => {
            let db = db(session)?;
            let rows = &session
                .catalog(&format!(
                    "SELECT p.name FROM {db}.sys.schemas s \
                     JOIN {db}.sys.database_principals p ON p.principal_id = s.principal_id \
                     WHERE s.name = {}",
                    lit(name)
                ))
                .await?[0];
            let owner = rows
                .first()
                .map(|row| text(row, 0))
                .ok_or_else(|| introspect::not_found(&format!("schema “{name}”")))?;
            Ok(format!(
                "CREATE SCHEMA {} AUTHORIZATION {};",
                D.quote_ident(name),
                D.quote_ident(&owner)
            ))
        }
        ObjectRef::Database(name) => {
            let rows = &session
                .catalog(&format!(
                    "SELECT collation_name FROM sys.databases WHERE name = {}",
                    lit(name)
                ))
                .await?[0];
            let row = rows
                .first()
                .ok_or_else(|| introspect::not_found(&format!("database “{name}”")))?;
            let collation = opt(row, 0)
                .map(|collation| format!(" COLLATE {collation}"))
                .unwrap_or_default();
            Ok(format!(
                "CREATE DATABASE {}{collation};",
                D.quote_ident(name)
            ))
        }
        ObjectRef::Event(_) => Err(Error::Unsupported("scheduled events".into())),
    }
}

/// The source of a view, routine or trigger, as the server keeps it.
async fn module_source(
    session: &MssqlSession,
    schema: &str,
    name: &str,
    what: &str,
) -> Result<String> {
    let db = db(session)?;
    let rows = &session
        .catalog(&format!(
            "SELECT m.definition, o.type FROM {db}.sys.objects o \
             JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
             LEFT JOIN {db}.sys.sql_modules m ON m.object_id = o.object_id \
             WHERE s.name = {} AND o.name = {}",
            lit(schema),
            lit(name)
        ))
        .await?[0];
    let row = rows
        .first()
        .ok_or_else(|| introspect::not_found(&format!("{what} “{schema}.{name}”")))?;
    match opt(row, 0) {
        Some(source) => Ok(source.trim().to_string()),
        // CLR routines have no T-SQL; encrypted modules give none.
        None => Err(Error::Db(Box::new(DbError::message(format!(
            "SQL Server gives no source for {what} “{schema}.{name}”: it is a CLR {what}, or \
             it was created WITH ENCRYPTION"
        ))))),
    }
}

/// A view's source, then, for an indexed view, its indexes after a `GO`
/// (its source must be alone in its batch), then its comments.
async fn view(session: &MssqlSession, view: &TableRef) -> Result<String> {
    let source = module_source(session, &view.schema, &view.name, "view").await?;
    let read = introspect::read_table(session, view).await?;
    let mut after: Vec<String> = (read.structure.indexes.iter())
        .filter_map(|index| index.definition.clone())
        .map(|sql| format!("{sql};"))
        .collect();
    after.extend(comments(view, "VIEW", &read));
    if after.is_empty() {
        return Ok(source);
    }
    Ok(format!("{source}\nGO\n{}", after.join("\n")))
}

/// The extended properties `MS_Description` of an object and its columns.
fn comments(table: &TableRef, level: &str, read: &Table) -> Vec<String> {
    let add = |comment: &str, column: Option<&str>| {
        let mut sql = format!(
            "EXEC sys.sp_addextendedproperty N'MS_Description', {}, N'SCHEMA', {}, N'{level}', {}",
            lit(comment),
            lit(&table.schema),
            lit(&table.name)
        );
        if let Some(column) = column {
            sql.push_str(&format!(", N'COLUMN', {}", lit(column)));
        }
        sql.push(';');
        sql
    };
    let mut statements: Vec<String> = read
        .structure
        .comment
        .iter()
        .map(|c| add(c, None))
        .collect();
    statements.extend(
        (read.structure.columns.iter())
            .filter_map(|column| Some(add(column.comment.as_deref()?, Some(&column.name)))),
    );
    statements
}

/// A table's script from what [`introspect::read_table`] read.
pub(crate) fn table_script(table: &TableRef, read: &Table) -> String {
    let structure = &read.structure;
    let mut items: Vec<String> = Vec::new();
    for (column, extra) in structure.columns.iter().zip(&read.columns) {
        let mut sql = D.quote_ident(&column.name);
        match &column.generation {
            Some(ColumnGeneration::Stored(expression)) => {
                sql.push_str(&format!(" AS {expression} PERSISTED"));
                if !column.nullable {
                    sql.push_str(" NOT NULL");
                }
                items.push(sql);
                continue;
            }
            Some(ColumnGeneration::Virtual(expression)) => {
                items.push(format!("{sql} AS {expression}"));
                continue;
            }
            _ => {}
        }
        sql.push_str(&format!(" {}", column.data_type));
        if let Some(collation) = &column.collation {
            sql.push_str(&format!(" COLLATE {collation}"));
        }
        if let Some((seed, increment)) = &extra.identity {
            sql.push_str(&format!(" IDENTITY({seed}, {increment})"));
        }
        sql.push_str(if column.nullable {
            " NULL"
        } else {
            " NOT NULL"
        });
        if let Some(default) = &column.default {
            if let Some(name) = &extra.default_name {
                sql.push_str(&format!(" CONSTRAINT {}", D.quote_ident(name)));
            }
            sql.push_str(&format!(" DEFAULT {default}"));
        }
        items.push(sql);
    }
    // Keys first, then checks, as the catalog lists them.
    let mut constraints: Vec<_> = structure.constraints.iter().collect();
    constraints.sort_by_key(|c| (c.kind == ConstraintKind::Check, c.name.clone()));
    items.extend(constraints.iter().map(|constraint| {
        format!(
            "CONSTRAINT {} {}",
            D.quote_ident(&constraint.name),
            constraint.definition
        )
    }));
    items.extend(structure.foreign_keys.iter().map(|key| {
        let list = |names: &[String]| {
            (names.iter())
                .map(|name| D.quote_ident(name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {} ON UPDATE {}",
            D.quote_ident(&key.name),
            list(&key.columns),
            D.table_name(&key.referenced_table),
            list(&key.referenced_columns),
            key.on_delete,
            key.on_update
        )
    }));
    let mut statements = vec![format!(
        "CREATE TABLE {} (\n    {}\n);",
        D.table_name(table),
        items.join(",\n    ")
    )];
    statements.extend(
        (structure.indexes.iter())
            .filter(|index| !index.backs_constraint)
            .filter_map(|index| Some(format!("{};", index.definition.as_ref()?))),
    );
    statements.extend(comments(table, "TABLE", read));
    let mut script = statements.join("\n");
    for trigger in &structure.triggers {
        script.push_str(&format!("\nGO\n{}", trigger.action.trim()));
        if !trigger.enabled {
            script.push_str(&format!(
                "\nGO\nDISABLE TRIGGER {}.{} ON {};",
                D.quote_ident(&table.schema),
                D.quote_ident(&trigger.name),
                D.table_name(table)
            ));
        }
    }
    script
}

async fn sequence(session: &MssqlSession, sequence: &TableRef) -> Result<String> {
    let db = db(session)?;
    let rows = &session
        .catalog(&format!(
            "SELECT t.name, ts.name, t.is_user_defined, t.max_length, sq.precision, sq.scale, \
                    CAST(sq.start_value AS nvarchar(64)), CAST(sq.increment AS nvarchar(64)), \
                    CAST(sq.minimum_value AS nvarchar(64)), CAST(sq.maximum_value AS nvarchar(64)), \
                    sq.is_cycling, sq.is_cached, sq.cache_size \
             FROM {db}.sys.sequences sq JOIN {db}.sys.schemas s ON s.schema_id = sq.schema_id \
             JOIN {db}.sys.types t ON t.user_type_id = sq.user_type_id \
             JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
             WHERE s.name = {} AND sq.name = {}",
            lit(&sequence.schema),
            lit(&sequence.name)
        ))
        .await?[0];
    let row = rows.first().ok_or_else(|| {
        introspect::not_found(&format!("sequence “{}.{}”", sequence.schema, sequence.name))
    })?;
    let cache = match (flag(row, 11), number(row, 12)) {
        (false, _) => " NO CACHE".to_string(),
        (true, Some(size)) => format!(" CACHE {size}"),
        (true, None) => " CACHE".to_string(),
    };
    Ok(format!(
        "CREATE SEQUENCE {} AS {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {}{}{cache};",
        D.table_name(sequence),
        type_text(row, 0),
        text(row, 6),
        text(row, 7),
        text(row, 8),
        text(row, 9),
        if flag(row, 10) { " CYCLE" } else { " NO CYCLE" }
    ))
}

/// An alias type (`CREATE TYPE … FROM`) or a table type (`AS TABLE`, its
/// columns with their types and NULL).
async fn user_type(session: &MssqlSession, ty: &TableRef) -> Result<String> {
    let db = db(session)?;
    let results = session
        .catalog(&format!(
            "DECLARE @type int = (SELECT t.user_type_id FROM {db}.sys.types t \
               JOIN {db}.sys.schemas s ON s.schema_id = t.schema_id \
               WHERE s.name = {} AND t.name = {} AND t.is_user_defined = 1); \
             SELECT b.name, N'sys', 0, t.max_length, t.precision, t.scale, t.is_nullable, \
                    t.is_table_type, t.is_assembly_type \
             FROM {db}.sys.types t LEFT JOIN {db}.sys.types b ON b.user_type_id = t.system_type_id \
             WHERE t.user_type_id = @type; \
             SELECT c.name, t.name, ts.name, t.is_user_defined, c.max_length, c.precision, \
                    c.scale, c.is_nullable \
             FROM {db}.sys.table_types tt \
             JOIN {db}.sys.columns c ON c.object_id = tt.type_table_object_id \
             JOIN {db}.sys.types t ON t.user_type_id = c.user_type_id \
             JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
             WHERE tt.user_type_id = @type ORDER BY c.column_id",
            lit(&ty.schema),
            lit(&ty.name)
        ))
        .await?;
    let (Some(row), Some(columns)) = (results.first().and_then(|r| r.first()), results.get(1))
    else {
        return Err(introspect::not_found(&format!(
            "type “{}.{}”",
            ty.schema, ty.name
        )));
    };
    if flag(row, 8) {
        return Err(Error::Unsupported("scripting a CLR type".into()));
    }
    if flag(row, 7) {
        let columns: Vec<String> = columns
            .iter()
            .map(|column| {
                format!(
                    "{} {}{}",
                    D.quote_ident(&text(column, 0)),
                    type_text(column, 1),
                    if flag(column, 7) {
                        " NULL"
                    } else {
                        " NOT NULL"
                    }
                )
            })
            .collect();
        return Ok(format!(
            "CREATE TYPE {} AS TABLE (\n    {}\n);",
            D.table_name(ty),
            columns.join(",\n    ")
        ));
    }
    Ok(format!(
        "CREATE TYPE {} FROM {}{};",
        D.table_name(ty),
        type_text(row, 0),
        if flag(row, 6) { " NULL" } else { " NOT NULL" }
    ))
}
