//! Opening an Oracle connection: the connect descriptor Kerno builds, the
//! relay in front of the server, TLS (TCPS), and oracledb's errors in
//! Kerno's terms (K89, D-155).

use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::Duration;

use kerno_core::config::{ConnectParams, TlsMode};
use kerno_core::{DbError, Error, Result};
use oracledb::{Config, Connection, ErrorKind};

use crate::relay::Relay;

/// Default time allowed for the connection to be established.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The connection's own options: `connect_timeout` (seconds) and `sid` (a
/// SID to connect to instead of the database field's service name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Options {
    pub timeout: Duration,
    pub sid: Option<String>,
}

pub(crate) fn options(params: &ConnectParams) -> Result<Options> {
    let mut options = Options {
        timeout: DEFAULT_CONNECT_TIMEOUT,
        sid: None,
    };
    for (key, value) in &params.options {
        match key.as_str() {
            "connect_timeout" => {
                let seconds: u64 = value.parse().map_err(|_| {
                    Error::Config(format!(
                        "connect_timeout must be a number of seconds, not \"{value}\""
                    ))
                })?;
                options.timeout = Duration::from_secs(seconds.max(1));
            }
            "sid" => options.sid = Some(value.trim().to_string()).filter(|sid| !sid.is_empty()),
            _ => {
                return Err(Error::Config(format!(
                    "\"{key}\" is not an option of Oracle connections (only connect_timeout and sid)"
                )));
            }
        }
    }
    Ok(options)
}

/// A host, service or SID written into the descriptor as it is: one that
/// would change the descriptor (brackets, `=`, quotes, spaces) is refused.
fn plain<'a>(what: &str, value: &'a str) -> Result<&'a str> {
    let bad = |c: char| {
        matches!(c, '(' | ')' | '=' | '"' | '\'' | '\\') || c.is_whitespace() || c.is_control()
    };
    if value.is_empty() || value.contains(bad) {
        return Err(Error::Config(format!(
            "the {what} \"{value}\" holds a character Oracle's connect descriptor cannot take"
        )));
    }
    Ok(value)
}

/// TCPS for `require`, `verify-ca` and `verify-full`; plain TCP for
/// `disable` and `prefer`, since TCPS listens on a port of its own and
/// cannot be tried on the same one. oracledb always checks the server's
/// certificate (against its wallet or the web's authorities) and its host
/// name: every TCPS level is `verify-full` here (D-155).
pub(crate) fn tcps(params: &ConnectParams) -> bool {
    matches!(
        params.tls.mode,
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull
    )
}

/// The connect descriptor for `host:port`, as Kerno writes it: a service
/// name or a SID, `RETRY_DELAY=0` (else every failed connect waits one more
/// second, `connect_options.rs` 855), and the timeouts.
pub(crate) fn descriptor(params: &ConnectParams, host: &str, port: u16) -> Result<String> {
    let options = options(params)?;
    let host = plain("host", host)?;
    let target = match (
        &options.sid,
        params
            .database
            .as_deref()
            .filter(|db| !db.trim().is_empty()),
    ) {
        (Some(sid), _) => format!("(SID={})", plain("SID", sid)?),
        (None, Some(service)) => {
            format!("(SERVICE_NAME={})", plain("service name", service.trim())?)
        }
        (None, None) => {
            return Err(Error::Config(
                "an Oracle connection needs a service name (the database field) or a SID".into(),
            ));
        }
    };
    let protocol = if tcps(params) { "TCPS" } else { "TCP" };
    let seconds = options.timeout.as_secs();
    Ok(format!(
        "(DESCRIPTION=(RETRY_DELAY=0)(CONNECT_TIMEOUT={seconds})(TRANSPORT_CONNECT_TIMEOUT={seconds})\
         (ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))(CONNECT_DATA={target}))"
    ))
}

/// What a connection was opened with: the driver's connection and, on
/// plain TCP, the relay it goes through.
pub(crate) struct Link {
    pub conn: Connection,
    pub relay: Option<Arc<Relay>>,
}

