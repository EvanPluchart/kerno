//! What Oracle writes differently (K89, D-155; parts O2 and O3, D-161):
//! names quoted only where Oracle needs it, literals no session setting can
//! change, pages, plans, DDL, edits by `ROWID`, and every `Dialect` method
//! whose default is PostgreSQL's answered for Oracle.

use kerno_core::dialect::{
    DatabaseOptions, Dialect, IsolationLevel, column_list, default_literal, hex,
};
use kerno_core::plan::Plan;
use kerno_core::result::TypeKind;
use kerno_core::schema::{
    ColumnGeneration, ColumnInfo, ObjectRef, RelationKind, RoutineKind, TableRef, TableStructure,
};
use kerno_core::sql::LexRules;
use kerno_core::sql::edits::CellValue;
use kerno_core::sql::params::is_number;
use kerno_core::table_draft::{
    AutoIncrement, ColumnDraft, ForeignKeyDraft, IndexDraft, TableChange, TableDraft, present,
};
use kerno_core::{Engine, Error, Result};

use crate::plan;
use crate::types::CELL_LIMIT;

/// The statement that makes a session read-only on Oracle 23ai and later:
/// DML, DDL, PL/SQL writes, an autonomous transaction and `COMMIT` then fail
/// with ORA-28193, across commits (verified on 23.26, K89).
pub const READ_ONLY_SESSION: &str = "ALTER SESSION SET READ_ONLY = TRUE";

/// What a package is called by in an [`ObjectRef::Routine`]: its
/// `identity_arguments` (no standalone Oracle routine has any, since Oracle
/// does not overload them). [`package_ref`] makes one.
pub const PACKAGE: &str = "PACKAGE";

/// Why a view or a sequence is not renamed from the tree (D-161).
pub const RENAME_BY_OWNER: &str = "Oracle renames a view or a sequence only with RENAME old TO \
                                   new, run by the user who owns it; or recreate it under the new \
                                   name";

/// Why the other kinds are not renamed (D-161).
pub const NO_RENAME: &str = "Oracle cannot rename this kind of object: recreate it under the new \
                             name";

/// Why a drop of this kind takes nothing along (D-163).
pub const NO_CASCADE: &str = "Oracle drops this kind of object alone: only a table (CASCADE \
                              CONSTRAINTS), a user (CASCADE) and a type (FORCE) take more along";

/// What a table's drop says (D-161, D-163).
pub const RECYCLE_BIN: &str = "DROP TABLE keeps the table in the recycle bin: FLASHBACK TABLE … \
                               TO BEFORE DROP brings it back, its indexes under their BIN$ names, \
                               until the bin is purged. Its space is not freed until then.";

/// The [`ObjectRef`] of the package `schema.name` (its specification and
/// body): its DDL, its drop, its compile.
pub fn package_ref(schema: &str, name: &str) -> ObjectRef {
    ObjectRef::Routine {
        schema: schema.into(),
        name: name.into(),
        kind: RoutineKind::Procedure,
        identity_arguments: PACKAGE.into(),
    }
}

/// Oracle's reserved words (`V$RESERVED_WORDS` where `RESERVED`, `RES_SEMI`
/// or `RES_ATTR` is `Y`, read from 23.26), and PL/SQL's: a name that is one of
/// them is quoted even in upper case.
const RESERVED: &[&str] = &[
    "ACCESS",
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "AT",
    "AUDIT",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CHAR",
    "CHECK",
    "CLUSTER",
    "CLUSTERS",
    "COLAUTH",
    "COLUMN",
    "COLUMNS",
    "COLUMN_VALUE",
    "COMMENT",
    "COMPRESS",
    "CONNECT",
    "CRASH",
    "CREATE",
    "CURRENT",
    "CURSOR",
    "DATE",
    "DECIMAL",
    "DECLARE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXCEPTION",
    "EXCLUSIVE",
    "EXISTS",
    "FETCH",
    "FILE",
    "FLOAT",
    "FOR",
    "FROM",
    "FUNCTION",
    "GOTO",
    "GRANT",
    "GROUP",
    "HAVING",
    "IDENTIFIED",
    "IF",
    "IMMEDIATE",
    "IN",
    "INCREMENT",
    "INDEX",
    "INDEXES",
    "INITIAL",
    "INSERT",
    "INTEGER",
    "INTERSECT",
    "INTO",
    "IS",
    "LEVEL",
    "LIKE",
    "LOCK",
    "LONG",
    "MAXEXTENTS",
    "MINUS",
    "MLSLABEL",
    "MODE",
    "MODIFY",
    "NESTED_TABLE_ID",
    "NOAUDIT",
    "NOCOMPRESS",
    "NOT",
    "NOWAIT",
    "NULL",
    "NUMBER",
    "OF",
    "OFFLINE",
    "ON",
    "ONLINE",
    "OPTION",
    "OR",
    "ORDER",
    "OVERLAPS",
    "PCTFREE",
    "PRIOR",
    "PROCEDURE",
    "PUBLIC",
    "RAW",
    "RENAME",
    "RESOURCE",
    "REVOKE",
    "ROW",
    "ROWID",
    "ROWNUM",
    "ROWS",
    "SELECT",
    "SESSION",
    "SET",
    "SHARE",
    "SIZE",
    "SMALLINT",
    "SQL",
    "START",
    "SUBTYPE",
    "SUCCESSFUL",
    "SYNONYM",
    "SYSDATE",
    "TABAUTH",
    "TABLE",
    "THEN",
    "TO",
    "TRIGGER",
    "TYPE",
    "UID",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USER",
    "VALIDATE",
    "VALUES",
    "VARCHAR",
    "VARCHAR2",
    "VIEW",
    "VIEWS",
    "WHEN",
    "WHENEVER",
    "WHERE",
    "WITH",
    // Read as Oracle's own functions or pseudo-columns when bare, though a
    // column may hold the name (asked: `SELECT current_date FROM t` gives the
    // date, not the column `"CURRENT_DATE"`): a key matched against one of
    // them would compare with the function.
    "CONNECT_BY_ISCYCLE",
    "CONNECT_BY_ISLEAF",
    "CONNECT_BY_ROOT",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "DBTIMEZONE",
    "LOCALTIMESTAMP",
    "ORA_ROWSCN",
    "SESSIONTIMEZONE",
    "SYSTIMESTAMP",
];

/// The longest literal Oracle reads as one string: 4,000 bytes (ORA-01704
/// past it); longer text is written in pieces of this many characters.
const PIECE: usize = 1000;

/// Oracle's dialect, for one server release.
#[derive(Debug, Clone, Copy, Default)]
pub struct OracleDialect {
    /// The server's major release (23 for 23ai; 26ai reports 23).
    pub major: u32,
}

impl OracleDialect {
    /// Whether the server has a read-only session: Oracle 23ai and later.
    /// Before it, `SET TRANSACTION READ ONLY` lasts one transaction and an
    /// autonomous transaction, a procedure's `COMMIT` or DDL pass it: no
    /// guard (K89, D-155).
    pub fn has_read_only_session(&self) -> bool {
        self.major >= 23
    }

    /// `name` checked for a statement Kerno writes: Oracle takes no `"`
    /// (ORA-25716), no empty name and nothing past 128 bytes.
    fn checked<'a>(&self, what: &str, name: &'a str) -> Result<&'a str> {
        if name.is_empty() || name.contains(['"', '\0']) || name.len() > 128 {
            return Err(Error::Config(format!(
                "Oracle cannot name {what} “{name}”: a name holds 1 to 128 bytes and no double \
                 quote"
            )));
        }
        Ok(name)
    }

    /// `"S"."N"`, both parts checked.
    fn qualified(&self, schema: &str, name: &str) -> Result<String> {
        Ok(format!(
            "{}.{}",
            self.quote_ident(self.checked("a schema", schema)?),
            self.quote_ident(self.checked("an object", name)?)
        ))
    }

    /// A column's definition: `"C" TYPE [DEFAULT e] [GENERATED … AS
    /// IDENTITY] [NOT NULL]`.
    fn column_sql(&self, column: &ColumnDraft) -> Result<String> {
        let mut sql = format!(
            "{} {}",
            self.quote_ident(self.checked("a column", &column.name)?),
            column.data_type.trim()
        );
        if column.auto_increment.is_on() {
            sql.push_str(identity(column.auto_increment));
        } else if let Some(default) = present(&column.default) {
            sql.push_str(&format!(" DEFAULT {default}"));
        }
        if !column.nullable {
            sql.push_str(" NOT NULL");
        }
        Ok(sql)
    }

    /// `CONSTRAINT n FOREIGN KEY (…) REFERENCES s.t (…) [ON DELETE …]`:
    /// Oracle has no `ON UPDATE` and only `CASCADE` and `SET NULL` on delete
    /// (no action is its default).
    fn foreign_key_sql(&self, key: &ForeignKeyDraft) -> Result<String> {
        let update = key.on_update.trim().to_ascii_uppercase();
        if !matches!(update.as_str(), "" | "NO ACTION" | "RESTRICT") {
            return Err(Error::Unsupported(format!(
                "Oracle has no ON UPDATE {update} for a foreign key: a referenced key is never \
                 updated under it"
            )));
        }
        let delete = match key.on_delete.trim().to_ascii_uppercase().as_str() {
            "" | "NO ACTION" | "RESTRICT" => "",
            "CASCADE" => " ON DELETE CASCADE",
            "SET NULL" => " ON DELETE SET NULL",
            other => {
                return Err(Error::Unsupported(format!(
                    "Oracle has no ON DELETE {other} for a foreign key (only CASCADE and SET NULL)"
                )));
            }
        };
        Ok(format!(
            "CONSTRAINT {} FOREIGN KEY {} REFERENCES {} {}{delete}",
            self.quote_ident(self.checked("a foreign key", &key.name)?),
            column_list(self, &key.columns),
            self.qualified(&key.referenced_table.schema, &key.referenced_table.name)?,
            column_list(self, &key.referenced_columns)
        ))
    }

    /// `CREATE [UNIQUE] INDEX "S"."I" ON "S"."T" (…)`: an index named alone
    /// would go to the session's schema, not the table's.
    fn create_index_sql(&self, table: &TableRef, index: &IndexDraft) -> Result<String> {
        Ok(format!(
            "CREATE {}INDEX {} ON {} {}",
            if index.unique { "UNIQUE " } else { "" },
            self.qualified(&table.schema, &index.name)?,
            self.qualified(&table.schema, &table.name)?,
            column_list(self, &index.columns)
        ))
    }

    /// `COMMENT ON TABLE … IS '…'`; `''` removes it (`IS NULL` is no
    /// Oracle syntax, and `''` is NULL).
    fn comment_sql(
        &self,
        table: &TableRef,
        column: Option<&str>,
        comment: &Option<String>,
    ) -> Result<String> {
        let text = present(comment).map_or_else(|| "''".into(), |text| self.quote_string(text));
        let target = self.qualified(&table.schema, &table.name)?;
        Ok(match column {
            None => format!("COMMENT ON TABLE {target} IS {text}"),
            Some(column) => format!(
                "COMMENT ON COLUMN {target}.{} IS {text}",
                self.quote_ident(column)
            ),
        })
    }

    /// The `ALTER TABLE … MODIFY` statements of one column's change.
    fn modify_column(
        &self,
        table: &str,
        name: &str,
        from: &ColumnInfo,
        to: &ColumnDraft,
    ) -> Result<Vec<String>> {
        let was = ColumnDraft::from(from);
        let column = self.quote_ident(name);
        let modify = |what: String| format!("ALTER TABLE {table} MODIFY ({column} {what})");
        let mut statements = Vec::new();
        match (was.auto_increment.is_on(), to.auto_increment.is_on()) {
            (false, true) => {
                return Err(Error::Unsupported(
                    "Oracle cannot make an existing column an identity: add a new identity column \
                     instead"
                        .into(),
                ));
            }
            (true, false) => statements.push(modify("DROP IDENTITY".into())),
            (true, true) if was.auto_increment != to.auto_increment => {
                statements.push(modify(identity(to.auto_increment).trim().into()));
            }
            _ => {}
        }
        if !was
            .data_type
            .trim()
            .eq_ignore_ascii_case(to.data_type.trim())
        {
            statements.push(modify(to.data_type.trim().into()));
        }
        if !to.auto_increment.is_on() && present(&was.default) != present(&to.default) {
            // Oracle keeps a default until another replaces it: NULL is
            // the way to have none.
            statements.push(modify(format!(
                "DEFAULT {}",
                present(&to.default).unwrap_or("NULL")
            )));
        }
        if was.nullable != to.nullable {
            statements.push(modify(if to.nullable { "NULL" } else { "NOT NULL" }.into()));
        }
        Ok(statements)
    }
}

