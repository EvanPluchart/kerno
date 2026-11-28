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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Not known to be a read, and `--write` was not given.
    MayWrite,
    /// Not a write the command line understands, with `--write`.
    NotUnderstood,
    /// An `UPDATE` or `DELETE` whose `WHERE` holds for every row.
    EveryRow,
}

/// A meaningful token: its kind, its text in upper case, its depth in
/// parentheses.
struct Word {
    kind: TokenKind,
    text: String,
    depth: usize,
}

fn words(statement: &str, rules: LexRules) -> Vec<Word> {
    let mut depth = 0usize;
    let mut words = Vec::new();
    for token in lex(statement, rules) {
        if token.kind.is_trivia() || token.kind == TokenKind::Semicolon {
            continue;
        }
        let text = statement[token.range].to_uppercase();
        if token.kind == TokenKind::Punct && text == ")" {
            depth = depth.saturating_sub(1);
        }
        words.push(Word {
            kind: token.kind,
            text: text.clone(),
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

/// SQLite's pragmas that only read, when given no value.
const READ_PRAGMAS: [&str; 20] = [
    "TABLE_INFO",
    "TABLE_XINFO",
    "TABLE_LIST",
    "INDEX_LIST",
    "INDEX_INFO",
    "INDEX_XINFO",
    "FOREIGN_KEY_LIST",
    "FOREIGN_KEY_CHECK",
    "DATABASE_LIST",
    "COLLATION_LIST",
    "FUNCTION_LIST",
    "PRAGMA_LIST",
    "COMPILE_OPTIONS",
    "INTEGRITY_CHECK",
    "QUICK_CHECK",
    "PAGE_COUNT",
    "PAGE_SIZE",
    "ENCODING",
    "USER_VERSION",
    "SCHEMA_VERSION",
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
/// pragmas of [`READ_PRAGMAS`] without a value.
fn is_read(words: &[Word], class: &StatementClass, engine: Engine) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    let holds = |list: &[&str]| words.iter().any(|word| list.iter().any(|w| word.is(w)));
    match first.text.as_str() {
        "SELECT" | "VALUES" | "TABLE" | "WITH" | "EXPLAIN" | "DESCRIBE" | "DESC" | "SHOW" => {
            !class.writes && !holds(&NOT_IN_A_READ)
        }
        // The classifier counts a pragma as a write: it does not know them.
        "PRAGMA" if engine == Engine::Sqlite => {
            let given = words.iter().any(|word| word.text == "=");
            let name = words
                .iter()
                .skip(1)
                .take_while(|word| word.text != "(")
                .filter(|word| word.kind == TokenKind::Word)
                .last();
            !given && name.is_some_and(|name| READ_PRAGMAS.contains(&name.text.as_str()))
        }
        _ => false,
    }
}

/// Checks `statement` (one statement, read with `class`) for the command
/// line: `Ok` when it may run with `write` as given.
pub fn check(
    statement: &str,
    class: &StatementClass,
    engine: Engine,
    write: bool,
) -> Result<(), Refused> {
    let rules = LexRules::of(engine);
    let words = words(statement, rules);
    if is_read(&words, class, engine) {
        return Ok(());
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
    Ok(())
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
        let class = classify(sql, LexRules::of(engine));
        match (
            check(sql, &class, engine, false),
            check(sql, &class, engine, true),
        ) {
            (Ok(()), _) => Gets::Read,
            (Err(Refused::MayWrite), Ok(())) => Gets::Write,
            (Err(Refused::MayWrite), Err(why)) => Gets::Refused(why),
            other => panic!("{sql}: {other:?}"),
        }
    }

    use Gets::{Read, Refused as No, Write};
    use Refused::{EveryRow, NotUnderstood};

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
            (my, "do sleep(1)", No(NotUnderstood)),
            (maria, "analyze select 1", No(NotUnderstood)),
            (maria, "show databases", Read),
            (lite, "pragma table_info(t)", Read),
            (lite, "pragma main.index_list('t')", Read),
            (lite, "pragma user_version", Read),
            (lite, "pragma user_version = 3", No(NotUnderstood)),
            (lite, "pragma journal_mode", No(NotUnderstood)),
            (lite, "attach database '/tmp/x' as x", No(NotUnderstood)),
            (lite, "vacuum", No(NotUnderstood)),
            (pg, "pragma table_info(t)", No(NotUnderstood)),
        ] {
            assert_eq!(gets(sql, engine), expected, "{engine:?}: {sql}");
        }
    }
}
