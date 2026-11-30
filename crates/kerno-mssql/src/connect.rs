//! Opening a SQL Server connection: TLS levels, direct or tunnelled
//! transport, and tiberius's errors in Kerno's terms.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use kerno_core::config::{ConnectParams, TlsMode};
use kerno_core::{DbError, Error, Result};
use tiberius::{AuthMethod, Client, Config, EncryptionLevel};
use tokio::io::{AsyncRead as _, AsyncWrite as _, ReadBuf};
use tokio::net::TcpStream;

/// Default time allowed for the connection to be established.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A TCP stream with the futures I/O traits tiberius reads and writes
/// through (what `tokio-util`'s `compat` does, without the crate).
pub(crate) struct Stream(TcpStream);

impl futures_util::io::AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut read = ReadBuf::new(buf);
        ready!(Pin::new(&mut self.0).poll_read(cx, &mut read))?;
        Poll::Ready(Ok(read.filled().len()))
    }
}

impl futures_util::io::AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// A client on a connection Kerno opened.
pub(crate) type MssqlClient = Client<Stream>;

/// The options of a SQL Server connection (D-158): `connect_timeout`
/// (seconds), `instance` (a named instance, found through SQL Browser) and
/// `authentication` (`sql-login`, the default, or `entra-id-token`: the
/// password is a Microsoft Entra ID access token, from a command).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) timeout: Duration,
    pub(crate) instance: Option<String>,
    pub(crate) entra_token: bool,
}

/// The option that names a named instance (`host\INSTANCE`).
pub const INSTANCE_OPTION: &str = "instance";
/// The option that says how the login is made.
pub const AUTHENTICATION_OPTION: &str = "authentication";
/// [`AUTHENTICATION_OPTION`]'s value for an Entra ID access token.
pub const ENTRA_ID_TOKEN: &str = "entra-id-token";

/// SQL Server's standard port. With an instance name it means "ask SQL
/// Browser"; another port is the instance's own and skips SQL Browser, as
/// ADO.NET does.
const DEFAULT_PORT: u16 = 1433;

/// Reads the driver options; any other key is refused with its name.
pub(crate) fn options(params: &ConnectParams) -> Result<Options> {
    let mut options = Options {
        timeout: DEFAULT_CONNECT_TIMEOUT,
        instance: None,
        entra_token: false,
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
            INSTANCE_OPTION => {
                options.instance = Some(value.trim().to_string()).filter(|name| !name.is_empty());
            }
            AUTHENTICATION_OPTION => match value.as_str() {
                "sql-login" => {}
                ENTRA_ID_TOKEN => options.entra_token = true,
                other => {
                    return Err(Error::Config(format!(
                        "\"{other}\" is not a way to log in to SQL Server here (sql-login or \
                         {ENTRA_ID_TOKEN})"
                    )));
                }
            },
            _ => {
                return Err(Error::Config(format!(
                    "\"{key}\" is not an option of SQL Server connections (connect_timeout, \
                     instance and authentication are)"
                )));
            }
        }
    }
    if options.instance.is_some() && params.tunnel.is_some() && params.port == DEFAULT_PORT {
        return Err(Error::Config(
            "a named instance is found through SQL Browser, which an SSH tunnel cannot reach: \
             give the instance's port instead and leave the instance name empty"
                .into(),
        ));
    }
    // A bearer token goes only to a server whose certificate was checked:
    // under prefer or require anyone in the path could present one and take
    // it (D-158).
    if options.entra_token && !matches!(params.tls.mode, TlsMode::VerifyCa | TlsMode::VerifyFull) {
        return Err(Error::Config(
            "an Entra ID token is sent only to a server whose certificate is checked: choose \
             verify-full (or verify-ca) on the SSL / TLS tab"
                .into(),
        ));
    }
    Ok(options)
}

/// Whether the port of the named instance is asked of SQL Browser.
fn uses_browser(params: &ConnectParams, options: &Options) -> bool {
    options.instance.is_some() && params.port == DEFAULT_PORT && params.tunnel.is_none()
}

