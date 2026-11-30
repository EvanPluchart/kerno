//! Kerno on the command line, for scripts and agents (K83, D-149): `kerno
//! connections`, `kerno schema` and `kerno query`, without a window.
//!
//! Read-only unless `--write` is given, and even then never a statement
//! Kerno would show and ask about: a command line run by an agent cannot be
//! asked. What it prints goes to whoever runs it, and an agent sends it on
//! to its model; nothing else leaves the machine. A password is never
//! printed, logged, or put on a command line by Kerno.
//!
//! [`run`] does the work without parsing or printing; [`mcp`] serves it to
//! an agent over the Model Context Protocol (K87); [`args`] reads the
//! command line and [`print`] the answers.

mod args;
mod guard;
pub mod mcp;
mod print;
pub mod run;
mod tasks;

use std::io::{self, BufRead as _, Read as _, Write as _};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

pub use args::SUBCOMMANDS;
use args::{Command, Format, QueryArgs, SchemaArgs, Sql};
use run::{Failure, Kerno, LeftOut, QueryRequest, SchemaRequest};

use crate::config::Secret;
use crate::driver::Driver;

/// What `kerno-cli --help` prints, and `kerno help`.
pub const USAGE: &str = "\
Kerno on the command line: saved connections, their schema, and queries.

Usage: kerno connections [--json]
       kerno schema <connection> [--database D] [--schema S] [--table T] [--json]
       kerno query <connection> [options] <SQL | --file FILE | ->
       kerno tasks [--json] | tasks import <file> | tasks export [options]
       kerno task run <name> [--write] [--dry-run] [--overwrite] […]
       kerno mcp --connection <name> […] (an MCP server for an AI agent)

<connection> is a saved connection's name or id, or a connection URL.
Queries run read-only unless --write is given. `kerno <command> --help`
says more about each command.

What these commands print goes to whoever runs them: an agent that runs
them sends it to its model.
";

/// `kerno connections --help`.
pub const CONNECTIONS_HELP: &str = "\
Usage: kerno connections [--json]

Lists the saved connections: name, engine, server or file, database, user,
environment, read-only, folder and id. Never a password, a passphrase, a key
or a password command.

  --json    One JSON array, an object per connection.

Examples:
  kerno connections
  kerno connections --json
";

/// `kerno schema --help`.
pub const SCHEMA_HELP: &str = "\
Usage: kerno schema <connection> [--database D] [--schema S] [--table T] [--json]

What Kerno's schema tree shows, one level at a time:
  without options   the databases (the one the connection opens on marked);
  --database D      its schemas (PostgreSQL), or its tables and views
                    (MySQL, MariaDB, SQLite: `main`);
  --schema S        its tables and views, with their kind and row estimate;
  --table T         its columns (type, nullable, default, key), indexes and
                    foreign keys, in --schema S or the connection's schema.

  --json            JSON instead of text.
  --password-stdin  The password is the first line of standard input (for a
                    connection that asks for it each time).

