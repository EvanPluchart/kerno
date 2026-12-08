//! SQL Server's tools against `kerno-mssql` (K88 S5b, D-176).
//!
//! - Execute script: Kerno's `sqlcmd` command is run by the ODBC sqlcmd
//!   inside the container (`/opt/mssql-tools18/bin/sqlcmd`), reached through
//!   a small wrapper this test writes into a temporary folder and gives to
//!   Kerno as a local client. The wrapper only maps the host and port to the
//!   container's own (`tcp:localhost,1433`) and passes the password by the
//!   name of its variable (`docker exec -e SQLCMDPASSWORD`): the same code
//!   path as a real install, from detection (`sqlcmd -?`) to the exit status.
//! - The server's own backup and restore: T-SQL run by the server, no client;
//!   the files are written under a scratch folder inside the container,
//!   removed at the end.
//! - The Go sqlcmd (go-sqlcmd) is not in the container either: where one
//!   is installed on this computer, the same script checks run with it
//!   against `kerno-mssql`'s port; `SKIPPED` otherwise.
//! - sqlpackage is not in the container: its test runs only where the
//!   program is found (GitHub's Ubuntu runner has it) and prints `SKIPPED`
//!   otherwise.
//!
//! Scratch databases are `kerno_test_*`, dropped also when a check fails.

use std::future::Future;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
#[cfg(unix)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use kerno_core::config::{ConnectParams, Secret};
use kerno_core::tools::mssql::{self, ServerBackupOptions, ServerRestoreOptions};
use kerno_core::tools::{self, Tool};
#[cfg(unix)]
use kerno_core::tools::{ClientFamily, ScriptOptions, ToolVersion};
use kerno_core::{Driver, Engine, Session, exec, testing};
use kerno_mssql::MssqlDriver;

const MS: Engine = Engine::SqlServer;
/// `sa`'s password in `docker-compose.yml`: the server's backup needs a
/// login with the right to back up and to create databases.
const SA_PASSWORD: &str = "Kerno_sa_test_pw1";
/// The container's own tools.
const CONTAINER_SQLCMD: &str = "/opt/mssql-tools18/bin/sqlcmd";

async fn open(params: ConnectParams) -> Arc<dyn Session> {
    MssqlDriver
        .connect(&params)
        .await
        .expect("connect to kerno-mssql")
}

fn as_sa(database: &str) -> ConnectParams {
    ConnectParams {
        user: "sa".into(),
        password: Some(Secret::new(SA_PASSWORD)),
        database: Some(database.into()),
        ..testing::params(MS)
    }
}

async fn run(session: &Arc<dyn Session>, sql: &str) {
    exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn rows(session: &Arc<dyn Session>, sql: &str) -> Vec<Vec<Option<String>>> {
    exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .results[0]
        .rows()
}

fn drop_sql(name: &str) -> String {
    assert!(name.starts_with("kerno_test_"), "{name}");
    format!(
        "IF DB_ID(N'{name}') IS NOT NULL BEGIN \
         ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
         DROP DATABASE [{name}]; END"
    )
}

/// Drops `names`, creates `create` of them, runs `checks`, then drops them
/// all whether the checks passed or panicked (a panic is raised again).
async fn in_scratch(
    names: &[&str],
    create: &[&str],
    checks: impl Future<Output = ()> + Send + 'static,
) {
    let admin = open(as_sa("master")).await;
    for name in names {
        run(&admin, &drop_sql(name)).await;
    }
    for name in create {
        run(&admin, &format!("CREATE DATABASE [{name}]")).await;
    }
    let outcome = tokio::spawn(checks).await;
    for name in names {
        run(&admin, &drop_sql(name)).await;
    }
    admin.close().await;
    if let Err(failed) = outcome {
        std::panic::resume_unwind(failed.into_panic());
    }
}

/// Whether `docker exec` reaches the container's sqlcmd; prints `SKIPPED`
/// when it does not.
fn container_tools() -> bool {
    let reached = Command::new("docker")
        .args(["exec", "kerno-mssql", "test", "-x", CONTAINER_SQLCMD])
        .output()
        .is_ok_and(|output| output.status.success());
    if !reached {
        eprintln!("SKIPPED: docker exec does not reach {CONTAINER_SQLCMD} in kerno-mssql");
    }
    reached
}

/// A folder of its own under the system's temporary folder, removed on drop.
#[cfg(unix)]
struct Scratch(PathBuf);

#[cfg(unix)]
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(std::fs::canonicalize(&dir).unwrap())
    }
}

