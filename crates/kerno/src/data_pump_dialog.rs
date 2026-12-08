//! Oracle's Data Pump on the server (K89 O5b, D-177): an export of a schema
//! or of some of its tables to a dump file, and its import, run by the
//! server through `DBMS_DATAPUMP`. No client tool: the file is written and
//! read in one of the server's directory objects, by the database's own
//! account, which the dialog says before anything else.
//!
//! The PL/SQL block is shown as it will run and goes through the
//! confirmation every write takes (an import always; twice on production or
//! when it empties or replaces tables). It runs on a session of its own; a
//! second session reads the job's log back from the directory, and Cancel
//! stops the job there (`STOP_JOB`), saying what is left.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    TestSupportExt as _, WeakEntity, Window, div, px,
};
use kerno_core::schema::TableRef;
use kerno_core::sql::LexRules;
use kerno_core::storage::{HistoryStatus, SavedTask};
use kerno_core::tools::oracle::{
    self, DataPumpExport, DataPumpImport, PUMP_VERSIONS, PumpCompression, PumpContent,
    PumpDirectory, TableExists,
};
use kerno_core::tools::{NameVars, Stamp, TaskSettings};
use kerno_core::{Engine, Error, describe};

use crate::bridge;
use crate::connections::manager::{Connections, Status};
use crate::sql_confirm::{self, Confirmation, Statement};
use crate::state::AppState;
use crate::tabs::Target;

/// Export or import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PumpMode {
    Export,
    Import,
}

/// Called once a task was saved or ran: the Tasks view reads them again.
type TasksChanged = dyn Fn(&mut App);

/// How often the progress is drawn again while the job runs.
const TICK: Duration = Duration::from_millis(500);

/// The log lines kept on screen.
const LOG_LINES: usize = 400;

/// The newest [`LOG_LINES`] lines of the job's log, and how many came
/// before them (D-187: the whole log is in its file on the server).
#[derive(Debug, Default, Clone)]
struct ShownLog {
    lines: std::collections::VecDeque<String>,
    earlier: usize,
}

impl ShownLog {
    fn push(&mut self, line: String) {
        if self.lines.len() == LOG_LINES {
            self.lines.pop_front();
            self.earlier += 1;
        }
        self.lines.push_back(line);
    }
}

/// The dialogs that ran a job, for Quit (D-187); the gone ones are left
/// out at the next run.
#[derive(Default)]
struct Running(Vec<WeakEntity<DataPumpDialog>>);

impl Global for Running {}

/// The dialogs whose job runs on the server now.
pub fn running(cx: &App) -> Vec<Entity<DataPumpDialog>> {
    cx.try_global::<Running>()
        .map(|running| {
            running
                .0
                .iter()
                .filter_map(WeakEntity::upgrade)
                .filter(|dialog| dialog.read(cx).is_running())
                .collect()
        })
        .unwrap_or_default()
}

/// How long "Stop it and quit" waits for the jobs to stop.
const QUIT_STOP_LIMIT: Duration = Duration::from_secs(30);

/// What quitting goes on with once the question is answered.
type Quit = dyn Fn(&mut Window, &mut App);

/// Quit while a Data Pump job runs (D-187): the job goes on on the server
/// without Kerno, which would only stop it while it runs (GPUI gives the
/// quit handlers 200 ms, too short for `STOP_JOB`). Asks: stop it and quit
/// (Kerno sends the stop and quits once the jobs ended, at most
/// [`QUIT_STOP_LIMIT`]: past that it stays and says so), keep it running
/// and quit, or cancel. `on_screen` lives while the question is asked or
/// the stop awaited; `quit` goes on with the quit.
pub fn ask_before_quit(
    jobs: Vec<Entity<DataPumpDialog>>,
    on_screen: Rc<()>,
    quit: Rc<Quit>,
    window: &mut Window,
    cx: &mut App,
) {
    let names: Vec<String> = jobs.iter().map(|job| job.read(cx).job.clone()).collect();
    let text = SharedString::from(format!(
        "{} on the server: {}. Quitting Kerno does not stop {}: the server goes on with {} \
         without Kerno, and nothing shows {} end.",
        if names.len() == 1 {
            "A Data Pump job is running"
        } else {
            "Data Pump jobs are running"
        },
        names.join(", "),
        if names.len() == 1 { "it" } else { "them" },
        if names.len() == 1 { "it" } else { "them" },
        if names.len() == 1 { "its" } else { "their" },
    ));
    let jobs = Rc::new(jobs);
    window.open_dialog(cx, move |dialog, _, _| {
        let (jobs, quit, text, on_screen) =
            (jobs.clone(), quit.clone(), text.clone(), on_screen.clone());
        dialog
            .title("Quit Kerno")
            .w(px(520.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, _| {
                let (stop_jobs, keep_jobs) = (jobs.clone(), jobs.clone());
                let (stop_quit, keep_quit) = (quit.clone(), quit.clone());
                let on_screen = on_screen.clone();
                content.child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .id("pump-quit-question")
                                .test_support()
                                .text_sm()
                                .child(text.clone())
                                .test_text(text.clone()),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("pump-quit-cancel")
                                        .ghost()
                                        .label("Cancel")
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("pump-quit-keep")
                                        .outline()
                                        .label("Keep it running and quit")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            for job in keep_jobs.iter() {
                                                job.update(cx, |job, _| job.keep_on_server = true);
                                            }
                                            keep_quit(window, cx);
                                        }),
                                )
                                .child(
                                    Button::new("pump-quit-stop")
                                        .outline()
                                        .label("Stop it and quit")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            stop_then_quit(
                                                stop_jobs.clone(),
                                                on_screen.clone(),
                                                stop_quit.clone(),
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        ),
                )
            })
    });
}

