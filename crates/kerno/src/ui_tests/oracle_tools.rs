//! Oracle's tools in the app (K89, D-177): Execute script through sqlplus,
//! Data Pump on the server, and their refusals.
//!
//! sqlplus is the container's own, reached through a wrapper written into a
//! temporary folder and added as a local client (`docker exec -i
//! kerno-oracle sqlplus`): it maps the port of the descriptor Kerno writes
//! on sqlplus's input to the container's own, and nothing else. Scratch
//! objects only: users `KERNO_TEST_*` and the directory `KERNO_TEST_DIR`,
//! dropped when the test ends, also when it fails.

use std::process::Command;

use kerno_core::tools::ClientFamily;
use kerno_core::tools::oracle::TableExists;

use super::oracle::{SystemScratch, as_system, as_user, connected_with, scratch_user};
use super::*;
use crate::backup_dialog::Mode;
use crate::data_pump_dialog::{self, DataPumpDialog, PumpMode};

const ORA: Engine = Engine::Oracle;
const USER: &str = "KERNO_TEST_UIDP";
/// The script test's own user (the tests run side by side).
const SCRIPT_USER: &str = "KERNO_TEST_UISP";
const DIR: &str = "KERNO_TEST_DIR";
const FOLDER: &str = "/tmp/kerno_test_dp_ui";

