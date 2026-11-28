//! What `kerno connections`, `kerno schema` and `kerno query` do, without
//! the argument parser and without printing (K83, D-149): requests in, typed
//! answers or a [`Failure`] out. An MCP server is to wrap the same functions
//! (K86).
//!
//! The connection goes through the app's own path: its secret store, its
//! password files and commands, its SSH tunnels and TLS, [`Connector`]. What
//! it adds is the command line's safety: the session read-only on the server
//! unless a write is asked for, one statement a call, every statement Kerno
//! would show and ask about refused, since a command line run by an agent
//! cannot be asked.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::guard::{Access, Refused};
use crate::config::{Engine, Secret, Secrets, folder_path, parse_connection_url};
use crate::connector::{Connector, HostKeyStore};
use crate::driver::{Driver, Session};
use crate::environment::{self, EnvironmentDef};
use crate::error::{Error, describe, explain};
use crate::exec::{self, ExecEvent, Notice, RowLimit};
use crate::openssh::OpenSshEnv;
use crate::password::PasswordEnv;
use crate::result::{Column, RowBatch};
use crate::schema::{DatabaseInfo, RelationInfo, SchemaInfo, TableRef, TableStructure};
use crate::secrets::{self, SecretStore, StoreChoice};
use crate::sql::{LexRules, TokenKind, classify, lex, split_statements};
use crate::ssh::SshError;
use crate::storage::{AppPaths, SETTINGS_KEY, SavedConnection, Storage};

/// Why a command did not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The command was given wrong (exit 2).
    Usage(String),
    /// Kerno refuses it, and says what to do instead (exit 1).
    Refused(Refusal),
    /// It failed: what happened, what to do next, then the raw message
    /// (exit 1).
    Failed(String),
}

/// What the command line refuses, each with the way out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No saved connection has this name or id.
    Unknown(String),
    /// Several saved connections have this name: their names and ids.
    Ambiguous(String, Vec<(String, String)>),
    /// The SQL holds this many statements.
    Several(usize),
    /// The statement is not known to be a read, and `--write` was not given.
    Writes,
    /// With `--write`: not a write the command line understands.
    NotUnderstood,
    /// An `UPDATE` or `DELETE` whose `WHERE` holds for every row.
    EveryRow,
    /// The statement can lose data at once.
    Destructive,
    /// `--write` on a connection flagged read-only.
    ReadOnly(String),
    /// `--write` where the environment (its name) asks before statements run.
    Environment(String),
    /// The connection asks for its password each time.
    AsksPassword(String),
    /// A comment MySQL or MariaDB runs, or a hint that changes a setting.
    ServerComment,
    /// A control character a server may read otherwise than Kerno.
    ControlCharacter,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(name) => write!(
                f,
                "No saved connection is named “{name}”, and it is not a connection id or a URL.\n\
                 `kerno connections` lists the saved connections."
            ),
            Self::Ambiguous(name, found) => {
                write!(
                    f,
                    "Several saved connections are named “{name}”: give the id of the one you mean."
                )?;
                for (name, id) in found {
                    write!(f, "\n  {name}  {id}")?;
                }
                Ok(())
            }
            Self::Several(count) => write!(
                f,
                "The SQL holds {count} statements, and `kerno query` runs one statement a call.\n\
                 Run them one by one, or run the script in Kerno."
            ),
            Self::Writes => write!(
                f,
                "Kerno cannot tell that this statement only reads, and `kerno query` runs \
                 read-only.\n\
                 Add --write to run it (refused all the same on a read-only connection, or where \
                 the connection's environment asks first)."
            ),
            Self::NotUnderstood => write!(
                f,
                "Kerno cannot tell what this statement changes: run it in Kerno.\n\
                 With --write, the command line runs an INSERT, an UPDATE or a DELETE with a WHERE, \
                 a MERGE, or a CREATE of a table, an index, a view, a sequence or a schema."
            ),
            Self::EveryRow => write!(
                f,
                "This statement's WHERE holds for every row, so it changes them all: Kerno shows \
                 such a statement and asks first, which a command line cannot.\n\
                 Run it in Kerno, or give a WHERE that picks the rows."
            ),
            Self::Destructive => write!(
                f,
                "This statement can remove data for good (a DROP, a TRUNCATE, an ALTER, or a DELETE \
                 or UPDATE without a WHERE). Kerno shows such a statement and asks first, which a \
                 command line cannot: it is refused, with --write too.\n\
                 Run it in Kerno, which shows it and asks."
            ),
            Self::ReadOnly(name) => write!(
                f,
                "Connection “{name}” is read-only in Kerno: it refuses writes, with --write too.\n\
                 Run reads without --write, or turn read-only off in the connection's settings in \
                 Kerno."
            ),
            Self::Environment(environment) => write!(
                f,
                "This connection's environment ({environment}) asks for a confirmation before a \
                 statement runs: run it in Kerno.\n\
                 Reads run without --write."
            ),
            Self::AsksPassword(name) => write!(
                f,
                "Connection “{name}” asks for its password each time, and a command line cannot \
                 ask.\n\
                 Give it on standard input with --password-stdin (the first line), or save it in \
                 the connection's settings in Kerno."
            ),
            Self::ServerComment => write!(
                f,
                "This statement holds a comment the server runs (/*! … */, /*M! … */) or a hint \
                 that changes a setting (/*+ SET_VAR(…) */): the command line does not run it.\n\
                 Write it without that comment, or run it in Kerno."
            ),
            Self::ControlCharacter => write!(
                f,
                "The SQL holds a control character (other than a tab or a line break) outside a \
                 string, which a server may read otherwise than Kerno does: MySQL ends a `--` \
                 comment at one.\n\
                 Remove it, or run the statement in Kerno."
            ),
        }
    }
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage(text) | Self::Failed(text) => f.write_str(text),
            Self::Refused(refusal) => refusal.fmt(f),
        }
    }
}

