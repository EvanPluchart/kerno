//! What a statement does, read from its text: whether it writes, whether
//! it destroys, whether rows come back.
//!
//! The app refuses writes on read-only connections and asks before
//! destructive statements with this, so every doubt is settled on the
//! careful side: a statement that is not recognised counts as a write.
//! What a function called from a `SELECT` does cannot be seen here; the
//! read-only session opened on the server covers that.

use super::lex::{LexRules, TokenKind, lex, oracle_ascii};

/// What a statement does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementClass {
    /// The family of the statement.
    pub kind: StatementKind,
    /// It would change data or schema: blocked on a read-only connection.
    pub writes: bool,
    /// It can lose data at once (`DROP`, `TRUNCATE`, `DELETE` or `UPDATE`
    /// without `WHERE`, `ALTER ... DROP`, a `MERGE` that deletes, or a
    /// `PREPARE` of one of them): asks for confirmation.
    pub destructive: bool,
    /// Best guess: a result grid is expected.
    pub returns_rows: bool,
}

/// The family of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    /// `SELECT`, `VALUES`, `TABLE`, and `WITH` ending in one of them.
    Select,
    /// `INSERT` and MySQL's `REPLACE`.
    Insert,
    /// `UPDATE`.
    Update,
    /// `DELETE`.
    Delete,
    /// `MERGE`.
    Merge,
    /// `CREATE`, `ALTER`, `DROP`, `RENAME`, `COMMENT ON`.
    Ddl,
    /// `TRUNCATE`.
    Truncate,
    /// Transaction control.
    Transaction(TxCommand),
    /// `EXPLAIN`, `DESCRIBE`, and MariaDB's `ANALYZE <statement>`.
    Explain,
    /// `SHOW`.
    Show,
    /// `SET` and `RESET`.
    Set,
    /// `CALL`.
    Call,
    /// PostgreSQL's `COPY`.
    Copy,
    /// `USE`.
    Use,
    /// Anything else, an empty statement included.
    Other,
}

/// A transaction control command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxCommand {
    /// `BEGIN`, `START TRANSACTION`.
    Begin,
    /// `COMMIT`, `END`.
    Commit,
    /// `ROLLBACK`, `ABORT`.
    Rollback,
    /// `SAVEPOINT name`.
    Savepoint,
    /// `RELEASE [SAVEPOINT] name`.
    Release,
    /// `ROLLBACK TO [SAVEPOINT] name`.
    RollbackTo,
}

/// A token that carries SQL meaning, and how many parentheses enclose it.
#[derive(Clone, Copy)]
struct Tok<'a> {
    kind: TokenKind,
    text: &'a str,
    depth: usize,
    /// The versioned comment it was read from, numbered from 1, or 0: a
    /// MySQL server may skip such a comment (see [`collect`]).
    comment: u32,
}

impl Tok<'_> {
    /// Whether this is the bare word `word`, in any case.
    fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }
}

/// The statements a plan can be asked for, and the ones a `WITH` ends in.
const QUERY_WORDS: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "WITH", "VALUES", "TABLE",
];

/// Says what `statement` does, from its text alone.
///
/// `statement` is one statement, as [`super::split_statements`] cuts them.
/// If it holds several anyway, it writes or destroys as soon as one of
/// them does.
///
/// A versioned comment (`/*!80000 … */`, `/*M! … */`) runs on some servers
/// and not on others, so the statement is read both ways: with every such
/// comment and without any, and it writes or destroys as soon as one of
/// the two readings does (C21). What it is (`kind`, `returns_rows`) is the
/// reading with the comments.
///
/// The same goes for the ways a session's settings may make the server
/// read the text ([`LexRules::readings`]): where a quote Kerno reads as
/// escaped ends a string for the server, what follows is SQL to it, and
/// the statement writes or destroys as soon as one reading does (K86).
pub fn classify(statement: &str, rules: LexRules) -> StatementClass {
    let mut class = classify_reading(statement, rules);
    for other in rules.readings().into_iter().skip(1) {
        let more = classify_reading(statement, other);
        class.writes |= more.writes;
        class.destructive |= more.destructive;
    }
    class
}

/// Whether `statement` would make the session stop being read-only, or a
/// later transaction of it (K86): a `READ WRITE` transaction mode (`SET
/// SESSION CHARACTERISTICS AS TRANSACTION READ WRITE`, MySQL's `SET
/// [SESSION] TRANSACTION READ WRITE`, `BEGIN` or `START TRANSACTION READ
/// WRITE`), a `SET` or `RESET` of a read-only setting
/// (`default_transaction_read_only`, `transaction_read_only`,
/// `tx_read_only`, `@@session.…`, quoted or not), `RESET ALL`, `DISCARD
/// ALL`, SQLite's `PRAGMA query_only` given a value, and any call of
/// PostgreSQL's `set_config` (bare, quoted or qualified, whatever its
/// arguments: a name built by `||` or `format` is not read). A `U&"…"` name
/// counts as one of them: its escapes may spell any. Such a statement writes
/// nothing, so [`classify`] does not count it as a write; a read-only
/// connection refuses it all the same, since the server's read-only session
/// is what stops a function that writes. A word list is a guard, not a
/// proof: the drivers check the session after each statement as well
/// (D-152). Read under every reading of the text.
pub fn leaves_read_only(statement: &str, rules: LexRules) -> bool {
    // MySQL's `autocommit` leaves nothing by itself, but with `SET
    // TRANSACTION` it is how a session holds a transaction of its choosing.
    const SETTINGS: [&str; 5] = [
        "default_transaction_read_only",
        "transaction_read_only",
        "tx_read_only",
        "query_only",
        "autocommit",
    ];
    rules.readings().into_iter().any(|rules| {
        let tokens = nested_tokens(statement, rules);
        let unquoted = |token: &Tok| {
            token
                .text
                .trim_matches(['"', '`', '\'', '[', ']'])
                .to_ascii_lowercase()
        };
        let escaped = |token: &Tok| {
            token.kind == TokenKind::QuotedIdent
                && token
                    .text
                    .get(..2)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("u&"))
        };
        let named = |token: &Tok| {
            let text = matches!(
                token.kind,
                TokenKind::Word | TokenKind::QuotedIdent | TokenKind::String
            );
            escaped(token)
                || (text
                    && SETTINGS
                        .iter()
                        .any(|setting| unquoted(token).ends_with(setting)))
        };
        let read_write = tokens
            .windows(2)
            .any(|pair| pair[0].is("READ") && pair[1].is("WRITE"));
        let first = tokens.first();
        let starts = |word: &str| first.is_some_and(|first| first.is(word));
        let valued = tokens
            .iter()
            .any(|token| is_punct(token, "=") || is_punct(token, "("));
        let sets = starts("SET") || starts("RESET") || (starts("PRAGMA") && valued);
        let sets = sets && tokens.iter().skip(1).any(&named);
        let resets_all = (starts("RESET") || starts("DISCARD"))
            && tokens.get(1).is_some_and(|token| token.is("ALL"));
        let configures = tokens.iter().any(|token| {
            matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdent)
                && (unquoted(token) == "set_config" || escaped(token))
        });
        // Oracle: any `ALTER SESSION` (`SET READ_ONLY = FALSE` ends it, `SET
        // CONTAINER` and `SET CURRENT_SCHEMA` change what the next
        // statements reach), and a block, whose dynamic SQL may run one.
        let oracle = rules.oracle_tokens
            && ((starts("ALTER") && tokens.get(1).is_some_and(|token| token.is("SESSION")))
                || super::split::is_plsql_unit(statement, rules));
        read_write || sets || resets_all || configures || oracle
    })
}

/// Whether every reading of `statement` ([`LexRules::readings`]) takes it
/// as one statement, and none holds a comment a MySQL server runs
/// (`/*! … */`, `/*M! … */`): what a careful connection still sends when
/// the server cannot read the statement before it runs it (MySQL's 1295,
/// K86).
pub fn plainly_one(statement: &str, rules: LexRules) -> bool {
    rules.readings().into_iter().all(|rules| {
        super::split_statements(statement, rules).len() <= 1
            && !lex(statement, rules).iter().any(|token| {
                let text = &statement[token.range.clone()];
                rules.hash_comments
                    && token.kind == TokenKind::BlockComment
                    && ["/*!", "/*M!", "/*m!"]
                        .iter()
                        .any(|marker| text.starts_with(marker))
            })
    })
}

/// [`classify`] under one set of rules.
fn classify_reading(statement: &str, rules: LexRules) -> StatementClass {
    let tokens = nested_tokens(statement, rules);
    let mut class = classify_all(&tokens, rules);
    if let Some(skipped) = without_versioned(&tokens) {
        let more = classify_all(&skipped, rules);
        class.writes |= more.writes;
        class.destructive |= more.destructive;
    }
    class
}

/// [`classify`] on one reading of the tokens.
fn classify_all(tokens: &[Tok], rules: LexRules) -> StatementClass {
    if rules.oracle_tokens {
        return oracle(tokens, rules);
    }
    classify_parts(tokens, rules)
}

/// [`classify_all`] but Oracle's own rules.
fn classify_parts(tokens: &[Tok], rules: LexRules) -> StatementClass {
    let mut parts = tokens
        .split(|token| token.kind == TokenKind::Semicolon)
        .filter(|part| !part.is_empty());
    let Some(first) = parts.next() else {
        return other(false);
    };
    let mut class = classify_tokens(first, rules);
    // The body of a routine, trigger or event is stored, not run.
    if !first[0].is("CREATE") {
        for part in parts {
            let more = classify_tokens(part, rules);
            class.writes |= more.writes;
            class.destructive |= more.destructive;
        }
    }
    if rules.go_batches && !tsql_definition(tokens) {
        tsql_statements(tokens, &mut class);
    }
    class
}

/// The T-SQL words a statement of a batch may start with: what ends the
/// reach of an `UPDATE` or `DELETE` (its `WHERE` comes before the next).
const TSQL_STARTS: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "DROP",
    "TRUNCATE",
    "CREATE",
    "ALTER",
    "EXEC",
    "EXECUTE",
    "DECLARE",
    "SET",
    "IF",
    "ELSE",
    "WHILE",
    "BEGIN",
    "END",
    "COMMIT",
    "ROLLBACK",
    "SAVE",
    "PRINT",
    "RAISERROR",
    "THROW",
    "WAITFOR",
    "USE",
    "GRANT",
    "REVOKE",
    "DENY",
    "RETURN",
    "GOTO",
    "BREAK",
    "CONTINUE",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "KILL",
    "BULK",
];

/// The T-SQL words that write wherever a statement of a batch starts with
/// them (and `INTO`, of `SELECT … INTO`).
const TSQL_WRITES: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "DROP",
    "TRUNCATE",
    "CREATE",
    "ALTER",
    "EXEC",
    "EXECUTE",
    "GRANT",
    "REVOKE",
    "DENY",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "KILL",
    "BULK",
    "SHUTDOWN",
    "RECONFIGURE",
    "SETUSER",
    "RECEIVE",
    "SEND",
    "MOVE",
    "WRITETEXT",
    "UPDATETEXT",
    "ENABLE",
    "DISABLE",
    "INTO",
];

/// Whether the T-SQL statement defines a routine, a trigger or a view
/// (`CREATE [OR ALTER] | ALTER` + `PROC[EDURE]`, `FUNCTION`, `TRIGGER`,
/// `VIEW`): its body is stored, not run, and the batch holds nothing else.
fn tsql_definition(tokens: &[Tok]) -> bool {
    let rest = match tokens {
        [create, or, alter, rest @ ..]
            if create.is("CREATE") && or.is("OR") && alter.is("ALTER") =>
        {
            rest
        }
        [first, rest @ ..] if first.is_any(&["CREATE", "ALTER"]) => rest,
        _ => return false,
    };
    rest.first()
        .is_some_and(|object| object.is_any(&["PROC", "PROCEDURE", "FUNCTION", "TRIGGER", "VIEW"]))
}

