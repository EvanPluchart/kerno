//! SQL Server's own backup and restore (K88 S5b, D-176): `BACKUP DATABASE
//! … TO DISK` and `RESTORE DATABASE … FROM DISK`, T-SQL the server runs. No
//! client tool: the file is written and read on the SERVER's disk, by the
//! server's service account, which the dialog says before anything else.
//!
//! The statement is shown as it will run and goes through the confirmation
//! every write takes (twice on production, or when it replaces a database
//! or the sets of a file). It runs on a session of its own in `master`,
//! outside any transaction; another session reads its percent done
//! (`sys.dm_exec_requests`), and Cancel sends the driver's cancel.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    TestSupportExt as _, Window, div, px,
};
use kerno_core::tools::mssql::{self, RestorePlan, ServerBackupOptions, ServerRestoreOptions};
use kerno_core::tools::{NameVars, Stamp};
use kerno_core::{Engine, Error, Session, describe, exec};

use crate::bridge;
use crate::connections::manager::{Connections, Status};
use crate::sql_confirm::{self, Confirmation, Statement};
use crate::tabs::Target;

/// Which statement the dialog writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    Backup,
    Restore,
}

/// How often the progress is drawn again while the server works.
const TICK: Duration = Duration::from_millis(500);

/// What the server said, in Kerno's words first.
fn failure_words(error: &Error, mode: ServerMode, database: &str) -> String {
    let raw = describe(error).to_string();
    let lower = raw.to_ascii_lowercase();
    let first = if lower.contains("exclusive access") {
        format!(
            "“{database}” is in use: the server restores a database only when no session is \
             in it. Close Kerno's query tabs on it, and end the other sessions with Tools ▸ \
             Session manager, then restore again."
        )
    } else if lower.contains("operating system error") || lower.contains("cannot open backup") {
        "The server could not open the file on its own disk. Check the path as the server names \
         it, and that its service account may write (backup) or read (restore) there."
            .into()
    } else if lower.contains("permission denied") || lower.contains("not have permission") {
        match mode {
            ServerMode::Backup => "This login may not back up this database.".into(),
            ServerMode::Restore => {
                "This login may not restore here: a restore needs the right to create the \
                 database (dbcreator), or to own the one it replaces."
                    .into()
            }
        }
    } else if lower.contains("already exists") || lower.contains("with replace") {
        format!(
            "“{database}” already exists: tick “Replace the existing database” to overwrite it."
        )
    } else {
        match mode {
            ServerMode::Backup => "The backup failed.".into(),
            ServerMode::Restore => "The restore failed.".into(),
        }
    };
    format!("{first}\n\nThe server said: {raw}")
}

enum Step {
    Options,
    Running,
    Finished { success: bool, text: String },
}