#[cfg(unix)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The wrapper: `sqlcmd` in `dir`, running the container's sqlcmd with the
/// server mapped to the container's own port, its arguments written to
/// `dir/args.log`.
#[cfg(unix)]
fn wrapper(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("sqlcmd");
    let log = dir.join("args.log");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             # Kerno's test wrapper: the container's ODBC sqlcmd, its server mapped.\n\
             echo \"$@\" >> '{log}'\n\
             for arg do\n  shift\n  case \"$arg\" in tcp:*) arg=tcp:localhost,1433 ;; esac\n  \
             set -- \"$@\" \"$arg\"\ndone\n\
             exec docker exec -i -e SQLCMDPASSWORD kerno-mssql {CONTAINER_SQLCMD} \"$@\"\n",
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Runs a script with Kerno's command; its output lines and exit status.
#[cfg(unix)]
async fn run_script(
    path: &Path,
    params: &ConnectParams,
    options: &ScriptOptions,
) -> kerno_core::Result<(std::process::ExitStatus, Vec<String>, u64)> {
    let command = tools::script_command(path, params, options)?;
    let sent = command.sent.clone();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = lines.clone();
    let status = tools::run(
        command,
        move |line| kept.lock().unwrap().push(line),
        Arc::new(AtomicBool::new(false)),
    )
    .await?;
    let lines = lines.lock().unwrap().clone();
    Ok((status, lines, sent.load(Ordering::Relaxed)))
}

#[cfg(unix)]
const SCRIPT_DB: &str = "kerno_test_sqlcmd";
#[cfg(unix)]
const GO_SCRIPT_DB: &str = "kerno_test_sqlcmd_go";

/// What both sqlcmds are asked, in `database`, with the `sqlcmd` of `dir`:
/// a script runs to its end in the database chosen, non-ASCII text intact,
/// a `:setvar` variable substituted by the ODBC one (the Go one runs with
/// its variables off, D-189: a script holding one is refused before
/// anything runs); a failed statement stops the run with sqlcmd's exit
/// status (`-b`) and nothing after it runs; a file that reads another file
/// (`:r`) is refused before anything runs.
#[cfg(unix)]
async fn script_checks(dir: &Path, sqlcmd: &Path, version: ToolVersion, database: &str) {
    let params = as_sa(database);
    let script = dir.join("load.sql");
    let two = if version.go {
        "INSERT INTO t VALUES (2, N'deux');\nGO\n"
    } else {
        ":setvar Two 2\nINSERT INTO t VALUES ($(Two), N'deux');\nGO\n"
    };
    std::fs::write(
        &script,
        format!(
            "CREATE TABLE t (id int PRIMARY KEY, name nvarchar(20));\nGO\n\
             INSERT INTO t VALUES (1, N'café €');\nGO\n{two}"
        ),
    )
    .unwrap();
    // The ODBC one is fed the file, counted; the Go one opens it itself.
    let fed = if version.go {
        0
    } else {
        std::fs::metadata(&script).unwrap().len()
    };
    let mut options = ScriptOptions::new(MS, database, &script);
    options.tool_version = Some(version);
    let (status, lines, sent) = run_script(sqlcmd, &params, &options).await.unwrap();
    assert!(status.success(), "{lines:?}");
    assert_eq!(sent, fed);
    let session = open(as_sa(database)).await;
    assert_eq!(
        rows(&session, "SELECT id, name FROM t ORDER BY id").await,
        [
            [Some("1".into()), Some("café €".into())],
            [Some("2".into()), Some("deux".into())]
        ]
    );

    // The first error stops the run, with sqlcmd's status.
    let failing = dir.join("failing.sql");
    std::fs::write(
        &failing,
        "INSERT INTO t VALUES (3, N'x');\nGO\nSELECT 1/0;\nGO\nINSERT INTO t VALUES (4, \
         N'y');\nGO\n",
    )
    .unwrap();
    options.input = failing;
    let (status, lines, _) = run_script(sqlcmd, &params, &options).await.unwrap();
    assert!(!status.success(), "{lines:?}");
    assert!(
        lines.iter().any(|line| line.contains("Divide by zero")),
        "{lines:?}"
    );
    assert_eq!(
        rows(&session, "SELECT id FROM t WHERE id > 2").await,
        [[Some("3".into())]]
    );

    // A client command: refused before anything runs.
    let reading = dir.join("reading.sql");
    std::fs::write(
        &reading,
        "INSERT INTO t VALUES (5, N'z');\nGO\n:r /etc/hosts\n",
    )
    .unwrap();
    options.input = reading;
    let refused = run_script(sqlcmd, &params, &options).await.unwrap_err();
    assert!(
        refused.to_string().contains("is a sqlcmd client command"),
        "{refused}"
    );
    assert!(
        rows(&session, "SELECT id FROM t WHERE id = 5")
            .await
            .is_empty()
    );

    // The Go one: a variable is refused, nothing run.
    if version_go(&options) {
        let variable = dir.join("variable.sql");
        std::fs::write(
            &variable,
            "INSERT INTO t VALUES (7, N'v');\nGO\n:setvar Two 2\nSELECT $(Two);\nGO\n",
        )
        .unwrap();
        options.input = variable;
        let refused = run_script(sqlcmd, &params, &options).await.unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("is a sqlcmd scripting variable"),
            "{refused}"
        );
        assert!(
            rows(&session, "SELECT id FROM t WHERE id = 7")
                .await
                .is_empty()
        );
    }
    session.close().await;
}

