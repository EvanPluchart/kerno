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
        let text = raw.to_uppercase();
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
    match first.text.as_str() {
        "SELECT" | "VALUES" | "TABLE" | "WITH" | "EXPLAIN" | "DESCRIBE" | "DESC" => {
            !class.writes && !holds(&NOT_IN_A_READ)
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

/// The first function of the engine's list that `words` call, by name.
fn side_effect(words: &[Word], engine: Engine) -> Option<String> {
    let list = match engine {
        Engine::Postgres => POSTGRES_SIDE_EFFECTS,
        Engine::MySql | Engine::MariaDb => MYSQL_SIDE_EFFECTS,
        Engine::Sqlite => SQLITE_SIDE_EFFECTS,
    };
    let listed = |name: &str| {
        list.iter().any(|entry| match entry.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == *entry,
        })
    };
    // MariaDB's `NEXT VALUE FOR s` moves a sequence without a call.
    let next_value = words.windows(3).any(|three| {
        matches!(three, [next, value, r#for] if next.is("NEXT") && value.is("VALUE") && r#for.is("FOR"))
    });
    if next_value && matches!(engine, Engine::MySql | Engine::MariaDb) {
        return Some("next value for".into());
    }
    words
        .windows(3)
        .find_map(|three| {
            let [before, name, open] = three else {
                return None;
            };
            // A table or an index named like one, with its columns after it.
            let named = ["INTO", "TABLE", "REFERENCES", "ON"]
                .iter()
                .any(|w| before.is(w));
            let bare = name.text.trim_matches(['"', '`']);
            let call = open.kind == TokenKind::Punct && open.text == "(";
            let name_kind = matches!(name.kind, TokenKind::Word | TokenKind::QuotedIdent);
            (call && name_kind && !named && listed(bare)).then(|| bare.to_lowercase())
        })
        .or_else(|| {
            // A call as the very first words (`pg_sleep(1)` alone is no SQL, but
            // a window of three misses the first name).
            match words {
                [name, open, ..]
                    if open.text == "(" && listed(name.text.trim_matches(['"', '`'])) =>
                {
                    Some(name.text.trim_matches(['"', '`']).to_lowercase())
                }
                _ => None,
            }
        })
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
    // Kerno reads such a comment both ways (C21); the command line, which
    // cannot ask, does not run it at all.
    if matches!(engine, Engine::MySql | Engine::MariaDb) && server_comment(statement, rules) {
        return Err(Refused::ServerComment);
    }
    let words = words(statement, rules);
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
        let after_on = words[at - 1].is("ON");
        word.kind == TokenKind::Word
            && !after_on
            && NOT_IN_A_WRITE.contains(&word.text.as_str())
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

/// A write whose rows the command line counts before it keeps them: an
/// `UPDATE`, a `DELETE`, a `MERGE`, a `REPLACE` (SQLite's `INSERT OR
/// REPLACE` too), an `INSERT … SELECT`, a `CREATE TABLE … AS SELECT`. An
/// `INSERT … VALUES` changes the rows it lists, and is not counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counted {
    /// What it may change, `(schema, name)` as written: every name in its
    /// table clause, aliases and column names included (a name that is no
    /// table is not found, and so harmless); for MySQL's check that each
    /// can be rolled back.
    pub targets: Vec<(Option<String>, String)>,
    /// A `CREATE TABLE … AS SELECT`: MySQL commits it at once.
    pub creates: bool,
}

/// Words of a table clause that name no table.
const CLAUSE_WORDS: &[&str] = &[
    "FROM",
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
    "LOW_PRIORITY",
    "QUICK",
    "IGNORE",
    "INTO",
    "ONLY",
    "LATERAL",
    "IF",
    "NOT",
    "EXISTS",
    "OR",
    "REPLACE",
    "DELAYED",
    "HIGH_PRIORITY",
    "USE",
    "FORCE",
    "INDEX",
    "KEY",
    "FOR",
    "PARTITION",
    "AND",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "UNLOGGED",
    "GLOBAL",
    "LOCAL",
];

/// Whether `statement` (a write the guard let through) is one whose rows
/// are counted, and what it may change.
pub fn counted(statement: &str, rules: LexRules) -> Option<Counted> {
    let words = words(statement, rules);
    let top = |word: &Word, list: &[&str]| word.depth == 0 && list.iter().any(|w| word.is(w));
    let first = words.first()?.text.as_str();
    let after = |start: &str| {
        let at = words.iter().position(|word| top(word, &[start]))?;
        Some(&words[at + 1..])
    };
    // The table clause, up to the first of `ends` (or of a column list's
    // `(` after `INTO`); what parentheses hold (a derived table, a
    // condition) is no table the statement changes, and is skipped.
    let clause = |span: &[Word], ends: &[&str], columns: bool| {
        let end = span
            .iter()
            .position(|word| top(word, ends) || (columns && word.depth == 0 && word.text == "("))
            .unwrap_or(span.len());
        names(&span[..end])
    };
    let until = |span: &[Word], ends: &[&str]| clause(span, ends, false);
    let selects = words
        .iter()
        .skip(1)
        .any(|word| top(word, &["SELECT", "WITH", "TABLE"]));
    let filled = || {
        let ends = ["VALUES", "SELECT", "WITH", "TABLE", "SET", "DEFAULT"];
        after("INTO").map(|span| clause(span, &ends, true))
    };
    let (targets, creates) = match first {
        "UPDATE" => (until(&words[1..], &["SET"]), false),
        "DELETE" => (
            until(&words[1..], &["WHERE", "ORDER", "LIMIT", "RETURNING"]),
            false,
        ),
        "MERGE" => (after("INTO").map(|span| until(span, &["USING"]))?, false),
        "REPLACE" => (
            filled().unwrap_or_else(|| until(&words[1..], &["VALUES", "SELECT", "SET"])),
            false,
        ),
        "INSERT"
            if words.get(1).is_some_and(|w| w.is("OR"))
                && words.get(2).is_some_and(|w| w.is("REPLACE")) =>
        {
            (filled()?, false)
        }
        "INSERT" if selects => (filled()?, false),
        "CREATE" => {
            let object = words
                .iter()
                .skip(1)
                .find(|word| !CREATE_MODIFIERS.contains(&word.text.as_str()))?;
            let copies = words.iter().any(|word| top(word, &["SELECT"]))
                || words.windows(2).any(|pair| {
                    top(&pair[0], &["AS"]) && top(&pair[1], &["SELECT", "WITH", "TABLE", "VALUES"])
                });
            if !object.is("TABLE") || !copies {
                return None;
            }
            (
                after("TABLE").map(|span| clause(span, &["AS", "SELECT"], true))?,
                true,
            )
        }
        _ => return None,
    };
    Some(Counted { targets, creates })
}

/// The names in a table clause, outside parentheses, `schema.name` read as
/// one.
fn names(span: &[Word]) -> Vec<(Option<String>, String)> {
    let bare = |word: &Word| word.raw.trim_matches(['"', '`']).to_string();
    let named = |word: &Word| {
        word.depth == 0
            && matches!(word.kind, TokenKind::Word | TokenKind::QuotedIdent)
            && !CLAUSE_WORDS.contains(&word.text.as_str())
    };
    let mut found = Vec::new();
    let mut at = 0;
    while at < span.len() {
        let word = &span[at];
        let qualified = span.get(at + 1).is_some_and(|dot| dot.text == ".")
            && span.get(at + 2).is_some_and(named);
        if named(word) && qualified {
            found.push((Some(bare(word)), bare(&span[at + 2])));
            at += 3;
        } else {
            if named(word) {
                found.push((None, bare(word)));
            }
            at += 1;
        }
    }
    found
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
    use Refused::{EveryRow, NotUnderstood, ServerComment, SideEffect};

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

    /// Which writes are counted before they are kept, and the tables each
    /// may change (MySQL checks that each can be rolled back).
    #[test]
    fn writes_that_change_rows_are_counted() {
        let rules = LexRules::MYSQL;
        let targets = |sql: &str| counted(sql, rules).map(|counted| counted.targets);
        let has = |sql: &str, schema: Option<&str>, name: &str| {
            let found = targets(sql).unwrap_or_else(|| panic!("not counted: {sql}"));
            let wanted = (schema.map(str::to_string), name.to_string());
            assert!(found.contains(&wanted), "{sql}: {found:?}");
        };
        has("update t set a = 1 where id = 2", None, "t");
        has(
            "update `kerno`.`t1` a join (select id from t3) d on a.id = d.id join t2 on 1 = 1 set t2.x = 1 where a.y = 2",
            Some("kerno"),
            "t1",
        );
        has(
            "update t1 a join (select id from t3) d on a.id = d.id join t2 on 1 = 1 set t2.x = 1 where a.y = 2",
            None,
            "t2",
        );
        has("delete from t where id = 2", None, "t");
        has(
            "delete t1, t2 from t1 join t2 on t1.id = t2.id where t1.a = 1",
            None,
            "t2",
        );
        has("replace into t (id) values (1)", None, "t");
        has("replace t values (1)", None, "t");
        has("insert into t (a) select a from u", None, "t");
        has("insert or replace into t values (1)", None, "t");
        has("create table t2 as select * from t", None, "t2");
        has("create table t2 select * from t", None, "t2");
        let pg = |sql: &str| counted(sql, LexRules::POSTGRES);
        assert!(
            pg("merge into t using u on t.id = u.id when matched then update set a = 1").is_some()
        );
        assert!(
            counted("create table t2 as select 1", rules)
                .unwrap()
                .creates
        );
        assert!(
            !counted("update t set a = 1 where id = 1", rules)
                .unwrap()
                .creates
        );
        for not_counted in [
            "insert into t (a) values (1), (2)",
            "insert into t values ((select 1))",
            "insert into t (id) values (1) on conflict (id) do update set a = 2",
            "create table t (id int)",
            "create view v as select 1",
            "create index i on t (a)",
        ] {
            assert_eq!(pg(not_counted), None, "{not_counted}");
        }
        // Names inside parentheses, aliases' columns: not the derived table.
        let found =
            targets("update t1 join (select id from t3) d on t1.id = d.id set t1.a = 1").unwrap();
        assert!(!found.contains(&(None, "t3".to_string())), "{found:?}");
    }

    #[test]
    fn every_engine_reads_and_writes_only_what_is_known() {
        for engine in Engine::ALL {
            for (sql, expected) in ALL {
                assert_eq!(&gets(sql, engine), expected, "{engine:?}: {sql}");
            }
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
