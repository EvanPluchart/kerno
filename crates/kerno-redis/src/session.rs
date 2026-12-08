//! A Redis or Valkey session: one connection per database in use (the
//! database is state every clone of a multiplexed connection shares), the
//! command table read once, every command checked on the arguments it
//! sends, and the SQL side of `Session` refusing in words.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::dialect::Dialect;
use kerno_core::driver::{AdminView, Session, TxState};
use kerno_core::exec::ExecSink;
use kerno_core::keyvalue::{
    AdminRead, CommandClass, CommandTable, Console, KeyInfo, KeyKind, KeyName, KeyValue, RespValue,
    ScanPage, ServerKind,
};
use kerno_core::schema::{
    DatabaseInfo, ExtensionInfo, ObjectRef, SchemaInfo, SchemaObjects, ServerInfo, TableRef,
    TableStructure,
};
use kerno_core::sql::Catalog;
use kerno_core::{DbError, Engine, Error, Result};
use redis::Value;
use redis::aio::MultiplexedConnection;

use crate::connect::{self, Link, Setup, Target, command_error, db_error};
use crate::console::RedisConsole;
use crate::dialect::RedisDialect;
use crate::value::resp;

/// What every SQL surface of a Redis session answers.
const NOT_SQL: &str = "Redis has no SQL, tables or schemas: its keys and commands are in \
                       Kerno's Redis views";

/// How many times the names a `SCAN` page asked for (`COUNT`) a page may
/// hold before Kerno refuses it (D-181): a server passes the hint by a few
/// names of a hash bucket, a broken or hostile one by any number.
const PAGE_OVERSHOOT: usize = 10;

/// A session on a Redis or Valkey server.
pub struct RedisSession {
    target: Arc<Target>,
    read_only: bool,
    /// The connection's database, opened at connect.
    db: u32,
    server: ServerInfo,
    kind: ServerKind,
    table: Arc<CommandTable>,
    links: tokio::sync::Mutex<HashMap<u32, Arc<Link>>>,
    closed: AtomicBool,
}

impl std::fmt::Debug for RedisSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisSession")
            .field("target", &self.target)
            .field("db", &self.db)
            .field("server", &self.server.version)
            .finish_non_exhaustive()
    }
}

impl RedisSession {
    /// Opens the session's first connection (its database's): the server's
    /// kind and version from `HELLO`, its command table, `CLIENT ID`,
    /// `CLIENT SETNAME kerno`, and `CLIENT NO-TOUCH on` when read-only.
    pub async fn connect(params: &ConnectParams) -> Result<Self> {
        let target = Arc::new(Target::new(params)?);
        let db = connect::database(params.database.as_deref())?;
        let setup = Setup {
            hello: true,
            no_touch: params.read_only,
        };
        let (link, hello) = connect::open(&target, db, setup).await?;
        let hello = hello.ok_or_else(|| Error::Protocol("no HELLO answer".into()))?;
        let table = match hello.table {
            Ok((reply, count)) => CommandTable::from_reply(&reply, count),
            Err(why) => CommandTable::unavailable(why),
        };
        if let Some(why) = table.broken() {
            tracing::warn!(why, "the server's command table is not trusted");
        }
        let numbers: Vec<u32> = hello
            .version
            .split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect();
        let number = |at: usize| numbers.get(at).copied().unwrap_or(0);
        let server = ServerInfo {
            version: format!("{} {}", hello.kind.label(), hello.version),
            version_number: (number(0), number(1), number(2)),
        };
        Ok(Self {
            target,
            read_only: params.read_only,
            db,
            server,
            kind: hello.kind,
            table: Arc::new(table),
            links: tokio::sync::Mutex::new(HashMap::from([(db, Arc::new(link))])),
            closed: AtomicBool::new(false),
        })
    }

    /// The connection the app shares for database `db`, opened on first use.
    async fn link(&self, db: u32) -> Result<Arc<Link>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed("the session was closed".into()));
        }
        if let Some(link) = self.links.lock().await.get(&db) {
            if link.is_gone() {
                return Err(Error::Closed("the server closed the connection".into()));
            }
            return Ok(link.clone());
        }
        // Opened without the map's lock, so that the other databases and
        // `gone` never wait for a connect; two callers that open the same
        // database at once keep the first one in the map.
        let setup = Setup {
            hello: false,
            no_touch: self.read_only,
        };
        let (link, _) = connect::open(&self.target, db, setup).await?;
        let mut links = self.links.lock().await;
        Ok(links.entry(db).or_insert_with(|| Arc::new(link)).clone())
    }

    /// Checks `args` for a shared connection: the classifier, then whether
    /// it would hold or change the connection for every caller.
    fn check_shared(&self, args: &[Vec<u8>], confirmed: bool) -> Result<()> {
        gate(&self.table, args, self.read_only, confirmed)?;
        match self.table.holds_its_connection(args) {
            Some(why) => Err(Error::Unsupported(why)),
            None => Ok(()),
        }
    }
}

