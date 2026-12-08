//! SQL Server's tools in the app (K88 S5b, D-176): Execute script through
//! sqlcmd, the server's own backup and restore, and Tools ▸.
//!
//! sqlcmd is the ODBC one inside `kerno-mssql`, reached through a wrapper
//! written into a temporary folder and added as a local client: it maps the
//! host and port to the container's own and passes the password by the
//! name of its variable (`docker exec -e SQLCMDPASSWORD`). The wizard
//! detects it (`sqlcmd -?`), builds its command and runs it as it would a
//! real install.

use std::process::Command;

use kerno_core::tools::ClientFamily;

use super::tool_wizards::paints;
use super::*;
use crate::backup_dialog::Mode;
use crate::server_backup_dialog::{self, ServerBackupDialog, ServerMode};

const CONTAINER_SQLCMD: &str = "/opt/mssql-tools18/bin/sqlcmd";

/// Whether `docker exec` reaches the container's sqlcmd; prints `SKIPPED`
/// when it does not.
fn container_tools() -> bool {
    if !super::tool_wizards::fake_tools_run() {
        return false;
    }
    let reached = Command::new("docker")
        .args(["exec", "kerno-mssql", "test", "-x", CONTAINER_SQLCMD])
        .output()
        .is_ok_and(|output| output.status.success());
    if !reached {
        eprintln!("SKIPPED: docker exec does not reach {CONTAINER_SQLCMD} in kerno-mssql");
    }
    reached
}

/// The wrapper `sqlcmd` in `dir` (see the module's documentation).
fn wrapper(dir: &Path) {
    let path = dir.join("sqlcmd");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             # Kerno's test wrapper: the container's ODBC sqlcmd, its server mapped.\n\
             for arg do\n  shift\n  case \"$arg\" in tcp:*) arg=tcp:localhost,1433 ;; esac\n  \
             set -- \"$@\" \"$arg\"\ndone\n\
             exec docker exec -i -e SQLCMDPASSWORD kerno-mssql {CONTAINER_SQLCMD} \"$@\"\n"
        ),
    )
    .unwrap();
    kerno_core::private::restrict(&path, 0o755).unwrap();
}

fn in_container(args: &[&str]) {
    let status = Command::new("docker")
        .args(["exec", "kerno-mssql"])
        .args(args)
        .status()
        .expect("docker");
    assert!(status.success(), "{args:?}");
}

fn drop_database(name: &str) -> String {
    format!(
        "IF DB_ID(N'{name}') IS NOT NULL BEGIN ALTER DATABASE [{name}] SET SINGLE_USER WITH \
         ROLLBACK IMMEDIATE; DROP DATABASE [{name}]; END"
    )
}

const SCRIPT_DB: &str = "kerno_test_ui_sqlcmd";

/// Execute script on SQL Server: the wizard finds the sqlcmd added as a
/// local client, shows its command (the password as `•••`, `-X1 -b -I`),
/// runs the file after the confirmation, and refuses before anything a file
/// that would go on past a failed statement. Mutations: `script_tool` gives
/// no tool for SQL Server ("no tool: …"), the dialog's sqlcmd scan not read
/// (`:on error ignore` reaches "ready").
#[gpui_kit::test]
fn sql_server_s_script_runs_in_sqlcmd(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) || !container_tools() {
        return;
    }
    let _scratch = Scratch::new(
        Engine::SqlServer,
        &[&drop_database(SCRIPT_DB)],
        &[&format!("CREATE DATABASE [{SCRIPT_DB}]")],
    );
    let app = connected(cx, Engine::SqlServer);
    let dir = tempfile::tempdir().unwrap();
    let client = std::fs::canonicalize(dir.path()).unwrap();
    wrapper(&client);
    app.use_client(cx, ClientFamily::SqlServer, &client);
    let script = client.join("fix.sql");
    std::fs::write(
        &script,
        "CREATE TABLE dbo.done (id int, note nvarchar(10));\nGO\n\
         INSERT INTO dbo.done VALUES (1, N'été');\nGO\n",
    )
    .unwrap();

    let dialog = app
        .wizard(cx, SCRIPT_DB, Mode::ExecuteScript)
        .expect("the script wizard");
    app.wait_backup(cx, &dialog, &["choose a file"]);
    app.tap(cx, "restore-choose-file");
    app.answer_open_prompt(cx, &script);
    let state = app.wait_backup(cx, &dialog, &["ready", "no tool", "file", "not ready"]);
    assert!(state.starts_with("ready: SQLCMDPASSWORD=••• "), "{state}");
    assert!(
        state.contains(&format!("-X1 -b -I -d {SCRIPT_DB} -f 65001")),
        "{state}"
    );
    assert!(!state.contains(testing::DB_PASSWORD), "{state}");
    app.tap(cx, "restore-start");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
    app.tap(cx, "sql-confirm");
    let state = app.wait_backup(cx, &dialog, &["done", "failed"]);
    assert!(state.contains("finished (exit status 0)"), "{state}");
    assert_eq!(
        on_database(
            Engine::SqlServer,
            Some(SCRIPT_DB),
            "SELECT note FROM dbo.done"
        ),
        "été"
    );

    app.step(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.close_dialog(cx);
    });
    // A file that would go on past its errors: refused before the run.
    let ignoring = client.join("ignoring.sql");
    std::fs::write(
        &ignoring,
        ":on error ignore\nINSERT INTO dbo.done VALUES (2, N'x');\nGO\n",
    )
    .unwrap();
    let dialog = app
        .wizard(cx, SCRIPT_DB, Mode::ExecuteScript)
        .expect("the script wizard");
    app.wait_backup(cx, &dialog, &["choose a file"]);
    app.tap(cx, "restore-choose-file");
    app.answer_open_prompt(cx, &ignoring);
    let state = app.wait_backup(cx, &dialog, &["ready", "file", "not ready", "refused"]);
    assert!(
        state.starts_with("file: ") && state.contains("go on past a failed statement"),
        "{state}"
    );
    assert_eq!(
        on_database(
            Engine::SqlServer,
            Some(SCRIPT_DB),
            "SELECT COUNT(*) FROM dbo.done"
        ),
        "1"
    );
}