pub struct ServerBackupDialog {
    mode: ServerMode,
    connections: Entity<Connections>,
    connection: String,
    host: String,
    environment: String,
    role: Option<String>,
    /// The database backed up, or the one a restore goes into first.
    database: String,
    path: Entity<InputState>,
    /// Restore: the database restored into.
    target: Entity<InputState>,
    backup: ServerBackupOptions,
    restore: ServerRestoreOptions,
    /// Restore: what the file holds, once read.
    plan: Option<Result<RestorePlan, String>>,
    reading: bool,
    step: Step,
    started: Option<Instant>,
    /// The percent done, as `f64` bits; `u64::MAX` while unknown.
    percent: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the dialog of `mode` on the database of `target`, or says why it
/// cannot.
pub fn open(
    connections: Entity<Connections>,
    target: Target,
    mode: ServerMode,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ServerBackupDialog>> {
    let checked = {
        let manager = connections.read(cx);
        let connected = matches!(manager.status(&target.connection), Status::Connected { .. });
        match (
            manager.get(&target.connection),
            manager.meta_session(&target.connection),
        ) {
            (Some(saved), Some(meta)) if connected => {
                let config = &saved.config;
                let database = target
                    .database
                    .clone()
                    .or_else(|| meta.database())
                    .filter(|name| !name.is_empty());
                if config.engine != Engine::SqlServer {
                    Err("The server's own backup is SQL Server's.".to_string())
                } else if mode == ServerMode::Restore && config.read_only {
                    Err(format!(
                        "“{}” is a read-only connection: a restore writes a database.",
                        config.name
                    ))
                } else {
                    database
                        .map(|database| (config.clone(), database, meta))
                        .ok_or_else(|| "Choose a database first.".to_string())
                }
            }
            _ => Err("Connect first.".to_string()),
        }
    };
    let (config, database, meta) = match checked {
        Ok(checked) => checked,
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
    let title = match mode {
        ServerMode::Backup => format!("Back up {database} on the server"),
        ServerMode::Restore => "Restore on the server".to_string(),
    };
    let view = cx.new(|cx| {
        let mut dialog = ServerBackupDialog::new(
            connections,
            target.connection,
            &config,
            database,
            mode,
            window,
            cx,
        );
        if mode == ServerMode::Backup {
            dialog.suggest_path(meta, window, cx);
        }
        dialog
    });
    let shown = view.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let view = shown.clone();
        dialog
            .title(SharedString::from(title.clone()))
            .w(px(720.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, _| content.child(view.clone()))
    });
    Some(view)
}

impl ServerBackupDialog {
    fn new(
        connections: Entity<Connections>,
        connection: String,
        config: &kerno_core::config::ConnectionConfig,
        database: String,
        mode: ServerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path =
            cx.new(|cx| InputState::new(window, cx).placeholder("/var/opt/mssql/backup/name.bak"));
        let target = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("database")
                .default_value(database.clone())
        });
        let subscriptions = [&path, &target]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this: &mut Self, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        // Another file or database: its plan is read again.
                        if input != this.target || this.mode == ServerMode::Restore {
                            this.plan = None;
                        }
                        cx.notify();
                    }
                })
            })
            .collect();
        Self {
            mode,
            connections,
            connection,
            host: config.host.clone(),
            environment: config.environment.clone(),
            role: config.role(),
            database: database.clone(),
            path,
            target,
            backup: ServerBackupOptions {
                database: database.clone(),
                ..ServerBackupOptions::default()
            },
            restore: ServerRestoreOptions::default(),
            plan: None,
            reading: false,
            step: Step::Options,
            started: None,
            percent: Arc::new(AtomicU64::new(u64::MAX)),
            cancel: Arc::new(AtomicBool::new(false)),
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    /// A backup's path at first: the server's default backup folder
    /// (`InstanceDefaultBackupPath`), the database and the time.
    fn suggest_path(
        &mut self,
        meta: Arc<dyn Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = "SELECT CAST(SERVERPROPERTY('InstanceDefaultBackupPath') AS nvarchar(4000))";
        let reading = bridge::spawn(cx, async move { exec::collect(meta, sql).await });
        let name = kerno_core::tools::file_name(
            "${database}-${timestamp}",
            &NameVars {
                database: self.database.clone(),
                now: Stamp::now(),
                ..NameVars::default()
            },
        )
        .unwrap_or_else(|_| self.database.clone());
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let folder = reading
                .await
                .ok()
                .and_then(|read| read.results.into_iter().next())
                .and_then(|result| result.rows().into_iter().next())
                .and_then(|row| row.into_iter().next().flatten())
                .filter(|folder| !folder.trim().is_empty());
            let Some(folder) = folder else {
                return;
            };
            let separator = if folder.contains('\\') && !folder.contains('/') {
                '\\'
            } else {
                '/'
            };
            let path = format!(
                "{}{separator}{name}.bak",
                folder.trim_end_matches(['/', '\\'])
            );
            let _ = this.update_in(cx, |this, window, cx| {
                // A path typed meanwhile is kept.
                if this.path.read(cx).value().is_empty() {
                    this.path
                        .update(cx, |field, cx| field.set_value(path, window, cx));
                }
            });
        }));
    }

    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    /// The statement as the dialog stands, or why there is none.
    pub fn statement(&self, cx: &App) -> Result<String, String> {
        let path = Self::text(&self.path, cx);
        match self.mode {
            ServerMode::Backup => mssql::server_backup_sql(&ServerBackupOptions {
                path,
                ..self.backup.clone()
            })
            .map_err(|error| error.to_string()),
            ServerMode::Restore => {
                let plan = match &self.plan {
                    Some(Ok(plan)) => plan,
                    Some(Err(problem)) => return Err(problem.clone()),
                    None => return Err("Read the file first: “Read the file”.".into()),
                };
                let database = Self::text(&self.target, cx);
                let set = plan
                    .set(self.restore.set)
                    .ok_or("The file has no full database backup to restore.")?;
                if !set.full {
                    return Err(format!(
                        "Set {} is not a full database backup: Kerno restores full backups only.",
                        set.position
                    ));
                }
                if plan.exists && !self.restore.replace {
                    return Err(format!(
                        "“{database}” exists: tick “Replace the existing database”, or restore \
                         under a new name."
                    ));
                }
                mssql::server_restore_sql(
                    &ServerRestoreOptions {
                        database: database.clone(),
                        path,
                        set: Some(set.position),
                        moves: plan.moves(set, &database),
                        ..self.restore.clone()
                    },
                    set.position,
                )
                .map_err(|error| error.to_string())
            }
        }
    }

    /// Reads the file's sets and files, the server's folders, and whether
    /// the database exists, on a session of its own in `master`.
    pub fn read_plan(&mut self, cx: &mut Context<Self>) {
        let path = Self::text(&self.path, cx);
        let database = Self::text(&self.target, cx);
        if path.is_empty() || database.is_empty() {
            self.plan = Some(Err(
                "Give the file's path on the server and the database to restore into.".into(),
            ));
            cx.notify();
            return;
        }
        let set = self.restore.set;
        let opening =
            self.connections
                .read(cx)
                .open_session(&self.connection, Some("master".into()), cx);
        self.reading = true;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let reading = match opening.await {
                Ok(session) => {
                    let read = cx.update(|cx| {
                        bridge::spawn(cx, async move {
                            let plan = mssql::restore_plan(&session, &path, set, &database).await;
                            session.close().await;
                            plan
                        })
                    });
                    read.await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.reading = false;
                this.plan = Some(reading.map_err(|error| describe(&error).to_string()));
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Asks, then runs.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(sql) = self.statement(cx) else {
            return;
        };
        let (title, explanation, action, destructive, writes) = match self.mode {
            ServerMode::Backup => (
                format!("Back up {} on the server", self.database),
                format!(
                    "The server writes the file on its own disk ({}), with its own account.{}",
                    self.host,
                    if self.backup.replace_sets {
                        " The backups the file already holds are replaced."
                    } else {
                        ""
                    }
                ),
                "Back up",
                self.backup.replace_sets,
                self.backup.replace_sets,
            ),
            ServerMode::Restore => {
                let database = Self::text(&self.target, cx);
                let replaces = matches!(&self.plan, Some(Ok(plan)) if plan.exists);
                (
                    format!("Restore {database} on the server"),
                    if replaces {
                        format!(
                            "“{database}” is replaced by the backup: everything it holds now is \
                             lost. The server reads the file from its own disk."
                        )
                    } else {
                        format!(
                            "A new database “{database}” is created from the backup. The server \
                             reads the file from its own disk."
                        )
                    },
                    if replaces {
                        "Replace database"
                    } else {
                        "Restore"
                    },
                    replaces,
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
                connection: self.connection.clone(),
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

    fn run(&mut self, sql: String, cx: &mut Context<Self>) {
        let manager = self.connections.read(cx);
        let work = manager.open_session(&self.connection, Some("master".into()), cx);
        let watch = manager.open_session(&self.connection, Some("master".into()), cx);
        self.step = Step::Running;
        self.started = Some(Instant::now());
        self.cancel.store(false, Ordering::Relaxed);
        self.percent.store(u64::MAX, Ordering::Relaxed);
        let (percent, cancel) = (self.percent.clone(), self.cancel.clone());
        let mode = self.mode;
        let database = match mode {
            ServerMode::Backup => self.database.clone(),
            ServerMode::Restore => Self::text(&self.target, cx),
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let outcome = match (work.await, watch.await) {
                (Ok(work), Ok(watch)) => {
                    let running = cx.update(|cx| {
                        bridge::spawn(cx, async move {
                            let done = mssql::run_on_server(
                                work.clone(),
                                watch.clone(),
                                sql,
                                move |value| percent.store(value.to_bits(), Ordering::Relaxed),
                                cancel,
                            )
                            .await;
                            work.close().await;
                            watch.close().await;
                            done
                        })
                    });
                    running.await
                }
                (Err(error), _) | (_, Err(error)) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                let elapsed = this.started.map(|at| at.elapsed()).unwrap_or_default();
                this.step = match outcome {
                    Ok(()) => Step::Finished {
                        success: true,
                        text: match mode {
                            ServerMode::Backup => format!(
                                "Backed up in {}. The file is on the server's disk.",
                                crate::query::tab::duration_text(elapsed)
                            ),
                            ServerMode::Restore => format!(
                                "“{database}” restored in {}.",
                                crate::query::tab::duration_text(elapsed)
                            ),
                        },
                    },
                    Err(Error::Cancelled) => Step::Finished {
                        success: false,
                        text: match mode {
                            ServerMode::Backup => {
                                "Cancelled: the server stopped the backup; the file may hold a \
                                 partial set, which a restore refuses."
                                    .into()
                            }
                            ServerMode::Restore => format!(
                                "Cancelled: “{database}” is left as the server left it, often \
                                 “restoring” and unusable. Restore it again, or drop it."
                            ),
                        },
                    },
                    Err(error) => Step::Finished {
                        success: false,
                        text: failure_words(&error, mode, &database),
                    },
                };
                cx.notify();
            });
        }));
        // Draws the progress again while the server works.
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

    /// Cancel while it runs.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        cx.notify();
    }

    /// The sentence the dialog opens with: where the file is.
    pub fn where_text(&self) -> String {
        match self.mode {
            ServerMode::Backup => format!(
                "The server writes this backup on its own disk ({}), with the account the SQL \
                 Server service runs as: not on this computer. Give a path as the server names \
                 it, in a folder that account may write.",
                self.host
            ),
            ServerMode::Restore => format!(
                "The server reads the backup from its own disk ({}), with the account the SQL \
                 Server service runs as: a file on this computer cannot be restored this way. \
                 Give its path as the server names it.",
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

    /// Whether the file's plan is read; for tests.
    #[cfg(test)]
    pub fn plan(&self) -> Option<&Result<RestorePlan, String>> {
        self.plan.as_ref()
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        set: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Checkbox::new(id)
            .label(label)
            .checked(checked)
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                set(this, *on);
                cx.notify();
            }))
            .into_any_element()
    }

    fn field(label: &'static str, input: AnyElement, cx: &App) -> AnyElement {
        h_flex()
            .gap_3()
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

    fn render_plan(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let plan = match self.plan.as_ref()? {
            Ok(plan) => plan,
            Err(problem) => {
                return Some(
                    div()
                        .id("server-restore-plan-error")
                        .test_support()
                        .text_sm()
                        .text_color(theme.danger)
                        .child(SharedString::from(problem.clone()))
                        .into_any_element(),
                );
            }
        };
        let chosen = plan.set(self.restore.set).map(|set| set.position);
        let sets: Vec<AnyElement> = plan
            .sets
            .iter()
            .map(|set| {
                let position = set.position;
                let label = format!(
                    "Set {} · {} · {}{}",
                    set.position,
                    set.database,
                    set.finished,
                    if set.full {
                        ""
                    } else {
                        " · not a full backup"
                    }
                );
                Checkbox::new(("server-restore-set", position as usize))
                    .label(SharedString::from(label))
                    .checked(chosen == Some(position))
                    .disabled(!set.full)
                    .on_click(cx.listener(move |this, _: &bool, _, cx| {
                        this.restore.set = Some(position);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let database = Self::text(&self.target, cx);
        let moves = plan
            .set(self.restore.set)
            .map(|set| plan.moves(set, &database))
            .unwrap_or_default();
        let moved = if moves.is_empty() {
            "Its files go back where the backup's database had them.".to_string()
        } else {
            format!(
                "Its files are made under the new name in the server's folders: {}.",
                moves
                    .iter()
                    .map(|file| format!("{} → {}", file.logical, file.to))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        Some(
            v_flex()
                .id("server-restore-plan")
                .test_support()
                .gap_1()
                .child(div().text_sm().child("Backup sets in the file"))
                .children(sets)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(moved)),
                )
                .when(plan.exists, |this| {
                    this.child(self.check(
                        "server-restore-replace",
                        "Replace the existing database (everything it holds now is lost)",
                        self.restore.replace,
                        |this, on| this.restore.replace = on,
                        cx,
                    ))
                })
                .into_any_element(),
        )
    }
}

impl Render for ServerBackupDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let statement = self.statement(cx);
        let running = matches!(self.step, Step::Running);
        let mut options: Vec<AnyElement> = vec![Self::field(
            "File on the server",
            Input::new(&self.path)
                .small()
                .id("server-backup-path")
                .into_any_element(),
            cx,
        )];
        match self.mode {
            ServerMode::Backup => {
                let b = self.backup.clone();
                options.extend([
                    self.check(
                        "server-backup-copy-only",
                        "Copy only: leave the server's own backup plan as it is",
                        b.copy_only,
                        |this, on| this.backup.copy_only = on,
                        cx,
                    ),
                    self.check(
                        "server-backup-compression",
                        "Compress (not on SQL Server Express)",
                        b.compression,
                        |this, on| this.backup.compression = on,
                        cx,
                    ),
                    self.check(
                        "server-backup-checksum",
                        "Check each page as it is read (checksum)",
                        b.checksum,
                        |this, on| this.backup.checksum = on,
                        cx,
                    ),
                    self.check(
                        "server-backup-replace-sets",
                        "Replace the backups the file already holds (else this one is added \
                         after them)",
                        b.replace_sets,
                        |this, on| this.backup.replace_sets = on,
                        cx,
                    ),
                ]);
            }
            ServerMode::Restore => {
                options.push(Self::field(
                    "Restore into",
                    Input::new(&self.target)
                        .small()
                        .id("server-restore-target")
                        .into_any_element(),
                    cx,
                ));
                options.push(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("server-restore-read")
                                .small()
                                .outline()
                                .label(if self.reading {
                                    "Reading…"
                                } else {
                                    "Read the file"
                                })
                                .disabled(self.reading || running)
                                .on_click(cx.listener(|this, _, _, cx| this.read_plan(cx))),
                        )
                        .into_any_element(),
                );
                options.extend(self.render_plan(cx));
                options.push(self.check(
                    "server-restore-checksum",
                    "Verify the backup's checksums",
                    self.restore.checksum,
                    |this, on| this.restore.checksum = on,
                    cx,
                ));
            }
        }
        let theme = cx.theme();
        let progress = match &self.step {
            Step::Options => None,
            Step::Running => {
                let bits = self.percent.load(Ordering::Relaxed);
                let elapsed = self
                    .started
                    .map(|at| crate::query::tab::duration_text(at.elapsed()))
                    .unwrap_or_default();
                Some((
                    false,
                    if bits == u64::MAX {
                        format!("The server is working… {elapsed}")
                    } else {
                        format!("{:.0}% done · {elapsed}", f64::from_bits(bits))
                    },
                ))
            }
            Step::Finished { success, text } => Some((!success, text.clone())),
        };
        let can_start = statement.is_ok() && !running;
        v_flex()
            .id("server-backup")
            .test_support()
            .gap_3()
            .pt_1()
            .child(
                div()
                    .id("server-backup-where")
                    .test_support()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.warning)
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(SharedString::from(self.where_text()))
                    .test_text(self.where_text()),
            )
            .children(options)
            .child(
                div()
                    .id("server-backup-statement")
                    .test_support()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .font_family(theme.mono_font_family.clone())
                    .text_sm()
                    .map(|this| match &statement {
                        Ok(sql) => this.child(SharedString::from(sql.clone())),
                        Err(reason) => this
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(reason.clone())),
                    }),
            )
            .children(progress.map(|(failed, text)| {
                div()
                    .id("server-backup-progress")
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
                            Button::new("server-backup-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .when(!running, |this| {
                        this.child(
                            Button::new("server-backup-close")
                                .ghost()
                                .label("Close")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                    })
                    .child(
                        Button::new("server-backup-start")
                            .primary()
                            .label(match self.mode {
                                ServerMode::Backup => "Back up…",
                                ServerMode::Restore => "Restore…",
                            })
                            .disabled(!can_start)
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
    }
}
