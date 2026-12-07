//! A saved task as a file holds it (K91, D-165): the settings of a task
//! written by hand or by a program, read with the defaults of the engine
//! the task runs on, and checked against that engine.
//!
//! A task's settings are shared by every engine's tools, and `serde`'s
//! defaults cannot know which engine a task is for: a field left out of a
//! file took one engine's value for every task (`no_beep`, on for MySQL,
//! made every PostgreSQL script task refuse to start). Here a field left
//! out takes the value Kerno's own dialogs give it on the task's engine; a
//! field of the other engine's tools, set to a value that would change what
//! runs, is refused by its name; an option that changes nothing on this
//! engine (the beep, how much `mysql` says) is let through; a field Kerno
//! does not know is refused rather than dropped.

use serde_json::{Map, Value};

use super::{
    BackupFormat, BackupOptions, ClientFamily, EngineBackup, GlobalBackupOptions, RestoreOptions,
    ScriptOptions, TaskSettings, no_client_tools_text,
};
use crate::config::Engine;

/// The fields of each kind's settings, as a file writes them.
const BACKUP_FIELDS: [&str; 10] = [
    "database",
    "format",
    "content",
    "schemas",
    "tables",
    "engine",
    "output_folder",
    "file_pattern",
    "extra_args",
    "auth_user",
];
const GLOBAL_FIELDS: [&str; 13] = [
    "encoding",
    "schema_only",
    "globals_only",
    "roles_only",
    "tablespaces_only",
    "no_privileges",
    "no_owner",
    "role_passwords",
    "exclude_databases",
    "output_folder",
    "file_pattern",
    "extra_args",
    "auth_user",
];
const RESTORE_FIELDS: [&str; 14] = [
    "database",
    "input",
    "format",
    "clean",
    "if_exists",
    "create",
    "no_owner",
    "no_privileges",
    "jobs",
    "single_transaction",
    "disable_foreign_keys",
    "leave_out_missing",
    "extra_args",
    "auth_user",
];
const SCRIPT_FIELDS: [&str; 11] = [
    "database",
    "input",
    "log_level",
    "no_beep",
    "disable_foreign_keys",
    "code_page",
    "charset",
    "substitution",
    "go_on_error",
    "extra_args",
    "auth_user",
];
/// SQL Server's own backup and restore (D-176).
const SERVER_BACKUP_FIELDS: [&str; 6] = [
    "database",
    "path",
    "copy_only",
    "compression",
    "checksum",
    "replace_sets",
];
const SERVER_RESTORE_FIELDS: [&str; 5] = ["database", "path", "set", "replace", "checksum"];
/// Oracle's Data Pump, on the server (D-177).
const DATA_PUMP_EXPORT_FIELDS: [&str; 8] = [
    "schema",
    "tables",
    "directory",
    "file",
    "content",
    "compression",
    "version",
    "reuse_file",
];
const DATA_PUMP_IMPORT_FIELDS: [&str; 8] = [
    "schema",
    "target_schema",
    "tables",
    "directory",
    "file",
    "content",
    "table_exists",
    "skip_triggers",
];
/// `pg_dump`'s options in a backup's `engine` block.
const PG_DUMP_FIELDS: [&str; 9] = [
    "compression",
    "encoding",
    "inserts",
    "no_privileges",
    "no_owner",
    "clean",
    "if_exists",
    "create",
    "jobs",
];
/// `mysqldump`'s options in a backup's `engine` block.
const MYSQLDUMP_FIELDS: [&str; 10] = [
    "method",
    "routines",
    "events",
    "triggers",
    "extended_inserts",
    "add_drop_table",
    "disable_keys",
    "hex_blob",
    "comments",
    "jobs",
];

