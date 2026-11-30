//! What Oracle writes differently, as far as the driver's core needs it
//! (K89, part O1). Literals, types, plans, DDL and the catalog's own
//! statements are part O3's: each such method says so with `O3:`.

use kerno_core::dialect::{Dialect, IsolationLevel, hex};
use kerno_core::result::TypeKind;
use kerno_core::schema::TableRef;
use kerno_core::sql::LexRules;
use kerno_core::{Engine, Error, Result};

/// The statement that makes a session read-only on Oracle 23ai and later:
/// DML, DDL, PL/SQL writes, an autonomous transaction and `COMMIT` then fail
/// with ORA-28193, across commits (verified on 23.26, K89).
pub const READ_ONLY_SESSION: &str = "ALTER SESSION SET READ_ONLY = TRUE";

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

    /// `"name"`. Oracle allows no `"` inside a name (ORA-25716), so none is
    /// doubled: such a name is refused by the server as it is.
    fn quote_ident(&self, ident: &str) -> String {
        format!("\"{ident}\"")
    }

    fn quote_string(&self, text: &str) -> String {
        format!("'{}'", text.replace('\'', "''"))
    }

    fn quote_bytes(&self, bytes: &[u8]) -> String {
        format!("HEXTORAW('{}')", hex(bytes))
    }

    // O3: the types an import creates, reviewed with the DDL.
    fn type_for(&self, kind: TypeKind) -> &'static str {
        match kind {
            TypeKind::Integer => "NUMBER(19)",
            TypeKind::Float => "BINARY_DOUBLE",
            TypeKind::Decimal => "NUMBER",
            TypeKind::Boolean => "BOOLEAN",
            TypeKind::Binary => "BLOB",
            TypeKind::Date | TypeKind::DateTime => "TIMESTAMP",
            TypeKind::DateTimeTz => "TIMESTAMP WITH TIME ZONE",
            TypeKind::Json => "JSON",
            _ => "CLOB",
        }
    }

    /// `OFFSET … FETCH` (12c and later).
    fn limit_offset(&self, limit: u64, offset: u64) -> String {
        format!("OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
    }

    // O3: `EXPLAIN PLAN … FOR` then `DBMS_XPLAN`.
    fn explain(&self, sql: &str, _analyze: bool) -> String {
        sql.to_string()
    }

    // O3: until then, plans are not offered.
    fn explain_unavailable(&self, _analyze: bool) -> Option<String> {
        Some("Kerno does not read Oracle's query plans yet.".into())
    }

    /// 23ai and later; before it there is none (`no_read_only_session`
    /// then says so, by the server's release, as for an old MySQL).
    fn read_only_session_sql(&self) -> Option<&'static str> {
        self.has_read_only_session().then_some(READ_ONLY_SESSION)
    }

    // O2: `ALL_TABLES.NUM_ROWS`, the optimizer's count.
    fn estimated_rows_sql(&self, table: &TableRef) -> String {
        format!(
            "SELECT num_rows FROM all_tables WHERE owner = {} AND table_name = {}",
            self.quote_string(&table.schema),
            self.quote_string(&table.name)
        )
    }

    fn cast_to_text(&self, expr: &str) -> String {
        format!("TO_CHAR({expr})")
    }

    // O3: `ALTER … RENAME TO`, `RENAME`.
    fn rename_sql(
        &self,
        _object: &kerno_core::schema::ObjectRef,
        _new_name: &str,
    ) -> Result<String> {
        Err(Error::Unsupported("renaming Oracle objects".into()))
    }

    // O3: `CREATE TABLE` with identity columns and comments.
    fn create_table_sql(
        &self,
        _draft: &kerno_core::table_draft::TableDraft,
    ) -> Result<Vec<String>> {
        Err(Error::Unsupported("creating Oracle tables".into()))
    }

    // O3: `ALTER TABLE … MODIFY`, `RENAME COLUMN`, `COMMENT ON`.
    fn alter_table_sql(
        &self,
        _table: &TableRef,
        _changes: &[kerno_core::table_draft::TableChange],
    ) -> Result<Vec<String>> {
        Err(Error::Unsupported("altering Oracle tables".into()))
    }

    /// Oracle has two: `READ COMMITTED` (its default) and `SERIALIZABLE`.
    fn isolation_levels(&self) -> &'static [IsolationLevel] {
        &[IsolationLevel::ReadCommitted, IsolationLevel::Serializable]
    }

    /// For the next transaction only: Oracle has no session-wide statement
    /// but `ALTER SESSION SET ISOLATION_LEVEL`.
    fn set_isolation_sql(&self, level: IsolationLevel) -> String {
        format!(
            "ALTER SESSION SET ISOLATION_LEVEL = {}",
            level.sql().replace(' ', "_")
        )
    }

    // O3: Oracle keeps no level a statement can read back cheaply.
    fn isolation_sql(&self) -> &'static str {
        "SELECT 'READ COMMITTED' FROM sys.dual"
    }

    /// Oracle has no `BEGIN` (it opens a PL/SQL block): `SET TRANSACTION`
    /// begins one, and tells the session not to commit after each
    /// statement ([`crate::OracleSession`]).
    fn begin_sql(&self) -> &'static str {
        "SET TRANSACTION READ WRITE"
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
