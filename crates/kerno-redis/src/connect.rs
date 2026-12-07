//! Opening a Redis or Valkey connection on Kerno's own stream: TCP or the
//! SSH tunnel's, wrapped in Kerno's TLS (ring, `kerno_core::tls`), handed
//! to the crate's multiplexed connection with no response timeout; then
//! Kerno's own setup in one round trip.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use kerno_core::config::{ConnectParams, TlsMode};
use kerno_core::error::{NOT_A_REDIS_SERVER, REDIS_CLOSED_AT_LOGIN, SERVER_TOO_OLD};
use kerno_core::keyvalue::{RespValue, ServerKind};
use kerno_core::{DbError, Error, Result};
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, ErrorKind, ProtocolVersion, RedisConnectionInfo, Value};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::value::resp;

/// Time allowed for a connection to be opened and set up, and for Kerno's
/// own reads (`PING`); never for a user's command.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The name every connection of Kerno's gives itself (`CLIENT SETNAME`).
pub(crate) const CLIENT_NAME: &str = "kerno";

/// What every connection of a session is opened with.
pub(crate) struct Target {
    params: ConnectParams,
    tls: Option<Arc<rustls::ClientConfig>>,
    pub(crate) timeout: Duration,
}

impl std::fmt::Debug for Target {
    // The parameters' password is redacted by `Secret`'s own `Debug`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("params", &self.params)
            .field("tls", &self.tls.is_some())
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Target {
    /// Checks `params` and builds the TLS configuration once. Redis's TLS
    /// has a port of its own: `disable` and `prefer` are plain TCP, nothing
    /// to fall back from (as Oracle's TCPS, D-155); `require` and stronger
    /// are TLS.
    pub(crate) fn new(params: &ConnectParams) -> Result<Self> {
        let mut timeout = DEFAULT_CONNECT_TIMEOUT;
        for (key, value) in &params.options {
            match key.as_str() {
                "connect_timeout" => {
                    let seconds: u64 = value.parse().map_err(|_| {
                        Error::Config(format!(
                            "connect_timeout must be a number of seconds, not \"{value}\""
                        ))
                    })?;
                    timeout = Duration::from_secs(seconds.max(1));
                }
                other => {
                    return Err(Error::Config(format!(
                        "Redis connections take no option \"{other}\" (only connect_timeout)"
                    )));
                }
            }
        }
        let tls = match params.tls.mode {
            TlsMode::Disable | TlsMode::Prefer => None,
            TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => {
                Some(Arc::new(kerno_core::tls::client_config(&params.tls)?))
            }
        };
        Ok(Self {
            params: params.clone(),
            tls,
            timeout,
        })
    }

    fn address(&self) -> String {
        format!("{}:{}", self.params.host, self.params.port)
    }
}

/// The database a connection's settings name: empty for 0, `N`, `dbN` or
/// `db N`.
pub(crate) fn database(name: Option<&str>) -> Result<u32> {
    let name = name.unwrap_or_default().trim();
    let digits = name.strip_prefix("db").map(str::trim_start).unwrap_or(name);
    if digits.is_empty() {
        return Ok(0);
    }
    digits.parse().map_err(|_| {
        Error::Config(format!(
            "the database of a Redis connection is a number (0, 1, …), not “{name}”"
        ))
    })
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// One connection: the crate's multiplexed connection, the task that drives
/// it (aborted when the link goes: the socket closes), the server's id for
/// it (`CLIENT ID`, for Stop) and why it ended once it did.
pub(crate) struct Link {
    pub(crate) con: MultiplexedConnection,
    pub(crate) id: Option<i64>,
    driver: tokio::task::JoinHandle<()>,
    gone: Arc<OnceLock<()>>,
}

impl Link {
    /// Whether the connection has ended (the server closed it, the network
    /// went), learned without sending anything.
    pub(crate) fn is_gone(&self) -> bool {
        self.gone.get().is_some()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// What the first connection of a session learns.
pub(crate) struct Hello {
    pub(crate) kind: ServerKind,
    pub(crate) version: String,
    /// The `COMMAND` reply and `COMMAND COUNT`, or why they could not be
    /// read.
    pub(crate) table: std::result::Result<(RespValue, i64), String>,
}

/// What a link's setup sends after the crate's own (`HELLO 3 AUTH`,
/// `SELECT`, `CLIENT SETINFO`).
#[derive(Clone, Copy)]
pub(crate) struct Setup {
    /// `HELLO` (the server and its version) and the command table: the
    /// session's first connection.
    pub(crate) hello: bool,
    /// `CLIENT NO-TOUCH on`: the connections of a read-only session.
    pub(crate) no_touch: bool,
}

/// Opens a connection to database `db` and sets it up, all within the
/// target's timeout.
pub(crate) async fn open(target: &Target, db: u32, setup: Setup) -> Result<(Link, Option<Hello>)> {
    let address = target.address();
    match tokio::time::timeout(target.timeout, open_now(target, db, setup)).await {
        Ok(opened) => opened,
        Err(_) => Err(Error::Connect(format!(
            "no answer from {address} after {} s",
            target.timeout.as_secs()
        ))),
    }
}

async fn open_now(target: &Target, db: u32, setup: Setup) -> Result<(Link, Option<Hello>)> {
    let params = &target.params;
    let tcp: Box<dyn Stream> = match &params.tunnel {
        Some(tunnel) => Box::new(
            tunnel
                .open_stream(&params.host, params.port)
                .await
                .map_err(|error| Error::Ssh(Box::new(error)))?,
        ),
        None => Box::new(
            tokio::net::TcpStream::connect((params.host.as_str(), params.port))
                .await
                .map_err(|error| Error::Connect(error.to_string()))?,
        ),
    };
    let stream: Box<dyn Stream> = match &target.tls {
        None => tcp,
        Some(config) => {
            let name = ServerName::try_from(params.host.clone())
                .map_err(|error| Error::Tls(format!("{}: {error}", params.host)))?;
            Box::new(
                tokio_rustls::TlsConnector::from(config.clone())
                    .connect(name, tcp)
                    .await
                    .map_err(|error| Error::Tls(tls_text(&error)))?,
            )
        }
    };
    let mut info = RedisConnectionInfo::default()
        .set_db(i64::from(db))
        .set_protocol(ProtocolVersion::RESP3)
        .set_lib_name("kerno", env!("CARGO_PKG_VERSION"));
    if !params.user.is_empty() {
        info = info.set_username(&params.user);
    }
    if let Some(password) = &params.password {
        info = info.set_password(password.expose());
    }
    // No response timeout: the crate's default (500 ms) fails a blocking
    // command while the server keeps it, and a value that arrives later is
    // popped and its reply thrown away (verified, M13).
    let config = AsyncConnectionConfig::new()
        .set_response_timeout(None)
        .set_connection_timeout(None);
    let (con, driver) = MultiplexedConnection::new_with_config(&info, stream, config)
        .await
        .map_err(|error| connect_error(&error, target))?;
    let gone = Arc::new(OnceLock::new());
    let driver = {
        let gone = gone.clone();
        tokio::spawn(async move {
            driver.await;
            let _ = gone.set(());
        })
    };
    let mut link = Link {
        con,
        id: None,
        driver,
        gone,
    };

    let mut pipe = redis::pipe();
    pipe.cmd("CLIENT").arg("ID");
    pipe.cmd("CLIENT").arg("SETNAME").arg(CLIENT_NAME);
    if setup.no_touch {
        pipe.cmd("CLIENT").arg("NO-TOUCH").arg("on");
    }
    if setup.hello {
        pipe.cmd("HELLO");
        pipe.cmd("COMMAND").arg("COUNT");
        pipe.cmd("COMMAND");
    }
    let count = pipe.len();
    let replies = link
        .con
        .send_packed_commands(&pipe, 0, count)
        .await
        .map_err(|error| connect_error(&error, target))?;
    let mut replies = replies.into_iter();
    let mut next = || replies.next().unwrap_or(Value::Nil);
    link.id = match next() {
        Value::Int(id) => Some(id),
        _ => None,
    };
    if let Value::ServerError(error) = next() {
        tracing::warn!(code = error.code(), "CLIENT SETNAME refused");
    }
    if setup.no_touch
        && let Value::ServerError(error) = next()
    {
        // Before Redis 7.2 / Valkey 7.2: reads then reset keys' idle time;
        // they still write nothing.
        tracing::warn!(code = error.code(), "CLIENT NO-TOUCH refused");
    }
    if !setup.hello {
        return Ok((link, None));
    }
    let hello = match next() {
        Value::ServerError(error) => return Err(Error::Connect(server_text(&error))),
        other => resp(other),
    };
    let field = |name: &str| {
        hello
            .field(name)
            .and_then(RespValue::text)
            .map(str::to_string)
    };
    let kind = ServerKind::from_hello(&field("server").unwrap_or_default());
    let version = field("version").unwrap_or_default();
    match field("mode").as_deref() {
        Some("cluster") => return Err(not_standalone("a Redis Cluster node")),
        Some("sentinel") => return Err(not_standalone("a Sentinel")),
        _ => {}
    }
    if kind == ServerKind::Redis && major(&version) < 7 {
        return Err(Error::Connect(format!(
            "Redis {version} {SERVER_TOO_OLD}: Kerno works with Redis 7 and later (it reads \
             the command table's key specifications), and with Valkey"
        )));
    }
    let (count, table) = (next(), next());
    let table = match (count, table) {
        (Value::ServerError(error), _) | (_, Value::ServerError(error)) => Err(server_text(&error)),
        (Value::Int(count), table) => Ok((resp(table), count)),
        _ => Err("COMMAND COUNT is not a number".into()),
    };
    Ok((
        link,
        Some(Hello {
            kind,
            version,
            table,
        }),
    ))
}

fn major(version: &str) -> u32 {
    version
        .split('.')
        .next()
        .and_then(|major| major.parse().ok())
        .unwrap_or(0)
}

fn not_standalone(what: &str) -> Error {
    Error::Connect(format!(
        "this server is {what}: {}",
        kerno_core::error::REDIS_NOT_STANDALONE
    ))
}

/// A TLS failure's text, with rustls's own error when it is the cause.
fn tls_text(error: &std::io::Error) -> String {
    match error.get_ref() {
        Some(inner) => inner.to_string(),
        None => error.to_string(),
    }
}

/// A server error as text: its details, then its code in brackets, as
/// `error::explain` reads them.
pub(crate) fn server_text(error: &redis::ServerError) -> String {
    format!(
        "{} [{}]",
        RespValue::error_text(error.details().unwrap_or_default()),
        RespValue::error_text(error.code())
    )
}

/// A failure of the crate's setup (the login, `SELECT`, or a server that is
/// not Redis) in the words `error::explain` reads.
fn connect_error(error: &redis::RedisError, target: &Target) -> Error {
    let address = target.address();
    if error.kind() == ErrorKind::Parse {
        return Error::Connect(format!(
            "{address} {NOT_A_REDIS_SERVER} (its first answer is no Redis reply: {error})"
        ));
    }
    if let Some(code) = error.code() {
        if code == "NOAUTH" && target.params.password.is_none() {
            return Error::PasswordRequired;
        }
        return Error::Connect(format!(
            "{} [{}]",
            RespValue::error_text(error.detail().unwrap_or_default()),
            RespValue::error_text(code)
        ));
    }
    if error.is_connection_dropped() || error.is_unrecoverable_error() && error.is_io_error() {
        return Error::Connect(format!("{address} {REDIS_CLOSED_AT_LOGIN} ({error})"));
    }
    Error::Connect(error.to_string())
}

/// A failure while a command runs: the server's error with its code and,
/// for `NOPERM`, the command named in words; a lost connection as closed.
pub(crate) fn command_error(error: &redis::RedisError) -> Error {
    match error.code() {
        Some(code) => db_error(code, error.detail().unwrap_or_default()).into(),
        None if error.is_io_error() || error.is_connection_dropped() => {
            Error::Closed(error.to_string())
        }
        None => Error::Protocol(error.to_string()),
    }
}

/// A server error answering a command, in Kerno's form.
pub(crate) fn db_error(code: &str, detail: &str) -> DbError {
    // A hostile server's error line may be megabytes (D-181).
    let (code, detail) = (&RespValue::error_text(code), &RespValue::error_text(detail));
    let (code, detail) = (code.as_str(), detail.as_str());
    if code == "NOPERM" {
        // "User kerno_readonly has no permissions to run the 'client|unblock' command"
        let user = detail
            .strip_prefix("User ")
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or("this user");
        let command = detail
            .split_once("run the '")
            .and_then(|(_, rest)| rest.split_once('\''))
            .map(|(command, _)| command.to_ascii_uppercase().replace('|', " "));
        let message = match command {
            Some(command) => {
                format!("The server's user “{user}” may not run {command} on this server.")
            }
            None => format!("The server's user “{user}” may not do this on this server."),
        };
        return DbError {
            message,
            code: Some(code.into()),
            detail: Some(detail.into()),
            ..DbError::default()
        };
    }
    // What a server in another role or state answers (K90 review, D-179):
    // said in words, the server's own words kept. Kerno never sends a
    // command again after one of these: a write may have been refused only.
    let plain = match code {
        "MOVED" | "ASK" => Some(format!(
            "This server is part of a cluster, and the key is served by another node ({}): \
             Kerno does not follow cluster redirects. Nothing was written here; connect to that \
             node to work on this key.",
            detail.split(' ').nth(1).unwrap_or("its address not given")
        )),
        "READONLY" => Some(
            "This server is a read-only replica: it refused the write. Connect to its primary \
             to write."
                .to_string(),
        ),
        "LOADING" => Some(
            "The server is still loading its data from disk and refused the command: try again \
             in a moment."
                .to_string(),
        ),
        "BUSY" => Some(
            "The server is busy running a script and refused the command: try again when it \
             ends, or stop the script (SCRIPT KILL)."
                .to_string(),
        ),
        _ => None,
    };
    DbError {
        detail: plain.is_some().then(|| detail.into()),
        message: plain.unwrap_or_else(|| detail.to_string()),
        code: Some(code.into()),
        ..DbError::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_is_a_number_written_three_ways() {
        assert_eq!(database(None).unwrap(), 0);
        assert_eq!(database(Some("")).unwrap(), 0);
        assert_eq!(database(Some("3")).unwrap(), 3);
        assert_eq!(database(Some("db3")).unwrap(), 3);
        assert_eq!(database(Some("db 15")).unwrap(), 15);
        for wrong in ["kerno", "-1", "db x", "3.5"] {
            assert!(database(Some(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn noperm_names_the_user_and_the_command() {
        let error = db_error(
            "NOPERM",
            "User kerno_readonly has no permissions to run the 'client|unblock' command",
        );
        assert_eq!(
            error.message,
            "The server's user “kerno_readonly” may not run CLIENT UNBLOCK on this server."
        );
        assert_eq!(error.code.as_deref(), Some("NOPERM"));
        let other = db_error(
            "WRONGTYPE",
            "Operation against a key holding the wrong kind of value",
        );
        assert_eq!(
            other.to_string(),
            "Operation against a key holding the wrong kind of value [WRONGTYPE]"
        );
    }

    #[test]
    fn only_connect_timeout_is_an_option() {
        let mut params = kerno_core::testing::redis_params(56379);
        params.options.insert("connect_timeout".into(), "3".into());
        assert_eq!(
            Target::new(&params).unwrap().timeout,
            Duration::from_secs(3)
        );
        params.options.insert("protocol".into(), "2".into());
        let refused = Target::new(&params).unwrap_err().to_string();
        assert!(refused.contains("no option \"protocol\""), "{refused}");
    }
}
