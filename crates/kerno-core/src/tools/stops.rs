//! A script that stops its client before its end (K85, D-151): psql's `\q`
//! and mysql's `quit`, `exit` and `\q` end the client there, with status 0,
//! and what follows never runs. [`super::check_script`] refuses such a
//! script before the run; the same command as the last thing of the file
//! (only blank space and comments after it) is allowed.
//!
//! The scan reads the file as the client does, so that a command written
//! inside a string, a comment, a quoted name, a dollar-quoted body or COPY
//! data is not taken for one: a false refusal of a real backup is worse than
//! the hole it closes. Where the scan cannot follow the client it stops
//! looking for stops (it never refuses on a guess): inside psql's `\if`
//! (the branch may not run), after `standard_conforming_strings` is set to
//! anything but `on`, after a mysql `sql_mode` that names
//! `NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES` or `ANSI`, after a `DELIMITER` too
//! long to keep, or in a dollar quote whose tag is too long to keep. The
//! files a script includes (`\i`, `source`) are not read.
//!
//! What the clients do, run on 2026-11-28 with each script fed on the
//! standard input as Kerno feeds it (psql 12.22, 17.12 and 18.x against
//! PostgreSQL 17; mysql 5.7.44, 8.4.13 and 26.10, and mariadb 15.2 from
//! MariaDB 11.8.9, against MySQL 8.4 and MariaDB 11), against their manuals
//! (`man psql`: "\q or \quit … Quits the psql program", "Parsing for
//! arguments stops at the end of the line, or when another unquoted
//! backslash is found", and the commands whose "entire remainder of the
//! line" is their argument; `man mysql`: "MYSQL CLIENT COMMANDS"):
//!
//! | Written | psql | mysql 5.7, mariadb 15.2 | mysql 8.4 | mysql 26.10, or a sandboxed client |
//! |---|---|---|---|---|
//! | `\q`, `\quit` (psql), `\q` (mysql) outside quotes and comments, even mid-statement or after another command on its line | stops, 0 | stops, 0 | stops, 0 | "Unknown command", 1 |
//! | `quit` / `exit` alone on its line, first in its statement (any case, blanks and earlier comments allowed) | syntax error, 3 | stops, 0 | stops, 0 | syntax error, 1 |
//! | `quit;` (or with the `DELIMITER` in force) | syntax error | syntax error | stops, 0 | syntax error |
//! | the same inside `'…'`, `"…"`, `` `…` ``, `$$…$$`, `--`, `#`, `/* */`, COPY data, a `\if false` branch, the arguments of `\! \h \sf \copy …` | runs on | runs on | runs on | runs on |
//!
//! The scan takes the union: whatever stops one of these clients is a
//! stop, since the others fail at the same place with an error. The
//! commands sandboxed clients refuse are never looked for there:
//! [`super::sql_script_command`] does not ask for the scan.
//!
//! A backslash right after a byte >= 0x80 is not taken for a command: in
//! SJIS, BIG5, GBK, GB18030, UHC and JOHAB it can be a character's second
//! byte.

use crate::test_data::grouped;

/// A command that stops the client before the end of its script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// Its line, from 1.
    pub line: u64,
    /// As written: `\q`, `\quit`, `quit`, `EXIT`…
    pub command: String,
    /// How many lines the file has after the command's line.
    pub lines_after: u64,
}

impl Stop {
    /// What the refusal says, `client` naming the tool (`psql`, `mysql`,
    /// `mariadb`).
    pub fn text(&self, client: &str) -> String {
        let after = match self.lines_after {
            0 => "what follows it on its line would not be run".to_string(),
            1 => "the line after it would not be run".to_string(),
            lines => format!("the {} lines after it would not be run", grouped(lines)),
        };
        format!(
            "line {}: {} stops {client} there; {after}. Remove it, or run the part before it and \
             the part after it as two scripts.",
            grouped(self.line),
            self.command
        )
    }
}

/// A word kept in a fixed buffer (longer ones are `cut`).
#[derive(Clone, Copy)]
struct Word {
    bytes: [u8; 64],
    len: usize,
    cut: bool,
}

impl Word {
    const EMPTY: Self = Self {
        bytes: [0; 64],
        len: 0,
        cut: false,
    };

    fn of(byte: u8) -> Self {
        let mut word = Self::EMPTY;
        word.push(byte);
        word
    }

    fn push(&mut self, byte: u8) {
        match self.bytes.get_mut(self.len) {
            Some(slot) => {
                *slot = byte;
                self.len += 1;
            }
            None => self.cut = true,
        }
    }

