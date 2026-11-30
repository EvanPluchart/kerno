//! Key-value servers (Redis and Valkey, K90, D-162): what the app asks of
//! them beside [`crate::Session`], and the command classifier, the only guard
//! a read-only connection has on these servers.
//!
//! Key names are bytes ([`KeyName`]), never text: a name that is not UTF-8
//! is shown escaped and always sent back as the bytes it was read as. A
//! reply is a [`RespValue`] tree, every RESP3 kind kept.
//!
//! Every command a user or the app composes goes through
//! [`CommandTable::classify`] on the exact arguments that are sent: the
//! classifier takes arguments, never a text to split again. The table is
//! the server's own `COMMAND` reply, read as an allow-list: a command runs
//! on a read-only connection only when the server flags it `readonly`, puts
//! it in `@read` and in neither `@admin` nor `@dangerous`, and every flag of
//! its key specifications only reads. A table Kerno could not read whole
//! refuses everything but [`CONNECTION_LOCAL`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;

use crate::error::Result;

/// A key's name: bytes, as the server holds them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyName(pub Vec<u8>);

impl KeyName {
    /// The name as text: itself when it is UTF-8 without control
    /// characters, else every byte that is not printable ASCII escaped
    /// (`\xff`, `\n`). Only for showing: the bytes are what is sent.
    pub fn display(&self) -> String {
        match std::str::from_utf8(&self.0) {
            Ok(text) if !text.chars().any(char::is_control) => text.to_string(),
            _ => self.0.escape_ascii().to_string(),
        }
    }
}

/// A key's type, as `TYPE` names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeyKind {
    /// `string` (HyperLogLog and bitmap keys are strings to the server).
    String,
    /// `hash`.
    Hash,
    /// `list`.
    List,
    /// `set`.
    Set,
    /// `zset` (geo sets are sorted sets to the server).
    ZSet,
    /// `stream`.
    Stream,
    /// Any other word: a module's type (`ReJSON-RL`, `MBbloom--`,
    /// `TSDB-TYPE`, `vectorset` on Redis 8).
    Other(String),
}

impl KeyKind {
    /// The kind `TYPE` answered with `word`.
    pub fn from_type(word: &str) -> Self {
        match word {
            "string" => Self::String,
            "hash" => Self::Hash,
            "list" => Self::List,
            "set" => Self::Set,
            "zset" => Self::ZSet,
            "stream" => Self::Stream,
            other => Self::Other(other.to_string()),
        }
    }
}

/// A key found by a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    /// Its name.
    pub name: KeyName,
    /// Its type.
    pub kind: KeyKind,
    /// Milliseconds before it expires; `None` when it does not.
    pub ttl_ms: Option<i64>,
}

/// One `SCAN` page. The server may return a key twice across pages (its
/// documentation allows it): merge by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanPage {
    /// The cursor of the next page; 0 when the scan is over.
    pub cursor: u64,
    /// The keys of this page that still existed when their type was read.
    pub keys: Vec<KeyInfo>,
    /// The keys `SCAN` listed whose type this user may not read (`NOPERM`:
    /// an ACL limited to a key pattern still scans every key).
    pub refused: Vec<KeyName>,
}

/// A reply, every RESP3 kind kept as the server sent it.
#[derive(Debug, Clone, PartialEq)]
pub enum RespValue {
    /// `_` (RESP3) or a nil bulk string or array (RESP2).
    Nil,
    /// `:`.
    Int(i64),
    /// `$`: bytes, which need not be text.
    Bulk(Vec<u8>),
    /// `+`.
    Simple(String),
    /// `+OK`.
    Okay,
    /// `*`.
    Array(Vec<RespValue>),
    /// `%`: keys of any kind, in the server's order.
    Map(Vec<(RespValue, RespValue)>),
    /// `~`.
    Set(Vec<RespValue>),
    /// `,`: `inf`, `-inf` and `nan` included.
    Double(f64),
    /// `#`.
    Boolean(bool),
    /// `=`: a text with its format (`txt`, `mkd`).
    Verbatim {
        /// The format's three letters.
        format: String,
        /// The text.
        text: String,
    },
    /// `(`: the digits, as the server wrote them.
    BigNumber(String),
    /// `>`: a push (an invalidation, a published message).
    Push {
        /// Its kind (`invalidate`, `message`, …).
        kind: String,
        /// What it carries.
        data: Vec<RespValue>,
    },
    /// `|`: a reply with attributes.
    Attribute {
        /// The reply.
        data: Box<RespValue>,
        /// Its attributes.
        attributes: Vec<(RespValue, RespValue)>,
    },
    /// `-`: an error inside a reply (one command of an `EXEC`, of a
    /// pipeline). An error answering the command itself is an
    /// [`crate::Error`].
    Error {
        /// Its code (`WRONGTYPE`, `ERR`), when it has one.
        code: Option<String>,
        /// The rest of its text.
        message: String,
    },
}

