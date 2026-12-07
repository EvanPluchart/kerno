//! An Oracle session: one connection, owned by a thread of its own (D-102's
//! pattern, `kerno-sqlite`). oracledb is blocking and every call holds the
//! client's lock, so every call is a job sent to that thread; a statement's
//! rows go to the sink from there, and the thread waits in
//! [`ExecSink::end_row`] when the consumer has not asked for more: nothing is
//! fetched ahead of demand but the driver's own batch (K89, D-155).
//!
//! After each statement one anonymous block reads what the driver does not
//! pass on: `DBMS_OUTPUT`'s lines (the notices), whether a transaction is
//! open (`DBMS_TRANSACTION.LOCAL_TRANSACTION_ID`), the current schema, and on
//! a read-only session whether it still is. Oracle is always in a
//! transaction of its own making: unless a `SET TRANSACTION` began one (the
//! dialect's `begin_sql`), the session commits after each statement, which
//! is Kerno's auto-commit.
//!
//! Stop ([`Session::cancel`], never waiting): `ALTER SYSTEM CANCEL SQL` from
//! a side connection when the user holds `ALTER SYSTEM`; else the interrupt
//! marker written by Kerno's relay ([`crate::relay`]), and when the statement
//! is waiting (a lock, a sleep: Oracle reads the marker only once the wait
//! ends) the relay's sockets are closed after [`WAIT_GRACE`] and a new
//! connection replaces the old one, said in a notice.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::dialect::Dialect;
use kerno_core::exec::{self, ExecSink, Notice, Notifier, RowLimit, Stopped};
use kerno_core::schema::{
    Change, DatabaseInfo, Dependent, ExtensionInfo, ObjectRef, SchemaInfo, SchemaObjects,
    ServerInfo, TableRef, TableStructure,
};
use kerno_core::sql::{Catalog, LexRules, TokenKind, lex};
use kerno_core::{AdminView, Column, DbError, Engine, Error, Result, Session, TxState};
use oracledb::{Connection, ErrorKind, Metadata};
use tokio::runtime::Handle;
use tokio::sync::Notify;

use crate::connect::{self, Link, chain, server_error};
use crate::dialect::{OracleDialect, READ_ONLY_SESSION};
use crate::relay::Relay;
use crate::{admin, ddl, introspect, plan, types};

/// How long a statement interrupted by the marker has to end before Kerno
/// takes it for a wait (a lock, `DBMS_SESSION.SLEEP`), closes the
/// connection and opens a new one. A running statement or a fetch ends
/// within milliseconds of the marker (verified: 2 ms).
pub const WAIT_GRACE: Duration = Duration::from_secs(3);

/// Rows of the first fetch, then of each one after: bounded, so that memory
/// grows with what was asked.
const FIRST_FETCH: u32 = 64;
const FETCH: u32 = 500;

/// The longest a `CANCEL SQL` may wait for the server (the driver's call
/// timeout on the side connection): it holds the lock that the statement's
/// end waits for, so a server that stopped answering would hold the
/// session's thread for ever (review of K89).
const SIDE_CALL_TIMEOUT: Duration = Duration::from_secs(3);

/// How long Kerno waits for a `CANCEL SQL` that came too late for its
/// statement to reach the session: the server answers it before it delivers
/// it, and it then fails whatever call comes next once (review of K89).
const LATE_BREAK_WAIT: Duration = Duration::from_secs(1);

/// Characters of `DBMS_OUTPUT` read in one round trip; more are read in
/// the next.
const OUTPUT_PIECE: u32 = 1_000_000;

/// Work for the thread that owns the connection.
type Job = Box<dyn FnOnce(&mut Option<Link>) + Send>;

/// What the session last learnt of the server.
#[derive(Debug, Clone, Default)]
struct State {
    tx: TxState,
    /// A `SET TRANSACTION` began the open transaction: no commit after each
    /// statement until it ends.
    explicit: bool,
    schema: Option<String>,
    /// The open transaction's undo records (`V$TRANSACTION.USED_UREC`),
    /// when the user may read them: what tells a cancelled write the server
    /// kept from one it undid (D-161).
    undo: Option<i64>,
}

impl State {
    /// Whether the user has a transaction of their own open: one they began
    /// (`SET TRANSACTION`, manual mode), or work Kerno has not committed.
    fn users_transaction(&self) -> bool {
        self.explicit || self.tx != TxState::Idle
    }
}

/// What [`Session::cancel`] and the owner thread share.
#[derive(Default)]
struct Shared {
    state: StdMutex<State>,
    /// The current connection's relay (none over TCPS).
    relay: StdMutex<Option<Arc<Relay>>>,
    /// The current connection's session id and serial number.
    ids: StdMutex<(usize, usize)>,
    running: AtomicBool,
    /// Counts statements: a cancel meant for one never reaches the next.
    generation: AtomicU64,
    asked: AtomicBool,
    asked_now: Notify,
    /// Held by a `CANCEL SQL` from its check of the statement to the
    /// server's answer, and by a statement's end: no cancel meant for one
    /// statement reaches the next.
    inflight: StdMutex<()>,
    /// A `CANCEL SQL` was sent since the statement started.
    break_sent: AtomicBool,
    /// What a replaced connection lost, when nobody was left to hear it.
    unheard: StdMutex<Option<Notice>>,
    /// [`Session::close`] was called: a connection it closed under a
    /// running statement is not replaced.
    closed: AtomicBool,
    /// Notices of the running statement, from outside its sink: what a Stop
    /// says while the statement it could not end yet still runs.
    notifier: StdMutex<Option<Notifier>>,
    /// The running statement's Stop said it was still stopping (D-161).
    stopping: AtomicBool,
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    fn state(&self) -> State {
        lock(&self.state).clone()
    }