/// A T-SQL batch needs no `;` between its statements (`SELECT 1 DELETE
/// FROM t` is two), so what the first statement is says nothing of the
/// rest: the text writes when any of [`TSQL_WRITES`] stands outside
/// parentheses after its start, destroys when `DROP`, `TRUNCATE` or a
/// `MERGE`'s `THEN DELETE` does, and when an `UPDATE` or `DELETE` has no
/// `WHERE` of its own before the next statement starts ([`TSQL_STARTS`];
/// a `CASE … ELSE … END` is the statement's own). A foreign key's `ON
/// DELETE CASCADE` is a clause ([`tsql_clause`]), a word before `(` a
/// function (`UPDATE(col)`). Read on the careful side: a word that only looks like a
/// statement makes a read a write, never the other way (K88, D-154).
fn tsql_statements(tokens: &[Tok], class: &mut StatementClass) {
    // No read-only session stops these on the server (review of K88,
    // D-156): `NEXT VALUE FOR` moves a sequence, and `OPENQUERY`,
    // `OPENROWSET` and `OPENDATASOURCE` send a text to another server, which
    // runs it whatever it does. At any depth.
    let next_value = tokens
        .windows(3)
        .any(|three| three[0].is("NEXT") && three[1].is("VALUE") && three[2].is("FOR"));
    let remote = tokens.windows(2).any(|pair| {
        pair[0].is_any(&["OPENQUERY", "OPENROWSET", "OPENDATASOURCE"]) && is_punct(&pair[1], "(")
    });
    class.writes |= next_value || remote;
    for (index, token) in tokens.iter().enumerate() {
        if token.depth != 0 || token.kind != TokenKind::Word {
            continue;
        }
        // `UPDATE(col)` is a trigger's function; no other word of these
        // lists is one (`EXEC (N'…')` runs its text).
        let called = token.is("UPDATE")
            && tokens
                .get(index + 1)
                .is_some_and(|next| is_punct(next, "("));
        if tsql_clause(tokens, index) || called {
            continue;
        }
        if index > 0 && token.is_any(TSQL_WRITES) {
            class.writes = true;
        }
        let after_then = index > 0 && tokens[index - 1].is("THEN");
        if token.is_any(&["DROP", "TRUNCATE"]) || token.is("DELETE") && after_then {
            class.destructive = true;
        }
        if token.is_any(&["UPDATE", "DELETE"]) && !after_then && !tsql_where(tokens, index) {
            class.destructive = true;
        }
    }
}

/// Whether the `DELETE` or `UPDATE` at `index` is a foreign key's clause
/// (`ON DELETE CASCADE`, `ON UPDATE SET NULL`, `NO ACTION`): after `ON` and
/// before what a key does. After `ON` alone it may start a statement (`SET
/// NOCOUNT ON DELETE FROM t`).
fn tsql_clause(tokens: &[Tok], index: usize) -> bool {
    index > 0
        && tokens[index - 1].is("ON")
        && tokens[index].is_any(&["DELETE", "UPDATE"])
        && tokens
            .get(index + 1)
            .is_some_and(|next| next.is_any(&["CASCADE", "NO", "SET", "RESTRICT"]))
}

/// Whether the `UPDATE` or `DELETE` at `index` has a `WHERE` before the
/// next statement of the batch starts.
fn tsql_where(tokens: &[Tok], index: usize) -> bool {
    let update = tokens[index].is("UPDATE");
    let mut cases = 0usize;
    for token in &tokens[index + 1..] {
        if token.kind == TokenKind::Semicolon {
            return false;
        }
        if token.depth > 0 || token.kind != TokenKind::Word {
            continue;
        }
        if token.is("CASE") {
            cases += 1;
        } else if cases > 0 && token.is("END") {
            cases -= 1;
        } else if token.is("WHERE") {
            return true;
        } else if cases == 0 && token.is_any(TSQL_STARTS) && !(update && token.is("SET")) {
            return false;
        }
    }
    false
}

/// Packages of Oracle's own whose functions, called from a query, only
/// read: everything else of `DBMS_*` and `UTL_*` counts as a write
/// (`DBMS_XMLGEN.GETXML` runs the query it is given, `DBMS_LOCK.SLEEP`
/// waits, `UTL_HTTP` reaches another server).
pub(crate) const ORACLE_READ_PACKAGES: &[&str] =
    &["DBMS_LOB", "DBMS_RANDOM", "DBMS_XPLAN", "DBMS_METADATA"];
/// Oracle's types that fetch a URL from the server (`HTTPURITYPE('http://…')
/// .GETCLOB()`, and `URIFACTORY.GETURI`, which makes one).
const ORACLE_NETWORK_TYPES: &[&str] = &["HTTPURITYPE", "URIFACTORY"];

/// Of those, the functions that write: a LOB written, a seed set.
pub(crate) const ORACLE_PACKAGE_WRITES: &[&str] = &[
    "WRITE",
    "WRITEAPPEND",
    "APPEND",
    "ERASE",
    "TRIM",
    "COPY",
    "LOADFROMFILE",
    "LOADBLOBFROMFILE",
    "LOADCLOBFROMFILE",
    "CONVERTTOBLOB",
    "CONVERTTOCLOB",
    "FRAGMENT_DELETE",
    "FRAGMENT_INSERT",
    "FRAGMENT_MOVE",
    "FRAGMENT_REPLACE",
    "OPEN",
    "CLOSE",
    "CREATETEMPORARY",
    "FREETEMPORARY",
    "SEED",
    "INITIALIZE",
    "TERMINATE",
    "SET_TRANSFORM_PARAM",
    "SET_FILTER",
];

/// What an Oracle statement does (K89, D-155). Oracle runs one statement per
/// call, but a PL/SQL block holds many and a query can call PL/SQL:
///
/// - an anonymous block (`DECLARE`, `BEGIN`, `<<label>>`) writes; it
///   destroys when it holds a `DROP`, a `TRUNCATE`, an `UPDATE` or `DELETE`
///   without a `WHERE` of its own, a `MERGE`'s `THEN DELETE`, or dynamic SQL
///   (`EXECUTE IMMEDIATE`, `DBMS_SQL`), whose text cannot be read;
/// - `SELECT … FOR UPDATE` and `LOCK TABLE` take locks and open a
///   transaction: writes; `EXPLAIN PLAN` writes the plan table;
/// - `ALTER SESSION` writes nothing and is no DDL (it commits nothing), but
///   changes what later statements do ([`leaves_read_only`] counts it);
///   `SET TRANSACTION` begins a transaction;
/// - `PURGE` and `FLASHBACK` lose data at once;
/// - `EXEC` is SQL*Plus's word, which the server refuses: Kerno runs no
///   SQL*Plus command, and counts it as a call;
/// - a query that defines PL/SQL (`WITH FUNCTION`), names a database link
///   (`t@link`: another server runs it, read-only or not), moves a sequence
///   (`s.NEXTVAL`) or calls a package of Oracle's that acts (`DBMS_*`,
///   `UTL_*` but [`ORACLE_READ_PACKAGES`]) writes. A function of the
///   database's own may write too (an autonomous transaction): the read-only
///   session stops it on 23ai, which is why Kerno opens one.
fn oracle(tokens: &[Tok], rules: LexRules) -> StatementClass {
    use StatementKind::*;
    let Some(first) = tokens.first() else {
        return other(false);
    };
    let second = |word: &str| tokens.get(1).is_some_and(|token| token.is(word));
    let block = first.is_any(&["DECLARE", "BEGIN"])
        || (is_punct(first, "<") && tokens.get(1).is_some_and(|t| is_punct(t, "<")));
    let mut class = if block {
        class(Other, true, plsql_destroys(tokens), false)
    } else if first.is("WITH") && (second("FUNCTION") || second("PROCEDURE")) {
        // Its `;` belong to the functions it defines.
        class(Select, true, false, true)
    } else if first.is("ALTER") && second("SESSION") {
        class(Set, false, false, false)
    } else if first.is("SET") && second("TRANSACTION") {
        class(Transaction(TxCommand::Begin), false, false, false)
    } else if first.is("EXPLAIN") {
        class(Explain, true, false, false)
    } else if first.is_any(&["PURGE", "FLASHBACK"]) {
        class(Other, true, true, false)
    } else if first.is_any(&["EXEC", "EXECUTE"]) {
        class(Call, true, false, false)
    } else {
        classify_parts(tokens, rules)
    };
    // What a query or a write reaches beyond its rows, at any depth.
    let named: Vec<(TokenKind, &str)> = (tokens.iter())
        .map(|token| (token.kind, token.text))
        .collect();
    let acts = oracle_acts(&named).is_some()
        || tokens.windows(2).any(|pair| {
            (pair[0].is("FOR") && pair[1].is("UPDATE"))
                || (pair[0].is("WITH") && pair[1].is_any(&["FUNCTION", "PROCEDURE"]))
        });
    class.writes |= acts || first.is("LOCK");
    class
}

/// The name a token stands for to Oracle, in upper case: a bare word's, or
/// a quoted name's inner text (`"DBMS_LOCK"`, `”x"`). Quoted names are
/// case-sensitive to Oracle, so `"dbms_lock"` is not the package unless an
/// object of that name exists: read in upper case, it counts as one, on the
/// careful side.
fn oracle_name(kind: TokenKind, text: &str) -> Option<String> {
    match kind {
        TokenKind::Word => Some(text.to_uppercase()),
        TokenKind::QuotedIdent => {
            let inner = text.trim_start_matches(['"', '\u{201d}']);
            Some(inner.strip_suffix('"').unwrap_or(inner).to_uppercase())
        }
        _ => None,
    }
}

/// Why an Oracle statement acts beyond the rows it reads or writes, named,
/// or `None` (K89, D-155): a package of Oracle's that acts (every `DBMS_*`
/// and `UTL_*` but the reading functions of [`ORACLE_READ_PACKAGES`]), a
/// sequence moved (`NEXTVAL`), a database link (`t@link`, `f@link(…)`), or a
/// quoted name called as a function, which Kerno cannot tell from a package
/// of Oracle's or a function that writes. Names are read bare and quoted
/// alike (`"SYS"."DBMS_XMLGEN"`, `seq."NEXTVAL"`: review of K89). `tokens`
/// are the meaningful tokens, fullwidth signs read as ASCII ones.
pub(crate) fn oracle_acts(tokens: &[(TokenKind, &str)]) -> Option<String> {
    let punct = |at: usize, sign: &str| {
        tokens
            .get(at)
            .is_some_and(|(kind, text)| *kind == TokenKind::Punct && *text == sign)
    };
    let name = |at: usize| {
        tokens
            .get(at)
            .and_then(|(kind, text)| oracle_name(*kind, text))
    };
    (0..tokens.len()).find_map(|at| {
        let (kind, _) = tokens[at];
        let Some(this) = name(at) else {
            return (punct(at, "@") && at > 0 && name(at - 1).is_some())
                .then(|| "a database link".to_string());
        };
        let package = ["DBMS_", "UTL_"]
            .iter()
            .any(|prefix| this.len() > prefix.len() && this.starts_with(prefix));
        let writing = |function: String| ORACLE_PACKAGE_WRITES.contains(&function.as_str());
        let reading = ORACLE_READ_PACKAGES.contains(&this.as_str())
            && !(punct(at + 1, ".") && name(at + 2).is_some_and(writing));
        if package && !reading {
            Some(this.to_lowercase())
        } else if ORACLE_NETWORK_TYPES.contains(&this.as_str()) {
            // `UTL_HTTP` under another name: the server fetches a URL, and
            // a read-only session lets it (review of K89, asked of the
            // server: only the network's access list stopped it).
            Some(this.to_lowercase())
        } else if this == "NEXTVAL" {
            Some("nextval".into())
        } else if this == "EXTERNAL" && punct(at + 1, "(") {
            // An inline external table: its log file is written on the
            // server, its PREPROCESSOR runs a program (review of K89 O4,
            // D-166).
            Some("an inline external table".into())
        } else if this == "EXTERNAL" && name(at + 1).is_some_and(|next| next == "MODIFY") {
            // An external table's directory and files changed for one
            // query: the server reads and writes where it names (seen).
            Some("an external table's MODIFY".into())
        } else if kind == TokenKind::QuotedIdent && punct(at + 1, "(") {
            Some("a quoted function name".into())
        } else {
            None
        }
    })
}