    fn get(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Equal to `name` without case (and not cut).
    fn is(&self, name: &str) -> bool {
        !self.cut && self.get().eq_ignore_ascii_case(name.as_bytes())
    }
}

/// psql meta-commands whose argument is the whole rest of their line (the
/// manual), and those that may take it whole (`\g |cmd`, `\o |cmd`,
/// `\w |cmd`): a backslash there starts no command.
const PSQL_WHOLE_LINE: [&str; 17] = [
    "!",
    "copy",
    "ef",
    "ev",
    "h",
    "help",
    "sf",
    "sf+",
    "sv",
    "sv+",
    "unrestrict",
    "g",
    "gx",
    "o",
    "out",
    "w",
    "write",
];

/// Where the scan is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Code,
    /// `'…'`; `escapes`: a backslash escapes the next byte (mysql, psql's
    /// `E'…'`), `escaped`: the last byte was that backslash.
    Single {
        escapes: bool,
        escaped: bool,
    },
    /// `"…"`: a name in psql, a string in mysql.
    Double {
        escapes: bool,
        escaped: bool,
    },
    /// `` `…` `` (mysql).
    Backtick,
    /// psql: after a `$` that may open a dollar quote ([`StopScanner::tag`]
    /// so far).
    DollarTag,
    /// psql: inside `$tag$…$tag$`; how much of the closing tag was seen
    /// after a `$`.
    Dollar {
        seen: Option<usize>,
    },
    LineComment,
    /// `/* … */`, nested in psql; the last byte was `*` or `/`.
    BlockComment {
        depth: u32,
        star: bool,
        slash: bool,
    },
    /// A `-` in code; mysql: `--`, waiting for the byte that makes it a
    /// comment.
    Dash,
    Dash2,
    /// A `/` in code; mysql: `/*`, waiting for `!` or `+` (code).
    Slash,
    SlashStar,
    /// A `\` in code, or in psql's arguments (`in_args`).
    Backslash {
        in_args: bool,
    },
    /// psql: a meta-command's name ([`StopScanner::name`]), from `line`.
    MetaName {
        line: u64,
    },
    /// psql: a meta-command's arguments, to the end of the line or the
    /// next unquoted backslash; `whole`: the rest of the line is the
    /// argument.
    MetaArgs {
        whole: bool,
        quote: Option<u8>,
        escaped: bool,
    },
    /// mysql: after `quit` or `exit` ([`StopScanner::name`]) first in its
    /// statement: a stop if only blanks and delimiters follow on its line.
    QuitTail {
        line: u64,
    },
    /// mysql: the argument of `DELIMITER` or `\d` ([`StopScanner::token`]).
    DelimiterArg {
        quote: Option<u8>,
        done: bool,
    },
    /// psql: COPY data, to a line that is `\.`; `at`: how much of `\.`
    /// (then `\r`) this line holds, `None` once it holds anything else.
    CopyData {
        at: Option<u8>,
    },
}

/// The scan of one script, fed its bytes in order.
pub(super) struct StopScanner {
    psql: bool,
    state: State,
    line: u64,
    prev: u8,
    /// No code yet in this statement.
    at_start: bool,
    /// The word being read, and whether it is its statement's first.
    word: Option<(Word, bool)>,
    /// A dollar quote's tag, a meta-command's or `quit`'s name, a
    /// `DELIMITER`'s argument.
    tag: Word,
    name: Word,
    token: Word,
    /// psql: the statement's first word is COPY, and it names `stdin`.
    copy: bool,
    stdin: bool,
    /// psql: a `\copy` line, and it names `stdin` or `pstdin`.
    meta_copy: bool,
    meta_stdin: bool,
    /// psql: COPY data starts on the next line.
    data_next: bool,
    /// psql: the statement names `standard_conforming_strings`, and `on`
    /// or `true`.
    std_strings: bool,
    std_on: bool,
    paren: u32,
    /// psql: `\if` blocks open.
    ifs: u32,
    /// mysql: the statement names `sql_mode` (its strings are read too).
    sql_mode: bool,
    /// mysql: the statement delimiter, and how much of it was just seen
    /// (those bytes held until it is whole or not).
    delimiter: Word,
    delimited: usize,
    replaying: bool,
    /// The scan cannot follow the client any more: no stop is taken.
    blind: bool,
    /// The first stop, and whether anything that runs follows it.
    found: Option<(u64, String)>,
    after: bool,
}

/// mysql's `sql_mode` values that change how its client reads strings.
const MYSQL_QUOTING_MODES: [&str; 3] = ["no_backslash_escapes", "ansi_quotes", "ansi"];

impl StopScanner {
    pub(super) fn new(psql: bool) -> Self {
        Self {
            psql,
            state: State::Code,
            line: 1,
            prev: b'\n',
            at_start: true,
            word: None,
            tag: Word::EMPTY,
            name: Word::EMPTY,
            token: Word::EMPTY,
            copy: false,
            stdin: false,
            meta_copy: false,
            meta_stdin: false,
            data_next: false,
            std_strings: false,
            std_on: false,
            paren: 0,
            ifs: 0,
            sql_mode: false,
            delimiter: Word::of(b';'),
            delimited: 0,
            replaying: false,
            blind: false,
            found: None,
            after: false,
        }
    }