    fn start(&self) -> u64 {
        self.asked.store(false, Ordering::Release);
        self.stopping.store(false, Ordering::Release);
        self.running.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Ends a statement, once no `CANCEL SQL` is under way; whether one was
    /// sent for it. A cancel that reaches an idle session fails its next
    /// call once (verified for `CANCEL SQL` as for the marker).
    fn stop(&self) -> bool {
        let _held = lock(&self.inflight);
        self.running.store(false, Ordering::Release);
        self.break_sent.swap(false, Ordering::AcqRel)
    }

    /// Sends a break (`send`) only while the statement `generation` still
    /// runs, its end waiting until it is sent ([`Shared::stop`]): a break
    /// never lands unseen on what comes after (review of K89: the marker was
    /// written with no such lock, and one written just after the end failed
    /// Kerno's own block, which then dropped the connection).
    fn while_running<T>(&self, generation: u64, send: impl FnOnce() -> T) -> Option<T> {
        let _held = lock(&self.inflight);
        (self.running.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation)
            .then(send)
    }

    fn is_asked(&self) -> bool {
        self.asked.load(Ordering::Acquire)
    }

    /// Resolves once a cancel is asked.
    async fn asked(&self) {
        loop {
            let notified = self.asked_now.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_asked() {
                return;
            }
            notified.await;
        }
    }
}

/// What a connection tells of itself once open.
struct Facts {
    major: u32,
    version: String,
    container: Option<String>,
    privileged: bool,
    session_user: String,
}

fn closed() -> Error {
    Error::Closed("the session was closed".into())
}

/// A failure of the driver while running `sql`, in Kerno's terms.
pub(crate) fn statement_error(error: oracledb::Error, sql: &str) -> Error {
    match error.kind() {
        ErrorKind::DbError(_) => server_error(&error, Some(sql)),
        ErrorKind::DeadConnection | ErrorKind::NotConnected | ErrorKind::StreamOperation => {
            Error::Closed(chain(&error))
        }
        ErrorKind::MissingBindValue(name) => DbError::message(format!(
            "the statement has the bind variable :{name}, which has no value: Kerno asks for \
             the values of :name parameters before running; write it that way, or put the value \
             in the statement"
        ))
        .into(),
        ErrorKind::WrongNumPositionalBinds(..) => DbError::message(
            "the statement has a positional bind variable (:1), which has no value: write it \
             :name, which Kerno asks for before running, or put the value in the statement",
        )
        .into(),
        ErrorKind::ParseError(..) => DbError::message(format!(
            "Oracle's driver could not read the statement (a quote left open?): {}",
            chain(&error)
        ))
        .into(),
        // `XMLTYPE` (review of K89: "unsupported database type
        // DB_TYPE_XMLTYPE", the driver's words alone).
        ErrorKind::UnsupportedDbType(db_type) => DbError::message(format!(
            "Oracle's driver cannot read {} values yet: convert the column in the statement \
             (XMLSERIALIZE(CONTENT column) for XMLTYPE, TO_CHAR for the others)",
            db_type.name().trim_start_matches("DB_TYPE_")
        ))
        .into(),
        _ => DbError::message(chain(&error)).into(),
    }
}

/// Runs `work` and turns a panic of the driver into a closed connection
/// (oracledb 26.0.0-beta.6 has `todo!()`s in its reading of some server
/// answers, and poisons its lock after one).
fn guarded<T>(slot: &mut Option<Link>, work: impl FnOnce(&mut Link) -> Result<T>) -> Result<T> {
    let Some(link) = slot.as_mut() else {
        return Err(closed());
    };
    match std::panic::catch_unwind(AssertUnwindSafe(|| work(link))) {
        Ok(outcome) => outcome,
        Err(_) => {
            if let Some(link) = slot.take()
                && let Some(relay) = &link.relay
            {
                relay.close();
            }
            Err(Error::Closed(
                "Oracle's driver failed on the server's answer, and Kerno closed the connection"
                    .into(),
            ))
        }
    }
}

/// The first value of the first row of `sql`.
fn scalar(conn: &Connection, sql: &str) -> Result<Option<String>> {
    let row = conn
        .query_row(sql, &[])
        .map_err(|error| statement_error(error, sql))?;
    row.get::<Option<String>>(0)
        .map_err(|error| statement_error(error, sql))
}

/// Runs the text of a plan ([`plan::explain`]) and gives one result of one
/// column: `DBMS_XPLAN`'s lines, then the plan's rows ([`plan::nodes_line`]).
/// The estimated plan writes `SYS.PLAN_TABLE$` (the session's own temporary
/// rows) and removes what it wrote; the actual one runs the statement, its
/// rows read and dropped, then reads what each step did.
fn plan_statement(
    run: &Run,
    conn: &Connection,
    sql: &str,
    kind: plan::Kind,
    sink: &mut ExecSink,
) -> Result<()> {
    let refused = |error: Error| match error.db().and_then(|db| db.code.as_deref()) {
        Some("ORA-00942" | "ORA-01031" | "ORA-04043") => {
            DbError::message(plan::ACTUAL_REFUSED).into()
        }
        _ => error,
    };
    let ((text, nodes), moved) = match kind {
        plan::Kind::Estimated => {
            conn.execute(sql, &[])
                .map_err(|error| statement_error(error, sql))?;
            let read = in_sys(conn, || {
                Ok((
                    rows(conn, plan::ESTIMATED_TEXT, &[])?,
                    rows(conn, plan::ESTIMATED_ROWS, &[])?,
                ))
            });
            conn.execute(plan::ESTIMATED_DONE, &[])
                .map_err(|error| statement_error(error, plan::ESTIMATED_DONE))?;
            read?
        }
        plan::Kind::Actual => {
            let body = &sql[plan::ACTUAL.len()..];
            let error = |error| statement_error(error, body);
            let mut prepared = conn
                .statement(body)
                .and_then(|builder| builder.fetch_array_size(FETCH).build())
                .map_err(error)?;
            if prepared.is_query() {
                for row in prepared.query(&[]).map_err(error)? {
                    row.map_err(error)?;
                }
            } else {
                prepared.execute(&[]).map_err(error)?;
            }
            let cursor = rows(conn, plan::LAST_CURSOR, &[]).map_err(refused)?;
            let ids: Vec<String> = cursor
                .first()
                .map(|row| row.iter().map(|v| v.clone().unwrap_or_default()).collect())
                .unwrap_or_default();
            in_sys(conn, || {
                Ok((
                    rows(conn, plan::ACTUAL_TEXT, &ids)?,
                    rows(conn, plan::ACTUAL_ROWS, &ids)?,
                ))
            })
            .map_err(refused)?
        }
    };
    run.block(sink.columns(vec![Column::new(
        "PLAN",
        "VARCHAR2",
        kerno_core::TypeKind::Text,
    )]))?;
    let mut count = 0;
    let lines = text
        .into_iter()
        .map(|row| row.into_iter().next().flatten().unwrap_or_default())
        .chain([plan::nodes_line(&nodes)]);
    for line in lines {
        sink.row().push_text(&line);
        run.end_row(sink)?;
        count += 1;
    }
    if let Some(notice) = moved {
        run.block(sink.notice(notice))?;
    }
    run.block(sink.complete(Some(count)))?;
    Ok(())
}

/// Runs `read` with `SYS` as the session's current schema, the user's given
/// back after, also when `read` fails: Oracle's invoker's-rights packages
/// (`DBMS_XPLAN`) resolve their own bare names in the current schema, so a
/// schema of look-alikes there changed the plan's text (D-161, found by
/// `a_schema_of_look_alikes_cannot_feed_the_catalog`). For a query of
/// Kerno's only: the user's statement resolves where the user chose.
///
/// Going back is tried twice (a late break may land on it), then, when the
/// schema's user was dropped since the session chose it (ORA-01435), the
/// session goes to its own user's schema: `Some(notice)` says so.
fn in_sys<T>(conn: &Connection, read: impl FnOnce() -> Result<T>) -> Result<(T, Option<Notice>)> {
    let current = "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA'), \
                   SYS_CONTEXT('USERENV', 'SESSION_USER') FROM SYS.DUAL";
    let row = conn
        .query_row(current, &[])
        .map_err(|error| statement_error(error, current))?;
    let schema: String = row
        .get::<Option<String>>(0)
        .map_err(|error| statement_error(error, current))?
        .unwrap_or_default();
    let user: String = row
        .get::<Option<String>>(1)
        .map_err(|error| statement_error(error, current))?
        .unwrap_or_default();
    let to_sys = "ALTER SESSION SET CURRENT_SCHEMA = SYS";
    conn.execute(to_sys, &[])
        .map_err(|error| statement_error(error, to_sys))?;
    let outcome = read();
    // A schema's name holds no `"` (ORA-25716).
    let go = |schema: &str| {
        let sql = format!("ALTER SESSION SET CURRENT_SCHEMA = \"{schema}\"");
        conn.execute(&sql, &[])
            .map(drop)
            .map_err(|error| statement_error(error, &sql))
    };
    let moved = match go(&schema).or_else(|_| go(&schema)) {
        Ok(()) => None,
        Err(_) => {
            go(&user)?;
            Some(schema_gone(Some(&schema), Some(&user)))
        }
    };
    Ok((outcome?, moved))
}

/// What the session says when the schema it was in could not be gone back
/// to after a statement of Kerno's.
fn schema_gone(was: Option<&str>, now: Option<&str>) -> Notice {
    Notice {
        severity: "WARNING".into(),
        message: format!(
            "The schema this session was in{} no longer exists (its user was dropped): Oracle \
             would not go back to it, so the session is in its own user's schema{} now.",
            was.map(|w| format!(", {w},")).unwrap_or_default(),
            now.map(|n| format!(", {n},")).unwrap_or_default()
        ),
        code: None,
        detail: None,
    }
}

/// Kerno's own PL/SQL `inner`, run so that no object of the user's can
/// stand in for Oracle's (D-161). PL/SQL resolves the first part of a name
/// in the current schema before it reads it as a schema: with `ALTER
/// SESSION SET CURRENT_SCHEMA` pointing at another schema, a package, a
/// synonym or a table named `SYS` there captures `SYS.DBMS_OUTPUT`
/// (PLS-00302, asked of the server), and a bare `DBMS_OUTPUT` is that
/// schema's own. So the block that reaches the server holds only
/// `SYS_CONTEXT`, a `VARCHAR2` and `EXECUTE IMMEDIATE` (built-ins of the
/// `STANDARD` package, which no schema object shadows: asked, with a
/// function `SYS_CONTEXT` and a type `CLOB` in the current schema): it
/// makes `SYS` the current schema, runs `inner` compiled there, where every
/// name is Oracle's (no user can create objects in `SYS`), and gives the
/// session its schema back, also when `inner` fails. `using` is the `USING`
/// clause of `inner`'s binds; `tail` runs after, in the outer block.
///
/// SQL is not exposed so: a qualified `SYS.ALL_TABLES` or
/// `SYS.DBMS_METADATA.GET_DDL(…)` in a query is read schema first, whatever
/// the current schema holds (asked, with a package and a synonym `SYS`), so
/// Kerno's queries name every view and package under `SYS`.
///
/// Going back can fail: the schema's user may have been dropped since the
/// session chose it (ORA-01435, asked), or a late break may land on that
/// statement. It is tried twice, then the session goes to its own user's
/// schema and `kerno_moved` is 1, which `tail` may report.
pub(crate) fn under_sys(inner: &str, using: &str, tail: &str) -> String {
    assert!(!inner.contains("~'"), "Kerno's block holds its own quote");
    let go = "EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = \"' || kerno_schema || '\"';";
    let back = format!(
        "BEGIN {go} EXCEPTION WHEN OTHERS THEN \
           BEGIN {go} EXCEPTION WHEN OTHERS THEN \
             kerno_schema := SYS_CONTEXT('USERENV', 'SESSION_USER'); kerno_moved := 1; {go} \
           END; \
         END;"
    );
    format!(
        "DECLARE kerno_schema VARCHAR2(128) := SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA'); \
           kerno_moved NUMBER := 0; \
         BEGIN \
           EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = SYS'; \
           BEGIN \
             EXECUTE IMMEDIATE q'~{inner}~' {using}; \
           EXCEPTION WHEN OTHERS THEN {back} RAISE; \
           END; \
           {back} {tail} \
         END;"
    )
}

/// Sets a new connection up: `DBMS_OUTPUT` on, read-only on 23ai when the
/// session must be, and what Kerno keeps of it.
fn set_up(link: &Link, params: &ConnectParams, shared: &Shared) -> Result<Facts> {
    let conn = &link.conn;
    let version = conn.version().map_err(|error| statement_error(error, ""))?;
    let major = u32::try_from(version.0).unwrap_or(0);
    let enable = under_sys("BEGIN DBMS_OUTPUT.ENABLE(NULL); END;", "", "");
    conn.execute(&enable, &[])
        .map_err(|error| statement_error(error, &enable))?;
    if params.read_only && (OracleDialect { major }).has_read_only_session() {
        conn.execute(READ_ONLY_SESSION, &[]).map_err(|error| {
            Error::Connect(format!(
                "the session could not be made read-only: {}",
                statement_error(error, READ_ONLY_SESSION)
            ))
        })?;
    }
    let privileged = scalar(
        conn,
        "SELECT COUNT(*) FROM sys.session_privs WHERE privilege = 'ALTER SYSTEM'",
    )?
    .is_some_and(|count| count != "0");
    let row = conn
        .query_row(
            "SELECT SYS_CONTEXT('USERENV', 'CON_NAME'), SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA'), \
             SYS_CONTEXT('USERENV', 'SESSION_USER') FROM sys.dual",
            &[],
        )
        .map_err(|error| statement_error(error, ""))?;
    let container: Option<String> = row.get(0).map_err(|error| statement_error(error, ""))?;
    let schema: Option<String> = row.get(1).map_err(|error| statement_error(error, ""))?;
    let session_user: Option<String> = row.get(2).map_err(|error| statement_error(error, ""))?;
    let ids = (
        conn.session_id().unwrap_or_default(),
        conn.serial_num().unwrap_or_default(),
    );
    *lock(&shared.ids) = ids;
    *lock(&shared.relay) = link.relay.clone();
    *lock(&shared.state) = State {
        tx: TxState::Idle,
        explicit: false,
        schema,
        undo: None,
    };
    Ok(Facts {
        major,
        version: version.to_string(),
        container,
        privileged,
        session_user: session_user.unwrap_or_default(),
    })
}

/// Opens and sets up a connection, a panic of the driver's turned into
/// words (`todo!()`s in its reading of the server's answer to a connect: a
/// server that requires Oracle's native network encryption is the one known
/// to reach them). Used at connect and when a Stop replaces the connection,
/// which a panic used to end the session's thread in (review of K89).
fn open_link(
    params: &ConnectParams,
    shared: &Shared,
    way_in: (String, u16),
) -> Result<(Link, Facts)> {
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        let link = connect::open(params, way_in)?;
        let facts = set_up(&link, params, shared)?;
        Ok((link, facts))
    }))
    .unwrap_or_else(|_| {
        Err(Error::Connect(
            "Oracle's driver failed on the server's answer while connecting. A server that \
             requires Oracle's native network encryption is the one case known: connect over \
             TCPS (verify-full and the server's TLS port) instead"
                .into(),
        ))
    })
}

