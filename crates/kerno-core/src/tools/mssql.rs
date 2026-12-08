//! SQL Server's client tools (K88 S5b, D-176): `sqlcmd` runs a script,
//! `sqlpackage` writes and reads a BACPAC, and `bcp` is found and shown.
//!
//! Two programs go by `sqlcmd`: Microsoft's ODBC one (mssql-tools18) and the
//! Go one (go-sqlcmd, what Homebrew installs). Their options differ; which
//! one a path is comes from its `-?` output ([`version`]), and the command is
//! built for that one, what it cannot do refused in words.
//!
//! The password goes to `sqlcmd` through `SQLCMDPASSWORD`, never `-P`
//! (checked with ODBC sqlcmd 18.7 under `-X1`: it still reads it for the
//! login, while `$(SQLCMDPASSWORD)` in a script is no longer substituted).
//! The Go one under `-X` reads no environment variable at all, the password
//! included (go-sqlcmd 1.11.0: it then asks a terminal for it, and a run
//! without one ends on "liner: function not supported in this terminal"), so
//! it is run without `-X`, and what `-X1` kept from a script Kerno keeps
//! from it (D-188, D-189): its client commands are refused before anything
//! runs, with no opt-in ([`super::script_command`]); no `SQLCMD…` variable of
//! Kerno's own environment reaches it (its startup script is `SQLCMDINI`);
//! `-x` turns its scripting variables off, since without `-X` a `$(NAME)` it
//! does not know is read from its environment, `$(SQLCMDPASSWORD)` included
//! (`Sqlcmd::resolveVariable`, seen: the password came back from the server),
//! and a script holding `$(` is refused in words rather than sent as written;
//! `SQLCMDUSER` is set to the login, or it would take the login and password
//! of `~/.sqlcmd/sqlconfig`'s current context over Kerno's (seen).
//! `sqlpackage` takes a password only on its command line (`/SourcePassword`,
//! `/TargetPassword`, a connection string, or `/AccessToken`), where any local
//! user reads it in the process list: [`bacpac_command`] refuses a connection
//! that needs one, in words.
//!
//! The server's own backup ([`server_backup_sql`]) needs no client: it is a
//! T-SQL statement, and the file is written and read on the server's disk.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::{Finding, ScriptFindings, Stop, Tool, ToolCommand, ToolVersion, TunnelHop};
use crate::config::{ConnectParams, Engine, TlsMode};
use crate::driver::Session;
use crate::error::{Error, Result};

/// SQL Server's driver options Kerno reads here (`kerno-mssql`'s names).
const INSTANCE_OPTION: &str = "instance";
const AUTHENTICATION_OPTION: &str = "authentication";
const ENTRA_ID_TOKEN: &str = "entra-id-token";
/// SQL Server's standard port: with an instance name, SQL Browser is asked.
const DEFAULT_PORT: u16 = 1433;
/// UTF-8, `sqlcmd -f`'s code page.
pub const UTF8_CODE_PAGE: u32 = 65001;

/// The code pages a script may be read in: those whose bytes 0x00–0x7F are
/// ASCII and whose other characters never use an ASCII byte, so the scan
/// (which reads bytes) sees every line start and every command the way
/// sqlcmd decodes them. UTF-8 (65001: a multibyte sequence is made of bytes
/// 0x80–0xFF only), US-ASCII (20127), and single-byte pages, whose lower half
/// is ASCII by definition: Windows 1250–1258, ISO 8859-1 to -9, -13 and -15
/// (28591–28599, 28603, 28605: ISO/IEC 8859's G0 set is ASCII), and the DOS
/// pages 437 and 850. Refused: UTF-16 and UTF-32 (1200, 1201, 12000, 12001),
/// UTF-7 (65000, which spells `:` and `!` as `+ADo-`, `+ACE-`), and the
/// double-byte pages (932, 936, 949, 950, 54936…), whose second bytes can be
/// ASCII letters.
pub const SCRIPT_CODE_PAGES: &[u32] = &[
    65001, 20127, 1250, 1251, 1252, 1253, 1254, 1255, 1256, 1257, 1258, 28591, 28592, 28593, 28594,
    28595, 28596, 28597, 28598, 28599, 28603, 28605, 437, 850,
];

/// Refuses a name sqlcmd or its driver could split or read as something else:
/// a host, an instance, a login, a database. ODBC builds a connection
/// string from them (`;`, `=`, braces), sqlcmd splits a server on `,` and a
/// list on `,`; a quote or a control character has no place in any.
fn plain(what: &str, value: &str) -> Result<()> {
    match value
        .chars()
        .find(|c| matches!(c, ';' | ',' | '=' | '{' | '}' | '"') || c.is_control())
    {
        Some(c) => Err(Error::Unsupported(format!(
            "the {what} “{value}” holds “{}”, which the tool or its driver would read as part \
             of its own syntax: Kerno does not pass it. Run the script from Kerno's editor",
            c.escape_default()
        ))),
        None => Ok(()),
    }
}

/// The argument that `sqlcmd` reads the version from, by tool: the ODBC
/// `sqlcmd` answers `--version` with "Unknown Option".
pub(super) fn version_args(tool: Tool) -> &'static [&'static str] {
    match tool {
        Tool::Sqlcmd => &["-?"],
        Tool::Bcp => &["-v"],
        Tool::SqlPackage => &["/Version"],
        _ => &["--version"],
    }
}

/// Reads SQL Server's tools' version output:
///
/// - ODBC `sqlcmd -?`: "Microsoft (R) SQL Server Command Line Tool" then
///   "Version 18.7.0001.1 Linux";
/// - Go `sqlcmd -?`: "Version: 1.8.2" (and its flags);
/// - `bcp -v`: "BCP - Bulk Copy Program…", then "Version: 18.7.0001.1";
/// - `sqlpackage /Version`: "170.0.94.3".
pub(super) fn parse_version(tool: Tool, output: &str) -> Option<ToolVersion> {
    let number = |word: &str| -> Option<(u32, u32, u32)> {
        let mut parts = word
            .trim()
            .split('.')
            .map(|part| part.trim().parse::<u32>().ok());
        let major = parts.next().flatten()?;
        let mut next = || parts.next().flatten().unwrap_or(0);
        Some((major, next(), next()))
    };
    let version_word = || {
        output.lines().find_map(|line| {
            let rest = line.trim().strip_prefix("Version")?;
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            rest.split_whitespace().next().map(str::to_string)
        })
    };
    let (text, word, go) = match tool {
        Tool::Sqlcmd => {
            let word = version_word()?;
            if output.contains("SQL Server Command Line Tool") {
                (format!("sqlcmd (ODBC) {word}"), word, false)
            } else {
                (format!("sqlcmd (Go) {word}"), word, true)
            }
        }
        Tool::Bcp => {
            let word = version_word()?;
            (format!("bcp {word}"), word, false)
        }
        Tool::SqlPackage => {
            let word = output
                .split_whitespace()
                .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?
                .to_string();
            (format!("sqlpackage {word}"), word, false)
        }
        _ => return None,
    };
    Some(ToolVersion {
        text,
        number: number(&word)?,
        mariadb: false,
        go,
    })
}

/// The `-N` (encryption) and `-C` / `-F` arguments for `params`' TLS, by
/// program (D-176's table). Both programs check the certificate against the
/// system's authorities and the host name when `-C` is absent; neither takes
/// a CA file nor a client certificate.
fn tls_args(params: &ConnectParams, go: bool, args: &mut Vec<String>) -> Result<()> {
    let tls = &params.tls;
    if tls.cert_file.is_some() || tls.key_file.is_some() {
        return Err(Error::Unsupported(
            "sqlcmd cannot present a client certificate: this connection's certificate and key \
             files have no place in its command"
                .into(),
        ));
    }
    match tls.mode {
        // ODBC sqlcmd has no "off": optional is its weakest.
        TlsMode::Disable => args.push(if go { "-Ndisable" } else { "-No" }.into()),
        TlsMode::Prefer | TlsMode::Require => args.extend(["-Nm".into(), "-C".into()]),
        TlsMode::VerifyCa | TlsMode::VerifyFull => {
            if tls.ca_file.is_some() {
                return Err(Error::Unsupported(
                    "sqlcmd checks the server's certificate against this computer's \
                     certificate authorities only: it cannot take this connection's CA file. Add \
                     the authority to the system's trust store and leave the CA file empty, or \
                     run the script from Kerno's editor"
                        .into(),
                ));
            }
            args.push("-Nm".into());
            // Through a tunnel the address is 127.0.0.1: the name checked
            // stays the server's.
            if params.tunnel.is_some() {
                args.extend(["-F".into(), params.host.clone()]);
            }
        }
    }
    Ok(())
}

/// `sqlcmd` with the server, the login and TLS of `params` and the flags of
/// every run: `-X1` (no `!!`, no `ED`, no startup script, no environment
/// variables in the script; not for the Go one, which would not read the
/// password under it: see the module's words), for the Go one `-x` (no
/// scripting variable, D-189), `-b` (stop at the first error with its exit
/// code), `-I` (quoted identifiers, as SSMS; the Go one has them always).
pub(super) fn sqlcmd_command(
    tool_path: &Path,
    params: &ConnectParams,
    version: Option<&ToolVersion>,
) -> Result<ToolCommand> {
    let params = &crate::local_path::resolve_params(params)?;
    let go = version.is_some_and(|version| version.go);
    // Without a password both ask a terminal Kerno does not give them: the
    // ODBC one then takes the script's first line for the password (seen
    // with 18.7: "Password:", then that line sent to the server), the Go
    // one ends on liner's words (D-189).
    let Some(password) = params
        .password
        .clone()
        .filter(|password| !password.is_empty())
    else {
        return Err(Error::Unsupported(
            "sqlcmd needs this connection's password, which Kerno gives it in its environment: \
             without one it asks for it on a terminal, which a run started by Kerno does not \
             have (Microsoft's ODBC sqlcmd would take the script's first line for it). Save the \
             connection's password, or run the script from Kerno's editor"
                .into(),
        ));
    };
    // The Go one given no login takes the one of its own configuration
    // (`~/.sqlcmd/sqlconfig`), password and all (D-189).
    if go && params.user.is_empty() {
        return Err(Error::Unsupported(
            "the Go sqlcmd needs this connection's login: without one it would log in with the \
             login and password of its own configuration (~/.sqlcmd/sqlconfig). Set the \
             connection's user, or run the script from Kerno's editor"
                .into(),
        ));
    }
    if params
        .options
        .get(AUTHENTICATION_OPTION)
        .is_some_and(|method| method == ENTRA_ID_TOKEN)
    {
        return Err(Error::Unsupported(
            "Kerno does not hand an Entra ID token to sqlcmd: the ODBC sqlcmd reads a token only \
             from a file, which would keep it on this computer's disk. Run the script from \
             Kerno's editor"
                .into(),
        ));
    }
    let instance = params
        .options
        .get(INSTANCE_OPTION)
        .map(|name| name.trim())
        .filter(|name| !name.is_empty());
    plain("host", &params.host)?;
    plain("login", &params.user)?;
    if let Some(instance) = instance {
        plain("instance", instance)?;
    }
    let server = match instance {
        Some(instance) if params.port == DEFAULT_PORT && params.tunnel.is_none() => {
            format!("tcp:{}\\{instance}", params.host)
        }
        _ if params.tunnel.is_some() => format!("tcp:127.0.0.1,{}", params.port),
        _ => format!("tcp:{},{}", params.host, params.port),
    };
    let mut args = vec!["-S".to_string(), server, "-U".into(), params.user.clone()];
    let port_arg = 1;
    tls_args(params, go, &mut args)?;
    args.push(if go { "-x" } else { "-X1" }.into());
    args.extend(["-b".into(), "-I".into()]);
    // The Go one reads `~/.sqlcmd/sqlconfig`'s login and password over
    // `SQLCMDPASSWORD` unless `SQLCMDUSER` is set (go-sqlcmd 1.11.0,
    // `cmd/modern/main.go`, `initializeEnvVars`; seen).
    let env = if go {
        vec![("SQLCMDUSER".to_string(), params.user.clone())]
    } else {
        Vec::new()
    };
    Ok(ToolCommand {
        program: tool_path.to_path_buf(),
        args,
        env,
        password: Some(("SQLCMDPASSWORD", password)),
        stdin: None,
        stdin_parts: Vec::new(),
        sent: Default::default(),
        tunnel: params.tunnel.clone().map(|tunnel| TunnelHop {
            tunnel,
            host: params.host.clone(),
            port: params.port,
            port_arg: Some(port_arg),
            prefix: "tcp:127.0.0.1,",
        }),
        script_check: None,
        files: Vec::new(),
        watch: None,
    })
}

