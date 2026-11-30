//! A tolerant SQL lexer.
//!
//! It only needs to know where strings, quoted identifiers, comments,
//! parameters and separators are, for whatever the user is typing: it never
//! fails, and an unterminated string or comment simply runs to the end of
//! the text. Every token carries its byte range in the source.

use std::ops::Range;

/// Lexical rules that differ between engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LexRules {
    /// `$tag$ ... $tag$` strings and `$1` parameters (PostgreSQL).
    pub dollar_quotes: bool,
    /// Backslash escapes inside every quoted string (MySQL). When off, only
    /// `E'...'` strings have them.
    pub backslash_escapes: bool,
    /// `#` starts a line comment (MySQL).
    pub hash_comments: bool,
    /// A carriage return ends a `--` comment, as a line feed does
    /// (PostgreSQL); elsewhere only a line feed does.
    pub return_ends_comments: bool,
    /// `/* /* */ */` nests (PostgreSQL).
    pub nested_comments: bool,
    /// `` `name` `` quotes an identifier (MySQL).
    pub backtick_identifiers: bool,
    /// `"text"` is a string rather than an identifier (MySQL default).
    pub double_quoted_strings: bool,
    /// `?` is a positional parameter (MySQL); elsewhere it is an operator.
    pub question_parameters: bool,
    /// The client-side `DELIMITER` command changes the statement separator (MySQL).
    pub delimiter_command: bool,
    /// A routine's or trigger's body is a `BEGIN … END` block whose `;`
    /// stay inside the statement (MySQL, SQLite triggers); otherwise only
    /// PostgreSQL's `BEGIN ATOMIC` is one.
    pub begin_blocks: bool,
    /// MySQL and MariaDB: a comment the server may skip (`/*!50000 …`,
    /// `/*M! …`, `/*m! …`) is run, so read as code to its end. When off, it
    /// is skipped, and ends at its first `*/` as a plain comment does
    /// ([`LexRules::readings`] has both). `/*! …` with no version always
    /// runs.
    pub versioned_comments_run: bool,
    /// `[name]` quotes an identifier, `]]` standing for `]` (T-SQL).
    pub bracket_identifiers: bool,
    /// `N'…'` is one string, of national characters (T-SQL); elsewhere the
    /// `N` is a word before a string.
    pub national_strings: bool,
    /// T-SQL batches (DBeaver's `TransactSQLBatchDelimiterRule`): a line
    /// holding only `GO`, optionally a count and a `--` comment, ends a
    /// batch, and `;` stays inside a `BEGIN … END` or `CASE … END` and inside
    /// a routine or view definition, whose body runs to the end of its batch.
    pub go_batches: bool,
    /// SQL Server's token boundaries (review of K88, D-156): every control
    /// character and [`TSQL_SPACES`] separate tokens, a character above ASCII
    /// belongs to a name only when it is a letter or a digit (a currency sign
    /// starts money: `€1`), and a number ends at its first letter but an
    /// exponent's `e` (`1INTO` is `1 INTO`, `0xDELETE` is `0xDE LETE`).
    pub tsql_tokens: bool,
    /// Oracle's alternative quotes: `q'[…]'` with any delimiter (`[]`, `{}`,
    /// `<>` and `()` in pairs, any other character closing itself), after
    /// `n` or `u` too (`nq'…'`), and the `n'…'` and `u'…'` strings.
    pub q_quotes: bool,
    /// Oracle scripts (SQL*Plus's rule): a PL/SQL unit (an anonymous block,
    /// a `CREATE` of a procedure, function, package, trigger or type, a
    /// query `WITH FUNCTION`) runs to a line holding only `/`, its `;` kept;
    /// a `/` line also ends a plain statement.
    pub plsql_blocks: bool,
    /// Oracle's token boundaries (K89, D-155), as Oracle Free 23.26 reads
    /// them: [`ORACLE_SPACES`] separate tokens, a name takes `$` and `#`, a
    /// number ends as the server's does (`1d`, `1.e5f`), `’` opens a string
    /// and `”` a name, the characters of [`ORACLE_PUNCTUATION`] stand for
    /// ASCII ones, and a `--` comment ends at any of [`ORACLE_LINE_ENDS`].
    pub oracle_tokens: bool,
}

impl LexRules {
    /// PostgreSQL.
    pub const POSTGRES: Self = Self {
        dollar_quotes: true,
        backslash_escapes: false,
        hash_comments: false,
        return_ends_comments: true,
        nested_comments: true,
        backtick_identifiers: false,
        double_quoted_strings: false,
        question_parameters: false,
        delimiter_command: false,
        begin_blocks: false,
        versioned_comments_run: false,
        bracket_identifiers: false,
        national_strings: false,
        go_batches: false,
        tsql_tokens: false,
        q_quotes: false,
        plsql_blocks: false,
        oracle_tokens: false,
    };

    /// MySQL and MariaDB.
    pub const MYSQL: Self = Self {
        dollar_quotes: false,
        backslash_escapes: true,
        hash_comments: true,
        return_ends_comments: false,
        nested_comments: false,
        backtick_identifiers: true,
        double_quoted_strings: true,
        question_parameters: true,
        delimiter_command: true,
        begin_blocks: true,
        versioned_comments_run: true,
        bracket_identifiers: false,
        national_strings: false,
        go_batches: false,
        tsql_tokens: false,
        q_quotes: false,
        plsql_blocks: false,
        oracle_tokens: false,
    };

    /// SQLite: `"name"` and `` `name` `` quote names, strings have no
    /// backslash escapes, `?` is a parameter.
    pub const SQLITE: Self = Self {
        dollar_quotes: false,
        backslash_escapes: false,
        hash_comments: false,
        return_ends_comments: false,
        nested_comments: false,
        backtick_identifiers: true,
        double_quoted_strings: false,
        question_parameters: true,
        delimiter_command: false,
        begin_blocks: true,
        versioned_comments_run: false,
        bracket_identifiers: false,
        national_strings: false,
        go_batches: false,
        tsql_tokens: false,
        q_quotes: false,
        plsql_blocks: false,
        oracle_tokens: false,
    };