/// Fields of one family's tools in a kind's settings: `(kind, field)`.
/// `jobs` and the others not listed are every engine's.
const PG_ONLY: [(&str, &str); 8] = [
    ("restore", "clean"),
    ("restore", "if_exists"),
    ("restore", "create"),
    ("restore", "no_owner"),
    ("restore", "no_privileges"),
    ("restore", "single_transaction"),
    ("restore", "leave_out_missing"),
    ("backup", "schemas"),
];
/// A script's `no_beep` and `log_level` are MySQL's too, but change nothing
/// a run does: let through, and ignored, on PostgreSQL.
const MYSQL_ONLY: [(&str, &str); 2] = [
    ("restore", "disable_foreign_keys"),
    ("execute_script", "disable_foreign_keys"),
];
/// sqlcmd's code page (K88 S5b).
const MSSQL_ONLY: [(&str, &str); 1] = [("execute_script", "code_page")];
/// sqlplus's options (D-177).
const ORACLE_ONLY: [(&str, &str); 3] = [
    ("execute_script", "charset"),
    ("execute_script", "substitution"),
    ("execute_script", "go_on_error"),
];

/// What SQL Server's tasks are, for a kind it has none of.
const MSSQL_KINDS: &str = "SQL Server's tasks are execute_script (sqlcmd), server_backup and \
     server_restore (the server's own, on its disk)";
/// What Oracle's tasks are.
const ORACLE_KINDS: &str = "Oracle's tasks are execute_script (sqlplus), data_pump_export and \
     data_pump_import (Data Pump, on the server)";
/// Every kind, as a file names it.
const KINDS: &str = "backup, global_backup, restore, execute_script, server_backup, \
     server_restore, data_pump_export or data_pump_import";

/// The family whose tools a field belongs to, as words.
fn owner(family: ClientFamily) -> &'static str {
    match family {
        ClientFamily::Postgres => "a PostgreSQL option",
        ClientFamily::MySql => "a MySQL and MariaDB option",
        ClientFamily::SqlServer => "a SQL Server option",
        ClientFamily::Oracle => "an Oracle option",
    }
}

/// The refusal of `field`, an option of the other family's tools, on a
/// task that runs on `engine`.
pub(super) fn other_engine(field: &str, of: ClientFamily, engine: Engine) -> String {
    format!(
        "remove \"{field}\": it is {}, and this task runs on {}",
        owner(of),
        engine.label()
    )
}

/// Whether a value sets nothing: false, null, an empty list or text, or
/// `normal` (the log level).
fn is_off(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(on) => !on,
        Value::Array(items) => items.is_empty(),
        Value::String(text) => text.is_empty() || text == "normal",
        Value::Number(_) | Value::Object(_) => false,
    }
}