/// What the command line reads of Kerno's data: the saved connections, the
/// environments, the secret store. It saves nothing of its own there, but
/// opening the store does what it does for the app (created on a first run,
/// an older one brought up to date, with its backup), and reading a secret
/// may move it between Kerno's file and the system's store as Settings ▸
/// Passwords says, as the app does.
pub struct Kerno {
    pub paths: AppPaths,
    pub connections: Vec<SavedConnection>,
    pub environments: Vec<EnvironmentDef>,
    /// What the table format prints for NULL (Settings ▸ Grid).
    pub null_text: String,
    store: Arc<dyn SecretStore>,
}

/// The app's settings the command line follows; the rest is the app's.
#[derive(Deserialize, Default)]
#[serde(default)]
struct StoredSettings {
    environments: Vec<EnvironmentDef>,
    secret_store: StoreChoice,
    null_text: String,
}

impl Kerno {
    /// Opens Kerno's data where the app keeps it (`KERNO_DATA_DIR` when set).
    pub fn open() -> Result<Self, Failure> {
        let failed = |what: &str, error: &dyn std::fmt::Display| {
            Failure::Failed(format!("Kerno's data could not be read ({what}).\n{error}"))
        };
        let paths = AppPaths::locate().map_err(|error| failed("no data folder", &error))?;
        let storage = Storage::open(&paths.database())
            .map_err(|error| failed("its database did not open", &error))?;
        let connections = storage
            .connections()
            .map_err(|error| failed("the saved connections", &error))?;
        // Settings that cannot be read are the defaults, as in the app.
        let settings: StoredSettings = storage
            .setting(SETTINGS_KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        let null_text = match settings.null_text.trim().is_empty() {
            true => "NULL".to_string(),
            false => settings.null_text,
        };
        Ok(Self {
            store: secrets::app_store(settings.secret_store, &paths.data_dir),
            environments: environment::with_builtins(settings.environments),
            connections,
            null_text,
            paths,
        })
    }

    /// The connection `wanted` names: an id, a name (exact, then ignoring
    /// case when only one matches), or a connection URL, which is the saved
    /// connection to the same server and database when there is one, as
    /// `kerno <url>` opens it. A URL's password is for this run only.
    pub fn find(&self, wanted: &str) -> Result<Target, Failure> {
        if wanted.contains("://") {
            let url =
                parse_connection_url(wanted).map_err(|error| Failure::Usage(error.to_string()))?;
            let (unsaved, url_secrets) = crate::instance::unsaved_connection(&url);
            let saved = self
                .connections
                .iter()
                .find(|saved| crate::instance::same_target(&saved.config, &unsaved.config));
            return Ok(match saved {
                Some(saved) => Target {
                    saved: saved.clone(),
                    unsaved: false,
                    url_password: url_secrets.password,
                },
                None => Target {
                    saved: unsaved,
                    unsaved: true,
                    url_password: url_secrets.password,
                },
            });
        }
        let found = |saved: &SavedConnection| Target {
            saved: saved.clone(),
            unsaved: false,
            url_password: None,
        };
        if let Some(saved) = self.connections.iter().find(|saved| saved.id == wanted) {
            return Ok(found(saved));
        }
        let exact: Vec<&SavedConnection> = (self.connections.iter())
            .filter(|saved| saved.config.name == wanted)
            .collect();
        let matching = match exact.is_empty() {
            false => exact,
            true => (self.connections.iter())
                .filter(|saved| saved.config.name.to_lowercase() == wanted.to_lowercase())
                .collect(),
        };
        match matching.as_slice() {
            [] => Err(Refusal::Unknown(wanted.to_string()).into()),
            [saved] => Ok(found(saved)),
            several => Err(Refusal::Ambiguous(
                wanted.to_string(),
                (several.iter())
                    .map(|saved| (saved.config.name.clone(), saved.id.clone()))
                    .collect(),
            )
            .into()),
        }
    }

    /// Why `--write` is refused on `target` before anything is sent, or
    /// `None`: a read-only connection, or an environment whose rules ask
    /// before statements run (confirm every execution, ask twice before a
    /// write) and the built-in production whatever its rules. "Confirm data
    /// edits" is not one of them: Kerno always asks before grid edits, a
    /// command line makes none, and the rule is on for local too.
    pub fn write_refusal(&self, target: &Target) -> Option<Refusal> {
        let config = &target.saved.config;
        if config.read_only {
            return Some(Refusal::ReadOnly(config.name.clone()));
        }
        let environment = environment::environment(&self.environments, &config.environment);
        let asks = environment.rules.confirm_execute || environment.rules.confirm_writes_twice;
        (asks || environment.id == environment::PRODUCTION)
            .then(|| Refusal::Environment(environment.name.clone()))
    }

    /// The secrets `target` connects with: a password given on standard
    /// input, else its URL's, else the saved ones (read once). Refused when
    /// the connection asks for its password each time and none was given.
    pub fn secrets(&self, target: &Target, password: Option<Secret>) -> Result<Secrets, Failure> {
        let mut secrets = match target.unsaved {
            true => Secrets::default(),
            false => {
                secrets::stored_secrets(self.store.as_ref(), &target.saved).map_err(|error| {
                    Failure::Failed(format!(
                        "The saved password of “{}” could not be read.\n{error}",
                        target.saved.config.name
                    ))
                })?
            }
        };
        if let Some(password) = password.or_else(|| target.url_password.clone()) {
            secrets.password = Some(password);
        }
        if target.saved.config.asks_for_password(&secrets) {
            return Err(Refusal::AsksPassword(target.saved.config.name.clone()).into());
        }
        Ok(secrets)
    }

    /// What `kerno connections` lists.
    pub fn summaries(&self) -> Vec<ConnectionSummary> {
        self.connections.iter().map(ConnectionSummary::of).collect()
    }

    /// Opens a session on `target` in `database` (the connection's own when
    /// `None`), read-only on the server unless `write`, the way a
    /// connection flagged read-only opens. Unknown SSH host keys are not
    /// trusted here: the app asks about them.
    pub async fn connect(
        &self,
        drivers: &[Arc<dyn Driver>],
        target: &Target,
        secrets: Secrets,
        write: bool,
        database: Option<&str>,
    ) -> Result<Open, Failure> {
        let mut config = target.saved.config.clone();
        config.read_only |= !write;
        let driver = drivers
            .iter()
            .find(|driver| driver.engines().contains(&config.engine))
            .cloned()
            .ok_or_else(|| {
                Failure::Failed(format!(
                    "This build has no driver for {}.",
                    config.engine.label()
                ))
            })?;
        let host_keys = HostKeyStore::for_kerno(
            self.paths.known_hosts(),
            crate::home::known_hosts(),
            None,
            OpenSshEnv::of_this_computer(),
            Some(PasswordEnv::of_this_computer()),
        );
        let opened = async {
            let connector = Connector::open(driver, config.clone(), secrets, &host_keys).await?;
            let session = connector.session(database).await?;
            Ok::<_, Error>(Open { connector, session })
        };
        opened
            .await
            .map_err(|error| connect_failure(&error, &target.saved))
    }
}

/// A connection to run a command on.
#[derive(Debug, Clone)]
pub struct Target {
    pub saved: SavedConnection,
    /// Opened from a URL that no saved connection matches.
    pub unsaved: bool,
    url_password: Option<Secret>,
}

/// An open connection: its route and one session.
pub struct Open {
    pub connector: Connector,
    pub session: Arc<dyn Session>,
}

/// A connection failure in the plain words of [`explain`], with what the
/// command line can do where the app would ask.
fn connect_failure(error: &Error, saved: &SavedConnection) -> Failure {
    let instead = match error {
        Error::PasswordRequired => Some(
            "The server asks for a password and none is saved: give it with --password-stdin, or \
             save it in Kerno.",
        ),
        Error::Ssh(ssh) => match ssh.as_ref() {
            SshError::UnknownHostKey { .. } => Some(
                "Connect once in Kerno, which shows the server's key and asks whether to trust it.",
            ),
            SshError::Passphrase { .. } => Some(
                "The SSH key needs its passphrase: load it with ssh-add, or save the passphrase in \
                 the connection's settings in Kerno.",
            ),
            SshError::PasswordMissing => Some(
                "The SSH password is asked each time: save it in the connection's settings in Kerno.",
            ),
            _ => None,
        },
        _ => None,
    };
    let explained = explain(&error.to_string(), &saved.config);
    let mut lines = vec![format!(
        "Connection “{}”: {}",
        saved.config.name, explained.headline
    )];
    lines.extend(instead.map(str::to_string));
    if instead.is_none() && !explained.next_step.is_empty() {
        lines.push(explained.next_step);
    }
    if explained.raw != explained.headline {
        lines.push(explained.raw);
    }
    Failure::Failed(lines.join("\n"))
}

/// A saved connection as `kerno connections` lists it: never a password, a
/// passphrase, a key, a driver option or a password command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionSummary {
    pub name: String,
    pub id: String,
    pub engine: Engine,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// The database file, for a file engine.
    pub file: Option<String>,
    pub database: Option<String>,
    pub user: Option<String>,
    /// The environment's id.
    pub environment: String,
    pub read_only: bool,
    pub folder: Option<String>,
}