    /// SQL Server (T-SQL): `[name]` and `"name"` quote names (`"…"` is a
    /// string when the session sets `QUOTED_IDENTIFIER OFF`: see
    /// [`LexRules::readings`]), `N'…'` strings, no backslash escapes, block
    /// comments nest, a `--` comment ends at a carriage return too (read so
    /// by SQL Server 2022: `SELECT 1 -- c\r, 2` gives two columns), `GO`
    /// ends a batch.
    pub const MSSQL: Self = Self {
        dollar_quotes: false,
        backslash_escapes: false,
        hash_comments: false,
        return_ends_comments: true,
        nested_comments: true,
        backtick_identifiers: false,
        double_quoted_strings: false,
        question_parameters: false,
        delimiter_command: false,
        begin_blocks: false,
        versioned_comments_run: false,
        bracket_identifiers: true,
        national_strings: true,
        go_batches: true,
        tsql_tokens: true,
        q_quotes: false,
        plsql_blocks: false,
        oracle_tokens: false,
    };

    /// Oracle (SQL and PL/SQL): `"name"`, `'…'` without backslash escapes,
    /// `n'…'`, `u'…'` and `q'[…]'` strings, block comments that do not nest,
    /// PL/SQL units to their `/` line, and the token boundaries the server
    /// has ([`LexRules::oracle_tokens`]). One reading: no session setting
    /// changes where Oracle's strings end.
    pub const ORACLE: Self = Self {
        dollar_quotes: false,
        backslash_escapes: false,
        hash_comments: false,
        return_ends_comments: false,
        nested_comments: false,
        backtick_identifiers: false,
        double_quoted_strings: false,
        question_parameters: false,
        delimiter_command: false,
        begin_blocks: false,
        versioned_comments_run: false,
        bracket_identifiers: false,
        national_strings: false,
        go_batches: false,
        tsql_tokens: false,
        q_quotes: true,
        plsql_blocks: true,
        oracle_tokens: true,
    };

    /// Every way a server of these rules may read a text, these rules
    /// first. A session's settings change where its strings end (MySQL's
    /// `NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES`, PostgreSQL's
    /// `standard_conforming_strings = off`), and Kerno cannot always know
    /// them (a server's own default, a setting changed by a function): a
    /// statement is as dangerous as its most dangerous reading (K86).
    pub fn readings(self) -> Vec<LexRules> {
        let escapes = LexRules {
            backslash_escapes: !self.backslash_escapes,
            ..self
        };
        let mut all = vec![self];
        if self.hash_comments {
            // MySQL and MariaDB: both escape rules, `"…"` a string or a name.
            let names = |rules: LexRules| LexRules {
                double_quoted_strings: false,
                ..rules
            };
            all.extend([escapes, names(self), names(escapes)]);
            // A versioned comment run by one server is skipped by another.
            let skipped: Vec<LexRules> = (all.iter())
                .map(|rules| LexRules {
                    versioned_comments_run: !rules.versioned_comments_run,
                    ..*rules
                })
                .collect();
            all.extend(skipped);
        } else if self.dollar_quotes {
            // PostgreSQL: backslashes escape in every string when off.
            all.push(LexRules {
                backslash_escapes: true,
                ..self
            });
        } else if self.go_batches {
            // T-SQL: `"…"` a name (`QUOTED_IDENTIFIER ON`, the drivers'
            // default) or a string (`OFF`).
            all.push(LexRules {
                double_quoted_strings: !self.double_quoted_strings,
                ..self
            });
        }
        let mut unique = Vec::new();
        for rules in all {
            if !unique.contains(&rules) {
                unique.push(rules);
            }
        }
        unique
    }

    /// The rules an engine starts from, before a session says more (MySQL's
    /// `NO_BACKSLASH_ESCAPES`): for text written while no session is open.
    pub fn of(engine: crate::config::Engine) -> Self {
        use crate::config::Engine;
        match engine {
            Engine::Postgres => Self::POSTGRES,
            Engine::MySql | Engine::MariaDb => Self::MYSQL,
            Engine::Sqlite => Self::SQLITE,
            Engine::SqlServer => Self::MSSQL,
            Engine::Oracle => Self::ORACLE,
            // Redis reads no SQL: no surface of its lexes a text with these.
            Engine::Redis => Self::POSTGRES,
        }
    }
}

/// What a token is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Spaces, tabs, newlines.
    Whitespace,
    /// `-- ...` or `# ...` up to the end of the line.
    LineComment,
    /// `/* ... */`.
    BlockComment,
    /// A quoted string, including dollar-quoted ones.
    String,
    /// A quoted identifier.
    QuotedIdent,
    /// A keyword or bare identifier.
    Word,
    /// A numeric literal.
    Number,
    /// `:name`.
    NamedParam,
    /// `$1` or `?`.
    PositionalParam,
    /// `;`.
    Semicolon,
    /// Any other character or operator.
    Punct,
}

impl TokenKind {
    /// Whitespace and comments carry no SQL meaning.
    pub fn is_trivia(self) -> bool {
        matches!(
            self,
            Self::Whitespace | Self::LineComment | Self::BlockComment
        )
    }
}

/// A token and where it is in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// What the token is.
    pub kind: TokenKind,
    /// Byte range in the source text.
    pub range: Range<usize>,
}

/// Splits `source` into tokens that cover it entirely, in order.
pub fn lex(source: &str, rules: LexRules) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let start = pos;
        let kind = next_token(source, &mut pos, rules);
        debug_assert!(pos > start);
        tokens.push(Token {
            kind,
            range: start..pos,
        });
    }
    tokens
}