#[cfg(unix)]
fn version_go(options: &ScriptOptions) -> bool {
    options.tool_version.as_ref().is_some_and(|v| v.go)
}

/// The ODBC sqlcmd: [`script_checks`], and the password never in sqlcmd's
/// arguments. Mutations: `-b` left out (the run goes on past the failure
/// and exits 0), `-f 65001` left out (the text arrives mangled under the
/// container's default code page).
#[cfg(unix)]
#[tokio::test]
async fn execute_script_runs_through_sqlcmd() {
    if !testing::available(MS) || !container_tools() {
        return;
    }
    in_scratch(&[SCRIPT_DB], &[SCRIPT_DB], async {
        let dir = Scratch::new("kerno_test_sqlcmd");
        wrapper(&dir.0);
        // Found and read as a local client, version and all.
        let install = tools::probe_client(&dir.0, ClientFamily::SqlServer).expect("the wrapper");
        let version = install.version.clone().expect("its version");
        assert!(version.text.starts_with("sqlcmd (ODBC) 18."), "{version:?}");
        assert!(!version.go);
        let sqlcmd = install.path(Tool::Sqlcmd).unwrap().to_path_buf();
        script_checks(&dir.0, &sqlcmd, version, SCRIPT_DB).await;

        // No password in any argument sqlcmd was given.
        let log = std::fs::read_to_string(dir.0.join("args.log")).unwrap();
        assert!(!log.contains(SA_PASSWORD), "{log}");
        assert!(
            log.contains("-X1 -b -I -d kerno_test_sqlcmd -f 65001"),
            "{log}"
        );
    })
    .await;
}

/// The Go sqlcmd (go-sqlcmd, what Homebrew installs), where one is
/// installed: the program itself, run on this computer against
/// `kerno-mssql`'s port, behind a wrapper that only writes its arguments
/// down. [`script_checks`], the script given by `-i` and no code page, no
/// `-X` (under it the Go one reads no password from its environment and
/// asks a terminal for it, D-188), the password never in its arguments;
/// then a `!!` line, refused before anything runs even with client commands
/// allowed, nothing but Kerno's check standing between it and this
/// computer. Mutations: `-X1` given to the Go one too (the run ends on
/// "liner: function not supported in this terminal"); the allowance
/// followed (the `!!` line runs and its file appears).
/// The Go sqlcmd installed on this computer, or `None` with `SKIPPED`
/// printed.
#[cfg(unix)]
fn real_go_sqlcmd() -> Option<PathBuf> {
    let found = tools::find_all(Tool::Sqlcmd)
        .into_iter()
        .find(|path| tools::version(path).is_some_and(|version| version.go));
    if found.is_none() {
        eprintln!("SKIPPED: no Go sqlcmd on this computer (“brew install sqlcmd” installs one)");
    }
    found
}

