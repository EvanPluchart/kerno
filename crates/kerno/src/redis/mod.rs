//! Redis and Valkey in the app (K90): the key browser of the sidebar
//! ([`tree`], part R2, D-164), a tab per key ([`key_tab`]) with its edits
//! ([`edit`], part R4, D-173), the command console ([`console`], part R3,
//! D-171) and what the administration tab reads ([`admin`], part R5,
//! D-175). Every command leaves through [`Reader`] (or the
//! [`ConsoleDoor`] it opens). A view's read is sent when the server's own
//! command table counts it as one on a read-only connection, whatever the
//! connection's switch says; anything else is sent only with a [`Yes`],
//! which only [`ask`] makes, inside the app's confirmation, once the user
//! said yes to the very commands it holds. A read-only connection never
//! sends a write: its door refuses it before any dialog.

pub mod admin;
pub mod browse;
pub mod console;
pub mod edit;
mod filter_dialog;
pub mod key_tab;
pub mod keys_tab;
pub mod tree;

use std::future::Future;
use std::sync::Arc;

use kerno_core::keyvalue::{
    AdminRead, CommandClass, CommandDocs, Console, KeyKind, KeyValue, RespValue, ScanPage,
    StopOutcome, cli_line, cli_split, mask_secrets,
};
use kerno_core::{Error, Result, Session};

/// How many keys a `SCAN` page asks for, and how many items a page of a
/// key's values holds.
pub const PAGE: u32 = 1000;

/// Bytes of a key name drawn (D-184): a longer name, a server's to choose,
/// is cut where it is drawn (the tree, a tab's title, a dialog, a
/// notification), the bytes left out said. What is sent and what is copied
/// stay the whole name.
pub const NAME_SHOWN: usize = 1024;

/// Bytes of a line drawn whole: a console line, a command in a
/// confirmation (D-184).
pub const LINE_SHOWN: usize = 4096;

/// The first `most` bytes of `bytes`, a UTF-8 character cut in two left
/// out whole, drawn as a key name is ([`KeyName::display`]); and how many
/// bytes were left out.
///
/// [`KeyName::display`]: kerno_core::keyvalue::KeyName::display
pub fn head(bytes: &[u8], most: usize) -> (String, usize) {
    let mut end = bytes.len().min(most);
    if let Err(error) = std::str::from_utf8(&bytes[..end])
        && error.error_len().is_none()
        && end < bytes.len()
    {
        end = error.valid_up_to();
    }
    let shown = kerno_core::keyvalue::KeyName(bytes[..end].to_vec()).display();
    (shown, bytes.len() - end)
}

/// What is said after a cut text: `… (1,234 bytes not shown)`.
fn not_shown(left: usize) -> String {
    match left {
        1 => "… (1 byte not shown)".to_string(),
        left => format!("… ({} bytes not shown)", tree::thousands(left as u64)),
    }
}

/// A key name as it is drawn: whole up to [`NAME_SHOWN`] bytes, else cut
/// with the bytes left out said (D-184).
pub fn label(name: &[u8]) -> String {
    match head(name, NAME_SHOWN) {
        (shown, 0) => shown,
        (shown, left) => shown + &not_shown(left),
    }
}

/// A text drawn at most `most` bytes, cut at a character, the bytes left
/// out said (D-184).
pub fn cut_text(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.to_string();
    }
    let end = text.floor_char_boundary(most);
    text[..end].to_string() + &not_shown(text.len() - end)
}

/// What a refusal on a read-only connection adds.
pub const READ_ONLY: &str = "This connection is read-only: Kerno sends it nothing that writes. To \
                             write, turn Read-only off in the connection's settings.";

/// Whether `connection` is read-only, as its saved switch says (what its
/// sessions are opened with): the status bar and the greyed entries.
pub fn connection_read_only(
    connections: &gpui_kit::Entity<crate::connections::manager::Connections>,
    connection: &str,
    cx: &gpui_kit::App,
) -> bool {
    connections
        .read(cx)
        .get(connection)
        .is_some_and(|saved| saved.config.read_only)
}

/// What the door does with a command before anything is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// A read, or a command about the connection: sent as it is.
    Runs,
    /// Sent only with a [`Yes`] to it, for this reason: a write (`writes`)
    /// on a read-write connection, or a read the server counts as
    /// dangerous (a read-only script, `KEYS`).
    Asks { why: String, writes: bool },
    /// Never sent on this connection, for this reason.
    Refused(String),
}

pub use yes::{Yes, ask};

/// What [`ask`] shows.
pub struct Question {
    /// The dialog's title ("Delete this key?").
    pub title: String,
    /// What the commands do, in plain sentences.
    pub explanation: String,
    /// The commands, as they will be sent.
    pub commands: Vec<Vec<Vec<u8>>>,
    /// The button's label ("Delete").
    pub action: &'static str,
    pub destructive: bool,
    /// Whether they write: production asks a second time.
    pub writes: bool,
    /// The connection's name, environment id and role, as the
    /// confirmation takes them.
    pub connection: String,
    pub environment: String,
    pub role: Option<String>,
}

/// What a confirmation adds when it shows a password masked: the one
/// exception to "shown is sent" (D-180).
pub const PASSWORD_HIDDEN: &str = "The password is hidden here; it is sent as you typed it.";

/// A command as the confirmation shows it: as `redis-cli` reads it back,
/// its passwords masked (D-171), only where the command takes one (D-180).
pub fn shown_line(args: &[Vec<u8>]) -> String {
    match mask_secrets(args) {
        Some(masked) => cli_line(&masked),
        None => cli_line(args),
    }
}

/// Whether `line`, shown for `args`, reads back as those very bytes (a
/// masked line as its masked bytes): what is shown is what is sent.
pub fn reads_back(args: &[Vec<u8>], line: &str) -> bool {
    let shown = mask_secrets(args).unwrap_or_else(|| args.to_vec());
    cli_split(line).is_ok_and(|read| read == shown)
}