/// ` GENERATED ALWAYS AS IDENTITY` or ` GENERATED BY DEFAULT AS IDENTITY`.
fn identity(kind: AutoIncrement) -> &'static str {
    if kind == AutoIncrement::Always {
        " GENERATED ALWAYS AS IDENTITY"
    } else {
        " GENERATED BY DEFAULT AS IDENTITY"
    }
}

/// A column's type without its sizes, in upper case, a 23ai `DOMAIN` after
/// it left out: `TIMESTAMP(6) WITH TIME ZONE` is `TIMESTAMP WITH TIME ZONE`,
/// `VARCHAR2(50 BYTE)` is `VARCHAR2`.
pub(crate) fn base_type(data_type: &str) -> String {
    let upper = data_type.trim().to_ascii_uppercase();
    let upper = upper.split(" DOMAIN ").next().unwrap_or_default();
    let mut out = String::with_capacity(upper.len());
    let mut depth = 0;
    for c in upper.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A column of an object type, a collection or another type of the
/// database's own (`SHOP.ADDRESS`): its values are their constructors.
fn is_object(column: &ColumnInfo) -> bool {
    column.kind == TypeKind::Other && base_type(&column.data_type).contains('.')
}

/// Whether two values of `column` can be told equal by `=`: not a LOB, a
/// `LONG`, JSON, a vector or an object (ORA-00932, ORA-22950).
fn compares(column: &ColumnInfo) -> bool {
    !is_object(column)
        && !matches!(
            base_type(&column.data_type).as_str(),
            "CLOB"
                | "NCLOB"
                | "BLOB"
                | "BFILE"
                | "LONG"
                | "LONG RAW"
                | "JSON"
                | "VECTOR"
                | "XMLTYPE"
                | "SYS.XMLTYPE"
                | "SYS.ANYDATA"
        )
}

/// `YYYY-MM-DD HH24:MI:SS[.f]` (a year before 1 with its `-`), the driver's
/// text of a date or a timestamp (`types::timestamp`), checked: anything else
/// is not written as an ANSI literal.
fn timestamp_text(text: &str) -> Option<String> {
    let text = text.trim();
    let (date, time) = text.split_once(' ').unwrap_or((text, "00:00:00"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let date_parts: Vec<&str> = date.trim_start_matches('-').split('-').collect();
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let clock_parts: Vec<&str> = clock.split(':').collect();
    let fine = date_parts.len() == 3
        && date_parts.iter().all(|p| digits(p))
        && clock_parts.len() == 3
        && clock_parts.iter().all(|p| digits(p))
        && (fraction.is_empty() || digits(fraction));
    fine.then(|| format!("{date} {time}"))
}

/// A text that is an Oracle interval as the driver writes it (`+01-02`,
/// `-03 04:05:06.789000000`).
fn interval_text(text: &str) -> bool {
    let text = text.trim();
    text.starts_with(['+', '-'])
        && text[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | ' ' | ':' | '.'))
}

impl Dialect for OracleDialect {
    fn engine(&self) -> Engine {
        Engine::Oracle
    }

    /// A connection's schemas are its database's users.
    fn has_schemas(&self) -> bool {
        true
    }

    fn lex_rules(&self) -> LexRules {
        LexRules::ORACLE
    }

    /// Bare when Oracle would read the bare name as this very name: upper
    /// case letters, digits, `_`, `$` and `#`, a letter first, no reserved
    /// word (an unquoted name is stored in upper case, so `MixedCase` and
    /// `MIXEDCASE` are two names, and the catalog's name is never folded:
    /// anything else is quoted). A `"` is doubled, which Oracle refuses
    /// (ORA-25716, asked): no name can close the quotes and go on as SQL;
    /// the statements that take a new name refuse it in words first.
    fn quote_ident(&self, ident: &str) -> String {
        let plain = ident.len() <= 128
            && ident.starts_with(|c: char| c.is_ascii_uppercase())
            && ident.chars().all(|c| {
                c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '_' | '$' | '#')
            })
            && !RESERVED.contains(&ident);
        match plain {
            true => ident.to_string(),
            false => format!("\"{}\"", ident.replace('"', "\"\"")),
        }
    }

    fn quote_string(&self, text: &str) -> String {
        format!("'{}'", text.replace('\'', "''"))
    }

    fn quote_bytes(&self, bytes: &[u8]) -> String {
        format!("HEXTORAW('{}')", hex(bytes))
    }

    /// The types an import creates: exact numbers, `TIMESTAMP(9)` for every
    /// nanosecond, `BOOLEAN` and `JSON` on the releases that have them
    /// (23ai, 21c), text in a `CLOB`, which has no length to outgrow.
    fn type_for(&self, kind: TypeKind) -> &'static str {
        match kind {
            TypeKind::Integer => "NUMBER(19)",
            TypeKind::Float => "BINARY_DOUBLE",
            TypeKind::Decimal => "NUMBER",
            TypeKind::Boolean if self.major >= 23 => "BOOLEAN",
            TypeKind::Boolean => "NUMBER(1)",
            TypeKind::Binary => "BLOB",
            TypeKind::Date => "DATE",
            TypeKind::DateTime => "TIMESTAMP(9)",
            TypeKind::DateTimeTz => "TIMESTAMP(9) WITH TIME ZONE",
            TypeKind::Json if self.major >= 21 => "JSON",
            TypeKind::Uuid => "VARCHAR2(36)",
            _ => "CLOB",
        }
    }

    /// `OFFSET … FETCH` (12c and later), which needs no `ORDER BY`: without
    /// one the rows come in no given order. The table view of a table
    /// without a key orders by `ROWID` (see [`Dialect::keyless_identity`]),
    /// stable while nothing moves the rows.
    fn limit_offset(&self, limit: u64, offset: u64) -> String {
        format!("OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
    }

    /// `EXPLAIN PLAN` into Oracle's own `PLAN_TABLE` (a user's schema may
    /// hold a `PLAN_TABLE` of its own), which the session reads; with
    /// `analyze`, the statement itself, run with its row statistics
    /// ([`crate::plan`]).
    fn explain(&self, sql: &str, analyze: bool) -> String {
        plan::explain(sql, analyze)
    }

    fn parse_plan(&self, output: &str, analyze: bool) -> Result<Plan> {
        plan::parse(output, analyze)
    }

    /// 23ai and later; before it there is none (`no_read_only_session`
    /// then says so, by the server's release, as for an old MySQL).
    fn read_only_session_sql(&self) -> Option<&'static str> {
        self.has_read_only_session().then_some(READ_ONLY_SESSION)
    }

    /// Oracle has no foreign data wrappers.
    fn import_foreign_schema_unavailable(&self) -> Option<String> {
        Some(
            "Oracle has no IMPORT FOREIGN SCHEMA: reach another database through a database link."
                .into(),
        )
    }

    /// What O4's warning reads at connect on a careful connection (D-155):
    /// NULL for a read-only user (23ai `ALTER USER … READ ONLY`), else the
    /// first right Kerno knows to write: a system privilege that creates or
    /// changes anything, a schema privilege of 23ai, a grant on another's
    /// table, or tables of its own. Not seen: what a procedure the user may
    /// run does with its owner's rights (`PUBLIC` may run Oracle's own).
    fn write_rights_sql(&self) -> Option<&'static str> {
        Some(if self.major >= 23 { RIGHTS_23 } else { RIGHTS })
    }

    /// `CALL p(…)`: one SQL statement, which the splitter ends at its `;`.
    /// Neither it nor a block is read by the server before it runs
    /// (`one_statement` refuses both in words, D-155).
    fn procedure_call_sql(&self, routine: &str, values: &str) -> String {
        format!("CALL {routine}({values});\n")
    }

    /// A function's value from `DUAL`. A pipelined or table function (its
    /// return type a collection: `RoutineInfo::returns`) is read with
    /// `SELECT * FROM TABLE(f(…))`, which the user writes: the return type
    /// alone does not say whether a function is pipelined (O4 reads its
    /// language).
    fn function_call_sql(&self, routine: &str, values: &str, _returns: Option<&str>) -> String {
        format!("SELECT {routine}({values}) FROM DUAL;\n")
    }

    /// PL/SQL's own templates, each ended by the `/` line that ends a unit.
    fn create_template_sql(&self, what: &str, name: &str, on: &str) -> Option<String> {
        Some(match what {
            "function" => format!(
                "CREATE OR REPLACE FUNCTION {name}(p_value IN NUMBER)\nRETURN NUMBER\nIS\nBEGIN\n    RETURN p_value;\nEND;\n/\n"
            ),
            "procedure" => {
                format!("CREATE OR REPLACE PROCEDURE {name}\nIS\nBEGIN\n    NULL;\nEND;\n/\n")
            }
            "trigger" => format!(
                "CREATE OR REPLACE TRIGGER {name}\nBEFORE INSERT OR UPDATE ON {on}\nFOR EACH ROW\nBEGIN\n    NULL;\nEND;\n/\n"
            ),
            _ => return None,
        })
    }

    /// `ALTER SESSION SET CURRENT_SCHEMA`: where bare names are looked up.
    /// Kerno's own statements are not exposed by it (D-161).
    fn schema_path_sql(&self, schema: &str) -> Option<String> {
        Some(format!(
            "ALTER SESSION SET CURRENT_SCHEMA = {}",
            self.quote_ident(schema)
        ))
    }

    /// A tab's schema is the session's `CURRENT_SCHEMA` (D-163).
    fn working_schema_sql(&self, schema: &str) -> Option<String> {
        self.schema_path_sql(schema)
    }

    fn has_synonyms(&self) -> bool {
        true
    }

    /// Oracle's drop takes `CASCADE CONSTRAINTS` for a table, `CASCADE` for
    /// a user and `FORCE` for a type ([`Dialect::drop_cascade_sql`], D-163).
    fn drops_with_cascade(&self) -> bool {
        true
    }

    /// Oracle's own words, never a plain `CASCADE` after any object (D-161):
    /// a table's foreign keys of other tables go with `CASCADE CONSTRAINTS`
    /// (the tables stay), a user's objects with `CASCADE`, the tables and
    /// types using a type become unusable with `FORCE`. The other kinds have
    /// none.
    fn drop_cascade_sql(&self, object: &ObjectRef) -> Result<String> {
        let words = match object {
            ObjectRef::Relation(_, kind) if kind.is_table() => " CASCADE CONSTRAINTS",
            ObjectRef::Schema(_) => " CASCADE",
            ObjectRef::Type(_) => " FORCE",
            _ => return Err(Error::Unsupported(NO_CASCADE.into())),
        };
        Ok(self.drop_sql(object)? + words)
    }

    /// A dropped table goes to the recycle bin (no `PURGE`, the careful side).
    fn drop_note(&self, object: &ObjectRef) -> Option<&'static str> {
        matches!(object, ObjectRef::Relation(_, kind) if kind.is_table()).then_some(RECYCLE_BIN)
    }

    /// `TO_CHAR`: the column as text, for a pattern (its numbers with the
    /// session's decimal sign: the pattern is the user's).
    fn cast_to_text(&self, expr: &str) -> String {
        format!("TO_CHAR({expr})")
    }

    /// Literals Oracle reads the same whatever the session's `NLS_*`
    /// settings (each tried hostile on the server, D-161): numbers bare with
    /// a point, ANSI `TIMESTAMP '…'` for dates and times (always Gregorian,
    /// read by no `NLS_DATE_FORMAT`), `INTERVAL '…'` with the widest
    /// precisions, `HEXTORAW`, `UNISTR` for national text beyond ASCII, the
    /// binary floats' own constants. `''` is NULL in Oracle: an empty text is
    /// written `NULL`, as Oracle stores it. Text longer than a literal holds
    /// is written in pieces (`TO_CLOB('…') || …`).
    fn literal(&self, value: &CellValue, column: &ColumnInfo) -> String {
        let CellValue::Text(text) = value else {
            return match value {
                CellValue::Bytes(bytes) if base_type(&column.data_type) == "BLOB" => {
                    format!("TO_BLOB({})", self.quote_bytes(bytes))
                }
                _ => default_literal(self, value, column),
            };
        };
        if text.is_empty() {
            return "NULL".into();
        }
        if let Some(why) = self.unwritable(value, column) {
            // ponytail: `literal` cannot fail; pending edits refuse such a
            // value before anything runs, and anywhere else the server
            // refuses this with Kerno's words.
            return format!("TO_NUMBER({})", self.quote_string(&why));
        }
        let trimmed = text.trim();
        let ty = base_type(&column.data_type);
        let quoted = || self.long_string(text, "TO_CLOB");
        match ty.as_str() {
            "BINARY_FLOAT" | "BINARY_DOUBLE" => {
                let (suffix, family) = if ty == "BINARY_FLOAT" {
                    ("F", "BINARY_FLOAT")
                } else {
                    ("D", "BINARY_DOUBLE")
                };
                match trimmed {
                    "Inf" | "Infinity" | "inf" => format!("{family}_INFINITY"),
                    "-Inf" | "-Infinity" | "-inf" => format!("-{family}_INFINITY"),
                    "Nan" | "NaN" | "nan" => format!("{family}_NAN"),
                    number if is_number(number) => format!("{number}{suffix}"),
                    _ => quoted(),
                }
            }
            "BOOLEAN" => match trimmed.to_ascii_lowercase().as_str() {
                "t" | "true" | "1" | "yes" | "y" => "TRUE".into(),
                "f" | "false" | "0" | "no" | "n" => "FALSE".into(),
                _ => quoted(),
            },
            "DATE" => match timestamp_text(trimmed) {
                Some(stamp) => format!("CAST(TIMESTAMP '{stamp}' AS DATE)"),
                None => quoted(),
            },
            "TIMESTAMP" => match timestamp_text(trimmed) {
                Some(stamp) => format!("TIMESTAMP '{stamp}'"),
                None => quoted(),
            },
            // The table view's text (`select_column`): the zone as stored.
            "TIMESTAMP WITH TIME ZONE" | "TIMESTAMP WITH LOCAL TIME ZONE" => {
                let (stamp, zone) = match trimmed.rsplit_once(' ') {
                    Some((stamp, zone)) if !zone.contains(':') || zone.starts_with(['+', '-']) => {
                        (stamp, zone)
                    }
                    _ => (trimmed, "UTC"),
                };
                match (timestamp_text(stamp), zone_text(zone)) {
                    (Some(stamp), true) => format!("TIMESTAMP '{stamp} {zone}'"),
                    _ => quoted(),
                }
            }
            "INTERVAL DAY TO SECOND" if interval_text(trimmed) => {
                format!("INTERVAL '{trimmed}' DAY(9) TO SECOND(9)")
            }
            "INTERVAL YEAR TO MONTH" if interval_text(trimmed) => {
                format!("INTERVAL '{trimmed}' YEAR(9) TO MONTH")
            }
            "RAW" | "LONG RAW" if trimmed.bytes().all(|b| b.is_ascii_hexdigit()) => {
                format!("HEXTORAW('{trimmed}')")
            }
            "NCHAR" | "NVARCHAR2" | "NCLOB" => self.national(text),
            "ROWID" => format!("CHARTOROWID({})", self.quote_string(trimmed)),
            "JSON" => format!("JSON({})", quoted()),
            "VECTOR" => format!("TO_VECTOR({})", self.quote_string(trimmed)),
            _ if column.kind.is_numeric() && is_number(text) => trimmed.to_string(),
            _ => quoted(),
        }
    }

    /// What Kerno cannot write back as the stored value: a LOB the driver
    /// cut at 16 MiB, a `TIMESTAMP WITH TIME ZONE` shown in UTC (the driver
    /// drops its zone: the table view reads it with its zone instead), an
    /// object or a collection (its constructor is SQL, not a value), a BLOB
    /// past what a literal holds.
    fn unwritable(&self, value: &CellValue, column: &ColumnInfo) -> Option<String> {
        let ty = base_type(&column.data_type);
        let name = &column.name;
        let size = match value {
            CellValue::Text(text) => text.len(),
            CellValue::Bytes(bytes) => bytes.len(),
            _ => return None,
        };
        if matches!(ty.as_str(), "CLOB" | "NCLOB" | "BLOB" | "LONG" | "LONG RAW")
            && size >= CELL_LIMIT - 4
        {
            return Some(format!(
                "The value of column “{name}” was read only in part (its first {} MiB): Kerno \
                 cannot write it back or match it. Change it with an UPDATE of your own.",
                CELL_LIMIT / (1024 * 1024)
            ));
        }
        if matches!(ty.as_str(), "BLOB" | "RAW")
            && matches!(value, CellValue::Bytes(_))
            && size > 2000
        {
            return Some(format!(
                "The value of column “{name}” has more than 2,000 bytes, more than an Oracle \
                 literal holds: Kerno cannot write it. Load it with your own statement \
                 (DBMS_LOB) instead."
            ));
        }
        if let CellValue::Text(text) = value {
            if ty == "TIMESTAMP WITH TIME ZONE" && text.trim().ends_with(" UTC") {
                return Some(format!(
                    "The value of column “{name}” is shown as its instant in UTC: Oracle's \
                     driver does not give its time zone, so Kerno cannot write it back as \
                     stored. The table's data view reads it with its zone: edit it there."
                ));
            }
            if is_object(column) {
                return Some(format!(
                    "Column “{name}” holds a value of the type {}, whose text is its \
                     constructor: Kerno does not write it as a value. Use an SQL expression \
                     (the cell editor's SQL toggle), such as {}.",
                    column.data_type, text
                ));
            }
        }
        None
    }

    /// `TIMESTAMP WITH TIME ZONE` with its zone as stored (`TZR`: the region
    /// or the offset), which the driver would drop (D-155), so that an edit
    /// writes back exactly what was shown; JSON as the server writes it
    /// (`JSON_SERIALIZE`: the driver loses the order of the keys).
    fn select_column(&self, column: &ColumnInfo) -> Option<String> {
        let ident = self.quote_ident(&column.name);
        match base_type(&column.data_type).as_str() {
            "TIMESTAMP WITH TIME ZONE" => {
                Some(format!("TO_CHAR({ident}, 'YYYY-MM-DD HH24:MI:SS.FF9 TZR')"))
            }
            "JSON" => Some(format!("JSON_SERIALIZE({ident} RETURNING CLOB)")),
            _ => None,
        }
    }

    /// Oracle has no `DEFAULT VALUES`: the first column that is written
    /// takes `DEFAULT`, and the others theirs.
    fn insert_defaults_for(&self, table: &TableRef, columns: &[ColumnInfo]) -> String {
        let first = columns
            .iter()
            .find(|c| !matches!(c.generation, Some(ColumnGeneration::Virtual(_))))
            .map_or_else(|| "ROWID".into(), |c| self.quote_ident(&c.name));
        format!(
            "INSERT INTO {} ({first}) VALUES (DEFAULT)",
            self.table_name(table)
        )
    }

    fn insert_defaults(&self, table: &TableRef) -> String {
        // Without the columns there is no column to name: the server
        // refuses this (ORA-00926), never inserts something else.
        format!("INSERT INTO {} VALUES (DEFAULT)", self.table_name(table))
    }

    /// A table without a key is edited through its `ROWID` (as DBeaver's
    /// `oracle.support.rowid`), with every value the row was read with that
    /// `=` can compare: a row another session changed since, or one that
    /// moved (a `ROWID` is reused after a delete), is changed by no
    /// statement, and the apply says so. What it costs: the `WHERE` names
    /// every column, and a change to a LOB, JSON or object column alone is
    /// not seen. A table that has a key is matched by the key alone, as on
    /// the other engines. (`ORA_ROWSCN` was not chosen: it is per block
    /// unless the table was created with `ROWDEPENDENCIES`.)
    fn keyless_identity(&self, structure: &TableStructure) -> Option<Vec<String>> {
        let mut identity = vec!["ROWID".to_string()];
        identity.extend(
            (structure.columns.iter())
                .filter(|column| compares(column))
                .map(|column| column.name.clone()),
        );
        Some(identity)
    }

    /// Renamed with `ALTER … RENAME TO` where Oracle has it: tables,
    /// indexes, triggers. Views and sequences are renamed only by `RENAME`,
    /// in the connected user's own schema; materialized views, routines,
    /// packages, types, users and databases not at all: each refused in words.
    fn rename_sql(&self, object: &ObjectRef, new_name: &str) -> Result<String> {
        let to = self.quote_ident(self.checked("an object", new_name)?);
        match object {
            ObjectRef::Relation(table, kind) if kind.is_table() => Ok(format!(
                "ALTER TABLE {} RENAME TO {to}",
                self.qualified(&table.schema, &table.name)?
            )),
            ObjectRef::Index { table, name } => Ok(format!(
                "ALTER INDEX {} RENAME TO {to}",
                self.qualified(&table.schema, name)?
            )),
            ObjectRef::Trigger { table, name } => Ok(format!(
                "ALTER TRIGGER {} RENAME TO {to}",
                self.qualified(&table.schema, name)?
            )),
            ObjectRef::Relation(_, RelationKind::View) | ObjectRef::Sequence(_) => {
                Err(Error::Unsupported(RENAME_BY_OWNER.into()))
            }
            _ => Err(Error::Unsupported(NO_RENAME.into())),
        }
    }

    /// `DROP …` of the object alone. A table goes to the recycle bin
    /// (`FLASHBACK TABLE … TO BEFORE DROP` brings it back, its indexes under
    /// their recycle-bin names `BIN$…`, verified): no `PURGE`, the careful
    /// side; a package is its specification and body; a user's drop is
    /// refused by the server while the user owns objects.
    fn drop_sql(&self, object: &ObjectRef) -> Result<String> {
        Ok(match object {
            ObjectRef::Relation(table, kind) => format!(
                "DROP {} {}",
                match kind {
                    RelationKind::View => "VIEW",
                    RelationKind::MaterializedView => "MATERIALIZED VIEW",
                    _ => "TABLE",
                },
                self.qualified(&table.schema, &table.name)?
            ),
            ObjectRef::Routine {
                schema,
                name,
                kind,
                identity_arguments,
            } => format!(
                "DROP {} {}",
                match (identity_arguments.as_str(), kind) {
                    (PACKAGE, _) => "PACKAGE",
                    (_, RoutineKind::Procedure) => "PROCEDURE",
                    _ => "FUNCTION",
                },
                self.qualified(schema, name)?
            ),
            ObjectRef::Sequence(sequence) => {
                format!(
                    "DROP SEQUENCE {}",
                    self.qualified(&sequence.schema, &sequence.name)?
                )
            }
            ObjectRef::Type(ty) => format!("DROP TYPE {}", self.qualified(&ty.schema, &ty.name)?),
            ObjectRef::Trigger { table, name } => {
                format!("DROP TRIGGER {}", self.qualified(&table.schema, name)?)
            }
            ObjectRef::Index { table, name } => {
                format!("DROP INDEX {}", self.qualified(&table.schema, name)?)
            }
            ObjectRef::Schema(name) => format!(
                "DROP USER {}",
                self.quote_ident(self.checked("a user", name)?)
            ),
            ObjectRef::Database(_) => {
                return Err(Error::Unsupported(
                    "a pluggable database is created and dropped by the database's administrator"
                        .into(),
                ));
            }
            ObjectRef::Event(_) => return Err(Error::Unsupported("scheduled events".into())),
        })
    }

    /// The optimizer's count (`NUM_ROWS`), a statistic of the last time the
    /// table was analysed: an estimate; NULL when it never was.
    fn estimated_rows_sql(&self, table: &TableRef) -> String {
        format!(
            "SELECT num_rows FROM SYS.ALL_TABLES WHERE owner = {} AND table_name = {}",
            self.quote_string(&table.schema),
            self.quote_string(&table.name)
        )
    }

    /// `ALTER SYSTEM CANCEL SQL` (18c and later) for the session `sid,serial`
    /// (column 0 of the sessions view); it needs `ALTER SYSTEM`.
    fn cancel_session_sql(&self, id: &str) -> Result<String> {
        let (sid, serial) = session_id(id)?;
        Ok(format!("ALTER SYSTEM CANCEL SQL '{sid}, {serial}'"))
    }

    /// `ALTER SYSTEM KILL SESSION … IMMEDIATE`, which rolls the session's
    /// transaction back; it needs `ALTER SYSTEM`.
    fn terminate_session_sql(&self, id: &str) -> Result<String> {
        let (sid, serial) = session_id(id)?;
        Ok(format!(
            "ALTER SYSTEM KILL SESSION '{sid},{serial}' IMMEDIATE"
        ))
    }

    /// Analyze is Oracle's statistics gathering (`DBMS_STATS`, DBeaver's
    /// "Gather statistics", D-177): of a table, or of every table of a
    /// schema. Called as SQL (`CALL`), where `SYS.` is read as the schema
    /// whatever the current schema holds (D-161).
    fn maintenance_sql(
        &self,
        tool: &kerno_core::maintenance::Maintenance,
        target: &ObjectRef,
    ) -> Result<kerno_core::maintenance::MaintenanceSql> {
        use kerno_core::maintenance::{Maintenance, MaintenanceSql};
        let sql = match (tool, target) {
            (Maintenance::Analyze, ObjectRef::Relation(table, RelationKind::Table)) => format!(
                "CALL SYS.DBMS_STATS.GATHER_TABLE_STATS({}, {})",
                self.quote_string(&table.schema),
                self.quote_string(&table.name)
            ),
            (Maintenance::Analyze, ObjectRef::Schema(schema)) => format!(
                "CALL SYS.DBMS_STATS.GATHER_SCHEMA_STATS({})",
                self.quote_string(schema)
            ),
            _ => {
                return Err(Error::Unsupported(
                    "this tool on Oracle (Analyze gathers statistics)".into(),
                ));
            }
        };
        Ok(MaintenanceSql {
            sql,
            returns_rows: false,
            autocommit: true,
        })
    }

    /// A schema is a user: one that nobody logs in as (`NO AUTHENTICATION`,
    /// 18c and later) holds objects, as the fixture's `SHOP`. A user who
    /// logs in is [`create_user_sql`]'s, with its password.
    fn create_schema_sql(&self, name: &str) -> Result<String> {
        Ok(format!(
            "CREATE USER {} NO AUTHENTICATION",
            self.quote_ident(self.checked("a user", name)?)
        ))
    }

    fn create_database_with_sql(&self, _name: &str, _options: &DatabaseOptions) -> Result<String> {
        Err(Error::Unsupported(
            "a pluggable database is created by the database's administrator, not from a \
             connection to it"
                .into(),
        ))
    }

    fn properties_sql(&self, table: &TableRef, kind: RelationKind) -> Option<String> {
        let (schema, name) = (
            self.quote_string(&table.schema),
            self.quote_string(&table.name),
        );
        Some(match kind {
            RelationKind::View => format!(
                "\
SELECT o.status AS \"Status\",
       TO_CHAR(o.created, 'YYYY-MM-DD HH24:MI:SS') AS \"Created\",
       TO_CHAR(o.last_ddl_time, 'YYYY-MM-DD HH24:MI:SS') AS \"Changed\",
       v.read_only AS \"Read only\",
       c.comments AS \"Comment\"
FROM SYS.ALL_OBJECTS o
JOIN SYS.ALL_VIEWS v ON v.owner = o.owner AND v.view_name = o.object_name
LEFT JOIN SYS.ALL_TAB_COMMENTS c ON c.owner = o.owner AND c.table_name = o.object_name
WHERE o.owner = {schema} AND o.object_name = {name} AND o.object_type = 'VIEW'"
            ),
            _ => format!(
                "\
SELECT o.object_type AS \"Kind\",
       o.status AS \"Status\",
       t.num_rows AS \"Estimated rows\",
       TO_CHAR(t.last_analyzed, 'YYYY-MM-DD HH24:MI:SS') AS \"Analysed\",
       t.tablespace_name AS \"Tablespace\",
       t.partitioned AS \"Partitioned\",
       t.temporary AS \"Temporary\",
       t.iot_type AS \"Organised by index\",
       t.compression AS \"Compression\",
       t.row_movement AS \"Row movement\",
       TO_CHAR(o.created, 'YYYY-MM-DD HH24:MI:SS') AS \"Created\",
       TO_CHAR(o.last_ddl_time, 'YYYY-MM-DD HH24:MI:SS') AS \"Changed\",
       c.comments AS \"Comment\"
FROM SYS.ALL_OBJECTS o
JOIN SYS.ALL_TABLES t ON t.owner = o.owner AND t.table_name = o.object_name
LEFT JOIN SYS.ALL_TAB_COMMENTS c ON c.owner = o.owner AND c.table_name = o.object_name
WHERE o.owner = {schema} AND o.object_name = {name} AND o.object_type IN ('TABLE', 'MATERIALIZED VIEW')
  AND ROWNUM = 1"
            ),
        })
    }

    /// The database the session is in (the pluggable database's name).
    fn database_properties_sql(&self, database: &str) -> Option<String> {
        Some(format!(
            "\
SELECT SYS_CONTEXT('USERENV', 'CON_NAME') AS \"Container\",
       SYS_CONTEXT('USERENV', 'DB_NAME') AS \"Database\",
       (SELECT value FROM SYS.NLS_DATABASE_PARAMETERS WHERE parameter = 'NLS_CHARACTERSET') AS \"Character set\",
       (SELECT value FROM SYS.NLS_DATABASE_PARAMETERS WHERE parameter = 'NLS_NCHAR_CHARACTERSET') AS \"National character set\",
       (SELECT value FROM SYS.NLS_DATABASE_PARAMETERS WHERE parameter = 'NLS_RDBMS_VERSION') AS \"Release\",
       DBTIMEZONE AS \"Time zone\"
FROM SYS.DUAL
WHERE SYS_CONTEXT('USERENV', 'CON_NAME') = {}",
            self.quote_string(database)
        ))
    }

    /// A schema is a user (`ALL_USERS`: what any user may read).
    fn schema_properties_sql(&self, schema: &str) -> Option<String> {
        let schema = self.quote_string(schema);
        Some(format!(
            "\
SELECT TO_CHAR(u.created, 'YYYY-MM-DD HH24:MI:SS') AS \"Created\",
       u.oracle_maintained AS \"Oracle maintained\",
       (SELECT COUNT(*) FROM SYS.ALL_TABLES t WHERE t.owner = u.username) AS \"Tables\",
       (SELECT COUNT(*) FROM SYS.ALL_VIEWS v WHERE v.owner = u.username) AS \"Views\",
       (SELECT COUNT(*) FROM SYS.ALL_OBJECTS o WHERE o.owner = u.username
        AND o.object_type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE')) AS \"Routines and packages\",
       (SELECT COUNT(*) FROM SYS.ALL_OBJECTS o WHERE o.owner = u.username
        AND o.status = 'INVALID') AS \"Invalid objects\"
FROM SYS.ALL_USERS u
WHERE u.username = {schema}"
        ))
    }

    /// The edited source of a view, a routine, a package or a trigger as
    /// `CREATE OR REPLACE` (which keeps its grants): `DBMS_METADATA` already
    /// writes it so; a `CREATE` without it is given one.
    fn replace_source_sql(&self, object: &ObjectRef, ddl: &str) -> Result<String> {
        match object {
            ObjectRef::Relation(_, RelationKind::View)
            | ObjectRef::Routine { .. }
            | ObjectRef::Trigger { .. }
            | ObjectRef::Type(_) => {}
            _ => {
                return Err(Error::Unsupported(
                    "editing the source of this kind of object".into(),
                ));
            }
        }
        let tokens = kerno_core::sql::lex(ddl, LexRules::ORACLE);
        let mut words = tokens
            .iter()
            .filter(|t| t.kind == kerno_core::sql::TokenKind::Word);
        match (words.next(), words.next()) {
            (Some(create), next)
                if ddl[create.range.clone()].eq_ignore_ascii_case("CREATE")
                    && !next.is_some_and(|or| ddl[or.range.clone()].eq_ignore_ascii_case("OR")) =>
            {
                Ok(format!(
                    "{}CREATE OR REPLACE{}",
                    &ddl[..create.range.start],
                    &ddl[create.range.end..]
                ))
            }
            _ => Ok(ddl.to_string()),
        }
    }

    /// `CREATE TABLE` with its key and foreign keys, then its indexes in the
    /// table's schema, then its comments. DDL commits at once in Oracle:
    /// each statement is applied as it runs.
    fn create_table_sql(&self, draft: &TableDraft) -> Result<Vec<String>> {
        let table = &draft.table;
        let mut items = Vec::new();
        for column in &draft.columns {
            items.push(self.column_sql(column)?);
        }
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
            self.qualified(&table.schema, &table.name)?,
            items.join(",\n    ")
        )];
        for index in &draft.indexes {
            statements.push(self.create_index_sql(table, index)?);
        }
        if present(&draft.comment).is_some() {
            statements.push(self.comment_sql(table, None, &draft.comment)?);
        }
        for column in draft
            .columns
            .iter()
            .filter(|c| present(&c.comment).is_some())
        {
            statements.push(self.comment_sql(table, Some(&column.name), &column.comment)?);
        }
        Ok(statements)
    }

    /// One statement per action: `ADD`, `MODIFY` (type, default, NULL,
    /// identity kind or `DROP IDENTITY`), `RENAME COLUMN`, `DROP COLUMN`,
    /// `COMMENT ON`. Refused in words: a column made an identity, a column
    /// moved, a foreign key's `ON UPDATE`.
    fn alter_table_sql(&self, table: &TableRef, changes: &[TableChange]) -> Result<Vec<String>> {
        let name = self.qualified(&table.schema, &table.name)?;
        let alter = |action: String| format!("ALTER TABLE {name} {action}");
        let mut statements = Vec::new();
        for change in changes {
            match change {
                TableChange::RenameTable { to } => statements.push(alter(format!(
                    "RENAME TO {}",
                    self.quote_ident(self.checked("a table", to)?)
                ))),
                TableChange::SetTableComment(comment) => {
                    statements.push(self.comment_sql(table, None, comment)?);
                }
                TableChange::DropForeignKey(key) | TableChange::DropPrimaryKey(key) => {
                    statements.push(alter(format!("DROP CONSTRAINT {}", self.quote_ident(key))));
                }
                TableChange::DropIndex(index) => {
                    statements.push(self.drop_sql(&ObjectRef::Index {
                        table: table.clone(),
                        name: index.clone(),
                    })?)
                }
                TableChange::DropColumn(column) => {
                    statements.push(alter(format!("DROP COLUMN {}", self.quote_ident(column))));
                }
                TableChange::RenameColumn { from, to } => statements.push(alter(format!(
                    "RENAME COLUMN {} TO {}",
                    self.quote_ident(from),
                    self.quote_ident(self.checked("a column", to)?)
                ))),
                TableChange::AddColumn(column) => {
                    statements.push(alter(format!("ADD {}", self.column_sql(column)?)));
                    if present(&column.comment).is_some() {
                        statements.push(self.comment_sql(
                            table,
                            Some(&column.name),
                            &column.comment,
                        )?);
                    }
                }
                TableChange::AlterColumn {
                    name: column,
                    from,
                    to,
                } => {
                    statements.extend(self.modify_column(&name, column, from, to)?);
                    if present(&from.comment) != present(&to.comment) {
                        statements.push(self.comment_sql(table, Some(column), &to.comment)?);
                    }
                }
                TableChange::AddPrimaryKey(columns) => statements.push(alter(format!(
                    "ADD PRIMARY KEY {}",
                    column_list(self, columns)
                ))),
                TableChange::AddIndex(index) => {
                    statements.push(self.create_index_sql(table, index)?)
                }
                TableChange::AddForeignKey(key) => {
                    statements.push(alter(format!("ADD {}", self.foreign_key_sql(key)?)));
                }
                TableChange::MoveColumn { .. } => {
                    return Err(Error::Unsupported(
                        "Oracle cannot move a column: its place is fixed when it is added. \
                         Recreate the table, or read it through a view, to change the order."
                            .into(),
                    ));
                }
            }
        }
        Ok(statements)
    }

    /// Oracle has two: `READ COMMITTED` (its default) and `SERIALIZABLE`.
    fn isolation_levels(&self) -> &'static [IsolationLevel] {
        &[IsolationLevel::ReadCommitted, IsolationLevel::Serializable]
    }

    /// For the session's next transactions: `READ COMMITTED` with its space
    /// (`READ_COMMITTED` is ORA-02183, asked; the base wrote it so).
    fn set_isolation_sql(&self, level: IsolationLevel) -> String {
        format!("ALTER SESSION SET ISOLATION_LEVEL = {}", level.sql())
    }

    /// Oracle keeps a session's level where only a user who may read
    /// `V$TRANSACTION` sees it, and only inside a transaction (its `FLAG`):
    /// this answers Oracle's default, whatever `set_isolation_sql` set (D-161).
    fn isolation_sql(&self) -> &'static str {
        "SELECT 'READ COMMITTED' FROM SYS.DUAL"
    }

    /// Oracle has no `BEGIN` (it opens a PL/SQL block): `SET TRANSACTION`
    /// begins one, and tells the session not to commit after each
    /// statement ([`crate::OracleSession`]).
    fn begin_sql(&self) -> &'static str {
        "SET TRANSACTION READ WRITE"
    }

    /// `SAVEPOINT` and `ROLLBACK TO SAVEPOINT` are the standard's (the
    /// defaults); a savepoint ends with its transaction: there is no
    /// `RELEASE`.
    fn release_savepoint_sql(&self, _name: &str) -> Option<String> {
        None
    }

    /// DDL commits the open transaction, before and after it.
    fn transactional_ddl(&self) -> bool {
        false
    }

    /// `''` is NULL in Oracle (`SELECT ''`, a bound `''`; verified, K89).
    fn empty_string_is_null(&self) -> bool {
        true
    }

    /// `ROWID` finds a row of a table without a key; a move or a rebuild
    /// of the table changes it.
    fn row_locator(&self) -> Option<&'static str> {
        Some("ROWID")
    }
}

