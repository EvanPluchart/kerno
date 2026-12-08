//! Oracle's tools against `kerno-oracle` (K89, D-177): scripts through
//! sqlplus, and Data Pump on the server through `DBMS_DATAPUMP`.
//!
//! sqlplus is the container's own, reached through a wrapper written into a
//! temporary folder (`docker exec -i kerno-oracle sqlplus`): it maps the
//! port of the descriptor Kerno writes on sqlplus's input to the
//! container's own, and nothing else, so the command, the login on the
//! input, the checks and the watches are the ones a real install gets.
//!
//! Scratch objects only: users `KERNO_TEST_*` (the script's, the Data Pump
//! job owner, the import's target) and the directory `KERNO_TEST_DIR`, all
//! dropped when a test ends, also when it fails. The fixture is only read.
//! Each test prints `SKIPPED` when the container (or `docker exec`) is down.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::common::*;
use kerno_core::Error;
use kerno_core::compare::{self, State};
use kerno_core::config::ConnectParams;
use kerno_core::testing;
use kerno_core::tools::oracle::{
    self, DataPumpExport, DataPumpImport, PumpCompression, PumpOutcome, PumpRun,
};
use kerno_core::tools::{self, ClientFamily, ClientRoots, ScriptOptions, Tool};

/// The directory object of the tests and its folder in the container.
const DIR: &str = "KERNO_TEST_DIR";
const FOLDER: &str = "/tmp/kerno_test_dp";

/// Whether `docker exec` reaches the container's sqlplus; `SKIPPED` when
/// it does not.
fn container_exec() -> bool {
    let reached = Command::new("docker")
        .args(["exec", "kerno-oracle", "sh", "-c", "command -v sqlplus"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !reached {
        eprintln!("SKIPPED: docker exec does not reach sqlplus in kerno-oracle");
    }
    reached
}

fn in_container(args: &[&str]) {
    let status = Command::new("docker")
        .args(["exec", "kerno-oracle"])
        .args(args)
        .status()
        .expect("docker");
    assert!(status.success(), "{args:?}");
}

/// The wrapper `sqlplus` in `dir` (see the module's documentation).
fn wrapper(dir: &Path) -> PathBuf {
    wrapper_in(dir, "")
}

/// [`wrapper`] with `exec` added to `docker exec`'s arguments (each a
/// Perl string, comma-ended).
fn wrapper_in(dir: &Path, exec: &str) -> PathBuf {
    let port = testing::params(ORA).port;
    let path = dir.join("sqlplus");
    std::fs::write(
        &path,
        // sqlplus in the container reads a copy of the input with the port
        // mapped; the wrapper ends with it (the copier stopped then: it
        // would hold the output open while Kerno holds the input).
        format!(
            "#!/usr/bin/perl\n\
             # Kerno's test wrapper: the container's sqlplus, its listener mapped.\n\
             pipe(my $r, my $w) or die;\n\
             my $sqlplus = fork // die;\n\
             if (!$sqlplus) {{ close $w; open(STDIN, '<&', $r) or die; \
             exec 'docker', 'exec', '-i', '-e', 'NLS_LANG', {exec} 'kerno-oracle', 'sqlplus', @ARGV; \
             die }}\n\
             close $r;\n\
             my $copier = fork // die;\n\
             if (!$copier) {{ open(STDOUT, '>', '/dev/null'); select $w; $| = 1; \
             while (my $line = <STDIN>) {{ $line =~ s/\\(PORT={port}\\)/(PORT=1521)/g; \
             print $w $line }} exit 0 }}\n\
             close $w;\n\
             waitpid($sqlplus, 0);\n\
             my $status = $? >> 8;\n\
             kill 'KILL', $copier;\n\
             exit $status;\n"
        ),
    )
    .unwrap();
    kerno_core::private::restrict(&path, 0o755).unwrap();
    path
}

fn params_of(user: &str) -> ConnectParams {
    ConnectParams {
        user: user.into(),
        ..testing::params(ORA)
    }
}

/// Runs `options` with the sqlplus at `sqlplus` as `user`: the exit
/// status's success, or the error, and the lines.
async fn sqlplus(
    sqlplus: &Path,
    user: &str,
    options: &ScriptOptions,
) -> (Result<bool, Error>, Vec<String>) {
    sqlplus_with(sqlplus, &params_of(user), options).await
}

/// [`sqlplus`] with `params` as they are.
async fn sqlplus_with(
    sqlplus: &Path,
    params: &ConnectParams,
    options: &ScriptOptions,
) -> (Result<bool, Error>, Vec<String>) {
    let command = tools::script_command(sqlplus, params, options).unwrap();
    let shown = command.display();
    assert!(
        !shown.contains(testing::DB_PASSWORD)
            && !format!("{command:?}").contains(testing::DB_PASSWORD),
        "{shown}"
    );
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let ran = tokio::time::timeout(
        Duration::from_secs(90),
        tools::run(
            command,
            move |line| {
                eprintln!("  | {line}");
                sink.lock().unwrap().push(line);
            },
            Arc::new(AtomicBool::new(false)),
        ),
    )
    .await
    .expect("sqlplus never hangs");
    let lines = lines.lock().unwrap().clone();
    (ran.map(|status| status.success()), lines)
}

const SCRIPT_USER: &str = "KERNO_TEST_SP";

/// A user whose password holds what sqlplus reads as syntax elsewhere.
const SYNTAX_USER: &str = "KERNO_TEST_SPX";
const SYNTAX_PASSWORD: &str = "k;e&y-/@x 'q' -";

/// The password goes inside the CONNECT line's double quotes, after
/// `SET DEFINE OFF`: `;`, `&`, `-` (last too), `/`, `@`, spaces and single
/// quotes are characters there, and the login works (the review of
/// e5aedb3; the unit test `no_value_in_the_login_line_changes_how_sqlplus_reads_it`
/// covers the other fields). Mutation: `SET DEFINE OFF` after the CONNECT
/// line (sqlplus asks for `y`, the watch stops the run).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlplus_logs_in_with_a_password_full_of_syntax() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = Scratch::new(
        &[&format!("DROP USER IF EXISTS {SYNTAX_USER} CASCADE")],
        &[
            &format!("CREATE USER {SYNTAX_USER} IDENTIFIED BY \"{SYNTAX_PASSWORD}\""),
            &format!("GRANT CREATE SESSION TO {SYNTAX_USER}"),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let folder = std::fs::canonicalize(dir.path()).unwrap();
    let client = wrapper(&folder);
    let path = folder.join("who.sql");
    std::fs::write(&path, "SELECT 'LOGGED-' || USER AS who FROM dual;\n").unwrap();
    let params = ConnectParams {
        password: Some(kerno_core::config::Secret::new(SYNTAX_PASSWORD)),
        ..params_of(SYNTAX_USER)
    };
    let (ran, lines) =
        sqlplus_with(&client, &params, &ScriptOptions::new(ORA, "FREEPDB1", path)).await;
    assert!(ran.unwrap(), "{lines:#?}");
    assert!(
        lines
            .iter()
            .any(|line| line.trim() == format!("LOGGED-{SYNTAX_USER}")),
        "{lines:#?}"
    );
}

/// An `ORACLE_HOME` of the review's own in the container (D-185): links to
/// the real one's files, and a site profile (`sqlplus/admin/glogin.sql`)
/// that holds `profile`. Removed when dropped.
struct SiteProfile;

const PROFILE_HOME: &str = "/tmp/kerno_test_t_home";

impl SiteProfile {
    fn new(profile: &str) -> SiteProfile {
        in_container(&[
            "sh",
            "-c",
            &format!(
                "rm -rf {PROFILE_HOME} && mkdir -p {PROFILE_HOME}/sqlplus/admin && \
                 for f in \"$ORACLE_HOME\"/*; do [ \"${{f##*/}}\" = sqlplus ] || ln -s \"$f\" \
                 {PROFILE_HOME}/; done && \
                 for f in \"$ORACLE_HOME\"/sqlplus/*; do [ \"${{f##*/}}\" = admin ] || ln -s \
                 \"$f\" {PROFILE_HOME}/sqlplus/; done && \
                 for f in \"$ORACLE_HOME\"/sqlplus/admin/*; do [ \"${{f##*/}}\" = glogin.sql ] || \
                 ln -s \"$f\" {PROFILE_HOME}/sqlplus/admin/; done && \
                 printf '{profile}' > {PROFILE_HOME}/sqlplus/admin/glogin.sql"
            ),
        ]);
        SiteProfile
    }
}

impl Drop for SiteProfile {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["exec", "kerno-oracle", "rm", "-rf", PROFILE_HOME])
            .status();
    }
}