/// A wrapper `sqlcmd` in `dir` that writes its arguments to `dir/args.log`,
/// runs the shell lines `before` when it is given a script (`-i`, not when
/// its version is read), then the Go sqlcmd `real`; found and read as a
/// local client. Its path and version.
#[cfg(unix)]
fn go_wrapper(dir: &Path, real: &Path, before: &str) -> (PathBuf, ToolVersion) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("sqlcmd");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n# Kerno's test wrapper: the Go sqlcmd, its arguments written down.\n\
             echo \"$@\" >> '{log}'\ncase \" $* \" in *\" -i \"*)\n{before}\n;; esac\n\
             exec '{real}' \"$@\"\n",
            log = dir.join("args.log").display(),
            real = real.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let install = tools::probe_client(dir, ClientFamily::SqlServer).expect("the wrapper");
    let version = install.version.clone().expect("its version");
    assert!(version.text.starts_with("sqlcmd (Go) 1."), "{version:?}");
    assert!(version.go);
    (install.path(Tool::Sqlcmd).unwrap().to_path_buf(), version)
}

#[cfg(unix)]
#[tokio::test]
async fn execute_script_runs_through_the_go_sqlcmd_where_it_is_installed() {
    if !testing::available(MS) {
        return;
    }
    let Some(real) = real_go_sqlcmd() else {
        return;
    };
    in_scratch(&[GO_SCRIPT_DB], &[GO_SCRIPT_DB], async move {
        let dir = Scratch::new("kerno_test_sqlcmd_go");
        let (sqlcmd, version) = go_wrapper(&dir.0, &real, "");
        script_checks(&dir.0, &sqlcmd, version.clone(), GO_SCRIPT_DB).await;

        // A program started from the script: refused, the allowance or not.
        let started = dir.0.join("started");
        let starting = dir.0.join("starting.sql");
        std::fs::write(
            &starting,
            format!(
                "INSERT INTO t VALUES (6, N'w');\nGO\n!!touch {}\n",
                started.display()
            ),
        )
        .unwrap();
        let mut options = ScriptOptions::new(MS, GO_SCRIPT_DB, &starting);
        options.tool_version = Some(version);
        options.allow_client_commands = true;
        let refused = run_script(&sqlcmd, &as_sa(GO_SCRIPT_DB), &options)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("!! is a sqlcmd client command")
                && refused.contains("The Go sqlcmd runs no client command here"),
            "{refused}"
        );
        assert!(!started.exists());
        let session = open(as_sa(GO_SCRIPT_DB)).await;
        assert!(
            rows(&session, "SELECT id FROM t WHERE id = 6")
                .await
                .is_empty()
        );
        session.close().await;

        // No password in any argument sqlcmd was given; variables off, and
        // the file it reads is Kerno's private copy, never the user's path.
        let log = std::fs::read_to_string(dir.0.join("args.log")).unwrap();
        assert!(!log.contains(SA_PASSWORD), "{log}");
        assert!(
            log.contains("-x -b -I -d kerno_test_sqlcmd_go -i ")
                && !log.contains("-X")
                && !log.contains(&dir.0.join("load.sql").display().to_string()),
            "{log}"
        );
    })
    .await;
}

/// Runs `text` as a script through the Go wrapper of `dir`, in `database`,
/// with `params`: Kerno's command, its check, its run.
#[cfg(unix)]
async fn go_run(
    dir: &Path,
    sqlcmd: &Path,
    version: &ToolVersion,
    params: &ConnectParams,
    database: &str,
    name: &str,
    text: &str,
) -> kerno_core::Result<(std::process::ExitStatus, Vec<String>, u64)> {
    let script = dir.join(name);
    std::fs::write(&script, text).unwrap();
    let mut options = ScriptOptions::new(MS, database, &script);
    options.tool_version = Some(version.clone());
    run_script(sqlcmd, params, &options).await
}

#[cfg(unix)]
const GO_ENV_DB: &str = "kerno_test_sqlcmd_go_env";