/// tiberius's settings for `params`. TLS (DBeaver and ADO.NET's `Encrypt`
/// and `TrustServerCertificate`, mapped from Kerno's five levels):
///
/// - `disable`: no TLS, the login included (a server that forces TLS still
///   gets it);
/// - `prefer` / `require`: TLS for the whole session, any certificate;
/// - `verify-ca` / `verify-full`: the certificate must lead to the CA file,
///   or to the system's authorities, and name the host. tiberius always
///   compares the name: `verify-ca` is `verify-full` here (D-154).
///
/// The CA file holds one certificate (`.pem`, `.crt` or `.der`): tiberius
/// reads no bundle.
pub(crate) fn config(params: &ConnectParams, options: &Options) -> Result<Config> {
    let mut config = Config::new();
    // The certificate and the login name the database host, also through a
    // tunnel, whose entrance is where the socket goes.
    config.host(&params.host);
    // No port: tiberius asks SQL Browser (UDP 1434) for the instance's.
    // With a port of its own the name is not sent at all: the server
    // compares the one in the pre-login with its own and closes the
    // connection when they differ (seen with the default instance).
    match &options.instance {
        Some(instance) if uses_browser(params, options) => config.instance_name(instance),
        _ => config.port(params.port),
    }
    config.application_name("Kerno");
    if let Some(database) = params.database.as_deref().filter(|db| !db.is_empty()) {
        config.database(database);
    }
    let password = params.password.as_ref().ok_or(Error::PasswordRequired)?;
    config.authentication(if options.entra_token {
        // The token names who logs in: the user field is not sent.
        AuthMethod::aad_token(password.expose().trim())
    } else {
        AuthMethod::sql_server(&params.user, password.expose())
    });
    let tls = &params.tls;
    match tls.mode {
        TlsMode::Disable => config.encryption(EncryptionLevel::NotSupported),
        TlsMode::Prefer | TlsMode::Require => {
            config.encryption(EncryptionLevel::Required);
            config.trust_cert();
        }
        TlsMode::VerifyCa | TlsMode::VerifyFull => {
            config.encryption(EncryptionLevel::Required);
            if let Some(ca) = &tls.ca_file {
                std::fs::metadata(ca).map_err(|error| {
                    Error::Tls(format!(
                        "could not read the CA certificate {}: {error}",
                        ca.display()
                    ))
                })?;
                config.trust_cert_ca(ca.display());
            }
        }
    }
    match (&tls.cert_file, &tls.key_file) {
        (Some(cert), Some(key)) => config.client_certificate(cert, key),
        (None, None) => {}
        _ => {
            return Err(Error::Config(
                "a client certificate needs both the certificate file and the key file".into(),
            ));
        }
    }
    Ok(config)
}

/// Opens the connection and logs in.
pub(crate) async fn open(params: &ConnectParams) -> Result<MssqlClient> {
    kerno_core::install_tls_provider();
    let options = options(params)?;
    let wait = options.timeout;
    let config = config(params, &options)?;
    let tls = params.tls.mode != TlsMode::Disable;
    let attempt = async {
        let tcp = if uses_browser(params, &options) {
            use tiberius::SqlBrowser as _;
            TcpStream::connect_named(&config)
                .await
                .map_err(|error| browser_error(error, params, &options))?
        } else {
            let (host, port) = match &params.tunnel {
                None => (params.host.clone(), params.port),
                Some(tunnel) => {
                    let entrance = tunnel.forward_once(&params.host, params.port).await?;
                    (entrance.ip().to_string(), entrance.port())
                }
            };
            TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|error| {
                    Error::Connect(format!("{}:{}: {error}", params.host, params.port))
                })?
        };
        tcp.set_nodelay(true)
            .map_err(|error| Error::io("could not set up the connection", error))?;
        Client::connect(config, Stream(tcp))
            .await
            .map_err(|error| connect_error(error, tls))
    };
    match tokio::time::timeout(wait, attempt).await {
        Ok(client) => client,
        Err(_) => Err(Error::Connect(format!(
            "no answer from {}:{} after {} s",
            params.host,
            params.port,
            wait.as_secs()
        ))),
    }
}

/// A failure while SQL Browser is asked for a named instance's port: no
/// answer within its second (the service is off, a firewall drops UDP 1434,
/// or the instance does not exist), or the host cannot be reached.
fn browser_error(
    error: tiberius::error::Error,
    params: &ConnectParams,
    options: &Options,
) -> Error {
    let instance = options.instance.as_deref().unwrap_or_default();
    match error {
        tiberius::error::Error::Conversion(_) => Error::Connect(format!(
            "SQL Browser on {} did not give the port of the instance {instance} (it answers on \
             UDP port 1434): check that the SQL Server Browser service runs and the instance's \
             name, or give the instance's port and leave the instance name empty",
            params.host
        )),
        other => Error::Connect(format!("{}\\{instance}: {other}", params.host)),
    }
}