impl ConnectionSummary {
    fn of(saved: &SavedConnection) -> Self {
        let config = &saved.config;
        let server = !config.engine.is_file();
        Self {
            name: config.name.clone(),
            id: saved.id.clone(),
            engine: config.engine,
            host: server.then(|| config.host.clone()),
            port: server.then_some(config.port),
            file: (config.file.as_ref()).map(|file| file.display().to_string()),
            database: config
                .database
                .clone()
                .filter(|database| !database.is_empty()),
            user: (server && !config.user.is_empty()).then(|| config.user.clone()),
            environment: config.environment.clone(),
            read_only: config.read_only,
            folder: config.group.as_deref().and_then(folder_path),
        }
    }
}

/// The single statement of `sql`, when the command line may run it:
/// refused when it holds several, when it can lose data at once (whatever
/// the flags), when it is not known to be a read without `write`, and when
/// it is not a write the command line understands with it
/// ([`super::guard`]). Read with the engine's own rules, as the app reads
/// it, and with each of [`readings`]: it runs only when every reading lets
/// it.
pub fn statement(sql: &str, engine: Engine, write: bool) -> Result<Checked, Failure> {
    let spans = split_statements(sql, LexRules::of(engine));
    let span = match spans.as_slice() {
        [] => return Err(Failure::Usage("the SQL holds no statement".into())),
        [span] => span,
        several => return Err(Refusal::Several(several.len()).into()),
    };
    let text = span.text(sql);
    let mut writes = false;
    for rules in readings(engine) {
        writes |= checked_as(text, engine, rules, write)? == Access::Write;
    }
    Ok(Checked {
        sql: text.to_string(),
        writes,
    })
}

