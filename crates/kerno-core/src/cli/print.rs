//! How the command line prints what [`super::run`] answers: aligned text
//! for a person, JSON for a program. Rows go through the exporter the app
//! copies and exports with, so a value prints as "Copy as" gives it, NULL
//! distinct from an empty string in every format.
//!
//! Nothing a value, a name or a server message holds reaches a terminal
//! raw: the text formats and every message on stderr show control
//! characters, DEL, C1 controls and the bidirectional controls as escapes
//! ([`for_terminal`]), so a cell cannot move the cursor, retitle the window,
//! write the clipboard or hide text from whoever reads. JSON keeps every
//! value exact, those characters written as `\u` escapes ([`json_safe`]).
//! CSV is data and stays exact, byte for byte.

use std::io::{self, Write};

use serde_json::{Value, json};

use super::args::Format;
use super::run::{ConnectionSummary, LeftOut, Rows, SchemaAnswer};
use crate::dialect::{Dialect, hex};
use crate::environment::{self, EnvironmentDef};
use crate::export::{DelimitedOptions, ExportFormat, Exporter};
use crate::result::TypeKind;
use crate::schema::RelationKind;

/// Whether `c` is one a terminal acts on rather than shows: a C0 control,
/// DEL, a C1 control, a bidirectional control or the line and paragraph
/// separators.
fn is_control(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{61c}' | '\u{200e}' | '\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// `text` for a person's terminal: every [`is_control`] character written
/// as `\xNN` (below U+0100) or `\u{NNNN}`; `\r`, and `\n` and `\t` unless
/// `lines` keeps them, as those escapes.
pub(super) fn for_terminal(text: &str, lines: bool) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(is_control) {
        return text.into();
    }
    let mut shown = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\n' | '\t' if lines => shown.push(c),
            '\n' => shown.push_str("\\n"),
            '\t' => shown.push_str("\\t"),
            '\r' => shown.push_str("\\r"),
            c if is_control(c) && (c as u32) < 0x100 => {
                shown.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if is_control(c) => shown.push_str(&format!("\\u{{{:04x}}}", c as u32)),
            c => shown.push(c),
        }
    }
    shown.into()
}

/// JSON text with DEL, the C1 and bidirectional controls and U+2028/2029
/// written as `\uNNNN`: the same value, nothing a terminal acts on. The
/// writers already escape every control below U+0020, and these
/// characters can only stand inside a string, where the escape means them.
pub(super) fn json_safe(json: &str) -> std::borrow::Cow<'_, str> {
    // Below U+0020 only the layout's own breaks remain: values are escaped.
    let escaped = |c: char| is_control(c) && c >= '\u{7f}';
    if !json.chars().any(escaped) {
        return json.into();
    }
    let mut safe = String::with_capacity(json.len() + 8);
    for c in json.chars() {
        match escaped(c) {
            true => safe.push_str(&format!("\\u{:04x}", c as u32)),
            false => safe.push(c),
        }
    }
    safe.into()
}

/// How a printed text reaches its reader.
#[derive(Clone, Copy)]
enum Shown {
    /// As it is (CSV).
    Exact,
    /// JSON, through [`json_safe`].
    Json,
    /// Text for a person, through [`for_terminal`] (lines kept).
    Terminal,
}

/// Writes what `print` wrote, shown as `shown` says.
fn emit(
    out: &mut dyn Write,
    shown: Shown,
    print: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let mut written = Vec::new();
    print(&mut written)?;
    let text = String::from_utf8_lossy(&written);
    match shown {
        Shown::Exact => out.write_all(&written),
        Shown::Json => out.write_all(json_safe(&text).as_bytes()),
        Shown::Terminal => out.write_all(for_terminal(&text, true).as_bytes()),
    }
}