/// D-189: without `-X` the Go sqlcmd reads a `$(NAME)` it does not know
/// from its environment: `SELECT '$(SQLCMDPASSWORD)'` brought the password
/// back from the server (seen at 3996e278). With `-x` nothing is
/// substituted, even with Kerno's check out of the way (the tool's own
/// guarantee), and the check refuses such a script in words before anything
/// runs. Mutation: `-x` not given (the password and the home folder come
/// back).
#[cfg(unix)]
#[tokio::test]
async fn the_go_sqlcmd_gives_a_script_no_environment_variable() {
    if !testing::available(MS) {
        return;
    }
    let Some(real) = real_go_sqlcmd() else {
        return;
    };
    in_scratch(&[GO_ENV_DB], &[GO_ENV_DB], async move {
        let dir = Scratch::new("kerno_test_sqlcmd_go_env");
        let (sqlcmd, version) = go_wrapper(&dir.0, &real, "");
        let script = dir.0.join("env.sql");
        std::fs::write(
            &script,
            "SELECT N'$(SQLCMDPASSWORD)' AS p, N'$(HOME)' AS h;\nGO\n",
        )
        .unwrap();
        let mut options = ScriptOptions::new(MS, GO_ENV_DB, &script);
        options.tool_version = Some(version.clone());
        // The check first: refused, nothing run.
        let refused = run_script(&sqlcmd, &as_sa(GO_ENV_DB), &options)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("is a sqlcmd scripting variable"),
            "{refused}"
        );
        // Then the tool alone, as if the check had missed it.
        let mut command = tools::script_command(&sqlcmd, &as_sa(GO_ENV_DB), &options).unwrap();
        command.script_check = None;
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = lines.clone();
        let status = tools::run(
            command,
            move |line| kept.lock().unwrap().push(line),
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        let lines = lines.lock().unwrap().join("\n");
        assert!(status.success(), "{lines}");
        assert!(!lines.contains(SA_PASSWORD), "{lines}");
        let home = std::env::var("HOME").unwrap_or_default();
        assert!(home.is_empty() || !lines.contains(&home), "{lines}");
        assert!(lines.contains("$(SQLCMDPASSWORD)"), "{lines}");
    })
    .await;
}

#[cfg(unix)]
const GO_ON_ERROR_DB: &str = "kerno_test_sqlcmd_go_onerr";

/// D-189: the Go sqlcmd reads `on error ignore` without its colon, which
/// undid `-b`: the run went past a failed statement and ended with status
/// 0 (seen at 3996e278). Refused before anything runs. Mutation: the `on`
/// arm of `command_of` back behind the colon's gate (the row after the
/// failure is written, status 0).
#[cfg(unix)]
#[tokio::test]
async fn on_error_ignore_without_its_colon_is_refused_for_the_go_sqlcmd() {
    if !testing::available(MS) {
        return;
    }
    let Some(real) = real_go_sqlcmd() else {
        return;
    };
    in_scratch(&[GO_ON_ERROR_DB], &[GO_ON_ERROR_DB], async move {
        let dir = Scratch::new("kerno_test_sqlcmd_go_onerr");
        let (sqlcmd, version) = go_wrapper(&dir.0, &real, "");
        let session = open(as_sa(GO_ON_ERROR_DB)).await;
        run(&session, "CREATE TABLE t (id int)").await;
        let ran = go_run(
            &dir.0,
            &sqlcmd,
            &version,
            &as_sa(GO_ON_ERROR_DB),
            GO_ON_ERROR_DB,
            "ignoring.sql",
            "on error ignore\nSELECT 1/0;\nGO\nINSERT INTO t VALUES (1);\nGO\n",
        )
        .await;
        assert!(
            matches!(&ran, Err(error) if error.to_string().contains("go on past a failed statement")),
            "{ran:?}"
        );
        assert!(rows(&session, "SELECT id FROM t").await.is_empty());
        session.close().await;
    })
    .await;
}

#[cfg(unix)]
const GO_CONFIG_DB: &str = "kerno_test_sqlcmd_go_config";