/// Whether `args` may be sent on a connection that is `read_only` or not:
/// a refusal in words (`ReadOnly` when only read-only refuses it), a write
/// or a dangerous command only once `confirmed` (D-173: the app's second
/// lock behind its own door).
pub(crate) fn gate(
    table: &CommandTable,
    args: &[Vec<u8>],
    read_only: bool,
    confirmed: bool,
) -> Result<()> {
    match table.classify(args, read_only) {
        CommandClass::Read | CommandClass::ConnectionLocal => Ok(()),
        CommandClass::Write | CommandClass::Dangerous(_) if confirmed => Ok(()),
        CommandClass::Write => Err(Error::Asks(format!(
            "{} writes: it is sent only once the user said yes",
            args.first()
                .map(|name| name.escape_ascii().to_string().to_ascii_uppercase())
                .unwrap_or_default()
        ))),
        CommandClass::Dangerous(why) => Err(Error::Asks(why)),
        CommandClass::Refused(why) => Err(
            match read_only && !matches!(table.classify(args, false), CommandClass::Refused(_)) {
                true => Error::ReadOnly(why),
                false => Error::Unsupported(why),
            },
        ),
    }
}

/// Sends `args` exactly as they are, as bytes, and reads the reply as the
/// server sent it: an error answering the command is an `Error::Db`.
pub(crate) async fn send(con: &mut MultiplexedConnection, args: &[Vec<u8>]) -> Result<RespValue> {
    let mut cmd = redis::Cmd::new();
    for arg in args {
        cmd.arg(arg.as_slice());
    }
    match con.send_packed_command(&cmd).await {
        Ok(Value::ServerError(error)) => {
            Err(db_error(error.code(), error.details().unwrap_or_default()).into())
        }
        Ok(value) => Ok(resp(value)),
        Err(error) => Err(command_error(&error)),
    }
}

fn not_sql<T>() -> Result<T> {
    Err(Error::Unsupported(NOT_SQL.into()))
}

#[async_trait]
impl Session for RedisSession {
    fn engine(&self) -> Engine {
        Engine::Redis
    }

    fn dialect(&self) -> &dyn Dialect {
        &RedisDialect
    }

    /// `Valkey 9.2.1` or `Redis 8.12.0`, from `HELLO`.
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    /// `db N`.
    fn database(&self) -> Option<String> {
        Some(format!("db {}", self.db))
    }

    fn tx_state(&self) -> TxState {
        TxState::Idle
    }

    /// Redis runs commands, not SQL: nothing is sent.
    async fn execute(&self, _sql: &str, _sink: &mut ExecSink) -> Result<()> {
        not_sql()
    }

    /// Nothing to stop: the session's own connections never run a blocking
    /// command or a script (`holds_its_connection` refuses them there), and
    /// one long command cannot be stopped. A console has its own Stop.
    async fn cancel(&self) -> Result<()> {
        Ok(())
    }

    async fn ping(&self) -> Result<()> {
        let mut con = self.link(self.db).await?.con.clone();
        let timeout = self.target.timeout;
        match tokio::time::timeout(timeout, send(&mut con, &[b"PING".to_vec()])).await {
            Ok(reply) => reply.map(drop),
            Err(_) => Err(Error::Closed(format!(
                "no answer to PING after {} s",
                timeout.as_secs()
            ))),
        }
    }

    async fn gone(&self) -> Option<DbError> {
        let links = self.links.lock().await;
        links
            .get(&self.db)
            .filter(|link| link.is_gone())
            .map(|_| DbError::message("the server closed the connection"))
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.links.lock().await.clear();
    }

    fn key_value(&self) -> Option<&dyn KeyValue> {
        Some(self)
    }

    async fn databases(&self) -> Result<Vec<DatabaseInfo>> {
        not_sql()
    }

    async fn schemas(&self) -> Result<Vec<SchemaInfo>> {
        not_sql()
    }

    async fn objects(&self, _schema: &str) -> Result<SchemaObjects> {
        not_sql()
    }

    async fn table_structure(&self, _table: &TableRef) -> Result<TableStructure> {
        not_sql()
    }

    async fn ddl(&self, _object: &ObjectRef) -> Result<String> {
        not_sql()
    }

    async fn extensions(&self) -> Result<Vec<ExtensionInfo>> {
        not_sql()
    }

    async fn completion_catalog(&self) -> Result<Catalog> {
        not_sql()
    }

    /// Redis's administration is `KeyValue::admin`.
    fn admin_query(&self, _view: AdminView) -> Option<String> {
        None
    }

    async fn cancel_session(&self, _id: &str) -> Result<()> {
        not_sql()
    }

    async fn terminate_session(&self, _id: &str) -> Result<()> {
        not_sql()
    }
}

#[async_trait]
impl KeyValue for RedisSession {
    fn server_kind(&self) -> &ServerKind {
        &self.kind
    }