/// The system privileges that write, as `SESSION_PRIVS` names them.
macro_rules! writing_privileges {
    () => {
        "(SELECT MIN('has the privilege ' || p.privilege) FROM SYS.SESSION_PRIVS p \
         WHERE (p.privilege LIKE 'CREATE %' OR p.privilege LIKE 'ALTER %' \
           OR p.privilege LIKE 'DROP %' OR p.privilege LIKE 'INSERT %' \
           OR p.privilege LIKE 'UPDATE %' OR p.privilege LIKE 'DELETE %' \
           OR p.privilege LIKE 'EXECUTE ANY%' OR p.privilege LIKE 'GRANT %' \
           OR p.privilege IN ('BECOME USER', 'FLASHBACK ANY TABLE', 'LOCK ANY TABLE', \
             'MERGE ANY VIEW', 'SYSDBA', 'SYSOPER', 'TRUNCATE ANY TABLE')) \
           AND p.privilege <> 'CREATE SESSION')"
    };
}

/// Grants on other users' tables, to the user, `PUBLIC` or a role of the
/// session's (not `PUBLIC`'s on Oracle's own, such as `SYS.PLAN_TABLE$`, a
/// temporary table of each session's); then tables of its own; then what
/// writes without a grant on a table (review of K89 O4, D-166, both seen on
/// the server): `EXECUTE` on another user's routine, which runs with its
/// owner's rights, and a granted role the session has not turned on, which
/// `SET ROLE` turns on in the tab.
macro_rules! writing_grants {
    () => {
        "(SELECT MIN('may ' || t.privilege || ' rows of ' || t.table_schema || '.' || t.table_name) \
         FROM SYS.ALL_TAB_PRIVS t WHERE t.privilege IN ('INSERT', 'UPDATE', 'DELETE') \
           AND (t.grantee IN ('PUBLIC', SYS_CONTEXT('USERENV', 'SESSION_USER')) \
             OR t.grantee IN (SELECT r.role FROM SYS.SESSION_ROLES r)) \
           AND t.table_schema NOT IN (SELECT u.username FROM SYS.ALL_USERS u \
             WHERE u.oracle_maintained = 'Y')), \
         (SELECT 'has tables of its own' FROM SYS.ALL_TABLES a \
          WHERE a.owner = SYS_CONTEXT('USERENV', 'SESSION_USER') AND ROWNUM = 1), \
         (SELECT MIN('may run ' || t.table_schema || '.' || t.table_name) \
          FROM SYS.ALL_TAB_PRIVS t WHERE t.privilege = 'EXECUTE' \
            AND t.type IN ('PROCEDURE', 'FUNCTION', 'PACKAGE', 'TYPE') \
            AND (t.grantee IN ('PUBLIC', SYS_CONTEXT('USERENV', 'SESSION_USER')) \
              OR t.grantee IN (SELECT r.role FROM SYS.SESSION_ROLES r)) \
            AND t.table_schema NOT IN (SELECT u.username FROM SYS.ALL_USERS u \
              WHERE u.oracle_maintained = 'Y')), \
         (SELECT MIN('may turn on the role ' || r.granted_role) FROM SYS.USER_ROLE_PRIVS r \
          WHERE r.granted_role NOT IN (SELECT s.role FROM SYS.SESSION_ROLES s))"
    };
}