/// The user of the site profile's test, and its password, with a `;`.
const PROFILE_USER: &str = "KERNO_TEST_T_SPP";
const PROFILE_PASSWORD: &str = "k;SECRETPART";

/// D-185: sqlplus runs the site profile (`glogin.sql`, which `-R 3` does
/// not turn off) before Kerno's first line and again after each login. One
/// that turns `CMDSEP` and `DEFINE` on, `AUTOCOMMIT` on and errors to go on
/// changes nothing: a password with `;` logs in and is printed nowhere (it
/// was cut there: "SP2-0734: unknown command beginning "SECRETPART…""), the
/// script is read as Kerno's check read it (`PROMPT a;DISCONNECT` stays a
/// prompt, `&` a character), and the first failure ends the run with what
/// it did undone. Mutations: `SET CMDSEP OFF` left out before the login
/// (the password's end in an SP2 line of the log); `AFTER_LOGIN` left out
/// (DISCONNECT runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_site_profile_changes_nothing_kerno_relies_on() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = Scratch::new(
        &[&format!("DROP USER IF EXISTS {PROFILE_USER} CASCADE")],
        &[
            &format!(
                "CREATE USER {PROFILE_USER} IDENTIFIED BY \"{PROFILE_PASSWORD}\" DEFAULT \
                 TABLESPACE users QUOTA UNLIMITED ON users"
            ),
            &format!("GRANT CREATE SESSION, CREATE TABLE TO {PROFILE_USER}"),
        ],
    );
    let _profile = SiteProfile::new(
        "SET CMDSEP ON\\nSET DEFINE ON\\nSET AUTOCOMMIT ON\\nWHENEVER SQLERROR CONTINUE\\n\
         SET SQLBLANKLINES ON\\nPROMPT KERNO-PROFILE-RAN\\n",
    );
    let dir = tempfile::tempdir().unwrap();
    let folder = std::fs::canonicalize(dir.path()).unwrap();
    let client = wrapper_in(&folder, &format!("'-e', 'ORACLE_HOME={PROFILE_HOME}',"));
    let params = ConnectParams {
        password: Some(kerno_core::config::Secret::new(PROFILE_PASSWORD)),
        ..params_of(PROFILE_USER)
    };
    let file = |name: &str, text: &str| {
        let path = folder.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let read = file(
        "read.sql",
        "PROMPT a;DISCONNECT\nPROMPT b&c\nSELECT 'STILL-' || USER AS who FROM dual;\n",
    );
    // Going on after errors: no SP2 line ends the run early, so all that
    // sqlplus prints reaches the log (the strict watch may end it before
    // the line holding the password's end is read).
    let mut options = ScriptOptions::new(ORA, "FREEPDB1", read);
    options.go_on_error = true;
    let (ran, lines) = sqlplus_with(&client, &params, &options).await;
    assert!(
        lines.iter().any(|line| line == "KERNO-PROFILE-RAN"),
        "the profile was read: {lines:#?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("SECRETPART")),
        "{lines:#?}"
    );
    assert!(ran.unwrap(), "{lines:#?}");
    for printed in [
        "a;DISCONNECT".to_string(),
        "b&c".into(),
        format!("STILL-{PROFILE_USER}"),
    ] {
        assert!(
            lines.iter().any(|line| line.trim() == printed),
            "{printed}: {lines:#?}"
        );
    }

    let failing = file(
        "failing.sql",
        "CREATE TABLE kerno_test_t_rows (id NUMBER);\nINSERT INTO kerno_test_t_rows VALUES (1);\n\
         INSERT INTO kerno_test_t_nowhere VALUES (1);\n",
    );
    let (ran, lines) = sqlplus_with(
        &client,
        &params,
        &ScriptOptions::new(ORA, "FREEPDB1", failing),
    )
    .await;
    assert!(!ran.unwrap(), "{lines:#?}");
    assert_eq!(
        seen(&format!(
            "SELECT TO_CHAR(COUNT(*)) FROM {PROFILE_USER}.kerno_test_t_rows"
        ))
        .as_deref(),
        Some("0"),
        "{lines:#?}"
    );
}