/// A space to every server: ASCII whitespace and the vertical tab, which
/// PostgreSQL and MySQL both skip between tokens.
fn is_space(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == 0x0b
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_word_part(byte: u8) -> bool {
    is_word_start(byte) || byte.is_ascii_digit() || byte == b'$'
}

/// What SQL Server 2022 skips between tokens above ASCII, besides every
/// control character: `SELECT 1 AS a<c>SELECT 2` is two statements for
/// exactly these code points of every plane (scanned on the server in
/// the review of K88, D-156).
pub const TSQL_SPACES: [char; 20] = [
    '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}',
    '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200a}', '\u{200b}', '\u{2028}',
    '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
];

fn is_tsql_space(c: char) -> bool {
    ('\u{0}'..=' ').contains(&c) || TSQL_SPACES.contains(&c)
}

/// A character of a T-SQL name after its first: ASCII letters, digits, `_`
/// and `$`, and the letters and digits of every script.
fn is_tsql_word_part(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$' || (!c.is_ascii() && c.is_alphanumeric())
}

/// The end of the run of characters from `from` that `keep` takes.
fn scan_chars(source: &str, from: usize, keep: impl Fn(char) -> bool) -> usize {
    source[from..]
        .char_indices()
        .find(|&(_, c)| !keep(c))
        .map_or(source.len(), |(at, _)| from + at)
}

/// The end of a T-SQL number at `start` (a digit), as SQL Server 2022
/// reads it: `0x` and hexadecimal digits, or digits, a `.` and digits, then
/// `e` or `E`, a sign and digits, each part possibly empty (`1e+INTO` is
/// `1e+` then `INTO`).
fn scan_tsql_number(bytes: &[u8], start: usize) -> usize {
    let digits = |from: usize, hex: bool| {
        let mut end = from;
        while bytes.get(end).is_some_and(|b| match hex {
            true => b.is_ascii_hexdigit(),
            false => b.is_ascii_digit(),
        }) {
            end += 1;
        }
        end
    };
    if bytes[start] == b'0' && matches!(bytes.get(start + 1), Some(b'x' | b'X')) {
        return digits(start + 2, true);
    }
    let mut end = digits(start, false);
    if bytes.get(end) == Some(&b'.') {
        end = digits(end + 1, false);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        end += 1;
        if matches!(bytes.get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        end = digits(end, false);
    }
    end
}

/// What Oracle skips between tokens: `SELECT 1 a<c>FROM dual` reads the
/// alias `a` for exactly these code points of every plane (NUL among them),
/// scanned on Oracle Free 23.26 with `DBMS_SQL.PARSE` (K89, D-155).
pub const ORACLE_SPACES: [char; 8] = ['\u{0}', '\t', '\n', '\u{b}', '\u{c}', '\r', ' ', '\u{3000}'];

/// What ends an Oracle `--` comment, scanned the same way (`SELECT 1 a
/// FROM --x<c>dual`): the line feed alone, not a carriage return.
pub const ORACLE_LINE_ENDS: [char; 1] = ['\n'];

/// The characters above ASCII that Oracle's SQL reads as ASCII signs (the
/// fullwidth forms), with what each stands for: scanned the same way, each
/// compared with every ASCII sign in twenty statements, then each one in
/// its own statements (`sys．dual`, `（1)`, `1 ＜＞ 2`, `：x` a bind). In
/// comments only the first sign is read so: `／*` and `－-` open one,
/// `/＊`, `－－` and `＊/` do nothing (K89, D-155). `＇` and `＂` quote
/// nothing; the other fullwidth characters are invalid to Oracle.
pub const ORACLE_PUNCTUATION: [(char, &str); 22] = [
    ('\u{ff01}', "!"),
    ('\u{ff06}', "&"),
    ('\u{ff08}', "("),
    ('\u{ff09}', ")"),
    ('\u{ff0a}', "*"),
    ('\u{ff0b}', "+"),
    ('\u{ff0c}', ","),
    ('\u{ff0d}', "-"),
    ('\u{ff0e}', "."),
    ('\u{ff0f}', "/"),
    ('\u{ff1a}', ":"),
    ('\u{ff1b}', ";"),
    ('\u{ff1c}', "<"),
    ('\u{ff1d}', "="),
    ('\u{ff1e}', ">"),
    ('\u{ff20}', "@"),
    ('\u{ff3b}', "["),
    ('\u{ff3d}', "]"),
    ('\u{ff3e}', "^"),
    ('\u{ff5b}', "{"),
    ('\u{ff5c}', "|"),
    ('\u{ff5d}', "}"),
];

/// The ASCII sign an Oracle character stands for, itself when it is one.
pub fn oracle_ascii(c: char) -> Option<&'static str> {
    ORACLE_PUNCTUATION
        .iter()
        .find(|(wide, _)| *wide == c)
        .map(|(_, ascii)| *ascii)
}

/// A character of an Oracle name after its first: letters and digits,
/// `_`, `$` and `#`, and every character above ASCII that is not a space or
/// a sign to Oracle. Oracle takes fewer of them (a symbol is an invalid
/// character to it, and the statement fails); never more, so no word Oracle
/// reads as part of a name is a keyword to Kerno.
fn is_oracle_word_part(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '_' | '$' | '#')
        || (!c.is_ascii()
            && !ORACLE_SPACES.contains(&c)
            && !matches!(c, '\u{2019}' | '\u{201d}')
            && oracle_ascii(c).is_none())
}

/// The end of an Oracle number at `start` (a digit, or a `.` before one),
/// as the server reads it: digits, a `.` and digits, an exponent only when
/// digits follow its `e` (and sign), then one `d` or `f` (BINARY_DOUBLE,
/// BINARY_FLOAT): `1e` is `1` then `e`, `1dd` is `1d` then `d`, `1FROM` is
/// `1F` then `ROM`.
fn scan_oracle_number(bytes: &[u8], start: usize) -> usize {
    let digits = |from: usize| {
        let mut end = from;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        end
    };
    let mut end = digits(start);
    if bytes.get(end) == Some(&b'.') {
        end = digits(end + 1);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        if bytes.get(end + 1 + sign).is_some_and(u8::is_ascii_digit) {
            end = digits(end + 1 + sign);
        }
    }
    if matches!(bytes.get(end), Some(b'd' | b'D' | b'f' | b'F')) {
        end += 1;
    }
    end
}

/// The end of Oracle's alternative quote whose `'` is at `quote`: the
/// character after it opens, its pair (`]`, `}`, `>`, `)`) or itself
/// closes when a `'` follows. `None` when the opener cannot be one (a space
/// or a line end: the server refuses the text).
fn scan_q_quote(source: &str, quote: usize) -> Option<usize> {
    let open = source[quote + 1..].chars().next()?;
    // Oracle refuses these three, and takes any other (a carriage return,
    // a NUL, `　`, `'` itself: verified).
    if matches!(open, ' ' | '\t' | '\n') {
        return None;
    }
    let close = match open {
        '[' => ']',
        '{' => '}',
        '<' => '>',
        '(' => ')',
        other => other,
    };
    let body = quote + 1 + open.len_utf8();
    let mut ending = [0u8; 4];
    let ending = close.encode_utf8(&mut ending).to_string() + "'";
    Some(
        source[body..]
            .find(&ending)
            .map_or(source.len(), |at| body + at + ending.len()),
    )
}