/// The token and the one place that makes it: its fields and its making
/// are private to this module, so that no other code of the app, the
/// Redis views included, can build a yes the user did not give.
mod yes {
    use super::{PASSWORD_HIDDEN, Question, mask_secrets, reads_back, shown_line};
    use crate::sql_confirm::{self, Confirmation, Statement};
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::notification::Notification;
    use gpui_kit::{App, Window};

    /// The user's yes, given in the app's confirmation, to these exact
    /// commands: what a write needs to leave. Only [`ask`] makes one, in
    /// the confirmation's callback, which runs after its last click; the
    /// write it allows spends it.
    #[derive(Debug)]
    pub struct Yes {
        commands: Vec<Vec<Vec<u8>>>,
        writes: bool,
    }

    impl Yes {
        /// Its commands, and whether they write: spent by the door.
        pub(super) fn spent(self) -> (Vec<Vec<Vec<u8>>>, bool) {
            (self.commands, self.writes)
        }

        /// Its commands, read before it is spent.
        pub(super) fn commands(&self) -> &[Vec<Vec<u8>>] {
            &self.commands
        }
    }

    /// Asks through the app's confirmation (`sql_confirm`: the commands
    /// shown, the environment's band, production's second click), and
    /// calls `on_yes` with the [`Yes`] once the user said it; `declined`
    /// when the dialog goes away without it. A command that would not read
    /// back as itself is not asked about: nothing is sent.
    pub fn ask(
        question: Question,
        window: &mut Window,
        cx: &mut App,
        on_yes: impl Fn(Yes, &mut Window, &mut App) + 'static,
        declined: impl FnOnce(&mut App) + 'static,
    ) {
        let lines: Vec<String> = question.commands.iter().map(|c| shown_line(c)).collect();
        let exact =
            (question.commands.iter().zip(&lines)).all(|(args, line)| reads_back(args, line));
        if question.commands.is_empty() || !exact {
            window.push_notification(
                Notification::error(
                    "Kerno could not show this command exactly as it would be sent, so it sent \
                     nothing.",
                ),
                cx,
            );
            declined(cx);
            return;
        }
        // The one exception to "shown is sent", said (D-180).
        let hidden = (question.commands.iter()).any(|args| mask_secrets(args).is_some());
        let Question {
            title,
            mut explanation,
            commands,
            action,
            destructive,
            writes,
            connection,
            environment,
            role,
        } = question;
        if hidden {
            explanation.push_str(&format!(" {PASSWORD_HIDDEN}"));
        }
        // Checked whole above; drawn with a line of a hostile length cut,
        // the bytes left out said (D-184).
        let drawn: Vec<String> = (lines.iter())
            .map(|line| super::cut_text(line, super::LINE_SHOWN))
            .collect();
        let confirmation = Confirmation {
            title,
            explanation,
            statement: Statement::Fixed(drawn.join("\n")),
            action,
            destructive,
            connection,
            environment,
            role,
            writes,
        };
        sql_confirm::open_or_decline(
            confirmation,
            window,
            cx,
            move |_, window, cx| {
                let yes = Yes {
                    commands: commands.clone(),
                    writes,
                };
                on_yes(yes, window, cx)
            },
            declined,
        );
    }
}

/// What an edit of a value that exists checks under the server's own lock
/// before its one command (K90 review, D-180): the keys it `WATCH`es, and
/// reads whose replies must still be what the dialog showed.
#[derive(Debug, Clone, PartialEq)]
pub struct Guard {
    pub keys: Vec<Vec<u8>>,
    pub checks: Vec<Check>,
}

/// One read of a [`Guard`] and the reply it must give.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub read: Vec<Vec<u8>>,
    pub expect: Expect,
}

/// The reply a [`Check`] must give.
#[derive(Debug, Clone, PartialEq)]
pub enum Expect {
    /// `TYPE` names this kind.
    Kind(KeyKind),
    /// A bulk string of these bytes.
    Bytes(Vec<u8>),
    /// A number equal to this score (a bulk in RESP2, a double in RESP3).
    Score(f64),
    /// This integer (`EXISTS` 0, `SISMEMBER` 1).
    Int(i64),
    /// An array with at least one item (`XRANGE id id`).
    Items,
    /// Anything but nil or an error (`ZSCORE` of a member).
    Present,
}

impl Expect {
    /// Whether `reply` is what was expected.
    pub fn holds(&self, reply: &RespValue) -> bool {
        let number = |reply: &RespValue| match reply {
            RespValue::Double(number) => Some(*number),
            reply => reply.text()?.parse::<f64>().ok(),
        };
        match (self, reply) {
            (Self::Kind(kind), reply) => reply
                .text()
                .is_some_and(|word| KeyKind::from_type(word) == *kind),
            (Self::Bytes(bytes), RespValue::Bulk(got)) => got == bytes,
            (Self::Score(score), reply) => number(reply) == Some(*score),
            (Self::Int(int), RespValue::Int(got)) => got == int,
            (Self::Items, reply) => reply.items().is_some_and(|items| !items.is_empty()),
            (Self::Present, RespValue::Nil | RespValue::Error { .. }) => false,
            (Self::Present, _) => true,
            _ => false,
        }
    }
}

/// How a guarded write ended, short of an error.
#[derive(Debug, Clone, PartialEq)]
pub enum Guarded {
    /// Sent and run: the command's own reply.
    Written(RespValue),
    /// Nothing written: a check read this reply instead of the expected
    /// one, or (`None`) `EXEC` ran nothing because a watched key changed
    /// between the checks and the write.
    Changed(Option<RespValue>),
}

/// How many entries the administration's logs ask for (`SLOWLOG GET`,
/// `COMMANDLOG GET`): the servers' default `slowlog-max-len`.
pub const LOG_COUNT: u32 = 128;

/// The kinds of Valkey's `COMMANDLOG GET`.
pub const COMMANDLOG_KINDS: [&str; 3] = ["slow", "large-request", "large-reply"];

/// The `INFO` sections Kerno asks for: `everything` for the
/// administration's Server view (modules' sections included), `keyspace`
/// for the tree and the Databases view.
pub const INFO_SECTIONS: [&str; 2] = ["everything", "keyspace"];