/// A statement the command line may run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The statement, as it is sent.
    pub sql: String,
    /// It writes: the session opens read-write. A read opens read-only on
    /// the server, with `--write` too, so that a function it calls cannot
    /// write either.
    pub writes: bool,
}

/// The ways a server may read a statement: the engine's rules, and those
/// its settings make, which the command line cannot see before it runs
/// (PostgreSQL's `standard_conforming_strings = off`, MySQL's
/// `NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES`, set for the server or in the
/// connection's options). Under one of them a quote Kerno reads as escaped
/// ends a string, and the rest of the text is SQL to the server.
fn readings(engine: Engine) -> Vec<LexRules> {
    let rules = LexRules::of(engine);
    let escapes = |backslash_escapes| LexRules {
        backslash_escapes,
        ..rules
    };
    let names = |rules: LexRules| LexRules {
        double_quoted_strings: false,
        ..rules
    };
    match engine {
        Engine::Postgres => vec![rules, escapes(true)],
        Engine::MySql | Engine::MariaDb => {
            vec![rules, escapes(false), names(rules), names(escapes(false))]
        }
        Engine::Sqlite => vec![rules],
    }
}

/// [`statement`]'s checks of `text`, one statement already, read with
/// `rules`.
fn checked_as(text: &str, engine: Engine, rules: LexRules, write: bool) -> Result<Access, Failure> {
    // Several statements after all (`DELIMITER` kept them in one, or this
    // reading ends a string where Kerno's does not): the drivers send the
    // text whole, and the server runs every one.
    let statements = split_statements(text, rules).len();
    if statements > 1 {
        return Err(Refusal::Several(statements).into());
    }
    // Outside a string or a quoted name, servers read a control character
    // otherwise than Kerno: MySQL ends a `--` comment at any of them,
    // PostgreSQL at a carriage return (Kerno only at a line feed), and both
    // take a vertical tab for a space. A tab, a line feed and the `\r` of a
    // Windows line end (`\r\n`) are read alike everywhere.
    let quoted: Vec<std::ops::Range<usize>> = (lex(text, rules).into_iter())
        .filter(|token| matches!(token.kind, TokenKind::String | TokenKind::QuotedIdent))
        .map(|token| token.range)
        .collect();
    let raw = text.char_indices().any(|(at, c)| {
        let alike = matches!(c, '\t' | '\n') || (c == '\r' && text[at + 1..].starts_with('\n'));
        c.is_control() && !alike && !quoted.iter().any(|range| range.contains(&at))
    });
    if raw {
        return Err(Refusal::ControlCharacter.into());
    }
    let class = classify(text, rules);
    if class.destructive {
        return Err(Refusal::Destructive.into());
    }
    // The command line's own rule, stricter than the app's (which asks).
    let refusal = |refused| match refused {
        Refused::MayWrite => Refusal::Writes,
        Refused::NotUnderstood => Refusal::NotUnderstood,
        Refused::EveryRow => Refusal::EveryRow,
        Refused::ServerComment => Refusal::ServerComment,
    };
    super::guard::check(text, &class, engine, rules, write)
        .map_err(|refused| refusal(refused).into())
}

/// What `kerno schema` is asked: each level needs the ones above it, the
/// connection's own database and schema standing in for those not given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaRequest {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table: Option<String>,
}

/// What `kerno schema` answers, level by level, as the schema tree shows it.
#[derive(Debug, Clone)]
pub enum SchemaAnswer {
    /// The databases the connection shows (Database ▸ "Databases shown"),
    /// and the one it opens on.
    Databases {
        default: Option<String>,
        databases: Vec<DatabaseInfo>,
    },
    /// The schemas of a database (PostgreSQL).
    Schemas {
        database: Option<String>,
        schemas: Vec<SchemaInfo>,
    },
    /// The tables and views of a schema, or of a database on engines
    /// without schemas.
    Relations {
        schema: String,
        relations: Vec<RelationInfo>,
    },
    /// A table's or view's columns, indexes and foreign keys.
    Table {
        table: TableRef,
        structure: TableStructure,
    },
}