/// Advances `pos` past one token and returns its kind.
fn next_token(source: &str, pos: &mut usize, rules: LexRules) -> TokenKind {
    let bytes = source.as_bytes();
    let start = *pos;
    let byte = bytes[start];
    let peek = |offset: usize| bytes.get(start + offset).copied();

    if rules.oracle_tokens {
        let c = source[start..].chars().next().unwrap_or_default();
        if ORACLE_SPACES.contains(&c) {
            *pos = scan_chars(source, start, |c| ORACLE_SPACES.contains(&c));
            return TokenKind::Whitespace;
        }
        // `’` opens a string that only `'` closes, `”` a name that only `"`
        // closes: the server reads them so, and neither closes anything.
        if c == '\u{2019}' || c == '\u{201d}' {
            let last = start + c.len_utf8() - 1;
            let (quote, kind) = match c {
                '\u{2019}' => (b'\'', TokenKind::String),
                _ => (b'"', TokenKind::QuotedIdent),
            };
            *pos = scan_quoted(bytes, last, quote, false);
            return kind;
        }
        // `/*` or `／*` opens a block comment, which only `*/` ends; `--`
        // or `－-` a line comment, which only a line feed ends.
        let after = start + c.len_utf8();
        if matches!(c, '/' | '\u{ff0f}') && bytes.get(after) == Some(&b'*') {
            *pos = scan_block_comment(bytes, after - 1, false);
            return TokenKind::BlockComment;
        }
        if matches!(c, '-' | '\u{ff0d}') && bytes.get(after) == Some(&b'-') {
            *pos = scan_chars(source, start, |c| !ORACLE_LINE_ENDS.contains(&c));
            return TokenKind::LineComment;
        }
        if let Some(ascii) = oracle_ascii(c) {
            *pos = start + c.len_utf8();
            return match ascii {
                ";" => TokenKind::Semicolon,
                _ => TokenKind::Punct,
            };
        }
        if byte.is_ascii_digit() || (byte == b'.' && peek(1).is_some_and(|b| b.is_ascii_digit())) {
            *pos = scan_oracle_number(bytes, start);
            return TokenKind::Number;
        }
    }
    if rules.tsql_tokens {
        let c = source[start..].chars().next().unwrap_or_default();
        if is_tsql_space(c) {
            *pos = scan_chars(source, start, is_tsql_space);
            return TokenKind::Whitespace;
        }
        if byte.is_ascii_digit() {
            *pos = scan_tsql_number(bytes, start);
            return TokenKind::Number;
        }
        // Above ASCII only a letter or a digit is a name's (`€` is money's).
        if !c.is_ascii() && !c.is_alphanumeric() {
            *pos = start + c.len_utf8();
            return TokenKind::Punct;
        }
    }
    if is_space(byte) {
        *pos = scan_while(bytes, start, is_space);
        return TokenKind::Whitespace;
    }
    // `--` starts a comment. MySQL requires a space or a control character
    // after it (a vertical tab, a NUL…: what the server takes), and
    // accepting `--x` as a comment there would hide `a--b` arithmetic. It
    // ends at a line feed; PostgreSQL ends it at a carriage return as well
    // (its scanner's `non_newline` is `[^\n\r]`).
    if byte == b'-' && peek(1) == Some(b'-') {
        let needs_space = rules.hash_comments;
        if !needs_space || peek(2).is_none_or(|b| is_space(b) || b.is_ascii_control()) {
            let ends = |b: u8| b == b'\n' || (rules.return_ends_comments && b == b'\r');
            *pos = scan_while(bytes, start, |b| !ends(b));
            return TokenKind::LineComment;
        }
    }
    if byte == b'#' && rules.hash_comments {
        *pos = scan_while(bytes, start, |b| b != b'\n');
        return TokenKind::LineComment;
    }
    if byte == b'/' && peek(1) == Some(b'*') {
        *pos = match executable_body(bytes, start, rules) {
            Some(body) => scan_executable_comment(source, body, rules),
            None => scan_block_comment(bytes, start, rules.nested_comments),
        };
        return TokenKind::BlockComment;
    }
    if byte == b'\'' {
        *pos = scan_quoted(bytes, start, b'\'', rules.backslash_escapes);
        return TokenKind::String;
    }
    if byte == b'"' {
        *pos = scan_quoted(
            bytes,
            start,
            b'"',
            rules.backslash_escapes && rules.double_quoted_strings,
        );
        return if rules.double_quoted_strings {
            TokenKind::String
        } else {
            TokenKind::QuotedIdent
        };
    }
    if byte == b'[' && rules.bracket_identifiers {
        *pos = scan_quoted(bytes, start, b']', false);
        return TokenKind::QuotedIdent;
    }
    if byte == b'`' && rules.backtick_identifiers {
        *pos = scan_quoted(bytes, start, b'`', false);
        return TokenKind::QuotedIdent;
    }
    if byte == b'$' && rules.dollar_quotes {
        if peek(1).is_some_and(|b| b.is_ascii_digit()) {
            *pos = scan_while(bytes, start + 1, |b| b.is_ascii_digit());
            return TokenKind::PositionalParam;
        }
        if let Some(end) = scan_dollar_quoted(bytes, start) {
            *pos = end;
            return TokenKind::String;
        }
    }
    if byte == b'?' && rules.question_parameters {
        *pos = start + 1;
        return TokenKind::PositionalParam;
    }
    if byte == b':' {
        // `::` is a cast and `:=` an assignment, not parameters.
        if peek(1) == Some(b':') {
            *pos = start + 2;
            return TokenKind::Punct;
        }
        // T-SQL: `name:` right after its name ends a label, and what follows
        // is the next statement (`l:DELETE FROM t`), not a parameter.
        let label = rules.tsql_tokens
            && source[..start]
                .chars()
                .next_back()
                .is_some_and(is_tsql_word_part);
        if !label && peek(1).is_some_and(is_word_start) {
            *pos = match rules.oracle_tokens {
                // The driver's bind names take `#` too (`:a#b`).
                true => scan_chars(source, start + 1, is_oracle_word_part),
                false => scan_while(bytes, start + 1, is_word_part),
            };
            return TokenKind::NamedParam;
        }
    }
    if byte == b';' {
        *pos = start + 1;
        return TokenKind::Semicolon;
    }
    if byte.is_ascii_digit() {
        let mut end = scan_while(bytes, start, |b| {
            b.is_ascii_alphanumeric() || b == b'.' || b == b'_'
        });
        // The exponent's sign belongs to a decimal number: `1.5e-3` (but
        // `0x1E-3` is a subtraction).
        if let Some((b'e' | b'E', mantissa)) = bytes[start..end].split_last()
            && mantissa
                .iter()
                .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_'))
            && matches!(bytes.get(end), Some(b'+' | b'-'))
            && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
        {
            end = scan_while(bytes, end + 1, |b| b.is_ascii_digit() || b == b'_');
        }
        *pos = end;
        return TokenKind::Number;
    }
    if is_word_start(byte) && rules.oracle_tokens {
        let end = scan_chars(source, start, is_oracle_word_part);
        // Oracle's string prefixes: `n'…'`, `u'…'`, and the alternative
        // quotes `q'…'`, `nq'…'`, `uq'…'` (any case).
        if rules.q_quotes && bytes.get(end) == Some(&b'\'') {
            let prefix = source[start..end].to_ascii_lowercase();
            if matches!(prefix.as_str(), "q" | "nq" | "uq")
                && let Some(close) = scan_q_quote(source, end)
            {
                *pos = close;
                return TokenKind::String;
            }
            if matches!(prefix.as_str(), "n" | "u") {
                *pos = scan_quoted(bytes, end, b'\'', false);
                return TokenKind::String;
            }
        }
        *pos = end;
        return TokenKind::Word;
    }
    if is_word_start(byte) {
        let end = match rules.tsql_tokens {
            true => scan_chars(source, start, is_tsql_word_part),
            false => scan_while(bytes, start, is_word_part),
        };
        // PostgreSQL Unicode escapes: U&'...' strings and U&"..." names.
        if end == start + 1
            && (byte == b'U' || byte == b'u')
            && bytes.get(end) == Some(&b'&')
            && !rules.backslash_escapes
        {
            match bytes.get(end + 1) {
                Some(b'\'') => {
                    *pos = scan_quoted(bytes, end + 1, b'\'', false);
                    return TokenKind::String;
                }
                Some(b'"') if !rules.double_quoted_strings => {
                    *pos = scan_quoted(bytes, end + 1, b'"', false);
                    return TokenKind::QuotedIdent;
                }
                _ => {}
            }
        }
        // T-SQL national strings: N'...'.
        if end == start + 1
            && (byte == b'N' || byte == b'n')
            && rules.national_strings
            && bytes.get(end) == Some(&b'\'')
        {
            *pos = scan_quoted(bytes, end, b'\'', false);
            return TokenKind::String;
        }
        // PostgreSQL escape strings: E'...' has backslash escapes.
        if end == start + 1
            && (byte == b'E' || byte == b'e')
            && bytes.get(end) == Some(&b'\'')
            && !rules.backslash_escapes
        {
            *pos = scan_quoted(bytes, end, b'\'', true);
            return TokenKind::String;
        }
        *pos = end;
        return TokenKind::Word;
    }
    // Any other character, taken whole so multi-byte UTF-8 is never split.
    let width = source[start..].chars().next().map_or(1, char::len_utf8);
    *pos = start + width;
    TokenKind::Punct
}