/// Changes an expired password (ORA-28001) the way Oracle's clients do: a
/// login that sends the new password beside the old one, which the server
/// takes in place of `ALTER USER` (oracledb's `set_new_password`, D-178). The
/// connection is closed at once; the caller connects again with the new
/// password. Through the relay or an SSH tunnel as any connection.
pub async fn change_expired_password(
    params: &ConnectParams,
    new_password: &kerno_core::Secret,
) -> Result<()> {
    if new_password.expose().is_empty() || new_password.expose().contains(['"', '\0']) {
        return Err(Error::Config(
            "an Oracle password cannot be empty or hold a double quote".into(),
        ));
    }
    let way_in = entrance(params).await?;
    let (params, new_password) = (params.clone(), new_password.clone());
    tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(AssertUnwindSafe(|| {
            let link = connect::open_with(&params, way_in, Some(new_password.expose()))?;
            if let Some(relay) = &link.relay {
                relay.close();
            }
            Ok(())
        }))
        .unwrap_or_else(|_| {
            Err(Error::Connect(
                "Oracle's driver failed while changing the password".into(),
            ))
        })
    })
    .await
    .map_err(|error| Error::Connect(format!("the password change did not finish: {error}")))?
}

/// Where the server is reached: the host, or a new entrance of the SSH
/// tunnel (each forward serves one connection).
async fn entrance(params: &ConnectParams) -> Result<(String, u16)> {
    Ok(match &params.tunnel {
        None => (params.host.clone(), params.port),
        Some(tunnel) => {
            let entrance = tunnel.forward_once(&params.host, params.port).await?;
            (entrance.ip().to_string(), entrance.port())
        }
    })
}

/// One connection to an Oracle database.
pub struct OracleSession {
    /// `None` once the session is closed; dropping the sender ends the
    /// thread after its current job.
    jobs: StdMutex<Option<mpsc::Sender<Job>>>,
    runtime: Handle,
    server: ServerInfo,
    dialect: OracleDialect,
    shared: Arc<Shared>,
    params: ConnectParams,
    /// The user holds `ALTER SYSTEM` (read once from `SESSION_PRIVS`): a
    /// cancel is `ALTER SYSTEM CANCEL SQL`, which stops waits too.
    privileged: bool,
    /// The connection that sends `CANCEL SQL`, opened at the first cancel.
    side: Arc<StdMutex<Option<Connection>>>,
    container: Option<String>,
    /// `SESSION_USER`: the schema of the user's own objects.
    session_user: String,
}

impl OracleSession {
    /// Opens the connection on a new thread, which then owns it.
    pub(crate) async fn connect(params: &ConnectParams) -> Result<Self> {
        let options = connect::options(params)?;
        let shared = Arc::new(Shared::default());
        let way_in = entrance(params).await?;
        let (jobs, queue) = mpsc::channel::<Job>();
        let (ready, opened) = tokio::sync::oneshot::channel();
        let (thread_params, thread_shared) = (params.clone(), shared.clone());
        std::thread::Builder::new()
            .name("kerno-oracle".into())
            .spawn(move || {
                let mut slot = None;
                let facts =
                    open_link(&thread_params, &thread_shared, way_in).map(|(link, facts)| {
                        slot = Some(link);
                        facts
                    });
                let failed = facts.is_err();
                if ready.send(facts).is_err() || failed {
                    return;
                }
                while let Ok(job) = queue.recv() {
                    job(&mut slot);
                }
                if let Some(link) = slot.take()
                    && let Some(relay) = &link.relay
                {
                    relay.close();
                }
            })
            .map_err(|error| Error::io("could not start the thread of an Oracle session", error))?;
        let facts =
            match tokio::time::timeout(options.timeout + Duration::from_secs(5), opened).await {
                Ok(facts) => facts.map_err(|_| closed())??,
                // The thread goes on alone and ends with its connect.
                Err(_) => {
                    return Err(Error::Connect(format!(
                        "no answer from {}:{} after {} s",
                        params.host,
                        params.port,
                        options.timeout.as_secs()
                    )));
                }
            };
        Ok(Self {
            jobs: StdMutex::new(Some(jobs)),
            runtime: Handle::current(),
            server: ServerInfo {
                version: format!("Oracle {}", facts.version),
                version_number: (facts.major, 0, 0),
            },
            dialect: OracleDialect { major: facts.major },
            shared,
            params: params.clone(),
            privileged: facts.privileged,
            side: Arc::new(StdMutex::new(None)),
            container: facts.container,
            session_user: facts.session_user,
        })
    }

    /// Runs `work` on the connection's thread and returns what it gives.
    async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Option<Link>) -> T + Send + 'static,
    ) -> Result<T> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |slot| {
            let _ = answer.send(work(slot));
        });
        lock(&self.jobs)
            .as_ref()
            .ok_or_else(closed)?
            .send(job)
            .map_err(|_| closed())?;
        answered.await.map_err(|_| closed())
    }

    /// Whether the user may run `ALTER SYSTEM` (cancel through `CANCEL
    /// SQL`).
    pub fn may_cancel_on_the_server(&self) -> bool {
        self.privileged
    }

    /// Kerno's own queries (the catalog, the plans, D-161), each with its
    /// text binds, in one call on the connection's thread, never through
    /// the user's statement path: no auto-commit, no notices, nothing of the
    /// session's state changed. Every value comes as text. One result per
    /// query, so that a view the user may not read refuses that query only.
    pub(crate) async fn catalog(
        &self,
        queries: Vec<(String, Vec<String>)>,
    ) -> Result<Vec<Result<Vec<Row>>>> {
        self.call(move |slot| {
            queries
                .iter()
                .map(|(sql, binds)| guarded(slot, |link| rows(&link.conn, sql, binds)))
                .collect()
        })
        .await
    }

    /// One of Kerno's queries, which must succeed.
    pub(crate) async fn query(&self, sql: String, binds: Vec<String>) -> Result<Vec<Row>> {
        self.catalog(vec![(sql, binds)])
            .await?
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    /// One of Kerno's own PL/SQL blocks (already [`under_sys`]), whose first
    /// bind is an `OUT` CLOB and the others `IN` text: the CLOB's text.
    pub(crate) async fn block_clob(&self, sql: String, binds: Vec<String>) -> Result<String> {
        self.call(move |slot| {
            guarded(slot, |link| {
                let mut params: Vec<&dyn oracledb::ToDbValue> = vec![&oracledb::DB_TYPE_CLOB];
                params.extend(binds.iter().map(|bind| bind as &dyn oracledb::ToDbValue));
                let mut done = link
                    .conn
                    .execute(&sql, &params)
                    .map_err(|error| statement_error(error, &sql))?;
                let mut data = done.out_bind_data();
                let lob = data
                    .take::<Option<oracledb::Lob>>(0)
                    .map_err(|error| statement_error(error, &sql))?;
                let mut text = String::new();
                if let Some(mut lob) = lob {
                    std::io::Read::read_to_string(&mut lob, &mut text)
                        .map_err(|error| statement_error(error.into(), &sql))?;
                }
                Ok(text)
            })
        })
        .await?
    }

    /// The user the session logged in as (`SESSION_USER`).
    pub(crate) fn user(&self) -> &str {
        &self.session_user
    }

    /// The server's major release.
    pub(crate) fn dialect_major(&self) -> u32 {
        self.dialect.major
    }

    /// One of Kerno's own statements that returns no rows (`ALTER SYSTEM`),
    /// outside the user's statement path; refused in words without the
    /// right.
    async fn internal_statement(&self, sql: String) -> Result<()> {
        self.call(move |slot| {
            guarded(slot, |link| {
                link.conn.execute(&sql, &[]).map(drop).map_err(|error| {
                    let error = statement_error(error, &sql);
                    match error.db().and_then(|db| db.code.as_deref()) {
                        Some("ORA-01031") => DbError::message(
                            "Oracle stops or ends another session only for a user who holds \
                             the ALTER SYSTEM privilege; this user does not",
                        )
                        .into(),
                        _ => error,
                    }
                })
            })
        })
        .await?
    }
}

