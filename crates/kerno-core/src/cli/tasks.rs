//! Saved tasks on the command line (K91, D-165): `kerno tasks` lists them,
//! `kerno task run` runs one, `kerno tasks import` and `kerno tasks export`
//! read and write the file of "export connections" (J15), so that a
//! project's install script needs no window.
//!
//! The rules (D-165): a backup reads, and runs on any connection, but never
//! replaces a file unless `--overwrite` says so. A restore, a script, or a
//! MySQL folder backup that holds the server's read lock needs `--write`,
//! and is refused on a read-only connection and wherever the environment
//! asks before statements run (production): the window is where a person
//! confirms, and a command line has nobody to ask. No flag lifts that. What
//! it changes and reads is said on standard error before it runs. A
//! password is never printed or stored: it comes from where the connection
//! takes it. `kerno mcp` has none of this.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use super::args::TaskRunArgs;
use super::run::{Failure, Kerno, Open, Target};
use super::{Interrupt, bounded, password, print, printed, with_runtime};
use crate::config::{
    ConnectParams, ConnectionsFile, Engine, ImportAction, PortableConnection, PortableTask,
    Secrets, TlsMode, check_task_connections, export_connections_file, import_connections_file,
    plan_import,
};
use crate::connector::{HostKeyStore, open_tunnel};
use crate::driver::{Driver, Session};
use crate::error::Error;
use crate::exec;
use crate::openssh::OpenSshEnv;
use crate::password::PasswordEnv;
use crate::sql::LexRules;
use crate::storage::{HistoryStatus, SavedTask, Storage};
use crate::tools::{
    self, BackupFormat, ClientFamily, ClientRoots, ClientWanted, DumpMethod, EngineBackup,
    NameVars, Stamp, TaskSettings, Tool, ToolCommand, mysql_folder,
};

/// A saved task as `kerno tasks` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSummary {
    pub name: String,
    pub description: String,
    /// `backup`, `global_backup`, `restore`, `execute_script`.
    pub kind: &'static str,
    /// The connection's name; `None` when it is no longer saved.
    pub connection: Option<String>,
    pub connection_id: String,
    pub engine: Option<Engine>,
    pub database: Option<String>,
    /// It writes to the database: `kerno task run` needs `--write`.
    pub writes: bool,
    /// The last run, in milliseconds since 1970, and as local time.
    pub last_run_at_ms: Option<i64>,
    pub last_run: Option<String>,
    /// `ok`, `error` or `cancelled`.
    pub last_status: Option<&'static str>,
}

impl Kerno {
    /// The saved tasks; none when Kerno has no data yet.
    pub fn tasks(&self) -> Result<Vec<SavedTask>, Failure> {
        if self.no_store {
            return Ok(Vec::new());
        }
        Storage::open_read_only(&self.paths.database())
            .and_then(|storage| storage.tasks())
            .map_err(|error| {
                Failure::Failed(format!("Kerno's saved tasks could not be read.\n{error}"))
            })
    }

    /// The store, to write a task or a run (K91): only when this build's
    /// schema is the store's, never created or brought up to date.
    fn writable(&self) -> Result<Storage, Failure> {
        if self.no_store {
            return Err(Failure::Failed(
                "Kerno has no data here yet: open Kerno once, then run this again.".into(),
            ));
        }
        match Storage::open_current(&self.paths.database()) {
            Ok(Some(storage)) => Ok(storage),
            Ok(None) => Err(Failure::Failed(
                "Kerno's data is of another version than this command line: run the `kerno` of \
                 the Kerno that wrote it."
                    .into(),
            )),
            Err(error) => Err(Failure::Failed(format!(
                "Kerno's data could not be opened to write.\n{error}"
            ))),
        }
    }

    /// The SSH host keys a run trusts: those already trusted, nothing
    /// learned here.
    fn host_keys(&self) -> HostKeyStore {
        HostKeyStore::for_kerno(
            self.paths.known_hosts(),
            crate::home::known_hosts(),
            None,
            OpenSshEnv::of_this_computer(),
            Some(PasswordEnv::of_this_computer()),
        )
    }
}

/// What `kerno tasks` lists.
pub fn summaries(kerno: &Kerno, tasks: &[SavedTask]) -> Vec<TaskSummary> {
    tasks
        .iter()
        .map(|task| {
            let saved = (kerno.connections.iter()).find(|saved| saved.id == task.connection_id);
            TaskSummary {
                name: task.name.clone(),
                description: task.description.clone(),
                kind: task.settings.kind(),
                connection: saved.map(|saved| saved.config.name.clone()),
                connection_id: task.connection_id.clone(),
                engine: saved.map(|saved| saved.config.engine),
                database: task.settings.database().map(str::to_string),
                writes: task.settings.writes()
                    || saved.is_some_and(|saved| {
                        server_file_on_production(kerno, &task.settings, &saved.config.environment)
                    }),
                last_run_at_ms: task.last_run_at_ms,
                last_run: task.last_run_at_ms.and_then(local_minute),
                last_status: task.last_status.map(HistoryStatus::as_str),
            }
        })
        .collect()
}