/// The settings of a task that runs on `engine`, read from a file's
/// `{"kind": …, "settings": {…}}`: what the file leaves out takes the
/// value Kerno's dialogs give it on `engine`; what does not fit `engine`
/// is refused in words that name the field as the file writes it.
pub fn settings_from_file(task: &Value, engine: Engine) -> Result<TaskSettings, String> {
    let family = ClientFamily::of(engine).ok_or_else(|| {
        format!(
            "{}: no task runs on a {} connection",
            no_client_tools_text(engine),
            engine.label()
        )
    })?;
    let kind = task
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the task needs \"kind\": {KINDS}"))?;
    let given = match task.get("settings") {
        Some(Value::Object(given)) => given,
        _ => return Err("the task needs \"settings\", an object".into()),
    };
    let (fields, defaults): (&[&str], Value) = match kind {
        "backup" | "global_backup" | "restore" if family == ClientFamily::SqlServer => {
            return Err(format!(
                "\"kind\": \"{kind}\" runs pg_dump or mysqldump, and this task runs on SQL \
                 Server: {MSSQL_KINDS}"
            ));
        }
        "backup" | "global_backup" | "restore" if family == ClientFamily::Oracle => {
            return Err(format!(
                "\"kind\": \"{kind}\" runs pg_dump or mysqldump, and this task runs on Oracle: \
                 {ORACLE_KINDS}"
            ));
        }
        "backup" => (&BACKUP_FIELDS, to_value(BackupOptions::new(engine, ""))?),
        "global_backup" if family == ClientFamily::Postgres => {
            (&GLOBAL_FIELDS, to_value(GlobalBackupOptions::default())?)
        }
        "global_backup" => {
            return Err(format!(
                "a global backup is PostgreSQL's pg_dumpall, and this task runs on {}",
                engine.label()
            ));
        }
        "restore" => {
            let mut options = RestoreOptions::new(engine, "", "", BackupFormat::Sql);
            // Parallel jobs or "create database" cannot run in one
            // transaction: a file that asks for them means outside one.
            if given.get("jobs").is_some_and(|jobs| !jobs.is_null())
                || given.get("create").and_then(Value::as_bool) == Some(true)
            {
                options.single_transaction = false;
            }
            (&RESTORE_FIELDS, to_value(options)?)
        }
        "execute_script" => (
            &SCRIPT_FIELDS,
            to_value(ScriptOptions::new(engine, "", ""))?,
        ),
        "server_backup" | "server_restore" if family != ClientFamily::SqlServer => {
            return Err(format!(
                "\"kind\": \"{kind}\" is SQL Server's own backup, and this task runs on {}",
                engine.label()
            ));
        }
        "server_backup" => (
            &SERVER_BACKUP_FIELDS,
            to_value(super::mssql::ServerBackupOptions::default())?,
        ),
        "server_restore" => (
            &SERVER_RESTORE_FIELDS,
            to_value(super::mssql::ServerRestoreOptions::default())?,
        ),
        "data_pump_export" | "data_pump_import" if family != ClientFamily::Oracle => {
            return Err(format!(
                "\"kind\": \"{kind}\" is Oracle's Data Pump, and this task runs on {}",
                engine.label()
            ));
        }
        "data_pump_export" => (
            &DATA_PUMP_EXPORT_FIELDS,
            to_value(super::oracle::DataPumpExport::default())?,
        ),
        "data_pump_import" => (
            &DATA_PUMP_IMPORT_FIELDS,
            to_value(super::oracle::DataPumpImport::default())?,
        ),
        other => {
            return Err(format!(
                "\"kind\": \"{other}\" is not a task Kerno knows: {KINDS}"
            ));
        }
    };
    for (field, value) in given {
        if !fields.contains(&field.as_str()) {
            return Err(format!(
                "remove \"{field}\": a {} task has no such field",
                kind.replace('_', " ")
            ));
        }
        let of = if PG_ONLY.contains(&(kind, field.as_str())) {
            ClientFamily::Postgres
        } else if MYSQL_ONLY.contains(&(kind, field.as_str())) {
            ClientFamily::MySql
        } else if MSSQL_ONLY.contains(&(kind, field.as_str())) {
            ClientFamily::SqlServer
        } else if ORACLE_ONLY.contains(&(kind, field.as_str())) {
            ClientFamily::Oracle
        } else {
            continue;
        };
        if of != family && !is_off(value) {
            return Err(other_engine(field, of, engine));
        }
    }
    let Value::Object(mut merged) = defaults else {
        return Err("Kerno could not read its own defaults".into());
    };
    // The fields a task must name: never filled in.
    for required in ["database", "input", "path", "schema", "directory", "file"] {
        merged.remove(required);
    }
    for (field, value) in given {
        if field == "engine" {
            let block = engine_block(value, family, engine, merged.get("engine"))?;
            merged.insert(field.clone(), block);
        } else {
            merged.insert(field.clone(), value.clone());
        }
    }
    let settings: TaskSettings = serde_json::from_value(serde_json::json!({
        "kind": kind,
        "settings": Value::Object(merged),
    }))
    .map_err(|error| format!("its settings cannot be read: {error}"))?;
    settings.fits(engine)?;
    Ok(settings)
}