/// The script part of a `sqlcmd` run: the database, the code page, the
/// file. The ODBC one reads the file from its standard input (fed and
/// counted by [`super::run`], as psql's); the Go one by `-i`, its path a
/// word of its own (a known issue of the Go one).
pub(super) fn add_script(
    command: &mut ToolCommand,
    database: &str,
    code_page: Option<u32>,
    input: &Path,
    go: bool,
) -> Result<()> {
    if database.starts_with('-') {
        return Err(Error::Config(format!(
            "\"{database}\" starts with '-' and would be read as an option by sqlcmd"
        )));
    }
    plain("database", database)?;
    command.args.extend(["-d".into(), database.to_string()]);
    let code_page = code_page.unwrap_or(UTF8_CODE_PAGE);
    if !SCRIPT_CODE_PAGES.contains(&code_page) {
        return Err(Error::Unsupported(format!(
            "code page {code_page} is not one Kerno reads a script in: in it, the commands that \
             act on this computer could be spelt with bytes Kerno's check does not see. Save the \
             script as UTF-8, or in a one-byte code page (Windows 1250–1258, ISO 8859)"
        )));
    }
    if go {
        if code_page != UTF8_CODE_PAGE {
            return Err(Error::Unsupported(format!(
                "the Go sqlcmd reads scripts as UTF-8 only: it has no code page option, so code \
                 page {code_page} cannot be read. Save the script as UTF-8, or choose Microsoft's \
                 ODBC sqlcmd with “Local client…”"
            )));
        }
        check_go_input(input)?;
        command
            .args
            .extend(["-i".into(), input.display().to_string()]);
    } else {
        command.args.extend(["-f".into(), code_page.to_string()]);
        command.stdin = Some(input.to_path_buf());
    }
    Ok(())
}

/// Refuses a path the Go sqlcmd would not open as one file. It reads `-i` as
/// a CSV line (pflag's string slice): split on commas, quotes read as a
/// CSV's, and only the first record kept, so a path holding a line break
/// opens what comes before it, another file than the one checked (seen with
/// go-sqlcmd 1.11.0, D-189). A control character is refused whole.
pub(super) fn check_go_input(input: &Path) -> Result<()> {
    let path = input.display().to_string();
    if path.contains([',', '"']) || path.chars().any(char::is_control) {
        return Err(Error::Unsupported(format!(
            "the Go sqlcmd reads “{}” as a list of files (it splits on commas and stops at a \
             line break): rename the file or its folder without “,”, “\"” or a control \
             character, or choose Microsoft's ODBC sqlcmd with “Local client…”",
            path.escape_debug()
        )));
    }
    Ok(())
}

/// The extra arguments a user may give sqlcmd, an allow-list (D-176): the
/// login timeout `-l`, the query timeout `-t` and the packet size `-a`, each
/// followed by a number as a word of its own, and `-e` (echo the input).
/// Every other word is refused naming it: the connection, the file, the
/// protections Kerno sets and how errors count (`-V`, `-m`) are the run's
/// own; options written with `/` (Windows), the Go one's long options
/// (`--input-file`, `--query`…), clusters (`-lP`) and glued values (`-l30`)
/// are not read, so nothing is let through by a reading that differs from
/// the tool's.
pub(super) fn check_extra(words: &[String]) -> Result<()> {
    let refused = |word: &str, why: &str| {
        Err(Error::Config(format!(
            "“{word}” is not allowed here: {why}"
        )))
    };
    let mut words = words.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "-e" => {}
            "-l" | "-t" | "-a" => match words.next() {
                Some(value) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {}
                _ => return refused(word, "it takes a number, as the next word (-l 30)"),
            },
            _ => {
                return refused(
                    word,
                    "sqlcmd's extra options here are -l, -t and -a with a number, and -e; the \
                     server, the login, the password, the database, the file, the TLS settings \
                     and the protections Kerno sets (-X1 or -x, -b) are the run's own",
                );
            }
        }
    }
    Ok(())
}

/// What sqlcmd reads as its own command at the start of a line, and what the
/// scan does with it.
enum Command {
    /// Runs on this computer (reads or writes a file, starts a program,
    /// lists servers or variables): refused without the opt-in.
    Client,
    /// Stops sqlcmd before the end of the script (`:exit`, `quit`).
    Stop,
    /// Refused even with the opt-in: `:on error ignore` undoes `-b` (a failed
    /// statement and the run still looks done), `:connect` logs in elsewhere.
    Never,
    /// `GO`, `:setvar`, `:on error exit`, `:reset`, `:help`, `:xml`.
    Allowed,
}

/// The sqlcmd command a line starts with (spaces before it skipped, any
/// case), with its name as written.
fn command_of(line: &str) -> Option<(Command, String)> {
    // sqlcmd 18.7 skips spaces and tabs only; anything else unusual before a
    // command (a no-break space, a control character, a byte of another code
    // page) is skipped too, so a command it hides is still seen.
    let line =
        line.trim_start_matches(|c: char| c.is_whitespace() || c.is_control() || !c.is_ascii());
    // The Go one matches its commands with `(?i)` expressions, which fold
    // as Unicode does: `ſ` (U+017F) is an `s` and `K` (U+212A, Kelvin) a
    // `k` there, the only letters outside ASCII that fold onto A–Z (checked
    // with Go's `unicode.SimpleFold`); `:LIſTVAR` ran as `:LISTVAR` (D-189).
    let folded: String = line
        .chars()
        .map(|c| match c {
            '\u{17f}' => 's',
            '\u{212a}' => 'k',
            c => c,
        })
        .collect();
    let line = folded.as_str();
    if line.starts_with("!!") {
        return Some((Command::Client, "!!".into()));
    }
    let (colon, rest) = match line.strip_prefix(':') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    if colon && rest.trim_start().starts_with("!!") {
        return Some((Command::Client, ":!!".into()));
    }
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    let after = rest[name.len()..].chars().next();
    // sqlcmd 18.7 reads a colon command glued to what follows: `:r/x.sql`,
    // `:r"x.sql"`, `:r$(F)`, `:out/x`, `:Error"x"` all ran (D-182). Only a
    // letter or a digit makes another word of it (`:rx`, `:r1` reach the
    // server); anything else after a colon command is read as one.
    let ends = if colon {
        after.is_none_or(|c| !c.is_ascii_alphanumeric())
    } else {
        after.is_none_or(|c| c.is_whitespace() || c == '(')
    };
    if name.is_empty() || !ends {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let written = if colon {
        format!(":{name}")
    } else {
        name.clone()
    };
    let kind = match lower.as_str() {
        "go" | "reset" => Command::Allowed,
        "ed" => Command::Client,
        "exit" | "quit" => Command::Stop,
        // The Go one reads `ON ERROR` without its colon too (`:?ON ERROR`):
        // `on error ignore` undid `-b` there (seen with 1.11.0, D-189; the
        // ODBC 18.7 one sends the line to the server, which refuses it).
        "on" => {
            let what = rest[name.len()..].to_ascii_lowercase();
            let mut words = what.split_whitespace();
            match (words.next(), words.next()) {
                (Some("error"), Some("exit")) => Command::Allowed,
                (Some("error"), _) => {
                    return Some((Command::Never, line.trim_end().to_string()));
                }
                _ if colon => return Some((Command::Never, line.trim_end().to_string())),
                _ => return None,
            }
        }
        // The others are sqlcmd's only after a colon.
        _ if !colon => return None,
        "setvar" | "help" | "xml" => Command::Allowed,
        "connect" => Command::Never,
        "r" | "out" | "error" | "perftrace" | "serverlist" | "listvar" => Command::Client,
        _ => return None,
    };
    Some((kind, written))
}

/// Reads a script as sqlcmd will, line by line: its client commands (when
/// `commands`), a stop before the end (when `stops`), and what is never let
/// through ([`ScriptFindings::never`]). Every line is looked at, also inside
/// a string or a comment: what sqlcmd does there is not followed, a refusal
/// costs less than a command run unasked. A UTF-16 file is refused (its
/// commands would be missed). With `variables_off` (the Go one, run with
/// `-x`), a `$(` anywhere is never let through: it would reach the server as
/// written. Blocking.
pub(super) fn scan(
    mut reader: impl std::io::BufRead,
    path: &Path,
    commands: bool,
    stops: bool,
    variables_off: bool,
    cancel: &AtomicBool,
) -> Result<ScriptFindings> {
    let mut found = ScriptFindings::default();
    let mut line = Vec::new();
    let mut number = 0u64;
    let mut pending_stop: Option<(u64, String)> = None;
    let mut after_stop = 0u64;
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
                "{} is a UTF-16 file: Kerno reads sqlcmd scripts saved as UTF-8 or in a \
                 one-byte code page. Save it as UTF-8 and run it again",
                path.display()
            )));
        }
        // A NUL byte: UTF-16 or UTF-32 without a byte-order mark, or not a
        // text. sqlcmd stops reading there (checked with 18.7: nothing after
        // it runs, and the run looks done); the scan would not see a command
        // spelt in such a file.
        if line.contains(&0) {
            return Err(Error::Unsupported(format!(
                "{}, line {number}, holds a NUL byte: it is not a text file Kerno can check (a \
                 UTF-16 file without its byte-order mark looks so). Save it as UTF-8 and run it \
                 again",
                path.display()
            )));
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if pending_stop.is_some() && !text.trim().is_empty() {
            after_stop += 1;
        }
        if let Some(at) = text
            .find("$(")
            .filter(|_| variables_off && found.never.is_none())
        {
            // `$(NAME)` as written, or what follows `$(` up to a space.
            let mut variable: String = text[at..]
                .chars()
                .take_while(|c| !c.is_whitespace())
                .take(40)
                .collect();
            if let Some(end) = variable.find(')') {
                variable.truncate(end + 1);
            }
            found.never = Some(Finding {
                line: number,
                command: variable,
            });
        }
        // A carriage return alone is no line end for sqlcmd (checked with
        // 18.7), but reading one there costs only a refusal: every piece of
        // the line is read, none hides another.
        for (kind, written) in text.split('\r').filter_map(command_of) {
            let finding = || Finding {
                line: number,
                command: written.clone(),
            };
            match kind {
                Command::Client if commands && found.command.is_none() => {
                    found.command = Some(finding());
                }
                Command::Never if found.never.is_none() => found.never = Some(finding()),
                Command::Stop if stops && pending_stop.is_none() => {
                    pending_stop = Some((number, written));
                }
                _ => {}
            }
        }
    }
    // A stop with nothing after it ends the script where it ends anyway.
    if let Some((line, command)) = pending_stop.filter(|_| after_stop > 0) {
        found.stop = Some(Stop {
            line,
            command,
            lines_after: after_stop,
        });
    }
    Ok(found)
}

