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

    /// Starts, confirms, and waits for the end: `(success, text)`.
    fn run_pump(&self, cx: &mut TestAppContext, dialog: &Entity<DataPumpDialog>) -> (bool, String) {
        self.click(cx, "data-pump-start");
        self.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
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
        finished
    }

    fn fill_pump(&self, cx: &mut TestAppContext, dialog: &Entity<DataPumpDialog>, file: &str) {
        let dialog = dialog.clone();
        let file = file.to_string();
        self.step(cx, move |window, cx| {
            dialog.update(cx, |dialog, cx| dialog.fill(USER, "", &file, window, cx))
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
    let (success, text) = app.run_pump(cx, &export);
    assert!(success, "{text}");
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
    let (success, text) = app.run_pump(cx, &import);
    assert!(success, "{text}");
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