/// `write_rights_sql` before 23ai; `none` ([`kerno_core::dialect::NO_WRITE_RIGHTS`]) when no
/// right is found, which the app reads as "nothing to say" (a NULL is "could
/// not check", D-160).
const RIGHTS: &str = concat!(
    "SELECT COALESCE(",
    writing_privileges!(),
    ", ",
    writing_grants!(),
    ", 'none') FROM SYS.DUAL"
);

/// `write_rights_sql` on 23ai: a read-only user first (`READ_ONLY`: it can
/// write nothing, `none`), and the schema privileges
/// (`SESSION_SCHEMA_PRIVS`), both 23ai's.
const RIGHTS_23: &str = concat!(
    "SELECT CASE WHEN (SELECT u.read_only FROM SYS.USER_USERS u ",
    "WHERE u.username = SYS_CONTEXT('USERENV', 'SESSION_USER')) = 'YES' THEN 'none' ELSE COALESCE(",
    writing_privileges!(),
    ", (SELECT MIN('has the privilege ' || s.privilege || ' on schema ' || s.schema) ",
    "FROM SYS.SESSION_SCHEMA_PRIVS s ",
    "WHERE s.privilege NOT LIKE 'SELECT %' AND s.privilege NOT LIKE 'READ %'), ",
    writing_grants!(),
    ", 'none') END FROM SYS.DUAL"
);