    fn commands(&self) -> &Arc<CommandTable> {
        &self.table
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    async fn run(&self, db: u32, args: &[Vec<u8>], confirmed: bool) -> Result<RespValue> {
        self.check_shared(args, confirmed)?;
        let mut con = self.link(db).await?.con.clone();
        send(&mut con, args).await
    }

    async fn run_many(
        &self,
        db: u32,
        commands: &[Vec<Vec<u8>>],
        confirmed: bool,
    ) -> Result<Vec<RespValue>> {
        for args in commands {
            self.check_shared(args, confirmed)?;
        }
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for args in commands {
            let mut cmd = redis::Cmd::new();
            for arg in args {
                cmd.arg(arg.as_slice());
            }
            pipe.add_command(cmd);
        }
        let mut con = self.link(db).await?.con.clone();
        let replies = con
            .send_packed_commands(&pipe, 0, commands.len())
            .await
            .map_err(|error| command_error(&error))?;
        Ok(replies.into_iter().map(resp).collect())
    }

    async fn scan(
        &self,
        db: u32,
        cursor: u64,
        pattern: Option<&[u8]>,
        kind: Option<&[u8]>,
        count: u32,
    ) -> Result<ScanPage> {
        let mut args = vec![b"SCAN".to_vec(), cursor.to_string().into_bytes()];
        if let Some(pattern) = pattern {
            args.push(b"MATCH".to_vec());
            args.push(pattern.to_vec());
        }
        args.push(b"COUNT".to_vec());
        args.push(count.to_string().into_bytes());
        if let Some(kind) = kind {
            args.push(b"TYPE".to_vec());
            args.push(kind.to_vec());
        }
        let page = self.run(db, &args, false).await?;
        // What a broken or hostile server answers is said by its shape, never
        // by its bytes (D-181).
        let (next, listed, names) = match page.items() {
            Some([next, listed @ RespValue::Array(names)]) => (next, listed, names),
            _ => {
                return Err(Error::Protocol(format!(
                    "SCAN answered {} where a server answers a cursor and a list of names",
                    page.shape()
                )));
            }
        };
        let next = next
            .text()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| {
                Error::Protocol(format!(
                    "SCAN answered a cursor that is not a number ({})",
                    next.shape()
                ))
            })?;
        // `COUNT` is a hint a server may pass a little; a page far larger
        // would be held whole and have the type of each name asked.
        let most = count as usize * PAGE_OVERSHOOT;
        if names.len() > most {
            return Err(Error::Protocol(format!(
                "SCAN answered a page that is {} where Kerno asked for about {count} names: \
                 Kerno holds no page larger than {most}",
                listed.shape()
            )));
        }
        let names: Vec<Vec<u8>> = names
            .iter()
            .map(|name| match name {
                RespValue::Bulk(bytes) => Ok(bytes.clone()),
                other => Err(Error::Protocol(format!(
                    "SCAN listed {} as a key name",
                    other.shape()
                ))),
            })
            .collect::<Result<_>>()?;
        let questions: Vec<Vec<Vec<u8>>> = names
            .iter()
            .flat_map(|name| {
                [
                    vec![b"TYPE".to_vec(), name.clone()],
                    vec![b"PTTL".to_vec(), name.clone()],
                ]
            })
            .collect();
        let answers = self.run_many(db, &questions, false).await?;
        let mut refused = Vec::new();
        let keys = names
            .into_iter()
            .zip(answers.chunks(2))
            .filter_map(|(name, answer)| {
                if let Some(RespValue::Error { code, .. }) = answer.first()
                    && code.as_deref() == Some("NOPERM")
                {
                    refused.push(KeyName(name));
                    return None;
                }
                let kind = answer.first()?.text()?;
                // Gone between the scan and its type.
                if kind == "none" {
                    return None;
                }
                let ttl_ms = match answer.get(1)? {
                    RespValue::Int(-2) => return None,
                    RespValue::Int(ms) if *ms >= 0 => Some(*ms),
                    _ => None,
                };
                Some(KeyInfo {
                    name: KeyName(name),
                    // Bounded: a hostile type name can be megabytes (D-181).
                    kind: KeyKind::from_type(&RespValue::error_text(kind)),
                    ttl_ms,
                })
            })
            .collect();
        Ok(ScanPage {
            cursor: next,
            keys,
            refused,
        })
    }

    /// Fixed command words: never a user's argument in command position.
    async fn admin(&self, db: u32, read: AdminRead) -> Result<RespValue> {
        let mut con = self.link(db).await?.con.clone();
        send(&mut con, &read.args()).await
    }

    async fn console(&self, db: u32) -> Result<Arc<dyn Console>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed("the session was closed".into()));
        }
        Ok(Arc::new(
            RedisConsole::open(self.target.clone(), self.table.clone(), self.read_only, db).await?,
        ))
    }
}
