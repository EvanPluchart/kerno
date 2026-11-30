//! `Session::dialect()` must answer, and Redis has no SQL: a dialect of
//! defaults that no Redis surface reads. Any SQL it would write is refused
//! by the session before it reaches the server (`execute` runs no text).

use kerno_core::Engine;
use kerno_core::dialect::Dialect;
use kerno_core::result::TypeKind;
use kerno_core::schema::TableRef;
use kerno_core::sql::LexRules;

/// Redis's dialect: the trait's required methods, as plain as they come.
#[derive(Debug, Clone, Copy, Default)]
pub struct RedisDialect;

impl Dialect for RedisDialect {
    fn engine(&self) -> Engine {
        Engine::Redis
    }

    fn has_schemas(&self) -> bool {
        false
    }

    fn lex_rules(&self) -> LexRules {
        LexRules::of(Engine::Redis)
    }

    fn quote_ident(&self, ident: &str) -> String {
        format!("\"{}\"", ident.replace('"', "\"\""))
    }

    fn quote_string(&self, text: &str) -> String {
        format!("'{}'", text.replace('\'', "''"))
    }

    fn quote_bytes(&self, bytes: &[u8]) -> String {
        format!("'{}'", kerno_core::dialect::hex(bytes))
    }

    fn type_for(&self, _kind: TypeKind) -> &'static str {
        ""
    }

    fn explain(&self, sql: &str, _analyze: bool) -> String {
        sql.to_string()
    }

    fn explain_unavailable(&self, _analyze: bool) -> Option<String> {
        Some("Redis has no query plans.".into())
    }

    fn estimated_rows_sql(&self, _table: &TableRef) -> String {
        String::new()
    }
}