/// A failure while connecting. tiberius reports a refused certificate as
/// an I/O error from the TLS layer: with TLS asked, one that names a
/// certificate, an alert or the handshake is a TLS failure.
fn connect_error(error: tiberius::error::Error, tls: bool) -> Error {
    use tiberius::error::Error as Tds;
    match error {
        Tds::Server(token) => server_error(&token, None),
        Tds::Tls(message) => Error::Tls(message),
        Tds::Io { message, .. } if tls && is_tls_failure(&message) => Error::Tls(message),
        Tds::Routing { host, port } => Error::Connect(format!(
            "the server sends Kerno to {host}:{port}, which Kerno does not follow yet; connect \
             to that address"
        )),
        other => Error::Connect(other.to_string()),
    }
}

fn is_tls_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    ["certificate", "alert", "handshake", "tls"]
        .iter()
        .any(|word| lower.contains(word))
}

/// A server error as the UI shows it: the message, the error number as its
/// code (what [`kerno_core::error::explain`] reads: 18456, 4060, 916), the
/// position of its line in `sql` when there is one.
pub(crate) fn server_error(token: &tiberius::error::TokenError, sql: Option<&str>) -> Error {
    // SQL Server numbers the lines of the batch from 1.
    // A line of a procedure the text called is the procedure's, not the
    // text's: no position, the detail says where (review of K88, D-156).
    let procedure = Some(token.procedure()).filter(|name| !name.is_empty());
    let position = sql
        .filter(|_| procedure.is_none())
        .zip(usize::try_from(token.line()).ok())
        .and_then(|(sql, line)| {
            let start = match line {
                0 => return None,
                1 => 0,
                _ => sql.match_indices('\n').nth(line - 2)?.0 + 1,
            };
            Some(sql[..start].chars().count() as u32 + 1)
        });
    DbError {
        message: token.message().to_string(),
        code: Some(token.code().to_string()),
        severity: Some(if token.class() > 10 { "ERROR" } else { "INFO" }.into()),
        detail: procedure.map(|name| format!("in {name}, line {}", token.line())),
        hint: None,
        position,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_core::Engine;

    fn params() -> ConnectParams {
        kerno_core::testing::params(Engine::SqlServer)
    }

    #[test]
    fn the_options_are_the_timeout_the_instance_and_the_login() {
        let mut params = params();
        params.options.insert("connect_timeout".into(), "3".into());
        params
            .options
            .insert(INSTANCE_OPTION.into(), "SQLEXPRESS".into());
        let read = options(&params).unwrap();
        assert_eq!(read.timeout, Duration::from_secs(3));
        assert_eq!(read.instance.as_deref(), Some("SQLEXPRESS"));
        assert!(!read.entra_token);
        // The test server's port is not 1433: it is the instance's own.
        assert!(!uses_browser(&params, &read));
        params.port = DEFAULT_PORT;
        assert!(uses_browser(&params, &read));
        params
            .options
            .insert(AUTHENTICATION_OPTION.into(), ENTRA_ID_TOKEN.into());
        for mode in [TlsMode::VerifyCa, TlsMode::VerifyFull] {
            params.tls.mode = mode;
            assert!(options(&params).unwrap().entra_token, "{mode:?}");
        }
        // A token goes only to a server whose certificate was checked: never
        // in the clear, never to whoever presents a certificate (D-158).
        for mode in [TlsMode::Disable, TlsMode::Prefer, TlsMode::Require] {
            params.tls.mode = mode;
            let refused = options(&params).unwrap_err().to_string();
            assert!(
                refused.contains("choose verify-full"),
                "{mode:?}: {refused}"
            );
        }
        params.tls.mode = TlsMode::VerifyFull;
        params
            .options
            .insert(AUTHENTICATION_OPTION.into(), "windows".into());
        assert!(matches!(options(&params), Err(Error::Config(_))));
        params.options.remove(AUTHENTICATION_OPTION);
        params.options.insert("sql_mode".into(), "x".into());
        assert!(matches!(options(&params), Err(Error::Config(_))));
    }

    #[test]
    fn no_password_asks_for_one() {
        let params = ConnectParams {
            password: None,
            ..params()
        };
        let options = options(&params).unwrap();
        assert!(matches!(
            config(&params, &options),
            Err(Error::PasswordRequired)
        ));
    }

    #[test]
    fn tls_failures_are_told_from_other_input_output_errors() {
        assert!(is_tls_failure("invalid peer certificate: UnknownIssuer"));
        assert!(is_tls_failure("received fatal alert: HandshakeFailure"));
        assert!(!is_tls_failure("Connection reset by peer"));
    }
}
