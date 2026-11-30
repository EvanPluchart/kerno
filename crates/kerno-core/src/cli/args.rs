//! The command line of `kerno connections`, `kerno schema` and `kerno
//! query`, read by hand (no parser crate): `--name value` or
//! `--name=value`, `--` ends the options, `-h`/`--help` anywhere asks for
//! the subcommand's help.

use std::path::PathBuf;
use std::time::Duration;

/// How `kerno query` prints its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Columns aligned for a person to read.
    Table,
    /// One JSON object: the columns, the rows, whether some were left out.
    Json,
    /// One JSON object per row and per line.
    NdJson,
    /// RFC 4180 CSV with a header.
    Csv,
    /// Tab-separated values with a header.
    Tsv,
}

/// Where the statement of `kerno query` comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sql {
    /// Given as an argument.
    Text(String),
    /// Read from this file (`--file`).
    File(PathBuf),
    /// Read from standard input (`-`).
    Stdin,
}

/// What every subcommand that connects takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// A saved connection's name or id, or a connection URL.
    pub connection: String,
    /// `--database`.
    pub database: Option<String>,
    /// `--password-stdin`: the password is the first line of standard input.
    pub password_stdin: bool,
}

/// `kerno schema`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaArgs {
    pub target: Target,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub json: bool,
}

/// `kerno query`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryArgs {
    pub target: Target,
    pub format: Format,
    pub max_rows: u64,
    /// `--max-changes`: the most rows a counted write may change.
    pub max_changes: u64,
    pub timeout: Option<Duration>,
    pub sql: Sql,
    /// `--write`: the session is not read-only and a statement that writes
    /// may run, where the connection and its environment allow it.
    pub write: bool,
}

/// `kerno task run` (K91).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRunArgs {
    /// The task's name (exact, else ignoring case when only one matches).
    pub name: String,
    /// `--write`: a task that writes (a restore, a script) may run, where
    /// the connection and its environment allow it.
    pub write: bool,
    /// `--dry-run`: print the command and what it would write, run nothing.
    pub dry_run: bool,
    /// `--overwrite`: a backup may replace a file of the same name.
    pub overwrite: bool,
    /// `--leave-out-missing`: as the restore's `leave_out_missing`, for
    /// this run.
    pub leave_out_missing: bool,
    pub password_stdin: bool,
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Connections {
        json: bool,
    },
    Schema(SchemaArgs),
    Query(QueryArgs),
    /// `kerno tasks [--json]`.
    Tasks {
        json: bool,
    },
    /// `kerno tasks import <file>`.
    TasksImport(PathBuf),
    /// `kerno tasks export [--connection C] [--with-connections]`.
    TasksExport {
        connection: Option<String>,
        with_connections: bool,
    },
    /// `kerno task run <name> […]`.
    TaskRun(TaskRunArgs),
    /// Print this help and stop.
    Help(&'static str),
}

/// The rows `kerno query` prints when `--max-rows` is not given.
pub const DEFAULT_MAX_ROWS: u64 = 1000;

/// The rows a counted write may change when `--max-changes` is not given.
pub const DEFAULT_MAX_CHANGES: u64 = 100;

/// The subcommands, as the first argument.
pub const SUBCOMMANDS: [&str; 6] = ["connections", "schema", "query", "tasks", "task", "mcp"];