/// `ms` as local time, to the minute.
fn local_minute(ms: i64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp_millis(ms)?;
    Some(
        at.with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

/// The task `wanted` names: exact, else ignoring case when only one
/// matches.
fn find_task(tasks: &[SavedTask], wanted: &str) -> Result<SavedTask, Failure> {
    if let Some(task) = tasks.iter().find(|task| task.name == wanted) {
        return Ok(task.clone());
    }
    let matching: Vec<&SavedTask> = (tasks.iter())
        .filter(|task| task.name.to_lowercase() == wanted.to_lowercase())
        .collect();
    match matching.as_slice() {
        [task] => Ok((*task).clone()),
        [] => Err(Failure::Failed(format!(
            "No saved task is named “{wanted}”.\n`kerno tasks` lists the saved tasks."
        ))),
        _ => Err(Failure::Failed(format!(
            "Several saved tasks are named “{wanted}” but for their case: give the exact name."
        ))),
    }
}

// Export ----------------------------------------------------------------

/// `kerno tasks export`: the saved tasks (of one connection), and with
/// `with_connections` their connections, as the J15 file. Never a secret.
pub fn export(
    kerno: &Kerno,
    connection: Option<&str>,
    with_connections: bool,
) -> Result<String, Failure> {
    let only = connection
        .map(|wanted| kerno.find(wanted).map(|target| target.saved.id))
        .transpose()?;
    let mut file = ConnectionsFile::default();
    for task in kerno.tasks()? {
        if only.as_ref().is_some_and(|id| *id != task.connection_id) {
            continue;
        }
        let Some(saved) = (kerno.connections.iter()).find(|saved| saved.id == task.connection_id)
        else {
            // No engine to read its settings with: as the window does.
            say(&format!(
                "left out the task “{}”: its connection is no longer saved",
                task.name
            ));
            continue;
        };
        if with_connections
            && !file
                .connections
                .iter()
                .any(|c| c.id.as_ref() == Some(&saved.id))
        {
            file.connections.push(PortableConnection {
                id: Some(saved.id.clone()),
                config: saved.config.clone(),
            });
        }
        file.tasks.push(PortableTask {
            name: task.name,
            description: task.description,
            connection_id: task.connection_id,
            engine: saved.config.engine,
            settings: task.settings,
        });
    }
    export_connections_file(file).map_err(|error| Failure::Failed(error.to_string()))
}

// Import ----------------------------------------------------------------

/// `kerno tasks import`: what the file adds, replaces, leaves as it is or
/// refuses, one line each; `Err` when anything was refused.
pub fn import(kerno: &Kerno, path: &Path) -> Result<(), Failure> {
    let failed = |error: &dyn std::fmt::Display| {
        Failure::Failed(format!("{} was not imported: {error}", path.display()))
    };
    let json = std::fs::read_to_string(path).map_err(|error| failed(&error))?;
    let file = import_connections_file(&json).map_err(|error| failed(&error))?;
    check_task_connections(&file, &kerno.connections).map_err(|error| failed(&error))?;
    let storage = kerno.writable()?;
    let existing = storage.tasks().map_err(|error| failed(&error))?;
    let plan = plan_import(&file, &kerno.connections, &kerno.environments, &existing);
    let mut out = Vec::new();
    let mut refused = 0;
    let mut known: Vec<String> = kerno
        .connections
        .iter()
        .map(|saved| saved.id.clone())
        .collect();
    for (connection, action) in file.connections.iter().zip(&plan.connections) {
        let name = &connection.config.name;
        match (action, &connection.id) {
            (ImportAction::Add, Some(id)) => {
                storage
                    .add_connection(id, &connection.config)
                    .map_err(|error| failed(&error))?;
                known.push(id.clone());
                let mut line = format!("added connection “{name}”");
                if connection.config.password_command_unconfirmed {
                    line.push_str(": its password command runs once it is confirmed in Kerno");
                } else if connection.config.save_password
                    && connection.config.password_source.is_stored()
                {
                    line.push_str(
                        ": no password is saved with it (a file holds none); save it in Kerno, \
                         or give it with --password-stdin",
                    );
                }
                out.push(line);
            }
            (ImportAction::Add, None) => {
                // Nothing names it: no task can run on it.
                storage
                    .save_connection(None, &connection.config)
                    .map_err(|error| failed(&error))?;
                out.push(format!("added connection “{name}”"));
            }
            (ImportAction::Unchanged, _) => {
                out.push(format!("unchanged connection “{name}”"));
            }
            (ImportAction::Replace, _) => {
                refused += 1;
                out.push(format!(
                    "refused connection “{name}”: it is saved here with other settings, and \
                     replacing it may send its saved password to another server. Import the file \
                     in Kerno, which asks."
                ));
            }
        }
    }
    for (task, action) in file.tasks.iter().zip(&plan.tasks) {
        let name = &task.name;
        if !known.contains(&task.connection_id) {
            refused += 1;
            out.push(format!(
                "refused task “{name}”: its connection ({}) is neither in the file nor saved here",
                task.connection_id
            ));
            continue;
        }
        let existing = existing.iter().find(|saved| saved.name == task.name);
        let word = match action {
            ImportAction::Unchanged => {
                out.push(format!("unchanged task “{name}”"));
                continue;
            }
            ImportAction::Add => "added",
            ImportAction::Replace => "replaced",
        };
        let mut saved = existing.cloned().unwrap_or_else(|| {
            SavedTask::new(&task.name, &task.connection_id, task.settings.clone())
        });
        saved.description = task.description.clone();
        saved.connection_id = task.connection_id.clone();
        saved.settings = task.settings.clone();
        storage.save_task(&saved).map_err(|error| failed(&error))?;
        let files = task
            .settings
            .files_note()
            .map_or(String::new(), |note| format!(" ({note})"));
        out.push(format!("{word} task “{name}”{files}"));
    }
    if !file.environments.is_empty() || !file.folders.is_empty() {
        out.push(
            "the file's environments and folder colours are not imported from the command line: \
             import the file in Kerno for them"
                .into(),
        );
    }
    let mut stdout = io::stdout().lock();
    for line in &out {
        printed(writeln!(stdout, "{}", print::for_terminal(line, false)))?;
    }
    match refused {
        0 => Ok(()),
        count => Err(Failure::Failed(format!(
            "{count} item{} of the file {} refused (said above).",
            if count == 1 { "" } else { "s" },
            if count == 1 { "was" } else { "were" }
        ))),
    }
}

// Run -------------------------------------------------------------------

/// A line on standard error, Kerno's.
fn say(text: &str) {
    eprintln!("kerno: {}", print::for_terminal(text, true));
}

/// Whether a MySQL / MariaDB folder backup of `settings` holds the read
/// lock ("lock all tables"): it blocks every write on the server while it
/// runs, which the window confirms as a write.
fn locks(settings: &TaskSettings, family: ClientFamily) -> bool {
    matches!(settings, TaskSettings::Backup(options)
        if family == ClientFamily::MySql
            && options.format == BackupFormat::Directory
            && matches!(&options.engine, EngineBackup::MySql(my) if my.method == DumpMethod::LockAllTables))
}

/// Whether `settings` is a SQL Server backup on the server, run on a
/// connection whose environment asks twice before a write (production): a
/// file on the server's disk is a write there even copy only and added
/// (D-186; the window asks it twice), run only with `--write`. Elsewhere
/// such a backup runs as a backup does.
fn server_file_on_production(kerno: &Kerno, settings: &TaskSettings, environment: &str) -> bool {
    let environment = crate::environment::environment(&kerno.environments, environment);
    matches!(settings, TaskSettings::ServerBackup(_))
        && (environment.rules.confirm_writes_twice
            || environment.id == crate::environment::PRODUCTION)
}

/// `kerno task run`.
pub fn run(kerno: &Kerno, drivers: &[Arc<dyn Driver>], args: TaskRunArgs) -> Result<(), Failure> {
    let task = find_task(&kerno.tasks()?, &args.name)?;
    let mut settings = task.settings.clone();
    if args.leave_out_missing {
        match &mut settings {
            TaskSettings::Restore(options) => options.leave_out_missing = true,
            _ => {
                return Err(Failure::Usage(
                    "--leave-out-missing is for a restore task".into(),
                ));
            }
        }
    }
    let Some(saved) = (kerno.connections.iter()).find(|saved| saved.id == task.connection_id)
    else {
        return Err(Failure::Failed(format!(
            "The task “{}” runs on a connection that is no longer saved here ({}).\nImport that \
             connection, or edit the task in Kerno.",
            task.name, task.connection_id
        )));
    };
    let mut target = kerno.find(&saved.id)?;
    let engine = saved.config.engine;
    settings
        .fits(engine)
        .map_err(|why| Failure::Failed(format!("The task “{}” cannot run: {why}.", task.name)))?;
    let family = ClientFamily::of(engine).ok_or_else(|| {
        Failure::Failed(format!("No task runs on a {} connection.", engine.label()))
    })?;
    let server_file = server_file_on_production(kerno, &settings, &saved.config.environment);
    let writes = settings.writes() || locks(&settings, family) || server_file;
    if writes && !args.write && !args.dry_run {
        return Err(Failure::Failed(format!(
            "The task “{}” {}: add --write to run it (refused all the same on a read-only \
             connection, or where the connection's environment asks first).",
            task.name,
            if settings.writes() {
                "writes to the database"
            } else if server_file {
                "writes a file on the server's disk, on a production connection"
            } else {
                "holds the server's read lock, which blocks every write while it runs"
            }
        )));
    }
    // D-186, the one exception to D-165's refusal of writes on production:
    // a copy-only backup added to its file changes no database and no
    // backup chain (it writes a file on the server's disk), and backing up
    // production from a scheduled command is what the task is for. With
    // --write it runs there; a restore, a backup that is not copy only or
    // replaces its file's sets, and every other write stay refused. A
    // read-only connection refuses it all the same.
    let copy_only_backup = server_file && !settings.writes();
    if writes
        && let Some(refusal) = kerno.write_refusal(&target)
        && !(copy_only_backup && matches!(refusal, super::run::Refusal::Environment(_)))
    {
        return Err(refusal.into());
    }
    // The server's own backup writes a file on the server: never on a
    // read-only connection, even copy only (D-176). One that is not copy only
    // or replaces sets is a write, gated above.
    if let TaskSettings::ServerBackup(options) = &settings
        && target.saved.config.read_only
    {
        return Err(Failure::Failed(format!(
            "The task “{}” writes {} on the server's disk, and “{}” is a read-only connection.",
            task.name, options.path, target.saved.config.name
        )));
    }
    // So does a Data Pump export, and its job's master table in the user's
    // schema (D-177).
    if let TaskSettings::DataPumpExport(options) = &settings
        && target.saved.config.read_only
    {
        return Err(Failure::Failed(format!(
            "The task “{}” has the server write {} in its directory {} and a job table in the \
             user's schema, and “{}” is a read-only connection.",
            task.name, options.file, options.directory, target.saved.config.name
        )));
    }
    let secrets = kerno.secrets(&mut target, password(args.password_stdin)?)?;
    let job = Job {
        kerno,
        drivers,
        task: &task,
        settings,
        target,
        secrets,
        family,
        dry_run: args.dry_run,
        overwrite: args.overwrite,
    };
    let ended = with_runtime(async |interrupt| job.run(interrupt).await)?;
    if !args.dry_run {
        record(kerno, &task, engine, &ended);
    }
    match ended.status {
        HistoryStatus::Ok => Ok(()),
        _ => Err(Failure::Failed(ended.said)),
    }
}

/// How a run ended: its status, what Kerno says of it, its log.
struct Ended {
    status: HistoryStatus,
    said: String,
    log: Vec<String>,
}

/// Keeps the run with the task, as the window does; a store that cannot
/// be written is said, never a failure of the run.
fn record(kerno: &Kerno, task: &SavedTask, engine: Engine, ended: &Ended) {
    let lines: Vec<String> = (ended.log.iter().cloned())
        .chain([ended.said.clone()])
        .collect();
    let kept = kerno.writable().and_then(|storage| {
        storage
            .record_task_run(task.id, ended.status, &lines, LexRules::of(engine))
            .map_err(|error| Failure::Failed(error.to_string()))
    });
    if let Err(error) = kept {
        say(&format!("the run was not kept with the task: {error}"));
    }
}

/// One task's run.
struct Job<'a> {
    kerno: &'a Kerno,
    drivers: &'a [Arc<dyn Driver>],
    task: &'a SavedTask,
    settings: TaskSettings,
    target: Target,
    secrets: Secrets,
    family: ClientFamily,
    dry_run: bool,
    overwrite: bool,
}

/// What the tool printed, kept for the record (its last lines) and the
/// analysis of a restore (all of them, as pg_restore's last line counts).
const LOG_LINES: usize = 5000;

impl Job<'_> {
    async fn run(self, interrupt: Interrupt) -> Result<Ended, Failure> {
        let config = &self.target.saved.config;
        // Oracle's database is the connection's service (or its SID
        // option): none named, the connection's own.
        let database = self
            .settings
            .database()
            .map(str::to_string)
            .or_else(|| config.database.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| match config.engine {
                Engine::Oracle => String::new(),
                _ => "postgres".into(),
            });
        // The MySQL folder backup reads the catalog and may lock on this
        // session; it never writes.
        let folder_backup = matches!(&self.settings, TaskSettings::Backup(options)
            if self.family == ClientFamily::MySql && options.format == BackupFormat::Directory);
        // SQL Server's own backup and restore run in master (D-176).
        let server_side = matches!(
            self.settings,
            TaskSettings::ServerBackup(_) | TaskSettings::ServerRestore(_)
        );
        let database = if server_side {
            "master".to_string()
        } else {
            database
        };
        // Data Pump runs on a session of its own: its job's master table is
        // made in the user's schema (D-177).
        let data_pump = matches!(
            self.settings,
            TaskSettings::DataPumpExport(_) | TaskSettings::DataPumpImport(_)
        );
        let opening = self.kerno.connect(
            self.drivers,
            &self.target,
            self.secrets.clone(),
            folder_backup || server_side || data_pump,
            Some(database.as_str()).filter(|name| !name.is_empty()),
        );
        let open = bounded(opening, interrupt.clone(), None).await?;
        let session = open.session.clone();
        let outcome = if server_side {
            self.run_on_server(&open, interrupt).await
        } else if data_pump {
            self.run_data_pump(&open, &database, interrupt).await
        } else {
            self.run_on(&session, &database, interrupt).await
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(15), session.close()).await;
        outcome
    }

    /// SQL Server's own backup or restore: the statement, printed, then run
    /// by the server on a session in master while another reads its percent
    /// done; Ctrl-C sends the driver's cancel. A restore reads the file's
    /// sets first and moves its files under a new name.
    async fn run_on_server(&self, open: &Open, interrupt: Interrupt) -> Result<Ended, Failure> {
        let failed = |error: Error| Failure::Failed(error.to_string());
        let name = &self.target.saved.config.name;
        let session = open.session.clone();
        let (sql, done) = match &self.settings {
            TaskSettings::ServerBackup(options) => {
                say(&format!(
                    "backs up “{}” of “{name}” to {} on the server's own disk, with the account \
                     the server runs as{}",
                    options.database,
                    options.path,
                    if options.replace_sets {
                        "; the backups the file holds are replaced"
                    } else {
                        "; the file grows with each backup added to it"
                    }
                ));
                (
                    tools::mssql::server_backup_sql(options).map_err(failed)?,
                    format!(
                        "Backed up {} to {} on the server.",
                        options.database, options.path
                    ),
                )
            }
            TaskSettings::ServerRestore(options) => {
                let plan = tools::mssql::restore_plan(
                    &session,
                    &options.path,
                    options.set,
                    &options.database,
                )
                .await
                .map_err(failed)?;
                let set = plan.set(options.set).cloned().ok_or_else(|| {
                    Failure::Failed(format!("{} holds no such backup set.", options.path))
                })?;
                if !set.full {
                    return Err(Failure::Failed(format!(
                        "Set {} of {} is not a full database backup: Kerno restores full backups \
                         only.",
                        set.position, options.path
                    )));
                }
                if plan.exists && !options.replace {
                    return Err(Failure::Failed(format!(
                        "“{}” exists: the task restores into a new database unless it says \
                         \"replace\": true.",
                        options.database
                    )));
                }
                let mut options = options.clone();
                options.moves = plan.moves(&set, &options.database).map_err(failed)?;
                say(&format!(
                    "restores set {} of {} (from “{}”) on the server's own disk into “{}” of \
                     “{name}”{}",
                    set.position,
                    options.path,
                    set.database,
                    options.database,
                    if plan.exists {
                        ", replacing what it holds"
                    } else {
                        ""
                    }
                ));
                (
                    // `plan.exists` was read on the server just now, at
                    // this run: REPLACE only over a database it holds.
                    tools::mssql::server_restore_sql(&options, set.position, plan.exists)
                        .map_err(failed)?,
                    format!("Restored {} into {}.", options.path, options.database),
                )
            }
            _ => return Err(Failure::Failed("not a task of the server's own".into())),
        };
        let run = Run {
            secrets: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            interrupt,
            dry_run: self.dry_run,
        };
        if run.shown(&sql)? {
            return Ok(run.dry());
        }
        let watch = open
            .connector
            .session(Some("master"))
            .await
            .map_err(failed)?;
        let log = run.log();
        let on_line = run.on_line(&log);
        let last = Arc::new(Mutex::new(-1.0_f64));
        let on_percent = move |percent: f64| {
            let mut seen = last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if percent.floor() > seen.floor() {
                *seen = percent;
                on_line(format!("{percent:.0}% done"));
            }
        };
        let outcome = run
            .watch(tools::mssql::run_on_server(
                session,
                watch.clone(),
                sql,
                on_percent,
                run.cancel.clone(),
            ))
            .await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(15), watch.close()).await;
        let log = log.lock().map(|log| log.clone()).unwrap_or_default();
        Ok(match outcome {
            Ok(()) => Ended {
                status: HistoryStatus::Ok,
                said: done,
                log,
            },
            Err(Error::Cancelled) => Ended {
                status: HistoryStatus::Cancelled,
                said: "Cancelled: the server stopped the statement.".into(),
                log,
            },
            Err(error) => Ended {
                status: HistoryStatus::Error,
                said: error.to_string(),
                log,
            },
        })
    }

    /// Oracle's Data Pump: the PL/SQL block, printed, then run on a session
    /// of the run's own while another reads the job's log back from the
    /// server's directory; Ctrl-C stops the job (D-177).
    async fn run_data_pump(
        &self,
        open: &Open,
        database: &str,
        interrupt: Interrupt,
    ) -> Result<Ended, Failure> {
        let failed = |error: Error| Failure::Failed(error.to_string());
        let name = &self.target.saved.config.name;
        let (export, block, directory, file, done) = match &self.settings {
            TaskSettings::DataPumpExport(options) => {
                let job = tools::oracle::job_name(true);
                say(&format!(
                    "exports the schema “{}” of “{name}”: the server writes {} and its log in \
                     its directory {}, with its own account, on its own disk",
                    options.schema, options.file, options.directory
                ));
                (
                    true,
                    (
                        job.clone(),
                        tools::oracle::export_block(options, &job).map_err(failed)?,
                    ),
                    options.directory.clone(),
                    options.file.clone(),
                    format!(
                        "Exported {} to {} in the directory {} on the server.",
                        options.schema, options.file, options.directory
                    ),
                )
            }
            TaskSettings::DataPumpImport(options) => {
                let job = tools::oracle::job_name(false);
                // In the dialog's own words (D-187): what a table that
                // exists becomes, and where a kept trigger is made.
                say(&format!(
                    "imports into “{name}”: {}",
                    tools::oracle::import_words(options)
                ));
                (
                    false,
                    (
                        job.clone(),
                        tools::oracle::import_block(options, &job).map_err(failed)?,
                    ),
                    options.directory.clone(),
                    options.file.clone(),
                    format!(
                        "Imported {} from {} into {}.",
                        options.schema,
                        options.file,
                        options.target()
                    ),
                )
            }
            _ => return Err(Failure::Failed("not a Data Pump task".into())),
        };
        let (job, block) = block;
        // The job's log, named before the run, and whether one of that
        // name is there to be replaced (D-187).
        let log_name = tools::oracle::log_file(&file, export);
        let there = tools::oracle::file_there(&open.session, &directory, &log_name).await;
        say(&tools::oracle::log_words(&directory, &log_name, there));
        let run = Run {
            secrets: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            interrupt,
            dry_run: self.dry_run,
        };
        if run.shown(&block)? {
            return Ok(run.dry());
        }
        let watch = open
            .connector
            .session(Some(database).filter(|name| !name.is_empty()))
            .await
            .map_err(failed)?;
        let log = run.log();
        let on_line = run.on_line(&log);
        let pump = tools::oracle::PumpRun {
            block,
            job,
            directory: directory.clone(),
            log: log_name,
        };
        let outcome = run
            .watch(tools::oracle::run_data_pump(
                open.session.clone(),
                watch.clone(),
                &pump,
                move |line| on_line(line),
                run.cancel.clone(),
            ))
            .await;
        // A failed run's job may still be on the server (D-185).
        let left = match &outcome {
            Ok(_) | Err(Error::Cancelled) => None,
            Err(_) => tools::oracle::job_left(&watch, &pump.job).await,
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(15), watch.close()).await;
        let log = log.lock().map(|log| log.clone()).unwrap_or_default();
        let (status, said) = match outcome {
            Ok(outcome) => tools::oracle::pump_ended(&outcome, export, &done),
            Err(Error::Cancelled) => (
                HistoryStatus::Cancelled,
                tools::oracle::stopped_words(export, &directory, &file),
            ),
            Err(error) => (
                HistoryStatus::Error,
                tools::oracle::pump_failure_words(&tools::oracle::pump_error_text(&error), export),
            ),
        };
        let said = match left {
            Some(left) => format!("{left}\n\n{said}"),
            None => said,
        };
        Ok(Ended { status, said, log })
    }

    async fn run_on(
        &self,
        session: &Arc<dyn Session>,
        database: &str,
        interrupt: Interrupt,
    ) -> Result<Ended, Failure> {
        let config = &self.target.saved.config;
        let engine = config.engine;
        let server = session.server().version_number;
        let failed = |error: Error| Failure::Failed(error.to_string());
        // The password as a connection gets it, and a tunnel of the run's
        // own (as the window's tools do).
        let password = crate::password::resolve(
            config,
            self.secrets.password.as_ref(),
            Some(database),
            Some(&PasswordEnv::of_this_computer()),
        )
        .await
        .map_err(failed)?
        .password;
        let tunnel = open_tunnel(config, &self.secrets, &self.kerno.host_keys())
            .await
            .map_err(failed)?;
        let mut tls = config.tls.clone();
        if engine == Engine::MySql && server < (5, 6, 0) && tls.mode == TlsMode::Prefer {
            tls.mode = TlsMode::Disable;
        }
        let params = ConnectParams {
            engine,
            host: config.host.clone(),
            port: config.port,
            tunnel,
            user: config.user.clone(),
            password: password.clone(),
            database: Some(database.to_string()),
            file: config.file.clone(),
            tls,
            read_only: config.read_only,
            options: config.options.clone(),
            wallet_password: self.secrets.wallet_password.clone(),
        };
        let secrets: Vec<String> = password
            .iter()
            .map(|secret| secret.expose().to_string())
            .filter(|secret| !secret.is_empty())
            .collect();

        // The input of a restore or a script, and its format.
        let input = match &self.settings {
            TaskSettings::Restore(options) => Some(crate::local_path::expand(&options.input)),
            TaskSettings::ExecuteScript(options) => Some(crate::local_path::expand(&options.input)),
            _ => None,
        };
        if let Some(input) = &input
            && !input.exists()
        {
            return Err(Failure::Failed(format!(
                "No such file: {}. Check the task's file.",
                input.display()
            )));
        }
        let format = match (&self.settings, &input) {
            (TaskSettings::Restore(_), Some(input)) => {
                let (input, engine) = (input.clone(), engine);
                tokio::task::spawn_blocking(move || tools::guess_format(&input, engine))
                    .await
                    .map_err(|error| Failure::Failed(error.to_string()))?
                    .map_err(Failure::Failed)?
            }
            _ => BackupFormat::Sql,
        };
        let tool = match &self.settings {
            TaskSettings::Backup(_) => tools::backup_tool(engine),
            TaskSettings::GlobalBackup(_) => Some(Tool::PgDumpall),
            TaskSettings::Restore(_) => tools::restore_tool(engine, format),
            TaskSettings::ExecuteScript(_) => tools::script_tool(engine),
            TaskSettings::ServerBackup(_)
            | TaskSettings::ServerRestore(_)
            | TaskSettings::DataPumpExport(_)
            | TaskSettings::DataPumpImport(_) => None,
        }
        .ok_or_else(|| Failure::Failed(format!("{}.", tools::NO_CLIENT_TOOLS)))?;

        // The client, as the window picks it.
        let added = self.kerno.client_folders.clone();
        let detected =
            tokio::task::spawn_blocking(move || tools::detect_clients(&ClientRoots::system(added)))
                .await
                .map_err(|error| Failure::Failed(error.to_string()))?;
        let pick = tools::client_for(
            &detected,
            &ClientWanted {
                engine,
                connection_dir: config.client_dir.as_deref(),
                default_dir: self
                    .kerno
                    .default_clients
                    .get(&self.family)
                    .map(PathBuf::as_path),
                tool: Some(tool),
                server: Some(server),
            },
        )
        .map_err(|missing| Failure::Failed(missing.text()))?;
        if let Some(ignored) = &pick.ignored {
            say(&format!(
                "{} is not a client Kerno found or was given in Settings ▸ Local clients: not used",
                ignored.display()
            ));
        }
        let install = pick.install.clone();
        let tool_path = install.path(tool).map(Path::to_path_buf).ok_or_else(|| {
            Failure::Failed(format!(
                "The client in {} has no {}: choose another in Kerno's Settings ▸ Local clients.",
                install.dir.display(),
                tool.name()
            ))
        })?;
        let version = install.version.clone();
        let compat = tools::compatibility(version.as_ref(), engine, server);
        if let Some(warning) = compat.warning(engine) {
            if compat.blocks() {
                return Err(Failure::Failed(warning));
            }
            say(&warning);
        }
        let found: Vec<(PathBuf, tools::ToolVersion)> = (detected.iter())
            .filter(|other| other.family == install.family)
            .filter_map(|other| Some((other.dir.clone(), other.version.clone()?)))
            .collect();
        let refused = match &self.settings {
            TaskSettings::Backup(_) => {
                mysql_folder::dump_client_problem(version.as_ref(), engine, server, &found)
            }
            _ => None,
        }
        .or_else(|| tools::pg_client_problem(tool, version.as_ref(), engine, server, &found));
        if let Some(why) = refused {
            return Err(Failure::Failed(why));
        }
        let utf8mb4 =
            self.family == ClientFamily::MySql && tools::utf8mb4(version.as_ref(), server);

        let run = Run {
            secrets,
            cancel: Arc::new(AtomicBool::new(false)),
            interrupt,
            dry_run: self.dry_run,
        };
        let name = &config.name;
        match &self.settings {
            TaskSettings::Backup(options) => {
                let mut options = options.clone();
                options.utf8mb4 = utf8mb4;
                let output = self.output(
                    &options.output_folder,
                    &options.file_pattern,
                    options.format,
                    database,
                    &options.schemas,
                    &options.tables,
                )?;
                let directory = options.format == BackupFormat::Directory;
                let existed = self.check_output(&output, directory)?;
                if folder_backup_of(&options, self.family) {
                    let job = mysql_folder::FolderBackup {
                        tool_path,
                        params,
                        options,
                        folder: output.clone(),
                        client: version,
                        range_threshold: mysql_folder::RANGE_THRESHOLD,
                    }
                    .settled()
                    .map_err(failed)?;
                    let sample = job.sample_command().map_err(failed)?;
                    let shown = format!(
                        "{}  # one mysqldump per table, {} at once, into the folder",
                        sample.display(),
                        job.jobs()
                    );
                    say(&format!("writes the folder {}", output.display()));
                    if run.shown(&shown)? {
                        return Ok(run.dry());
                    }
                    let log = run.log();
                    let end = mysql_folder::back_up(
                        job,
                        session.clone(),
                        run.on_line(&log),
                        run.cancel.clone(),
                    );
                    let end = run.watch(end).await;
                    return Ok(run.ended_folder(end, &log, || {
                        format!("Backed up {database} of “{name}” to {}.", output.display())
                    }));
                }
                let command = tools::backup_command(&tool_path, &params, &options, &output)
                    .map_err(failed)?;
                say(&format!("writes {}", output.display()));
                if run.shown(&command.display())? {
                    return Ok(run.dry());
                }
                let ended = run
                    .tool(command, || {
                        format!("Backed up {database} of “{name}” to {}.", output.display())
                    })
                    .await;
                clean_output(&ended, &output, existed, directory);
                Ok(ended)
            }
            TaskSettings::GlobalBackup(options) => {
                let output = self.output(
                    &options.output_folder,
                    &options.file_pattern,
                    BackupFormat::Sql,
                    database,
                    &[],
                    &[],
                )?;
                let existed = self.check_output(&output, false)?;
                let command = tools::global_backup_command(&tool_path, &params, options, &output)
                    .map_err(failed)?;
                say(&format!("writes {}", output.display()));
                if run.shown(&command.display())? {
                    return Ok(run.dry());
                }
                let ended = run
                    .tool(command, || {
                        format!("Backed up the server of “{name}” to {}.", output.display())
                    })
                    .await;
                clean_output(&ended, &output, existed, false);
                Ok(ended)
            }
            TaskSettings::Restore(options) => {
                let input = input.unwrap_or_default();
                let mut options = options.clone();
                options.input = input.clone();
                options.format = format;
                options.tool_version = version.clone();
                options.utf8mb4 = utf8mb4;
                if format == BackupFormat::Sql {
                    options.jobs = None;
                }
                if self.family == ClientFamily::MySql && format == BackupFormat::Directory {
                    if let Some(why) = mysql_folder::restore_refusal(&options.extra_args) {
                        return Err(Failure::Failed(why));
                    }
                    let folder = input.clone();
                    let manifest =
                        tokio::task::spawn_blocking(move || mysql_folder::read_manifest(&folder))
                            .await
                            .map_err(|error| Failure::Failed(error.to_string()))?
                            .map_err(Failure::Failed)?;
                    // How the server compares names (K78); the statements
                    // that name the backup's own database are left out
                    // unless a person asks in the window.
                    options.names_fold = names_fold(session).await;
                    let job = mysql_folder::FolderRestore {
                        tool_path,
                        params,
                        options,
                        manifest,
                        sent: Arc::default(),
                    };
                    let first =
                        job.manifest
                            .files()
                            .next()
                            .map(str::to_string)
                            .ok_or_else(|| {
                                Failure::Failed("The backup's folder holds no file.".into())
                            })?;
                    let sample = job.file_command(&first).map_err(failed)?;
                    say(&format!(
                        "restores the folder {} into the database “{database}” of “{name}”: the \
                         backup's tables there are dropped and replaced, and a failure keeps what \
                         was loaded",
                        input.display()
                    ));
                    let shown = format!(
                        "{}  # one mysql per file of the folder ({} files)",
                        sample.display(),
                        job.manifest.files().count()
                    );
                    if run.shown(&shown)? {
                        return Ok(run.dry());
                    }
                    let log = run.log();
                    let end = mysql_folder::restore(job, run.on_line(&log), run.cancel.clone());
                    let end = run.watch(end).await;
                    return Ok(run.ended_folder(end, &log, || {
                        format!("Restored {} into {database}.", input.display())
                    }));
                }
                // A PostgreSQL archive: what the server lacks, before the run.
                let mut left_out = Vec::new();
                let mut list_file = None;
                if self.family == ClientFamily::Postgres && format != BackupFormat::Sql {
                    let (pg_restore, archive) = (tool_path.clone(), input.clone());
                    let list = tokio::task::spawn_blocking(move || {
                        tools::archive_list(&pg_restore, &archive)
                    })
                    .await
                    .ok()
                    .flatten();
                    let lacking = match &list {
                        Some(list) => tools::lacking(session, list).await,
                        None => None,
                    };
                    if let (Some(list), Some(lacking)) = (&list, lacking.filter(|l| !l.is_empty()))
                    {
                        if options.leave_out_missing {
                            left_out = lacking.extensions.clone();
                            if !left_out.is_empty() {
                                let path = self
                                    .kerno
                                    .paths
                                    .data_dir
                                    .join(format!("restore-{}-cli.list", std::process::id()));
                                if !self.dry_run {
                                    std::fs::write(&path, tools::list_without(list, &left_out))
                                        .map_err(|error| {
                                            Failure::Failed(format!(
                                                "Kerno could not write the archive's list for \
                                             pg_restore: {error}. Nothing was run."
                                            ))
                                        })?;
                                }
                                options.use_list = Some(path.clone());
                                list_file = Some(path);
                                say(&format!(
                                    "left out: {}, which this server does not have, with {}; \
                                     what in the backup uses {} may fail, and is listed at the \
                                     end",
                                    quoted("the extension", "the extensions", &left_out),
                                    if left_out.len() == 1 {
                                        "its comment"
                                    } else {
                                        "their comments"
                                    },
                                    if left_out.len() == 1 { "it" } else { "them" }
                                ));
                            }
                            if !lacking.owners.is_empty() {
                                options.no_owner = true;
                                options.no_privileges = true;
                                say(&format!(
                                    "left out: the backup's owners and privileges, since it names \
                                     {}, which this server does not have; what it restores \
                                     belongs to “{}”",
                                    quoted("the role", "the roles", &lacking.owners),
                                    params.user
                                ));
                            }
                        } else {
                            say(&format!(
                                "this backup needs {}, which this server does not have: the \
                                 restore may fail there. Run it with --leave-out-missing (or set \
                                 \"leave_out_missing\": true in the task) to leave out what the \
                                 server lacks.",
                                [
                                    (!lacking.extensions.is_empty()).then(|| quoted(
                                        "the extension",
                                        "the extensions",
                                        &lacking.extensions
                                    )),
                                    (!lacking.owners.is_empty()).then(|| quoted(
                                        "the role",
                                        "the roles",
                                        &lacking.owners
                                    )),
                                ]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" and ")
                            ));
                        }
                    }
                }
                let command =
                    tools::restore_command(&tool_path, &params, &options).map_err(failed)?;
                say(&format!(
                    "restores {} into the database “{database}” of “{name}”{}",
                    input.display(),
                    match (options.single_transaction, options.clean) {
                        (true, _) => ", in one transaction: a failure keeps nothing",
                        (false, true) =>
                            ", dropping each object of the backup first; a failure keeps what ran before it",
                        (false, false) =>
                            ", on top of what it holds; a failure keeps what ran before it",
                    }
                ));
                if run.shown(&command.display())? {
                    return Ok(run.dry());
                }
                let mut ended = run
                    .tool(command, || {
                        format!("Restored {} into {database}.", input.display())
                    })
                    .await;
                if let Some(path) = list_file {
                    let _ = std::fs::remove_file(path);
                }
                if self.family == ClientFamily::Postgres && ended.status == HistoryStatus::Error {
                    ended.said = restore_failure(&ended, &options, &left_out);
                }
                Ok(ended)
            }
            TaskSettings::ExecuteScript(options) => {
                let input = input.unwrap_or_default();
                let mut options = options.clone();
                options.input = input.clone();
                options.tool_version = version;
                let command =
                    tools::script_command(&tool_path, &params, &options).map_err(failed)?;
                say(&format!(
                    "runs the script {} in the database “{database}” of “{name}”; a failure keeps \
                     what ran before it",
                    input.display()
                ));
                if run.shown(&command.display())? {
                    return Ok(run.dry());
                }
                Ok(run
                    .tool(command, || {
                        format!("Ran {} in {database}.", input.display())
                    })
                    .await)
            }
            // Run by `run_on_server` and `run_data_pump`, before any tool is
            // looked for.
            TaskSettings::ServerBackup(_)
            | TaskSettings::ServerRestore(_)
            | TaskSettings::DataPumpExport(_)
            | TaskSettings::DataPumpImport(_) => Err(Failure::Failed(
                "the server's own tasks need no client tool".into(),
            )),
        }
    }

    /// The file a backup writes, as the window names it.
    fn output(
        &self,
        folder: &Path,
        pattern: &str,
        format: BackupFormat,
        database: &str,
        schemas: &[String],
        tables: &[crate::schema::TableRef],
    ) -> Result<PathBuf, Failure> {
        let config = &self.target.saved.config;
        let folder = crate::local_path::expand(folder);
        if !folder.is_absolute() {
            return Err(Failure::Failed(format!(
                "The task “{}” names no absolute folder to write to (\"output_folder\").",
                self.task.name
            )));
        }
        let vars = NameVars {
            host: config.host.clone(),
            database: database.to_string(),
            schema: schemas
                .first()
                .cloned()
                .or_else(|| tables.first().map(|table| table.schema.clone())),
            table: tables.first().map(|table| table.name.clone()),
            environment: config.environment.clone(),
            now: Stamp::now(),
        };
        tools::output_path(&folder, pattern, format, &vars)
            .map_err(|error| Failure::Failed(error.to_string()))
    }

    /// Refuses a backup's file that exists, unless `--overwrite` (a folder
    /// never: the tools write into a new one). Whether it existed.
    fn check_output(&self, output: &Path, directory: bool) -> Result<bool, Failure> {
        let exists = std::fs::symlink_metadata(output).is_ok();
        if exists && (directory || !self.overwrite) {
            return Err(Failure::Failed(if directory {
                format!(
                    "{} already exists: the backup is written into a new folder. Change the \
                     task's file name, or move that folder.",
                    output.display()
                )
            } else {
                format!(
                    "{} already exists: give --overwrite to replace it, or change the task's \
                     file name.",
                    output.display()
                )
            }));
        }
        Ok(exists)
    }
}