/// Why a script cannot run, in words, for [`ScriptFindings::never`].
pub fn never_text(path: &Path, found: &Finding) -> String {
    if found.command.starts_with("$(") {
        return format!(
            "{}, line {}: “{}” is a sqlcmd scripting variable. Kerno runs the Go sqlcmd with \
             its variables turned off: with them on, a script can read this computer's \
             environment, the connection's password included, and send it to the server. The \
             variable would reach the server as written, so the script is not run, and \
             :setvar has no use here. Remove the variable, or choose Microsoft's ODBC sqlcmd \
             with “Local client…”, which keeps the environment out and substitutes :setvar \
             variables.",
            path.display(),
            found.line,
            found.command
        );
    }
    let why = if found.command.to_ascii_lowercase().starts_with(":connect") {
        "logs in to another server, with what this run gives sqlcmd"
    } else {
        "makes sqlcmd go on past a failed statement, and a run with errors would look done"
    };
    format!(
        "{}, line {}: “{}” {why}. Kerno does not run it, even with client commands allowed. \
         Remove it and run the script again.",
        path.display(),
        found.line,
        found.command
    )
}

// ---------------------------------------------------------------------------
// The server's own backup and restore.
// ---------------------------------------------------------------------------

/// `[name]`, a T-SQL identifier quoted.
pub fn bracket(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// `N'text'`, a T-SQL string literal.
pub fn literal(text: &str) -> String {
    format!("N'{}'", text.replace('\'', "''"))
}

/// `BACKUP DATABASE … TO DISK`: a backup the server writes on its own disk,
/// by its own account (D-176).
/// A task names its database and path; the rest takes these defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerBackupOptions {
    pub database: String,
    /// The file, on the server's disk, as the server names it
    /// (`/var/opt/mssql/backup/x.bak`, `D:\Backup\x.bak`).
    pub path: String,
    /// `COPY_ONLY`: leaves the server's own backup plan as it was (a plain
    /// full backup becomes the base of its next differential backups).
    #[serde(default = "on")]
    pub copy_only: bool,
    /// `COMPRESSION` (`NO_COMPRESSION` when off; Express has none).
    #[serde(default)]
    pub compression: bool,
    /// `CHECKSUM`: the pages are checked as they are read.
    #[serde(default = "on")]
    pub checksum: bool,
    /// `INIT`: replaces the backup sets the file holds; off, the new set is
    /// added after them.
    #[serde(default)]
    pub replace_sets: bool,
}

fn on() -> bool {
    true
}

impl Default for ServerBackupOptions {
    fn default() -> Self {
        Self {
            database: String::new(),
            path: String::new(),
            copy_only: true,
            compression: false,
            checksum: true,
            replace_sets: false,
        }
    }
}

/// How often the server reports a backup's or a restore's progress, in
/// percent: a `STATS` message every this many percent.
const STATS: u32 = 5;

/// The `BACKUP DATABASE` statement of `options`.
pub fn server_backup_sql(options: &ServerBackupOptions) -> Result<String> {
    check_server_path(&options.path)?;
    if options.database.trim().is_empty() {
        return Err(Error::Config("choose the database to back up".into()));
    }
    let mut with = Vec::new();
    if options.copy_only {
        with.push("COPY_ONLY".to_string());
    }
    with.push(
        if options.compression {
            "COMPRESSION"
        } else {
            "NO_COMPRESSION"
        }
        .to_string(),
    );
    if options.checksum {
        with.push("CHECKSUM".into());
    }
    with.push(
        if options.replace_sets {
            "INIT"
        } else {
            "NOINIT"
        }
        .into(),
    );
    with.push(format!("STATS = {STATS}"));
    Ok(format!(
        "BACKUP DATABASE {} TO DISK = {} WITH {}",
        bracket(&options.database),
        literal(&options.path),
        with.join(", ")
    ))
}

/// A path the server can open: absolute, on one line.
fn check_server_path(path: &str) -> Result<()> {
    let path = path.trim();
    // A share (`\\host\share`, `//host/share`) is another computer: the
    // service account would write the database there and send that host its
    // login. Windows reads `/` as `\`: any two separators at the start are
    // a share (`/\host\share` was let through: D-182).
    let separator = |at: usize| matches!(path.as_bytes().get(at), Some(b'/' | b'\\'));
    if separator(0) && separator(1) {
        return Err(Error::Unsupported(format!(
            "“{path}” is a network share: the server would write or read the backup on \
             another computer, with its own account. Give a path on the server's own disk"
        )));
    }
    // An allow-list, `local_path`'s rule for Windows' paths (D-182): a
    // drive's absolute path (no device such as `NUL`, no second `:`), or a
    // path rooted at `/` (Linux; on Windows the service's drive), judged as
    // that drive's; nothing of Windows' namespaces (`\??\`, `/??/`, `\\?\UNC`).
    let absolute = if path.starts_with('/') {
        !path.contains(['?', '*']) && crate::local_path::is_local_file(&format!("C:{path}"))
    } else {
        !path.starts_with('~') && crate::local_path::is_local_file(path)
    };
    if path.is_empty() {
        return Err(Error::Config(
            "give the file's path on the server, as the server names it".into(),
        ));
    }
    if !absolute || path.contains(['\n', '\r', '\0']) {
        return Err(Error::Config(format!(
            "“{path}” is not a full path on the server: write it whole, as the server names it \
             (/var/opt/mssql/backup/name.bak on Linux, D:\\Backup\\name.bak on Windows)"
        )));
    }
    Ok(())
}

/// `RESTORE DATABASE … FROM DISK`, on the server, from a file on its disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRestoreOptions {
    /// The database restored into: a new one, or an existing one replaced.
    pub database: String,
    /// The file on the server's disk.
    pub path: String,
    /// The backup set in the file (`FILE = n`, from 1; `RESTORE HEADERONLY`
    /// lists them): `None` takes the last one, the newest.
    #[serde(default)]
    pub set: Option<u32>,
    /// `REPLACE`: the existing database is overwritten.
    #[serde(default)]
    pub replace: bool,
    /// `CHECKSUM`: the backup's checksums are verified.
    #[serde(default)]
    pub checksum: bool,
    /// Each of the backup's files moved to a path on the server (`MOVE
    /// 'logical' TO 'path'`): needed for a database restored under another
    /// name, whose files would otherwise be the source's. Never kept with a
    /// task: worked out from the file at each run ([`RestorePlan::moves`]).
    #[serde(skip)]
    pub moves: Vec<FileMove>,
}

/// One file of a backup, moved on restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMove {
    /// Its logical name, as `RESTORE FILELISTONLY` gives it.
    pub logical: String,
    /// Where the server writes it.
    pub to: String,
}

/// The `RESTORE DATABASE` statement of `options`; `set` is the set to take
/// when the options name none (the last one the file holds). `exists`: the
/// database is on the server, read just before the statement is shown and
/// sent. `REPLACE` is written only then (D-186): on a name that does not
/// exist it would only lift the server's check against overwriting files
/// that are not the database's own.
pub fn server_restore_sql(
    options: &ServerRestoreOptions,
    last_set: u32,
    exists: bool,
) -> Result<String> {
    check_server_path(&options.path)?;
    if options.database.trim().is_empty() {
        return Err(Error::Config("name the database to restore into".into()));
    }
    let mut with = vec![format!("FILE = {}", options.set.unwrap_or(last_set).max(1))];
    for file in &options.moves {
        check_server_path(&file.to)?;
        with.push(format!(
            "MOVE {} TO {}",
            literal(&file.logical),
            literal(&file.to)
        ));
    }
    if options.replace && exists {
        with.push("REPLACE".into());
    }
    if options.checksum {
        with.push("CHECKSUM".into());
    }
    with.push("RECOVERY".into());
    with.push(format!("STATS = {STATS}"));
    Ok(format!(
        "RESTORE DATABASE {} FROM DISK = {} WITH {}",
        bracket(&options.database),
        literal(&options.path),
        with.join(", ")
    ))
}

/// `RESTORE HEADERONLY`: the backup sets the file holds.
pub fn header_sql(path: &str) -> Result<String> {
    check_server_path(path)?;
    Ok(format!("RESTORE HEADERONLY FROM DISK = {}", literal(path)))
}

/// `RESTORE FILELISTONLY`: the files of one set.
pub fn file_list_sql(path: &str, set: u32) -> Result<String> {
    check_server_path(path)?;
    Ok(format!(
        "RESTORE FILELISTONLY FROM DISK = {} WITH FILE = {}",
        literal(path),
        set.max(1)
    ))
}

/// Where the server puts a new database's data and log files.
pub const DEFAULT_PATHS_SQL: &str = "SELECT CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS \
     nvarchar(4000)), CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS nvarchar(4000))";

/// The percent done of the running `BACKUP` or `RESTORE` of session `id`,
/// read from another session.
pub fn progress_sql(session: &str) -> String {
    format!(
        "SELECT CAST(percent_complete AS decimal(5,1)) FROM sys.dm_exec_requests WHERE \
         session_id = {} AND command IN ('BACKUP DATABASE', 'RESTORE DATABASE')",
        session.parse::<u32>().unwrap_or(0)
    )
}

/// A restored file's new path: the default folder of its kind, then the
/// database's name and the file's own suffix (`kerno_copy.mdf`,
/// `kerno_copy_log.ldf`, `kerno_copy_2.ndf`).
pub fn moved_path(folder: &str, database: &str, physical: &str, index: usize, log: bool) -> String {
    let extension = physical
        .rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_string())
        .unwrap_or_else(|| if log { "ldf" } else { "mdf" }.into());
    let separator = if folder.contains('\\') && !folder.contains('/') {
        '\\'
    } else {
        '/'
    };
    let folder = folder.trim_end_matches(['/', '\\']);
    let suffix = match (log, index) {
        (true, _) => "_log".to_string(),
        (false, 0) => String::new(),
        (false, n) => format!("_{}", n + 1),
    };
    format!("{folder}{separator}{database}{suffix}.{extension}")
}