    /// Feeds the next bytes of the script.
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        let Some(&last) = bytes.last() else {
            return;
        };
        if self.after {
            // Decided: only the lines are counted now.
            self.line += bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
            self.prev = last;
            return;
        }
        for &byte in bytes {
            self.step(byte);
            if byte == b'\n' {
                self.line += 1;
            }
            self.prev = byte;
        }
    }

    /// The end of the script: the stop, if anything that runs follows it.
    pub(super) fn finish(mut self) -> Option<Stop> {
        self.end();
        let (line, command) = self.found.take().filter(|_| self.after)?;
        // The last line ends with the file, newline or not.
        let lines = if self.prev == b'\n' {
            self.line - 1
        } else {
            self.line
        };
        Some(Stop {
            line,
            command,
            lines_after: lines.saturating_sub(line),
        })
    }

    /// A stop at `line`, unless the scan cannot tell or one came first (a
    /// second one never runs, and stops nothing).
    fn stop(&mut self, line: u64, command: String) {
        if !self.blind && self.ifs == 0 && self.found.is_none() {
            self.found = Some((line, command));
        }
    }

    /// Something that runs: after a stop, the refusal.
    fn code(&mut self) {
        self.at_start = false;
        if self.found.is_some() {
            self.after = true;
        }
    }

    fn step(&mut self, byte: u8) {
        // Each state takes the byte, or moves to another state and hands
        // the byte on to it (`continue`).
        loop {
            match self.state {
                State::Code => {
                    if self.code_byte(byte) {
                        continue;
                    }
                }
                State::Single { escapes, escaped } | State::Double { escapes, escaped } => {
                    let single = matches!(self.state, State::Single { .. });
                    let quote = if single { b'\'' } else { b'"' };
                    if !escaped && byte == quote {
                        self.end_string_word();
                        self.state = State::Code;
                        break;
                    }
                    if self.sql_mode {
                        self.string_word(byte);
                    }
                    let escaped = !escaped && escapes && byte == b'\\';
                    self.state = if single {
                        State::Single { escapes, escaped }
                    } else {
                        State::Double { escapes, escaped }
                    };
                }
                State::Backtick => {
                    if byte == b'`' {
                        self.state = State::Code;
                    }
                }
                State::DollarTag => {
                    if byte == b'$' {
                        if self.tag.cut {
                            self.blind = true;
                        }
                        self.state = State::Dollar { seen: None };
                    } else if byte.is_ascii_alphabetic()
                        || byte == b'_'
                        || byte >= 0x80
                        || (byte.is_ascii_digit() && self.tag.len > 0)
                    {
                        self.tag.push(byte);
                    } else {
                        // `$1`, a lone `$`: code.
                        self.state = State::Code;
                        continue;
                    }
                }
                State::Dollar { seen } => {
                    let tag = self.tag.get();
                    let seen = if byte == b'$' {
                        if seen == Some(tag.len()) {
                            self.state = State::Code;
                            break;
                        }
                        Some(0)
                    } else {
                        seen.filter(|at| tag.get(*at) == Some(&byte))
                            .map(|at| at + 1)
                    };
                    self.state = State::Dollar { seen };
                }
                State::LineComment => {
                    if byte == b'\n' {
                        self.state = State::Code;
                        continue;
                    }
                }
                State::BlockComment { depth, star, slash } => {
                    self.state = if star && byte == b'/' {
                        match depth - 1 {
                            0 => State::Code,
                            depth => State::BlockComment {
                                depth,
                                star: false,
                                slash: false,
                            },
                        }
                    } else if slash && byte == b'*' && self.psql {
                        State::BlockComment {
                            depth: depth + 1,
                            star: false,
                            slash: false,
                        }
                    } else {
                        State::BlockComment {
                            depth,
                            star: byte == b'*',
                            slash: byte == b'/',
                        }
                    };
                }
                State::Dash => {
                    if byte == b'-' {
                        self.state = if self.psql {
                            State::LineComment
                        } else {
                            State::Dash2
                        };
                    } else {
                        self.code();
                        self.state = State::Code;
                        continue;
                    }
                }
                State::Dash2 => {
                    // mysql: `--` and a blank or a control byte.
                    if byte <= b' ' {
                        self.state = State::LineComment;
                    } else {
                        self.code();
                        self.state = State::Code;
                    }
                    continue;
                }
                State::Slash => {
                    if byte == b'*' {
                        self.state = if self.psql {
                            State::BlockComment {
                                depth: 1,
                                star: false,
                                slash: false,
                            }
                        } else {
                            State::SlashStar
                        };
                    } else {
                        self.code();
                        self.state = State::Code;
                        continue;
                    }
                }
                State::SlashStar => {
                    if byte == b'!' || byte == b'+' {
                        // `/*!…*/` and `/*+…*/`: code the client and the
                        // server read.
                        self.code();
                        self.state = State::Code;
                    } else {
                        self.state = State::BlockComment {
                            depth: 1,
                            star: false,
                            slash: false,
                        };
                        continue;
                    }
                }
                State::Backslash { in_args } => {
                    if self.backslash(byte, in_args) {
                        continue;
                    }
                }
                State::MetaName { line } => {
                    if byte == b'\\' || super::is_space(byte) {
                        self.end_meta(line);
                        continue;
                    }
                    self.name.push(byte);
                }
                State::MetaArgs {
                    whole,
                    quote,
                    escaped,
                } => {
                    if byte == b'\n' {
                        self.end_command_line();
                        continue;
                    }
                    if self.meta_copy {
                        self.string_word(byte);
                    }
                    if whole {
                        break;
                    }
                    let (mut quote, mut escaped) = (quote, escaped);
                    match quote {
                        Some(_) if escaped => escaped = false,
                        Some(b'\'') if byte == b'\\' => escaped = true,
                        Some(open) if byte == open => quote = None,
                        Some(_) => {}
                        None if matches!(byte, b'\'' | b'"' | b'`') => quote = Some(byte),
                        None if byte == b'\\' => {
                            self.state = State::Backslash { in_args: true };
                            break;
                        }
                        None => {}
                    }
                    self.state = State::MetaArgs {
                        whole,
                        quote,
                        escaped,
                    };
                }
                State::QuitTail { line } => {
                    if byte == b'\n' {
                        let command = String::from_utf8_lossy(self.name.get()).into_owned();
                        self.stop(line, command);
                        self.end_statement();
                        self.state = State::Code;
                        continue;
                    }
                    let blank = matches!(byte, b' ' | b'\t' | b'\r' | b';');
                    if !blank && !self.delimiter.get().contains(&byte) {
                        // An SQL word after all: the server is sent it.
                        self.code();
                        self.state = State::Code;
                        continue;
                    }
                }
                State::DelimiterArg { quote, done } => {
                    if byte == b'\n' {
                        if self.token.cut {
                            self.blind = true;
                        } else if self.token.len > 0 {
                            self.delimiter = self.token;
                        }
                        self.end_statement();
                        self.state = State::Code;
                        continue;
                    }
                    let (mut quote, mut done) = (quote, done);
                    if done {
                    } else if let Some(open) = quote {
                        if byte == open {
                            done = true;
                        } else {
                            self.token.push(byte);
                        }
                    } else if super::is_space(byte) {
                        done = self.token.len > 0;
                    } else if self.token.len == 0 && matches!(byte, b'\'' | b'"' | b'`') {
                        quote = Some(byte);
                    } else {
                        self.token.push(byte);
                    }
                    self.state = State::DelimiterArg { quote, done };
                }
                State::CopyData { at } => {
                    let at = match (at, byte) {
                        (Some(2 | 3), b'\n') => {
                            self.end_statement();
                            self.state = State::Code;
                            break;
                        }
                        (_, b'\n') => Some(0),
                        (Some(0), b'\\') => Some(1),
                        (Some(1), b'.') => Some(2),
                        (Some(2), b'\r') => Some(3),
                        _ => None,
                    };
                    self.state = State::CopyData { at };
                }
            }
            break;
        }
    }

    /// A byte in code; `true` when the state changed and the byte goes to
    /// the new one.
    fn code_byte(&mut self, byte: u8) -> bool {
        if !self.psql && !self.replaying {
            let delimiter = self.delimiter;
            let delimiter = delimiter.get();
            if delimiter.get(self.delimited) == Some(&byte) {
                self.delimited += 1;
                if self.delimited == delimiter.len() {
                    self.delimited = 0;
                    // `quit;` (mysql 8.4): its tail is the rest of the line.
                    if !self.end_word() {
                        self.end_statement();
                    }
                }
                return false;
            }
            if self.delimited > 0 {
                // Not the delimiter after all: its first bytes are code.
                let held = self.delimited;
                self.delimited = 0;
                self.replaying = true;
                for &held in &delimiter[..held] {
                    self.step(held);
                }
                self.replaying = false;
                return true;
            }
        }
        let word_byte = byte.is_ascii_alphanumeric()
            || byte == b'_'
            || byte >= 0x80
            || (self.psql && byte == b'$' && self.word.is_some());
        if word_byte {
            match &mut self.word {
                Some((word, _)) => word.push(byte),
                None => {
                    self.word = Some((Word::of(byte), self.at_start));
                    self.at_start = false;
                }
            }
            return false;
        }
        // psql's escape strings: `E'…'`, the `E` alone.
        let escape_string = self.psql && self.word.is_some_and(|(word, _)| word.is("e"));
        // A word ends here: what it was may change the state.
        if self.end_word() {
            return true;
        }
        match byte {
            b'\n' => {
                if self.data_next {
                    self.data_next = false;
                    self.state = State::CopyData { at: Some(0) };
                }
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => {}
            b'-' => self.state = State::Dash,
            b'/' => self.state = State::Slash,
            b'#' if !self.psql => self.state = State::LineComment,
            b'\\' if self.prev < 0x80 => self.state = State::Backslash { in_args: false },
            b'\'' => {
                self.code();
                self.state = State::Single {
                    escapes: !self.psql || escape_string,
                    escaped: false,
                };
            }
            b'"' => {
                self.code();
                self.state = State::Double {
                    escapes: !self.psql,
                    escaped: false,
                };
            }
            b'`' if !self.psql => {
                self.code();
                self.state = State::Backtick;
            }
            b'$' if self.psql => {
                self.code();
                self.tag = Word::EMPTY;
                self.state = State::DollarTag;
            }
            b'(' => {
                self.code();
                self.paren += 1;
            }
            b')' => {
                self.code();
                self.paren = self.paren.saturating_sub(1);
            }
            b';' if self.psql && self.paren == 0 => self.end_statement(),
            _ => self.code(),
        }
        false
    }

    fn end_statement(&mut self) {
        if self.copy && self.stdin {
            self.data_next = true;
        }
        if self.std_strings && !self.std_on {
            self.blind = true;
        }
        self.at_start = true;
        self.copy = false;
        self.stdin = false;
        self.std_strings = false;
        self.std_on = false;
        self.sql_mode = false;
        self.paren = 0;
    }

    /// Ends the word being read in code; `true` when it moved the state.
    fn end_word(&mut self) -> bool {
        let Some((word, first)) = self.word.take() else {
            return false;
        };
        if self.psql {
            self.code();
            if first && word.is("copy") {
                self.copy = true;
            }
            self.stdin |= word.is("stdin");
            self.std_strings |= word.is("standard_conforming_strings");
            self.std_on |= word.is("on") || word.is("true");
            return false;
        }
        if first && (word.is("quit") || word.is("exit")) {
            self.name = word;
            self.at_start = true;
            self.state = State::QuitTail { line: self.line };
            return true;
        }
        if first && word.is("delimiter") {
            self.start_delimiter();
            return true;
        }
        self.code();
        self.sql_mode |= word.is("sql_mode");
        if self.sql_mode && MYSQL_QUOTING_MODES.iter().any(|mode| word.is(mode)) {
            self.blind = true;
        }
        false
    }

    /// A byte of a string or of `\copy`'s line, read for the words it
    /// holds: mysql's `sql_mode` values, `stdin`.
    fn string_word(&mut self, byte: u8) {
        if byte.is_ascii_alphanumeric() || byte == b'_' {
            match &mut self.word {
                Some((word, _)) => word.push(byte),
                None => self.word = Some((Word::of(byte), false)),
            }
        } else {
            self.end_string_word();
        }
    }

    fn end_string_word(&mut self) {
        let Some((word, _)) = self.word.take() else {
            return;
        };
        if self.psql {
            self.meta_stdin |= word.is("stdin") || word.is("pstdin");
        } else if MYSQL_QUOTING_MODES.iter().any(|mode| word.is(mode)) {
            self.blind = true;
        }
    }

    fn start_delimiter(&mut self) {
        self.token = Word::EMPTY;
        self.state = State::DelimiterArg {
            quote: None,
            done: false,
        };
    }

    /// The byte after a backslash; `true` when it goes to the new state.
    fn backslash(&mut self, byte: u8, in_args: bool) -> bool {
        self.state = State::Code;
        if self.psql {
            match byte {
                // `\\` ends a meta-command's arguments; in SQL it is an
                // invalid command.
                b'\\' if in_args => {}
                // `\;` and `\:` are text.
                b'\\' | b';' | b':' => self.code(),
                byte if super::is_space(byte) => {
                    self.code();
                    return true;
                }
                byte => {
                    self.name = Word::of(byte);
                    self.state = State::MetaName { line: self.line };
                }
            }
            return false;
        }
        match byte {
            b'q' => self.stop(self.line, "\\q".into()),
            b'd' => self.start_delimiter(),
            b'\n' => {
                self.code();
                return true;
            }
            _ => self.code(),
        }
        false
    }

    /// psql: the meta-command [`StopScanner::name`] of `line` was read.
    fn end_meta(&mut self, line: u64) {
        let name = self.name;
        if name.is("q") || name.is("quit") {
            let command = format!("\\{}", String::from_utf8_lossy(name.get()));
            self.stop(line, command);
        } else {
            // After a stop, another command never runs either. It starts
            // no statement.
            let start = self.at_start;
            self.code();
            self.at_start = start;
        }
        if name.is("if") {
            self.ifs += 1;
        } else if name.is("endif") {
            self.ifs = self.ifs.saturating_sub(1);
        } else if name.get().first() == Some(&b'g') && !name.is("getenv") {
            // `\g` and its kin send the statement, as `;` does.
            self.end_statement();
        }
        // `\copy … from stdin` reads its rows from the script.
        self.meta_copy = name.is("copy");
        self.meta_stdin = false;
        let whole = PSQL_WHOLE_LINE.iter().any(|command| name.is(command));
        self.state = State::MetaArgs {
            whole,
            quote: None,
            escaped: false,
        };
    }

    /// psql: the line of a meta-command ended.
    fn end_command_line(&mut self) {
        self.end_string_word();
        if self.meta_copy && self.meta_stdin {
            self.data_next = true;
        }
        self.meta_copy = false;
        self.meta_stdin = false;
        self.state = State::Code;
    }

    /// What the end of the file ends.
    fn end(&mut self) {
        match self.state {
            State::Code => {
                if self.end_word() {
                    self.end();
                }
            }
            State::MetaName { line } => self.end_meta(line),
            State::QuitTail { line } => {
                let command = String::from_utf8_lossy(self.name.get()).into_owned();
                self.stop(line, command);
            }
            State::Dash | State::Dash2 | State::Slash => self.code(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Seen = Option<(u64, String, u64)>;

    /// The stop `text` holds, fed in pieces of `piece` bytes.
    fn scan_in(psql: bool, text: &str, piece: usize) -> Seen {
        let mut scanner = StopScanner::new(psql);
        for part in text.as_bytes().chunks(piece) {
            scanner.feed(part);
        }
        scanner
            .finish()
            .map(|stop| (stop.line, stop.command, stop.lines_after))
    }

    /// The same whole, byte by byte and in 7-byte pieces: where a chunk
    /// ends never changes it.
    fn scan(psql: bool, text: &str) -> Seen {
        let whole = scan_in(psql, text, text.len().max(1));
        assert_eq!(whole, scan_in(psql, text, 1), "{text:?}");
        assert_eq!(whole, scan_in(psql, text, 7), "{text:?}");
        whole
    }

    fn stop(line: u64, command: &str, after: u64) -> Seen {
        Some((line, command.to_string(), after))
    }

    /// Each row is a probe run against the real clients (2026-11-28,
    /// psql 12.22, 17.12 and 18: alike): `Some` where psql stopped there,
    /// "after" not run; `None` where it ran on or failed.
    #[test]
    fn psql_stops_where_psql_stops() {
        let after = "select 'after';\n";
        let cases: Vec<(&str, String, Seen)> = vec![
            (
                "plain",
                format!("select 'before';\n\\q\n{after}"),
                stop(2, "\\q", 1),
            ),
            (
                "long form",
                format!("select 1;\n\\quit\n{after}"),
                stop(2, "\\quit", 1),
            ),
            (
                "mid-statement",
                format!("select 'before'\n\\q\n{after}"),
                stop(2, "\\q", 1),
            ),
            (
                "mid-line",
                format!("select 'before' \\q\n{after}"),
                stop(1, "\\q", 1),
            ),
            (
                "inside parens",
                format!("select ('a'\n\\q\n);\n{after}"),
                stop(2, "\\q", 2),
            ),
            (
                "after \\echo",
                format!("\\echo a \\q\n{after}"),
                stop(1, "\\q", 1),
            ),
            (
                "its arguments",
                format!("select 1;\n\\q now\n{after}"),
                stop(2, "\\q", 1),
            ),
            (
                "a tab, CRLF",
                "select 1;\r\n\\q\t\r\nselect 2;\r\n".into(),
                stop(2, "\\q", 1),
            ),
            (
                "e-string",
                format!("select e'a\\'b' \\q\n{after}"),
                stop(1, "\\q", 1),
            ),
            (
                "after \\endif",
                format!("\\if false\n\\endif\n\\q\n{after}"),
                stop(3, "\\q", 1),
            ),
            (
                "$1 and a$b$",
                format!("select $1, a$b$ \\q\n{after}"),
                stop(1, "\\q", 1),
            ),
            (
                "U&",
                format!("select U&'a\\0041' \\q\n{after}"),
                stop(1, "\\q", 1),
            ),
            (
                "after COPY data",
                format!("copy t from stdin;\n\\q\n\\.\n\\q\n{after}"),
                stop(4, "\\q", 1),
            ),
            ("quit", format!("select 1;\nquit\n{after}"), None),
            ("exit", format!("select 1;\nexit\n{after}"), None),
            ("glued", format!("select 1;\n\\qx\n{after}"), None),
            (
                "with a semicolon",
                format!("select 1;\n\\q;\n{after}"),
                None,
            ),
            ("in a string", format!("select '\\q';\n{after}"), None),
            (
                "in an e-string",
                format!("select E'a\\'b', '\\q';\n{after}"),
                None,
            ),
            ("in a name", format!("select 1 as \"\\q\";\n{after}"), None),
            ("in dashes", format!("-- \\q\n{after}"), None),
            (
                "in nested comments",
                format!("/* a /* \\q */ */ {after}"),
                None,
            ),
            ("in $$", format!("select $$ \\q $$;\n{after}"), None),
            ("in $f$", format!("select $f$ \\q $ $f $f$;\n{after}"), None),
            (
                "in a function",
                format!(
                    "create function f() returns text as $body$\nbegin\n\\q\nend\n$body$;\n{after}"
                ),
                None,
            ),
            ("quoted argument", format!("\\echo a '\\q'\n{after}"), None),
            ("\\h line", format!("\\h select \\q\n{after}"), None),
            ("\\! line", format!("\\! echo \\q\n{after}"), None),
            ("\\sf line", format!("\\sf now \\q\n{after}"), None),
            ("\\if", format!("\\if false\n\\q\n\\endif\n{after}"), None),
            (
                "\\elif",
                format!("\\if false\n\\elif true\n\\q\n\\endif\n{after}"),
                None,
            ),
            (
                "nested \\if",
                format!("\\if true\n\\if false\n\\endif\n\\q\n\\endif\n{after}"),
                None,
            ),
            (
                "COPY data",
                format!("copy t from stdin;\n\\\\q\n\\q\nquit\nexit;\n\\.\n{after}"),
                None,
            ),
            (
                "COPY data, CRLF",
                format!("copy t from stdin;\r\n\\q\r\n\\.\r\n{after}"),
                None,
            ),
            (
                "COPY then SQL on its line",
                format!("copy t from stdin; select 1;\n\\q\n\\.\n{after}"),
                None,
            ),
            (
                "COPY after a comment",
                format!("/* c */ COPY t (a) FROM STDIN (FORMAT text);\n\\q\n\\.\n{after}"),
                None,
            ),
            (
                "COPY sent by \\g",
                format!("copy t from stdin \\g\n\\q\n\\.\n{after}"),
                None,
            ),
            (
                "\\copy data",
                format!("\\copy t from stdin\n\\q\n\\.\n{after}"),
                None,
            ),
            (
                "\\copy from pstdin",
                format!("\\copy t from pstdin with csv\n\\q\n\\.\n{after}"),
                None,
            ),
            ("a set variable", format!("\\set x '\\\\q'\n{after}"), None),
            (
                "std strings off",
                format!("set standard_conforming_strings = off;\nselect 'a\\'b';\n\\q\n{after}"),
                None,
            ),
            (
                "std strings on",
                format!("set standard_conforming_strings = on;\n\\q\n{after}"),
                stop(2, "\\q", 1),
            ),
            (
                "after a multi-byte character",
                format!("select 'x'\u{e9}\\q\n{after}"),
                None,
            ),
        ];
        for (what, text, expected) in cases {
            assert_eq!(scan(true, &text), expected, "{what}: {text:?}");
        }
    }

    /// The same for mysql and mariadb (mysql 5.7.44 and 8.4.13, mariadb
    /// 15.2 of MariaDB 11.8.9): a stop where one of them stopped.
    #[test]
    fn mysql_stops_where_its_clients_stop() {
        let after = "select 'after';\n";
        let cases: Vec<(&str, String, Seen)> = vec![
            (
                "quit",
                format!("select 1;\nquit\n{after}"),
                stop(2, "quit", 1),
            ),
            (
                "exit",
                format!("select 1;\nexit\n{after}"),
                stop(2, "exit", 1),
            ),
            (
                "any case",
                format!("select 1;\nQUIT\n{after}"),
                stop(2, "QUIT", 1),
            ),
            (
                "indented, trailing blanks",
                format!("select 1;\n   Exit \t\r\n{after}"),
                stop(2, "Exit", 1),
            ),
            (
                "after a comment line",
                format!("select 1;\n-- note\nquit\n{after}"),
                stop(3, "quit", 1),
            ),
            (
                "after a comment (8.4)",
                format!("select 1;\n/* c */ quit\n{after}"),
                stop(2, "quit", 1),
            ),
            (
                "quit; (8.4)",
                format!("select 1;\nquit;\n{after}"),
                stop(2, "quit", 1),
            ),
            (
                "quit ; (8.4)",
                format!("select 1;\nquit ;\n{after}"),
                stop(2, "quit", 1),
            ),
            (
                "on a statement's line (8.4)",
                format!("select 1; quit;\n{after}"),
                stop(1, "quit", 1),
            ),
            ("\\q", format!("select 1;\n\\q\n{after}"), stop(2, "\\q", 1)),
            (
                "\\q mid-statement",
                format!("select 1\n\\q\n;\n{after}"),
                stop(2, "\\q", 2),
            ),
            (
                "\\q mid-line",
                format!("select 1 \\q\n{after}"),
                stop(1, "\\q", 1),
            ),
            (
                "\\q;",
                format!("select 1;\n\\q;\n{after}"),
                stop(2, "\\q", 1),
            ),
            (
                "\\q and text on its line",
                "select 1;\n\\qselect 2;\n".into(),
                stop(2, "\\q", 0),
            ),
            (
                "after a string ending in \\\\",
                format!("select 'a\\\\';\n\\q\n{after}"),
                stop(2, "\\q", 1),
            ),
            (
                "under DELIMITER ;;",
                format!("DELIMITER ;;\nselect 1;;\nquit\n{after}"),
                stop(3, "quit", 1),
            ),
            (
                "quit;; (8.4)",
                format!("DELIMITER ;;\nselect 1;;\nquit;;\n{after}"),
                stop(3, "quit", 1),
            ),
            (
                "\\q under DELIMITER",
                format!("DELIMITER ;;\nselect 1;;\n\\q\n{after}"),
                stop(3, "\\q", 1),
            ),
            (
                "DELIMITER back",
                format!("DELIMITER ;;\nselect 1;;\nDELIMITER ;\nquit\n{after}"),
                stop(4, "quit", 1),
            ),
            (
                "a quoted DELIMITER",
                format!("DELIMITER '$$'\nselect 1$$\nquit\n{after}"),
                stop(3, "quit", 1),
            ),
            (
                "\\d",
                format!("\\d $$\nselect 1$$\nquit\n{after}"),
                stop(3, "quit", 1),
            ),
            (
                "DELIMITER //",
                format!("DELIMITER //\nselect 1 / 2//\nquit\n{after}"),
                stop(3, "quit", 1),
            ),
            (
                "exit ending a body",
                format!("DELIMITER ;;\nselect 1;;\nexit\n;;\n{after}"),
                stop(3, "exit", 2),
            ),
            (
                "in /*! */",
                format!("/*!40000 \\q */ {after}"),
                stop(1, "\\q", 0),
            ),
            ("at the end, no newline", "select 1;\nquit".into(), None),
            ("quit now;", format!("select 1;\nquit now;\n{after}"), None),
            (
                "quit; -- bye",
                format!("select 1;\nquit; -- bye\n{after}"),
                None,
            ),
            (
                "quit # bye",
                format!("select 1;\nquit # bye\n{after}"),
                None,
            ),
            (
                "quit mid-statement",
                format!("select\nquit\n;\n{after}"),
                None,
            ),
            (
                "quit on a statement's second line",
                format!("select 1\nquit\n;\n{after}"),
                None,
            ),
            (
                "quit in a body",
                format!("DELIMITER ;;\nselect 1;\nquit\n;;\n{after}"),
                None,
            ),
            ("after \\g", format!("select 1\\g quit\n{after}"), None),
            ("in a string", format!("select '\\q';\n{after}"), None),
            (
                "quit in a string",
                format!("select 'a\nquit\n';\n{after}"),
                None,
            ),
            (
                "an escaped quote",
                format!("select 'it\\'s \\q';\n{after}"),
                None,
            ),
            (
                "in a double-quoted string",
                format!("select \"\\q\";\n{after}"),
                None,
            ),
            ("in backticks", format!("select 1 as `\\q`;\n{after}"), None),
            ("in #", format!("# \\q\n{after}"), None),
            ("in --", format!("-- \\q\n{after}"), None),
            ("in /* */", format!("/* \\q */ {after}"), None),
            ("in /* */ lines", format!("/*\n\\q\nquit\n*/ {after}"), None),
            (
                "data",
                format!("insert into t values ('exit;'), ('quit'), ('\\\\q');\n{after}"),
                None,
            ),
            (
                "NO_BACKSLASH_ESCAPES",
                format!("set sql_mode='NO_BACKSLASH_ESCAPES';\nselect 'a\\', '\\q';\n{after}"),
                None,
            ),
            (
                "ANSI_QUOTES",
                format!(
                    "/*!50003 SET sql_mode = 'STRICT_TRANS_TABLES,ANSI_QUOTES' */;\n\
                     select \"a\\\", '\\q';\n{after}"
                ),
                None,
            ),
            (
                "a saved mode",
                format!("SET SQL_MODE=@OLD_SQL_MODE;\nquit\n{after}"),
                stop(2, "quit", 1),
            ),
        ];
        for (what, text, expected) in cases {
            assert_eq!(scan(false, &text), expected, "{what}: {text:?}");
        }
    }

    /// The last thing of the file, with only blanks and comments after
    /// it, is allowed: harmless and common.
    #[test]
    fn a_stop_at_the_end_is_allowed() {
        for (psql, text) in [
            (true, "select 1;\n\\q\n"),
            (true, "select 1;\n\\q"),
            (true, "select 1;\n\\q\n\n-- done\n/* end */\n"),
            (true, "select 1;\n\\q now\n"),
            (true, "select 1;\n\\q\n\\q\n"),
            (false, "select 1;\nquit\n"),
            (false, "select 1;\nexit;\n\n# done\n"),
            (false, "select 1;\n\\q\n-- done\n"),
            (false, "select 1;\n\\q;\n"),
            (false, "DELIMITER ;;\nselect 1;;\nquit\nDELIMITER ;\n"),
        ] {
            assert_eq!(scan(psql, text), None, "{text:?}");
        }
        // Anything that runs after it is refused.
        assert_eq!(scan(true, "\\q\n/* c */ select 1;\n"), stop(1, "\\q", 1));
        assert_eq!(scan(true, "\\q\n\\echo x\n"), stop(1, "\\q", 1));
        assert_eq!(scan(false, "quit\n-x\n"), stop(1, "quit", 1));
    }

    /// The refusal's words (the owner's, 2026-11-28).
    #[test]
    fn the_refusal_names_the_line_the_command_and_what_to_do() {
        let stop = Stop {
            line: 1204,
            command: "\\q".into(),
            lines_after: 36,
        };
        assert_eq!(
            stop.text("psql"),
            "line 1,204: \\q stops psql there; the 36 lines after it would not be run. Remove \
             it, or run the part before it and the part after it as two scripts."
        );
        let one = Stop {
            lines_after: 1,
            ..stop.clone()
        };
        assert!(
            one.text("mysql")
                .contains("\\q stops mysql there; the line after it would not")
        );
        let same = Stop {
            lines_after: 0,
            ..stop
        };
        assert!(
            same.text("mariadb")
                .contains("what follows it on its line would not be run")
        );
    }
}