/// Reads one level of the schema tree on `session`, opened in the
/// request's database.
pub async fn schema(
    session: &Arc<dyn Session>,
    target: &Target,
    request: &SchemaRequest,
) -> Result<SchemaAnswer, Failure> {
    let has_schemas = session.dialect().has_schemas();
    if request.schema.is_some() && !has_schemas {
        return Err(Failure::Usage(format!(
            "{} has no schemas inside a database: give --database instead of --schema",
            session.engine().label()
        )));
    }
    let failed = |error: Error| sql_failure(&error);
    // The schema a table is in, or the one listed: the request's, else the
    // database itself where there are no schemas, else the session's own.
    let schema = || {
        request
            .schema
            .clone()
            .or_else(|| (!has_schemas).then(|| request.database.clone()).flatten())
            .or_else(|| match has_schemas {
                true => session.schema(),
                false => session.database(),
            })
    };
    let no_schema = || {
        Failure::Failed(
            "The connection opened in no schema: give --schema (or --database where there are \
             no schemas)."
                .into(),
        )
    };
    if let Some(table) = &request.table {
        let table = TableRef::new(schema().ok_or_else(no_schema)?, table.clone());
        let structure = session.table_structure(&table).await.map_err(failed)?;
        if structure.columns.is_empty() {
            return Err(Failure::Failed(format!(
                "No table or view “{}” in “{}”.\n`kerno schema` with the same --database and \
                 --schema lists them.",
                table.name, table.schema
            )));
        }
        return Ok(SchemaAnswer::Table { table, structure });
    }
    if request.schema.is_some() || (request.database.is_some() && !has_schemas) {
        let schema = schema().ok_or_else(no_schema)?;
        let objects = session.objects(&schema).await.map_err(failed)?;
        return Ok(SchemaAnswer::Relations {
            schema,
            relations: objects.relations,
        });
    }
    if request.database.is_some() {
        let schemas = session.schemas().await.map_err(failed)?;
        return Ok(SchemaAnswer::Schemas {
            database: session.database(),
            schemas,
        });
    }
    let listed = session.databases().await.map_err(failed)?;
    let default = (target.saved.config.database.clone())
        .filter(|database| !database.is_empty())
        .or_else(|| session.database());
    let databases = (target.saved.config.databases_shown)
        .shown(&listed, default.as_deref())
        .into_iter()
        .cloned()
        .collect();
    Ok(SchemaAnswer::Databases { default, databases })
}

/// What `kerno query` is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRequest {
    /// One statement, checked by [`statement`].
    pub sql: String,
    /// The most rows kept.
    pub max_rows: u64,
    /// When the statement is cancelled on the server.
    pub deadline: Option<Instant>,
}

/// How many rows a result left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// None: every row is kept.
    Nothing,
    /// This many: a statement that writes runs to its end, its rows
    /// counted.
    Counted(u64),
    /// Some: a read is stopped on the server once it has more rows than
    /// kept.
    More,
}

/// What a statement returned: its first result set, at most
/// [`QueryRequest::max_rows`] rows of it.
#[derive(Debug, Default)]
pub struct Rows {
    pub columns: Arc<[Column]>,
    /// The rows; the last batch may hold more than are kept.
    pub batches: Vec<RowBatch>,
    /// How many rows of `batches` are kept.
    pub kept: u64,
    pub left_out: Option<LeftOut>,
    /// The count the server reported (rows changed, for a write).
    pub rows_affected: Option<u64>,
    pub notices: Vec<Notice>,
}