/// `names` quoted, after `one` or `many`.
fn quoted(one: &str, many: &str, names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|name| format!("“{name}”")).collect();
    format!(
        "{} {}",
        if names.len() == 1 { one } else { many },
        names.join(", ")
    )
}

/// Whether `options` back up to MySQL's folder of one file per table.
fn folder_backup_of(options: &crate::tools::BackupOptions, family: ClientFamily) -> bool {
    family == ClientFamily::MySql && options.format == BackupFormat::Directory
}

/// Whether the target server compares names without case (K78); `None`
/// when it cannot be asked.
async fn names_fold(session: &Arc<dyn Session>) -> Option<bool> {
    exec::collect(session.clone(), "SELECT @@lower_case_table_names")
        .await
        .ok()?
        .results
        .first()?
        .rows()
        .first()?
        .first()
        .cloned()
        .flatten()
        .map(|value| value.trim() != "0")
}

/// A backup that did not end well leaves no half-written file: one it
/// made is removed, one it replaced too once written.
fn clean_output(ended: &Ended, output: &Path, existed: bool, directory: bool) {
    if ended.status == HistoryStatus::Ok || (existed && directory) {
        return;
    }
    let removed = if directory {
        std::fs::remove_dir_all(output).is_ok()
    } else {
        std::fs::remove_file(output).is_ok()
    };
    if removed {
        say(&format!(
            "the incomplete {} was removed",
            if directory { "folder" } else { "file" }
        ));
    }
}