/// Reads the arguments after the program name, the subcommand first. `Err`
/// is the usage error to print (exit 2).
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else {
        return Ok(Command::Help(super::USAGE));
    };
    if matches!(command.as_str(), "tasks" | "task") {
        return parse_tasks(command, rest);
    }
    let help = match command.as_str() {
        "connections" => super::CONNECTIONS_HELP,
        "schema" => super::SCHEMA_HELP,
        "query" => super::QUERY_HELP,
        "help" | "--help" | "-h" => return Ok(Command::Help(super::USAGE)),
        other => return Err(format!("unknown command {other}")),
    };
    let mut options = Options::default();
    let mut positional = Vec::new();
    let mut words = rest.iter();
    let mut only_positional = false;
    while let Some(word) = words.next() {
        if only_positional || word == "-" || !word.starts_with('-') {
            positional.push(word.clone());
            continue;
        }
        if word == "--" {
            only_positional = true;
            continue;
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (word.as_str(), None),
        };
        if matches!(name, "-h" | "--help") {
            return Ok(Command::Help(help));
        }
        let takes_value = VALUED.contains(&name);
        let value = match (takes_value, inline) {
            (true, Some(value)) => Some(value),
            (true, None) => Some(
                words
                    .next()
                    .cloned()
                    .ok_or_else(|| format!("{name} needs a value"))?,
            ),
            (false, Some(_)) => return Err(format!("{name} takes no value")),
            (false, None) => None,
        };
        options.set(name, value)?;
    }
    let allowed: &[&str] = match command.as_str() {
        "connections" => &["--json"],
        "schema" => &[
            "--database",
            "--schema",
            "--table",
            "--json",
            "--password-stdin",
        ],
        _ => &[
            "--database",
            "--format",
            "--max-rows",
            "--max-changes",
            "--timeout",
            "--file",
            "--write",
            "--password-stdin",
        ],
    };
    if let Some(name) = options.given.iter().find(|name| !allowed.contains(name)) {
        return Err(format!("{command} does not take {name}"));
    }
    let mut positional = positional.into_iter();
    if command == "connections" {
        if let Some(extra) = positional.next() {
            return Err(format!("connections takes no argument ({extra})"));
        }
        return Ok(Command::Connections { json: options.json });
    }
    let target = Target {
        connection: positional
            .next()
            .ok_or("give a connection: its name, its id or a URL")?,
        database: options.database,
        password_stdin: options.password_stdin,
    };
    if command == "schema" {
        if let Some(extra) = positional.next() {
            return Err(format!(
                "schema takes one connection ({extra} is one too many)"
            ));
        }
        return Ok(Command::Schema(SchemaArgs {
            target,
            schema: options.schema,
            table: options.table,
            json: options.json,
        }));
    }
    let sql = match (positional.next(), options.file) {
        (Some(_), Some(_)) => return Err("give the SQL or --file, not both".into()),
        (Some(text), None) if text == "-" => Sql::Stdin,
        (Some(text), None) => Sql::Text(text),
        (None, Some(file)) => Sql::File(file),
        (None, None) => {
            return Err(
                "give the SQL: as an argument, --file FILE, or - for standard input".into(),
            );
        }
    };
    if let Some(extra) = positional.next() {
        return Err(format!(
            "give the SQL as one argument, in quotes ({extra} is one too many)"
        ));
    }
    if sql == Sql::Stdin && target.password_stdin {
        return Err("standard input holds either the password or the SQL, not both".into());
    }
    Ok(Command::Query(QueryArgs {
        target,
        format: options.format.unwrap_or(Format::Table),
        max_rows: options.max_rows.unwrap_or(DEFAULT_MAX_ROWS),
        max_changes: options.max_changes.unwrap_or(DEFAULT_MAX_CHANGES),
        timeout: options.timeout,
        sql,
        write: options.write,
    }))
}