impl RespValue {
    /// The text of a string-like reply (bulk, simple, verbatim), when it is
    /// UTF-8.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Bulk(bytes) => std::str::from_utf8(bytes).ok(),
            Self::Simple(text) | Self::Verbatim { text, .. } => Some(text),
            Self::Okay => Some("OK"),
            _ => None,
        }
    }

    /// The items of an array or a set.
    pub fn items(&self) -> Option<&[RespValue]> {
        match self {
            Self::Array(items) | Self::Set(items) => Some(items),
            _ => None,
        }
    }

    /// The value of `key` in a map (RESP3) or a flat array of pairs (RESP2).
    pub fn field(&self, key: &str) -> Option<&RespValue> {
        match self {
            Self::Map(pairs) => pairs
                .iter()
                .find(|(name, _)| name.text() == Some(key))
                .map(|(_, value)| value),
            Self::Array(flat) => flat
                .chunks(2)
                .find(|pair| pair.len() == 2 && pair[0].text() == Some(key))
                .map(|pair| &pair[1]),
            _ => None,
        }
    }
}

/// Which server answers: `HELLO`'s `server`, never `INFO`'s
/// `redis_version` (frozen at 7.2.4 on Valkey).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerKind {
    /// Valkey.
    Valkey,
    /// Redis.
    Redis,
    /// Another server of the protocol, by the name it gave.
    Other(String),
}

impl ServerKind {
    /// The kind `HELLO`'s `server` field names.
    pub fn from_hello(server: &str) -> Self {
        match server.to_ascii_lowercase().as_str() {
            "valkey" => Self::Valkey,
            "redis" => Self::Redis,
            _ => Self::Other(server.to_string()),
        }
    }

    /// The name people know it by.
    pub fn label(&self) -> &str {
        match self {
            Self::Valkey => "Valkey",
            Self::Redis => "Redis",
            Self::Other(name) => name,
        }
    }
}

/// What a command is to Kerno on one connection, read from the server's
/// command table ([`CommandTable::classify`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandClass {
    /// A read: runs without asking.
    Read,
    /// One of [`CONNECTION_LOCAL`]: about the connection, no key.
    ConnectionLocal,
    /// Not a read by the server's table, on a read-write connection: runs
    /// without asking.
    Write,
    /// Runs on this connection once the user said yes to its reason: the
    /// commands of `@dangerous`, scripts, `DEL` of several keys; on a
    /// read-only connection a read-only script or a dangerous read (`KEYS`).
    Dangerous(String),
    /// Never sent on this connection, for the reason given.
    Refused(String),
}

/// The commands Kerno runs on every connection, read-only included, and
/// even when the command table could not be read: about the connection or
/// the server, never a key. `HELLO` only without arguments, `CLIENT
/// NO-TOUCH` only `on` (Kerno keeps it on for a read-only connection).
pub const CONNECTION_LOCAL: [&str; 11] = [
    "ping",
    "echo",
    "time",
    "dbsize",
    "info",
    "command",
    "hello",
    "client|id",
    "client|info",
    "client|getname",
    "client|setname",
];

/// Commands refused on every connection, read-only or not, with why: they
/// leave the guard (`AUTH`, `HELLO` with arguments, `RESET`), change what
/// the connection is (`SELECT`: Kerno opens a connection per database), or
/// wedge it (`CLIENT REPLY`, `MONITOR`, RESP2 subscriptions, replication).
fn always_refused(name: &str, args: &[Vec<u8>]) -> Option<String> {
    let why = match name {
        "auth" => {
            "AUTH would log this connection in as another user: change the connection's user instead"
        }
        "hello" if args.len() > 1 => {
            "HELLO with arguments would log in again or change the protocol: Kerno sends it alone only"
        }
        "reset" => "RESET would log this connection out and reset it",
        "quit" => "QUIT would close Kerno's connection: close the tab instead",
        "select" => {
            "SELECT changes the connection's database: choose the database in Kerno instead"
        }
        "client|reply" => "CLIENT REPLY would stop the server answering this connection for good",
        "monitor" => {
            "MONITOR turns the connection into a stream of every command: Kerno has no view for it"
        }
        "subscribe" | "psubscribe" | "ssubscribe" | "unsubscribe" | "punsubscribe"
        | "sunsubscribe" => "Kerno has no publish/subscribe view yet",
        "sync" | "psync" | "replconf" => {
            "this turns the connection into a replica's stream: Kerno is no replica"
        }
        _ => return None,
    };
    Some(why.to_string())
}

/// The flags of key specifications that only read: any other one (`RW`,
/// `OW`, `RM`, `insert`, `update`, `delete`, `variable_flags`, a flag of a
/// later release) counts as a write.
const READING_KEY_FLAGS: [&str; 4] = ["RO", "access", "not_key", "incomplete"];

/// One command of the server's table (or one subcommand, `client|list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInfo {
    /// The name in lower case; a subcommand's is `container|sub`.
    pub name: String,
    /// The server's arity: the number of arguments with the name, at least
    /// its absolute value when negative.
    pub arity: i64,
    /// Its flags (`readonly`, `write`, `blocking`, …), in lower case.
    pub flags: Vec<String>,
    /// Its ACL categories (`@read`, `@dangerous`, …), its container's
    /// included for a subcommand.
    pub categories: Vec<String>,
    /// The flags of each of its key specifications.
    pub key_flags: Vec<Vec<String>>,
    /// The legacy key positions: first, last (negative from the end), step.
    pub keys: (i64, i64, i64),
}