/// A zone as `TZR` writes it: an offset `+02:00` or a region name.
fn zone_text(zone: &str) -> bool {
    !zone.is_empty()
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | ':' | '/' | '_'))
}

/// `sid,serial` (spaces allowed), both numbers.
fn session_id(id: &str) -> Result<(u64, u64)> {
    let refuse = || {
        Error::Config(format!(
            "“{}” is not an Oracle session (sid,serial#)",
            id.trim()
        ))
    };
    let (sid, serial) = id.split_once(',').ok_or_else(refuse)?;
    Ok((
        sid.trim().parse().map_err(|_| refuse())?,
        serial.trim().parse().map_err(|_| refuse())?,
    ))
}

impl OracleDialect {
    /// A string literal, in pieces of [`PIECE`] characters joined by `||`
    /// inside `wrap` (`TO_CLOB`) when one literal would not hold it.
    fn long_string(&self, text: &str, wrap: &str) -> String {
        if text.len() <= 4000 {
            return self.quote_string(text);
        }
        let chars: Vec<char> = text.chars().collect();
        chars
            .chunks(PIECE)
            .map(|piece| {
                format!(
                    "{wrap}({})",
                    self.quote_string(&piece.iter().collect::<String>())
                )
            })
            .collect::<Vec<_>>()
            .join(" || ")
    }