<connection> is a saved connection's name (exact, else ignoring case when
only one matches) or its id, or a connection URL (postgres://, mysql://,
mariadb://). The session is read-only on the server.

Examples:
  kerno schema \"Shop (local)\" --database shop --schema public
  kerno schema shop --schema public --table orders --json
";

/// `kerno query --help`.
pub const QUERY_HELP: &str = "\
Usage: kerno query <connection> [options] <SQL | --file FILE | ->

Runs one statement and prints its rows. SQL comes as one argument, from a
file, or from standard input (-).

  --database D      Run it in database D instead of the connection's own.
  --format F        table (the default), json, ndjson, csv or tsv. NULL and
                    an empty string differ in each: null and \"\" in JSON, an
                    empty field and \"\" in CSV and TSV, the NULL text of
                    Kerno's settings in the table. CSV is data and keeps
                    every byte; the table, TSV and every message on standard
                    error show control characters as escapes (\\x1b,
                    \\u{202e}), and JSON writes them as \\u escapes.
  --max-rows N      Print at most N rows (default 1000). When rows were left
                    out, JSON says so in \"truncated\", other formats in a
                    line on standard error.
  --max-changes N   With --write, the most rows an UPDATE, DELETE, MERGE,
                    REPLACE, INSERT ... SELECT or CREATE TABLE ... AS SELECT
                    may change (default 100). It runs in a transaction: past
                    N it is rolled back and refused, saying how many.
  --timeout SECONDS Stop the statement on the server after this long.
  --write           Allow a statement that changes data (see below).
  --password-stdin  The password is the first line of standard input (for a
                    connection that asks for it each time).

Safety:
  - Without --write only what Kerno knows to be a read runs: SELECT, VALUES,
    TABLE and WITH that hold no INSERT, UPDATE, DELETE, MERGE, INTO, FOR
    UPDATE or DDL; SHOW; EXPLAIN of a read; DESCRIBE; SQLite's pragmas that
    only read. Everything else (CALL, DO, EXECUTE, PREPARE, SET, COPY, LOAD,
    a transaction command, anything unknown) is refused as one that may write.
  - A function with side effects called from a SELECT cannot be seen. The
    session is therefore also read-only on the server, for a read given
    --write too: PostgreSQL, MySQL (5.6.5 and later), MariaDB, and SQLite
    (the file opened read-only). That stops a function that writes data; it
    does not stop one that reads a file on the server, sends a signal, ends
    another session, takes a lock or sleeps, where the account may do so:
    such functions are refused by name (pg_read_file, pg_sleep, nextval,
    set_config, dblink, LOAD_FILE, SLEEP, GET_LOCK and their families), with
    --write too. A guard, not a proof: a function of the database's own can
    do the same. Give the command line an account that may only read.
  - What a server could read otherwise than Kerno is refused: a comment
    MySQL runs (/*! ... */, /*M! ... */), a hint that sets a variable
    (SET_VAR), a control character outside a string, and SQL that the
    server's settings (NO_BACKSLASH_ESCAPES, ANSI_QUOTES, PostgreSQL's
    standard_conforming_strings = off) would read as several statements or
    as a write.
  - With --write only the writes Kerno understands run: INSERT (an upsert
    too), UPDATE and DELETE with a WHERE, MERGE, and CREATE of a table, an
    index, a view, a sequence or a schema. A WHERE that obviously holds for
    every row (WHERE true, WHERE 1 = 1, WHERE id = id) is refused, and what
    changes rows is counted against --max-changes. On MySQL and MariaDB a
    change to a view or to a table that cannot roll back (MyISAM, MEMORY…)
    is refused, and so is CREATE TABLE ... SELECT (kept at once).
  - With --write too, a read-only connection refuses, and so does a
    connection whose environment asks before statements run (production
    does): run those in Kerno.
  - A statement that can remove data for good (DROP, TRUNCATE, ALTER, or a
    DELETE or UPDATE without WHERE) is always refused: Kerno asks before
    running one, and a command line cannot be asked.
  - One statement a call: SQL holding several is refused. The server reads
    the statement first (it prepares it, without running it): what it does
    not take as one statement, or cannot prepare, does not run.
  - Ctrl-C, SIGTERM, SIGHUP and --timeout stop the statement on the server.

Exit status: 0 done, 1 a failure (connection, SQL, refusal), 2 a usage error.

Examples:
  kerno query shop \"select id, email from customers limit 5\" --format json
  echo \"update orders set state = 'paid' where id = 42\" | kerno query shop --write -
";

/// `kerno tasks --help` and `kerno task run --help` (K91).
pub const TASKS_HELP: &str = "\
Usage: kerno tasks [--json]
       kerno tasks import <file>
       kerno tasks export [--connection C] [--with-connections]
       kerno task run <name> [--write] [--dry-run] [--overwrite] [--leave-out-missing]
                             [--password-stdin]