/// D-189: the Go sqlcmd reads `~/.sqlcmd/sqlconfig` and, when `SQLCMDUSER`
/// is not set (Kerno removes every inherited `SQLCMD…` variable), puts the
/// current context's login and password over `SQLCMDPASSWORD`: another
/// server's password was sent to this one (seen at 3996e278: a connection
/// with a wrong password logged in with the configuration's). The wrapper
/// gives the program a home of the test's own holding such a file, the
/// connection a wrong password: the login must fail. Mutation: `SQLCMDUSER`
/// not set (the run logs in and ends well).
#[cfg(unix)]
#[tokio::test]
async fn the_go_sqlcmd_logs_in_with_the_connection_s_password_only() {
    if !testing::available(MS) {
        return;
    }
    let Some(real) = real_go_sqlcmd() else {
        return;
    };
    in_scratch(&[GO_CONFIG_DB], &[GO_CONFIG_DB], async move {
        let dir = Scratch::new("kerno_test_sqlcmd_go_config");
        let home = dir.0.join("home");
        std::fs::create_dir_all(home.join(".sqlcmd")).unwrap();
        // base64 of the password, the file's "none" encryption.
        let encoded = Command::new("sh")
            .args(["-c", &format!("printf %s '{SA_PASSWORD}' | base64")])
            .output()
            .unwrap();
        let encoded = String::from_utf8(encoded.stdout).unwrap();
        std::fs::write(
            home.join(".sqlcmd/sqlconfig"),
            format!(
                "version: v1\nendpoints:\n- name: other\n  endpoint:\n    address: \
                 other.invalid\n    port: 1433\ncontexts:\n- name: other\n  context:\n    \
                 endpoint: other\n    user: u@other\ncurrentcontext: other\nusers:\n- name: \
                 u@other\n  authentication-type: basic\n  basic-auth:\n    username: sa\n    \
                 password-encryption: none\n    password: {}\n",
                encoded.trim()
            ),
        )
        .unwrap();
        let (sqlcmd, version) = go_wrapper(
            &dir.0,
            &real,
            &format!("HOME='{}'\nexport HOME", home.display()),
        );
        let wrong = ConnectParams {
            password: Some(Secret::new("not_the_password_1")),
            ..as_sa(GO_CONFIG_DB)
        };
        let (status, lines, _) = go_run(
            &dir.0,
            &sqlcmd,
            &version,
            &wrong,
            GO_CONFIG_DB,
            "who.sql",
            "SELECT SUSER_NAME() AS who;\nGO\n",
        )
        .await
        .unwrap();
        assert!(!status.success(), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("Login failed")),
            "{lines:?}"
        );
    })
    .await;
}

#[cfg(unix)]
const GO_PATH_DB: &str = "kerno_test_sqlcmd_go_path";

/// D-189: the Go sqlcmd reads `-i` as one CSV record, so a path holding a
/// line break opens what comes before it: Kerno checked `a.sql⏎x` and the
/// program ran `a.sql`, its `!!touch` included (seen at 3996e278). Refused
/// before anything runs. Mutation: the control-character test of
/// `check_go_input` taken out (the witness file appears).
#[cfg(unix)]
#[tokio::test]
async fn a_go_script_path_with_a_line_break_is_refused() {
    if !testing::available(MS) {
        return;
    }
    let Some(real) = real_go_sqlcmd() else {
        return;
    };
    in_scratch(&[GO_PATH_DB], &[GO_PATH_DB], async move {
        let dir = Scratch::new("kerno_test_sqlcmd_go_path");
        let (sqlcmd, version) = go_wrapper(&dir.0, &real, "");
        let witness = dir.0.join("started");
        std::fs::write(
            dir.0.join("a.sql"),
            format!("!!touch {}\n", witness.display()),
        )
        .unwrap();
        let ran = go_run(
            &dir.0,
            &sqlcmd,
            &version,
            &as_sa(GO_PATH_DB),
            GO_PATH_DB,
            "a.sql\nx",
            "SELECT 1 AS harmless;\nGO\n",
        )
        .await;
        assert!(
            !witness.exists()
                && matches!(&ran, Err(error) if error.to_string().contains("line break")),
            "{ran:?}, the witness made: {}",
            witness.exists()
        );
    })
    .await;
}

#[cfg(unix)]
const GO_SWAP_DB: &str = "kerno_test_sqlcmd_go_swap";

