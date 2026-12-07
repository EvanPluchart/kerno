//! A Redis or Valkey command console in a tab (M13 sketch B, part R3,
//! D-171): one command per line, split as `redis-cli` splits it, sent as
//! arguments on the console's own connection to one database; each reply a
//! tree. Every command goes through the door ([`super::ConsoleDoor`]) on a
//! read-only connection: what writes is refused in the classifier's words
//! before any byte is sent, a read-only script and `KEYS` ask first, and
//! `KEYS` is refused where the environment asks twice (production).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::base::input::{self, RangeDecorationStyle};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{
    CompletionProvider, Editor, EditorState, InputEvent, Rope, RopeExt as _,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _,
    WeakEntity, Window, div, px,
};
use kerno_core::environment;
use kerno_core::error::{FailureKind, explain};
use kerno_core::keyvalue::mask_text;
use kerno_core::keyvalue::{CommandDocs, KeyName, RespValue, cli_line, cli_quote, cli_split};
use kerno_core::storage::{HistoryEntry, HistoryStatus};
use kerno_core::{Error, TxState, describe};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Range, TextEdit,
};

use super::key_tab::double_text;
use super::tree::thousands;
use super::{ConsoleDoor, Gate, Question, READ_ONLY, Reader, Yes, edit};
use crate::bridge;
use crate::connections::manager::{Connections, ConnectionsEvent, Status};
use crate::navigator::view::Navigator;
use crate::query::tab::TabStatus;
use crate::sql_confirm::{self, Confirmation, Statement};
use crate::state::AppState;
use crate::tabs::Target;

/// What the console says of its writes on a read-write connection.
pub const WRITES_ASK: &str = "Every command that writes is shown as it will be sent and asked \
                              before it leaves; Redis has no undo.";

/// What `KEYS` says where the environment asks twice before a write.
pub const NO_KEYS_ON_PRODUCTION: &str = "KEYS reads every key name while the whole server waits, \
                                         so Kerno does not send it on a connection whose \
                                         environment asks twice (production): use the tree's \
                                         filter, which scans.";

/// What a run says when the connection is not open.
pub const NOT_OPEN: &str = "The connection is not open: connect it (its row in the sidebar), then \
                            run the line again.";

/// Children of a reply shown at first, and how many more each "Show more"
/// adds.
pub const CHILDREN_SHOWN: usize = 100;

/// Bytes of a string shown on its row; the rest is said, never laid out.
pub const BYTES_SHOWN: usize = 512;

/// The lines' blocks a frame draws, the newest; the button above them draws
/// as many again (D-184: 10,000 lines queued in a `MULTI` made 10,000
/// blocks, and every frame laid them all out, 350 ms each in a debug
/// build).
pub const BLOCKS_SHOWN: usize = 200;

/// The most items (every element, entry and member, at every depth) a
/// console keeps of one reply (D-181).
pub const KEPT_ITEMS: usize = 100_000;

/// The most bytes of strings a console keeps of one reply (D-181).
pub const KEPT_BYTES: usize = 8 << 20;

/// How a reply's node is copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyAs {
    /// As `redis-cli` prints it.
    Text,
    /// As JSON.
    Json,
    /// As `redis-cli` arguments that read back as the same bytes.
    Cli,
}

/// How a line ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Sent; its reply has not come yet.
    Running,
    /// The server's reply.
    Reply(RespValue),
    /// The server's error, or the connection's, and its plain reading.
    Failed {
        message: String,
        reading: Option<String>,
    },
    /// Never sent, and why.
    Refused(String),
    /// The line could not be read as `redis-cli` reads it: never sent.
    Unreadable(String),
    /// The user said no to the ask: never sent.
    Declined,
    /// Stopped: what Stop did, as the server answered.
    Stopped(String),
    /// Kept in the console's transaction (`MULTI`), or a note about it:
    /// nothing was sent.
    Queued(String),
}

/// One line run, newest at the bottom.
#[derive(Debug, Clone)]
pub struct Block {
    /// The line as run, its passwords masked.
    pub line: String,
    pub outcome: Outcome,
    pub started: Instant,
    pub elapsed: Option<Duration>,
    /// What a Stop pressed during it did ([`Block::stop_text`]).
    pub stop: Option<kerno_core::keyvalue::StopOutcome>,
    /// Its reply was larger than a console keeps: what was kept, and what
    /// to do ([`kept`]).
    pub cut: Option<String>,
    /// The nodes opened or closed against their default.
    toggled: HashSet<Vec<usize>>,
    /// The children shown of each container, past the first ones.
    shown: HashMap<Vec<usize>, usize>,
}

impl Block {
    /// What its Stop did, as it is: a command released before it returned
    /// anything says so (the core's words speak of its reply).
    pub fn stop_text(&self) -> Option<String> {
        let stop = self.stop.as_ref()?;
        Some(match (stop, &self.outcome) {
            (kerno_core::keyvalue::StopOutcome::Unblocked, Outcome::Stopped(_)) => {
                "The blocked command was released before it returned anything.".to_string()
            }
            _ => stop.message(),
        })
    }

    fn new(line: String, outcome: Outcome) -> Self {
        Self {
            line,
            outcome,
            started: Instant::now(),
            elapsed: None,
            stop: None,
            cut: None,
            toggled: HashSet::new(),
            shown: HashMap::new(),
        }
    }
}

/// A line waiting in a run.
#[derive(Debug, Clone)]
struct Line {
    text: String,
}

/// What a line sends: a read the door lets run, or what the user's yes
/// allows.
enum Outgoing {
    Read(Vec<Vec<u8>>),
    Write(Yes),
    /// `MULTI`, the queued commands and `EXEC`, in one round trip.
    Transaction(Yes),
}

/// A command kept in the console's transaction until `EXEC` (D-173):
/// nothing of it is sent before the yes to the whole.
struct Queued {
    args: Vec<Vec<u8>>,
    writes: bool,
}

/// A line the door asks about, before its dialog.
struct Asked {
    reader: Reader,
    args: Vec<Vec<u8>>,
    /// The line as shown, its passwords masked.
    shown: String,
    /// Why it asks.
    why: String,
    writes: bool,
    /// What else the dialog says (a `RENAME` over a taken name).
    more: Option<String>,
}

/// A run of one or more lines.
struct Run {
    lines: Vec<Line>,
    next: usize,
    /// Stop was pressed: no line after the one in flight.
    stopped: bool,
    /// The line in flight, as its block.
    block: Option<usize>,
    _task: Option<Task<()>>,
}

pub enum ConsoleEvent {
    /// Its text, database or results changed: worth storing.
    Changed,
}

impl EventEmitter<ConsoleEvent> for ConsoleTab {}