impl CommandInfo {
    fn flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    fn category(&self, category: &str) -> bool {
        self.categories.iter().any(|c| c == category)
    }

    /// Whether every flag of its key specifications only reads.
    fn keys_only_read(&self) -> bool {
        self.key_flags
            .iter()
            .flatten()
            .all(|flag| READING_KEY_FLAGS.contains(&flag.as_str()))
    }

    /// A read by the server's table: flagged `readonly`, in `@read`, in no
    /// `@admin` or `@dangerous`, its keys only read.
    fn reads(&self) -> bool {
        self.flag("readonly")
            && !self.flag("write")
            && self.category("@read")
            && !self.category("@admin")
            && !self.category("@dangerous")
            && self.keys_only_read()
    }
}

/// The server's command table (`COMMAND`), read once per connection.
#[derive(Debug, Clone, Default)]
pub struct CommandTable {
    commands: HashMap<String, CommandInfo>,
    /// Commands with subcommands, by name.
    containers: HashSet<String>,
    /// Why the table could not be trusted, when it could not.
    broken: Option<String>,
}

impl CommandTable {
    /// A table that trusts nothing: every command but [`CONNECTION_LOCAL`]
    /// is refused, with `why`.
    pub fn unavailable(why: impl Into<String>) -> Self {
        Self {
            broken: Some(why.into()),
            ..Self::default()
        }
    }

    /// The table of a `COMMAND` reply (RESP3) that `count` (`COMMAND
    /// COUNT`) says has that many commands. An entry Kerno cannot read, an
    /// entry without key specifications (before Redis 7), or a count that
    /// differs (a reply cut short) gives a table that trusts nothing.
    pub fn from_reply(reply: &RespValue, count: i64) -> Self {
        let entries = match reply.items() {
            Some(entries) => entries,
            None => return Self::unavailable("its COMMAND reply is not a list"),
        };
        if usize::try_from(count).ok() != Some(entries.len()) {
            return Self::unavailable(format!(
                "its COMMAND reply lists {} commands where COMMAND COUNT says {count}",
                entries.len()
            ));
        }
        let mut table = Self::default();
        for entry in entries {
            if let Err(why) = table.add(entry, None) {
                return Self::unavailable(why);
            }
        }
        table
    }

    /// Reads one entry (and its subcommands) into the table.
    fn add(
        &mut self,
        entry: &RespValue,
        container: Option<&CommandInfo>,
    ) -> std::result::Result<(), String> {
        let fields = entry.items().ok_or("an entry of COMMAND is not a list")?;
        let [
            name,
            arity,
            flags,
            first,
            last,
            step,
            categories,
            _tips,
            specs,
            subs,
            ..,
        ] = fields
        else {
            return Err(format!(
                "an entry of COMMAND has {} fields, not the 10 of Redis 7 and later (key \
                 specifications are needed to tell reads)",
                fields.len()
            ));
        };
        let name = name
            .text()
            .ok_or("a command name is not text")?
            .to_ascii_lowercase();
        let int = |value: &RespValue| match value {
            RespValue::Int(number) => Ok(*number),
            _ => Err(format!("a number of {name}'s entry is not one")),
        };
        let words = |value: &RespValue| -> std::result::Result<Vec<String>, String> {
            value
                .items()
                .ok_or(format!("a list of {name}'s entry is not one"))?
                .iter()
                .map(|word| {
                    word.text()
                        .map(str::to_string)
                        .ok_or(format!("a word of {name}'s entry is not text"))
                })
                .collect()
        };
        let mut key_flags = Vec::new();
        for spec in specs
            .items()
            .ok_or(format!("{name}'s key specifications are not a list"))?
        {
            let flags = spec
                .field("flags")
                .ok_or(format!("a key specification of {name} has no flags"))?;
            key_flags.push(words(flags)?);
        }
        let mut categories = words(categories)?;
        if let Some(container) = container {
            categories.extend(container.categories.iter().cloned());
        }
        let info = CommandInfo {
            name: name.clone(),
            arity: int(arity)?,
            flags: words(flags)?
                .iter()
                .map(|f| f.to_ascii_lowercase())
                .collect(),
            categories,
            key_flags,
            keys: (int(first)?, int(last)?, int(step)?),
        };
        let subs = subs
            .items()
            .ok_or(format!("{name}'s subcommands are not a list"))?;
        if container.is_none() && !subs.is_empty() {
            self.containers.insert(name.clone());
        }
        for sub in subs {
            self.add(sub, Some(&info))?;
        }
        self.commands.insert(name, info);
        Ok(())
    }

    /// Why the table refuses everything, when it does.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    /// Every command and subcommand of the table, in no order.
    pub fn commands(&self) -> impl Iterator<Item = &CommandInfo> {
        self.commands.values()
    }

    /// The table's entry for `args`: the subcommand's for a container
    /// (`client|list`), never the container's for a subcommand it does not
    /// list. `None` when the server lists no such command.
    pub fn lookup(&self, args: &[Vec<u8>]) -> Option<&CommandInfo> {
        self.commands.get(&self.command_name(args)?)
    }