/// D-189: the Go sqlcmd opens the script's path itself, after Kerno's
/// check: a file put in its place between the two ran unchecked (the
/// wrapper moves a `!!touch` file over the script after the check, before
/// the program starts). sqlcmd now reads a private copy made before the
/// check. Mutation: the copy taken out of `run` (the witness file
/// appears).
#[cfg(unix)]
#[tokio::test]
async fn the_go_sqlcmd_reads_the_bytes_kerno_checked() {
    if !testing::available(MS) {
        return;
    }
    let Some(real) = real_go_sqlcmd() else {
        return;
    };
    in_scratch(&[GO_SWAP_DB], &[GO_SWAP_DB], async move {
        let dir = Scratch::new("kerno_test_sqlcmd_go_swap");
        let witness = dir.0.join("started");
        let swapped = dir.0.join("swapped.sql");
        std::fs::write(&swapped, format!("!!touch {}\n", witness.display())).unwrap();
        let script = dir.0.join("checked.sql");
        let (sqlcmd, version) = go_wrapper(
            &dir.0,
            &real,
            &format!(
                "[ -e '{swapped}' ] && mv '{swapped}' '{script}'",
                swapped = swapped.display(),
                script = script.display()
            ),
        );
        let (status, lines, _) = go_run(
            &dir.0,
            &sqlcmd,
            &version,
            &as_sa(GO_SWAP_DB),
            GO_SWAP_DB,
            "checked.sql",
            "SELECT N'checked' AS what;\nGO\n",
        )
        .await
        .unwrap();
        assert!(!witness.exists(), "{lines:?}");
        assert!(status.success(), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("checked")),
            "{lines:?}"
        );
        // The swap did happen.
        assert!(
            std::fs::read_to_string(&script)
                .unwrap()
                .contains("!!touch")
        );
    })
    .await;
}

const SOURCE_DB: &str = "kerno_test_srvbak_src";
const COPY_DB: &str = "kerno_test_srvbak_copy";
/// The scratch folder inside the container.
const SERVER_FOLDER: &str = "/tmp/kerno_test_srvbak";

fn in_container(args: &[&str]) {
    let status = Command::new("docker")
        .args(["exec", "kerno-mssql"])
        .args(args)
        .status()
        .expect("docker");
    assert!(status.success(), "{args:?}");
}

