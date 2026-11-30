//! Redis and Valkey in the app, as a preview that browses (K90, part R2,
//! D-164): the key browser of the sidebar ([`tree`]) and a tab per key
//! ([`key_tab`]). Nothing here writes: every command leaves through
//! [`Reader`], which sends only what the server's own command table counts
//! as a read on a read-only connection, whatever the connection's switch
//! says, and Kerno's fixed reads of the server ([`allowed_admin`]).

pub mod browse;
mod filter_dialog;
pub mod key_tab;
pub mod tree;

use std::future::Future;
use std::sync::Arc;

use kerno_core::keyvalue::{AdminRead, CommandClass, KeyValue, RespValue, ScanPage};
use kerno_core::{Error, Result, Session};

/// How many keys a `SCAN` page asks for, and how many items a page of a
/// key's values holds.
pub const PAGE: u32 = 1000;

/// What the preview says where a user would look for a way to write or
/// to type a command.
pub const BROWSE_ONLY: &str = "This preview of Redis only reads: editing keys and the command \
                               console come in a later version of Kerno.";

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
    /// session's key-value side, so every command leaves through
    /// [`Reader`]. Tests may (they set up and check the servers).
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
            if text.contains("key_value()") || text.contains("KeyValue") {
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
