//! Oracle's client tools (K89 O5b, D-177): `sqlplus` runs a script; SQLcl
//! (`sql`), `expdp` and `impdp` are found and shown, not run; Data Pump runs
//! on the server through `DBMS_DATAPUMP` ([`DataPumpExport`],
//! [`DataPumpImport`]), with no client at all.
//!
//! The connect descriptor is written here, once, for Kerno's driver
//! (`kerno-oracle`) and for `sqlplus`: both reach the same single address
//! from the same fields ([`descriptor`]).
//!
//! `sqlplus` starts with `/nolog` and gets everything on its standard input:
//! `SET DEFINE OFF` and `SET CMDSEP OFF` (an `&` or a `;` of the password
//! would otherwise be read as syntax), `SET EXITCOMMIT OFF` (an end without
//! Kerno's `EXIT … COMMIT` undoes what was not committed), `WHENEVER SQLERROR
//! EXIT FAILURE ROLLBACK`, then `CONNECT user/"password"@"descriptor"`, then
//! the settings the scan relies on again (the site profile runs after each
//! login, D-185), then the script, then a line it
//! prints ([`END_MARK`]); Kerno sends `EXIT SUCCESS COMMIT` only once it read
//! that line and no line before it stopped the run (a unit created with
//! compilation errors, a line sqlplus could not run: sqlplus goes on after
//! those, and would otherwise reach the commit before Kerno ends it). The
//! password is never in its
//! arguments (the process list), its environment, the command shown, a log or
//! a task. Checked with SQL*Plus 23.26.4 (the test server's): a failed
//! `CONNECT` under `WHENEVER SQLERROR EXIT` ends with status 1; without it,
//! the script runs on unconnected and ends with 0.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{Finding, ScriptFindings, StdinPart, Stop, Tool, ToolCommand, ToolVersion, TunnelHop};
use crate::config::{ConnectParams, Secret, TlsMode};
use crate::driver::Session;
use crate::error::{Error, Result};

// ---------------------------------------------------------------------------
// The connect descriptor (moved here from `kerno-oracle`'s `connect.rs`).
// ---------------------------------------------------------------------------

/// Default time allowed for the connection to be established.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The option that names a wallet folder (D-178).
pub const WALLET_OPTION: &str = "wallet";

/// An administrative connection (D-163).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OracleRole {
    SysDba,
    SysOper,
}

impl OracleRole {
    /// As `CONNECT … AS` writes it.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::SysDba => "SYSDBA",
            Self::SysOper => "SYSOPER",
        }
    }
}

/// An Oracle connection's own options: `connect_timeout` (seconds), `sid` (a
/// SID to connect to instead of the database field's service name), `role`
/// (`sysdba` or `sysoper`) and `wallet` (a wallet folder, D-178).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OracleOptions {
    pub timeout: Duration,
    pub sid: Option<String>,
    pub role: Option<OracleRole>,
    pub wallet: Option<PathBuf>,
}

/// Reads `params`' Oracle options; an option Kerno does not know is refused.
pub fn options(params: &ConnectParams) -> Result<OracleOptions> {
    let mut options = OracleOptions {
        timeout: DEFAULT_CONNECT_TIMEOUT,
        sid: None,
        role: None,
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
                options.role = match value.trim().to_ascii_lowercase().as_str() {
                    "" => None,
                    "sysdba" => Some(OracleRole::SysDba),
                    "sysoper" => Some(OracleRole::SysOper),
                    _ => {
                        return Err(Error::Config(format!(
                            "the role \"{value}\" is not one Kerno connects with (SYSDBA or SYSOPER)"
                        )));
                    }
                }
            }
            WALLET_OPTION => {
                options.wallet = Some(value.trim())
                    .filter(|folder| !folder.is_empty())
                    .map(|folder| crate::home::expand(folder, crate::home::dir().as_deref()));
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
pub fn tcps(params: &ConnectParams) -> bool {
    matches!(
        params.tls.mode,
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull
    )
}

/// The connect descriptor for `host:port`, as Kerno writes it: a service
/// name or a SID, `RETRY_DELAY=0` (else every failed connect waits one more
/// second, oracledb's `connect_options.rs` 855), and the timeouts.
pub fn descriptor(params: &ConnectParams, host: &str, port: u16) -> Result<String> {
    write_descriptor(params, host, &port.to_string(), "")
}

/// [`descriptor`] with the port as text (a tunnel's mark) and a `SECURITY`
/// part for `sqlplus`.
fn write_descriptor(
    params: &ConnectParams,
    host: &str,
    port: &str,
    security: &str,
) -> Result<String> {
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
         (ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))(CONNECT_DATA={target}){security})"
    ))
}

// ---------------------------------------------------------------------------
// Versions.
// ---------------------------------------------------------------------------

/// The arguments each Oracle tool prints its version for: `sqlplus -V` and
/// SQLcl's `sql -V`; Data Pump's clients have no version option (`expdp -V`
/// answers LRM-00101) and print it above their help (`help=y`, which
/// connects to nothing).
pub(super) fn version_args(tool: Tool) -> &'static [&'static str] {
    match tool {
        Tool::Expdp | Tool::Impdp => &["help=y"],
        _ => &["-V"],
    }
}

/// Reads `SQL*Plus: Release 23.26.4.0.0 - Production`, `SQLcl: Release
/// 24.3.2.0 Production Build: …`, `Export: Release 23.26.4.0.0 - Production
/// on …` and `Import: Release …`: the word after `Release`, on the line of
/// the tool's own name (a `sql` that is not SQLcl has no version).
pub(super) fn parse_version(tool: Tool, output: &str) -> Option<ToolVersion> {
    let (name, shown) = match tool {
        Tool::Sqlplus => ("SQL*Plus:", "sqlplus"),
        Tool::Sqlcl => ("SQLcl:", "SQLcl"),
        Tool::Expdp => ("Export:", "expdp"),
        Tool::Impdp => ("Import:", "impdp"),
        _ => return None,
    };
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(name))?;
    let mut words = line.split_whitespace();
    words.find(|word| *word == "Release")?;
    let word = words.next()?;
    let mut parts = word.split('.').map(|part| part.parse::<u32>().ok());
    let major = parts.next().flatten()?;
    let mut next = || parts.next().flatten().unwrap_or(0);
    Some(ToolVersion {
        text: format!("{shown} {word}"),
        number: (major, next(), next()),
        mariadb: false,
        go: false,
    })
}

// ---------------------------------------------------------------------------
// Execute script through sqlplus.
// ---------------------------------------------------------------------------

/// The character set Kerno gives `sqlplus` (`NLS_LANG`) when none is chosen.
pub const DEFAULT_CHARSET: &str = "AL32UTF8";

/// The character sets a script may be read in (`NLS_LANG`'s third part):
/// those whose bytes 0x00–0x7F are ASCII and whose other characters never
/// use an ASCII byte, so the scan (which reads bytes) sees every line and
/// every command as `sqlplus` decodes them: UTF-8 (`AL32UTF8`, and `UTF8`,
/// CESU-8) and one-byte sets whose lower half is ASCII. Refused: UTF-16
/// (`AL16UTF16`) and the multibyte Asian sets (`JA16SJIS`, `ZHS16GBK`…),
/// whose second bytes can be ASCII letters.
pub const SCRIPT_CHARSETS: &[&str] = &[
    "AL32UTF8",
    "UTF8",
    "US7ASCII",
    "WE8MSWIN1252",
    "WE8ISO8859P1",
    "WE8ISO8859P15",
    "EE8MSWIN1250",
    "EE8ISO8859P2",
    "CL8MSWIN1251",
    "CL8ISO8859P5",
    "EL8MSWIN1253",
    "EL8ISO8859P7",
    "TR8MSWIN1254",
    "WE8ISO8859P9",
    "IW8MSWIN1255",
    "AR8MSWIN1256",
    "BLT8MSWIN1257",
    "VN8MSWIN1258",
    "WE8PC850",
    "US8PC437",
];

/// The mark [`super::run`] replaces with the SSH tunnel's local port in
/// what it feeds `sqlplus` (the descriptor is on its standard input).
pub const TUNNEL_PORT_MARK: &str = "\u{1}tunnel-port\u{1}";

/// A user name written into `CONNECT` as the connection holds it (Oracle
/// reads it the same way from the driver and from `sqlplus`): an ordinary
/// identifier, or one in double quotes. Anything `sqlplus` would read as
/// its own syntax (`/`, `@`, a space, a bracket for a proxy user) is refused.
fn connect_user(user: &str) -> Result<&str> {
    let ordinary = user.starts_with(|c: char| c.is_ascii_alphabetic())
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'));
    let quoted = user.len() > 2
        && user.starts_with('"')
        && user.ends_with('"')
        && user[1..user.len() - 1]
            .chars()
            .all(|c| !c.is_control() && !matches!(c, '"' | '/' | '@'));
    if ordinary || quoted {
        Ok(user)
    } else {
        Err(Error::Unsupported(format!(
            "the user “{user}” holds a character sqlplus would read as part of its CONNECT \
             command: Kerno does not pass it. Run the script from Kerno's editor"
        )))
    }
}

/// The password, between double quotes in `CONNECT`: one holding a double
/// quote cannot be written there, and a line break would end the command
/// and run the rest as one of the script's.
fn connect_password(password: &Secret) -> Result<&str> {
    let text = password.expose();
    if text.is_empty() {
        return Err(Error::PasswordRequired);
    }
    if text.contains('"') || text.chars().any(char::is_control) {
        return Err(Error::Unsupported(
            "this password holds a double quote or a control character, which sqlplus's CONNECT \
             command cannot take: Kerno does not pass it. Run the script from Kerno's editor"
                .into(),
        ));
    }
    Ok(text)
}

/// The descriptor's `SECURITY` part over TCPS: `sqlplus` checks the
/// server's certificate against an Oracle wallet only, an auto-login one
/// (`cwallet.sso`) in the connection's wallet folder (Kerno's driver reads
/// `ewallet.pem` there instead, D-178); the host name in the certificate is
/// checked as the driver checks it (`SSL_SERVER_DN_MATCH`).
fn tcps_security(params: &ConnectParams, options: &OracleOptions) -> Result<String> {
    const NEEDS: &str = "Over TCPS sqlplus checks the server's certificate against an Oracle \
         wallet: give the connection a wallet folder (TLS tab) that also holds an auto-login \
         wallet, cwallet.sso, with the server's certificate authority in it (orapki or mkstore \
         make one). Kerno's own driver reads ewallet.pem there, sqlplus reads cwallet.sso";
    if params.tunnel.is_some() {
        return Err(Error::Unsupported(
            "TCPS through an SSH tunnel is not available: the certificate would be checked \
             against the tunnel's address"
                .into(),
        ));
    }
    if params.tls.cert_file.is_some() || params.tls.key_file.is_some() {
        return Err(Error::Unsupported(
            "sqlplus reads a client certificate from an Oracle wallet only: this connection's \
             certificate and key files have no place in its command"
                .into(),
        ));
    }
    let Some(folder) = &options.wallet else {
        return Err(Error::Unsupported(format!("{NEEDS}.")));
    };
    // Windows: a share's folder is not even stated (D-185).
    crate::local_path::check(folder, "wallet folder")?;
    if !folder.join("cwallet.sso").is_file() {
        return Err(Error::Unsupported(format!(
            "{} holds no cwallet.sso. {NEEDS}.",
            folder.display()
        )));
    }
    let text = folder.display().to_string();
    if let Some(c) = text.chars().find(|c| {
        !(c.is_ascii_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | ':' | '+' | '~'))
    }) {
        return Err(Error::Unsupported(format!(
            "the wallet folder “{text}” holds “{}”, which Oracle's connect descriptor cannot \
             take: move the wallet to a folder whose path has none",
            c.escape_default()
        )));
    }
    Ok(format!(
        "(SECURITY=(MY_WALLET_DIRECTORY={text})(SSL_SERVER_DN_MATCH=YES))"
    ))
}

/// What a script run through `sqlplus` asks of it, beside the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SqlplusScript<'a> {
    /// `NLS_LANG`'s character set; `None` is [`DEFAULT_CHARSET`].
    pub charset: Option<&'a str>,
    /// `SET DEFINE ON`: `&name` is replaced by a `DEFINE`d value.
    pub substitution: bool,
    /// `WHENEVER SQLERROR CONTINUE`: a failed statement does not end the run.
    pub go_on: bool,
    /// Client commands allowed: no restricted mode (`-R 3`).
    pub client_commands: bool,
    /// Bytes of the file to skip: a UTF-8 byte-order mark.
    pub skip: u64,
}

/// `sqlplus -S [-R 3] /nolog` for `params`, the script's file fed after the
/// login (see the module's documentation). `-R 3` (restricted mode 3)
/// disables `HOST`, `EDIT`, `GET`, `SAVE`, `SPOOL`, `STORE`, `START`, `@`,
/// `@@` and the user's `login.sql` unless client commands are allowed
/// (checked: each says SP2-0738 and does nothing).
pub(super) fn sqlplus_command(
    tool_path: &Path,
    params: &ConnectParams,
    input: &Path,
    script: &SqlplusScript,
) -> Result<ToolCommand> {
    let params = &crate::local_path::resolve_params(params)?;
    let options = options(params)?;
    let user = connect_user(params.user.trim())?;
    let password = connect_password(params.password.as_ref().ok_or(Error::PasswordRequired)?)?;
    let security = if tcps(params) {
        tcps_security(params, &options)?
    } else {
        String::new()
    };
    let (host, port) = match params.tunnel {
        Some(_) => ("127.0.0.1".to_string(), TUNNEL_PORT_MARK.to_string()),
        None => (params.host.clone(), params.port.to_string()),
    };
    let descriptor = write_descriptor(params, &host, &port, &security)?;
    let charset = script
        .charset
        .unwrap_or(DEFAULT_CHARSET)
        .trim()
        .to_ascii_uppercase();
    if !SCRIPT_CHARSETS.contains(&charset.as_str()) {
        return Err(Error::Unsupported(format!(
            "“{charset}” is not a character set Kerno reads a script in: in it, the commands \
             that act on this computer could be spelt with bytes Kerno's check does not see. \
             Save the script as UTF-8 (AL32UTF8), or in a one-byte set (WE8MSWIN1252, \
             WE8ISO8859P1…)"
        )));
    }
    let role = options
        .role
        .map(|role| format!(" AS {}", role.keyword()))
        .unwrap_or_default();
    let mut args = vec!["-S".to_string()];
    if !script.client_commands {
        args.extend(["-R".into(), "3".into()]);
    }
    args.push("/nolog".into());
    // The user's switches after Kerno's settings, which would undo them.
    let mut after = lines(AFTER_LOGIN);
    if script.go_on {
        after.push_str("WHENEVER SQLERROR CONTINUE NONE\nWHENEVER OSERROR CONTINUE NONE\n");
    }
    if script.substitution {
        after.push_str("SET DEFINE ON\n");
    }
    let mut stdin_parts = vec![
        StdinPart::Text(lines(BEFORE_LOGIN)),
        StdinPart::Secret(Secret::new(format!(
            "CONNECT {user}/\"{password}\"@\"{descriptor}\"{role}\n"
        ))),
        StdinPart::Text(after),
    ];
    stdin_parts.push(StdinPart::File {
        path: input.to_path_buf(),
        range: script.skip..u64::MAX,
        counted: true,
    });
    // A lone `.` ends a statement or a block left open without running it
    // (checked: nothing runs, and at the command level it does nothing);
    // then the end, sent once sqlplus printed that it read the whole script
    // and nothing before stopped the run. A script that ends with its own
    // EXIT never reads these.
    let mark = end_mark()?;
    stdin_parts.extend([
        StdinPart::Closing(format!("\n.\nPROMPT {mark}\n")),
        StdinPart::AwaitLine(mark),
        StdinPart::Closing("EXIT SUCCESS COMMIT\n".into()),
    ]);
    Ok(ToolCommand {
        program: tool_path.to_path_buf(),
        args,
        env: vec![("NLS_LANG".into(), format!("AMERICAN_AMERICA.{charset}"))],
        password: None,
        stdin: None,
        stdin_parts,
        sent: Default::default(),
        tunnel: params.tunnel.clone().map(|tunnel| TunnelHop {
            tunnel,
            host: params.host.clone(),
            port: params.port,
            port_arg: None,
            prefix: "",
        }),
        script_check: None,
        // The script's file is added by `script_command_for`.
        files: Vec::new(),
        watch: Some(if script.go_on {
            watch_prompts
        } else {
            watch_strict
        }),
    })
}

/// What Kerno sends before `CONNECT`. The site profile (`glogin.sql` in
/// `ORACLE_HOME/sqlplus/admin`, which `-R 3` does not turn off) runs first
/// and may have set these: `DEFINE` would ask for a value on an `&` of the
/// password (checked: "Enter value for b:" on `CONNECT u/"a&b"@…`), `CMDSEP`
/// would cut the line at a `;` of the password and print the rest
/// ("SP2-0734: unknown command beginning "…"", checked with SQL*Plus
/// 23.26.4 and a profile setting `CMDSEP ON`: the review of D-177, D-185).
const BEFORE_LOGIN: &[&str] = &[
    "SET DEFINE OFF",
    "SET CMDSEP OFF",
    "SET EXITCOMMIT OFF",
    "WHENEVER SQLERROR EXIT FAILURE ROLLBACK",
    "WHENEVER OSERROR EXIT FAILURE ROLLBACK",
];