/// The fixed administrative reads Kerno sends, each an exact shape (D-164,
/// widened by R5, D-175): the keyspace's counts and the number of databases
/// for the tree (`CONFIG GET databases`, which a user without `@admin` is
/// refused: then 16 are listed); for the administration tab `INFO
/// everything`, `CLIENT LIST`, `SLOWLOG GET 128`, Valkey's `COMMANDLOG GET
/// 128 <kind>` and `CONFIG GET *`. No word of a user's ever reaches them.
/// `MEMORY USAGE` and `OBJECT ENCODING` are reads of the command table and
/// go as commands.
pub fn allowed_admin(read: &AdminRead) -> bool {
    match read {
        AdminRead::Info(Some(section)) => INFO_SECTIONS.contains(&section.as_str()),
        AdminRead::ConfigGet(pattern) => pattern == "databases" || pattern == "*",
        AdminRead::ClientList => true,
        AdminRead::SlowlogGet(count) => *count == LOG_COUNT,
        AdminRead::CommandlogGet(count, kind) => {
            *count == LOG_COUNT && COMMANDLOG_KINDS.contains(&kind.as_str())
        }
        AdminRead::Info(None) | AdminRead::MemoryUsage(_) => false,
    }
}

/// The one write the administration sends: `CLIENT KILL ID <id>`, its words
/// fixed and its id a number (R5, D-175). It leaves through [`ask`] and
/// [`Reader::terminate`], which sends nothing of another shape.
pub fn client_kill(id: u64) -> Vec<Vec<u8>> {
    let mut args: Vec<Vec<u8>> = [&b"CLIENT"[..], b"KILL", b"ID"]
        .iter()
        .map(|word| word.to_vec())
        .collect();
    args.push(id.to_string().into_bytes());
    args
}

/// Whether `commands` is exactly one [`client_kill`].
fn is_client_kill(commands: &[Vec<Vec<u8>>]) -> bool {
    match commands {
        [args] => {
            args.len() == 4 && {
                let id = std::str::from_utf8(&args[3]).ok();
                id.and_then(|id| id.parse::<u64>().ok())
                    .is_some_and(|id| client_kill(id) == *args)
            }
        }
        _ => false,
    }
}

/// The one door the app's commands go through: a session's key-value
/// side. Its reads are what the server's table counts as reads on a
/// read-only connection (or the connection-local commands), on every
/// connection; anything else needs a [`Yes`].
#[derive(Clone)]
pub struct Reader {
    session: Arc<dyn Session>,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

impl Reader {
    /// The reader of a Redis session; `None` for a SQL one.
    pub fn new(session: Arc<dyn Session>) -> Option<Self> {
        session.key_value()?;
        Some(Self { session })
    }

    fn kv(session: &Arc<dyn Session>) -> Result<&dyn KeyValue> {
        session
            .key_value()
            .ok_or_else(|| Error::Unsupported("not a Redis session".into()))
    }

    /// Whether `args` is a read on a read-only connection by the server's
    /// table, else why not: checked before anything is sent, on every
    /// connection (a view's read can never write).
    fn check(kv: &dyn KeyValue, args: &[Vec<u8>]) -> Result<()> {
        Self::allowed(kv, args)?;
        record::sent(kv.server_kind().label(), args);
        Ok(())
    }

    /// [`Reader::check`], nothing recorded: for reads sent later.
    fn allowed(kv: &dyn KeyValue, args: &[Vec<u8>]) -> Result<()> {
        match kv.commands().classify(args, true) {
            CommandClass::Read | CommandClass::ConnectionLocal => Ok(()),
            CommandClass::Refused(why) | CommandClass::Dangerous(why) => Err(Error::ReadOnly(why)),
            CommandClass::Write => Err(Error::ReadOnly(
                "Kerno's views send only reads: a write needs the user's yes".into(),
            )),
        }
    }

    /// What the door does with `args` on this connection, said before
    /// anything is sent.
    pub fn gate(&self, args: &[Vec<u8>]) -> Gate {
        match Self::kv(&self.session) {
            Ok(kv) => gate(kv, args),
            Err(error) => Gate::Refused(error.to_string()),
        }
    }

    /// Whether `other` reads through the same session (a reconnect makes
    /// a new one).
    pub fn same_session(&self, other: &Reader) -> bool {
        Arc::ptr_eq(&self.session, &other.session)
    }

    /// Tells this reader's session from another one alive at the same time:
    /// what a cache of the session's reads is keyed by.
    pub fn session_key(&self) -> usize {
        Arc::as_ptr(&self.session).cast::<()>() as usize
    }

    /// The top-level command names of the server's table, in upper case,
    /// for completion when the server documents none.
    pub fn command_names(&self) -> Vec<String> {
        let Ok(kv) = Self::kv(&self.session) else {
            return Vec::new();
        };
        let mut names: Vec<String> = (kv.commands().commands())
            .filter(|info| !info.name.contains('|'))
            .map(|info| info.name.to_ascii_uppercase())
            .collect();
        names.sort();
        names
    }

    /// Whether argument `at` (1 for the first after the name) of the
    /// command `args` names is a key, by the server's legacy key positions:
    /// where completion offers key names.
    pub fn is_key_at(&self, args: &[Vec<u8>], at: usize) -> bool {
        let Ok(kv) = Self::kv(&self.session) else {
            return false;
        };
        let Some((first, last, step)) = kv.commands().lookup(args).map(|info| info.keys) else {
            return false;
        };
        let at = at as i64;
        first > 0 && step > 0 && at >= first && (last < 0 || at <= last) && (at - first) % step == 0
    }

    /// The server's documentation of its commands (`COMMAND DOCS`, a
    /// command about the connection), read in database `db`.
    pub fn docs(&self, db: u32) -> impl Future<Output = Result<CommandDocs>> + Send + 'static {
        let run = self.run(db, vec![b"COMMAND".to_vec(), b"DOCS".to_vec()]);
        async move { Ok(CommandDocs::from_reply(&run.await?)) }
    }