/// Whether a PL/SQL block loses data at once, read on the careful side
/// ([`oracle`]).
fn plsql_destroys(tokens: &[Tok]) -> bool {
    tokens.iter().enumerate().any(|(at, token)| {
        let previous = at.checked_sub(1).map(|before| &tokens[before]);
        let after = |word: &str| previous.is_some_and(|previous| previous.is(word));
        // Not a statement: a cursor's `FOR UPDATE`. A `MERGE`'s `DELETE`
        // always has its `WHERE` in Oracle.
        let modifies = token.is_any(&["UPDATE", "DELETE"]) && !after("FOR");
        let unbounded = modifies
            && !tokens[at + 1..]
                .iter()
                .take_while(|next| next.kind != TokenKind::Semicolon)
                .any(|next| next.depth == token.depth && next.is("WHERE"));
        token.is_any(&["DROP", "TRUNCATE", "DBMS_SQL"])
            || (token.is("IMMEDIATE") && after("EXECUTE"))
            || unbounded
    })
}

/// The meaningful tokens of `statement`, each with the number of
/// parentheses around it (a parenthesis counts as outside itself).
fn nested_tokens(statement: &str, rules: LexRules) -> Vec<Tok<'_>> {
    let mut tokens = Vec::new();
    collect(statement, rules, 0, &mut 0, &mut tokens);
    set_depths(&mut tokens);
    tokens
}

/// The tokens as a server that skips every versioned comment reads them,
/// or `None` when there is no such comment.
fn without_versioned<'a>(tokens: &[Tok<'a>]) -> Option<Vec<Tok<'a>>> {
    if tokens.iter().all(|token| token.comment == 0) {
        return None;
    }
    let mut kept: Vec<Tok> = tokens
        .iter()
        .filter(|token| token.comment == 0)
        .copied()
        .collect();
    set_depths(&mut kept);
    Some(kept)
}

fn set_depths(tokens: &mut [Tok]) {
    let mut depth = 0usize;
    for token in tokens {
        if token.kind == TokenKind::Punct && token.text == ")" {
            depth = depth.saturating_sub(1);
        }
        token.depth = depth;
        if token.kind == TokenKind::Punct && token.text == "(" {
            depth += 1;
        }
    }
}

/// What [`single_table_select`] says of a statement that is no `SELECT`
/// at all, or several statements.
pub const NOT_A_SELECT: &str = "is not a single SELECT";

/// Functions that return several rows for one: in the select list they
/// repeat the row of the table they are called on (PostgreSQL).
const SET_RETURNING: &[&str] = &[
    "UNNEST",
    "GENERATE_SERIES",
    "GENERATE_SUBSCRIPTS",
    "JSON_ARRAY_ELEMENTS",
    "JSON_ARRAY_ELEMENTS_TEXT",
    "JSONB_ARRAY_ELEMENTS",
    "JSONB_ARRAY_ELEMENTS_TEXT",
    "JSON_EACH",
    "JSON_EACH_TEXT",
    "JSONB_EACH",
    "JSONB_EACH_TEXT",
    "JSON_OBJECT_KEYS",
    "JSONB_OBJECT_KEYS",
    "JSONB_PATH_QUERY",
    "REGEXP_MATCHES",
    "REGEXP_SPLIT_TO_TABLE",
    "STRING_TO_TABLE",
];

/// Why the rows of `statement` may not be the rows of one table as they
/// are stored, each shown once, read from its text: [`NOT_A_SELECT`], or
/// what the statement does that prevents it ("joins tables", "uses
/// DISTINCT"…), to follow "the statement". `None` for a plain `SELECT`
/// from one table, whatever its aliases, `WHERE`, `ORDER BY` or `LIMIT`.
///
/// The rules are DBeaver's single-source query (`SQLQuery`,
/// `isPotentiallySingleSourceSelect`: no join, no grouping, no `INTO`, a
/// table as the `FROM` item), read on tokens instead of a parse tree, plus
/// what repeats or merges rows: `DISTINCT`, set operations, `WITH`, and a
/// set-returning function in the select list. The columns a result shows
/// are told by the server ([`crate::result::ColumnOrigin`]); this covers
/// what origins cannot see, such as a table joined to itself.
pub fn single_table_select(statement: &str, rules: LexRules) -> Option<&'static str> {
    let tokens = nested_tokens(statement, rules);
    // Either reading of a versioned comment may be the one that runs.
    single_table_tokens(&tokens, rules).or_else(|| {
        without_versioned(&tokens).and_then(|skipped| single_table_tokens(&skipped, rules))
    })
}

/// [`single_table_select`] on one reading of the tokens.
fn single_table_tokens(tokens: &[Tok], rules: LexRules) -> Option<&'static str> {
    let mut parts = tokens
        .split(|token| token.kind == TokenKind::Semicolon)
        .filter(|part| !part.is_empty());
    let (Some(tokens), None) = (parts.next(), parts.next()) else {
        return Some(NOT_A_SELECT);
    };
    let class = classify_tokens(tokens, rules);
    if class.kind != StatementKind::Select || class.writes {
        return Some(NOT_A_SELECT);
    }
    let first = &tokens[0];
    if first.is("WITH") {
        return Some("uses WITH");
    }
    if first.is("TABLE") {
        return None;
    }
    if !first.is("SELECT") {
        // `VALUES …`, or `(SELECT …) UNION (SELECT …)`.
        return Some(NOT_A_SELECT);
    }
    let top = |token: &Tok| token.depth == first.depth;
    // Where the FROM item ends: a clause, or what the engine adds to a
    // table (sampling, index hints, partitions) and opens a parenthesis on.
    const AFTER_FROM: &[&str] = &[
        "WHERE",
        "GROUP",
        "HAVING",
        "WINDOW",
        "ORDER",
        "LIMIT",
        "OFFSET",
        "FETCH",
        "FOR",
        "LOCK",
        "TABLESAMPLE",
        "USE",
        "FORCE",
        "IGNORE",
        "PARTITION",
    ];
    let mut in_select = true;
    let mut in_from = false;
    for (index, token) in tokens.iter().enumerate().skip(1) {
        let next_opens = tokens
            .get(index + 1)
            .is_some_and(|next| is_punct(next, "("));
        if in_select && token.is_any(SET_RETURNING) && next_opens {
            return Some("repeats rows with a set-returning function");
        }
        if !top(token) {
            continue;
        }
        if token.is("DISTINCT") {
            return Some("uses DISTINCT");
        }
        if token.is_any(&["GROUP", "HAVING"]) {
            return Some("groups rows");
        }
        if token.is_any(&["UNION", "INTERSECT", "EXCEPT", "MINUS"]) {
            return Some("combines several results");
        }
        if token.is_any(&["JOIN", "STRAIGHT_JOIN"]) {
            return Some("joins tables");
        }
        if token.is("FROM") {
            (in_select, in_from) = (false, true);
        } else if in_from && token.is_any(AFTER_FROM) {
            in_from = false;
        } else if in_from && is_punct(token, ",") {
            return Some("joins tables");
        } else if in_from && is_punct(token, "(") {
            return Some("reads from a subquery or a function");
        }
    }
    None
}

/// Appends the meaningful tokens of `source` to `out`, each marked with
/// `comment`. MySQL runs what is inside `/*! ... */` comments (dumps are
/// full of them), so there the content of such a comment counts as SQL.
/// `/*!NNNNN ... */` runs only from server version NNNNN, and MariaDB's
/// `/*M! ... */` only on MariaDB (MySQL skips it), so their tokens are
/// marked with a number of their own (`last` counts them): a keyword there
/// may make a statement more dangerous, never less (C21, D-079). On
/// PostgreSQL rules they are plain comments.
fn collect<'a>(
    source: &'a str,
    rules: LexRules,
    comment: u32,
    last: &mut u32,
    out: &mut Vec<Tok<'a>>,
) {
    for token in lex(source, rules) {
        let text = &source[token.range];
        match token.kind {
            TokenKind::BlockComment if rules.hash_comments => {
                // `/*m!` as MariaDB's own: when in doubt, read as run.
                let mariadb_code = text
                    .strip_prefix("/*M!")
                    .or_else(|| text.strip_prefix("/*m!"));
                let (code, mariadb) = match mariadb_code {
                    Some(code) => (Some(code), true),
                    None => (text.strip_prefix("/*!"), false),
                };
                if let Some(code) = code {
                    let code = code.strip_suffix("*/").unwrap_or(code);
                    // An optional version number comes first.
                    let body = code.trim_start_matches(|c: char| c.is_ascii_digit());
                    let versioned = mariadb || body.len() < code.len();
                    let inner = if versioned {
                        *last += 1;
                        *last
                    } else {
                        comment
                    };
                    collect(body, rules, inner, last, out);
                }
            }
            kind if kind.is_trivia() => {}
            kind => out.push(Tok {
                kind,
                // Oracle reads `（` as `(`, `；` as `;` (K89).
                text: match rules.oracle_tokens {
                    true => text.chars().next().and_then(oracle_ascii).unwrap_or(text),
                    false => text,
                },
                depth: 0,
                comment,
            }),
        }
    }
}

fn class(
    kind: StatementKind,
    writes: bool,
    destructive: bool,
    returns_rows: bool,
) -> StatementClass {
    StatementClass {
        kind,
        writes,
        destructive,
        returns_rows,
    }
}

fn other(writes: bool) -> StatementClass {
    class(StatementKind::Other, writes, false, false)
}

fn is_punct(token: &Tok, text: &str) -> bool {
    token.kind == TokenKind::Punct && token.text == text
}