/// A console tab.
pub struct ConsoleTab {
    focus_handle: FocusHandle,
    connections: Entity<Connections>,
    navigator: WeakEntity<Navigator>,
    target: Target,
    db: u32,
    editor: Entity<EditorState>,
    words: input::RangeDecorationCollection,
    /// The console's connection, and the reader it was opened through.
    door: Option<(Reader, ConsoleDoor)>,
    pub blocks: Vec<Block>,
    /// How many of the newest blocks are drawn ([`BLOCKS_SHOWN`] more each
    /// time the button above them is clicked).
    drawn: usize,
    run: Option<Run>,
    /// The open transaction: what `MULTI` queued, kept here and sent with
    /// `EXEC` once the user said yes to it all.
    multi: Option<Vec<Queued>>,
    /// Lines after a failed one run on.
    pub continue_on_error: bool,
    /// [`ConsoleTab::next_line`] is taking a line; `take_again`: the line
    /// asked for the next one.
    taking: bool,
    take_again: bool,
    docs: Option<Arc<CommandDocs>>,
    reading_docs: Option<Task<()>>,
    scroll: ScrollHandle,
    ticking: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ConsoleTab {
    pub fn new(
        target: Target,
        text: &str,
        connections: Entity<Connections>,
        navigator: WeakEntity<Navigator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let db = database_of(&target);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(true)
                .soft_wrap(false)
                .default_value(text.to_string())
                .placeholder("One command per line, as redis-cli reads it: HGETALL key")
        });
        let words = editor.update(cx, |editor, cx| {
            editor.create_range_decorations_collection(Vec::new(), cx)
        });
        let tab = cx.entity().downgrade();
        editor.update(cx, |editor, _| {
            editor.lsp_mut().completion_provider =
                Some(Rc::new(ConsoleCompletion { tab }) as Rc<dyn CompletionProvider>);
        });
        // A text set from outside (the history, a restore) emits no change:
        // the marks follow the editor's every notification, set only when
        // they differ.
        let marks = cx.observe(&editor, |this: &mut Self, _, cx| this.mark_words(cx));
        let edits = cx.subscribe(&editor, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.mark_words(cx);
                cx.emit(ConsoleEvent::Changed);
            }
        });
        let status = cx.subscribe(&connections, |this: &mut Self, _, event, cx| {
            if let ConnectionsEvent::StatusChanged { id } = event
                && *id == this.target.connection
            {
                this.connection_changed(cx);
            }
        });
        let mut tab = Self {
            focus_handle: cx.focus_handle(),
            connections,
            navigator,
            target: Target {
                database: Some(db.to_string()),
                ..target
            },
            db,
            editor,
            words,
            door: None,
            blocks: Vec::new(),
            drawn: BLOCKS_SHOWN,
            run: None,
            multi: None,
            continue_on_error: false,
            taking: false,
            take_again: false,
            docs: None,
            reading_docs: None,
            scroll: ScrollHandle::new(),
            ticking: None,
            _subscriptions: vec![edits, status, marks],
        };
        tab.mark_words(cx);
        tab.read_docs(cx);
        tab
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    #[cfg(test)]
    pub fn database(&self) -> u32 {
        self.db
    }

    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    /// The editor's text, as typed.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text().to_string()
    }

    /// The text kept for the next launch: its passwords masked.
    pub fn stored_text(&self, cx: &App) -> String {
        mask_text(&self.text(cx))
    }

    fn connection_name(&self, cx: &App) -> String {
        self.connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.name.clone())
            .unwrap_or_default()
    }

    pub fn title(&self, cx: &App) -> SharedString {
        SharedString::from(format!(
            "Console — {} · db{}",
            self.connection_name(cx),
            self.db
        ))
    }

    /// Whether a run is going on.
    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// Whether the console's connection has a command in flight: what the
    /// Stop button follows.
    pub fn command_in_flight(&self) -> bool {
        self.door
            .as_ref()
            .is_some_and(|(_, door)| door.is_running())
    }

    /// The status bar: the connection, the database, read-only; the server
    /// is added by the window, from `HELLO`.
    pub fn status(&self, cx: &App) -> TabStatus {
        let last = self.blocks.last();
        TabStatus {
            connection: Some(self.connection_name(cx)).filter(|name| !name.is_empty()),
            read_only: self.read_only(cx),
            database: Some(format!("db{}", self.db)),
            transaction: match self.multi {
                Some(_) => TxState::Open,
                None => TxState::Idle,
            },
            running: self.running(),
            rows: None,
            elapsed: last.and_then(|block| block.elapsed),
            notices: 0,
            pending: 0,
        }
    }

    /// Where its writes go: its connection and database.
    fn place(&self) -> edit::Where {
        edit::Where {
            connections: self.connections.clone(),
            connection: self.target.connection.clone(),
            db: self.db,
        }
    }

    /// Whether the console's connection is read-only (its switch).
    pub fn read_only(&self, cx: &App) -> bool {
        super::connection_read_only(&self.connections, &self.target.connection, cx)
    }

    fn reader(&self, cx: &App) -> Result<Reader, String> {
        let connections = self.connections.read(cx);
        if !matches!(
            connections.status(&self.target.connection),
            Status::Connected { .. }
        ) {
            return Err(NOT_OPEN.into());
        }
        connections
            .meta_session(&self.target.connection)
            .and_then(Reader::new)
            .ok_or_else(|| NOT_OPEN.into())
    }

    /// Reads the server's documentation once per session, for completion;
    /// a server without it completes command names only.
    fn read_docs(&mut self, cx: &mut Context<Self>) {
        let Ok(reader) = self.reader(cx) else {
            return;
        };
        // A session's address alone could be reused by another
        // connection's session once it is dropped.
        let key = (self.target.connection.clone(), session_key(&reader));
        if let Some(docs) = cx
            .try_global::<DocsCache>()
            .and_then(|cache| cache.0.get(&key))
        {
            self.docs = Some(docs.clone());
            return;
        }
        let reading = bridge::spawn(cx, reader.docs(self.db));
        self.reading_docs = Some(cx.spawn(async move |this, cx| {
            let docs = Arc::new(reading.await.unwrap_or_default());
            let _ = this.update(cx, |this, cx| {
                cx.default_global::<DocsCache>().0.insert(key, docs.clone());
                this.docs = Some(docs);
                this.reading_docs = None;
            });
        }));
    }

    /// The connection was closed or opened again: a console connection of
    /// the old session is closed (off the UI thread).
    fn connection_changed(&mut self, cx: &mut Context<Self>) {
        let current = self.reader(cx).ok();
        let stale = self.door.as_ref().is_some_and(|(reader, _)| {
            current
                .as_ref()
                .is_none_or(|current| !current.same_session(reader))
        });
        if stale && let Some((_, door)) = self.door.take() {
            bridge::spawn(cx, door.close()).detach();
        }
        // A transaction kept here goes with the connection it was for.
        if stale || current.is_none() {
            self.multi = None;
        }
        if current.is_some() && self.docs.is_none() {
            self.read_docs(cx);
        }
        cx.notify();
    }

    /// Closes the console's connection (the tab closes).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.run = None;
        self.multi = None;
        if let Some((_, door)) = self.door.take() {
            bridge::spawn(cx, door.close()).detach();
        }
    }

    /// Opens the console on database `db` instead: a new connection there,
    /// never `SELECT` (the old one is closed).
    pub fn set_database(&mut self, db: u32, cx: &mut Context<Self>) {
        if db == self.db || self.running() {
            return;
        }
        if let Some((_, door)) = self.door.take() {
            bridge::spawn(cx, door.close()).detach();
        }
        // An open transaction was for the other database: dropped, unsent.
        self.multi = None;
        self.db = db;
        self.target.database = Some(db.to_string());
        cx.emit(ConsoleEvent::Changed);
        cx.notify();
    }

    /// The databases the picker offers: as many as the tree lists, else 16.
    fn database_count(&self, cx: &App) -> u32 {
        self.navigator
            .upgrade()
            .and_then(|navigator| {
                let navigator = navigator.read(cx);
                let tree = navigator.redis_tree(&self.target.connection)?;
                u32::try_from(tree.databases().len()).ok()
            })
            .filter(|count| *count > 0)
            .unwrap_or(16)
    }

    /// Empties the results.
    /// Draws [`BLOCKS_SHOWN`] more of the earlier lines' blocks.
    pub fn show_earlier(&mut self, cx: &mut Context<Self>) {
        self.drawn += BLOCKS_SHOWN;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        self.blocks.clear();
        self.drawn = BLOCKS_SHOWN;
        cx.notify();
    }

    // Running -----------------------------------------------------------------

    /// Runs the line at the cursor, or the lines the selection touches.
    pub fn run_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let editor = self.editor.read(cx);
            (editor.text().to_string(), editor.selected_range())
        };
        let lines = lines_in(&text, selection);
        self.run_lines(lines, window, cx);
    }

    /// Runs every line, in order.
    pub fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let lines = text.split('\n').map(str::to_string).collect();
        self.run_lines(lines, window, cx);
    }

    /// Runs `lines` (blank ones skipped), in order, stopping at the first
    /// that fails unless "continue on error" is ticked.
    pub fn run_lines(&mut self, lines: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let lines: Vec<Line> = lines
            .into_iter()
            .filter(|line| !line.trim().is_empty())
            .map(|text| Line { text })
            .collect();
        if lines.is_empty() {
            return;
        }
        let ask_first = self.environment_rules(cx).confirm_execute;
        let shown: Vec<String> = lines.iter().map(|line| mask_line(&line.text)).collect();
        self.run = Some(Run {
            lines,
            next: 0,
            stopped: false,
            block: None,
            _task: None,
        });
        self.tick(cx);
        if !ask_first {
            self.next_line(window, cx);
            return;
        }
        // The environment confirms every run (its rules), as a query tab's.
        let view = cx.entity().downgrade();
        let declined = view.clone();
        let confirmation = self.confirmation(
            "Run these commands?",
            "The connection's environment asks before every run.".into(),
            shown.join("\n"),
            cx,
        );
        sql_confirm::open_or_decline(
            confirmation,
            window,
            cx,
            move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.next_line(window, cx));
            },
            move |cx| {
                let _ = declined.update(cx, |this, cx| {
                    this.run = None;
                    cx.notify();
                });
            },
        );
    }

    fn environment_rules(&self, cx: &App) -> environment::EnvironmentRules {
        let id = self
            .connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.environment.clone())
            .unwrap_or_default();
        environment::environment(&AppState::get(cx).settings.environments, &id)
            .rules
            .clone()
    }

    fn confirmation(
        &self,
        title: &str,
        explanation: String,
        statement: String,
        cx: &App,
    ) -> Confirmation {
        let config = self
            .connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.clone());
        Confirmation {
            title: title.into(),
            explanation,
            statement: Statement::Fixed(statement),
            action: "Run",
            destructive: false,
            connection: self.connection_name(cx),
            environment: config
                .as_ref()
                .map(|config| config.environment.clone())
                .unwrap_or_default(),
            role: config.and_then(|config| config.role()),
            writes: false,
        }
    }

    /// Takes the next line of the run, and the ones after it that need no
    /// answer (a line queued in `MULTI`, refused, empty), in a loop: each
    /// asking for the next while one is taken only marks it (D-181: 10,000
    /// lines queued in a `MULTI` called themselves 10,000 deep and overflowed
    /// the stack).
    fn next_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.taking {
            self.take_again = true;
            return;
        }
        self.taking = true;
        loop {
            self.take_again = false;
            self.take_line(window, cx);
            if !self.take_again {
                break;
            }
        }
        self.taking = false;
    }

    /// One line of the run: read, checked by the door, asked about when it
    /// must be, then sent.
    fn take_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        if run.stopped || run.next >= run.lines.len() {
            self.end_run(cx);
            return;
        }
        let line = run.lines[run.next].text.clone();
        run.next += 1;
        let args = match cli_split(&line) {
            Ok(args) if !args.is_empty() => args,
            Ok(_) => return self.next_line(window, cx),
            Err(why) => {
                self.push(
                    Block::new(
                        mask_line(&line),
                        Outcome::Unreadable(format!(
                            "This line cannot be read as redis-cli reads it: {why}. Nothing was sent."
                        )),
                    ),
                    cx,
                );
                return self.after_line(true, window, cx);
            }
        };
        let shown = mask_line(&line);
        let reader = match self.reader(cx) {
            Ok(reader) => reader,
            Err(why) => {
                self.push(
                    Block::new(
                        shown,
                        Outcome::Failed {
                            message: why,
                            reading: None,
                        },
                    ),
                    cx,
                );
                return self.after_line(true, window, cx);
            }
        };
        let word = args[0].to_ascii_lowercase();
        if self.multi.is_some() || matches!(word.as_slice(), b"multi" | b"exec" | b"discard") {
            return self.in_transaction(reader, args, shown, window, cx);
        }
        match reader.gate(&args) {
            Gate::Runs => self.send(reader, Outgoing::Read(args), shown, window, cx),
            Gate::Refused(why) => self.refuse(shown, format!("Not sent: {why}"), window, cx),
            Gate::Asks { .. }
                if is_keys(&args) && self.environment_rules(cx).confirm_writes_twice =>
            {
                self.refuse(
                    shown,
                    format!("Not sent: {NO_KEYS_ON_PRODUCTION}"),
                    window,
                    cx,
                )
            }
            // `RENAME` over a key that exists replaces it: the ask says so
            // once the server said whether the new name is taken.
            Gate::Asks { why, writes } if is_rename(&args) => {
                let exists = bridge::spawn(
                    cx,
                    reader.run(self.db, vec![b"EXISTS".to_vec(), args[2].clone()]),
                );
                cx.spawn_in(window, async move |this, cx| {
                    let taken = exists.await;
                    let _ = this.update_in(cx, |this, window, cx| match taken {
                        Ok(RespValue::Int(found)) => {
                            let said = match found {
                                0 => format!(
                                    "No key is named {} yet.",
                                    KeyName(args[2].clone()).display()
                                ),
                                _ => format!(
                                    "A key named {} exists: RENAME replaces it, and its value is \
                                     lost.",
                                    KeyName(args[2].clone()).display()
                                ),
                            };
                            let line = Asked {
                                reader,
                                args,
                                shown,
                                why,
                                writes,
                                more: Some(said),
                            };
                            this.ask_line(line, window, cx)
                        }
                        Ok(_) | Err(_) => this.refuse(
                            shown,
                            "Not sent: Kerno could not check whether the new name is taken.".into(),
                            window,
                            cx,
                        ),
                    });
                })
                .detach();
            }
            Gate::Asks { why, writes } => {
                let line = Asked {
                    reader,
                    args,
                    shown,
                    why,
                    writes,
                    more: None,
                };
                self.ask_line(line, window, cx)
            }
        }
    }

    /// A line of a transaction (D-173): `MULTI` opens it here, each line
    /// after it is checked by the door and kept, `DISCARD` drops them, and
    /// `EXEC` asks once for them all, then sends `MULTI`, them and `EXEC`
    /// in one round trip. Nothing is sent before that yes: a declined or
    /// discarded transaction never reached the server. A line the door
    /// refuses discards the transaction, as the server's `EXECABORT`.
    fn in_transaction(
        &mut self,
        reader: Reader,
        args: Vec<Vec<u8>>,
        shown: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let word = args[0].to_ascii_lowercase();
        let upper = String::from_utf8_lossy(&word).to_ascii_uppercase();
        let gate = reader.gate(&args);
        let keys_here = is_keys(&args) && self.environment_rules(cx).confirm_writes_twice;
        let refused = match (&gate, word.as_slice(), self.multi.as_ref()) {
            (Gate::Refused(why), ..) => Some(format!("Not sent: {why}")),
            (_, b"multi", Some(_)) => Some(
                "Not sent: a transaction is already open (MULTI): EXEC or DISCARD it first."
                    .to_string(),
            ),
            (_, b"multi", None) if args.len() > 1 => {
                Some("Not sent: MULTI takes no argument.".to_string())
            }
            (_, b"exec" | b"discard", None) => Some(format!(
                "Not sent: {upper} without MULTI: no transaction is open."
            )),
            (_, b"exec" | b"discard", Some(_)) if args.len() > 1 => {
                Some(format!("Not sent: {upper} takes no argument."))
            }
            (_, b"watch", Some(_)) => Some(
                "Not sent: WATCH inside MULTI is not allowed (the server refuses it too): watch \
                 the keys before MULTI."
                    .to_string(),
            ),
            _ if keys_here => Some(format!("Not sent: {NO_KEYS_ON_PRODUCTION}")),
            _ => None,
        };
        if let Some(said) = refused {
            // A command refused inside the transaction ends it, as the
            // server would (EXECABORT); one refused before it changes nothing.
            let ends = !matches!(word.as_slice(), b"multi" | b"watch");
            let said = match self.multi.take_if(|_| ends) {
                Some(queued) => format!(
                    "{said} The transaction was discarded: none of its {} sent.",
                    plural(queued.len(), "queued command was", "queued commands were")
                ),
                None => said,
            };
            return self.refuse(shown, said, window, cx);
        }
        match word.as_slice() {
            b"multi" => {
                self.multi = Some(Vec::new());
                self.note(
                    shown,
                    "Transaction open: each line after this one is kept here and sent with \
                     MULTI and EXEC, in one go, once you said yes to EXEC. DISCARD drops them."
                        .into(),
                    window,
                    cx,
                );
            }
            b"discard" => {
                let queued = self.multi.take().unwrap_or_default();
                self.note(
                    shown,
                    format!(
                        "Discarded: {} never sent.",
                        plural(queued.len(), "queued command", "queued commands")
                    ),
                    window,
                    cx,
                );
            }
            b"exec" if self.multi.as_ref().is_some_and(Vec::is_empty) => {
                self.multi = None;
                self.note(
                    shown,
                    "Nothing was queued: the transaction is closed, and nothing was sent.".into(),
                    window,
                    cx,
                );
            }
            b"exec" => self.ask_exec(reader, shown, window, cx),
            _ => {
                let writes = matches!(gate, Gate::Asks { writes: true, .. });
                if let Some(queue) = self.multi.as_mut() {
                    queue.push(Queued { args, writes });
                }
                self.note(
                    shown,
                    "Queued: sent with EXEC, once you said yes to it.".into(),
                    window,
                    cx,
                );
            }
        }
    }

    /// Asks once for the whole transaction: `MULTI`, every queued command
    /// and `EXEC`, as they will be sent. A no keeps it open.
    fn ask_exec(
        &mut self,
        reader: Reader,
        shown: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queued = self.multi.as_deref().unwrap_or_default();
        let writes = queued.iter().any(|queued| queued.writes);
        let count = queued.len();
        let mut commands = vec![vec![b"MULTI".to_vec()]];
        commands.extend(queued.iter().map(|queued| queued.args.clone()));
        commands.push(vec![b"EXEC".to_vec()]);
        let config = self
            .connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.clone());
        let question = Question {
            title: "Run this transaction?".into(),
            explanation: format!(
                "Kerno sends MULTI, the {} and EXEC in one go: the server runs them one after the \
                 other, no other client's command between them. If a key this console WATCHed \
                 changed meanwhile, EXEC runs none of them. Redis has no undo: what ran stays.",
                plural(count, "queued command", "queued commands")
            ),
            commands,
            action: "Run",
            destructive: writes,
            writes,
            connection: self.connection_name(cx),
            environment: (config.as_ref())
                .map(|config| config.environment.clone())
                .unwrap_or_default(),
            role: config.and_then(|config| config.role()),
        };
        let view = cx.entity().downgrade();
        let declined = view.clone();
        let refused = shown.clone();
        let asked_twice = edit::asks_twice(&self.place(), cx);
        super::ask(
            question,
            window,
            cx,
            move |yes, window, cx| {
                let (reader, shown) = (reader.clone(), shown.clone());
                let _ = view.update(cx, |this, cx| {
                    let place = this.place();
                    if let Some(why) = edit::changed_since(&place, &reader, asked_twice, writes, cx)
                    {
                        this.multi = None;
                        return this.refuse(shown, format!("Not sent: {why}"), window, cx);
                    }
                    this.multi = None;
                    this.send(reader, Outgoing::Transaction(yes), shown, window, cx)
                });
            },
            move |cx| {
                let _ = declined.update(cx, |this, cx| {
                    // The transaction stays open: EXEC again, or DISCARD.
                    this.push(Block::new(refused, Outcome::Declined), cx);
                    this.end_run(cx);
                });
            },
        );
    }

    /// A line kept or done here, nothing sent: its block and the history.
    fn note(&mut self, shown: String, said: String, window: &mut Window, cx: &mut Context<Self>) {
        self.record(&shown, HistoryStatus::Ok, None, None, cx);
        self.push(Block::new(shown, Outcome::Queued(said)), cx);
        cx.emit(ConsoleEvent::Changed);
        self.after_line(false, window, cx);
    }

    /// The number of commands an open transaction keeps; `None` when none
    /// is open: what closing the tab asks about.
    pub fn queued(&self) -> Option<usize> {
        self.multi.as_ref().map(Vec::len)
    }

    /// A line never sent, and why: its block, the history, the run's end
    /// unless it goes on after a failure.
    fn refuse(&mut self, shown: String, said: String, window: &mut Window, cx: &mut Context<Self>) {
        self.record(&shown, HistoryStatus::Error, Some(said.clone()), None, cx);
        self.push(Block::new(shown, Outcome::Refused(said)), cx);
        self.after_line(true, window, cx);
    }

    /// Asks before a line the door does not let run as it is: the line as
    /// it will be sent, what the server says the command does, why it asks
    /// (D-173). A no ends the run.
    fn ask_line(&mut self, line: Asked, window: &mut Window, cx: &mut Context<Self>) {
        let Asked {
            reader,
            args,
            shown,
            why,
            writes,
            more,
        } = line;
        let summary = self
            .docs
            .as_ref()
            .and_then(|docs| docs.get(&String::from_utf8_lossy(&args[0])))
            .map(|doc| doc.summary.trim().to_string())
            .filter(|summary| !summary.is_empty());
        let mut explanation: Vec<String> = summary.into_iter().collect();
        explanation.push(format!("{}.", capitalized(&why)));
        explanation.extend(more);
        if writes {
            explanation.push("Redis has no undo: once sent, it is done.".into());
        }
        let config = self
            .connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.clone());
        let question = Question {
            title: match writes {
                true => "Send this write?".into(),
                false => "Run this command?".into(),
            },
            explanation: explanation.join(" "),
            commands: vec![args],
            action: if writes { "Send" } else { "Run" },
            destructive: writes,
            writes,
            connection: self.connection_name(cx),
            environment: (config.as_ref())
                .map(|config| config.environment.clone())
                .unwrap_or_default(),
            role: config.and_then(|config| config.role()),
        };
        let view = cx.entity().downgrade();
        let declined = view.clone();
        let refused = shown.clone();
        let asked_twice = edit::asks_twice(&self.place(), cx);
        super::ask(
            question,
            window,
            cx,
            move |yes, window, cx| {
                let (reader, shown) = (reader.clone(), shown.clone());
                let _ = view.update(cx, |this, cx| {
                    // The connection or its environment may have changed
                    // while the dialog was open.
                    let place = this.place();
                    if let Some(why) = edit::changed_since(&place, &reader, asked_twice, writes, cx)
                    {
                        return this.refuse(shown, format!("Not sent: {why}"), window, cx);
                    }
                    this.send(reader, Outgoing::Write(yes), shown, window, cx)
                });
            },
            move |cx| {
                let _ = declined.update(cx, |this, cx| {
                    this.push(Block::new(refused, Outcome::Declined), cx);
                    // A no ends the run: what came after may need it.
                    this.end_run(cx);
                });
            },
        );
    }

    /// Sends a line on the console's connection: its block shown at once,
    /// the connection opened first when there is none (or when the session
    /// it came from is gone), so that Stop can reach it.
    fn send(
        &mut self,
        reader: Reader,
        outgoing: Outgoing,
        shown: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.run.is_none() {
            return;
        }
        let index = self.push(Block::new(shown, Outcome::Running), cx);
        if let Some(run) = self.run.as_mut() {
            run.block = Some(index);
        }
        self.send_on(reader, outgoing, index, window, cx);
    }

    fn send_on(
        &mut self,
        reader: Reader,
        outgoing: Outgoing,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = self.blocks[index].started;
        let open = match &self.door {
            Some((opened, door)) if opened.same_session(&reader) && door.database() == self.db => {
                Some(door.clone())
            }
            _ => None,
        };
        let task = match open {
            Some(door) => {
                // What is kept of the reply is chosen off the UI thread.
                let work = match outgoing {
                    Outgoing::Read(args) => bridge::spawn(cx, kept_reply(door.run(args))),
                    Outgoing::Write(yes) => bridge::spawn(cx, kept_reply(door.write(yes))),
                    Outgoing::Transaction(yes) => {
                        bridge::spawn(cx, kept_reply(door.transaction(yes)))
                    }
                };
                cx.spawn_in(window, async move |this, cx| {
                    let reply = work.await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        let failed = this.finish(index, reply, started.elapsed(), cx);
                        this.after_line(failed, window, cx);
                    });
                })
            }
            None => {
                if let Some((_, old)) = self.door.take() {
                    bridge::spawn(cx, old.close()).detach();
                }
                let opening = bridge::spawn(cx, reader.open_console(self.db));
                cx.spawn_in(window, async move |this, cx| {
                    let opened = opening.await;
                    let _ = this.update_in(cx, |this, window, cx| match opened {
                        Ok(door) if this.run.is_none() => {
                            bridge::spawn(cx, door.close()).detach();
                        }
                        Ok(door) => {
                            this.door = Some((reader.clone(), door));
                            if this.run.as_ref().is_some_and(|run| run.stopped) {
                                let said = "Stopped before it was sent.".to_string();
                                this.finish(index, Err(Error::Cancelled), started.elapsed(), cx);
                                if let Some(block) = this.blocks.get_mut(index) {
                                    block.outcome = Outcome::Stopped(said);
                                }
                                this.after_line(true, window, cx);
                            } else {
                                this.send_on(reader, outgoing, index, window, cx);
                            }
                        }
                        Err(error) => {
                            let failed = this.finish(index, Err(error), started.elapsed(), cx);
                            this.after_line(failed, window, cx);
                        }
                    });
                })
            }
        };
        if let Some(run) = self.run.as_mut() {
            run._task = Some(task);
        }
        cx.notify();
    }

    /// Writes the reply or the error into the block; `true` when it failed.
    fn finish(
        &mut self,
        index: usize,
        reply: kerno_core::Result<(RespValue, Option<String>)>,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) -> bool {
        let config = self
            .connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.clone());
        let Some(block) = self.blocks.get_mut(index) else {
            return true;
        };
        block.elapsed = Some(elapsed);
        let (outcome, status, error) = match reply {
            Ok((value, cut)) => {
                block.cut = cut;
                (Outcome::Reply(value), HistoryStatus::Ok, None)
            }
            Err(Error::Cancelled) => {
                let said = "Stopped: nothing came back.".to_string();
                (
                    Outcome::Stopped(said.clone()),
                    HistoryStatus::Cancelled,
                    Some(said),
                )
            }
            Err(error) => {
                let (message, reading) = reading_of(&error, config.as_ref());
                (
                    Outcome::Failed {
                        message: message.clone(),
                        reading,
                    },
                    HistoryStatus::Error,
                    Some(message),
                )
            }
        };
        let failed = !matches!(outcome, Outcome::Reply(_));
        block.outcome = outcome;
        let line = block.line.clone();
        self.record(&line, status, error, Some(elapsed), cx);
        cx.notify();
        failed
    }

    /// After a line: the next one, unless it failed and the run stops there.
    fn after_line(&mut self, failed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(run) = self.run.as_mut() {
            run.block = None;
            if failed && !self.continue_on_error {
                run.stopped = true;
            }
        }
        self.next_line(window, cx);
    }

    fn end_run(&mut self, cx: &mut Context<Self>) {
        self.run = None;
        self.ticking = None;
        cx.emit(ConsoleEvent::Changed);
        cx.notify();
    }

    /// Adds a block at the bottom, shown; its index.
    fn push(&mut self, block: Block, cx: &mut Context<Self>) -> usize {
        self.blocks.push(block);
        self.scroll.scroll_to_bottom();
        cx.notify();
        self.blocks.len() - 1
    }

    /// Redraws while a run goes on: its time, and the Stop button, which
    /// shows while the console's connection runs a command.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        }));
    }

    /// Stop (Cmd+.): no line after the one in flight, and that one stopped
    /// as the server allows ([`ConsoleDoor::stop`]); what it did is said in
    /// its block.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        run.stopped = true;
        let Some(index) = run.block else {
            cx.notify();
            return;
        };
        let Some((_, door)) = self.door.clone() else {
            cx.notify();
            return;
        };
        let stopping = bridge::spawn(cx, door.stop());
        cx.spawn(async move |this, cx| {
            let outcome = stopping.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(block) = this.blocks.get_mut(index) {
                    block.stop = Some(outcome);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Adds the line to the connection's history (off the UI thread): its
    /// passwords already masked, and the server's message left out when it
    /// held one (an unknown command quotes its arguments).
    fn record(
        &self,
        line: &str,
        status: HistoryStatus,
        error: Option<String>,
        elapsed: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        let masked = line.contains(kerno_core::keyvalue::MASK);
        let entry = HistoryEntry {
            id: 0,
            connection_id: self.target.connection.clone(),
            database: Some(self.db.to_string()),
            sql: line.to_string(),
            started_at_ms: now_ms(),
            duration_ms: elapsed.map_or(0, |elapsed| elapsed.as_millis() as i64),
            status,
            row_count: None,
            error: error.filter(|_| !masked),
        };
        let storage = AppState::get(cx).storage.clone();
        bridge::spawn_blocking(cx, move || {
            if let Err(error) = storage.add_history(&entry, kerno_core::sql::LexRules::POSTGRES) {
                tracing::warn!(%error, "the console's line was not added to the history");
            }
        })
        .detach();
    }

    /// Puts `line` on a new line at the end of the editor (from the history).
    pub fn append_line(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = self.text(cx);
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(line);
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.mark_words(cx);
        cx.emit(ConsoleEvent::Changed);
    }

    // The editor ----------------------------------------------------------------

    /// Highlights the command word of each line.
    fn mark_words(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let ranges = command_words(&text);
        if self.words.get_ranges(cx) == ranges {
            return;
        }
        let color = cx.theme().primary.opacity(0.22);
        let marks = ranges
            .into_iter()
            .map(|range| {
                input::RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        self.words.set(marks, cx);
    }

    /// The command words highlighted; for tests.
    #[cfg(test)]
    pub fn marked_words(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.words.get_ranges(cx)
    }

    /// What completion offers for the text before the cursor, `before`:
    /// the range of the word it replaces (bytes of `before`) and the items,
    /// each `(label, detail, insert)`.
    pub fn completions_for(
        &self,
        before: &str,
        cx: &App,
    ) -> (std::ops::Range<usize>, Vec<(String, String, String)>) {
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        let line = &before[line_start..];
        let word_start = line
            .rfind(|c: char| c.is_ascii_whitespace())
            .map_or(0, |at| at + 1);
        let typed = &line[word_start..];
        let range = line_start + word_start..before.len();
        let words: Vec<&str> = line[..word_start].split_ascii_whitespace().collect();
        let docs = self.docs.clone().unwrap_or_default();
        let reader = self.reader(cx).ok();
        let starts = |name: &str| {
            name.len() >= typed.len()
                && name.as_bytes()[..typed.len()].eq_ignore_ascii_case(typed.as_bytes())
        };
        let items = match words.as_slice() {
            [] => {
                let names = match docs.is_empty() {
                    true => reader
                        .as_ref()
                        .map(Reader::command_names)
                        .unwrap_or_default(),
                    false => docs.names(),
                };
                names
                    .into_iter()
                    .filter(|name| starts(name))
                    .map(|name| {
                        let detail = docs.get(&name).map(hint_of).unwrap_or_default();
                        (name.clone(), detail, name)
                    })
                    .collect()
            }
            [command]
                if docs
                    .get(command)
                    .is_some_and(|doc| !doc.subcommands.is_empty()) =>
            {
                let doc = docs.get(command).expect("checked");
                doc.subcommands
                    .iter()
                    .filter(|sub| starts(sub))
                    .map(|sub| {
                        let detail = docs
                            .get(&format!("{command}|{sub}"))
                            .map(hint_of)
                            .unwrap_or_default();
                        (sub.clone(), detail, sub.clone())
                    })
                    .collect()
            }
            _ => {
                let args: Vec<Vec<u8>> = words.iter().map(|w| w.as_bytes().to_vec()).collect();
                let at_key = reader
                    .as_ref()
                    .is_some_and(|reader| reader.is_key_at(&args, words.len()));
                match at_key {
                    true => self.key_names(typed, cx),
                    false => Vec::new(),
                }
            }
        };
        (range, items)
    }

    /// Key names the tree has read in this database that start with
    /// `typed`, quoted as redis-cli reads them; at most 100.
    fn key_names(&self, typed: &str, cx: &App) -> Vec<(String, String, String)> {
        let Some(navigator) = self.navigator.upgrade() else {
            return Vec::new();
        };
        let navigator = navigator.read(cx);
        let Some(database) = navigator
            .redis_tree(&self.target.connection)
            .and_then(|tree| tree.database(self.db))
        else {
            return Vec::new();
        };
        let mut names: Vec<String> = database
            .names()
            .map(cli_quote)
            .filter(|quoted| {
                quoted.starts_with(typed) || quoted.trim_start_matches('"').starts_with(typed)
            })
            .collect();
        names.sort();
        names.truncate(100);
        names
            .into_iter()
            .map(|name| (name.clone(), "key".to_string(), name))
            .collect()
    }

    /// The command at the cursor and its arguments, from the server's
    /// documentation: the line under the editor.
    pub fn hint(&self, cx: &App) -> Option<String> {
        let docs = self.docs.as_ref()?;
        let editor = self.editor.read(cx);
        let text = editor.text().to_string();
        let cursor = editor.cursor().min(text.len());
        let start = text[..cursor].rfind('\n').map_or(0, |at| at + 1);
        let end = text[cursor..]
            .find('\n')
            .map_or(text.len(), |at| cursor + at);
        let words: Vec<&str> = text[start..end].split_ascii_whitespace().collect();
        let command = words.first()?;
        let doc = docs.get(command)?;
        match words.get(1) {
            Some(sub) if !doc.subcommands.is_empty() => {
                let full = format!("{command}|{sub}");
                let sub_doc = docs.get(&full)?;
                Some(format!(
                    "{} {} {} — {}",
                    command.to_ascii_uppercase(),
                    sub.to_ascii_uppercase(),
                    sub_doc.arguments,
                    sub_doc.summary
                ))
            }
            _ => Some(format!(
                "{} {} — {}",
                command.to_ascii_uppercase(),
                doc.arguments,
                doc.summary
            )),
        }
    }

    // Replies -------------------------------------------------------------------

    /// The rows of block `index`'s reply as they are shown.
    pub fn rows(&self, index: usize) -> Vec<NodeRow> {
        match self.blocks.get(index) {
            Some(Block {
                outcome: Outcome::Reply(value),
                toggled,
                shown,
                ..
            }) => rows(value, toggled, shown),
            _ => Vec::new(),
        }
    }

    /// Opens or closes a node.
    pub fn toggle(&mut self, index: usize, path: Vec<usize>, cx: &mut Context<Self>) {
        if let Some(block) = self.blocks.get_mut(index)
            && !block.toggled.remove(&path)
        {
            block.toggled.insert(path);
        }
        cx.notify();
    }

    /// Shows more children of a node.
    pub fn show_more(&mut self, index: usize, path: Vec<usize>, cx: &mut Context<Self>) {
        if let Some(block) = self.blocks.get_mut(index) {
            *block.shown.entry(path).or_insert(CHILDREN_SHOWN) += CHILDREN_SHOWN;
        }
        cx.notify();
    }

    /// A node of block `index`'s reply, copied `how`.
    pub fn copy_text(&self, index: usize, path: &[usize], how: CopyAs) -> Option<String> {
        let Outcome::Reply(value) = &self.blocks.get(index)?.outcome else {
            return None;
        };
        let node = node_at(value, path)?;
        Some(match how {
            CopyAs::Text => as_text(node),
            CopyAs::Json => serde_json::to_string_pretty(&as_json(node)).unwrap_or_default(),
            CopyAs::Cli => as_cli(node),
        })
    }
}

/// The database number a target names; 0 when it names none.
fn database_of(target: &Target) -> u32 {
    target
        .database
        .as_deref()
        .and_then(|db| db.parse().ok())
        .unwrap_or(0)
}

/// A key for the documentation of one session.
fn session_key(reader: &Reader) -> usize {
    reader.session_key()
}

/// The documentation read once per session (D-171), shared by its consoles.
#[derive(Default)]
struct DocsCache(HashMap<(String, usize), Arc<CommandDocs>>);

impl gpui_kit::Global for DocsCache {}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// The lines the selection touches, or the cursor's line.
fn lines_in(text: &str, selection: std::ops::Range<usize>) -> Vec<String> {
    let start = text[..selection.start.min(text.len())]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let end = selection.end.min(text.len());
    // A selection that ends at the start of a line leaves that line out.
    let end = match end > selection.start && text[..end].ends_with('\n') {
        true => end - 1,
        false => text[end..].find('\n').map_or(text.len(), |at| end + at),
    };
    text[start..end.max(start)]
        .split('\n')
        .map(str::to_string)
        .collect()
}

/// The first word of each line, as byte ranges.
fn command_words(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let start = line.len() - line.trim_start().len();
        let word = line[start..]
            .find(|c: char| c.is_ascii_whitespace())
            .map_or(line.len(), |end| start + end);
        if word > start {
            ranges.push(at + start..at + word);
        }
        at += line.len() + 1;
    }
    ranges
}

/// A line as it is shown and stored, read or not: its passwords masked, by
/// the one rule the tab's stored text follows too (`mask_text`, D-179).
fn mask_line(line: &str) -> String {
    mask_text(line.trim())
}

fn is_rename(args: &[Vec<u8>]) -> bool {
    args.len() == 3 && args[0].eq_ignore_ascii_case(b"rename")
}

fn is_keys(args: &[Vec<u8>]) -> bool {
    args.first()
        .is_some_and(|word| word.eq_ignore_ascii_case(b"keys"))
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A command's hint: its arguments and what it does.
fn hint_of(doc: &kerno_core::keyvalue::CommandDoc) -> String {
    match doc.arguments.is_empty() {
        true => doc.summary.clone(),
        false => format!("{} — {}", doc.arguments, doc.summary),
    }
}

/// An error as the console says it: the server's message, then its plain
/// reading when `error::explain` has one. A command the user may not run
/// gets the console's own next step (explain's speaks of connecting).
pub fn reading_of(
    error: &Error,
    config: Option<&kerno_core::config::ConnectionConfig>,
) -> (String, Option<String>) {
    let message = match error {
        // A line that writes may have run (K90 review, D-179).
        Error::Closed(_) => format!(
            "The connection to the server was lost ({}). If this line writes, Kerno cannot tell \
             whether the server ran it: read before you run it again. The next line opens a new \
             connection; if the server is gone, reconnect it from its row in the sidebar.",
            describe(error)
        ),
        Error::ReadOnly(why) | Error::Unsupported(why) => format!("Not sent: {why}"),
        Error::Asks(why) => format!("Not sent without your yes: {why}."),
        other => describe(other).to_string(),
    };
    let Some(config) = config else {
        return (message, None);
    };
    let explained = explain(&error.to_string(), config);
    if explained.headline.trim() == explained.raw.trim()
        || explained.headline.trim() == message.trim()
    {
        return (message, None);
    }
    let next = match explained.kind {
        FailureKind::NotAllowed => "Ask the server's administrator for this permission, or \
                                    connect as a user who has it."
            .to_string(),
        _ => explained.next_step,
    };
    let reading = match next.is_empty() {
        true => explained.headline,
        false => format!("{} {next}", explained.headline),
    };
    (message, Some(reading))
}

// The reply tree ------------------------------------------------------------------

/// One row of a reply's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    pub depth: usize,
    /// Where it is: the index of each child from the root.
    pub path: Vec<usize>,
    /// Its place in its parent (`1)`, a map's key), with its separator.
    pub prefix: String,
    /// Its type and its value or count.
    pub text: String,
    /// `Some(open)` for a node with children.
    pub open: Option<bool>,
    /// A "show more" row: how many children of `path` are not shown.
    pub more: Option<usize>,
}

/// A child of a node: a value, or a line of a verbatim text.
enum Child<'a> {
    Value(&'a RespValue),
    Line(&'a str),
}

/// How many children `value` has.
fn child_count(value: &RespValue) -> usize {
    match value {
        RespValue::Array(items) | RespValue::Set(items) | RespValue::Push { data: items, .. } => {
            items.len()
        }
        RespValue::Map(pairs) => pairs.len(),
        RespValue::Attribute { attributes, .. } => 1 + attributes.len(),
        RespValue::Verbatim { text, .. } if text.contains('\n') => text.lines().count(),
        _ => 0,
    }
}

/// The first `limit` children of `value`, each with its prefix: a frame
/// lays out the ones shown, never all of a large reply's (D-181).
fn children(value: &RespValue, limit: usize) -> Vec<(String, Child<'_>)> {
    match value {
        RespValue::Array(items) | RespValue::Set(items) | RespValue::Push { data: items, .. } => {
            items
                .iter()
                .take(limit)
                .enumerate()
                .map(|(at, item)| (format!("{}) ", at + 1), Child::Value(item)))
                .collect()
        }
        RespValue::Map(pairs) => pairs
            .iter()
            .take(limit)
            .map(|(key, value)| (format!("{} → ", short(key)), Child::Value(value)))
            .collect(),
        RespValue::Attribute { data, attributes } => {
            let mut all = vec![("reply: ".to_string(), Child::Value(data.as_ref()))];
            all.extend(
                attributes.iter().map(|(key, value)| {
                    (format!("attribute {} → ", short(key)), Child::Value(value))
                }),
            );
            all.truncate(limit);
            all
        }
        RespValue::Verbatim { text, .. } if text.contains('\n') => text
            .lines()
            .take(limit)
            .enumerate()
            .map(|(at, line)| (format!("{:>4}  ", at + 1), Child::Line(line)))
            .collect(),
        _ => Vec::new(),
    }
}

/// The node at `path` below `value`.
fn node_at<'a>(value: &'a RespValue, path: &[usize]) -> Option<&'a RespValue> {
    let Some((&first, rest)) = path.split_first() else {
        return Some(value);
    };
    match children(value, first + 1).into_iter().nth(first)?.1 {
        Child::Value(child) => node_at(child, rest),
        Child::Line(_) => None,
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{} {many}", thousands(count as u64)),
    }
}

/// The reply `work` brings, as a block keeps it ([`kept`]).
async fn kept_reply(
    work: impl Future<Output = kerno_core::Result<RespValue>>,
) -> kerno_core::Result<(RespValue, Option<String>)> {
    work.await.map(kept)
}

/// What a block keeps of `value` (D-181): all of it, or, when it holds more
/// than [`KEPT_ITEMS`] items or [`KEPT_BYTES`] bytes of strings, its first
/// ones up to both bounds, with what was left out said and what to do.
/// The reply came whole from the server (the client reads it whole): the
/// bound is on what the console holds after, every block of its history.
pub fn kept(value: RespValue) -> (RespValue, Option<String>) {
    let (items, bytes) = size(&value);
    if items <= KEPT_ITEMS && bytes <= KEPT_BYTES {
        return (value, None);
    }
    let mut left = (KEPT_ITEMS, KEPT_BYTES);
    let value = cut(value, &mut left);
    let said = format!(
        "This reply holds {} and {} of strings: the console keeps its first {} and {} of it, \
         shown and copied. To read the rest, narrow the command: a range (LRANGE key 0 999, \
         GETRANGE), a COUNT, or a MATCH.",
        plural(items, "item", "items"),
        kerno_core::format::byte_size(bytes as u64),
        plural(KEPT_ITEMS - left.0, "item", "items"),
        kerno_core::format::byte_size((KEPT_BYTES - left.1) as u64),
    );
    (value, Some(said))
}

/// The items below `value` (each element, entry, member, attribute, at
/// every depth) and the bytes of its texts (strings, statuses, errors, big
/// numbers, a push's kind). Every kind of reply is named, none by a
/// catch-all: a kind added later must say its size here (D-181).
fn size(value: &RespValue) -> (usize, usize) {
    let mut total = (0, 0);
    let add = |total: &mut (usize, usize), child: &RespValue, counted: usize| {
        let (items, bytes) = size(child);
        total.0 += counted + items;
        total.1 += bytes;
    };
    let pairs = |total: &mut (usize, usize), pairs: &[(RespValue, RespValue)]| {
        for (key, value) in pairs {
            add(total, key, 1);
            add(total, value, 0);
        }
    };
    match value {
        RespValue::Array(items) | RespValue::Set(items) => {
            items.iter().for_each(|item| add(&mut total, item, 1))
        }
        RespValue::Push { kind, data } => {
            total.1 += kind.len();
            data.iter().for_each(|item| add(&mut total, item, 1))
        }
        RespValue::Map(entries) => pairs(&mut total, entries),
        RespValue::Attribute { data, attributes } => {
            pairs(&mut total, attributes);
            add(&mut total, data, 0);
        }
        RespValue::Bulk(bytes) => total.1 = bytes.len(),
        RespValue::Simple(text) | RespValue::BigNumber(text) => total.1 = text.len(),
        RespValue::Verbatim { format, text } => total.1 = format.len() + text.len(),
        RespValue::Error { code, message } => {
            total.1 = code.as_ref().map_or(0, String::len) + message.len()
        }
        RespValue::Nil
        | RespValue::Int(_)
        | RespValue::Okay
        | RespValue::Double(_)
        | RespValue::Boolean(_) => {}
    }
    total
}

/// `value` with what is past `left` (items, bytes) left out: every kind
/// named, as in [`size`].
fn cut(value: RespValue, left: &mut (usize, usize)) -> RespValue {
    let keep = |items: Vec<RespValue>, left: &mut (usize, usize)| {
        let mut kept = Vec::new();
        for item in items {
            if left.0 == 0 {
                break;
            }
            left.0 -= 1;
            kept.push(cut(item, left));
        }
        kept
    };
    let keep_pairs = |pairs: Vec<(RespValue, RespValue)>, left: &mut (usize, usize)| {
        let mut kept = Vec::new();
        for (key, value) in pairs {
            if left.0 == 0 {
                break;
            }
            left.0 -= 1;
            let key = cut(key, left);
            kept.push((key, cut(value, left)));
        }
        kept
    };
    match value {
        RespValue::Array(items) => RespValue::Array(keep(items, left)),
        RespValue::Set(items) => RespValue::Set(keep(items, left)),
        RespValue::Push { kind, data } => RespValue::Push {
            kind: cut_text(kind, left),
            data: keep(data, left),
        },
        RespValue::Map(pairs) => RespValue::Map(keep_pairs(pairs, left)),
        RespValue::Attribute { data, attributes } => {
            let attributes = keep_pairs(attributes, left);
            RespValue::Attribute {
                data: Box::new(cut(*data, left)),
                attributes,
            }
        }
        RespValue::Bulk(mut bytes) => {
            bytes.truncate(left.1);
            left.1 -= bytes.len();
            RespValue::Bulk(bytes)
        }
        RespValue::Verbatim { format, text } => RespValue::Verbatim {
            format: cut_text(format, left),
            text: cut_text(text, left),
        },
        RespValue::Simple(text) => RespValue::Simple(cut_text(text, left)),
        RespValue::BigNumber(digits) => RespValue::BigNumber(cut_text(digits, left)),
        RespValue::Error { code, message } => RespValue::Error {
            code: code.map(|code| cut_text(code, left)),
            message: cut_text(message, left),
        },
        RespValue::Nil => RespValue::Nil,
        RespValue::Int(number) => RespValue::Int(number),
        RespValue::Okay => RespValue::Okay,
        RespValue::Double(number) => RespValue::Double(number),
        RespValue::Boolean(yes) => RespValue::Boolean(yes),
    }
}

/// `text` cut at the bytes `left` allows, on a character's boundary.
fn cut_text(mut text: String, left: &mut (usize, usize)) -> String {
    let mut end = text.len().min(left.1);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    left.1 -= end;
    text
}

/// Bytes as the key browser shows them, cut at [`BYTES_SHOWN`] with what is
/// left said: a 512 MB string is never laid out.
pub fn cut_bytes(bytes: &[u8]) -> String {
    let mut end = bytes.len().min(BYTES_SHOWN);
    // A UTF-8 character cut in two is left out whole.
    if let Err(error) = std::str::from_utf8(&bytes[..end])
        && error.error_len().is_none()
        && end < bytes.len()
    {
        end = error.valid_up_to();
    }
    let shown = KeyName(bytes[..end].to_vec()).display();
    match bytes.len() - end {
        0 => format!("\"{shown}\""),
        left => format!(
            "\"{shown}\" … ({} not shown: copy it to get it whole)",
            plural(left, "byte", "bytes")
        ),
    }
}

/// A scalar's text, or a container's type and count.
pub fn summary(value: &RespValue) -> String {
    match value {
        RespValue::Nil => "(nil)".into(),
        RespValue::Int(number) => format!("(integer) {number}"),
        RespValue::Bulk(bytes) => cut_bytes(bytes),
        // A server's own words may quote a user's bytes (D-179).
        RespValue::Simple(text) => KeyName(text.as_bytes().to_vec()).display(),
        RespValue::Okay => "OK".into(),
        RespValue::Double(number) => format!("(double) {}", double(*number)),
        RespValue::Boolean(true) => "(true)".into(),
        RespValue::Boolean(false) => "(false)".into(),
        RespValue::BigNumber(digits) => format!("(big number) {digits}"),
        RespValue::Error { code, message } => {
            let message = KeyName(message.as_bytes().to_vec()).display();
            match code {
                Some(code) => format!("(error) {code} {message}"),
                None => format!("(error) {message}"),
            }
        }
        RespValue::Verbatim { format, text } if text.contains('\n') => {
            format!(
                "(verbatim {format}) {}",
                plural(text.lines().count(), "line", "lines")
            )
        }
        RespValue::Verbatim { format, text } => {
            format!("(verbatim {format}) {}", cut_bytes(text.as_bytes()))
        }
        RespValue::Array(items) if items.is_empty() => "(empty array)".into(),
        RespValue::Array(items) => format!("(array) {}", plural(items.len(), "item", "items")),
        RespValue::Set(items) if items.is_empty() => "(empty set)".into(),
        RespValue::Set(items) => format!("(set) {}", plural(items.len(), "member", "members")),
        RespValue::Map(pairs) if pairs.is_empty() => "(empty map)".into(),
        RespValue::Map(pairs) => format!("(map) {}", plural(pairs.len(), "entry", "entries")),
        RespValue::Push { kind, data } => {
            format!("(push: {kind}) {}", plural(data.len(), "item", "items"))
        }
        RespValue::Attribute { attributes, .. } => format!(
            "(reply with {})",
            plural(attributes.len(), "attribute", "attributes")
        ),
    }
}

/// A map key on one line.
fn short(key: &RespValue) -> String {
    summary(key)
}

/// A double as the server writes it: `inf`, `-inf`, `nan`, or the number.
fn double(number: f64) -> String {
    match number.is_nan() {
        true => "nan".into(),
        false => double_text(number),
    }
}

/// The rows of `value`'s tree: nodes to depth 2 open unless toggled, the
/// first [`CHILDREN_SHOWN`] children of each (more as `shown` says), then
/// a row saying how many are not shown.
pub fn rows(
    value: &RespValue,
    toggled: &HashSet<Vec<usize>>,
    shown: &HashMap<Vec<usize>, usize>,
) -> Vec<NodeRow> {
    let mut out = Vec::new();
    walk(value, String::new(), Vec::new(), toggled, shown, &mut out);
    out
}

fn walk(
    value: &RespValue,
    prefix: String,
    path: Vec<usize>,
    toggled: &HashSet<Vec<usize>>,
    shown: &HashMap<Vec<usize>, usize>,
    out: &mut Vec<NodeRow>,
) {
    let depth = path.len();
    let total = child_count(value);
    let open = (total > 0).then(|| (depth < 2) != toggled.contains(&path));
    out.push(NodeRow {
        depth,
        path: path.clone(),
        prefix,
        text: summary(value),
        open,
        more: None,
    });
    if open != Some(true) {
        return;
    }
    let limit = shown.get(&path).copied().unwrap_or(CHILDREN_SHOWN);
    for (at, (prefix, child)) in children(value, limit).into_iter().enumerate() {
        let mut child_path = path.clone();
        child_path.push(at);
        match child {
            Child::Value(child) => walk(child, prefix, child_path, toggled, shown, out),
            Child::Line(line) => out.push(NodeRow {
                depth: depth + 1,
                path: child_path,
                prefix,
                text: cut_bytes(line.as_bytes()).trim_matches('"').to_string(),
                open: None,
                more: None,
            }),
        }
    }
    if total > limit {
        out.push(NodeRow {
            depth: depth + 1,
            path,
            prefix: String::new(),
            text: String::new(),
            open: None,
            more: Some(total - limit),
        });
    }
}

/// The node as `redis-cli` prints it, whole.
pub fn as_text(value: &RespValue) -> String {
    let mut out = String::new();
    text_into(value, 0, &mut out);
    out
}

fn text_into(value: &RespValue, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match value {
        RespValue::Bulk(bytes) => {
            out.push_str(&format!("\"{}\"\n", KeyName(bytes.clone()).display()))
        }
        RespValue::Verbatim { text, .. } => {
            out.push_str(text);
            out.push('\n');
        }
        _ if child_count(value) == 0 => {
            out.push_str(&summary(value));
            out.push('\n');
        }
        _ => {
            out.push_str(&summary(value));
            out.push('\n');
            for (prefix, child) in children(value, usize::MAX) {
                out.push_str(&pad);
                out.push_str("  ");
                out.push_str(&prefix);
                match child {
                    Child::Value(child) => text_into(child, indent + 2, out),
                    Child::Line(line) => {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            }
        }
    }
}

/// The node as JSON: strings that are not UTF-8 escaped as the key browser
/// shows them, a map with text keys an object, `inf` and `nan` as text.
pub fn as_json(value: &RespValue) -> serde_json::Value {
    use serde_json::Value as Json;
    let text = |bytes: &[u8]| match std::str::from_utf8(bytes) {
        Ok(text) => Json::String(text.to_string()),
        Err(_) => Json::String(KeyName(bytes.to_vec()).display()),
    };
    match value {
        RespValue::Nil => Json::Null,
        RespValue::Int(number) => Json::from(*number),
        RespValue::Bulk(bytes) => text(bytes),
        RespValue::Simple(simple) => Json::String(simple.clone()),
        RespValue::Okay => Json::String("OK".into()),
        RespValue::Double(number) => serde_json::Number::from_f64(*number)
            .map_or_else(|| Json::String(double(*number)), Json::Number),
        RespValue::Boolean(flag) => Json::Bool(*flag),
        RespValue::Verbatim { text, .. } => Json::String(text.clone()),
        RespValue::BigNumber(digits) => Json::String(digits.clone()),
        RespValue::Array(items) | RespValue::Set(items) => {
            Json::Array(items.iter().map(as_json).collect())
        }
        RespValue::Push { kind, data } => serde_json::json!({
            "push": kind,
            "data": data.iter().map(as_json).collect::<Vec<_>>(),
        }),
        RespValue::Map(pairs) => map_json(pairs),
        RespValue::Attribute { data, attributes } => serde_json::json!({
            "reply": as_json(data),
            "attributes": map_json(attributes),
        }),
        RespValue::Error { code, message } => serde_json::json!({
            "error": code,
            "message": message,
        }),
    }
}

fn map_json(pairs: &[(RespValue, RespValue)]) -> serde_json::Value {
    let keys: Option<Vec<&str>> = pairs.iter().map(|(key, _)| key.text()).collect();
    match keys {
        Some(keys) => serde_json::Value::Object(
            keys.into_iter()
                .zip(pairs)
                .map(|(key, (_, value))| (key.to_string(), as_json(value)))
                .collect(),
        ),
        None => serde_json::Value::Array(
            pairs
                .iter()
                .map(|(key, value)| serde_json::json!([as_json(key), as_json(value)]))
                .collect(),
        ),
    }
}

/// The node as `redis-cli` arguments: each scalar quoted so that it reads
/// back as the same bytes, a container's in order (a map's key then value).
pub fn as_cli(value: &RespValue) -> String {
    let mut args = Vec::new();
    cli_into(value, &mut args);
    cli_line(&args)
}

fn cli_into(value: &RespValue, args: &mut Vec<Vec<u8>>) {
    match value {
        RespValue::Bulk(bytes) => args.push(bytes.clone()),
        RespValue::Map(pairs) => {
            for (key, value) in pairs {
                cli_into(key, args);
                cli_into(value, args);
            }
        }
        RespValue::Attribute { data, .. } => cli_into(data, args),
        RespValue::Verbatim { text, .. } => args.push(text.as_bytes().to_vec()),
        RespValue::Simple(text) => args.push(text.as_bytes().to_vec()),
        RespValue::Okay => args.push(b"OK".to_vec()),
        RespValue::Int(number) => args.push(number.to_string().into_bytes()),
        RespValue::Double(number) => args.push(double(*number).into_bytes()),
        RespValue::BigNumber(digits) => args.push(digits.as_bytes().to_vec()),
        RespValue::Boolean(flag) => args.push(if *flag { b"1".to_vec() } else { b"0".to_vec() }),
        RespValue::Nil | RespValue::Error { .. } => {}
        RespValue::Array(items) | RespValue::Set(items) | RespValue::Push { data: items, .. } => {
            for item in items {
                cli_into(item, args);
            }
        }
    }
}

// Completion ------------------------------------------------------------------------

/// The console's completion: command names, subcommands and key names, from
/// the tab ([`ConsoleTab::completions_for`]).
struct ConsoleCompletion {
    tab: WeakEntity<ConsoleTab>,
}

impl CompletionProvider for ConsoleCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let before = text.slice(0..offset.min(text.len())).to_string();
        let Some(tab) = self.tab.upgrade() else {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        };
        let (range, items) = tab.read(cx).completions_for(&before, cx);
        let typed = before[range.clone()].to_string();
        let edit_range = Range::new(
            text.offset_to_position(range.start),
            text.offset_to_position(range.end),
        );
        let items = items
            .into_iter()
            .map(|(label, detail, insert)| CompletionItem {
                label,
                detail: Some(detail).filter(|detail| !detail.is_empty()),
                filter_text: Some(typed.clone()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(edit_range, insert))),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, cx: &mut App) -> bool {
        AppState::get(cx).settings.auto_completion
            && new_text
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == ':' || c == '_')
    }
}

// Drawing ----------------------------------------------------------------------------

impl Focusable for ConsoleTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ConsoleTab {
    fn copy(text: String, window: &mut Window, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(Notification::success("Copied."), cx);
    }

    fn render_block(&self, index: usize, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = cx.theme().clone();
        let block = &self.blocks[index];
        let mono = theme.mono_font_family.clone();
        let facts = {
            let mut facts = Vec::new();
            if let Outcome::Reply(value) = &block.outcome {
                let count = child_count(value);
                if count > 0 {
                    facts.push(plural(count, "item", "items"));
                }
            }
            match (&block.outcome, block.elapsed) {
                (Outcome::Running, _) => facts.push(format!(
                    "running for {}",
                    elapsed_text(block.started.elapsed())
                )),
                (_, Some(elapsed)) => facts.push(elapsed_text(elapsed)),
                _ => {}
            }
            facts.join(" · ")
        };
        let said = |id: (&'static str, usize), text: String, color| {
            div()
                .id(id)
                .test_support()
                .text_sm()
                .text_color(color)
                .child(SharedString::from(text.clone()))
                .test_text(text)
        };
        let body = match &block.outcome {
            Outcome::Running => said(
                ("console-running", index),
                "Waiting for the server…".into(),
                theme.muted_foreground,
            )
            .into_any_element(),
            Outcome::Reply(_) => self.render_tree(index, cx).into_any_element(),
            Outcome::Failed { message, reading } => v_flex()
                .gap_1()
                .child(said(
                    ("console-error", index),
                    message.clone(),
                    theme.danger,
                ))
                .children(
                    reading
                        .clone()
                        .map(|reading| said(("console-reading", index), reading, theme.foreground)),
                )
                .into_any_element(),
            Outcome::Refused(why) | Outcome::Unreadable(why) => {
                said(("console-refused", index), why.clone(), theme.warning).into_any_element()
            }
            Outcome::Declined => said(
                ("console-declined", index),
                "Not sent: you said no.".into(),
                theme.muted_foreground,
            )
            .into_any_element(),
            Outcome::Stopped(why) => {
                said(("console-stopped", index), why.clone(), theme.warning).into_any_element()
            }
            Outcome::Queued(said_so) => said(
                ("console-queued", index),
                said_so.clone(),
                theme.muted_foreground,
            )
            .into_any_element(),
        };
        v_flex()
            .id(("console-block", index))
            .test_support()
            .gap_1()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        div()
                            .id(("console-line", index))
                            .test_support()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_sm()
                            .child(SharedString::from(format!("> {}", block.line)))
                            .test_text(block.line.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(facts)),
                    ),
            )
            .child(body)
            .children(
                (block.cut.clone()).map(|cut| said(("console-cut", index), cut, theme.warning)),
            )
            .children(
                block
                    .stop_text()
                    .map(|stop| said(("console-stop-said", index), stop, theme.warning)),
            )
            .into_any_element()
    }

    fn render_tree(&self, index: usize, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = cx.theme().clone();
        let view = cx.entity();
        let rows = self.rows(index);
        v_flex()
            .font_family(theme.mono_font_family.clone())
            .text_sm()
            .children(rows.into_iter().enumerate().map(move |(at, row)| {
                let indent = px(16. * row.depth as f32);
                let id = SharedString::from(format!("console-node-{index}-{at}"));
                if let Some(left) = row.more {
                    let (view, path) = (view.clone(), row.path.clone());
                    let label = format!(
                        "Show {} more ({} not shown)",
                        thousands(left.min(CHILDREN_SHOWN) as u64),
                        thousands(left as u64)
                    );
                    return div()
                        .pl(indent)
                        .child(
                            Button::new(id)
                                .ghost()
                                .xsmall()
                                .label(SharedString::from(label))
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.show_more(index, path.clone(), cx)
                                    })
                                }),
                        )
                        .into_any_element();
                }
                let arrow = match row.open {
                    Some(true) => "▾ ",
                    Some(false) => "▸ ",
                    None => "  ",
                };
                let text = format!("{arrow}{}{}", row.prefix, row.text);
                let (toggle, path) = (view.clone(), row.path.clone());
                let menu_view = view.clone();
                let menu_path = row.path.clone();
                div()
                    .id(id)
                    .test_support()
                    .pl(indent)
                    .w_full()
                    .whitespace_nowrap()
                    .overflow_x_hidden()
                    .when(row.text.starts_with("(error)"), |row| {
                        row.text_color(theme.danger)
                    })
                    .when(row.open.is_some(), |row| {
                        row.cursor_pointer().on_click(move |_, _, cx| {
                            toggle.update(cx, |this, cx| this.toggle(index, path.clone(), cx))
                        })
                    })
                    .child(SharedString::from(text.clone()))
                    .test_text(text)
                    .context_menu(move |menu, _, cx| {
                        let tab = menu_view.read(cx);
                        let copies: Vec<(CopyAs, &str)> = vec![
                            (CopyAs::Text, "Copy as text"),
                            (CopyAs::Json, "Copy as JSON"),
                            (CopyAs::Cli, "Copy as redis-cli arguments"),
                        ];
                        copies.into_iter().fold(menu, |menu, (how, label)| {
                            let copied = tab.copy_text(index, &menu_path, how);
                            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                if let Some(text) = copied.clone() {
                                    Self::copy(text, window, cx)
                                }
                            }))
                        })
                    })
                    .into_any_element()
            }))
            .into_any_element()
    }
}