/// Execute script through sqlplus: the login on its input, `&` a plain
/// character, the script's UTF-8, the first failure ending the run with
/// what it did undone, the option to go on, a unit with compilation errors
/// ending the run, and substitution refused where sqlplus would ask.
/// Mutations: `SET DEFINE OFF` left out (sqlplus asks for `co`, the run
/// ends there), `EXIT FAILURE ROLLBACK` written `EXIT FAILURE` (row 2 kept
/// by the exit's commit), the compilation watch left out (the run ends
/// well).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlplus_runs_a_script_with_the_login_on_its_input() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = Scratch::new(
        &[&format!("DROP USER IF EXISTS {SCRIPT_USER} CASCADE")],
        &[
            &format!(
                "CREATE USER {SCRIPT_USER} IDENTIFIED BY \"{}\" DEFAULT TABLESPACE users QUOTA \
                 UNLIMITED ON users",
                testing::DB_PASSWORD
            ),
            &format!("GRANT CREATE SESSION, CREATE TABLE, CREATE PROCEDURE TO {SCRIPT_USER}"),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let folder = std::fs::canonicalize(dir.path()).unwrap();
    let client = wrapper(&folder);
    let version = tools::version(&client).expect("sqlplus -V through the wrapper");
    assert!(version.number.0 >= 19, "{version:?}");

    let file = |name: &str, text: &str| {
        let path = folder.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let options = |path: PathBuf| ScriptOptions::new(ORA, "FREEPDB1", path);
    let count = || {
        seen(&format!(
            "SELECT TO_CHAR(COUNT(*)) FROM {SCRIPT_USER}.notes"
        ))
    };

    // `&` is a character, the text arrives as written.
    let first = file(
        "first.sql",
        "CREATE TABLE notes (id NUMBER, note VARCHAR2(40));\n\
         INSERT INTO notes VALUES (1, 'été & co');\n",
    );
    let (ran, lines) = sqlplus(&client, SCRIPT_USER, &options(first)).await;
    assert!(ran.unwrap(), "{lines:#?}");
    assert_eq!(
        seen(&format!("SELECT note FROM {SCRIPT_USER}.notes")).as_deref(),
        Some("été & co")
    );

    // The first failure ends the run and undoes what was not committed.
    let failing = file(
        "failing.sql",
        "INSERT INTO notes VALUES (2, 'kept?');\nINSERT INTO nowhere VALUES (1);\n\
         INSERT INTO notes VALUES (3, 'never');\n",
    );
    let (ran, lines) = sqlplus(&client, SCRIPT_USER, &options(failing.clone())).await;
    assert!(!ran.unwrap(), "{lines:#?}");
    assert!(
        lines.iter().any(|line| line.contains("ORA-00942")),
        "{lines:#?}"
    );
    assert_eq!(count().as_deref(), Some("1"));

    // Going on after errors: the failed statement said, the others run and
    // the end commits.
    let mut go_on = options(failing);
    go_on.go_on_error = true;
    let (ran, lines) = sqlplus(&client, SCRIPT_USER, &go_on).await;
    assert!(ran.unwrap(), "{lines:#?}");
    assert_eq!(count().as_deref(), Some("3"));

    // A unit created with compilation errors ends the run in words.
    let broken = file(
        "broken.sql",
        "CREATE OR REPLACE PROCEDURE broken AS BEGIN nothing_here; END;\n/\n\
         INSERT INTO notes VALUES (4, 'after');\n",
    );
    let (ran, lines) = sqlplus(&client, SCRIPT_USER, &options(broken)).await;
    let error = ran.unwrap_err().to_string();
    assert!(error.contains("compilation errors"), "{error}\n{lines:#?}");
    assert_eq!(count().as_deref(), Some("3"));

    // Substitution on: a use without its DEFINE is refused before sqlplus
    // starts; with it, the value is used.
    let mut asking = options(file(
        "asking.sql",
        "INSERT INTO notes VALUES (5, '&who');\n",
    ));
    asking.substitution = true;
    let (ran, _) = sqlplus(&client, SCRIPT_USER, &asking).await;
    assert!(matches!(ran, Err(Error::Config(_))), "{ran:?}");
    let mut defined = options(file(
        "defined.sql",
        "DEFINE who = 'Ana'\nINSERT INTO notes VALUES (5, '&who');\n",
    ));
    defined.substitution = true;
    let (ran, lines) = sqlplus(&client, SCRIPT_USER, &defined).await;
    assert!(ran.unwrap(), "{lines:#?}");
    assert_eq!(
        seen(&format!(
            "SELECT note FROM {SCRIPT_USER}.notes WHERE id = 5"
        ))
        .as_deref(),
        Some("Ana")
    );

    // A wrong password ends the run, without a prompt for another.
    let wrong = ConnectParams {
        password: Some(kerno_core::Secret::new("not-the-password")),
        ..params_of(SCRIPT_USER)
    };
    let command =
        tools::script_command(&client, &wrong, &options(folder.join("first.sql"))).unwrap();
    let status = tokio::time::timeout(
        Duration::from_secs(60),
        tools::run(command, |_| {}, Arc::new(AtomicBool::new(false))),
    )
    .await
    .expect("no prompt for another password");
    assert!(!status.is_ok_and(|status| status.success()));
}

/// The user of D-187's end-mark test.
const MARK_USER: &str = "KERNO_TEST_G_SP";

/// D-187: a script that prints Kerno's end mark itself (the mark D-177
/// fixed, `KERNO-END-OF-SCRIPT`) does not release the closing `EXIT SUCCESS
/// COMMIT`: a unit created with compilation errors after it still ends the
/// run, and the row after that unit is not kept. Through this test's
/// wrapper the container's sqlplus reads all that was written on its input
/// before Kerno ended the wrapper, so a commit written early is run every
/// time (with a local sqlplus it is a race between Kerno's kill and sqlplus
/// reading on). A line that only looks like one the run stops on (`PROMPT
/// SP2-…`) ends the run too: what was done is undone. Each run waits for
/// sqlplus's session to end before the rows are counted. Mutation: the
/// fixed mark back (the row is kept, 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_that_prints_the_end_mark_commits_nothing() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = Scratch::new(
        &[
            &end_sessions_of(MARK_USER),
            &format!("DROP USER IF EXISTS {MARK_USER} CASCADE"),
        ],
        &[
            &format!(
                "CREATE USER {MARK_USER} IDENTIFIED BY \"{}\" DEFAULT TABLESPACE users QUOTA \
                 UNLIMITED ON users",
                testing::DB_PASSWORD
            ),
            &format!("GRANT CREATE SESSION, CREATE TABLE, CREATE PROCEDURE TO {MARK_USER}"),
            &format!("CREATE TABLE {MARK_USER}.notes (id NUMBER)"),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let folder = std::fs::canonicalize(dir.path()).unwrap();
    let client = wrapper(&folder);
    let ended = |script: &str, text: &str| {
        let path = folder.join(script);
        std::fs::write(&path, text).unwrap();
        ScriptOptions::new(ORA, "FREEPDB1", path)
    };
    let settled = || async {
        until("sqlplus's session ended", Duration::from_secs(60), || {
            seen(&format!(
                "SELECT TO_CHAR(COUNT(*)) FROM v$session WHERE username = '{MARK_USER}'"
            ))
            .as_deref()
                == Some("0")
        })
        .await;
        seen(&format!("SELECT TO_CHAR(COUNT(*)) FROM {MARK_USER}.notes"))
    };

    let early = ended(
        "early.sql",
        "PROMPT KERNO-END-OF-SCRIPT\nCREATE OR REPLACE PROCEDURE broken AS BEGIN nothing_here; \
         END;\n/\nINSERT INTO notes VALUES (1);\n",
    );
    let (ran, lines) = sqlplus(&client, MARK_USER, &early).await;
    let error = ran.unwrap_err().to_string();
    assert!(error.contains("compilation errors"), "{error}\n{lines:#?}");
    assert_eq!(settled().await.as_deref(), Some("0"), "{lines:#?}");

    let alike = ended(
        "alike.sql",
        "INSERT INTO notes VALUES (2);\nPROMPT SP2-0000: only a look-alike\n\
         INSERT INTO notes VALUES (3);\n",
    );
    let (ran, lines) = sqlplus(&client, MARK_USER, &alike).await;
    let error = ran.unwrap_err().to_string();
    assert!(error.contains("only a look-alike"), "{error}\n{lines:#?}");
    assert_eq!(settled().await.as_deref(), Some("0"), "{lines:#?}");
}

/// SQLcl, expdp and impdp are found and their versions read when they are
/// installed; Kerno runs none of them (D-177). `SKIPPED` when none is.
#[test]
fn oracle_s_other_clients_are_found_when_installed() {
    let found: Vec<_> = tools::detect_clients(&ClientRoots::system(Vec::new()))
        .into_iter()
        .filter(|install| install.family == ClientFamily::Oracle)
        .collect();
    for tool in [Tool::Sqlcl, Tool::Expdp, Tool::Impdp, Tool::Sqlplus] {
        match found
            .iter()
            .find(|install| install.tools.iter().any(|(found, _)| *found == tool))
        {
            Some(install) => eprintln!("{tool:?}: {} {:?}", install.label(), install.version),
            None => eprintln!("SKIPPED: no {tool:?} on this computer"),
        }
    }
}

// ---------------------------------------------------------------------------
// Data Pump
// ---------------------------------------------------------------------------

/// The job owner: Data Pump makes its master table in this schema.
const OWNER: &str = "KERNO_TEST_DP";
/// The import's target.
const COPY: &str = "KERNO_TEST_PUMP";
/// A user without Data Pump's roles.
const PLAIN: &str = "KERNO_TEST_PLAIN";

/// The users and the directory, with its folder in the container, dropped
/// at the end.
fn pump_scratch() -> (Scratch, FolderGone, std::sync::MutexGuard<'static, ()>) {
    // One test at a time: they share the users and the directory.
    static ONE: Mutex<()> = Mutex::new(());
    let turn = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A folder of its own, empty: what an earlier run left is not read back.
    in_container(&["rm", "-rf", FOLDER]);
    in_container(&["mkdir", "-p", FOLDER]);
    in_container(&["chmod", "777", FOLDER]);
    let password = testing::DB_PASSWORD;
    let scratch = Scratch::new(
        &[
            // A session a failed test left open would keep its user.
            &format!(
                "DECLARE n NUMBER; BEGIN FOR s IN (SELECT sid, serial# AS serial FROM v$session \
                 WHERE username IN ('{OWNER}', '{PLAIN}')) LOOP BEGIN EXECUTE IMMEDIATE \
                 'ALTER SYSTEM KILL SESSION ''' || s.sid || ',' || s.serial || ''' IMMEDIATE'; \
                 EXCEPTION WHEN OTHERS THEN NULL; END; END LOOP; FOR i IN 1 .. 50 LOOP SELECT \
                 COUNT(*) INTO n FROM v$session WHERE username IN ('{OWNER}', '{PLAIN}'); EXIT \
                 WHEN n = 0; DBMS_SESSION.SLEEP(0.2); END LOOP; END;"
            ),
            &format!("DROP USER IF EXISTS {OWNER} CASCADE"),
            &format!("DROP USER IF EXISTS {COPY} CASCADE"),
            &format!("DROP USER IF EXISTS {PLAIN} CASCADE"),
            &format!("DROP DIRECTORY IF EXISTS {DIR}"),
        ],
        &[
            &format!("CREATE OR REPLACE DIRECTORY {DIR} AS '{FOLDER}'"),
            &format!(
                "CREATE USER {OWNER} IDENTIFIED BY \"{password}\" DEFAULT TABLESPACE users QUOTA \
                 UNLIMITED ON users"
            ),
            // The import role has no right on another schema's SQL domains
            // (23ai: ORA-31685 on SHOP's `EMAIL` and on its use by a column
            // without these).
            &format!(
                "GRANT CREATE SESSION, CREATE TABLE, DATAPUMP_EXP_FULL_DATABASE, \
                 DATAPUMP_IMP_FULL_DATABASE, CREATE ANY DOMAIN, EXECUTE ANY DOMAIN TO {OWNER}"
            ),
            &format!("GRANT READ, WRITE ON DIRECTORY {DIR} TO {OWNER}"),
            &format!(
                "CREATE USER {COPY} NO AUTHENTICATION DEFAULT TABLESPACE users QUOTA UNLIMITED \
                 ON users"
            ),
            // SHOP's own rights: its materialized view needs them in the
            // copy (the import makes no user and grants nothing, D-177).
            // SHOP's code names its own schema (`FROM shop.products`), which
            // the remap does not rewrite: the copy reads SHOP's tables
            // there, or its units compile with warnings (ORA-39082).
            &format!(
                "GRANT CREATE TABLE, CREATE MATERIALIZED VIEW, SELECT ANY TABLE, \
                 SELECT ANY SEQUENCE, INSERT ANY TABLE, UPDATE ANY TABLE, DELETE ANY TABLE, \
                 EXECUTE ANY PROCEDURE, EXECUTE ANY TYPE TO {COPY}"
            ),
            &format!(
                "CREATE USER {PLAIN} IDENTIFIED BY \"{password}\" DEFAULT TABLESPACE users QUOTA \
                 UNLIMITED ON users"
            ),
            &format!("GRANT CREATE SESSION, CREATE TABLE TO {PLAIN}"),
            &format!("GRANT READ, WRITE ON DIRECTORY {DIR} TO {PLAIN}"),
        ],
    );
    (scratch, FolderGone, turn)
}

/// Removes the directory's folder in the container when dropped.
struct FolderGone;

impl Drop for FolderGone {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["exec", "kerno-oracle", "rm", "-rf", FOLDER])
            .status();
    }
}