/// What Kerno sends after `CONNECT`: sqlplus runs the site profile again
/// after each login (checked), so every setting the scan reads the script
/// by ([`SET_REFUSED`]), the commit at the end only and the exit on an
/// error are set again here, to the values the scan assumes (D-185).
const AFTER_LOGIN: &[&str] = &[
    "SET DEFINE OFF",
    "SET CMDSEP OFF",
    "SET SQLTERMINATOR ON",
    "SET BLOCKTERMINATOR ON",
    "SET SQLPREFIX #",
    "SET ESCAPE OFF",
    "SET CONCAT ON",
    "SET SQLBLANKLINES OFF",
    "SET SQLCASE MIXED",
    "SET PAUSE OFF",
    "SET EXITCOMMIT OFF",
    "SET AUTOCOMMIT OFF",
    "SET MARKUP HTML OFF",
    "WHENEVER SQLERROR EXIT FAILURE ROLLBACK",
    "WHENEVER OSERROR EXIT FAILURE ROLLBACK",
];

/// `lines`, each ended by a line break.
fn lines(lines: &[&str]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// How the line sqlplus prints once it read the whole script begins (see
/// the module's documentation); [`end_mark`] adds a random part.
pub const END_MARK: &str = "KERNO-END-OF-SCRIPT";

/// The end line of one run: [`END_MARK`] and 128 random bits from the
/// system's source, new at each run, so that a script cannot print it
/// before its end and have Kerno send its `EXIT SUCCESS COMMIT` there. A
/// script that printed the fixed mark did: through the real sqlplus, a row
/// inserted after a unit with compilation errors was committed (D-187).
/// Without a random value, no run.
fn end_mark() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| {
        Error::Config(format!(
            "this computer gave no random value for the script's end mark ({error}): the run \
             was not started"
        ))
    })?;
    let random: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    Ok(format!("{END_MARK}-{random}"))
}

/// What Kerno writes on `sqlplus`'s standard input before the script, as
/// shown to the user: the password as `•••`.
pub fn shown_login(params: &ConnectParams, script: &SqlplusScript) -> Vec<String> {
    let role = options(params)
        .ok()
        .and_then(|options| options.role)
        .map(|role| format!(" AS {}", role.keyword()))
        .unwrap_or_default();
    let target = match params.tunnel {
        Some(_) => "the SSH tunnel's end".to_string(),
        None => format!("{}:{}", params.host, params.port),
    };
    let mut lines: Vec<String> = BEFORE_LOGIN.iter().map(|line| line.to_string()).collect();
    lines.push(format!(
        "CONNECT {}/\"•••\"@\"(DESCRIPTION=… {target} …)\"{role}",
        params.user.trim()
    ));
    lines.extend(AFTER_LOGIN.iter().map(|line| line.to_string()));
    if script.go_on {
        lines.push("WHENEVER SQLERROR CONTINUE NONE".into());
        lines.push("WHENEVER OSERROR CONTINUE NONE".into());
    }
    if script.substitution {
        lines.push("SET DEFINE ON".into());
    }
    lines.push("<the script>".into());
    lines.push(format!(
        "PROMPT {END_MARK}-<a random value, new at each run>"
    ));
    lines.push("EXIT SUCCESS COMMIT (once sqlplus printed that line)".into());
    lines
}

/// The line `sqlplus` prints when it asks for a substitution variable's
/// value: the run is ended there, whatever it would have read as the answer.
const ASKS: &str = "Enter value for ";

/// Ends a run on a question (see [`ASKS`]): the next line of the script
/// would have been taken as its answer.
fn asked(line: &str) -> Option<String> {
    let at = line.find(ASKS)?;
    let name = line[at + ASKS.len()..]
        .split(':')
        .next()
        .unwrap_or_default()
        .trim();
    Some(format!(
        "sqlplus asked for a value of “&{name}”: Kerno ended the run there, since it would have \
         taken the script's next line as the answer. DEFINE the variable in the script before \
         its first use, or turn substitution off"
    ))
}

/// [`ToolCommand::watch`] when a failed statement ends the run: a question,
/// a line `sqlplus` could not run (`SP2-…`, which `WHENEVER SQLERROR` does
/// not see: checked, an unknown command and a restricted one each go on to
/// the next with status 0), and a unit created with compilation errors
/// (`Warning: … created with compilation errors.`, which goes on too).
pub fn watch_strict(line: &str) -> Option<String> {
    if let Some(asked) = asked(line) {
        return Some(asked);
    }
    let trimmed = line.trim_start();
    if trimmed.starts_with("SP2-") {
        return Some(format!(
            "sqlplus could not run a line of the script and would have gone on as if it had: \
             “{}”. Kerno ended the run there",
            trimmed.trim_end()
        ));
    }
    if trimmed.starts_with("Warning:") && trimmed.contains("with compilation errors") {
        return Some(format!(
            "“{}” sqlplus goes on after it; Kerno ended the run there. Fix the unit's errors \
             (Kerno's editor lists them), or choose “Go on after an error”",
            trimmed.trim_end()
        ));
    }
    None
}

/// [`ToolCommand::watch`] when the run goes on after an error: only a
/// question ends it.
pub fn watch_prompts(line: &str) -> Option<String> {
    asked(line)
}

/// A file's UTF-8 byte-order mark, skipped when fed (it would stand before
/// the first command, where `sqlplus` does not take it for a space).
pub(super) fn byte_order_mark(path: &Path) -> u64 {
    use std::io::Read as _;
    let mut head = [0u8; 3];
    let read = std::fs::File::open(path).and_then(|mut file| file.read(&mut head));
    if matches!(read, Ok(3)) && head == [0xEF, 0xBB, 0xBF] {
        3
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// The scan: what sqlplus would run on this computer, and what Kerno never
// lets it run.
// ---------------------------------------------------------------------------

/// What a SQL*Plus command is to the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Acts on this computer: reads or writes a file, runs a program
    /// (`HOST`, `@`, `SPOOL`…), or reaches another computer (`PING`, any
    /// host and port). Refused unless client commands are allowed;
    /// restricted mode refuses it too when they are not (checked: `PING`
    /// and `OERR` are SP2-0738 under `-R 3`, D-185).
    Client,
    /// Ends `sqlplus` (`EXIT`, `QUIT`): refused before the end (K85).
    Stop,
    /// Refused even with client commands allowed.
    Never(&'static str),
    /// Read and harmless.
    Allowed,
}

/// Each SQL*Plus command of the 23ai reference, its shortest abbreviation
/// and full name, and what it is. Exhaustive: a word that is none of these
/// is not a SQL*Plus command.
const COMMANDS: &[(&str, &str, Kind)] = &[
    ("ACC", "ACCEPT", Kind::Never(ASKS_INPUT)),
    ("A", "APPEND", Kind::Allowed),
    ("ARCHIVE", "ARCHIVE", Kind::Never(SERVER_ADMIN)),
    ("ARG", "ARGUMENT", Kind::Never(ASKS_INPUT)),
    ("ATTR", "ATTRIBUTE", Kind::Allowed),
    ("BRE", "BREAK", Kind::Allowed),
    ("BTI", "BTITLE", Kind::Allowed),
    ("C", "CHANGE", Kind::Allowed),
    ("CL", "CLEAR", Kind::Allowed),
    ("COL", "COLUMN", Kind::Allowed),
    ("COMP", "COMPUTE", Kind::Allowed),
    ("CONN", "CONNECT", Kind::Never(LOGS_IN)),
    ("COPY", "COPY", Kind::Never(LOGS_IN)),
    ("DEF", "DEFINE", Kind::Allowed),
    ("DEL", "DEL", Kind::Allowed),
    ("DESC", "DESCRIBE", Kind::Allowed),
    ("DISC", "DISCONNECT", Kind::Never(LOGS_IN)),
    ("ED", "EDIT", Kind::Client),
    ("EXEC", "EXECUTE", Kind::Allowed),
    ("EXIT", "EXIT", Kind::Stop),
    ("GET", "GET", Kind::Client),
    ("HELP", "HELP", Kind::Allowed),
    ("HIST", "HISTORY", Kind::Client),
    ("HO", "HOST", Kind::Client),
    ("I", "INPUT", Kind::Allowed),
    ("L", "LIST", Kind::Allowed),
    ("OERR", "OERR", Kind::Client),
    ("PASSW", "PASSWORD", Kind::Never(ASKS_INPUT)),
    ("PAU", "PAUSE", Kind::Never(ASKS_INPUT)),
    ("PING", "PING", Kind::Client),
    ("PRI", "PRINT", Kind::Allowed),
    ("PRO", "PROMPT", Kind::Allowed),
    ("QUIT", "QUIT", Kind::Stop),
    ("RECOVER", "RECOVER", Kind::Never(SERVER_ADMIN)),
    ("REM", "REMARK", Kind::Allowed),
    ("REPF", "REPFOOTER", Kind::Allowed),
    ("REPH", "REPHEADER", Kind::Allowed),
    ("R", "RUN", Kind::Allowed),
    ("SAV", "SAVE", Kind::Client),
    ("SET", "SET", Kind::Allowed),
    ("SHO", "SHOW", Kind::Allowed),
    ("SHUTDOWN", "SHUTDOWN", Kind::Never(SERVER_ADMIN)),
    ("SPO", "SPOOL", Kind::Client),
    ("STA", "START", Kind::Client),
    ("STARTUP", "STARTUP", Kind::Never(SERVER_ADMIN)),
    ("STORE", "STORE", Kind::Client),
    ("TIMI", "TIMING", Kind::Allowed),
    ("TTI", "TTITLE", Kind::Allowed),
    ("UNDEF", "UNDEFINE", Kind::Allowed),
    ("VAR", "VARIABLE", Kind::Allowed),
    ("WHENEVER", "WHENEVER", Kind::Allowed),
    ("XQUERY", "XQUERY", Kind::Allowed),
];

const ASKS_INPUT: &str = "waits for an answer on sqlplus's input, where it would read the \
     script's next line instead";
const LOGS_IN: &str = "logs in again, or to another database, with what this run gives sqlplus";
const SERVER_ADMIN: &str = "starts, stops or recovers the database: Execute script runs SQL";
const WHENEVER_WORDS: &str = "changes what an error does: a script's own WHENEVER may only \
     EXIT with FAILURE, WARNING or a number from 1 to 255 (EXIT SQL.SQLCODE ends with 0 when \
     the error's number is a multiple of 256, plain EXIT with 0). Kerno's run sets it: choose \
     “Go on after an error” in Kerno instead";
const SETS_SYNTAX: &str = "changes how sqlplus reads the script (where a statement ends, what \
     is substituted): Kerno's check would no longer read it as sqlplus does. Use Kerno's \
     substitution switch instead of SET DEFINE";

/// The SQL*Plus command named by `word` (any case), by its abbreviations.
fn command(word: &str) -> Option<(&'static str, Kind)> {
    let upper = word.to_ascii_uppercase();
    COMMANDS
        .iter()
        .find(|(short, full, _)| upper.len() >= short.len() && full.starts_with(upper.as_str()))
        .map(|(_, full, kind)| (*full, *kind))
}

/// The `SET` options the scan refuses (see [`SETS_SYNTAX`]), by their
/// shortest abbreviation and full name, with the one value a script may
/// give them, if any: `DEFINE` and `SCAN` may only be turned `OFF`.
/// `EXITCOMMIT` is Kerno's (the commit only at the end, D-177), `PAUSE`
/// waits for an answer, `SQLCASE` changes the text of what runs,
/// `INSTANCE` where a later connection goes.
const SET_REFUSED: &[(&str, &str, Option<&str>)] = &[
    ("DEF", "DEFINE", Some("OFF")),
    ("SCAN", "SCAN", Some("OFF")),
    ("SQLT", "SQLTERMINATOR", None),
    ("BLO", "BLOCKTERMINATOR", None),
    ("CMDS", "CMDSEP", None),
    ("SQLPRE", "SQLPREFIX", None),
    ("ESC", "ESCAPE", None),
    ("CON", "CONCAT", None),
    ("SQLBL", "SQLBLANKLINES", None),
    ("EXITC", "EXITCOMMIT", None),
    ("PAU", "PAUSE", Some("OFF")),
    ("SQLC", "SQLCASE", Some("MIXED")),
    ("INSTANCE", "INSTANCE", None),
];

/// The first word of a line read as a command: letters, digits and `_ $ #`;
/// `@`, `@@`, `!` and `$` stand alone.
fn first_word(text: &str) -> &str {
    for lead in ["@@", "@", "!", "$"] {
        if text.starts_with(lead) {
            return lead;
        }
    }
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#')))
        .unwrap_or(text.len());
    &text[..end]
}

/// What `text` (a line at the command level, spaces before it removed) is.
/// Errs (`Never`) on what is refused whatever the opt-in.
fn classify(text: &str) -> Option<(Kind, String)> {
    let word = first_word(text);
    if matches!(word, "@" | "@@" | "!" | "$") {
        return Some((Kind::Client, word.to_string()));
    }
    let (name, kind) = command(word)?;
    let written = text.trim_end().to_string();
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ';')
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    match name {
        "WHENEVER" => {
            let allowed = matches!(
                words.get(1).map(String::as_str),
                Some("SQLERROR" | "OSERROR")
            ) && words.get(2).map(String::as_str) == Some("EXIT")
                && words.get(3).is_some_and(|code| {
                    matches!(code.as_str(), "FAILURE" | "WARNING")
                        || code.parse::<u32>().is_ok_and(|n| (1..=255).contains(&n))
                })
                && words.len() <= 5
                && words
                    .get(4)
                    .is_none_or(|end| matches!(end.as_str(), "COMMIT" | "ROLLBACK"));
            if allowed {
                Some((Kind::Allowed, written))
            } else {
                Some((Kind::Never(WHENEVER_WORDS), written))
            }
        }
        "SET" => {
            // Every run of letters is a word here: `SET DEF"ON"` and
            // `SET SQLT'!'` are read as sqlplus reads them (the reviews of
            // K88 and D-177: sqlcmd ran commands glued to their argument).
            let words: Vec<String> = text
                .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#')))
                .filter(|w| !w.is_empty())
                .map(str::to_ascii_uppercase)
                .collect();
            for (index, option) in words.iter().enumerate().skip(1) {
                let refused = SET_REFUSED.iter().find(|(short, full, _)| {
                    option.len() >= short.len() && full.starts_with(option.as_str())
                });
                if let Some((_, _, allowed)) = refused {
                    let value = words.get(index + 1).map(String::as_str);
                    if allowed.is_none() || value != *allowed {
                        return Some((Kind::Never(SETS_SYNTAX), written));
                    }
                }
            }
            Some((Kind::Allowed, written))
        }
        _ => Some((kind, written)),
    }
}

/// Where the scan is in the script, as `sqlplus` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// At the command level: a line's first word is read as a command.
    Command,
    /// Inside a SQL statement, from its line: it ends at a `;` that ends a
    /// line, a blank line, a lone `/` or `.`.
    Sql(u64),
    /// Inside a PL/SQL block or unit: it ends at a lone `/` or `.`.
    PlSql(u64),
    /// Inside a `/* … */` comment begun at the command level: it ends at
    /// its `*/` (checked: a `HOST` line inside never runs), and what follows
    /// that on the line is read at the command level.
    Comment,
}

/// The words that begin a SQL statement for `sqlplus` (checked one by one
/// on SQL*Plus 23.26.4: the next line is taken into the statement, not run
/// as a command). A line beginning with another word stays at the command
/// level for the scan: its next line is read as a command, which can only
/// refuse more.
const SQL_STARTS: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "WITH",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "COMMENT",
    "CALL",
    "LOCK",
    "RENAME",
    "ANALYZE",
    "EXPLAIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "PURGE",
    "FLASHBACK",
    "AUDIT",
    "NOAUDIT",
];

/// Whether `text` begins a PL/SQL block or unit for `sqlplus`, read only
/// where that is sure (checked on SQL*Plus 23.26.4): `DECLARE`, `BEGIN`, and
/// `CREATE [OR REPLACE] [EDITIONABLE | NONEDITIONABLE] FUNCTION | PROCEDURE
/// | PACKAGE | TRIGGER | TYPE` on one line. Taken for a SQL statement
/// instead, a block ends at its first `;` for the scan, and its next lines
/// are read as commands: a refusal at worst, never a command missed.
fn plsql_start(words: &[String]) -> bool {
    match words.first().map(String::as_str) {
        Some("DECLARE" | "BEGIN") => true,
        Some("CREATE") => {
            let mut rest = words[1..].iter().map(String::as_str).peekable();
            if rest.peek() == Some(&"OR") {
                rest.next();
                if rest.next() != Some("REPLACE") {
                    return false;
                }
            }
            if matches!(rest.peek(), Some(&"EDITIONABLE" | &"NONEDITIONABLE")) {
                rest.next();
            }
            matches!(
                rest.next(),
                Some("FUNCTION" | "PROCEDURE" | "PACKAGE" | "TRIGGER" | "TYPE")
            )
        }
        _ => false,
    }
}

/// Why a line at the command level that is neither a SQL*Plus command nor
/// the start of a statement, a block or a comment is refused: what a line
/// there may begin with is a list (the review of D-177), not the commands
/// Kerno knows to be dangerous.
const UNKNOWN_START: &str = "is neither a statement nor a SQL*Plus command Kerno knows: sqlplus \
     reads it as a command (SP2-0042, unknown, or a part of it as one), where Kerno's check \
     cannot follow it";