/// A row of one of Kerno's queries, every value as text.
pub(crate) type Row = Vec<Option<String>>;

/// The rows of `sql` with `binds`, every value as text.
fn rows(conn: &Connection, sql: &str, binds: &[String]) -> Result<Vec<Row>> {
    let params: Vec<&dyn oracledb::ToDbValue> = binds
        .iter()
        .map(|bind| bind as &dyn oracledb::ToDbValue)
        .collect();
    let error = |error| statement_error(error, sql);
    let cursor = conn.query(sql, &params).map_err(error)?;
    let width = cursor.columns().len();
    let mut rows = Vec::new();
    for row in cursor {
        let row = row.map_err(error)?;
        rows.push(
            (0..width)
                .map(|at| row.get::<Option<String>>(at))
                .collect::<std::result::Result<Row, _>>()
                .map_err(error)?,
        );
    }
    Ok(rows)
}

/// What a statement's run needs on the owner thread.
struct Run {
    params: ConnectParams,
    shared: Arc<Shared>,
    runtime: Handle,
    read_only: bool,
}

impl Run {
    fn block<T>(&self, future: impl Future<Output = T>) -> T {
        self.runtime.block_on(future)
    }

    /// Waits in `end_row` until the consumer asks for more, or a cancel.
    fn end_row(&self, sink: &mut ExecSink) -> Result<(), Stopped> {
        let shared = self.shared.clone();
        self.block(async {
            tokio::select! {
                biased;
                () = shared.asked() => Err(Stopped),
                taken = sink.end_row() => taken,
            }
        })
    }
}

/// Words for what a statement's values cannot show as stored.
fn result_notices(columns: &[Metadata], cut: usize) -> Vec<Notice> {
    let warning = |message: String| Notice {
        severity: "WARNING".into(),
        message,
        code: None,
        detail: None,
    };
    let mut notices = Vec::new();
    if columns
        .iter()
        .any(|column| column.db_type().name() == "DB_TYPE_TIMESTAMP_TZ")
    {
        notices.push(warning(
            "TIMESTAMP WITH TIME ZONE values are shown as their instant in UTC: Oracle's driver \
             does not give their time zone. TO_CHAR(column, 'YYYY-MM-DD HH24:MI:SS.FF TZR') in \
             the statement shows it."
                .into(),
        ));
    }
    if cut > 0 {
        notices.push(warning(format!(
            "{cut} value(s) were longer than {} MiB: only their start is shown.",
            types::CELL_LIMIT / (1024 * 1024)
        )));
    }
    notices
}

/// Runs `sql` on `conn` and writes what it gives to `sink`; whether it was
/// PL/SQL (its count means nothing).
fn statement(run: &Run, conn: &Connection, sql: &str, sink: &mut ExecSink) -> Result<()> {
    let error = |error| statement_error(error, sql);
    if sql.trim().is_empty() {
        // oracledb panics on an empty statement (`todo!()`, execute.rs 215).
        run.block(sink.complete(Some(0)))?;
        return Ok(());
    }
    if let Some(kind) = plan::Kind::of(sql) {
        return plan_statement(run, conn, sql, kind, sink);
    }
    // Not kept in oracledb's statement cache: a query whose LOB failed to
    // read (a file the server cannot open, `TO_CLOB(BFILENAME(…))`) went
    // back to it broken, and the same text failed next with ORA-01002
    // "fetch out of sequence" (D-177).
    let mut prepared = conn
        .statement(sql)
        .and_then(|builder| {
            builder
                .exclude_from_cache()
                .prefetch_rows(FIRST_FETCH)
                .fetch_array_size(FETCH)
                .fetch_lobs()
                .build()
        })
        .map_err(error)?;
    if !prepared.is_query() {
        let plsql = prepared.is_plsql();
        let done = prepared.execute(&[]).map_err(error)?;
        run.block(sink.complete((!plsql).then(|| done.rows_affected())))?;
        return Ok(());
    }
    let cursor = prepared.query(&[]).map_err(error)?;
    let columns: Vec<Metadata> = cursor.columns().to_vec();
    if let Some(why) = columns.iter().find_map(types::unreadable) {
        return Err(DbError::message(why).into());
    }
    let described = columns
        .iter()
        .map(|column| Column::new(column.name(), types::type_name(column), types::kind(column)))
        .collect();
    run.block(sink.columns(described))?;
    let (mut count, mut cut) = (0u64, 0usize);
    for row in cursor {
        let mut row = row.map_err(error)?;
        for (index, column) in columns.iter().enumerate() {
            let cell = types::push(sink.row(), &mut row, index, column).map_err(error)?;
            cut += usize::from(cell.cut);
        }
        // Waits here, the cursor open, until more rows are asked for.
        run.end_row(sink)?;
        count += 1;
    }
    for notice in result_notices(&columns, cut) {
        run.block(sink.notice(notice))?;
    }
    run.block(sink.complete(Some(count)))?;
    Ok(())
}

/// What the session reads after each statement, compiled under `SYS`
/// ([`under_sys`]: no schema of the user's can stand in for Oracle's
/// packages, review of K89 and D-161): `DBMS_OUTPUT`'s lines (in a
/// temporary CLOB, at most [`OUTPUT_PIECE`] characters at a time: an out
/// bind of text holds 4,000 bytes), whether more are left, the transaction
/// and its undo records (when the user may read `V$TRANSACTION`), the
/// read-only check's code, and the schema the session is in.
fn after_block(read_only: bool) -> String {
    // The check runs as an autonomous transaction: in the session's own, a
    // `SAVEPOINT` would open one (verified), and the user's work is left
    // alone. Read-only, `SAVEPOINT` fails with ORA-28193.
    let (declare, check) = match read_only {
        true => (
            "FUNCTION kerno_read_only RETURN NUMBER IS PRAGMA AUTONOMOUS_TRANSACTION; \
             BEGIN SAVEPOINT kerno_read_only_check; ROLLBACK; RETURN 0; \
             EXCEPTION WHEN OTHERS THEN RETURN SQLCODE; END;",
            "kerno_read_only()",
        ),
        false => ("", "0"),
    };
    // The undo records: a statement Oracle undid leaves them as they were
    // (asked: a failed INSERT gave 4 before and after), one it kept adds
    // its own. Without the right to read them, NULL. A break that lands
    // there is let through, as everywhere in this block.
    let inner = format!(
        "DECLARE l VARCHAR2(32767); s INTEGER; r CLOB; m INTEGER := 0; t VARCHAR2(200); \
           u NUMBER; {declare}
         BEGIN
           LOOP
             DBMS_OUTPUT.GET_LINE(l, s);
             EXIT WHEN s <> 0;
             IF r IS NULL THEN DBMS_LOB.CREATETEMPORARY(r, TRUE); END IF;
             DBMS_LOB.WRITEAPPEND(r, NVL(LENGTH(l), 0) + 1, l || CHR(10));
             IF DBMS_LOB.GETLENGTH(r) > {OUTPUT_PIECE} THEN
               m := 1;
               EXIT;
             END IF;
           END LOOP;
           t := DBMS_TRANSACTION.LOCAL_TRANSACTION_ID;
           IF t IS NOT NULL THEN
             BEGIN
               EXECUTE IMMEDIATE 'SELECT t.used_urec FROM sys.v_$transaction t, sys.v_$session s \
                 WHERE s.taddr = t.addr AND s.sid = SYS_CONTEXT(''USERENV'', ''SID'')' INTO u;
             EXCEPTION
               WHEN NO_DATA_FOUND THEN u := 0;
               WHEN OTHERS THEN
                 IF SQLCODE = -1013 THEN RAISE; END IF;
                 u := NULL;
             END;
           END IF;
           :lines := r;
           :more := m;
           :tx := t;
           :undo := u;
           :ro := {check};
         END;"
    );
    under_sys(
        &inner,
        "USING OUT :lines, OUT :more, OUT :tx, OUT :undo, OUT :ro",
        ":schema := kerno_schema; :moved := kerno_moved;",
    )
}