/// Columns padded to their widest cell, two spaces apart, every cell on one
/// line ([`for_terminal`]).
// ponytail: widths count chars, so wide (East Asian) characters and
// combining marks misalign a column; measure display width if people read
// such data in the table format.
fn aligned(out: &mut dyn Write, header: &[&str], rows: &[Vec<String>]) -> io::Result<()> {
    let header: Vec<String> = (header.iter())
        .map(|name| for_terminal(name, false).into_owned())
        .collect();
    let rows: Vec<Vec<String>> = (rows.iter())
        .map(|row| {
            (row.iter())
                .map(|cell| for_terminal(cell, false).into_owned())
                .collect()
        })
        .collect();
    let mut widths: Vec<usize> = header.iter().map(|name| name.chars().count()).collect();
    for row in &rows {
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
    line(out, &mut header.iter().map(String::as_str))?;
    for row in &rows {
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
    let shown = if json { Shown::Json } else { Shown::Terminal };
    emit(out, shown, |out| {
        connections_into(out, list, environments, json)
    })
}

fn connections_into(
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

/// `kerno tasks` (K91).
pub fn tasks(
    out: &mut dyn Write,
    list: &[super::tasks::TaskSummary],
    json: bool,
) -> io::Result<()> {
    let shown = if json { Shown::Json } else { Shown::Terminal };
    emit(out, shown, |out| {
        if json {
            return writeln!(out, "{}", to_json(&list));
        }
        if list.is_empty() {
            return writeln!(out, "No saved tasks.");
        }
        let rows: Vec<Vec<String>> = list
            .iter()
            .map(|task| {
                vec![
                    task.name.clone(),
                    task.kind.replace('_', " "),
                    (task.connection.clone())
                        .unwrap_or_else(|| format!("(gone: {})", task.connection_id)),
                    task.database.clone().unwrap_or_default(),
                    if task.writes { "writes" } else { "" }.to_string(),
                    task.last_run.clone().unwrap_or_default(),
                    task.last_status.unwrap_or_default().to_string(),
                ]
            })
            .collect();
        aligned(
            out,
            &[
                "NAME",
                "KIND",
                "CONNECTION",
                "DATABASE",
                "WRITES",
                "LAST RUN",
                "STATUS",
            ],
            &rows,
        )
    })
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
    let shown = if json { Shown::Json } else { Shown::Terminal };
    emit(out, shown, |out| schema_into(out, answer, json))
}

fn schema_into(out: &mut dyn Write, answer: &SchemaAnswer, json: bool) -> io::Result<()> {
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
            // One line, whatever the names hold (a break would forge a row).
            writeln!(
                out,
                "{}.{}",
                for_terminal(&table.schema, false),
                for_terminal(&table.name, false)
            )?;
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
pub(super) fn kept<'a>(rows: &'a Rows) -> impl Iterator<Item = Vec<Option<&'a [u8]>>> + 'a {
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
    let shown = match format {
        Format::Csv => Shown::Exact,
        Format::Json | Format::NdJson => Shown::Json,
        Format::Table | Format::Tsv => Shown::Terminal,
    };
    emit(out, shown, |out| {
        rows_into(out, rows, format, dialect, null_text)
    })
}

fn rows_into(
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
                "rows_changed": rows.rows_changed,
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
                // One line a row: `aligned` shows a break or a tab as its escape.
                Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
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
            rows_changed: Some(3),
            notices: Vec::new(),
            too_big: false,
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

    /// Values that would act on a terminal: clear the screen, retitle the
    /// window, a NUL, a DEL, a C1 CSI, a right-to-left override, a line
    /// separator.
    const HOSTILE: &str = "a\u{1b}[2Jb\u{1b}]0;title\u{7}c\u{0}d\u{7f}e\u{9b}f\u{202e}g\u{2028}h";

    fn hostile() -> Rows {
        let mut builder = BatchBuilder::new(1);
        builder.push_text(HOSTILE);
        Rows {
            columns: Arc::from(vec![Column::new("x\u{1b}[31m", "text", TypeKind::Text)]),
            batches: vec![builder.finish()],
            kept: 1,
            left_out: Some(LeftOut::Nothing),
            rows_affected: Some(1),
            rows_changed: None,
            notices: Vec::new(),
            too_big: false,
        }
    }

    #[test]
    fn nothing_reaches_a_terminal_raw() {
        let raw = |text: &str| {
            text.chars()
                .any(|c| is_control(c) && c != '\n' && c != '\t')
        };
        let rows = hostile();
        for format in [Format::Table, Format::Tsv, Format::Json, Format::NdJson] {
            let out = printed(&rows, format);
            assert!(!raw(&out), "{format:?}: {out:?}");
        }
        assert_eq!(
            printed(&rows, Format::Table),
            "x\\x1b[31m\na\\x1b[2Jb\\x1b]0;title\\x07c\\x00d\\x7fe\\x9bf\\u{202e}g\\u{2028}h\n"
        );
        // JSON keeps the value: read back, it is the same text.
        let json: Value = serde_json::from_str(&printed(&rows, Format::Json)).unwrap();
        assert_eq!(json["rows"][0]["x\u{1b}[31m"], HOSTILE);
        assert_eq!(json["columns"][0]["name"], "x\u{1b}[31m");
        let line: Value = serde_json::from_str(printed(&rows, Format::NdJson).trim()).unwrap();
        assert_eq!(line["x\u{1b}[31m"], HOSTILE);
        // CSV is data: exact.
        assert!(printed(&rows, Format::Csv).contains(HOSTILE));
        // A message keeps its own lines and tabs, nothing else.
        assert_eq!(
            for_terminal("one\ntwo\tthree\r\u{1b}[2J", true),
            "one\ntwo\tthree\\r\\x1b[2J"
        );
        assert_eq!(for_terminal("plain", false), "plain");
    }

    /// A table's name holding a break or an escape cannot forge a line of
    /// `kerno schema --table` (the header line included).
    #[test]
    fn a_table_s_names_print_on_their_own_line() {
        let table = crate::schema::TableRef::new("s\u{1b}[2J", "t\nCOLUMN  fake");
        let structure = crate::schema::TableStructure::default();
        let answer = SchemaAnswer::Table { table, structure };
        let mut out = Vec::new();
        schema(&mut out, &answer, false).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out.lines().next(),
            Some("s\\x1b[2J.t\\nCOLUMN  fake"),
            "{out:?}"
        );
    }

    #[test]
    fn json_counts_what_a_write_left_out() {
        let json: Value =
            serde_json::from_str(&printed(&sample(LeftOut::Counted(1)), Format::Json)).unwrap();
        assert_eq!(json["rows_left_out"], json!(1));
        assert_eq!(json["rows_changed"], json!(3));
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