    /// The table key `args` names: `client|list` for a container's
    /// subcommand, the command alone otherwise; ASCII case folded, as the
    /// server compares names (never Unicode's: the Kelvin sign is no `k`).
    /// `CLIENT` and `COMMAND` are containers even without a table, for the
    /// checks made before it is asked. A subcommand that is not UTF-8 names
    /// nothing in the table.
    fn command_name(&self, args: &[Vec<u8>]) -> Option<String> {
        let first = std::str::from_utf8(args.first()?)
            .ok()?
            .to_ascii_lowercase();
        if first.contains('|') {
            return None;
        }
        let container = self.containers.contains(&first) || first == "client" || first == "command";
        Some(match args.get(1) {
            Some(sub) if container => match std::str::from_utf8(sub) {
                Ok(sub) => format!("{first}|{}", sub.to_ascii_lowercase()),
                Err(_) => format!("{first}|\u{fffd}"),
            },
            _ => first,
        })
    }

    /// What `args` (the command and its arguments, exactly as they are
    /// sent) is on a connection that is `read_only` or not.
    pub fn classify(&self, args: &[Vec<u8>], read_only: bool) -> CommandClass {
        let Some(first) = args.first() else {
            return CommandClass::Refused("there is no command".into());
        };
        // A top-level name never holds `|`: `CLIENT|LIST` is no command to
        // the server, only a key of this table.
        let Some(top) = std::str::from_utf8(first)
            .ok()
            .filter(|name| !name.is_empty() && !name.contains('|'))
            .map(str::to_ascii_lowercase)
        else {
            return CommandClass::Refused(format!(
                "“{}” is not a command name",
                first.escape_ascii()
            ));
        };
        let name = self.command_name(args).unwrap_or_else(|| top.clone());
        if let Some(why) = always_refused(&name, args) {
            return CommandClass::Refused(why);
        }
        // Before the dangerous rule: `INFO` is in `@dangerous` on both servers.
        if CONNECTION_LOCAL.contains(&name.as_str()) || top == "command" {
            return CommandClass::ConnectionLocal;
        }
        if name == "client|no-touch" {
            let on = args
                .get(2)
                .is_some_and(|value| value.eq_ignore_ascii_case(b"on"));
            return match (on, read_only) {
                (true, _) | (false, false) => CommandClass::ConnectionLocal,
                (false, true) => CommandClass::Refused(
                    "Kerno keeps CLIENT NO-TOUCH on for a read-only connection, so that reading a \
                     key leaves its last-access time as it was"
                        .into(),
                ),
            };
        }
        if let Some(why) = &self.broken {
            return CommandClass::Refused(format!(
                "Kerno could not read this server's command table ({why}), so it runs only \
                 commands about the connection (PING, INFO, DBSIZE, …)"
            ));
        }
        let shown = name.to_ascii_uppercase().replace('|', " ");
        let Some(info) = self.lookup(args) else {
            return CommandClass::Refused(match self.containers.contains(&top) {
                true if args.len() > 1 => format!(
                    "{} has no subcommand “{}” in this server's command table",
                    top.to_ascii_uppercase(),
                    args[1].escape_ascii()
                ),
                _ => format!(
                    "{shown} is not in this server's command table: Kerno runs only the commands \
                     the server lists"
                ),
            });
        };
        // TOUCH's only effect is to change keys' access times, which CLIENT
        // NO-TOUCH does not stop.
        if name == "touch" && read_only {
            return CommandClass::Refused(
                "TOUCH changes the keys' last-access times, which a read-only connection keeps"
                    .into(),
            );
        }
        // Flagged `readonly @read` by Redis 8's search module, yet they
        // delete cursors, another client's too (K90 review).
        let deletes_cursors = matches!(name.as_str(), "ft.cursor|del" | "ft.cursor|gc");
        if deletes_cursors && read_only {
            return CommandClass::Refused(format!(
                "{shown} deletes search cursors, another client's too, which a read-only \
                 connection leaves as they are"
            ));
        }
        let script = info.category("@scripting");
        // `EVAL_RO`, `EVALSHA_RO`, `FCALL_RO`: the server refuses any write
        // inside them, but not a loop that holds it for every client.
        let read_only_script = script
            && info.flag("readonly")
            && !info.flag("write")
            && !info.category("@admin")
            && info.keys_only_read();
        let reads = info.reads();
        if read_only {
            return if read_only_script {
                CommandClass::Dangerous(format!(
                    "{shown} runs a script: the server refuses its writes, but a script that loops \
                     holds the whole server for every client until it ends, and a user without \
                     SCRIPT KILL cannot stop it"
                ))
            } else if reads {
                CommandClass::Read
            } else if info.flag("readonly")
                && info.category("@dangerous")
                && !info.category("@admin")
                && info.keys_only_read()
            {
                CommandClass::Dangerous(format!(
                    "{shown} reads, but the server counts it as dangerous: it can hold the server \
                     for a long time (use the tree's filter, which scans)"
                ))
            } else if info.flag("readonly") && !info.keys_only_read() {
                CommandClass::Refused(format!(
                    "{shown} updates the key even when it reads, and this connection is read-only"
                ))
            } else {
                CommandClass::Refused(format!(
                    "this connection is read-only, and the server's command table does not count \
                     {shown} as a read"
                ))
            };
        }
        if reads || read_only_script {
            CommandClass::Read
        } else if info.category("@dangerous") {
            CommandClass::Dangerous(format!(
                "the server counts {shown} as dangerous (it can delete data, change the server or \
                 hold it for long)"
            ))
        } else if script {
            CommandClass::Dangerous(format!(
                "{shown} runs a script, and the server cannot tell what a script writes"
            ))
        } else if matches!(name.as_str(), "del" | "unlink") && args.len() > 2 {
            CommandClass::Dangerous(format!("{shown} deletes {} keys", args.len() - 1))
        } else {
            CommandClass::Write
        }
    }