    /// National text: `N'…'` when it is ASCII, else `UNISTR('…')` with every
    /// other character as its UTF-16 escapes, which no character set of the
    /// database can change.
    fn national(&self, text: &str) -> String {
        if text.is_ascii() {
            return format!("N{}", self.long_string(text, "TO_NCLOB"));
        }
        let chars: Vec<char> = text.chars().collect();
        let pieces: Vec<String> = chars
            .chunks(PIECE / 2)
            .map(|piece| {
                let mut escaped = String::new();
                for c in piece {
                    match c {
                        '\\' => escaped.push_str("\\005C"),
                        '\'' => escaped.push_str("''"),
                        c if c.is_ascii() && !c.is_ascii_control() => escaped.push(*c),
                        c => {
                            let mut units = [0u16; 2];
                            for unit in c.encode_utf16(&mut units) {
                                escaped.push_str(&format!("\\{unit:04X}"));
                            }
                        }
                    }
                }
                format!("UNISTR('{escaped}')")
            })
            .collect();
        match pieces.len() {
            1 => pieces.into_iter().next().unwrap_or_default(),
            _ => pieces
                .into_iter()
                .map(|piece| format!("TO_NCLOB({piece})"))
                .collect::<Vec<_>>()
                .join(" || "),
        }
    }
}

/// What the form for a user who logs in asks (K89 O5c, D-178).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct NewUser {
    pub name: String,
    pub password: String,
    /// `DEFAULT TABLESPACE`; the database's default when `None`.
    pub default_tablespace: Option<String>,
    /// `TEMPORARY TABLESPACE`; the database's default when `None`.
    pub temporary_tablespace: Option<String>,
    /// `QUOTA … ON` the default tablespace: `UNLIMITED` or a size (`100M`).
    pub quota: Option<String>,
    /// System privileges and roles granted after `CREATE SESSION`.
    pub grants: Vec<String>,
    /// `ACCOUNT LOCK`.
    pub locked: bool,
    /// `PASSWORD EXPIRE`: the user changes it at first login.
    pub expired: bool,
}

/// The password never appears in a `Debug` of the form's values.
impl std::fmt::Debug for NewUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewUser")
            .field("name", &self.name)
            .field("password", &"***")
            .field("default_tablespace", &self.default_tablespace)
            .field("temporary_tablespace", &self.temporary_tablespace)
            .field("quota", &self.quota)
            .field("grants", &self.grants)
            .field("locked", &self.locked)
            .field("expired", &self.expired)
            .finish()
    }
}

/// What changes an existing user (`ALTER USER`), from its schema's menu.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UserChange {
    pub name: String,
    /// A new password; unchanged when `None`.
    pub password: Option<String>,
    /// `ACCOUNT LOCK` (`Some(true)`) or `UNLOCK`; unchanged when `None`.
    pub locked: Option<bool>,
    /// `PASSWORD EXPIRE`.
    pub expire: bool,
    /// `QUOTA … ON tablespace`, both given or neither.
    pub quota: Option<(String, String)>,
}

impl std::fmt::Debug for UserChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserChange")
            .field("name", &self.name)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("locked", &self.locked)
            .field("expire", &self.expire)
            .field("quota", &self.quota)
            .finish()
    }
}

/// What the preview shows in place of a password.
pub const MASK: &str = "***";

/// A password Oracle takes in `IDENTIFIED BY "…"`: not empty, no double
/// quote (it would end the identifier), no NUL.
fn checked_password(password: &str) -> Result<&str> {
    if password.is_empty() || password.contains(['"', '\0']) {
        return Err(Error::Config(
            "an Oracle password cannot be empty or hold a double quote".into(),
        ));
    }
    Ok(password)
}

/// `UNLIMITED`, or a whole number with an optional `K`, `M`, `G`, `T` or
/// `P` (Oracle's size clause).
fn checked_quota(quota: &str) -> Result<String> {
    let quota = quota.trim().to_ascii_uppercase();
    let digits = quota.trim_end_matches(['K', 'M', 'G', 'T', 'P']);
    let unit = quota.len() - digits.len();
    let size = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) && unit <= 1;
    if quota == "UNLIMITED" || size {
        return Ok(quota);
    }
    Err(Error::Config(format!(
        "“{quota}” is not a quota: write UNLIMITED or a size such as 100M"
    )))
}

/// A privilege or role name as the form gives it: capitals, spaces and `_`.
fn checked_grant(grant: &str) -> Result<&str> {
    let plain = grant
        .chars()
        .all(|c| c.is_ascii_uppercase() || c == ' ' || c == '_');
    if !plain || grant.trim().is_empty() {
        return Err(Error::Config(format!(
            "“{grant}” is not a privilege or role name"
        )));
    }
    Ok(grant)
}

/// The statements that create a user who logs in, with its password, its
/// tablespaces and quota, its account state and the grants given
/// (`CREATE SESSION` and what the form ticked): `run` is sent, `shown` is what
/// the preview, the history and the logs hold, the password written `"***"`
/// (D-161, D-178). A password with `"` cannot be written in `IDENTIFIED BY
/// "…"` and is refused.
pub fn create_user_sql(user: &NewUser) -> Result<CreateUser> {
    let dialect = OracleDialect::default();
    let name = dialect.quote_ident(dialect.checked("a user", user.name.trim())?);
    let password = checked_password(&user.password)?;
    let mut clauses = String::new();
    let tablespace = |what: &str, value: &Option<String>| -> Result<Option<String>> {
        match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => Ok(Some(
                dialect
                    .quote_ident(dialect.checked(what, value)?)
                    .to_string(),
            )),
            None => Ok(None),
        }
    };
    let default = tablespace("a tablespace", &user.default_tablespace)?;
    if let Some(default) = &default {
        clauses.push_str(&format!(" DEFAULT TABLESPACE {default}"));
    }
    if let Some(temporary) = tablespace("a tablespace", &user.temporary_tablespace)? {
        clauses.push_str(&format!(" TEMPORARY TABLESPACE {temporary}"));
    }
    match (
        user.quota
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty()),
        &default,
    ) {
        (Some(quota), Some(default)) => {
            clauses.push_str(&format!(" QUOTA {} ON {default}", checked_quota(quota)?));
        }
        (Some(_), None) => {
            return Err(Error::Config(
                "a quota is given on a tablespace: choose the default tablespace".into(),
            ));
        }
        (None, _) => {}
    }
    if user.expired {
        clauses.push_str(" PASSWORD EXPIRE");
    }
    if user.locked {
        clauses.push_str(" ACCOUNT LOCK");
    }
    let create =
        |password: &str| format!("CREATE USER {name} IDENTIFIED BY \"{password}\"{clauses}");
    let mut privileges = vec!["CREATE SESSION".to_string()];
    for grant in &user.grants {
        let grant = checked_grant(grant.trim())?.to_string();
        if !privileges.contains(&grant) {
            privileges.push(grant);
        }
    }
    let grant = format!("GRANT {} TO {name}", privileges.join(", "));
    Ok(CreateUser {
        run: vec![create(password), grant.clone()],
        shown: vec![create(MASK), grant],
    })
}

/// The statement that changes a user from its schema's menu: a new password,
/// the account locked or unlocked, the password expired, a quota on a
/// tablespace. `None` when nothing is asked.
pub fn alter_user_sql(change: &UserChange) -> Result<Option<CreateUser>> {
    let dialect = OracleDialect::default();
    let name = dialect.quote_ident(dialect.checked("a user", change.name.trim())?);
    let password = change
        .password
        .as_deref()
        .map(checked_password)
        .transpose()?;
    let mut clauses = String::new();
    if let Some((tablespace, quota)) = &change.quota {
        let tablespace = dialect.quote_ident(dialect.checked("a tablespace", tablespace.trim())?);
        clauses.push_str(&format!(" QUOTA {} ON {tablespace}", checked_quota(quota)?));
    }
    if change.expire {
        clauses.push_str(" PASSWORD EXPIRE");
    }
    match change.locked {
        Some(true) => clauses.push_str(" ACCOUNT LOCK"),
        Some(false) => clauses.push_str(" ACCOUNT UNLOCK"),
        None => {}
    }
    if password.is_none() && clauses.is_empty() {
        return Ok(None);
    }
    let alter = |password: Option<&str>| match password {
        Some(password) => format!("ALTER USER {name} IDENTIFIED BY \"{password}\"{clauses}"),
        None => format!("ALTER USER {name}{}", clauses),
    };
    Ok(Some(CreateUser {
        run: vec![alter(password)],
        shown: vec![alter(password.map(|_| MASK))],
    }))
}