/// Whether `docker exec` reaches the container's sqlplus; `SKIPPED` when
/// it does not.
fn container_exec() -> bool {
    if !super::tool_wizards::fake_tools_run() {
        return false;
    }
    let reached = Command::new("docker")
        .args(["exec", "kerno-oracle", "sh", "-c", "command -v sqlplus"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !reached {
        eprintln!("SKIPPED: docker exec does not reach sqlplus in kerno-oracle");
    }
    reached
}

fn in_container(args: &[&str]) -> bool {
    Command::new("docker")
        .args(["exec", "kerno-oracle"])
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

/// The wrapper `sqlplus` in `dir` (see the module's documentation).
fn wrapper(dir: &Path) {
    let port = testing::params(ORA).port;
    let path = dir.join("sqlplus");
    std::fs::write(
        &path,
        format!(
            "#!/usr/bin/perl\n\
             # Kerno's test wrapper: the container's sqlplus, its listener mapped.\n\
             pipe(my $r, my $w) or die;\n\
             my $sqlplus = fork // die;\n\
             if (!$sqlplus) {{ close $w; open(STDIN, '<&', $r) or die; \
             exec 'docker', 'exec', '-i', '-e', 'NLS_LANG', 'kerno-oracle', 'sqlplus', @ARGV; \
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
}

/// The scratch user `name` with a table of three rows.
fn scratch_owner(name: &str) -> SystemScratch {
    scratch_user(
        name,
        &[
            "GRANT CREATE TABLE TO {user}",
            "ALTER USER {user} DEFAULT TABLESPACE users QUOTA UNLIMITED ON users",
            "CREATE TABLE {user}.t AS SELECT LEVEL AS id FROM dual CONNECT BY LEVEL <= 3",
        ],
    )
}

/// The directory object on an empty folder of the container, the scratch
/// user allowed to read and write it; the folder goes with it.
struct Directory {
    _scratch: SystemScratch,
}

impl Directory {
    fn new() -> Self {
        assert!(in_container(&[
            "sh",
            "-c",
            &format!("rm -rf {FOLDER} && mkdir -p {FOLDER} && chmod 777 {FOLDER}"),
        ]));
        Self {
            _scratch: SystemScratch::new(
                &[&format!("DROP DIRECTORY {DIR}")],
                &[
                    &format!("CREATE OR REPLACE DIRECTORY {DIR} AS '{FOLDER}'"),
                    &format!("GRANT READ, WRITE ON DIRECTORY {DIR} TO {USER}"),
                ],
            ),
        }
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        in_container(&["rm", "-rf", FOLDER]);
    }
}

impl Fixture {
    fn pump_dialog(
        &self,
        cx: &mut TestAppContext,
        mode: PumpMode,
    ) -> Option<Entity<DataPumpDialog>> {
        let target = self.target(cx, None);
        let connections = self.connections.clone();
        self.step(cx, move |window, cx| {
            data_pump_dialog::open(connections, target, mode, Vec::new(), window, cx)
        })
    }

    /// Starts, confirms, and waits for the end: `(success, text, what the
    /// confirmation said)`.
    fn run_pump(
        &self,
        cx: &mut TestAppContext,
        dialog: &Entity<DataPumpDialog>,
    ) -> (bool, String, String) {
        self.click(cx, "data-pump-start");
        self.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
        let confirmation = painted(self, cx);
        self.click(cx, "sql-confirm");
        // D-185: not closed while its job runs on the server (Escape, the
        // backdrop and the close button all ask `may_close`).
        let closes = |app: &Self, cx: &mut TestAppContext| {
            let dialog = dialog.clone();
            app.step(cx, move |window, cx| {
                dialog.update(cx, |dialog, cx| dialog.may_close(window, cx))
            })
        };
        assert!(!closes(self, cx), "closed while the job runs");
        // A Data Pump job takes longer than `wait_until`'s 30 s on a busy
        // server (seen: the same test passed alone, timed out beside others).
        let deadline = std::time::Instant::now() + Duration::from_secs(240);
        let finished = loop {
            cx.run_until_parked();
            if let Some(finished) = cx.update(|cx| dialog.read(cx).finished()) {
                break finished;
            }
            let log = cx.update(|cx| dialog.read(cx).log_lines());
            assert!(
                std::time::Instant::now() < deadline,
                "the job did not finish in 4 minutes; its log: {log:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(closes(self, cx));
        (finished.0, finished.1, confirmation)
    }

    fn fill_pump(&self, cx: &mut TestAppContext, dialog: &Entity<DataPumpDialog>, file: &str) {
        let dialog = dialog.clone();
        let file = file.to_string();
        self.step(cx, move |window, cx| {
            dialog.update(cx, |dialog, cx| {
                dialog.fill(USER, "", &file, DIR, window, cx)
            })
        });
    }
}

/// Data Pump from the dialog: it says first that the server writes the
/// file on its own disk, lists the directories the user may use, shows the
/// block, asks, runs, and is saved as a task; the import back with
/// "replace" puts the rows back. Mutations: the "own disk" sentence left
/// out, the directories never read, the confirmation skipped (no
/// `sql-preview`), the import's `TABLE_EXISTS_ACTION` left out of the block
/// (the import skips the table: 0 rows), `may_close` always true (D-185:
/// the dialog closed while its job runs on).
#[gpui_kit::test]
fn data_pump_exports_and_imports_from_the_dialog(cx: &mut TestAppContext) {
    if !testing::available(ORA) || !container_exec() {
        return;
    }
    let _owner = scratch_owner(USER);
    let _directory = Directory::new();
    let (config, secrets) = as_user(USER, "kerno_test_pw");
    let app = connected_with(cx, config, secrets);

    let export = app
        .pump_dialog(cx, PumpMode::Export)
        .expect("the export dialog");
    assert!(app.has(cx, "data-pump-where"));
    // The sentence first: where the file is.
    let said = cx.update(|cx| export.read(cx).where_text());
    assert!(
        said.contains("on its own disk") && said.contains("not on this computer"),
        "{said}"
    );
    app.wait_until(cx, "the directories", |_, cx| {
        cx.update(|cx| export.read(cx).directories().is_some())
    });
    let directories = cx
        .update(|cx| export.read(cx).directories().cloned())
        .unwrap()
        .unwrap();
    let ours = directories
        .iter()
        .find(|directory| directory.name == DIR)
        .expect("the scratch directory listed");
    assert!(ours.read && ours.write && ours.path == FOLDER, "{ours:?}");
    app.fill_pump(cx, &export, "ui.dmp");
    let statement = cx.update(|cx| export.read(cx).statement(cx)).unwrap();
    for part in [
        "OPEN(operation => 'EXPORT', job_mode => 'SCHEMA'",
        &format!("ADD_FILE(h, 'ui.dmp', '{DIR}'"),
        &format!("'SCHEMA_LIST', '''{USER}'''"),
    ] {
        assert!(statement.contains(part), "{part}\n{statement}");
    }
    let (success, text, confirmation) = app.run_pump(cx, &export);
    assert!(success, "{text}");
    // D-187: the log named before the run.
    assert!(
        confirmation.contains(&format!(
            "The job writes its log, ui.log, in the directory {DIR}."
        )),
        "{confirmation}"
    );
    let log = cx.update(|cx| export.read(cx).log_lines());
    assert!(
        log.iter()
            .any(|line| line.contains("successfully completed")),
        "{log:#?}"
    );
    assert!(in_container(&["test", "-s", &format!("{FOLDER}/ui.dmp")]));
    app.click(cx, "data-pump-save-as-task");
    app.click(cx, "task-name-ok");
    app.wait_until(cx, "the task", |_, cx| {
        cx.update(|cx| export.read(cx).saved_task().is_some_and(|task| task.id > 0))
    });
    let task = cx
        .update(|cx| export.read(cx).saved_task().cloned())
        .unwrap();
    let kerno_core::tools::TaskSettings::DataPumpExport(options) = &task.settings else {
        panic!("{task:?}")
    };
    assert_eq!(
        (
            options.schema.as_str(),
            options.directory.as_str(),
            options.file.as_str()
        ),
        (USER, DIR, "ui.dmp")
    );
    app.click(cx, "data-pump-close");

    // The rows gone, then the file imported back over the table.
    as_system(&format!("TRUNCATE TABLE {USER}.t")).unwrap();
    let import = app
        .pump_dialog(cx, PumpMode::Import)
        .expect("the import dialog");
    let said = cx.update(|cx| import.read(cx).where_text());
    assert!(
        said.contains("a file on this computer cannot be imported"),
        "{said}"
    );
    app.fill_pump(cx, &import, "ui.dmp");
    cx.update(|cx| {
        import.update(cx, |dialog, cx| {
            dialog.choose(|dialog| dialog.set_table_exists(TableExists::Replace), cx)
        })
    });
    let statement = cx.update(|cx| import.read(cx).statement(cx)).unwrap();
    assert!(
        statement.contains("'TABLE_EXISTS_ACTION', 'REPLACE'"),
        "{statement}"
    );
    assert!(
        super::shortcuts::text_of(&app, cx, "data-pump-log-name").contains("ui-import.log"),
        "the import's own log, named under its file"
    );
    let (success, text, confirmation) = app.run_pump(cx, &import);
    assert!(success, "{text}");
    // D-187: its own log, never the export's; the rows it replaces said.
    for said in [
        "The job writes its log, ui-import.log,",
        "The rows those tables hold now are lost.",
    ] {
        assert!(confirmation.contains(said), "{said}\n{confirmation}");
    }
    assert!(!confirmation.contains("ui.log"), "{confirmation}");
    // The export's log is the export's still.
    assert!(in_container(&[
        "grep",
        "-q",
        "KERNO_EXP_",
        &format!("{FOLDER}/ui.log")
    ]));
    assert!(in_container(&[
        "grep",
        "-q",
        "KERNO_IMP_",
        &format!("{FOLDER}/ui-import.log")
    ]));
    assert_eq!(
        as_system(&format!("SELECT TO_CHAR(COUNT(*)) FROM {USER}.t")).unwrap(),
        "3"
    );
}

/// Data Pump writes a file and a job table, or a schema: a read-only
/// connection opens neither dialog. Mutation: the read-only check left out.
#[gpui_kit::test]
fn a_read_only_connection_opens_no_data_pump(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let (config, secrets) = as_user("kerno", testing::DB_PASSWORD);
    let app = connected_with(cx, config, secrets);
    // Writable, it opens: a refusal below is the read-only one.
    assert!(app.pump_dialog(cx, PumpMode::Export).is_some());
    app.step(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.close_dialog(cx);
    });
    let id = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    cx.update(|cx| {
        app.connections
            .update(cx, |manager, cx| manager.set_read_only(&id, true, cx))
    });
    app.wait_until(cx, "connected read-only", |app, cx| {
        cx.update(|cx| {
            let manager = app.connections.read(cx);
            manager.get(&id).is_some_and(|saved| saved.config.read_only)
                && matches!(
                    manager.status(&id),
                    crate::connections::manager::Status::Connected { .. }
                )
        })
    });
    for mode in [PumpMode::Export, PumpMode::Import] {
        assert!(app.pump_dialog(cx, mode).is_none(), "{mode:?}");
    }
}

/// Execute script on Oracle: the wizard finds the sqlplus added as a local
/// client, shows its command (the login on its input, never on the command
/// line), runs the file after the confirmation, and refuses before anything
/// a file holding a client command. Mutations: the scan not read (the
/// `HO/bin/echo` file reaches "ready"), the closing `EXIT SUCCESS COMMIT`
/// left out (the row is not there: sqlplus's own EXITCOMMIT is turned off).
#[gpui_kit::test]
fn oracle_s_script_runs_in_sqlplus(cx: &mut TestAppContext) {
    if !testing::available(ORA) || !container_exec() {
        return;
    }
    let _owner = scratch_owner(SCRIPT_USER);
    let (config, secrets) = as_user(SCRIPT_USER, "kerno_test_pw");
    let app = connected_with(cx, config, secrets);
    let dir = tempfile::tempdir().unwrap();
    let client = std::fs::canonicalize(dir.path()).unwrap();
    wrapper(&client);
    app.use_client(cx, ClientFamily::Oracle, &client);
    let script = client.join("fix.sql");
    std::fs::write(
        &script,
        "INSERT INTO t VALUES (4);\nUPDATE t SET id = id;\n",
    )
    .unwrap();

    let database = testing::ORACLE_SERVICE;
    let dialog = app
        .wizard(cx, database, Mode::ExecuteScript)
        .expect("the script wizard");
    app.wait_backup(cx, &dialog, &["choose a file"]);
    app.tap(cx, "restore-choose-file");
    app.answer_open_prompt(cx, &script);
    let state = app.wait_backup(cx, &dialog, &["ready", "no tool", "file", "not ready"]);
    // The login goes on sqlplus's input; `-R 3` keeps the client's own
    // commands off.
    assert!(
        state.starts_with("ready: NLS_LANG=AMERICAN_AMERICA.AL32UTF8 ")
            && state.contains("/sqlplus -S -R 3 /nolog < ")
            && state.ends_with("(after Kerno's own lines)"),
        "{state}"
    );
    assert!(!state.contains("kerno_test_pw"), "{state}");
    // D-187 (found drawing the screens): the file's format names sqlplus,
    // not the mysql client.
    assert_eq!(
        cx.update(|cx| dialog.read(cx).notes().1).as_deref(),
        Some("SQL script, run by sqlplus")
    );
    app.tap(cx, "restore-start");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
    app.tap(cx, "sql-confirm");
    let state = app.wait_backup(cx, &dialog, &["done", "failed"]);
    assert!(
        state.starts_with("done: sqlplus finished (exit status 0)."),
        "{state}"
    );
    assert_eq!(
        as_system(&format!("SELECT TO_CHAR(COUNT(*)) FROM {SCRIPT_USER}.t")).unwrap(),
        "4"
    );

    app.step(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.close_dialog(cx);
    });
    let host = client.join("host.sql");
    std::fs::write(&host, "HO/bin/echo x\n").unwrap();
    let dialog = app
        .wizard(cx, database, Mode::ExecuteScript)
        .expect("the script wizard");
    app.wait_backup(cx, &dialog, &["choose a file"]);
    app.tap(cx, "restore-choose-file");
    app.answer_open_prompt(cx, &host);
    let state = app.wait_backup(cx, &dialog, &["ready", "file", "not ready", "refused"]);
    assert_eq!(state, "refused: line 1: HO/bin/echo x");
}

/// Every text the window paints, one per line.
fn painted(app: &Fixture, cx: &mut TestAppContext) -> String {
    app.step(cx, |window, _| {
        gpui_kit::base::test_support::texts(window)
            .iter()
            .map(|text| text.text().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

// D-187: a job's dialog dropped, or Kerno quit, while the job runs ----------

/// The user of these tests, its directory and folder: their own, the other
/// tests run beside them.
const LONG_USER: &str = "KERNO_TEST_G_UI";
const LONG_DIR: &str = "KERNO_TEST_G_UIDIR";
const LONG_FOLDER: &str = "/tmp/kerno_test_g_ui";

/// A user that may export the fixture's ANALYTICS (a job long enough to be
/// caught running) into a directory of its own; one such test at a time.
struct LongJob {
    _user: SystemScratch,
    _directory: SystemScratch,
    _turn: std::sync::MutexGuard<'static, ()>,
}

impl LongJob {
    fn new() -> Self {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let turn = ONE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(in_container(&[
            "sh",
            "-c",
            &format!("rm -rf {LONG_FOLDER} && mkdir -p {LONG_FOLDER} && chmod 777 {LONG_FOLDER}"),
        ]));
        let user = scratch_user(
            LONG_USER,
            &[
                "GRANT CREATE TABLE, DATAPUMP_EXP_FULL_DATABASE TO {user}",
                "ALTER USER {user} DEFAULT TABLESPACE users QUOTA UNLIMITED ON users",
            ],
        );
        let directory = SystemScratch::new(
            &[&format!("DROP DIRECTORY {LONG_DIR}")],
            &[
                &format!("CREATE OR REPLACE DIRECTORY {LONG_DIR} AS '{LONG_FOLDER}'"),
                &format!("GRANT READ, WRITE ON DIRECTORY {LONG_DIR} TO {LONG_USER}"),
            ],
        );
        Self {
            _user: user,
            _directory: directory,
            _turn: turn,
        }
    }
}

impl Drop for LongJob {
    fn drop(&mut self) {
        in_container(&["rm", "-rf", LONG_FOLDER]);
    }
}

/// Stops the job `0` on the server when dropped, if it still runs: a test
/// that leaves it running (Keep it running and quit), or fails, leaves
/// nothing behind.
struct StopJob(String);

impl Drop for StopJob {
    fn drop(&mut self) {
        let _ = as_system(&format!(
            "DECLARE h NUMBER; BEGIN h := DBMS_DATAPUMP.ATTACH('{}', '{LONG_USER}'); \
             DBMS_DATAPUMP.STOP_JOB(h, 1, 0); END;",
            self.0
        ));
        for _ in 0..300 {
            if job_state(&self.0).is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("the job {} was still on the server", self.0);
    }
}

/// The state of the scratch user's job `job` on the server; empty once it
/// is gone.
fn job_state(job: &str) -> String {
    as_system(&format!(
        "SELECT state FROM dba_datapump_jobs WHERE owner_name = '{LONG_USER}' AND job_name = \
         '{job}'"
    ))
    .unwrap()
}

/// Whether the job's master table is in the user's schema.
fn master_table(job: &str) -> bool {
    as_system(&format!(
        "SELECT TO_CHAR(COUNT(*)) FROM dba_tables WHERE owner = '{LONG_USER}' AND table_name = \
         '{job}'"
    ))
    .unwrap()
        != "0"
}

/// Lets the app run (its timers too) until `done`, at most `bound`.
fn poll(
    cx: &mut TestAppContext,
    what: &str,
    bound: Duration,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = std::time::Instant::now() + bound;
    loop {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
        if done(cx) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: not within {bound:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The job's end: gone from the server with its master table, its log
/// saying it did not complete (a job that ran to its end says
/// "successfully completed": stopped is not that).
fn stopped(cx: &mut TestAppContext, job: &str) {
    poll(cx, "the job gone", Duration::from_secs(60), |_| {
        job_state(job).is_empty() && !master_table(job)
    });
    assert!(in_container(&[
        "test",
        "-s",
        &format!("{LONG_FOLDER}/long.log")
    ]));
    assert!(
        !in_container(&[
            "grep",
            "-q",
            "successfully completed",
            &format!("{LONG_FOLDER}/long.log")
        ]),
        "the job ran to its end"
    );
}

impl Fixture {
    /// Connected as the scratch user, the export of ANALYTICS started and
    /// its job running on the server: `(dialog, job)`.
    fn long_export(&self, cx: &mut TestAppContext) -> (Entity<DataPumpDialog>, StopJob) {
        let dialog = self
            .pump_dialog(cx, PumpMode::Export)
            .expect("the export dialog");
        let filled = dialog.clone();
        self.step(cx, move |window, cx| {
            filled.update(cx, |dialog, cx| {
                dialog.fill("ANALYTICS", "", "long.dmp", LONG_DIR, window, cx)
            })
        });
        self.click(cx, "data-pump-start");
        self.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
        self.click(cx, "sql-confirm");
        let job = cx.update(|cx| dialog.read(cx).job());
        let guard = StopJob(job.clone());
        poll(cx, "the job running", Duration::from_secs(120), |_| {
            job_state(&job) == "EXECUTING"
        });
        (dialog, guard)
    }
}

/// D-187: the dialog of a running job goes (its window closed, the app
/// gone): the job is stopped on the server, its master table dropped, within
/// a minute. Mutation: `Drop` sets no cancel (the export runs to its end).
#[gpui_kit::test]
fn a_data_pump_dialog_dropped_mid_job_stops_the_job(cx: &mut TestAppContext) {
    if !testing::available(ORA) || !container_exec() {
        return;
    }
    let _long = LongJob::new();
    let (config, secrets) = as_user(LONG_USER, "kerno_test_pw");
    let app = connected_with(cx, config, secrets);
    let (dialog, job) = app.long_export(cx);
    let gone = dialog.downgrade();
    drop(dialog);
    app.step(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.close_all_dialogs(cx)
    });
    poll(cx, "the dialog dropped", Duration::from_secs(10), |_| {
        gone.upgrade().is_none()
    });
    stopped(cx, &job.0);
}

/// D-187: Quit while a Data Pump job runs asks first, through the app-wide
/// handler (the menu bar and Cmd+Q): Cancel keeps Kerno and the job; "Stop
/// it and quit" stops the job on the server and quits once it ended.
/// Mutations: the check left out of `Workspace::quit` (no question, Kerno
/// quits at once), the stop left out of "Stop it and quit" (the export runs
/// to its end).
#[gpui_kit::test]
fn quitting_while_a_data_pump_job_runs_asks_first(cx: &mut TestAppContext) {
    if !testing::available(ORA) || !container_exec() {
        return;
    }
    let _long = LongJob::new();
    let (config, secrets) = as_user(LONG_USER, "kerno_test_pw");
    let app = connected_with(cx, config, secrets);
    let (window, workspace) = (app.window.into(), app.workspace.downgrade());
    cx.update(|cx| crate::workspace::handle_quit(window, workspace, cx));
    let (_dialog, job) = app.long_export(cx);
    let quit_requested =
        |cx: &mut TestAppContext| cx.update(|cx| app.workspace.read(cx).quit_requested());

    app.dispatch(cx, actions::Quit);
    assert!(app.has(cx, "pump-quit-question"));
    let question = painted(&app, cx);
    assert!(
        question.contains(&format!(
            "A Data Pump job is running on the server: {}",
            job.0
        )),
        "{question}"
    );
    app.click(cx, "pump-quit-cancel");
    assert!(!app.has(cx, "pump-quit-question"));
    assert!(!quit_requested(cx));
    assert_eq!(job_state(&job.0), "EXECUTING");

    app.dispatch(cx, actions::Quit);
    app.click(cx, "pump-quit-stop");
    poll(cx, "the quit", Duration::from_secs(60), |cx| {
        quit_requested(cx)
    });
    stopped(cx, &job.0);
}

/// D-187: "Keep it running and quit" quits and leaves the job to the
/// server: its dialog gone and every session of Kerno's ended (killed by
/// `sid,serial#`, as the end of the process would), the job still runs.
/// Mutation: `Drop` ignores the choice (the job is stopped).
#[gpui_kit::test]
fn keep_it_running_and_quit_leaves_the_job_to_the_server(cx: &mut TestAppContext) {
    if !testing::available(ORA) || !container_exec() {
        return;
    }
    let _long = LongJob::new();
    let (config, secrets) = as_user(LONG_USER, "kerno_test_pw");
    let app = connected_with(cx, config, secrets);
    let (window, workspace) = (app.window.into(), app.workspace.downgrade());
    cx.update(|cx| crate::workspace::handle_quit(window, workspace, cx));
    let (dialog, job) = app.long_export(cx);
    let gone = dialog.downgrade();
    drop(dialog);

    app.dispatch(cx, actions::Quit);
    app.click(cx, "pump-quit-keep");
    assert!(cx.update(|cx| app.workspace.read(cx).quit_requested()));
    app.step(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.close_all_dialogs(cx)
    });
    poll(cx, "the dialog dropped", Duration::from_secs(10), |_| {
        gone.upgrade().is_none()
    });
    // Its run, which reads the job once a second and stops it once told,
    // was not told: the job runs on while Kerno's sessions are still there.
    // The app runs on meanwhile: GPUI drops a released entity at its next
    // turn, not when the last handle goes.
    let waited = std::time::Instant::now();
    poll(cx, "five seconds", Duration::from_secs(10), |_| {
        waited.elapsed() > Duration::from_secs(5)
    });
    assert_eq!(
        job_state(&job.0),
        "EXECUTING",
        "the dialog's drop stopped it"
    );
    // Kerno's own sessions end (not the job's processes, `oracle@…`): none
    // runs anything any more (a killed one stays listed, `KILLED`, until its
    // client reads the error; the app opens new idle ones).
    as_system(&format!(
        "BEGIN FOR s IN (SELECT sid, serial# AS serial FROM v$session WHERE username = \
         '{LONG_USER}' AND program NOT LIKE 'oracle@%') LOOP BEGIN EXECUTE IMMEDIATE \
         'ALTER SYSTEM KILL SESSION ''' || s.sid || ',' || s.serial || ''' IMMEDIATE'; \
         EXCEPTION WHEN OTHERS THEN NULL; END; END LOOP; END;"
    ))
    .unwrap();
    poll(cx, "Kerno's sessions gone", Duration::from_secs(30), |_| {
        as_system(&format!(
            "SELECT TO_CHAR(COUNT(*)) FROM v$session WHERE username = '{LONG_USER}' AND \
             program NOT LIKE 'oracle@%' AND status = 'ACTIVE'"
        ))
        .unwrap()
            == "0"
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(job_state(&job.0), "EXECUTING", "the job runs on");
}

/// D-187 (found drawing the screens): the confirmation of a Data Pump run
/// on a production connection names the connection by its name, not by its
/// id. Nothing runs: the confirmation is cancelled. Mutation: the id passed
/// as the confirmation's connection.
#[gpui_kit::test]
fn a_data_pump_confirmation_names_its_connection(cx: &mut TestAppContext) {
    if !testing::available(ORA) {
        return;
    }
    let config = kerno_core::config::ConnectionConfig {
        name: "Shop on Oracle".into(),
        environment: kerno_core::environment::PRODUCTION.into(),
        ..testing::config(ORA)
    };
    let secrets = kerno_core::config::Secrets {
        password: Some(kerno_core::config::Secret::new(testing::DB_PASSWORD)),
        ..Default::default()
    };
    let app = connected_with(cx, config, secrets);
    let id = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let dialog = app
        .pump_dialog(cx, PumpMode::Export)
        .expect("the export dialog");
    app.step(cx, move |window, cx| {
        dialog.update(cx, |dialog, cx| {
            dialog.fill("SHOP", "", "never.dmp", "KERNO_TEST_G_NONE", window, cx)
        })
    });
    app.click(cx, "data-pump-start");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
    assert!(app.shows_label(cx, "Production · Shop on Oracle"));
    assert!(!app.shows_label(cx, &format!("Production · {id}")));
    app.click(cx, "sql-cancel");
}
