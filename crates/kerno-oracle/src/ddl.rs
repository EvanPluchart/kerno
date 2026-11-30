//! An object's DDL (K89, part O3, D-161): Oracle's own, from
//! `DBMS_METADATA.GET_DDL` (as DBeaver Community's `OracleUtils.getDDL`,
//! Apache-2.0), without storage clauses, each statement ended (`;`, and `/`
//! after a PL/SQL unit) so that the editor's splitter runs it back. A table
//! comes with its indexes (not those of its keys, which its `CREATE TABLE`
//! makes), its comments and its triggers; a package with its body; a
//! materialized view with its indexes.
//!
//! The block runs compiled under `SYS` ([`crate::session::under_sys`]), and
//! sets the session's `DBMS_METADATA` transforms back to Oracle's defaults
//! when it ends, also when it fails: the user's own `GET_DDL` sees nothing of
//! Kerno's, and nothing relies on a setting a new connection would lose.

use kerno_core::schema::{ObjectRef, RelationKind, RoutineKind};
use kerno_core::{DbError, Error, Result};

use crate::dialect::PACKAGE;
use crate::session::{OracleSession, under_sys};

/// `DBMS_METADATA`'s object type, owner and name for `object`, and what
/// comes after its own DDL.
fn target(object: &ObjectRef) -> Result<(&'static str, String, String, &'static str)> {
    const TABLE_EXTRAS: &str = "FOR i IN (SELECT x.owner, x.index_name FROM ALL_INDEXES x \
           WHERE x.table_owner = :s AND x.table_name = :n AND x.index_type NOT IN ('LOB', 'IOT - TOP') \
             AND NOT EXISTS (SELECT 1 FROM ALL_CONSTRAINTS c WHERE c.owner = x.table_owner \
               AND c.table_name = x.table_name AND c.index_name = x.index_name \
               AND c.constraint_type IN ('P', 'U')) ORDER BY x.index_name) LOOP \
           one('INDEX', i.index_name, i.owner); END LOOP; \
         dependent('COMMENT', :n, :s); dependent('TRIGGER', :n, :s);";
    const VIEW_EXTRAS: &str = "dependent('COMMENT', :n, :s);";
    const MVIEW_EXTRAS: &str = "FOR i IN (SELECT x.owner, x.index_name FROM ALL_INDEXES x \
           WHERE x.table_owner = :s AND x.table_name = :n AND x.index_type NOT IN ('LOB', 'IOT - TOP') \
             AND x.generated = 'N' ORDER BY x.index_name) LOOP \
           one('INDEX', i.index_name, i.owner); END LOOP; \
         dependent('COMMENT', :n, :s);";
    Ok(match object {
        ObjectRef::Relation(table, kind) => {
            let (ty, extras) = match kind {
                RelationKind::View => ("VIEW", VIEW_EXTRAS),
                RelationKind::MaterializedView => ("MATERIALIZED_VIEW", MVIEW_EXTRAS),
                _ => ("TABLE", TABLE_EXTRAS),
            };
            (ty, table.schema.clone(), table.name.clone(), extras)
        }
        ObjectRef::Routine {
            schema,
            name,
            kind,
            identity_arguments,
        } => (
            match (identity_arguments.as_str(), kind) {
                (PACKAGE, _) => "PACKAGE",
                (_, RoutineKind::Procedure) => "PROCEDURE",
                _ => "FUNCTION",
            },
            schema.clone(),
            name.clone(),
            "",
        ),
        ObjectRef::Sequence(sequence) => (
            "SEQUENCE",
            sequence.schema.clone(),
            sequence.name.clone(),
            "",
        ),
        ObjectRef::Type(ty) => ("TYPE", ty.schema.clone(), ty.name.clone(), ""),
        ObjectRef::Trigger { table, name } => ("TRIGGER", table.schema.clone(), name.clone(), ""),
        ObjectRef::Index { table, name } => ("INDEX", table.schema.clone(), name.clone(), ""),
        ObjectRef::Schema(name) => ("USER", String::new(), name.clone(), ""),
        ObjectRef::Database(_) => {
            return Err(Error::Unsupported(
                "the DDL of a pluggable database is its administrator's".into(),
            ));
        }
        ObjectRef::Event(_) => return Err(Error::Unsupported("scheduled events".into())),
    })
}

