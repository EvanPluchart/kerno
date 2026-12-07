//! Splitting a script into statements, and finding the statement under the
//! cursor. Built on the tolerant lexer, so it works on text that is still
//! being typed.

use std::ops::Range;

use super::lex::{LexRules, Token, TokenKind, lex};

/// One statement of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    /// Byte range of the statement text, without surrounding whitespace and
    /// without its terminating delimiter. This is what is sent to the server.
    pub range: Range<usize>,
    /// Byte offset just past the statement's delimiter and the rest of that
    /// line's whitespace: the cursor still "belongs" to the statement up to here.
    pub reach: usize,
}

impl StatementSpan {
    /// The statement text.
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.range.clone()]
    }
}

/// Splits `source` into statements.
///
/// Statements end at `;` outside strings, quoted identifiers and comments.
/// With [`LexRules::delimiter_command`], `DELIMITER xx` lines change the
/// separator the way the `mysql` client does, and are not statements
/// themselves. Like that client, a custom delimiter is matched as plain
/// text anywhere outside strings, quoted identifiers and comments, even
/// glued to a word (`END$$`). Empty statements and comment-only stretches
/// are dropped.
///
/// While the separator is `;`, a routine body written without `DELIMITER`
/// stays in its statement, as the server reads it (C9): a PostgreSQL
/// `BEGIN ATOMIC … END` in `CREATE FUNCTION` or `CREATE PROCEDURE`, and a
/// MySQL or MariaDB `BEGIN … END` in `CREATE PROCEDURE`, `FUNCTION`,
/// `TRIGGER` or `EVENT` (or MariaDB's `BEGIN NOT ATOMIC … END`). See
/// [`Blocks`] for when a block opens and closes. A body never closed runs to
/// the end of the text.
///
/// One pass over the tokens: linear in the length of the script (20,000
/// statements split in about 15 ms in a debug build, against 16 s for the
/// earlier rescan of every token at each delimiter; a body of 20,000 lines
/// never closed, in about 45 ms).
pub fn split_statements(source: &str, rules: LexRules) -> Vec<StatementSpan> {
    let tokens = lex(source, rules);
    let bytes = source.as_bytes();
    let mut statements = Vec::new();
    let mut delimiter = String::from(";");
    // Where the statement being collected starts.
    let mut segment_start = 0;
    // Everything before this byte has been dealt with.
    let mut cursor = 0;
    // Whether the statement being collected has anything but whitespace
    // and comments so far.
    let mut has_content = false;
    let mut blocks = Blocks::default();

    for (index, token) in tokens.iter().enumerate() {
        if token.range.end <= cursor {
            continue;
        }
        let runs = runs_as_sql(source, token, rules);
        if token.kind.is_trivia() && !runs {
            continue;
        }
        let opaque = runs || matches!(token.kind, TokenKind::String | TokenKind::QuotedIdent);
        // Oracle: a `/` line ends the statement or PL/SQL unit, whatever is
        // open in it (SQL*Plus's rule); the line itself is never sent.
        if rules.plsql_blocks
            && let Some((line_start, line_end)) = slash_line(source, &tokens, index)
        {
            push_statement(
                source,
                segment_start..line_start,
                line_end,
                rules,
                &mut statements,
            );
            segment_start = line_end;
            cursor = line_end;
            has_content = false;
            blocks = Blocks::default();
            continue;
        }
        // T-SQL: a `GO` line ends the batch, whatever is open in it.
        if rules.go_batches
            && let Some((line_start, line_end)) = go_line(source, token)
        {
            push_statement(
                source,
                segment_start..line_start,
                line_end,
                rules,
                &mut statements,
            );
            segment_start = line_end;
            cursor = line_end;
            has_content = false;
            blocks = Blocks::default();
            continue;
        }
        if rules.delimiter_command
            && !has_content
            && cursor <= token.range.start
            && let Some((new_delimiter, line_end)) = delimiter_command(source, token)
        {
            delimiter = new_delimiter;
            segment_start = line_end;
            cursor = line_end;
            blocks = Blocks::default();
            continue;
        }
        // Under a custom delimiter, the delimiter alone decides.
        if delimiter == ";" {
            blocks.see(source, &tokens, index, rules);
        }
        if opaque {
            has_content = true;
            continue;
        }
        let mut position = token.range.start.max(cursor);
        while position < token.range.end {
            let end = position + delimiter.len();
            let found = bytes[position..].starts_with(delimiter.as_bytes())
                // A delimiter may run over several tokens (`//`), but never
                // into a string, a quoted name or a comment. Tokens are in
                // order and cover the text, so only this one and those after
                // it, up to `end`, can overlap.
                && tokens[index..]
                    .iter()
                    .take_while(|other| other.range.start < end)
                    .all(|other| {
                        !matches!(
                            other.kind,
                            TokenKind::String
                                | TokenKind::QuotedIdent
                                | TokenKind::LineComment
                                | TokenKind::BlockComment
                        )
                    });
            if found && blocks.depth == 0 {
                push_statement(source, segment_start..position, end, rules, &mut statements);
                segment_start = end;
                cursor = end;
                has_content = false;
                blocks = Blocks::default();
                position = end;
            } else {
                has_content = true;
                position += 1;
            }
        }
    }
    push_statement(
        source,
        segment_start..source.len(),
        source.len(),
        rules,
        &mut statements,
    );
    statements
}

/// Where the statement being collected stands toward a routine body
/// written without `DELIMITER` (C9). While a block is open (`depth` > 0),
/// `;` does not end the statement.
///
/// A block opens only in a routine's statement (see [`routine_header`]):
/// on PostgreSQL at `BEGIN ATOMIC`, once; on MySQL and MariaDB at a `BEGIN`
/// outside parentheses that is not a name (see [`Blocks::begins`]), nested
/// ones included, and at a statement's leading `BEGIN NOT ATOMIC`. A bare
/// `BEGIN` anywhere else is transaction control and ends at its `;`.
///
/// `END` closes the innermost block when it follows a `;` or the `BEGIN`
/// (`ATOMIC`) of an empty block, and is not `END IF`, `END LOOP`, `END
/// WHILE`, `END REPEAT`, `END CASE` or MariaDB's `END FOR`: every statement
/// of a body ends with `;` in both grammars, while the `END` of a `CASE …
/// END` expression follows an expression, and `end` as a name follows
/// something else too. So `CASE`, `IF`, `LOOP`, `WHILE` and `REPEAT` need no
/// tracking (`IF(…)` and `REPEAT(…)` are also functions), and a label after
/// `END` changes nothing. Once the body closed, it never opens again: the
/// statement ends at the next `;`.
#[derive(Default)]
struct Blocks {
    state: Body,
    /// Open blocks.
    depth: u32,
    /// Open parentheses since the last `;`.
    parens: u32,
    /// The last meaningful token.
    previous: Option<usize>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Body {
    /// Nothing meaningful seen yet.
    #[default]
    Start,
    /// A T-SQL routine, trigger or view definition: its body runs to the
    /// end of the batch.
    Batch,
    /// Not a routine: nothing to track.
    Plain,
    /// A routine definition whose body has not opened.
    Header,
    /// Inside the body.
    Open,
    /// The body closed.
    Closed,
}

/// Words after which `begin` is a name, not a block (MySQL: `BEGIN` and
/// `END` are not reserved there).
const NAME_AFTER: &[&str] = &[
    "SELECT", "RETURN", "DECLARE", "AS", "ON", "FROM", "WHERE", "AND", "OR", "NOT", "BY", "SET",
    "INTO", "WHEN", "IN", "IS", "LIKE", "DISTINCT", "JOIN",
];

/// `END` followed by one of these closes its own construct, not a block.
const END_OF_OTHER: &[&str] = &["IF", "LOOP", "WHILE", "REPEAT", "CASE", "FOR"];

impl Blocks {
    /// Takes the meaningful token at `index` into account.
    fn see(&mut self, source: &str, tokens: &[Token], index: usize, rules: LexRules) {
        // Oracle: a PL/SQL unit runs to its `/` line, its `;` kept.
        if rules.plsql_blocks {
            if self.state == Body::Start {
                self.state = match plsql_unit(source, tokens, index) {
                    true => {
                        self.depth = 1;
                        Body::Batch
                    }
                    false => Body::Plain,
                };
            }
            return;
        }
        if rules.go_batches {
            self.see_tsql(source, tokens, index);
            self.previous = Some(index);
            return;
        }
        let token = &tokens[index];
        let mysql = rules.begin_blocks;
        match self.state {
            Body::Start => {
                self.state =
                    if is_word(source, token, "CREATE") && routine_header(source, tokens, index) {
                        Body::Header
                    } else if mysql
                        && is_word(source, token, "BEGIN")
                        && is_next_word(source, tokens, index, "NOT")
                        && next_meaningful(tokens, index)
                            .is_some_and(|not| is_next_word(source, tokens, not, "ATOMIC"))
                    {
                        self.depth = 1;
                        Body::Open
                    } else {
                        Body::Plain
                    };
            }
            Body::Header | Body::Open => self.in_routine(source, tokens, index, mysql),
            Body::Plain | Body::Closed | Body::Batch => {}
        }
        self.previous = Some(index);
    }

