//! Redis and Valkey in the app (K90): the key browser of the sidebar
//! ([`tree`], part R2, D-164), a tab per key ([`key_tab`]) and the command
//! console ([`console`], part R3, D-171). Nothing here writes: every command
//! leaves through [`Reader`] (or the [`ConsoleDoor`] it opens), which sends
//! only what the server's own command table counts as a read on a read-only
//! connection, whatever the connection's switch says, and Kerno's fixed
//! reads of the server ([`allowed_admin`]).

pub mod browse;
pub mod console;
mod filter_dialog;
pub mod key_tab;
pub mod tree;

use std::future::Future;
use std::sync::Arc;

use kerno_core::keyvalue::{
    AdminRead, CommandClass, CommandDocs, Console, KeyValue, RespValue, ScanPage, StopOutcome,
};
use kerno_core::{Error, Result, Session};

/// How many keys a `SCAN` page asks for, and how many items a page of a
/// key's values holds.
pub const PAGE: u32 = 1000;

/// What Kerno says where a user would look for a way to write: true of
/// this version, no promise of the next.
pub const BROWSE_ONLY: &str = "This version of Kerno only reads on Redis and Valkey: it has no \
                               way to edit keys or to send a command that writes.";

/// What the console's door does with a command before anything is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// A read, or a command about the connection: sent as it is.
    Runs,
    /// Sent once the user said yes to this reason (a read-only script, a
    /// read the server counts as dangerous).
    Asks(String),
    /// Never sent on a read-only connection, for this reason.
    Refused(String),
}

/// The only fixed administrative reads the preview sends: the keyspace's
/// counts and the number of databases (`CONFIG GET databases`, which a user
/// without `@admin` is refused: then 16 are listed). `MEMORY USAGE` and
/// `OBJECT ENCODING` are reads of the command table and go as commands.
pub fn allowed_admin(read: &AdminRead) -> bool {
    match read {
        AdminRead::Info(Some(section)) => section == "keyspace",
        AdminRead::ConfigGet(pattern) => pattern == "databases",
        _ => false,
    }
}

/// The one door the preview's commands go through: a session's key-value
/// side, sending a command only when the server's table counts it as a
/// read on a read-only connection (or as one of the connection-local
/// commands). The session itself is read-only too (the connection's
/// connector opens Redis sessions read-only, D-164): two locks.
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
    /// table, else why not: checked before anything is sent.
    fn check(kv: &dyn KeyValue, args: &[Vec<u8>]) -> Result<()> {
        match kv.commands().classify(args, true) {
            CommandClass::Read | CommandClass::ConnectionLocal => {
                record::sent(kv.server_kind().label(), args);
                Ok(())
            }
            CommandClass::Refused(why) | CommandClass::Dangerous(why) => Err(Error::ReadOnly(why)),
            CommandClass::Write => Err(Error::ReadOnly(BROWSE_ONLY.into())),
        }
    }

    /// What the console's door does with `args`: the same read-only rule
    /// as every other command of the app, said before anything is sent.
    pub fn gate(&self, args: &[Vec<u8>]) -> Gate {
        match Self::kv(&self.session) {
            Ok(kv) => gate(kv, args),
            Err(error) => Gate::Refused(error.to_string()),
        }
    }

    /// Whether `args` is refused on every connection, read-write too
    /// (`AUTH`, `SELECT`, `MONITOR`): its refusal is not about this version
    /// reading only.
    pub fn refused_everywhere(&self, args: &[Vec<u8>]) -> bool {
        Self::kv(&self.session).is_ok_and(|kv| {
            matches!(
                kv.commands().classify(args, false),
                CommandClass::Refused(_)
            )
        })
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
    /// it sends goes through the same check as this reader's.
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
            CommandClass::Refused(why) | CommandClass::Dangerous(why) => Err(why),
            CommandClass::Write => Err(BROWSE_ONLY.into()),
        }
    }

    /// One command in database `db`, once it is checked.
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

    /// Several commands in one round trip, every one checked before any is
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

    /// One `SCAN` page with each key's `TYPE` and `PTTL`. The scan's
    /// commands are checked as any other (the driver sends them through
    /// its own classifier too).
    pub fn scan(
        &self,
        db: u32,
        cursor: u64,
        pattern: Option<Vec<u8>>,
        count: u32,
    ) -> impl Future<Output = Result<ScanPage>> + Send + 'static {
        let session = self.session.clone();
        async move {
            let kv = Self::kv(&session)?;
            let mut args = vec![b"SCAN".to_vec(), cursor.to_string().into_bytes()];
            if let Some(pattern) = &pattern {
                args.extend([b"MATCH".to_vec(), pattern.clone()]);
            }
            args.extend([b"COUNT".to_vec(), count.to_string().into_bytes()]);
            Self::check(kv, &args)?;
            Self::check(kv, &[b"TYPE".to_vec(), b"k".to_vec()])?;
            Self::check(kv, &[b"PTTL".to_vec(), b"k".to_vec()])?;
            kv.scan(db, cursor, pattern.as_deref(), count).await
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
                return Err(Error::ReadOnly(BROWSE_ONLY.into()));
            }
            let kv = Self::kv(&session)?;
            record::admin(kv.server_kind().label(), &read);
            kv.admin(db, read).await
        }
    }
}