/// The block that reads the DDL into one CLOB (a user has no schema: its
/// `:s` is `''`, which is NULL).
fn block(extras: &str) -> String {
    let first = "one(:t, :n, :s);";
    let inner = format!(
        "DECLARE r CLOB; h NUMBER := DBMS_METADATA.SESSION_TRANSFORM;
           PROCEDURE one(t VARCHAR2, n VARCHAR2, s VARCHAR2) IS
           BEGIN DBMS_LOB.APPEND(r, DBMS_METADATA.GET_DDL(t, n, s)); END;
           PROCEDURE dependent(t VARCHAR2, n VARCHAR2, s VARCHAR2) IS
           BEGIN DBMS_LOB.APPEND(r, DBMS_METADATA.GET_DEPENDENT_DDL(t, n, s));
           EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -31608 THEN RAISE; END IF;
           END;
         BEGIN
           :ddl := NULL;
           DBMS_LOB.CREATETEMPORARY(r, TRUE);
           DBMS_METADATA.SET_TRANSFORM_PARAM(h, 'SQLTERMINATOR', TRUE);
           DBMS_METADATA.SET_TRANSFORM_PARAM(h, 'PRETTY', TRUE);
           DBMS_METADATA.SET_TRANSFORM_PARAM(h, 'SEGMENT_ATTRIBUTES', FALSE);
           DBMS_METADATA.SET_TRANSFORM_PARAM(h, 'STORAGE', FALSE);
           {first}
           {extras}
           DBMS_METADATA.SET_TRANSFORM_PARAM(h, 'DEFAULT');
           :ddl := r;
         EXCEPTION WHEN OTHERS THEN
           DBMS_METADATA.SET_TRANSFORM_PARAM(h, 'DEFAULT');
           RAISE;
         END;"
    );
    under_sys(&inner, "USING OUT :ddl, IN :t, IN :n, IN :s", "")
}

pub(crate) async fn ddl(session: &OracleSession, object: &ObjectRef) -> Result<String> {
    let (ty, schema, name, extras) = target(object)?;
    let sql = block(extras);
    let ddl = session
        .block_clob(sql, vec![ty.to_string(), name.clone(), schema.clone()])
        .await
        .map_err(|error| match error.db().and_then(|db| db.code.as_deref()) {
            // `DBMS_METADATA` says "not found" for another user's object
            // the session may not script (31603).
            Some("ORA-31603") => DbError::message(format!(
                "Oracle shows the DDL of {schema}.{name} only to its owner and to a user with \
                 SELECT_CATALOG_ROLE: this user has neither, or it does not exist"
            ))
            .into(),
            _ => error,
        })?;
    Ok(without_verifiers(&tidy(&ddl)))
}

/// `DBMS_METADATA`'s text without its leading and trailing blank space;
/// the rest as Oracle wrote it.
fn tidy(ddl: &str) -> String {
    format!("{}\n", ddl.trim())
}

/// What stands where a password or its verifier was.
pub(crate) const NOT_SHOWN: &str =
    "/* IDENTIFIED BY …: left out by Kerno, which never shows a password or its verifier */";