/// Opens a connection; blocking, on the session's own thread. `entrance`
/// is where the server is reached (an SSH tunnel's entrance, or the host).
pub(crate) fn open(params: &ConnectParams, entrance: (String, u16)) -> Result<Link> {
    let options = options(params)?;
    if params
        .password
        .as_ref()
        .is_none_or(|password| password.expose().is_empty())
    {
        return Err(Error::PasswordRequired);
    }
    let (relay, host, port) = if tcps(params) {
        if params.tunnel.is_some() {
            return Err(Error::Tls(
                "TCPS through an SSH tunnel is not available: the driver would check the \
                 server's certificate against the tunnel's address"
                    .into(),
            ));
        }
        (None, entrance.0.clone(), entrance.1)
    } else {
        // Kerno's own connect first: a refused port, a host not found and a
        // timeout are the system's words, said for the server's address.
        let address = (entrance.0.as_str(), entrance.1)
            .to_socket_addrs()
            .map_err(|error| Error::Connect(format!("{}:{}: {error}", params.host, params.port)))?
            .next()
            .ok_or_else(|| {
                Error::Connect(format!(
                    "{}:{}: failed to lookup address information",
                    params.host, params.port
                ))
            })?;
        let relay = Relay::start(address, options.timeout).map_err(|error| {
            let error = if error.kind() == std::io::ErrorKind::TimedOut {
                format!(
                    "no answer from {}:{} after {} s",
                    params.host,
                    params.port,
                    options.timeout.as_secs()
                )
            } else {
                error.to_string()
            };
            Error::Connect(format!("{}:{}: {error}", params.host, params.port))
        })?;
        let (ip, port) = (relay.address.ip().to_string(), relay.address.port());
        (Some(Arc::new(relay)), ip, port)
    };
    let conn = open_direct(params, (host, port))?;
    Ok(Link { conn, relay })
}

/// Connects the driver itself to `host:port` (the relay, or the server
/// for TCPS and the side connection that cancels).
pub(crate) fn open_direct(
    params: &ConnectParams,
    (host, port): (String, u16),
) -> Result<Connection> {
    kerno_core::install_tls_provider();
    let options = options(params)?;
    let password = params
        .password
        .as_ref()
        .filter(|password| !password.expose().is_empty())
        .ok_or(Error::PasswordRequired)?;
    let mut config = Config::default()
        .set_credentials(&params.user, password.expose())
        .set_connect_string(&descriptor(params, &host, port)?)
        .map_err(|error| Error::Config(error.to_string()))?
        .set_transport_connect_timeout(Some(options.timeout))
        .set_driver_name("kerno");
    if tcps(params)
        && let Some(ca) = &params.tls.ca_file
    {
        // A wallet: the folder holding `ewallet.pem` (its certificates the
        // authorities to trust), or that file.
        let folder = match ca.is_dir() {
            true => ca.clone(),
            false => ca
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default(),
        };
        config = config.set_wallet_location(folder.display().to_string());
    }
    oracledb::connect(config).map_err(|error| connect_error(error, params, &options))
}

/// A failure while connecting, in words `error::explain` reads.
fn connect_error(error: oracledb::Error, params: &ConnectParams, options: &Options) -> Error {
    let at = format!("{}:{}", params.host, params.port);
    match error.kind() {
        ErrorKind::DbError(_) => server_error(&error, None),
        ErrorKind::NoCredentials => Error::PasswordRequired,
        ErrorKind::CallTimeoutExceeded => Error::Connect(format!(
            "no answer from {at} after {} s",
            options.timeout.as_secs()
        )),
        ErrorKind::TlsOperation | ErrorKind::WalletUnreadable(_) | ErrorKind::PemFileOperation => {
            Error::Tls(chain(&error))
        }
        ErrorKind::StreamOperation if tcps(params) => Error::Tls(chain(&error)),
        _ => Error::Connect(format!("{at}: {}", chain(&error))),
    }
}