/// What a failed PostgreSQL restore says, from what it printed (K91): it
/// went on past failures or stopped at one, and what the server lacked.
fn restore_failure(
    ended: &Ended,
    options: &crate::tools::RestoreOptions,
    left_out: &[String],
) -> String {
    let log = &ended.log;
    let mut text = ended.said.clone();
    if let Some(errors) = tools::errors_ignored(log) {
        let failed = tools::ignored_commands(log);
        text = format!(
            "pg_restore went to the end past {errors} error{} it ignored: everything else was \
             restored.",
            if errors == 1 { "" } else { "s" }
        );
        if !failed.is_empty() {
            text.push_str(&format!(
                " The statements that failed: {}",
                failed.join(" ")
            ));
        }
        if !left_out.is_empty() {
            text.push_str(" (what used the extensions left out fails).");
        }
    } else if !options.single_transaction {
        text.push_str(
            " pg_restore stopped at that error (it was told to stop at the first one): what came \
             before it in the archive is restored, nothing after it.",
        );
    }
    let missing = tools::refused_extensions(log, |_| None);
    if !missing.is_empty() && left_out.is_empty() {
        text.push_str(&format!(
            " The backup needs {}, which this server may not have: run the task again with \
             --leave-out-missing (or set \"leave_out_missing\": true in it), into an emptied \
             database or with \"clean\".",
            quoted("the extension", "the extensions", &missing)
        ));
    }
    text
}

