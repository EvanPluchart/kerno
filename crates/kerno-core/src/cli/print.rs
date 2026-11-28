//! How the command line prints what [`super::run`] answers: aligned text
//! for a person, JSON for a program. Rows go through the exporter the app
//! copies and exports with, so a value prints as "Copy as" gives it, NULL
//! distinct from an empty string in every format.

use std::io::{self, Write};

use serde_json::{Value, json};

use super::args::Format;
use super::run::{ConnectionSummary, LeftOut, Rows, SchemaAnswer};
use crate::dialect::{Dialect, hex};
use crate::environment::{self, EnvironmentDef};
use crate::export::{DelimitedOptions, ExportFormat, Exporter};
use crate::result::TypeKind;
use crate::schema::RelationKind;

/// Columns padded to their widest cell, two spaces apart.
// ponytail: widths count chars, so wide (East Asian) characters and
// combining marks misalign a column; measure display width if people read
// such data in the table format.
fn aligned(out: &mut dyn Write, header: &[&str], rows: &[Vec<String>]) -> io::Result<()> {
    let mut widths: Vec<usize> = header.iter().map(|name| name.chars().count()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |out: &mut dyn Write, cells: &mut dyn Iterator<Item = &str>| {
        let mut text = String::new();
        for (index, (cell, width)) in cells.zip(&widths).enumerate() {
            if index > 0 {
                text.push_str("  ");
            }
            text.push_str(cell);
            if index + 1 < widths.len() {
                text.extend(std::iter::repeat_n(' ', width - cell.chars().count()));
            }
        }
        writeln!(out, "{}", text.trim_end())
    };
    line(out, &mut header.iter().copied())?;
    for row in rows {
        line(out, &mut row.iter().map(String::as_str))?;
    }
    Ok(())
}

/// `kerno connections`.
pub fn connections(
    out: &mut dyn Write,
    list: &[ConnectionSummary],
    environments: &[EnvironmentDef],
    json: bool,
) -> io::Result<()> {
    if json {
        return writeln!(out, "{}", to_json(&list));
    }
    if list.is_empty() {
        return writeln!(out, "No saved connections.");
    }
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|connection| {
            let place = match (&connection.file, &connection.host, connection.port) {
                (Some(file), _, _) => file.clone(),
                (None, Some(host), Some(port)) => format!("{host}:{port}"),
                _ => String::new(),
            };
            vec![
                connection.name.clone(),
                connection.engine.label().to_string(),
                place,
                connection.database.clone().unwrap_or_default(),
                connection.user.clone().unwrap_or_default(),
                environment::environment(environments, &connection.environment)
                    .name
                    .clone(),
                if connection.read_only {
                    "read-only"
                } else {
                    ""
                }
                .to_string(),
                connection.folder.clone().unwrap_or_default(),
                connection.id.clone(),
            ]
        })
        .collect();
    let header = [
        "NAME",
        "ENGINE",
        "SERVER OR FILE",
        "DATABASE",
        "USER",
        "ENVIRONMENT",
        "",
        "FOLDER",
        "ID",
    ];
    aligned(out, &header, &rows)
}

fn to_json(value: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into())
}

fn kind_name(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "table",
        RelationKind::PartitionedTable => "partitioned table",
        RelationKind::ForeignTable => "foreign table",
        RelationKind::View => "view",
        RelationKind::MaterializedView => "materialized view",
    }
}