    /// A console on database `db`, with its own connection: every command
    /// it sends goes through the same door.
    pub fn open_console(
        &self,
        db: u32,
    ) -> impl Future<Output = Result<ConsoleDoor>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let console = Self::kv(&session)?.console(db).await?;
            Ok(ConsoleDoor { session, console })
        }
    }

    /// Whether the server's table counts `args` as a read: what a view asks
    /// before it offers a read that a module may not have (`JSON.GET`).
    pub fn reads(&self, args: &[Vec<u8>]) -> std::result::Result<(), String> {
        let kv = Self::kv(&self.session).map_err(|error| error.to_string())?;
        match kv.commands().classify(args, true) {
            CommandClass::Read | CommandClass::ConnectionLocal => Ok(()),
            // The read-only words would be wrong on a read-write connection.
            _ if !kv.read_only() && kerno_core::keyvalue::is_known_writer(args) => Err(format!(
                "{} can change the key even when it reads (Kerno's own list), and Kerno's \
                 views send only reads: the console sends it, once you said yes",
                String::from_utf8_lossy(&args[0]).to_ascii_uppercase()
            )),
            CommandClass::Refused(why) | CommandClass::Dangerous(why) => Err(why),
            CommandClass::Write => Err("it writes".into()),
        }
    }

    /// One read in database `db`, once it is checked.
    pub fn run(
        &self,
        db: u32,
        args: Vec<Vec<u8>>,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let kv = Self::kv(&session)?;
            Self::check(kv, &args)?;
            kv.run(db, &args, false).await
        }
    }

    /// Several reads in one round trip, every one checked before any is
    /// sent; one reply each (a failed one is a [`RespValue::Error`]).
    pub fn run_many(
        &self,
        db: u32,
        commands: Vec<Vec<Vec<u8>>>,
    ) -> impl Future<Output = Result<Vec<RespValue>>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let kv = Self::kv(&session)?;
            for args in &commands {
                Self::check(kv, args)?;
            }
            kv.run_many(db, &commands, false).await
        }
    }

    /// The one command a [`Yes`] allows, in database `db` on the connection
    /// the app shares for it, the gate asked again first: a yes never
    /// passes a refusal (a read-only connection sends no write).
    pub fn write(
        &self,
        db: u32,
        yes: Yes,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let kv = Self::kv(&session)?;
            let args = spend_one(kv, yes)?;
            kv.run(db, &args, true).await
        }
    }

    /// The one command a [`Yes`] allows, sent only if the key is still as
    /// the dialog showed it (D-180): on a connection of its own (`WATCH` is
    /// the connection's state), `WATCH` the guard's keys, its reads compared,
    /// then `MULTI`, the command and `EXEC`; `UNWATCH` and nothing else when a
    /// read differs. Its connection is closed on every way out.
    pub fn write_if_unchanged(
        &self,
        db: u32,
        yes: Yes,
        guard: Guard,
    ) -> impl Future<Output = Result<Guarded>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let kv = Self::kv(&session)?;
            for check in &guard.checks {
                Self::allowed(kv, &check.read)?;
            }
            let console = kv.console(db).await?;
            let outcome = locked(kv, console.as_ref(), yes, &guard).await;
            console.close().await;
            outcome
        }
    }

    /// One `SCAN` page with each key's `TYPE` and `PTTL`, of one type
    /// (`kind`, one of [`SCAN_TYPES`]) when asked. The scan's commands are
    /// checked as any other (the driver sends them through its own
    /// classifier too); a type word of any other shape is never sent.
    pub fn scan(
        &self,
        db: u32,
        cursor: u64,
        pattern: Option<Vec<u8>>,
        kind: Option<&'static str>,
        count: u32,
    ) -> impl Future<Output = Result<ScanPage>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let kv = Self::kv(&session)?;
            let args = scan_args(cursor, pattern.as_deref(), kind, count).ok_or_else(|| {
                Error::Unsupported("Kerno asks the server only for the types it knows".into())
            })?;
            Self::check(kv, &args)?;
            Self::check(kv, &[b"TYPE".to_vec(), b"k".to_vec()])?;
            Self::check(kv, &[b"PTTL".to_vec(), b"k".to_vec()])?;
            let kind = kind.map(str::as_bytes);
            kv.scan(db, cursor, pattern.as_deref(), kind, count).await
        }
    }

    /// The server as `HELLO` named it: "Valkey 9.2.1", "Redis 8.12.0".
    pub fn server(&self) -> String {
        self.session.server().version.clone()
    }

    /// The database the session opened on (its connection's), where the
    /// administration reads: no second connection for server-wide reads.
    pub fn database(&self) -> u32 {
        (self.session.database())
            .and_then(|db| db.strip_prefix("db ")?.parse().ok())
            .unwrap_or(0)
    }

    /// The one command a [`Yes`] to a [`client_kill`] allows, in database
    /// `db`: anything else is refused before the gate, the gate asked again
    /// first (a read-only connection never sends it).
    pub fn terminate(
        &self,
        db: u32,
        yes: Yes,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let session = self.session.clone();
        async move {
            if !is_client_kill(yes.commands()) {
                return Err(Error::Unsupported(
                    "the administration sends only CLIENT KILL ID with a client's number".into(),
                ));
            }
            let kv = Self::kv(&session)?;
            let args = spend_one(kv, yes)?;
            kv.run(db, &args, true).await
        }
    }

    /// One of Kerno's fixed reads of the server, from [`allowed_admin`].
    pub fn admin(
        &self,
        db: u32,
        read: AdminRead,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let session = self.session.clone();
        async move {
            if !allowed_admin(&read) {
                return Err(Error::Unsupported(
                    "Kerno sends only its own fixed reads of the server here".into(),
                ));
            }
            let kv = Self::kv(&session)?;
            record::admin(kv.server_kind().label(), &read);
            kv.admin(db, read).await
        }
    }
}