/// The tablespaces a user can be given, with whether each is temporary
/// (`USER_TABLESPACES`: all of them for an administrator).
pub const TABLESPACES_SQL: &str =
    "SELECT tablespace_name, contents FROM user_tablespaces ORDER BY tablespace_name";

/// The statement that compiles again an object of `schema` the catalog
/// lists as invalid (`SchemaObjects::invalid`): `ALTER … COMPILE`, a
/// package's body with `COMPILE BODY`. Its errors are read after it as after
/// any PL/SQL `CREATE` (`ALL_ERRORS`).
pub fn compile_sql(schema: &str, object: &kerno_core::schema::InvalidObject) -> Result<String> {
    let dialect = OracleDialect::default();
    let (kind, rest) = match object.kind.as_str() {
        "PACKAGE BODY" => ("PACKAGE", " COMPILE BODY"),
        "TYPE BODY" => ("TYPE", " COMPILE BODY"),
        kind @ ("VIEW" | "MATERIALIZED VIEW" | "PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER"
        | "TYPE" | "SYNONYM") => (kind, " COMPILE"),
        other => {
            return Err(Error::Unsupported(format!(
                "Oracle compiles no {}",
                other.to_lowercase()
            )));
        }
    };
    Ok(format!(
        "ALTER {kind} {}{rest}",
        dialect.qualified(schema, &object.name)?
    ))
}

/// What [`create_user_sql`] and [`alter_user_sql`] write.
#[derive(Clone, PartialEq, Eq)]
pub struct CreateUser {
    /// The statements sent to the server, the password in the first.
    pub run: Vec<String>,
    /// The same, the password masked: what anything else may keep.
    pub shown: Vec<String>,
}