/// What one run prints and how it is stopped.
struct Run {
    /// The passwords of this run: never printed, never kept.
    secrets: Vec<String>,
    cancel: Arc<AtomicBool>,
    interrupt: Interrupt,
    dry_run: bool,
}

type Log = Arc<Mutex<Vec<String>>>;

impl Run {
    /// Prints the command; `true` for a dry run, which stops there.
    fn shown(&self, command: &str) -> Result<bool, Failure> {
        let mut out = io::stdout().lock();
        printed(writeln!(out, "$ {}", print::for_terminal(command, false)))?;
        if self.dry_run {
            say("dry run: nothing was run");
        }
        Ok(self.dry_run)
    }

    fn dry(&self) -> Ended {
        Ended {
            status: HistoryStatus::Ok,
            said: String::new(),
            log: Vec::new(),
        }
    }

    fn log(&self) -> Log {
        Arc::default()
    }

    /// Prints each line the tool writes, its passwords hidden, and keeps
    /// it.
    fn on_line(&self, log: &Log) -> Arc<dyn Fn(String) + Send + Sync> {
        let (log, secrets) = (log.clone(), self.secrets.clone());
        Arc::new(move |mut line: String| {
            for secret in &secrets {
                line = line.replace(secret.as_str(), "•••");
            }
            println!("{}", print::for_terminal(&line, false));
            if let Ok(mut log) = log.lock() {
                if log.len() == LOG_LINES {
                    log.remove(0);
                }
                log.push(line);
            }
        })
    }