/// What the door does with `args` on `kv`'s connection. A read-only one:
/// the server's table read as an allow-list behind Kerno's list of writers
/// (D-169), its asks only for reads (a read-only script, `KEYS`). A
/// read-write one: a read runs, a refusal stays one, anything else asks,
/// saying whether it writes (D-173).
fn gate(kv: &dyn KeyValue, args: &[Vec<u8>]) -> Gate {
    let table = kv.commands();
    let as_read_only = table.classify(args, true);
    if kv.read_only() {
        return match as_read_only {
            CommandClass::Read | CommandClass::ConnectionLocal => Gate::Runs,
            CommandClass::Dangerous(why) => Gate::Asks { why, writes: false },
            // What only read-only refuses says so (`AUTH`, refused on
            // every connection, does not).
            CommandClass::Refused(why) => match table.classify(args, false) {
                CommandClass::Refused(_) => Gate::Refused(format!("{why}.")),
                _ => Gate::Refused(format!("{why}. {READ_ONLY}")),
            },
            CommandClass::Write => Gate::Refused(READ_ONLY.into()),
        };
    }
    let gate = match (table.classify(args, false), as_read_only) {
        (CommandClass::Read | CommandClass::ConnectionLocal, _) => Gate::Runs,
        (CommandClass::Refused(why), _) => Gate::Refused(format!("{why}.")),
        // A read the server counts as dangerous (`KEYS`, `SORT_RO`, a
        // read-only script): asked with its read-only reason, as no write.
        (CommandClass::Dangerous(_), CommandClass::Dangerous(why)) => {
            Gate::Asks { why, writes: false }
        }
        // A dangerous command that changes nothing (`CONFIG GET`, `ACL
        // LIST`): asked for what it is, recorded as a read, never asked as a
        // write nor twice on production (D-180).
        (CommandClass::Dangerous(_), _) if table.changes_nothing(args) => Gate::Asks {
            why: format!(
                "{} changes nothing, but it is an administration command: it can reveal the \
                 server's configuration, its users or its clients",
                command_name(args)
            ),
            writes: false,
        },
        (CommandClass::Dangerous(why), _) => Gate::Asks { why, writes: true },
        (CommandClass::Write, _) => Gate::Asks {
            why: format!("{} writes on the server", command_name(args)),
            writes: true,
        },
    };
    // What the server itself does on its machine, said (D-180).
    match (gate, kerno_core::keyvalue::server_side_effect(args)) {
        (Gate::Asks { why, writes }, Some(effect)) => Gate::Asks {
            why: format!("{why}. {effect}"),
            writes,
        },
        (gate, _) => gate,
    }
}

/// The command `args` names, in upper case (`CONFIG GET` for a container's
/// subcommand).
fn command_name(args: &[Vec<u8>]) -> String {
    let word = |at: usize| String::from_utf8_lossy(&args[at]).to_ascii_uppercase();
    match args.len() {
        0 => String::new(),
        1 => word(0),
        _ if matches!(
            word(0).as_str(),
            "CONFIG"
                | "ACL"
                | "CLIENT"
                | "CLUSTER"
                | "MEMORY"
                | "OBJECT"
                | "SLOWLOG"
                | "LATENCY"
                | "COMMANDLOG"
                | "FUNCTION"
                | "SCRIPT"
                | "MODULE"
                | "XINFO"
        ) =>
        {
            format!("{} {}", word(0), word(1))
        }
        _ => word(0),
    }
}

/// The commands of `yes`, once the gate asked again refuses none of them
/// (a read-only connection never sends a write, whatever was asked):
/// recorded for the tests as they are sent.
fn spend(kv: &dyn KeyValue, yes: Yes) -> Result<Vec<Vec<Vec<u8>>>> {
    let (commands, writes) = yes.spent();
    for args in &commands {
        if let Gate::Refused(why) = gate(kv, args) {
            return Err(match kv.read_only() {
                true => Error::ReadOnly(why),
                false => Error::Unsupported(why),
            });
        }
    }
    let server = kv.server_kind().label();
    for args in &commands {
        match writes {
            true => record::written(server, args),
            false => record::confirmed(server, args),
        }
    }
    Ok(commands)
}

/// The lock of [`Reader::write_if_unchanged`] on `console`'s connection.
async fn locked(
    kv: &dyn KeyValue,
    console: &dyn Console,
    yes: Yes,
    guard: &Guard,
) -> Result<Guarded> {
    let server = kv.server_kind().label();
    let mut watch = vec![b"WATCH".to_vec()];
    watch.extend(guard.keys.iter().cloned());
    record::lock(server, &watch);
    console.run(&watch, false).await?;
    for check in &guard.checks {
        record::sent(server, &check.read);
        let reply = console.run(&check.read, false).await?;
        if !check.expect.holds(&reply) {
            let unwatch = vec![b"UNWATCH".to_vec()];
            record::lock(server, &unwatch);
            let _ = console.run(&unwatch, false).await;
            return Ok(Guarded::Changed(Some(reply)));
        }
    }
    let args = spend_one(kv, yes)?;
    record::lock(server, &[b"MULTI".to_vec()]);
    record::lock(server, &[b"EXEC".to_vec()]);
    exec_outcome(
        console
            .transaction(std::slice::from_ref(&args), true)
            .await?,
    )
}

/// What the `EXEC` of one guarded command answered: its reply, its error,
/// or (nil) nothing run because a watched key changed.
fn exec_outcome(reply: RespValue) -> Result<Guarded> {
    match reply {
        RespValue::Nil => Ok(Guarded::Changed(None)),
        RespValue::Array(replies) => match <[RespValue; 1]>::try_from(replies) {
            Ok([RespValue::Error { code, message }]) => {
                Err(Error::Db(Box::new(kerno_core::error::DbError {
                    message: RespValue::error_text(&message),
                    code: code.map(|code| RespValue::error_text(&code)),
                    ..Default::default()
                })))
            }
            Ok([reply]) => Ok(Guarded::Written(reply)),
            Err(replies) => Err(Error::Protocol(format!(
                "EXEC answered {} replies to one command",
                replies.len()
            ))),
        },
        other => Err(Error::Protocol(format!(
            "EXEC answered {}",
            console::summary(&other)
        ))),
    }
}

/// The one command of `yes`.
fn spend_one(kv: &dyn KeyValue, yes: Yes) -> Result<Vec<Vec<u8>>> {
    match <[_; 1]>::try_from(spend(kv, yes)?) {
        Ok([args]) => Ok(args),
        Err(_) => Err(Error::Unsupported(
            "a yes to several commands is spent by a console's transaction".into(),
        )),
    }
}