    /// T-SQL (DBeaver's `getBlockBoundStrings`, BEGIN … END): `BEGIN` opens a
    /// block unless it begins a transaction or a dialog (`BEGIN TRAN`,
    /// `TRANSACTION`, `DISTRIBUTED`, `DIALOG`, `CONVERSATION`); `BEGIN TRY`
    /// and `BEGIN CATCH` are blocks. `CASE` opens one too, since a statement
    /// inside a block needs no `;` and the `END` of a `CASE` may come anywhere.
    /// `END` closes the innermost one, but `END CONVERSATION`, a statement. A
    /// definition (`CREATE [OR ALTER] | ALTER` + `PROC[EDURE]`, `FUNCTION`,
    /// `TRIGGER`, `VIEW`) must be its batch's only statement, so its `;` never
    /// end it: only `GO` does.
    fn see_tsql(&mut self, source: &str, tokens: &[Token], index: usize) {
        if self.state == Body::Start {
            self.state = if tsql_definition(source, tokens, index) {
                self.depth = 1;
                Body::Batch
            } else {
                Body::Plain
            };
        }
        if self.state == Body::Batch {
            return;
        }
        let token = &tokens[index];
        let followed_by = |words: &[&str]| {
            next_meaningful(tokens, index).is_some_and(|next| {
                words
                    .iter()
                    .any(|word| is_word(source, &tokens[next], word))
            })
        };
        if is_word(source, token, "BEGIN")
            && !followed_by(&[
                "TRAN",
                "TRANSACTION",
                "DISTRIBUTED",
                "DIALOG",
                "CONVERSATION",
            ])
            || is_word(source, token, "CASE")
        {
            self.depth += 1;
        } else if is_word(source, token, "END") && !followed_by(&["CONVERSATION"]) {
            self.depth = self.depth.saturating_sub(1);
        }
    }

    fn in_routine(&mut self, source: &str, tokens: &[Token], index: usize, mysql: bool) {
        let token = &tokens[index];
        match (token.kind, &source[token.range.clone()]) {
            (TokenKind::Punct, "(") => self.parens += 1,
            (TokenKind::Punct, ")") => self.parens = self.parens.saturating_sub(1),
            // Parentheses never span statements of a body.
            (TokenKind::Semicolon, _) => self.parens = 0,
            _ => {}
        }
        if self.parens > 0 {
            return;
        }
        let opens = if mysql {
            self.begins(source, tokens, index)
        } else {
            self.state == Body::Header
                && is_word(source, token, "BEGIN")
                && is_next_word(source, tokens, index, "ATOMIC")
        };
        if opens {
            self.depth += 1;
            self.state = Body::Open;
        } else if self.state == Body::Open
            && is_word(source, token, "END")
            && self.ends(source, tokens, index)
        {
            self.depth -= 1;
            if self.depth == 0 {
                self.state = Body::Closed;
            }
        }
    }

    /// Whether the token at `index` opens a MySQL block: `BEGIN`, unless
    /// what surrounds it makes it a name (`SELECT begin`, `NEW.begin`,
    /// `begin, …`, `ON begin`), or `lbl:BEGIN` (one token to the lexer).
    fn begins(&self, source: &str, tokens: &[Token], index: usize) -> bool {
        let token = &tokens[index];
        let text = &source[token.range.clone()];
        if token.kind == TokenKind::NamedParam {
            return text.eq_ignore_ascii_case(":begin");
        }
        if !is_word(source, token, "BEGIN") {
            return false;
        }
        let name_before = self.previous.is_some_and(|previous| {
            let previous = &tokens[previous];
            let text = &source[previous.range.clone()];
            match previous.kind {
                TokenKind::Punct => !matches!(text, ")" | ":"),
                TokenKind::Word => NAME_AFTER
                    .iter()
                    .any(|word| text.eq_ignore_ascii_case(word)),
                _ => false,
            }
        });
        let name_after = next_meaningful(tokens, index).is_some_and(|next| {
            matches!(tokens[next].kind, TokenKind::Punct | TokenKind::Semicolon)
        });
        !name_before && !name_after
    }