/// Classifies one statement. `tokens` is not empty.
fn classify_tokens(tokens: &[Tok], rules: LexRules) -> StatementClass {
    use StatementKind::*;
    // `(SELECT ...) UNION (SELECT ...)`: the statement is what the
    // parentheses open on.
    let start = tokens
        .iter()
        .take_while(|token| is_punct(token, "("))
        .count();
    let tokens = &tokens[start..];
    let Some(first) = tokens.first().filter(|token| token.kind == TokenKind::Word) else {
        return other(true);
    };
    let base = first.depth;
    let top = |word: &str| {
        tokens
            .iter()
            .any(|token| token.depth == base && token.is(word))
    };
    let tx = |command| class(Transaction(command), false, false, false);

    match first.text.to_ascii_uppercase().as_str() {
        "SELECT" | "VALUES" | "TABLE" => {
            // `SELECT ... INTO` creates a table on PostgreSQL, and writes a
            // file or a variable on MySQL.
            let into = top("INTO");
            class(Select, into, false, !into)
        }
        "WITH" => with(tokens),
        "INSERT" | "REPLACE" => class(Insert, true, false, top("RETURNING")),
        "UPDATE" => class(Update, true, !has_where(tokens, 0), top("RETURNING")),
        "DELETE" => class(Delete, true, !has_where(tokens, 0), top("RETURNING")),
        // `WHEN [NOT] MATCHED … THEN DELETE` deletes with no WHERE to
        // review (C21); `delete` is reserved, so the pair is the action.
        "MERGE" => {
            let deletes = tokens
                .windows(2)
                .any(|pair| pair[0].is("THEN") && pair[1].is("DELETE") && pair[1].depth == base);
            class(Merge, true, deletes, top("RETURNING"))
        }
        "TRUNCATE" => class(Truncate, true, true, false),
        "DROP" => class(Ddl, true, true, false),
        "ALTER" => {
            // Dropping a default or a NOT NULL loses no data, when both
            // words run together (not one in a versioned comment).
            let destroys = tokens.iter().enumerate().any(|(index, token)| {
                token.is_any(&["TRUNCATE", "DISCARD"])
                    || token.is("DROP")
                        && !tokens.get(index + 1).is_some_and(|next| {
                            next.comment == token.comment && next.is_any(&["NOT", "DEFAULT"])
                        })
            });
            class(Ddl, true, destroys, false)
        }
        "CREATE" | "RENAME" | "COMMENT" => class(Ddl, true, false, false),
        // MariaDB's anonymous block `BEGIN NOT ATOMIC … END` runs its
        // statements at once (C9): not a transaction; it writes, and destroys
        // as its first statement does (the others are the next parts).
        "BEGIN"
            if tokens.get(1).is_some_and(|token| token.is("NOT"))
                && tokens.get(2).is_some_and(|token| token.is("ATOMIC")) =>
        {
            let destroys = tokens
                .get(3..)
                .filter(|statement| !statement.is_empty())
                .is_some_and(|statement| classify_tokens(statement, rules).destructive);
            class(Other, true, destroys, false)
        }
        // T-SQL: `BEGIN` alone opens a block of statements (read with the
        // rest of the batch, [`tsql_statements`]); `BEGIN TRAN[SACTION]`
        // and `BEGIN DISTRIBUTED TRAN` open a transaction.
        "BEGIN"
            if rules.go_batches
                && !tokens
                    .get(1)
                    .is_some_and(|token| token.is_any(&["TRAN", "TRANSACTION", "DISTRIBUTED"])) =>
        {
            other(false)
        }
        "BEGIN" => tx(TxCommand::Begin),
        "SAVE" if rules.go_batches => tx(TxCommand::Savepoint),
        "EXEC" | "EXECUTE" if rules.go_batches => class(Call, true, false, false),
        "PRINT" if rules.go_batches => other(false),
        "START" if tokens.get(1).is_some_and(|token| token.is("TRANSACTION")) => {
            tx(TxCommand::Begin)
        }
        "COMMIT" | "END" => tx(TxCommand::Commit),
        "ROLLBACK" | "ABORT" if top("TO") => tx(TxCommand::RollbackTo),
        "ROLLBACK" | "ABORT" => tx(TxCommand::Rollback),
        "SAVEPOINT" => tx(TxCommand::Savepoint),
        "RELEASE" => tx(TxCommand::Release),
        "EXPLAIN" | "DESCRIBE" | "DESC" => explain(&tokens[1..], false, rules),
        "ANALYZE" | "ANALYSE" => {
            // MariaDB: `ANALYZE [FORMAT=JSON] <statement>` runs the
            // statement. Otherwise it gathers statistics on tables.
            let rest = skip_format(&tokens[1..]);
            let statement = rest
                .first()
                .is_some_and(|token| token.is_any(QUERY_WORDS) && !token.is("TABLE"));
            if statement {
                explain(rest, true, rules)
            } else {
                // MySQL answers with a status table.
                class(Other, true, false, rules.hash_comments)
            }
        }
        "SHOW" => class(Show, false, false, true),
        "SET" | "RESET" => {
            // Server-wide settings and passwords outlive the session.
            let scope = tokens[1..]
                .iter()
                .find(|token| token.kind == TokenKind::Word);
            let writes = scope.is_some_and(|token| {
                token.is_any(&["GLOBAL", "PERSIST", "PERSIST_ONLY", "PASSWORD"])
            });
            class(Set, writes, false, false)
        }
        "USE" => class(Use, false, false, false),
        "CALL" => class(Call, true, false, false),
        "COPY" => {
            // `COPY (query) TO` runs the query, which may be a DELETE.
            let inner = tokens.get(1).filter(|token| is_punct(token, "(")).map(|_| {
                let close = tokens
                    .iter()
                    .position(|token| token.depth == base && is_punct(token, ")"))
                    .unwrap_or(tokens.len());
                &tokens[2..close.max(2)]
            });
            let inner = match inner {
                Some(query) if !query.is_empty() => classify_tokens(query, rules),
                _ => other(false),
            };
            let writes = inner.writes || top("FROM") || top("PROGRAM") || !top("TO");
            class(Copy, writes, inner.destructive, false)
        }
        // PostgreSQL: `PREPARE name [(types)] AS statement` does what its
        // statement does, later, at `EXECUTE` (C21): the question is asked
        // here. MySQL's `PREPARE name FROM '…'` (or `FROM @variable`) and
        // `EXECUTE` hide the statement from a text classifier: they stay
        // writes (read-only and production guard them), never known to
        // destroy. So does `PREPARE TRANSACTION`.
        "PREPARE" => {
            let statement = tokens
                .iter()
                .position(|token| token.depth == base && token.is("AS"))
                .map(|index| &tokens[index + 1..])
                .filter(|statement| !statement.is_empty());
            match statement {
                Some(statement) => {
                    let inner = classify_tokens(statement, rules);
                    class(Other, inner.writes, inner.destructive, false)
                }
                None => other(true),
            }
        }
        "FETCH" | "HELP" => class(Other, false, false, true),
        "MOVE" | "CLOSE" | "DECLARE" | "DEALLOCATE" | "LISTEN" | "UNLISTEN" | "DISCARD"
        | "UNLOCK" => other(false),
        // MySQL table maintenance answers with a status table.
        "OPTIMIZE" | "REPAIR" | "CHECK" | "CHECKSUM" => class(Other, true, false, true),
        // DO, EXECUTE, LOAD, GRANT, VACUUM ... and whatever is
        // not known: it may write.
        _ => other(true),
    }
}

/// Whether the `UPDATE` or `DELETE` at `index` has a `WHERE` of its own:
/// one inside a subquery or another CTE does not count, nor one in a
/// versioned comment the statement is not in (it may be skipped, C21).
fn has_where(tokens: &[Tok], index: usize) -> bool {
    let Tok { depth, comment, .. } = tokens[index];
    tokens[index + 1..]
        .iter()
        .take_while(|token| token.depth >= depth)
        .any(|token| token.depth == depth && token.comment == comment && token.is("WHERE"))
}

/// `WITH ...`: what the statement the CTEs lead to does, plus what any
/// data-modifying CTE does (PostgreSQL).
fn with(tokens: &[Tok]) -> StatementClass {
    use StatementKind::*;
    let base = tokens[0].depth;
    let top = |word: &str| {
        tokens
            .iter()
            .any(|token| token.depth == base && token.is(word))
    };
    let main = tokens[1..]
        .iter()
        .find(|token| token.depth == base && token.is_any(QUERY_WORDS) && !token.is("WITH"));
    let kind = match main {
        Some(token) if token.is_any(&["SELECT", "VALUES", "TABLE"]) => Select,
        Some(token) if token.is_any(&["INSERT", "REPLACE"]) => Insert,
        Some(token) if token.is("UPDATE") => Update,
        Some(token) if token.is("DELETE") => Delete,
        Some(token) if token.is("MERGE") => Merge,
        _ => return other(true),
    };

    let mut writes = false;
    let mut destructive = false;
    for (index, token) in tokens.iter().enumerate() {
        let after = |words: &[&str]| {
            index > 0
                && tokens[index - 1].comment == token.comment
                && tokens[index - 1].is_any(words)
        };
        // `insert(...)` and `replace(...)` are functions.
        if tokens
            .get(index + 1)
            .is_some_and(|next| is_punct(next, "("))
        {
            continue;
        }
        // Not statements: FOR [NO KEY] UPDATE, ON CONFLICT DO UPDATE,
        // ON DUPLICATE KEY UPDATE, WHEN MATCHED THEN UPDATE / DELETE.
        let modifies = token.is("UPDATE") && !after(&["FOR", "KEY", "DO", "THEN"])
            || token.is("DELETE") && !after(&["THEN"]);
        writes |= modifies || token.is_any(&["INSERT", "MERGE"]);
        // A MERGE's `THEN DELETE` deletes with no WHERE to review (C21).
        destructive |=
            modifies && !has_where(tokens, index) || token.is("DELETE") && after(&["THEN"]);
    }

    if kind == Select {
        let into = top("INTO");
        class(Select, writes || into, destructive, !into)
    } else {
        class(kind, true, destructive, top("RETURNING"))
    }
}

/// Skips a leading `FORMAT [=] <name>`.
fn skip_format<'t, 'a>(tokens: &'t [Tok<'a>]) -> &'t [Tok<'a>] {
    if !tokens.first().is_some_and(|token| token.is("FORMAT")) {
        return tokens;
    }
    let equals = usize::from(tokens.get(1).is_some_and(|token| is_punct(token, "=")));
    &tokens[(2 + equals).min(tokens.len())..]
}