Kerno's saved tasks (Tools ▸ Tasks): backups, restores, global backups and
scripts, with their settings. The file is the one of Kerno's \"Export
connections\" (docs/GUIDE.md, \"Tasks as a file\"): never a password.

  tasks               Lists them: name, kind, connection, database, last run
                      and how it ended. --json: one JSON array.
  tasks import FILE   Adds the file's tasks (and its new connections), or
                      replaces those of the same name, and says what it
                      added, replaced or refused, and why. A task whose
                      settings do not fit its engine refuses the file.
  tasks export        Prints the saved tasks as a file; --connection C only
                      those of one connection; --with-connections their
                      connections too.
  task run NAME       Runs a task, the tool's output as it comes; the exit
                      status is the run's.

  --write             A task that writes (a restore, a script, a MySQL
                      folder backup that blocks writes) may run.
  --dry-run           Prints the command and what it would change, runs
                      nothing.
  --overwrite         A backup may replace a file of the same name.
  --leave-out-missing A PostgreSQL restore leaves out what the server lacks:
                      extensions it does not offer, owners it does not have
                      (the task's \"leave_out_missing\", for this run).
  --password-stdin    The password is the first line of standard input.

Safety:
  - A backup reads: it runs on any connection, production included, and
    never replaces a file without --overwrite (a folder never).
  - A task that writes needs --write, and is refused on a read-only
    connection and wherever the connection's environment asks first
    (production does): run it in Kerno, which shows it and asks. No option
    lifts that.
  - Before a write runs, standard error says the database it changes and
    the file it reads.
  - A password is never printed or stored: it comes from where the
    connection takes it (the secret store, a password command, ~/.pgpass).
  - Ctrl-C, SIGTERM and SIGHUP stop the tool.

Exit status: 0 done, 1 a failure or a refusal, 2 a usage error.

Examples:
  kerno tasks import kerno-tasks.json
  kerno task run \"Restore yesterday's backup\" --write --dry-run
  kerno task run \"Restore yesterday's backup\" --write
";

/// Whether the arguments after the program name are a command of this
/// module (the app opens its window for the others).
pub fn is_command(args: &[String]) -> bool {
    args.first()
        .is_some_and(|first| SUBCOMMANDS.contains(&first.as_str()))
}

/// Runs the command the arguments after the program name give, with the
/// drivers the program was built with; returns the exit status. Every
/// session, tunnel and task it opened is closed when it returns.
pub fn main(args: &[String], drivers: &[Arc<dyn Driver>]) -> i32 {
    if let Some(("mcp", rest)) = args
        .split_first()
        .map(|(first, rest)| (first.as_str(), rest))
    {
        return mcp::main(rest, drivers);
    }
    let command = match args::parse(args) {
        Ok(Command::Help(text)) => {
            let _ = write!(io::stdout(), "{text}");
            return 0;
        }
        Ok(command) => command,
        Err(message) => {
            let about = args
                .first()
                .filter(|first| SUBCOMMANDS.contains(&first.as_str()));
            let help = about.map_or("kerno help".to_string(), |command| {
                format!("kerno {command} --help")
            });
            let message = print::for_terminal(&message, true);
            eprintln!("kerno: {message}\nTry `{help}`.");
            return 2;
        }
    };
    match execute(command, drivers) {
        Ok(()) => 0,
        // What a server or a value said is shown, never acted on.
        Err(Failure::Usage(message)) => {
            eprintln!("kerno: {}", print::for_terminal(&message, true));
            2
        }
        Err(failure) => {
            eprintln!("kerno: {}", print::for_terminal(&failure.to_string(), true));
            1
        }
    }
}

fn execute(command: Command, drivers: &[Arc<dyn Driver>]) -> Result<(), Failure> {
    let kerno = Kerno::open()?;
    if kerno.no_store && matches!(command, Command::Connections { .. }) {
        let place = home_relative(&kerno.paths.data_dir, crate::home::dir().as_deref());
        let said = format!("Kerno has no data in {place} yet: no connection is saved there.");
        eprintln!("kerno: {}", print::for_terminal(&said, true));
    }
    match command {
        Command::Connections { json } => printed(print::connections(
            &mut io::stdout().lock(),
            &kerno.summaries(),
            &kerno.environments,
            json,
        )),
        Command::Schema(schema) => run_schema(&kerno, drivers, schema),
        Command::Query(query) => run_query(&kerno, drivers, query),
        Command::Tasks { json } => {
            let tasks = kerno.tasks()?;
            printed(print::tasks(
                &mut io::stdout().lock(),
                &tasks::summaries(&kerno, &tasks),
                json,
            ))
        }
        Command::TasksImport(file) => tasks::import(&kerno, &file),
        Command::TasksExport {
            connection,
            with_connections,
        } => {
            let text = tasks::export(&kerno, connection.as_deref(), with_connections)?;
            printed(writeln!(io::stdout().lock(), "{text}"))
        }
        Command::TaskRun(task) => tasks::run(&kerno, drivers, task),
        Command::Help(_) => Ok(()),
    }
}

/// `path` with the home folder written `~`, so the user's own name is not
/// printed (what the command line prints goes to an agent's model).
fn home_relative(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => std::path::Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// A printing error: a reader that went away (`| head`) is no failure.
fn printed(result: io::Result<()>) -> Result<(), Failure> {
    match result {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(Failure::Failed(format!(
            "The output could not be written: {error}"
        ))),
        _ => Ok(()),
    }
}

/// The first line of standard input, when `--password-stdin` asks for it.
fn password(asked: bool) -> Result<Option<Secret>, Failure> {
    if !asked {
        return Ok(None);
    }
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| Failure::Failed(format!("Standard input could not be read: {error}")))?;
    let line = line.trim_end_matches(['\n', '\r']);
    match line.is_empty() {
        true => Err(Failure::Usage(
            "--password-stdin: standard input holds no password".into(),
        )),
        false => Ok(Some(Secret::new(line))),
    }
}

/// The runtime the drivers need: two workers, the command line's alone.
fn runtime() -> Result<tokio::runtime::Runtime, Failure> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| Failure::Failed(format!("Kerno could not start its workers: {error}")))
}