/// How long a stopped statement may take to end on the server.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Runs one statement on `session` and keeps the first `max_rows` rows of
/// its first result set. A read with more rows is stopped on the server
/// once the row past the last kept one arrives; a write runs to its end
/// (stopping it would undo it) and its other rows are counted. `cancel`
/// (Ctrl-C) or the deadline stop it on the server; it has ended there when
/// this returns.
pub async fn query(
    session: &Arc<dyn Session>,
    request: &QueryRequest,
    cancel: impl Future<Output = ()>,
) -> Result<Rows, Failure> {
    let deadline = async {
        match request.deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(cancel, deadline);
    // The server reads the text first: what it does not take as one
    // statement never runs, however Kerno read it (D-149).
    let stopped = |why: &str| Failure::Failed(format!("{why}: the statement did not run."));
    let checked = tokio::select! {
        checked = session.one_statement(&request.sql) => checked,
        () = &mut cancel => {
            let _ = session.cancel().await;
            return Err(stopped("Cancelled"));
        }
        () = &mut deadline => {
            let _ = session.cancel().await;
            return Err(stopped("--timeout passed while the server read it"));
        }
    };
    checked.map_err(|error| {
        Failure::Failed(format!(
            "The server refused this statement before it ran (it reads each one first, and the \
             command line runs only what it takes as one statement):\n{}",
            describe(&error)
        ))
    })?;
    let writes = classify(&request.sql, session.dialect().lex_rules()).writes;
    let limit = match writes {
        true => RowLimit::All,
        false => RowLimit::Rows(request.max_rows.saturating_add(1)),
    };
    let mut execution = exec::run(session.clone(), request.sql.clone(), limit);
    let mut rows = Rows::default();
    let mut first_done = false;
    let mut seen: u64 = 0;
    loop {
        let event = tokio::select! {
            event = execution.next() => event,
            () = &mut cancel => {
                stop(session, &mut execution).await;
                return Err(Failure::Failed(
                    "Cancelled: the statement was stopped on the server.".into(),
                ));
            }
            () = &mut deadline => {
                stop(session, &mut execution).await;
                return Err(Failure::Failed(
                    "The statement ran past --timeout and was stopped on the server.\n\
                     Give a longer --timeout, or make the statement do less."
                        .into(),
                ));
            }
        };
        match event {
            None => break,
            Some(ExecEvent::Columns(columns)) if !first_done => rows.columns = columns,
            Some(ExecEvent::Rows(batch)) if !first_done => {
                let count = batch.row_count() as u64;
                let before = seen;
                seen += count;
                if before < request.max_rows {
                    rows.batches.push(batch);
                }
                rows.kept = seen.min(request.max_rows);
                if !writes && seen > request.max_rows {
                    rows.left_out = Some(LeftOut::More);
                    stop(session, &mut execution).await;
                    break;
                }
            }
            Some(ExecEvent::Complete { rows_affected }) if !first_done => {
                rows.rows_affected = rows_affected;
                first_done = true;
            }
            // Later result sets (a procedure's) are not kept.
            Some(ExecEvent::Columns(_) | ExecEvent::Rows(_) | ExecEvent::Complete { .. }) => {}
            Some(ExecEvent::Notice(notice)) => rows.notices.push(notice),
            Some(ExecEvent::Finished(result)) => {
                result.map_err(|error| sql_failure(&error))?;
                break;
            }
        }
    }
    if rows.left_out.is_none() {
        rows.left_out = Some(match seen.saturating_sub(request.max_rows) {
            0 => LeftOut::Nothing,
            more => LeftOut::Counted(more),
        });
    }
    Ok(rows)
}

/// Stops the running statement on the server and waits until the driver
/// says it ended there, the rows still on their way read and dropped.
async fn stop(session: &Arc<dyn Session>, execution: &mut exec::Execution) {
    let _ = session.cancel().await;
    execution.request_all();
    let ended = async {
        while let Some(event) = execution.next().await {
            if matches!(event, ExecEvent::Finished(_)) {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(STOP_WAIT, ended).await;
}

/// A server error as Kerno shows it: the message, then its detail and hint.
fn sql_failure(error: &Error) -> Failure {
    Failure::Failed(describe(error).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionConfig;

    fn kerno(connections: Vec<SavedConnection>) -> Kerno {
        Kerno {
            paths: AppPaths {
                data_dir: std::env::temp_dir(),
                config_dir: std::env::temp_dir(),
            },
            connections,
            environments: environment::builtin_environments(),
            null_text: "NULL".into(),
            store: Arc::new(secrets::MemorySecretStore::default()),
        }
    }

    fn saved(id: &str, name: &str) -> SavedConnection {
        let mut config = ConnectionConfig::new(Engine::Postgres);
        config.name = name.into();
        config.host = "localhost".into();
        config.user = "ada".into();
        SavedConnection {
            id: id.into(),
            config,
        }
    }

    fn refused(result: Result<impl std::fmt::Debug, Failure>) -> Refusal {
        match result {
            Err(Failure::Refused(refusal)) => refusal,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn finds_by_id_name_then_case() {
        let kerno = kerno(vec![
            saved("1", "Shop"),
            saved("2", "shop"),
            saved("3", "Stats"),
            saved("4", "Twice"),
            saved("5", "twice"),
        ]);
        assert_eq!(kerno.find("3").unwrap().saved.id, "3");
        assert_eq!(kerno.find("shop").unwrap().saved.id, "2");
        assert_eq!(kerno.find("STATS").unwrap().saved.id, "3");
        assert_eq!(
            refused(kerno.find("TWICE")),
            Refusal::Ambiguous(
                "TWICE".into(),
                vec![("Twice".into(), "4".into()), ("twice".into(), "5".into())]
            )
        );
        assert_eq!(
            refused(kerno.find("nothing")),
            Refusal::Unknown("nothing".into())
        );
    }

    #[test]
    fn a_url_is_the_saved_connection_it_names_or_a_new_one() {
        let mut shop = saved("1", "Shop");
        shop.config.database = Some("shop".into());
        let kerno = kerno(vec![shop]);
        let found = kerno.find("postgres://ada@localhost:5432/shop").unwrap();
        assert_eq!(found.saved.id, "1");
        assert!(!found.unsaved);
        let other = kerno
            .find("postgres://ada:pw@localhost:5432/other")
            .unwrap();
        assert!(other.unsaved);
        let secrets = kerno.secrets(&other, None).unwrap();
        assert_eq!(secrets.password.as_ref().map(Secret::expose), Some("pw"));
        // Without a password, the URL's connection asks for one.
        let asking = kerno.find("postgres://ada@localhost/other").unwrap();
        assert!(matches!(
            refused(kerno.secrets(&asking, None)),
            Refusal::AsksPassword(_)
        ));
        let given = kerno.secrets(&asking, Some(Secret::new("typed"))).unwrap();
        assert_eq!(given.password.as_ref().map(Secret::expose), Some("typed"));
        assert!(matches!(
            kerno.find("ftp://host/db"),
            Err(Failure::Usage(_))
        ));
    }

    #[test]
    fn asks_each_time_is_refused_without_a_password() {
        let mut asking = saved("1", "Asking");
        asking.config.save_password = false;
        let kerno = kerno(vec![asking]);
        let target = kerno.find("Asking").unwrap();
        assert_eq!(
            refused(kerno.secrets(&target, None)),
            Refusal::AsksPassword("Asking".into())
        );
        assert!(kerno.secrets(&target, Some(Secret::new("pw"))).is_ok());
    }

    #[test]
    fn write_is_refused_where_kerno_would_ask() {
        let mut read_only = saved("1", "Read only");
        read_only.config.read_only = true;
        let mut production = saved("2", "Prod");
        production.config.environment = environment::PRODUCTION.into();
        let mut staging = saved("3", "Staging");
        staging.config.environment = environment::STAGING.into();
        let mut asking = saved("4", "Asking");
        asking.config.environment = "careful".into();
        let mut kerno = kerno(vec![
            read_only,
            production,
            staging,
            asking,
            saved("5", "Local"),
        ]);
        let mut careful = kerno.environments[0].clone();
        careful.id = "careful".into();
        careful.name = "Careful".into();
        careful.rules.confirm_execute = true;
        kerno.environments.push(careful);
        // Production refuses even with its confirmations turned off.
        let production = kerno
            .environments
            .iter_mut()
            .find(|def| def.id == "production");
        let production = production.unwrap();
        production.rules.confirm_execute = false;
        production.rules.confirm_writes_twice = false;
        let refusal = |name: &str| kerno.write_refusal(&kerno.find(name).unwrap());
        assert_eq!(
            refusal("Read only"),
            Some(Refusal::ReadOnly("Read only".into()))
        );
        assert_eq!(
            refusal("Prod"),
            Some(Refusal::Environment("Production".into()))
        );
        assert_eq!(
            refusal("Asking"),
            Some(Refusal::Environment("Careful".into()))
        );
        // Local and staging confirm data edits only, which Kerno always does.
        assert_eq!(refusal("Staging"), None);
        assert_eq!(refusal("Local"), None);
    }

    #[test]
    fn statements_are_checked_before_anything_is_sent() {
        let ok = |sql: &str, write| statement(sql, Engine::Postgres, write);
        assert_eq!(ok("  select 1 ;\n", false).unwrap().sql, "select 1");
        assert_eq!(
            refused(ok("select 1; select 2", false)),
            Refusal::Several(2)
        );
        assert_eq!(
            refused(ok("insert into t values (1)", false)),
            Refusal::Writes
        );
        assert!(ok("insert into t values (1)", true).is_ok());
        for destructive in [
            "drop table t",
            "truncate t",
            "delete from t",
            "update t set a = 1",
            "alter table t drop column a",
        ] {
            assert_eq!(
                refused(ok(destructive, true)),
                Refusal::Destructive,
                "{destructive}"
            );
        }
        assert!(ok("delete from t where id = 1", true).is_ok());
        // The command line's own guard, on top of the classifier.
        assert_eq!(refused(ok("call p()", false)), Refusal::Writes);
        assert_eq!(refused(ok("call p()", true)), Refusal::NotUnderstood);
        assert_eq!(
            refused(ok("delete from t where 1 = 1", true)),
            Refusal::EveryRow
        );
        assert!(matches!(ok(" -- nothing\n", false), Err(Failure::Usage(_))));
        // MySQL's own rules: a `#` comment, then a write.
        assert_eq!(
            refused(statement(
                "# note\ninsert into t values (1)",
                Engine::MySql,
                false
            )),
            Refusal::Writes
        );
    }

    /// A read is sent to a read-only session, with `--write` too: only a
    /// write the guard understands opens one that writes.
    #[test]
    fn only_a_write_opens_a_session_that_writes() {
        let writes = |sql: &str, engine| statement(sql, engine, true).unwrap().writes;
        assert!(!writes("select nextval('s')", Engine::Postgres));
        assert!(!writes("pragma table_info(t)", Engine::Sqlite));
        assert!(!writes("select 1", Engine::MySql));
        assert!(writes("insert into t values (1)", Engine::Postgres));
        assert!(writes("delete from t where id = 1", Engine::MariaDb));
        assert!(
            !statement("select 1", Engine::Postgres, false)
                .unwrap()
                .writes
        );
    }

    /// A text Kerno reads as one statement that a server runs as several,
    /// or reads otherwise: refused.
    #[test]
    fn what_a_server_may_read_otherwise_is_refused() {
        let refusal = |sql: &str, engine, write| refused(statement(sql, engine, write));
        let (pg, my, maria) = (Engine::Postgres, Engine::MySql, Engine::MariaDb);
        // `DELIMITER` keeps a `;` inside one statement; the server runs both.
        let delimited = "DELIMITER //\ninsert into t values (1); rename table t to u //";
        assert_eq!(refusal(delimited, my, true), Refusal::Several(2));
        assert_eq!(
            refusal(
                "DELIMITER //\nselect 1; set autocommit = 0 //",
                maria,
                false
            ),
            Refusal::Several(2)
        );
        // Under NO_BACKSLASH_ESCAPES the string ends at `\'`.
        let escaped = "select 'a\\'; delete from t where id = 2; -- '";
        assert_eq!(refusal(escaped, my, false), Refusal::Several(2));
        assert_eq!(
            refusal("delete from t where id = 'a\\' or 1 = 1 -- '", maria, true),
            Refusal::EveryRow
        );
        // Under ANSI_QUOTES `"…"` is a name, with no backslash escapes.
        assert_eq!(
            refusal(
                "select \"a\\\"; delete from t where id = 2; -- \"",
                my,
                false
            ),
            Refusal::Several(2)
        );
        // PostgreSQL with standard_conforming_strings = off.
        assert_eq!(
            refusal("select 'a\\'b'; delete from t; --'", pg, false),
            Refusal::Several(2)
        );
        // MySQL ends `--` at a control character: the WHERE is a comment.
        for control in ["\u{b}", "\u{1}", "\0", "\u{7f}", "\u{85}"] {
            let sql = format!("update t set a = 9 --{control} where id = 3");
            assert_eq!(refusal(&sql, my, true), Refusal::ControlCharacter);
        }
        // A vertical tab is a space to the server, not to the guard's `=`.
        assert_eq!(
            refusal("delete from t where id\u{b}=\u{b}id", pg, true),
            Refusal::ControlCharacter
        );
        // PostgreSQL ends a `--` comment at a carriage return, Kerno at a
        // line feed: `or 1 = 1` is SQL to the server.
        for sql in [
            "update t set a = 7 where id = 3 -- x\r or 1 = 1\n and id > 0",
            "select 1 as a -- x\r, 2 as b\n, 3 as c",
        ] {
            assert_eq!(refusal(sql, pg, true), Refusal::ControlCharacter, "{sql:?}");
        }
        // A trailing comment is not sent: what it hides never runs.
        assert_eq!(
            statement("select 1 -- x\r; delete from t", pg, false)
                .unwrap()
                .sql,
            "select 1"
        );
        assert!(statement("select 1\t+\r\n1", pg, false).is_ok());
        // Windows line ends, comments included, run everywhere.
        for engine in Engine::ALL {
            let windows = "select 1 -- one\r\n  + 2 # two\r\n";
            let windows = match engine {
                Engine::MySql | Engine::MariaDb => windows,
                _ => "select 1 -- one\r\n  + 2 /* two */\r\n",
            };
            assert!(statement(windows, engine, false).is_ok(), "{engine:?}");
        }
        // In a string or a quoted name it is data.
        assert!(statement("select '\u{1b}[2J\0' as \"x\u{1b}\"", pg, false).is_ok());
        assert!(statement("select '\u{1b}' as `x\u{7}`", my, false).is_ok());
        // Backslashes the other readings agree on still run.
        for (sql, engine) in [
            ("select 'it\\'s'", my),
            ("select 'C:\\temp'", pg),
            ("select * from t where name like 'a\\_%'", maria),
            ("select \"a\" from t", pg),
        ] {
            assert!(statement(sql, engine, false).is_ok(), "{sql}");
        }
    }

    /// What the app asks the user, the command line says how to give.
    #[test]
    fn connect_failures_name_the_way_out() {
        let shop = saved("1", "Shop");
        let said = |error: Error| match connect_failure(&error, &shop) {
            Failure::Failed(text) => text,
            other => panic!("{other:?}"),
        };
        let ssh = |error: SshError| said(Error::Ssh(Box::new(error)));
        let password = said(Error::PasswordRequired);
        assert!(password.starts_with("Connection “Shop”: "), "{password}");
        assert!(password.contains("--password-stdin"), "{password}");
        let unknown = ssh(SshError::UnknownHostKey {
            host: "bastion".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
        });
        assert!(unknown.contains("Connect once in Kerno"), "{unknown}");
        let passphrase = ssh(SshError::Passphrase {
            path: "/keys/id".into(),
            reason: "a passphrase is required",
        });
        assert!(passphrase.contains("ssh-add"), "{passphrase}");
        let missing = ssh(SshError::PasswordMissing);
        assert!(
            missing.contains("save it in the connection's settings"),
            "{missing}"
        );
    }

    #[test]
    fn summaries_hold_no_secret() {
        let mut shop = saved("1", "Shop");
        shop.config
            .options
            .insert("sslpassword".into(), "hunter2".into());
        shop.config.group = Some("Clients/Shop".into());
        shop.config.password_source = crate::config::PasswordSource::Command {
            program: "op".into(),
            args: vec!["read".into(), "hunter2".into()],
            timeout_secs: 10,
        };
        let summary = kerno(vec![shop]).summaries();
        let json = serde_json::to_string(&summary).unwrap();
        assert!(!json.contains("hunter2"), "{json}");
        assert_eq!(summary[0].folder.as_deref(), Some("Clients/Shop"));
        assert_eq!(summary[0].port, Some(5432));
    }
}