/// What follows `EXPLAIN`: options, then the statement. The statement runs
/// only when `ANALYZE` is among the options.
fn explain(mut rest: &[Tok], mut analyze: bool, rules: LexRules) -> StatementClass {
    const ANALYZE: &[&str] = &["ANALYZE", "ANALYSE"];
    // PostgreSQL: `EXPLAIN (ANALYZE, FORMAT JSON) ...`. A parenthesis that
    // opens on a statement is the statement itself.
    let options = rest.first().filter(|open| {
        is_punct(open, "(") && !rest.get(1).is_some_and(|token| token.is_any(QUERY_WORDS))
    });
    if let Some(open) = options {
        let close = rest
            .iter()
            .position(|token| token.depth == open.depth && is_punct(token, ")"))
            .unwrap_or(rest.len());
        let options = &rest[1..close];
        analyze |= options.iter().enumerate().any(|(index, option)| {
            let off = options
                .get(index + 1)
                .is_some_and(|value| value.is_any(&["FALSE", "OFF"]) || value.text == "0");
            option.is_any(ANALYZE) && !off
        });
        rest = &rest[(close + 1).min(rest.len())..];
    } else {
        while let Some(option) = rest.first() {
            if option.is_any(ANALYZE) {
                analyze = true;
                rest = &rest[1..];
            } else if option.is_any(&["VERBOSE", "EXTENDED", "PARTITIONS"]) {
                rest = &rest[1..];
            } else if option.is("FORMAT") {
                rest = skip_format(rest);
            } else {
                break;
            }
        }
    }
    // `EXPLAIN <table>` (MySQL) describes a table: nothing runs.
    let inner = if rest.is_empty() {
        other(true)
    } else {
        classify_tokens(rest, rules)
    };
    class(
        StatementKind::Explain,
        analyze && inner.writes,
        analyze && inner.destructive,
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::StatementKind::*;
    use super::*;

    /// Statement, kind, writes, destructive, returns rows.
    type Case = (&'static str, StatementKind, bool, bool, bool);

    const T: bool = true;
    const F: bool = false;

    /// Statements that read the same on every engine.
    const COMMON: &[Case] = &[
        // Reads.
        ("select 1", Select, F, F, T),
        ("  \n-- first\n/* then */ SELECT * FROM t", Select, F, F, T),
        ("SELECT 'drop table x'", Select, F, F, T),
        (
            "SELECT * FROM t WHERE note = 'delete from t'",
            Select,
            F,
            F,
            T,
        ),
        ("select * from t -- delete from t", Select, F, F, T),
        ("select * from t /* ; drop table t */", Select, F, F, T),
        ("SELECT * FROM t FOR UPDATE", Select, F, F, T),
        ("(SELECT 1) UNION (SELECT 2)", Select, F, F, T),
        ("VALUES (1), (2)", Select, F, F, T),
        ("TABLE t", Select, F, F, T),
        ("SELECT \"delete\" FROM t", Select, F, F, T),
        // Common table expressions, both ways.
        ("WITH x AS (SELECT 1) SELECT * FROM x", Select, F, F, T),
        (
            "with recursive x as (select 1) select * from x",
            Select,
            F,
            F,
            T,
        ),
        (
            "WITH x AS (SELECT * FROM t FOR UPDATE) SELECT * FROM x",
            Select,
            F,
            F,
            T,
        ),
        (
            "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x",
            Insert,
            T,
            F,
            F,
        ),
        (
            "WITH x AS (SELECT id FROM t WHERE a) DELETE FROM u",
            Delete,
            T,
            T,
            F,
        ),
        (
            "WITH x AS (SELECT 1) UPDATE t SET a = 1 WHERE id IN (SELECT * FROM x)",
            Update,
            T,
            F,
            F,
        ),
        ("WITH x AS (SELECT 1) UPDATE t SET a = 1", Update, T, T, F),
        ("(((SELECT 1)))", Select, F, F, T),
        (
            "WITH x AS (SELECT replace(a, 'x', 'y') FROM t) SELECT * FROM x",
            Select,
            F,
            F,
            T,
        ),
        (
            "WITH x AS (SELECT 1) SELECT * FROM t FOR NO KEY UPDATE",
            Select,
            F,
            F,
            T,
        ),
        (
            "WITH x AS (SELECT 1) DELETE FROM t WHERE id IN (SELECT * FROM x)",
            Delete,
            T,
            F,
            F,
        ),
        // C21: a MERGE that deletes can delete without a WHERE to review.
        (
            "WITH s AS (SELECT 1 AS id) MERGE INTO t USING s ON t.id = s.id \
             WHEN MATCHED THEN DELETE",
            Merge,
            T,
            T,
            F,
        ),
        // INSERT.
        ("INSERT INTO t (a) VALUES (1)", Insert, T, F, F),
        ("INSERT INTO t SELECT * FROM u WHERE x", Insert, T, F, F),
        ("insert into t values (1) returning id", Insert, T, F, T),
        // UPDATE: destructive without a WHERE of its own.
        ("UPDATE t SET a = 1", Update, T, T, F),
        ("UPDATE t SET a = 1 WHERE id = 2", Update, T, F, F),
        (
            "update t set a = 1 where id = 2 returning *",
            Update,
            T,
            F,
            T,
        ),
        (
            "UPDATE t SET a = (SELECT max(b) FROM u WHERE u.id = 1)",
            Update,
            T,
            T,
            F,
        ),
        ("update t set a = 'where'", Update, T, T, F),
        ("UPDATE t SET a = 1 -- WHERE id = 2", Update, T, T, F),
        ("UPDATE t SET a = 1 /* WHERE id = 2 */", Update, T, T, F),
        // DELETE.
        ("DELETE FROM t", Delete, T, T, F),
        ("DELETE FROM t WHERE id = 1", Delete, T, F, F),
        (
            "DELETE FROM t WHERE id IN (SELECT id FROM u)",
            Delete,
            T,
            F,
            F,
        ),
        (
            "DELETE FROM t USING (SELECT id FROM u WHERE x) s",
            Delete,
            T,
            T,
            F,
        ),
        ("DELETE FROM t WHERE id = 1 RETURNING *", Delete, T, F, T),
        (
            "\n\n  -- cleanup\n  DELETE\n  FROM t\n  -- WHERE id = 1\n",
            Delete,
            T,
            T,
            F,
        ),
        (
            "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = s.a \
             WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.a)",
            Merge,
            T,
            F,
            F,
        ),
        // An explicit WHERE is the user's decision, whatever it says (D-079).
        ("DELETE FROM t WHERE true", Delete, T, F, F),
        ("UPDATE t SET a = 1 WHERE 1=1", Update, T, F, F),
        // TRUNCATE and DDL.
        ("TRUNCATE TABLE t", Truncate, T, T, F),
        ("truncate t", Truncate, T, T, F),
        ("DROP TABLE t", Ddl, T, T, F),
        ("drop index if exists i", Ddl, T, T, F),
        ("ALTER TABLE t ADD COLUMN c int", Ddl, T, F, F),
        ("ALTER TABLE t DROP COLUMN c", Ddl, T, T, F),
        ("ALTER TABLE t ADD c int, DROP CONSTRAINT k", Ddl, T, T, F),
        ("ALTER TABLE t ALTER COLUMN c DROP NOT NULL", Ddl, T, F, F),
        ("ALTER TABLE t ALTER COLUMN c DROP DEFAULT", Ddl, T, F, F),
        ("ALTER TABLE t RENAME TO \"drop\"", Ddl, T, F, F),
        ("ALTER TABLE t TRUNCATE PARTITION p1", Ddl, T, T, F),
        ("CREATE TABLE t (id int)", Ddl, T, F, F),
        ("CREATE TABLE t AS SELECT * FROM u", Ddl, T, F, F),
        ("CREATE INDEX i ON t (a)", Ddl, T, F, F),
        (
            "CREATE TABLE c (p int REFERENCES p (id) ON DELETE CASCADE)",
            Ddl,
            T,
            F,
            F,
        ),
        ("COMMENT ON TABLE t IS 'drop it'", Ddl, T, F, F),
        ("GRANT SELECT ON t TO u", Other, T, F, F),
        ("REVOKE ALL ON t FROM u", Other, T, F, F),
        // Transactions.
        ("BEGIN", Transaction(TxCommand::Begin), F, F, F),
        ("START TRANSACTION", Transaction(TxCommand::Begin), F, F, F),
        (
            "start transaction read only",
            Transaction(TxCommand::Begin),
            F,
            F,
            F,
        ),
        ("COMMIT", Transaction(TxCommand::Commit), F, F, F),
        ("ROLLBACK", Transaction(TxCommand::Rollback), F, F, F),
        (
            "ROLLBACK TO SAVEPOINT s",
            Transaction(TxCommand::RollbackTo),
            F,
            F,
            F,
        ),
        (
            "rollback work to s",
            Transaction(TxCommand::RollbackTo),
            F,
            F,
            F,
        ),
        ("SAVEPOINT s", Transaction(TxCommand::Savepoint), F, F, F),
        (
            "RELEASE SAVEPOINT s",
            Transaction(TxCommand::Release),
            F,
            F,
            F,
        ),
        // Session and plans.
        ("SET search_path = shop", Set, F, F, F),
        ("SHOW TABLES", Show, F, F, T),
        ("USE kerno", Use, F, F, F),
        ("CALL do_things(1)", Call, T, F, F),
        ("EXPLAIN SELECT * FROM t", Explain, F, F, T),
        ("EXPLAIN DELETE FROM t", Explain, F, F, T),
        ("EXPLAIN ANALYZE SELECT * FROM t", Explain, F, F, T),
        ("EXPLAIN ANALYZE DELETE FROM t", Explain, T, T, T),
        (
            "explain analyze update t set a = 1 where id = 1",
            Explain,
            T,
            F,
            T,
        ),
        ("EXPLAIN ANALYZE INSERT INTO t VALUES (1)", Explain, T, F, T),
        ("EXPLAIN (SELECT 1) UNION (SELECT 2)", Explain, F, F, T),
        ("EXPLAIN ANALYZE frobnicate", Explain, T, F, T),
        // Unknown side effects count as writes.
        ("LOAD DATA INFILE 'f' INTO TABLE t", Other, T, F, F),
        ("LOCK TABLE t", Other, T, F, F),
        ("PREPARE p FROM 'select 1'", Other, T, F, F),
        ("EXECUTE p", Other, T, F, F),
        ("frobnicate the database", Other, T, F, F),
        // Nothing to run.
        ("", Other, F, F, F),
        ("   \n\t", Other, F, F, F),
        ("-- nothing\n/* at all */", Other, F, F, F),
        (";", Other, F, F, F),
        ("(", Other, T, F, F),
        ("42", Other, T, F, F),
        // Several statements: one that writes or destroys is enough.
        ("SELECT 1; DROP TABLE t", Select, T, T, T),
        (
            "BEGIN; DELETE FROM t; COMMIT",
            Transaction(TxCommand::Begin),
            T,
            T,
            F,
        ),
        ("SELECT 1;", Select, F, F, T),
    ];

    const POSTGRES: &[Case] = &[
        ("SELECT * INTO new_t FROM t", Select, T, F, F),
        (
            "WITH d AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT * FROM d",
            Select,
            T,
            F,
            T,
        ),
        (
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            Select,
            T,
            T,
            T,
        ),
        (
            "WITH u AS (UPDATE t SET a = 1 RETURNING *) INSERT INTO log SELECT * FROM u",
            Insert,
            T,
            T,
            F,
        ),
        (
            "WITH i AS (INSERT INTO t VALUES (1) RETURNING id) SELECT * FROM i",
            Select,
            T,
            F,
            T,
        ),
        (
            "WITH i AS (INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 1 RETURNING id) \
             SELECT * FROM i",
            Select,
            T,
            F,
            T,
        ),
        (
            "INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 1",
            Insert,
            T,
            F,
            F,
        ),
        (
            "UPDATE t SET a = u.a FROM u WHERE t.id = u.id",
            Update,
            T,
            F,
            F,
        ),
        (
            "UPDATE t SET a = 1 FROM (SELECT id FROM u WHERE x) s",
            Update,
            T,
            T,
            F,
        ),
        (
            "EXPLAIN (ANALYZE, BUFFERS) DELETE FROM t WHERE id = 1",
            Explain,
            T,
            F,
            T,
        ),
        ("EXPLAIN (ANALYZE false) DELETE FROM t", Explain, F, F, T),
        ("EXPLAIN (FORMAT JSON) DELETE FROM t", Explain, F, F, T),
        ("EXPLAIN (ANALYZE, FORMAT JSON) SELECT 1", Explain, F, F, T),
        (
            "EXPLAIN ANALYZE WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            Explain,
            T,
            T,
            T,
        ),
        (
            "WITH x AS (SELECT 1) SELECT * INTO t FROM x",
            Select,
            T,
            F,
            F,
        ),
        (
            "explain (analyze off, costs off) delete from t",
            Explain,
            F,
            F,
            T,
        ),
        ("EXPLAIN (ANALYZE true) DELETE FROM t", Explain, T, T, T),
        ("COPY (SELECT 1) TO PROGRAM 'cat'", Copy, T, F, F),
        ("ANALYZE VERBOSE t", Other, T, F, F),
        ("DO $$ BEGIN DELETE FROM t; END $$", Other, T, F, F),
        // C9 (K12): a `BEGIN ATOMIC` body is stored with its function.
        (
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC DELETE FROM t; SELECT 1; END",
            Ddl,
            T,
            F,
            F,
        ),
        ("SELECT $$ drop table t $$", Select, F, F, T),
        ("SELECT $tag$ ; delete from t; $tag$", Select, F, F, T),
        (
            "SELECT * FROM t WHERE a = E'it\\'s; drop table t'",
            Select,
            F,
            F,
            T,
        ),
        (
            "SELECT /* outer /* nested */ drop table t */ 1",
            Select,
            F,
            F,
            T,
        ),
        (
            "CREATE FUNCTION f() RETURNS void AS $$ DELETE FROM t $$ LANGUAGE sql",
            Ddl,
            T,
            F,
            F,
        ),
        ("COPY t FROM STDIN", Copy, T, F, F),
        ("COPY t TO STDOUT", Copy, F, F, F),
        ("COPY (SELECT * FROM t) TO STDOUT", Copy, F, F, F),
        ("COPY (DELETE FROM t RETURNING *) TO STDOUT", Copy, T, T, F),
        ("COPY t TO PROGRAM 'gzip > f'", Copy, T, F, F),
        ("END", Transaction(TxCommand::Commit), F, F, F),
        ("ABORT", Transaction(TxCommand::Rollback), F, F, F),
        (
            "BEGIN ISOLATION LEVEL SERIALIZABLE",
            Transaction(TxCommand::Begin),
            F,
            F,
            F,
        ),
        ("ANALYZE shop.orders", Other, T, F, F),
        ("ANALYZE", Other, T, F, F),
        ("VACUUM (FULL) t", Other, T, F, F),
        ("REINDEX TABLE t", Other, T, F, F),
        ("REFRESH MATERIALIZED VIEW v", Other, T, F, F),
        ("RESET search_path", Set, F, F, F),
        ("SHOW search_path", Show, F, F, T),
        ("FETCH 10 FROM c", Other, F, F, T),
        // C21: a prepared statement is the statement it prepares, run later.
        ("PREPARE p AS DELETE FROM t", Other, T, T, F),
        ("PREPARE p AS DELETE FROM t WHERE id = $1", Other, T, F, F),
        ("PREPARE p (int) AS UPDATE t SET a = $1", Other, T, T, F),
        (
            "prepare p (int, text) as update t set a = $1 where b = $2",
            Other,
            T,
            F,
            F,
        ),
        ("PREPARE p AS SELECT * FROM t", Other, F, F, F),
        ("PREPARE p AS VALUES (1)", Other, F, F, F),
        (
            "PREPARE p AS INSERT INTO t VALUES (1) RETURNING id",
            Other,
            T,
            F,
            F,
        ),
        (
            "PREPARE p AS WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            Other,
            T,
            T,
            F,
        ),
        (
            "PREPARE p AS MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
            Other,
            T,
            T,
            F,
        ),
        ("PREPARE p", Other, T, F, F),
        ("PREPARE TRANSACTION 'x'", Other, T, F, F),
        ("EXPLAIN ANALYZE EXECUTE p", Explain, T, F, T),
        // C21: MERGE destroys when one of its actions deletes.
        (
            "MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
            Merge,
            T,
            T,
            F,
        ),
        (
            "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED AND s.gone THEN DELETE",
            Merge,
            T,
            T,
            F,
        ),
        (
            "MERGE INTO t USING s ON t.id = s.id WHEN NOT MATCHED BY SOURCE THEN DELETE",
            Merge,
            T,
            T,
            F,
        ),
        (
            "MERGE INTO t USING s ON t.id = s.id \
             WHEN MATCHED AND s.a > 0 THEN UPDATE SET a = s.a \
             WHEN MATCHED THEN DELETE \
             WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.a)",
            Merge,
            T,
            T,
            F,
        ),
        (
            "MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE RETURNING *",
            Merge,
            T,
            T,
            T,
        ),
        (
            "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DO NOTHING \
             WHEN NOT MATCHED THEN DO NOTHING",
            Merge,
            T,
            F,
            F,
        ),
        (
            "MERGE INTO t USING (SELECT id, \"delete\" FROM s WHERE note = 'then delete') s \
             ON t.id = s.id WHEN MATCHED THEN UPDATE SET note = 'THEN DELETE' \
             /* THEN DELETE */ -- THEN DELETE\n",
            Merge,
            T,
            F,
            F,
        ),
        (
            "EXPLAIN ANALYZE MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
            Explain,
            T,
            T,
            T,
        ),
        // MySQL's executable comments are plain comments here.
        ("DELETE FROM t /*!90000 WHERE id = 1 */", Delete, T, T, F),
        ("DELETE FROM t /*! WHERE id = 1 */", Delete, T, T, F),
    ];

    const MYSQL: &[Case] = &[
        ("# first\nSELECT 1", Select, F, F, T),
        // A session with NO_BACKSLASH_ESCAPES ends the string at `\'`: the
        // server then reads a DROP (K86, the most severe reading counts).
        ("SELECT 'it\\'s; DROP TABLE t'", Select, T, T, T),
        ("SELECT \"drop table t\"", Select, F, F, T),
        ("SELECT `update` FROM `delete`", Select, F, F, T),
        ("SELECT 5--3", Select, F, F, T),
        // Multi-table and ORDER BY ... LIMIT forms.
        (
            "DELETE t1 FROM t1 JOIN t2 ON t1.id = t2.id WHERE t2.x = 1",
            Delete,
            T,
            F,
            F,
        ),
        (
            "DELETE t1, t2 FROM t1 JOIN t2 ON t1.id = t2.id",
            Delete,
            T,
            T,
            F,
        ),
        ("DELETE FROM t ORDER BY id LIMIT 10", Delete, T, T, F),
        (
            "DELETE FROM t WHERE a = 1 ORDER BY id LIMIT 10",
            Delete,
            T,
            F,
            F,
        ),
        ("UPDATE t SET a = 1 ORDER BY id LIMIT 5", Update, T, T, F),
        (
            "UPDATE t1 JOIN t2 ON t1.id = t2.id SET t1.a = t2.a WHERE t2.b > 0",
            Update,
            T,
            F,
            F,
        ),
        ("UPDATE t1, t2 SET t1.a = t2.a", Update, T, T, F),
        ("REPLACE INTO t VALUES (1)", Insert, T, F, F),
        (
            "INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = 1",
            Insert,
            T,
            F,
            F,
        ),
        // Plans.
        ("EXPLAIN FORMAT=JSON SELECT 1", Explain, F, F, T),
        ("EXPLAIN FORMAT=JSON DELETE FROM t", Explain, F, F, T),
        (
            "EXPLAIN ANALYZE FORMAT=TREE DELETE FROM t WHERE id = 1",
            Explain,
            T,
            F,
            T,
        ),
        ("ANALYZE FORMAT=JSON SELECT * FROM t", Explain, F, F, T),
        ("ANALYZE FORMAT=JSON DELETE FROM t", Explain, T, T, T),
        ("ANALYZE SELECT 1", Explain, F, F, T),
        ("ANALYZE TABLE t", Other, T, F, T),
        ("OPTIMIZE TABLE t", Other, T, F, T),
        ("DESCRIBE t", Explain, F, F, T),
        ("DESC t", Explain, F, F, T),
        ("EXPLAIN orders", Explain, F, F, T),
        ("EXPLAIN FOR CONNECTION 12", Explain, F, F, T),
        ("DESCRIBE SELECT * FROM t", Explain, F, F, T),
        ("SHOW PROCESSLIST", Show, F, F, T),
        // Executable comments run; plain ones do not.
        ("/*!40101 SET NAMES utf8 */", Set, F, F, F),
        ("/*!50001 DROP VIEW IF EXISTS v */", Ddl, T, T, F),
        ("/*M!100100 DROP TABLE t */", Ddl, T, T, F),
        ("/* plain DROP TABLE t */", Other, F, F, F),
        ("SELECT /*! STRAIGHT_JOIN */ 1", Select, F, F, T),
        // `/*! … */` runs on every MySQL and MariaDB server: its WHERE holds.
        ("DELETE FROM t /*! WHERE id = 1 */", Delete, T, F, F),
        // C21: a versioned comment may not run (a newer version than the
        // server's; `/*M!` on MySQL): its WHERE may not hold (D-079).
        ("DELETE FROM t /*!90000 WHERE id = 1 */", Delete, T, T, F),
        (
            "UPDATE t SET a = 1 /*!999999 WHERE id = 1 */",
            Update,
            T,
            T,
            F,
        ),
        ("DELETE FROM t /*!80000 WHERE id = 1 */", Delete, T, T, F),
        ("DELETE FROM t /*M!100100 WHERE id = 1 */", Delete, T, T, F),
        ("DELETE FROM t /*M! WHERE id = 1 */", Delete, T, T, F),
        (
            "DELETE FROM t /*!90000 WHERE id = 1 */ ORDER BY id LIMIT 10",
            Delete,
            T,
            T,
            F,
        ),
        // A WHERE outside the comment is the user's own.
        (
            "DELETE FROM t WHERE /*!90000 id = 1 */ 1=1",
            Delete,
            T,
            F,
            F,
        ),
        (
            "DELETE FROM t WHERE /*!90000 id = 1 AND */ 1 = 1",
            Delete,
            T,
            F,
            F,
        ),
        (
            "DELETE FROM t WHERE id > 0 /*!90000 LIMIT 1 */",
            Delete,
            T,
            F,
            F,
        ),
        // A whole statement in one comment runs whole, or not at all.
        ("/*!50000 DELETE FROM t */", Delete, T, T, F),
        ("/*!50000 DELETE FROM t WHERE id = 1 */", Delete, T, F, F),
        (
            "/*!50000 DELETE FROM t */ /*!90000 WHERE id = 1 */",
            Delete,
            T,
            T,
            F,
        ),
        ("/*!40000 ALTER TABLE t DISABLE KEYS */", Ddl, T, F, F),
        ("/*!90000 TRUNCATE t */", Truncate, T, T, F),
        // What a skipped comment would hide counts too.
        ("ALTER TABLE t DROP /*!90000 DEFAULT */ c", Ddl, T, T, F),
        ("/*!90000 SELECT * FROM */ DELETE FROM t", Select, T, T, T),
        (
            "WITH x AS (SELECT 1) /*!90000 SELECT 1 FOR */ UPDATE t SET a = 1",
            Select,
            T,
            T,
            T,
        ),
        // A statement prepared from text cannot be read: it may write.
        ("PREPARE p FROM 'delete from t'", Other, T, F, F),
        ("EXECUTE p USING @a", Other, T, F, F),
        // Careful guesses.
        ("SELECT a INTO @v FROM t", Select, T, F, F),
        ("SELECT * FROM t INTO OUTFILE '/tmp/x'", Select, T, F, F),
        ("SET NAMES utf8mb4", Set, F, F, F),
        ("SET GLOBAL max_connections = 10", Set, T, F, F),
        ("SET @@GLOBAL.max_connections = 10", Set, T, F, F),
        ("SET PASSWORD = 'x'", Set, T, F, F),
        ("START REPLICA", Other, T, F, F),
        ("LOCK TABLES t WRITE", Other, T, F, F),
        ("UNLOCK TABLES", Other, F, F, F),
        (
            "CREATE PROCEDURE p() BEGIN DELETE FROM t; DROP TABLE u; END",
            Ddl,
            T,
            F,
            F,
        ),
        // C9 (K12): MariaDB's anonymous block runs at once: not a transaction, and what it
        // holds counts.
        ("BEGIN NOT ATOMIC SELECT 1; END", Other, T, F, F),
        ("BEGIN NOT ATOMIC DELETE FROM t; END", Other, T, T, F),
        ("FLUSH PRIVILEGES", Other, T, F, F),
        ("KILL QUERY 12", Other, T, F, F),
        ("XA COMMIT 'x'", Other, T, F, F),
    ];

    /// T-SQL (K88): a batch needs no `;` between its statements.
    const MSSQL: &[Case] = &[
        ("select 1", Select, F, F, T),
        (
            "SELECT N'delete from t; drop table t' AS x",
            Select,
            F,
            F,
            T,
        ),
        ("SELECT [delete] FROM [drop]", Select, F, F, T),
        ("SELECT * FROM t /* /* */ DELETE FROM t */", Select, F, F, T),
        (
            "SELECT TOP (5) * FROM t WITH (NOLOCK) ORDER BY a OFFSET 0 ROWS",
            Select,
            F,
            F,
            T,
        ),
        // A second statement with no `;` before it.
        ("SELECT 1 DELETE FROM t", Select, T, T, T),
        ("SELECT 1 DELETE FROM t WHERE id = 1", Select, T, F, T),
        ("SELECT 1 EXEC sp_who", Select, T, F, T),
        ("SELECT 1 -- x\r DROP TABLE t", Select, T, T, T),
        ("SET NOCOUNT ON DELETE FROM t", Set, T, T, F),
        (
            "SET XACT_ABORT ON UPDATE t SET a = 1 WHERE id = 1",
            Set,
            T,
            F,
            F,
        ),
        ("DECLARE @n int = 1 UPDATE t SET a = @n", Other, T, T, F),
        // A WHERE belongs to the statement it stands in.
        (
            "UPDATE t SET a = 1 SELECT * FROM u WHERE x = 1",
            Update,
            T,
            T,
            F,
        ),
        ("DELETE FROM t SELECT 1 WHERE 1 = 1", Delete, T, T, F),
        (
            "UPDATE t SET a = CASE WHEN b = 1 THEN 2 ELSE 3 END WHERE id = 1",
            Update,
            T,
            F,
            F,
        ),
        (
            "DELETE t FROM t WITH (ROWLOCK) WHERE id = 1",
            Delete,
            T,
            F,
            F,
        ),
        (
            "IF 1 = 1 UPDATE t SET a = 1 ELSE SELECT 1 WHERE 1 = 1",
            Other,
            T,
            T,
            F,
        ),
        ("SELECT a INTO #copy FROM t", Select, T, F, F),
        (
            "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES u (b) ON DELETE CASCADE",
            Ddl,
            T,
            F,
            F,
        ),
        // Blocks and transactions.
        ("BEGIN SELECT 1 END", Other, F, F, F),
        ("BEGIN DELETE FROM t END", Other, T, T, F),
        ("BEGIN TRAN", Transaction(TxCommand::Begin), F, F, F),
        (
            "BEGIN TRANSACTION t1",
            Transaction(TxCommand::Begin),
            F,
            F,
            F,
        ),
        (
            "SAVE TRANSACTION s",
            Transaction(TxCommand::Savepoint),
            F,
            F,
            F,
        ),
        (
            "BEGIN TRY DELETE FROM t WHERE id = 1 END TRY BEGIN CATCH SELECT 1 END CATCH",
            Other,
            T,
            F,
            F,
        ),
        // Writes of their own.
        ("EXEC dbo.p 1", Call, T, F, F),
        ("EXECUTE ('SELECT 1')", Call, T, F, F),
        ("BACKUP DATABASE kerno TO DISK = N'x'", Other, T, F, F),
        ("DBCC CHECKDB", Other, T, F, F),
        ("KILL 53", Other, T, F, F),
        (
            "MERGE t USING u ON t.a = u.a WHEN MATCHED THEN DELETE;",
            Merge,
            T,
            T,
            F,
        ),
        ("PRINT N'hello'", Other, F, F, F),
        // The body of a definition is stored, not run.
        ("CREATE OR ALTER PROCEDURE p AS DELETE FROM t", Ddl, T, F, F),
        ("CREATE TABLE t (a int) DROP TABLE u", Ddl, T, T, F),
        // Review of K88 (D-156): SQL Server 2022 ends a number at its first
        // letter (`1INTO` is `1 INTO`, `0xDELETE` is `0xDE LETE`), takes a
        // currency sign for money (`€1`), and skips every control character
        // and twenty Unicode spaces between tokens; each was one statement
        // to it that writes (`SHOWPLAN_XML`), or two.
        ("SELECT b = 1INTO x", Select, T, F, F),
        ("SELECT b = 1.5e+INTO x", Select, T, F, F),
        ("SELECT b = 0x01INTO x", Select, T, F, F),
        ("SELECT b = $.5INTO x", Select, T, F, F),
        ("SELECT b = €1INTO x", Select, T, F, F),
        ("SELECT 1EDELETE FROM t", Select, T, T, T),
        ("SELECT 1 AS a\u{a0}INTO x", Select, T, F, F),
        ("SELECT 1\u{3000}DELETE FROM t", Select, T, T, T),
        ("SELECT 1 AS a\u{200b}DROP TABLE t", Select, T, T, T),
        ("SELECT 0xDELETE FROM t", Select, F, F, T),
        ("BEGIN\u{1}TRAN", Transaction(TxCommand::Begin), F, F, F),
        // A label's colon is no parameter's: `l:DELETE` is a label, then a
        // DELETE (two statements to the server after a SELECT).
        ("SELECT 1 AS a l:DELETE FROM t", Select, T, T, T),
        ("l:DELETE FROM t", Other, T, T, F),
        // `EXEC (…)` runs its text: never a function.
        ("SELECT 1 EXEC('DELETE FROM t')", Select, T, F, T),
        ("IF UPDATE(a) SELECT 1", Other, T, F, F),
        // No read-only session on the server: what moves a sequence or runs
        // a text on another server is a write here.
        ("SELECT NEXT VALUE FOR s", Select, T, F, T),
        ("SELECT NEXT\u{1}VALUE\u{1}FOR s", Select, T, F, T),
        (
            "SELECT * FROM OPENQUERY(srv, 'DELETE FROM t')",
            Select,
            T,
            F,
            T,
        ),
        (
            "SELECT * FROM OPENROWSET('SQLNCLI', 'x', 'EXEC p') AS r",
            Select,
            T,
            F,
            T,
        ),
    ];

    #[test]
    fn t_sql_batches_are_read_statement_by_statement() {
        let failures = check(LexRules::MSSQL, MSSQL);
        assert!(
            failures.is_empty(),
            "{} wrong:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// Oracle (K89, D-155).
    const ORACLE: &[Case] = &[
        ("SELECT * FROM shop.customers WHERE id = 1", Select, F, F, T),
        ("SELECT q'[it's; DELETE FROM t]' FROM dual", Select, F, F, T),
        ("SELECT ’x; DELETE' FROM dual", Select, F, F, T),
        ("SELECT dbms_lob.getlength(c) FROM t", Select, F, F, T),
        ("SELECT a#b, x$y FROM t", Select, F, F, T),
        ("SELECT * FROM t FOR UPDATE", Select, T, F, T),
        ("SELECT * FROM t WHERE 1 = 1FOR UPDATE", Select, F, F, T),
        ("SELECT * FROM t FOR UPDATE OF a NOWAIT", Select, T, F, T),
        ("SELECT s.NEXTVAL FROM dual", Select, T, F, T),
        ("SELECT s.currval FROM dual", Select, F, F, T),
        (
            "SELECT sys.dbms_xmlgen.getxml('delete from t') FROM dual",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT dbms_lock.sleep(1) FROM dual", Select, T, F, T),
        // Quoted, mixed and fullwidth-quoted names are the same (review of
        // K89); a quoted call is not one Kerno can name.
        (
            "SELECT \"DBMS_LOCK\".\"SLEEP\"(1) FROM dual",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT sys.\"DBMS_SQL\".x FROM dual", Select, T, F, T),
        (
            "SELECT \u{201d}UTL_HTTP\".request('x') FROM dual",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT s.\"NEXTVAL\" FROM dual", Select, T, F, T),
        ("SELECT \"F\"(1) FROM dual", Select, T, F, T),
        ("SELECT * FROM TABLE(\"F\"(1))", Select, T, F, T),
        ("SELECT f@\"L\"(1) FROM dual", Select, T, F, T),
        ("SELECT \"A\" FROM \"T\" WHERE \"B\" = 1", Select, F, F, T),
        ("SELECT utl_http.request('x') FROM dual", Select, T, F, T),
        // The same request under the names of Oracle's URI types.
        (
            "SELECT HTTPURITYPE('http://h/').GETCLOB() FROM dual",
            Select,
            T,
            F,
            T,
        ),
        (
            "SELECT sys.\"HTTPURITYPE\".createuri('http://h/').getclob() FROM dual",
            Select,
            T,
            F,
            T,
        ),
        (
            "SELECT urifactory.geturi('http://h/').getclob() FROM dual",
            Select,
            T,
            F,
            T,
        ),
        // An inline external table writes its log file on the server (seen
        // on kerno-oracle) and its PREPROCESSOR runs a program there; only
        // 23ai's read-only session stops it (review of K89 O4, D-166).
        (
            "SELECT * FROM EXTERNAL ((a NUMBER) TYPE oracle_loader \
             DEFAULT DIRECTORY d LOCATION ('f.csv')) x",
            Select,
            T,
            F,
            T,
        ),
        (
            "SELECT * FROM t WHERE a IN (SELECT a FROM external\n((a NUMBER) \
             TYPE oracle_loader DEFAULT DIRECTORY d LOCATION ('f')))",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT external FROM t", Select, F, F, T),
        // The query-time override moves where it reads and logs (seen).
        (
            "SELECT count(*) FROM ext EXTERNAL MODIFY (DEFAULT DIRECTORY d \
             LOCATION ('f.csv') REJECT LIMIT UNLIMITED)",
            Select,
            T,
            F,
            T,
        ),
        (
            "SELECT * FROM shop.ext x external /* c */ modify (LOCATION ('g'))",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT external, modify FROM t", Select, F, F, T),
        (
            "SELECT dburitype('/SHOP/T').getclob() FROM dual",
            Select,
            F,
            F,
            T,
        ),
        (
            "SELECT dbms_lob.write(c, 1, 1, 'x') FROM t",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT * FROM t@remote", Select, T, F, T),
        ("SELECT * FROM t @ remote", Select, T, F, T),
        ("SELECT * FROM t＠remote", Select, T, F, T),
        (
            "WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END; SELECT f FROM dual",
            Select,
            T,
            F,
            T,
        ),
        (
            "WITH a AS (SELECT 1 x FROM dual) SELECT * FROM a",
            Select,
            F,
            F,
            T,
        ),
        ("BEGIN NULL; END;", Other, T, F, F),
        ("DECLARE n NUMBER; BEGIN n := 1; END;", Other, T, F, F),
        ("<<l>> BEGIN NULL; END;", Other, T, F, F),
        ("BEGIN DELETE FROM t WHERE id = 1; END;", Other, T, F, F),
        ("BEGIN DELETE FROM t; END;", Other, T, T, F),
        ("BEGIN DELETE t; END;", Other, T, T, F),
        (
            "BEGIN IF x THEN UPDATE t SET a = 1; END IF; END;",
            Other,
            T,
            T,
            F,
        ),
        (
            "DECLARE CURSOR c IS SELECT * FROM t FOR UPDATE; BEGIN NULL; END;",
            Other,
            T,
            F,
            F,
        ),
        (
            "BEGIN EXECUTE IMMEDIATE 'select 1 from dual'; END;",
            Other,
            T,
            T,
            F,
        ),
        (
            "BEGIN EXECUTE IMMEDIATE 'drop table t'; END;",
            Other,
            T,
            T,
            F,
        ),
        ("BEGIN DROP_THINGS; END;", Other, T, F, F),
        ("CALL p()", Call, T, F, F),
        ("EXEC p", Call, T, F, F),
        ("EXECUTE p(1)", Call, T, F, F),
        (
            "MERGE INTO t USING s ON (t.id = s.id) WHEN MATCHED THEN UPDATE SET a = 1 \
             DELETE WHERE a = 2",
            Merge,
            T,
            F,
            F,
        ),
        ("ALTER SESSION SET READ_ONLY = FALSE", Set, F, F, F),
        ("ALTER SESSION SET CURRENT_SCHEMA = shop", Set, F, F, F),
        ("ALTER SYSTEM KILL SESSION '1,2'", Ddl, T, F, F),
        ("ALTER TABLE t DROP COLUMN a", Ddl, T, T, F),
        ("LOCK TABLE t IN EXCLUSIVE MODE", Other, T, F, F),
        ("COMMIT", Transaction(TxCommand::Commit), F, F, F),
        ("ROLLBACK", Transaction(TxCommand::Rollback), F, F, F),
        (
            "ROLLBACK TO SAVEPOINT a",
            Transaction(TxCommand::RollbackTo),
            F,
            F,
            F,
        ),
        ("SAVEPOINT a", Transaction(TxCommand::Savepoint), F, F, F),
        (
            "SET TRANSACTION READ ONLY",
            Transaction(TxCommand::Begin),
            F,
            F,
            F,
        ),
        ("EXPLAIN PLAN FOR SELECT 1 FROM dual", Explain, T, F, F),
        ("ANALYZE TABLE t COMPUTE STATISTICS", Other, T, F, F),
        ("AUDIT SELECT ON t", Other, T, F, F),
        ("PURGE RECYCLEBIN", Other, T, T, F),
        ("FLASHBACK TABLE t TO BEFORE DROP", Other, T, T, F),
        ("GRANT SELECT ON t TO u", Other, T, F, F),
        ("TRUNCATE TABLE t", Truncate, T, T, F),
        ("DELETE FROM t", Delete, T, T, F),
        ("DELETE t WHERE id = 1", Delete, T, F, F),
        ("UPDATE t SET a = 1 WHERE id = 1", Update, T, F, F),
        // A subquery's WHERE in fullwidth brackets is the subquery's.
        (
            "UPDATE t SET a = （SELECT b FROM u WHERE id = 1）",
            Update,
            T,
            T,
            F,
        ),
        (
            "UPDATE t SET a = (SELECT b FROM u WHERE id = 1）",
            Update,
            T,
            T,
            F,
        ),
        ("SELECT 1 FROM dual； DELETE FROM t", Select, T, T, T),
        (
            "CREATE OR REPLACE PROCEDURE p IS BEGIN DELETE FROM t; END;",
            Ddl,
            T,
            F,
            F,
        ),
        // A comment Oracle reads where Kerno would see code, or the reverse.
        (
            "SELECT 1 FROM dual ／* ' */ WHERE dbms_lock.sleep(1) = 1",
            Select,
            T,
            F,
            T,
        ),
        ("SELECT 1 FROM dual －- '\nWHERE 1 = 1", Select, F, F, T),
        ("DELETE FROM t -- c\r WHERE id = 1", Delete, T, T, F),
    ];

    #[test]
    fn oracle_statements_are_read_as_the_server_runs_them() {
        let failures = check(LexRules::ORACLE, ORACLE);
        assert!(
            failures.is_empty(),
            "{} wrong:\n{}",
            failures.len(),
            failures.join("\n")
        );
        let ora = LexRules::ORACLE;
        for sql in [
            "ALTER SESSION SET READ_ONLY = FALSE",
            "alter session set container = cdb$root",
            "ALTER SESSION SET CURRENT_SCHEMA = shop",
            "SET TRANSACTION READ WRITE",
            "BEGIN EXECUTE IMMEDIATE 'alter session set read_only = false'; END;",
        ] {
            assert!(leaves_read_only(sql, ora), "{sql}");
        }
        for sql in ["SELECT 1 FROM dual", "SET TRANSACTION READ ONLY", "COMMIT"] {
            assert!(!leaves_read_only(sql, ora), "{sql}");
        }
        // Elsewhere `ALTER SESSION` is no such thing.
        assert!(!leaves_read_only(
            "ALTER SESSION SET x = 1",
            LexRules::POSTGRES
        ));
    }

    fn check(rules: LexRules, cases: &[Case]) -> Vec<String> {
        cases
            .iter()
            .filter_map(|&(sql, kind, writes, destructive, returns_rows)| {
                let expected = class(kind, writes, destructive, returns_rows);
                let actual = classify(sql, rules);
                (actual != expected)
                    .then(|| format!("{sql:?}\n  expected {expected:?}\n  actual   {actual:?}"))
            })
            .collect()
    }

    #[test]
    fn statements_are_classified() {
        let mut failures = check(LexRules::POSTGRES, COMMON);
        failures.extend(check(LexRules::MYSQL, COMMON));
        failures.extend(check(LexRules::POSTGRES, POSTGRES));
        failures.extend(check(LexRules::MYSQL, MYSQL));
        assert!(
            failures.is_empty(),
            "{} wrong:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn the_table_covers_enough() {
        assert!(COMMON.len() + POSTGRES.len() + MYSQL.len() >= 60);
    }

    #[test]
    fn executable_comments_are_mysql_only() {
        // PostgreSQL does not run `/*! ... */`.
        assert_eq!(
            classify("/*!50001 DROP VIEW v */", LexRules::POSTGRES),
            other(false)
        );
    }

    #[test]
    fn single_table_selects_are_told_from_the_rest() {
        let cases: &[(&str, Option<&str>)] = &[
            ("select id, name from shop.customers where id < 5", None),
            (
                "SELECT c.id AS customer, c.name n FROM shop.customers c",
                None,
            ),
            ("select * from t order by id desc limit 10 offset 5", None),
            (
                "select *, id * 2 from t where x in (select y from a, b)",
                None,
            ),
            (
                "select id, (select count(*) from o where o.c = t.id) from t",
                None,
            ),
            ("select id from t for update", None),
            ("select id from t tablesample system (10)", None),
            ("select id, row_number() over (order by id) from t", None),
            ("select 1", None),
            ("table shop.customers", None),
            ("  -- a comment\n select id from t;", None),
            ("select id from t; select id from u", Some(NOT_A_SELECT)),
            ("insert into t values (1) returning id", Some(NOT_A_SELECT)),
            ("select id into other from t", Some(NOT_A_SELECT)),
            ("values (1), (2)", Some(NOT_A_SELECT)),
            (
                "(select id from t) union (select id from u)",
                Some(NOT_A_SELECT),
            ),
            ("explain select id from t", Some(NOT_A_SELECT)),
            (
                "with x as (select id from t) select * from x",
                Some("uses WITH"),
            ),
            ("select distinct id from t", Some("uses DISTINCT")),
            ("select distinct on (id) id from t", Some("uses DISTINCT")),
            (
                "select id, count(*) from t group by id",
                Some("groups rows"),
            ),
            (
                "select id from t union all select id from u",
                Some("combines several results"),
            ),
            (
                "select a.id from t a join t b on b.id = a.id",
                Some("joins tables"),
            ),
            (
                "select t.id from t left outer join u on u.t = t.id",
                Some("joins tables"),
            ),
            (
                "select t.id from t, u where u.t = t.id",
                Some("joins tables"),
            ),
            (
                "select id from (select id from t) s",
                Some("reads from a subquery or a function"),
            ),
            (
                "select * from generate_series(1, 3)",
                Some("reads from a subquery or a function"),
            ),
            (
                "select id, unnest(tags) from t",
                Some("repeats rows with a set-returning function"),
            ),
        ];
        for rules in [LexRules::POSTGRES, LexRules::MYSQL] {
            for (sql, expected) in cases {
                assert_eq!(single_table_select(sql, rules), *expected, "{sql}");
            }
        }
        // MySQL's index hints and partitions name the table, they join nothing.
        assert_eq!(
            single_table_select(
                "select id from t use index (primary) where id > 1",
                LexRules::MYSQL
            ),
            None
        );
        assert_eq!(
            single_table_select("select id from t straight_join u", LexRules::MYSQL),
            Some("joins tables")
        );
    }

    /// Texts the server reads otherwise than Kerno's default rules did
    /// (K86): each is now a write, or destructive, under every reading the
    /// session's settings allow, so a read-only connection refuses it and a
    /// production one asks.
    #[test]
    fn what_the_server_runs_is_what_counts() {
        use crate::sql::split_statements;
        let pg = LexRules::POSTGRES;
        // PostgreSQL ends `--` at a carriage return: the rest is statements.
        let hidden = "select 1 as a -- x\r; commit; set session characteristics as transaction \
                      read write; commit; delete from t where id = 2; select 1\n, 2";
        for rules in pg.readings() {
            assert!(split_statements(hidden, rules).len() > 1, "{rules:?}");
            assert!(classify(hidden, rules).writes, "{rules:?}");
        }
        // MySQL with NO_BACKSLASH_ESCAPES: the string ends at `\'`.
        let escaped =
            "select 'a\\'; set session transaction read write; delete from t where id = 2; -- '";
        let my = LexRules::MYSQL;
        for rules in my.readings() {
            assert!(classify(escaped, rules).writes, "{rules:?}");
        }
        // ANSI_QUOTES: `"…"` is a name, its backslash no escape.
        let quoted = "select \"a\\\"; delete from t; -- \"";
        let class = classify(quoted, my);
        assert!(class.writes && class.destructive, "{class:?}");
        // MySQL ends `--` at a control character: no WHERE is left.
        for control in ["\u{b}", "\u{1}", "\u{0}"] {
            let sql = format!("update t set a = 9 --{control} where id = 3");
            let class = classify(&sql, my);
            assert!(class.writes && class.destructive, "{sql:?}: {class:?}");
        }
        // MariaDB's comment, in either case, read as run.
        for comment in [
            "/*M! delete from t */",
            "/*m! delete from t */",
            "/*m!100100 delete from t */",
        ] {
            let class = classify(comment, my);
            assert!(class.writes && class.destructive, "{comment}: {class:?}");
        }
        // A comment MySQL runs ends at the `*/` outside its strings: the
        // DELETE is in it, its `;` too (K86, second pass).
        for hidden in [
            "select 1 /*! , '*/' ; delete from t; -- ' */",
            "select 1 /*!50000 , '*/' ; delete from t; -- ' */",
        ] {
            let class = classify(hidden, my);
            assert!(class.writes && class.destructive, "{hidden}: {class:?}");
        }
        // What no setting reads otherwise is as before.
        for (sql, rules) in [
            ("select 'it\\'s'", my),
            ("select 'C:\\temp'", pg),
            ("select \"a\" from t", pg),
        ] {
            assert!(!classify(sql, rules).writes, "{sql}");
        }
    }

    /// What would leave the read-only session, refused on a read-only
    /// connection (K86); what only reads a setting is not.
    #[test]
    fn what_leaves_a_read_only_session_is_told() {
        let (pg, my, lite) = (LexRules::POSTGRES, LexRules::MYSQL, LexRules::SQLITE);
        for (sql, rules) in [
            ("SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE", pg),
            ("set default_transaction_read_only = off", pg),
            ("SET transaction_read_only TO false", pg),
            ("begin read write", pg),
            ("BEGIN ISOLATION LEVEL SERIALIZABLE READ WRITE", pg),
            ("start transaction read write", pg),
            (
                "select set_config('default_transaction_read_only', 'off', false)",
                pg,
            ),
            ("SET SESSION TRANSACTION READ WRITE", my),
            ("set transaction read write", my),
            ("START TRANSACTION READ WRITE", my),
            ("set @@session.transaction_read_only = 0", my),
            ("SET SESSION tx_read_only = OFF", my),
            ("pragma query_only = 0", lite),
            ("PRAGMA query_only(false)", lite),
            // The second pass (K86): any set_config, whatever names the
            // setting; RESET and DISCARD of everything; quoted names.
            (
                "select set_config('default_transaction_' || 'read_only', 'off', false)",
                pg,
            ),
            ("select set_config(format('%s', 'x'), 'off', false)", pg),
            ("select set_config((select 'x'), 'off', false)", pg),
            ("select set_config($1, 'off', false)", pg),
            ("select \"set_config\"('a', 'b', false)", pg),
            ("select pg_catalog.set_config('a', 'b', false)", pg),
            ("select pg_catalog . \"set_config\" ('a', 'b', false)", pg),
            ("select U&\"set\\005fconfig\"('a', 'b', false)", pg),
            ("RESET ALL", pg),
            ("reset default_transaction_read_only", pg),
            ("RESET transaction_read_only", pg),
            ("DISCARD ALL", pg),
            ("SET \"default_transaction_read_only\" = off", pg),
            ("SET U&\"default\\005ftransaction_read_only\" = off", pg),
            ("SET @@transaction_read_only = 0", my),
            ("set @@session.tx_read_only = 0", my),
            ("SET /*!50000 SESSION TRANSACTION READ WRITE */", my),
            ("set autocommit = 0", my),
            ("SET @@session.autocommit = OFF", my),
            ("pragma query_only = off", lite),
            ("PRAGMA query_only = no", lite),
            ("PRAGMA \"query_only\" = false", lite),
            ("PRAGMA [query_only] = 0", lite),
            ("PRAGMA main.query_only(0)", lite),
        ] {
            assert!(leaves_read_only(sql, rules), "{sql}");
        }
        for (sql, rules) in [
            ("show transaction_read_only", pg),
            ("select current_setting('transaction_read_only')", pg),
            ("set search_path = public", pg),
            ("begin", pg),
            ("start transaction read only", my),
            ("select @@session.transaction_read_only", my),
            ("pragma query_only", lite),
            ("select 'set_config'", pg),
            ("reset search_path", pg),
            ("discard plans", pg),
            ("select @@autocommit", my),
        ] {
            assert!(!leaves_read_only(sql, rules), "{sql}");
        }
    }

    /// What a careful connection still sends when the server cannot read
    /// it first (K86): one statement under every reading, and no comment
    /// MySQL runs.
    #[test]
    fn plainly_one_statement_is_told() {
        let (pg, my) = (LexRules::POSTGRES, LexRules::MYSQL);
        for (sql, rules) in [
            ("USE kerno", my),
            ("LOCK TABLES t READ", my),
            ("create procedure p() begin select 1; select 2; end", my),
            ("vacuum t", pg),
            ("select 1 /* plain */", my),
        ] {
            assert!(plainly_one(sql, rules), "{sql}");
        }
        for (sql, rules) in [
            ("USE kerno /*! ; delete from t */", my),
            ("USE kerno /*!99999 x */", my),
            ("USE kerno /*M! x */", my),
            ("use a; delete from t", my),
            // `"…"` a name: its backslash escapes nothing, the `;` is SQL.
            ("use \"a\\\"; delete from t; -- \"", my),
            ("vacuum; delete from t", pg),
        ] {
            assert!(!plainly_one(sql, rules), "{sql}");
        }
    }
}