    /// `work`, stopped at Ctrl-C (SIGTERM, SIGHUP) through the cancel flag.
    async fn watch<T>(&self, work: impl Future<Output = T>) -> T {
        let (cancel, interrupt) = (self.cancel.clone(), self.interrupt.clone());
        let stopping = tokio::spawn(async move {
            interrupt.heard().await;
            cancel.store(true, Ordering::Release);
        });
        let done = work.await;
        stopping.abort();
        done
    }

    /// Runs a tool, its lines printed as they come.
    async fn tool(&self, command: ToolCommand, done: impl FnOnce() -> String) -> Ended {
        let shown = command.display();
        let program = command
            .program
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let log = self.log();
        let on_line = self.on_line(&log);
        let outcome = self
            .watch(tools::run(
                command,
                move |line| on_line(line),
                self.cancel.clone(),
            ))
            .await;
        let (status, said) = match outcome {
            Ok(status) if status.success() => (
                HistoryStatus::Ok,
                format!("{program} finished ({}). {}", status_text(status), done()),
            ),
            Ok(status) => (
                HistoryStatus::Error,
                format!("{program} failed ({}).", status_text(status)),
            ),
            Err(Error::Cancelled) => (
                HistoryStatus::Cancelled,
                format!("Cancelled: {program} was stopped."),
            ),
            Err(error) => (HistoryStatus::Error, format!("{error}.")),
        };
        if status == HistoryStatus::Ok {
            say(&said);
        }
        let mut lines = vec![format!("$ {shown}")];
        lines.extend(log.lock().map(|log| log.clone()).unwrap_or_default());
        Ended {
            status,
            said,
            log: lines,
        }
    }

    /// How a MySQL folder backup or restore ended.
    fn ended_folder(
        &self,
        end: mysql_folder::FolderEnd,
        log: &Log,
        done: impl FnOnce() -> String,
    ) -> Ended {
        let (status, mut said) = match end.outcome {
            Ok(()) => (HistoryStatus::Ok, done()),
            Err(Error::Cancelled) => (HistoryStatus::Cancelled, "Cancelled.".to_string()),
            Err(error) => (HistoryStatus::Error, format!("{error}.")),
        };
        if let Some(extra) = end.said {
            said.push(' ');
            said.push_str(&extra);
        }
        if end.removed {
            said.push_str(" The incomplete folder was removed.");
        }
        if status == HistoryStatus::Ok {
            say(&said);
        }
        Ended {
            status,
            said,
            log: log.lock().map(|log| log.clone()).unwrap_or_default(),
        }
    }
}

fn status_text(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => "stopped by a signal".into(),
    }
}
