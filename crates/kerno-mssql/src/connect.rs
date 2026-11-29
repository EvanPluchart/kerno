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

/// Reads the driver options: `connect_timeout` (seconds) only.
fn timeout(params: &ConnectParams) -> Result<Duration> {
    let mut timeout = DEFAULT_CONNECT_TIMEOUT;
    for (key, value) in &params.options {
        if key != "connect_timeout" {
            return Err(Error::Config(format!(
                "\"{key}\" is not an option of SQL Server connections (only connect_timeout)"
            )));
        }
        let seconds: u64 = value.parse().map_err(|_| {
            Error::Config(format!(
                "connect_timeout must be a number of seconds, not \"{value}\""
            ))
        })?;
        timeout = Duration::from_secs(seconds.max(1));
    }
    Ok(timeout)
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
pub(crate) fn config(params: &ConnectParams) -> Result<Config> {
    let mut config = Config::new();
    // The certificate and the login name the database host, also through a
    // tunnel, whose entrance is where the socket goes.
    config.host(&params.host);
    config.port(params.port);
    config.application_name("Kerno");
    if let Some(database) = params.database.as_deref().filter(|db| !db.is_empty()) {
        config.database(database);
    }
    let password = params.password.as_ref().ok_or(Error::PasswordRequired)?;
    config.authentication(AuthMethod::sql_server(&params.user, password.expose()));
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
    let wait = timeout(params)?;
    let config = config(params)?;
    let tls = params.tls.mode != TlsMode::Disable;
    let attempt = async {
        let (host, port) = match &params.tunnel {
            None => (params.host.clone(), params.port),
            Some(tunnel) => {
                let entrance = tunnel.forward_once(&params.host, params.port).await?;
                (entrance.ip().to_string(), entrance.port())
            }
        };
        let tcp = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|error| Error::Connect(format!("{}:{}: {error}", params.host, params.port)))?;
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
    fn only_the_connect_timeout_is_an_option() {
        let mut params = params();
        params.options.insert("connect_timeout".into(), "3".into());
        assert_eq!(timeout(&params).unwrap(), Duration::from_secs(3));
        params.options.insert("sql_mode".into(), "x".into());
        assert!(matches!(timeout(&params), Err(Error::Config(_))));
    }

    #[test]
    fn no_password_asks_for_one() {
        let params = ConnectParams {
            password: None,
            ..params()
        };
        assert!(matches!(config(&params), Err(Error::PasswordRequired)));
    }

    #[test]
    fn tls_failures_are_told_from_other_input_output_errors() {
        assert!(is_tls_failure("invalid peer certificate: UnknownIssuer"));
        assert!(is_tls_failure("received fatal alert: HandshakeFailure"));
        assert!(!is_tls_failure("Connection reset by peer"));
    }
}