/// `kerno tasks …` and `kerno task run …` (K91): `--name` flags only,
/// `--connection` the one with a value.
fn parse_tasks(command: &str, rest: &[String]) -> Result<Command, String> {
    let mut positional = Vec::new();
    let mut flags: Vec<&str> = Vec::new();
    let mut connection = None;
    let mut words = rest.iter();
    let mut only_positional = false;
    while let Some(word) = words.next() {
        if only_positional || !word.starts_with('-') || word == "-" {
            positional.push(word.clone());
            continue;
        }
        if word == "--" {
            only_positional = true;
            continue;
        }
        if matches!(word.as_str(), "-h" | "--help") {
            return Ok(Command::Help(super::TASKS_HELP));
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (word.as_str(), None),
        };
        const FLAGS: [&str; 7] = [
            "--json",
            "--with-connections",
            "--write",
            "--dry-run",
            "--overwrite",
            "--leave-out-missing",
            "--password-stdin",
        ];
        if name == "--connection" {
            if connection.is_some() {
                return Err("--connection is given twice".into());
            }
            let value = match inline {
                Some(value) => value,
                None => words.next().cloned().ok_or("--connection needs a value")?,
            };
            if value.is_empty() {
                return Err("--connection needs a name".into());
            }
            connection = Some(value);
            continue;
        }
        let Some(flag) = FLAGS.into_iter().find(|flag| *flag == name) else {
            return Err(format!("unknown option {name}"));
        };
        if inline.is_some() {
            return Err(format!("{name} takes no value"));
        }
        if flags.contains(&flag) {
            return Err(format!("{name} is given twice"));
        }
        flags.push(flag);
    }
    let mut positional = positional.into_iter();
    let what = positional.next();
    let allowed: &[&str] = match (command, what.as_deref()) {
        ("tasks", None) => &["--json"],
        ("tasks", Some("import")) => &[],
        ("tasks", Some("export")) => &["--with-connections"],
        ("task", Some("run")) => &[
            "--write",
            "--dry-run",
            "--overwrite",
            "--leave-out-missing",
            "--password-stdin",
        ],
        ("tasks", Some(other)) => {
            return Err(format!(
                "tasks takes import or export, not {other} (to run one: kerno task run <name>)"
            ));
        }
        (_, other) => {
            return Err(format!(
                "task takes run <name>{}",
                other.map_or(String::new(), |other| format!(", not {other}"))
            ));
        }
    };
    if let Some(flag) = flags.iter().find(|flag| !allowed.contains(flag)) {
        return Err(format!(
            "{command} {} does not take {flag}",
            what.as_deref().unwrap_or("")
        )
        .replace("  ", " "));
    }
    if connection.is_some() && what.as_deref() != Some("export") {
        return Err("only tasks export takes --connection".into());
    }
    let has = |flag: &str| flags.contains(&flag);
    let one = |positional: &mut std::vec::IntoIter<String>, what: &str| {
        let value = positional.next().ok_or_else(|| format!("give {what}"))?;
        match positional.next() {
            Some(extra) => Err(format!("give one {what} ({extra} is one too many)")),
            None => Ok(value),
        }
    };
    match what.as_deref() {
        None => Ok(Command::Tasks {
            json: has("--json"),
        }),
        Some("import") => Ok(Command::TasksImport(PathBuf::from(one(
            &mut positional,
            "the file to import",
        )?))),
        Some("export") => match positional.next() {
            Some(extra) => Err(format!("tasks export takes no argument ({extra})")),
            None => Ok(Command::TasksExport {
                connection,
                with_connections: has("--with-connections"),
            }),
        },
        _ => Ok(Command::TaskRun(TaskRunArgs {
            name: one(&mut positional, "the task's name")?,
            write: has("--write"),
            dry_run: has("--dry-run"),
            overwrite: has("--overwrite"),
            leave_out_missing: has("--leave-out-missing"),
            password_stdin: has("--password-stdin"),
        })),
    }
}

/// The options that take a value.
const VALUED: [&str; 8] = [
    "--database",
    "--schema",
    "--table",
    "--format",
    "--max-rows",
    "--max-changes",
    "--timeout",
    "--file",
];

/// The options given, checked one by one.
#[derive(Default)]
struct Options {
    given: Vec<&'static str>,
    json: bool,
    write: bool,
    password_stdin: bool,
    database: Option<String>,
    schema: Option<String>,
    table: Option<String>,
    format: Option<Format>,
    max_rows: Option<u64>,
    max_changes: Option<u64>,
    timeout: Option<Duration>,
    file: Option<PathBuf>,
}

