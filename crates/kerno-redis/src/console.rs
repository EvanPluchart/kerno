//! A console: its own connection to one database, which a blocking
//! command, a script or `MULTI` may hold without stopping the rest of
//! Kerno, and a Stop sent from a side connection (database 0, so that it
//! needs no `SELECT`, which Redis 8 refuses while a script is busy).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use kerno_core::keyvalue::{CommandClass, CommandTable, Console, RespValue, StopOutcome};
use kerno_core::{Error, Result};

use crate::connect::{self, Link, Setup, Target, command_error, db_error};
use crate::session::{gate, send};
use crate::value::resp;

/// What the console's connection is running, for Stop.
#[derive(Clone)]
struct Running {
    /// Which run of the console it is.
    seq: u64,
    kind: Kind,
    /// The server's id of the connection it runs on.
    id: Option<i64>,
    /// That connection, not kept alive by this: a Stop that closes it
    /// must close it for good.
    link: Weak<Link>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Flagged `blocking` (`BLPOP`, `XREAD`, `WAIT`): `CLIENT UNBLOCK`.
    Blocking,
    /// `EVAL`, `EVALSHA` and their `_RO`: `SCRIPT KILL`.
    Script,
    /// `FCALL`, `FCALL_RO`: `FUNCTION KILL`.
    Function,
    /// Anything else: one command, which Redis cannot stop.
    Other,
}

/// Kerno's console on a Redis or Valkey server.
pub struct RedisConsole {
    target: Arc<Target>,
    table: Arc<CommandTable>,
    read_only: bool,
    db: u32,
    /// `None` once a Stop closed it: the next command opens a new one.
    link: Mutex<Option<Arc<Link>>>,
    /// Database 0 of the same user, for Stop; opened with the console.
    side: tokio::sync::Mutex<Option<Link>>,
    running: Mutex<Option<Running>>,
    /// The connection a `WATCH` was sent on, until `EXEC` or `UNWATCH`: a
    /// transaction refuses to run on another one (the watch is gone).
    watched: Mutex<Option<Weak<Link>>>,
    /// One command at a time.
    turn: tokio::sync::Mutex<()>,
    runs: AtomicU64,
}

impl RedisConsole {
    pub(crate) async fn open(
        target: Arc<Target>,
        table: Arc<CommandTable>,
        read_only: bool,
        db: u32,
    ) -> Result<Self> {
        let link = Self::connect(&target, read_only, db).await?;
        // A side connection that cannot be opened now is tried again at Stop.
        let side = connect::open(&target, 0, side_setup())
            .await
            .ok()
            .map(|(link, _)| link);
        Ok(Self {
            target,
            table,
            read_only,
            db,
            link: Mutex::new(Some(Arc::new(link))),
            side: tokio::sync::Mutex::new(side),
            running: Mutex::new(None),
            watched: Mutex::new(None),
            turn: tokio::sync::Mutex::new(()),
            runs: AtomicU64::new(0),
        })
    }

    async fn connect(target: &Target, read_only: bool, db: u32) -> Result<Link> {
        let setup = Setup {
            hello: false,
            no_touch: read_only,
        };
        Ok(connect::open(target, db, setup).await?.0)
    }

    fn kind(&self, args: &[Vec<u8>]) -> Kind {
        let Some(info) = self.table.lookup(args) else {
            return Kind::Other;
        };
        match info.name.as_str() {
            "eval" | "evalsha" | "eval_ro" | "evalsha_ro" => Kind::Script,
            "fcall" | "fcall_ro" => Kind::Function,
            _ if info.flags.iter().any(|flag| flag == "blocking") => Kind::Blocking,
            _ => Kind::Other,
        }
    }

    /// Sends `words` on the side connection, opening it again once if it
    /// is missing or gone.
    async fn side(&self, words: &[&str]) -> Result<RespValue> {
        let args: Vec<Vec<u8>> = words.iter().map(|w| w.as_bytes().to_vec()).collect();
        let mut side = self.side.lock().await;
        if side.as_ref().is_none_or(Link::is_gone) {
            *side = Some(connect::open(&self.target, 0, side_setup()).await?.0);
        }
        let link = side.as_mut().expect("opened above");
        send(&mut link.con.clone(), &args).await
    }

    /// Closes the console's connection, so that the server frees what it
    /// ran (verified: within 22 to 24 ms for a blocked client).
    fn disconnect(&self, running: &Running) {
        let mut link = self.link.lock().expect("console lock");
        if link
            .as_ref()
            .is_some_and(|current| Weak::ptr_eq(&Arc::downgrade(current), &running.link))
        {
            *link = None;
        }
    }
}