/// What [`after_block`] read.
#[derive(Debug, Default)]
struct After {
    lines: Vec<String>,
    tx: bool,
    undo: Option<i64>,
    schema: Option<String>,
    /// 0, or the read-only check's error: ORA-28193 (a read-only session)
    /// and ORA-28194 (a read-only user) are "still read-only".
    read_only_check: i64,
    /// The schema the session was in could not be gone back to (its user
    /// dropped): the session is in its own user's schema now.
    moved: bool,
}

fn read_after(conn: &Connection, read_only: bool) -> Result<After> {
    let sql = after_block(read_only);
    let mut after = After::default();
    loop {
        let mut done = conn
            .execute(
                &sql,
                &[
                    &oracledb::DB_TYPE_CLOB,
                    &oracledb::DB_TYPE_NUMBER,
                    &oracledb::DB_TYPE_VARCHAR,
                    &oracledb::DB_TYPE_NUMBER,
                    &oracledb::DB_TYPE_NUMBER,
                    &oracledb::DB_TYPE_VARCHAR,
                    &oracledb::DB_TYPE_NUMBER,
                ],
            )
            .map_err(|error| statement_error(error, &sql))?;
        let mut data = done.out_bind_data();
        let lines = data
            .take::<Option<oracledb::Lob>>(0)
            .map_err(|error| statement_error(error, &sql))?;
        if let Some(mut lines) = lines {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut lines, &mut text)
                .map_err(|error| statement_error(error.into(), &sql))?;
            after.lines.extend(text.lines().map(str::to_string));
        }
        let get = |index: usize| -> Result<Option<String>> {
            data.get::<Option<String>>(index)
                .map_err(|error| statement_error(error, &sql))
        };
        after.tx = get(2)?.is_some();
        after.undo = get(3)?.and_then(|undo| undo.parse().ok());
        after.read_only_check = get(4)?.and_then(|code| code.parse().ok()).unwrap_or(0);
        after.schema = get(5)?;
        after.moved |= get(6)?.as_deref() == Some("1");
        if get(1)?.as_deref() != Some("1") {
            return Ok(after);
        }
    }
}

/// The object a PL/SQL `CREATE` made: its owner (when written), name and
/// `ALL_ERRORS` type (`PACKAGE BODY`…), as the server stores them.
fn created_object(sql: &str) -> Option<(Option<String>, String, String)> {
    let tokens: Vec<(TokenKind, &str)> = lex(sql, LexRules::ORACLE)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .map(|token| (token.kind, &sql[token.range]))
        .collect();
    let is = |at: usize, word: &str| {
        tokens
            .get(at)
            .is_some_and(|(kind, text)| *kind == TokenKind::Word && text.eq_ignore_ascii_case(word))
    };
    if is(0, "ALTER") {
        return compiled_object(&tokens);
    }
    if !is(0, "CREATE") {
        return None;
    }
    let mut at = 1;
    while [
        "OR",
        "REPLACE",
        "EDITIONABLE",
        "NONEDITIONABLE",
        "AND",
        "RESOLVE",
        "COMPILE",
        "NOFORCE",
    ]
    .iter()
    .any(|word| is(at, word))
    {
        at += 1;
    }
    let kind = tokens.get(at)?.1.to_ascii_uppercase();
    if !["PROCEDURE", "FUNCTION", "PACKAGE", "TRIGGER", "TYPE"].contains(&kind.as_str()) {
        return None;
    }
    at += 1;
    let kind = match is(at, "BODY") {
        true => {
            at += 1;
            format!("{kind} BODY")
        }
        false => kind,
    };
    let name = |at: usize| -> Option<String> {
        let (token, text) = tokens.get(at)?;
        match token {
            TokenKind::QuotedIdent => Some(text.trim_matches('"').to_string()),
            TokenKind::Word => Some(text.to_uppercase()),
            _ => None,
        }
    };
    let first = name(at)?;
    match tokens.get(at + 1) {
        Some((TokenKind::Punct, ".")) => Some((Some(first), name(at + 2)?, kind)),
        _ => Some((None, first, kind)),
    }
}

/// The object an `ALTER … COMPILE [BODY]` compiles again (the tree's
/// Compile, `compile_sql`; D-163), as [`created_object`] gives it.
fn compiled_object(tokens: &[(TokenKind, &str)]) -> Option<(Option<String>, String, String)> {
    let word = |at: usize| {
        tokens
            .get(at)
            .filter(|(kind, _)| *kind == TokenKind::Word)
            .map(|(_, text)| text.to_ascii_uppercase())
    };
    let (mut kind, mut at) = (word(1)?, 2);
    if kind == "MATERIALIZED" && word(2).as_deref() == Some("VIEW") {
        (kind, at) = ("MATERIALIZED VIEW".into(), 3);
    }
    let kinds = [
        "VIEW",
        "MATERIALIZED VIEW",
        "PROCEDURE",
        "FUNCTION",
        "PACKAGE",
        "TRIGGER",
        "TYPE",
        "SYNONYM",
    ];
    if !kinds.contains(&kind.as_str()) {
        return None;
    }
    let name = |at: usize| -> Option<String> {
        let (token, text) = tokens.get(at)?;
        match token {
            TokenKind::QuotedIdent => Some(text.trim_matches('"').to_string()),
            TokenKind::Word => Some(text.to_uppercase()),
            _ => None,
        }
    };
    let first = name(at)?;
    let (owner, name, after) = match tokens.get(at + 1) {
        Some((TokenKind::Punct, ".")) => (Some(first), name(at + 2)?, at + 3),
        _ => (None, first, at + 1),
    };
    if word(after).as_deref() != Some("COMPILE") {
        return None;
    }
    let kind = match word(after + 1).as_deref() {
        Some("BODY") => format!("{kind} BODY"),
        _ => kind,
    };
    Some((owner, name, kind))
}

/// The compile errors of what a PL/SQL `CREATE` made, as notices: Oracle
/// says only "created with compilation errors", and the driver's
/// `last_warning` is never cleared (K89), so `ALL_ERRORS` is read.
fn compile_errors(conn: &Connection, sql: &str) -> Result<Vec<Notice>> {
    let Some((owner, name, kind)) = created_object(sql) else {
        return Ok(Vec::new());
    };
    let query = "SELECT line, position, attribute, text FROM sys.all_errors \
                 WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND name = :2 \
                 AND type IN (:3, :4) ORDER BY type, sequence";
    let error = |error| statement_error(error, query);
    let owner = owner.unwrap_or_default();
    // A package or a type compiled again (`ALTER PACKAGE … COMPILE`) is
    // its specification and its body: the errors of both (D-163).
    let body = match is_alter(sql) && matches!(kind.as_str(), "PACKAGE" | "TYPE") {
        true => format!("{kind} BODY"),
        false => kind.clone(),
    };
    let rows = conn
        .query(query, &[&owner, &name, &kind, &body])
        .map_err(error)?;
    let mut notices = Vec::new();
    for row in rows {
        let row = row.map_err(error)?;
        let text = |index: usize| -> Result<String> {
            Ok(row
                .get::<Option<String>>(index)
                .map_err(error)?
                .unwrap_or_default())
        };
        let message = text(3)?.trim().to_string();
        let code = message
            .split_once(':')
            .map(|(code, _)| code.to_string())
            .filter(|code| code.starts_with("PLS-") || code.starts_with("ORA-"));
        notices.push(Notice {
            severity: text(2)?,
            message: format!("line {}, column {}: {message}", text(0)?, text(1)?),
            code,
            detail: None,
        });
    }
    if !notices.is_empty() {
        notices.insert(
            0,
            Notice {
                severity: "WARNING".into(),
                message: format!(
                    "{} {name} {} with compilation errors: it cannot run until they are fixed.",
                    kind.to_lowercase(),
                    match is_alter(sql) {
                        true => "still compiles",
                        false => "was created",
                    }
                ),
                code: None,
                detail: None,
            },
        );
    }
    Ok(notices)
}

/// Whether `sql` is an `ALTER` (a compile, [`compiled_object`]).
fn is_alter(sql: &str) -> bool {
    (lex(sql, LexRules::ORACLE).into_iter())
        .find(|token| !token.kind.is_trivia())
        .is_some_and(|token| sql[token.range].eq_ignore_ascii_case("ALTER"))
}

/// Whether `sql` begins a transaction of its own (`SET TRANSACTION`).
fn begins(sql: &str) -> bool {
    let words: Vec<String> = lex(sql, LexRules::ORACLE)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .take(2)
        .map(|token| sql[token.range].to_ascii_uppercase())
        .collect();
    words == ["SET", "TRANSACTION"]
}