/// A console's own connection, behind the door: each command checked as
/// the reader checks, before any byte is sent, and recorded for the tests.
#[derive(Clone)]
pub struct ConsoleDoor {
    session: Arc<dyn Session>,
    console: Arc<dyn Console>,
}

impl std::fmt::Debug for ConsoleDoor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleDoor").finish_non_exhaustive()
    }
}

impl ConsoleDoor {
    /// The database it is in.
    pub fn database(&self) -> u32 {
        self.console.database()
    }

    /// Runs `args` when the door lets them run as they are (a read, a
    /// command about the connection); anything else is never sent from
    /// here: [`ConsoleDoor::write`] takes the user's yes.
    pub fn run(
        &self,
        args: Vec<Vec<u8>>,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let (session, console) = (self.session.clone(), self.console.clone());
        async move {
            let kv = Reader::kv(&session)?;
            match gate(kv, &args) {
                Gate::Runs => record::sent(kv.server_kind().label(), &args),
                Gate::Asks { why, .. } => return Err(Error::Asks(why)),
                Gate::Refused(why) if kv.read_only() => return Err(Error::ReadOnly(why)),
                Gate::Refused(why) => return Err(Error::Unsupported(why)),
            }
            console.run(&args, false).await
        }
    }

    /// Runs what `yes` allows, `MULTI`, the queued commands and `EXEC` as
    /// the user saw them, in one round trip on the console's connection,
    /// the gate asked again for each first; `EXEC`'s reply.
    pub fn transaction(
        &self,
        yes: Yes,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let (session, console) = (self.session.clone(), self.console.clone());
        async move {
            let kv = Reader::kv(&session)?;
            let commands = spend(kv, yes)?;
            let word = |args: Option<&Vec<Vec<u8>>>, word: &[u8]| {
                args.is_some_and(|args| args.len() == 1 && args[0].eq_ignore_ascii_case(word))
            };
            if commands.len() < 2
                || !word(commands.first(), b"MULTI")
                || !word(commands.last(), b"EXEC")
            {
                return Err(Error::Unsupported(
                    "a transaction is MULTI, its commands and EXEC".into(),
                ));
            }
            console
                .transaction(&commands[1..commands.len() - 1], true)
                .await
        }
    }

    /// Runs the one command `yes` allows, the gate asked again first.
    pub fn write(&self, yes: Yes) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let (session, console) = (self.session.clone(), self.console.clone());
        async move {
            let kv = Reader::kv(&session)?;
            let args = spend_one(kv, yes)?;
            console.run(&args, true).await
        }
    }

    /// Whether a command is in flight: what the Stop button follows.
    pub fn is_running(&self) -> bool {
        self.console.is_running()
    }

    /// Stops what runs, from the console's side connection, and says how.
    pub fn stop(&self) -> impl Future<Output = StopOutcome> + Send + 'static {
        let console = self.console.clone();
        async move { console.stop().await }
    }

    /// Closes its connections.
    pub fn close(&self) -> impl Future<Output = ()> + Send + 'static {
        let console = self.console.clone();
        async move { console.close().await }
    }
}

/// The type words a scan may ask the server for (`SCAN … TYPE`, K90 R7):
/// the core types, as `TYPE` answers them. A module's type is filtered from
/// what was read instead ("Other").
pub const SCAN_TYPES: [&str; 6] = ["string", "hash", "list", "set", "zset", "stream"];

/// The `SCAN` a page sends: `SCAN cursor [MATCH pattern] COUNT count [TYPE
/// kind]`; `None` for a type word not in [`SCAN_TYPES`].
pub fn scan_args(
    cursor: u64,
    pattern: Option<&[u8]>,
    kind: Option<&str>,
    count: u32,
) -> Option<Vec<Vec<u8>>> {
    let mut args = vec![b"SCAN".to_vec(), cursor.to_string().into_bytes()];
    if let Some(pattern) = pattern {
        args.extend([b"MATCH".to_vec(), pattern.to_vec()]);
    }
    args.extend([b"COUNT".to_vec(), count.to_string().into_bytes()]);
    if let Some(kind) = kind {
        if !SCAN_TYPES.contains(&kind) {
            return None;
        }
        args.extend([b"TYPE".to_vec(), kind.as_bytes().to_vec()]);
    }
    Some(args)
}