/// The server's own backup, then its restore into a new database (its files
/// moved to the server's default folders under the new name) and over that
/// database again (`REPLACE`), from the newest of two sets the file holds.
/// Mutations: the moves left out (the restore under a new name collides with
/// the source's files), `NOINIT` taken for `INIT` (one set, not two).
#[tokio::test]
async fn the_server_s_own_backup_and_restore() {
    if !testing::available(MS) || !container_tools() {
        return;
    }
    in_container(&["rm", "-rf", SERVER_FOLDER]);
    in_container(&["mkdir", "-p", SERVER_FOLDER]);
    in_scratch(&[SOURCE_DB, COPY_DB], &[SOURCE_DB], async {
        let source = open(as_sa(SOURCE_DB)).await;
        run(&source, "CREATE TABLE t (id int PRIMARY KEY)").await;
        run(&source, "INSERT INTO t VALUES (1)").await;
        let path = format!("{SERVER_FOLDER}/src.bak");
        let backup = |extra: Option<u32>| {
            let path = path.clone();
            async move {
                if let Some(id) = extra {
                    let session = open(as_sa(SOURCE_DB)).await;
                    run(&session, &format!("INSERT INTO t VALUES ({id})")).await;
                    session.close().await;
                }
                let sql = mssql::server_backup_sql(&ServerBackupOptions {
                    database: SOURCE_DB.into(),
                    path,
                    ..ServerBackupOptions::default()
                })
                .unwrap();
                let percents = Arc::new(Mutex::new(Vec::new()));
                let seen = percents.clone();
                mssql::run_on_server(
                    open(as_sa("master")).await,
                    open(as_sa("master")).await,
                    sql,
                    move |percent| seen.lock().unwrap().push(percent),
                    Arc::new(AtomicBool::new(false)),
                )
                .await
                .unwrap();
                percents.lock().unwrap().clone()
            }
        };
        let percents = backup(None).await;
        assert!(
            percents.iter().all(|p| (0.0..=100.0).contains(p)),
            "{percents:?}"
        );
        backup(Some(2)).await;

        let master = open(as_sa("master")).await;
        let plan = mssql::restore_plan(&master, &path, None, COPY_DB)
            .await
            .unwrap();
        assert_eq!(plan.sets.len(), 2, "{plan:?}");
        assert!(!plan.exists);
        let set = plan.set(None).unwrap().clone();
        assert_eq!((set.position, set.database.as_str()), (2, SOURCE_DB));
        let moves = plan.moves(&set, COPY_DB).unwrap();
        assert_eq!(moves.len(), 2, "{plan:?}");
        assert!(moves.iter().all(|m| m.to.contains(COPY_DB)), "{moves:?}");
        let restore = ServerRestoreOptions {
            database: COPY_DB.into(),
            path: path.clone(),
            set: None,
            replace: false,
            checksum: false,
            moves: moves.clone(),
        };
        let sql = mssql::server_restore_sql(&restore, set.position, plan.exists).unwrap();
        mssql::run_on_server(
            open(as_sa("master")).await,
            open(as_sa("master")).await,
            sql,
            |_| {},
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        let copy = open(as_sa(COPY_DB)).await;
        assert_eq!(
            rows(&copy, "SELECT id FROM t ORDER BY id").await,
            [[Some("1".into())], [Some("2".into())]]
        );
        run(&copy, "DELETE FROM t").await;
        copy.close().await;

        // Over the existing copy: refused without REPLACE, done with it,
        // from the first set this time.
        let plan = mssql::restore_plan(&master, &path, Some(1), COPY_DB)
            .await
            .unwrap();
        assert!(plan.exists);
        let first = ServerRestoreOptions {
            set: Some(1),
            ..restore.clone()
        };
        let refused = mssql::run_on_server(
            open(as_sa("master")).await,
            open(as_sa("master")).await,
            mssql::server_restore_sql(&first, 1, plan.exists).unwrap(),
            |_| {},
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert!(refused.is_err());
        let replace = ServerRestoreOptions {
            replace: true,
            ..first
        };
        mssql::run_on_server(
            open(as_sa("master")).await,
            open(as_sa("master")).await,
            mssql::server_restore_sql(&replace, 1, plan.exists).unwrap(),
            |_| {},
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
        let copy = open(as_sa(COPY_DB)).await;
        assert_eq!(rows(&copy, "SELECT id FROM t").await, [[Some("1".into())]]);
        copy.close().await;
        master.close().await;
        source.close().await;
    })
    .await;
    in_container(&["rm", "-rf", SERVER_FOLDER]);
}

/// Cancel stops the server's statement through the driver's cancel and
/// ends with `Cancelled`, without waiting for the statement (a 30-second
/// `WAITFOR` stands in for a long backup). Mutation: the cancel flag never
/// read (the run waits the 30 seconds and ends well).
#[tokio::test]
async fn a_statement_on_the_server_is_cancelled() {
    if !testing::available(MS) {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let ended = mssql::run_on_server(
        open(as_sa("master")).await,
        open(as_sa("master")).await,
        "WAITFOR DELAY '00:00:30'".into(),
        |_| {},
        cancel,
    )
    .await;
    assert!(
        matches!(ended, Err(kerno_core::Error::Cancelled)),
        "{ended:?}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

/// sqlpackage, where it is installed: Kerno refuses to run it with a
/// password (it would be on its command line), so what runs here is the
/// refusal and the version read; the export itself needs a login without a
/// password, which no test server has.
#[tokio::test]
async fn sqlpackage_where_it_is_installed() {
    let Some(path) = tools::find(Tool::SqlPackage) else {
        eprintln!("SKIPPED: no sqlpackage on this computer (GitHub's Ubuntu runner has one)");
        return;
    };
    let version = tools::version(&path);
    assert!(
        version
            .as_ref()
            .is_some_and(|v| v.text.starts_with("sqlpackage ")),
        "{version:?}"
    );
    let options = mssql::BacpacOptions {
        database: "kerno".into(),
        file: std::env::temp_dir().join("kerno_test.bacpac"),
        ..mssql::BacpacOptions::default()
    };
    let refused = mssql::bacpac_command(&path, &testing::params(MS), &options).unwrap_err();
    assert!(refused.to_string().contains("list of running programs"));
}
