//! What the command line lets run, on top of the app's classifier (K83,
//! D-149). The app reads a statement with `sql::classify` and ASKS when in
//! doubt; the command line cannot ask, so it fails closed: without
//! `--write` only what it knows to be a read runs, with `--write` only the
//! writes it understands. The classifier and the app are unchanged; this is
//! a guard read from the tokens, not a proof: a function with side effects
//! called from a `SELECT` cannot be seen here, which is why the session is
//! also read-only on the server.

use crate::config::Engine;
use crate::sql::{LexRules, StatementClass, TokenKind, lex};

/// Why the guard refuses a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Not known to be a read, and `--write` was not given.
    MayWrite,
    /// Not a write the command line understands, with `--write`.
    NotUnderstood,
    /// An `UPDATE` or `DELETE` whose `WHERE` holds for every row.
    EveryRow,
    /// A comment MySQL or MariaDB runs (`/*! … */`, `/*M! … */`), or a
    /// hint that changes a setting (`/*+ SET_VAR(…) */`).
    ServerComment,
    /// A call of a function on [`side_effect`]'s list (its name).
    SideEffect(String),
    /// A PostgreSQL name written with escapes (`U&"…"`), which stands for
    /// other text than it shows.
    EscapedName,
}

/// What a statement the guard lets run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// It only reads: the session stays read-only on the server, with
    /// `--write` too.
    Read,
    /// A write the command line understands, with `--write`.
    Write,
}

/// A meaningful token: its kind, its text in upper case and as written,
/// its depth in parentheses.
struct Word {
    kind: TokenKind,
    text: String,
    raw: String,
    depth: usize,
}

fn words(statement: &str, rules: LexRules) -> Vec<Word> {
    let mut depth = 0usize;
    let mut words = Vec::new();
    for token in lex(statement, rules) {
        if token.kind.is_trivia() || token.kind == TokenKind::Semicolon {
            continue;
        }
        let raw = statement[token.range].to_string();
        // Oracle reads `（` as `(` (K89): the words say what it reads.
        let text = match rules.oracle_tokens {
            true => raw.chars().next().and_then(crate::sql::lex::oracle_ascii),
            false => None,
        }
        .map_or_else(|| raw.to_uppercase(), str::to_string);
        if token.kind == TokenKind::Punct && text == ")" {
            depth = depth.saturating_sub(1);
        }
        words.push(Word {
            kind: token.kind,
            text: text.clone(),
            raw,
            depth,
        });
        if token.kind == TokenKind::Punct && text == "(" {
            depth += 1;
        }
    }
    words
}

impl Word {
    fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text == word
    }
}

/// The words a read never holds, anywhere: a data-modifying `WITH`, a
/// `SELECT … INTO`, `FOR UPDATE`, a `REPLACE INTO`…
const NOT_IN_A_READ: [&str; 11] = [
    "INSERT", "UPDATE", "DELETE", "MERGE", "TRUNCATE", "DROP", "ALTER", "CREATE", "GRANT",
    "REVOKE", "INTO",
];

/// What else a T-SQL read never holds: a batch needs no `;` between its
/// statements, so a second one (`SELECT 1 EXEC p`) shows only by its word.
/// The server's own count of the statements (`one_statement`) is the other
/// line (K88, D-154).
const NOT_IN_A_TSQL_READ: [&str; 16] = [
    "EXEC",
    "EXECUTE",
    "WAITFOR",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "KILL",
    "BULK",
    "DENY",
    "SHUTDOWN",
    "RECONFIGURE",
    "SETUSER",
    "RECEIVE",
    "SEND",
    "WRITETEXT",
    "UPDATETEXT",
];

/// What else an Oracle read never holds (K89, D-155): PL/SQL defined or
/// run in it (`WITH FUNCTION`, a block, a call, dynamic SQL), a lock, a
/// sequence moved (`s.NEXTVAL` is no call).
const NOT_IN_AN_ORACLE_READ: [&str; 10] = [
    "BEGIN",
    "DECLARE",
    "CALL",
    "EXEC",
    "EXECUTE",
    "IMMEDIATE",
    "FUNCTION",
    "PROCEDURE",
    "LOCK",
    "NEXTVAL",
];

/// T-SQL table hints that take or keep locks a plain read does not.
const TSQL_LOCKING_HINTS: [&str; 7] = [
    "UPDLOCK",
    "XLOCK",
    "HOLDLOCK",
    "TABLOCK",
    "TABLOCKX",
    "SERIALIZABLE",
    "REPEATABLEREAD",
];

/// SQLite's pragmas that only read when given their name alone: with a
/// value, in brackets too (`user_version(5)`), most of them set it.
const READ_PRAGMAS: [&str; 10] = [
    "DATABASE_LIST",
    "COLLATION_LIST",
    "FUNCTION_LIST",
    "PRAGMA_LIST",
    "COMPILE_OPTIONS",
    "PAGE_COUNT",
    "PAGE_SIZE",
    "ENCODING",
    "USER_VERSION",
    "SCHEMA_VERSION",
];

/// SQLite's pragmas that only read, alone or with one argument in brackets
/// that picks what is read: a table, an index, a schema, or how many
/// problems a check lists.
const PICKING_PRAGMAS: [&str; 10] = [
    "TABLE_INFO",
    "TABLE_XINFO",
    "TABLE_LIST",
    "INDEX_LIST",
    "INDEX_INFO",
    "INDEX_XINFO",
    "FOREIGN_KEY_LIST",
    "FOREIGN_KEY_CHECK",
    "INTEGRITY_CHECK",
    "QUICK_CHECK",
];

/// The words a write the command line runs never holds but as its own
/// first word (and those its kind takes: an upsert's `UPDATE`); a word
/// after `ON` (`ON DELETE CASCADE`, `ON UPDATE CURRENT_TIMESTAMP`) is a
/// clause, not a statement.
const NOT_IN_A_WRITE: [&str; 15] = [
    "INSERT", "UPDATE", "DELETE", "MERGE", "TRUNCATE", "DROP", "ALTER", "CREATE", "GRANT",
    "REVOKE", "CALL", "EXECUTE", "PREPARE", "COPY", "LOAD",
];

/// What `CREATE` may make with `--write`, after its modifiers.
const CREATED: [&str; 5] = ["TABLE", "INDEX", "VIEW", "SEQUENCE", "SCHEMA"];
const CREATE_MODIFIERS: [&str; 7] = [
    "TEMP",
    "TEMPORARY",
    "UNLOGGED",
    "UNIQUE",
    "MATERIALIZED",
    "GLOBAL",
    "LOCAL",
];