/// `text` as a `SCAN MATCH` pattern that finds exactly that text: the glob
/// characters `* ? [ ] \` escaped. A key name typed in the filter is a
/// name, not a pattern, unless the user asks for one.
pub fn literal_pattern(text: &[u8]) -> Vec<u8> {
    let mut pattern = Vec::with_capacity(text.len() + 2);
    for &byte in text {
        if b"*?[]\\".contains(&byte) {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    pattern
}

/// What the door sent, kept by the tests: every command and fixed read,
/// so that a browsing session can be checked to have read only, and every
/// write to have had its yes.
pub mod record {
    use kerno_core::keyvalue::AdminRead;

    /// One thing sent.
    #[cfg(test)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Sent {
        /// A command, to the server named so (`Valkey`, `Redis`).
        Command(String, Vec<Vec<u8>>),
        /// A read the server's table makes ask, sent once the user said
        /// yes (a console's `EVAL_RO`, `KEYS`).
        Confirmed(String, Vec<Vec<u8>>),
        /// A write, sent with the user's yes to it (D-173).
        Written(String, Vec<Vec<u8>>),
        Admin(String, AdminRead),
        /// The server's lock around a guarded edit (D-180): `WATCH`,
        /// `UNWATCH`, `MULTI`, `EXEC`.
        Lock(String, Vec<Vec<u8>>),
        /// What a failed edit said, its notification's words (D-181).
        Said(String),
    }

    #[cfg(test)]
    static SENT: std::sync::Mutex<Vec<Sent>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn sent(server: &str, args: &[Vec<u8>]) {
        #[cfg(test)]
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Sent::Command(server.to_string(), args.to_vec()));
        #[cfg(not(test))]
        let _ = (server, args);
    }

    pub(super) fn confirmed(server: &str, args: &[Vec<u8>]) {
        #[cfg(test)]
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Sent::Confirmed(server.to_string(), args.to_vec()));
        #[cfg(not(test))]
        let _ = (server, args);
    }

    pub(super) fn written(server: &str, args: &[Vec<u8>]) {
        #[cfg(test)]
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Sent::Written(server.to_string(), args.to_vec()));
        #[cfg(not(test))]
        let _ = (server, args);
    }

    pub(super) fn lock(server: &str, args: &[Vec<u8>]) {
        #[cfg(test)]
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Sent::Lock(server.to_string(), args.to_vec()));
        #[cfg(not(test))]
        let _ = (server, args);
    }

    pub(super) fn said(text: &str) {
        #[cfg(test)]
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Sent::Said(text.to_string()));
        #[cfg(not(test))]
        let _ = text;
    }

    pub(super) fn admin(server: &str, read: &AdminRead) {
        #[cfg(test)]
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Sent::Admin(server.to_string(), read.clone()));
        #[cfg(not(test))]
        let _ = (server, read);
    }

    /// Everything sent since the tests' process started, in order.
    #[cfg(test)]
    pub fn all() -> Vec<Sent> {
        SENT.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_name_is_found_as_written() {
        assert_eq!(
            literal_pattern(b"kerno_test:star*[x]?\\"),
            b"kerno_test:star\\*\\[x\\]\\?\\\\".to_vec()
        );
        assert_eq!(literal_pattern(b"cache:"), b"cache:".to_vec());
    }

    /// K90 R7: a scan asks the server for one type as an exact shape, the
    /// type word one of the core types and the last two arguments; any
    /// other word (a module's, upper case, two words, a word with a line
    /// break) is never sent. Seen failing with the check of `SCAN_TYPES`
    /// taken out (`TYPE hash\r\nFLUSHALL` built).
    #[test]
    fn a_scan_asks_for_one_type_as_an_exact_shape() {
        let words = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|w| w.as_bytes().to_vec()).collect()
        };
        assert_eq!(
            scan_args(0, None, None, PAGE),
            Some(words(&["SCAN", "0", "COUNT", "1000"]))
        );
        assert_eq!(
            scan_args(7, Some(b"*kerno:*"), Some("hash"), PAGE),
            Some(words(&[
                "SCAN", "7", "MATCH", "*kerno:*", "COUNT", "1000", "TYPE", "hash"
            ]))
        );
        for kind in SCAN_TYPES {
            let args = scan_args(0, None, Some(kind), PAGE).unwrap();
            assert_eq!(args[args.len() - 2..], words(&["TYPE", kind]), "{kind}");
        }
        for refused in [
            "ReJSON-RL",
            "HASH",
            "hash string",
            "hash\r\nFLUSHALL",
            "",
            "sorted set",
        ] {
            assert_eq!(scan_args(0, None, Some(refused), PAGE), None, "{refused:?}");
        }
    }

    /// The one door (K90 review): no file of the app but this one reaches a
    /// session's key-value side or a console of it, so every command leaves
    /// through [`Reader`] or its [`ConsoleDoor`] (widened in R3, D-171),
    /// none makes a [`Yes`] (R4, D-173), and none spells a `CLIENT KILL`
    /// (R5, D-175). Tests may (they set up and check the servers).
    #[test]
    fn only_the_reader_reaches_the_key_value_side() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => walk(&path, out),
                    false if path.extension().is_some_and(|ext| ext == "rs") => out.push(path),
                    false => {}
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&src, &mut files);
        let door = src.join("redis").join("mod.rs");
        let tests = src.join("ui_tests");
        let mut reached = Vec::new();
        for file in files {
            if file == door || file.starts_with(&tests) || file.ends_with("ui_tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            // The core's console, named or imported (`use …keyvalue::{…,
            // Console}` across lines), or a console opened past the reader.
            let imports_console = text.split("use kerno_core::keyvalue").skip(1).any(|rest| {
                rest.split(';')
                    .next()
                    .unwrap_or_default()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|word| word == "Console")
            });
            let console = imports_console
                || text.contains("dyn Console")
                || text.contains("keyvalue::Console")
                || text.contains(".console(");
            // A yes made anywhere but in `ask` (D-173): the compiler
            // refuses the struct's private fields; this says it in words,
            // and catches a second way of making one.
            let yes = text.contains("Yes {") || text.contains("fn spent(");
            // A client kill built anywhere but in `client_kill` (R5,
            // D-175): the administration's one write has one maker. (The
            // palette's keyword "kill" is a word, not a command.)
            let kill = text.contains("\"KILL\"") || text.to_ascii_lowercase().contains("b\"kill\"");
            if text.contains("key_value()") || text.contains("KeyValue") || console || yes || kill {
                reached.push(file.display().to_string());
            }
        }
        assert!(reached.is_empty(), "outside the Reader: {reached:#?}");
    }

    /// Kerno's fixed reads, each an exact shape (D-164, widened by R5,
    /// D-175): what it sends, and the near misses refused. Seen failing
    /// with `ConfigGet` allowed for any pattern (`requirepass` passed).
    #[test]
    fn only_the_preview_s_fixed_reads_are_sent() {
        let words = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|w| w.as_bytes().to_vec()).collect()
        };
        let allowed = [
            (
                AdminRead::Info(Some("keyspace".into())),
                words(&["INFO", "keyspace"]),
            ),
            (
                AdminRead::Info(Some("everything".into())),
                words(&["INFO", "everything"]),
            ),
            (
                AdminRead::ConfigGet("databases".into()),
                words(&["CONFIG", "GET", "databases"]),
            ),
            (
                AdminRead::ConfigGet("*".into()),
                words(&["CONFIG", "GET", "*"]),
            ),
            (AdminRead::ClientList, words(&["CLIENT", "LIST"])),
            (
                AdminRead::SlowlogGet(LOG_COUNT),
                words(&["SLOWLOG", "GET", "128"]),
            ),
            (
                AdminRead::CommandlogGet(LOG_COUNT, "slow".into()),
                words(&["COMMANDLOG", "GET", "128", "slow"]),
            ),
            (
                AdminRead::CommandlogGet(LOG_COUNT, "large-request".into()),
                words(&["COMMANDLOG", "GET", "128", "large-request"]),
            ),
            (
                AdminRead::CommandlogGet(LOG_COUNT, "large-reply".into()),
                words(&["COMMANDLOG", "GET", "128", "large-reply"]),
            ),
        ];
        for (read, args) in allowed {
            assert!(allowed_admin(&read), "{read:?}");
            assert_eq!(read.args(), args, "{read:?}");
        }
        for refused in [
            AdminRead::Info(None),
            AdminRead::Info(Some("server clients".into())),
            AdminRead::Info(Some("Everything".into())),
            AdminRead::Info(Some("keyspace\r\nFLUSHALL".into())),
            AdminRead::ConfigGet("requirepass".into()),
            AdminRead::ConfigGet("*pass*".into()),
            AdminRead::ConfigGet("databases*".into()),
            AdminRead::ConfigGet("* requirepass".into()),
            AdminRead::SlowlogGet(10),
            AdminRead::SlowlogGet(0),
            AdminRead::CommandlogGet(10, "slow".into()),
            AdminRead::CommandlogGet(LOG_COUNT, "SLOW".into()),
            AdminRead::CommandlogGet(LOG_COUNT, "slow large-reply".into()),
            AdminRead::MemoryUsage(kerno_core::keyvalue::KeyName(b"k".to_vec())),
        ] {
            assert!(!allowed_admin(&refused), "{refused:?}");
        }
    }

    /// D-180: a guarded edit's `EXEC`. Nil (a watched key changed between
    /// the checks and the write: nothing ran) is a refusal, never a reply of
    /// the command (which the tab would read as "nothing written" or as a
    /// taken name); an error inside it is the command's error. Seen failing
    /// with the nil arm made `Written(Nil)`.
    #[test]
    fn a_nil_exec_is_a_change_never_the_command_s_reply() {
        assert_eq!(
            exec_outcome(RespValue::Nil).unwrap(),
            Guarded::Changed(None)
        );
        assert_eq!(
            exec_outcome(RespValue::Array(vec![RespValue::Int(0)])).unwrap(),
            Guarded::Written(RespValue::Int(0))
        );
        let error = RespValue::Error {
            code: Some("WRONGTYPE".into()),
            message: "Operation against a key holding the wrong kind of value".into(),
        };
        let failed = exec_outcome(RespValue::Array(vec![error])).unwrap_err();
        assert_eq!(
            failed.db().and_then(|db| db.code.as_deref()),
            Some("WRONGTYPE")
        );
        for odd in [
            RespValue::Array(vec![]),
            RespValue::Array(vec![RespValue::Okay, RespValue::Okay]),
            RespValue::Okay,
        ] {
            assert!(matches!(exec_outcome(odd), Err(Error::Protocol(_))));
        }
    }

    /// D-180: what a guard's read must answer, in both protocols (a score
    /// as a bulk in RESP2, a double in RESP3; a type as a status).
    #[test]
    fn a_guard_compares_what_the_dialog_showed() {
        let bulk = |text: &str| RespValue::Bulk(text.as_bytes().to_vec());
        assert!(Expect::Kind(KeyKind::Hash).holds(&RespValue::Simple("hash".into())));
        assert!(!Expect::Kind(KeyKind::Hash).holds(&RespValue::Simple("list".into())));
        assert!(!Expect::Kind(KeyKind::Hash).holds(&RespValue::Simple("none".into())));
        assert!(Expect::Bytes(b"v".to_vec()).holds(&bulk("v")));
        assert!(!Expect::Bytes(b"v".to_vec()).holds(&bulk("w")));
        assert!(!Expect::Bytes(b"v".to_vec()).holds(&RespValue::Nil));
        assert!(Expect::Score(1.5).holds(&bulk("1.5")));
        assert!(Expect::Score(1.5).holds(&RespValue::Double(1.5)));
        assert!(Expect::Score(f64::INFINITY).holds(&bulk("inf")));
        assert!(!Expect::Score(1.5).holds(&bulk("2")));
        assert!(!Expect::Score(1.5).holds(&RespValue::Nil));
        assert!(Expect::Int(0).holds(&RespValue::Int(0)));
        assert!(!Expect::Int(0).holds(&RespValue::Int(1)));
        assert!(Expect::Items.holds(&RespValue::Array(vec![RespValue::Nil])));
        assert!(!Expect::Items.holds(&RespValue::Array(vec![])));
        assert!(Expect::Present.holds(&bulk("1")));
        assert!(!Expect::Present.holds(&RespValue::Nil));
    }

    /// The administration's one write is `CLIENT KILL ID <number>`, words
    /// fixed (D-175): anything else a yes could hold is not that shape.
    /// Seen failing with the id's round trip left out (`007` passed).
    #[test]
    fn the_one_write_of_the_administration_is_a_client_kill() {
        let words = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|w| w.as_bytes().to_vec()).collect()
        };
        assert_eq!(client_kill(42), words(&["CLIENT", "KILL", "ID", "42"]));
        assert!(is_client_kill(&[client_kill(42)]));
        assert!(is_client_kill(&[client_kill(u64::MAX)]));
        for refused in [
            vec![],
            vec![client_kill(1), client_kill(2)],
            vec![words(&["CLIENT", "KILL", "ID", "007"])],
            vec![words(&["CLIENT", "KILL", "ID", "-1"])],
            vec![words(&["CLIENT", "KILL", "ID", "1", "SKIPME", "no"])],
            vec![words(&["CLIENT", "KILL", "ADDR", "127.0.0.1:1"])],
            vec![words(&["client", "kill", "id", "1"])],
            vec![words(&["CLIENT", "KILL", "ID", "1 2"])],
            vec![words(&["CLIENT", "KILL", "ID"])],
            vec![words(&["FLUSHALL"])],
        ] {
            assert!(!is_client_kill(&refused), "{refused:?}");
        }
    }
}