/// What the door does with `args` on `kv`'s table: read-only, whatever the
/// connection's switch says.
fn gate(kv: &dyn KeyValue, args: &[Vec<u8>]) -> Gate {
    match kv.commands().classify(args, true) {
        CommandClass::Read | CommandClass::ConnectionLocal => Gate::Runs,
        CommandClass::Dangerous(why) => Gate::Asks(why),
        CommandClass::Refused(why) => Gate::Refused(why),
        CommandClass::Write => Gate::Refused(BROWSE_ONLY.into()),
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

    /// Runs `args` once the door let them through: a command it refuses is
    /// never sent ([`Error::ReadOnly`]), one it asks about only when
    /// `confirmed` ([`Error::Asks`]).
    pub fn run(
        &self,
        args: Vec<Vec<u8>>,
        confirmed: bool,
    ) -> impl Future<Output = Result<RespValue>> + Send + 'static {
        let (session, console) = (self.session.clone(), self.console.clone());
        async move {
            let kv = Reader::kv(&session)?;
            let server = kv.server_kind().label().to_string();
            match gate(kv, &args) {
                Gate::Runs => record::sent(&server, &args),
                Gate::Asks(_) if confirmed => record::confirmed(&server, &args),
                Gate::Asks(why) => return Err(Error::Asks(why)),
                Gate::Refused(why) => return Err(Error::ReadOnly(why)),
            }
            console.run(&args, confirmed).await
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

/// What the preview sent, kept by the tests: every command and fixed read,
/// so that a whole browsing session can be checked to have read only.
pub mod record {
    use kerno_core::keyvalue::AdminRead;

    /// One thing sent.
    #[cfg(test)]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Sent {
        /// A command, to the server named so (`Valkey`, `Redis`).
        Command(String, Vec<Vec<u8>>),
        /// A command the server's table makes ask, sent once the user said
        /// yes (a console's `EVAL_RO`, `KEYS`).
        Confirmed(String, Vec<Vec<u8>>),
        Admin(String, AdminRead),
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

    /// The one door (K90 review): no file of the app but this one reaches a
    /// session's key-value side or a console of it, so every command leaves
    /// through [`Reader`] or its [`ConsoleDoor`] (widened in R3, D-171).
    /// Tests may (they set up and check the servers).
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
            if text.contains("key_value()") || text.contains("KeyValue") || console {
                reached.push(file.display().to_string());
            }
        }
        assert!(reached.is_empty(), "outside the Reader: {reached:#?}");
    }

    #[test]
    fn only_the_preview_s_fixed_reads_are_sent() {
        assert!(allowed_admin(&AdminRead::Info(Some("keyspace".into()))));
        assert!(allowed_admin(&AdminRead::ConfigGet("databases".into())));
        for refused in [
            AdminRead::Info(None),
            AdminRead::ConfigGet("*".into()),
            AdminRead::ClientList,
            AdminRead::SlowlogGet(10),
        ] {
            assert!(!allowed_admin(&refused), "{refused:?}");
        }
    }
}