    /// Why `args` cannot run on a connection the app shares (the tree's,
    /// a key tab's): it blocks, runs a script, or changes the connection's
    /// state for every caller. Such a command runs in a console, on its own
    /// connection. `None` when it can.
    pub fn holds_its_connection(&self, args: &[Vec<u8>]) -> Option<String> {
        let name = self.command_name(args)?;
        let shown = name.to_ascii_uppercase().replace('|', " ");
        let state = matches!(
            name.as_str(),
            "client|tracking"
                | "client|caching"
                | "client|no-evict"
                | "client|no-touch"
                | "client|setname"
                | "client|setinfo"
                | "readonly"
                | "readwrite"
                | "hello"
        );
        let info = self.lookup(args);
        let holds = |info: &CommandInfo| {
            info.flag("blocking")
                || info.flag("pubsub")
                || info.category("@scripting")
                || info.category("@transaction")
                || info.category("@pubsub")
        };
        (state || info.is_some_and(holds))
            .then(|| format!("{shown} holds or changes its connection: run it in a console"))
    }
}

/// How a console's Stop ended ([`Console::stop`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    /// Nothing was running.
    NothingRunning,
    /// The blocked command was released (`CLIENT UNBLOCK … ERROR`): it ends
    /// with `UNBLOCKED`, or with what it had already taken, which its reply
    /// shows.
    Unblocked,
    /// This user may not release it, so Kerno closed the console's
    /// connection: the server may still finish the command, and what it
    /// took then is lost. The next command opens a new connection.
    Disconnected(String),
    /// The script was stopped (`SCRIPT KILL` / `FUNCTION KILL`), which the
    /// server does at its busy threshold (5 s by default).
    ScriptKilled,
    /// It cannot be stopped, for the reason given.
    CannotStop(String),
}

impl StopOutcome {
    /// What happened, in words for the user.
    pub fn message(&self) -> String {
        match self {
            Self::NothingRunning => "Nothing was running.".into(),
            Self::Unblocked => "The blocked command was released; its reply shows what it \
                                returned."
                .into(),
            Self::Disconnected(why) => format!(
                "{why} Kerno closed the console's connection instead: the server may still finish \
                 the command, and a value it took then is lost. The next command opens a new \
                 connection."
            ),
            Self::ScriptKilled => "The server stopped the script (at its busy threshold, 5 s by \
                                   default)."
                .into(),
            Self::CannotStop(why) => why.clone(),
        }
    }
}

/// A command console: its own connection to one database, which a
/// blocking command, a script or `MULTI` may hold without stopping the rest
/// of Kerno. One command at a time.
#[async_trait]
pub trait Console: Send + Sync {
    /// The database it is in.
    fn database(&self) -> u32;

    /// What `args` is on this console's connection.
    fn classify(&self, args: &[Vec<u8>]) -> CommandClass;

    /// Runs `args` as they are, after [`Console::classify`]: a refused
    /// command is never sent (`Error::ReadOnly` on a read-only connection,
    /// else `Error::Unsupported`); a dangerous one only when `confirmed`
    /// says the user said yes (else `Error::Asks`). The reply as the server
    /// sent it; an error answering the command is `Error::Db`.
    async fn run(&self, args: &[Vec<u8>], confirmed: bool) -> Result<RespValue>;

    /// Whether [`Console::run`] has a command in flight (from before it is
    /// sent until its reply came): what a Stop button follows.
    fn is_running(&self) -> bool;

    /// Stops what [`Console::run`] is running, from a side connection, and
    /// says how; never through the console's own. A Stop that reaches the
    /// server before the command does is asked again for up to a second. A
    /// script's stop waits for the server's answer, which comes at its busy
    /// threshold.
    async fn stop(&self) -> StopOutcome;

    /// Closes its connections.
    async fn close(&self);
}

/// A Redis or Valkey connection beside [`crate::Session`]
/// ([`crate::Session::key_value`]). Each database in use has a connection of
/// its own, shared by the app's callers of that database; consoles have
/// theirs.
#[async_trait]
pub trait KeyValue: Send + Sync {
    /// Which server answers.
    fn server_kind(&self) -> &ServerKind;

    /// The server's command table, read once when the session connected.
    fn commands(&self) -> &Arc<CommandTable>;

    /// Whether the connection is read-only in Kerno.
    fn read_only(&self) -> bool;

    /// What `args` is on this connection.
    fn classify(&self, args: &[Vec<u8>]) -> CommandClass {
        self.commands().classify(args, self.read_only())
    }