/// Whether a line at the command level begins something sqlplus does not
/// read as a command: a statement, a block, a comment, the end of a buffer.
fn starts_statement(whole: &str, words: &[String]) -> bool {
    ["--", "/*", "/", ".", "("]
        .iter()
        .any(|lead| whole.starts_with(lead))
        || plsql_start(words)
        || words
            .first()
            .is_some_and(|word| SQL_STARTS.contains(&word.as_str()))
}

/// `text` without what may stand before a command: spaces, tabs, control
/// characters, and any character that is not ASCII (a no-break space, a
/// byte-order mark, another character set's letter). sqlplus skips spaces
/// and tabs only (checked: `\u{a0}host ls` is SP2-0042, unknown): a command
/// that such a character hides is still seen, a refusal at worst.
fn lax_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c.is_control() || !c.is_ascii())
}

/// The `&name` substitutions of `text` (with substitution on): `&name` and
/// `&&name`, the name up to the first character that cannot be in it, upper
/// case. `&1` (an argument, which a script fed on standard input never has)
/// is one too.
fn substitutions(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        rest = rest[at..].trim_start_matches('&');
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'))
            .collect();
        if !name.is_empty() {
            found.push(name.to_ascii_uppercase());
        }
    }
    found
}

/// The longest line, in bytes without its line feed, that this `sqlplus`
/// reads: 4998 (checked with SQL*Plus 23.26.4: a line of 4999 bytes is
/// "SP2-0027: Input is too long (> 4999 characters) - line ignored", and a
/// line of 2,600 two-byte characters too, so bytes are what counts). Older
/// releases than 12.2 cut at 2499, by their documentation; a version Kerno
/// could not read gets that too (D-185).
pub(super) fn longest_line(version: Option<&ToolVersion>) -> usize {
    match version {
        Some(version) if version.number >= (12, 2, 0) => 4998,
        _ => 2498,
    }
}

/// Reads a script as `sqlplus` will, line by line (see [`Mode`]): its client
/// commands (when `commands`), a stop before the end (when `stops`), what is
/// never let through, and with `substitution` every `&name` that no `DEFINE`
/// before it gives a value (`sqlplus` would ask, and read the next line of
/// the script as the answer). A line with `#` first is a command wherever it
/// is (checked: `#prompt` inside a statement runs at once). A statement or a
/// block still open at the end is refused: `sqlplus` would not run it and
/// end well. A UTF-16 file or one with a NUL byte is refused. Blocking.
pub(super) fn scan(
    mut reader: impl std::io::BufRead,
    path: &Path,
    commands: bool,
    stops: bool,
    substitution: bool,
    longest: usize,
    cancel: &AtomicBool,
) -> Result<ScriptFindings> {
    let mut found = ScriptFindings::default();
    let mut line = Vec::new();
    let mut number = 0u64;
    let mut mode = Mode::Command;
    let mut pending_stop: Option<(u64, String)> = None;
    let mut after_stop = 0u64;
    let mut defined: std::collections::HashSet<String> = std::collections::HashSet::new();
    // The line before was a SQL*Plus command ended by `-`: this line is
    // the rest of it (checked: `REM a -` takes the next line, a `HOST`
    // line there never runs). Read as a command still, a refusal at worst;
    // the line after it is read at the command level whatever this one
    // looks like (`PROMPT a -` then `SELECT`: the next line is a command).
    let mut continued = false;
    // This line is at the command level only because a value substituted
    // into the statement before may have ended it: a line that is not a
    // command is the statement's next line, never refused for that.
    let mut forced = false;
    let note = |found: &mut ScriptFindings, kind: Kind, written: String, number: u64| {
        let finding = || Finding {
            line: number,
            command: written.clone(),
        };
        match kind {
            Kind::Client if commands && found.command.is_none() => found.command = Some(finding()),
            Kind::Never(why) if found.never.is_none() => {
                found.never = Some(Finding {
                    line: number,
                    command: format!("{written}\u{0}{why}"),
                });
            }
            _ => {}
        }
    };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| Error::io(format!("could not read {}", path.display()), error))?;
        if read == 0 {
            break;
        }
        number += 1;
        if number == 1 && (line.starts_with(&[0xFF, 0xFE]) || line.starts_with(&[0xFE, 0xFF])) {
            return Err(Error::Unsupported(format!(
                "{} is a UTF-16 file: Kerno reads sqlplus scripts saved as UTF-8 or in a \
                 one-byte character set. Save it as UTF-8 and run it again",
                path.display()
            )));
        }
        if line.contains(&0) {
            return Err(Error::Unsupported(format!(
                "{}, line {number}, holds a NUL byte: it is not a text file Kerno can check (a \
                 UTF-16 file without its byte-order mark looks so). Save it as UTF-8 and run it \
                 again",
                path.display()
            )));
        }
        // A line sqlplus ignores whole (SP2-0027) leaves it where it was,
        // where the scan would have moved on: a statement it opens would
        // hide the next lines from the scan, which sqlplus runs as commands
        // (checked, the review of D-177, D-185). Bytes are counted, its
        // carriage return too: a refusal at worst.
        let length = line.strip_suffix(b"\n").unwrap_or(&line).len();
        if length > longest && found.never.is_none() {
            found.never = Some(Finding {
                line: number,
                command: format!(
                    "a line of {length} bytes\u{0}is longer than sqlplus reads ({longest} \
                     bytes): it ignores the whole line and reads the next ones as if it were \
                     not there, where Kerno's check cannot follow it. Break the line in two"
                ),
            });
        }
        let text = String::from_utf8_lossy(&line);
        let whole = lax_trim(&text);
        if pending_stop.is_some() && !whole.is_empty() {
            after_stop += 1;
        }
        let used = if substitution {
            substitutions(&text)
        } else {
            Vec::new()
        };
        // A value put at the start of a line could be any command.
        let starts_with_value = whole.starts_with('&')
            || whole
                .strip_prefix('#')
                .is_some_and(|rest| lax_trim(rest).starts_with('&'));
        if substitution && mode == Mode::Command && starts_with_value && found.never.is_none() {
            found.never = Some(Finding {
                line: number,
                command: format!(
                    "{}\u{0}begins with a substitution: its value could be any sqlplus command, \
                     which Kerno's check would not see",
                    whole.trim_end()
                ),
            });
        }
        if substitution {
            for name in used.iter() {
                if !defined.contains(name) && found.never.is_none() {
                    found.never = Some(Finding {
                        line: number,
                        command: format!(
                            "&{name}\u{0}asks for a value, which no DEFINE before it gives: \
                             sqlplus would take the script's next line as the answer"
                        ),
                    });
                }
            }
        }
        // Comments at the command level (checked on SQL*Plus 23.26.4): any
        // `/*` first opens one (`/*x`, `/*+` too), and what follows its `*/`
        // on the line is read as a line of its own (`*/ HOST …` runs). Not
        // on a line continued by `-` (it is the command's rest), nor on one
        // a substitution may have left inside a statement, where a `;` in a
        // comment still ends it: both are read as they are, a refusal at
        // worst.
        let at_command = mode == Mode::Command;
        let mut after: Option<&str> = None;
        let mut in_comment = mode == Mode::Comment;
        if (at_command && !continued && !forced) || in_comment {
            let mut probe = whole;
            loop {
                if in_comment {
                    let Some(at) = probe.find("*/") else { break };
                    probe = lax_trim(&probe[at + 2..]);
                    in_comment = false;
                    after = Some(probe);
                } else if let Some(open) = probe.strip_prefix("/*") {
                    let Some(at) = open.find("*/") else {
                        in_comment = true;
                        after = None;
                        break;
                    };
                    probe = lax_trim(&open[at + 2..]);
                    after = Some(probe);
                } else {
                    break;
                }
            }
        }
        // What the line holds at the command level: all of it, or what
        // follows the comment's end.
        let whole = match (in_comment, after) {
            (true, _) => "",
            (false, Some(rest)) => rest,
            (false, None) => whole,
        };
        if after.is_some() || in_comment {
            mode = Mode::Command;
        }
        // Every piece of a line cut by a lone carriage return is read as a
        // line of its own for what it might start; the line as a whole
        // decides where statements end. A line begun at the command level
        // is read whole even when a comment opens on it (a refusal at
        // worst), and the rest after a comment's end as a line.
        let sources = [(text.as_ref(), at_command), (after.unwrap_or(""), true)];
        for (piece, command_level) in sources
            .iter()
            .flat_map(|(source, level)| source.split('\r').map(move |piece| (piece, *level)))
        {
            let piece = lax_trim(piece);
            // `#` runs a SQL*Plus command from inside a statement too.
            if let Some(rest) = piece.strip_prefix('#') {
                if let Some((kind, written)) = classify(lax_trim(rest)) {
                    note(&mut found, kind, format!("#{written}"), number);
                }
                continue;
            }
            if !command_level || piece.is_empty() {
                continue;
            }
            let classified = classify(piece);
            if classified.is_none()
                && !piece.is_empty()
                && !continued
                && !forced
                && found.never.is_none()
            {
                let words: Vec<String> = piece
                    .split(|c: char| c.is_whitespace() || c == ';' || c == '(')
                    .filter(|w| !w.is_empty())
                    .map(str::to_ascii_uppercase)
                    .collect();
                if !starts_statement(piece, &words) {
                    found.never = Some(Finding {
                        line: number,
                        command: format!("{}\u{0}{UNKNOWN_START}", piece.trim_end()),
                    });
                }
            }
            if let Some((kind, written)) = classified {
                match kind {
                    Kind::Stop if stops && pending_stop.is_none() => {
                        pending_stop = Some((number, written));
                    }
                    Kind::Allowed => {
                        let words: Vec<String> = piece
                            .split(|c: char| c.is_whitespace() || c == '=' || c == ';')
                            .filter(|w| !w.is_empty())
                            .map(str::to_ascii_uppercase)
                            .collect();
                        match command(&words[0]).map(|(name, _)| name) {
                            Some("DEFINE") if words.len() > 2 => {
                                defined.insert(words[1].clone());
                            }
                            Some("UNDEFINE") => {
                                for name in &words[1..] {
                                    defined.remove(name);
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => note(&mut found, kind, written, number),
                }
            }
        }
        // Where the next line stands. Leaving a statement early only makes
        // more lines read as commands.
        let words: Vec<String> = whole
            .split(|c: char| c.is_whitespace() || c == ';' || c == '(')
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let ends_block = whole == "." || (whole.starts_with('/') && !whole.starts_with("/*"));
        // `select 1 from dual; -- note`: sqlplus ends a statement at a `;`
        // that ends the line only (checked), and would read the next lines
        // into this one, where Kerno's check reads commands.
        let sql_line = matches!(mode, Mode::Sql(_))
            || (mode == Mode::Command
                && words
                    .first()
                    .is_some_and(|word| SQL_STARTS.contains(&word.as_str())));
        let comment_after = whole.rsplit_once(';').is_some_and(|(_, after)| {
            let after = after.trim();
            after.starts_with("--") || after.starts_with("/*")
        });
        if sql_line && comment_after && found.never.is_none() {
            found.never = Some(Finding {
                line: number,
                command: format!(
                    "{}\u{0}has a comment after its “;”, where sqlplus does not end the \
                     statement: put the comment on a line of its own",
                    whole.trim_end()
                ),
            });
        }
        let was_continued = continued;
        continued = mode == Mode::Command
            && whole.ends_with('-')
            && !whole.starts_with("--")
            && classify(whole).is_some();
        // A statement a substitution may have ended goes on until a line
        // that would end it anyway.
        forced = forced && !(whole.is_empty() || whole.ends_with(';') || ends_block);
        mode = match mode {
            _ if in_comment => Mode::Comment,
            _ if was_continued && mode == Mode::Command => Mode::Command,
            Mode::Command if whole.is_empty() || whole.starts_with('#') => Mode::Command,
            Mode::Command if classify(whole).is_some() || ends_block => Mode::Command,
            Mode::Command if plsql_start(&words) => Mode::PlSql(number),
            Mode::Command
                if words
                    .first()
                    .is_some_and(|word| SQL_STARTS.contains(&word.as_str())) =>
            {
                if whole.contains(';') {
                    Mode::Command
                } else {
                    Mode::Sql(number)
                }
            }
            Mode::Command => Mode::Command,
            Mode::Sql(_) if whole.is_empty() || whole.contains(';') || ends_block => Mode::Command,
            Mode::PlSql(_) if ends_block => Mode::Command,
            open => open,
        };
        // A value substituted into a statement may end it (a `;` in the
        // value): the next line is read as a command, a refusal at worst.
        if matches!(mode, Mode::Sql(_)) && !used.is_empty() {
            mode = Mode::Command;
            forced = true;
        }
    }
    if let Some((line, command)) = pending_stop.filter(|_| after_stop > 0) {
        found.stop = Some(Stop {
            line,
            command,
            lines_after: after_stop,
        });
    }
    if let (Mode::Sql(line) | Mode::PlSql(line), None) = (mode, &found.never) {
        found.never = Some(Finding {
            line,
            command: format!(
                "{}\u{0}is not ended: sqlplus runs a statement at its “;” or a block at a line \
                 holding only “/”, and would end the run well without running this one. End it, \
                 and run the script again",
                if matches!(mode, Mode::PlSql(_)) {
                    "this block"
                } else {
                    "this statement"
                }
            ),
        });
    }
    Ok(found)
}

/// Why a script cannot run, in words, for [`ScriptFindings::never`] as
/// [`scan`] writes it (the command, a NUL, the reason).
pub fn never_text(path: &Path, found: &Finding) -> String {
    let (command, why) = found
        .command
        .split_once('\u{0}')
        .unwrap_or((found.command.as_str(), "is refused"));
    format!(
        "{}, line {}: “{command}” {why}. Kerno does not run it, even with client commands \
         allowed. Change the script and run it again.",
        path.display(),
        found.line
    )
}

// ---------------------------------------------------------------------------
// Data Pump on the server, through DBMS_DATAPUMP (no client).
// ---------------------------------------------------------------------------

/// What an export or an import carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PumpContent {
    /// The objects and their rows.
    #[default]
    All,
    /// The objects only (`INCLUDE_ROWS` 0).
    MetadataOnly,
    /// The rows only (`INCLUDE_METADATA` 0).
    DataOnly,
}

impl PumpContent {
    pub const ALL: [PumpContent; 3] = [Self::All, Self::MetadataOnly, Self::DataOnly];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Objects and rows",
            Self::MetadataOnly => "Objects only",
            Self::DataOnly => "Rows only",
        }
    }
}

/// `COMPRESSION`: what the dump file holds compressed. Oracle Free and
/// Standard Edition have no Advanced Compression: they refuse `data_only`
/// and `all` (ORA-00439, said in words by [`pump_failure_words`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PumpCompression {
    None,
    /// Data Pump's default.
    #[default]
    MetadataOnly,
    DataOnly,
    All,
}

impl PumpCompression {
    pub const ALL: [PumpCompression; 4] =
        [Self::None, Self::MetadataOnly, Self::DataOnly, Self::All];

    fn keyword(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::MetadataOnly => "METADATA_ONLY",
            Self::DataOnly => "DATA_ONLY",
            Self::All => "ALL",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::MetadataOnly => "Objects only (Data Pump's default)",
            Self::DataOnly => "Rows only (needs Advanced Compression)",
            Self::All => "Everything (needs Advanced Compression)",
        }
    }
}

/// `TABLE_EXISTS_ACTION`: what an import does with a table that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableExists {
    /// Leaves it as it is (Data Pump's default).
    #[default]
    Skip,
    /// Adds the file's rows to it.
    Append,
    /// Empties it, then loads the file's rows.
    Truncate,
    /// Drops it and creates it again from the file.
    Replace,
}

impl TableExists {
    pub const ALL: [TableExists; 4] = [Self::Skip, Self::Append, Self::Truncate, Self::Replace];

    fn keyword(self) -> &'static str {
        match self {
            Self::Skip => "SKIP",
            Self::Append => "APPEND",
            Self::Truncate => "TRUNCATE",
            Self::Replace => "REPLACE",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Skip => "Leave it as it is",
            Self::Append => "Add the file's rows to it",
            Self::Truncate => "Empty it, then load the file's rows",
            Self::Replace => "Drop it and create it again from the file",
        }
    }

    /// Whether the choice loses rows that are there.
    pub fn destroys(self) -> bool {
        matches!(self, Self::Truncate | Self::Replace)
    }
}

/// The versions an export may be written for (`VERSION`): the database's
/// compatibility level, its release, or an older release's reader.
pub const PUMP_VERSIONS: &[&str] = &["COMPATIBLE", "LATEST", "21", "19", "18", "12.2"];

fn compatible() -> String {
    "COMPATIBLE".into()
}

/// An export of a schema or of some of its tables to a dump file the
/// server writes in one of its directory objects, by its own account
/// (D-177).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataPumpExport {
    /// The schema exported (an Oracle user).
    pub schema: String,
    /// Only these tables of it; empty exports the whole schema.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<String>,
    /// The directory object the server writes in.
    pub directory: String,
    /// The dump file's name there; the log is the same name, `.log`.
    pub file: String,
    #[serde(default)]
    pub content: PumpContent,
    #[serde(default)]
    pub compression: PumpCompression,
    /// `VERSION`: one of [`PUMP_VERSIONS`].
    #[serde(default = "compatible")]
    pub version: String,
    /// A file of that name there is replaced (else the server refuses).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reuse_file: bool,
}