/// One backup set of a file, from `RESTORE HEADERONLY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSet {
    /// `FILE = n`.
    pub position: u32,
    /// The database it was taken of.
    pub database: String,
    /// When it ended, as the server writes it.
    pub finished: String,
    /// A full database backup (type 1); others (log, differential) are
    /// listed but a restore of one alone is refused.
    pub full: bool,
}

/// One file of a backup set, from `RESTORE FILELISTONLY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    pub logical: String,
    pub physical: String,
    /// The log (type `L`).
    pub log: bool,
}

/// What a restore needs to know before it is shown and asked: the file's
/// sets, the files of the set taken, where new files go, and whether the
/// database exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
    pub sets: Vec<BackupSet>,
    pub files: Vec<BackupFile>,
    pub data_folder: String,
    pub log_folder: String,
    /// The database restored into exists: the restore replaces it.
    pub exists: bool,
}

impl RestorePlan {
    /// The set a restore takes: `wanted`, else the last full one.
    pub fn set(&self, wanted: Option<u32>) -> Option<&BackupSet> {
        match wanted {
            Some(position) => self.sets.iter().find(|set| set.position == position),
            None => self.sets.iter().rev().find(|set| set.full),
        }
    }

    /// The moves of a restore into `database`: none when it is the set's own
    /// database (its files go back where they were), else every file to the
    /// server's default folders under the new name, so the source's files
    /// are never touched.
    pub fn moves(&self, set: &BackupSet, database: &str) -> Result<Vec<FileMove>> {
        if set.database.eq_ignore_ascii_case(database) {
            return Ok(Vec::new());
        }
        // The new files are named after the database: a name that would put
        // them elsewhere than the server's folders is refused.
        if database.starts_with('.')
            || database
                .chars()
                .any(|c| matches!(c, '/' | '\\' | ':') || c.is_control())
        {
            return Err(Error::Config(format!(
                "“{database}” cannot name the restored database's files (a “/”, “\\”, “:”, a \
                 leading “.” or a control character would place them outside the server's \
                 folders): choose another name"
            )));
        }
        if self.data_folder.trim().is_empty() || self.log_folder.trim().is_empty() {
            return Err(Error::Config(
                "the server did not say where its data and log files go \
                 (InstanceDefaultDataPath): Kerno cannot place a new database's files"
                    .into(),
            ));
        }
        let mut data = 0;
        let moves = self
            .files
            .iter()
            .map(|file| {
                let folder = if file.log {
                    &self.log_folder
                } else {
                    &self.data_folder
                };
                let index = if file.log {
                    0
                } else {
                    data += 1;
                    data - 1
                };
                FileMove {
                    logical: file.logical.clone(),
                    to: moved_path(folder, database, &file.physical, index, file.log),
                }
            })
            .collect::<Vec<_>>();
        for (file, moved) in self.files.iter().zip(&moves) {
            let folder = if file.log {
                &self.log_folder
            } else {
                &self.data_folder
            };
            if !under(folder, &moved.to) {
                return Err(Error::Config(format!(
                    "{} would not be in the server's folder {folder}: choose another name",
                    moved.to
                )));
            }
        }
        Ok(moves)
    }
}