/// Runs `block` as job `job` with sessions of `user`, the log's lines kept.
async fn pump(
    user: &str,
    run: &PumpRun,
    cancel: Arc<AtomicBool>,
) -> (kerno_core::Result<PumpOutcome>, Vec<String>) {
    let (work, watch) = (open_as(user).await, open_as(user).await);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let outcome = tokio::time::timeout(
        Duration::from_secs(300),
        oracle::run_data_pump(
            work.clone(),
            watch.clone(),
            run,
            move |line| {
                eprintln!("  | {line}");
                sink.lock().unwrap().push(line);
            },
            cancel,
        ),
    )
    .await
    .expect("the job ends");
    work.close().await;
    watch.close().await;
    let lines = lines.lock().unwrap().clone();
    (outcome, lines)
}

fn export_run(options: &DataPumpExport) -> PumpRun {
    let job = oracle::job_name(true);
    PumpRun {
        block: oracle::export_block(options, &job).unwrap(),
        job,
        directory: options.directory.clone(),
        log: oracle::log_file(&options.file, true),
    }
}

fn import_run(options: &DataPumpImport) -> PumpRun {
    let job = oracle::job_name(false);
    PumpRun {
        block: oracle::import_block(options, &job).unwrap(),
        job,
        directory: options.directory.clone(),
        log: oracle::log_file(&options.file, false),
    }
}

/// Who owns the table `job`, polled by SYSTEM while the job runs.
fn master_owners(job: String, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let system = system();
        let mut owners = Vec::new();
        let start = std::time::Instant::now();
        while !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(300) {
            if let Ok(row) = system.query_row(
                "SELECT owner FROM dba_tables WHERE table_name = :1",
                &[&job],
            ) && let Ok(owner) = row.get::<String>(0)
                && !owners.contains(&owner)
            {
                owners.push(owner);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        owners
    })
}

fn job_left(job: &str) -> String {
    seen(&format!(
        "SELECT TO_CHAR((SELECT COUNT(*) FROM dba_datapump_jobs WHERE job_name = '{job}') + \
         (SELECT COUNT(*) FROM dba_tables WHERE table_name = '{job}')) FROM dual"
    ))
    .unwrap()
}

/// Every table of `schema` with its row count, as SYSTEM counts them.
fn row_counts(schema: &str) -> Vec<(String, String)> {
    let system = system();
    let tables: Vec<String> = system
        .query(
            "SELECT table_name FROM dba_tables WHERE owner = :1 ORDER BY table_name",
            &[&schema],
        )
        .unwrap()
        .map(|row| row.unwrap().get::<String>(0).unwrap())
        .collect();
    tables
        .into_iter()
        .map(|table| {
            let count = system
                .query_row(
                    &format!("SELECT TO_CHAR(COUNT(*)) FROM \"{schema}\".\"{table}\""),
                    &[],
                )
                .unwrap()
                .get::<String>(0)
                .unwrap();
            (table, count)
        })
        .collect()
}