/// Stops `jobs`, then quits once none runs, or says it did not.
fn stop_then_quit(
    jobs: Rc<Vec<Entity<DataPumpDialog>>>,
    on_screen: Rc<()>,
    quit: Rc<Quit>,
    window: &mut Window,
    cx: &mut App,
) {
    for job in jobs.iter() {
        job.update(cx, |job, cx| job.stop(cx));
    }
    window.push_notification(
        gpui_kit::component::notification::Notification::info(SharedString::from(
            "Stopping the Data Pump job on the server before quitting…",
        )),
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            let _on_screen = on_screen;
            let started = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let still = cx.update(|_, cx| jobs.iter().any(|job| job.read(cx).is_running()));
                match still {
                    Ok(false) => {
                        let _ = cx.update(|window, cx| quit(window, cx));
                        return;
                    }
                    Ok(true) if started.elapsed() < QUIT_STOP_LIMIT => {}
                    _ => break,
                }
            }
            let _ = cx.update(|window, cx| {
                window.push_notification(
                    gpui_kit::component::notification::Notification::warning(SharedString::from(
                        "The Data Pump job did not stop within 30 seconds: Kerno did not \
                             quit. Its dialog says how it ends; quit again to keep it running.",
                    )),
                    cx,
                )
            });
        })
        .detach();
}

enum Step {
    Options,
    Running,
    Finished { success: bool, text: String },
}

pub struct DataPumpDialog {
    mode: PumpMode,
    connections: Entity<Connections>,
    connection: String,
    /// The connection's name, as the confirmation says it (the id above
    /// opens its sessions).
    name: String,
    host: String,
    environment: String,
    role: Option<String>,
    /// The connection's database (its service): the sessions open there.
    database: Option<String>,
    /// The directories the user sees, once read.
    directories: Option<Result<Vec<PumpDirectory>, String>>,
    directory: Option<String>,
    file: Entity<InputState>,
    /// The schema exported, or the file's schema imported.
    schema: Entity<InputState>,
    /// Import: the schema it goes into.
    target: Entity<InputState>,
    export: DataPumpExport,
    import: DataPumpImport,
    /// The job's name, made again at each run.
    job: String,
    step: Step,
    started: Option<Instant>,
    log: Arc<Mutex<ShownLog>>,
    /// Quit chose to keep the job running: closing the dialog no longer
    /// stops it.
    keep_on_server: bool,
    cancel: Arc<AtomicBool>,
    task: Option<SavedTask>,
    on_tasks_changed: Option<Rc<TasksChanged>>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the dialog of `mode` on `target`'s schema (the user's own when the
/// tree gave none), with `tables` ticked, or says why it cannot.
pub fn open(
    connections: Entity<Connections>,
    target: Target,
    mode: PumpMode,
    tables: Vec<TableRef>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<DataPumpDialog>> {
    let checked = {
        let manager = connections.read(cx);
        let connected = matches!(manager.status(&target.connection), Status::Connected { .. });
        match (
            manager.get(&target.connection),
            manager.meta_session(&target.connection),
        ) {
            (Some(saved), Some(_)) if connected => {
                let config = &saved.config;
                if config.engine != Engine::Oracle {
                    Err("Data Pump is Oracle's.".to_string())
                } else if config.read_only {
                    Err(format!(
                        "“{}” is a read-only connection: {}.",
                        config.name,
                        match mode {
                            PumpMode::Export => {
                                "an export has the server write a file and a job table in your \
                                 schema"
                            }
                            PumpMode::Import => "an import writes into a schema",
                        }
                    ))
                } else {
                    Ok(config.clone())
                }
            }
            _ => Err("Connect first.".to_string()),
        }
    };
    let config = match checked {
        Ok(config) => config,
        Err(refusal) => {
            window.push_notification(
                gpui_kit::component::notification::Notification::warning(SharedString::from(
                    refusal,
                )),
                cx,
            );
            return None;
        }
    };
    let schema = tables
        .first()
        .map(|table| table.schema.clone())
        .or(target.schema.clone())
        .unwrap_or_else(|| config.user.trim().to_ascii_uppercase());
    let title = match mode {
        PumpMode::Export => format!("Export {schema} on the server"),
        PumpMode::Import => "Import on the server".to_string(),
    };
    let view = cx.new(|cx| {
        let mut dialog =
            DataPumpDialog::new(connections, target.connection, &config, mode, window, cx);
        dialog.set_schema(&schema, window, cx);
        dialog.export.tables = tables.into_iter().map(|table| table.name).collect();
        dialog.read_directories(cx);
        dialog
    });
    let shown = view.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let view = shown.clone();
        let asked = shown.clone();
        dialog
            .title(SharedString::from(title.clone()))
            .w(px(760.))
            .on_ok(|_, _, _| false)
            // Escape, the backdrop and the close button: not while the job
            // runs on the server (D-185).
            .on_cancel(move |_, window, cx| asked.update(cx, |this, cx| this.may_close(window, cx)))
            .content(move |content, _, _| content.child(view.clone()))
    });
    Some(view)
}