impl Default for DataPumpExport {
    fn default() -> Self {
        Self {
            schema: String::new(),
            tables: Vec::new(),
            directory: String::new(),
            file: String::new(),
            content: PumpContent::All,
            compression: PumpCompression::MetadataOnly,
            version: compatible(),
            reuse_file: false,
        }
    }
}

/// An import of a dump file the server reads in one of its directory
/// objects (D-177).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataPumpImport {
    /// The schema of the file imported.
    pub schema: String,
    /// The schema it goes into (`REMAP_SCHEMA`); empty: its own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_schema: String,
    /// Only these tables of it; empty imports the whole schema.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<String>,
    pub directory: String,
    pub file: String,
    #[serde(default)]
    pub content: PumpContent,
    #[serde(default)]
    pub table_exists: TableExists,
    /// The file's triggers left out: one written `ON shop.orders` names its
    /// table's schema, which the remap does not rewrite, and would be made
    /// on the source's table (seen against the server).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_triggers: bool,
}

impl DataPumpImport {
    /// The schema the import writes in.
    pub fn target(&self) -> &str {
        match self.target_schema.trim() {
            "" => self.schema.trim(),
            target => target,
        }
    }
}

/// A name written into Data Pump's calls: a schema, a table, a directory
/// object. Letters, digits, `_ $ #` and at most 128 of them, as Oracle
/// writes a name without quotes; anything else is refused rather than
/// quoted, since Data Pump reads its filters as SQL of its own. The name is
/// used as written (a name created in quotes keeps its case).
fn pump_name<'a>(what: &str, name: &'a str) -> Result<&'a str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Config(format!("choose the {what}")));
    }
    if name.len() > 128
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'))
    {
        return Err(Error::Unsupported(format!(
            "the {what} “{name}” holds a character Kerno does not write into a Data Pump job \
             (letters, digits, _, $ and # only)"
        )));
    }
    Ok(name)
}

/// A file name in a directory object: letters, digits, `.`, `_`, `-`, not
/// starting with `.` or `-`, never the log's own name. Data Pump refuses a
/// path there; Kerno refuses anything else before.
fn pump_file(file: &str) -> Result<&str> {
    let file = file.trim();
    let good = !file.is_empty()
        && file.len() <= 200
        && !file.starts_with(['.', '-'])
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !good {
        return Err(Error::Config(format!(
            "“{file}” is not a file name Kerno gives Data Pump: letters, digits, “.”, “_” and \
             “-” only, no folder (the file is in the directory object's folder)"
        )));
    }
    if log_file(file, true) == file {
        return Err(Error::Config(format!(
            "“{file}” would be the job's log file too: give the dump file another extension \
             (.dmp)"
        )));
    }
    Ok(file)
}

/// The log file of a job on the dump file `file`: its name with `.log` for
/// an export, `-import.log` for an import, so that importing a file never
/// replaces the log of the export that made it (D-187). Data Pump replaces
/// a log of that name whatever `reusefile` says (checked on 23.26 with 1, 0
/// and none: never appended, never refused).
pub fn log_file(file: &str, export: bool) -> String {
    let file = file.trim();
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    if export {
        format!("{stem}.log")
    } else {
        format!("{stem}-import.log")
    }
}

/// Where the job's log goes, said before the run: its name, and that a
/// file of that name there is replaced (`there`: whether one is, when the
/// server could be asked, [`file_there`]).
pub fn log_words(directory: &str, log: &str, there: Option<bool>) -> String {
    let replaced = match there {
        Some(true) => " A file of that name is there: Data Pump replaces it.",
        Some(false) => "",
        None => " A file of that name there is replaced.",
    };
    format!("The job writes its log, {log}, in the directory {directory}.{replaced}")
}

/// Whether the file `file` is in the directory object `directory`, as the
/// server sees it (`DBMS_LOB.FILEEXISTS`); `None` when it cannot say.
pub async fn file_there(session: &Arc<dyn Session>, directory: &str, file: &str) -> Option<bool> {
    let sql = format!(
        "SELECT SYS.DBMS_LOB.FILEEXISTS(BFILENAME({}, {})) FROM SYS.DUAL",
        literal(directory),
        literal(file)
    );
    let asked = tokio::time::timeout(
        Duration::from_secs(15),
        crate::exec::collect(session.clone(), sql),
    )
    .await
    .ok()?
    .ok()?;
    let value = asked
        .results
        .first()?
        .rows()
        .into_iter()
        .next()?
        .into_iter()
        .next()
        .flatten()?;
    Some(value.trim() == "1")
}

/// `'text'`, a SQL string literal.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// A Data Pump name list (`'A','B'`) as a string literal.
fn name_list(names: &[&str]) -> String {
    literal(
        &names
            .iter()
            .map(|name| literal(name))
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// A job's name: `KERNO_EXP_` or `KERNO_IMP_` and the time in seconds.
pub fn job_name(export: bool) -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    format!("KERNO_{}_{seconds}", if export { "EXP" } else { "IMP" })
}

/// The block shared by export and import: the job opened by `open`,
/// defined by `steps`, started. An error before the start adds the job's
/// own reasons to the error and removes the job and its master table
/// (`STOP_JOB` without `keep_master` 0 left a job never started in the
/// schema, state `DEFINING`: seen against the server). Then the block follows the job to its end and
/// writes its errors (`KERNO-ERROR …`) and its last state (`KERNO-STATE
/// COMPLETED`), read back as the session's notices.
fn pump_block(open: &str, steps: &[String]) -> String {
    let steps = steps.join("\n    ");
    format!(
        "DECLARE
  h NUMBER;
  st ku$_Status;
  state VARCHAR2(30) := 'UNDEFINED';
BEGIN
  h := {open};
  BEGIN
    {steps}
    SYS.DBMS_DATAPUMP.START_JOB(h);
  EXCEPTION WHEN OTHERS THEN
    DECLARE
      msg VARCHAR2(4000) := SQLERRM;
    BEGIN
      BEGIN
        SYS.DBMS_DATAPUMP.GET_STATUS(h, SYS.DBMS_DATAPUMP.KU$_STATUS_JOB_ERROR, 0, state, st);
        IF st IS NOT NULL AND st.error IS NOT NULL THEN
          FOR i IN 1 .. st.error.COUNT LOOP
            msg := SUBSTR(msg || CHR(10) || st.error(i).LogText, 1, 4000);
          END LOOP;
        END IF;
      EXCEPTION WHEN OTHERS THEN NULL;
      END;
      BEGIN SYS.DBMS_DATAPUMP.STOP_JOB(h, 1, 0); EXCEPTION WHEN OTHERS THEN NULL; END;
      RAISE_APPLICATION_ERROR(-20001, msg);
    END;
  END;
  WHILE state NOT IN ('COMPLETED', 'STOPPED') LOOP
    BEGIN
      st := NULL;
      SYS.DBMS_DATAPUMP.GET_STATUS(h, SYS.DBMS_DATAPUMP.KU$_STATUS_JOB_ERROR +
        SYS.DBMS_DATAPUMP.KU$_STATUS_JOB_STATUS, 5, state, st);
    EXCEPTION WHEN OTHERS THEN
      -- The job is gone: stopped from another session.
      state := 'STOPPED';
    END;
    IF st IS NOT NULL AND BITAND(st.mask, SYS.DBMS_DATAPUMP.KU$_STATUS_JOB_ERROR) != 0
       AND st.error IS NOT NULL THEN
      FOR i IN 1 .. st.error.COUNT LOOP
        SYS.DBMS_OUTPUT.PUT_LINE('KERNO-ERROR ' || st.error(i).LogText);
      END LOOP;
    END IF;
  END LOOP;
  SYS.DBMS_OUTPUT.PUT_LINE('KERNO-STATE ' || state);
  BEGIN SYS.DBMS_DATAPUMP.DETACH(h); EXCEPTION WHEN OTHERS THEN NULL; END;
END;"
    )
}

/// The steps that pick the schema, its tables and the content.
fn filter_steps(schema: &str, tables: &[String], content: PumpContent) -> Result<Vec<String>> {
    let mut steps = vec![format!(
        "SYS.DBMS_DATAPUMP.METADATA_FILTER(h, 'SCHEMA_LIST', {});",
        name_list(&[schema])
    )];
    if !tables.is_empty() {
        let names = tables
            .iter()
            .map(|table| pump_name("table", table))
            .collect::<Result<Vec<_>>>()?;
        steps.push(format!(
            "SYS.DBMS_DATAPUMP.METADATA_FILTER(h, 'NAME_LIST', {});",
            name_list(&names)
        ));
    }
    match content {
        PumpContent::All => {}
        PumpContent::MetadataOnly => {
            steps.push("SYS.DBMS_DATAPUMP.DATA_FILTER(h, 'INCLUDE_ROWS', 0);".into());
        }
        PumpContent::DataOnly => {
            steps.push("SYS.DBMS_DATAPUMP.SET_PARAMETER(h, 'INCLUDE_METADATA', 0);".into());
        }
    }
    Ok(steps)
}

/// The log, always replaced, then the dump file (`reuse`: an export
/// replaces one of that name or not; an import reads it). The log first:
/// a dump file refused (one that exists) leaves the log of this job, never
/// an earlier job's read back as this one's (checked against the server).
fn file_steps(directory: &str, file: &str, reuse: Option<bool>) -> Vec<String> {
    let log = log_file(file, reuse.is_some());
    let reuse = match reuse {
        Some(true) => ", reusefile => 1",
        Some(false) => ", reusefile => 0",
        None => "",
    };
    vec![
        format!(
            "SYS.DBMS_DATAPUMP.ADD_FILE(h, {}, {}, filetype => \
             SYS.DBMS_DATAPUMP.KU$_FILE_TYPE_LOG_FILE, reusefile => 1);",
            literal(&log),
            literal(directory)
        ),
        format!(
            "SYS.DBMS_DATAPUMP.ADD_FILE(h, {}, {}{reuse});",
            literal(file),
            literal(directory)
        ),
    ]
}

/// The PL/SQL block of an export run as job `job` (see [`pump_block`]).
pub fn export_block(options: &DataPumpExport, job: &str) -> Result<String> {
    let schema = pump_name("schema", &options.schema)?;
    let directory = pump_name("directory", &options.directory)?;
    let file = pump_file(&options.file)?;
    if !PUMP_VERSIONS.contains(&options.version.as_str()) {
        return Err(Error::Config(format!(
            "“{}” is not a version Kerno writes an export for: {}",
            options.version,
            PUMP_VERSIONS.join(", ")
        )));
    }
    let mode = if options.tables.is_empty() {
        "SCHEMA"
    } else {
        "TABLE"
    };
    let open = format!(
        "SYS.DBMS_DATAPUMP.OPEN(operation => 'EXPORT', job_mode => '{mode}', version => {}, \
         job_name => {})",
        literal(&options.version),
        literal(job)
    );
    let mut steps = file_steps(directory, file, Some(options.reuse_file));
    steps.extend(filter_steps(schema, &options.tables, options.content)?);
    steps.push(format!(
        "SYS.DBMS_DATAPUMP.SET_PARAMETER(h, 'COMPRESSION', '{}');",
        options.compression.keyword()
    ));
    Ok(pump_block(&open, &steps))
}

/// The PL/SQL block of an import run as job `job`. Into another schema the
/// objects are remapped there (`REMAP_SCHEMA`) and object types get new
/// identifiers (the `OID` transform: the file's would clash with the types
/// still in the source schema).
pub fn import_block(options: &DataPumpImport, job: &str) -> Result<String> {
    let schema = pump_name("schema", &options.schema)?;
    let target = pump_name("target schema", options.target())?;
    let directory = pump_name("directory", &options.directory)?;
    let file = pump_file(&options.file)?;
    let mode = if options.tables.is_empty() {
        "SCHEMA"
    } else {
        "TABLE"
    };
    let open = format!(
        "SYS.DBMS_DATAPUMP.OPEN(operation => 'IMPORT', job_mode => '{mode}', job_name => {})",
        literal(job)
    );
    let mut steps = file_steps(directory, file, None);
    steps.extend(filter_steps(schema, &options.tables, options.content)?);
    // An import never creates or changes a user or its rights: a file
    // exported by an administrator holds the schema's user, its grants and
    // quotas, which would be applied to the target. The target schema is
    // one that exists.
    // One filter of a kind per job: the paths left out in one list.
    let mut excluded: Vec<&str> = Vec::new();
    if options.tables.is_empty() {
        excluded.extend([
            "USER",
            "SYSTEM_GRANT",
            "ROLE_GRANT",
            "DEFAULT_ROLE",
            "TABLESPACE_QUOTA",
            "PASSWORD_HISTORY",
            "PROXY",
        ]);
    }
    if options.skip_triggers {
        excluded.push("TRIGGER");
    }
    if !excluded.is_empty() {
        let list = excluded
            .iter()
            .map(|path| format!("''{path}''"))
            .collect::<Vec<_>>()
            .join(", ");
        steps.push(format!(
            "SYS.DBMS_DATAPUMP.METADATA_FILTER(h, 'EXCLUDE_PATH_EXPR', 'IN ({list})');"
        ));
    }
    if target != schema {
        steps.push(format!(
            "SYS.DBMS_DATAPUMP.METADATA_REMAP(h, 'REMAP_SCHEMA', {}, {});",
            literal(schema),
            literal(target)
        ));
        steps.push("SYS.DBMS_DATAPUMP.METADATA_TRANSFORM(h, 'OID', 0);".into());
    }
    steps.push(format!(
        "SYS.DBMS_DATAPUMP.SET_PARAMETER(h, 'TABLE_EXISTS_ACTION', '{}');",
        options.table_exists.keyword()
    ));
    Ok(pump_block(&open, &steps))
}

/// What an import does, said before it runs, in the same words in the
/// dialog's confirmation and in `kerno task run` (D-187): where it reads,
/// where it writes, what happens to a table that exists (its rows lost when
/// the choice empties or replaces it), and, into another schema with the
/// triggers kept, that a trigger written on the source's table is made on
/// that table.
pub fn import_words(options: &DataPumpImport) -> String {
    let (schema, target) = (options.schema.trim(), options.target());
    let exists = options.table_exists;
    let mut words = format!(
        "The server reads {} from its directory {} and writes the objects and rows of “{schema}” \
         into “{target}”. A table that exists: {}.",
        options.file.trim(),
        options.directory.trim(),
        exists.label().to_lowercase()
    );
    if exists.destroys() {
        words.push_str(" The rows those tables hold now are lost.");
    }
    if target != schema && !options.skip_triggers {
        words.push_str(
            " Code that names its own schema keeps naming it: a trigger written ON the source \
             schema's table is made on that table, not on the copy's.",
        );
    }
    words
}

/// The directory objects this user sees, with the privileges granted on
/// each to it, to `PUBLIC` or to one of its roles (`ALL_TAB_PRIVS`): name,
/// folder on the server, privileges (`READ,WRITE`).
pub const DIRECTORIES_SQL: &str = "SELECT d.directory_name, d.directory_path, \
     (SELECT LISTAGG(DISTINCT p.privilege, ',') WITHIN GROUP (ORDER BY p.privilege) \
        FROM SYS.ALL_TAB_PRIVS p \
       WHERE p.table_schema = 'SYS' AND p.table_name = d.directory_name \
         AND p.type = 'DIRECTORY') \
     FROM SYS.ALL_DIRECTORIES d ORDER BY d.directory_name";

/// A directory object the user may pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PumpDirectory {
    pub name: String,
    /// Its folder, on the server.
    pub path: String,
    pub read: bool,
    pub write: bool,
}

impl PumpDirectory {
    /// What a grant allows there, in words.
    pub fn rights(&self) -> &'static str {
        match (self.read, self.write) {
            (true, true) => "read and write",
            (true, false) => "read only",
            (false, true) => "write only",
            // A system privilege (`ANY DIRECTORY`) is not listed.
            (false, false) => "no grant seen: the server decides",
        }
    }
}

/// The directory objects of [`DIRECTORIES_SQL`].
pub async fn directories(session: &Arc<dyn Session>) -> Result<Vec<PumpDirectory>> {
    let read = crate::exec::collect(session.clone(), DIRECTORIES_SQL).await?;
    Ok(read
        .results
        .iter()
        .flat_map(|result| result.rows())
        .map(|row| {
            let get = |at: usize| row.get(at).cloned().flatten().unwrap_or_default();
            let rights = get(2);
            let has = |what: &str| rights.split(',').any(|right| right == what);
            PumpDirectory {
                name: get(0),
                path: get(1),
                read: has("READ"),
                write: has("WRITE"),
            }
        })
        .collect())
}

/// Bytes of a job's log read at most at a time (D-187).
pub const LOG_READ: u64 = 64_000;

/// Bytes of the log in one `DBMS_OUTPUT` line: their hexadecimal, 32,000
/// characters, stays under a line's 32,767.
const LOG_PIECE: u64 = 16_000;

/// Characters of a log line passed on at most (a longer one is cut).
const LOG_LINE: usize = 2_000;

/// A job's log read from where the last read stopped (D-187: it was read
/// whole every second, unbounded). Each read takes at most [`LOG_READ`]
/// bytes, through the user's `READ` on the directory; whole lines are
/// passed on, and the partial line at the end is read again next time. A
/// log that grows faster than that is followed at its end: the bytes passed
/// over are said in a line of their own.
#[derive(Debug, Default, Clone)]
pub struct LogTail {
    /// Bytes of the file passed on.
    pub offset: u64,
    /// Bytes the server sent, in all: what the reads cost.
    pub fetched: u64,
    /// The file's head named this job: an earlier job's log of the same
    /// name is never read as this one's (the job rewrites it when it
    /// starts, its first line naming it: `Starting "USER"."JOB":`).
    ours: bool,
}