/// SHOP exported by a user with Data Pump's roles, imported into another
/// schema: the schema compare finds no difference and every table has the
/// same rows. The master table is the job owner's while it runs and gone
/// after; the progress lines and the end state arrive. Mutations: the
/// `REMAP_SCHEMA` step left out (the import goes to SHOP and skips its
/// tables: the copy is empty), the `KERNO-STATE` line left out (no
/// state: "ended , not completed"), the final log read left out (no
/// "successfully completed" line).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schema_exported_and_imported_elsewhere_is_the_same() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = pump_scratch();
    let session = open_as(OWNER).await;
    let directories = oracle::directories(&session).await.unwrap();
    let ours = directories
        .iter()
        .find(|dir| dir.name == DIR)
        .unwrap_or_else(|| panic!("{directories:?}"));
    assert_eq!(
        (ours.path.as_str(), ours.read, ours.write),
        (FOLDER, true, true)
    );
    session.close().await;

    let export = DataPumpExport {
        schema: "SHOP".into(),
        directory: DIR.into(),
        file: "shop.dmp".into(),
        ..DataPumpExport::default()
    };
    let run = export_run(&export);
    let stop = Arc::new(AtomicBool::new(false));
    let owners = master_owners(run.job.clone(), stop.clone());
    let (outcome, lines) = pump(OWNER, &run, Arc::default()).await;
    stop.store(true, Ordering::Relaxed);
    let outcome = outcome.unwrap();
    assert_eq!(owners.join().unwrap(), vec![OWNER.to_string()]);
    assert_eq!(job_left(&run.job), "0");
    assert_eq!(
        (
            outcome.state.as_str(),
            outcome.errors.as_slice(),
            &outcome.log_unread
        ),
        ("COMPLETED", &[][..], &None),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("successfully completed")),
        "{lines:#?}"
    );
    let (status, said) = oracle::pump_ended(&outcome, true, "done");
    assert_eq!(
        (status, said.as_str()),
        (kerno_core::storage::HistoryStatus::Ok, "done")
    );

    // The same file again without "replace": refused in words.
    let refused = export_run(&export);
    let (again, lines) = pump(OWNER, &refused, Arc::default()).await;
    let words = oracle::pump_failure_words(&oracle::pump_error_text(&again.unwrap_err()), true);
    assert!(
        words.starts_with("The server could not write the file"),
        "{words}"
    );
    // The log read back is this job's, not the export's before.
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("successfully completed")),
        "{lines:#?}"
    );

    // Triggers left out: SHOP's are written `ON shop.orders`, which the
    // remap does not rewrite: they would be made on SHOP's tables (seen
    // against the server), and fire there.
    let import = DataPumpImport {
        schema: "SHOP".into(),
        target_schema: COPY.into(),
        directory: DIR.into(),
        file: "shop.dmp".into(),
        skip_triggers: true,
        ..DataPumpImport::default()
    };
    let run = import_run(&import);
    let (outcome, lines) = pump(OWNER, &run, Arc::default()).await;
    let outcome = outcome.unwrap();
    assert_eq!(job_left(&run.job), "0");
    assert_eq!(
        (outcome.state.as_str(), outcome.errors.as_slice()),
        ("COMPLETED", &[][..]),
        "{lines:#?}"
    );
    // D-187: the import wrote a log of its own, not over the exports' (the
    // refused one replaced the first one's: Data Pump replaces a log).
    in_container(&[
        "sh",
        "-c",
        &format!("test -e {FOLDER}/shop.log && ! grep -q KERNO_IMP_ {FOLDER}/shop.log"),
    ]);
    in_container(&["grep", "-q", &run.job, &format!("{FOLDER}/shop-import.log")]);
    let session = open_as(OWNER).await;
    assert_eq!(
        oracle::file_there(&session, DIR, "shop-import.log").await,
        Some(true)
    );
    assert_eq!(
        oracle::file_there(&session, DIR, "none.log").await,
        Some(false)
    );
    session.close().await;
    assert_eq!(
        seen(&format!(
            "SELECT TO_CHAR(COUNT(*)) FROM dba_triggers WHERE owner = '{COPY}' OR (table_owner \
             = 'SHOP' AND owner <> 'SHOP')"
        ))
        .as_deref(),
        Some("0")
    );

    // SYSTEM reads both schemas' catalogs (the fixture's user sees SHOP's
    // only).
    let session = open_as("system").await;
    let flag = AtomicBool::new(false);
    let shop = compare::load(session.clone(), "SHOP", |_| {}, &flag)
        .await
        .unwrap();
    let copy = compare::load(session.clone(), COPY, |_| {}, &flag)
        .await
        .unwrap();
    let items = compare::compare(&shop, &copy, session.dialect(), session.dialect());
    let mut differing: Vec<_> = items
        .iter()
        .filter(|item| item.state != State::Same)
        .map(|item| (item.name.as_str(), item.state))
        .collect();
    differing.sort_by_key(|(name, _)| *name);
    // The triggers left out, and the materialized view's comment, which
    // Oracle writes itself with the schema's name in it ('snapshot table
    // for snapshot SHOP.PRODUCT_SALES'): the import copies the text, the
    // compare reads the source's name there as the schema's (its
    // `retarget` ceiling). Nothing else differs.
    assert_eq!(
        differing,
        [
            ("CUSTOMERS_SET_UPDATED_AT on CUSTOMERS", State::OnlyInSource),
            ("ORDERS_LOG_STATUS on ORDERS", State::OnlyInSource),
            ("PRODUCT_SALES", State::Different),
        ]
    );
    let view = items
        .iter()
        .find(|item| item.name == "PRODUCT_SALES")
        .unwrap();
    assert_eq!(
        compare::retarget(&view.source_ddl, "SHOP", COPY, session.dialect()),
        view.target_ddl
            .replace("snapshot SHOP.", &format!("snapshot {COPY}."))
    );
    assert!(items.len() >= 18, "{} objects compared", items.len());
    session.close().await;
    assert_eq!(row_counts(COPY), row_counts("SHOP"));
}

/// Cancel stops the job on the server (`STOP_JOB`): no job, no master
/// table and no part of the dump file are left, its log is, as the words
/// say. Mutation: the stop never sent (the run goes to its end).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_export_stops_the_job_on_the_server() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = pump_scratch();
    let export = DataPumpExport {
        schema: "ANALYTICS".into(),
        directory: DIR.into(),
        file: "big.dmp".into(),
        ..DataPumpExport::default()
    };
    let run = export_run(&export);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        flag.store(true, Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let (outcome, lines) = pump(OWNER, &run, cancel).await;
    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "{outcome:?}\n{lines:#?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(job_left(&run.job), "0");
    let words = oracle::stopped_words(true, DIR, "big.dmp");
    assert!(words.contains("deleted the part of “big.dmp”"), "{words}");
    in_container(&["test", "!", "-e", &format!("{FOLDER}/big.dmp")]);
    in_container(&["test", "-s", &format!("{FOLDER}/big.log")]);
}

/// A cancel asked before the block has started its job ends as cancelled
/// too, nothing left: the stop reaches the job while the block still
/// defines it, and the block then fails with ORA-31626, "job does not
/// exist" (seen on GitHub's Linux runner, where the three seconds of the
/// test above were not enough for the job to start). Mutation: the block's
/// error returned before the stop is looked at; it shows only where the
/// stop lands while the job is defined, so on a fast server this test
/// passes either way (seen here), and GitHub's runner is its proof.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_asked_at_once_ends_as_cancelled_too() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = pump_scratch();
    let export = DataPumpExport {
        schema: "ANALYTICS".into(),
        directory: DIR.into(),
        file: "early.dmp".into(),
        ..DataPumpExport::default()
    };
    let run = export_run(&export);
    let (outcome, lines) = pump(OWNER, &run, Arc::new(AtomicBool::new(true))).await;
    assert!(
        matches!(outcome, Err(Error::Cancelled)),
        "{outcome:?}\n{lines:#?}"
    );
    assert_eq!(job_left(&run.job), "0");
    in_container(&["test", "!", "-e", &format!("{FOLDER}/early.dmp")]);
}

/// The review's own job owner, directory and folder (D-185).
const LOST_OWNER: &str = "KERNO_TEST_T_DP";
const LOST_DIR: &str = "KERNO_TEST_T_DIR";
const LOST_FOLDER: &str = "/tmp/kerno_test_t_dp";

/// Ends the sessions of `user` (the test's own), then returns the statement
/// that does it, for a cleanup.
fn end_sessions_of(user: &str) -> String {
    format!(
        "DECLARE n NUMBER; BEGIN FOR s IN (SELECT sid, serial# AS serial FROM v$session WHERE \
         username = '{user}') LOOP BEGIN EXECUTE IMMEDIATE 'ALTER SYSTEM KILL SESSION ''' || \
         s.sid || ',' || s.serial || ''' IMMEDIATE'; EXCEPTION WHEN OTHERS THEN NULL; END; END \
         LOOP; FOR i IN 1 .. 50 LOOP SELECT COUNT(*) INTO n FROM v$session WHERE username = \
         '{user}'; EXIT WHEN n = 0; DBMS_SESSION.SLEEP(0.2); END LOOP; END;"
    )
}