    /// Whether the `END` at `index` closes a block.
    fn ends(&self, source: &str, tokens: &[Token], index: usize) -> bool {
        let after_statement = self.previous.is_some_and(|previous| {
            let previous = &tokens[previous];
            previous.kind == TokenKind::Semicolon
                || ["BEGIN", "ATOMIC"]
                    .iter()
                    .any(|word| is_word(source, previous, word))
                || previous.kind == TokenKind::NamedParam
                    && source[previous.range.clone()].eq_ignore_ascii_case(":begin")
        });
        after_statement
            && !next_meaningful(tokens, index).is_some_and(|next| {
                END_OF_OTHER
                    .iter()
                    .any(|word| is_word(source, &tokens[next], word))
            })
    }
}

/// Whether the `CREATE` at `index` defines a routine: `CREATE [OR REPLACE]
/// [DEFINER = user] [AGGREGATE] PROCEDURE | FUNCTION | TRIGGER | EVENT`.
/// The user is `CURRENT_USER[()]`, `CURRENT_ROLE` or a name with an optional
/// `@host`. Only a few tokens are read.
fn routine_header(source: &str, tokens: &[Token], index: usize) -> bool {
    let mut words = tokens[index + 1..]
        .iter()
        .filter(|token| !token.kind.is_trivia());
    let is =
        |token: Option<&Token>, word: &str| token.is_some_and(|token| is_word(source, token, word));
    let punct = |token: Option<&Token>, text: &str| {
        token.is_some_and(|token| {
            token.kind == TokenKind::Punct && &source[token.range.clone()] == text
        })
    };
    let mut next = words.next();
    if is(next, "OR") {
        if !is(words.next(), "REPLACE") {
            return false;
        }
        next = words.next();
    }
    if is(next, "DEFINER") {
        if !punct(words.next(), "=") {
            return false;
        }
        words.next();
        next = words.next();
        if punct(next, "(") {
            if !punct(words.next(), ")") {
                return false;
            }
            next = words.next();
        } else if punct(next, "@") {
            words.next();
            next = words.next();
        }
    }
    if is(next, "AGGREGATE") {
        next = words.next();
    }
    ["PROCEDURE", "FUNCTION", "TRIGGER", "EVENT"]
        .iter()
        .any(|word| is(next, word))
}

/// Whether the T-SQL statement starting at `index` defines a routine, a
/// trigger or a view: `CREATE [OR ALTER]` or `ALTER`, then `PROC`,
/// `PROCEDURE`, `FUNCTION`, `TRIGGER` or `VIEW`.
fn tsql_definition(source: &str, tokens: &[Token], index: usize) -> bool {
    let token = &tokens[index];
    let mut next = next_meaningful(tokens, index);
    if is_word(source, token, "CREATE") && next.is_some_and(|or| is_word(source, &tokens[or], "OR"))
    {
        next = next
            .and_then(|or| next_meaningful(tokens, or))
            .filter(|alter| is_word(source, &tokens[*alter], "ALTER"))
            .and_then(|alter| next_meaningful(tokens, alter));
    } else if !is_word(source, token, "CREATE") && !is_word(source, token, "ALTER") {
        return false;
    }
    next.is_some_and(|object| {
        ["PROC", "PROCEDURE", "FUNCTION", "TRIGGER", "VIEW"]
            .iter()
            .any(|word| is_word(source, &tokens[object], word))
    })
}

/// Whether the Oracle statement starting at `index` (its first meaningful
/// token) is a PL/SQL unit, which SQL*Plus ends only at a `/` line: an
/// anonymous block (`DECLARE`, `BEGIN`, or a `<<label>>` before one), a
/// `CREATE [OR REPLACE] [EDITIONABLE | NONEDITIONABLE]` of a `PROCEDURE`,
/// `FUNCTION`, `PACKAGE [BODY]`, `TRIGGER`, `TYPE [BODY]`, `LIBRARY` or `JAVA`
/// source, and a query that defines PL/SQL first (`WITH FUNCTION`, `WITH
/// PROCEDURE`).
fn plsql_unit(source: &str, tokens: &[Token], index: usize) -> bool {
    let mut words = tokens[index..]
        .iter()
        .filter(|token| !token.kind.is_trivia())
        .map(|token| (token.kind, source[token.range.clone()].to_ascii_uppercase()));
    let Some((kind, first)) = words.next() else {
        return false;
    };
    match (kind, first.as_str()) {
        (TokenKind::Word, "DECLARE" | "BEGIN") => true,
        (TokenKind::Punct, "<") => words.next().is_some_and(|(_, next)| next == "<"),
        (TokenKind::Word, "WITH") => words
            .next()
            .is_some_and(|(_, next)| next == "FUNCTION" || next == "PROCEDURE"),
        (TokenKind::Word, "CREATE") => {
            const BEFORE: [&str; 5] = ["OR", "REPLACE", "EDITIONABLE", "NONEDITIONABLE", "AND"];
            const MORE: [&str; 3] = ["RESOLVE", "COMPILE", "NOFORCE"];
            words
                .take(8)
                .find(|(_, word)| {
                    !BEFORE.contains(&word.as_str()) && !MORE.contains(&word.as_str())
                })
                .is_some_and(|(_, object)| {
                    [
                        "PROCEDURE",
                        "FUNCTION",
                        "PACKAGE",
                        "TRIGGER",
                        "TYPE",
                        "LIBRARY",
                        "JAVA",
                    ]
                    .contains(&object.as_str())
                })
        }
        _ => false,
    }
}

/// Whether `statement`, one Oracle statement as [`split_statements`] cuts
/// them, is a PL/SQL unit (see [`plsql_unit`]): it holds statements of its
/// own, and its `;` are part of it.
pub fn is_plsql_unit(statement: &str, rules: LexRules) -> bool {
    let tokens = lex(statement, rules);
    tokens
        .iter()
        .position(|token| !token.kind.is_trivia())
        .is_some_and(|first| plsql_unit(statement, &tokens, first))
}

/// When the token at `index` is a `/` alone on its line (spaces aside),
/// where that line starts and ends: SQL*Plus's end of a statement or of a
/// PL/SQL unit, read by the client, never by the server.
fn slash_line(source: &str, tokens: &[Token], index: usize) -> Option<(usize, usize)> {
    let token = &tokens[index];
    if token.kind != TokenKind::Punct || &source[token.range.clone()] != "/" {
        return None;
    }
    // The token is code, so what precedes it on its line is too: spaces
    // only, or something else (a comment after it is something else).
    let line_start = source[..token.range.start]
        .rfind(['\n', '\r'])
        .map_or(0, |at| at + 1);
    let after = &source[token.range.end..];
    let line_end = token.range.end + after.find(['\n', '\r']).unwrap_or(after.len());
    let blank = |text: &str| text.trim().is_empty();
    (blank(&source[line_start..token.range.start]) && blank(&source[token.range.end..line_end]))
        .then_some((line_start, line_end))
}

/// When `token` is the `GO` of a line that holds only it, an optional
/// count and an optional `--` comment (T-SQL's batch separator, which the
/// client reads, never the server), where that line starts and ends. The
/// count is read and not acted on: Kerno runs a batch once, as DBeaver does.
fn go_line(source: &str, token: &Token) -> Option<(usize, usize)> {
    if token.kind != TokenKind::Word || !source[token.range.clone()].eq_ignore_ascii_case("GO") {
        return None;
    }
    let before = &source[..token.range.start];
    let line_start = before.rfind(['\n', '\r']).map_or(0, |at| at + 1);
    if !before[line_start..].trim().is_empty() {
        return None;
    }
    let after = &source[token.range.end..];
    let line_end = token.range.end + after.find(['\n', '\r']).unwrap_or(after.len());
    let rest = source[token.range.end..line_end].trim_start();
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit()).trim();
    (rest.is_empty() || rest.starts_with("--")).then_some((line_start, line_end))
}

/// Whether `definition`, one object's text as its server keeps it, holds a
/// batch line inside its code (D-182): split as written, what follows the
/// line would run as statements of their own, chosen by whoever wrote the
/// object on the source. A T-SQL module is one batch, so any `GO` line with
/// code after it counts (`GO` is a name there: `SELECT 1\nGO\nGRANT …`).
/// Oracle keeps a module that does not compile, so a `/` line in its code
/// can be followed by anything; the only `/` lines allowed are the ones
/// `GET_DDL` writes between the parts it joins: before the body of the same
/// type or package (`CREATE … TYPE BODY "S"."T"`, once), and before the
/// last statement of a trigger's text, `ALTER TRIGGER "S"."T" ENABLE;` (or
/// `DISABLE`), the same trigger, nothing after it. No word list: `GRANT`,
/// `CREATE USER` or another object's name after a `/` line is a break.
pub fn breaks_inside(definition: &str, rules: LexRules) -> bool {
    let tokens = lex(definition, rules);
    let code_after = |line_end: usize| {
        tokens
            .iter()
            .position(|token| token.range.start >= line_end && !token.kind.is_trivia())
    };
    let first = head(definition, &tokens, 0);
    let mut body_seen = false;
    for (index, token) in tokens.iter().enumerate() {
        if rules.go_batches
            && let Some((_, line_end)) = go_line(definition, token)
            && code_after(line_end).is_some()
        {
            return true;
        }
        if !rules.plsql_blocks {
            continue;
        }
        let Some((_, line_end)) = slash_line(definition, &tokens, index) else {
            continue;
        };
        let Some(next) = code_after(line_end) else {
            continue;
        };
        let (Some(first), Some(part)) = (&first, head(definition, &tokens, next)) else {
            return true;
        };
        let same = first.verb == "CREATE" && part.name == first.name;
        let body = same
            && !body_seen
            && !first.body
            && part.verb == "CREATE"
            && part.body
            && part.kind == first.kind
            && matches!(first.kind.as_str(), "TYPE" | "PACKAGE");
        let enable =
            same && first.kind == "TRIGGER" && part.verb == "ALTER" && part.kind == "TRIGGER" && {
                let rest: Vec<&Token> = tokens[part.next..]
                    .iter()
                    .filter(|token| !token.kind.is_trivia())
                    .collect();
                rest.len() == 2
                    && (is_word(definition, rest[0], "ENABLE")
                        || is_word(definition, rest[0], "DISABLE"))
                    && &definition[rest[1].range.clone()] == ";"
            };
        if !body && !enable {
            return true;
        }
        body_seen |= body;
    }
    false
}

/// A statement's head as `GET_DDL` writes it: `CREATE [OR REPLACE]
/// [EDITIONABLE | NONEDITIONABLE] <kind> [BODY] <name>` or `ALTER <kind>
/// <name>`, read from the first code token at or after `from`.
struct Head {
    verb: String,
    kind: String,
    body: bool,
    /// As written (`"S"."T"`), compared exactly.
    name: String,
    /// The index of the token after the name.
    next: usize,
}