impl LogTail {
    /// The block that reads the next part of the log `log` in `directory`:
    /// it prints `KERNO-LOG-AT <offset> <length>` and the bytes read, in
    /// hexadecimal, on `KERNO-LOG` lines; nothing while the file is not
    /// there. `DBMS_LOB.SUBSTR` on a file not opened fails (ORA-22289,
    /// checked), and a session holds ten open files at most (ORA-22290):
    /// the block opens the file and closes it, also on an error.
    pub fn block(&self, directory: &str, log: &str) -> String {
        format!(
            "DECLARE
  f BFILE := BFILENAME({directory}, {log});
  n INTEGER;
  pos INTEGER := {offset};
  upto INTEGER;
  amount INTEGER;
  piece RAW({LOG_PIECE});
  opened BOOLEAN := FALSE;
BEGIN
  IF SYS.DBMS_LOB.FILEEXISTS(f) = 1 THEN
    n := SYS.DBMS_LOB.GETLENGTH(f);
    IF n < pos THEN pos := 0; END IF;
    IF {follow} = 1 AND n - pos > {LOG_READ} THEN pos := n - {LOG_READ}; END IF;
    SYS.DBMS_OUTPUT.PUT_LINE('KERNO-LOG-AT ' || pos || ' ' || n);
    upto := LEAST(n, pos + {LOG_READ});
    IF upto > pos THEN
      SYS.DBMS_LOB.FILEOPEN(f, SYS.DBMS_LOB.FILE_READONLY);
      opened := TRUE;
      WHILE pos < upto LOOP
        amount := LEAST(upto - pos, {LOG_PIECE});
        SYS.DBMS_LOB.READ(f, amount, pos + 1, piece);
        SYS.DBMS_OUTPUT.PUT_LINE('KERNO-LOG ' || RAWTOHEX(piece));
        pos := pos + amount;
      END LOOP;
      SYS.DBMS_LOB.FILECLOSE(f);
      opened := FALSE;
    END IF;
  END IF;
EXCEPTION WHEN OTHERS THEN
  IF opened THEN SYS.DBMS_LOB.FILECLOSE(f); END IF;
  RAISE;
END;",
            directory = literal(directory),
            log = literal(log),
            offset = self.offset,
            // An earlier job's file is read from its start until this
            // job's head is seen.
            follow = u8::from(self.ours),
        )
    }

    /// Takes what [`Self::block`] printed (its notices' lines) and gives
    /// the lines to pass on: the complete ones, and the last one too once
    /// the job ended (`last`).
    pub fn took<'a>(
        &mut self,
        printed: impl IntoIterator<Item = &'a str>,
        job: &str,
        last: bool,
    ) -> Vec<String> {
        let (mut at, mut bytes) = (None, Vec::new());
        for line in printed {
            if let Some(rest) = line.strip_prefix("KERNO-LOG-AT ") {
                at = rest.split(' ').next().and_then(|at| at.parse::<u64>().ok());
            } else if let Some(hex) = line.strip_prefix("KERNO-LOG ") {
                bytes.extend(
                    (0..hex.len() / 2)
                        .filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()),
                );
            }
        }
        self.fetched += bytes.len() as u64;
        let Some(mut at) = at else {
            return Vec::new();
        };
        if !self.ours {
            if at != 0 || !String::from_utf8_lossy(&bytes).contains(&format!("\"{job}\"")) {
                return Vec::new();
            }
            self.ours = true;
        }
        let mut said = Vec::new();
        let mut bytes = &bytes[..];
        if at > self.offset {
            // Followed at its end: the partial line it starts in goes too.
            let cut = bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |end| end + 1);
            said.push(format!(
                "… {} bytes of the log passed over to keep up with the job: the whole log is in \
                 the file on the server.",
                at + cut as u64 - self.offset
            ));
            bytes = &bytes[cut..];
            at += cut as u64;
        } else if at < self.offset {
            // A file that shrank is read from its start: never this job's,
            // which writes its log once, from its start.
            return Vec::new();
        }
        let complete = match bytes.iter().rposition(|&b| b == b'\n') {
            _ if last => bytes.len(),
            Some(end) => end + 1,
            // A whole read without a line's end: passed on cut.
            None if bytes.len() as u64 >= LOG_READ => bytes.len(),
            None => 0,
        };
        for line in String::from_utf8_lossy(&bytes[..complete]).split('\n') {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            said.push(match line.char_indices().nth(LOG_LINE) {
                Some((cut, _)) => format!("{}…", &line[..cut]),
                None => line.to_string(),
            });
        }
        self.offset = at + complete as u64;
        said
    }
}

/// Stops this user's job `job` at once and drops its master table: an
/// export's dump file goes with it (its log stays), an import's rows and
/// objects so far stay.
pub fn stop_sql(job: &str) -> String {
    format!(
        "DECLARE h NUMBER; BEGIN h := SYS.DBMS_DATAPUMP.ATTACH({}, USER); \
         SYS.DBMS_DATAPUMP.STOP_JOB(h, 1, 0); END;",
        literal(job)
    )
}

/// After a run that failed (not one Kerno stopped): whether its job is
/// still on the server, read on `watch`, in words ([`left_words`]); `None`
/// when it is gone. A Data Pump job goes on without the session that
/// started it: one whose session was lost (the network, the server ending
/// it) runs on, writing its file (the review of D-177, D-185). A job
/// refused before its start was removed by its own block: nothing is said.
pub async fn job_left(watch: &Arc<dyn Session>, job: &str) -> Option<String> {
    let check = format!(
        "SELECT state FROM SYS.USER_DATAPUMP_JOBS WHERE job_name = {}",
        literal(job)
    );
    // A session that no longer answers is not waited on.
    let asked = tokio::time::timeout(
        Duration::from_secs(15),
        crate::exec::collect(watch.clone(), check),
    )
    .await;
    match asked {
        Ok(Ok(read)) => read
            .results
            .iter()
            .flat_map(|result| result.rows())
            .next()
            .map(|row| left_words(job, &row.into_iter().next().flatten().unwrap_or_default())),
        Ok(Err(_)) | Err(_) => Some(format!(
            "Kerno could not ask the server whether the job {job} is still there: a Data Pump \
             job goes on without the session that started it. Once connected again, see it with \
             “SELECT job_name, state FROM USER_DATAPUMP_JOBS”; one that runs is stopped with \
             “{}”, one that does not (UNDEFINED, NOT RUNNING) is a table left in your schema: \
             “DROP TABLE {job} PURGE”.",
            stop_sql(job)
        )),
    }
}

/// [`job_left`]'s words for job `job` in `state` (`USER_DATAPUMP_JOBS`).
/// A job its session left before it started is `UNDEFINED`, with no
/// session and only its master table (seen against the server: `ATTACH`
/// answers ORA-31626, "job does not exist"): that table is dropped. One
/// that runs is stopped, its table going with it.
pub fn left_words(job: &str, state: &str) -> String {
    let state = state.trim().to_ascii_uppercase();
    if state == "DEFINING" {
        // Its session lost before it started: the server removes it, its
        // table with it, after about half a minute (seen on 23.26, D-187).
        return format!(
            "The job {job} never started and is still on the server (defining): the server \
             removes it within a minute. To remove it now (its master table goes with it), run \
             “{}”.",
            stop_sql(job)
        );
    }
    if matches!(state.as_str(), "UNDEFINED" | "NOT RUNNING" | "") {
        format!(
            "The job {job} never ran to its end and its master table, {job}, is left in your \
             schema ({}). Drop it with “DROP TABLE {job} PURGE”.",
            if state.is_empty() {
                "no state".to_string()
            } else {
                state.to_lowercase()
            }
        )
    } else {
        format!(
            "The job {job} is still on the server ({}): a Data Pump job goes on without the \
             session that started it, writing its file. See it with “SELECT job_name, state \
             FROM USER_DATAPUMP_JOBS”, and stop it (its master table goes with it) with “{}”.",
            state.to_lowercase(),
            stop_sql(job)
        )
    }
}
/// What a cancelled job left, in words.
pub fn stopped_words(export: bool, directory: &str, file: &str) -> String {
    if export {
        format!(
            "Export stopped. The job and its master table are gone, and the server deleted \
             the part of “{file}” it had written; its log stays in the directory {directory} \
             on the server."
        )
    } else {
        "Import stopped. The job and its master table are gone; the objects and rows \
         imported so far stay in the target schema: look at it before importing again."
            .into()
    }
}

/// How a Data Pump job ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PumpOutcome {
    /// `COMPLETED`, or `STOPPED` when it was stopped elsewhere.
    pub state: String,
    /// The job's errors (`ORA-31684: Object type USER:"X" already exists`
    /// is one: the job goes on after it).
    pub errors: Vec<String>,
    /// Why the log could not be read back, when it could not.
    pub log_unread: Option<String>,
}

/// What a running job needs: its block, its name, where its log is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PumpRun {
    pub block: String,
    pub job: String,
    pub directory: String,
    /// The job's log file there ([`log_file`]).
    pub log: String,
}

/// How often a running job's log is read again.
const PUMP_POLL: Duration = Duration::from_secs(1);

/// Reads the next part of the job's log ([`LogTail`]) on `watch` and
/// passes its lines on, the last one only once the job ended (`last`):
/// before, it may be a line still being written. A job refused before it
/// started never writes its head: nothing is passed on.
pub async fn read_log(
    watch: &Arc<dyn Session>,
    tail: &mut LogTail,
    run: &PumpRun,
    last: bool,
    on_line: &(impl Fn(String) + Send),
) -> std::result::Result<(), String> {
    let read = crate::exec::collect(watch.clone(), tail.block(&run.directory, &run.log))
        .await
        .map_err(|error| error.to_string())?;
    let printed = read
        .notices
        .iter()
        .flat_map(|notice| notice.message.lines());
    for line in tail.took(printed, &run.job, last) {
        on_line(line);
    }
    Ok(())
}

/// Runs `run.block` on `work` (a session of Kerno's own: the job's master
/// table is made in its user's schema) and reads the job's log on `watch`
/// every second, passing each new line to `on_line`. `cancel` set stops the
/// job from `watch` ([`stop_sql`]) and ends with [`Error::Cancelled`] once
/// `work` saw it end; a job that ended before it could be stopped ends as
/// it ended.
pub async fn run_data_pump(
    work: Arc<dyn Session>,
    watch: Arc<dyn Session>,
    run: &PumpRun,
    on_line: impl Fn(String) + Send + 'static,
    cancel: Arc<AtomicBool>,
) -> Result<PumpOutcome> {
    // Both sessions are Kerno's own: compiled with `SYS` as the current
    // schema, the blocks' names are Oracle's, whatever the user's schema
    // holds (an object named `SYS` there would capture `SYS.DBMS_DATAPUMP`
    // in PL/SQL, D-161). The job's table is still made in the user's own.
    for session in [&work, &watch] {
        crate::exec::collect(session.clone(), "ALTER SESSION SET CURRENT_SCHEMA = SYS").await?;
    }
    let running = {
        let (work, block) = (work.clone(), run.block.clone());
        tokio::spawn(async move { crate::exec::collect(work, block).await })
    };
    tokio::pin!(running);
    let (mut tail, mut unread, mut stopped) = (LogTail::default(), None, false);
    let mut tick = tokio::time::interval(PUMP_POLL);
    let done = loop {
        tokio::select! {
            done = &mut running => {
                break done.map_err(|error| {
                    Error::io("the Data Pump job", std::io::Error::other(error))
                })?;
            }
            _ = tick.tick() => {
                // Until the job is there to stop (ORA-31626 while the block
                // has not opened it yet: tried again at the next tick). One
                // that ended before it could be stopped ends as it ended.
                if cancel.load(Ordering::Relaxed) && !stopped {
                    stopped = crate::exec::collect(watch.clone(), stop_sql(&run.job))
                        .await
                        .is_ok();
                }
                unread = read_log(&watch, &mut tail, run, false, &on_line).await.err();
            }
        }
    };
    unread = read_log(&watch, &mut tail, run, true, &on_line)
        .await
        .err()
        .or(unread.filter(|_| tail.offset == 0));
    // Stopped by this cancel: cancelled, whatever the block said of it. A
    // job stopped while the block was still defining it makes the block
    // fail with ORA-31626, "job does not exist" (seen on a slow server).
    if stopped {
        return Err(Error::Cancelled);
    }
    let collected = done?;
    let mut outcome = PumpOutcome {
        log_unread: unread,
        ..PumpOutcome::default()
    };
    for notice in &collected.notices {
        for line in notice.message.lines() {
            if let Some(error) = line.strip_prefix("KERNO-ERROR ") {
                outcome.errors.push(error.to_string());
            } else if let Some(state) = line.strip_prefix("KERNO-STATE ") {
                outcome.state = state.trim().to_string();
            }
        }
    }
    Ok(outcome)
}

/// The whole of what the server said of a failed job: its first error and
/// the ones under it (Data Pump's reason is there: ORA-39001 first, then
/// ORA-31641 "unable to create dump file").
pub fn pump_error_text(error: &Error) -> String {
    match error.db() {
        // The detail often repeats the message on its first line.
        Some(db) => match &db.detail {
            Some(detail) => match detail.strip_prefix(db.message.as_str()) {
                Some(rest) if rest.is_empty() || rest.starts_with('\n') => {
                    format!("{}{rest}", db.message)
                }
                _ => format!("{}\n{detail}", db.message),
            },
            None => db.message.clone(),
        },
        None => error.to_string(),
    }
}

/// A failed Data Pump job in Kerno's words first, then the server's
/// ([`pump_error_text`]).
pub fn pump_failure_words(raw: &str, export: bool) -> String {
    let what = if export { "export" } else { "import" };
    let feature = raw
        .lines()
        .find_map(|line| line.split_once("ORA-00439: feature not enabled:"))
        .map(|(_, feature)| feature.trim().to_string());
    let first = if let Some(feature) = feature {
        format!(
            "This edition of Oracle does not have “{feature}” (Oracle Free and Standard \
             Edition have no Advanced Compression): choose “None” or “Objects only” for \
             compression."
        )
    } else if [
        "ORA-31641",
        "ORA-39087",
        "ORA-39070",
        "ORA-29283",
        "ORA-27038",
        "ORA-31640",
    ]
    .iter()
    .any(|code| raw.contains(code))
    {
        if export {
            "The server could not write the file in that directory: the directory needs its \
             folder on the server, you need WRITE on it (and READ to see the log), and a file \
             of that name must not be there (or tick “Replace a file of that name”)."
                .into()
        } else {
            "The server could not read the file in that directory: check its name, that it is \
             in the directory's folder on the server, and that you have READ and WRITE on the \
             directory (WRITE for the log)."
                .into()
        }
    } else if raw.contains("ORA-31631") || raw.contains("ORA-39161") || raw.contains("ORA-39166") {
        format!(
            "This user may not {what} that schema: another schema than your own needs the \
             role DATAPUMP_{}_FULL_DATABASE.",
            if export { "EXP" } else { "IMP" }
        )
    } else if raw.contains("ORA-31634") {
        "A Data Pump job of that name exists already: start again in a moment.".into()
    } else {
        format!("The {what} failed.")
    };
    format!("{first}\n\nThe server said: {}", raw.trim())
}

/// A finished job's status and words: completed without an error is done;
/// with errors, or stopped from elsewhere, it failed, its errors said.
pub fn pump_ended(
    outcome: &PumpOutcome,
    export: bool,
    done: &str,
) -> (crate::storage::HistoryStatus, String) {
    use crate::storage::HistoryStatus;
    let mut said = match (outcome.state.as_str(), outcome.errors.len()) {
        ("COMPLETED", 0) => return (HistoryStatus::Ok, with_unread(done.into(), outcome)),
        ("COMPLETED", count) => format!(
            "The {} completed with {count} error{}: {}",
            if export { "export" } else { "import" },
            if count == 1 { "" } else { "s" },
            outcome
                .errors
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ),
        (state, _) => format!(
            "The job ended {}, not completed{}",
            state.to_lowercase(),
            match outcome.errors.first() {
                Some(error) => format!(": {error}"),
                None => String::new(),
            }
        ),
    };
    said.push_str(" The job's log, above, says more.");
    (HistoryStatus::Error, with_unread(said, outcome))
}

