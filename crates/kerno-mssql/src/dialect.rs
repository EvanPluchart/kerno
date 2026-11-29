//! What T-SQL writes differently, as far as the driver's core needs it
//! (K88, part S1). Literals, types, plans, DDL and the catalog's own
//! statements are part S3's: each such method says so with `S3:`.

use kerno_core::dialect::{Dialect, IsolationLevel, hex};
use kerno_core::result::TypeKind;
use kerno_core::schema::TableRef;
use kerno_core::sql::LexRules;
use kerno_core::{Engine, Error, Result};

/// SQL Server's dialect.
#[derive(Debug, Clone, Copy, Default)]
pub struct MssqlDialect;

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

    // S3: the types an import creates, reviewed with the DDL.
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

    // S3: `SET SHOWPLAN_XML ON` around the statement and its XML read.
    fn explain(&self, sql: &str, _analyze: bool) -> String {
        sql.to_string()
    }

    // S3: until then, plans are not offered.
    fn explain_unavailable(&self, _analyze: bool) -> Option<String> {
        Some("Kerno does not read SQL Server's query plans yet.".into())
    }

    /// SQL Server has no read-only session: `ApplicationIntent=ReadOnly`
    /// only routes to a readable secondary. Kerno's own refusal of writes is
    /// all there is (K88, D-154).
    fn read_only_session_sql(&self) -> Option<&'static str> {
        None
    }

    // S2: the estimate of `sys.partitions`.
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

    // S3: renames go through `sp_rename`.
    fn rename_sql(
        &self,
        _object: &kerno_core::schema::ObjectRef,
        _new_name: &str,
    ) -> Result<String> {
        Err(Error::Unsupported("renaming SQL Server objects".into()))
    }

    // S3: `CREATE TABLE` with T-SQL's identity and comments.
    fn create_table_sql(
        &self,
        _draft: &kerno_core::table_draft::TableDraft,
    ) -> Result<Vec<String>> {
        Err(Error::Unsupported("creating SQL Server tables".into()))
    }

    // S3: `ALTER TABLE … ALTER COLUMN`, named defaults, extended properties.
    fn alter_table_sql(
        &self,
        _table: &TableRef,
        _changes: &[kerno_core::table_draft::TableChange],
    ) -> Result<Vec<String>> {
        Err(Error::Unsupported("altering SQL Server tables".into()))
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

    fn transactional_ddl(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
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
}