/// D-185: a job whose session is lost goes on on the server; the failed
/// run says so, with the statements that show and stop it. Here the
/// session running the block is ended by SYSTEM once the export executes:
/// the job is still there, `job_left` says it, and its own stop statement
/// removes it. A job that is not there gives nothing. (Ended before the
/// job started, it stays UNDEFINED with its master table, and ATTACH does
/// not find it: seen, the unit test `what_a_lost_job_left_is_said_by_its_state`
/// covers its words.) Mutation: `job_left` always `None` (nothing said of
/// a job that runs on).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_whose_session_is_lost_is_said_to_run_on() {
    if !ready() || !container_exec() {
        return;
    }
    in_container(&["rm", "-rf", LOST_FOLDER]);
    in_container(&["mkdir", "-p", LOST_FOLDER]);
    in_container(&["chmod", "777", LOST_FOLDER]);
    let _folder = FolderOf(LOST_FOLDER);
    let password = testing::DB_PASSWORD;
    let _scratch = Scratch::new(
        &[
            &end_sessions_of(LOST_OWNER),
            &format!("DROP USER IF EXISTS {LOST_OWNER} CASCADE"),
            &format!("DROP DIRECTORY IF EXISTS {LOST_DIR}"),
        ],
        &[
            &format!("CREATE OR REPLACE DIRECTORY {LOST_DIR} AS '{LOST_FOLDER}'"),
            &format!(
                "CREATE USER {LOST_OWNER} IDENTIFIED BY \"{password}\" DEFAULT TABLESPACE users \
                 QUOTA UNLIMITED ON users"
            ),
            &format!(
                "GRANT CREATE SESSION, CREATE TABLE, DATAPUMP_EXP_FULL_DATABASE TO {LOST_OWNER}"
            ),
            &format!("GRANT READ, WRITE ON DIRECTORY {LOST_DIR} TO {LOST_OWNER}"),
        ],
    );
    let export = DataPumpExport {
        schema: "ANALYTICS".into(),
        directory: LOST_DIR.into(),
        file: "lost.dmp".into(),
        ..DataPumpExport::default()
    };
    let run = export_run(&export);
    let (work, watch) = (open_as(LOST_OWNER).await, open_as(LOST_OWNER).await);
    let running = {
        let (work, watch, run) = (work.clone(), watch.clone(), run.clone());
        tokio::spawn(async move {
            oracle::run_data_pump(work, watch, &run, |_| {}, Arc::default()).await
        })
    };
    // The session running the block, once the job is there.
    let job = run.job.clone();
    let ended = tokio::task::spawn_blocking(move || {
        let system = system();
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(200));
            let started = system
                .query_row(
                    "SELECT COUNT(*) FROM dba_datapump_jobs WHERE job_name = :1 AND state = \
                     'EXECUTING'",
                    &[&job],
                )
                .and_then(|row| row.get::<i64>(0))
                .unwrap_or(0);
            if started == 0 {
                continue;
            }
            // Both of Kerno's sessions (the network gone), not the job's
            // own processes (DM00, DW00).
            let sessions: Vec<(i64, i64)> = system
                .query(
                    "SELECT sid, serial# FROM v$session WHERE username = :1 AND type = 'USER' \
                     AND program NOT LIKE '%(D%)'",
                    &[&LOST_OWNER],
                )
                .unwrap()
                .map(|row| {
                    let row = row.unwrap();
                    (row.get(0).unwrap(), row.get(1).unwrap())
                })
                .collect();
            for (sid, serial) in &sessions {
                // ORA-00031: marked, ended once its call returns.
                if let Err(error) = system.execute(
                    &format!("ALTER SYSTEM KILL SESSION '{sid},{serial}' IMMEDIATE"),
                    &[],
                ) {
                    assert!(error.to_string().contains("ORA-00031"), "{error}");
                }
            }
            return sessions.len();
        }
        0
    })
    .await
    .unwrap();
    assert_eq!(ended, 2, "Kerno's two sessions");
    let outcome = tokio::time::timeout(Duration::from_secs(120), running)
        .await
        .expect("the run ends")
        .unwrap();
    assert!(
        matches!(&outcome, Err(error) if !matches!(error, Error::Cancelled)),
        "{outcome:?}"
    );
    // Asked once connected again.
    let lost = (work, watch);
    let watch = open_as(LOST_OWNER).await;
    let left = oracle::job_left(&watch, &run.job).await;
    let said = left.unwrap_or_default();
    assert!(
        said.contains("is still on the server (executing)"),
        "{said:?}"
    );
    assert!(said.contains(&oracle::stop_sql(&run.job)), "{said}");

    // Its own stop statement ends it, and then nothing is said.
    kerno_core::exec::collect(watch.clone(), oracle::stop_sql(&run.job))
        .await
        .unwrap();
    let mut gone = None;
    for _ in 0..60 {
        gone = oracle::job_left(&watch, &run.job).await;
        if gone.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(gone, None);
    assert_eq!(oracle::job_left(&watch, "KERNO_EXP_0").await, None);
    drop(lost);
    watch.close().await;
}

/// The job owner, directory and folder of D-187's tests.
const LEFT_OWNER: &str = "KERNO_TEST_G_DP";
const LEFT_DIR: &str = "KERNO_TEST_G_DIR";
const LEFT_FOLDER: &str = "/tmp/kerno_test_g_dp";

/// [`LEFT_OWNER`] and [`LEFT_DIR`], dropped at the end with the folder.
fn left_scratch() -> (Scratch, FolderOf, std::sync::MutexGuard<'static, ()>) {
    // One test at a time: they share the user and the directory.
    static ONE: Mutex<()> = Mutex::new(());
    let turn = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    in_container(&["rm", "-rf", LEFT_FOLDER]);
    in_container(&["mkdir", "-p", LEFT_FOLDER]);
    in_container(&["chmod", "777", LEFT_FOLDER]);
    let folder = FolderOf(LEFT_FOLDER);
    let password = testing::DB_PASSWORD;
    let scratch = Scratch::new(
        &[
            &end_sessions_of(LEFT_OWNER),
            &format!("DROP USER IF EXISTS {LEFT_OWNER} CASCADE"),
            &format!("DROP DIRECTORY IF EXISTS {LEFT_DIR}"),
        ],
        &[
            &format!("CREATE OR REPLACE DIRECTORY {LEFT_DIR} AS '{LEFT_FOLDER}'"),
            &format!(
                "CREATE USER {LEFT_OWNER} IDENTIFIED BY \"{password}\" DEFAULT TABLESPACE users \
                 QUOTA UNLIMITED ON users"
            ),
            &format!("GRANT CREATE SESSION, CREATE TABLE TO {LEFT_OWNER}"),
            &format!("GRANT READ, WRITE ON DIRECTORY {LEFT_DIR} TO {LEFT_OWNER}"),
        ],
    );
    (scratch, folder, turn)
}

/// The statement in Kerno's words for a job left in `state`: what it tells
/// the user to run, as written there.
fn told_to_run(job: &str, state: &str) -> String {
    let words = oracle::left_words(job, state);
    let start = words.find("“DROP TABLE").expect("a DROP TABLE") + "“".len();
    let end = start + words[start..].find('”').unwrap();
    words[start..end].to_string()
}