fn scan_while(bytes: &[u8], from: usize, keep: impl Fn(u8) -> bool) -> usize {
    let mut pos = from;
    while pos < bytes.len() && keep(bytes[pos]) {
        pos += 1;
    }
    // The first byte always belongs to the token.
    pos.max(from + 1).min(bytes.len())
}

/// Scans a quoted run starting at the opening quote. A doubled quote is an
/// escaped quote; with `backslash`, so is a backslash-escaped one.
fn scan_quoted(bytes: &[u8], start: usize, quote: u8, backslash: bool) -> usize {
    let mut pos = start + 1;
    while pos < bytes.len() {
        let byte = bytes[pos];
        if backslash && byte == b'\\' {
            pos += 2;
        } else if byte == quote {
            if bytes.get(pos + 1) == Some(&quote) {
                pos += 2;
            } else {
                return pos + 1;
            }
        } else {
            pos += 1;
        }
    }
    bytes.len()
}

fn scan_block_comment(bytes: &[u8], start: usize, nested: bool) -> usize {
    let mut depth = 1usize;
    let mut pos = start + 2;
    while pos < bytes.len() {
        if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
            depth -= 1;
            pos += 2;
            if depth == 0 {
                return pos;
            }
        } else if nested && bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            depth += 1;
            pos += 2;
        } else {
            pos += 1;
        }
    }
    bytes.len()
}

/// Where the code of a comment the server runs starts, for the `/*` at
/// `start`: after `/*!`, or `/*M!` / `/*m!` (MariaDB's), when these rules
/// run it. `None` for a plain comment.
fn executable_body(bytes: &[u8], start: usize, rules: LexRules) -> Option<usize> {
    if !rules.hash_comments {
        return None;
    }
    let (body, versioned) = match bytes.get(start + 2..start + 4) {
        Some([b'M' | b'm', b'!']) => (start + 4, true),
        _ if bytes.get(start + 2) == Some(&b'!') => (
            start + 3,
            bytes.get(start + 3).is_some_and(u8::is_ascii_digit),
        ),
        _ => return None,
    };
    (!versioned || rules.versioned_comments_run).then_some(body)
}

/// Scans the code of a comment the server runs, from `from`, to the `*/`
/// that ends it: the first one outside the strings, names and comments of
/// that code. MySQL 8.4 and MariaDB 11 read `select 1 /*! , '*/' */` as
/// two columns, the second the text `*/`, and end `/*! , 2 -- x */` only
/// at a `*/` on the next line; a comment they skip (`/*!99999 , 'x*/`)
/// ends at its first `*/` (K86: run with each server's client, and through
/// the driver in `kerno-mysql/tests/read_only.rs`).
fn scan_executable_comment(source: &str, from: usize, rules: LexRules) -> usize {
    let bytes = source.as_bytes();
    let mut pos = from;
    while pos < bytes.len() {
        if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
            return pos + 2;
        }
        next_token(source, &mut pos, rules);
    }
    bytes.len()
}

