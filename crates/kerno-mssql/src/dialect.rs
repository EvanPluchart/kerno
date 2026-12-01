//! What T-SQL writes differently (K88: part S1's core, part S3's literals,
//! plans, DDL and edits). Checked against DBeaver Community's
//! `SQLServerTableColumnManager`, `SQLServerBaseTableManager` and
//! `SQLServerUtils.getCommentProcedureName` (Apache-2.0): renames through
//! `sp_rename`, comments through the extended property `MS_Description`.

use kerno_core::dialect::{
    DatabaseOptions, Dialect, IsolationLevel, column_list, default_literal, hex,
};
use kerno_core::plan::Plan;
use kerno_core::result::TypeKind;
use kerno_core::schema::{ColumnInfo, ObjectRef, RelationKind, RoutineKind, TableRef};
use kerno_core::sql::edits::CellValue;
use kerno_core::sql::{LexRules, TokenKind, lex};
use kerno_core::table_draft::{
    ColumnDraft, ForeignKeyDraft, IndexDraft, TableChange, TableDraft, present,
};
use kerno_core::{Engine, Error, Result};

use crate::plan;

/// SQL Server's dialect.
#[derive(Debug, Clone, Copy, Default)]
pub struct MssqlDialect;

/// A module's source names the module: `sp_rename` changes the name in the
/// catalog and leaves `sys.sql_modules` as it was, so the source would then
/// create the old name again (Microsoft: "Renaming a stored procedure,
/// function, view, or trigger won't change the name of the corresponding
/// object in the definition column").
pub const MODULE_RENAME: &str = "SQL Server does not rename a view, routine or trigger in its own \
     source: drop it and create it again under the new name.";

/// Why a schema is not renamed: T-SQL has no statement for it.
pub const SCHEMA_RENAME: &str = "SQL Server cannot rename a schema: create the new one and move \
     the objects with ALTER SCHEMA … TRANSFER";

/// The date and time types T-SQL converts text to with a style.
const TEMPORAL: [&str; 6] = [
    "date",
    "time",
    "datetime",
    "datetime2",
    "smalldatetime",
    "datetimeoffset",
];

impl MssqlDialect {
    /// `EXEC sp_rename N'<what>', N'<new>', N'<kind>'`: the new name is taken
    /// as it is, brackets and all, so it is a string, never quoted.
    fn sp_rename(&self, what: &str, new_name: &str, kind: &str) -> String {
        format!(
            "EXEC sp_rename {}, {}, N'{kind}'",
            self.quote_string(what),
            self.quote_string(new_name)
        )
    }

    /// The arguments that name a table (or view) and, with `column`, one of
    /// its columns, to the extended-property procedures.
    fn property_target(&self, table: &TableRef, level: &str, column: Option<&str>) -> String {
        let mut target = format!(
            "N'SCHEMA', {}, N'{level}', {}",
            self.quote_string(&table.schema),
            self.quote_string(&table.name)
        );
        if let Some(column) = column {
            target.push_str(&format!(", N'COLUMN', {}", self.quote_string(column)));
        }
        target
    }

    /// Sets or removes (`None`) the comment of a table or a column: SQL
    /// Server keeps it as the extended property `MS_Description`, added,
    /// updated or dropped by name. One statement, whether it is there or not.
    fn comment_sql(
        &self,
        table: &TableRef,
        column: Option<&str>,
        comment: &Option<String>,
    ) -> String {
        let target = self.property_target(table, "TABLE", column);
        let (level2, name2) = match column {
            Some(column) => ("N'COLUMN'".to_string(), self.quote_string(column)),
            None => ("NULL".into(), "NULL".into()),
        };
        let exists = format!(
            "IF EXISTS (SELECT 1 FROM sys.fn_listextendedproperty(N'MS_Description', N'SCHEMA', \
             {}, N'TABLE', {}, {level2}, {name2}))",
            self.quote_string(&table.schema),
            self.quote_string(&table.name)
        );
        match present(comment) {
            Some(text) => {
                let text = self.quote_string(text);
                format!(
                    "{exists} EXEC sys.sp_updateextendedproperty N'MS_Description', {text}, \
                     {target} ELSE EXEC sys.sp_addextendedproperty N'MS_Description', {text}, \
                     {target}"
                )
            }
            None => {
                format!("{exists} EXEC sys.sp_dropextendedproperty N'MS_Description', {target}")
            }
        }
    }

    /// Drops the default of `column`, whatever the server named it (SQL
    /// Server keeps a default as a constraint, and refuses to change or drop
    /// a column that has one: 5074); nothing when it has none.
    fn drop_default_sql(&self, table: &TableRef, column: &str) -> String {
        let name = self.table_name(table);
        format!(
            "DECLARE @drop nvarchar(max) = (SELECT {} + QUOTENAME(d.name) \
             FROM sys.default_constraints d JOIN sys.columns c \
             ON c.object_id = d.parent_object_id AND c.column_id = d.parent_column_id \
             WHERE d.parent_object_id = OBJECT_ID({}) AND c.name = {}) EXEC (@drop)",
            self.quote_string(&format!("ALTER TABLE {name} DROP CONSTRAINT ")),
            self.quote_string(&name),
            self.quote_string(column)
        )
    }

    /// `[name] type [IDENTITY(1, 1)] [DEFAULT e] NULL|NOT NULL`. Identity
    /// columns always number their rows: T-SQL writes into one only under
    /// `SET IDENTITY_INSERT`.
    fn column_sql(&self, column: &ColumnDraft) -> String {
        let mut sql = format!(
            "{} {}",
            self.quote_ident(&column.name),
            column.data_type.trim()
        );
        if column.auto_increment.is_on() {
            sql.push_str(" IDENTITY(1, 1)");
        } else if let Some(default) = present(&column.default) {
            sql.push_str(&format!(" DEFAULT {default}"));
        }
        sql.push_str(if column.nullable {
            " NULL"
        } else {
            " NOT NULL"
        });
        sql
    }

    /// A foreign key's clause; T-SQL has no `RESTRICT` (its `NO ACTION`
    /// refuses the change just the same).
    fn foreign_key_sql(&self, key: &ForeignKeyDraft) -> Result<String> {
        for action in [&key.on_update, &key.on_delete] {
            if action.trim().eq_ignore_ascii_case("RESTRICT") {
                return Err(Error::Unsupported(
                    "SQL Server has no RESTRICT: NO ACTION refuses the change the same way".into(),
                ));
            }
        }
        Ok(kerno_core::dialect::foreign_key_sql(self, key))
    }

    fn create_index_sql(&self, table: &TableRef, index: &IndexDraft) -> String {
        format!(
            "CREATE {}INDEX {} ON {} {}",
            if index.unique { "UNIQUE " } else { "" },
            self.quote_ident(&index.name),
            self.table_name(table),
            column_list(self, &index.columns)
        )
    }
}

/// A `money` or `smallmoney` column, which tiberius reads as a float.
fn is_money(column: &ColumnInfo) -> bool {
    let data_type = column.data_type.trim();
    data_type.eq_ignore_ascii_case("money") || data_type.eq_ignore_ascii_case("smallmoney")
}

/// A cell the driver shows rounded (`≈` and a float: a money value past
/// about 5.5·10¹¹, which several stored values give, D-156): not a value.
fn rounded<'a>(value: &'a CellValue, column: &ColumnInfo) -> Option<&'a str> {
    match value {
        CellValue::Text(text) if column.kind.is_numeric() && text.trim().starts_with('≈') => {
            Some(text.trim())
        }
        _ => None,
    }
}