/// D-187 (D-185 left it unit-tested): what Kerno tells the user to run for
/// a job left behind removes it, as Kerno writes it. A job whose session
/// was ended while it was being defined stays DEFINING (about 28 s on
/// 23.26, then UNDEFINED for a moment, then the server removes it and its
/// table itself: seen, not asserted): Kerno says it is still there, and its
/// stop statement removes it at once. A job stopped with its master table
/// kept is NOT RUNNING: the `DROP TABLE … PURGE` Kerno gives removes the job
/// from `USER_DATAPUMP_JOBS` and its table from the schema. Mutation: NOT
/// RUNNING said as a job that runs (no `DROP TABLE` in the words).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_drop_kerno_gives_for_a_job_left_removes_it() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = left_scratch();
    let state_of = |job: &str| {
        seen(&format!(
            "SELECT MAX(state) FROM dba_datapump_jobs WHERE owner_name = '{LEFT_OWNER}' AND \
             job_name = '{job}'"
        ))
    };

    // Defined, then its session ended.
    let lost = oracle::job_name(true);
    let defining = direct(LEFT_OWNER, testing::DB_PASSWORD);
    let sid = defining
        .query_row("SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual", &[])
        .unwrap()
        .get::<String>(0)
        .unwrap();
    let who = identity(&sid);
    defining
        .execute(
            &format!(
                "DECLARE h NUMBER; BEGIN h := DBMS_DATAPUMP.OPEN('EXPORT', 'SCHEMA', job_name \
                 => '{lost}'); END;"
            ),
            &[],
        )
        .unwrap();
    assert_eq!(state_of(&lost).as_deref(), Some("DEFINING"));
    if let Err(error) =
        system().execute(&format!("ALTER SYSTEM KILL SESSION '{who}' IMMEDIATE"), &[])
    {
        assert!(error.to_string().contains("ORA-00031"), "{error}");
    }
    until("the session gone", Duration::from_secs(30), || gone(&who)).await;
    drop(defining);
    let session = open_as(LEFT_OWNER).await;
    let said = oracle::job_left(&session, &lost).await.unwrap_or_default();
    assert!(said.contains("(defining)"), "{said}");
    let stop = oracle::stop_sql(&lost);
    assert!(said.contains(&stop), "{said}");
    collect(&session, &stop).await;
    assert_eq!(state_of(&lost), None);
    assert_eq!(job_left(&lost), "0");

    // Started, then stopped with its master table kept.
    let kept = format!("{}K", oracle::job_name(true));
    collect(
        &session,
        &format!(
            "DECLARE h NUMBER; BEGIN h := SYS.DBMS_DATAPUMP.OPEN('EXPORT', 'SCHEMA', job_name => \
             '{kept}'); SYS.DBMS_DATAPUMP.ADD_FILE(h, 'kept.dmp', '{LEFT_DIR}'); \
             SYS.DBMS_DATAPUMP.START_JOB(h); SYS.DBMS_DATAPUMP.STOP_JOB(h, 1, 1); END;"
        ),
    )
    .await;
    let mut kept_state = None;
    for _ in 0..60 {
        kept_state = state_of(&kept);
        if kept_state.as_deref() == Some("NOT RUNNING") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(kept_state.as_deref(), Some("NOT RUNNING"));
    let said = oracle::job_left(&session, &kept).await.unwrap_or_default();
    let drop_it = told_to_run(&kept, "NOT RUNNING");
    assert_eq!(drop_it, format!("DROP TABLE {kept} PURGE"));
    assert!(said.contains(&drop_it), "{said}");
    collect(&session, &drop_it).await;
    assert_eq!(state_of(&kept), None, "after {drop_it}");
    assert_eq!(
        one(
            &session,
            &format!("SELECT TO_CHAR(COUNT(*)) FROM user_tables WHERE table_name = '{kept}'")
        )
        .await
        .as_deref(),
        Some("0")
    );
    assert_eq!(oracle::job_left(&session, &kept).await, None);
    session.close().await;
}

/// D-187: a job's log is read on the server from where the last read
/// stopped, at most `LOG_READ` bytes a read, through the block Kerno runs:
/// a log of 20,000 lines (320 KB) costs its head and its end, the rest
/// passed over and said; twelve reads more of an unchanged file cost
/// nothing (and leave no file open: a session holds ten, ORA-22290); 1,000
/// lines appended cost their own bytes. Counted in bytes the server sent.
/// Mutation: the offset never sent (every read from the start).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_s_log_is_read_from_where_the_last_read_stopped() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = left_scratch();
    let job = "KERNO_EXP_LOGTEST";
    let path = format!("{LEFT_FOLDER}/tail.log");
    let lines = |from: u32, to: u32| {
        format!(
            "awk 'BEGIN {{ for (i = {from}; i < {to}; i++) printf \"line %010d\\n\", i }}' >> \
             {path}"
        )
    };
    in_container(&[
        "sh",
        "-c",
        &format!(
            "printf 'Starting \"{LEFT_OWNER}\".\"{job}\":\\n' > {path} && {} && chmod 666 {path}",
            lines(0, 20_000)
        ),
    ]);
    let head = format!("Starting \"{LEFT_OWNER}\".\"{job}\":\n").len() as u64;
    let run = PumpRun {
        block: String::new(),
        job: job.into(),
        directory: LEFT_DIR.into(),
        log: "tail.log".into(),
    };
    let session = open_as(LEFT_OWNER).await;
    let mut tail = oracle::LogTail::default();
    let seen_lines = Arc::new(Mutex::new(Vec::new()));
    let sink = seen_lines.clone();
    let on_line = move |line: String| sink.lock().unwrap().push(line);
    let read = async |tail: &mut oracle::LogTail| {
        oracle::read_log(&session, tail, &run, false, &on_line)
            .await
            .unwrap()
    };
    read(&mut tail).await;
    assert_eq!(tail.fetched, oracle::LOG_READ);
    read(&mut tail).await;
    assert_eq!(tail.fetched, 2 * oracle::LOG_READ);
    let length = head + 20_000 * 16;
    assert_eq!(tail.offset, length);
    for _ in 0..12 {
        read(&mut tail).await;
    }
    assert_eq!(
        tail.fetched,
        2 * oracle::LOG_READ,
        "nothing new, nothing sent"
    );
    in_container(&["sh", "-c", &lines(20_000, 21_000)]);
    read(&mut tail).await;
    assert_eq!(tail.fetched, 2 * oracle::LOG_READ + 16_000);
    assert_eq!(tail.offset, length + 16_000);
    let said = seen_lines.lock().unwrap().clone();
    assert_eq!(said[0], format!("Starting \"{LEFT_OWNER}\".\"{job}\":"));
    assert_eq!(said[1], "line 0000000000");
    assert!(
        said.iter()
            .any(|line| line.contains("bytes of the log passed over")),
        "{:?}",
        &said[..5]
    );
    assert_eq!(said.last().map(String::as_str), Some("line 0000020999"));
    // Every line of the end, once.
    let end: Vec<&String> = said.iter().rev().take(1_001).collect();
    assert_eq!(end[1_000], "line 0000019999");
    session.close().await;
}

/// Removes a folder in the container when dropped.
struct FolderOf(&'static str);

impl Drop for FolderOf {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["exec", "kerno-oracle", "rm", "-rf", self.0])
            .status();
    }
}

/// What the server refuses is said in words: another schema without Data
/// Pump's roles, and (when this edition lacks it) compression of the rows.
/// Mutation: the ORA-31631 words removed ("The export failed.").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_pump_refusals_are_said_in_words() {
    if !ready() || !container_exec() {
        return;
    }
    let _scratch = pump_scratch();
    let export = DataPumpExport {
        schema: "SHOP".into(),
        directory: DIR.into(),
        file: "plain.dmp".into(),
        ..DataPumpExport::default()
    };
    let run = export_run(&export);
    let (outcome, _) = pump(PLAIN, &run, Arc::default()).await;
    let words = oracle::pump_failure_words(&oracle::pump_error_text(&outcome.unwrap_err()), true);
    assert!(
        words.starts_with("This user may not export that schema"),
        "{words}"
    );
    assert_eq!(job_left(&run.job), "0");

    let compressed = DataPumpExport {
        tables: vec!["CATEGORIES".into()],
        file: "compressed.dmp".into(),
        compression: PumpCompression::All,
        ..export
    };
    let run = export_run(&compressed);
    let (outcome, lines) = pump(OWNER, &run, Arc::default()).await;
    match outcome {
        Ok(outcome) => {
            assert_eq!(outcome.state, "COMPLETED", "{lines:#?}");
            eprintln!("this edition compresses the rows");
        }
        Err(error) => {
            let words = oracle::pump_failure_words(&oracle::pump_error_text(&error), true);
            assert!(
                words.starts_with("This edition of Oracle does not have"),
                "{words}"
            );
        }
    }
    assert_eq!(job_left(&run.job), "0");
}