impl DataPumpDialog {
    fn new(
        connections: Entity<Connections>,
        connection: String,
        config: &kerno_core::config::ConnectionConfig,
        mode: PumpMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file = cx.new(|cx| InputState::new(window, cx).placeholder("name.dmp"));
        let schema = cx.new(|cx| InputState::new(window, cx).placeholder("SCHEMA"));
        let target =
            cx.new(|cx| InputState::new(window, cx).placeholder("the file's schema (leave empty)"));
        let subscriptions = [&file, &schema, &target]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        Self {
            mode,
            connections,
            connection,
            name: config.name.clone(),
            host: config.host.clone(),
            environment: config.environment.clone(),
            role: config.role(),
            database: config
                .database
                .clone()
                .filter(|name| !name.trim().is_empty()),
            directories: None,
            directory: None,
            file,
            schema,
            target,
            export: DataPumpExport::default(),
            import: DataPumpImport::default(),
            job: oracle::job_name(mode == PumpMode::Export),
            step: Step::Options,
            started: None,
            log: Arc::default(),
            keep_on_server: false,
            cancel: Arc::new(AtomicBool::new(false)),
            task: None,
            on_tasks_changed: None,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    fn set(input: &Entity<InputState>, text: String, window: &mut Window, cx: &mut App) {
        input.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    /// The schema, and an export's file name after it and the time.
    fn set_schema(&mut self, schema: &str, window: &mut Window, cx: &mut Context<Self>) {
        Self::set(&self.schema, schema.to_string(), window, cx);
        if self.mode == PumpMode::Export {
            let name = kerno_core::tools::file_name(
                "${database}-${timestamp}",
                &NameVars {
                    database: schema.to_ascii_lowercase(),
                    now: Stamp::now(),
                    ..NameVars::default()
                },
            )
            .unwrap_or_else(|_| schema.to_ascii_lowercase());
            Self::set(&self.file, format!("{name}.dmp"), window, cx);
        }
    }

    /// Reads the directory objects this user sees, with its grants.
    pub fn read_directories(&mut self, cx: &mut Context<Self>) {
        let opening =
            self.connections
                .read(cx)
                .open_session(&self.connection, self.database.clone(), cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let read = match opening.await {
                Ok(session) => {
                    let reading = cx.update(|cx| {
                        bridge::spawn(cx, async move {
                            let read = oracle::directories(&session).await;
                            session.close().await;
                            read
                        })
                    });
                    reading.await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                let read = read.map_err(|error| describe(&error).to_string());
                // The first one the user may use as the run needs, unless
                // one was chosen (a task's).
                if this.directory.is_none()
                    && let Ok(found) = &read
                {
                    let fits = |dir: &&PumpDirectory| match this.mode {
                        PumpMode::Export => dir.write,
                        PumpMode::Import => dir.read && dir.write,
                    };
                    this.directory = found
                        .iter()
                        .find(|dir| fits(dir) && dir.name == "DATA_PUMP_DIR")
                        .or_else(|| found.iter().find(fits))
                        .map(|dir| dir.name.clone());
                }
                this.directories = Some(read);
                cx.notify();
            });
        }));
    }

    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    /// The export's or import's settings as the dialog stands.
    pub fn task_settings(&self, cx: &App) -> Result<TaskSettings, String> {
        let directory = self
            .directory
            .clone()
            .ok_or("Choose the directory the server writes in.")?;
        let settings = match self.mode {
            PumpMode::Export => TaskSettings::DataPumpExport(DataPumpExport {
                schema: Self::text(&self.schema, cx),
                directory,
                file: Self::text(&self.file, cx),
                ..self.export.clone()
            }),
            PumpMode::Import => TaskSettings::DataPumpImport(DataPumpImport {
                schema: Self::text(&self.schema, cx),
                target_schema: Self::text(&self.target, cx),
                directory,
                file: Self::text(&self.file, cx),
                ..self.import.clone()
            }),
        };
        settings
            .check(Engine::Oracle)
            .map_err(|error| error.to_string())?;
        Ok(settings)
    }

    /// The PL/SQL block as the dialog stands, or why there is none.
    pub fn statement(&self, cx: &App) -> Result<String, String> {
        match self.task_settings(cx)? {
            TaskSettings::DataPumpExport(options) => oracle::export_block(&options, &self.job),
            TaskSettings::DataPumpImport(options) => oracle::import_block(&options, &self.job),
            _ => unreachable!("the dialog makes Data Pump settings only"),
        }
        .map_err(|error| error.to_string())
    }

    /// The log the run writes, in the directory chosen ([`oracle::log_file`]).
    fn log_name(&self, cx: &App) -> String {
        oracle::log_file(&Self::text(&self.file, cx), self.mode == PumpMode::Export)
    }

    /// Asks the server whether a log of that name is there, then asks the
    /// user, then runs.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.job = oracle::job_name(self.mode == PumpMode::Export);
        let Ok(sql) = self.statement(cx) else {
            return;
        };
        let (directory, log) = (
            self.directory.clone().unwrap_or_default(),
            self.log_name(cx),
        );
        let opening =
            self.connections
                .read(cx)
                .open_session(&self.connection, self.database.clone(), cx);
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let there = match opening.await {
                Ok(session) => {
                    let asking = cx.update(|_, cx| {
                        bridge::spawn(cx, async move {
                            let there = oracle::file_there(&session, &directory, &log).await;
                            session.close().await;
                            there
                        })
                    });
                    match asking {
                        Ok(asking) => asking.await,
                        Err(_) => return,
                    }
                }
                Err(_) => None,
            };
            let _ = this.update_in(cx, |this, window, cx| this.confirm(sql, there, window, cx));
        }));
    }

    /// The confirmation of `sql`, a log of its name `there` or not.
    fn confirm(
        &mut self,
        sql: String,
        there: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let directory = self.directory.clone().unwrap_or_default();
        let log = oracle::log_words(&directory, &self.log_name(cx), there);
        let (title, explanation, action, destructive, writes) = match self.mode {
            PumpMode::Export => (
                format!("Export {} on the server", Self::text(&self.schema, cx)),
                format!(
                    "The server ({}) writes {} in its directory {directory}, with the \
                     database's own account: not on this computer. {log} The job's table is \
                     made in your schema while it runs.{}",
                    self.host,
                    Self::text(&self.file, cx),
                    if self.export.reuse_file {
                        " A dump file of that name there is replaced."
                    } else {
                        ""
                    }
                ),
                "Export",
                self.export.reuse_file,
                self.export.reuse_file,
            ),
            PumpMode::Import => {
                let Ok(TaskSettings::DataPumpImport(options)) = self.task_settings(cx) else {
                    return;
                };
                let destroys = options.table_exists.destroys();
                (
                    format!("Import into {} on the server", options.target()),
                    format!("{} {log}", oracle::import_words(&options)),
                    if destroys {
                        "Import and replace"
                    } else {
                        "Import"
                    },
                    destroys,
                    true,
                )
            }
        };
        let view = cx.entity().downgrade();
        sql_confirm::open(
            Confirmation {
                title,
                explanation,
                statement: Statement::Fixed(sql),
                action,
                destructive,
                connection: self.name.clone(),
                environment: self.environment.clone(),
                role: self.role.clone(),
                writes,
            },
            window,
            cx,
            move |sql, _, cx| {
                let _ = view.update(cx, |this, cx| this.run(sql, cx));
            },
        );
    }

    fn run(&mut self, block: String, cx: &mut Context<Self>) {
        let Ok(settings) = self.task_settings(cx) else {
            return;
        };
        let manager = self.connections.read(cx);
        let work = manager.open_session(&self.connection, self.database.clone(), cx);
        let watch = manager.open_session(&self.connection, self.database.clone(), cx);
        self.step = Step::Running;
        self.started = Some(Instant::now());
        self.cancel.store(false, Ordering::Relaxed);
        if let Ok(mut log) = self.log.lock() {
            *log = ShownLog::default();
        }
        let export = self.mode == PumpMode::Export;
        let (directory, file) = match &settings {
            TaskSettings::DataPumpExport(o) => (o.directory.clone(), o.file.clone()),
            TaskSettings::DataPumpImport(o) => (o.directory.clone(), o.file.clone()),
            _ => return,
        };
        let done = match &settings {
            TaskSettings::DataPumpImport(o) => {
                format!("Imported {} into {}.", o.schema, o.target())
            }
            _ => format!("Exported to {file} in the directory {directory} on the server."),
        };
        let run = oracle::PumpRun {
            block: block.clone(),
            job: self.job.clone(),
            directory: directory.clone(),
            log: oracle::log_file(&file, export),
        };
        // Quit asks about it while it runs.
        let me = cx.entity().downgrade();
        let running = &mut cx.default_global::<Running>().0;
        running.retain(|dialog| dialog.upgrade().is_some());
        running.push(me);
        let (log, cancel) = (self.log.clone(), self.cancel.clone());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let outcome = match (work.await, watch.await) {
                (Ok(work), Ok(watch)) => {
                    let running = cx.update(|cx| {
                        bridge::spawn(cx, async move {
                            let on_line = move |line: String| {
                                if let Ok(mut log) = log.lock() {
                                    log.push(line);
                                }
                            };
                            let done = oracle::run_data_pump(
                                work.clone(),
                                watch.clone(),
                                &run,
                                on_line,
                                cancel,
                            )
                            .await;
                            // A failed run's job may still be on the server.
                            let left = match &done {
                                Ok(_) | Err(Error::Cancelled) => None,
                                Err(_) => oracle::job_left(&watch, &run.job).await,
                            };
                            work.close().await;
                            watch.close().await;
                            (done, left)
                        })
                    });
                    running.await
                }
                (Err(error), _) | (_, Err(error)) => (Err(error), None),
            };
            let (outcome, left) = outcome;
            let _ = this.update(cx, |this, cx| {
                let (status, text) = match outcome {
                    Ok(outcome) => oracle::pump_ended(&outcome, export, &done),
                    Err(Error::Cancelled) => (
                        HistoryStatus::Cancelled,
                        oracle::stopped_words(export, &directory, &file),
                    ),
                    Err(error) => (
                        HistoryStatus::Error,
                        oracle::pump_failure_words(&oracle::pump_error_text(&error), export),
                    ),
                };
                let text = match left {
                    Some(left) => format!("{left}\n\n{text}"),
                    None => text,
                };
                this.step = Step::Finished {
                    success: status == HistoryStatus::Ok,
                    text: text.clone(),
                };
                this.record_run(status, &block, &text, cx);
                cx.notify();
            });
        }));
        // Draws the log again while the job runs.
        self.tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        matches!(this.step, Step::Running)
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Opens the dialog on a saved task's settings; `changed` is called once
    /// the task is saved again or ran.
    pub fn apply_task(
        &mut self,
        task: SavedTask,
        changed: impl Fn(&mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &task.settings {
            TaskSettings::DataPumpExport(options) => {
                self.export = options.clone();
                self.directory = Some(options.directory.clone());
                Self::set(&self.schema, options.schema.clone(), window, cx);
                Self::set(&self.file, options.file.clone(), window, cx);
            }
            TaskSettings::DataPumpImport(options) => {
                self.import = options.clone();
                self.directory = Some(options.directory.clone());
                Self::set(&self.schema, options.schema.clone(), window, cx);
                Self::set(&self.target, options.target_schema.clone(), window, cx);
                Self::set(&self.file, options.file.clone(), window, cx);
            }
            _ => {}
        }
        self.task = Some(task);
        self.on_tasks_changed = Some(Rc::new(changed));
        cx.notify();
    }

    /// Saves the settings as a new task, asking its name, or (`over`) back
    /// into the task the dialog is opened on.
    pub fn save_task(&mut self, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        let settings = match self.task_settings(cx) {
            Ok(settings) => settings,
            Err(why) => {
                window.push_notification(
                    gpui_kit::component::notification::Notification::warning(SharedString::from(
                        format!("The task cannot be saved: {why}"),
                    )),
                    cx,
                );
                return;
            }
        };
        if let (true, Some(task)) = (over, &self.task) {
            let mut task = task.clone();
            task.settings = settings;
            self.store_task(task, cx);
            return;
        }
        let suggested = format!("{} of {}", settings.label(), Self::text(&self.schema, cx));
        let connection = self.connection.clone();
        let view = cx.entity();
        crate::tasks_view::ask_task_name(
            "Save as task",
            suggested,
            String::new(),
            window,
            cx,
            move |name, description, _, cx| {
                let mut task = SavedTask::new(name, connection.clone(), settings.clone());
                task.description = description;
                view.update(cx, |this, cx| this.store_task(task, cx));
            },
        );
    }

    fn store_task(&mut self, task: SavedTask, cx: &mut Context<Self>) {
        let storage = AppState::get(cx).storage.clone();
        let saving = {
            let task = task.clone();
            bridge::spawn_blocking(cx, move || storage.save_task(&task))
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let saved = saving.await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(id) = saved {
                    this.task = Some(SavedTask { id, ..task });
                    if let Some(changed) = this.on_tasks_changed.clone() {
                        changed(cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Keeps how a task's run ended with the task: the block, the job's
    /// log, the outcome.
    fn record_run(&self, status: HistoryStatus, block: &str, ended: &str, cx: &mut Context<Self>) {
        let Some(task) = &self.task else {
            return;
        };
        let mut lines = vec![format!("$ {block}")];
        if let Ok(log) = self.log.lock() {
            if log.earlier > 0 {
                lines.push(format!("… {} earlier lines of the log", log.earlier));
            }
            lines.extend(log.lines.iter().cloned());
        }
        lines.push(ended.to_string());
        let (storage, id) = (AppState::get(cx).storage.clone(), task.id);
        let recording = bridge::spawn_blocking(cx, move || {
            storage.record_task_run(id, status, &lines, LexRules::of(Engine::Oracle))
        });
        let changed = self.on_tasks_changed.clone();
        cx.spawn(async move |_, cx| {
            if let Err(error) = recording.await {
                tracing::warn!(%error, "the task's run was not kept");
            }
            if let Some(changed) = changed {
                cx.update(|cx| changed(cx));
            }
        })
        .detach();
    }

    /// Whether the dialog may close: not while the job runs, which would go
    /// on on the server with nobody to see it end or stop it (the review of
    /// D-177, D-185); said in words.
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.step, Step::Running) {
            return true;
        }
        window.push_notification(
            gpui_kit::component::notification::Notification::warning(SharedString::from(
                "The Data Pump job is still running on the server: stop it with “Stop the job”, \
                 or wait for its end, before closing.",
            )),
            cx,
        );
        false
    }

    /// Whether its job runs on the server now.
    pub fn is_running(&self) -> bool {
        matches!(self.step, Step::Running)
    }

    /// The name of its last job; for tests.
    #[cfg(test)]
    pub fn job(&self) -> String {
        self.job.clone()
    }

    /// Cancel while it runs.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        cx.notify();
    }

    /// The sentence the dialog opens with: where the file is.
    pub fn where_text(&self) -> String {
        match self.mode {
            PumpMode::Export => format!(
                "The server ({}) writes this export in one of its directory objects, a folder \
                 on its own disk, with the database's own account: not on this computer. Kerno \
                 lists the directories this user can see; the export needs WRITE on the one \
                 chosen.",
                self.host
            ),
            PumpMode::Import => format!(
                "The server ({}) reads the dump file from one of its directory objects, a folder \
                 on its own disk: a file on this computer cannot be imported this way. Put it in \
                 the directory's folder on the server first.",
                self.host
            ),
        }
    }

    /// The outcome, once finished; for tests.
    #[cfg(test)]
    pub fn finished(&self) -> Option<(bool, String)> {
        match &self.step {
            Step::Finished { success, text } => Some((*success, text.clone())),
            _ => None,
        }
    }

    /// The directories read, for tests.
    #[cfg(test)]
    pub fn directories(&self) -> Option<&Result<Vec<PumpDirectory>, String>> {
        self.directories.as_ref()
    }

    /// The task the dialog is opened on, once saved; for tests.
    #[cfg(test)]
    pub fn saved_task(&self) -> Option<&SavedTask> {
        self.task.as_ref()
    }

    /// Sets a choice as a click would; for tests.
    #[cfg(test)]
    pub fn choose(&mut self, change: impl FnOnce(&mut Self), cx: &mut Context<Self>) {
        change(self);
        cx.notify();
    }

    /// The import's table action; for tests.
    #[cfg(test)]
    pub fn set_table_exists(&mut self, exists: TableExists) {
        self.import.table_exists = exists;
    }

    /// The log lines read so far; for tests.
    #[cfg(test)]
    pub fn log_lines(&self) -> Vec<String> {
        self.log
            .lock()
            .map(|log| log.lines.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Sets the text fields; for tests.
    #[cfg(test)]
    pub fn fill(
        &mut self,
        schema: &str,
        target: &str,
        file: &str,
        directory: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::set(&self.schema, schema.into(), window, cx);
        Self::set(&self.target, target.into(), window, cx);
        Self::set(&self.file, file.into(), window, cx);
        self.directory = Some(directory.into());
    }

    fn check(
        id: impl Into<gpui_kit::ElementId>,
        label: impl Into<SharedString>,
        checked: bool,
        set: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Checkbox::new(id)
            .label(label.into())
            .checked(checked)
            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                set(this);
                cx.notify();
            }))
            .into_any_element()
    }

    fn field(label: &'static str, input: AnyElement, cx: &App) -> AnyElement {
        h_flex()
            .gap_3()
            .items_start()
            .child(
                div()
                    .flex_none()
                    .w(px(140.))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(div().flex_1().child(input))
            .into_any_element()
    }

    /// One choice of a few, as ticks.
    fn choices<T: Copy + PartialEq + 'static>(
        id: &'static str,
        all: &[T],
        current: T,
        label: impl Fn(T) -> String,
        set: fn(&mut Self, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .gap_1()
            .children(all.iter().enumerate().map(|(index, value)| {
                let value = *value;
                Self::check(
                    (id, index),
                    label(value),
                    value == current,
                    move |this| set(this, value),
                    cx,
                )
            }))
            .into_any_element()
    }

    fn render_directories(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let rows: Vec<AnyElement> = match &self.directories {
            None => vec![
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Reading the directories…")
                    .into_any_element(),
            ],
            Some(Err(problem)) => vec![
                div()
                    .id("data-pump-directories-error")
                    .test_support()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(SharedString::from(format!(
                        "The directories could not be read: {problem}"
                    )))
                    .into_any_element(),
            ],
            Some(Ok(found)) if found.is_empty() => vec![
                div()
                    .id("data-pump-directories-none")
                    .test_support()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(
                        "This user sees no directory object. An administrator makes one (CREATE \
                         DIRECTORY name AS 'folder on the server') and grants READ and WRITE on it.",
                    )
                    .into_any_element(),
            ],
            Some(Ok(found)) => found
                .iter()
                .enumerate()
                .map(|(index, dir)| {
                    let name = dir.name.clone();
                    Self::check(
                        ("data-pump-directory", index),
                        format!("{} · {} · {}", dir.name, dir.path, dir.rights()),
                        self.directory.as_deref() == Some(dir.name.as_str()),
                        move |this| this.directory = Some(name.clone()),
                        cx,
                    )
                })
                .collect(),
        };
        v_flex()
            .id("data-pump-directories")
            .test_support()
            .gap_1()
            .children(rows)
            .into_any_element()
    }
}

impl Render for DataPumpDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let statement = self.statement(cx);
        let running = matches!(self.step, Step::Running);
        let mut options: Vec<AnyElement> =
            vec![Self::field("Directory", self.render_directories(cx), cx)];
        let log_name = self.log_name(cx);
        options.push(Self::field(
            "File",
            v_flex()
                .gap_1()
                .child(Input::new(&self.file).small().id("data-pump-file"))
                .child(
                    div()
                        .id("data-pump-log-name")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(format!(
                            "Its log: {log_name}, beside it"
                        )))
                        .test_text(format!("Its log: {log_name}, beside it")),
                )
                .into_any_element(),
            cx,
        ));
        options.push(Self::field(
            match self.mode {
                PumpMode::Export => "Schema",
                PumpMode::Import => "Schema in the file",
            },
            Input::new(&self.schema)
                .small()
                .id("data-pump-schema")
                .into_any_element(),
            cx,
        ));
        match self.mode {
            PumpMode::Export => {
                let e = self.export.clone();
                if !e.tables.is_empty() {
                    options.push(Self::field(
                        "Tables",
                        Self::check(
                            "data-pump-tables",
                            format!("Only {}", e.tables.join(", ")),
                            true,
                            |this| this.export.tables.clear(),
                            cx,
                        ),
                        cx,
                    ));
                }
                options.push(Self::field(
                    "Content",
                    Self::choices(
                        "data-pump-content",
                        &PumpContent::ALL,
                        e.content,
                        |c| c.label().into(),
                        |this, c| this.export.content = c,
                        cx,
                    ),
                    cx,
                ));
                options.push(Self::field(
                    "Compression",
                    Self::choices(
                        "data-pump-compression",
                        &PumpCompression::ALL,
                        e.compression,
                        |c| c.label().into(),
                        |this, c| this.export.compression = c,
                        cx,
                    ),
                    cx,
                ));
                let versions: Vec<usize> = (0..PUMP_VERSIONS.len()).collect();
                let current = PUMP_VERSIONS
                    .iter()
                    .position(|v| *v == e.version)
                    .unwrap_or(0);
                options.push(Self::field(
                    "Readable by",
                    Self::choices(
                        "data-pump-version",
                        &versions,
                        current,
                        |at| match PUMP_VERSIONS[at] {
                            "COMPATIBLE" => "This database's compatibility level".into(),
                            "LATEST" => "This database's release".into(),
                            version => format!("Oracle {version} and later"),
                        },
                        |this, at| this.export.version = PUMP_VERSIONS[at].into(),
                        cx,
                    ),
                    cx,
                ));
                options.push(Self::check(
                    "data-pump-reuse-file",
                    "Replace a file of that name in the directory",
                    e.reuse_file,
                    |this| this.export.reuse_file = !this.export.reuse_file,
                    cx,
                ));
            }
            PumpMode::Import => {
                options.push(Self::field(
                    "Into the schema",
                    Input::new(&self.target)
                        .small()
                        .id("data-pump-target")
                        .into_any_element(),
                    cx,
                ));
                let i = self.import.clone();
                options.push(Self::field(
                    "Content",
                    Self::choices(
                        "data-pump-import-content",
                        &PumpContent::ALL,
                        i.content,
                        |c| c.label().into(),
                        |this, c| this.import.content = c,
                        cx,
                    ),
                    cx,
                ));
                options.push(Self::field(
                    "A table that exists",
                    Self::choices(
                        "data-pump-table-exists",
                        &TableExists::ALL,
                        i.table_exists,
                        |t| {
                            if t.destroys() {
                                format!("{} (its rows now are lost)", t.label())
                            } else {
                                t.label().into()
                            }
                        },
                        |this, t| this.import.table_exists = t,
                        cx,
                    ),
                    cx,
                ));
                options.push(Self::check(
                    "data-pump-skip-triggers",
                    "Leave out triggers",
                    i.skip_triggers,
                    |this| this.import.skip_triggers = !this.import.skip_triggers,
                    cx,
                ));
                options.push(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            "The schema it goes into must exist: an import never creates or \
                             changes a user or its rights. Object types get new identifiers. \
                             Into another schema, code that names its own schema keeps naming \
                             it: a trigger written ON shop.orders is made on the source's \
                             table, a view reads the source's. Leave triggers out, or check \
                             them after.",
                        )
                        .into_any_element(),
                );
            }
        }
        let theme = cx.theme();
        let log = self.log.lock().map(|log| log.clone()).unwrap_or_default();
        let earlier = format!(
            "… {} earlier lines, not shown here: the whole log is in its file on the server.",
            log.earlier
        );
        let progress = match &self.step {
            Step::Options => None,
            Step::Running => Some((
                false,
                format!(
                    "The server is working… {} · job {}",
                    self.started
                        .map(|at| crate::query::tab::duration_text(at.elapsed()))
                        .unwrap_or_default(),
                    self.job
                ),
            )),
            Step::Finished { success, text } => Some((!success, text.clone())),
        };
        let can_start = statement.is_ok() && !running;
        v_flex()
            .id("data-pump")
            .test_support()
            .gap_3()
            .pt_1()
            // What may grow scrolls; the progress and the buttons stay in
            // sight (a finished job's log pushed them out of a laptop's
            // window).
            .child(
                v_flex()
                    .id("data-pump-body")
                    .gap_3()
                    .max_h(px(480.))
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .id("data-pump-where")
                            .test_support()
                            .p_2()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.warning)
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(SharedString::from(self.where_text())),
                    )
                    .children(options)
                    .child(
                        div()
                            .id("data-pump-statement")
                            .test_support()
                            .max_h(px(160.))
                            .overflow_y_scrollbar()
                            .p_2()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .map(|this| match &statement {
                                Ok(sql) => this.child(SharedString::from(sql.clone())),
                                Err(reason) => this
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(reason.clone())),
                            }),
                    )
                    .when(!log.lines.is_empty(), |this| {
                        this.child(
                            div()
                                .id("data-pump-log")
                                .test_support()
                                .max_h(px(140.))
                                .overflow_y_scrollbar()
                                .p_2()
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(theme.border)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .when(log.earlier > 0, |this| {
                                    this.child(
                                        div()
                                            .id("data-pump-log-earlier")
                                            .test_support()
                                            .text_color(theme.muted_foreground)
                                            .child(SharedString::from(earlier.clone()))
                                            .test_text(earlier.clone()),
                                    )
                                })
                                .children(log.lines.into_iter().map(SharedString::from)),
                        )
                    }),
            )
            .children(progress.map(|(failed, text)| {
                div()
                    .id("data-pump-progress")
                    .test_support()
                    .text_sm()
                    .when(failed, |this| this.text_color(theme.danger))
                    .child(SharedString::from(text))
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(running, |this| {
                        this.child(
                            Button::new("data-pump-cancel")
                                .outline()
                                .label("Stop the job")
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .when(!running, |this| {
                        this.child(
                            Button::new("data-pump-close")
                                .ghost()
                                .label("Close")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                    })
                    .when(self.task.is_some(), |this| {
                        this.child(
                            Button::new("data-pump-save-task")
                                .outline()
                                .label("Save task")
                                .disabled(running)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_task(true, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("data-pump-save-as-task")
                            .outline()
                            .label("Save as task…")
                            .disabled(running)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.save_task(false, window, cx)
                                }),
                            ),
                    )
                    .child(
                        Button::new("data-pump-start")
                            .primary()
                            .label(match self.mode {
                                PumpMode::Export => "Export…",
                                PumpMode::Import => "Import…",
                            })
                            .disabled(!can_start)
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
    }
}

impl Drop for DataPumpDialog {
    /// A dialog that goes while its job runs (its window closed) stops the
    /// job on the server: the run's watch session sends `STOP_JOB` (D-185).
    fn drop(&mut self) {
        // Unless Quit was told to keep it running (D-187).
        if !self.keep_on_server {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}