/// A backup's `engine` block: its tag the task's engine's when left out,
/// its options over that tool's defaults; another tool's options refused.
fn engine_block(
    given: &Value,
    family: ClientFamily,
    engine: Engine,
    defaults: Option<&Value>,
) -> Result<Value, String> {
    let Value::Object(given) = given else {
        return Err("\"engine\" must be an object: the dump tool's options".into());
    };
    let (tag, fields, other, other_fields) = match family {
        ClientFamily::Postgres => (
            "postgres",
            &PG_DUMP_FIELDS[..],
            ClientFamily::MySql,
            &MYSQLDUMP_FIELDS[..],
        ),
        ClientFamily::MySql => (
            "mysql",
            &MYSQLDUMP_FIELDS[..],
            ClientFamily::Postgres,
            &PG_DUMP_FIELDS[..],
        ),
        ClientFamily::SqlServer => {
            return Err(format!("SQL Server has no dump tool: {MSSQL_KINDS}"));
        }
        ClientFamily::Oracle => {
            return Err(format!("Oracle has no dump tool here: {ORACLE_KINDS}"));
        }
    };
    if let Some(named) = given.get("engine")
        && named.as_str() != Some(tag)
    {
        return Err(format!(
            "the backup's \"engine\" block says \"engine\": {named}, which is not this task's: \
             it runs on {}. Write \"engine\": \"{tag}\" with its dump tool's options, or leave \
             the block out",
            engine.label()
        ));
    }
    let mut merged = match defaults {
        Some(Value::Object(defaults)) => defaults.clone(),
        _ => Map::new(),
    };
    for (field, value) in given {
        if field == "engine" {
            continue;
        }
        if !fields.contains(&field.as_str()) {
            return Err(if other_fields.contains(&field.as_str()) {
                format!(
                    "remove \"{field}\" from the backup's \"engine\" block: it is {} (its dump \
                     tool's), and this task runs on {}",
                    owner(other),
                    engine.label()
                )
            } else {
                format!(
                    "remove \"{field}\" from the backup's \"engine\" block: it has no such field"
                )
            });
        }
        merged.insert(field.clone(), value.clone());
    }
    merged.insert("engine".into(), Value::String(tag.into()));
    Ok(Value::Object(merged))
}

/// Whether pg_restore given the extra arguments `extra` stops at the first
/// error (`--exit-on-error`, `-e`, an abbreviation, `-e` in a cluster)
/// instead of going on to the end: what a restore says of a failure is
/// read from what it was given and printed, never assumed (K91).
pub fn stops_at_first_error(extra: &str) -> bool {
    /// pg_restore's short options that take a value: what follows one in
    /// a cluster is that value.
    const VALUED: &str = "dfFIjLnNPStTUhp";
    super::split_words(extra)
        .unwrap_or_default()
        .iter()
        .any(|word| {
            if let Some(long) = word.strip_prefix("--") {
                let name = long.split('=').next().unwrap_or_default();
                return name.len() >= 4 && "exit-on-error".starts_with(name);
            }
            word.strip_prefix('-').is_some_and(|cluster| {
                cluster
                    .chars()
                    .take_while(|letter| !VALUED.contains(*letter))
                    .any(|letter| letter == 'e')
            })
        })
}

fn to_value(value: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value)
        .map_err(|error| format!("Kerno could not read its defaults: {error}"))
}