    /// Runs `args` in database `db`, on the connection the app shares for
    /// it, after [`KeyValue::classify`] (refusals and asks as
    /// [`Console::run`]) and [`CommandTable::holds_its_connection`].
    async fn run(&self, db: u32, args: &[Vec<u8>], confirmed: bool) -> Result<RespValue>;

    /// Runs several commands in one round trip, each checked as
    /// [`KeyValue::run`] before any is sent. One reply each; one that failed
    /// is a [`RespValue::Error`].
    async fn run_many(
        &self,
        db: u32,
        commands: &[Vec<Vec<u8>>],
        confirmed: bool,
    ) -> Result<Vec<RespValue>>;

    /// One page of `SCAN cursor [MATCH pattern] COUNT count` with each
    /// key's `TYPE` and `PTTL`: two round trips. `pattern` is a glob as the
    /// server reads it (escape `* ? [ ] \` to find a name as written).
    async fn scan(
        &self,
        db: u32,
        cursor: u64,
        pattern: Option<&[u8]>,
        count: u32,
    ) -> Result<ScanPage>;

    /// One of Kerno's own administrative reads, its command words fixed:
    /// allowed on a read-only connection too (the server's user may still
    /// refuse it: `NOPERM`).
    async fn admin(&self, db: u32, read: AdminRead) -> Result<RespValue>;

    /// A console on database `db`, with its own connection.
    async fn console(&self, db: u32) -> Result<Arc<dyn Console>>;
}

/// Kerno's own reads for the tree and the administration views, sent with
/// fixed command words ([`KeyValue::admin`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminRead {
    /// `INFO [section]`.
    Info(Option<String>),
    /// `CONFIG GET pattern`.
    ConfigGet(String),
    /// `CLIENT LIST`.
    ClientList,
    /// `SLOWLOG GET count`.
    SlowlogGet(u32),
    /// `COMMANDLOG GET count kind` (Valkey 8.1 and later).
    CommandlogGet(u32, String),
    /// `MEMORY USAGE key SAMPLES 0`.
    MemoryUsage(KeyName),
}

impl AdminRead {
    /// The arguments it sends.
    pub fn args(&self) -> Vec<Vec<u8>> {
        let words = |words: &[&str]| words.iter().map(|w| w.as_bytes().to_vec()).collect();
        match self {
            Self::Info(None) => words(&["INFO"]),
            Self::Info(Some(section)) => words(&["INFO", section]),
            Self::ConfigGet(pattern) => words(&["CONFIG", "GET", pattern]),
            Self::ClientList => words(&["CLIENT", "LIST"]),
            Self::SlowlogGet(count) => words(&["SLOWLOG", "GET", &count.to_string()]),
            Self::CommandlogGet(count, kind) => {
                words(&["COMMANDLOG", "GET", &count.to_string(), kind])
            }
            Self::MemoryUsage(key) => vec![
                b"MEMORY".to_vec(),
                b"USAGE".to_vec(),
                key.0.clone(),
                b"SAMPLES".to_vec(),
                b"0".to_vec(),
            ],
        }
    }
}

/// One argument as `redis-cli` reads it back as the same bytes: as it is
/// when it is a plain word (letters, digits, `_ : . - / @ +`), else in
/// double quotes with `\\`, `\"`, `\n`, `\r`, `\t`, `\a`, `\b` and `\xHH`
/// for any other byte that is not printable ASCII (as the server's own
/// `sdscatrepr`). For a text to copy, never to send: Kerno sends arguments.
pub fn cli_quote(arg: &[u8]) -> String {
    let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"_:.-/@+".contains(byte);
    if !arg.is_empty() && arg.iter().all(plain) {
        return String::from_utf8_lossy(arg).into_owned();
    }
    let mut quoted = String::from("\"");
    for &byte in arg {
        match byte {
            b'\\' => quoted.push_str("\\\\"),
            b'"' => quoted.push_str("\\\""),
            b'\n' => quoted.push_str("\\n"),
            b'\r' => quoted.push_str("\\r"),
            b'\t' => quoted.push_str("\\t"),
            0x07 => quoted.push_str("\\a"),
            0x08 => quoted.push_str("\\b"),
            0x20..=0x7e => quoted.push(char::from(byte)),
            _ => quoted.push_str(&format!("\\x{byte:02x}")),
        }
    }
    quoted.push('"');
    quoted
}