fn head(source: &str, tokens: &[Token], from: usize) -> Option<Head> {
    let code: Vec<usize> = (from..tokens.len())
        .filter(|&index| !tokens[index].kind.is_trivia())
        .take(9)
        .collect();
    let text = |at: usize| {
        code.get(at)
            .map(|&index| &source[tokens[index].range.clone()])
    };
    let word = |at: usize| {
        code.get(at)
            .filter(|&&index| tokens[index].kind == TokenKind::Word)
            .map(|&index| source[tokens[index].range.clone()].to_ascii_uppercase())
    };
    let name_part = |at: usize| {
        code.get(at)
            .filter(|&&index| {
                matches!(tokens[index].kind, TokenKind::Word | TokenKind::QuotedIdent)
            })
            .map(|&index| &source[tokens[index].range.clone()])
    };
    let verb = word(0).filter(|verb| verb == "CREATE" || verb == "ALTER")?;
    let mut at = 1;
    if verb == "CREATE" {
        if word(at).as_deref() == Some("OR") && word(at + 1).as_deref() == Some("REPLACE") {
            at += 2;
        }
        if matches!(word(at).as_deref(), Some("EDITIONABLE" | "NONEDITIONABLE")) {
            at += 1;
        }
    }
    let kind = word(at)?;
    at += 1;
    let body = word(at).as_deref() == Some("BODY");
    if body {
        at += 1;
    }
    let mut name = name_part(at)?.to_string();
    at += 1;
    if text(at) == Some(".")
        && let Some(second) = name_part(at + 1)
    {
        name = format!("{name}.{second}");
        at += 2;
    }
    Some(Head {
        verb,
        kind,
        body,
        name,
        next: code.get(at).copied().unwrap_or(tokens.len()),
    })
}

fn is_word(source: &str, token: &Token, word: &str) -> bool {
    token.kind == TokenKind::Word && source[token.range.clone()].eq_ignore_ascii_case(word)
}

/// The index of the first meaningful token after `index`.
fn next_meaningful(tokens: &[Token], index: usize) -> Option<usize> {
    tokens[index + 1..]
        .iter()
        .position(|token| !token.kind.is_trivia())
        .map(|offset| index + 1 + offset)
}

fn is_next_word(source: &str, tokens: &[Token], index: usize, word: &str) -> bool {
    next_meaningful(tokens, index).is_some_and(|next| is_word(source, &tokens[next], word))
}

/// Recognises `DELIMITER xx` at `token`. Returns the new delimiter and the
/// byte offset of the end of the line.
fn delimiter_command(source: &str, token: &Token) -> Option<(String, usize)> {
    if token.kind != TokenKind::Word
        || !source[token.range.clone()].eq_ignore_ascii_case("delimiter")
    {
        return None;
    }
    let line_end = source[token.range.end..]
        .find('\n')
        .map_or(source.len(), |offset| token.range.end + offset);
    let argument = source[token.range.end..line_end].trim();
    // The mysql client takes the first whitespace-separated word.
    let delimiter = argument.split_whitespace().next()?;
    Some((delimiter.to_string(), line_end))
}

/// Whether `token` is a comment MySQL and MariaDB run as SQL: `/*! … */`,
/// `/*!NNNNN … */` or MariaDB's `/*M! … */`. It is statement text, never
/// trimmed (C21: cutting a trailing `/*! WHERE id = 1 */` would send a
/// `DELETE` without its condition), and a statement when it stands alone
/// (a dump's `/*!40101 SET … */;`). Elsewhere it is a comment.
fn runs_as_sql(source: &str, token: &Token, rules: LexRules) -> bool {
    let text = &source[token.range.clone()];
    rules.hash_comments
        && token.kind == TokenKind::BlockComment
        && (text.starts_with("/*!") || text.starts_with("/*M!") || text.starts_with("/*m!"))
}

/// Records the statement in `segment`, if it holds one.
fn push_statement(
    source: &str,
    segment: Range<usize>,
    delimiter_end: usize,
    rules: LexRules,
    statements: &mut Vec<StatementSpan>,
) {
    if segment.start >= segment.end {
        return;
    }
    // A segment can begin or end inside what was one token of the whole
    // text (a delimiter glued to a word), so it is lexed on its own.
    let text = &source[segment.clone()];
    let tokens = lex(text, rules);
    let mut meaningful = tokens
        .iter()
        .filter(|token| !token.kind.is_trivia() || runs_as_sql(text, token, rules));
    let Some(first) = meaningful.next() else {
        return;
    };
    let last = meaningful.next_back().unwrap_or(first);
    // Leading and trailing comments stay out; they are not part of what
    // runs. Comments inside the statement (optimizer hints) are kept, and
    // MySQL's `/*! */` wherever it stands (see `runs_as_sql`).
    let start = segment.start + first.range.start;
    let end = segment.start + last.range.end;
    // The cursor belongs to the statement up to the end of the delimiter's line.
    let rest = &source[delimiter_end..];
    let trailing = rest
        .find(|c: char| !matches!(c, ' ' | '\t' | '\r'))
        .unwrap_or(rest.len());
    statements.push(StatementSpan {
        range: start..end,
        reach: delimiter_end + trailing,
    });
}