/// What Kerno's check finds in `text` (client commands reported).
fn examined(text: &str, substitution: bool) -> tools::ScriptFindings {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("case.sql");
    std::fs::write(&path, text).unwrap();
    let check = tools::ScriptCheck {
        tool: Tool::Sqlplus,
        path,
        version: None,
        client_commands: true,
        stops: true,
        substitution,
    };
    tools::examine_script(&check, &AtomicBool::new(false)).unwrap()
}

/// What the container's sqlplus prints for `text` (no login, no `-R`).
fn sqlplus_prints(text: &str) -> String {
    sqlplus_prints_with(&[], text)
}

/// [`sqlplus_prints`] with `options` before `/nolog`.
fn sqlplus_prints_with(options: &[&str], text: &str) -> String {
    use std::io::Write as _;
    let mut child = Command::new("docker")
        .args(["exec", "-i", "kerno-oracle", "sqlplus", "-S"])
        .args(options)
        .arg("/nolog")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("docker");
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(format!("{text}\nEXIT\n").as_bytes())
        .unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The review of D-177: each form of a client command the review named
/// (glued to its argument, abbreviated, after tabs, continued with `-`)
/// is run by the real sqlplus, and Kerno's check finds it; `SET DEF"ON"`
/// turns substitution on in sqlplus and Kerno refuses it. Mutations: as
/// the unit test `glued_and_continued_commands_are_read_as_sqlplus_reads_them`.
#[test]
fn every_command_sqlplus_runs_is_found() {
    if !testing::available(ORA) || !container_exec() {
        return;
    }
    const RAN: &str = "KERNO-RAN";
    const FILE: &str = "/tmp/kerno_test_at.sql";
    in_container(&["sh", "-c", &format!("echo 'PROMPT {RAN}' > {FILE}")]);
    let cases = [
        format!("HO/bin/echo {RAN}"),
        format!("ho\"echo\" {RAN}"),
        format!("!echo {RAN}"),
        format!("\t \tHOST echo {RAN}"),
        format!("HO -\necho {RAN}"),
        format!("PROMPT a -\nSELECT\nHOST echo {RAN}"),
        format!("@{FILE}"),
        format!("@\"{FILE}\""),
        format!("@@{FILE}"),
        format!("STA{FILE}"),
        // What follows a comment's end, and a comment a continued line
        // only seems to open (the review of 3fac8fb).
        format!("/* a\n*/ HOST echo {RAN}"),
        format!("/*x*/HOST echo {RAN}"),
        format!("PROMPT a -\n/* x\nHOST echo {RAN}\n*/"),
        format!("select 1\n/* x;\nHOST echo {RAN}\n*/\nfrom dual;"),
    ];
    for case in &cases {
        let printed = sqlplus_prints(case);
        assert!(
            printed.contains(RAN),
            "sqlplus did not run {case:?}: {printed}"
        );
        assert!(examined(case, false).command.is_some(), "{case:?}");
    }
    in_container(&["rm", "-f", FILE]);
    // D-185: a line sqlplus ignores leaves it at the command level, where
    // the statement it would have opened hides the next line from a scan
    // that reads it; refused.
    let long = format!("SELECT '{}' FROM dual\nPROMPT {RAN}\n;", "a".repeat(5000));
    let printed = sqlplus_prints(&long);
    assert!(
        printed.contains("SP2-0027") && printed.contains(RAN),
        "{printed}"
    );
    assert!(examined(&long, false).never.is_some());
    // The limit is the line as written: one that substitution makes
    // longer is read whole, a statement's and a block's text kept in the
    // buffer (substituted when it runs: SP2-0341 then, the statement not
    // run), so the scan's reading of where statements end still holds.
    let grown = format!(
        "SET DEFINE ON\nDEFINE v = '{}'\nSELECT '{}&v' FROM dual\nPROMPT {RAN}-SQL\n;\nBEGIN \
         NULL; -- {}&v\nPROMPT {RAN}-BLOCK\n/",
        "x".repeat(300),
        "a".repeat(4900),
        "c".repeat(4900)
    );
    let printed = sqlplus_prints(&grown);
    assert!(
        !printed.contains("SP2-0027") && !printed.contains(RAN),
        "{printed}"
    );
    // D-185: PING reaches any host from this computer, OERR reads its
    // files; restricted mode refuses both, so the scan lists them.
    let reached = sqlplus_prints("PING localhost:1521/FREEPDB1");
    assert!(reached.contains("Attempting to contact"), "{reached}");
    for command in ["PING localhost:1521/FREEPDB1", "OERR ORA 942"] {
        let restricted = sqlplus_prints_with(&["-R", "3"], command);
        assert!(restricted.contains("SP2-0738"), "{command}: {restricted}");
        assert!(examined(command, false).command.is_some(), "{command}");
    }
    let asks = sqlplus_prints("SET DEF\"ON\"\nPROMPT &kerno_x\nPROMPT after");
    assert!(asks.contains("Enter value for kerno_x"), "{asks}");
    assert!(examined("SET DEF\"ON\"\n", false).never.is_some());
}

/// Tools ▸ Analyze on Oracle gathers statistics (`DBMS_STATS`): on a
/// table the user may analyze, the table's row count is in the catalog
/// after; on another user's table without `ANALYZE ANY`, the server's
/// refusal comes back as the error the user is shown. Mutation: the
/// schema and the table given in the other order (the server finds no
/// such table).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn analyze_gathers_statistics_or_says_why_not() {
    use kerno_core::maintenance::Maintenance;
    use kerno_core::schema::{ObjectRef, RelationKind, TableRef};
    if !ready() {
        return;
    }
    let _scratch = Scratch::new(
        &["DROP TABLE kerno_test.kerno_test_stats PURGE"],
        &[
            "CREATE TABLE kerno_test.kerno_test_stats AS SELECT LEVEL AS id FROM dual CONNECT BY \
           LEVEL <= 10",
        ],
    );
    let table = |schema: &str, name: &str| {
        ObjectRef::Relation(
            TableRef {
                schema: schema.into(),
                name: name.into(),
            },
            RelationKind::Table,
        )
    };
    let system = open_as("system").await;
    let statement = system
        .dialect()
        .maintenance_sql(
            &Maintenance::Analyze,
            &table("KERNO_TEST", "KERNO_TEST_STATS"),
        )
        .unwrap();
    assert_eq!(
        statement.sql,
        "CALL SYS.DBMS_STATS.GATHER_TABLE_STATS('KERNO_TEST', 'KERNO_TEST_STATS')"
    );
    kerno_core::exec::collect(system.clone(), statement.sql)
        .await
        .unwrap();
    system.close().await;
    assert_eq!(
        seen(
            "SELECT TO_CHAR(num_rows) FROM dba_tables WHERE owner = 'KERNO_TEST' AND table_name \
             = 'KERNO_TEST_STATS'"
        )
        .as_deref(),
        Some("10")
    );

    // The fixture's user on SHOP's table: refused by the server, said.
    let session = open().await;
    let statement = session
        .dialect()
        .maintenance_sql(&Maintenance::Analyze, &table("SHOP", "ORDERS"))
        .unwrap();
    let error = kerno_core::exec::collect(session.clone(), statement.sql)
        .await
        .unwrap_err()
        .to_string();
    session.close().await;
    assert!(error.contains("ORA-20000"), "{error}");
    assert!(error.contains("insufficient privileges"), "{error}");
}