/// Every server backup writes a file on the server, the restore a database:
/// both dialogs refuse a read-only connection, copy only or not (review of
/// K88 S5b). Mutation: the refusal kept for the restore only.
#[gpui_kit::test]
fn a_read_only_connection_opens_no_server_backup(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    use crate::connections::manager::Status;
    let app = connected(cx, Engine::SqlServer);
    let id = cx.update(|cx| app.connections.read(cx).saved()[0].id.clone());
    let open = |app: &Fixture, cx: &mut TestAppContext, mode| {
        let target = app.target(cx, Some("kerno"));
        let connections = app.connections.clone();
        app.step(cx, move |window, cx| {
            server_backup_dialog::open(connections, target, mode, window, cx)
        })
    };
    // Writable, it opens: a refusal below is the read-only one.
    assert!(open(&app, cx, ServerMode::Backup).is_some());
    app.step(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.close_dialog(cx);
    });
    cx.update(|cx| {
        app.connections
            .update(cx, |manager, cx| manager.set_read_only(&id, true, cx))
    });
    app.wait_until(cx, "connected read-only", |app, cx| {
        cx.update(|cx| {
            let manager = app.connections.read(cx);
            manager.get(&id).is_some_and(|saved| saved.config.read_only)
                && matches!(manager.status(&id), Status::Connected { .. })
        })
    });
    for mode in [ServerMode::Backup, ServerMode::Restore] {
        assert!(open(&app, cx, mode).is_none(), "{mode:?}");
    }
}

const SERVER_FOLDER: &str = "/tmp/kerno_test_uibak";
const RESTORED_DB: &str = "kerno_test_ui_restored";
/// The database backed up: a small one of the test's own (the fixture's is
/// close to 1 GB).
const SOURCE_DB: &str = "kerno_test_ui_srvsrc";
/// Created behind an open restore dialog (D-186).
const LATE_DB: &str = "kerno_test_f_ui_late";

impl Fixture {
    fn server_dialog(
        &self,
        cx: &mut TestAppContext,
        database: &str,
        mode: ServerMode,
    ) -> Entity<ServerBackupDialog> {
        let target = self.target(cx, Some(database));
        let connections = self.connections.clone();
        self.step(cx, move |window, cx| {
            server_backup_dialog::open(connections, target, mode, window, cx)
        })
        .expect("the server's backup dialog")
    }

    fn server_statement(
        &self,
        cx: &mut TestAppContext,
        dialog: &Entity<ServerBackupDialog>,
    ) -> String {
        cx.update(|cx| dialog.read(cx).statement(cx))
            .unwrap_or_else(|why| why)
    }

    /// Starts, confirms, and waits for the end: `(success, text)`.
    fn run_on_server(
        &self,
        cx: &mut TestAppContext,
        dialog: &Entity<ServerBackupDialog>,
    ) -> (bool, String) {
        self.click(cx, "server-backup-start");
        self.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
        self.click(cx, "sql-confirm");
        self.wait_until(cx, "the server to finish", |_, cx| {
            cx.update(|cx| dialog.read(cx).finished()).is_some()
        });
        cx.update(|cx| dialog.read(cx).finished()).unwrap()
    }
}