/// A command as one `redis-cli` line, each argument [`cli_quote`]d.
pub fn cli_line(args: &[Vec<u8>]) -> String {
    args.iter()
        .map(|arg| cli_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Splits one `redis-cli` line into its arguments as the server's
/// `sdssplitargs` does: `"…"` with `\xHH` and the escapes of
/// [`cli_quote`], `'…'` with `\'`, a quote that opens inside a word, and a
/// closing quote that must end the argument. The reading of [`cli_quote`]
/// (and of R3's console).
pub fn cli_split(line: &str) -> std::result::Result<Vec<Vec<u8>>, String> {
    let bytes = line.as_bytes();
    let mut args = Vec::new();
    let mut at = 0;
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if at == bytes.len() {
            return Ok(args);
        }
        let mut arg = Vec::new();
        // 0: a plain word, b'"' or b'\'': inside those quotes.
        let mut quote = 0u8;
        loop {
            let Some(&byte) = bytes.get(at) else {
                if quote != 0 {
                    return Err("a quote is not closed".into());
                }
                break;
            };
            match quote {
                0 if byte.is_ascii_whitespace() => break,
                0 if byte == b'"' || byte == b'\'' => quote = byte,
                0 => arg.push(byte),
                b'"' if byte == b'\\' && bytes.get(at + 1) == Some(&b'x') => {
                    let hex = bytes.get(at + 2..at + 4).and_then(|hex| {
                        u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
                    });
                    match hex {
                        Some(value) => {
                            arg.push(value);
                            at += 3;
                        }
                        // As the server: a `\x` without two hex digits is `x`.
                        None => {
                            arg.push(b'x');
                            at += 1;
                        }
                    }
                }
                b'"' if byte == b'\\' && at + 1 < bytes.len() => {
                    at += 1;
                    arg.push(match bytes[at] {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'b' => 0x08,
                        b'a' => 0x07,
                        other => other,
                    });
                }
                b'\'' if byte == b'\\' && bytes.get(at + 1) == Some(&b'\'') => {
                    arg.push(b'\'');
                    at += 1;
                }
                _ if byte == quote => {
                    // The closing quote ends the argument.
                    if bytes
                        .get(at + 1)
                        .is_some_and(|next| !next.is_ascii_whitespace())
                    {
                        return Err("a closing quote is followed by more than a space".into());
                    }
                    at += 1;
                    break;
                }
                _ => arg.push(byte),
            }
            at += 1;
        }
        args.push(arg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seed's odd key and every byte value, quoted for `redis-cli` and
    /// read back as the server reads a line: the same bytes.
    #[test]
    fn a_quoted_argument_is_read_back_as_its_bytes() {
        let odd = b"kerno:odd name with spaces\nand a newline \xff\xfe".to_vec();
        let every: Vec<u8> = (0..=255).collect();
        let words = [
            odd.clone(),
            every,
            b"cache:session:9f2c".to_vec(),
            Vec::new(),
            b"say \"hi\" \\ 'x'".to_vec(),
            "clé été".as_bytes().to_vec(),
        ];
        let line = cli_line(&[b"SET".to_vec(), odd.clone(), b"v".to_vec()]);
        assert_eq!(
            line,
            "SET \"kerno:odd name with spaces\\nand a newline \\xff\\xfe\" v"
        );
        for word in &words {
            let line = cli_line(&[b"GET".to_vec(), word.clone()]);
            assert_eq!(
                cli_split(&line).unwrap(),
                vec![b"GET".to_vec(), word.clone()],
                "{line}"
            );
        }
        // The server's other ways of writing an argument.
        assert_eq!(
            cli_split("a'b c'd").unwrap_err(),
            "a closing quote is followed by more than a space"
        );
        assert_eq!(
            cli_split("x 'it\\'s' \"\\x4b\\xZZ\" a\"b c\"").unwrap(),
            vec![
                b"x".to_vec(),
                b"it's".to_vec(),
                b"KxZZ".to_vec(),
                b"ab c".to_vec()
            ]
        );
        assert!(cli_split("GET \"open").is_err());
        assert_eq!(cli_split("  ").unwrap(), Vec::<Vec<u8>>::new());
    }

    fn args(words: &[&str]) -> Vec<Vec<u8>> {
        words.iter().map(|w| w.as_bytes().to_vec()).collect()
    }

    #[test]
    fn a_key_name_is_shown_escaped_only_when_it_must_be() {
        let name = |bytes: &[u8]| KeyName(bytes.to_vec()).display();
        assert_eq!(name(b"cache:session:9f2c"), "cache:session:9f2c");
        assert_eq!(name("clé:été".as_bytes()), "clé:été");
        // The seed's odd key: spaces, a line feed, two bytes that are no UTF-8.
        assert_eq!(
            name(b"kerno:odd name with spaces\nand a newline \xff\xfe"),
            "kerno:odd name with spaces\\nand a newline \\xff\\xfe"
        );
        assert_eq!(name(b"tab\there"), "tab\\there");
    }

    #[test]
    fn key_kinds_and_servers_are_read_from_the_server_s_words() {
        assert_eq!(KeyKind::from_type("zset"), KeyKind::ZSet);
        assert_eq!(KeyKind::from_type("stream"), KeyKind::Stream);
        assert_eq!(
            KeyKind::from_type("ReJSON-RL"),
            KeyKind::Other("ReJSON-RL".into())
        );
        assert_eq!(ServerKind::from_hello("valkey"), ServerKind::Valkey);
        assert_eq!(ServerKind::from_hello("redis").label(), "Redis");
        assert_eq!(ServerKind::from_hello("dragonfly").label(), "dragonfly");
    }

    #[test]
    fn a_table_kerno_cannot_read_runs_only_the_connection_local_commands() {
        let short = RespValue::Array(vec![RespValue::Array(vec![
            RespValue::Bulk(b"get".to_vec()),
            RespValue::Int(2),
        ])]);
        for table in [
            CommandTable::from_reply(&short, 1),
            CommandTable::from_reply(&RespValue::Array(vec![]), 1),
            CommandTable::from_reply(&RespValue::Nil, 0),
            CommandTable::unavailable("NOPERM"),
        ] {
            assert!(table.broken().is_some());
            for read_only in [true, false] {
                let get = table.classify(&args(&["GET", "k"]), read_only);
                assert!(
                    matches!(&get, CommandClass::Refused(why) if why.contains("could not read")),
                    "{get:?}"
                );
                for local in [
                    &["PING"][..],
                    &["INFO", "keyspace"],
                    &["CLIENT", "ID"],
                    &["HELLO"],
                ] {
                    let class = table.classify(&args(local), read_only);
                    assert_eq!(class, CommandClass::ConnectionLocal, "{local:?}");
                }
                for refused in [
                    &["AUTH", "kerno", "pw"][..],
                    &["HELLO", "3"],
                    &["SELECT", "1"],
                    &["client", "reply", "OFF"],
                ] {
                    let class = table.classify(&args(refused), read_only);
                    assert!(matches!(class, CommandClass::Refused(_)), "{refused:?}");
                }
            }
            let off = table.classify(&args(&["CLIENT", "NO-TOUCH", "off"]), true);
            assert!(matches!(off, CommandClass::Refused(_)), "{off:?}");
        }
    }

    /// An entry as RESP3 sends it: name, arity, flags, key positions,
    /// categories, tips, key specs, subcommands.
    fn entry(name: &str, flags: &[&str], categories: &[&str], key_flags: &[&str]) -> RespValue {
        let words = |words: &[&str]| {
            RespValue::Set(
                words
                    .iter()
                    .map(|w| RespValue::Simple(w.to_string()))
                    .collect(),
            )
        };
        let spec = RespValue::Map(vec![(RespValue::Bulk(b"flags".to_vec()), words(key_flags))]);
        RespValue::Array(vec![
            RespValue::Bulk(name.as_bytes().to_vec()),
            RespValue::Int(2),
            words(flags),
            RespValue::Int(1),
            RespValue::Int(1),
            RespValue::Int(1),
            words(categories),
            words(&[]),
            RespValue::Set(vec![spec]),
            RespValue::Array(vec![]),
        ])
    }

    /// The parts of the read rule no command of today's two tables needs
    /// alone (a later release's could): `@admin`, and a key flag Kerno does
    /// not know, each refuse a read on a read-only connection.
    #[test]
    fn a_read_needs_every_part_of_the_rule() {
        let table = |entry| CommandTable::from_reply(&RespValue::Array(vec![entry]), 1);
        let read = table(entry("r", &["readonly"], &["@read"], &["RO", "access"]));
        assert_eq!(read.classify(&args(&["R", "k"]), true), CommandClass::Read);
        for refused in [
            entry("r", &["readonly"], &["@read", "@admin"], &["RO", "access"]),
            entry("r", &["readonly"], &["@read"], &["RO", "a_flag_of_later"]),
            entry("r", &["readonly"], &["@read"], &["RO", "variable_flags"]),
            entry("r", &["readonly"], &["@keyspace"], &["RO"]),
            entry("r", &["readonly", "write"], &["@read"], &["RO"]),
        ] {
            let class = table(refused.clone()).classify(&args(&["R", "k"]), true);
            assert!(
                matches!(class, CommandClass::Refused(_)),
                "{refused:?}: {class:?}"
            );
        }
    }

    /// Redis 8's search module flags `FT.CURSOR DEL` and `GC` `readonly
    /// @read`, yet they delete cursors, any client's (K90 review): never a
    /// read on a read-only connection; `FT.CURSOR READ` still is.
    #[test]
    fn the_search_module_s_cursor_deletes_are_no_reads() {
        let sub = |name: &str| entry(name, &["readonly", "module"], &[], &[]);
        let RespValue::Array(mut container) = entry("FT.CURSOR", &["readonly"], &["@read"], &[])
        else {
            unreachable!()
        };
        container[8] = RespValue::Set(vec![]);
        container[9] = RespValue::Array(vec![
            sub("FT.CURSOR|DEL"),
            sub("FT.CURSOR|GC"),
            sub("FT.CURSOR|READ"),
        ]);
        let table =
            CommandTable::from_reply(&RespValue::Array(vec![RespValue::Array(container)]), 1);
        for line in [
            &["FT.CURSOR", "DEL", "idx", "1"][..],
            &["ft.cursor", "gc", "idx"],
        ] {
            let class = table.classify(&args(line), true);
            assert!(
                matches!(class, CommandClass::Refused(_)),
                "{line:?}: {class:?}"
            );
        }
        let read = args(&["FT.CURSOR", "READ", "idx", "1"]);
        assert_eq!(table.classify(&read, true), CommandClass::Read);
    }

    #[test]
    fn kerno_s_admin_reads_send_fixed_words() {
        assert_eq!(
            AdminRead::MemoryUsage(KeyName(b"k\xff".to_vec())).args(),
            vec![
                b"MEMORY".to_vec(),
                b"USAGE".to_vec(),
                b"k\xff".to_vec(),
                b"SAMPLES".to_vec(),
                b"0".to_vec()
            ]
        );
        assert_eq!(
            AdminRead::Info(Some("keyspace".into())).args(),
            args(&["INFO", "keyspace"])
        );
    }
}