/// Whether `path` lies in `folder` on the server: its separators either
/// way, without case on a Windows path (a drive letter or a backslash).
fn under(folder: &str, path: &str) -> bool {
    let windows = |text: &str| text.contains('\\') || text.as_bytes().get(1) == Some(&b':');
    let plain = |text: &str| {
        let text = text.replace('\\', "/");
        if windows(folder) || windows(path) {
            text.to_lowercase()
        } else {
            text
        }
    };
    let (folder, path) = (plain(folder), plain(path));
    let folder = folder.trim_end_matches('/');
    !folder.is_empty()
        && path
            .strip_prefix(folder)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

/// The rows of `sql` by column name.
async fn named_rows(
    session: &Arc<dyn Session>,
    sql: &str,
) -> Result<Vec<std::collections::HashMap<String, String>>> {
    let collected = crate::exec::collect(session.clone(), sql).await?;
    let Some(result) = collected
        .results
        .into_iter()
        .find(|r| !r.columns.is_empty())
    else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = result.columns.iter().map(|c| c.name.clone()).collect();
    Ok(result
        .rows()
        .into_iter()
        .map(|row| {
            names
                .iter()
                .cloned()
                .zip(row.into_iter().map(Option::unwrap_or_default))
                .collect()
        })
        .collect())
}

/// Reads the file's sets, the files of set `wanted` (the last full one when
/// `None`), the server's default folders and whether `database` exists.
/// The file is read by the server, on its disk.
pub async fn restore_plan(
    session: &Arc<dyn Session>,
    path: &str,
    wanted: Option<u32>,
    database: &str,
) -> Result<RestorePlan> {
    let sets: Vec<BackupSet> = named_rows(session, &header_sql(path)?)
        .await?
        .into_iter()
        .map(|row| {
            let get = |name: &str| row.get(name).cloned().unwrap_or_default();
            BackupSet {
                position: get("Position").parse().unwrap_or(1),
                database: get("DatabaseName"),
                finished: get("BackupFinishDate"),
                full: get("BackupType") == "1",
            }
        })
        .collect();
    let mut plan = RestorePlan {
        sets,
        files: Vec::new(),
        data_folder: String::new(),
        log_folder: String::new(),
        exists: false,
    };
    let Some(set) = plan.set(wanted).cloned() else {
        return Err(Error::Config(match wanted {
            Some(position) => format!("{path} has no backup set {position}"),
            None => format!("{path} holds no full database backup"),
        }));
    };
    plan.files = named_rows(session, &file_list_sql(path, set.position)?)
        .await?
        .into_iter()
        .map(|row| {
            let get = |name: &str| row.get(name).cloned().unwrap_or_default();
            BackupFile {
                logical: get("LogicalName"),
                physical: get("PhysicalName"),
                log: get("Type") == "L",
            }
        })
        .collect();
    let folders = crate::exec::collect(session.clone(), DEFAULT_PATHS_SQL).await?;
    if let Some(row) = folders
        .results
        .first()
        .and_then(|r| r.rows().into_iter().next())
    {
        plan.data_folder = row.first().cloned().flatten().unwrap_or_default();
        plan.log_folder = row.get(1).cloned().flatten().unwrap_or_default();
    }
    plan.exists = database_exists(session, database).await?;
    Ok(plan)
}

/// Whether `database` is on the server now (`DB_ID`): read again right
/// before a restore is shown and asked, so that its `REPLACE` follows the
/// server, not what the file's plan read earlier (D-186).
pub async fn database_exists(session: &Arc<dyn Session>, database: &str) -> Result<bool> {
    let read = crate::exec::collect(
        session.clone(),
        format!("SELECT CAST(DB_ID({}) AS varchar(10))", literal(database)),
    )
    .await?;
    Ok(read
        .results
        .first()
        .and_then(|r| r.rows().into_iter().next())
        .and_then(|row| row.into_iter().next().flatten())
        .is_some())
}

/// How often a running backup or restore's progress is read.
const PROGRESS_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// Runs `sql` (a `BACKUP` or `RESTORE`) on `work`, reading its percent done
/// from `watch` (another session: the driver gives no `STATS` message while
/// the statement runs) and passing it to `on_percent`. `cancel` set sends
/// the driver's cancel to `work` and ends with [`Error::Cancelled`]. Both
/// sessions are Kerno's own, opened for this run in `master`, outside any
/// transaction.
pub async fn run_on_server(
    work: Arc<dyn Session>,
    watch: Arc<dyn Session>,
    sql: String,
    on_percent: impl Fn(f64) + Send + 'static,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let spid = crate::exec::collect(work.clone(), "SELECT CAST(@@SPID AS varchar(10))")
        .await?
        .results
        .first()
        .and_then(|r| r.rows().into_iter().next())
        .and_then(|row| row.into_iter().next().flatten())
        .unwrap_or_default();
    let running = {
        let work = work.clone();
        tokio::spawn(async move { crate::exec::collect(work, sql).await.map(drop) })
    };
    tokio::pin!(running);
    let mut tick = tokio::time::interval(PROGRESS_POLL);
    loop {
        tokio::select! {
            done = &mut running => {
                return done.map_err(|error| {
                    Error::io("the server's statement", std::io::Error::other(error))
                })?;
            }
            _ = tick.tick() => {
                if cancel.load(Ordering::Relaxed) {
                    work.cancel().await?;
                    let _ = (&mut running).await;
                    return Err(Error::Cancelled);
                }
                if let Ok(read) = crate::exec::collect(watch.clone(), progress_sql(&spid)).await
                    && let Some(percent) = read
                        .results
                        .first()
                        .and_then(|r| r.rows().into_iter().next())
                        .and_then(|row| row.into_iter().next().flatten())
                        .and_then(|text| text.parse::<f64>().ok())
                {
                    on_percent(percent);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BACPAC with sqlpackage.
// ---------------------------------------------------------------------------

/// What a BACPAC run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BacpacAction {
    /// `/Action:Export`: the database's schema and data to a file here.
    #[default]
    Export,
    /// `/Action:Import`: a file here into a new database.
    Import,
}

/// A BACPAC export or import with `sqlpackage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BacpacOptions {
    pub action: BacpacAction,
    pub database: String,
    /// The `.bacpac` file on this computer.
    pub file: std::path::PathBuf,
    /// Export: only these tables' data (`/p:TableData=schema.table`); empty
    /// is every table's.
    pub tables: Vec<String>,
    /// Export: `/p:VerifyExtraction`.
    pub verify: bool,
}

impl Default for BacpacOptions {
    fn default() -> Self {
        Self {
            action: BacpacAction::Export,
            database: String::new(),
            file: Default::default(),
            tables: Vec::new(),
            verify: true,
        }
    }
}

/// Why a BACPAC cannot be run for a connection that logs in with a password
/// or a token.
pub const BACPAC_PASSWORD: &str = "sqlpackage takes a password or a token only on its command \
     line (/SourcePassword, /TargetPassword, a connection string, /AccessToken), where any user of \
     this computer can read it in the list of running programs; it reads none from its \
     environment or from a file. Kerno does not run it with one. Back up with the server's own \
     backup, or copy the tables with Tools ▸ Copy tables to…";

/// The `sqlpackage` command of `options`. A connection that logs in with a
/// password (every SQL login, an Entra ID token) is refused in words
/// ([`BACPAC_PASSWORD`]): sqlpackage has no other way to take it. Its
/// usage data is turned off (`DACFX_TELEMETRY_OPTOUT`): nothing leaves the
/// computer.
pub fn bacpac_command(
    tool_path: &Path,
    params: &ConnectParams,
    options: &BacpacOptions,
) -> Result<ToolCommand> {
    if params.engine != Engine::SqlServer {
        return Err(Error::Unsupported(
            "a BACPAC is SQL Server's: sqlpackage reaches no other engine".into(),
        ));
    }
    if options.action == BacpacAction::Import && params.read_only {
        return Err(Error::ReadOnly(
            "an import creates a database on the server".into(),
        ));
    }
    if params
        .password
        .as_ref()
        .is_some_and(|password| !password.is_empty())
        || params.options.contains_key(AUTHENTICATION_OPTION)
    {
        return Err(Error::Unsupported(BACPAC_PASSWORD.into()));
    }
    if params.tunnel.is_some() {
        return Err(Error::Unsupported(
            "Kerno runs sqlpackage on direct connections only".into(),
        ));
    }
    // Each `/Name:value` is one word; a quote or `;` in a value is refused
    // rather than left to sqlpackage's reading of it.
    for (what, value) in [
        ("database", options.database.as_str()),
        ("host", &params.host),
    ]
    .into_iter()
    .chain(options.tables.iter().map(|table| ("table", table.as_str())))
    {
        plain(what, value)?;
    }
    let (side, short) = match options.action {
        BacpacAction::Export => ("Source", "Export"),
        BacpacAction::Import => ("Target", "Import"),
    };
    let server = match params.options.get(INSTANCE_OPTION) {
        Some(instance) if params.port == DEFAULT_PORT && !instance.trim().is_empty() => {
            format!("{}\\{}", params.host, instance.trim())
        }
        _ => format!("{},{}", params.host, params.port),
    };
    let encrypt = match params.tls.mode {
        TlsMode::Disable => "Optional",
        _ => "Mandatory",
    };
    let trust = matches!(params.tls.mode, TlsMode::Prefer | TlsMode::Require);
    if params.tls.ca_file.is_some() || params.tls.cert_file.is_some() {
        return Err(Error::Unsupported(
            "sqlpackage checks the server's certificate against this computer's authorities \
             only: it takes no CA file or client certificate"
                .into(),
        ));
    }
    let mut args = vec![
        format!("/Action:{short}"),
        format!("/{side}ServerName:{server}"),
        format!("/{side}DatabaseName:{}", options.database),
        format!("/{side}EncryptConnection:{encrypt}"),
        format!(
            "/{side}TrustServerCertificate:{}",
            if trust { "True" } else { "False" }
        ),
    ];
    let file_arg = match options.action {
        BacpacAction::Export => "TargetFile",
        BacpacAction::Import => "SourceFile",
    };
    args.push(format!("/{file_arg}:{}", options.file.display()));
    if options.action == BacpacAction::Export {
        args.push(format!(
            "/p:VerifyExtraction={}",
            if options.verify { "True" } else { "False" }
        ));
        for table in &options.tables {
            args.push(format!("/p:TableData={table}"));
        }
        args.push("/OverwriteFiles:False".into());
    }
    Ok(ToolCommand {
        program: tool_path.to_path_buf(),
        args,
        env: vec![("DACFX_TELEMETRY_OPTOUT".into(), "1".into())],
        password: None,
        stdin: None,
        stdin_parts: Vec::new(),
        sent: Default::default(),
        tunnel: None,
        script_check: None,
        files: vec![options.file.clone()],
        watch: None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::super::{ClientFamily, ScriptOptions, extra_args, script_command};
    #[cfg(unix)]
    use super::super::{ClientRoots, ClientWanted, client_for, detect_clients};
    use super::*;
    use crate::config::{Secret, TlsConfig};

    const PASSWORD: &str = "hunter2-mssql-secret";
    const ODBC: &str = "Microsoft (R) SQL Server Command Line Tool\nVersion 18.7.0001.1 Linux\n\
                        Copyright (C) 2017 Microsoft Corporation. All rights reserved.\n";
    const GO: &str = "Version: 1.8.2\n\nFlags:\n  -?  show syntax summary\n";

    fn params() -> ConnectParams {
        ConnectParams {
            engine: Engine::SqlServer,
            host: "db.example.com".into(),
            port: 51433,
            tunnel: None,
            user: "ada".into(),
            password: Some(Secret::new(PASSWORD)),
            database: Some("ignored".into()),
            file: None,
            tls: TlsConfig::default(),
            read_only: false,
            options: BTreeMap::new(),
            wallet_password: None,
        }
    }

    fn odbc() -> ToolVersion {
        parse_version(Tool::Sqlcmd, ODBC).unwrap()
    }

    fn go() -> ToolVersion {
        parse_version(Tool::Sqlcmd, GO).unwrap()
    }

    fn script(version: Option<ToolVersion>) -> ScriptOptions {
        let mut options = ScriptOptions::new(Engine::SqlServer, "shop", "/s/load.sql");
        options.tool_version = version;
        options
    }

    fn sqlcmd(params: &ConnectParams, options: &ScriptOptions) -> Result<ToolCommand> {
        script_command(Path::new("/opt/mssql-tools18/bin/sqlcmd"), params, options)
    }

    /// The password is in no argument, only in the child's environment
    /// under its name, and shown as `•••`.
    fn password_kept_out(command: &ToolCommand) {
        assert!(command.args.iter().all(|arg| !arg.contains(PASSWORD)));
        assert!(
            command
                .env
                .iter()
                .all(|(_, value)| !value.contains(PASSWORD))
        );
        assert!(!command.display().contains(PASSWORD));
        assert!(!format!("{command:?}").contains(PASSWORD));
        let (name, secret) = command.password.as_ref().unwrap();
        assert_eq!((*name, secret.expose()), ("SQLCMDPASSWORD", PASSWORD));
        // The Go one's `SQLCMDUSER=…` (the login, D-189) may come first.
        assert!(command.display().contains("SQLCMDPASSWORD=••• "));
    }

    #[test]
    fn each_tool_s_version_is_read_and_the_two_sqlcmds_told_apart() {
        let odbc = odbc();
        assert_eq!(
            (odbc.text.as_str(), odbc.number, odbc.go),
            ("sqlcmd (ODBC) 18.7.0001.1", (18, 7, 1), false)
        );
        let go = go();
        assert_eq!(
            (go.text.as_str(), go.number, go.go),
            ("sqlcmd (Go) 1.8.2", (1, 8, 2), true)
        );
        let bcp = parse_version(
            Tool::Bcp,
            "\nBCP - Bulk Copy Program for Microsoft SQL Server.\nCopyright (C) Microsoft \
             Corporation. All Rights Reserved.\nVersion: 18.7.0001.1\n",
        )
        .unwrap();
        assert_eq!(
            (bcp.text.as_str(), bcp.number),
            ("bcp 18.7.0001.1", (18, 7, 1))
        );
        let package = parse_version(Tool::SqlPackage, "170.0.94.3\n").unwrap();
        assert_eq!(
            (package.text.as_str(), package.number),
            ("sqlpackage 170.0.94.3", (170, 0, 94))
        );
        assert_eq!(
            parse_version(Tool::Sqlcmd, "Sqlcmd: '-version': Unknown Option."),
            None
        );
        assert_eq!(version_args(Tool::Sqlcmd), ["-?"]);
        assert_eq!(version_args(Tool::SqlPackage), ["/Version"]);
    }

    /// A fake SQL Server tool: a script that prints `output` whatever its
    /// arguments, and writes the arguments it was given to `<path>.args`.
    #[cfg(unix)]
    fn fake(dir: &Path, name: &str, output: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho \"$@\" > \"$0.args\"\ncat <<'END'\n{output}END\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The ODBC sqlcmd and bcp of mssql-tools18, the Go sqlcmd of
    /// Homebrew and a sqlpackage in a folder of its own: four tools, three
    /// installs, each with its version read the way its tool prints it.
    #[cfg(unix)]
    #[test]
    fn sql_server_s_clients_are_found_in_their_own_folders() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let tools18 = root.join("opt/mssql-tools18/bin");
        let odbc_path = fake(&tools18, "sqlcmd", ODBC);
        fake(
            &tools18,
            "bcp",
            "BCP - Bulk Copy Program\nVersion: 18.7.0001.1\n",
        );
        let brew = root.join("brew/Cellar/sqlcmd/1.8.2/bin");
        fake(&brew, "sqlcmd", GO);
        let package_dir = root.join("sqlpackage");
        fake(&package_dir, "sqlpackage", "170.0.94.3\n");
        let found = detect_clients(&ClientRoots {
            homebrew: vec![root.join("brew")],
            fallbacks: vec![tools18.clone()],
            added: vec![package_dir.clone()],
            ..ClientRoots::default()
        });
        let found: Vec<_> = found
            .into_iter()
            .filter(|install| install.family == ClientFamily::SqlServer)
            .collect();
        let labels: Vec<String> = found.iter().map(|install| install.label()).collect();
        assert_eq!(
            labels,
            [
                "sqlpackage 170.0.94.3 · added",
                "sqlcmd (ODBC) 18.7.0001.1 + bcp · PATH",
                "sqlcmd (Go) 1.8.2 · Homebrew",
            ]
        );
        // `-?` was asked of sqlcmd, `/Version` of sqlpackage.
        let asked = |path: PathBuf| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            std::fs::read_to_string(path.with_file_name(format!("{name}.args"))).unwrap()
        };
        assert_eq!(asked(odbc_path).trim(), "-?");
        assert_eq!(asked(package_dir.join("sqlpackage")).trim(), "/Version");
        // A script needs sqlcmd: the folder of sqlpackage alone is no choice.
        let wanted = |tool| ClientWanted {
            engine: Engine::SqlServer,
            connection_dir: None,
            default_dir: None,
            tool: Some(tool),
            server: Some((16, 0, 4325)),
        };
        let script = client_for(&found, &wanted(Tool::Sqlcmd)).unwrap();
        assert!(script.install.path(Tool::Sqlcmd).is_some());
        let package = client_for(&found, &wanted(Tool::SqlPackage)).unwrap();
        assert_eq!(package.install.dir, package_dir);
    }

    /// The whole command of each program, for each TLS level: the password
    /// only in the environment, `-b -I` always and `-X1` for the ODBC one,
    /// which is fed the file with its code page; the Go one given `-i` and
    /// the path as two words, its client commands refused whatever is asked.
    #[test]
    fn sqlcmd_s_command_for_each_program_and_tls_level() {
        let mut connection = params();
        connection.tls.mode = TlsMode::Require;
        let command = sqlcmd(&connection, &script(Some(odbc()))).unwrap();
        assert_eq!(
            command.args,
            [
                "-S",
                "tcp:db.example.com,51433",
                "-U",
                "ada",
                "-Nm",
                "-C",
                "-X1",
                "-b",
                "-I",
                "-d",
                "shop",
                "-f",
                "65001"
            ]
        );
        assert_eq!(command.stdin.as_deref(), Some(Path::new("/s/load.sql")));
        assert_eq!(command.files, [PathBuf::from("/s/load.sql")]);
        let check = command.script_check.as_ref().unwrap();
        assert_eq!(
            (check.tool, check.client_commands, check.stops),
            (Tool::Sqlcmd, true, true)
        );
        password_kept_out(&command);

        connection.tls.mode = TlsMode::Disable;
        let command = sqlcmd(&connection, &script(Some(go()))).unwrap();
        assert_eq!(
            command.args,
            [
                "-S",
                "tcp:db.example.com,51433",
                "-U",
                "ada",
                "-Ndisable",
                "-x",
                "-b",
                "-I",
                "-d",
                "shop",
                "-i",
                "/s/load.sql"
            ]
        );
        assert_eq!(command.stdin, None);
        assert_eq!(command.env, [("SQLCMDUSER".to_string(), "ada".to_string())]);
        password_kept_out(&command);
        // The Go one has no `-X1` (it would not read the password): its
        // client commands are refused even when the user allows them.
        let mut allowed = script(Some(go()));
        allowed.allow_client_commands = true;
        let check = sqlcmd(&connection, &allowed).unwrap().script_check.unwrap();
        assert!(check.client_commands);
        let mut allowed = script(Some(odbc()));
        allowed.allow_client_commands = true;
        let check = sqlcmd(&connection, &allowed).unwrap().script_check.unwrap();
        assert!(!check.client_commands);
        let odbc_off = sqlcmd(&connection, &script(Some(odbc()))).unwrap();
        assert_eq!(odbc_off.args[4], "-No");

        // Verified: no -C, the system's authorities check the certificate.
        for mode in [TlsMode::VerifyCa, TlsMode::VerifyFull] {
            connection.tls.mode = mode;
            let command = sqlcmd(&connection, &script(None)).unwrap();
            assert_eq!(command.args[4..6], ["-Nm", "-X1"]);
            assert!(!command.args.contains(&"-C".to_string()));
        }
        // A file of this computer on each system: on Windows `/ca.pem` is
        // refused earlier, as another computer's.
        let ca = if cfg!(windows) {
            r"C:\ca.pem"
        } else {
            "/ca.pem"
        };
        connection.tls.ca_file = Some(ca.into());
        let refused = sqlcmd(&connection, &script(None)).unwrap_err().to_string();
        assert!(
            refused.contains("cannot take this connection's CA file"),
            "{refused}"
        );
        connection.tls = TlsConfig::default();
        let (cert, key) = if cfg!(windows) {
            (r"C:\c.pem", r"C:\k.pem")
        } else {
            ("/c.pem", "/k.pem")
        };
        connection.tls.cert_file = Some(cert.into());
        connection.tls.key_file = Some(key.into());
        let refused = sqlcmd(&connection, &script(None)).unwrap_err().to_string();
        assert!(refused.contains("client certificate"), "{refused}");
    }

    #[test]
    fn a_named_instance_a_code_page_and_what_is_refused() {
        let mut connection = params();
        connection.port = 1433;
        connection.options.insert("instance".into(), "SALES".into());
        let mut options = script(Some(odbc()));
        options.code_page = Some(1252);
        let command = sqlcmd(&connection, &options).unwrap();
        assert_eq!(command.args[1], "tcp:db.example.com\\SALES");
        assert_eq!(command.args[command.args.len() - 2..], ["-f", "1252"]);
        // The Go one has no code page.
        options.tool_version = Some(go());
        let refused = sqlcmd(&connection, &options).unwrap_err().to_string();
        assert!(refused.contains("UTF-8 only"), "{refused}");
        // Read-only and an Entra ID token: refused in words.
        let mut read_only = params();
        read_only.read_only = true;
        assert!(matches!(
            sqlcmd(&read_only, &script(None)),
            Err(Error::ReadOnly(_))
        ));
        let mut token = params();
        token
            .options
            .insert("authentication".into(), "entra-id-token".into());
        let refused = sqlcmd(&token, &script(None)).unwrap_err().to_string();
        assert!(refused.contains("Entra ID token"), "{refused}");
        // A database read as an option.
        let mut options = script(None);
        options.database = "-Q drop".into();
        let refused = sqlcmd(&params(), &options).unwrap_err().to_string();
        assert!(refused.contains("starts with '-'"), "{refused}");
    }

    #[test]
    fn sqlcmd_s_extra_arguments_keep_off_what_is_the_run_s() {
        let family = ClientFamily::SqlServer;
        assert_eq!(
            extra_args("-l 30 -t 600 -e", family).unwrap(),
            ["-l", "30", "-t", "600", "-e"]
        );
        for refused in [
            "-P secret",
            "-Psecret",
            "-S other",
            "-U sa",
            "-d master",
            "-i /x.sql",
            "-o /x",
            "-Q 'drop'",
            "-q x",
            "-x",
            "-X",
            "-z new",
            "-Z new",
            "-E",
            "-G",
            "-C",
            "-N",
            "-F h",
            "-J c",
            "-b",
            "-D",
            "-?",
            "-",
        ] {
            assert!(extra_args(refused, family).is_err(), "{refused}");
        }
        let mut options = script(None);
        options.extra_args = "-P x".into();
        assert!(sqlcmd(&params(), &options).is_err());
        options.extra_args = "-l 30".into();
        let command = sqlcmd(&params(), &options).unwrap();
        assert_eq!(command.args[command.args.len() - 2..], ["-l", "30"]);
    }

    fn scanned(text: &str, commands: bool) -> ScriptFindings {
        scan(
            text.as_bytes(),
            Path::new("/s.sql"),
            commands,
            true,
            false,
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    #[test]
    fn the_scan_finds_sqlcmd_s_own_commands() {
        let clean = "SET NOCOUNT ON\nGO\n:setvar Db shop\nUSE [$(Db)]\n:on error exit\n\
                     SELECT exitcode, ed.col FROM t ed\nGO 2\n  :XML OFF\n";
        assert_eq!(scanned(clean, true), ScriptFindings::default());
        for (text, command) in [
            ("SELECT 1\n:r /etc/passwd\n", ":r"),
            ("  :OUT /tmp/x\n", ":OUT"),
            ("!! rm -rf /\n", "!!"),
            (":!! ls\n", ":!!"),
            ("ED\n", "ED"),
            (":Error /tmp/e\n", ":Error"),
            (":perftrace stdout\n", ":perftrace"),
            (":listvar\n", ":listvar"),
            (":serverlist\n", ":serverlist"),
            // Glued to their argument: each ran in sqlcmd 18.7 (D-182).
            (":r/tmp/x.sql\n", ":r"),
            (":R\"/tmp/x.sql\"\n", ":R"),
            (":setvar F /x.sql\n:r$(F)\n", ":r"),
            (":r-x\n", ":r"),
            (":out/tmp/x\n", ":out"),
            (":OUT\"/tmp/x\"\n", ":OUT"),
            (":out'/tmp/x'\n", ":out"),
            (":Error\"/tmp/e\"\n", ":Error"),
            (":perftrace/tmp/p\n", ":perftrace"),
        ] {
            let found = scanned(text, true).command.unwrap();
            assert_eq!(found.command, command, "{text}");
        }
        // The opt-in lifts these.
        assert_eq!(scanned(":r /x.sql\n", false).command, None);
        // A stop before the end, never lifted; one at the very end is the end.
        let stop = scanned("SELECT 1\nGO\n:EXIT\nSELECT 2\nGO\n", false)
            .stop
            .unwrap();
        assert_eq!(
            (stop.line, stop.command.as_str(), stop.lines_after),
            (3, ":EXIT", 2)
        );
        assert_eq!(scanned("SELECT 1\nGO\nquit\n\n", false).stop, None);
        assert!(scanned("exit(SELECT 1)\nSELECT 2\n", false).stop.is_some());
        // Never run, opt-in or not.
        for (text, line) in [
            ("SELECT 1\n:on error ignore\n", 2),
            (":CONNECT other -U sa\n", 1),
            (":connect\"other\"\n", 1),
        ] {
            let found = scanned(text, false);
            assert_eq!(found.never.unwrap().line, line, "{text}");
        }
        let text = never_text(
            Path::new("/s.sql"),
            &Finding {
                line: 2,
                command: ":on error ignore".into(),
            },
        );
        assert!(text.contains("go on past a failed statement"), "{text}");
        // A UTF-16 file would hide its commands.
        let utf16 = scan(
            &b"\xFF\xFE:\0r\0"[..],
            Path::new("/u.sql"),
            true,
            true,
            false,
            &AtomicBool::new(false),
        );
        assert!(utf16.unwrap_err().to_string().contains("UTF-16"));
        // A UTF-8 byte-order mark is read past.
        assert!(scanned("\u{feff}:r /x\n", true).command.is_some());
    }

    /// `check_script` refuses what the scan found, before anything runs.
    #[test]
    fn a_refused_script_is_said_before_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.sql");
        let check = |text: &str, client_commands| {
            std::fs::write(&file, text).unwrap();
            super::super::check_script(
                &super::super::ScriptCheck {
                    tool: Tool::Sqlcmd,
                    path: file.clone(),
                    version: None,
                    client_commands,
                    stops: true,
                    substitution: false,
                },
                &AtomicBool::new(false),
            )
        };
        let error = check(":out /tmp/x\n", true).unwrap_err().to_string();
        assert!(error.contains("is a sqlcmd client command"), "{error}");
        assert!(check(":out /tmp/x\n", false).is_ok());
        let error = check(":EXIT\nSELECT 1\n", false).unwrap_err().to_string();
        assert!(error.contains("stops sqlcmd there"), "{error}");
        let error = check(":on error ignore\n", false).unwrap_err().to_string();
        assert!(
            error.contains("even with client commands allowed"),
            "{error}"
        );
    }

    #[test]
    fn the_server_s_backup_and_restore_statements() {
        let mut backup = ServerBackupOptions {
            database: "shop]x".into(),
            path: "/var/opt/mssql/backup/it's.bak".into(),
            ..ServerBackupOptions::default()
        };
        assert_eq!(
            server_backup_sql(&backup).unwrap(),
            "BACKUP DATABASE [shop]]x] TO DISK = N'/var/opt/mssql/backup/it''s.bak' WITH \
             COPY_ONLY, NO_COMPRESSION, CHECKSUM, NOINIT, STATS = 5"
        );
        backup.copy_only = false;
        backup.compression = true;
        backup.checksum = false;
        backup.replace_sets = true;
        backup.path = r"D:\Backup\shop.bak".into();
        assert_eq!(
            server_backup_sql(&backup).unwrap(),
            "BACKUP DATABASE [shop]]x] TO DISK = N'D:\\Backup\\shop.bak' WITH COMPRESSION, \
             INIT, STATS = 5"
        );
        // A share is another computer: the service account would write the
        // database there, and send it its login (review of K88 S5b).
        for path in [
            "shop.bak",
            "",
            "backup/shop.bak",
            "/x\n.bak",
            "\\\\files\\share\\shop.bak",
            "//files/share/shop.bak",
            // Windows reads either separator: these are shares too (D-182).
            "/\\files\\share\\shop.bak",
            "\\/files/share/shop.bak",
            " \\\\?\\UNC\\files\\share\\shop.bak",
            "\\\\[::1]\\share\\shop.bak",
            "\\\\.\\pipe\\x",
            // Not a file of the server's own disk, by local_path's
            // allow-list (D-182): a device, a stream, Windows' namespaces.
            "C:\\Backup\\NUL",
            "D:\\Backup\\com1.bak",
            "D:\\Backup\\shop.bak:hidden",
            "C:shop.bak",
            "\\??\\UNC\\files\\share\\shop.bak",
            "/??/UNC/files/share/shop.bak",
            "~/shop.bak",
        ] {
            backup.path = path.into();
            assert!(server_backup_sql(&backup).is_err(), "{path:?}");
        }
        let restore = ServerRestoreOptions {
            database: "shop_copy".into(),
            path: "/b/shop.bak".into(),
            set: None,
            replace: true,
            checksum: true,
            moves: vec![
                FileMove {
                    logical: "shop".into(),
                    to: "/d/shop_copy.mdf".into(),
                },
                FileMove {
                    logical: "shop_log".into(),
                    to: "/l/shop_copy_log.ldf".into(),
                },
            ],
        };
        assert_eq!(
            server_restore_sql(&restore, 3, true).unwrap(),
            "RESTORE DATABASE [shop_copy] FROM DISK = N'/b/shop.bak' WITH FILE = 3, MOVE \
             N'shop' TO N'/d/shop_copy.mdf', MOVE N'shop_log' TO N'/l/shop_copy_log.ldf', \
             REPLACE, CHECKSUM, RECOVERY, STATS = 5"
        );
        // D-186: "Replace" ticked on a name the server does not hold writes
        // no REPLACE (it would only lift the check against overwriting other
        // databases' files). Mutation: `options.replace` alone (REPLACE written).
        assert_eq!(
            server_restore_sql(&restore, 3, false).unwrap(),
            "RESTORE DATABASE [shop_copy] FROM DISK = N'/b/shop.bak' WITH FILE = 3, MOVE \
             N'shop' TO N'/d/shop_copy.mdf', MOVE N'shop_log' TO N'/l/shop_copy_log.ldf', \
             CHECKSUM, RECOVERY, STATS = 5"
        );
        assert_eq!(
            header_sql("/b/it's.bak").unwrap(),
            "RESTORE HEADERONLY FROM DISK = N'/b/it''s.bak'"
        );
        assert_eq!(
            file_list_sql("/b/x.bak", 2).unwrap(),
            "RESTORE FILELISTONLY FROM DISK = N'/b/x.bak' WITH FILE = 2"
        );
        assert_eq!(
            moved_path("/var/opt/mssql/data/", "copy", "/x/shop.mdf", 0, false),
            "/var/opt/mssql/data/copy.mdf"
        );
        assert_eq!(
            moved_path(r"D:\Data", "copy", r"C:\x\shop_2.ndf", 2, false),
            r"D:\Data\copy_3.ndf"
        );
        assert_eq!(
            moved_path("/l", "copy", "/x/shop_log.ldf", 1, true),
            "/l/copy_log.ldf"
        );
        assert!(progress_sql("57; DROP").contains("session_id = 0 "));
    }

    /// sqlpackage has no way to take a password but its command line: a
    /// connection with one is refused, and without one the command turns
    /// its usage data off.
    #[test]
    fn a_bacpac_never_puts_a_password_on_the_command_line() {
        let options = BacpacOptions {
            database: "shop".into(),
            file: "/b/shop.bacpac".into(),
            tables: vec!["dbo.orders".into()],
            ..BacpacOptions::default()
        };
        let tool = Path::new("/sqlpackage");
        let refused = bacpac_command(tool, &params(), &options)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("list of running programs"), "{refused}");
        let mut token = params();
        token.password = None;
        token
            .options
            .insert("authentication".into(), "entra-id-token".into());
        assert!(bacpac_command(tool, &token, &options).is_err());
        let mut none = params();
        none.password = None;
        none.tls.mode = TlsMode::VerifyFull;
        let command = bacpac_command(tool, &none, &options).unwrap();
        assert_eq!(
            command.args,
            [
                "/Action:Export",
                "/SourceServerName:db.example.com,51433",
                "/SourceDatabaseName:shop",
                "/SourceEncryptConnection:Mandatory",
                "/SourceTrustServerCertificate:False",
                "/TargetFile:/b/shop.bacpac",
                "/p:VerifyExtraction=True",
                "/p:TableData=dbo.orders",
                "/OverwriteFiles:False",
            ]
        );
        assert_eq!(
            command.env,
            [("DACFX_TELEMETRY_OPTOUT".to_string(), "1".to_string())]
        );
        assert!(command.password.is_none());
        let mut import = options.clone();
        import.action = BacpacAction::Import;
        none.read_only = true;
        assert!(matches!(
            bacpac_command(tool, &none, &import),
            Err(Error::ReadOnly(_))
        ));
    }

    /// What sqlcmd reads is what the scan read: a code page whose bytes the
    /// scan cannot follow is refused, and so is `-f` among the extra
    /// arguments; a file with a NUL byte (UTF-16 without its mark: sqlcmd
    /// 18.7 does not guess it, and stops there) is refused; a command hidden
    /// behind a no-break space, a control character, a byte of another code
    /// page or a lone carriage return is still seen.
    #[test]
    fn the_scan_reads_what_sqlcmd_will_read() {
        let mut options = script(Some(odbc()));
        for page in [1200, 1201, 12000, 12001, 65000, 932, 936, 949, 950, 54936] {
            options.code_page = Some(page);
            let refused = sqlcmd(&params(), &options).unwrap_err().to_string();
            assert!(
                refused.contains("is not one Kerno reads"),
                "{page}: {refused}"
            );
        }
        for page in [65001, 1252, 28591, 437] {
            options.code_page = Some(page);
            assert!(sqlcmd(&params(), &options).is_ok(), "{page}");
        }
        for extra in ["-f 1200", "-f i:1200,o:65001", "-k1"] {
            assert!(
                extract_refused(extra),
                "{extra} must not change how the file is read"
            );
        }
        let utf16: Vec<u8> = ":!! ls\n"
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        let refused = scan(
            &utf16[..],
            Path::new("/u.sql"),
            true,
            true,
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err()
        .to_string();
        assert!(refused.contains("NUL byte"), "{refused}");
        for text in ["\u{a0}:r /x\n", "\x0b:r /x\n", "SELECT 1\r:r /x\n"] {
            assert!(scanned(text, true).command.is_some(), "{text:?}");
        }
        let latin1 = scan(
            &b"\xa0:r /x\n"[..],
            Path::new("/l.sql"),
            true,
            true,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(latin1.command.is_some());
    }

    fn extract_refused(extra: &str) -> bool {
        extra_args(extra, ClientFamily::SqlServer).is_err()
    }

    /// Nothing of the user's is split by the tool: the Go sqlcmd reads `-i`
    /// as a comma-separated list, and a host, login, instance or database
    /// with a connection string's or a list's separator is refused, as a
    /// BACPAC's table or database is.
    #[test]
    fn nothing_of_the_user_s_is_split_by_the_tool() {
        for path in ["/s/a,b.sql", "/s/a\"b.sql"] {
            let mut options = script(Some(go()));
            options.input = path.into();
            let refused = sqlcmd(&params(), &options).unwrap_err().to_string();
            assert!(refused.contains("list of files"), "{path}: {refused}");
            options.tool_version = Some(odbc());
            assert!(
                sqlcmd(&params(), &options).is_ok(),
                "{path}: the ODBC one reads stdin"
            );
        }
        let mut options = script(None);
        options.database = "shop;x".into();
        assert!(sqlcmd(&params(), &options).is_err());
        for (host, user, instance) in [
            ("h,1", "ada", None),
            ("db.example.com", "ada;Server=evil", None),
            ("db.example.com", "ada", Some("SALES;x")),
        ] {
            let mut connection = params();
            connection.host = host.into();
            connection.user = user.into();
            if let Some(instance) = instance {
                connection.port = 1433;
                connection
                    .options
                    .insert("instance".into(), instance.into());
            }
            let refused = sqlcmd(&connection, &script(None)).unwrap_err().to_string();
            assert!(refused.contains("its own syntax"), "{refused}");
        }
        let mut none = params();
        none.password = None;
        let options = BacpacOptions {
            database: "shop".into(),
            file: "/b/x.bacpac".into(),
            tables: vec!["dbo.t;x".into()],
            ..BacpacOptions::default()
        };
        assert!(bacpac_command(Path::new("/p"), &none, &options).is_err());
    }

    /// Every piece of a line cut by a lone carriage return is read: a
    /// harmless command first hides nothing after it.
    #[test]
    fn every_piece_of_a_line_is_read() {
        let found = scanned("GO\r:!! ls\n", true);
        assert_eq!(found.command.unwrap().command, ":!!");
        let found = scanned(":setvar a b\r:connect evil\n", false);
        assert!(found.never.is_some());
        let found = scanned("GO\r:EXIT\nSELECT 1\n", false);
        assert!(found.stop.is_some());
    }

    /// D-189: the Go sqlcmd reads any `$(NAME)` it does not know from its
    /// environment, `SQLCMDPASSWORD` included: it runs with `-x` (the ODBC
    /// one keeps `-X1`), and a script holding `$(` is never let through
    /// for it, allowance or not, in words that name the way out. Mutations:
    /// `-x` not given (the first assertion); the scan's variable check
    /// switched off (a `$(` script passes).
    #[test]
    fn the_go_sqlcmd_reads_no_variable() {
        let go_command = sqlcmd(&params(), &script(Some(go()))).unwrap();
        assert!(go_command.args.contains(&"-x".to_string()));
        assert!(!go_command.args.iter().any(|arg| arg.starts_with("-X")));
        let odbc_command = sqlcmd(&params(), &script(Some(odbc()))).unwrap();
        assert!(odbc_command.args.contains(&"-X1".to_string()));
        assert!(!odbc_command.args.contains(&"-x".to_string()));

        let go_scan = |text: &str| {
            scan(
                text.as_bytes(),
                Path::new("/s.sql"),
                false,
                true,
                true,
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        for (text, line, variable) in [
            ("SELECT '$(SQLCMDPASSWORD)';\n", 1, "$(SQLCMDPASSWORD)"),
            (":setvar Two 2\nINSERT t VALUES ($(Two))\n", 2, "$(Two)"),
            ("SELECT 1\nGO $(N)\n", 2, "$(N)"),
            ("-- $(HOME)\n", 1, "$(HOME)"),
            ("EXIT(SELECT '$(SQLCMDPASSWORD)')\n", 1, "$(SQLCMDPASSWORD)"),
        ] {
            let never = go_scan(text).never.expect(text);
            assert_eq!((never.line, never.command.as_str()), (line, variable));
        }
        assert_eq!(go_scan("SELECT '$x', '$ (y)'\n"), ScriptFindings::default());
        // The ODBC one substitutes them under `-X1`, the environment kept out.
        assert_eq!(scanned(":setvar Two 2\nSELECT $(Two)\n", true).never, None);

        let text = never_text(
            Path::new("/s.sql"),
            &Finding {
                line: 3,
                command: "$(SQLCMDPASSWORD)".into(),
            },
        );
        assert!(
            text.contains("line 3: “$(SQLCMDPASSWORD)” is a sqlcmd scripting variable")
                && text.contains("the connection's password included")
                && text.contains(":setvar has no use here")
                && text.contains("ODBC sqlcmd with “Local client…”"),
            "{text}"
        );
        // Through `check_script`, as `run` and the dialog read it.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.sql");
        std::fs::write(&file, "SELECT '$(SQLCMDPASSWORD)';\n").unwrap();
        let mut options = ScriptOptions::new(Engine::SqlServer, "shop", &file);
        options.tool_version = Some(go());
        options.allow_client_commands = true;
        let check = sqlcmd(&params(), &options).unwrap().script_check.unwrap();
        let refused = super::super::check_script(&check, &AtomicBool::new(false))
            .unwrap_err()
            .to_string();
        assert!(refused.contains("scripting variable"), "{refused}");
        options.tool_version = Some(odbc());
        let check = sqlcmd(&params(), &options).unwrap().script_check.unwrap();
        assert!(super::super::check_script(&check, &AtomicBool::new(false)).is_ok());
    }

    /// D-189: the Go sqlcmd reads `ON ERROR` without its colon (its
    /// expression is `:?ON ERROR`): `on error ignore` undid `-b` there.
    /// Refused for both programs (the ODBC one sends the line to the server,
    /// which refuses it), with or without the allowance; `on error exit`
    /// and T-SQL that starts with `ON` pass. Mutation: the `on` arm back
    /// after the colon's gate (no finding for the first two).
    #[test]
    fn on_error_without_its_colon_is_never_run() {
        for (text, line) in [
            ("on error ignore\nSELECT 1/0;\nGO\n", 1),
            ("SELECT 1\nGO\n  ON ERROR IGNORE\n", 3),
            ("on error\n", 1),
            ("ON ERROR = 1\n", 1),
        ] {
            let found = scanned(text, false);
            assert_eq!(found.never.map(|never| never.line), Some(line), "{text}");
        }
        for text in [
            "on error exit\n",
            "SELECT * FROM a JOIN b\nON a.id = b.id\n",
            "ON error_log.id = 1\n",
            "ON errors\n",
            "ONERROR ignore\n",
        ] {
            assert_eq!(scanned(text, false), ScriptFindings::default(), "{text}");
        }
    }

    /// D-189: the Go sqlcmd's `(?i)` expressions fold as Unicode does, `ſ`
    /// read as `s` and `K` (Kelvin) as `k`: `:LIſTVAR` ran as `:LISTVAR`.
    /// Mutation: the fold taken out (no finding).
    #[test]
    fn a_command_spelt_with_a_letter_that_folds_is_seen() {
        let found = scanned(":LI\u{17f}TVAR\n", true).command.unwrap();
        assert_eq!(found.command, ":LIsTVAR");
        assert!(
            scanned(":on error ignore\u{212a}\n", false).never.is_some(),
            "still refused"
        );
        assert_eq!(
            scanned(":\u{17f}etvar a b\n", true),
            ScriptFindings::default()
        );
    }

    /// What may stand before a command, as the Go sqlcmd 1.11.0 reads it:
    /// spaces and tabs only (`[ \t]*`), a UTF-8 byte-order mark at the start
    /// of the file (it decodes past it), and a NUL on an earlier line does
    /// not stop it (seen: `!!touch` ran after a line holding a NUL). Kerno
    /// refuses each of these, and what the Go one does not run (a vertical
    /// tab, a form feed, U+0085, U+2028, a byte-order mark inside the file,
    /// a lone carriage return, a no-break space before it), and a command
    /// on a last line without its line end.
    #[test]
    fn what_stands_before_a_command_hides_nothing() {
        for text in [
            "!!touch w\n",
            "!!touch w",
            " \t !!touch w\n",
            ":!!touch w\n",
            "\u{feff}!!touch w\n",
            "\x0b!!touch w\n",
            "\x0c!!touch w\n",
            "\u{85}!!touch w\n",
            "\u{2028}!!touch w\n",
            "SELECT 1\n\u{feff}!!touch w\n",
            "SELECT 2\r!!touch w\n",
            "\r!!touch w\n",
            "\u{a0}!!touch w\n",
        ] {
            let found = scanned(text, true);
            assert!(found.command.is_some(), "{text:?}");
        }
        let nul = scan(
            &b"SELECT 2\0\n!!touch w\n"[..],
            Path::new("/n.sql"),
            true,
            true,
            true,
            &AtomicBool::new(false),
        );
        assert!(nul.unwrap_err().to_string().contains("NUL byte"));
    }

    /// D-189: the Go sqlcmd reads `-i` as one CSV record: a path holding a
    /// line break opened what came before it (seen: another file ran). A
    /// control character in the path is refused for it. Mutation: the
    /// control-character test taken out (the path passes).
    #[test]
    fn a_go_script_path_with_a_line_break_is_refused() {
        for path in ["/s/a.sql\nx", "/s/a.sql\rx", "/s/a\u{85}.sql"] {
            let mut options = script(Some(go()));
            options.input = path.into();
            let refused = sqlcmd(&params(), &options).unwrap_err().to_string();
            assert!(refused.contains("line break"), "{path:?}: {refused}");
            options.tool_version = Some(odbc());
            assert!(sqlcmd(&params(), &options).is_ok(), "{path:?}");
        }
    }

    /// D-189: the login and the password are the connection's, for both
    /// programs. The Go one is given `SQLCMDUSER` (or it takes the login
    /// and password of `~/.sqlcmd/sqlconfig` over `SQLCMDPASSWORD`), and a
    /// connection without a login is refused for it; a connection without a
    /// password is refused for both (the ODBC one takes the script's first
    /// line for it). Mutations: no `SQLCMDUSER`; each refusal taken out.
    #[test]
    fn the_login_and_password_are_the_connection_s() {
        let command = sqlcmd(&params(), &script(Some(go()))).unwrap();
        assert_eq!(command.env, [("SQLCMDUSER".to_string(), "ada".to_string())]);
        assert!(
            sqlcmd(&params(), &script(Some(odbc())))
                .unwrap()
                .env
                .is_empty()
        );
        let mut nobody = params();
        nobody.user = String::new();
        let refused = sqlcmd(&nobody, &script(Some(go())))
            .unwrap_err()
            .to_string();
        assert!(refused.contains("~/.sqlcmd/sqlconfig"), "{refused}");
        for password in [None, Some(Secret::new(""))] {
            let mut connection = params();
            connection.password = password;
            for version in [Some(go()), Some(odbc()), None] {
                let refused = sqlcmd(&connection, &script(version))
                    .unwrap_err()
                    .to_string();
                assert!(
                    refused.contains("needs this connection's password"),
                    "{refused}"
                );
            }
        }
    }

    /// The extra arguments of sqlcmd are an allow-list: `-l`, `-t` and `-a`
    /// with a number, `-e` alone. Anything else is refused naming it: `/`
    /// options (Windows' ODBC sqlcmd), `--` long options (the Go one's
    /// `--input-file`, `--query`, `--password`…), a cluster (`-lP`), a value
    /// glued on (`-l30`), a lone `-` or `--`.
    #[test]
    fn sqlcmd_s_extra_arguments_are_an_allow_list() {
        let family = ClientFamily::SqlServer;
        assert!(extra_args("-l 30 -t 600 -a 8192 -e", family).is_ok());
        for refused in [
            "/P x",
            "/i /etc/x.sql",
            "/Q drop",
            "--input-file=/x.sql",
            "--input /x.sql",
            "--query x",
            "--password x",
            "--trust-server-certificate",
            "--variables a=b",
            "-lP 30",
            "-l30",
            "-l abc",
            "-l",
            "-e -V 25",
            "-m 10",
            "--",
            "-",
            "30",
        ] {
            let error = extra_args(refused, family).unwrap_err().to_string();
            assert!(error.contains("is not allowed here"), "{refused}: {error}");
        }
    }

    /// A server backup that is copy only and adds its set changes no
    /// backup chain and destroys nothing: it reads. Without copy only it
    /// resets the differential base, and replacing the file's sets destroys
    /// backups: both write (review of K88 S5b).
    #[test]
    fn a_server_backup_writes_unless_it_is_copy_only_and_adds() {
        let writes = |copy_only, replace_sets| {
            super::super::TaskSettings::ServerBackup(ServerBackupOptions {
                database: "shop".into(),
                path: "/b/shop.bak".into(),
                copy_only,
                replace_sets,
                ..ServerBackupOptions::default()
            })
            .writes()
        };
        assert!(!writes(true, false));
        assert!(writes(false, false));
        assert!(writes(true, true));
        assert!(writes(false, true));
        let default = ServerBackupOptions::default();
        assert!(default.copy_only && !default.replace_sets);
    }

    fn plan(data: &str, log: &str) -> (RestorePlan, BackupSet) {
        let set = BackupSet {
            position: 1,
            database: "src".into(),
            finished: String::new(),
            full: true,
        };
        let plan = RestorePlan {
            sets: vec![set.clone()],
            files: vec![
                BackupFile {
                    logical: "src".into(),
                    physical: "/x/src.mdf".into(),
                    log: false,
                },
                BackupFile {
                    logical: "src_log".into(),
                    physical: "/x/src_log.ldf".into(),
                    log: true,
                },
            ],
            data_folder: data.into(),
            log_folder: log.into(),
            exists: false,
        };
        (plan, set)
    }

    /// The files of a restore under a new name stay in the folders the
    /// server reported: a name that would leave them is refused, and every
    /// path is checked under its folder, on Linux and Windows servers
    /// (review of K88 S5b).
    #[test]
    fn a_restore_s_files_stay_in_the_server_s_folders() {
        let (linux, set) = plan("/var/opt/mssql/data/", "/var/opt/mssql/log");
        let moves = linux.moves(&set, "copy").unwrap();
        assert_eq!(
            moves.iter().map(|m| m.to.as_str()).collect::<Vec<_>>(),
            [
                "/var/opt/mssql/data/copy.mdf",
                "/var/opt/mssql/log/copy_log.ldf"
            ]
        );
        assert!(linux.moves(&set, "SRC").unwrap().is_empty(), "its own name");
        for name in ["../x", "a/b", "a\\b", "c:x", "x\ny", "..", ".x"] {
            let refused = linux.moves(&set, name).unwrap_err().to_string();
            assert!(refused.contains("cannot name"), "{name:?}: {refused}");
        }
        let (windows, set) = plan("D:\\Data\\", "d:\\LOG");
        let moves = windows.moves(&set, "copy").unwrap();
        assert_eq!(moves[0].to, "D:\\Data\\copy.mdf");
        assert_eq!(moves[1].to, "d:\\LOG\\copy_log.ldf");
        let (unknown, set) = plan("", "");
        assert!(unknown.moves(&set, "copy").is_err());
        assert!(under("/var/opt/mssql/data", "/var/opt/mssql/data/x.mdf"));
        assert!(!under(
            "/var/opt/mssql/data",
            "/var/opt/mssql/database/x.mdf"
        ));
        assert!(under("D:\\Data", "d:\\data\\x.mdf"));
        assert!(!under("D:\\Data", "D:\\Data\\..\\x.mdf"));
    }
}