/// The server's own backup and restore from the tree's Tools ▸: the dialog
/// says first that the file is on the server's disk, shows the statement,
/// asks, and runs; the restore reads the file's sets and moves its files
/// under the new name. Mutations: the "own disk" sentence left out, the
/// restore's moves left out (the server refuses: the files are the source
/// database's), Tools ▸ without the server's entries, the BACPAC sentence
/// not drawn (D-183).
#[gpui_kit::test]
fn sql_server_backs_up_and_restores_on_its_own_disk(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) || !container_tools() {
        return;
    }
    in_container(&["rm", "-rf", SERVER_FOLDER]);
    in_container(&["mkdir", "-p", SERVER_FOLDER]);
    let _scratch = Scratch::new(
        Engine::SqlServer,
        &[
            &drop_database(RESTORED_DB),
            &drop_database(SOURCE_DB),
            &drop_database(LATE_DB),
        ],
        &[&format!("CREATE DATABASE [{SOURCE_DB}]")],
    );
    on_database(
        Engine::SqlServer,
        Some(SOURCE_DB),
        "CREATE TABLE dbo.customers (id int PRIMARY KEY)",
    );
    let app = connected(cx, Engine::SqlServer);

    // Tools ▸ of the database.
    app.wait_until(cx, "the databases", |app, cx| {
        app.tree(cx).iter().any(|row| row.trim() == "kerno")
    });
    let row = app.tree_row(cx, &["kerno"]);
    let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
    let tools = cx.update(|cx| navigator.read(cx).tool_menu_at(row, cx));
    assert_eq!(
        tools[0],
        "Execute script…, Back up on the server…, Restore on the server…, Copy tables to \
         another connection…, Compare schemas…",
        "{tools:?}"
    );

    let path = format!("{SERVER_FOLDER}/ui.bak");
    let backup = app.server_dialog(cx, SOURCE_DB, ServerMode::Backup);
    assert!(app.has(cx, "server-backup-where"));
    assert!(paints(&app, cx, "on its own disk"));
    // D-183: where a BACPAC would be looked for, why there is none.
    assert!(paints(&app, cx, crate::server_backup_dialog::NO_BACPAC));
    app.wait_until(cx, "the server's backup folder", |app, cx| {
        app.server_statement(cx, &backup)
            .contains(&format!("/var/opt/mssql/data/{SOURCE_DB}-"))
    });
    app.click(cx, "server-backup-path");
    app.press(cx, &["secondary-a", "backspace"]);
    app.type_text(cx, &path);
    assert_eq!(
        app.server_statement(cx, &backup),
        format!(
            "BACKUP DATABASE [{SOURCE_DB}] TO DISK = N'{path}' WITH COPY_ONLY, NO_COMPRESSION, \
             CHECKSUM, NOINIT, STATS = 5"
        )
    );
    let (success, text) = app.run_on_server(cx, &backup);
    assert!(success, "{text}");
    // Saved as a task: the server's own kind, the path it ran with.
    app.click(cx, "server-backup-save-as-task");
    app.click(cx, "task-name-ok");
    app.wait_until(cx, "the task", |_, cx| {
        cx.update(|cx| backup.read(cx).saved_task().is_some_and(|task| task.id > 0))
    });
    let task = cx
        .update(|cx| backup.read(cx).saved_task().cloned())
        .unwrap();
    let kerno_core::tools::TaskSettings::ServerBackup(options) = &task.settings else {
        panic!("{task:?}")
    };
    assert_eq!(
        (options.database.as_str(), options.path.as_str()),
        (SOURCE_DB, path.as_str())
    );
    app.click(cx, "server-backup-close");

    let restore = app.server_dialog(cx, SOURCE_DB, ServerMode::Restore);
    assert!(app.has(cx, "server-backup-where"));
    assert!(paints(&app, cx, "reads the backup from its own disk"));
    app.click(cx, "server-backup-path");
    app.type_text(cx, &path);
    app.click(cx, "server-restore-target");
    app.press(cx, &["secondary-a", "backspace"]);
    app.type_text(cx, RESTORED_DB);
    app.click(cx, "server-restore-read");
    app.wait_until(cx, "the file's sets", |_, cx| {
        cx.update(|cx| restore.read(cx).plan().is_some())
    });
    let statement = app.server_statement(cx, &restore);
    assert!(
        statement.starts_with(&format!(
            "RESTORE DATABASE [{RESTORED_DB}] FROM DISK = N'{path}' WITH FILE = 1, MOVE"
        )) && statement.contains(&format!("{RESTORED_DB}.mdf"))
            && statement.contains(&format!("{RESTORED_DB}_log.ldf")),
        "{statement}"
    );
    let (success, text) = app.run_on_server(cx, &restore);
    assert!(success, "{text}");
    assert_eq!(
        on_server(
            Engine::SqlServer,
            &format!("SELECT COUNT(*) FROM [{RESTORED_DB}].sys.tables WHERE name = N'customers'")
        ),
        "1"
    );
    app.click(cx, "server-backup-close");

    // D-186: whether the database exists is read again at the confirmation.
    // "Replace" ticked over the copy, then the copy dropped behind the
    // dialog: the statement asked and sent has no REPLACE and makes a new
    // database. Mutation: Start asking without reading again (REPLACE shown).
    let restore_into = |app: &Fixture, cx: &mut TestAppContext, database: &str| {
        let dialog = app.server_dialog(cx, SOURCE_DB, ServerMode::Restore);
        app.click(cx, "server-backup-path");
        app.type_text(cx, &path);
        app.click(cx, "server-restore-target");
        app.press(cx, &["secondary-a", "backspace"]);
        app.type_text(cx, database);
        app.click(cx, "server-restore-read");
        app.wait_until(cx, "the file's sets", |_, cx| {
            cx.update(|cx| matches!(dialog.read(cx).plan(), Some(Ok(_))))
        });
        dialog
    };
    let again = restore_into(&app, cx, RESTORED_DB);
    app.click(cx, "server-restore-replace");
    assert!(app.server_statement(cx, &again).contains(", REPLACE,"));
    on_server(Engine::SqlServer, &drop_database(RESTORED_DB));
    app.click(cx, "server-backup-start");
    app.wait_until(cx, "the confirmation", |app, cx| app.has(cx, "sql-preview"));
    let shown: Vec<String> = app.step(cx, |window, _| {
        gpui_kit::base::test_support::texts(window)
            .into_iter()
            .map(|text| text.text().to_string())
            .filter(|text| text.starts_with("RESTORE DATABASE"))
            .collect()
    });
    assert!(
        !shown.is_empty() && shown.iter().all(|text| !text.contains("REPLACE")),
        "{shown:?}"
    );
    assert!(paints(&app, cx, "A new database"));
    app.click(cx, "sql-confirm");
    app.wait_until(cx, "the server to finish", |_, cx| {
        cx.update(|cx| again.read(cx).finished()).is_some()
    });
    let (success, text) = cx.update(|cx| again.read(cx).finished()).unwrap();
    assert!(success, "{text}");
    app.click(cx, "server-backup-close");

    // The other way: read as new, created behind the dialog: Start asks
    // nothing and says to tick "Replace". Mutation: the same.
    let late = restore_into(&app, cx, LATE_DB);
    assert!(!app.has(cx, "server-restore-replace"));
    on_server(Engine::SqlServer, &format!("CREATE DATABASE [{LATE_DB}]"));
    app.click(cx, "server-backup-start");
    app.wait_until(cx, "the database read again", |_, cx| {
        cx.update(|cx| matches!(late.read(cx).plan(), Some(Ok(plan)) if plan.exists))
    });
    assert!(!app.has(cx, "sql-preview"));
    assert!(
        app.server_statement(cx, &late)
            .contains("exists: tick “Replace the existing database”")
    );
    in_container(&["rm", "-rf", SERVER_FOLDER]);
}