fn elapsed_text(elapsed: Duration) -> String {
    let ms = elapsed.as_secs_f64() * 1000.0;
    match ms {
        ms if ms < 10.0 => format!("{ms:.1} ms"),
        ms if ms < 1000.0 => format!("{ms:.0} ms"),
        ms => format!("{:.1} s", ms / 1000.0),
    }
}

impl Render for ConsoleTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The kit paints the editor's text above a dialog's overlay: hidden
        // while one is open (the asks), as the key tab does.
        let covered = window.has_active_dialog(cx);
        let theme = cx.theme().clone();
        let view = cx.entity();
        let running = self.running();
        let databases = self.database_count(cx);
        let db = self.db;
        let picker = {
            let view = view.clone();
            Button::new("console-database")
                .ghost()
                .xsmall()
                .label(SharedString::from(format!("db{db}")))
                .dropdown_caret(true)
                .disabled(running)
                .dropdown_menu(move |menu, _, _| {
                    (0..databases).fold(menu, |menu, each| {
                        let view = view.clone();
                        menu.item(
                            PopupMenuItem::new(SharedString::from(format!("db{each}")))
                                .checked(each == db)
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| this.set_database(each, cx))
                                }),
                        )
                    })
                })
        };
        let toolbar = h_flex()
            .gap_1()
            .flex_wrap()
            // The tab's title names the connection: here, its database.
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Database"),
            )
            .child(picker)
            .child(
                Button::new("console-run-line")
                    .small()
                    .primary()
                    .label("Run line")
                    .tooltip("Run the line at the cursor, or the selected lines (⌘↩)")
                    .disabled(running)
                    .on_click(cx.listener(|this, _, window, cx| this.run_line(window, cx))),
            )
            .child(
                Button::new("console-run-all")
                    .small()
                    .ghost()
                    .label("Run all")
                    .tooltip("Run every line in order (⌘⇧↩)")
                    .disabled(running)
                    .on_click(cx.listener(|this, _, window, cx| this.run_all(window, cx))),
            )
            .when(self.command_in_flight(), |bar| {
                bar.child(
                    Button::new("console-stop")
                        .small()
                        .danger()
                        .label("Stop")
                        .tooltip("Stop the command running (⌘.)")
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
            })
            .child(
                Checkbox::new("console-continue")
                    .label("Continue on error")
                    .checked(self.continue_on_error)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.continue_on_error = *checked;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("console-history")
                    .ghost()
                    .xsmall()
                    .label("History")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::ShowHistory), cx)
                    }),
            )
            .child(
                Button::new("console-clear")
                    .ghost()
                    .xsmall()
                    .label("Clear")
                    .disabled(running || self.blocks.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            );
        let hint = self.hint(cx);
        let said = match self.read_only(cx) {
            true => READ_ONLY,
            false => WRITES_ASK,
        };
        let read_only = div()
            .id("console-read-only")
            .test_support()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(said)
            .test_text(said);
        let results = match self.blocks.is_empty() {
            true => div()
                .id("console-empty")
                .test_support()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(
                    "Type a command and press ⌘↩. Replies show here as trees, newest at the \
                     bottom; right-click a line of a reply to copy it.",
                )
                .into_any_element(),
            false => {
                let first = self.blocks.len().saturating_sub(self.drawn);
                let earlier = (first > 0).then(|| {
                    let label = format!(
                        "{} not drawn: show {} more",
                        plural(first, "earlier line is", "earlier lines are"),
                        thousands(first.min(BLOCKS_SHOWN) as u64)
                    );
                    Button::new("console-earlier")
                        .ghost()
                        .xsmall()
                        .label(SharedString::from(label))
                        .on_click(cx.listener(|this, _, _, cx| this.show_earlier(cx)))
                });
                v_flex()
                    .children(earlier)
                    .children((first..self.blocks.len()).map(|index| self.render_block(index, cx)))
                    .into_any_element()
            }
        };
        v_flex()
            .id("redis-console")
            .key_context("RedisConsole")
            .track_focus(&self.focus_handle)
            .size_full()
            .p_2()
            .gap_2()
            .child(toolbar)
            .child(
                div()
                    .h(px(150.))
                    .flex_none()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .when(!covered, |this| {
                        this.child(Editor::new(&self.editor).h_full().bordered(false))
                    }),
            )
            .child(
                div()
                    .id("console-hint")
                    .test_support()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(SharedString::from(hint.clone().unwrap_or_default()))
                    .test_text(hint.unwrap_or_default()),
            )
            .child(read_only)
            .child(
                div()
                    .id("console-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(results),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(text: &str) -> RespValue {
        RespValue::Bulk(text.as_bytes().to_vec())
    }

    /// D-181, the coordinator's review: an attribute nested in a map, its
    /// reply a huge array and its own attributes huge, is cut as any other
    /// kind; what is kept stays within both bounds. Seen failing with the
    /// attribute passed whole (`other => other`).
    #[test]
    fn an_attribute_nested_in_a_map_is_cut() {
        let many = || (0..KEPT_ITEMS).map(|_| bulk("v")).collect::<Vec<_>>();
        let pairs = (0..KEPT_ITEMS).map(|_| (bulk("k"), bulk("v"))).collect();
        let reply = RespValue::Map(vec![(
            bulk("outer"),
            RespValue::Attribute {
                data: Box::new(RespValue::Array(many())),
                attributes: pairs,
            },
        )]);
        let (kept, said) = kept(reply);
        assert!(said.is_some());
        let (items, bytes) = size(&kept);
        assert!(items <= KEPT_ITEMS, "{items} items kept");
        assert!(bytes <= KEPT_BYTES, "{bytes} bytes kept");
        let big = RespValue::Attribute {
            data: Box::new(RespValue::Bulk(vec![b'x'; KEPT_BYTES * 2])),
            attributes: Vec::new(),
        };
        let (kept, _) = super::kept(RespValue::Map(vec![(bulk("outer"), big)]));
        assert!(size(&kept).1 <= KEPT_BYTES);
    }

    /// Every RESP3 kind has its type and count; a map's key is its prefix;
    /// `inf`, `-inf` and `nan` as the server writes them. Seen failing with
    /// the map's prefix left out.
    #[test]
    fn a_reply_is_a_tree_of_typed_nodes() {
        let reply = RespValue::Map(vec![
            (bulk("user_id"), bulk("42")),
            (
                bulk("scores"),
                RespValue::Array(vec![
                    RespValue::Double(f64::INFINITY),
                    RespValue::Double(f64::NEG_INFINITY),
                    RespValue::Double(f64::NAN),
                ]),
            ),
            (bulk("tags"), RespValue::Set(vec![bulk("a")])),
            (bulk("n"), RespValue::Int(7)),
            (bulk("ok"), RespValue::Boolean(true)),
            (
                bulk("big"),
                RespValue::BigNumber("123456789012345678901".into()),
            ),
            (bulk("none"), RespValue::Nil),
            (
                bulk("err"),
                RespValue::Error {
                    code: Some("WRONGTYPE".into()),
                    message: "Operation against a key".into(),
                },
            ),
            (
                bulk("info"),
                RespValue::Verbatim {
                    format: "txt".into(),
                    text: "a:1\nb:2".into(),
                },
            ),
            (
                bulk("pushed"),
                RespValue::Push {
                    kind: "message".into(),
                    data: vec![bulk("x")],
                },
            ),
            (bulk("raw"), RespValue::Bulk(b"\xff\xfe".to_vec())),
        ]);
        let shown: Vec<String> = rows(&reply, &HashSet::new(), &HashMap::new())
            .into_iter()
            .map(|row| format!("{}{}{}", "  ".repeat(row.depth), row.prefix, row.text))
            .collect();
        assert_eq!(
            shown,
            [
                "(map) 11 entries",
                "  \"user_id\" → \"42\"",
                "  \"scores\" → (array) 3 items",
                "    1) (double) inf",
                "    2) (double) -inf",
                "    3) (double) nan",
                "  \"tags\" → (set) 1 member",
                "    1) \"a\"",
                "  \"n\" → (integer) 7",
                "  \"ok\" → (true)",
                "  \"big\" → (big number) 123456789012345678901",
                "  \"none\" → (nil)",
                "  \"err\" → (error) WRONGTYPE Operation against a key",
                "  \"info\" → (verbatim txt) 2 lines",
                "       1  a:1",
                "       2  b:2",
                "  \"pushed\" → (push: message) 1 item",
                "    1) \"x\"",
                "  \"raw\" → \"\\xff\\xfe\"",
            ]
        );
    }

    /// A large reply is paged and a long string cut, with what is not shown
    /// said. Seen failing with the limit taken out (1,000 rows).
    #[test]
    fn a_large_reply_is_paged_and_a_long_string_cut() {
        let reply = RespValue::Array((0..1000).map(|n| bulk(&n.to_string())).collect());
        let shown = rows(&reply, &HashSet::new(), &HashMap::new());
        assert_eq!(shown.len(), 1 + CHILDREN_SHOWN + 1);
        assert_eq!(shown.last().unwrap().more, Some(900));
        let more = HashMap::from([(Vec::new(), 2 * CHILDREN_SHOWN)]);
        assert_eq!(
            rows(&reply, &HashSet::new(), &more).last().unwrap().more,
            Some(800)
        );
        let long = vec![b'a'; 10 * 1024 * 1024];
        let text = cut_bytes(&long);
        assert!(text.len() < BYTES_SHOWN + 100, "{}", text.len());
        assert!(
            text.ends_with("(10,485,248 bytes not shown: copy it to get it whole)"),
            "{text}"
        );
        // A character cut in two is left out whole.
        let accents = "é".repeat(400);
        assert!(!cut_bytes(accents.as_bytes()).contains("\\x"));
    }

    /// A node copied as text, JSON and redis-cli arguments; the arguments
    /// read back as the same bytes. Seen failing with a bulk copied as its
    /// shown text (`\xff` as four characters).
    #[test]
    fn a_node_is_copied_three_ways() {
        let reply = RespValue::Map(vec![
            (bulk("a b"), bulk("1")),
            (bulk("odd"), RespValue::Bulk(b"\xff\"x".to_vec())),
        ]);
        assert_eq!(
            cli_split(&as_cli(&reply)).unwrap(),
            vec![
                b"a b".to_vec(),
                b"1".to_vec(),
                b"odd".to_vec(),
                b"\xff\"x".to_vec()
            ]
        );
        let json = as_json(&reply);
        assert_eq!(json["a b"], "1");
        assert!(as_text(&reply).contains("\"a b\" → \"1\""));
        assert_eq!(as_json(&RespValue::Double(f64::INFINITY)), "inf");
    }

    #[test]
    fn the_lines_of_a_run_and_the_command_words() {
        let text = "GET a\n\n  HGETALL b\nTTL c";
        assert_eq!(lines_in(text, 0..0), ["GET a"]);
        assert_eq!(lines_in(text, 8..9), ["  HGETALL b"]);
        assert_eq!(lines_in(text, 2..20), ["GET a", "", "  HGETALL b", "TTL c"]);
        assert_eq!(command_words(text), [0..3, 9..16, 19..22]);
        assert_eq!(mask_line("AUTH kerno hunter2"), "AUTH \"***\" \"***\"");
    }
}