/// The type a temporal text is converted to for `column`: its own when it
/// is a system type (a `datetime` key compared with a wider type would not
/// match: SQL Server 2016 compares `datetime` at its full 1/300 s), its
/// kind's widest otherwise (an alias type).
/// `text` with its trailing UTC offset written `+hh:mm`: `+01` and `+0130`
/// become `+01:00` and `+01:30`; anything else is kept as it is.
fn full_offset(text: &str) -> String {
    let text = text.trim();
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let sign = |at: usize| matches!(bytes[at], b'+' | b'-');
    let n = bytes.len();
    // A time before it: `…:ss+01`, `…ss.fff+0130`, `… +01`.
    let after_time =
        |at: usize| at > 0 && (bytes[at - 1].is_ascii_digit() || bytes[at - 1] == b' ');
    if n >= 3 && sign(n - 3) && digits(n - 2..n) && after_time(n - 3) && text.contains(':') {
        return format!("{text}:00");
    }
    if n >= 5 && sign(n - 5) && digits(n - 4..n) && after_time(n - 5) && text.contains(':') {
        return format!("{}:{}", &text[..n - 2], &text[n - 2..]);
    }
    text.to_string()
}

fn temporal_type(column: &ColumnInfo) -> String {
    let data_type = column.data_type.trim();
    let base = data_type.split('(').next().unwrap_or_default().trim();
    if TEMPORAL.contains(&base.to_ascii_lowercase().as_str()) {
        return data_type.to_string();
    }
    match column.kind {
        TypeKind::Date => "date",
        TypeKind::Time => "time(7)",
        TypeKind::DateTimeTz => "datetimeoffset(7)",
        _ => "datetime2(7)",
    }
    .into()
}

impl Dialect for MssqlDialect {
    fn engine(&self) -> Engine {
        Engine::SqlServer
    }

    fn has_schemas(&self) -> bool {
        true
    }

    fn lex_rules(&self) -> LexRules {
        LexRules::MSSQL
    }

    /// `[name]`, a `]` doubled inside: brackets quote whatever
    /// `QUOTED_IDENTIFIER` says.
    fn quote_ident(&self, ident: &str) -> String {
        format!("[{}]", ident.replace(']', "]]"))
    }

    /// `N'…'`: a national string keeps every character, whatever the
    /// database's collation.
    fn quote_string(&self, text: &str) -> String {
        format!("N'{}'", text.replace('\'', "''"))
    }

    fn quote_bytes(&self, bytes: &[u8]) -> String {
        format!("0x{}", hex(bytes))
    }

