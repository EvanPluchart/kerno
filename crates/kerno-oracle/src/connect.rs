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

/// The option that names a wallet folder (D-178).
pub const WALLET_OPTION: &str = "wallet";

/// The connection's own options: `connect_timeout` (seconds), `sid` (a
/// SID to connect to instead of the database field's service name), `role`
/// (`sysdba` or `sysoper`: an administrative connection, D-163) and `wallet`
/// (a wallet folder, D-178).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Options {
    pub timeout: Duration,
    pub sid: Option<String>,
    pub auth_mode: Option<u8>,
    pub wallet: Option<std::path::PathBuf>,
}

pub(crate) fn options(params: &ConnectParams) -> Result<Options> {
    let mut options = Options {
        timeout: DEFAULT_CONNECT_TIMEOUT,
        sid: None,
        auth_mode: None,
        wallet: None,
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
            "role" => {
                options.auth_mode = match value.trim().to_ascii_lowercase().as_str() {
                    "" => None,
                    "sysdba" => Some(oracledb::AUTH_MODE_SYSDBA),
                    "sysoper" => Some(oracledb::AUTH_MODE_SYSOPER),
                    _ => {
                        return Err(Error::Config(format!(
                            "the role \"{value}\" is not one Kerno connects with (SYSDBA or SYSOPER)"
                        )));
                    }
                }
            }
            WALLET_OPTION => {
                options.wallet =
                    Some(value.trim())
                        .filter(|folder| !folder.is_empty())
                        .map(|folder| {
                            kerno_core::home::expand(folder, kerno_core::home::dir().as_deref())
                        });
            }
            _ => {
                return Err(Error::Config(format!(
                    "\"{key}\" is not an option of Oracle connections (only connect_timeout, sid, \
                     role and wallet)"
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
    open_with(params, entrance, None)
}

/// As [`open`], sending `new_password` in the login: an expired password
/// (ORA-28001) is changed as the session logs in (D-178).
pub(crate) fn open_with(
    params: &ConnectParams,
    entrance: (String, u16),
    new_password: Option<&str>,
) -> Result<Link> {
    let options = options(params)?;
    if params
        .password
        .as_ref()
        .is_none_or(|password| password.expose().is_empty())
    {
        return Err(Error::PasswordRequired);
    }
    // TLS files the driver could not take are refused before anything.
    wallet(params)?;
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
        // Through an SSH tunnel a listener's redirect is refused: the driver
        // would connect to the address it names itself, outside the tunnel.
        let follow_redirect = params.tunnel.is_none();
        let relay = Relay::start(address, options.timeout, follow_redirect).map_err(|error| {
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
    let conn = match open_direct_with(params, (host, port), new_password) {
        Ok(conn) => conn,
        Err(_) if relay.as_ref().is_some_and(|relay| relay.redirected()) => {
            return Err(redirect_refused(params));
        }
        Err(_) if relay.as_ref().is_some_and(|relay| relay.contested()) => {
            return Err(Error::Connect(
                "another program on this computer connected to the local port Kerno opened \
                 for this connection, at the same moment as Oracle's driver: Kerno refused \
                 both. Connect again"
                    .into(),
            ));
        }
        Err(error) => return Err(error),
    };
    Ok(Link { conn, relay })
}

/// A listener's redirect, refused through an SSH tunnel (review of K89).
fn redirect_refused(params: &ConnectParams) -> Error {
    Error::Connect(format!(
        "the listener at {}:{} sent the connection to another address (a redirect, as a RAC \
         SCAN listener or a shared server does), which Kerno does not follow through an SSH \
         tunnel: the driver would connect to it directly, outside the tunnel. Connect \
         through the tunnel to the database's own listener instead",
        params.host, params.port
    ))
}

/// Connects the driver itself to `host:port` (the relay, or the server
/// for TCPS and the side connection that cancels).
pub(crate) fn open_direct(
    params: &ConnectParams,
    (host, port): (String, u16),
) -> Result<Connection> {
    open_direct_with(params, (host, port), None)
}

fn open_direct_with(
    params: &ConnectParams,
    (host, port): (String, u16),
    new_password: Option<&str>,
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
    if let Some(new_password) = new_password {
        config = config.set_new_password(new_password);
    }
    if let Some(mode) = options.auth_mode {
        config = config.set_auth_mode(mode);
    }
    // The wallet folder lives while the driver connects: it reads it then.
    // The user's own wallet folder is given as it is, never copied (D-178).
    let folder = match wallet(params)? {
        Some(Wallet::Pem(pem)) => Some(PrivateFolder::holding(&pem)?),
        Some(Wallet::Folder(dir)) => {
            config = config.set_wallet_location(dir.display().to_string());
            if let Some(password) = &params.wallet_password {
                config = config.set_wallet_password(password.expose());
            }
            None
        }
        None => None,
    };
    if let Some(folder) = &folder {
        config = config.set_wallet_location(folder.path.display().to_string());
    }
    let connected = oracledb::connect(config);
    drop(folder);
    connected.map_err(|error| connect_error(error, params, &options))
}

/// The marker of a PEM certificate, and of an unencrypted PKCS #8 key, the
/// one private key form the driver reads without a wallet password
/// (`transport.rs`: `-----BEGIN PRIVATE KEY-----`).
const PEM_CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----";
const PEM_KEY: &str = "-----BEGIN PRIVATE KEY-----";

/// What the driver's wallet must hold for the TLS settings, or `None` for no
/// wallet (the web's authorities). oracledb reads one file,
/// `<wallet>/ewallet.pem`: its certificates are trusted beside the web's
/// authorities (webpki-roots) when it holds no private key, or are the
/// client's certificate chain when it holds one (`transport.rs`
/// `CustomClientCertResolver::populate`). So: a CA file (PEM) becomes that
/// file, a client certificate and its key (PEM, the key unencrypted PKCS #8)
/// that file too; both at once cannot be, and are refused; so is any file the
/// driver cannot take, and any file at all on a level that is plain TCP:
/// nothing configured is ever dropped silently (D-155).
pub(crate) fn wallet(params: &ConnectParams) -> Result<Option<Wallet>> {
    let tls = &params.tls;
    let files = [&tls.ca_file, &tls.cert_file, &tls.key_file];
    if let Some(dir) = options(params)?.wallet {
        return wallet_folder(params, &dir, files.iter().any(|file| file.is_some())).map(Some);
    }
    if params.wallet_password.is_some() {
        return Err(Error::Tls(
            "a wallet password was given without a wallet folder: choose the folder on the TLS \
             tab, or clear the password"
                .into(),
        ));
    }
    if !tcps(params) {
        if files.iter().any(|file| file.is_some()) {
            return Err(Error::Tls(
                "Oracle uses the CA and client certificate files only over TCPS (require, \
                 verify-ca or verify-full); with disable or prefer it connects in plain TCP, so \
                 the files would not be used"
                    .into(),
            ));
        }
        return Ok(None);
    }
    let read = |path: &std::path::PathBuf, what: &str| -> Result<String> {
        std::fs::read_to_string(path).map_err(|error| {
            Error::Tls(format!(
                "could not read the {what} {}: {error} (Oracle's driver takes PEM text)",
                path.display()
            ))
        })
    };
    match (&tls.ca_file, &tls.cert_file, &tls.key_file) {
        (None, None, None) => Ok(None),
        (_, Some(_), None) | (_, None, Some(_)) => Err(Error::Config(
            "a client certificate needs both the certificate file and the key file".into(),
        )),
        (Some(_), Some(_), Some(_)) => Err(Error::Tls(
            "Oracle's driver takes a CA certificate or a client certificate, not both: it reads \
             the certificates of a wallet that holds a key as the client's own"
                .into(),
        )),
        (Some(ca), None, None) => {
            let text = read(ca, "CA certificate")?;
            if !text.contains(PEM_CERTIFICATE) || text.contains("PRIVATE KEY") {
                return Err(Error::Tls(format!(
                    "{} is not a PEM CA certificate (-----BEGIN CERTIFICATE----- and no key): \
                     Oracle's driver cannot use it",
                    ca.display()
                )));
            }
            Ok(Some(Wallet::Pem(text)))
        }
        (None, Some(cert), Some(key)) => {
            let cert_text = read(cert, "client certificate")?;
            let key_text = read(key, "client key")?;
            if !cert_text.contains(PEM_CERTIFICATE) {
                return Err(Error::Tls(format!(
                    "{} is not a PEM certificate: Oracle's driver cannot use it",
                    cert.display()
                )));
            }
            if !key_text.contains(PEM_KEY) {
                return Err(Error::Tls(format!(
                    "{} is not an unencrypted PKCS #8 key (-----BEGIN PRIVATE KEY-----), the \
                     one form Oracle's driver reads without a wallet password: convert it with \
                     `openssl pkcs8 -topk8 -nocrypt`",
                    key.display()
                )));
            }
            Ok(Some(Wallet::Pem(format!("{cert_text}\n{key_text}"))))
        }
    }
}

/// What the driver is given as its wallet.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wallet {
    /// The CA or client files of the TLS tab, written as `ewallet.pem` in a
    /// private folder made for the connect.
    Pem(String),
    /// The user's own wallet folder, which holds an `ewallet.pem`.
    Folder(std::path::PathBuf),
}

/// A wallet folder the driver can read (D-178): it holds `ewallet.pem`, the
/// one file oracledb opens (`transport.rs`); its certificates are trusted
/// beside the web's authorities when it holds no private key, and are the
/// client's own chain when it does (then only the web's authorities are
/// trusted for the server's certificate: the driver's choice). A folder with
/// only `cwallet.sso` or `ewallet.p12` is refused naming the file and the
/// command that writes `ewallet.pem`; so is a folder beside the CA or client
/// files, and any folder on a level that is plain TCP.
fn wallet_folder(params: &ConnectParams, dir: &std::path::Path, files: bool) -> Result<Wallet> {
    let shown = dir.display();
    if !tcps(params) {
        return Err(Error::Tls(
            "Oracle uses a wallet only over TCPS (require, verify-ca or verify-full); with disable \
             or prefer it connects in plain TCP, so the wallet would not be used"
                .into(),
        ));
    }
    if files {
        return Err(Error::Tls(
            "Oracle's driver takes one wallet: a wallet folder, or the CA and client certificate \
             files, not both"
                .into(),
        ));
    }
    // Before the folder is looked at: on Windows a share's path
    // (`\\host\share\wallet`) would log in there with the user's account.
    if let Some(refusal) = kerno_core::local_path::refusal(dir, "wallet folder") {
        return Err(Error::Tls(refusal));
    }
    if !dir.is_dir() {
        return Err(Error::Tls(format!(
            "the wallet folder {shown} cannot be found"
        )));
    }
    if dir.join("ewallet.pem").is_file() {
        return Ok(Wallet::Folder(dir.to_path_buf()));
    }
    let has = |file: &str| dir.join(file).is_file();
    Err(Error::Tls(if has("ewallet.p12") {
        format!(
            "the wallet in {shown} is ewallet.p12, which Oracle's driver does not read: it reads \
             ewallet.pem. Write one beside it with `openssl pkcs12 -in ewallet.p12 -out \
             ewallet.pem`, and give the password that command asks for the key as the wallet \
             password"
        )
    } else if has("cwallet.sso") {
        format!(
            "the wallet in {shown} is cwallet.sso (an auto-login wallet), which Oracle's driver \
             does not read: it reads ewallet.pem. Write one from the wallet's ewallet.p12 with \
             `openssl pkcs12 -in ewallet.p12 -out ewallet.pem` (an auto-login wallet made \
             without it cannot be converted: ask for the wallet as PEM)"
        )
    } else {
        format!("{shown} holds no ewallet.pem, the one wallet file Oracle's driver reads")
    }))
}

/// A folder of this user's only (0700, its file 0600 on Unix), holding
/// `ewallet.pem`; removed when dropped.
pub(crate) struct PrivateFolder {
    pub path: std::path::PathBuf,
}

impl PrivateFolder {
    pub(crate) fn holding(pem: &str) -> Result<PrivateFolder> {
        use std::io::Write as _;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = format!(
            "kerno-oracle-wallet-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        );
        let path = std::env::temp_dir().join(unique);
        let failed = |error: std::io::Error| {
            Error::Tls(format!(
                "could not prepare the TLS files for Oracle's driver: {error}"
            ))
        };
        let mut folder = std::fs::DirBuilder::new();
        // Its default, said so that `folder` is changed on Windows too,
        // where the mode below does not exist.
        folder.recursive(false);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(&path).map_err(failed)?;
        let folder = PrivateFolder { path };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(folder.path.join("ewallet.pem"))
            .map_err(failed)?;
        file.write_all(pem.as_bytes()).map_err(failed)?;
        Ok(folder)
    }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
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
        ErrorKind::TlsOperation
        | ErrorKind::WalletUnreadable(_)
        | ErrorKind::WalletPasswordMissingOrInvalid(..)
        | ErrorKind::WalletPrivateKeyInvalid(_)
        | ErrorKind::PemFileOperation => Error::Tls(chain(&error)),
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

    /// What each TLS level does with the files it is given (review of K89):
    /// a CA file is the wallet's whole content, a client certificate and key
    /// too; anything the driver cannot take, or a file on a plain-TCP level,
    /// is refused, never dropped. Never run against a TCPS listener.
    #[test]
    fn tls_files_become_the_wallet_or_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            Some(path)
        };
        let ca = file(
            "ca.pem",
            "-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n",
        );
        let der = file("ca.der", "\u{30}\u{82}binary");
        let cert = file(
            "c.pem",
            "-----BEGIN CERTIFICATE-----\nC\n-----END CERTIFICATE-----\n",
        );
        let key = file(
            "k.pem",
            "-----BEGIN PRIVATE KEY-----\nK\n-----END PRIVATE KEY-----\n",
        );
        let rsa = file("rsa.pem", "-----BEGIN RSA PRIVATE KEY-----\nK\n");
        let encrypted = file("e.pem", "-----BEGIN ENCRYPTED PRIVATE KEY-----\nK\n");
        let with = |mode: TlsMode,
                    ca: &Option<std::path::PathBuf>,
                    cert: &Option<std::path::PathBuf>,
                    key: &Option<std::path::PathBuf>| {
            let mut params = params();
            params.tls.mode = mode;
            params.tls.ca_file = ca.clone();
            params.tls.cert_file = cert.clone();
            params.tls.key_file = key.clone();
            wallet(&params)
        };
        for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
            assert_eq!(with(mode, &None, &None, &None).unwrap(), None, "{mode:?}");
            let Some(Wallet::Pem(only_ca)) = with(mode, &ca, &None, &None).unwrap() else {
                panic!("{mode:?}: no PEM");
            };
            assert!(
                only_ca.contains("CA") && !only_ca.contains("PRIVATE"),
                "{mode:?}"
            );
            let Some(Wallet::Pem(client)) = with(mode, &None, &cert, &key).unwrap() else {
                panic!("{mode:?}: no PEM");
            };
            assert!(client.contains(PEM_CERTIFICATE) && client.contains(PEM_KEY));
            for (ca, cert, key) in [
                (&der, &None, &None),
                (&ca, &cert, &key),
                (&None, &cert, &None),
                (&None, &None, &key),
                (&None, &cert, &rsa),
                (&None, &cert, &encrypted),
                (&key, &None, &None),
            ] {
                assert!(
                    with(mode, ca, cert, key).is_err(),
                    "{mode:?} {ca:?} {cert:?} {key:?}"
                );
            }
            let missing = Some(dir.join("missing.pem"));
            assert!(matches!(
                with(mode, &missing, &None, &None),
                Err(Error::Tls(_))
            ));
        }
        for mode in [TlsMode::Disable, TlsMode::Prefer] {
            assert_eq!(with(mode, &None, &None, &None).unwrap(), None);
            assert!(
                matches!(with(mode, &ca, &None, &None), Err(Error::Tls(_))),
                "{mode:?}"
            );
            assert!(
                matches!(with(mode, &None, &cert, &key), Err(Error::Tls(_))),
                "{mode:?}"
            );
        }
    }

    /// The wallet folder is the user's alone and goes with its value.
    #[test]
    fn the_wallet_folder_is_private_and_removed() {
        let folder = PrivateFolder::holding("-----BEGIN CERTIFICATE-----\n").unwrap();
        let file = folder.path.join("ewallet.pem");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "-----BEGIN CERTIFICATE-----\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &std::path::Path| {
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777
            };
            assert_eq!(mode(&folder.path), 0o700);
            assert_eq!(mode(&file), 0o600);
        }
        let path = folder.path.clone();
        drop(folder);
        assert!(!path.exists());
    }

    /// A wallet folder on another computer is refused before anything is
    /// opened (Windows only: there a share's path logs in with the user's
    /// account). Mutation: the `local_path::refusal` check removed (the
    /// message is then "cannot be found", after the share was looked at).
    #[cfg(windows)]
    #[test]
    fn a_wallet_folder_on_a_share_is_refused_before_it_is_opened() {
        let mut params = params();
        params.tls.mode = TlsMode::Require;
        params
            .options
            .insert(WALLET_OPTION.into(), r"\\host\share\wallet".into());
        let refused = wallet(&params);
        assert!(
            matches!(&refused, Err(Error::Tls(text)) if text.contains("not a file of this computer")),
            "{refused:?}"
        );
    }

    /// D-178: a wallet folder is given to the driver as it is when it holds
    /// `ewallet.pem`; `ewallet.p12` and `cwallet.sso` alone are refused
    /// naming the file and the command; a folder with the CA or client files,
    /// on plain TCP, missing, or a wallet password without a folder, refused.
    #[test]
    fn a_wallet_folder_is_read_as_it_is_or_refused_in_words() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str, files: &[&str]| {
            let dir = temp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            for file in files {
                std::fs::write(dir.join(file), "x").unwrap();
            }
            dir
        };
        let pem = folder("pem", &["ewallet.pem", "cwallet.sso", "ewallet.p12"]);
        let p12 = folder("p12", &["ewallet.p12", "cwallet.sso"]);
        let sso = folder("sso", &["cwallet.sso"]);
        let empty = folder("empty", &[]);
        let with = |mode: TlsMode, dir: &std::path::Path| {
            let mut params = params();
            params.tls.mode = mode;
            params
                .options
                .insert(WALLET_OPTION.into(), dir.display().to_string());
            params
        };
        for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
            assert_eq!(
                wallet(&with(mode, &pem)).unwrap(),
                Some(Wallet::Folder(pem.clone()))
            );
            let refused = |dir: &std::path::Path| wallet(&with(mode, dir)).unwrap_err().to_string();
            let words = refused(&p12);
            assert!(
                words.contains("ewallet.p12") && words.contains("openssl pkcs12"),
                "{words}"
            );
            let words = refused(&sso);
            assert!(
                words.contains("cwallet.sso") && words.contains("ewallet.pem"),
                "{words}"
            );
            assert!(refused(&empty).contains("holds no ewallet.pem"));
            assert!(refused(&temp.path().join("missing")).contains("cannot be found"));
            let mut both = with(mode, &pem);
            both.tls.ca_file = Some(pem.join("ewallet.pem"));
            assert!(wallet(&both).unwrap_err().to_string().contains("not both"));
        }
        for mode in [TlsMode::Disable, TlsMode::Prefer] {
            assert!(matches!(wallet(&with(mode, &pem)), Err(Error::Tls(_))));
        }
        let mut lone = params();
        lone.tls.mode = TlsMode::VerifyFull;
        lone.wallet_password = Some(Secret::new("pw"));
        assert!(
            wallet(&lone)
                .unwrap_err()
                .to_string()
                .contains("without a wallet folder")
        );
        // The folder is an option; its password is never one.
        assert!(
            options(&with(TlsMode::Require, &pem))
                .unwrap()
                .wallet
                .is_some()
        );
        // A folder typed with `~` is under the home folder.
        let tilde = with(TlsMode::Require, std::path::Path::new("~/wallets/w"));
        assert_eq!(
            options(&tilde).unwrap().wallet,
            kerno_core::home::dir().map(|home| home.join("wallets").join("w"))
        );
        assert!(!format!("{lone:?}").contains("\"pw\""));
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