fn side_setup() -> Setup {
    Setup {
        hello: false,
        no_touch: false,
    }
}

#[async_trait]
impl Console for RedisConsole {
    fn database(&self) -> u32 {
        self.db
    }

    fn classify(&self, args: &[Vec<u8>]) -> CommandClass {
        self.table.classify(args, self.read_only)
    }

    async fn run(&self, args: &[Vec<u8>], confirmed: bool) -> Result<RespValue> {
        gate(&self.table, args, self.read_only, confirmed)?;
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::Unsupported(BUSY.into()));
        };
        let link = self.current_link().await?;
        let watch = Arc::downgrade(&link);
        let mut con = self.start(args, link);
        let reply = send(&mut con, args).await;
        if reply.is_ok() {
            let mut watched = self.watched.lock().expect("console lock");
            match args.first().map(|word| word.to_ascii_lowercase()) {
                Some(word) if word == b"watch" => *watched = Some(watch),
                Some(word) if word == b"unwatch" => *watched = None,
                _ => {}
            }
        }
        self.finish(reply)
    }

    async fn transaction(&self, commands: &[Vec<Vec<u8>>], confirmed: bool) -> Result<RespValue> {
        let words = |word: &[u8]| vec![word.to_vec()];
        let all: Vec<Vec<Vec<u8>>> = std::iter::once(words(b"MULTI"))
            .chain(commands.iter().cloned())
            .chain(std::iter::once(words(b"EXEC")))
            .collect();
        for args in &all {
            gate(&self.table, args, self.read_only, confirmed)?;
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::Unsupported(BUSY.into()));
        };
        let link = self.current_link().await?;
        // EXEC ends the watch, run or not.
        let watched = self.watched.lock().expect("console lock").take();
        if watched.is_some_and(|watched| !Weak::ptr_eq(&watched, &Arc::downgrade(&link))) {
            return Err(Error::Unsupported(
                "the console's connection was lost after WATCH, and its watch with it: nothing \
                 was sent. Run WATCH again, then the transaction."
                    .into(),
            ));
        }
        let mut pipe = redis::pipe();
        for args in &all {
            let mut cmd = redis::Cmd::new();
            for arg in args {
                cmd.arg(arg.as_slice());
            }
            pipe.add_command(cmd);
        }
        let mut con = self.start(&all[0], link);
        let replies = con
            .send_packed_commands(&pipe, 0, all.len())
            .await
            .map_err(|error| command_error(&error));
        let reply = replies.and_then(|replies| {
            // A command the server refused as it was queued (a replica's
            // `READONLY`, a cluster's `MOVED`, `OOM`) makes `EXEC` answer
            // `EXECABORT`: what is said is that command's own refusal, in its
            // words (D-181), not "previous errors".
            let queued =
                (replies.iter().take(replies.len().saturating_sub(1))).find_map(
                    |reply| match reply {
                        redis::Value::ServerError(error) => Some(error.clone()),
                        _ => None,
                    },
                );
            match replies.into_iter().last() {
                Some(redis::Value::ServerError(error)) => {
                    let error = match queued {
                        Some(queued) if error.code() == "EXECABORT" => queued,
                        _ => error,
                    };
                    Err(db_error(error.code(), error.details().unwrap_or_default()).into())
                }
                Some(value) => Ok(resp(value)),
                None => Err(Error::Protocol("no reply to EXEC".into())),
            }
        });
        self.finish(reply)
    }

    fn is_running(&self) -> bool {
        self.running.lock().expect("console lock").is_some()
    }

    async fn stop(&self) -> StopOutcome {
        let Some(running) = self.running.lock().expect("console lock").clone() else {
            return StopOutcome::NothingRunning;
        };
        // A Stop that reaches the server before the command does finds
        // nothing there to stop: asked again while this same command is
        // still in flight, for a bounded time (as Oracle's late break, D-159).
        let deadline = Instant::now() + LATE_START_WAIT;
        loop {
            if let Some(outcome) = self.stop_once(&running).await {
                return outcome;
            }
            if !self.still_running(running.seq) {
                return StopOutcome::NothingRunning;
            }
            if Instant::now() >= deadline {
                return match running.kind {
                    Kind::Blocking => {
                        self.disconnect(&running);
                        StopOutcome::Disconnected(
                            "The server did not report the command as blocked.".into(),
                        )
                    }
                    _ => StopOutcome::CannotStop(
                        "The server runs no script for this console yet (another client's may \
                         hold it): press Stop again once it starts."
                            .into(),
                    ),
                };
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    async fn close(&self) {
        *self.link.lock().expect("console lock") = None;
        *self.side.lock().await = None;
    }
}

/// How long Stop asks again while the server has not seen the command yet.
const LATE_START_WAIT: Duration = Duration::from_secs(1);

/// What a second command says while one runs.
const BUSY: &str = "the console runs one command at a time: stop the one running first";

impl RedisConsole {
    /// The console's connection, opened again when a Stop closed it or the
    /// server dropped it.
    async fn current_link(&self) -> Result<Arc<Link>> {
        let current = self.link.lock().expect("console lock").clone();
        Ok(match current {
            Some(link) if !link.is_gone() => link,
            _ => {
                let link = Arc::new(Self::connect(&self.target, self.read_only, self.db).await?);
                *self.link.lock().expect("console lock") = Some(link.clone());
                link
            }
        })
    }

    /// Marks `args` as running on `link`, for Stop, and gives the handle to
    /// send on. The link itself is dropped here, so that a Stop that closes
    /// the connection closes it for good.
    fn start(&self, args: &[Vec<u8>], link: Arc<Link>) -> redis::aio::MultiplexedConnection {
        let running = Running {
            seq: self.runs.fetch_add(1, Ordering::SeqCst),
            kind: self.kind(args),
            id: link.id,
            link: Arc::downgrade(&link),
        };
        *self.running.lock().expect("console lock") = Some(running);
        link.con.clone()
    }

    /// The reply of what [`Self::start`] marked, as Stop left it.
    fn finish(&self, reply: Result<RespValue>) -> Result<RespValue> {
        let stopped = self.link.lock().expect("console lock").is_none();
        *self.running.lock().expect("console lock") = None;
        match reply {
            // `CLIENT UNBLOCK … ERROR`: released by Stop. What a command took
            // before it was released comes back as its reply instead.
            Err(Error::Db(error)) if error.code.as_deref() == Some("UNBLOCKED") => {
                Err(Error::Cancelled)
            }
            Err(_) if stopped => Err(Error::Cancelled),
            reply => reply,
        }
    }

    fn still_running(&self, seq: u64) -> bool {
        self.running
            .lock()
            .expect("console lock")
            .as_ref()
            .is_some_and(|running| running.seq == seq)
    }

    /// One attempt; `None` when the server found nothing to stop.
    async fn stop_once(&self, running: &Running) -> Option<StopOutcome> {
        let refused = |error: &Error, words: &str| match error.db() {
            Some(db) if db.code.as_deref() == Some("NOPERM") => format!("{words} ({})", db.message),
            _ => format!("{words} ({error})"),
        };
        Some(match running.kind {
            Kind::Blocking => {
                let Some(id) = running.id else {
                    self.disconnect(running);
                    return Some(StopOutcome::Disconnected(
                        "Kerno does not know this connection's id on the server.".into(),
                    ));
                };
                match self
                    .side(&["CLIENT", "UNBLOCK", &id.to_string(), "ERROR"])
                    .await
                {
                    Ok(RespValue::Int(1)) => StopOutcome::Unblocked,
                    // Not blocked: not there yet, or ended (its reply says how).
                    Ok(_) => return None,
                    Err(error) => {
                        self.disconnect(running);
                        StopOutcome::Disconnected(refused(
                            &error,
                            "The server did not release the blocked command.",
                        ))
                    }
                }
            }
            Kind::Script | Kind::Function => {
                let words = match running.kind {
                    Kind::Script => ["SCRIPT", "KILL"],
                    _ => ["FUNCTION", "KILL"],
                };
                match self.side(&words).await {
                    Ok(_) => StopOutcome::ScriptKilled,
                    Err(Error::Db(error)) if error.code.as_deref() == Some("NOTBUSY") => {
                        return None;
                    }
                    Err(Error::Db(error)) if error.code.as_deref() == Some("UNKILLABLE") => {
                        StopOutcome::CannotStop(
                            "The script has already written, so the server will not stop it: it \
                             runs to its end (only SHUTDOWN NOSAVE, which stops the server, ends \
                             it sooner)."
                                .into(),
                        )
                    }
                    Err(error) => StopOutcome::CannotStop(refused(
                        &error,
                        "The script could not be stopped: it runs to its end.",
                    )),
                }
            }
            Kind::Other => StopOutcome::CannotStop(
                "Redis runs one command at a time: this one cannot be stopped, and ends on its \
                 own."
                    .into(),
            ),
        })
    }
}