fn with_unread(said: String, outcome: &PumpOutcome) -> String {
    match &outcome.log_unread {
        Some(why) => format!("{said}\nThe job's log could not be read back: {why}"),
        None => said,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Cursor;

    use super::super::{ClientFamily, ScriptOptions, extra_args, script_command};
    use super::*;
    use crate::config::{Engine, TlsConfig};

    const PASSWORD: &str = "hunter2&oracle-secret";

    fn params() -> ConnectParams {
        ConnectParams {
            engine: Engine::Oracle,
            host: "db.example.com".into(),
            port: 51521,
            tunnel: None,
            user: "kerno".into(),
            password: Some(Secret::new(PASSWORD)),
            database: Some("FREEPDB1".into()),
            file: None,
            tls: TlsConfig::default(),
            read_only: false,
            options: BTreeMap::new(),
            wallet_password: None,
        }
    }

    fn script() -> ScriptOptions {
        ScriptOptions::new(Engine::Oracle, "FREEPDB1", "/s/load.sql")
    }

    fn sqlplus(params: &ConnectParams, options: &ScriptOptions) -> Result<ToolCommand> {
        script_command(
            Path::new("/opt/oracle/instantclient_23_9/sqlplus"),
            params,
            options,
        )
    }

    /// Kerno's own lines and the script, as fed: each part's text.
    fn fed(command: &ToolCommand) -> Vec<String> {
        command
            .stdin_parts
            .iter()
            .map(|part| match part {
                StdinPart::Text(text) => format!("text:{text}"),
                StdinPart::Secret(text) => format!("secret:{}", text.expose()),
                StdinPart::Closing(text) => format!("closing:{text}"),
                StdinPart::AwaitLine(line) => format!("await:{line}"),
                StdinPart::File {
                    path,
                    range,
                    counted,
                } => {
                    format!("file:{}:{}..:{counted}", path.display(), range.start)
                }
            })
            .collect()
    }

    /// D-177: the whole command, the password only in the one secret part
    /// of the standard input (never an argument, the environment, the
    /// command shown or a `Debug` output), `SET DEFINE OFF` before it, the
    /// file after, Kerno's closing lines last and not required. Mutations
    /// seen failing: `-R 3` left out; the CONNECT line made a `Text` part.
    #[test]
    fn sqlplus_logs_in_on_its_input_and_the_password_is_nowhere_else() {
        let command = sqlplus(&params(), &script()).unwrap();
        assert_eq!(command.args, ["-S", "-R", "3", "/nolog"]);
        assert_eq!(
            command.env,
            [(
                "NLS_LANG".to_string(),
                "AMERICAN_AMERICA.AL32UTF8".to_string()
            )]
        );
        assert!(command.password.is_none() && command.stdin.is_none());
        assert_eq!(command.files, [PathBuf::from("/s/load.sql")]);
        let descriptor = "(DESCRIPTION=(RETRY_DELAY=0)(CONNECT_TIMEOUT=15)\
                          (TRANSPORT_CONNECT_TIMEOUT=15)(ADDRESS=(PROTOCOL=TCP)\
                          (HOST=db.example.com)(PORT=51521))(CONNECT_DATA=\
                          (SERVICE_NAME=FREEPDB1)))";
        let mark = match &command.stdin_parts[5] {
            StdinPart::AwaitLine(mark) => mark.clone(),
            part => panic!("{part:?}"),
        };
        assert_eq!(
            fed(&command),
            [
                "text:SET DEFINE OFF\nSET CMDSEP OFF\nSET EXITCOMMIT OFF\nWHENEVER SQLERROR \
                 EXIT FAILURE ROLLBACK\nWHENEVER OSERROR EXIT FAILURE ROLLBACK\n"
                    .to_string(),
                format!("secret:CONNECT kerno/\"{PASSWORD}\"@\"{descriptor}\"\n"),
                format!("text:{}", lines(AFTER_LOGIN)),
                "file:/s/load.sql:0..:true".into(),
                format!("closing:\n.\nPROMPT {mark}\n"),
                format!("await:{mark}"),
                "closing:EXIT SUCCESS COMMIT\n".into(),
            ]
        );
        let shown = command.display();
        assert_eq!(
            shown,
            "NLS_LANG=AMERICAN_AMERICA.AL32UTF8 /opt/oracle/instantclient_23_9/sqlplus -S -R 3 \
             /nolog < /s/load.sql (after Kerno's own lines)"
        );
        for text in [shown, format!("{command:?}")] {
            assert!(!text.contains(PASSWORD), "{text}");
        }
        assert!(command.args.iter().all(|arg| !arg.contains(PASSWORD)));
        assert!(
            command
                .env
                .iter()
                .all(|(_, value)| !value.contains(PASSWORD))
        );
        let check = command.script_check.as_ref().unwrap();
        assert_eq!(
            (
                check.tool,
                check.client_commands,
                check.stops,
                check.substitution
            ),
            (Tool::Sqlplus, true, true, false)
        );
        assert!(
            command.watch.unwrap()("SP2-0042: unknown command").is_some(),
            "the strict watch"
        );
        // What the dialog shows of the login.
        let login = shown_login(&params(), &SqlplusScript::default());
        assert!(login.iter().all(|line| !line.contains(PASSWORD)));
        assert!(login[5].starts_with("CONNECT kerno/\"•••\"@"), "{login:?}");
        assert_eq!(login[6..6 + AFTER_LOGIN.len()], *AFTER_LOGIN);
    }

    /// D-187: the line that opens the closing `EXIT SUCCESS COMMIT` is
    /// new at each run, with 128 random bits a script cannot know: one
    /// that prints the fixed mark itself (`PROMPT KERNO-END-OF-SCRIPT`) no
    /// longer opens it (the server test
    /// `a_script_that_prints_the_end_mark_commits_nothing` shows what that
    /// committed). Mutation: `end_mark` giving `END_MARK` (the same mark
    /// twice, and the fixed one).
    #[test]
    fn each_run_ends_on_a_mark_of_its_own() {
        let mark = |command: &ToolCommand| {
            let awaited = command.stdin_parts.iter().find_map(|part| match part {
                StdinPart::AwaitLine(line) => Some(line.clone()),
                _ => None,
            });
            awaited.expect("an awaited line")
        };
        let (one, two) = (
            sqlplus(&params(), &script()).unwrap(),
            sqlplus(&params(), &script()).unwrap(),
        );
        let (first, second) = (mark(&one), mark(&two));
        assert_ne!(first, second);
        for mark in [&first, &second] {
            let random = mark
                .strip_prefix("KERNO-END-OF-SCRIPT-")
                .unwrap_or_else(|| panic!("{mark}"));
            assert_eq!(random.len(), 32, "{mark}");
            assert!(random.chars().all(|c| c.is_ascii_hexdigit()), "{mark}");
        }
        // What sqlplus is asked to print is the line awaited.
        assert!(
            one.stdin_parts
                .contains(&StdinPart::Closing(format!("\n.\nPROMPT {first}\n")))
        );
    }

    /// D-185: after the login every setting the scan reads the script by is
    /// set again to the value it assumes, since the site profile runs again
    /// there and may have changed it; before it, `CMDSEP` too (a `;` of the
    /// password). Mutation: an option of `SET_REFUSED` left out of
    /// `AFTER_LOGIN` (this test names it).
    #[test]
    fn every_setting_the_scan_relies_on_is_set_again_after_the_login() {
        for (short, full, _) in SET_REFUSED {
            if matches!(*full, "INSTANCE") {
                // Where a later CONNECT goes: CONNECT is refused anyway.
                continue;
            }
            // `SCAN` is DEFINE's old name: `SET DEFINE OFF` sets it.
            let wanted = if *full == "SCAN" { "DEFINE" } else { full };
            assert!(
                AFTER_LOGIN
                    .iter()
                    .any(|line| line.starts_with(&format!("SET {wanted} "))),
                "{full} ({short}) is not set again after the login"
            );
        }
        for line in ["SET DEFINE OFF", "SET CMDSEP OFF"] {
            assert!(BEFORE_LOGIN.contains(&line), "{line}");
        }
    }

    /// Each option's part: a role after the descriptor, substitution and
    /// going on after an error after the login, client commands without the
    /// restricted mode, another character set, a UTF-8 file's mark skipped.
    #[test]
    fn sqlplus_s_options_each_change_their_own_part() {
        let mut connection = params();
        connection.options.insert("role".into(), "SysDba".into());
        let mut options = script();
        options.substitution = true;
        options.go_on_error = true;
        options.allow_client_commands = true;
        options.charset = Some("we8mswin1252".into());
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"\xEF\xBB\xBFselect 1 from dual;\n").unwrap();
        options.input = file.path().to_path_buf();
        let command = sqlplus(&connection, &options).unwrap();
        assert_eq!(command.args, ["-S", "/nolog"]);
        assert_eq!(command.env[0].1, "AMERICAN_AMERICA.WE8MSWIN1252");
        let parts = fed(&command);
        assert!(parts[1].ends_with("\" AS SYSDBA\n"), "{parts:?}");
        // After Kerno's settings, which would undo them.
        assert_eq!(
            parts[2],
            format!(
                "text:{}WHENEVER SQLERROR CONTINUE NONE\nWHENEVER OSERROR CONTINUE NONE\nSET \
                 DEFINE ON\n",
                lines(AFTER_LOGIN)
            )
        );
        assert!(
            parts[3].ends_with(":3..:true"),
            "the mark is skipped: {parts:?}"
        );
        let check = command.script_check.as_ref().unwrap();
        assert!(!check.client_commands && check.substitution);
        assert!(
            command.watch.unwrap()("SP2-0042: unknown command").is_none(),
            "questions only"
        );
    }

    /// Every value Kerno writes on sqlplus's input before the script (user,
    /// password, host, service, SID, wallet folder) with each character that
    /// could change how sqlplus reads the line (the review of e5aedb3): a
    /// line break or carriage return, a lone `/`, `;`, a `-` ending the
    /// line, `&`, a double or single quote, a space. Each is refused in
    /// words, or lands inside the CONNECT line's double quotes, which stays
    /// one line with its quotes paired and ending on `")` (no `-` or `/`
    /// last). `&` and `;` are inert there: `SET DEFINE OFF` comes first
    /// and sqlplus has no command separator by default (a password holding
    /// both logs in, `sqlplus_logs_in_with_a_password_full_of_syntax`).
    /// Mutations: `plain` without its whitespace check (the host's line
    /// break splits the line), `connect_password` without its control
    /// check.
    #[test]
    fn no_value_in_the_login_line_changes_how_sqlplus_reads_it() {
        let hostile = [
            "\n", "\r", "/", "\n/\n", ";", "-", "a-\n", "&x", "\"", "'", " ",
        ];
        let wallet_root = tempfile::tempdir().unwrap();
        let check = |field: &str, value: &str, params: ConnectParams| {
            let command = match sqlplus(&params, &script()) {
                Err(error) => {
                    let words = error.to_string();
                    assert!(
                        [
                            "holds a character",
                            "control character",
                            "double quote",
                            "holds “"
                        ]
                        .iter()
                        .any(|part| words.contains(part)),
                        "{field} {value:?}: {words}"
                    );
                    return;
                }
                Ok(command) => command,
            };
            let Some(StdinPart::Secret(line)) = command
                .stdin_parts
                .iter()
                .find(|part| matches!(part, StdinPart::Secret(_)))
            else {
                panic!("no login line")
            };
            let line = line.expose().strip_suffix('\n').unwrap();
            assert!(
                !line.contains(['\n', '\r'])
                    && line.starts_with("CONNECT ")
                    && line.ends_with(")\"")
                    && line.matches('"').count() % 2 == 0,
                "{field} {value:?}: {line:?}"
            );
            // The quotes pair as sqlplus reads them: user (if quoted),
            // password, descriptor.
            let quotes = if params.user.starts_with('"') { 6 } else { 4 };
            assert_eq!(
                line.matches('"').count(),
                quotes,
                "{field} {value:?}: {line:?}"
            );
        };
        for value in hostile {
            let mut p = params();
            p.user = format!("kerno{value}");
            check("user", value, p);
            let mut p = params();
            p.user = format!("\"Mixed{value}Case\"");
            check("quoted user", value, p);
            let mut p = params();
            p.password = Some(Secret::new(format!("pw{value}")));
            check("password", value, p);
            let mut p = params();
            p.host = format!("db{value}");
            check("host", value, p);
            let mut p = params();
            p.database = Some(format!("FREEPDB1{value}"));
            check("service", value, p);
            let mut p = params();
            p.options.insert("sid".into(), format!("FREE{value}"));
            check("sid", value, p);
            let folder = wallet_root.path().join(format!("w{value}x"));
            if std::fs::create_dir_all(&folder).is_ok() {
                std::fs::write(folder.join("cwallet.sso"), b"").unwrap();
                let mut p = params();
                p.tls.mode = TlsMode::VerifyFull;
                p.options
                    .insert(WALLET_OPTION.into(), folder.display().to_string());
                check("wallet", value, p);
            }
        }
    }

    /// What sqlplus cannot be given is refused before it starts, in words.
    #[test]
    fn what_sqlplus_cannot_take_is_refused() {
        let refused = |connection: &ConnectParams, options: &ScriptOptions| {
            sqlplus(connection, options).unwrap_err().to_string()
        };
        let mut options = script();
        options.charset = Some("JA16SJIS".into());
        assert!(refused(&params(), &options).contains("not a character set"));
        let mut connection = params();
        connection.password = Some(Secret::new("a\"b"));
        assert!(refused(&connection, &script()).contains("double quote"));
        connection.password = Some(Secret::new("a\nHOST rm"));
        assert!(refused(&connection, &script()).contains("control character"));
        connection.password = None;
        assert!(matches!(
            sqlplus(&connection, &script()),
            Err(Error::PasswordRequired)
        ));
        let mut connection = params();
        connection.user = "scott/tiger@other".into();
        assert!(refused(&connection, &script()).contains("CONNECT command"));
        connection.user = "\"Mixed Case\"".into();
        assert!(
            sqlplus(&connection, &script()).is_ok(),
            "a quoted user is taken"
        );
        // No extra argument at all.
        assert!(extra_args("-L", ClientFamily::Oracle).is_err());
        assert!(extra_args("", ClientFamily::Oracle).unwrap().is_empty());
        // Another engine's options, and sqlplus's on another engine.
        let mut options = script();
        options.disable_foreign_keys = true;
        assert!(refused(&params(), &options).contains("disable_foreign_keys"));
        let mut postgres = params();
        postgres.engine = Engine::Postgres;
        let mut options = ScriptOptions::new(Engine::Postgres, "shop", "/s/load.sql");
        options.substitution = true;
        let error = script_command(Path::new("/usr/bin/psql"), &postgres, &options).unwrap_err();
        assert!(error.to_string().contains("\"substitution\""), "{error}");
    }

    /// TCPS: sqlplus needs an auto-login wallet in the connection's wallet
    /// folder, named in the descriptor with the host check; without one, a
    /// tunnel, or certificate files, it is refused in words.
    #[test]
    fn tcps_needs_an_auto_login_wallet() {
        let folder = tempfile::tempdir().unwrap();
        let mut connection = params();
        connection.tls.mode = TlsMode::VerifyFull;
        connection.port = 52484;
        let error = sqlplus(&connection, &script()).unwrap_err().to_string();
        assert!(error.contains("cwallet.sso"), "{error}");
        connection
            .options
            .insert(WALLET_OPTION.into(), folder.path().display().to_string());
        let error = sqlplus(&connection, &script()).unwrap_err().to_string();
        assert!(error.contains("holds no cwallet.sso"), "{error}");
        std::fs::write(folder.path().join("cwallet.sso"), b"x").unwrap();
        let command = sqlplus(&connection, &script()).unwrap();
        let login = &fed(&command)[1];
        assert!(login.contains("(PROTOCOL=TCPS)"), "{login}");
        assert!(
            login.contains(&format!(
                "(SECURITY=(MY_WALLET_DIRECTORY={})(SSL_SERVER_DN_MATCH=YES)))\"",
                folder.path().display()
            )),
            "{login}"
        );
        connection.tls.cert_file = Some("/c/client.pem".into());
        assert!(sqlplus(&connection, &script()).is_err());
    }

    /// D-185: a wallet folder on another computer is refused before its
    /// `cwallet.sso` is looked for (Windows only: a share's path logs in
    /// with the user's account). Mutation: the check left out (then "holds
    /// no cwallet.sso", after the share was looked at).
    #[cfg(windows)]
    #[test]
    fn a_wallet_folder_on_a_share_is_not_looked_at() {
        let mut connection = params();
        connection.tls.mode = TlsMode::VerifyFull;
        connection
            .options
            .insert(WALLET_OPTION.into(), r"\\host\share\wallet".into());
        let error = sqlplus(&connection, &script()).unwrap_err().to_string();
        assert!(error.contains("not a file of this computer"), "{error}");
    }

    /// Through an SSH tunnel the descriptor names a mark that `run`
    /// replaces with the tunnel's local port, in the secret part only (the
    /// tunnel itself is not built here: it needs an SSH server).
    #[test]
    fn a_tunnel_s_port_is_a_mark_in_the_login() {
        let descriptor = write_descriptor(&params(), "127.0.0.1", TUNNEL_PORT_MARK, "").unwrap();
        assert!(descriptor.contains(&format!("(HOST=127.0.0.1)(PORT={TUNNEL_PORT_MARK})")));
    }

    /// Each tool's version line; `sql` that is not SQLcl has none.
    #[test]
    fn each_oracle_tool_s_version_is_read() {
        let read = |tool, text: &str| parse_version(tool, text).map(|v| (v.text, v.number));
        assert_eq!(
            read(
                Tool::Sqlplus,
                "\nSQL*Plus: Release 23.26.4.0.0 - Production\nVersion 23.26.4.0.0\n"
            ),
            Some(("sqlplus 23.26.4.0.0".into(), (23, 26, 4)))
        );
        assert_eq!(
            read(
                Tool::Sqlcl,
                "SQLcl: Release 24.3.2.0 Production Build: 24.3.2.330.1718\n"
            ),
            Some(("SQLcl 24.3.2.0".into(), (24, 3, 2)))
        );
        assert_eq!(
            read(
                Tool::Expdp,
                "\nExport: Release 23.26.4.0.0 - Production on Mon Dec 7 20:01:02 2026\n\
                 Version 23.26.4.0.0\n\nCopyright (c) 1982, 2025, Oracle.\n"
            ),
            Some(("expdp 23.26.4.0.0".into(), (23, 26, 4)))
        );
        assert_eq!(
            read(
                Tool::Impdp,
                "Import: Release 19.0.0.0.0 - Production on …\n"
            ),
            Some(("impdp 19.0.0.0.0".into(), (19, 0, 0)))
        );
        assert_eq!(read(Tool::Sqlcl, "usage: sql [options]\n"), None);
        assert_eq!(
            read(Tool::Expdp, "LRM-00101: unknown parameter name 'V'\n"),
            None
        );
        assert_eq!(version_args(Tool::Expdp), ["help=y"]);
        assert_eq!(version_args(Tool::Sqlplus), ["-V"]);
    }

    /// Instant Client in `/opt/oracle`, its Linux package, SQLcl's cask:
    /// each folder an install with its tools and version; a `sql` outside
    /// SQLcl's layout is not taken for SQLcl, nor asked for its version.
    #[cfg(unix)]
    #[test]
    fn oracle_s_clients_are_found_in_their_folders() {
        use super::super::{ClientRoots, ClientSource, ClientWanted, client_for, detect_clients};
        use std::os::unix::fs::PermissionsExt;
        let fake = |dir: &Path, name: &str, output: &str| {
            std::fs::create_dir_all(dir).unwrap();
            let path = dir.join(name);
            std::fs::write(
                &path,
                format!("#!/bin/sh\necho \"$@\" > \"$0.args\"\ncat <<'END'\n{output}END\n"),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let instant = root.join("opt/oracle/instantclient_23_9");
        let sqlplus = fake(
            &instant,
            "sqlplus",
            "\nSQL*Plus: Release 23.9.0.25.07 - Production\n",
        );
        fake(
            &instant,
            "expdp",
            "\nExport: Release 23.9.0.25.07 - Production on x\n",
        );
        let package = root.join("usr/lib/oracle/21/client64/bin");
        fake(
            &package,
            "sqlplus",
            "SQL*Plus: Release 21.18.0.0.0 - Production\n",
        );
        let cask = root.join("cask/sqlcl/24.3.2/sqlcl");
        fake(
            &cask.join("bin"),
            "sql",
            "SQLcl: Release 24.3.2.0 Production\n",
        );
        std::fs::create_dir_all(cask.join("lib")).unwrap();
        std::fs::write(cask.join("lib/dbtools-sqlcl.jar"), b"").unwrap();
        // Another program called `sql`, with no SQLcl beside it.
        let other = fake(
            &root.join("bin"),
            "sql",
            "SQLcl: Release 99.0.0.0 Production\n",
        );
        let found = detect_clients(&ClientRoots {
            oracle: vec![
                root.join("opt/oracle"),
                root.join("usr/lib/oracle"),
                root.join("cask/sqlcl"),
            ],
            fallbacks: vec![root.join("bin")],
            ..ClientRoots::default()
        });
        let labels: Vec<String> = found
            .iter()
            .filter(|install| install.family == ClientFamily::Oracle)
            .map(|install| install.label())
            .collect();
        assert_eq!(
            labels,
            [
                "SQLcl 24.3.2.0 · Oracle folder",
                "sqlplus 23.9.0.25.07 + expdp · Oracle folder",
                "sqlplus 21.18.0.0.0 · Oracle folder",
            ]
        );
        assert!(
            found
                .iter()
                .all(|install| install.source != ClientSource::Path)
        );
        assert!(
            !other.with_file_name("sql.args").exists(),
            "the other `sql` was not run"
        );
        let asked = std::fs::read_to_string(sqlplus.with_file_name("sqlplus.args")).unwrap();
        assert_eq!(asked.trim(), "-V");
        // A script needs sqlplus: SQLcl's folder is no choice for it.
        let pick = client_for(
            &found,
            &ClientWanted {
                engine: Engine::Oracle,
                connection_dir: Some(&cask.join("bin")),
                default_dir: None,
                tool: Some(Tool::Sqlplus),
                server: Some((23, 26, 0)),
            },
        );
        assert!(pick.is_ok_and(|pick| pick.install.path(Tool::Sqlplus).is_some()));
    }

    /// What sqlplus prints that ends the run: a question, a line it could
    /// not run, a unit created with errors (unless the run goes on).
    #[test]
    fn the_run_ends_on_a_question_or_a_line_sqlplus_could_not_run() {
        assert!(
            watch_strict("Enter value for name: ")
                .unwrap()
                .contains("“&name”")
        );
        assert!(watch_prompts("Enter value for name: ").is_some());
        let unknown = watch_strict("SP2-0042: unknown command \"x\" - rest of line ignored.");
        assert!(unknown.unwrap().contains("SP2-0042"));
        assert!(watch_prompts("SP2-0042: unknown command").is_none());
        let warned = watch_strict("Warning: Procedure created with compilation errors.");
        assert!(warned.unwrap().contains("compilation errors"));
        assert!(watch_strict("PL/SQL procedure successfully completed.").is_none());
        assert!(watch_strict("ORA-00942: table or view does not exist").is_none());
    }

    fn scanned(text: &str, commands: bool, substitution: bool) -> ScriptFindings {
        scan(
            Cursor::new(text.as_bytes().to_vec()),
            Path::new("/s/x.sql"),
            commands,
            true,
            substitution,
            4998,
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    fn client(text: &str) -> Option<String> {
        scanned(text, true, false)
            .command
            .map(|found| found.command)
    }

    fn never(text: &str, substitution: bool) -> Option<(u64, String)> {
        scanned(text, true, substitution)
            .never
            .map(|found| (found.line, found.command))
    }

    /// The client commands sqlplus would run on this computer, as sqlplus
    /// reads the lines (each case checked on SQL*Plus 23.26.4): at the
    /// command level, by any abbreviation, after a no-break space, and
    /// `#` first inside a statement; not inside a statement or a block.
    #[test]
    fn the_scan_finds_client_commands_where_sqlplus_runs_them() {
        for text in [
            "host ls\n",
            "HO ls\n",
            "\u{a0}host ls\n",
            "@other.sql\n",
            "@@other.sql\n",
            "!ls\n",
            "$dir\n",
            "spo out.txt\n",
            "start other\n",
            "sav x.sql\n",
            "get x.sql\n",
            "ed\n",
            "select 1\n#host ls\nfrom dual;\n",
            "prompt a\r host ls\n",
            "select 1 from dual;\nhost ls\n",
            "begin\n  null;\nend;\n/\nhost ls\n",
            // D-185: restricted by `-R 3` too; PING reaches any host.
            "ping db.example.net:1521/x\n",
            "PING\n",
            "oerr ora 942\n",
        ] {
            assert!(client(text).is_some(), "{text:?}");
        }
        for text in [
            "select 1\nhost ls\n;\n",
            "begin\nhost := 1;\nend;\n/\n",
            "create or replace procedure p is\nbegin\n  null;\nexit;\nend;\n/\n",
            "declare\n  n number := 0;\nbegin\n  loop\n    n := n + 1;\nexit when n > 2;\n  end loop;\nend;\n/\n",
            "-- host ls\n",
            "rem host ls\n",
            "prompt host ls\n",
        ] {
            assert_eq!(client(text), None, "{text:?}");
        }
        // Allowed, the opt-in never sees them.
        assert!(scanned("host ls\n", false, false).command.is_none());
    }

    /// Refused whatever the opt-in: logging in again, asking for input,
    /// a WHENEVER that hides an error, a SET that changes the syntax, a
    /// statement left open, a `;` with a comment after it.
    #[test]
    fn the_scan_refuses_what_never_runs() {
        for text in [
            "connect system/x\n",
            "conn x\n",
            "disc\n",
            "accept x prompt 'x?'\n",
            "pause\n",
            "password\n",
            "shutdown immediate\n",
            "whenever sqlerror continue\n",
            "whenever sqlerror exit\n",
            "whenever sqlerror exit sql.sqlcode\n",
            "whenever oserror exit 256\n",
            "set define on\n",
            "set def &\n",
            "set sqlblanklines on\n",
            "set sqlterminator !\n",
            "set cmdsep on\n",
            "select 1 from dual\n",
            "begin\n  null;\nend;\n",
            "select 3 from dual; -- note\nprompt P1\n",
        ] {
            assert!(never(text, false).is_some(), "{text:?}");
        }
        for text in [
            "whenever sqlerror exit failure rollback\n",
            "WHENEVER OSERROR EXIT 3\n",
            "set define off\n",
            "set scan off\n",
            "set serveroutput on\n",
            "select 1 from dual;\n",
            "select 1 from dual\n/\n",
            "begin\n  null;\nend;\n/\n",
            "select 4 from dual /* x */ ;\n",
            "select 1 from dual;\r\n",
        ] {
            assert_eq!(never(text, false), None, "{text:?}");
        }
        assert_eq!(
            never("prompt a\nselect 1\nfrom dual\n", false).unwrap().0,
            2
        );
        let found = Finding {
            line: 3,
            command: "conn x\u{0}logs in again".into(),
        };
        assert_eq!(
            never_text(Path::new("/s/x.sql"), &found),
            "/s/x.sql, line 3: “conn x” logs in again. Kerno does not run it, even with client \
             commands allowed. Change the script and run it again."
        );
    }

    /// The review of D-177 (sqlcmd ran commands glued to their argument,
    /// K88): each form below checked against SQL*Plus 23.26.4 in
    /// `kerno-oracle`, which ran every client command of the first list
    /// (and `-R 3` refused each). What a line at the command level may begin
    /// with is a list: a command Kerno knows, a statement, a block, a
    /// comment. Mutations: `first_word` splitting at spaces only
    /// (`HO/bin/echo` missed), the `SET` words split at spaces only
    /// (`SET DEF"ON"` let through), a continued line's next line read as a
    /// statement (`CONNECT` after `PROMPT a -` and `SELECT` missed), the
    /// list of line starts left out (`FOO bar` let through).
    #[test]
    fn glued_and_continued_commands_are_read_as_sqlplus_reads_them() {
        for text in [
            "HO/bin/echo x\n",
            "ho\"echo\" x\n",
            "!echo x\n",
            "@/tmp/x.sql\n",
            "@\"/tmp/x.sql\"\n",
            "@@x.sql\n",
            "STA/tmp/x.sql\n",
            "SPO/tmp/x.txt\n",
            "\t \tHOST echo x\n",
            "HO-\nST echo x\n",
            "STORE SET x.sql\n",
            "SAV x.sql\n",
            "GET x.sql\n",
            "ED\n",
            // The line after `PROMPT a -` and its rest is a command.
            "PROMPT a -\nSELECT\nHOST echo x\n",
        ] {
            assert!(client(text).is_some(), "{text:?}");
        }
        for text in [
            "SET DEF\"ON\"\n",
            "set def'on'\n",
            "SET SQLT'!'\n",
            "SET SQLPRE '%'\n",
            "SET CMDS ON\n",
            "set exitcommit on\n",
            "set pause on\n",
            "set sqlcase upper\n",
            "PROMPT a -\nSELECT\nCONNECT x/y\n",
            "FOO bar\n",
            "HOecho x\n",
        ] {
            assert!(never(text, false).is_some(), "{text:?}");
        }
        // With substitution, a value inside a line's first word.
        assert!(never("define x = 'OST ls'\nH&x\n", true).is_some());
        // Lines sqlplus does not read as commands: a comment's, a REM's
        // continued, a statement's after a substitution.
        for (text, substitution) in [
            (
                "/* first line\nThis script loads it.\n*/\nselect 1 from dual;\n",
                false,
            ),
            ("REM note -\nmore of the note\n", false),
            ("COLUMN n FORMAT 999 -\nHEADING 'N'\n", false),
            ("define x = 1\nselect &x\nfrom dual\nwhere 1 = 1;\n", true),
            ("set pause off\nset sqlcase mixed\nset define off\n", false),
            ("(select 1 from dual);\n", false),
        ] {
            assert_eq!(never(text, substitution), None, "{text:?}");
        }
        // A HOST line inside a comment never runs (checked): not reported.
        assert_eq!(client("/* a\nHOST echo x\n*/\n"), None);
    }

    /// Comments and joined lines as SQL*Plus 23.26.4 reads them (the review
    /// of 3fac8fb, each case run in `kerno-oracle`): what follows `*/` on a
    /// line is a line of its own (`*/ HOST …` and `/* x */ HOST …` run);
    /// `/*x` and `/*+ hint` open a comment as `/* ` does; a line continued
    /// by `-` is never a comment's start (`PROMPT a -` then `/* x`: the next
    /// line runs). Inside a statement or a block a `;` or `/` in a comment
    /// still ends it, and a `;` in a string too: the scan ends it there as
    /// well. Mutations: the text after `*/` not read (the first list passes
    /// unseen), a continued line opening a comment.
    #[test]
    fn what_follows_a_comment_is_read_as_sqlplus_reads_it() {
        for text in [
            "/* a\n*/ HOST echo x\n",
            "/* a\n*/HOST echo x\n",
            "/* x */ HOST echo x\n",
            "/*x*/HOST echo x\n",
            "/* a\n*/ /* b */ HOST echo x\n",
            "PROMPT a -\n/* x\nHOST echo x\n*/\n",
            // Ended inside its comment or string, then HOST at command level.
            "select 1\n/* x;\nHOST echo x\n*/\nfrom dual;\n",
            "begin\n/*\n/\nHOST echo x\n*/\nnull;\nend;\n/\n",
            "select 'a;\nHOST echo x\n' from dual;\n",
            "PROMPT /* a\nHOST echo x\n",
            "-- note -\nHOST echo x\n",
            // sqlplus takes this line into the remark; read as a command,
            // a refusal at worst.
            "REMARK note -\nHOST echo x\n",
        ] {
            assert!(client(text).is_some(), "{text:?}");
        }
        for text in [
            "/*x\nHOST echo x\n*/\n",
            "/*+ hint\nHOST echo x\n*/\n",
            "/* a\n*/ /* b\nHOST echo x\n*/\n",
            "/* a\n*/ select 1\nfrom dual;\n",
            "/* a */ select 1 from dual;\n",
        ] {
            assert_eq!(client(text), None, "{text:?}");
            assert_eq!(never(text, false), None, "{text:?}");
        }
        // After `*/`, the allow-list as on any line.
        assert!(never("/* a\n*/ FOO bar\n", false).is_some());
    }

    /// With substitution on, every `&name` needs a DEFINE before it, and a
    /// value never begins a line; off, `&` is a character.
    #[test]
    fn substitution_needs_a_define_before_each_use() {
        assert!(never("select '&x' from dual;\n", true).is_some());
        assert_eq!(never("select '&x' from dual;\n", false), None);
        assert_eq!(never("define x = 1\nselect &x from dual;\n", true), None);
        assert_eq!(never("def x=1;\nselect &&x from dual;\n", true), None);
        assert!(never("define x = 1\nundefine x\nselect &x from dual;\n", true).is_some());
        assert!(never("define x = 'host ls'\n&x\n", true).is_some());
        // A value may end the statement: the next line is read as a command.
        let found = scanned("define x = 1\nselect &x\nhost ls\n;\n", true, true);
        assert!(found.command.is_some());
    }

    /// An EXIT before the end stops the run with lines left (K85); one at
    /// the end is the script's own end.
    #[test]
    fn an_exit_before_the_end_is_a_stop() {
        let found = scanned("prompt a\nexit\nprompt b\n", true, false);
        let stop = found.stop.unwrap();
        assert_eq!((stop.line, stop.lines_after), (2, 1));
        assert!(scanned("prompt a\nexit;\n\n", true, false).stop.is_none());
    }

    /// A UTF-16 file and a NUL byte are refused.
    #[test]
    fn a_file_the_scan_cannot_read_as_sqlplus_does_is_refused() {
        let read = |bytes: &[u8]| {
            scan(
                Cursor::new(bytes.to_vec()),
                Path::new("/s/x.sql"),
                true,
                true,
                false,
                4998,
                &AtomicBool::new(false),
            )
        };
        assert!(read(b"\xFF\xFEs\0e\0").is_err());
        assert!(read(b"select\0 1;\n").is_err());
    }

    /// D-185: a line longer than sqlplus reads is ignored by it whole, so a
    /// statement it opens never opens there, and the next line runs as a
    /// command where the scan read the statement's text (checked against
    /// SQL*Plus 23.26.4 by the server test). Refused, in every mode; bytes
    /// counted. Mutation: the length check left out (the `HOST` is not
    /// found).
    #[test]
    fn a_line_sqlplus_ignores_is_refused() {
        let refused = |text: &str| {
            scanned(text, true, false)
                .never
                .is_some_and(|found| found.command.contains("longer than sqlplus reads"))
        };
        assert!(refused(&format!(
            "SELECT '{}' FROM dual\nHOST echo x\n;\n",
            "a".repeat(5000)
        )));
        assert!(refused(&format!(
            "/* {}\nHOST echo x\n*/\n",
            "b".repeat(5000)
        )));
        // Bytes: 2,500 two-byte letters are 5,000 bytes.
        assert!(refused(&format!("PROMPT {}\n", "é".repeat(2500))));
        // 4,998 bytes are read whole (checked); 4,999 are not.
        assert!(!refused(&format!("REM {}\n", "b".repeat(4994))));
        assert!(refused(&format!("REM {}\n", "b".repeat(4995))));
        let version = |number| ToolVersion {
            text: String::new(),
            number,
            mariadb: false,
            go: false,
        };
        assert_eq!(longest_line(Some(&version((23, 26, 4)))), 4998);
        assert_eq!(longest_line(Some(&version((12, 2, 0)))), 4998);
        assert_eq!(longest_line(Some(&version((12, 1, 0)))), 2498);
        assert_eq!(longest_line(None), 2498);
    }

    /// D-185: a job left running is stopped by its own statement; one left
    /// before it started (UNDEFINED, which ATTACH does not find) is its
    /// master table, dropped. Mutation: one sentence for every state (the
    /// ATTACH that fails on UNDEFINED).
    #[test]
    fn what_a_lost_job_left_is_said_by_its_state() {
        let running = left_words("KERNO_EXP_1", "EXECUTING");
        assert!(
            running.contains("still on the server (executing)"),
            "{running}"
        );
        assert!(running.contains(&stop_sql("KERNO_EXP_1")), "{running}");
        let defining = left_words("KERNO_EXP_1", "DEFINING");
        assert!(defining.contains("never started"), "{defining}");
        assert!(defining.contains(&stop_sql("KERNO_EXP_1")), "{defining}");
        for state in ["UNDEFINED", "NOT RUNNING", ""] {
            let left = left_words("KERNO_EXP_1", state);
            assert!(left.contains("DROP TABLE KERNO_EXP_1 PURGE"), "{left}");
            assert!(!left.contains("ATTACH"), "{left}");
        }
    }

    fn export() -> DataPumpExport {
        DataPumpExport {
            schema: "SHOP".into(),
            directory: "KERNO_TEST_DIR".into(),
            file: "shop.dmp".into(),
            ..DataPumpExport::default()
        }
    }

    /// The export's block: the job opened with its mode and version, the
    /// file and its log, the schema, the content, the compression; the job
    /// removed when its definition fails; followed to its end.
    #[test]
    fn the_export_block_names_every_choice() {
        let block = export_block(&export(), "KERNO_EXP_1").unwrap();
        for part in [
            "h := SYS.DBMS_DATAPUMP.OPEN(operation => 'EXPORT', job_mode => 'SCHEMA', version => \
             'COMPATIBLE', job_name => 'KERNO_EXP_1');",
            "SYS.DBMS_DATAPUMP.ADD_FILE(h, 'shop.dmp', 'KERNO_TEST_DIR', reusefile => 0);",
            "SYS.DBMS_DATAPUMP.ADD_FILE(h, 'shop.log', 'KERNO_TEST_DIR', filetype => \
             SYS.DBMS_DATAPUMP.KU$_FILE_TYPE_LOG_FILE, reusefile => 1);",
            "SYS.DBMS_DATAPUMP.METADATA_FILTER(h, 'SCHEMA_LIST', '''SHOP''');",
            "SYS.DBMS_DATAPUMP.SET_PARAMETER(h, 'COMPRESSION', 'METADATA_ONLY');",
            "SYS.DBMS_DATAPUMP.START_JOB(h);",
            "BEGIN SYS.DBMS_DATAPUMP.STOP_JOB(h, 1, 0); EXCEPTION WHEN OTHERS THEN NULL; END;",
            "SYS.DBMS_OUTPUT.PUT_LINE('KERNO-STATE ' || state);",
        ] {
            assert!(block.contains(part), "{part}\n{block}");
        }
        assert!(!block.contains("INCLUDE_ROWS") && !block.contains("NAME_LIST"));
        assert!(
            block.find("'shop.log'") < block.find("'shop.dmp'"),
            "the log first"
        );
        let mut tables = export();
        tables.tables = vec!["CUSTOMERS".into(), "ORDERS".into()];
        tables.content = PumpContent::MetadataOnly;
        tables.compression = PumpCompression::All;
        tables.reuse_file = true;
        tables.version = "19".into();
        let block = export_block(&tables, "KERNO_EXP_2").unwrap();
        for part in [
            "job_mode => 'TABLE', version => '19'",
            "METADATA_FILTER(h, 'NAME_LIST', '''CUSTOMERS'',''ORDERS''');",
            "DATA_FILTER(h, 'INCLUDE_ROWS', 0);",
            "'COMPRESSION', 'ALL'",
            "reusefile => 1);",
        ] {
            assert!(block.contains(part), "{part}\n{block}");
        }
        tables.content = PumpContent::DataOnly;
        let block = export_block(&tables, "KERNO_EXP_3").unwrap();
        assert!(block.contains("SET_PARAMETER(h, 'INCLUDE_METADATA', 0);"));
    }

    /// The import's block: remapped into another schema with new type
    /// identifiers, never a user or its rights, the table action named.
    #[test]
    fn the_import_block_remaps_and_never_touches_users() {
        let options = DataPumpImport {
            schema: "SHOP".into(),
            target_schema: "KERNO_TEST_DP".into(),
            directory: "KERNO_TEST_DIR".into(),
            file: "shop.dmp".into(),
            table_exists: TableExists::Replace,
            ..DataPumpImport::default()
        };
        let block = import_block(&options, "KERNO_IMP_1").unwrap();
        for part in [
            "OPEN(operation => 'IMPORT', job_mode => 'SCHEMA', job_name => 'KERNO_IMP_1')",
            "ADD_FILE(h, 'shop.dmp', 'KERNO_TEST_DIR');",
            "METADATA_REMAP(h, 'REMAP_SCHEMA', 'SHOP', 'KERNO_TEST_DP');",
            "METADATA_TRANSFORM(h, 'OID', 0);",
            "'EXCLUDE_PATH_EXPR', 'IN (''USER'', ''SYSTEM_GRANT'', ''ROLE_GRANT''",
            "'TABLE_EXISTS_ACTION', 'REPLACE'",
        ] {
            assert!(block.contains(part), "{part}\n{block}");
        }
        assert!(TableExists::Replace.destroys() && TableExists::Truncate.destroys());
        assert!(!TableExists::Skip.destroys() && !TableExists::Append.destroys());
        let own = DataPumpImport {
            target_schema: " ".into(),
            ..options
        };
        assert_eq!(own.target(), "SHOP");
        assert!(!import_block(&own, "J").unwrap().contains("REMAP_SCHEMA"));
        // Triggers left out: in the one list of the schema's import, alone
        // in a table import's.
        let skipped = DataPumpImport {
            skip_triggers: true,
            ..own.clone()
        };
        assert!(
            import_block(&skipped, "J")
                .unwrap()
                .contains("''PROXY'', ''TRIGGER'')');")
        );
        let tables = DataPumpImport {
            tables: vec!["ORDERS".into()],
            ..skipped
        };
        assert!(
            import_block(&tables, "J")
                .unwrap()
                .contains("'EXCLUDE_PATH_EXPR', 'IN (''TRIGGER'')');")
        );
        assert!(!import_block(&own, "J").unwrap().contains("TRIGGER"));
    }

    /// Names, files and versions Data Pump would read as its own syntax are
    /// refused before any block is written.
    #[test]
    fn data_pump_refuses_names_it_would_misread() {
        let refused = |change: &dyn Fn(&mut DataPumpExport)| {
            let mut options = export();
            change(&mut options);
            export_block(&options, "J").is_err()
        };
        assert!(refused(&|o| o.schema = "SHOP' OR 1=1".into()));
        assert!(refused(&|o| o.schema = String::new()));
        assert!(refused(&|o| o.tables = vec!["A,B".into()]));
        assert!(refused(&|o| o.directory = "DIR'".into()));
        assert!(refused(&|o| o.file = "../etc/passwd".into()));
        assert!(refused(&|o| o.file = "/tmp/x.dmp".into()));
        assert!(refused(&|o| o.file = ".hidden".into()));
        assert!(refused(&|o| o.file = "shop.log".into()));
        assert!(refused(&|o| o.version = "10.2".into()));
        assert!(!refused(&|o| o.schema = "KERNO$X#1".into()));
        assert_eq!(log_file("shop.dmp", true), "shop.log");
        assert_eq!(log_file("shop", true), "shop.log");
        assert!(stop_sql("KERNO_EXP_1").contains("ATTACH('KERNO_EXP_1', USER)"));
    }

    /// D-187: an import writes a log of its own, never the export's, and
    /// says its name and that a file of that name is replaced before the
    /// run. Mutation: the import's log named as the export's.
    #[test]
    fn an_import_writes_its_own_log() {
        assert_eq!(log_file("shop.dmp", false), "shop-import.log");
        assert_eq!(log_file("shop", false), "shop-import.log");
        let options = DataPumpImport {
            schema: "SHOP".into(),
            directory: "KERNO_TEST_DIR".into(),
            file: "shop.dmp".into(),
            ..DataPumpImport::default()
        };
        let block = import_block(&options, "J").unwrap();
        assert!(
            block.contains("ADD_FILE(h, 'shop-import.log', 'KERNO_TEST_DIR', filetype"),
            "{block}"
        );
        assert!(!block.contains("'shop.log'"), "{block}");
        assert!(export_block(&export(), "J").unwrap().contains("'shop.log'"));
        let said = log_words("KERNO_TEST_DIR", "shop-import.log", Some(true));
        assert_eq!(
            said,
            "The job writes its log, shop-import.log, in the directory KERNO_TEST_DIR. A file \
             of that name is there: Data Pump replaces it."
        );
        assert!(!log_words("D", "x.log", Some(false)).contains("replace"));
        assert!(log_words("D", "x.log", None).contains("is replaced"));
    }

    /// D-187: `kerno task run` and the dialog say the same of an import
    /// before it runs: what a table that exists becomes (its rows lost when
    /// emptied or replaced), and, into another schema with its triggers
    /// kept, where a trigger written on the source's table is made.
    /// Mutation: the trigger sentence left out.
    #[test]
    fn an_import_says_what_it_will_do() {
        let options = DataPumpImport {
            schema: "SHOP".into(),
            target_schema: "COPY".into(),
            directory: "D".into(),
            file: "shop.dmp".into(),
            table_exists: TableExists::Truncate,
            ..DataPumpImport::default()
        };
        let said = import_words(&options);
        assert!(
            said.starts_with(
                "The server reads shop.dmp from its directory D and writes the objects and rows \
                 of “SHOP” into “COPY”. A table that exists: empty it, then load the file's rows. \
                 The rows those tables hold now are lost."
            ),
            "{said}"
        );
        assert!(said.contains("a trigger written ON the source"), "{said}");
        let skipped = DataPumpImport {
            skip_triggers: true,
            table_exists: TableExists::Skip,
            ..options.clone()
        };
        let said = import_words(&skipped);
        assert!(
            !said.contains("trigger") && !said.contains("lost"),
            "{said}"
        );
        let own = DataPumpImport {
            target_schema: String::new(),
            ..options
        };
        assert!(!import_words(&own).contains("trigger"));
    }

    /// A synthetic log of fixed-width lines (`line 0000000001\n`, 16 bytes)
    /// behind a job's head, served as [`LogTail::block`] serves it: from
    /// the offset asked, at most [`LOG_READ`] bytes, followed at its end
    /// once its head was seen.
    struct FakeLog {
        head: Vec<u8>,
        length: u64,
    }

    const FAKE_LINE: u64 = 16;

    impl FakeLog {
        fn new(job: &str) -> Self {
            let head = format!("Starting \"KERNO\".\"{job}\":\n").into_bytes();
            Self {
                length: head.len() as u64,
                head,
            }
        }

        fn byte(&self, at: u64) -> u8 {
            let head = self.head.len() as u64;
            if at < head {
                return self.head[at as usize];
            }
            let (line, column) = ((at - head) / FAKE_LINE, (at - head) % FAKE_LINE);
            format!("line {line:010}\n").as_bytes()[column as usize]
        }

        /// What the block prints for `tail`.
        fn printed(&self, tail: &LogTail) -> Vec<String> {
            let n = self.length;
            let mut at = if tail.offset > n { 0 } else { tail.offset };
            if tail.ours && n - at > LOG_READ {
                at = n - LOG_READ;
            }
            let stop = n.min(at + LOG_READ);
            let mut printed = vec![format!("KERNO-LOG-AT {at} {n}")];
            let bytes: String = (at..stop)
                .map(|i| format!("{:02X}", self.byte(i)))
                .collect();
            printed.extend(
                bytes
                    .as_bytes()
                    .chunks(2 * LOG_PIECE as usize)
                    .map(|piece| format!("KERNO-LOG {}", std::str::from_utf8(piece).unwrap())),
            );
            printed
        }
    }

    /// D-187: the log is read from where the last read stopped, at most
    /// [`LOG_READ`] bytes a read, so a job that writes 500 MiB of log costs
    /// Kerno neither the file at each read nor its memory: counted in bytes
    /// fetched, not timed. A log that grows slowly is passed on whole, each
    /// line once; one that grows faster is followed at its end, the bytes
    /// passed over said. An earlier job's log of that name is never read as
    /// this one's. Mutation: the offset never kept (every read from the
    /// start: the bytes fetched grow with the reads, lines come twice).
    #[test]
    fn the_log_is_read_from_where_the_last_read_stopped() {
        let read = |log: &FakeLog, tail: &mut LogTail, last: bool| {
            let printed = log.printed(tail);
            tail.took(printed.iter().map(String::as_str), "KERNO_EXP_1", last)
        };

        // Slow: 2,000 lines a read, 20 reads.
        let mut log = FakeLog::new("KERNO_EXP_1");
        let mut tail = LogTail::default();
        let mut lines = Vec::new();
        for _ in 0..20 {
            log.length += 2_000 * FAKE_LINE;
            let before = tail.fetched;
            lines.extend(read(&log, &mut tail, false));
            assert!(tail.fetched - before <= LOG_READ);
        }
        lines.extend(read(&log, &mut tail, true));
        assert_eq!(lines.len(), 1 + 40_000);
        assert_eq!(lines[1], "line 0000000000");
        assert_eq!(lines[40_000], "line 0000039999");
        // Each byte fetched once, give or take a partial line per read.
        assert!(
            tail.fetched <= log.length + 21 * FAKE_LINE,
            "{} fetched for {}",
            tail.fetched,
            log.length
        );

        // Fast: 50 MiB a read, ten reads: 500 MiB of log.
        let mut log = FakeLog::new("KERNO_EXP_1");
        let mut tail = LogTail::default();
        let mut shown = std::collections::VecDeque::new();
        let mut passed_over = 0;
        for _ in 0..10 {
            log.length += 50 << 20;
            let before = tail.fetched;
            let lines = read(&log, &mut tail, false);
            passed_over += (lines.iter())
                .filter(|line| line.contains("bytes of the log passed over"))
                .count();
            shown.extend(lines);
            assert!(tail.fetched - before <= LOG_READ);
            while shown.len() > 400 {
                shown.pop_front();
            }
        }
        shown.extend(read(&log, &mut tail, true));
        assert!(tail.fetched <= 11 * LOG_READ, "{}", tail.fetched);
        assert_eq!(tail.offset, log.length);
        let last = (log.length - log.head.len() as u64) / FAKE_LINE - 1;
        assert_eq!(shown.back(), Some(&format!("line {last:010}")));
        assert_eq!(
            passed_over, 9,
            "each read after the head jumped and said so"
        );

        // An earlier job's log of that name: nothing, and nothing kept.
        let log = FakeLog {
            length: 10_000,
            ..FakeLog::new("KERNO_EXP_0")
        };
        let mut tail = LogTail::default();
        assert!(read(&log, &mut tail, false).is_empty());
        assert_eq!(tail.offset, 0);
    }

    /// The server's refusals in Kerno's words first.
    #[test]
    fn data_pump_failures_are_said_in_words() {
        let compression = pump_failure_words(
            "ORA-20001: ORA-39002: invalid operation\nORA-00439: feature not enabled: Dump File \
             Data Compression",
            true,
        );
        assert!(
            compression
                .starts_with("This edition of Oracle does not have “Dump File Data Compression”")
        );
        assert!(compression.contains("The server said: ORA-20001"));
        let file = pump_failure_words(
            "ORA-39001: invalid argument value\nORA-31641: unable to create dump file",
            true,
        );
        assert!(
            file.starts_with("The server could not write the file"),
            "{file}"
        );
        // The detail's first line, the message again, is said once (seen
        // in the dialog's capture). Mutation: the detail joined whole.
        let error = |detail: &str| {
            crate::Error::from(crate::error::DbError {
                message: "ORA-39001: invalid argument value".into(),
                detail: Some(detail.into()),
                ..Default::default()
            })
        };
        assert_eq!(
            pump_error_text(&error(
                "ORA-39001: invalid argument value\nORA-31641: unable to create dump file"
            )),
            "ORA-39001: invalid argument value\nORA-31641: unable to create dump file"
        );
        assert_eq!(
            pump_error_text(&error("ORA-31641: unable to create dump file")),
            "ORA-39001: invalid argument value\nORA-31641: unable to create dump file"
        );
        let schema = pump_failure_words("ORA-31631: privileges are required", false);
        assert!(schema.contains("DATAPUMP_IMP_FULL_DATABASE"), "{schema}");
        let (status, said) = pump_ended(
            &PumpOutcome {
                state: "COMPLETED".into(),
                errors: vec!["ORA-39083: x".into()],
                log_unread: None,
            },
            false,
            "done",
        );
        assert_eq!(status, crate::storage::HistoryStatus::Error);
        assert!(
            said.starts_with("The import completed with 1 error: ORA-39083"),
            "{said}"
        );
    }
}