/// Whether the statement is a read the command line knows: a `SELECT`,
/// `VALUES`, `TABLE` or `WITH` that holds no writing word, `SHOW`,
/// `EXPLAIN` (with `ANALYZE` only of a read), `DESCRIBE`, and on SQLite the
/// pragmas of [`READ_PRAGMAS`] alone and of [`PICKING_PRAGMAS`] alone or
/// with one argument in brackets, in a schema (`main.`) or not.
fn is_read(words: &[Word], class: &StatementClass, engine: Engine) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    let holds = |list: &[&str]| words.iter().any(|word| list.iter().any(|w| word.is(w)));
    // A locking read (`FOR SHARE`, `FOR KEY SHARE`, `LOCK IN SHARE MODE`)
    // keeps writers waiting while it runs: MySQL takes its locks in a
    // read-only session too (review of K87: an UPDATE waited 2.5 s).
    let locks = words.windows(2).any(|pair| {
        (pair[0].is("FOR") && (pair[1].is("SHARE") || pair[1].is("KEY")))
            || (pair[0].is("LOCK") && pair[1].is("IN"))
    });
    let (more, hints): (&[&str], &[&str]) = match engine {
        Engine::SqlServer => (&NOT_IN_A_TSQL_READ, &TSQL_LOCKING_HINTS),
        Engine::Oracle => (&NOT_IN_AN_ORACLE_READ, &[]),
        // Redis never gets here: `check` refuses it first.
        Engine::Postgres | Engine::MySql | Engine::MariaDb | Engine::Sqlite | Engine::Redis => {
            (&[], &[])
        }
    };
    let locks = locks || holds(hints);
    match first.text.as_str() {
        "SELECT" | "VALUES" | "TABLE" | "WITH" | "EXPLAIN" | "DESCRIBE" | "DESC" => {
            !class.writes && !holds(&NOT_IN_A_READ) && !holds(more) && !locks
        }
        // No `SHOW` writes; `SHOW CREATE TABLE` names CREATE and only reads.
        "SHOW" => !class.writes,
        // The classifier counts a pragma as a write: it does not know them.
        "PRAGMA" if engine == Engine::Sqlite => {
            let pragma = match &words[1..] {
                [_, dot, rest @ ..] if dot.text == "." => rest,
                rest => rest,
            };
            let named = |name: &Word, list: &[&str]| {
                name.kind == TokenKind::Word && list.contains(&name.text.as_str())
            };
            match pragma {
                [name] => named(name, &READ_PRAGMAS) || named(name, &PICKING_PRAGMAS),
                [name, open, argument, close] => {
                    named(name, &PICKING_PRAGMAS)
                        && open.text == "("
                        && close.text == ")"
                        && matches!(
                            argument.kind,
                            TokenKind::Word
                                | TokenKind::QuotedIdent
                                | TokenKind::String
                                | TokenKind::Number
                        )
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Whether `statement` holds a comment MySQL or MariaDB runs (`/*! … */`,
/// `/*!50000 … */`, `/*M! … */`, unterminated too) or an optimizer hint
/// that sets a variable for the statement (`/*+ SET_VAR(foreign_key_checks
/// = OFF) */`). Other hints only steer the plan.
fn server_comment(statement: &str, rules: LexRules) -> bool {
    lex(statement, rules).into_iter().any(|token| {
        let text = statement[token.range].to_uppercase();
        token.kind == TokenKind::BlockComment
            && (text.starts_with("/*!")
                || text.starts_with("/*M!")
                || (text.starts_with("/*+") && text.contains("SET_VAR")))
    })
}

/// Functions that act outside the rows a statement reads or writes: a
/// server file read or written, a sequence moved, a session ended or
/// signalled, a lock taken, a wait, a setting changed, SQL text run out of
/// sight. Refused with and without `--write`, matched as a name followed by
/// `(`, in a schema or quoted too; `*` ends a family's prefix. A guard, not
/// a proof: a function of the database's own (a `SYS_EXEC`-style UDF, a
/// procedure that writes) cannot be known, which is why the command line
/// is best given an account that may only read.
const POSTGRES_SIDE_EFFECTS: &[&str] = &[
    "PG_READ_FILE",
    "PG_READ_BINARY_FILE",
    "PG_LS_*",
    "PG_STAT_FILE",
    "PG_FILE_*",
    "LO_*",
    "LOREAD",
    "LOWRITE",
    "PG_TERMINATE_BACKEND",
    "PG_CANCEL_BACKEND",
    "PG_RELOAD_CONF",
    "PG_ROTATE_LOGFILE",
    "PG_SWITCH_WAL",
    "PG_SWITCH_XLOG",
    "PG_CREATE_RESTORE_POINT",
    "PG_ADVISORY_*",
    "PG_TRY_ADVISORY_*",
    "PG_SLEEP*",
    "SET_CONFIG",
    "DBLINK*",
    "PG_NOTIFY",
    "NEXTVAL",
    "SETVAL",
    "TXID_CURRENT*",
    "PG_CURRENT_XACT_ID*",
    "QUERY_TO_XML*",
    "CURSOR_TO_XML*",
    "TS_STAT",
    "PG_STAT_RESET*",
    "PG_PROMOTE",
    "PG_BACKUP_*",
    "PG_START_BACKUP",
    "PG_STOP_BACKUP",
    "PG_CREATE_PHYSICAL_REPLICATION_SLOT",
    "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_DROP_REPLICATION_SLOT",
    "PG_LOGICAL_EMIT_MESSAGE",
];
const MYSQL_SIDE_EFFECTS: &[&str] = &[
    "LOAD_FILE",
    "GET_LOCK",
    "RELEASE_LOCK",
    "RELEASE_ALL_LOCKS",
    "SLEEP",
    "BENCHMARK",
    "MASTER_POS_WAIT",
    "SOURCE_POS_WAIT",
    "WAIT_FOR_EXECUTED_GTID_SET",
    "WAIT_UNTIL_SQL_THREAD_AFTER_GTIDS",
    "NEXTVAL",
    "SETVAL",
    "LASTVAL",
];
const SQLITE_SIDE_EFFECTS: &[&str] = &["LOAD_EXTENSION", "READFILE", "WRITEFILE", "EDIT"];
/// SQL Server's functions that reach another server or a file, where a
/// query may run anything (`OPENQUERY` sends its text as it is).
const MSSQL_SIDE_EFFECTS: &[&str] = &["OPENQUERY", "OPENROWSET", "OPENDATASOURCE"];
/// Oracle's are packages rather than functions ([`oracle_side_effect`]).
const ORACLE_SIDE_EFFECTS: &[&str] = &[];

/// Oracle: what `classify` finds a statement reaches beyond its rows (a
/// package of Oracle's that acts, a sequence moved, a database link, a quoted
/// name called as a function), named (K89, D-155).
fn oracle_side_effect(words: &[Word]) -> Option<String> {
    let named: Vec<(TokenKind, &str)> = (words.iter())
        .map(|word| (word.kind, word.text.as_str()))
        .collect();
    crate::sql::classify::oracle_acts(&named)
}

/// The first function of the engine's list that `words` call, by name:
/// a name, then `(`, with whatever comments or spaces between (the words
/// hold none). A quoted name is read as the server reads it: its doubled
/// quotes undone, its case kept on PostgreSQL (`"PG_SLEEP"` is not
/// `pg_sleep`), folded elsewhere. A table's or an index's own name (`INSERT
/// INTO t (`, `CREATE TABLE t (`, `CREATE INDEX i ON t (`, `REFERENCES t (`)
/// is not a call.
fn side_effect(words: &[Word], engine: Engine) -> Option<String> {
    if engine == Engine::Oracle
        && let Some(name) = oracle_side_effect(words)
    {
        return Some(name);
    }
    let list = match engine {
        Engine::Postgres => POSTGRES_SIDE_EFFECTS,
        Engine::MySql | Engine::MariaDb => MYSQL_SIDE_EFFECTS,
        Engine::Sqlite => SQLITE_SIDE_EFFECTS,
        Engine::SqlServer => MSSQL_SIDE_EFFECTS,
        Engine::Oracle => ORACLE_SIDE_EFFECTS,
        // Redis never gets here: `check` refuses it first.
        Engine::Redis => &[],
    };
    let listed = |name: &str| {
        list.iter().any(|entry| match entry.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == *entry,
        })
    };
    // MariaDB's and SQL Server's `NEXT VALUE FOR s` moves a sequence
    // without a call.
    let next_value = words.windows(3).any(|three| {
        matches!(three, [next, value, r#for] if next.is("NEXT") && value.is("VALUE") && r#for.is("FOR"))
    });
    let has_next_value = match engine {
        Engine::MySql | Engine::MariaDb | Engine::SqlServer => true,
        Engine::Postgres | Engine::Sqlite | Engine::Oracle | Engine::Redis => false,
    };
    if next_value && has_next_value {
        return Some("next value for".into());
    }
    // The name a function is called by, in upper case, or `None` when no
    // function of the list can be meant.
    let called = |word: &Word| match word.kind {
        TokenKind::Word => Some(word.text.clone()),
        TokenKind::QuotedIdent => {
            let quote = word.raw.chars().next()?;
            let inner = word.raw.get(1..word.raw.len().checked_sub(1)?)?;
            let inner = inner.replace(&format!("{quote}{quote}"), &quote.to_string());
            match engine {
                Engine::Postgres => (inner == inner.to_lowercase()).then(|| inner.to_uppercase()),
                _ => Some(inner.to_uppercase()),
            }
        }
        _ => None,
    };
    let exempt = own_names(words);
    (0..words.len().saturating_sub(1)).find_map(|at| {
        let open = &words[at + 1];
        let call = open.kind == TokenKind::Punct && open.text == "(";
        let name = called(&words[at])?;
        (call && !exempt.contains(&at) && listed(&name)).then(|| name.to_lowercase())
    })
}

/// Where `words` hold a table's or an index's own name followed by its
/// columns, by the statement's shape: `INSERT`/`REPLACE INTO t (`, `CREATE
/// TABLE [IF NOT EXISTS] t (`, `CREATE [UNIQUE] INDEX i ON t (`,
/// `REFERENCES t (` (each part of `s.t` too).
fn own_names(words: &[Word]) -> Vec<usize> {
    let first = words.first().map_or("", |word| word.text.as_str());
    let created = (first == "CREATE")
        .then(|| {
            (words.iter().skip(1)).find(|word| !CREATE_MODIFIERS.contains(&word.text.as_str()))
        })
        .flatten();
    let index_on = created.is_some_and(|object| object.is("INDEX"));
    let creates_table = created.is_some_and(|object| object.is("TABLE"));
    let mut own = Vec::new();
    for at in 1..words.len() {
        let before = &words[at - 1];
        // At the statement's own level, but a column's REFERENCES is inside
        // the table's brackets.
        let names_one = before.is("REFERENCES")
            || before.depth == 0
                && ((before.is("INTO") && matches!(first, "INSERT" | "REPLACE"))
                    || (creates_table && (before.is("TABLE") || before.is("EXISTS")))
                    || (index_on && before.is("ON")));
        if !names_one {
            continue;
        }
        own.push(at);
        // `schema . name`: the name after the dot too.
        let mut next = at;
        while words.get(next + 1).is_some_and(|dot| dot.text == ".") && next + 2 < words.len() {
            next += 2;
            own.push(next);
        }
    }
    own
}

/// Checks `statement` (one statement, read with `class` and `rules`) for
/// the command line: what it does when it may run with `write` as given.
pub fn check(
    statement: &str,
    class: &StatementClass,
    engine: Engine,
    rules: LexRules,
    write: bool,
) -> Result<Access, Refused> {
    // Redis reads no SQL: nothing is a read or a write the guard knows
    // (`Kerno::connect` refuses such a connection before this, K90).
    if !engine.is_sql() {
        return Err(Refused::NotUnderstood);
    }
    // Kerno reads such a comment both ways (C21); the command line, which
    // cannot ask, does not run it at all.
    if matches!(engine, Engine::MySql | Engine::MariaDb) && server_comment(statement, rules) {
        return Err(Refused::ServerComment);
    }
    let words = words(statement, rules);
    let escaped = |word: &Word| {
        word.kind == TokenKind::QuotedIdent
            && word
                .raw
                .get(..2)
                .is_some_and(|u| u.eq_ignore_ascii_case("U&"))
    };
    if engine == Engine::Postgres && words.iter().any(escaped) {
        return Err(Refused::EscapedName);
    }
    if let Some(name) = side_effect(&words, engine) {
        return Err(Refused::SideEffect(name));
    }
    if is_read(&words, class, engine) {
        return Ok(Access::Read);
    }
    if !write {
        return Err(Refused::MayWrite);
    }
    let first = words.first().map(|word| word.text.as_str()).unwrap_or("");
    let allowed: &[&str] = match first {
        "INSERT" | "REPLACE" => &["UPDATE"],
        "UPDATE" | "DELETE" => &[],
        "MERGE" => &["UPDATE", "INSERT"],
        "CREATE" => {
            let object = words
                .iter()
                .skip(1)
                .find(|word| !CREATE_MODIFIERS.contains(&word.text.as_str()));
            if !object.is_some_and(|word| CREATED.contains(&word.text.as_str())) {
                return Err(Refused::NotUnderstood);
            }
            &[]
        }
        _ => return Err(Refused::NotUnderstood),
    };
    let foreign = words.iter().enumerate().skip(1).any(|(at, word)| {
        // T-SQL needs no `;` between statements: after `ON`, a word starts
        // one (`SET NOCOUNT ON DELETE …`) unless a key's action follows it.
        let action = || {
            words.get(at + 1).is_some_and(|next| {
                ["CASCADE", "NO", "SET", "RESTRICT"]
                    .iter()
                    .any(|w| next.is(w))
            })
        };
        let tsql = match engine {
            Engine::SqlServer => true,
            Engine::Postgres
            | Engine::MySql
            | Engine::MariaDb
            | Engine::Sqlite
            | Engine::Oracle
            | Engine::Redis => false,
        };
        let after_on = words[at - 1].is("ON") && (!tsql || action());
        // `INSERT … EXEC` is one statement that runs a text or a procedure
        // (review of K88, D-156).
        let tsql_word = tsql && NOT_IN_A_TSQL_READ.contains(&word.text.as_str());
        word.kind == TokenKind::Word
            && !after_on
            && (NOT_IN_A_WRITE.contains(&word.text.as_str()) || tsql_word)
            && !allowed.contains(&word.text.as_str())
    });
    if foreign {
        return Err(Refused::NotUnderstood);
    }
    if matches!(first, "UPDATE" | "DELETE") && every_row(&words) {
        return Err(Refused::EveryRow);
    }
    Ok(Access::Write)
}

/// What a write the guard lets through may change, for `--max-changes`.
/// Failing closed: every write is counted in a transaction but those whose
/// rows can be read off the text or that change none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changes {
    /// No row: a `CREATE` of a table, index, view, sequence or schema
    /// without a query.
    Nothing,
    /// An `INSERT … VALUES` (or `SET`, `DEFAULT VALUES`) of this many rows,
    /// no query anywhere in it: counted from the text, before it runs.
    Listed(u64),
    /// Anything else: run in a transaction, its rows counted, rolled back
    /// past the limit.
    Counted(Counted),
}

/// A write counted in a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counted {
    /// The tables it may change, `(schema, name)` as the server reads them
    /// (quotes undone), for MySQL's check that each can be rolled back.
    /// `None` when its table clause has a shape not read here (brackets, a
    /// derived table, something unknown): MySQL then refuses it.
    pub targets: Option<Vec<(Option<String>, String)>>,
    /// A `CREATE TABLE … AS SELECT`: MySQL commits it at once.
    pub creates: bool,
}

/// What the write `statement` may change ([`Changes`]).
pub fn changes(statement: &str, rules: LexRules) -> Changes {
    let words = words(statement, rules);
    let Some(first) = words.first().map(|word| word.text.as_str()) else {
        return Changes::Nothing;
    };
    let top = |word: &Word, list: &[&str]| word.depth == 0 && list.iter().any(|w| word.is(w));
    let anywhere = |list: &[&str]| words.iter().any(|word| list.iter().any(|w| word.is(w)));
    let span_after = |start: &str, ends: &[&str]| {
        let at = words.iter().position(|word| top(word, &[start]))?;
        let rest = &words[at + 1..];
        let end = rest
            .iter()
            .position(|word| top(word, ends))
            .unwrap_or(rest.len());
        Some(&rest[..end])
    };
    let into = || {
        let span = span_after("INTO", &[])?;
        Some(vec![qualified(span, 0)?.0])
    };
    match first {
        "CREATE" => {
            let object =
                (words.iter().skip(1)).find(|word| !CREATE_MODIFIERS.contains(&word.text.as_str()));
            // A table made from a query (`TABLE` itself aside).
            let copies = words
                .iter()
                .skip(2)
                .any(|word| ["SELECT", "WITH", "VALUES"].iter().any(|w| word.is(w)))
                || words
                    .windows(2)
                    .any(|pair| pair[0].is("AS") && pair[1].is("TABLE"));
            match object.is_some_and(|object| object.is("TABLE")) && copies {
                true => Changes::Counted(Counted {
                    targets: span_after("TABLE", &[]).and_then(|span| {
                        let start = span
                            .iter()
                            .position(|word| !["IF", "NOT", "EXISTS"].iter().any(|w| word.is(w)))?;
                        Some(vec![qualified(span, start)?.0])
                    }),
                    creates: true,
                }),
                false => Changes::Nothing,
            }
        }
        "INSERT" if !words.get(1).is_some_and(|word| word.is("OR")) => {
            let values = words
                .iter()
                .position(|word| top(word, &["VALUES", "VALUE"]));
            let set = words.iter().any(|word| top(word, &["SET"]));
            let query = anywhere(&["SELECT", "WITH", "TABLE"]);
            match (values, set, query) {
                (_, _, true) => Changes::Counted(Counted {
                    targets: into(),
                    creates: false,
                }),
                (Some(at), _, false)
                    if words
                        .get(at.wrapping_sub(1))
                        .is_some_and(|w| w.is("DEFAULT")) =>
                {
                    Changes::Listed(1)
                }
                (Some(at), _, false) => {
                    // One row a bracket at the statement's level after VALUES,
                    // up to an upsert's or a RETURNING's clause.
                    let ends = ["ON", "RETURNING", "AS"];
                    let rest = &words[at + 1..];
                    let end = rest
                        .iter()
                        .position(|word| top(word, &ends))
                        .unwrap_or(rest.len());
                    let rows = rest[..end]
                        .iter()
                        .filter(|word| word.depth == 0 && word.text == "(")
                        .count();
                    Changes::Listed(rows.max(1) as u64)
                }
                (None, true, false) => Changes::Listed(1),
                (None, false, false) => Changes::Counted(Counted {
                    targets: into(),
                    creates: false,
                }),
            }
        }
        "INSERT" | "REPLACE" => Changes::Counted(Counted {
            targets: match first {
                // `REPLACE t …`, without INTO.
                "REPLACE" if span_after("INTO", &[]).is_none() => (words.iter().skip(1))
                    .position(|word| !["LOW_PRIORITY", "DELAYED"].iter().any(|w| word.is(w)))
                    .and_then(|start| qualified(&words, start + 1))
                    .map(|(name, _)| vec![name]),
                _ => into(),
            },
            creates: false,
        }),
        "UPDATE" => Changes::Counted(Counted {
            targets: {
                let end = (words.iter())
                    .position(|word| top(word, &["SET"]))
                    .unwrap_or(words.len());
                let start = (words[1..end].iter())
                    .position(|word| {
                        !["LOW_PRIORITY", "IGNORE", "ONLY"]
                            .iter()
                            .any(|w| word.is(w))
                    })
                    .map_or(end, |at| at + 1);
                factors(&words[start..end])
            },
            creates: false,
        }),
        "DELETE" => Changes::Counted(Counted {
            targets: {
                let ends = ["USING", "WHERE", "ORDER", "LIMIT", "RETURNING"];
                let from = span_after("FROM", &ends).and_then(|span| {
                    let start = span.iter().position(|word| !word.is("ONLY")).unwrap_or(0);
                    factors(&span[start..])
                });
                let using = match words.iter().any(|word| top(word, &["USING"])) {
                    true => span_after("USING", &["WHERE", "ORDER", "LIMIT", "RETURNING"])
                        .and_then(factors),
                    false => Some(Vec::new()),
                };
                from.zip(using).map(|(mut from, using)| {
                    for table in using {
                        if !from.contains(&table) {
                            from.push(table);
                        }
                    }
                    from
                })
            },
            creates: false,
        }),
        _ => Changes::Counted(Counted {
            targets: None,
            creates: false,
        }),
    }
}

/// The name at `at` (`name` or `schema . name`, quotes undone) and where it
/// ends, or `None` when no name is there.
fn qualified(span: &[Word], at: usize) -> Option<((Option<String>, String), usize)> {
    let name = |word: &Word| {
        let plain = matches!(word.kind, TokenKind::Word | TokenKind::QuotedIdent)
            && !RESERVED_IN_A_CLAUSE.contains(&word.text.as_str());
        plain.then(|| unquoted(word))
    };
    let first = name(span.get(at)?)?;
    match (span.get(at + 1), span.get(at + 2).and_then(name)) {
        (Some(dot), Some(second)) if dot.text == "." => Some(((Some(first), second), at + 3)),
        _ => Some(((None, first), at + 1)),
    }
}

/// A quoted name as the server reads it: its quotes off, the doubled ones
/// undone; a bare one as written.
fn unquoted(word: &Word) -> String {
    if word.kind != TokenKind::QuotedIdent {
        return word.raw.clone();
    }
    let quote = word.raw.chars().next().unwrap_or('"');
    let inner = word
        .raw
        .get(1..word.raw.len().saturating_sub(1))
        .unwrap_or("");
    inner.replace(&format!("{quote}{quote}"), &quote.to_string())
}

/// Words that end or join a table clause's parts, never a table's name.
const RESERVED_IN_A_CLAUSE: &[&str] = &[
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "CROSS",
    "NATURAL",
    "STRAIGHT_JOIN",
    "ON",
    "USING",
    "AS",
    "USE",
    "FORCE",
    "IGNORE",
    "PARTITION",
    "SET",
    "WHERE",
    "FROM",
    "LATERAL",
];

/// The tables of a table clause (`t1 a JOIN t2 b ON … , t3`), each table
/// once, aliases and conditions left out; `None` for a shape not read here
/// (brackets where a table would be, a derived table, a hint not known).
fn factors(span: &[Word]) -> Option<Vec<(Option<String>, String)>> {
    let joins = [
        "JOIN",
        "INNER",
        "LEFT",
        "RIGHT",
        "FULL",
        "OUTER",
        "CROSS",
        "NATURAL",
        "STRAIGHT_JOIN",
    ];
    let is_join =
        |word: &Word| word.depth == 0 && (word.text == "," || joins.iter().any(|j| word.is(j)));
    // Past a bracketed group that starts at `at`.
    let past_group = |at: usize| -> Option<usize> {
        let open = span.get(at).filter(|word| word.text == "(")?;
        let close = (span[at + 1..].iter())
            .position(|word| word.depth == open.depth && word.text == ")")?;
        Some(at + 1 + close + 1)
    };
    let mut tables = Vec::new();
    let mut at = 0;
    while at < span.len() {
        if is_join(&span[at]) {
            at += 1;
            continue;
        }
        let (name, next) = qualified(span, at)?;
        if !tables.contains(&name) {
            tables.push(name);
        }
        at = next;
        // An alias, with or without AS.
        if span.get(at).is_some_and(|word| word.is("AS")) {
            at += 2;
        } else if span.get(at).is_some_and(|word| {
            matches!(word.kind, TokenKind::Word | TokenKind::QuotedIdent)
                && !RESERVED_IN_A_CLAUSE.contains(&word.text.as_str())
        }) {
            at += 1;
        }
        // Index hints and partitions, then a join's condition.
        loop {
            match span.get(at) {
                Some(word) if word.is("USE") || word.is("FORCE") || word.is("IGNORE") => {
                    let open = (span[at..].iter()).position(|word| word.text == "(")? + at;
                    at = past_group(open)?;
                }
                Some(word) if word.is("PARTITION") => at = past_group(at + 1)?,
                Some(word) if word.is("ON") => {
                    at += 1;
                    while span.get(at).is_some_and(|word| !is_join(word)) {
                        at += 1;
                    }
                    break;
                }
                Some(word) if word.is("USING") => {
                    at = past_group(at + 1)?;
                    break;
                }
                Some(word) if is_join(word) => break,
                None => break,
                // Anything else is a shape not read here.
                Some(_) => return None,
            }
        }
    }
    Some(tables)
}

/// Whether the top-level `WHERE` obviously holds for every row: one of its
/// `OR` branches made only of conditions that are always true (`true`, a
/// number other than 0, `NOT false`, `x = x`, `1 <> 2`). The obvious forms
/// only: a guard, not a proof.
fn every_row(words: &[Word]) -> bool {
    let Some(start) = words
        .iter()
        .position(|word| word.depth == 0 && word.is("WHERE"))
    else {
        // No WHERE at all: the classifier refuses it as destructive.
        return false;
    };
    let ends = ["RETURNING", "ORDER", "LIMIT"];
    let condition: Vec<&Word> = words[start + 1..]
        .iter()
        .take_while(|word| !(word.depth == 0 && ends.iter().any(|end| word.is(end))))
        .filter(|word| !(word.kind == TokenKind::Punct && (word.text == "(" || word.text == ")")))
        .collect();
    condition
        .split(|word| word.is("OR"))
        .any(|branch| !branch.is_empty() && branch.split(|word| word.is("AND")).all(always_true))
}

fn always_true(part: &[&Word]) -> bool {
    let number = |word: &Word| {
        (word.kind == TokenKind::Number)
            .then(|| word.text.parse::<f64>().ok())
            .flatten()
    };
    let literal = |word: &Word| matches!(word.kind, TokenKind::Number | TokenKind::String);
    match part {
        [word] => word.is("TRUE") || number(word).is_some_and(|n| n != 0.0),
        [not, word] if not.is("NOT") => word.is("FALSE") || number(word).is_some_and(|n| n == 0.0),
        // An operator may come as several punctuation tokens (`<` `>`).
        [left, op @ .., right]
            if !op.is_empty() && op.iter().all(|word| word.kind == TokenKind::Punct) =>
        {
            let same = left.kind == right.kind && left.text == right.text;
            let op: String = op.iter().map(|word| word.text.as_str()).collect();
            match op.as_str() {
                "=" | "==" | ">=" | "<=" | "<=>" => same,
                "<>" | "!=" => literal(left) && literal(right) && !same,
                _ => false,
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::classify;

    /// What a statement gets: run without `--write`, run only with it, or
    /// refused with it too (and why).
    #[derive(Debug, PartialEq)]
    enum Gets {
        Read,
        Write,
        Refused(Refused),
    }

    fn gets(sql: &str, engine: Engine) -> Gets {
        let rules = LexRules::of(engine);
        let class = classify(sql, rules);
        match (
            check(sql, &class, engine, rules, false),
            check(sql, &class, engine, rules, true),
        ) {
            (Ok(Access::Read), Ok(Access::Read)) => Gets::Read,
            (Err(Refused::MayWrite), Ok(Access::Write)) => Gets::Write,
            (Err(Refused::MayWrite), Err(why)) => Gets::Refused(why),
            // Refused whatever the flags.
            (Err(why), Err(again)) if why == again => Gets::Refused(why),
            other => panic!("{sql}: {other:?}"),
        }
    }

    use Gets::{Read, Refused as No, Write};
    use Refused::{EscapedName, EveryRow, NotUnderstood, ServerComment, SideEffect};

    /// For every engine.
    const ALL: &[(&str, Gets)] = &[
        ("select 1", Read),
        (
            "select id, replace(name, 'a', 'b') from t where id in (select id from u)",
            Read,
        ),
        ("values (1), (2)", Read),
        ("with a as (select 1) select * from a", Read),
        ("explain select * from t", Read),
        (
            "with d as (delete from t returning *) select * from d",
            No(NotUnderstood),
        ),
        (
            "with a as (select 1) insert into t select * from a",
            No(NotUnderstood),
        ),
        ("select * from t for update", No(NotUnderstood)),
        ("select * from t for share", No(NotUnderstood)),
        ("select * from t for key share nowait", No(NotUnderstood)),
        ("select * from t lock in share mode", No(NotUnderstood)),
        ("select share, lock, key from t", Read),
        ("insert into t (id) values (1)", Write),
        ("insert into t select * from u", Write),
        ("update t set a = 1 where id = 2", Write),
        ("delete from t where id = 2", Write),
        ("update t set a = 1 where 1 = 1", No(EveryRow)),
        ("delete from t where true", No(EveryRow)),
        ("delete from t where id = id", No(EveryRow)),
        ("delete from t where (id = 2 or 1 = 1)", No(EveryRow)),
        ("delete from t where 1", No(EveryRow)),
        ("delete from t where not false", No(EveryRow)),
        ("delete from t where 1 <> 2", No(EveryRow)),
        ("delete from t where 1 = 1 and true", No(EveryRow)),
        ("delete from t where 1 = 1 and id = 3", Write),
        (
            "create table t (id int primary key, p int references u (id) on delete cascade)",
            Write,
        ),
        ("create unique index i on t (a)", Write),
        ("create view v as select 1", Write),
        ("create temporary table t as select 1 as a", Write),
        ("create or replace view v as select 1", No(NotUnderstood)),
        (
            "create function f() returns int as 'select 1' language sql",
            No(NotUnderstood),
        ),
        (
            "create trigger g after insert on t for each row execute function f()",
            No(NotUnderstood),
        ),
        ("call p()", No(NotUnderstood)),
        ("execute s", No(NotUnderstood)),
        ("prepare s as select 1", No(NotUnderstood)),
        ("set search_path = x", No(NotUnderstood)),
        ("begin", No(NotUnderstood)),
        ("commit", No(NotUnderstood)),
        ("grant select on t to u", No(NotUnderstood)),
        ("comment on table t is 'x'", No(NotUnderstood)),
        ("insert into t values (1); delete from t", No(NotUnderstood)),
        ("select 1 frobnicate", Read),
        ("frobnicate the database", No(NotUnderstood)),
    ];

    /// What each write may change (leads 3 and 4 of the review of 720143e):
    /// every write counted but a plain `INSERT … VALUES`, whose rows are
    /// counted off the text; MySQL's tables read whole or not at all.
    #[test]
    fn writes_are_counted_unless_their_rows_are_listed() {
        let my = LexRules::MYSQL;
        let pg = LexRules::POSTGRES;
        let listed = |sql: &str, rules| match changes(sql, rules) {
            Changes::Listed(rows) => rows,
            other => panic!("{sql}: {other:?}"),
        };
        assert_eq!(
            listed("insert into t (a, b) values (1, 2), (3, 4), (5, 6)", my),
            3
        );
        assert_eq!(listed("insert into t values row(1), row(2)", my), 2);
        assert_eq!(listed("insert into t set a = 1", my), 1);
        assert_eq!(listed("insert into t default values", pg), 1);
        assert_eq!(
            listed(
                "insert into t (id) values (1) on conflict (id) do update set a = 2",
                pg
            ),
            1
        );
        assert_eq!(listed("insert into t values (1) returning (id)", pg), 1);
        let targets = |sql: &str, rules| match changes(sql, rules) {
            Changes::Counted(counted) => counted.targets,
            other => panic!("{sql}: {other:?}"),
        };
        let one = |name: &str| Some(vec![(None, name.to_string())]);
        // A query anywhere makes an INSERT counted: brackets too.
        for sql in [
            "insert into t (select g from s)",
            "insert into t (a) (select a from s)",
            "insert into t values ((select 1))",
            "insert into t table s",
            "insert into t with x as (select 1) select * from x",
        ] {
            assert_eq!(targets(sql, pg), one("t"), "{sql}");
        }
        assert!(matches!(
            changes("create table t2 as (select * from t)", pg),
            Changes::Counted(Counted { creates: true, .. })
        ));
        for nothing in [
            "create table t (id int)",
            "create view v as select 1",
            "create index i on t (a)",
        ] {
            assert_eq!(changes(nothing, pg), Changes::Nothing, "{nothing}");
        }
        // MySQL's tables, aliases and conditions left out.
        assert_eq!(
            targets("update `kerno`.`t1` set a = 1 where id = 2", my),
            Some(vec![(Some("kerno".into()), "t1".into())])
        );
        assert_eq!(
            targets(
                "update t1 a join t2 as b on a.id = b.id, t3 set a.x = 1 where b.y = 2",
                my
            ),
            Some(vec![
                (None, "t1".into()),
                (None, "t2".into()),
                (None, "t3".into())
            ])
        );
        assert_eq!(
            targets(
                "delete a, b from t1 a join t2 b on a.id = b.id where a.y = 1",
                my
            ),
            Some(vec![(None, "t1".into()), (None, "t2".into())])
        );
        assert_eq!(
            targets(
                "delete from t1 using t1 join t2 on t1.id = t2.id where t1.a = 1",
                my
            ),
            Some(vec![(None, "t1".into()), (None, "t2".into())])
        );
        assert_eq!(targets("replace into t (id) values (1)", my), one("t"));
        assert_eq!(targets("replace t values (1)", my), one("t"));
        assert_eq!(
            targets("update t force index (primary) set a = 1 where id = 1", my),
            one("t")
        );
        assert_eq!(
            targets("update ```odd``` set a = 1 where id = 1", my),
            one("`odd`")
        );
        // Brackets or a derived table where a table would be: not read.
        for unread in [
            "update t2 join (t1) on true set t1.a = 1 where t1.id > 0",
            "update t1 join (select id from t3) d on t1.id = d.id set t1.a = 1 where d.id = 1",
            "update (t1, t2) set t1.a = 1 where t1.id = t2.id",
        ] {
            assert_eq!(targets(unread, my), None, "{unread}");
        }
    }

    #[test]
    fn every_engine_reads_and_writes_only_what_is_known() {
        // Redis is refused any text (its own test).
        for engine in Engine::ALL.into_iter().filter(|engine| engine.is_sql()) {
            for (sql, expected) in ALL {
                let got = gets(sql, engine);
                // Oracle reads some of these texts (PostgreSQL's `EXPLAIN
                // SELECT`, `VALUES (1)`) as nothing it knows: refused, the
                // careful side (D-163); its own rules are the test below.
                if engine == Engine::Oracle
                    && matches!(got, No(NotUnderstood))
                    && matches!(expected, Read | Write)
                {
                    continue;
                }
                assert_eq!(&got, expected, "{engine:?}: {sql}");
            }
        }
    }

    /// K89 (D-155): what the command line runs on Oracle.
    #[test]
    fn oracle_reads_only_what_is_known() {
        let ora = Engine::Oracle;
        for (sql, expected) in [
            ("select id from shop.customers where id < 5", Read),
            ("select q'[delete from t]' from dual", Read),
            ("select dbms_lob.getlength(c) from t", Read),
            ("select * from t for update", No(NotUnderstood)),
            (
                "select s.nextval from dual",
                No(SideEffect("nextval".into())),
            ),
            (
                "select sys.dbms_xmlgen.getxml('delete from t') from dual",
                No(SideEffect("dbms_xmlgen".into())),
            ),
            (
                "select * from t@remote",
                No(SideEffect("a database link".into())),
            ),
            (
                "insert into t select * from u@remote",
                No(SideEffect("a database link".into())),
            ),
            ("insert into t values (dbms_random.value)", Write),
            (
                "insert into t values (dbms_session.unique_session_id)",
                No(SideEffect("dbms_session".into())),
            ),
            (
                "with function f return number is begin return 1; end; select f from dual",
                No(NotUnderstood),
            ),
            ("begin null; end;", No(NotUnderstood)),
            ("call p()", No(NotUnderstood)),
            ("alter session set read_only = false", No(NotUnderstood)),
            ("explain plan for select 1 from dual", No(NotUnderstood)),
            ("lock table t in share mode", No(NotUnderstood)),
            // Quoted and mixed names are the same objects (review of K89).
            (
                "select \"SYS\".\"DBMS_XMLGEN\".getxml('x') from dual",
                No(SideEffect("dbms_xmlgen".into())),
            ),
            (
                "select sys.\"DBMS_LOCK\".x from dual",
                No(SideEffect("dbms_lock".into())),
            ),
            (
                "select s.\"NEXTVAL\" from dual",
                No(SideEffect("nextval".into())),
            ),
            (
                "select \"F\"(1) from dual",
                No(SideEffect("a quoted function name".into())),
            ),
            (
                "select f@\"L\"(1) from dual",
                No(SideEffect("a database link".into())),
            ),
            ("select \"A\" from \"T\"", Read),
            ("delete from t where 1 ＝ 1", No(EveryRow)),
            ("update t set a = 1 where id = 1", Write),
        ] {
            assert_eq!(gets(sql, ora), expected, "{sql}");
        }
    }

    #[test]
    fn each_engine_has_its_own() {
        let pg = Engine::Postgres;
        let my = Engine::MySql;
        let maria = Engine::MariaDb;
        let lite = Engine::Sqlite;
        for (engine, sql, expected) in [
            (pg, "show search_path", Read),
            (pg, "explain analyze select 1", Read),
            (
                pg,
                "explain analyze delete from t where id = 1",
                No(NotUnderstood),
            ),
            (pg, "select * into t2 from t", No(NotUnderstood)),
            (pg, "copy t from '/tmp/x'", No(NotUnderstood)),
            (pg, "copy (select 1) to stdout", No(NotUnderstood)),
            (pg, "do $$ begin delete from t; end $$", No(NotUnderstood)),
            (
                pg,
                "merge into t using u on t.id = u.id when matched then update set a = u.a",
                Write,
            ),
            (
                pg,
                "insert into t (id) values (1) on conflict (id) do update set a = 2",
                Write,
            ),
            (pg, "lock table t", No(NotUnderstood)),
            (pg, "vacuum t", No(NotUnderstood)),
            (my, "show tables", Read),
            (my, "show create table t", Read),
            (maria, "show create view v", Read),
            (my, "show create procedure p", Read),
            (my, "describe t", Read),
            (my, "select 1 into @x", No(NotUnderstood)),
            (
                my,
                "select * from t into outfile '/tmp/x'",
                No(NotUnderstood),
            ),
            (
                my,
                "load data infile '/tmp/x' into table t",
                No(NotUnderstood),
            ),
            (my, "replace into t (id) values (1)", Write),
            (
                my,
                "insert into t (id) values (1) on duplicate key update a = 2",
                Write,
            ),
            (my, "handler t open", No(NotUnderstood)),
            (my, "do sleep(1)", No(SideEffect("sleep".into()))),
            (my, "do 1", No(NotUnderstood)),
            // What the server runs in a comment is never read as a comment.
            (my, "select * from t /*! for update */", No(ServerComment)),
            (my, "select 1 /*!50000 into @x */", No(ServerComment)),
            (
                my,
                "update t set a = 1 /*! where 1 = 1 */",
                No(ServerComment),
            ),
            (
                my,
                "update t set a = 1 where id = 2 /*!50000 or 1 = 1 */",
                No(ServerComment),
            ),
            (my, "select 1 /*! for update", No(ServerComment)),
            (maria, "select 1 /*M! for update */", No(ServerComment)),
            (
                maria,
                "select 1 /*m!100100 for update */",
                No(ServerComment),
            ),
            (
                my,
                "delete /*+ SET_VAR(foreign_key_checks = OFF) */ from t where id = 1",
                No(ServerComment),
            ),
            // Hints that steer the plan, and plain comments, are no harm.
            (my, "select /*+ MAX_EXECUTION_TIME(100) */ 1", Read),
            (my, "select /* ! */ 1 # a note", Read),
            (my, "update t set a = 1 where id = 2 -- the end", Write),
            // Functions that act outside the rows, with and without --write,
            // in a schema, quoted, anywhere in the statement.
            (pg, "select pg_sleep(1)", No(SideEffect("pg_sleep".into()))),
            (
                pg,
                "select pg_catalog.pg_sleep_for('1s')",
                No(SideEffect("pg_sleep_for".into())),
            ),
            (
                pg,
                "select \"pg_sleep\"(1)",
                No(SideEffect("pg_sleep".into())),
            ),
            (
                pg,
                "select * from pg_ls_dir('/tmp')",
                No(SideEffect("pg_ls_dir".into())),
            ),
            (
                pg,
                "select lo_import('/tmp/x')",
                No(SideEffect("lo_import".into())),
            ),
            (
                pg,
                "select pg_try_advisory_lock(1)",
                No(SideEffect("pg_try_advisory_lock".into())),
            ),
            (
                pg,
                "select set_config('a.b', 'c', false)",
                No(SideEffect("set_config".into())),
            ),
            (
                pg,
                "select query_to_xml('delete from t', true, false, '')",
                No(SideEffect("query_to_xml".into())),
            ),
            (
                pg,
                "insert into t values (nextval('s'))",
                No(SideEffect("nextval".into())),
            ),
            (
                pg,
                "update t set a = (select count(*) from pg_terminate_backend(0)) where id = 1",
                No(SideEffect("pg_terminate_backend".into())),
            ),
            (my, "select sleep(1)", No(SideEffect("sleep".into()))),
            (my, "select `sleep`(1)", No(SideEffect("sleep".into()))),
            (
                my,
                "select load_file('/tmp/x')",
                No(SideEffect("load_file".into())),
            ),
            (
                my,
                "update t set a = sleep(2) where id = 1",
                No(SideEffect("sleep".into())),
            ),
            (
                maria,
                "select next value for s",
                No(SideEffect("next value for".into())),
            ),
            (
                maria,
                "select get_lock('a', 1)",
                No(SideEffect("get_lock".into())),
            ),
            (
                lite,
                "select load_extension('x')",
                No(SideEffect("load_extension".into())),
            ),
            // Names read as the server reads them (lead 1): an escaped name
            // refused outright; a quoted one with its case and doubled quotes.
            (
                pg,
                "select U&\"pg\\005Fread_file\"('/tmp/x')",
                No(EscapedName),
            ),
            (pg, "select u&\"x\" from t", No(EscapedName)),
            (
                pg,
                "select U&\"pg!005Fsleep\" UESCAPE '!' (1)",
                No(EscapedName),
            ),
            (
                pg,
                "select \"pg_read_file\"('/tmp/x')",
                No(SideEffect("pg_read_file".into())),
            ),
            (pg, "select \"PG_SLEEP\"(1)", Read),
            (my, "select `SLEEP`(1)", No(SideEffect("sleep".into()))),
            (my, "select `sle``ep`(1)", Read),
            (
                pg,
                "select pg_catalog . /* x */ pg_read_file /* y */\n ('/tmp/x')",
                No(SideEffect("pg_read_file".into())),
            ),
            // A call after ON, JOIN or a bracket is one (lead 2).
            (
                pg,
                "select 1 from a join b on pg_read_file('/tmp/x') = 'y'",
                No(SideEffect("pg_read_file".into())),
            ),
            (
                my,
                "select 1 from a join b on sleep(1) = 0",
                No(SideEffect("sleep".into())),
            ),
            (
                pg,
                "select 1 from a join b on (select pg_sleep(1)) is null",
                No(SideEffect("pg_sleep".into())),
            ),
            (
                pg,
                "insert into t values (pg_sleep(1))",
                No(SideEffect("pg_sleep".into())),
            ),
            // Names that only look like one: a table, an index, a column.
            (pg, "insert into lo_things (a) values (1)", Write),
            (pg, "create table pg_sleeping (a int)", Write),
            (pg, "create index i on lo_things (a)", Write),
            (pg, "select lo_size, sleep from t", Read),
            (my, "select sleep from t", Read),
            // PostgreSQL and SQLite do not run them.
            (pg, "select 1 /*! for update */", Read),
            (lite, "select 1 /*! for update */", Read),
            (maria, "analyze select 1", No(NotUnderstood)),
            (maria, "show databases", Read),
            (lite, "pragma table_info(t)", Read),
            (lite, "pragma main.index_list('t')", Read),
            (lite, "pragma \"main\".table_xinfo(\"t\")", Read),
            (lite, "pragma integrity_check(10)", Read),
            (lite, "pragma quick_check", Read),
            (lite, "pragma user_version", Read),
            (lite, "pragma main.page_size", Read),
            (lite, "pragma user_version = 3", No(NotUnderstood)),
            // The bracket form sets the value too.
            (lite, "pragma user_version(5)", No(NotUnderstood)),
            (lite, "pragma main.schema_version(99)", No(NotUnderstood)),
            (lite, "pragma page_size(8192)", No(NotUnderstood)),
            (lite, "pragma encoding('UTF-16')", No(NotUnderstood)),
            (lite, "pragma table_info(t) x", No(NotUnderstood)),
            (lite, "pragma table_info(t, u)", No(NotUnderstood)),
            (lite, "pragma query_only(0)", No(NotUnderstood)),
            (lite, "pragma writable_schema(1)", No(NotUnderstood)),
            (lite, "pragma journal_mode", No(NotUnderstood)),
            (lite, "attach database '/tmp/x' as x", No(NotUnderstood)),
            (lite, "vacuum", No(NotUnderstood)),
            (pg, "pragma table_info(t)", No(NotUnderstood)),
        ] {
            assert_eq!(gets(sql, engine), expected, "{engine:?}: {sql}");
        }
    }
}