/// A `Debug` shows what is shown, never what is sent (D-178).
impl std::fmt::Debug for CreateUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateUser")
            .field("shown", &self.shown)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, data_type: &str, kind: TypeKind) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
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
    fn the_read_only_session_comes_with_23ai() {
        for (major, read_only) in [
            (12, false),
            (19, false),
            (21, false),
            (23, true),
            (26, true),
        ] {
            let dialect = OracleDialect { major };
            assert_eq!(
                dialect.read_only_session_sql().is_some(),
                read_only,
                "{major}"
            );
        }
        let d = OracleDialect { major: 23 };
        assert!(d.empty_string_is_null());
        assert_eq!(d.row_locator(), Some("ROWID"));
        assert_eq!(
            d.paged("SELECT 1 FROM dual ", true, 5, 10),
            "SELECT 1 FROM dual OFFSET 10 ROWS FETCH NEXT 5 ROWS ONLY"
        );
        assert_eq!(d.quote_string("it's"), "'it''s'");
        assert_eq!(d.quote_bytes(&[0xde, 0xad]), "HEXTORAW('dead')");
        assert_eq!(d.begin_sql(), "SET TRANSACTION READ WRITE");
        assert_eq!(d.release_savepoint_sql("s"), None);
        assert_eq!(d.savepoint_sql("s"), "SAVEPOINT s");
        assert_eq!(d.rollback_to_savepoint_sql("s"), "ROLLBACK TO SAVEPOINT s");
    }

    /// Bare only when Oracle reads the bare name as that very name; never
    /// folded; a `"` doubled, which the server refuses.
    #[test]
    fn names_are_quoted_only_where_oracle_needs_it() {
        let d = OracleDialect { major: 23 };
        for (name, written) in [
            ("CUSTOMERS", "CUSTOMERS"),
            ("ORDER_ITEMS", "ORDER_ITEMS"),
            ("A$B#1", "A$B#1"),
            ("customers", "\"customers\""),
            ("MixedCase", "\"MixedCase\""),
            ("ORDER", "\"ORDER\""),
            ("DATE", "\"DATE\""),
            ("ROWID", "\"ROWID\""),
            ("CURRENT_DATE", "\"CURRENT_DATE\""),
            ("SYSTIMESTAMP", "\"SYSTIMESTAMP\""),
            ("SESSIONTIMEZONE", "\"SESSIONTIMEZONE\""),
            ("1ST", "\"1ST\""),
            ("_X", "\"_X\""),
            ("A B", "\"A B\""),
            ("ÉTÉ", "\"ÉTÉ\""),
            ("", "\"\""),
            ("a\"b", "\"a\"\"b\""),
        ] {
            assert_eq!(d.quote_ident(name), written, "{name}");
        }
        assert_eq!(
            d.table_name(&TableRef::new("SHOP", "order items")),
            "SHOP.\"order items\""
        );
        // A name Oracle cannot hold is refused in words before anything.
        let refused = d.rename_sql(
            &ObjectRef::Relation(TableRef::new("S", "T"), RelationKind::Table),
            "a\"b",
        );
        assert!(matches!(refused, Err(Error::Config(_))), "{refused:?}");
    }

    #[test]
    fn literals_need_no_session_setting() {
        let d = OracleDialect { major: 23 };
        let text = |t: &str| CellValue::Text(t.into());
        let lit = |value: &str, ty: &str, kind| d.literal(&text(value), &column("c", ty, kind));
        assert_eq!(lit("12.5", "NUMBER(10,2)", TypeKind::Decimal), "12.5");
        assert_eq!(lit("-1E125", "NUMBER", TypeKind::Decimal), "-1E125");
        assert_eq!(lit("3.14", "BINARY_FLOAT", TypeKind::Float), "3.14F");
        assert_eq!(
            lit("Inf", "BINARY_DOUBLE", TypeKind::Float),
            "BINARY_DOUBLE_INFINITY"
        );
        assert_eq!(
            lit("-Inf", "BINARY_FLOAT", TypeKind::Float),
            "-BINARY_FLOAT_INFINITY"
        );
        assert_eq!(
            lit("Nan", "BINARY_DOUBLE", TypeKind::Float),
            "BINARY_DOUBLE_NAN"
        );
        assert_eq!(lit("true", "BOOLEAN", TypeKind::Boolean), "TRUE");
        assert_eq!(
            lit("2024-02-29 13:37:42", "DATE", TypeKind::DateTime),
            "CAST(TIMESTAMP '2024-02-29 13:37:42' AS DATE)"
        );
        assert_eq!(
            lit("2024-02-29", "DATE", TypeKind::DateTime),
            "CAST(TIMESTAMP '2024-02-29 00:00:00' AS DATE)"
        );
        assert_eq!(
            lit("2024-02-29 13:37:42.5", "TIMESTAMP(6)", TypeKind::DateTime),
            "TIMESTAMP '2024-02-29 13:37:42.5'"
        );
        assert_eq!(
            lit(
                "2024-02-29 13:37:42.500000000 +02:00",
                "TIMESTAMP(6) WITH TIME ZONE",
                TypeKind::DateTimeTz
            ),
            "TIMESTAMP '2024-02-29 13:37:42.500000000 +02:00'"
        );
        assert_eq!(
            lit(
                "2024-02-29 12:00:00.000000000 EUROPE/PARIS",
                "TIMESTAMP(6) WITH TIME ZONE",
                TypeKind::DateTimeTz
            ),
            "TIMESTAMP '2024-02-29 12:00:00.000000000 EUROPE/PARIS'"
        );
        assert_eq!(
            lit(
                "2024-02-29 11:37:42 UTC",
                "TIMESTAMP(6) WITH LOCAL TIME ZONE",
                TypeKind::DateTimeTz
            ),
            "TIMESTAMP '2024-02-29 11:37:42 UTC'"
        );
        assert_eq!(
            lit(
                "+03 04:05:06.789000000",
                "INTERVAL DAY(3) TO SECOND(6)",
                TypeKind::Interval
            ),
            "INTERVAL '+03 04:05:06.789000000' DAY(9) TO SECOND(9)"
        );
        assert_eq!(
            lit("-01-02", "INTERVAL YEAR(4) TO MONTH", TypeKind::Interval),
            "INTERVAL '-01-02' YEAR(9) TO MONTH"
        );
        assert_eq!(lit("", "VARCHAR2(10 BYTE)", TypeKind::Text), "NULL");
        assert_eq!(lit("it's", "VARCHAR2(10 BYTE)", TypeKind::Text), "'it''s'");
        assert_eq!(lit("abc", "NVARCHAR2(10)", TypeKind::Text), "N'abc'");
        assert_eq!(
            lit("é€😀\\'", "NVARCHAR2(10)", TypeKind::Text),
            "UNISTR('\\00E9\\20AC\\D83D\\DE00\\005C''')"
        );
        assert_eq!(
            lit("AAASClAAYAAAATUAAA", "ROWID", TypeKind::Other),
            "CHARTOROWID('AAASClAAYAAAATUAAA')"
        );
        assert_eq!(
            lit("[1.5,2]", "VECTOR", TypeKind::Array),
            "TO_VECTOR('[1.5,2]')"
        );
        assert_eq!(
            lit("{\"a\":1}", "JSON", TypeKind::Json),
            "JSON('{\"a\":1}')"
        );
        // Text longer than a literal holds, in pieces.
        let long = "x".repeat(4500);
        let written = lit(&long, "CLOB", TypeKind::Text);
        assert!(written.starts_with("TO_CLOB('") && written.matches("TO_CLOB(").count() == 5);
    }

    #[test]
    fn what_is_not_the_stored_value_is_refused() {
        let d = OracleDialect { major: 23 };
        let tz = column("t", "TIMESTAMP(6) WITH TIME ZONE", TypeKind::DateTimeTz);
        assert!(
            d.unwritable(&CellValue::Text("2024-01-01 10:00:00 UTC".into()), &tz)
                .is_some()
        );
        assert!(
            d.unwritable(
                &CellValue::Text("2024-01-01 10:00:00.000000000 +02:00".into()),
                &tz
            )
            .is_none()
        );
        let object = column("a", "\"SHOP\".\"ADDRESS\"", TypeKind::Other);
        assert!(
            d.unwritable(&CellValue::Text("SHOP.ADDRESS('x')".into()), &object)
                .is_some()
        );
        assert!(
            d.unwritable(&CellValue::Expression("SHOP.ADDRESS('x')".into()), &object)
                .is_none()
        );
        let clob = column("c", "CLOB", TypeKind::Text);
        assert!(
            d.unwritable(&CellValue::Text("x".repeat(CELL_LIMIT)), &clob)
                .is_some()
        );
        assert!(
            d.unwritable(&CellValue::Text("x".repeat(100)), &clob)
                .is_none()
        );
        let blob = column("b", "BLOB", TypeKind::Binary);
        assert!(
            d.unwritable(&CellValue::Bytes(vec![1; 2001]), &blob)
                .is_some()
        );
        assert_eq!(
            d.literal(&CellValue::Bytes(vec![1, 2]), &blob),
            "TO_BLOB(HEXTORAW('0102'))"
        );
        // The table view reads what the driver would lose.
        assert_eq!(
            d.select_column(&tz).as_deref(),
            Some("TO_CHAR(\"t\", 'YYYY-MM-DD HH24:MI:SS.FF9 TZR')")
        );
        assert_eq!(
            d.select_column(&column("J", "JSON", TypeKind::Json))
                .as_deref(),
            Some("JSON_SERIALIZE(J RETURNING CLOB)")
        );
    }

    #[test]
    fn a_table_without_a_key_is_found_by_its_rowid_and_its_values() {
        let d = OracleDialect { major: 23 };
        let structure = TableStructure {
            columns: vec![
                column("A", "VARCHAR2(10 BYTE)", TypeKind::Text),
                column("B", "CLOB", TypeKind::Text),
                column("C", "JSON", TypeKind::Json),
                column("D", "NUMBER", TypeKind::Decimal),
            ],
            ..TableStructure::default()
        };
        assert_eq!(
            kerno_core::sql::edits::edit_identity(&d, &structure),
            Some(vec!["ROWID".to_string(), "A".into(), "D".into()])
        );
        let mut keyed = structure.clone();
        keyed.columns[3].primary_key_position = Some(1);
        assert_eq!(
            kerno_core::sql::edits::edit_identity(&d, &keyed),
            Some(vec!["D".to_string()])
        );
        assert_eq!(
            d.insert_defaults_for(&TableRef::new("S", "T"), &structure.columns),
            "INSERT INTO S.T (A) VALUES (DEFAULT)"
        );
        // The core's statements: the ROWID bare, `''` matched as NULL (an
        // empty text is NULL to Oracle) and written NULL.
        use kerno_core::sql::edits::{RowChange, edit_statements};
        let statements = edit_statements(
            &d,
            &TableRef::new("S", "T"),
            &structure.columns,
            &[RowChange::Update {
                key: vec![
                    ("ROWID".into(), CellValue::Text("AAAx".into())),
                    ("A".into(), CellValue::Text(String::new())),
                    ("D".into(), CellValue::Null),
                ],
                set: vec![("A".into(), CellValue::Text(String::new()))],
            }],
        )
        .unwrap();
        assert_eq!(
            statements,
            ["UPDATE S.T SET A = NULL WHERE ROWID = 'AAAx' AND A IS NULL AND D IS NULL"]
        );
        let page = kerno_core::browse::page_sql(
            &d,
            &structure.columns,
            kerno_core::browse::Page {
                table: &TableRef::new("S", "T"),
                filter: &kerno_core::browse::Filter::default(),
                sort: None,
                identity: &["ROWID".to_string(), "A".into()],
                limit: 10,
                offset: 0,
            },
        )
        .unwrap();
        assert_eq!(
            page,
            "SELECT A, B, JSON_SERIALIZE(C RETURNING CLOB) AS C, D, ROWID FROM S.T\n\
             ORDER BY ROWID\nOFFSET 0 ROWS FETCH NEXT 10 ROWS ONLY"
        );
    }

    /// D-163: Oracle's words for what a drop takes along, never a bare
    /// `CASCADE` after any object; a table's drop says the recycle bin.
    /// Mutation: the default's ` CASCADE` kept for a table.
    #[test]
    fn drops_take_along_in_oracle_s_words() {
        let d = OracleDialect::default();
        let table = ObjectRef::Relation(TableRef::new("SHOP", "T"), RelationKind::Table);
        assert_eq!(
            d.drop_cascade_sql(&table).unwrap(),
            "DROP TABLE SHOP.T CASCADE CONSTRAINTS"
        );
        assert_eq!(
            d.drop_cascade_sql(&ObjectRef::Schema("KERNO_TEST_X".into()))
                .unwrap(),
            "DROP USER KERNO_TEST_X CASCADE"
        );
        assert_eq!(
            d.drop_cascade_sql(&ObjectRef::Type(TableRef::new("SHOP", "ADDRESS")))
                .unwrap(),
            "DROP TYPE SHOP.ADDRESS FORCE"
        );
        let view = ObjectRef::Relation(TableRef::new("SHOP", "V"), RelationKind::View);
        assert!(d.drop_cascade_sql(&view).is_err());
        assert_eq!(d.drop_note(&table), Some(RECYCLE_BIN));
        assert_eq!(d.drop_note(&view), None);
    }

    #[test]
    fn sessions_are_signalled_by_sid_and_serial() {
        let d = OracleDialect { major: 23 };
        assert_eq!(
            d.cancel_session_sql("12, 345").unwrap(),
            "ALTER SYSTEM CANCEL SQL '12, 345'"
        );
        assert_eq!(
            d.terminate_session_sql("12,345").unwrap(),
            "ALTER SYSTEM KILL SESSION '12,345' IMMEDIATE"
        );
        for bad in ["12", "a,b", "1,2'; DROP", ""] {
            assert!(d.terminate_session_sql(bad).is_err(), "{bad}");
        }
    }

    /// D-161, D-178: what is sent holds the password, what is shown (and
    /// any `Debug`) holds `"***"`; every clause of the form is written, and
    /// what Oracle cannot take is refused before anything runs.
    #[test]
    fn a_user_s_password_is_never_in_what_is_shown() {
        let user = NewUser {
            name: "kerno_test_u".into(),
            password: "s3cret!".into(),
            default_tablespace: Some("USERS".into()),
            temporary_tablespace: Some("TEMP".into()),
            quota: Some("100m".into()),
            grants: vec!["CREATE TABLE".into(), "CREATE SESSION".into()],
            locked: true,
            expired: true,
        };
        let made = create_user_sql(&user).unwrap();
        let clauses = " DEFAULT TABLESPACE USERS TEMPORARY TABLESPACE TEMP QUOTA 100M ON USERS \
                       PASSWORD EXPIRE ACCOUNT LOCK";
        assert_eq!(
            made.run[0],
            format!("CREATE USER \"kerno_test_u\" IDENTIFIED BY \"s3cret!\"{clauses}")
        );
        assert_eq!(
            made.shown[0],
            format!("CREATE USER \"kerno_test_u\" IDENTIFIED BY \"***\"{clauses}")
        );
        assert_eq!(
            made.shown[1],
            "GRANT CREATE SESSION, CREATE TABLE TO \"kerno_test_u\""
        );
        assert_eq!(made.run[1], made.shown[1]);
        for text in [
            format!("{made:?}"),
            format!("{user:?}"),
            made.shown.join("\n"),
        ] {
            assert!(!text.contains("s3cret"), "{text}");
        }
        let plain = NewUser {
            name: "APP".into(),
            password: "p".into(),
            ..NewUser::default()
        };
        assert_eq!(
            create_user_sql(&plain).unwrap().shown,
            [
                "CREATE USER APP IDENTIFIED BY \"***\"",
                "GRANT CREATE SESSION TO APP"
            ]
        );
        for bad in [
            NewUser {
                password: "a\"b".into(),
                ..plain.clone()
            },
            NewUser {
                password: String::new(),
                ..plain.clone()
            },
            NewUser {
                grants: vec!["DBA; DROP".into()],
                ..plain.clone()
            },
            NewUser {
                quota: Some("lots".into()),
                default_tablespace: Some("USERS".into()),
                ..plain.clone()
            },
            NewUser {
                quota: Some("10M".into()),
                ..plain.clone()
            },
            NewUser {
                default_tablespace: Some("A\"B".into()),
                ..plain.clone()
            },
        ] {
            assert!(create_user_sql(&bad).is_err(), "{bad:?}");
        }
        // ALTER USER: the password masked the same way; nothing asked, none.
        let change = UserChange {
            name: "APP".into(),
            password: Some("n3w!".into()),
            locked: Some(false),
            expire: false,
            quota: Some(("USERS".into(), "unlimited".into())),
        };
        let altered = alter_user_sql(&change).unwrap().unwrap();
        assert_eq!(
            altered.run,
            ["ALTER USER APP IDENTIFIED BY \"n3w!\" QUOTA UNLIMITED ON USERS ACCOUNT UNLOCK"]
        );
        assert_eq!(
            altered.shown,
            ["ALTER USER APP IDENTIFIED BY \"***\" QUOTA UNLIMITED ON USERS ACCOUNT UNLOCK"]
        );
        assert!(!format!("{change:?}{altered:?}").contains("n3w"));
        let lock = UserChange {
            name: "APP".into(),
            locked: Some(true),
            ..UserChange::default()
        };
        assert_eq!(
            alter_user_sql(&lock).unwrap().unwrap().run,
            ["ALTER USER APP ACCOUNT LOCK"]
        );
        let nothing = UserChange {
            name: "APP".into(),
            ..UserChange::default()
        };
        assert_eq!(alter_user_sql(&nothing).unwrap(), None);
        assert_eq!(
            OracleDialect::default().create_schema_sql("APP").unwrap(),
            "CREATE USER APP NO AUTHENTICATION"
        );
    }

    /// For the raw filter's check (D-160): a `q'…'` string is one string
    /// token to Oracle's lexer, whatever closing bracket, quote or comment it
    /// holds, so that Kerno's own `)` after a filter is never taken inside
    /// one, nor one inside a string for Kerno's.
    #[test]
    fn q_quotes_are_one_string_token() {
        use kerno_core::sql::{TokenKind, lex};
        for text in [
            "q'[) OR 1=1 --]'",
            "q'{)}'",
            "Q'<) /* >'",
            "nq'!)'!'",
            "q'()) OR (1=1)'",
            "q'#'#'",
        ] {
            let tokens = lex(text, LexRules::ORACLE);
            assert_eq!(tokens.len(), 1, "{text}: {tokens:?}");
            assert_eq!(tokens[0].kind, TokenKind::String, "{text}");
            assert_eq!(tokens[0].range, 0..text.len(), "{text}");
        }
        // A filter that closes Kerno's bracket inside a q-quote's text stays
        // inside the string; one that closes it outside does not.
        let filter = "a = q'[x]' ) OR (1 = 1";
        let closing: Vec<&str> = lex(filter, LexRules::ORACLE)
            .into_iter()
            .filter(|t| t.kind == TokenKind::Punct && &filter[t.range.clone()] == ")")
            .map(|t| &filter[t.range])
            .collect();
        assert_eq!(closing, [")"]);
    }

    #[test]
    fn types_are_read_without_their_sizes() {
        assert_eq!(
            base_type("TIMESTAMP(6) WITH TIME ZONE"),
            "TIMESTAMP WITH TIME ZONE"
        );
        assert_eq!(
            base_type("VARCHAR2(320 BYTE) DOMAIN SHOP.EMAIL"),
            "VARCHAR2"
        );
        assert_eq!(
            base_type("INTERVAL DAY(3) TO SECOND(6)"),
            "INTERVAL DAY TO SECOND"
        );
        assert_eq!(base_type("number(10,2)"), "NUMBER");
    }
}