/// D-186: a server backup writes a file on the server's disk, so on a
/// production connection even a copy-only one added to its file asks
/// twice; the dialog says the file grows with each backup added. Nothing
/// is run (the fixture's database is large). Mutation: the backup's
/// `writes` back to D-176's `!copy_only || replace_sets` (asked once).
/// The confirmation names the connection by its name: it showed its id.
/// Mutation: the id given as the confirmation's connection.
#[gpui_kit::test]
fn a_copy_only_server_backup_asks_twice_on_production(cx: &mut TestAppContext) {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let mut config = testing::config(Engine::SqlServer);
    config.environment = kerno_core::environment::PRODUCTION.into();
    let name = config.name.clone();
    let app = connected_as(cx, config);
    let backup = app.server_dialog(cx, "kerno", ServerMode::Backup);
    assert!(paints(&app, cx, "makes it grow on the server's disk"));
    app.click(cx, "server-backup-path");
    app.press(cx, &["secondary-a", "backspace"]);
    app.type_text(cx, "/kerno_test_missing/never.bak");
    assert!(
        app.server_statement(cx, &backup)
            .contains("WITH COPY_ONLY, NO_COMPRESSION, CHECKSUM, NOINIT")
    );
    app.click(cx, "server-backup-start");
    assert!(app.has(cx, "sql-preview") && app.has(cx, "sql-production"));
    assert!(paints(&app, cx, "asked twice"));
    assert!(paints(&app, cx, &format!("“{name}” is a")));
    app.tap(cx, "sql-confirm");
    assert!(app.has(cx, "sql-preview"), "armed only");
    assert!(paints(&app, cx, "Click again"));
    assert!(cx.update(|cx| backup.read(cx).finished()).is_none());
}