/// `kerno schema`, at the level it answered.
pub fn schema(out: &mut dyn Write, answer: &SchemaAnswer, json: bool) -> io::Result<()> {
    match answer {
        SchemaAnswer::Databases { default, databases } => {
            let is_default = |name: &str| default.as_deref() == Some(name);
            if json {
                let list: Vec<Value> = (databases.iter())
                    .map(|database| {
                        json!({
                            "name": database.name,
                            "default": is_default(&database.name),
                            "system": database.is_system,
                            "size_bytes": database.size_bytes,
                            "comment": database.comment,
                        })
                    })
                    .collect();
                return writeln!(out, "{}", to_json(&json!({ "databases": list })));
            }
            let rows: Vec<Vec<String>> = (databases.iter())
                .map(|database| {
                    let mut notes = Vec::new();
                    if is_default(&database.name) {
                        notes.push("default");
                    }
                    if database.is_system {
                        notes.push("system");
                    }
                    vec![database.name.clone(), notes.join(", ")]
                })
                .collect();
            aligned(out, &["DATABASE", ""], &rows)
        }
        SchemaAnswer::Schemas { database, schemas } => {
            if json {
                let list: Vec<Value> = (schemas.iter())
                    .map(|schema| {
                        json!({
                            "name": schema.name,
                            "owner": schema.owner,
                            "system": schema.is_system,
                            "comment": schema.comment,
                        })
                    })
                    .collect();
                let answer = json!({ "database": database, "schemas": list });
                return writeln!(out, "{}", to_json(&answer));
            }
            let rows: Vec<Vec<String>> = (schemas.iter())
                .map(|schema| {
                    vec![
                        schema.name.clone(),
                        schema.owner.clone().unwrap_or_default(),
                        if schema.is_system { "system" } else { "" }.to_string(),
                    ]
                })
                .collect();
            aligned(out, &["SCHEMA", "OWNER", ""], &rows)
        }
        SchemaAnswer::Relations { schema, relations } => {
            if json {
                let list: Vec<Value> = (relations.iter())
                    .map(|relation| {
                        json!({
                            "name": relation.name,
                            "kind": kind_name(relation.kind),
                            "row_estimate": relation.row_estimate,
                            "comment": relation.comment,
                        })
                    })
                    .collect();
                let answer = json!({ "schema": schema, "relations": list });
                return writeln!(out, "{}", to_json(&answer));
            }
            if relations.is_empty() {
                return writeln!(out, "No tables or views in “{schema}”.");
            }
            let rows: Vec<Vec<String>> = (relations.iter())
                .map(|relation| {
                    vec![
                        relation.name.clone(),
                        kind_name(relation.kind).to_string(),
                        (relation.row_estimate)
                            .map(|rows| format!("~{rows}"))
                            .unwrap_or_default(),
                    ]
                })
                .collect();
            aligned(out, &["NAME", "KIND", "ROWS"], &rows)
        }
        SchemaAnswer::Table { table, structure } => {
            let foreign: Vec<&str> = (structure.foreign_keys.iter())
                .flat_map(|key| key.columns.iter().map(String::as_str))
                .collect();
            let key = |column: &crate::schema::ColumnInfo| match (
                column.primary_key_position,
                foreign.contains(&column.name.as_str()),
            ) {
                (Some(_), _) => Some("primary"),
                (None, true) => Some("foreign"),
                (None, false) => None,
            };
            if json {
                let columns: Vec<Value> = (structure.columns.iter())
                    .map(|column| {
                        json!({
                            "name": column.name,
                            "type": column.data_type,
                            "nullable": column.nullable,
                            "default": column.default,
                            "key": key(column),
                            "comment": column.comment,
                        })
                    })
                    .collect();
                let indexes: Vec<Value> = (structure.indexes.iter())
                    .map(|index| {
                        json!({
                            "name": index.name,
                            "columns": index.columns,
                            "unique": index.unique,
                            "primary": index.primary,
                        })
                    })
                    .collect();
                let foreign_keys: Vec<Value> = (structure.foreign_keys.iter())
                    .map(|key| {
                        json!({
                            "name": key.name,
                            "columns": key.columns,
                            "references": {
                                "schema": key.referenced_table.schema,
                                "table": key.referenced_table.name,
                                "columns": key.referenced_columns,
                            },
                        })
                    })
                    .collect();
                let answer = json!({
                    "schema": table.schema,
                    "table": table.name,
                    "comment": structure.comment,
                    "columns": columns,
                    "indexes": indexes,
                    "foreign_keys": foreign_keys,
                });
                return writeln!(out, "{}", to_json(&answer));
            }
            writeln!(out, "{}.{}", table.schema, table.name)?;
            let columns: Vec<Vec<String>> = (structure.columns.iter())
                .map(|column| {
                    vec![
                        column.name.clone(),
                        column.data_type.clone(),
                        if column.nullable { "null" } else { "not null" }.to_string(),
                        column.default.clone().unwrap_or_default(),
                        key(column).unwrap_or_default().to_string(),
                    ]
                })
                .collect();
            writeln!(out)?;
            aligned(
                out,
                &["COLUMN", "TYPE", "NULLABLE", "DEFAULT", "KEY"],
                &columns,
            )?;
            if !structure.indexes.is_empty() {
                let indexes: Vec<Vec<String>> = (structure.indexes.iter())
                    .map(|index| {
                        let what = match (index.primary, index.unique) {
                            (true, _) => "primary",
                            (false, true) => "unique",
                            (false, false) => "",
                        };
                        vec![
                            index.name.clone(),
                            index.columns.join(", "),
                            what.to_string(),
                        ]
                    })
                    .collect();
                writeln!(out)?;
                aligned(out, &["INDEX", "COLUMNS", ""], &indexes)?;
            }
            if !structure.foreign_keys.is_empty() {
                let keys: Vec<Vec<String>> = (structure.foreign_keys.iter())
                    .map(|key| {
                        vec![
                            key.name.clone(),
                            key.columns.join(", "),
                            format!(
                                "{}.{} ({})",
                                key.referenced_table.schema,
                                key.referenced_table.name,
                                key.referenced_columns.join(", ")
                            ),
                        ]
                    })
                    .collect();
                writeln!(out)?;
                aligned(out, &["FOREIGN KEY", "COLUMNS", "REFERENCES"], &keys)?;
            }
            Ok(())
        }
    }
}