impl Options {
    fn set(&mut self, name: &str, value: Option<String>) -> Result<(), String> {
        let known = [
            "--json",
            "--write",
            "--password-stdin",
            "--database",
            "--schema",
            "--table",
            "--format",
            "--max-rows",
            "--max-changes",
            "--timeout",
            "--file",
        ];
        let Some(name) = known.into_iter().find(|known| *known == name) else {
            return Err(format!("unknown option {name}"));
        };
        if self.given.contains(&name) {
            return Err(format!("{name} is given twice"));
        }
        self.given.push(name);
        let value = value.unwrap_or_default();
        let empty = |what: &str| format!("{name} needs {what}");
        match name {
            "--json" => self.json = true,
            "--write" => self.write = true,
            "--password-stdin" => self.password_stdin = true,
            "--database" | "--schema" | "--table" if value.is_empty() => {
                return Err(empty("a name"));
            }
            "--database" => self.database = Some(value),
            "--schema" => self.schema = Some(value),
            "--table" => self.table = Some(value),
            "--file" if value.is_empty() => return Err(empty("a file")),
            "--file" => self.file = Some(PathBuf::from(value)),
            "--format" => {
                self.format = Some(match value.as_str() {
                    "table" => Format::Table,
                    "json" => Format::Json,
                    "ndjson" => Format::NdJson,
                    "csv" => Format::Csv,
                    "tsv" => Format::Tsv,
                    _ => {
                        return Err(format!(
                            "--format is table, json, ndjson, csv or tsv, not {value}"
                        ));
                    }
                })
            }
            "--max-rows" => match value.parse::<u64>() {
                Ok(rows) if rows > 0 => self.max_rows = Some(rows),
                _ => return Err(format!("--max-rows is a whole number above 0, not {value}")),
            },
            "--max-changes" => match value.parse::<u64>() {
                Ok(rows) => self.max_changes = Some(rows),
                _ => return Err(format!("--max-changes is a whole number, not {value}")),
            },
            _ => match value.parse::<f64>() {
                Ok(seconds) if seconds > 0.0 && seconds <= 86_400.0 => {
                    self.timeout = Some(Duration::from_secs_f64(seconds));
                }
                _ => {
                    return Err(format!(
                        "--timeout is a number of seconds above 0, at most a day, not {value}"
                    ));
                }
            },
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, String> {
        super::parse(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    fn query(args: &[&str]) -> QueryArgs {
        match parse(args) {
            Ok(Command::Query(query)) => query,
            other => panic!("not a query: {other:?}"),
        }
    }

    #[test]
    fn connections_takes_json_only() {
        assert_eq!(
            parse(&["connections"]),
            Ok(Command::Connections { json: false })
        );
        assert_eq!(
            parse(&["connections", "--json"]),
            Ok(Command::Connections { json: true })
        );
        assert!(parse(&["connections", "local"]).is_err());
        assert!(parse(&["connections", "--write"]).is_err());
    }

    #[test]
    fn schema_reads_its_levels() {
        let Ok(Command::Schema(schema)) = parse(&[
            "schema",
            "shop db",
            "--database=kerno",
            "--schema",
            "shop",
            "--table",
            "orders",
            "--json",
        ]) else {
            panic!("not a schema");
        };
        assert_eq!(schema.target.connection, "shop db");
        assert_eq!(schema.target.database.as_deref(), Some("kerno"));
        assert_eq!(schema.schema.as_deref(), Some("shop"));
        assert_eq!(schema.table.as_deref(), Some("orders"));
        assert!(schema.json);
        assert!(parse(&["schema"]).is_err());
        assert!(parse(&["schema", "a", "b"]).is_err());
        assert!(parse(&["schema", "a", "--format", "csv"]).is_err());
        assert!(parse(&["schema", "a", "--table="]).is_err());
    }

    #[test]
    fn query_defaults_and_options() {
        let plain = query(&["query", "local", "select 1"]);
        assert_eq!(plain.sql, Sql::Text("select 1".into()));
        assert_eq!(plain.format, Format::Table);
        assert_eq!(plain.max_rows, DEFAULT_MAX_ROWS);
        assert_eq!(plain.timeout, None);
        assert!(!plain.write && !plain.target.password_stdin);

        let full = query(&[
            "query",
            "--format",
            "ndjson",
            "local",
            "--max-rows=5",
            "--timeout",
            "1.5",
            "--write",
            "--file",
            "a.sql",
        ]);
        assert_eq!(full.format, Format::NdJson);
        assert_eq!(full.max_rows, 5);
        assert_eq!(full.max_changes, DEFAULT_MAX_CHANGES);
        assert_eq!(
            query(&["query", "local", "x", "--max-changes", "0"]).max_changes,
            0
        );
        assert_eq!(full.timeout, Some(Duration::from_millis(1500)));
        assert_eq!(full.sql, Sql::File("a.sql".into()));
        assert!(full.write);

        assert_eq!(query(&["query", "local", "-"]).sql, Sql::Stdin);
        // A statement that starts with a dash, after `--`.
        assert_eq!(
            query(&["query", "local", "--", "-- a comment\nselect 1"]).sql,
            Sql::Text("-- a comment\nselect 1".into())
        );
    }

    #[test]
    fn query_usage_errors() {
        for args in [
            &["query", "local"][..],
            &["query", "local", "select 1", "--file", "a.sql"],
            &["query", "local", "select", "1"],
            &["query", "local", "select 1", "--max-rows", "0"],
            &["query", "local", "select 1", "--max-rows", "many"],
            &["query", "local", "select 1", "--max-changes", "-1"],
            &["schema", "local", "--max-changes", "5"],
            &["query", "local", "select 1", "--timeout", "-1"],
            &["query", "local", "select 1", "--timeout"],
            &["query", "local", "select 1", "--format", "xml"],
            &["query", "local", "select 1", "--write", "--write"],
            &["query", "local", "select 1", "--write=yes"],
            &["query", "local", "select 1", "--table", "t"],
            &["query", "local", "select 1", "--verbose"],
            &["query", "local", "-", "--password-stdin"],
            &["frobnicate"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn tasks_commands_and_their_options() {
        assert_eq!(parse(&["tasks"]), Ok(Command::Tasks { json: false }));
        assert_eq!(
            parse(&["tasks", "--json"]),
            Ok(Command::Tasks { json: true })
        );
        assert_eq!(
            parse(&["tasks", "import", "kerno-tasks.json"]),
            Ok(Command::TasksImport("kerno-tasks.json".into()))
        );
        assert_eq!(
            parse(&[
                "tasks",
                "export",
                "--connection=Local",
                "--with-connections"
            ]),
            Ok(Command::TasksExport {
                connection: Some("Local".into()),
                with_connections: true
            })
        );
        assert_eq!(
            parse(&["task", "run", "Restore yesterday", "--write", "--dry-run"]),
            Ok(Command::TaskRun(TaskRunArgs {
                name: "Restore yesterday".into(),
                write: true,
                dry_run: true,
                overwrite: false,
                leave_out_missing: false,
                password_stdin: false,
            }))
        );
        for args in [
            &["tasks", "run", "x"][..],
            &["task", "x"],
            &["task", "run"],
            &["task", "run", "a", "b"],
            &["tasks", "import"],
            &["tasks", "--write"],
            &["tasks", "import", "f", "--json"],
            &["task", "run", "a", "--write=yes"],
            &["task", "run", "a", "--write", "--write"],
            &["task", "run", "a", "--connection", "c"],
            &["tasks", "export", "--connection"],
            &["task", "run", "a", "--allow-production"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        assert_eq!(
            parse(&["task", "run", "--help"]),
            Ok(Command::Help(super::super::TASKS_HELP))
        );
    }

    #[test]
    fn help_anywhere() {
        assert_eq!(
            parse(&["query", "local", "--help"]),
            Ok(Command::Help(super::super::QUERY_HELP))
        );
        assert_eq!(
            parse(&["schema", "-h"]),
            Ok(Command::Help(super::super::SCHEMA_HELP))
        );
        assert_eq!(parse(&[]), Ok(Command::Help(super::super::USAGE)));
    }
}