    /// The types an import creates. `nvarchar(max)` holds any text and
    /// JSON (SQL Server 2016 has no JSON type), but cannot be a key or
    /// indexed.
    fn type_for(&self, kind: TypeKind) -> &'static str {
        match kind {
            TypeKind::Integer => "bigint",
            TypeKind::Float => "float",
            TypeKind::Decimal => "decimal(38, 10)",
            TypeKind::Boolean => "bit",
            TypeKind::Binary => "varbinary(max)",
            TypeKind::Date => "date",
            TypeKind::Time => "time",
            TypeKind::DateTime => "datetime2",
            TypeKind::DateTimeTz => "datetimeoffset",
            TypeKind::Uuid => "uniqueidentifier",
            _ => "nvarchar(max)",
        }
    }

    /// `OFFSET … FETCH`, which needs an `ORDER BY`: see [`Dialect::paged`].
    fn limit_offset(&self, limit: u64, offset: u64) -> String {
        format!("OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
    }

    /// `OFFSET … FETCH` (SQL Server 2012 and later), after an `ORDER BY
    /// (SELECT NULL)` when the statement has no order of its own: the rows
    /// then come in no given order, as a `LIMIT` without one does elsewhere.
    fn paged(&self, select: &str, ordered: bool, limit: u64, offset: u64) -> String {
        let order = if ordered {
            ""
        } else {
            "ORDER BY (SELECT NULL) "
        };
        format!("{select}{order}{}", self.limit_offset(limit, offset))
    }

    /// The plan is a setting of the session, which SQL Server wants alone in
    /// its batch (`SHOWPLAN_XML`, error 1067): the session runs this text as
    /// the setting on, the statement, the setting off (see
    /// [`crate::plan::reading`]). `SHOWPLAN_XML` compiles the statement and
    /// runs nothing; `STATISTICS XML` runs it and adds what it really did.
    fn explain(&self, sql: &str, analyze: bool) -> String {
        format!("{}\n{sql}", plan::prefix(analyze))
    }

    /// The XML either setting gave: actual numbers are there when the
    /// statement ran, whatever `analyze` says.
    fn parse_plan(&self, output: &str, _analyze: bool) -> Result<Plan> {
        plan::parse(output)
    }

    /// SQL Server has no read-only session: `ApplicationIntent=ReadOnly`
    /// only routes to a readable secondary. Kerno's own refusal of writes is
    /// all there is (K88, D-154).
    fn read_only_session_sql(&self) -> Option<&'static str> {
        None
    }

    /// T-SQL runs a procedure with `EXEC`, its arguments without brackets.
    fn procedure_call_sql(&self, routine: &str, values: &str) -> String {
        match values {
            "" => format!("EXEC {routine};\n"),
            values => format!("EXEC {routine} {values};\n"),
        }
    }

    /// A scalar function's value; a table-valued one's rows (the catalog
    /// says it returns `TABLE`), which T-SQL reads only with `FROM`.
    fn function_call_sql(&self, routine: &str, values: &str, returns: Option<&str>) -> String {
        match returns {
            Some(returns) if returns.eq_ignore_ascii_case("TABLE") => {
                format!("SELECT * FROM {routine}({values});\n")
            }
            _ => format!("SELECT {routine}({values});\n"),
        }
    }

    fn create_template_sql(&self, what: &str, name: &str, on: &str) -> Option<String> {
        Some(match what {
            "function" => format!(
                "CREATE FUNCTION {name}(@value int)\nRETURNS int\nAS\nBEGIN\n    RETURN @value;\nEND;\n"
            ),
            "procedure" => {
                format!("CREATE PROCEDURE {name}\nAS\nBEGIN\n    SET NOCOUNT ON;\nEND;\n")
            }
            "trigger" => format!(
                "CREATE TRIGGER {name}\nON {on}\nAFTER INSERT, UPDATE\nAS\nBEGIN\n    SET NOCOUNT ON;\nEND;\n"
            ),
            _ => return None,
        })
    }

    /// No session schema in T-SQL: the default schema is the user's.
    fn schema_path_sql(&self, _schema: &str) -> Option<String> {
        None
    }

    /// An indexed view stays a view (D-157).
    fn has_materialized_views(&self) -> bool {
        false
    }

    fn has_synonyms(&self) -> bool {
        true
    }

    /// T-SQL drops one object at a time (D-157).
    fn drops_with_cascade(&self) -> bool {
        false
    }

    /// `SHOWPLAN_XML` compiles and runs nothing: tried with `EXEC`, dynamic
    /// SQL, `KILL`, `BACKUP`, `DBCC`, `TRUNCATE`, DDL (D-160).
    fn estimated_plan_runs_nothing(&self) -> bool {
        true
    }

    /// tiberius-ng decodes a batch's `INFO` tokens and drops them (D-154).
    fn unshown_messages(&self) -> Option<&'static str> {
        Some(
            "SQL Server's PRINT messages (and RAISERROR below severity 11) are not shown yet: \
             the driver Kerno uses does not pass them on.",
        )
    }

    /// The login's rights in the session's database (D-158): a fixed server
    /// or database role that writes, a database permission that writes or
    /// runs code, or a grant on one of its objects to the user or one of its
    /// roles (`major_id > 0`: the `public` role's grants on system objects
    /// are reads), or the right to act as another user or login (`EXECUTE
    /// AS` then writes with that one's rights: seen on the test server,
    /// D-160). Not seen: a right through a certificate, what a procedure
    /// owned by another user does, and other databases (read in the
    /// session's only).
    fn write_rights_sql(&self) -> Option<&'static str> {
        Some(
            "SELECT CASE \
             WHEN IS_SRVROLEMEMBER(N'sysadmin') = 1 THEN N'is a member of sysadmin' \
             WHEN HAS_PERMS_BY_NAME(NULL, NULL, N'CONTROL SERVER') = 1 \
               THEN N'has CONTROL SERVER' \
             WHEN IS_ROLEMEMBER(N'db_owner') = 1 THEN N'is a member of db_owner' \
             WHEN IS_ROLEMEMBER(N'db_datawriter') = 1 THEN N'is a member of db_datawriter' \
             WHEN IS_ROLEMEMBER(N'db_ddladmin') = 1 THEN N'is a member of db_ddladmin' \
             WHEN EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, N'DATABASE') \
               WHERE permission_name IN (N'INSERT', N'UPDATE', N'DELETE', N'EXECUTE', \
                 N'ALTER', N'CONTROL', N'CREATE TABLE', N'CREATE PROCEDURE', \
                 N'CREATE FUNCTION', N'CREATE VIEW', N'ALTER ANY SCHEMA')) \
               THEN N'may write in this database' \
             WHEN EXISTS (SELECT 1 FROM sys.database_permissions p \
               WHERE p.state IN ('G', 'W') AND p.major_id > 0 \
                 AND p.permission_name IN (N'INSERT', N'UPDATE', N'DELETE', N'EXECUTE', \
                   N'ALTER', N'CONTROL', N'TAKE OWNERSHIP') \
                 AND IS_MEMBER(USER_NAME(p.grantee_principal_id)) = 1) \
               THEN N'may write to some of its objects' \
             WHEN EXISTS (SELECT 1 FROM sys.database_permissions p \
               WHERE p.state IN ('G', 'W') AND p.permission_name = N'IMPERSONATE' \
                 AND IS_MEMBER(USER_NAME(p.grantee_principal_id)) = 1) \
             OR EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, N'SERVER') \
               WHERE permission_name = N'IMPERSONATE ANY LOGIN') \
             OR EXISTS (SELECT 1 FROM sys.server_permissions p \
               WHERE p.state IN ('G', 'W') AND p.permission_name = N'IMPERSONATE' \
                 AND (p.grantee_principal_id = SUSER_ID() \
                   OR IS_SRVROLEMEMBER(SUSER_NAME(p.grantee_principal_id)) = 1)) \
               THEN N'may act as another user (IMPERSONATE)' \
             ELSE N'none' END",
        )
    }

    /// The rows of the heap or clustered index: what `sys.partitions` keeps,
    /// counted by the server as it writes.
    fn estimated_rows_sql(&self, table: &TableRef) -> String {
        format!(
            "SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = OBJECT_ID({}) \
             AND p.index_id IN (0, 1)",
            self.quote_string(&self.table_name(table))
        )
    }

    fn cast_to_text(&self, expr: &str) -> String {
        format!("CAST({expr} AS nvarchar(max))")
    }

    /// T-SQL has no `TRUE`: a `bit` is `1` or `0`. Dates and times are
    /// converted with style 121 (`yyyy-mm-dd hh:mi:ss.fff`, the form the
    /// driver reads them in), which no `SET DATEFORMAT` or `SET LANGUAGE`
    /// changes: a plain string would be read in the session's date order.
    fn literal(&self, value: &CellValue, column: &ColumnInfo) -> String {
        // ponytail: `literal` cannot fail, so a rounded cell becomes a
        // statement the server refuses with these words; pending edits
        // refuse it before anything runs (`unwritable`).
        if let Some(text) = rounded(value, column) {
            return format!(
                "CAST({} AS int)",
                self.quote_string(&format!(
                    "Kerno does not match the rounded value {text} of column {}",
                    column.name
                ))
            );
        }
        let CellValue::Text(text) = value else {
            return default_literal(self, value, column);
        };
        let is = |spellings: &[&str]| {
            spellings
                .iter()
                .any(|s| text.trim().eq_ignore_ascii_case(s))
        };
        match column.kind {
            TypeKind::Boolean if is(&["1", "t", "true"]) => "1".into(),
            TypeKind::Boolean if is(&["0", "f", "false"]) => "0".into(),
            TypeKind::Date | TypeKind::Time | TypeKind::DateTime => {
                format!(
                    "CONVERT({}, {}, 121)",
                    temporal_type(column),
                    self.quote_string(text)
                )
            }
            // Style 121 reads an offset as `+hh:mm` only: `+01` (PostgreSQL's
            // way, and test data's) fails to convert (241, D-158).
            TypeKind::DateTimeTz => format!(
                "CONVERT({}, {}, 121)",
                temporal_type(column),
                self.quote_string(&full_offset(text))
            ),
            _ => default_literal(self, value, column),
        }
    }

    /// The driver shows a money value past about 5.5·10¹¹ rounded (`≈`).
    fn unwritable(&self, value: &CellValue, column: &ColumnInfo) -> Option<String> {
        let text = rounded(value, column)?;
        Some(format!(
            "The value {text} of column “{}” is shown rounded: SQL Server's driver reads money \
             this large as a float, which several stored values give, so Kerno cannot write or \
             match it exactly. The table's data view reads money exactly: edit it there.",
            column.name
        ))
    }

    /// A `sql_variant` keeps the base type each value was stored with; a
    /// literal is `nvarchar`, which a filter compares in another family
    /// (`N'42'` finds no `int` 42) and an edit stores as such (D-160, D-170).
    fn opaque_values(&self, type_name: &str) -> Option<&'static str> {
        type_name
            .trim()
            .eq_ignore_ascii_case("sql_variant")
            .then_some(
                "A sql_variant value keeps its own type (int, datetime2, varbinary…), which Kerno \
             would change to nvarchar by writing it as text: write it in a query with CAST, such \
             as CAST(42 AS int). Set NULL works: NULL has no type.",
            )
    }

    /// `money` as `decimal(19, 4)`, which the driver reads exactly
    /// (tiberius gives money as a float).
    fn select_column(&self, column: &ColumnInfo) -> Option<String> {
        is_money(column).then(|| {
            format!(
                "CONVERT(decimal(19, 4), {})",
                self.quote_ident(&column.name)
            )
        })
    }

    /// `sp_rename` for tables, sequences, types and indexes; `ALTER
    /// DATABASE … MODIFY NAME` for a database. Modules are refused (see
    /// [`MODULE_RENAME`]), and so are schemas, which T-SQL cannot rename.
    fn rename_sql(&self, object: &ObjectRef, new_name: &str) -> Result<String> {
        match object {
            ObjectRef::Relation(_, RelationKind::View | RelationKind::MaterializedView)
            | ObjectRef::Trigger { .. }
            | ObjectRef::Routine { .. } => Err(Error::Unsupported(MODULE_RENAME.into())),
            ObjectRef::Relation(table, _) | ObjectRef::Sequence(table) => {
                Ok(self.sp_rename(&self.table_name(table), new_name, "OBJECT"))
            }
            ObjectRef::Type(ty) => {
                Ok(self.sp_rename(&self.table_name(ty), new_name, "USERDATATYPE"))
            }
            ObjectRef::Index { table, name } => Ok(self.sp_rename(
                &format!("{}.{}", self.table_name(table), self.quote_ident(name)),
                new_name,
                "INDEX",
            )),
            ObjectRef::Database(name) => Ok(format!(
                "ALTER DATABASE {} MODIFY NAME = {}",
                self.quote_ident(name),
                self.quote_ident(new_name)
            )),
            ObjectRef::Schema(_) => Err(Error::Unsupported(SCHEMA_RENAME.into())),
            ObjectRef::Event(_) => Err(Error::Unsupported("scheduled events".into())),
        }
    }

    fn drop_sql(&self, object: &ObjectRef) -> Result<String> {
        let qualified = |schema: &str, name: &str| {
            format!("{}.{}", self.quote_ident(schema), self.quote_ident(name))
        };
        Ok(match object {
            ObjectRef::Relation(table, kind) => format!(
                "DROP {} {}",
                if kind.is_table() { "TABLE" } else { "VIEW" },
                self.table_name(table)
            ),
            // No argument list: T-SQL has no overloading.
            ObjectRef::Routine {
                schema, name, kind, ..
            } => format!(
                "DROP {} {}",
                match kind {
                    RoutineKind::Procedure => "PROCEDURE",
                    RoutineKind::Aggregate => "AGGREGATE",
                    RoutineKind::Function | RoutineKind::Window => "FUNCTION",
                },
                qualified(schema, name)
            ),
            ObjectRef::Sequence(sequence) => format!("DROP SEQUENCE {}", self.table_name(sequence)),
            ObjectRef::Type(ty) => format!("DROP TYPE {}", self.table_name(ty)),
            ObjectRef::Trigger { table, name } => {
                format!("DROP TRIGGER {}", qualified(&table.schema, name))
            }
            ObjectRef::Index { table, name } => format!(
                "DROP INDEX {} ON {}",
                self.quote_ident(name),
                self.table_name(table)
            ),
            ObjectRef::Schema(name) => format!("DROP SCHEMA {}", self.quote_ident(name)),
            ObjectRef::Database(name) => format!("DROP DATABASE {}", self.quote_ident(name)),
            ObjectRef::Event(_) => return Err(Error::Unsupported("scheduled events".into())),
        })
    }

    /// `KILL`, which ends the session and rolls its transaction back. The id
    /// is a number or nothing is written.
    fn terminate_session_sql(&self, id: &str) -> Result<String> {
        let spid: u16 = id.trim().parse().map_err(|_| {
            Error::Config(format!("“{}” is not a SQL Server session id", id.trim()))
        })?;
        Ok(format!("KILL {spid}"))
    }

    fn cancel_session_sql(&self, _id: &str) -> Result<String> {
        Err(Error::Unsupported(
            "SQL Server cannot stop another session's statement without ending the session: \
             terminate it instead"
                .into(),
        ))
    }

    /// `COLLATE` is the one option a new database takes here.
    fn create_database_with_sql(&self, name: &str, options: &DatabaseOptions) -> Result<String> {
        let collation = options.collation.clone();
        let rest = DatabaseOptions {
            collation: None,
            ..options.clone()
        };
        if rest != DatabaseOptions::default() {
            return Err(Error::Unsupported(
                "SQL Server takes only a collation when creating a database here".into(),
            ));
        }
        let mut sql = format!("CREATE DATABASE {}", self.quote_ident(name));
        if let Some(collation) = present(&collation) {
            // A collation is a name, not a string: only its own characters.
            if !collation
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(Error::Config(format!(
                    "“{collation}” is not a collation name"
                )));
            }
            sql.push_str(&format!(" COLLATE {collation}"));
        }
        Ok(sql)
    }

    fn database_options_sql(&self) -> Option<&'static str> {
        Some("SELECT N'collation', name, NULL FROM sys.fn_helpcollations() ORDER BY name")
    }

    /// From `sys.objects`, in the session's database: what SSMS's
    /// Properties page shows first.
    fn properties_sql(&self, table: &TableRef, _kind: RelationKind) -> Option<String> {
        Some(format!(
            "\
SELECT o.type_desc AS [Kind],
       p.name AS [Owner],
       (SELECT SUM(x.rows) FROM sys.partitions x
        WHERE x.object_id = o.object_id AND x.index_id IN (0, 1)) AS [Estimated rows],
       (SELECT SUM(a.total_pages) * 8192 FROM sys.partitions x
        JOIN sys.allocation_units a
          ON a.container_id = CASE WHEN a.type = 2 THEN x.partition_id ELSE x.hobt_id END
        WHERE x.object_id = o.object_id) AS [Size],
       CASE WHEN EXISTS (SELECT 1 FROM sys.indexes i WHERE i.object_id = o.object_id
                         AND i.index_id = 0) THEN 1 ELSE 0 END AS [Heap],
       OBJECTPROPERTY(o.object_id, 'IsSchemaBound') AS [Schema bound],
       o.create_date AS [Created],
       o.modify_date AS [Changed],
       (SELECT CAST(e.value AS nvarchar(max)) FROM sys.extended_properties e
        WHERE e.class = 1 AND e.major_id = o.object_id AND e.minor_id = 0
          AND e.name = N'MS_Description') AS [Comment]
FROM sys.objects o
JOIN sys.schemas s ON s.schema_id = o.schema_id
LEFT JOIN sys.database_principals p ON p.principal_id = COALESCE(o.principal_id, s.principal_id)
WHERE s.name = {} AND o.name = {} AND o.type IN ('U', 'V')",
            self.quote_string(&table.schema),
            self.quote_string(&table.name)
        ))
    }

    fn database_properties_sql(&self, database: &str) -> Option<String> {
        Some(format!(
            "\
SELECT SUSER_SNAME(d.owner_sid) AS [Owner],
       d.collation_name AS [Collation],
       d.compatibility_level AS [Compatibility level],
       d.recovery_model_desc AS [Recovery model],
       d.state_desc AS [State],
       d.is_read_only AS [Read only],
       d.snapshot_isolation_state_desc AS [Snapshot isolation],
       d.is_read_committed_snapshot_on AS [Read committed snapshot],
       d.create_date AS [Created]
FROM sys.databases d
WHERE d.name = {}",
            self.quote_string(database)
        ))
    }

    /// In the session's database.
    fn schema_properties_sql(&self, schema: &str) -> Option<String> {
        Some(format!(
            "\
SELECT p.name AS [Owner],
       (SELECT COUNT(*) FROM sys.tables t WHERE t.schema_id = s.schema_id) AS [Tables],
       (SELECT COUNT(*) FROM sys.views v WHERE v.schema_id = s.schema_id) AS [Views],
       (SELECT COUNT(*) FROM sys.objects o WHERE o.schema_id = s.schema_id
        AND o.type IN ('P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT', 'AF')) AS [Routines],
       (SELECT CAST(e.value AS nvarchar(max)) FROM sys.extended_properties e
        WHERE e.class = 3 AND e.major_id = s.schema_id AND e.minor_id = 0
          AND e.name = N'MS_Description') AS [Comment]
FROM sys.schemas s
LEFT JOIN sys.database_principals p ON p.principal_id = s.principal_id
WHERE s.name = {}",
            self.quote_string(schema)
        ))
    }

    /// `CREATE OR ALTER` (SQL Server 2016 SP1) in place of the `CREATE` that
    /// starts the edited source of a view, routine or trigger: one
    /// statement, which keeps the object's permissions. An indexed view
    /// loses its indexes when altered: its DDL creates them again after the
    /// view's own `GO`.
    fn replace_source_sql(&self, object: &ObjectRef, ddl: &str) -> Result<String> {
        match object {
            ObjectRef::Relation(_, RelationKind::View)
            | ObjectRef::Routine { .. }
            | ObjectRef::Trigger { .. } => {}
            _ => {
                return Err(Error::Unsupported(
                    "editing the source of this kind of object".into(),
                ));
            }
        }
        let tokens = lex(ddl, LexRules::MSSQL);
        let mut words = tokens.iter().filter(|t| t.kind == TokenKind::Word);
        let Some(create) = words.next() else {
            return Ok(ddl.to_string());
        };
        let word = |token: Option<&kerno_core::sql::Token>| {
            token.map(|t| ddl[t.range.clone()].to_ascii_uppercase())
        };
        if !ddl[create.range.clone()].eq_ignore_ascii_case("CREATE") {
            return Ok(ddl.to_string());
        }
        if word(words.next()).as_deref() == Some("OR") {
            return Ok(ddl.to_string());
        }
        Ok(format!(
            "{}CREATE OR ALTER{}",
            &ddl[..create.range.start],
            &ddl[create.range.end..]
        ))
    }

    /// `CREATE TABLE` with its key and foreign keys, then its indexes, then
    /// its comments as extended properties.
    fn create_table_sql(&self, draft: &TableDraft) -> Result<Vec<String>> {
        let table = &draft.table;
        let mut items: Vec<String> = draft.columns.iter().map(|c| self.column_sql(c)).collect();
        if !draft.primary_key.is_empty() {
            items.push(format!(
                "PRIMARY KEY {}",
                column_list(self, &draft.primary_key)
            ));
        }
        for key in &draft.foreign_keys {
            items.push(self.foreign_key_sql(key)?);
        }
        let mut statements = vec![format!(
            "CREATE TABLE {} (\n    {}\n)",
            self.table_name(table),
            items.join(",\n    ")
        )];
        statements.extend(
            draft
                .indexes
                .iter()
                .map(|i| self.create_index_sql(table, i)),
        );
        if present(&draft.comment).is_some() {
            statements.push(self.comment_sql(table, None, &draft.comment));
        }
        for column in draft
            .columns
            .iter()
            .filter(|c| present(&c.comment).is_some())
        {
            statements.push(self.comment_sql(table, Some(&column.name), &column.comment));
        }
        Ok(statements)
    }

    /// One statement per action, in order. A column's type and NULL are
    /// restated together (`ALTER COLUMN` resets what it does not say); its
    /// default is dropped by the name the server gave it, and dropped and
    /// added again around a type change, which a default blocks. Identity
    /// cannot be turned on or off on a column, nor columns moved.
    fn alter_table_sql(&self, table: &TableRef, changes: &[TableChange]) -> Result<Vec<String>> {
        let name = self.table_name(table);
        let alter = |action: String| format!("ALTER TABLE {name} {action}");
        let q = |ident: &str| self.quote_ident(ident);
        let mut statements = Vec::new();
        for change in changes {
            match change {
                TableChange::RenameTable { to } => {
                    statements.push(self.sp_rename(&name, to, "OBJECT"));
                }
                TableChange::SetTableComment(comment) => {
                    statements.push(self.comment_sql(table, None, comment));
                }
                TableChange::DropForeignKey(key) | TableChange::DropPrimaryKey(key) => {
                    statements.push(alter(format!("DROP CONSTRAINT {}", q(key))));
                }
                TableChange::DropIndex(index) => {
                    statements.push(self.drop_sql(&ObjectRef::Index {
                        table: table.clone(),
                        name: index.clone(),
                    })?)
                }
                TableChange::DropColumn(column) => {
                    statements.push(self.drop_default_sql(table, column));
                    statements.push(alter(format!("DROP COLUMN {}", q(column))));
                }
                TableChange::RenameColumn { from, to } => {
                    statements.push(self.sp_rename(&format!("{name}.{}", q(from)), to, "COLUMN"))
                }
                TableChange::AddColumn(column) => {
                    statements.push(alter(format!("ADD {}", self.column_sql(column))));
                    if present(&column.comment).is_some() {
                        statements.push(self.comment_sql(
                            table,
                            Some(&column.name),
                            &column.comment,
                        ));
                    }
                }
                TableChange::AlterColumn {
                    name: column,
                    from,
                    to,
                } => {
                    let was = ColumnDraft::from(from);
                    if was.auto_increment.is_on() != to.auto_increment.is_on() {
                        return Err(Error::Unsupported(
                            "SQL Server cannot turn identity on or off for an existing column: \
                             add a new column instead"
                                .into(),
                        ));
                    }
                    let retyped = !was
                        .data_type
                        .trim()
                        .eq_ignore_ascii_case(to.data_type.trim());
                    let default_changed = present(&was.default) != present(&to.default);
                    let had_default = present(&was.default).is_some();
                    let drop_default = had_default && (default_changed || retyped);
                    if drop_default {
                        statements.push(self.drop_default_sql(table, column));
                    }
                    if retyped || was.nullable != to.nullable {
                        statements.push(alter(format!(
                            "ALTER COLUMN {} {}{}",
                            q(column),
                            to.data_type.trim(),
                            if to.nullable { " NULL" } else { " NOT NULL" }
                        )));
                    }
                    if let Some(default) = present(&to.default)
                        && (drop_default || default_changed)
                    {
                        statements.push(alter(format!("ADD DEFAULT {default} FOR {}", q(column))));
                    }
                    if present(&was.comment) != present(&to.comment) {
                        statements.push(self.comment_sql(table, Some(column), &to.comment));
                    }
                }
                TableChange::AddPrimaryKey(columns) => statements.push(alter(format!(
                    "ADD PRIMARY KEY {}",
                    column_list(self, columns)
                ))),
                TableChange::AddIndex(index) => {
                    statements.push(self.create_index_sql(table, index));
                }
                TableChange::AddForeignKey(key) => {
                    statements.push(alter(format!("ADD {}", self.foreign_key_sql(key)?)));
                }
                TableChange::MoveColumn { .. } => {
                    return Err(Error::Unsupported(
                        "SQL Server cannot move a column: its position is fixed when the column \
                         is created. Recreate the table, or use a view, to change the order."
                            .into(),
                    ));
                }
            }
        }
        Ok(statements)
    }

    /// Session-wide in T-SQL: the session's next transactions.
    fn set_isolation_sql(&self, level: IsolationLevel) -> String {
        format!("SET TRANSACTION ISOLATION LEVEL {}", level.sql())
    }

    /// The session's own row of `sys.dm_exec_sessions`, which every login
    /// may read.
    fn isolation_sql(&self) -> &'static str {
        "SELECT CASE transaction_isolation_level WHEN 1 THEN 'READ UNCOMMITTED' \
         WHEN 2 THEN 'READ COMMITTED' WHEN 3 THEN 'REPEATABLE READ' WHEN 4 THEN 'SERIALIZABLE' \
         WHEN 5 THEN 'SNAPSHOT' END FROM sys.dm_exec_sessions WHERE session_id = @@SPID"
    }

    fn begin_sql(&self) -> &'static str {
        "BEGIN TRANSACTION"
    }

    fn savepoint_sql(&self, name: &str) -> String {
        format!("SAVE TRANSACTION {name}")
    }

    fn rollback_to_savepoint_sql(&self, name: &str) -> String {
        format!("ROLLBACK TRANSACTION {name}")
    }

    /// T-SQL has no `RELEASE`: a savepoint ends with its transaction.
    fn release_savepoint_sql(&self, _name: &str) -> Option<String> {
        None
    }

    fn transactional_ddl(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use kerno_core::table_draft::AutoIncrement;

    use super::*;

    #[test]
    fn names_strings_and_bytes_are_quoted_the_t_sql_way() {
        let d = MssqlDialect;
        assert_eq!(d.quote_ident("a]b"), "[a]]b]");
        assert_eq!(d.quote_string("it's é"), "N'it''s é'");
        assert_eq!(d.quote_bytes(&[0, 0xab]), "0x00ab");
        let table = TableRef {
            schema: "shop".into(),
            name: "order items".into(),
        };
        assert_eq!(d.table_name(&table), "[shop].[order items]");
    }

    #[test]
    fn a_page_without_an_order_gets_one() {
        let d = MssqlDialect;
        assert_eq!(
            d.paged("SELECT * FROM t\n", false, 100, 0),
            "SELECT * FROM t\nORDER BY (SELECT NULL) OFFSET 0 ROWS FETCH NEXT 100 ROWS ONLY"
        );
        assert_eq!(
            d.paged("SELECT * FROM t ORDER BY id ", true, 10, 30),
            "SELECT * FROM t ORDER BY id OFFSET 30 ROWS FETCH NEXT 10 ROWS ONLY"
        );
    }

    #[test]
    fn there_is_no_read_only_session() {
        assert_eq!(MssqlDialect.read_only_session_sql(), None);
    }

    fn column(data_type: &str, kind: TypeKind) -> ColumnInfo {
        ColumnInfo {
            name: "c".into(),
            data_type: data_type.into(),
            kind,
            nullable: true,
            default: None,
            generation: None,
            on_update: None,
            invisible: false,
            primary_key_position: None,
            comment: None,
            collation: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn literals_are_t_sql_s_whatever_the_session_s_settings() {
        let d = MssqlDialect;
        let text = |value: &str| CellValue::Text(value.into());
        let bit = column("bit", TypeKind::Boolean);
        for (value, written) in [
            ("true", "1"),
            ("T", "1"),
            ("1", "1"),
            ("false", "0"),
            ("0", "0"),
        ] {
            assert_eq!(d.literal(&text(value), &bit), written, "{value}");
        }
        assert_eq!(d.literal(&text("yes"), &bit), "N'yes'");
        assert_eq!(
            d.literal(
                &text("2024-02-13 10:11:12.123"),
                &column("datetime", TypeKind::DateTime)
            ),
            "CONVERT(datetime, N'2024-02-13 10:11:12.123', 121)"
        );
        assert_eq!(
            d.literal(
                &text("2024-02-13 10:11:12.123 +01:00"),
                &column("datetimeoffset(3)", TypeKind::DateTimeTz)
            ),
            "CONVERT(datetimeoffset(3), N'2024-02-13 10:11:12.123 +01:00', 121)"
        );
        // PostgreSQL's short offsets, which style 121 refuses (D-158).
        let tz = column("datetimeoffset(3)", TypeKind::DateTimeTz);
        for (given, written) in [
            ("2024-02-18 16:18:52+00", "2024-02-18 16:18:52+00:00"),
            ("2024-02-18 16:18:52.5-05", "2024-02-18 16:18:52.5-05:00"),
            ("2024-02-18 16:18:52+0530", "2024-02-18 16:18:52+05:30"),
            ("2024-02-18 16:18:52 +01", "2024-02-18 16:18:52 +01:00"),
            ("2024-02-18", "2024-02-18"),
        ] {
            assert_eq!(
                d.literal(&text(given), &tz),
                format!("CONVERT(datetimeoffset(3), N'{written}', 121)"),
                "{given}"
            );
        }
        assert_eq!(
            d.literal(&text("2024-02-13"), &column("[shop].[day]", TypeKind::Date)),
            "CONVERT(date, N'2024-02-13', 121)"
        );
        assert_eq!(
            d.literal(&text("12:00:00"), &column("time(3)", TypeKind::Time)),
            "CONVERT(time(3), N'12:00:00', 121)"
        );
        // A key's bytes, a GUID's text, a number, an expression.
        assert_eq!(
            d.literal(
                &CellValue::Bytes(vec![0, 0x10]),
                &column("binary(16)", TypeKind::Binary)
            ),
            "0x0010"
        );
        assert_eq!(
            d.literal(
                &text("6F9619FF-8B86-D011-B42D-00C04FC964FF"),
                &column("uniqueidentifier", TypeKind::Uuid)
            ),
            "N'6F9619FF-8B86-D011-B42D-00C04FC964FF'"
        );
        assert_eq!(
            d.literal(&text("42"), &column("int", TypeKind::Integer)),
            "42"
        );
        assert_eq!(
            d.literal(
                &CellValue::Expression("NEWID()".into()),
                &column("uniqueidentifier", TypeKind::Uuid)
            ),
            "NEWID()"
        );
    }

    fn routine(kind: RoutineKind) -> ObjectRef {
        ObjectRef::Routine {
            schema: "shop".into(),
            name: "f".into(),
            kind,
            identity_arguments: String::new(),
        }
    }

    #[test]
    fn objects_are_renamed_and_dropped_the_t_sql_way() {
        let d = MssqlDialect;
        let t = || TableRef::new("shop", "or'ders");
        let table = ObjectRef::Relation(t(), RelationKind::Table);
        assert_eq!(
            d.rename_sql(&table, "new]name").unwrap(),
            "EXEC sp_rename N'[shop].[or''ders]', N'new]name', N'OBJECT'"
        );
        assert_eq!(d.drop_sql(&table).unwrap(), "DROP TABLE [shop].[or'ders]");
        let index = ObjectRef::Index {
            table: t(),
            name: "by status".into(),
        };
        assert_eq!(
            d.rename_sql(&index, "by state").unwrap(),
            "EXEC sp_rename N'[shop].[or''ders].[by status]', N'by state', N'INDEX'"
        );
        assert_eq!(
            d.drop_sql(&index).unwrap(),
            "DROP INDEX [by status] ON [shop].[or'ders]"
        );
        assert_eq!(
            d.rename_sql(&ObjectRef::Type(t()), "x").unwrap(),
            "EXEC sp_rename N'[shop].[or''ders]', N'x', N'USERDATATYPE'"
        );
        assert_eq!(
            d.rename_sql(&ObjectRef::Database("a".into()), "b").unwrap(),
            "ALTER DATABASE [a] MODIFY NAME = [b]"
        );
        for module in [
            ObjectRef::Relation(t(), RelationKind::View),
            routine(RoutineKind::Function),
            ObjectRef::Trigger {
                table: t(),
                name: "tr".into(),
            },
        ] {
            let refused = d.rename_sql(&module, "x").unwrap_err().to_string();
            assert!(refused.contains("drop it and create it again"), "{refused}");
        }
        assert!(d.rename_sql(&ObjectRef::Schema("s".into()), "x").is_err());
        for (object, sql) in [
            (
                ObjectRef::Relation(t(), RelationKind::View),
                "DROP VIEW [shop].[or'ders]",
            ),
            (routine(RoutineKind::Function), "DROP FUNCTION [shop].[f]"),
            (routine(RoutineKind::Procedure), "DROP PROCEDURE [shop].[f]"),
            (ObjectRef::Sequence(t()), "DROP SEQUENCE [shop].[or'ders]"),
            (ObjectRef::Type(t()), "DROP TYPE [shop].[or'ders]"),
            (
                ObjectRef::Trigger {
                    table: t(),
                    name: "tr".into(),
                },
                "DROP TRIGGER [shop].[tr]",
            ),
            (ObjectRef::Schema("s".into()), "DROP SCHEMA [s]"),
            (ObjectRef::Database("d".into()), "DROP DATABASE [d]"),
        ] {
            assert_eq!(d.drop_sql(&object).unwrap(), sql);
        }
    }

    #[test]
    fn only_a_session_number_is_killed() {
        let d = MssqlDialect;
        assert_eq!(d.terminate_session_sql(" 57 ").unwrap(), "KILL 57");
        for id in ["57; DROP TABLE t", "-1", "", "abc"] {
            assert!(
                matches!(d.terminate_session_sql(id), Err(Error::Config(_))),
                "{id}"
            );
        }
        assert!(matches!(
            d.cancel_session_sql("57"),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn an_edited_source_replaces_the_object() {
        let d = MssqlDialect;
        let view = ObjectRef::Relation(TableRef::new("s", "v"), RelationKind::View);
        assert_eq!(
            d.replace_source_sql(&view, "-- note\ncreate VIEW s.v AS SELECT 1")
                .unwrap(),
            "-- note\nCREATE OR ALTER VIEW s.v AS SELECT 1"
        );
        let kept = "CREATE OR ALTER PROCEDURE s.p AS SELECT 1";
        assert_eq!(
            d.replace_source_sql(&routine(RoutineKind::Procedure), kept)
                .unwrap(),
            kept
        );
        assert!(
            d.replace_source_sql(
                &ObjectRef::Relation(TableRef::new("s", "t"), RelationKind::Table),
                "x"
            )
            .is_err()
        );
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

    #[test]
    fn a_column_is_altered_with_its_default_dropped_by_name() {
        let d = MssqlDialect;
        let t = TableRef::new("s", "t");
        let mut from = column("int", TypeKind::Integer);
        from.default = Some("((0))".into());
        from.comment = Some("old".into());
        let to = ColumnDraft {
            data_type: "bigint".into(),
            nullable: false,
            comment: None,
            ..ColumnDraft::from(&from)
        };
        let statements = d
            .alter_table_sql(
                &t,
                &[TableChange::AlterColumn {
                    name: "c".into(),
                    from: from.clone(),
                    to,
                }],
            )
            .unwrap();
        assert_eq!(statements.len(), 4, "{statements:#?}");
        assert!(statements[0].starts_with("DECLARE @drop nvarchar(max) = (SELECT N'ALTER TABLE [s].[t] DROP CONSTRAINT ' + QUOTENAME(d.name)"));
        assert!(statements[0].ends_with("EXEC (@drop)"));
        assert_eq!(
            statements[1],
            "ALTER TABLE [s].[t] ALTER COLUMN [c] bigint NOT NULL"
        );
        assert_eq!(
            statements[2],
            "ALTER TABLE [s].[t] ADD DEFAULT ((0)) FOR [c]"
        );
        assert!(statements[3].contains("sp_dropextendedproperty"));
        // Identity on or off, a move: said in words.
        let identity = TableChange::AlterColumn {
            name: "c".into(),
            from: from.clone(),
            to: ColumnDraft {
                auto_increment: AutoIncrement::On,
                ..ColumnDraft::from(&from)
            },
        };
        assert!(d.alter_table_sql(&t, &[identity]).is_err());
        let moved = TableChange::MoveColumn {
            name: "c".into(),
            from: Some(from.clone()),
            to: draft_column("c", "int", true),
            after: None,
        };
        let words = d.alter_table_sql(&t, &[moved]).unwrap_err().to_string();
        assert!(words.contains("SQL Server cannot move a column"), "{words}");
    }

    #[test]
    fn a_table_is_created_with_identity_and_described_by_extended_properties() {
        let d = MssqlDialect;
        let mut draft = TableDraft::new(TableRef::new("s", "t"));
        draft.comment = Some("it's ours".into());
        draft.columns.push(ColumnDraft {
            default: Some("'new'".into()),
            comment: Some("state".into()),
            ..draft_column("status", "varchar(20)", false)
        });
        let statements = d.create_table_sql(&draft).unwrap();
        assert_eq!(
            statements[0],
            "CREATE TABLE [s].[t] (\n    [id] bigint IDENTITY(1, 1) NOT NULL,\n    \
             [status] varchar(20) DEFAULT 'new' NOT NULL,\n    PRIMARY KEY ([id])\n)"
        );
        assert!(statements[1].contains("sp_addextendedproperty N'MS_Description', N'it''s ours', N'SCHEMA', N's', N'TABLE', N't'"));
        assert!(statements[2].ends_with("N'COLUMN', N'status'"));
        draft.foreign_keys.push(ForeignKeyDraft {
            original: None,
            name: "fk".into(),
            columns: vec!["status".into()],
            referenced_table: TableRef::new("s", "u"),
            referenced_columns: vec!["code".into()],
            on_update: "NO ACTION".into(),
            on_delete: "RESTRICT".into(),
        });
        assert!(d.create_table_sql(&draft).is_err());
    }

    /// D-172: a table copied to SQL Server keeps one identity (the first
    /// column that numbers its rows), and the confirmation shows the
    /// `IDENTITY_INSERT` the copy turns on and off around its rows.
    #[test]
    fn a_copied_table_keeps_one_identity_under_identity_insert() {
        use kerno_core::schema::{ColumnGeneration, TableStructure};
        use kerno_core::transfer::{TableTransfer, TransferPlan, create_statements, statements};
        let numbered = |name: &str, generation| ColumnInfo {
            name: name.into(),
            generation: Some(generation),
            nullable: false,
            ..column("integer", TypeKind::Integer)
        };
        let mut id = numbered("id", ColumnGeneration::IdentityAlways);
        id.primary_key_position = Some(1);
        let structure = TableStructure {
            columns: vec![
                id,
                numbered("seq", ColumnGeneration::IdentityByDefault),
                ColumnInfo {
                    name: "name".into(),
                    ..column("text", TypeKind::Text)
                },
            ],
            ..TableStructure::default()
        };
        let table = TableTransfer::new(
            Engine::Postgres,
            Engine::SqlServer,
            TableRef::new("public", "t"),
            &structure,
        );
        let d = MssqlDialect;
        assert_eq!(
            create_statements(&table, "dbo", &d).unwrap(),
            [
                "CREATE TABLE [dbo].[t] (\n    [id] int IDENTITY(1, 1) NOT NULL,\n    [seq] int \
              NOT NULL,\n    [name] nvarchar(max) NULL,\n    PRIMARY KEY ([id])\n)"
            ]
        );
        let plan = TransferPlan::new(vec![table], "dbo");
        let sql = statements(&plan, &d, &[]).unwrap();
        assert_eq!(
            sql[1..],
            [
                "SET IDENTITY_INSERT [dbo].[t] ON",
                "INSERT INTO [dbo].[t] ([id], [seq], [name]) VALUES (…), (…)",
                "SET IDENTITY_INSERT [dbo].[t] OFF",
            ]
        );
    }

    /// D-156: a money cell shown rounded is no value: refused in words, never
    /// written or matched; the table view reads money exactly.
    #[test]
    fn a_rounded_money_value_is_refused_and_money_is_read_exactly() {
        let d = MssqlDialect;
        let money = ColumnInfo {
            name: "m".into(),
            ..column("money", TypeKind::Decimal)
        };
        let rounded = CellValue::Text("≈922337203685477.6".into());
        let why = d.unwritable(&rounded, &money).unwrap();
        assert!(why.contains("shown rounded"), "{why}");
        let literal = d.literal(&rounded, &money);
        assert!(
            literal.starts_with("CAST(N'Kerno does not match") && literal.ends_with(" AS int)")
        );
        let exact = CellValue::Text("922337203685477.5807".into());
        assert_eq!(d.unwritable(&exact, &money), None);
        assert_eq!(d.literal(&exact, &money), "922337203685477.5807");
        // In a text column `≈` is a character like another.
        let text = column("nvarchar(10)", TypeKind::Text);
        assert_eq!(d.unwritable(&rounded, &text), None);
        assert_eq!(d.literal(&rounded, &text), "N'≈922337203685477.6'");
        assert_eq!(
            d.select_column(&money).as_deref(),
            Some("CONVERT(decimal(19, 4), [m])")
        );
        assert!(
            d.select_column(&column("smallmoney", TypeKind::Decimal))
                .is_some()
        );
        assert_eq!(d.select_column(&text), None);
    }

    /// D-170: a `sql_variant` value keeps its own type, which a literal
    /// would make `nvarchar`: no edit, key, filter on a value or generated
    /// `IN` writes one; NULL, the default and an SQL expression go through.
    #[test]
    fn a_sql_variant_value_is_never_written_or_compared_as_text() {
        use kerno_core::browse::{Condition, Filter, Operator};
        use kerno_core::sql::edits::{RowChange, edit_statements, kept_type};
        let d = MssqlDialect;
        assert!(d.opaque_values("sql_variant").is_some());
        assert!(d.opaque_values(" SQL_VARIANT ").is_some());
        for other in ["nvarchar(max)", "varbinary(16)", "int", "xml", "money"] {
            assert_eq!(d.opaque_values(other), None, "{other}");
        }
        let variant = ColumnInfo {
            name: "v".into(),
            ..column("sql_variant", TypeKind::Other)
        };
        let id = ColumnInfo {
            name: "id".into(),
            ..column("int", TypeKind::Integer)
        };
        let columns = [id.clone(), variant.clone()];
        let table = TableRef::new("dbo", "t");
        let why = kept_type(&d, &CellValue::Text("42".into()), &variant)
            .unwrap_err()
            .to_string();
        assert!(
            why.contains("Column “v”.") && why.contains("nvarchar") && why.contains("CAST"),
            "{why}"
        );
        assert!(kept_type(&d, &CellValue::Bytes(vec![1]), &variant).is_err());
        for fine in [
            CellValue::Null,
            CellValue::Default,
            CellValue::Expression("CAST(42 AS int)".into()),
        ] {
            kept_type(&d, &fine, &variant).unwrap();
        }
        kept_type(&d, &CellValue::Text("42".into()), &id).unwrap();
        let key = |value: CellValue| {
            vec![
                ("id".into(), CellValue::Text("1".into())),
                ("v".into(), value),
            ]
        };
        let refused = [
            RowChange::Insert {
                values: vec![("v".into(), CellValue::Text("42".into()))],
            },
            RowChange::Update {
                key: key(CellValue::Null),
                set: vec![("v".into(), CellValue::Text("42".into()))],
            },
            // The value a row is found by, as a key or a keyless row's.
            RowChange::Delete {
                key: key(CellValue::Text("42".into())),
            },
        ];
        for change in refused {
            let error =
                edit_statements(&d, &table, &columns, std::slice::from_ref(&change)).unwrap_err();
            assert!(error.to_string().contains("sql_variant"), "{change:?}");
        }
        assert_eq!(
            edit_statements(
                &d,
                &table,
                &columns,
                &[RowChange::Update {
                    key: key(CellValue::Null),
                    set: vec![("v".into(), CellValue::Null)],
                }]
            )
            .unwrap(),
            ["UPDATE [dbo].[t] SET [v] = NULL WHERE [id] = 1 AND [v] IS NULL"]
        );
        let filter = |operator| Filter {
            conditions: vec![Condition {
                column: "v".into(),
                operator,
                value: "42".into(),
            }],
            raw: String::new(),
        };
        for operator in Operator::ALL {
            let sql = filter(operator).where_sql(&d, &columns);
            assert_eq!(sql.is_err(), operator.takes_value(), "{operator:?}");
        }
    }

    /// What the dialect writes is read back by T-SQL's lexer as one token
    /// of the kind it is: a name stays a name, a string a string.
    #[test]
    fn what_is_written_is_one_token_of_its_kind() {
        let d = MssqlDialect;
        let tokens = |sql: &str| -> Vec<(TokenKind, String)> {
            lex(sql, LexRules::MSSQL)
                .into_iter()
                .filter(|t| t.kind != TokenKind::Whitespace)
                .map(|t| (t.kind, sql[t.range].to_string()))
                .collect()
        };
        let one = |sql: &str, kind: TokenKind| {
            assert_eq!(tokens(sql), [(kind, sql.to_string())], "{sql}");
        };
        let names = [
            "a]b",
            "x y",
            "é\u{2003}z",
            "1abc",
            "--",
            "'",
            "\"",
            "[",
            "l:",
            "\u{1}",
        ];
        for name in names {
            one(&d.quote_ident(name), TokenKind::QuotedIdent);
        }
        let texts = [
            "it's", "a\u{0}b", "N'x'", "$1", "\u{a0}", "-- no", "/* c */", "€12", "]",
        ];
        for text in texts {
            one(&d.quote_string(text), TokenKind::String);
        }
        one(&d.quote_bytes(&[0, 0xab, 0xff]), TokenKind::Number);
        let int = column("int", TypeKind::Integer);
        for number in ["42", "1.5e3", "0.25"] {
            one(
                &d.literal(&CellValue::Text(number.into()), &int),
                TokenKind::Number,
            );
        }
        let bit = column("bit", TypeKind::Boolean);
        one(
            &d.literal(&CellValue::Text("true".into()), &bit),
            TokenKind::Number,
        );
        // A date is a call around one string, which stays whole.
        let date = d.literal(
            &CellValue::Text("2024-02-13 10:11:12.123".into()),
            &column("datetime", TypeKind::DateTime),
        );
        assert!(
            tokens(&date).contains(&(TokenKind::String, "N'2024-02-13 10:11:12.123'".into())),
            "{date}"
        );
    }

    #[test]
    fn savepoints_are_t_sql_s() {
        let d = MssqlDialect;
        assert_eq!(d.savepoint_sql("k"), "SAVE TRANSACTION k");
        assert_eq!(d.rollback_to_savepoint_sql("k"), "ROLLBACK TRANSACTION k");
        assert_eq!(d.release_savepoint_sql("k"), None);
    }
}