/// Scans `$tag$ ... $tag$`. Returns `None` when `start` is not the opening
/// of a dollar-quoted string.
fn scan_dollar_quoted(bytes: &[u8], start: usize) -> Option<usize> {
    let mut tag_end = start + 1;
    while tag_end < bytes.len() && is_word_part(bytes[tag_end]) && bytes[tag_end] != b'$' {
        tag_end += 1;
    }
    if bytes.get(tag_end) != Some(&b'$') {
        return None;
    }
    // A tag cannot start with a digit (`$1$` is not a quote opener).
    if bytes.get(start + 1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let delimiter = &bytes[start..=tag_end];
    let body = tag_end + 1;
    let close = bytes[body..]
        .windows(delimiter.len())
        .position(|window| window == delimiter);
    Some(match close {
        Some(offset) => body + offset + delimiter.len(),
        None => bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenKind::*;

    fn kinds(source: &str, rules: LexRules) -> Vec<(TokenKind, &str)> {
        lex(source, rules)
            .into_iter()
            .filter(|token| token.kind != Whitespace)
            .map(|token| (token.kind, &source[token.range]))
            .collect()
    }

    #[test]
    fn tokens_cover_the_source_exactly() {
        let sources = [
            "select 'a''b', \"Id\" from t; -- done\n/* x */ $$ body; $$ é ☃",
            "'unterminated",
            "/* unterminated",
            "$tag$ unterminated",
            "",
            ";;;",
            "\u{1F600}",
        ];
        for rules in [LexRules::POSTGRES, LexRules::MYSQL] {
            for source in sources {
                let tokens = lex(source, rules);
                let mut pos = 0;
                for token in &tokens {
                    assert_eq!(token.range.start, pos, "{source:?}");
                    assert!(source.is_char_boundary(token.range.end), "{source:?}");
                    pos = token.range.end;
                }
                assert_eq!(pos, source.len(), "{source:?}");
            }
        }
    }

    #[test]
    fn strings_keep_semicolons_and_quotes_inside() {
        assert_eq!(
            kinds("select 'a;''b' ; x", LexRules::POSTGRES),
            vec![
                (Word, "select"),
                (String, "'a;''b'"),
                (Semicolon, ";"),
                (Word, "x")
            ]
        );
    }

    #[test]
    fn backslash_escapes_depend_on_the_engine() {
        // PostgreSQL: a backslash is an ordinary character, the string ends
        // at the next quote.
        assert_eq!(
            kinds(r"'a\' ;", LexRules::POSTGRES),
            vec![(String, r"'a\'"), (Semicolon, ";")]
        );
        // ... except in E'' strings.
        assert_eq!(
            kinds(r"E'a\';' ;", LexRules::POSTGRES),
            vec![(String, r"E'a\';'"), (Semicolon, ";")]
        );
        // MySQL: the backslash escapes the quote.
        assert_eq!(
            kinds(r"'a\';' ;", LexRules::MYSQL),
            vec![(String, r"'a\';'"), (Semicolon, ";")]
        );
    }

    #[test]
    fn dollar_quoted_strings_hide_their_body() {
        assert_eq!(
            kinds(
                "do $body$ begin; 'x'; end $body$; select $$a$$",
                LexRules::POSTGRES
            ),
            vec![
                (Word, "do"),
                (String, "$body$ begin; 'x'; end $body$"),
                (Semicolon, ";"),
                (Word, "select"),
                (String, "$$a$$"),
            ]
        );
        // MySQL has no dollar quoting: `$$` is punctuation (and a common
        // custom delimiter).
        assert_eq!(
            kinds("a $$ b", LexRules::MYSQL),
            vec![(Word, "a"), (Punct, "$"), (Punct, "$"), (Word, "b")]
        );
    }

    #[test]
    fn comments_by_engine() {
        assert_eq!(
            kinds("a -- c;\nb /* x /* y */ ; */ c", LexRules::POSTGRES),
            vec![
                (Word, "a"),
                (LineComment, "-- c;"),
                (Word, "b"),
                (BlockComment, "/* x /* y */ ; */"),
                (Word, "c"),
            ]
        );
        assert_eq!(
            kinds("a # c;\nb /* x /* y */ c", LexRules::MYSQL),
            vec![
                (Word, "a"),
                (LineComment, "# c;"),
                (Word, "b"),
                (BlockComment, "/* x /* y */"),
                (Word, "c"),
            ]
        );
        // MySQL: `--` without a following space is arithmetic, not a comment.
        assert_eq!(
            kinds("5--3", LexRules::MYSQL),
            vec![(Number, "5"), (Punct, "-"), (Punct, "-"), (Number, "3")]
        );
        assert_eq!(
            kinds("5--3", LexRules::POSTGRES),
            vec![(Number, "5"), (LineComment, "--3")]
        );
    }

    #[test]
    fn parameters_are_told_apart_from_casts_and_operators() {
        assert_eq!(
            kinds(
                "a = :name and b = $2 and c::int = '1' and d := 3",
                LexRules::POSTGRES
            ),
            vec![
                (Word, "a"),
                (Punct, "="),
                (NamedParam, ":name"),
                (Word, "and"),
                (Word, "b"),
                (Punct, "="),
                (PositionalParam, "$2"),
                (Word, "and"),
                (Word, "c"),
                (Punct, "::"),
                (Word, "int"),
                (Punct, "="),
                (String, "'1'"),
                (Word, "and"),
                (Word, "d"),
                (Punct, ":"),
                (Punct, "="),
                (Number, "3"),
            ]
        );
        // `?` is a parameter on MySQL and a JSON operator on PostgreSQL.
        assert_eq!(kinds("?", LexRules::MYSQL), vec![(PositionalParam, "?")]);
        assert_eq!(kinds("?", LexRules::POSTGRES), vec![(Punct, "?")]);
        // Parameters inside strings and comments are not parameters.
        assert_eq!(
            kinds("':a' -- :b", LexRules::POSTGRES),
            vec![(String, "':a'"), (LineComment, "-- :b")]
        );
    }

    #[test]
    fn exponents_and_unicode_escapes_are_one_token() {
        assert_eq!(
            kinds("1.5e-3 2E+10 0x1E-3 1e", LexRules::POSTGRES),
            vec![
                (Number, "1.5e-3"),
                (Number, "2E+10"),
                (Number, "0x1E"),
                (Punct, "-"),
                (Number, "3"),
                (Number, "1e"),
            ]
        );
        assert_eq!(
            kinds(
                "U&'d\\0061t''a' u&\"n\\0061me\" u & 'x'",
                LexRules::POSTGRES
            ),
            vec![
                (String, "U&'d\\0061t''a'"),
                (QuotedIdent, "u&\"n\\0061me\""),
                (Word, "u"),
                (Punct, "&"),
                (String, "'x'"),
            ]
        );
        // On MySQL `&` is bitwise and.
        assert_eq!(
            kinds("U&'x'", LexRules::MYSQL),
            vec![(Word, "U"), (Punct, "&"), (String, "'x'")]
        );
    }

    #[test]
    fn identifier_quoting_by_engine() {
        assert_eq!(
            kinds("\"a;b\" `c`", LexRules::POSTGRES),
            vec![
                (QuotedIdent, "\"a;b\""),
                (Punct, "`"),
                (Word, "c"),
                (Punct, "`")
            ]
        );
        assert_eq!(
            kinds("\"a;b\" `c;d`", LexRules::MYSQL),
            vec![(String, "\"a;b\""), (QuotedIdent, "`c;d`")]
        );
    }

    /// Where each server ends a `--` comment and what it skips as a space
    /// (K86): PostgreSQL at a line feed or a carriage return, MySQL and
    /// SQLite at a line feed; MySQL starts one at `--` and a control
    /// character; a vertical tab is a space.
    #[test]
    fn comments_end_where_the_server_ends_them() {
        let comment = |sql: &str, rules| {
            lex(sql, rules)
                .into_iter()
                .find(|token| token.kind == TokenKind::LineComment)
                .map(|token| sql[token.range].to_string())
        };
        assert_eq!(
            comment("-- a\rb\nc", LexRules::POSTGRES).as_deref(),
            Some("-- a")
        );
        assert_eq!(
            comment("-- a\rb\nc", LexRules::MYSQL).as_deref(),
            Some("-- a\rb")
        );
        assert_eq!(
            comment("-- a\rb\nc", LexRules::SQLITE).as_deref(),
            Some("-- a\rb")
        );
        assert_eq!(
            comment("1 --\u{b}x\n", LexRules::MYSQL).as_deref(),
            Some("--\u{b}x")
        );
        assert_eq!(
            comment("1 --\u{1}x\n", LexRules::MYSQL).as_deref(),
            Some("--\u{1}x")
        );
        assert_eq!(comment("1--1", LexRules::MYSQL), None);
        let spaced: Vec<TokenKind> = lex("a\u{b}b", LexRules::MYSQL)
            .into_iter()
            .map(|token| token.kind)
            .collect();
        assert_eq!(
            spaced,
            [TokenKind::Word, TokenKind::Whitespace, TokenKind::Word]
        );
    }

    /// A comment MySQL runs is code to its end, as each server reads it
    /// (K86): a `*/` in its strings, names or line comments ends nothing; a
    /// versioned comment the server skips ends at its first `*/`.
    #[test]
    fn a_comment_the_server_runs_ends_where_its_code_ends() {
        let comment = |sql: &str, rules| {
            lex(sql, rules)
                .into_iter()
                .find(|token| token.kind == TokenKind::BlockComment)
                .map(|token| sql[token.range].to_string())
        };
        let my = LexRules::MYSQL;
        let skipped = LexRules {
            versioned_comments_run: false,
            ..my
        };
        for (sql, run, skip) in [
            ("1 /*! , '*/' */ x", "/*! , '*/' */", "/*! , '*/' */"),
            ("1 /*! , \"*/\" */ x", "/*! , \"*/\" */", "/*! , \"*/\" */"),
            ("1 /*! , `*/` */ x", "/*! , `*/` */", "/*! , `*/` */"),
            (
                "1 /*! , 2 -- */\n */ x",
                "/*! , 2 -- */\n */",
                "/*! , 2 -- */\n */",
            ),
            (
                "1 /*! , 2 /* c */ , 3 */ x",
                "/*! , 2 /* c */ , 3 */",
                "/*! , 2 /* c */ , 3 */",
            ),
            (
                "1 /*!50000 , '*/' */ x",
                "/*!50000 , '*/' */",
                "/*!50000 , '*/",
            ),
            ("1 /*M! , '*/' */ x", "/*M! , '*/' */", "/*M! , '*/"),
            ("1 /*m! , '*/' */ x", "/*m! , '*/' */", "/*m! , '*/"),
            ("1 /* , '*/' */ x", "/* , '*/", "/* , '*/"),
            ("1 /*! , 'a*/' , 5", "/*! , 'a*/' , 5", "/*! , 'a*/' , 5"),
        ] {
            assert_eq!(comment(sql, my).as_deref(), Some(run), "{sql:?}");
            assert_eq!(comment(sql, skipped).as_deref(), Some(skip), "{sql:?}");
        }
        // Elsewhere `/*!` is a plain comment.
        assert_eq!(
            comment("1 /*! , '*/' */", LexRules::POSTGRES).as_deref(),
            Some("/*! , '*/")
        );
        // Both ways are among the readings of MySQL's rules.
        assert!(my.readings().contains(&skipped));
        assert_eq!(my.readings().len(), 8);
    }

    #[test]
    fn t_sql_brackets_national_strings_and_nested_comments() {
        let ms = LexRules::MSSQL;
        assert_eq!(
            kinds("select [a]]b ; c], N'it''s; x', \"q\" /* /* */ ; */ x", ms),
            vec![
                (Word, "select"),
                (QuotedIdent, "[a]]b ; c]"),
                (Punct, ","),
                (String, "N'it''s; x'"),
                (Punct, ","),
                (QuotedIdent, "\"q\""),
                (BlockComment, "/* /* */ ; */"),
                (Word, "x"),
            ]
        );
        // Elsewhere a bracket is punctuation and `N` a word before a string.
        assert_eq!(
            kinds("a[1] N'x'", LexRules::POSTGRES),
            vec![
                (Word, "a"),
                (Punct, "["),
                (Number, "1"),
                (Punct, "]"),
                (Word, "N"),
                (String, "'x'"),
            ]
        );
        // SQL Server ends a `--` comment at a carriage return (2022 reads
        // `SELECT 1 -- c\r, 2` as two columns).
        assert_eq!(
            kinds("1 -- c\r, 2", ms),
            vec![
                (Number, "1"),
                (LineComment, "-- c"),
                (Punct, ","),
                (Number, "2")
            ]
        );
        // QUOTED_IDENTIFIER OFF makes `"…"` a string: both are readings.
        let readings = ms.readings();
        assert_eq!(readings.len(), 2);
        assert!(readings.iter().any(|rules| rules.double_quoted_strings));
        assert_eq!(LexRules::of(crate::config::Engine::SqlServer), ms);
    }

    /// Review of K88 (D-156): what SQL Server 2022 skips between tokens and
    /// where it ends a number, scanned on the server (`SELECT 1 AS a<c>SELECT
    /// 2` for every code point of every plane: two statements for exactly
    /// these; `SELECT b = <number>INTO x`: one `SELECT INTO`).
    #[test]
    fn t_sql_spaces_and_numbers_end_where_the_server_ends_them() {
        let ms = LexRules::MSSQL;
        let mut spaces: Vec<char> = (0u8..=0x20).map(char::from).collect();
        spaces.extend(TSQL_SPACES);
        for space in spaces {
            let source = format!("a{space}INTO");
            assert_eq!(
                kinds(&source, ms),
                vec![(Word, "a"), (Word, "INTO")],
                "U+{:04X}",
                u32::from(space)
            );
        }
        for (number, rest) in [
            ("1", "INTO"),
            ("1.5", "INTO"),
            ("1.", "INTO"),
            ("1e", "INTO"),
            ("1E+", "INTO"),
            ("1.5e-3", "INTO"),
            ("1e1", "eINTO"),
            ("0x01", "INTO"),
            ("0x", "INTO"),
            ("0xDE", "LETE"),
            ("0x0", "xINTO"),
            ("1", "_DELETE"),
        ] {
            let source = format!("{number}{rest}");
            assert_eq!(
                kinds(&source, ms),
                vec![(Number, number), (Word, rest)],
                "{source}"
            );
        }
        // A currency sign is money's, a letter of any script a name's.
        assert_eq!(
            kinds("€1INTO é1", ms),
            vec![(Punct, "€"), (Number, "1"), (Word, "INTO"), (Word, "é1")]
        );
        // A label's colon ends the label; elsewhere `:name` is a parameter.
        assert_eq!(
            kinds("l:DELETE = :id", ms),
            vec![
                (Word, "l"),
                (Punct, ":"),
                (Word, "DELETE"),
                (Punct, "="),
                (NamedParam, ":id")
            ]
        );
        // The other engines read as before: a number runs on, a letter of
        // any byte above ASCII is a name's.
        assert_eq!(kinds("1INTO a\u{a0}b", LexRules::POSTGRES).len(), 2);
    }

    /// K89 (D-155): Oracle's tokens, as Oracle Free 23.26 ends them (each
    /// shape asked of the server in `kerno-oracle`'s
    /// `kerno_ends_tokens_where_the_server_does`).
    #[test]
    fn oracle_tokens_end_where_the_server_ends_them() {
        let ora = LexRules::ORACLE;
        for space in ORACLE_SPACES {
            assert_eq!(
                kinds(&format!("a{space}FROM"), ora),
                vec![(Word, "a"), (Word, "FROM")],
                "U+{:04X}",
                u32::from(space)
            );
        }
        // Not spaces: a name's, as every other character above ASCII.
        for other in ['\u{a0}', '\u{2028}', '\u{85}'] {
            assert_eq!(kinds(&format!("a{other}FROM"), ora).len(), 1, "{other:?}");
        }
        for (number, rest) in [
            ("1", "a"),
            ("1d", "FROM"),
            ("1F", "ROM"),
            ("1", "e"),
            ("1", "eFROM"),
            ("1e5", "x"),
            ("1e+5", "x"),
            ("1.e5", "x"),
            ("1.", "a"),
            ("1.5f", "x"),
            (".5d", "x"),
            ("1d", "d"),
            ("1e5", "e5"),
            ("0", "x1"),
        ] {
            let source = format!("{number}{rest}");
            assert_eq!(
                kinds(&source, ora),
                vec![(Number, number), (Word, rest)],
                "{source}"
            );
        }
        // `1e+` is `1` then `e`, `+`.
        assert_eq!(
            kinds("1e+", ora),
            vec![(Number, "1"), (Word, "e"), (Punct, "+")]
        );
        // Names take `$` and `#`; `@` names a database link.
        assert_eq!(
            kinds("a$b a#b t@l é", ora),
            vec![
                (Word, "a$b"),
                (Word, "a#b"),
                (Word, "t"),
                (Punct, "@"),
                (Word, "l"),
                (Word, "é")
            ]
        );
        // The string prefixes and the alternative quotes, any delimiter.
        for quoted in [
            "q'[a]'b]'",
            "q'[a]]'",
            "q'!a'b!'",
            "q'<a>'",
            "Q'(a(b)'",
            "nq'{a}'",
            "Uq'#a#'",
            "q''''",
            "q'\ra\r'",
            "q'\u{3000}x\u{3000}'",
            "q'éaé'",
            "n'a'",
            "U'a'",
            "N'it''s'",
        ] {
            let tokens = kinds(quoted, ora);
            assert_eq!(tokens[0].0, String, "{quoted:?}: {tokens:?}");
        }
        assert_eq!(kinds("q'[a]'b]'", ora)[0], (String, "q'[a]'"));
        assert_eq!(kinds("q''''", ora), vec![(String, "q''''")]);
        // Not a quote: a space, a tab or a line feed after it; `uN'…'`.
        assert_eq!(kinds("q' a '", ora)[0], (Word, "q"));
        assert_eq!(kinds("qq'a'", ora), vec![(Word, "qq"), (String, "'a'")]);
        // `’` opens a string only `'` closes; `”` a name only `"` closes.
        assert_eq!(
            kinds("’x’' , ”a”\" b", ora),
            vec![
                (String, "’x’'"),
                (Punct, ","),
                (QuotedIdent, "”a”\""),
                (Word, "b")
            ]
        );
        assert_eq!(kinds("'l’a'", ora), vec![(String, "'l’a'")]);
        // Comments: a `--` ends at a line feed only; `/*` does not nest;
        // `／*` and `－-` open one, `/＊`, `－－` do not.
        assert_eq!(
            kinds("-- a\rb\nc", ora),
            vec![(LineComment, "-- a\rb"), (Word, "c")]
        );
        assert_eq!(
            kinds("/* /* */ x", ora),
            vec![(BlockComment, "/* /* */"), (Word, "x")]
        );
        assert_eq!(
            kinds("\u{ff0f}* ' */ x", ora)[0],
            (BlockComment, "\u{ff0f}* ' */")
        );
        assert_eq!(
            kinds("\u{ff0d}- ' \nx", ora)[0],
            (LineComment, "\u{ff0d}- ' ")
        );
        assert_eq!(kinds("/\u{ff0a} x", ora)[0], (Punct, "/"));
        assert_eq!(kinds("\u{ff0d}\u{ff0d} x", ora)[0], (Punct, "\u{ff0d}"));
        // Fullwidth signs are signs; `；` ends a statement.
        assert_eq!(
            kinds("（1） ， 2；", ora),
            vec![
                (Punct, "（"),
                (Number, "1"),
                (Punct, "）"),
                (Punct, "，"),
                (Number, "2"),
                (Semicolon, "；")
            ]
        );
        assert_eq!(oracle_ascii('）'), Some(")"));
        assert_eq!(oracle_ascii('＇'), None);
        // A bind takes `#` too.
        assert_eq!(kinds(":a#b", ora), vec![(NamedParam, ":a#b")]);
        assert_eq!(LexRules::of(crate::config::Engine::Oracle), ora);
        assert_eq!(ora.readings(), vec![ora]);
    }

    /// The other engines' tokens did not move with Oracle's rules.
    #[test]
    fn oracle_rules_change_no_other_engine() {
        for rules in [
            LexRules::POSTGRES,
            LexRules::MYSQL,
            LexRules::SQLITE,
            LexRules::MSSQL,
        ] {
            assert!(!rules.q_quotes && !rules.plsql_blocks && !rules.oracle_tokens);
            assert_eq!(kinds("q'[a]'", rules)[0], (Word, "q"));
            assert_eq!(
                kinds("a#b", rules).len(),
                if rules.hash_comments { 2 } else { 3 }
            );
        }
    }
}