/// An error and the errors under it, as one line: oracledb's own words
/// (`stream operation failed`) say little without their source.
pub(crate) fn chain(error: &oracledb::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

/// A server error as the UI shows it: its first line the message, the rest
/// (the `ORA-06512` stack) the detail, `ORA-nnnnn` the code, and its
/// position in `sql`, which the server gives in UTF-8 bytes, as a
/// character's (1 for the first); none at offset 0, which the server also
/// gives for an error of no place.
pub(crate) fn server_error(error: &oracledb::Error, sql: Option<&str>) -> Error {
    let ErrorKind::DbError(db) = error.kind() else {
        return Error::Protocol(chain(error));
    };
    let message = db.message();
    let (first, rest) = message.split_once('\n').unwrap_or((message, ""));
    let code = format!("ORA-{:05}", db.code());
    let first = first
        .strip_prefix(&format!("{code}: "))
        .unwrap_or(first)
        .trim_end();
    let position = sql.and_then(|sql| char_position(sql, db.offset()));
    DbError {
        message: first.to_string(),
        code: Some(code),
        severity: Some("ERROR".into()),
        detail: Some(rest.trim().to_string()).filter(|rest| !rest.is_empty()),
        hint: None,
        position,
    }
    .into()
}

/// The 1-based character at UTF-8 byte `offset` of `sql`; `None` for 0 or
/// an offset past the text.
pub(crate) fn char_position(sql: &str, offset: usize) -> Option<u32> {
    if offset == 0 || offset > sql.len() {
        return None;
    }
    // An offset inside a character points at that character.
    let start = (0..=offset).rev().find(|at| sql.is_char_boundary(*at))?;
    u32::try_from(sql[..start].chars().count() + 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_core::{Engine, Secret};

    fn params() -> ConnectParams {
        kerno_core::testing::params(Engine::Oracle)
    }

    #[test]
    fn the_descriptor_names_a_service_or_a_sid_and_never_waits_a_second() {
        let params = params();
        let text = descriptor(&params, "127.0.0.1", 40000).unwrap();
        assert!(text.starts_with("(DESCRIPTION=(RETRY_DELAY=0)"), "{text}");
        assert!(
            text.contains("(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT=40000)"),
            "{text}"
        );
        assert!(
            text.contains("(CONNECT_DATA=(SERVICE_NAME=FREEPDB1))"),
            "{text}"
        );
        let mut with_sid = params.clone();
        with_sid.options.insert("sid".into(), "FREE".into());
        assert!(
            descriptor(&with_sid, "h", 1)
                .unwrap()
                .contains("(SID=FREE)")
        );
        // What would change the descriptor is refused, not written.
        for bad in ["a)(HOST=evil", "a b", "x=y", "q\"", ""] {
            let mut params = params.clone();
            params.database = Some(bad.into());
            params.options.clear();
            assert!(
                matches!(descriptor(&params, "h", 1), Err(Error::Config(_))),
                "{bad:?}"
            );
        }
        assert!(descriptor(&params, "h)(PORT=1", 1).is_err());
        let mut other = params.clone();
        other.options.insert("sql_mode".into(), "x".into());
        assert!(matches!(options(&other), Err(Error::Config(_))));
    }

    /// Kerno's five TLS levels on Oracle: `disable` and `prefer` plain TCP,
    /// the others TCPS, whose certificate and name are always checked.
    #[test]
    fn tls_levels_map_to_tcp_or_tcps() {
        for (mode, secure) in [
            (TlsMode::Disable, false),
            (TlsMode::Prefer, false),
            (TlsMode::Require, true),
            (TlsMode::VerifyCa, true),
            (TlsMode::VerifyFull, true),
        ] {
            let mut params = params();
            params.tls.mode = mode;
            assert_eq!(tcps(&params), secure, "{mode:?}");
            let protocol = if secure {
                "(PROTOCOL=TCPS)"
            } else {
                "(PROTOCOL=TCP)"
            };
            assert!(
                descriptor(&params, "h", 2484).unwrap().contains(protocol),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn no_password_asks_for_one_and_none_is_ever_said() {
        let mut params = params();
        params.password = Some(Secret::new(""));
        assert!(matches!(
            open(&params, ("127.0.0.1".into(), 1)),
            Err(Error::PasswordRequired)
        ));
        params.password = None;
        assert!(matches!(
            open(&params, ("127.0.0.1".into(), 1)),
            Err(Error::PasswordRequired)
        ));
    }

    #[test]
    fn offsets_in_bytes_become_characters() {
        // `é` 2 bytes, `€` 3, `😀` 4: the name after them at byte 49 is the
        // 44th character (the trial's statement).
        let sql = "select 'é€😀' from kerno.sample_types where no_such_column = 1";
        let at = sql.find("no_such_column").unwrap();
        assert_eq!(
            char_position(sql, at),
            Some(sql[..at].chars().count() as u32 + 1)
        );
        assert_eq!(char_position(sql, 0), None);
        assert_eq!(char_position(sql, sql.len() + 1), None);
        // Inside a character: that character.
        let euro = sql.find('€').unwrap();
        assert_eq!(char_position(sql, euro + 1), char_position(sql, euro));
    }
}