/// `ddl` with every `IDENTIFIED BY [VALUES] <secret>` clause replaced by
/// [`NOT_SHOWN`] (security review of D-161): `DBMS_METADATA` writes a user's
/// password verifier (`IDENTIFIED BY VALUES 'S:…;T:…'`) for a session that
/// may read it, and a database link's (`':1'`, real values in old exports).
/// Read on Oracle's own tokens, so that a quoted name, a comment or a string
/// holding the words is never taken for the clause, nor the clause missed
/// across lines or in any case; the secret may be a string, a quoted or a
/// bare word. `IDENTIFIED EXTERNALLY`, `GLOBALLY AS '…'` and `NO
/// AUTHENTICATION` hold no secret and stay. The statement left fails if run
/// again (no password), which is the careful side.
pub(crate) fn without_verifiers(ddl: &str) -> String {
    use kerno_core::sql::{LexRules, TokenKind, lex};
    let tokens: Vec<kerno_core::sql::Token> = lex(ddl, LexRules::ORACLE)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .collect();
    let word = |at: usize, text: &str| {
        tokens.get(at).is_some_and(|t| {
            t.kind == TokenKind::Word && ddl[t.range.clone()].eq_ignore_ascii_case(text)
        })
    };
    let mut cuts = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        if word(at, "IDENTIFIED") && word(at + 1, "BY") {
            let secret = if word(at + 2, "VALUES") {
                at + 3
            } else {
                at + 2
            };
            if let Some(token) = tokens.get(secret).filter(|t| {
                matches!(
                    t.kind,
                    TokenKind::String | TokenKind::QuotedIdent | TokenKind::Word
                )
            }) {
                cuts.push(tokens[at].range.start..token.range.end);
                at = secret + 1;
                continue;
            }
        }
        at += 1;
    }
    let mut out = String::with_capacity(ddl.len());
    let mut from = 0;
    for cut in cuts {
        out.push_str(&ddl[from..cut.start]);
        out.push_str(NOT_SHOWN);
        from = cut.end;
    }
    out.push_str(&ddl[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_core::schema::TableRef;

    #[test]
    fn each_object_has_its_metadata_type() {
        let table = ObjectRef::Relation(TableRef::new("S", "T"), RelationKind::Table);
        assert_eq!(target(&table).unwrap().0, "TABLE");
        let package = crate::dialect::package_ref("S", "P");
        assert_eq!(target(&package).unwrap().0, "PACKAGE");
        let view = ObjectRef::Relation(TableRef::new("S", "V"), RelationKind::MaterializedView);
        assert_eq!(target(&view).unwrap().0, "MATERIALIZED_VIEW");
        assert!(target(&ObjectRef::Database("X".into())).is_err());
        assert_eq!(
            tidy("\n\n  CREATE A;\n\n  CREATE B;\n"),
            "CREATE A;\n\n  CREATE B;\n"
        );
    }

    /// No password and no verifier leaves the driver, whatever the clause
    /// looks like; names, comments and strings holding the words are left
    /// alone, and so are the clauses that hold no secret.
    #[test]
    fn a_password_s_verifier_never_leaves_the_driver() {
        for (ddl, kept) in [
            (
                "CREATE USER \"U\" IDENTIFIED BY VALUES 'S:ABC123;T:DEF456' DEFAULT TABLESPACE \"USERS\";",
                "CREATE USER \"U\" ",
            ),
            (
                "create user u identified\n  by\n values 'x''y' quota 1m on users;",
                "create user u ",
            ),
            ("ALTER USER u IDENTIFIED BY \"plain\";", "ALTER USER u "),
            (
                "ALTER USER u IDENTIFIED BY plain ACCOUNT LOCK;",
                "ALTER USER u ",
            ),
            (
                "CREATE DATABASE LINK l CONNECT TO r IDENTIFIED BY VALUES ':1' USING 'x';",
                "CREATE DATABASE LINK l CONNECT TO r ",
            ),
        ] {
            let out = without_verifiers(ddl);
            assert!(
                out.starts_with(kept) && out.contains(NOT_SHOWN),
                "{ddl} → {out}"
            );
            for secret in ["ABC123", "DEF456", "x''y", "plain", "':1'"] {
                assert!(!out.contains(secret), "{ddl} → {out}");
            }
        }
        // Twice in one text: both.
        let twice =
            "CREATE USER a IDENTIFIED BY VALUES 'S:1';\nCREATE USER b IDENTIFIED BY VALUES 'S:2';";
        let out = without_verifiers(twice);
        assert_eq!(out.matches(NOT_SHOWN).count(), 2, "{out}");
        assert!(!out.contains("S:1") && !out.contains("S:2"));
        // Names, comments and strings that hold the words; clauses with no
        // secret.
        for untouched in [
            "CREATE USER \"IDENTIFIED BY VALUES 'x'\" NO AUTHENTICATION DEFAULT TABLESPACE \"IDENTIFIED BY x\";",
            "-- IDENTIFIED BY VALUES 'x'\nCREATE USER u IDENTIFIED EXTERNALLY;",
            "CREATE USER u IDENTIFIED GLOBALLY AS 'CN=u';",
            "COMMENT ON TABLE t IS 'IDENTIFIED BY VALUES ''x''';",
        ] {
            assert_eq!(without_verifiers(untouched), untouched);
        }
    }
}