/// Whether `sql` is a query (its first word `SELECT` or `WITH`).
fn is_query(sql: &str) -> bool {
    lex(sql, LexRules::ORACLE)
        .into_iter()
        .find(|token| !token.kind.is_trivia())
        .is_some_and(|token| {
            let word = &sql[token.range];
            word.eq_ignore_ascii_case("SELECT") || word.eq_ignore_ascii_case("WITH")
        })
}

/// What a statement cancelled inside the user's own transaction says of
/// its changes (D-161): Oracle undoes a statement a break interrupts, but a
/// break that reaches the server once the statement has done its work fails
/// the call and keeps the work (review of K89). Kerno does not take a
/// savepoint before each statement to undo it: the work stays in the
/// transaction, and this says so. `before` and `after` are the
/// transaction's undo records (`V$TRANSACTION.USED_UREC`) around the
/// statement: more after means kept; unknown (no right to read them) is said
/// as unknown for anything but a query.
fn kept_notice(before: Option<i64>, after: Option<i64>, query: bool) -> Option<Notice> {
    let message = match (before, after) {
        (Some(before), Some(after)) if after > before => {
            "This statement was cancelled after the server had run it: its changes are in your \
             open transaction. Roll back or commit."
        }
        (Some(_), Some(_)) => return None,
        _ if query => return None,
        _ => {
            "This statement was cancelled. Kerno cannot tell whether Oracle had already run it \
             (that needs the right to read V$TRANSACTION): if it had, its changes are in your \
             open transaction. Check before you commit, or roll back."
        }
    };
    Some(Notice {
        severity: "WARNING".into(),
        message: message.into(),
        code: None,
        detail: None,
    })
}

/// Whether `error` is ORA-01013, the server's answer to a cancel, or holds
/// it: a Stop that lands while the server parses runs into its recursive
/// SQL, and the error then says that first (`ORA-22303` … `ORA-00604` …
/// `ORA-01013`, seen when the Stop came while a large statement was sent:
/// review of K89).
fn is_cancel(error: &Error) -> bool {
    error.db().is_some_and(|db| {
        db.code.as_deref() == Some("ORA-01013")
            || db
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("ORA-01013"))
    })
}