/// Runs `work` on a runtime of its own with Ctrl-C watched: the future
/// `work` is given resolves at the first Ctrl-C. The runtime is shut down,
/// its tunnels and tasks with it, before this returns.
fn with_runtime<T>(work: impl AsyncFnOnce(Interrupt) -> Result<T, Failure>) -> Result<T, Failure> {
    let runtime = runtime()?;
    let outcome = runtime.block_on(async {
        let (said, heard) = watch::channel(false);
        // Ctrl-C (and SIGTERM, SIGHUP) no longer ends the process at once:
        // the statement is stopped on the server first.
        tokio::spawn(async move {
            stopped().await;
            let _ = said.send(true);
        });
        work(Interrupt(heard)).await
    });
    runtime.shutdown_timeout(Duration::from_secs(2));
    outcome
}

/// Resolves at the first Ctrl-C, and on Unix at the first SIGTERM (how a
/// harness or an agent stops a program) or SIGHUP (a closed terminal):
/// left to their default, they end the process with the statement still
/// running on the server and an `ssh` child behind. Never when none can
/// be watched. (SIGKILL cannot be.)
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut term), Ok(mut hangup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            tokio::select! {
                interrupted = tokio::signal::ctrl_c() => {
                    if interrupted.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                _ = term.recv() => {}
                _ = hangup.recv() => {}
            }
            return;
        }
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Resolves at the first Ctrl-C, SIGTERM or SIGHUP ([`stopped`]).
#[derive(Clone)]
struct Interrupt(watch::Receiver<bool>);

impl Interrupt {
    async fn heard(mut self) {
        // No Ctrl-C to hear: never.
        if self.0.wait_for(|heard| *heard).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The deadline of `--timeout`, from now.
fn deadline(timeout: Option<Duration>) -> Option<Instant> {
    timeout.map(|timeout| Instant::now() + timeout)
}

/// `opening` (a connection), unless Ctrl-C or the deadline comes first.
async fn bounded<T>(
    opening: impl Future<Output = Result<T, Failure>>,
    interrupt: Interrupt,
    deadline: Option<Instant>,
) -> Result<T, Failure> {
    let late = async {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        open = opening => open,
        () = interrupt.heard() => Err(Failure::Failed("Cancelled before the connection opened.".into())),
        () = late => Err(Failure::Failed(
            "The connection did not open within --timeout.".into(),
        )),
    }
}

fn run_schema(kerno: &Kerno, drivers: &[Arc<dyn Driver>], args: SchemaArgs) -> Result<(), Failure> {
    let mut target = kerno.find(&args.target.connection)?;
    let secrets = kerno.secrets(&mut target, password(args.target.password_stdin)?)?;
    let request = SchemaRequest {
        database: args.target.database.clone(),
        schema: args.schema,
        table: args.table,
    };
    let answer = with_runtime(async |interrupt| {
        let database = request.database.as_deref();
        let opening = kerno.connect(drivers, &target, secrets, false, database);
        let open = bounded(opening, interrupt.clone(), None).await?;
        say_unguarded(&open.session, false);
        let answer = tokio::select! {
            answer = run::schema(&open.session, &target, &request) => answer,
            () = interrupt.heard() => Err(Failure::Failed("Cancelled.".into())),
        };
        open.session.close().await;
        answer
    })?;
    printed(print::schema(&mut io::stdout().lock(), &answer, args.json))
}

fn run_query(kerno: &Kerno, drivers: &[Arc<dyn Driver>], args: QueryArgs) -> Result<(), Failure> {
    let mut target = kerno.find(&args.target.connection)?;
    // Refused before anything is read or sent.
    if args.write
        && let Some(refusal) = kerno.write_refusal(&target)
    {
        return Err(refusal.into());
    }
    let sql = match &args.sql {
        Sql::Text(text) => text.clone(),
        Sql::File(file) => std::fs::read_to_string(file).map_err(|error| {
            Failure::Failed(format!(
                "The file {} could not be read: {error}",
                file.display()
            ))
        })?,
        Sql::Stdin => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).map_err(|error| {
                Failure::Failed(format!("Standard input could not be read: {error}"))
            })?;
            text
        }
    };
    let checked = run::statement(&sql, target.saved.config.engine, args.write)?;
    let secrets = kerno.secrets(&mut target, password(args.target.password_stdin)?)?;
    let deadline = deadline(args.timeout);
    let request = QueryRequest {
        changes: checked.changes.clone(),
        max_changes: args.max_changes,
        sql: checked.sql,
        max_rows: args.max_rows,
        deadline,
        max_bytes: None,
    };
    let format = args.format;
    let null_text = kerno.null_text.clone();
    with_runtime(async |interrupt| {
        let database = args.target.database.as_deref();
        // A read opens read-only, with --write too.
        let opening = kerno.connect(drivers, &target, secrets, checked.writes, database);
        let open = bounded(opening, interrupt.clone(), deadline).await?;
        say_unguarded(&open.session, checked.writes);
        let outcome = run::query(&open.session, &request, interrupt.heard()).await;
        let outcome = outcome.and_then(|rows| {
            let mut out = io::stdout().lock();
            printed(print::rows(
                &mut out,
                &rows,
                format,
                open.session.dialect(),
                &null_text,
            ))?;
            drop(out);
            say_on_stderr(&rows, format, request.max_rows);
            Ok(())
        });
        open.session.close().await;
        outcome
    })
}

/// On standard error, at each run: a session that should be read-only on
/// the server and cannot be.
fn say_unguarded(session: &Arc<dyn crate::driver::Session>, writes: bool) {
    if let Some(said) = run::no_read_only_session(session, writes) {
        eprintln!("kerno: {}", print::for_terminal(&said, true));
    }
}

/// What the rows' format does not hold, on standard error: rows left out,
/// the count a statement without rows changed, the server's notices.
fn say_on_stderr(rows: &run::Rows, format: Format, max_rows: u64) {
    if format == Format::Json {
        return;
    }
    let mut err = io::stderr().lock();
    for notice in &rows.notices {
        let notice = format!("{}: {}", notice.severity, notice.message);
        let _ = writeln!(err, "kerno: {}", print::for_terminal(&notice, true));
    }
    match rows.left_out {
        Some(LeftOut::More) => {
            let _ = writeln!(
                err,
                "kerno: only the first {max_rows} rows are shown: the statement had more, and was \
                 stopped. Give --max-rows to see more."
            );
        }
        Some(LeftOut::Counted(count)) => {
            let _ = writeln!(
                err,
                "kerno: {count} more rows were left out (--max-rows {max_rows})."
            );
        }
        _ => {}
    }
    if rows.columns.is_empty()
        && format != Format::Table
        && let Some(count) = rows.rows_affected
    {
        let _ = writeln!(err, "kerno: {count} rows affected.");
    }
}