/// The statement the cursor is in or just after, for "run statement at
/// cursor". Between two statements, the cursor picks the one that follows
/// unless it is still on the previous statement's last line.
pub fn statement_at(statements: &[StatementSpan], cursor: usize) -> Option<&StatementSpan> {
    statements
        .iter()
        .find(|statement| cursor <= statement.reach)
        .or(statements.last())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str, rules: LexRules) -> Vec<&str> {
        split_statements(source, rules)
            .iter()
            .map(|statement| statement.text(source))
            .collect()
    }

    fn pg(source: &str) -> Vec<&str> {
        texts(source, LexRules::POSTGRES)
    }

    fn my(source: &str) -> Vec<&str> {
        texts(source, LexRules::MYSQL)
    }

    fn ms(source: &str) -> Vec<&str> {
        texts(source, LexRules::MSSQL)
    }

    #[test]
    fn go_lines_end_t_sql_batches() {
        assert_eq!(
            ms("select 1\nGO\nselect 2\n  go 3  \nselect 3\nGo -- the end\n"),
            vec!["select 1", "select 2", "select 3"]
        );
        // `GO` in a string, a name, a comment, or with more on its line is
        // not a separator.
        assert_eq!(
            ms("select 'a\nGO\nb', [x\nGO\ny]\n/*\nGO\n*/ select 2\nselect 1 GO\ngo x"),
            vec!["select 'a\nGO\nb', [x\nGO\ny]\n/*\nGO\n*/ select 2\nselect 1 GO\ngo x"]
        );
        // Windows line ends, and `;` still splits inside a batch.
        assert_eq!(
            ms("select 1; select 2\r\nGO\r\nselect 3"),
            vec!["select 1", "select 2", "select 3"]
        );
        // Elsewhere GO is a word.
        assert_eq!(pg("select 1\nGO\nselect 2"), vec!["select 1\nGO\nselect 2"]);
    }

    /// D-182: a batch line inside a definition's code is found; one in a
    /// string or a comment, at the end, or before the next statement of
    /// `GET_DDL` (a type's body after its spec, as 23ai writes it) is not.
    #[test]
    fn a_batch_line_inside_a_definition_is_found() {
        let ms = |text: &str| breaks_inside(text, LexRules::MSSQL);
        assert!(ms("CREATE PROCEDURE p AS SELECT 1\nGO\nDROP TABLE victim"));
        assert!(ms(
            "CREATE PROCEDURE p AS SELECT 1\n  go 2 -- n\nDELETE FROM victim"
        ));
        assert!(!ms("CREATE PROCEDURE p AS SELECT 'a\nGO\nb' /*\nGO\n*/ x"));
        assert!(!ms("CREATE PROCEDURE p AS SELECT 1\nGO\n-- the end\n"));
        let ora = |text: &str| breaks_inside(text, LexRules::ORACLE);
        assert!(ora(
            "CREATE PROCEDURE p AS x NUMBER; BEGIN x := 10\n/\n2; DELETE FROM victim; END;\n/"
        ));
        assert!(ora("CREATE VIEW v AS SELECT 10\n/\n2 x FROM dual;"));
        assert!(!ora("CREATE PROCEDURE p AS BEGIN NULL; END;\n/\n"));
        assert!(!ora(
            "CREATE PROCEDURE p AS s VARCHAR2(9) := q'[a\n/\nb]'; BEGIN NULL; END;\n/"
        ));
        assert!(!ora(
            "CREATE OR REPLACE TYPE t AS OBJECT (a NUMBER)\n/\nCREATE OR REPLACE TYPE BODY t \
             AS END;\n/"
        ));
        assert!(!ora(
            "CREATE TRIGGER t BEFORE INSERT ON x BEGIN NULL; END;\n/\nALTER TRIGGER t ENABLE;"
        ));
        // The coordinator's review of e5aedb3: Oracle keeps a module that
        // does not compile (seen on 23ai: `x := 1\n/\nGRANT …` stored
        // INVALID, and `GET_DDL` gives it back so); no word after a `/` line
        // passes for being a word.
        let proc = |tail: &str| {
            format!(
                "CREATE OR REPLACE EDITIONABLE PROCEDURE \"KERNO\".\"P\" AS x NUMBER; BEGIN \
                 x := 1\n/\n{tail}\nEND;\n/"
            )
        };
        for tail in [
            "GRANT DBA TO attacker;",
            "CREATE USER attacker IDENTIFIED BY x;",
            "ALTER USER SYS IDENTIFIED BY x;",
            "ALTER TRIGGER \"KERNO\".\"P\" ENABLE;",
            "CREATE OR REPLACE PACKAGE BODY \"KERNO\".\"P\" AS END;",
        ] {
            assert!(ora(&proc(tail)), "{tail}");
            // In a string or a comment the line ends nothing: one statement.
            for hidden in [
                format!(
                    "CREATE PROCEDURE p AS s VARCHAR2(99) := '\n/\n{}'; BEGIN NULL; END;\n/",
                    tail.replace('\'', "''")
                ),
                format!("CREATE PROCEDURE p AS BEGIN NULL; /*\n/\n{tail}\n*/ END;\n/"),
            ] {
                assert!(!ora(&hidden), "{hidden}");
                assert_eq!(texts(&hidden, LexRules::ORACLE).len(), 1, "{hidden}");
            }
        }
        // `GET_DDL`'s own joins, as 23ai wrote them (a spec without its `;`,
        // a name split over lines), pass; another object's, a second body, or
        // anything after the trigger's `ALTER`, do not.
        let spec =
            "CREATE OR REPLACE EDITIONABLE PACKAGE \"KERNO\".\"PK\" AS PROCEDURE p; END;\n/\n";
        let body = |name: &str| {
            format!(
                "CREATE OR REPLACE EDITIONABLE PACKAGE BODY {name} AS PROCEDURE p IS BEGIN NULL; END; END;\n/\n"
            )
        };
        assert!(!ora(&format!("{spec}{}", body("\"KERNO\"\n.\"PK\""))));
        assert!(!ora(
            "CREATE OR REPLACE EDITIONABLE TYPE \"KERNO\".\"T\" AS OBJECT (a NUMBER)\n/\nCREATE \
             OR REPLACE EDITIONABLE TYPE BODY \"KERNO\".\"T\" AS END;\n/"
        ));
        assert!(ora(&format!("{spec}{}", body("\"KERNO\".\"OTHER\""))));
        assert!(ora(&format!("{spec}{}", body("\"OTHER\".\"PK\""))));
        assert!(ora(&format!(
            "{spec}{}{}",
            body("\"KERNO\".\"PK\""),
            body("\"KERNO\".\"PK\"")
        )));
        assert!(ora(&format!(
            "{spec}CREATE OR REPLACE TYPE BODY \"KERNO\".\"PK\" AS END;\n/"
        )));
        let trigger = "CREATE OR REPLACE EDITIONABLE TRIGGER \"KERNO\".\"TRG\" BEFORE INSERT ON x\n\
                       FOR EACH ROW BEGIN NULL; END;\n/\n";
        assert!(!ora(&format!(
            "{trigger}ALTER TRIGGER \"KERNO\".\"TRG\" ENABLE;\n"
        )));
        assert!(!ora(&format!(
            "{trigger}ALTER TRIGGER \"KERNO\".\"TRG\" DISABLE;"
        )));
        assert!(ora(&format!(
            "{trigger}ALTER TRIGGER \"KERNO\".\"OTHER\" ENABLE;"
        )));
        assert!(ora(&format!(
            "{trigger}ALTER TRIGGER \"KERNO\".\"TRG\" ENABLE; GRANT DBA TO a;"
        )));
        assert!(ora(&format!(
            "{trigger}ALTER TRIGGER \"KERNO\".\"TRG\" COMPILE;"
        )));
        // SQL Server: no word list either.
        for tail in [
            "GRANT CONTROL TO attacker",
            "CREATE LOGIN a WITH PASSWORD = 'x'",
            "ALTER LOGIN sa ENABLE",
        ] {
            assert!(
                ms(&format!("CREATE PROCEDURE p AS SELECT 1\nGO\n{tail}")),
                "{tail}"
            );
        }
        // Each rule only for its own engine.
        assert!(!breaks_inside("SELECT 10\n/\n2\nGO\nx", LexRules::POSTGRES));
    }

    /// D-186, the main session's question on 911aecc: a spec whose stored
    /// text (INVALID) holds a `/` line and a body of the attacker's, as
    /// `GET_DDL` gives it back on 23ai (`SQLTERMINATOR` on). With the real
    /// body after it, the second body is a break. Without a real body, the
    /// fake one passes, as the package's own body (one CREATE of the same
    /// object per part). A body part whose text goes on after its `END;`
    /// (`CREATE TABLE …; GRANT …;`) stays ONE statement up to the next `/`
    /// line or the end: Oracle stores it all as the body's source, INVALID,
    /// and runs none of it (seen on 23ai). Mutation: a PL/SQL unit ending at
    /// its `END;` (the tail ran as two statements).
    #[test]
    fn a_fake_body_in_a_package_spec_is_one_create_per_part() {
        let ora = |text: &str| breaks_inside(text, LexRules::ORACLE);
        let spec = "CREATE OR REPLACE EDITIONABLE PACKAGE \"S\".\"P\" AS FUNCTION F RETURN \
                    NUMBER; END;\n/\n";
        let fake = "CREATE PACKAGE BODY \"S\".\"P\" AS FUNCTION F RETURN NUMBER IS BEGIN RETURN \
                    2; END; END;";
        let real = "CREATE OR REPLACE EDITIONABLE PACKAGE BODY \"S\".\"P\" AS FUNCTION F RETURN \
                    NUMBER IS BEGIN RETURN 1; END; END;\n/";
        assert!(ora(&format!("{spec}{fake}\n/\n{real}")));
        let alone = format!("{spec}{fake}\n/");
        assert!(!ora(&alone));
        let parts = texts(&alone, LexRules::ORACLE);
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert!(parts[1].starts_with("CREATE PACKAGE BODY \"S\".\"P\""));
        let tail = "\nCREATE TABLE \"S\".MARK2 (X NUMBER);\nGRANT SELECT ON \"S\".LINES TO PUBLIC;";
        let tailed = format!("{spec}{fake}{tail}\n/");
        assert!(!ora(&tailed));
        let parts = texts(&tailed, LexRules::ORACLE);
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert_eq!(parts[1], format!("{fake}{tail}"));
        // Its tail holding a `/` line of its own: a break.
        assert!(ora(&format!(
            "{spec}{fake}\n/\nGRANT SELECT ON \"S\".LINES TO PUBLIC;\n/"
        )));
    }

    #[test]
    fn t_sql_blocks_and_definitions_keep_their_semicolons() {
        assert_eq!(
            ms("IF 1 = 1 BEGIN SELECT 1; SELECT CASE WHEN 1 = 1 THEN 2 END; END; select 3"),
            vec![
                "IF 1 = 1 BEGIN SELECT 1; SELECT CASE WHEN 1 = 1 THEN 2 END; END",
                "select 3"
            ]
        );
        assert_eq!(
            ms("BEGIN TRY SELECT 1; END TRY BEGIN CATCH SELECT 2; END CATCH; BEGIN TRAN; COMMIT"),
            vec![
                "BEGIN TRY SELECT 1; END TRY BEGIN CATCH SELECT 2; END CATCH",
                "BEGIN TRAN",
                "COMMIT"
            ]
        );
        // A definition is its batch's only statement: it runs to `GO`.
        assert_eq!(
            ms("CREATE OR ALTER PROCEDURE p AS SELECT 1; SELECT 2;\nGO\nEXEC p; select 3"),
            vec![
                "CREATE OR ALTER PROCEDURE p AS SELECT 1; SELECT 2;",
                "EXEC p",
                "select 3"
            ]
        );
        assert_eq!(
            ms("alter view v as select 1 as a; select 2"),
            vec!["alter view v as select 1 as a; select 2"]
        );
        assert_eq!(
            ms("create table t (a int); select 1"),
            vec!["create table t (a int)", "select 1"]
        );
    }

    #[test]
    fn splits_on_semicolons_and_drops_empty_statements() {
        assert_eq!(
            texts("select 1;\n\n select 2 ;;  ; select 3", LexRules::POSTGRES),
            vec!["select 1", "select 2", "select 3"]
        );
        assert!(texts("", LexRules::POSTGRES).is_empty());
        assert!(texts(" ;; \n -- only a comment\n /* x */ ", LexRules::POSTGRES).is_empty());
    }

    #[test]
    fn semicolons_inside_strings_comments_and_bodies_do_not_split() {
        let source = "insert into t values ('a;b'); -- c;d\n\
                      create function f() returns int as $$ begin; return 1; end $$ language plpgsql;\n\
                      select \"x;y\" /* ; */ from t";
        assert_eq!(
            texts(source, LexRules::POSTGRES),
            vec![
                "insert into t values ('a;b')",
                "create function f() returns int as $$ begin; return 1; end $$ language plpgsql",
                "select \"x;y\" /* ; */ from t",
            ]
        );
    }

    #[test]
    fn leading_comments_are_left_out_but_inner_ones_are_kept() {
        let source = "-- header\n/* note */ select /*+ hint */ 1 -- trailing\n; select 2";
        assert_eq!(
            texts(source, LexRules::POSTGRES),
            vec!["select /*+ hint */ 1", "select 2"]
        );
    }

    /// C21: MySQL and MariaDB run what is inside `/*! … */` and `/*M! … */`,
    /// so such a comment is part of the statement wherever it stands, and a
    /// statement of its own when it stands alone (a dump's first lines).
    #[test]
    fn mysql_executable_comments_are_statement_text() {
        let source = "/* note */ DELETE FROM t /*! WHERE id = 1 */ -- why\n;\n\
                      /*!40101 SET NAMES utf8 */;\n\
                      /*M!100100 SET x = 1 */ ; /* plain */ ;\n\
                      /*!50000 DELETE FROM t */ /*!90000 WHERE id = 1 */";
        assert_eq!(
            texts(source, LexRules::MYSQL),
            vec![
                "DELETE FROM t /*! WHERE id = 1 */",
                "/*!40101 SET NAMES utf8 */",
                "/*M!100100 SET x = 1 */",
                "/*!50000 DELETE FROM t */ /*!90000 WHERE id = 1 */",
            ]
        );
        // A `;` inside one does not split, as in any comment.
        assert_eq!(
            texts("/*!50003 SET a = 1; */ select 2", LexRules::MYSQL),
            vec!["/*!50003 SET a = 1; */ select 2"]
        );
        // On PostgreSQL they are comments like any other.
        assert_eq!(
            texts(
                "/*!40101 SET NAMES utf8 */; select 1 /*! x */",
                LexRules::POSTGRES
            ),
            vec!["select 1"]
        );
    }

    #[test]
    fn unterminated_input_is_one_statement() {
        assert_eq!(
            texts("select 'abc; select 2", LexRules::POSTGRES),
            vec!["select 'abc; select 2"]
        );
    }

    #[test]
    fn mysql_delimiter_command() {
        let source = "select 1;\n\
                      DELIMITER //\n\
                      create procedure p()\nbegin\n  select 1;\n  select 2;\nend//\n\
                      create trigger t before insert on x for each row set new.a = 1;//\n\
                      delimiter ;\n\
                      select 3;";
        assert_eq!(
            texts(source, LexRules::MYSQL),
            vec![
                "select 1",
                "create procedure p()\nbegin\n  select 1;\n  select 2;\nend",
                "create trigger t before insert on x for each row set new.a = 1;",
                "select 3",
            ]
        );
    }

    #[test]
    fn delimiter_is_only_a_command_at_statement_start_and_only_on_mysql() {
        // A column named delimiter.
        assert_eq!(
            texts("select delimiter from t; select 2", LexRules::MYSQL),
            vec!["select delimiter from t", "select 2"]
        );
        // PostgreSQL has no DELIMITER command.
        assert_eq!(
            texts("delimiter //\nselect 1;", LexRules::POSTGRES),
            vec!["delimiter //\nselect 1"]
        );
        // `$$` as a custom delimiter on MySQL.
        assert_eq!(
            texts(
                "delimiter $$\nselect 1; select 2$$\nselect 3$$",
                LexRules::MYSQL
            ),
            vec!["select 1; select 2", "select 3"]
        );
    }

    #[test]
    fn a_custom_delimiter_glued_to_a_word_still_ends_the_statement() {
        // `$` may be part of an identifier, so `END$$` lexes as one word;
        // the mysql client nevertheless ends the statement there.
        let source =
            "DELIMITER $$\ncreate procedure p()\nbegin\n  select 1;\nEND$$\nDELIMITER ;\nselect 2;";
        assert_eq!(
            texts(source, LexRules::MYSQL),
            vec!["create procedure p()\nbegin\n  select 1;\nEND", "select 2"]
        );
        // Same with a delimiter made of letters, and one glued on both sides.
        assert_eq!(
            texts(
                "delimiter go\nselect 1 go select 2go\nselect 3 go",
                LexRules::MYSQL
            ),
            vec!["select 1", "select 2", "select 3"]
        );
        // The delimiter inside a string, a quoted name or a comment is text
        // (and a trailing comment is not part of the statement).
        assert_eq!(
            texts(
                "delimiter $$\nselect '$$', `a$$b` /* $$ */ $$ select 2 $$",
                LexRules::MYSQL
            ),
            vec!["select '$$', `a$$b`", "select 2"]
        );
    }

    /// C9: a PostgreSQL 14+ `BEGIN ATOMIC … END` body is part of its
    /// `CREATE FUNCTION` or `CREATE PROCEDURE`; a bare `BEGIN` is a
    /// transaction and still ends at its `;`.
    #[test]
    fn begin_atomic_bodies_stay_one_statement() {
        assert_eq!(
            pg(
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT 2; END; SELECT 3;"
            ),
            vec![
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT 2; END",
                "SELECT 3",
            ]
        );
        assert_eq!(
            pg(
                "create or replace procedure p(a int)\nlanguage sql\nbegin atomic\n  insert into t values (a);\n  \
                select case when a > 0 then 1 else 0 end;\n  select 1 as end, \"end\";\nend;\nselect 3"
            ),
            vec![
                "create or replace procedure p(a int)\nlanguage sql\nbegin atomic\n  insert into t values (a);\n  \
                 select case when a > 0 then 1 else 0 end;\n  select 1 as end, \"end\";\nend",
                "select 3",
            ]
        );
        // An empty body, and a single-statement body without a block.
        assert_eq!(
            pg("CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC END; SELECT 2"),
            vec![
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC END",
                "SELECT 2"
            ]
        );
        assert_eq!(
            pg("CREATE FUNCTION f() RETURNS int LANGUAGE sql RETURN 1; SELECT 2"),
            vec![
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql RETURN 1",
                "SELECT 2"
            ]
        );
        // Transaction control keeps splitting, and so do names.
        assert_eq!(
            pg(
                "BEGIN; SELECT 1; END; BEGIN TRANSACTION; COMMIT; BEGIN ISOLATION LEVEL SERIALIZABLE; \
                BEGIN WORK; SELECT 1 AS begin, \"end\" FROM t; BEGIN ATOMIC; SELECT 2"
            ),
            vec![
                "BEGIN",
                "SELECT 1",
                "END",
                "BEGIN TRANSACTION",
                "COMMIT",
                "BEGIN ISOLATION LEVEL SERIALIZABLE",
                "BEGIN WORK",
                "SELECT 1 AS begin, \"end\" FROM t",
                "BEGIN ATOMIC",
                "SELECT 2",
            ]
        );
        // Words in strings, comments, quoted names and dollar bodies do not count.
        assert_eq!(
            pg(
                "CREATE FUNCTION f() RETURNS text LANGUAGE sql BEGIN ATOMIC SELECT 'end;' -- end;\n; \
                SELECT $$ end; $$ /* ; end */; END; SELECT 2"
            ),
            vec![
                "CREATE FUNCTION f() RETURNS text LANGUAGE sql BEGIN ATOMIC SELECT 'end;' -- end;\n; \
                 SELECT $$ end; $$ /* ; end */; END",
                "SELECT 2"
            ]
        );
        // `BEGIN ATOMIC` belongs to a function or a procedure only.
        assert_eq!(
            pg("CREATE TABLE t (a int); BEGIN ATOMIC; SELECT 1"),
            vec!["CREATE TABLE t (a int)", "BEGIN ATOMIC", "SELECT 1"]
        );
        // Text after the final END belongs to the statement up to the next `;`
        // (the server refuses it).
        assert_eq!(
            pg(
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END x; SELECT 2"
            ),
            vec![
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END x",
                "SELECT 2"
            ]
        );
    }

    /// C9: a MySQL or MariaDB routine, trigger or event whose body is a
    /// `BEGIN … END` compound statement is one statement without `DELIMITER`,
    /// as the server reads it.
    #[test]
    fn mysql_compound_bodies_stay_one_statement() {
        assert_eq!(
            my("CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END; SELECT 3;"),
            vec![
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                "SELECT 3"
            ]
        );
        // Every kind, the DEFINER forms, OR REPLACE, AGGREGATE, IF NOT EXISTS.
        for create in [
            "CREATE FUNCTION f() RETURNS int DETERMINISTIC",
            "CREATE OR REPLACE PROCEDURE p(IN begin INT, OUT end INT)",
            "CREATE DEFINER=`kerno`@`%` PROCEDURE `p`()",
            "CREATE DEFINER = 'kerno'@'localhost' FUNCTION f() RETURNS varchar(10) CHARSET utf8mb4 \
             COMMENT 'x' READS SQL DATA",
            "CREATE DEFINER=kerno@localhost PROCEDURE p()",
            "CREATE DEFINER = CURRENT_USER() PROCEDURE p()",
            "CREATE DEFINER = CURRENT_USER PROCEDURE IF NOT EXISTS p()",
            "CREATE AGGREGATE FUNCTION a(x INT) RETURNS INT",
            "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW",
            "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW FOLLOWS `u`",
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO",
            "CREATE PROCEDURE p() lbl:",
        ] {
            let body = "BEGIN DECLARE x INT; SET NEW.begin = 1; SET NEW.end = 2; END";
            let source = format!("{create} {body}; SELECT 3");
            assert_eq!(
                my(&source),
                vec![format!("{create} {body}"), "SELECT 3".to_string()],
                "{create}"
            );
        }
        // What closes its own construct, not the block; nested blocks, labels,
        // handlers, `CASE … END` expressions.
        let body = "CREATE PROCEDURE p()\nmain: BEGIN\n\
                    DECLARE CONTINUE HANDLER FOR NOT FOUND BEGIN SET @done = 1; END;\n\
                    DECLARE EXIT HANDLER FOR SQLSTATE '23000' BEGIN ROLLBACK; END;\n\
                    IF 1 THEN BEGIN SELECT 1; END; ELSEIF 2 THEN SELECT 2; ELSE SELECT 3; END IF;\n\
                    l: LOOP LEAVE l; END LOOP l;\n\
                    WHILE 0 DO SELECT 4; END WHILE;\n\
                    REPEAT SELECT 5; UNTIL 1 END REPEAT;\n\
                    CASE @x WHEN 1 THEN SELECT 6; ELSE BEGIN END; END CASE;\n\
                    SELECT CASE WHEN 1 THEN 'a' ELSE 'b' END, IF(1, 2, 3), REPEAT('x', 2);\n\
                    SELECT start, end, begin FROM t;\n\
                    inner_block: BEGIN SELECT 7; END inner_block;\n\
                    END main";
        assert_eq!(my(&format!("{body};\nSELECT 8;")), vec![body, "SELECT 8"]);
        // MariaDB's anonymous compound statement.
        assert_eq!(
            my("BEGIN NOT ATOMIC SELECT 1; SELECT 2; END; SELECT 3"),
            vec!["BEGIN NOT ATOMIC SELECT 1; SELECT 2; END", "SELECT 3"]
        );
        // A single-statement body ends at its `;`, `begin` and `end` as names
        // too, and transaction control keeps splitting.
        assert_eq!(
            my("CREATE PROCEDURE p() SELECT begin, end FROM t; SELECT 2; \
                CREATE FUNCTION f() RETURNS int DETERMINISTIC RETURN 1; \
                BEGIN; BEGIN WORK; SELECT begin FROM t; COMMIT; \
                CREATE TABLE event (begin int, end int); CREATE TABLE function (a int); BEGIN; SELECT 4"),
            vec![
                "CREATE PROCEDURE p() SELECT begin, end FROM t",
                "SELECT 2",
                "CREATE FUNCTION f() RETURNS int DETERMINISTIC RETURN 1",
                "BEGIN",
                "BEGIN WORK",
                "SELECT begin FROM t",
                "COMMIT",
                "CREATE TABLE event (begin int, end int)",
                "CREATE TABLE function (a int)",
                "BEGIN",
                "SELECT 4",
            ]
        );
        // Words in strings, comments and quoted names do not count.
        assert_eq!(
            my(
                "CREATE PROCEDURE p() BEGIN SELECT 'end;', \"end;\", `end`; # end;\n \
                SELECT 1 /* ; end */; END; SELECT 2"
            ),
            vec![
                "CREATE PROCEDURE p() BEGIN SELECT 'end;', \"end;\", `end`; # end;\n \
                 SELECT 1 /* ; end */; END",
                "SELECT 2"
            ]
        );
        // A trigger on a table named `begin` has a single-statement body.
        assert_eq!(
            my("CREATE TRIGGER t BEFORE INSERT ON begin FOR EACH ROW SET NEW.a = 1; SELECT 2"),
            vec![
                "CREATE TRIGGER t BEFORE INSERT ON begin FOR EACH ROW SET NEW.a = 1",
                "SELECT 2"
            ]
        );
    }

    /// C9: with `DELIMITER` set, the delimiter decides, blocks or not; a
    /// dump's executable comments are opaque.
    #[test]
    fn a_delimiter_still_decides_and_dumps_are_unchanged() {
        assert_eq!(
            my("DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nSELECT 2;"),
            vec!["CREATE PROCEDURE p() BEGIN SELECT 1; END", "SELECT 2"]
        );
        // The delimiter inside a block still ends the statement.
        assert_eq!(
            my("DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1// SELECT 2; END//"),
            vec!["CREATE PROCEDURE p() BEGIN SELECT 1", "SELECT 2; END"]
        );
        // As mysqldump writes a routine.
        let dump = "DELIMITER ;;\n\
                    /*!50003 CREATE*/ /*!50020 DEFINER=`root`@`%`*/ /*!50003 PROCEDURE `p`()\n\
                    BEGIN\n  SELECT 1;\n  SELECT 2;\nEND */;;\n\
                    DELIMITER ;\n\
                    /*!50003 SET sql_mode = @saved_sql_mode */ ;";
        assert_eq!(
            my(dump),
            vec![
                "/*!50003 CREATE*/ /*!50020 DEFINER=`root`@`%`*/ /*!50003 PROCEDURE `p`()\n\
                 BEGIN\n  SELECT 1;\n  SELECT 2;\nEND */",
                "/*!50003 SET sql_mode = @saved_sql_mode */",
            ]
        );
        // The same comments without DELIMITER: their `;` never counted.
        assert_eq!(
            my("/*!50003 CREATE*/ /*!50003 PROCEDURE p() BEGIN SELECT 1; END */; SELECT 2"),
            vec![
                "/*!50003 CREATE*/ /*!50003 PROCEDURE p() BEGIN SELECT 1; END */",
                "SELECT 2"
            ]
        );
    }

    /// C9: a body still being typed holds the rest of the text: nothing
    /// after it runs on its own, and the server refuses the whole.
    #[test]
    fn an_unfinished_body_holds_the_rest_of_the_text() {
        assert_eq!(
            texts(
                "SELECT 0; CREATE PROCEDURE p() BEGIN SELECT 1; DELETE FROM t; SELECT 3;",
                LexRules::MYSQL
            ),
            vec![
                "SELECT 0",
                "CREATE PROCEDURE p() BEGIN SELECT 1; DELETE FROM t; SELECT 3;"
            ]
        );
        assert_eq!(
            texts(
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT 2",
                LexRules::POSTGRES
            ),
            vec!["CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT 2"]
        );
        // A runaway block stays linear.
        let source = format!(
            "CREATE PROCEDURE p() BEGIN\n{}",
            "select case when a then 1 end;\n".repeat(20_000)
        );
        let started = std::time::Instant::now();
        let statements = split_statements(&source, LexRules::MYSQL);
        let elapsed = started.elapsed();
        assert_eq!(statements.len(), 1);
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "a 20,000-line body took {elapsed:?}"
        );
    }

    /// C9: "run statement at cursor" inside a body runs the whole `CREATE`.
    #[test]
    fn statement_at_cursor_inside_a_body() {
        for (source, rules) in [
            (
                "SELECT 0;\nCREATE FUNCTION f() RETURNS int LANGUAGE sql\nBEGIN ATOMIC\n  SELECT 1;\n  SELECT 2;\nEND;\nSELECT 3;",
                LexRules::POSTGRES,
            ),
            (
                "SELECT 0;\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND;\nSELECT 3;",
                LexRules::MYSQL,
            ),
        ] {
            let statements = split_statements(source, rules);
            let at = |cursor: usize| statement_at(&statements, cursor).map(|s| s.text(source));
            let create =
                &source[source.find("CREATE").unwrap()..source.find(";\nSELECT 3").unwrap()];
            assert_eq!(at(source.find("SELECT 2").unwrap() + 3), Some(create));
            assert_eq!(at(source.find("SELECT 1").unwrap()), Some(create));
            assert_eq!(at(source.find("END").unwrap() + 1), Some(create));
            assert_eq!(at(source.len()), Some("SELECT 3"));
            assert_eq!(at(2), Some("SELECT 0"));
        }
    }

    #[test]
    fn a_long_script_splits_in_linear_time() {
        let source = "select 1;\n".repeat(20_000);
        let started = std::time::Instant::now();
        let statements = split_statements(&source, LexRules::MYSQL);
        let elapsed = started.elapsed();
        assert_eq!(statements.len(), 20_000);
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "20,000 statements took {elapsed:?}"
        );
    }

    #[test]
    fn ranges_index_the_original_text() {
        let source = "  select 1 ;\n\tselect é ; ";
        let statements = split_statements(source, LexRules::POSTGRES);
        assert_eq!(&source[statements[0].range.clone()], "select 1");
        assert_eq!(&source[statements[1].range.clone()], "select é");
    }

    #[test]
    fn statement_at_cursor() {
        let source = "select 1;  \nselect 2;\n\n\nselect 3";
        let statements = split_statements(source, LexRules::POSTGRES);
        let at = |cursor: usize| statement_at(&statements, cursor).map(|s| s.text(source));

        assert_eq!(at(0), Some("select 1"));
        assert_eq!(at(4), Some("select 1"));
        // Just after the semicolon, and in the trailing spaces of that line.
        assert_eq!(at(9), Some("select 1"));
        assert_eq!(at(11), Some("select 1"));
        // Start of the next line belongs to the next statement.
        assert_eq!(at(12), Some("select 2"));
        // On a blank line between statements: the one that follows.
        assert_eq!(at(source.find("\n\n\n").unwrap() + 2), Some("select 3"));
        // Past the end: the last one.
        assert_eq!(at(source.len()), Some("select 3"));
        assert_eq!(statement_at(&[], 0), None);
    }

    /// K29: a SQLite trigger's body stays in its statement; a bare BEGIN
    /// is a transaction. Fails with `begin_blocks` off for SQLite.
    #[test]
    fn sqlite_trigger_bodies_stay_whole() {
        let script = "BEGIN;\nCREATE TRIGGER t AFTER INSERT ON a BEGIN\n  UPDATE a SET x = 1;\n  \
                      DELETE FROM b;\nEND;\nCOMMIT;";
        assert_eq!(
            texts(script, LexRules::SQLITE),
            [
                "BEGIN",
                "CREATE TRIGGER t AFTER INSERT ON a BEGIN\n  UPDATE a SET x = 1;\n  DELETE FROM b;\nEND",
                "COMMIT",
            ]
        );
    }

    /// K89 (D-155): an Oracle script as SQL*Plus reads it. A PL/SQL unit
    /// (block, routine, package, trigger, type, `WITH FUNCTION`) runs to its
    /// `/` line with its last `;`; a plain statement ends at `;` or at a `/`
    /// line; a `/` line is never sent, nor run twice. Fails with
    /// `plsql_blocks` off.
    #[test]
    fn oracle_plsql_units_run_to_their_slash_line() {
        let ora = LexRules::ORACLE;
        let script = "SELECT 1 FROM dual;\n\
                      BEGIN\n  DELETE FROM t;\n  COMMIT;\nEND;\n/\n\
                      DECLARE x NUMBER := 1;\nBEGIN NULL; END;\n/\n\
                      CREATE OR REPLACE EDITIONABLE PACKAGE BODY p AS\n  \
                      PROCEDURE a IS BEGIN NULL; END;\nEND p;\n/\n\
                      CREATE TYPE pt AS OBJECT (a NUMBER);\n/\n\
                      CREATE OR REPLACE TRIGGER g BEFORE INSERT ON t FOR EACH ROW\n\
                      BEGIN :NEW.a := 1; END;\n  /  \n\
                      WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END;\nSELECT f FROM dual\n/\n\
                      <<l>> BEGIN NULL; END;\n/\n\
                      SELECT 2 FROM dual\n/\n/\n\
                      UPDATE t SET a = 1 WHERE b = '/\n';\n\
                      CREATE TABLE t2 (a NUMBER);\n\
                      SELECT 10\n/ 2 FROM dual;";
        assert_eq!(
            texts(script, ora),
            [
                "SELECT 1 FROM dual",
                "BEGIN\n  DELETE FROM t;\n  COMMIT;\nEND;",
                "DECLARE x NUMBER := 1;\nBEGIN NULL; END;",
                "CREATE OR REPLACE EDITIONABLE PACKAGE BODY p AS\n  PROCEDURE a IS BEGIN NULL; END;\nEND p;",
                "CREATE TYPE pt AS OBJECT (a NUMBER);",
                "CREATE OR REPLACE TRIGGER g BEFORE INSERT ON t FOR EACH ROW\nBEGIN :NEW.a := 1; END;",
                "WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN 1; END;\nSELECT f FROM dual",
                "<<l>> BEGIN NULL; END;",
                "SELECT 2 FROM dual",
                "UPDATE t SET a = 1 WHERE b = '/\n'",
                "CREATE TABLE t2 (a NUMBER)",
                "SELECT 10\n/ 2 FROM dual",
            ]
        );
        // A unit with no `/` line holds the rest of the text, as SQL*Plus
        // waits for one: the server then refuses it whole.
        assert_eq!(
            texts("BEGIN NULL; END;\nSELECT 1 FROM dual;", ora),
            ["BEGIN NULL; END;\nSELECT 1 FROM dual;"]
        );
        // A `/` inside a comment or with a comment after it is no `/` line.
        assert_eq!(
            texts(
                "BEGIN NULL; END;\n/ -- run\n/* \n/\n */ SELECT 1 FROM dual",
                ora
            )
            .len(),
            1
        );
        assert!(is_plsql_unit("  begin null; end;", ora));
        assert!(is_plsql_unit(
            "create or replace function f return number is",
            ora
        ));
        assert!(!is_plsql_unit("create table t (a number)", ora));
        assert!(!is_plsql_unit(
            "with x as (select 1 from dual) select * from x",
            ora
        ));
        // Elsewhere a `/` line is a division.
        assert_eq!(
            texts("select 10\n/\n2;", LexRules::POSTGRES),
            ["select 10\n/\n2"]
        );
    }
}