/// Runs one statement and what follows it, on the owner thread.
fn run_statement(run: &Run, slot: &mut Option<Link>, sql: &str, sink: &mut ExecSink) -> Result<()> {
    if let Some(lost) = lock(&run.shared.unheard).take() {
        run.block(sink.notice(lost))?;
    }
    // A read-only session that began a transaction could end it neither
    // way (ORA-28193 for COMMIT and ROLLBACK, verified): there is nothing
    // to begin, since it writes nothing.
    if run.read_only && begins(sql) {
        run.block(sink.complete(Some(0)))?;
        return Ok(());
    }
    let shared = run.shared.clone();
    let before = shared.state();
    shared.start();
    let outcome = guarded(slot, |link| statement(run, &link.conn, sql, sink));
    let side_break = shared.stop();
    let asked = shared.is_asked();
    let Some(link) = slot.as_mut() else {
        return outcome;
    };
    let marker = link.relay.as_ref().is_some_and(|relay| relay.take_sent()) || side_break;
    // The connection went: a cancel that closed it (a wait), or the network.
    if let Err(Error::Closed(_)) = &outcome {
        let was = shared.state();
        *slot = None;
        // Closed by the user: nothing is reopened (review of K89: a closed
        // session opened a new server session, and waited on a server that
        // had stopped answering).
        if !asked || shared.closed.load(Ordering::Acquire) {
            return outcome;
        }
        let lost = reopen(run, slot, was.tx != TxState::Idle);
        if sink.is_stopped() || run.block(sink.notice(lost.clone())).is_err() {
            *lock(&shared.unheard) = Some(lost);
        }
        return Err(Error::Cancelled);
    }
    // A break that came after the statement's end fails the next call once:
    // it is taken here, by a statement of Kerno's. The marker is in the
    // stream, so the next call takes it; a `CANCEL SQL` is delivered when
    // the server gets to it, so Kerno asks until it came (review of K89: it
    // landed on Kerno's commit or on the user's next statement).
    if marker && !outcome.as_ref().err().is_some_and(is_cancel) {
        absorb(slot, side_break);
    }
    let outcome = match outcome {
        Err(error) if asked && (is_cancel(&error) || matches!(error, Error::Cancelled)) => {
            Err(Error::Cancelled)
        }
        // The consumer left: the cursor was dropped, nothing runs.
        Err(Error::Cancelled) => Err(Error::Cancelled),
        // An admin view the user may not read, said in words.
        Err(error) => Err(admin::refusal(sql, error)),
        other => other,
    };
    let compiled = match &outcome {
        Ok(()) if kerno_core::sql::split::is_plsql_unit(sql, LexRules::ORACLE) || is_alter(sql) => {
            guarded(slot, |link| compile_errors(&link.conn, sql)).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let mut after = guarded(slot, |link| read_after(&link.conn, run.read_only));
    // `CANCEL SQL` is answered before the server delivers it: a break can
    // land after the absorb, on this block of Kerno's, which it fails once.
    if (marker || asked) && after.as_ref().err().is_some_and(is_cancel) {
        after = guarded(slot, |link| read_after(&link.conn, run.read_only));
    }
    let after = match after {
        Ok(after) => after,
        Err(error) => {
            *slot = None;
            return Err(error);
        }
    };
    for line in &after.lines {
        let notice = Notice {
            severity: "OUTPUT".into(),
            message: line.clone(),
            code: None,
            detail: None,
        };
        if run.block(sink.notice(notice)).is_err() {
            break;
        }
    }
    for notice in compiled {
        let _ = run.block(sink.notice(notice));
    }
    if after.moved {
        let _ = run.block(sink.notice(schema_gone(
            before.schema.as_deref(),
            after.schema.as_deref(),
        )));
    }
    let cancelled = outcome
        .as_ref()
        .err()
        .is_some_and(|error| matches!(error, Error::Cancelled) || is_cancel(error));
    if cancelled && before.users_transaction() && after.tx {
        let kept = kept_notice(before.undo, after.undo, is_query(sql));
        if let Some(notice) = kept {
            let _ = run.block(sink.notice(notice));
        }
    }
    // A Stop that said "not stopped yet" and a statement that then finished
    // (a sleep ends, and Oracle reads the marker only after: verified).
    if outcome.is_ok() && shared.stopping.load(Ordering::Acquire) {
        let _ = run.block(
            sink.notice(Notice {
                severity: "WARNING".into(),
                message:
                    "Oracle ran this statement to its end before it read the Stop: what it did \
                      is in your open transaction."
                        .into(),
                code: None,
                detail: None,
            }),
        );
    }
    // A read-only session that stopped being one (a function or a block that
    // ran `ALTER SESSION SET READ_ONLY = FALSE`) is checked first, before
    // anything could commit: what it wrote is rolled back, the session made
    // read-only again and the statement failed in words; if that cannot be
    // done, the connection is dropped, which rolls back too (K86's check,
    // D-152, D-155). Kerno never commits on a read-only session.
    // ORA-28193: a read-only session; ORA-28194: a read-only user (23ai).
    if run.read_only && !matches!(after.read_only_check, -28193 | -28194) {
        let repaired = guarded(slot, |link| {
            link.conn
                .rollback()
                .map_err(|error| statement_error(error, "ROLLBACK"))?;
            link.conn
                .execute(READ_ONLY_SESSION, &[])
                .map_err(|error| statement_error(error, READ_ONLY_SESSION))
                .map(drop)
        });
        lock(&shared.state).tx = TxState::Idle;
        if let Err(error) = repaired {
            if let Some(link) = slot.take()
                && let Some(relay) = &link.relay
            {
                relay.close();
            }
            return Err(Error::Closed(format!(
                "Kerno could not make sure the read-only session stays read-only ({error}), and \
                 closed it: Kerno committed nothing, and the session's open work was undone"
            )));
        }
        return Err(kerno_core::error::left_read_only(false));
    }
    let mut state = shared.state();
    state.schema = after.schema;
    state.undo = after.undo;
    let began = outcome.is_ok() && begins(sql);
    state.explicit = after.tx && (state.explicit || began);
    state.tx = if after.tx {
        TxState::Open
    } else {
        TxState::Idle
    };
    // Kerno's auto-commit: what the statement left open is committed, never
    // on a read-only session (which could not either: ORA-28193). A failed
    // statement is undone by Oracle alone, so it leaves nothing open; but a
    // break that reaches the server once the statement has done its work
    // fails the call with ORA-01013 and keeps the work (review of K89: a
    // write said cancelled was then committed): what a failed statement left
    // open is rolled back, so that what Kerno says stays true.
    if after.tx && !state.explicit && !run.read_only {
        let failed = outcome.is_err();
        let committed = guarded(slot, |link| {
            match failed {
                true => link.conn.rollback(),
                false => link.conn.commit(),
            }
            .map_err(|error| statement_error(error, if failed { "ROLLBACK" } else { "COMMIT" }))
        });
        if let Err(error) = committed {
            *lock(&shared.state) = state;
            return outcome.and(Err(error));
        }
        state.tx = TxState::Idle;
    }
    *lock(&shared.state) = state;
    outcome
}

/// Takes a break that came after its statement's end, which would fail the
/// next statement once: one probe for a marker (it is in the stream), and
/// for a `CANCEL SQL` (`until_taken`) probes until one fails with it, for
/// at most [`LATE_BREAK_WAIT`].
fn absorb(slot: &mut Option<Link>, until_taken: bool) {
    let probe = "SELECT 1 FROM sys.dual";
    let started = std::time::Instant::now();
    loop {
        let taken = guarded(slot, |link| match link.conn.query_row(probe, &[]) {
            Ok(_) => Ok(()),
            Err(error) => Err(statement_error(error, probe)),
        });
        let done = match taken {
            Err(error) => is_cancel(&error) || !matches!(error, Error::Db(_)),
            Ok(()) => !until_taken,
        };
        if done || started.elapsed() >= LATE_BREAK_WAIT {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What a Stop says when its statement has not ended [`WAIT_GRACE`] after
/// it and the user has a transaction open, which closing the connection
/// would throw away (D-161).
fn still_stopping() -> Notice {
    Notice {
        severity: "WARNING".into(),
        message: format!(
            "Oracle has not stopped this statement yet ({} s after Stop): it waits on the server \
             (a lock, a sleep), and Oracle reads the Stop only when the wait ends, when the \
             statement may also finish. Your open transaction is kept. Disconnect to give up \
             the open transaction.",
            WAIT_GRACE.as_secs()
        ),
        code: None,
        detail: None,
    }
}

/// Opens a new connection in place of one a cancel closed; the notice says
/// what went with the old one.
fn reopen(run: &Run, slot: &mut Option<Link>, open_transaction: bool) -> Notice {
    let notice = |message: String| Notice {
        severity: "WARNING".into(),
        message,
        code: None,
        detail: None,
    };
    let opened = run
        .block(entrance(&run.params))
        .and_then(|way_in| open_link(&run.params, &run.shared, way_in))
        .map(|(link, _)| link);
    match opened {
        Ok(link) => {
            *slot = Some(link);
            let rolled_back = match open_transaction {
                true => " The open transaction was rolled back.",
                false => "",
            };
            notice(format!(
                "The statement had not stopped {} s after Stop: it waits on the server (a lock, \
                 a sleep), which Oracle ends only when the wait does, or it is still undoing a \
                 large change. Kerno closed the connection and opened a new one. The old \
                 session's settings are gone, and Oracle ends the statement on its \
                 own.{rolled_back}",
                WAIT_GRACE.as_secs()
            ))
        }
        Err(error) => notice(format!(
            "The statement had not stopped {} s after Stop, so Kerno closed the connection; a new \
             one could not be opened: {error}",
            WAIT_GRACE.as_secs()
        )),
    }
}

/// Words for the server's reading of a text ([`Session::one_statement`]).
const RUNS_WHOLE: &str = "Oracle runs a PL/SQL block or a call as one, whatever its statements \
     do: Kerno cannot have the server read it first, so it is not sent on this connection";

#[async_trait]
impl Session for OracleSession {
    fn engine(&self) -> Engine {
        Engine::Oracle
    }

    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    fn server(&self) -> &ServerInfo {
        &self.server
    }

    /// The pluggable database (`CON_NAME`), or the service given.
    fn database(&self) -> Option<String> {
        self.container
            .clone()
            .or_else(|| self.params.database.clone())
    }

    /// `CURRENT_SCHEMA` after the last statement: it follows `ALTER SESSION
    /// SET CURRENT_SCHEMA`.
    fn schema(&self) -> Option<String> {
        self.shared.state().schema
    }

    /// Open while the server has a transaction for the session; Oracle has
    /// no failed-transaction state (a failed statement is undone alone).
    fn tx_state(&self) -> TxState {
        self.shared.state().tx
    }

    async fn execute(&self, sql: &str, sink: &mut ExecSink) -> Result<()> {
        let run = Run {
            params: self.params.clone(),
            shared: self.shared.clone(),
            runtime: self.runtime.clone(),
            read_only: self.params.read_only && self.dialect.has_read_only_session(),
        };
        let stop = sink.stop_signal();
        *lock(&self.shared.notifier) = Some(sink.notifier());
        // The thread takes the sink while it runs the statement; the
        // caller's is given back after.
        let mut owned = std::mem::replace(sink, exec::channel(RowLimit::All).0);
        let sql = sql.to_string();
        let reply = self.call(move |slot| {
            let outcome = run_statement(&run, slot, &sql, &mut owned);
            (owned, outcome)
        });
        tokio::pin!(reply, stop);
        let ended = tokio::select! {
            biased;
            reply = &mut reply => reply,
            () = &mut stop => {
                // The consumer left while the statement runs: it stops.
                self.cancel().await.ok();
                reply.await
            }
        };
        // It holds the consumer's channel open: never past the statement.
        lock(&self.shared.notifier).take();
        let (owned, outcome) = ended?;
        *sink = owned;
        outcome
    }

    async fn cancel(&self) -> Result<()> {
        let shared = &self.shared;
        if !shared.running.load(Ordering::Acquire) {
            return Ok(());
        }
        let generation = shared.generation.load(Ordering::Acquire);
        shared.asked.store(true, Ordering::Release);
        shared.asked_now.notify_waiters();
        if self.privileged {
            let (side, params, shared) = (self.side.clone(), self.params.clone(), shared.clone());
            let (sid, serial) = *lock(&shared.ids);
            tokio::spawn(async move {
                let way_in = match side_entrance(&params, &side).await {
                    Ok(way_in) => way_in,
                    Err(error) => {
                        tracing::warn!(%error, "no side connection for CANCEL SQL");
                        return;
                    }
                };
                let _ = tokio::task::spawn_blocking(move || {
                    cancel_sql(&side, &params, way_in, &shared, generation, sid, serial)
                })
                .await;
            });
            return Ok(());
        }
        let relay = lock(&shared.relay).clone();
        match relay {
            Some(relay) if !relay.redirected() => {
                // The write never waits ([`Relay::interrupt`]).
                let Some(interrupted) = shared.while_running(generation, || relay.interrupt())
                else {
                    return Ok(());
                };
                if interrupted.is_err() {
                    relay.close();
                    return Ok(());
                }
                // A statement that waits reads the marker only once the
                // wait ends: past the grace, its connection is closed and a
                // new one opened, unless the user has a transaction open,
                // which that would throw away (D-161): the statement is then
                // left to end when its wait does, said once, and only a
                // close of the session (the app's "Disconnect") drops it.
                let shared = shared.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(WAIT_GRACE).await;
                    if !(shared.running.load(Ordering::Acquire)
                        && shared.generation.load(Ordering::Acquire) == generation)
                    {
                        return;
                    }
                    if !shared.state().users_transaction() {
                        relay.close();
                        return;
                    }
                    shared.stopping.store(true, Ordering::Release);
                    let notifier = lock(&shared.notifier).clone();
                    if let Some(notifier) = notifier {
                        let _ = notifier.notice(still_stopping()).await;
                    }
                });
                Ok(())
            }
            _ => Err(Error::Unsupported(
                "Oracle cannot stop this statement on this connection: it goes over TCPS, or the \
                 listener sent it elsewhere, and the user may not run ALTER SYSTEM; disconnect to \
                 stop waiting for it"
                    .into(),
            )),
        }
    }

    /// Oracle runs one SQL statement per call: a second is a syntax error
    /// (ORA-03048, ORA-03405, verified). A query or a DML statement is read
    /// by the server without running (a parse round trip: the rows of an
    /// `INSERT`, `UPDATE`, `DELETE` or `MERGE` stay as they were, verified);
    /// a PL/SQL block, a routine's `CREATE` and a `CALL` hold or run
    /// statements of their own and are refused in words; anything else (DDL,
    /// `ALTER SESSION`, `COMMIT`…) would run as it is read (DDL does, the
    /// driver says) and is `Unsupported`: one statement by Oracle's grammar.
    async fn one_statement(&self, sql: &str) -> Result<bool> {
        let rules = LexRules::ORACLE;
        let words: Vec<String> = lex(sql, rules)
            .into_iter()
            .filter(|token| {
                !token.kind.is_trivia()
                    && !(token.kind == TokenKind::Punct && &sql[token.range.clone()] == "(")
            })
            .take(2)
            .map(|token| sql[token.range].to_ascii_uppercase())
            .collect();
        let first = words.first().map(String::as_str).unwrap_or_default();
        if kerno_core::sql::split::is_plsql_unit(sql, rules) && first != "WITH" || first == "CALL" {
            return Err(DbError::message(RUNS_WHOLE).into());
        }
        if !["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "MERGE"].contains(&first) {
            return Err(Error::Unsupported(
                "Oracle runs this kind of statement as it reads it; its grammar takes one".into(),
            ));
        }
        let query = matches!(first, "SELECT" | "WITH");
        let shared = self.shared.clone();
        let text = sql.to_string();
        let checked = self
            .call(move |slot| {
                shared.start();
                let parsed = guarded(slot, |link| {
                    let mut prepared = link
                        .conn
                        .statement(&text)
                        .and_then(|builder| builder.exclude_from_cache().build())
                        .map_err(|error| statement_error(error, &text))?;
                    // The driver reads the first word too: when it does not
                    // agree with Kerno, nothing is sent.
                    if prepared.is_plsql() || prepared.is_ddl() || prepared.is_query() != query {
                        return Err(DbError::message(RUNS_WHOLE).into());
                    }
                    prepared
                        .ensure_fully_parsed()
                        .map_err(|error| statement_error(error, &text))
                });
                let side_break = shared.stop();
                let marker = slot
                    .as_ref()
                    .and_then(|link| link.relay.as_ref())
                    .is_some_and(|relay| relay.take_sent());
                if side_break || marker {
                    absorb(slot, side_break);
                }
                (parsed, shared.is_asked())
            })
            .await?;
        match checked {
            (_, true) => Err(Error::Cancelled),
            (parsed, false) => parsed.map(|()| true),
        }
    }

    async fn ping(&self) -> Result<()> {
        self.call(|slot| {
            guarded(slot, |link| {
                link.conn.ping().map_err(|e| statement_error(e, ""))
            })
        })
        .await?
    }

    async fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        let jobs = lock(&self.jobs).take();
        if let Some(relay) = lock(&self.shared.relay).take() {
            relay.close();
        }
        // Never waits: a `CANCEL SQL` under way holds it (review of K89);
        // it goes with the session then.
        if let Ok(mut side) = self.side.try_lock() {
            side.take();
        }
        drop(jobs);
    }

    /// The pluggable database; from a container's root, its pluggable
    /// databases too (`V$PDBS`, when the user may read it).
    async fn databases(&self) -> Result<Vec<DatabaseInfo>> {
        introspect::databases(self).await
    }

    /// The users, the connected one first, Oracle's own marked system.
    async fn schemas(&self) -> Result<Vec<SchemaInfo>> {
        introspect::schemas(self).await
    }

    async fn objects(&self, schema: &str) -> Result<SchemaObjects> {
        introspect::objects(self, schema).await
    }

    async fn table_structure(&self, table: &TableRef) -> Result<TableStructure> {
        introspect::table_structure(self, table).await
    }

    /// `DBMS_METADATA.GET_DDL`, storage clauses left out.
    async fn ddl(&self, object: &ObjectRef) -> Result<String> {
        ddl::ddl(self, object).await
    }

    /// Oracle has no extensions.
    async fn extensions(&self) -> Result<Vec<ExtensionInfo>> {
        Ok(Vec::new())
    }

    async fn completion_catalog(&self) -> Result<Catalog> {
        introspect::completion_catalog(self).await
    }

    async fn dependents(&self, change: &Change) -> Result<Vec<Dependent>> {
        introspect::dependents(self, change).await
    }

    /// `V$SESSION`, `V$LOCK`, `DBA_*` views, `V$PARAMETER`: refused in words
    /// without `SELECT_CATALOG_ROLE` (D-161).
    fn admin_query(&self, view: AdminView) -> Option<String> {
        Some(admin::query(view))
    }

    /// `ALTER SYSTEM CANCEL SQL 'sid, serial'` (18c and later; it needs
    /// `ALTER SYSTEM`).
    async fn cancel_session(&self, id: &str) -> Result<()> {
        let sql = self.dialect.cancel_session_sql(id)?;
        self.internal_statement(sql).await
    }

    /// `ALTER SYSTEM KILL SESSION 'sid,serial' IMMEDIATE` (it needs `ALTER
    /// SYSTEM`).
    async fn terminate_session(&self, id: &str) -> Result<()> {
        let sql = self.dialect.terminate_session_sql(id)?;
        self.internal_statement(sql).await
    }
}

/// Where the side connection is opened: `None` when one is already open.
async fn side_entrance(
    params: &ConnectParams,
    side: &StdMutex<Option<Connection>>,
) -> Result<Option<(String, u16)>> {
    if lock(side).is_some() {
        return Ok(None);
    }
    entrance(params).await.map(Some)
}

/// `ALTER SYSTEM CANCEL SQL` for the session `sid, serial`, from the side
/// connection (opened the first time), unless the statement it was meant
/// for has already ended.
fn cancel_sql(
    side: &StdMutex<Option<Connection>>,
    params: &ConnectParams,
    way_in: Option<(String, u16)>,
    shared: &Shared,
    generation: u64,
    sid: usize,
    serial: usize,
) {
    let mut guard = lock(side);
    if guard.is_none()
        && let Some(way_in) = way_in
    {
        // Straight to the server (no relay): the side connection only ever
        // sends this one statement.
        let mut direct = params.clone();
        direct.read_only = false;
        match connect::open_direct(&direct, way_in) {
            Ok(conn) => {
                // Bounded: it holds the lock the statement's end waits for.
                let _ = conn.set_call_timeout(Some(SIDE_CALL_TIMEOUT));
                *guard = Some(conn);
            }
            Err(error) => {
                tracing::warn!(%error, "the side connection for CANCEL SQL did not open");
                return;
            }
        }
    }
    let Some(conn) = guard.as_ref() else {
        return;
    };
    // From the check to the server's answer the statement cannot end
    // unseen: its end waits, then takes the break if it came too late.
    let refused = shared.while_running(generation, || {
        let sql = format!("ALTER SYSTEM CANCEL SQL '{sid}, {serial}'");
        match conn.execute(&sql, &[]) {
            Ok(_) => {
                shared.break_sent.store(true, Ordering::Release);
                false
            }
            Err(error) => {
                tracing::warn!(error = %chain(&error), "CANCEL SQL refused");
                true
            }
        }
    });
    // A side connection that failed (a timeout: the server stopped
    // answering) is opened again at the next Stop.
    if refused == Some(true) {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plsql_create_names_what_it_made() {
        assert_eq!(
            created_object("create or replace editionable package body shop.p as begin null; end;"),
            Some((Some("SHOP".into()), "P".into(), "PACKAGE BODY".into()))
        );
        assert_eq!(
            created_object("CREATE PROCEDURE \"MixedCase\" IS BEGIN NULL; END;"),
            Some((None, "MixedCase".into(), "PROCEDURE".into()))
        );
        assert_eq!(created_object("create table t (a number)"), None);
        // The tree's Compile (D-163).
        let compiled = created_object;
        assert_eq!(
            compiled("ALTER PACKAGE \"KERNO_TEST\".\"Pkg\" COMPILE BODY"),
            Some((
                Some("KERNO_TEST".into()),
                "Pkg".into(),
                "PACKAGE BODY".into()
            ))
        );
        assert_eq!(
            compiled("ALTER MATERIALIZED VIEW v COMPILE"),
            Some((None, "V".into(), "MATERIALIZED VIEW".into()))
        );
        assert_eq!(compiled("ALTER TABLE t ADD c NUMBER"), None);
        assert_eq!(compiled("ALTER VIEW v READ ONLY"), None);
        assert_eq!(created_object("begin null; end;"), None);
        assert!(begins("  set transaction read write"));
        assert!(!begins("set role all"));
    }

    /// What a write cancelled in the user's transaction says (D-161): kept
    /// when its undo records grew, nothing when they did not, unknown without
    /// the right to read them (a query says nothing then).
    #[test]
    fn a_cancelled_write_says_what_it_left() {
        let said = |before, after, query| kept_notice(before, after, query).map(|n| n.message);
        assert!(
            said(Some(2), Some(4), false)
                .unwrap()
                .contains("after the server had run it")
        );
        assert!(
            said(Some(0), Some(2), true)
                .unwrap()
                .contains("after the server had run it")
        );
        assert_eq!(said(Some(4), Some(4), false), None);
        assert!(said(None, Some(4), false).unwrap().contains("cannot tell"));
        assert!(said(None, None, false).unwrap().contains("cannot tell"));
        assert_eq!(said(None, None, true), None);
        assert!(is_query(" with x as (select 1 from dual) select * from x"));
        assert!(!is_query("/* select */ insert into t values (1)"));
        // Kerno's blocks never hold the quote that wraps them.
        for read_only in [false, true] {
            let block = after_block(read_only);
            assert_eq!(block.matches("~'").count(), 1, "{block}");
        }
    }

    /// A break is sent only while its statement runs, and the statement's
    /// end waits until it is sent (review of K89).
    #[test]
    fn a_break_is_sent_only_while_its_statement_runs() {
        let shared = Arc::new(Shared::default());
        let first = shared.start();
        assert_eq!(shared.while_running(first, || 1), Some(1));
        // A break under way holds the statement's end back.
        let sending = shared.clone();
        let sent = Arc::new(AtomicBool::new(false));
        let flag = sent.clone();
        let sender = std::thread::spawn(move || {
            sending.while_running(first, || {
                std::thread::sleep(Duration::from_millis(300));
                flag.store(true, Ordering::Release);
            })
        });
        std::thread::sleep(Duration::from_millis(50));
        shared.stop();
        assert!(sent.load(Ordering::Acquire), "the end did not wait");
        assert!(sender.join().unwrap().is_some());
        // Ended: nothing more is sent, nor for the next statement.
        assert_eq!(shared.while_running(first, || 2), None);
        let second = shared.start();
        assert_eq!(shared.while_running(first, || 3), None);
        assert_eq!(shared.while_running(second, || 4), Some(4));
    }
}