impl TaskSettings {
    /// Whether these settings fit a task that runs on `engine`, or what to
    /// change, naming the field as a task file writes it. An option that
    /// changes nothing on `engine` (MySQL's beep and log level on
    /// PostgreSQL) fits: it is ignored. Checked when a task is imported,
    /// saved and run.
    pub fn fits(&self, engine: Engine) -> Result<(), String> {
        let family = ClientFamily::of(engine).ok_or_else(|| {
            format!(
                "{}: no task runs on a {} connection",
                no_client_tools_text(engine),
                engine.label()
            )
        })?;
        let refuse = |on: bool, field: &str, of: ClientFamily| match on && of != family {
            true => Err(other_engine(field, of, engine)),
            false => Ok(()),
        };
        let format_of = |format: BackupFormat| match format {
            BackupFormat::Custom | BackupFormat::Tar if family == ClientFamily::MySql => {
                Err(format!(
                    "\"format\": \"{}\" is a PostgreSQL archive, and this task runs on {}: MySQL \
                     and MariaDB backups are \"sql\" (one file) or \"directory\" (Kerno's folder of \
                     one file per table)",
                    format.label().to_lowercase(),
                    engine.label()
                ))
            }
            _ => Ok(()),
        };
        match self {
            Self::Backup(_) | Self::GlobalBackup(_) | Self::Restore(_)
                if family == ClientFamily::SqlServer =>
            {
                Err(format!(
                    "a {} runs pg_dump or mysqldump, and this task runs on SQL Server: \
                     {MSSQL_KINDS}",
                    self.label().to_lowercase()
                ))
            }
            Self::Backup(_) | Self::GlobalBackup(_) | Self::Restore(_)
                if family == ClientFamily::Oracle =>
            {
                Err(format!(
                    "a {} runs pg_dump or mysqldump, and this task runs on Oracle: {ORACLE_KINDS}",
                    self.label().to_lowercase()
                ))
            }
            Self::Backup(options) => {
                format_of(options.format)?;
                refuse(
                    !options.schemas.is_empty(),
                    "schemas",
                    ClientFamily::Postgres,
                )?;
                match (&options.engine, family) {
                    (EngineBackup::Postgres(_), ClientFamily::MySql) => Err(format!(
                        "the backup's \"engine\" block holds pg_dump's options (\"engine\": \
                         \"postgres\"), and this task runs on {}: write \"engine\": \"mysql\", or \
                         leave the block out",
                        engine.label()
                    )),
                    (EngineBackup::MySql(_), ClientFamily::Postgres) => Err(format!(
                        "the backup's \"engine\" block holds mysqldump's options (\"engine\": \
                         \"mysql\"), and this task runs on {}: write \"engine\": \"postgres\", or \
                         leave the block out",
                        engine.label()
                    )),
                    _ => Ok(()),
                }
            }
            Self::GlobalBackup(_) => match family {
                ClientFamily::Postgres => Ok(()),
                ClientFamily::MySql | ClientFamily::SqlServer | ClientFamily::Oracle => {
                    Err(format!(
                        "a global backup is PostgreSQL's pg_dumpall, and this task runs on {}",
                        engine.label()
                    ))
                }
            },
            Self::Restore(options) => {
                format_of(options.format)?;
                for (on, field) in [
                    (options.clean, "clean"),
                    (options.if_exists, "if_exists"),
                    (options.create, "create"),
                    (options.no_owner, "no_owner"),
                    (options.no_privileges, "no_privileges"),
                    (options.single_transaction, "single_transaction"),
                    (options.leave_out_missing, "leave_out_missing"),
                ] {
                    refuse(on, field, ClientFamily::Postgres)?;
                }
                refuse(
                    options.disable_foreign_keys,
                    "disable_foreign_keys",
                    ClientFamily::MySql,
                )
            }
            Self::ServerBackup(_) | Self::ServerRestore(_) => match family {
                ClientFamily::SqlServer => Ok(()),
                _ => Err(format!(
                    "a {} is SQL Server's own, and this task runs on {}",
                    self.label().to_lowercase(),
                    engine.label()
                )),
            },
            Self::DataPumpExport(_) | Self::DataPumpImport(_) => match family {
                ClientFamily::Oracle => Ok(()),
                _ => Err(format!(
                    "a {} is Oracle's Data Pump, and this task runs on {}",
                    self.label().to_lowercase(),
                    engine.label()
                )),
            },
            Self::ExecuteScript(options) => {
                refuse(
                    options.code_page.is_some(),
                    "code_page",
                    ClientFamily::SqlServer,
                )?;
                refuse(options.charset.is_some(), "charset", ClientFamily::Oracle)?;
                refuse(options.substitution, "substitution", ClientFamily::Oracle)?;
                refuse(options.go_on_error, "go_on_error", ClientFamily::Oracle)?;
                refuse(
                    options.disable_foreign_keys,
                    "disable_foreign_keys",
                    ClientFamily::MySql,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{DumpMethod, ScriptLogLevel};
    use serde_json::json;

    fn read(task: Value, engine: Engine) -> Result<TaskSettings, String> {
        settings_from_file(&task, engine)
    }

    /// The report of 2026-11-30: a PostgreSQL script task that leaves
    /// `no_beep` out ran with MySQL's beep and could not start.
    #[test]
    fn a_field_left_out_takes_the_value_of_the_task_s_engine() {
        let script = json!({"kind": "execute_script", "settings": {
            "database": "app", "input": "/tmp/seed.sql"}});
        let Ok(TaskSettings::ExecuteScript(pg)) = read(script.clone(), Engine::Postgres) else {
            panic!()
        };
        assert_eq!(
            pg,
            ScriptOptions::new(Engine::Postgres, "app", "/tmp/seed.sql")
        );
        assert!(!pg.no_beep);
        let Ok(TaskSettings::ExecuteScript(my)) = read(script, Engine::MariaDb) else {
            panic!()
        };
        assert!(my.no_beep);

        let restore = json!({"kind": "restore", "settings": {
            "database": "app", "input": "/tmp/app.dump"}});
        let Ok(TaskSettings::Restore(pg)) = read(restore.clone(), Engine::Postgres) else {
            panic!()
        };
        assert!(
            pg.single_transaction,
            "PostgreSQL restores in one transaction"
        );
        let Ok(TaskSettings::Restore(my)) = read(restore, Engine::MySql) else {
            panic!()
        };
        assert!(!my.single_transaction);
        // "Faster": jobs, outside one transaction.
        let faster = json!({"kind": "restore", "settings": {
            "database": "app", "input": "/tmp/app.dump", "jobs": 4}});
        let Ok(TaskSettings::Restore(pg)) = read(faster, Engine::Postgres) else {
            panic!()
        };
        assert_eq!((pg.jobs, pg.single_transaction), (Some(4), false));

        let backup = json!({"kind": "backup", "settings": {"database": "app"}});
        let Ok(TaskSettings::Backup(pg)) = read(backup.clone(), Engine::Postgres) else {
            panic!()
        };
        assert_eq!(pg, BackupOptions::new(Engine::Postgres, "app"));
        assert_eq!(pg.format, BackupFormat::Custom);
        let Ok(TaskSettings::Backup(my)) = read(backup, Engine::MySql) else {
            panic!()
        };
        assert_eq!(my, BackupOptions::new(Engine::MySql, "app"));
        // A block without its tag, or with part of its options.
        let partial = json!({"kind": "backup", "settings": {"database": "app",
            "format": "directory", "engine": {"jobs": 4}}});
        let Ok(TaskSettings::Backup(pg)) = read(partial.clone(), Engine::Postgres) else {
            panic!()
        };
        assert!(matches!(&pg.engine, EngineBackup::Postgres(o) if o.jobs == Some(4)));
        let Ok(TaskSettings::Backup(my)) = read(partial, Engine::MariaDb) else {
            panic!()
        };
        assert!(matches!(&my.engine, EngineBackup::MySql(o)
            if o.jobs == Some(4) && o.routines && o.method == DumpMethod::SingleTransaction));
    }

    #[test]
    fn what_another_engine_s_tool_would_do_is_refused_by_its_name() {
        let refused = |task: Value, engine| read(task, engine).unwrap_err();
        assert_eq!(
            refused(
                json!({"kind": "execute_script", "settings": {"database": "a", "input": "/s",
                    "disable_foreign_keys": true}}),
                Engine::Postgres
            ),
            "remove \"disable_foreign_keys\": it is a MySQL and MariaDB option, and this task \
             runs on PostgreSQL"
        );
        assert_eq!(
            refused(
                json!({"kind": "restore", "settings": {"database": "a", "input": "/r",
                    "no_owner": true}}),
                Engine::MySql
            ),
            "remove \"no_owner\": it is a PostgreSQL option, and this task runs on MySQL"
        );
        assert!(
            refused(
                json!({"kind": "backup", "settings": {"database": "a",
                    "engine": {"method": "lock_all_tables"}}}),
                Engine::Postgres
            )
            .starts_with("remove \"method\" from the backup's \"engine\" block: it is a MySQL")
        );
        assert!(
            refused(
                json!({"kind": "backup", "settings": {"database": "a",
                    "engine": {"engine": "mysql"}}}),
                Engine::Postgres
            )
            .contains("it runs on PostgreSQL")
        );
        assert!(
            refused(
                json!({"kind": "backup", "settings": {"database": "a", "format": "custom"}}),
                Engine::MariaDb
            )
            .starts_with("\"format\": \"custom\" is a PostgreSQL archive")
        );
        assert!(
            refused(
                json!({"kind": "global_backup", "settings": {}}),
                Engine::MySql
            )
            .contains("pg_dumpall")
        );
        // A field Kerno does not know is refused, never dropped.
        assert_eq!(
            refused(
                json!({"kind": "restore", "settings": {"database": "a", "input": "/r",
                    "exit_on_error": true}}),
                Engine::Postgres
            ),
            "remove \"exit_on_error\": a restore task has no such field"
        );
        // A database and a file are always named.
        assert!(
            refused(
                json!({"kind": "restore", "settings": {"input": "/r"}}),
                Engine::Postgres
            )
            .contains("database")
        );
        // No client tools: no task. Oracle has its own (D-177).
        assert!(
            refused(
                json!({"kind": "backup", "settings": {"database": "a"}}),
                Engine::Oracle
            )
            .contains("Oracle's tasks are execute_script (sqlplus)")
        );
        for engine in [Engine::Sqlite, Engine::Redis] {
            let why = refused(
                json!({"kind": "backup", "settings": {"database": "a"}}),
                engine,
            );
            assert!(
                why.contains(&format!("no task runs on a {} connection", engine.label())),
                "{why}"
            );
        }
    }

    /// SQL Server's task is a script run by sqlcmd (K88 S5b): its code page
    /// is its own option, refused elsewhere; the dump tools' kinds and the
    /// other engines' options are refused on it by name.
    #[test]
    fn sql_server_runs_script_tasks_only() {
        let task = json!({"kind": "execute_script", "settings": {"database": "shop",
            "input": "/s.sql", "code_page": 1252, "extra_args": "-l 30"}});
        let Ok(TaskSettings::ExecuteScript(options)) = read(task.clone(), Engine::SqlServer) else {
            panic!()
        };
        assert_eq!(
            (
                options.code_page,
                options.no_beep,
                options.extra_args.as_str()
            ),
            (Some(1252), false, "-l 30")
        );
        assert_eq!(
            read(task, Engine::Postgres).unwrap_err(),
            "remove \"code_page\": it is a SQL Server option, and this task runs on PostgreSQL"
        );
        let mysql_only = json!({"kind": "execute_script", "settings": {"database": "a",
            "input": "/s", "disable_foreign_keys": true}});
        assert!(
            read(mysql_only, Engine::SqlServer)
                .unwrap_err()
                .contains("MySQL and MariaDB option")
        );
        for kind in ["backup", "restore", "global_backup"] {
            let why = read(
                json!({"kind": kind, "settings": {"database": "a", "input": "/r"}}),
                Engine::SqlServer,
            )
            .unwrap_err();
            assert!(why.contains("SQL Server's tasks are"), "{why}");
        }
        let backup = TaskSettings::Backup(BackupOptions::new(Engine::SqlServer, "a"));
        assert!(backup.fits(Engine::SqlServer).is_err());
        let script = TaskSettings::ExecuteScript(ScriptOptions::new(Engine::SqlServer, "a", "/s"));
        let file = serde_json::to_value(&script).unwrap();
        assert_eq!(read(file, Engine::SqlServer), Ok(script));
    }

    /// SQL Server's own backup and restore as tasks (D-176): read with their
    /// defaults (copy only and checksum on), their statements built, refused
    /// on another engine, a restore's file moves never kept.
    #[test]
    fn the_server_s_own_backup_and_restore_are_tasks() {
        let backup = json!({"kind": "server_backup", "settings": {"database": "shop",
            "path": "/var/opt/mssql/backup/shop.bak"}});
        let Ok(TaskSettings::ServerBackup(options)) = read(backup.clone(), Engine::SqlServer)
        else {
            panic!()
        };
        assert!(options.copy_only && options.checksum && !options.replace_sets);
        assert!(
            read(backup, Engine::Postgres)
                .unwrap_err()
                .contains("SQL Server's own backup")
        );
        let restore = json!({"kind": "server_restore", "settings": {"database": "copy",
            "path": "/b/shop.bak", "set": 2, "replace": true}});
        let Ok(settings @ TaskSettings::ServerRestore(_)) = read(restore, Engine::SqlServer) else {
            panic!()
        };
        assert!(settings.writes());
        let file = serde_json::to_value(&settings).unwrap();
        assert!(file["settings"].get("moves").is_none(), "{file}");
        assert_eq!(read(file, Engine::SqlServer), Ok(settings));
        // A path is always named; a relative one is refused.
        assert!(
            read(
                json!({"kind": "server_backup", "settings": {"database": "shop"}}),
                Engine::SqlServer
            )
            .is_err()
        );
        let relative = json!({"kind": "server_backup", "settings": {"database": "shop",
            "path": "shop.bak"}});
        let settings = read(relative, Engine::SqlServer).unwrap();
        assert!(settings.check(Engine::SqlServer).is_err());
        // What the other kinds hold is no field of these.
        let foreign = json!({"kind": "server_backup", "settings": {"database": "shop",
            "path": "/b/x.bak", "output_folder": "/tmp"}});
        assert!(
            read(foreign, Engine::SqlServer)
                .unwrap_err()
                .contains("no such field")
        );
    }

    /// The files people have today: the other engine's options at the
    /// values that do nothing, and MySQL's beep on PostgreSQL, still read.
    #[test]
    fn options_that_change_nothing_are_let_through() {
        let old = json!({"kind": "execute_script", "settings": {"database": "a", "input": "/s",
            "no_beep": true, "log_level": "verbose", "disable_foreign_keys": false}});
        let Ok(TaskSettings::ExecuteScript(options)) = read(old, Engine::Postgres) else {
            panic!()
        };
        assert!(options.no_beep && options.log_level == ScriptLogLevel::Verbose);
        let restore = json!({"kind": "restore", "settings": {"database": "a", "input": "/r",
            "single_transaction": false, "clean": false, "jobs": null}});
        assert!(read(restore, Engine::MySql).is_ok());
    }

    #[test]
    fn a_restore_told_to_stop_at_the_first_error_is_seen() {
        for stops in ["--exit-on-error", "-e", "--exit", "-ve", "--jobs=4 -e"] {
            assert!(stops_at_first_error(stops), "{stops}");
        }
        for goes_on in ["", "--jobs=4", "-j4", "-d e", "-Fe", "--verbose", "--ex"] {
            assert!(!stops_at_first_error(goes_on), "{goes_on}");
        }
    }

    /// What a dialog saves reads back the same, on every engine.
    #[test]
    fn what_kerno_writes_reads_back_the_same() {
        for engine in [Engine::Postgres, Engine::MySql, Engine::MariaDb] {
            let mut restore = RestoreOptions::new(engine, "a", "/r", BackupFormat::Sql);
            restore.extra_args = "--verbose".into();
            let mut tasks = vec![
                TaskSettings::Backup(BackupOptions::new(engine, "a")),
                TaskSettings::Restore(restore),
                TaskSettings::ExecuteScript(ScriptOptions::new(engine, "a", "/s")),
            ];
            if engine == Engine::Postgres {
                tasks.push(TaskSettings::GlobalBackup(GlobalBackupOptions::default()));
            }
            for task in tasks {
                let file = serde_json::to_value(&task).unwrap();
                assert_eq!(read(file, engine), Ok(task));
            }
        }
    }
}