/// The kept rows, one slice of cells each.
fn kept<'a>(rows: &'a Rows) -> impl Iterator<Item = Vec<Option<&'a [u8]>>> + 'a {
    let columns = rows.columns.len();
    (rows.batches.iter())
        .flat_map(move |batch| {
            (0..batch.row_count())
                .map(move |row| (0..columns).map(|column| batch.cell(row, column)).collect())
        })
        .take(rows.kept as usize)
}

/// The rows of `kerno query` in `format`. A statement without a result set
/// prints nothing but in JSON and the table, which say how many rows it
/// changed.
pub fn rows(
    out: &mut dyn Write,
    rows: &Rows,
    format: Format,
    dialect: &dyn Dialect,
    null_text: &str,
) -> io::Result<()> {
    let to_io = |error: crate::Error| io::Error::other(error.to_string());
    let export = |out: &mut dyn Write, format: ExportFormat| {
        let mut exporter = Exporter::new(out, format, &rows.columns, dialect);
        for row in kept(rows) {
            exporter.write_row(&row).map_err(to_io)?;
        }
        exporter.finish().map(|_| ()).map_err(to_io)
    };
    let has_result = !rows.columns.is_empty();
    match format {
        Format::Json => {
            let columns: Vec<Value> = (rows.columns.iter())
                .map(|column| json!({ "name": column.name, "type": column.type_name }))
                .collect();
            write!(out, "{{\"columns\":{},\"rows\":", Value::from(columns))?;
            export(&mut *out, ExportFormat::JsonArray)?;
            let (truncated, left_out) = match rows.left_out {
                None | Some(LeftOut::Nothing) => (false, Some(0)),
                Some(LeftOut::Counted(count)) => (true, Some(count)),
                Some(LeftOut::More) => (true, None),
            };
            let notices: Vec<Value> = (rows.notices.iter())
                .map(|notice| json!({ "severity": notice.severity, "message": notice.message }))
                .collect();
            let tail = json!({
                "row_count": rows.kept,
                "truncated": truncated,
                "rows_left_out": left_out,
                "rows_affected": rows.rows_affected,
                "notices": notices,
            });
            // The envelope's other fields, after the rows.
            let tail = tail.to_string();
            writeln!(out, ",{}", &tail[1..])
        }
        _ if !has_result && format == Format::Table => match rows.rows_affected {
            Some(1) => writeln!(out, "1 row affected."),
            Some(count) => writeln!(out, "{count} rows affected."),
            None => writeln!(out, "Done."),
        },
        _ if !has_result => Ok(()),
        Format::NdJson => export(out, ExportFormat::NdJson),
        Format::Csv => export(out, ExportFormat::Delimited(DelimitedOptions::csv())),
        Format::Tsv => export(out, ExportFormat::Delimited(DelimitedOptions::tsv())),
        Format::Table => {
            let header: Vec<&str> = rows
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect();
            let text = |cell: Option<&[u8]>, kind: TypeKind| match cell {
                None => null_text.to_string(),
                Some(bytes) if kind == TypeKind::Binary => format!("\\x{}", hex(bytes)),
                // One line a row: a break or a tab shows as its escape.
                Some(bytes) => String::from_utf8_lossy(bytes)
                    .replace('\r', "\\r")
                    .replace('\n', "\\n")
                    .replace('\t', "\\t"),
            };
            let table: Vec<Vec<String>> = kept(rows)
                .map(|row| {
                    (row.into_iter().zip(rows.columns.iter()))
                        .map(|(cell, column)| text(cell, column.kind))
                        .collect()
                })
                .collect();
            aligned(out, &header, &table)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::{BatchBuilder, Column};
    use std::sync::Arc;

    fn sample(left_out: LeftOut) -> Rows {
        let mut builder = BatchBuilder::new(2);
        builder.push_text("1");
        builder.push_null();
        builder.push_text("2");
        builder.push_text("");
        builder.push_text("3");
        builder.push_text("x");
        Rows {
            columns: Arc::from(vec![
                Column::new("id", "int4", TypeKind::Integer),
                Column::new("note", "text", TypeKind::Text),
            ]),
            batches: vec![builder.finish()],
            kept: 2,
            left_out: Some(left_out),
            rows_affected: Some(3),
            notices: Vec::new(),
        }
    }

    fn printed(rows: &Rows, format: Format) -> String {
        let mut out = Vec::new();
        let dialect = crate::dialect::test_support::AnsiDialect;
        super::rows(&mut out, rows, format, &dialect, "NULL").unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn null_and_empty_differ_in_every_format() {
        let rows = sample(LeftOut::More);
        assert_eq!(printed(&rows, Format::Csv), "id,note\r\n1,\r\n2,\"\"\r\n");
        assert_eq!(printed(&rows, Format::Tsv), "id\tnote\n1\t\n2\t\"\"\n");
        assert_eq!(
            printed(&rows, Format::NdJson),
            "{\"id\":1,\"note\":null}\n{\"id\":2,\"note\":\"\"}\n"
        );
        assert_eq!(printed(&rows, Format::Table), "id  note\n1   NULL\n2\n");
        let json: Value = serde_json::from_str(&printed(&rows, Format::Json)).unwrap();
        assert_eq!(
            json["rows"],
            json!([{"id": 1, "note": null}, {"id": 2, "note": ""}])
        );
        assert_eq!(json["truncated"], json!(true));
        assert_eq!(json["rows_left_out"], Value::Null);
        assert_eq!(json["row_count"], json!(2));
        assert_eq!(json["columns"][0], json!({"name": "id", "type": "int4"}));
    }

    #[test]
    fn json_counts_what_a_write_left_out() {
        let json: Value =
            serde_json::from_str(&printed(&sample(LeftOut::Counted(1)), Format::Json)).unwrap();
        assert_eq!(json["rows_left_out"], json!(1));
        let all: Value =
            serde_json::from_str(&printed(&sample(LeftOut::Nothing), Format::Json)).unwrap();
        assert_eq!(all["truncated"], json!(false));
    }

    #[test]
    fn a_statement_without_rows_says_what_it_changed() {
        let rows = Rows {
            rows_affected: Some(3),
            left_out: Some(LeftOut::Nothing),
            ..Rows::default()
        };
        assert_eq!(printed(&rows, Format::Table), "3 rows affected.\n");
        assert_eq!(printed(&rows, Format::Csv), "");
        let json: Value = serde_json::from_str(&printed(&rows, Format::Json)).unwrap();
        assert_eq!(json["rows"], json!([]));
        assert_eq!(json["rows_affected"], json!(3));
    }
}
