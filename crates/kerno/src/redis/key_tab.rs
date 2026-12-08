//! A Redis key in a tab (M13 sketches A and C): its header (type, encoding,
//! size, TTL counting down) and its value by type, a page at a time, never
//! read whole when it is large. Strings by 64 KiB (`GETRANGE`), hashes and
//! sets by `HSCAN` / `SSCAN` cursor pages, lists and sorted sets by index
//! (`LRANGE`, `ZRANGE … WITHSCORES`), streams newest first (`XREVRANGE`)
//! with their consumer groups; the module types of Redis 8 by their own
//! read when the server's table counts it as one. Nothing here writes.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, TestSupportExt as _, WeakEntity, Window, div, px, uniform_list,
};
use kerno_core::format::{byte_size, pretty_json, unix_time_hint};
use kerno_core::keyvalue::{KeyKind, RespValue, cli_line};
use kerno_core::{Column, Error, TxState, TypeKind, describe};

use super::edit::{self, After, EditForm, Field, Plan, Where};
use super::tree::{kind_word, thousands, ttl_text};
use super::{Expect, PAGE, Reader};
use crate::connections::manager::{Connections, Status};
use crate::navigator::view::Navigator;
use crate::query::tab::TabStatus;
use crate::query::viewer::{self, View};
use crate::tabs::Target;

/// The bytes of a string read at a time.
pub const STRING_PAGE: u64 = 64 * 1024;

/// The largest module document (a JSON key) read whole, by `MEMORY USAGE`.
const DOCUMENT_LIMIT: i64 = 1024 * 1024;

/// The most fields of a module's summary read (`BF.INFO` answers five): a
/// reply with more is refused in words, never held (D-184).
const INFO_FIELDS: usize = 64;

/// What the tab says once the key is gone.
pub const GONE: &str = "This key no longer exists: it expired or was deleted after the tree read \
                        it. Refresh the tree to see the keys as they are now.";

/// What a HyperLogLog says of its count.
pub const HLL_NOT_COUNTED: &str = "A HyperLogLog (a string to the server). Its count is not \
                                   read: PFCOUNT stores the count it computes in the key, so it \
                                   writes, and Kerno's views only read (run it in the console, \
                                   which asks first).";

/// The key's facts, read when the tab opens and at each refresh.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub kind: KeyKind,
    /// `OBJECT ENCODING`.
    pub encoding: Option<String>,
    /// `MEMORY USAGE … SAMPLES 0`, in bytes.
    pub memory: Option<i64>,
    /// The number of items (bytes of a string).
    pub length: Option<u64>,
    /// Milliseconds left when read; `None`: it does not expire.
    pub ttl_ms: Option<i64>,
    pub read: Instant,
}

impl Header {
    /// What is left of its TTL now.
    pub fn ttl_left(&self) -> Option<i64> {
        self.ttl_ms
            .map(|ms| ms - self.read.elapsed().as_millis() as i64)
    }
}

/// A stream entry: its id and its fields.
pub type Entry = (String, Vec<(Vec<u8>, Vec<u8>)>);

/// A consumer group of a stream, as `XINFO GROUPS` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub consumers: i64,
    pub pending: i64,
    pub last_delivered: String,
}

/// The page of the value on screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Body {
    #[default]
    Nothing,
    /// A string's bytes from `offset`.
    String { offset: u64, bytes: Vec<u8> },
    /// A HyperLogLog: only its first bytes, its header.
    Hll,
    /// Pairs from a cursor page (`HSCAN`), or items by index (`ZRANGE`):
    /// field and value, member and score.
    Pairs(Vec<(Vec<u8>, Vec<u8>)>),
    /// Items by index (`LRANGE`), or members from a cursor page (`SSCAN`).
    Items(Vec<Vec<u8>>),
    /// Stream entries, newest first, and its groups.
    Entries {
        entries: Vec<Entry>,
        groups: Vec<Group>,
    },
    /// A module type's read (`JSON.GET`, `BF.INFO`, `TS.RANGE`), as text,
    /// or why it is not read.
    Other(Result<String, String>),
}

/// Where the page is in the value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// The first index (or byte) of the page; for a cursor page, which page.
    pub start: u64,
    /// The cursor the page was read at (hash, set) and the cursors of the
    /// pages before it, for Previous.
    pub cursors: Vec<u64>,
    /// The next cursor (hash, set); 0 when this page was the last.
    pub next: u64,
    /// The last stream id of each page before (Older), newest first.
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Waiting,
    Loading,
    Ready,
    /// The key is gone ([`GONE`]).
    Gone,
    Failed(String),
}

/// A key's tab.
pub struct KeyTab {
    focus_handle: FocusHandle,
    connections: Entity<Connections>,
    /// The tree, told when the key itself changes (renamed, deleted, its
    /// expiry): it reads its database again.
    navigator: WeakEntity<Navigator>,
    target: Target,
    db: u32,
    name: Vec<u8>,
    hidden: bool,
    pub state: State,
    pub header: Option<Header>,
    pub body: Body,
    pub place: Place,
    /// A set's members seen on the pages read so far: a `SSCAN` may give
    /// one twice, shown once.
    seen: HashSet<Vec<u8>>,
    /// The string page's view and its editor (the value viewer's).
    view: View,
    editor: Entity<EditorState>,
    generation: u64,
    reading: Option<Task<()>>,
    ticking: Option<Task<()>>,
}

impl KeyTab {
    pub fn new(
        target: Target,
        name: Vec<u8>,
        connections: Entity<Connections>,
        navigator: WeakEntity<Navigator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let db = target
            .database
            .as_deref()
            .and_then(|db| db.parse().ok())
            .unwrap_or(0);
        let mut tab = Self {
            focus_handle: cx.focus_handle(),
            connections,
            navigator,
            target,
            db,
            name,
            hidden: false,
            state: State::Waiting,
            header: None,
            body: Body::Nothing,
            place: Place::default(),
            seen: HashSet::new(),
            view: View::Text,
            editor: viewer::value_editor(window, cx),
            generation: 0,
            reading: None,
            ticking: None,
        };
        tab.refresh(window, cx);
        tab.tick(cx);
        tab
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    /// Shows another key of the same database (the Keys tab's value pane,
    /// K90 R7): the read before is dropped, the new one sent.
    pub fn open_key(&mut self, name: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        self.name = name;
        self.header = None;
        self.body = Body::Nothing;
        self.state = State::Waiting;
        // As a new tab: the view chosen for the key before is not this one's.
        self.view = View::Text;
        self.refresh(window, cx);
    }

    /// The key's name, as its bytes.
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn title(&self) -> SharedString {
        SharedString::from(super::label(&self.name))
    }

    fn connection_name(&self, cx: &App) -> String {
        self.connections
            .read(cx)
            .get(&self.target.connection)
            .map(|saved| saved.config.name.clone())
            .unwrap_or_default()
    }

    /// What the status bar says: the database, and whether the connection
    /// is read-only.
    pub fn status(&self, cx: &App) -> TabStatus {
        TabStatus {
            connection: Some(self.connection_name(cx)).filter(|name| !name.is_empty()),
            read_only: super::connection_read_only(&self.connections, &self.target.connection, cx),
            database: Some(format!("db{}", self.db)),
            transaction: TxState::Idle,
            running: self.state == State::Loading,
            rows: None,
            elapsed: None,
            notices: 0,
            pending: 0,
        }
    }

    /// Reads nothing until shown.
    pub fn defer_until_shown(&mut self, cx: &mut Context<Self>) {
        self.hidden = true;
        self.cancel(cx);
    }

    pub fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.hidden) {
            self.refresh(window, cx);
        }
    }

    /// Drops the read in flight (the tab closed): a page is one short
    /// command, nothing to stop on the server.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.reading = None;
        if self.state == State::Loading {
            self.state = State::Waiting;
        }
        cx.notify();
    }

    fn reader(&self, cx: &App) -> Result<Reader, String> {
        let connections = self.connections.read(cx);
        if !matches!(
            connections.status(&self.target.connection),
            Status::Connected { .. }
        ) {
            return Err(
                "The connection is not open: connect it (its row in the sidebar), then Refresh."
                    .into(),
            );
        }
        connections
            .meta_session(&self.target.connection)
            .and_then(Reader::new)
            .ok_or_else(|| "The connection is not open.".into())
    }

    /// Reads the key's facts and its first page again.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.place = Place::default();
        self.seen.clear();
        self.read(Move::First, window, cx);
    }

    /// The first page, the next, the one before, the last (by index).
    pub fn go(&mut self, to: Move, window: &mut Window, cx: &mut Context<Self>) {
        self.read(to, window, cx);
    }

    /// Whether a page can be read in that direction now.
    pub fn can(&self, to: Move) -> bool {
        let Some(header) = &self.header else {
            return false;
        };
        let length = header.length.unwrap_or(0);
        let paged = |page: u64| match to {
            Move::First | Move::Previous => self.place.start > 0,
            Move::Next | Move::Last => self.place.start + page < length,
        };
        match (&header.kind, &self.body) {
            (_, Body::Hll | Body::Other(_) | Body::Nothing) => false,
            (KeyKind::String, _) => paged(STRING_PAGE),
            (KeyKind::List | KeyKind::ZSet, _) => paged(u64::from(PAGE)),
            (KeyKind::Hash | KeyKind::Set, _) => match to {
                Move::First | Move::Previous => !self.place.cursors.is_empty(),
                Move::Next => self.place.next != 0,
                Move::Last => false,
            },
            // Older pages until as many entries as XLEN said were shown.
            (KeyKind::Stream, Body::Entries { entries, .. }) => match to {
                Move::First | Move::Previous => !self.place.ids.is_empty(),
                Move::Next => {
                    entries.len() == PAGE as usize
                        && (self.place.ids.len() as u64 + 1) * u64::from(PAGE) < length
                }
                Move::Last => false,
            },
            _ => false,
        }
    }

    fn read(&mut self, to: Move, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        if self.hidden {
            self.state = State::Waiting;
            return;
        }
        let reader = match self.reader(cx) {
            Ok(reader) => reader,
            Err(why) => {
                self.state = State::Failed(why);
                cx.notify();
                return;
            }
        };
        self.state = State::Loading;
        let (db, name) = (self.db, self.name.clone());
        let known = self.header.clone().filter(|_| to != Move::First);
        let place = self.place.clone();
        let entries = match &self.body {
            Body::Entries { entries, .. } => entries.last().map(|(id, _)| id.clone()),
            _ => None,
        };
        let work = bridge_read(reader, db, name, to, known, place, entries);
        let task = crate::bridge::spawn(cx, work);
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.reading = None;
                match outcome {
                    Ok(None) => {
                        this.state = State::Gone;
                        this.body = Body::Nothing;
                    }
                    Ok(Some(read)) => this.show(read, to, window, cx),
                    Err(error) => this.state = State::Failed(failure(&error)),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn show(&mut self, read: Read, to: Move, window: &mut Window, cx: &mut Context<Self>) {
        let Read {
            header,
            body,
            place,
        } = read;
        // Previous and Next of a cursor page keep the cursors behind it.
        self.place = place;
        self.body = match body {
            // A set's member seen on an earlier page is shown once.
            Body::Items(items) if header.kind == KeyKind::Set => {
                if to == Move::First {
                    self.seen.clear();
                }
                Body::Items(
                    items
                        .into_iter()
                        .filter(|item| self.seen.insert(item.clone()))
                        .collect(),
                )
            }
            body => body,
        };
        self.header = Some(header);
        self.state = State::Ready;
        if let Body::String { bytes, .. } = &self.body {
            let column = self.column();
            let (views, _) = viewer::views_for(&column, Some(bytes));
            if !views.contains(&self.view) {
                self.view = views.first().copied().unwrap_or(View::Text);
            }
            self.load_editor(window, cx);
        }
    }

    /// The value as the value viewer takes it: a text, or bytes.
    fn column(&self) -> Column {
        Column {
            name: super::label(&self.name),
            type_name: "string".into(),
            kind: TypeKind::Text,
            origin: None,
        }
    }

    fn load_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Body::String { bytes, .. } = &self.body else {
            return;
        };
        let (_, json) = viewer::views_for(&self.column(), Some(bytes));
        let text = viewer::view_text(bytes, self.view, json.as_deref());
        let (language, wrap) = (
            viewer::language(self.view),
            viewer::wraps(self.view, text.len()),
        );
        self.editor.update(cx, |editor, cx| {
            if editor.language_name() != language {
                editor.set_highlighter(language, cx);
            }
            editor.set_soft_wrap(wrap, window, cx);
            editor.set_folding(self.view == View::Json, window, cx);
            editor.set_value(text, window, cx);
        });
    }

    /// The text the string page shows, as its view draws it; for tests.
    #[cfg(test)]
    pub fn shown_text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// The string page's views (Text, JSON, Hex).
    pub fn views(&self) -> Vec<View> {
        match &self.body {
            Body::String { bytes, .. } => viewer::views_for(&self.column(), Some(bytes)).0,
            _ => Vec::new(),
        }
    }

    pub fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.view = view;
        self.load_editor(window, cx);
        cx.notify();
    }

    /// Re-renders once a second while the key expires, for its countdown;
    /// once it reached zero, reads the key again, which then says it is gone.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(expired) = this.update(cx, |this, cx| {
                    let left = this.header.as_ref().and_then(Header::ttl_left);
                    if left.is_some() && !this.hidden {
                        cx.notify();
                    }
                    left.is_some_and(|ms| ms <= 0) && this.state == State::Ready
                }) else {
                    return;
                };
                if expired {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(header) = &mut this.header {
                            header.ttl_ms = None;
                        }
                        this.state = State::Gone;
                        this.body = Body::Nothing;
                        cx.notify();
                    });
                }
            }
        }));
    }

    /// Opens an item's value in the value viewer.
    fn view_value(
        view: &Entity<Self>,
        title: String,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let kind = view
            .read(cx)
            .header
            .as_ref()
            .map_or(KeyKind::String, |h| h.kind.clone());
        let column = Column {
            name: title,
            type_name: kind_word(&kind).to_string(),
            kind: TypeKind::Text,
            origin: None,
        };
        viewer::show(&column, Some(&bytes), None, window, cx);
    }

    // Copies ------------------------------------------------------------------

    /// The page as text: one line per item, tabs between its parts.
    pub fn page_text(&self) -> String {
        let shown = |bytes: &[u8]| text_of(bytes);
        match &self.body {
            Body::String { bytes, .. } => shown(bytes),
            Body::Pairs(pairs) => pairs
                .iter()
                .map(|(a, b)| format!("{}\t{}", shown(a), shown(b)))
                .collect::<Vec<_>>()
                .join("\n"),
            Body::Items(items) => items
                .iter()
                .map(|item| shown(item))
                .collect::<Vec<_>>()
                .join("\n"),
            Body::Entries { entries, .. } => entries
                .iter()
                .map(|(id, fields)| {
                    let fields: Vec<String> = fields
                        .iter()
                        .map(|(f, v)| format!("{}={}", shown(f), shown(v)))
                        .collect();
                    format!("{id}\t{}", fields.join(" "))
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Body::Other(Ok(text)) => text.clone(),
            Body::Other(Err(_)) | Body::Hll | Body::Nothing => String::new(),
        }
    }

    /// The page as JSON: a string, an object of fields, an array of items,
    /// of `[member, score]` pairs, of `{id, fields}` entries.
    pub fn page_json(&self) -> String {
        use serde_json::{Map, Value, json};
        let text = |bytes: &[u8]| Value::String(text_of(bytes));
        let zset = self
            .header
            .as_ref()
            .is_some_and(|h| h.kind == KeyKind::ZSet);
        let value = match &self.body {
            Body::String { bytes, .. } => std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .unwrap_or_else(|| text(bytes)),
            Body::Pairs(pairs) if zset => Value::Array(
                pairs
                    .iter()
                    .map(|(member, score)| {
                        let score = std::str::from_utf8(score)
                            .ok()
                            .and_then(|score| score.parse::<f64>().ok())
                            .filter(|score| score.is_finite())
                            .map_or_else(|| text(score), |score| json!(score));
                        json!([text(member), score])
                    })
                    .collect(),
            ),
            Body::Pairs(pairs) => Value::Object(
                pairs
                    .iter()
                    .map(|(field, value)| (text_of(field), text(value)))
                    .collect::<Map<_, _>>(),
            ),
            Body::Items(items) => Value::Array(items.iter().map(|item| text(item)).collect()),
            Body::Entries { entries, .. } => Value::Array(
                entries
                    .iter()
                    .map(|(id, fields)| {
                        let fields: Map<_, _> = fields
                            .iter()
                            .map(|(field, value)| (text_of(field), text(value)))
                            .collect();
                        json!({ "id": id, "fields": fields })
                    })
                    .collect(),
            ),
            Body::Other(Ok(text)) => {
                serde_json::from_str(text).unwrap_or(Value::String(text.clone()))
            }
            Body::Other(Err(_)) | Body::Hll | Body::Nothing => Value::Null,
        };
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }

    /// Why the key cannot be copied as the commands that recreate it, when
    /// it cannot: only a key whose whole value is on screen.
    pub fn why_no_commands(&self) -> Option<String> {
        let header = self.header.as_ref()?;
        let length = header.length.unwrap_or(0);
        let whole = match (&header.kind, &self.body) {
            (KeyKind::String, Body::String { offset, bytes }) => {
                *offset == 0 && bytes.len() as u64 == length
            }
            (KeyKind::Hash | KeyKind::Set, _) => {
                self.place.cursors.is_empty() && self.place.next == 0
            }
            (KeyKind::List | KeyKind::ZSet, _) => {
                self.place.start == 0 && length <= u64::from(PAGE)
            }
            (KeyKind::Stream, Body::Entries { entries, .. }) => {
                self.place.ids.is_empty() && entries.len() as u64 == length
            }
            _ => {
                return Some(
                    "only strings, hashes, lists, sets, sorted sets and streams are copied as \
                     commands"
                        .into(),
                );
            }
        };
        (!whole).then(|| {
            format!(
                "only part of the key is loaded ({} in all): a key is copied as commands when it \
                 fits on one page",
                match header.kind {
                    KeyKind::String => byte_size(length),
                    _ => format!("{} items", thousands(length)),
                }
            )
        })
    }

    /// The `redis-cli` commands that would recreate the key, its TTL
    /// included: a text to copy, never run.
    pub fn page_commands(&self) -> Option<String> {
        if self.why_no_commands().is_some() {
            return None;
        }
        let header = self.header.as_ref()?;
        let name = self.name.clone();
        let mut args = vec![];
        let word = |word: &str| word.as_bytes().to_vec();
        let mut lines = Vec::new();
        match &self.body {
            Body::String { bytes, .. } => {
                args = vec![word("SET"), name.clone(), bytes.clone()];
            }
            Body::Pairs(pairs) if header.kind == KeyKind::ZSet => {
                args = vec![word("ZADD"), name.clone()];
                for (member, score) in pairs {
                    args.extend([score.clone(), member.clone()]);
                }
            }
            Body::Pairs(pairs) => {
                args = vec![word("HSET"), name.clone()];
                for (field, value) in pairs {
                    args.extend([field.clone(), value.clone()]);
                }
            }
            Body::Items(items) => {
                let verb = if header.kind == KeyKind::Set {
                    "SADD"
                } else {
                    "RPUSH"
                };
                args = vec![word(verb), name.clone()];
                args.extend(items.iter().cloned());
            }
            Body::Entries { entries, .. } => {
                // Oldest first: a stream takes ids in order.
                for (id, fields) in entries.iter().rev() {
                    let mut add = vec![word("XADD"), name.clone(), word(id)];
                    for (field, value) in fields {
                        add.extend([field.clone(), value.clone()]);
                    }
                    lines.push(cli_line(&add));
                }
            }
            _ => return None,
        }
        if !args.is_empty() && args.len() > 2 {
            lines.push(cli_line(&args));
        }
        if let Some(ms) = header.ttl_left().filter(|ms| *ms > 0) {
            lines.push(cli_line(&[word("PEXPIRE"), name, word(&ms.to_string())]));
        }
        Some(lines.join("\n"))
    }

    fn copy(text: String, window: &mut Window, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(Notification::success("Copied."), cx);
    }
}

/// A move between pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    First,
    Previous,
    Next,
    Last,
}

/// What a read brought back.
#[derive(Debug)]
struct Read {
    header: Header,
    body: Body,
    place: Place,
}

/// A value's bytes as text: itself when UTF-8, escaped otherwise.
fn text_of(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.escape_ascii().to_string(),
    }
}

/// What a failed read says, plain words first.
fn failure(error: &Error) -> String {
    match error {
        Error::Closed(_) => format!(
            "The connection to the server was lost ({}). Reconnect it from its row in the \
             sidebar, then Refresh.",
            describe(error)
        ),
        Error::ReadOnly(why) => format!("Not read: {why}"),
        // Another client gave the key another type after Kerno read its
        // type, or between two pages (D-181).
        Error::Db(db) if db.code.as_deref() == Some("WRONGTYPE") => {
            "This key changed type while Kerno read it: another client wrote it. Refresh to read \
             it as it is now."
                .into()
        }
        other => describe(other).to_string(),
    }
}

fn bulk(value: &RespValue) -> Vec<u8> {
    match value {
        RespValue::Bulk(bytes) => bytes.clone(),
        RespValue::Simple(text) | RespValue::Verbatim { text, .. } => text.as_bytes().to_vec(),
        RespValue::Int(number) => number.to_string().into_bytes(),
        RespValue::Double(number) => double_text(*number).into_bytes(),
        RespValue::BigNumber(digits) => digits.clone().into_bytes(),
        // Its shape, never a debug dump of what may be megabytes (D-181).
        other => other.shape().into_bytes(),
    }
}

/// The items of a page's reply, checked (D-181): an array, of at most
/// `most` items. A broken or hostile server's other shape, or a page larger
/// than asked, which the tab would hold whole, fails in words.
fn page_items<'a>(
    verb: &str,
    reply: &'a RespValue,
    most: usize,
) -> kerno_core::Result<&'a [RespValue]> {
    let wrong = |why: String| Error::Protocol(format!("{verb} answered {why}"));
    let items = reply
        .items()
        .ok_or_else(|| wrong(format!("{} where a server answers a list", reply.shape())))?;
    if items.len() > most {
        return Err(wrong(format!(
            "{} where Kerno asked for at most {most}: Kerno holds no page that large",
            reply.shape()
        )));
    }
    Ok(items)
}

/// A cursor page's reply (`HSCAN`, `SSCAN`), checked: its next cursor, a
/// number, and its items, at most `most`.
fn cursor_page<'a>(
    verb: &str,
    reply: &'a RespValue,
    most: usize,
) -> kerno_core::Result<(u64, &'a [RespValue])> {
    let Some([next, items]) = reply.items() else {
        return Err(Error::Protocol(format!(
            "{verb} answered {} where a server answers a cursor and a list",
            reply.shape()
        )));
    };
    let next = next
        .text()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| {
            Error::Protocol(format!(
                "{verb} answered a cursor that is not a number ({})",
                next.shape()
            ))
        })?;
    Ok((next, page_items(verb, items, most)?))
}

/// A score as the server writes it: `inf`, `-inf`, or the number.
pub fn double_text(number: f64) -> String {
    if number.is_infinite() {
        if number > 0.0 { "inf" } else { "-inf" }.to_string()
    } else {
        number.to_string()
    }
}

fn int(value: &RespValue) -> Option<i64> {
    match value {
        RespValue::Int(number) => Some(*number),
        other => other.text()?.parse().ok(),
    }
}

/// Pairs of a flat array or of a map.
fn pairs(value: &RespValue) -> Vec<(Vec<u8>, Vec<u8>)> {
    match value {
        RespValue::Map(pairs) => pairs.iter().map(|(a, b)| (bulk(a), bulk(b))).collect(),
        other => other
            .items()
            .unwrap_or_default()
            .chunks(2)
            .filter(|pair| pair.len() == 2)
            .map(|pair| (bulk(&pair[0]), bulk(&pair[1])))
            .collect(),
    }
}

/// `ZRANGE … WITHSCORES`: `[member, score]` pairs in RESP3, flat in RESP2.
fn scored(value: &RespValue) -> Vec<(Vec<u8>, Vec<u8>)> {
    let items = value.items().unwrap_or_default();
    if items
        .iter()
        .all(|item| item.items().is_some_and(|pair| pair.len() == 2))
    {
        return items
            .iter()
            .filter_map(|pair| {
                let pair = pair.items()?;
                Some((bulk(&pair[0]), bulk(&pair[1])))
            })
            .collect();
    }
    pairs(value)
}

fn entries(value: &RespValue) -> Vec<Entry> {
    value
        .items()
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            let [id, fields] = entry.items()? else {
                return None;
            };
            Some((text_of(&bulk(id)), pairs(fields)))
        })
        .collect()
}

fn groups(value: &RespValue) -> Vec<Group> {
    value
        .items()
        .unwrap_or_default()
        .iter()
        .map(|group| Group {
            name: group
                .field("name")
                .map(|v| super::label(&bulk(v)))
                .unwrap_or_default(),
            consumers: group.field("consumers").and_then(int).unwrap_or(0),
            pending: group.field("pending").and_then(int).unwrap_or(0),
            last_delivered: group
                .field("last-delivered-id")
                .map(|v| text_of(&bulk(v)))
                .unwrap_or_default(),
        })
        .collect()
}

fn args(words: &[&[u8]]) -> Vec<Vec<u8>> {
    words.iter().map(|word| word.to_vec()).collect()
}

/// Reads the key's header (unless `known`) and the page `to` leads to, off
/// the UI thread; `None` when the key is gone.
async fn bridge_read(
    reader: Reader,
    db: u32,
    name: Vec<u8>,
    to: Move,
    known: Option<Header>,
    place: Place,
    oldest: Option<String>,
) -> kerno_core::Result<Option<Read>> {
    let n = name.as_slice();
    let header = match known {
        Some(header) => header,
        None => {
            let facts = reader
                .run_many(
                    db,
                    vec![
                        args(&[b"TYPE", n]),
                        args(&[b"PTTL", n]),
                        args(&[b"OBJECT", b"ENCODING", n]),
                        args(&[b"MEMORY", b"USAGE", n, b"SAMPLES", b"0"]),
                    ],
                )
                .await?;
            let kind = facts.first().and_then(RespValue::text).unwrap_or("none");
            if kind == "none" {
                return Ok(None);
            }
            // The server's words, bounded: a hostile type or encoding can be
            // megabytes (D-181).
            let kind = KeyKind::from_type(&RespValue::error_text(kind));
            let length = match &kind {
                KeyKind::String => Some(&b"STRLEN"[..]),
                KeyKind::Hash => Some(&b"HLEN"[..]),
                KeyKind::List => Some(&b"LLEN"[..]),
                KeyKind::Set => Some(&b"SCARD"[..]),
                KeyKind::ZSet => Some(&b"ZCARD"[..]),
                KeyKind::Stream => Some(&b"XLEN"[..]),
                KeyKind::Other(_) => None,
            };
            let length = match length {
                Some(verb) => {
                    int(&reader.run(db, args(&[verb, n])).await?).map(|n| n.max(0) as u64)
                }
                None => None,
            };
            Header {
                kind,
                ttl_ms: facts.get(1).and_then(int).filter(|ms| *ms >= 0),
                encoding: facts
                    .get(2)
                    .and_then(|v| v.text())
                    .map(RespValue::error_text),
                memory: facts.get(3).and_then(int),
                length,
                read: Instant::now(),
            }
        }
    };
    let length = header.length.unwrap_or(0);
    let page = u64::from(PAGE);
    let was = place.start;
    let index = |step: u64| match to {
        Move::First => 0,
        Move::Previous => was.saturating_sub(step),
        Move::Next => was + step,
        Move::Last => length.saturating_sub(1) / step * step,
    };
    let mut place = place;
    let body = match &header.kind {
        KeyKind::String => {
            let head = reader.run(db, args(&[b"GETRANGE", n, b"0", b"3"])).await?;
            if bulk(&head) == b"HYLL" {
                Body::Hll
            } else {
                let start = index(STRING_PAGE);
                let end = (start + STRING_PAGE).min(length).saturating_sub(1);
                let bytes = if length == 0 {
                    Vec::new()
                } else {
                    let (from, to) = (start.to_string(), end.to_string());
                    match reader
                        .run(db, args(&[b"GETRANGE", n, from.as_bytes(), to.as_bytes()]))
                        .await?
                    {
                        RespValue::Bulk(bytes) if bytes.len() as u64 <= STRING_PAGE => bytes,
                        other => {
                            return Err(Error::Protocol(format!(
                                "GETRANGE answered {} where Kerno asked for at most {} bytes",
                                other.shape(),
                                thousands(STRING_PAGE)
                            )));
                        }
                    }
                };
                place.start = start;
                Body::String {
                    offset: start,
                    bytes,
                }
            }
        }
        KeyKind::List | KeyKind::ZSet => {
            let start = index(page);
            let (from, to) = (start.to_string(), (start + page - 1).to_string());
            place.start = start;
            if header.kind == KeyKind::List {
                let items = reader
                    .run(db, args(&[b"LRANGE", n, from.as_bytes(), to.as_bytes()]))
                    .await?;
                let shown = page_items("LRANGE", &items, PAGE as usize)?;
                Body::Items(shown.iter().map(bulk).collect())
            } else {
                let items = reader
                    .run(
                        db,
                        args(&[b"ZRANGE", n, from.as_bytes(), to.as_bytes(), b"WITHSCORES"]),
                    )
                    .await?;
                // Pairs in RESP3, flat in RESP2.
                page_items("ZRANGE", &items, 2 * PAGE as usize)?;
                Body::Pairs(scored(&items))
            }
        }
        KeyKind::Hash | KeyKind::Set => {
            let cursor = match to {
                Move::First | Move::Last => {
                    place.cursors.clear();
                    0
                }
                Move::Next => {
                    place.cursors.push(place.start);
                    place.next
                }
                Move::Previous => place.cursors.pop().unwrap_or(0),
            };
            let verb: &[u8] = if header.kind == KeyKind::Hash {
                b"HSCAN"
            } else {
                b"SSCAN"
            };
            let at = cursor.to_string();
            let reply = reader
                .run(db, args(&[verb, n, at.as_bytes(), b"COUNT", b"1000"]))
                .await?;
            // A small hash or set (a listpack) comes whole whatever COUNT
            // says: up to ten pages of it are held, a field and its value two
            // items.
            let (verb, most) = match header.kind == KeyKind::Hash {
                true => ("HSCAN", 20 * PAGE as usize),
                false => ("SSCAN", 10 * PAGE as usize),
            };
            let (next, items) = cursor_page(verb, &reply, most)?;
            place.start = cursor;
            place.next = next;
            if header.kind == KeyKind::Hash {
                Body::Pairs(
                    (items.chunks(2))
                        .filter(|pair| pair.len() == 2)
                        .map(|pair| (bulk(&pair[0]), bulk(&pair[1])))
                        .collect(),
                )
            } else {
                Body::Items(items.iter().map(bulk).collect())
            }
        }
        KeyKind::Stream => {
            let count = page.to_string();
            let end = match to {
                Move::First | Move::Last => {
                    place.ids.clear();
                    "+".to_string()
                }
                Move::Next => match oldest {
                    Some(id) => {
                        place.ids.push(id.clone());
                        format!("({id}")
                    }
                    None => "+".to_string(),
                },
                Move::Previous => {
                    place.ids.pop();
                    match place.ids.last() {
                        Some(id) => format!("({id}"),
                        None => "+".to_string(),
                    }
                }
            };
            let replies = reader
                .run_many(
                    db,
                    vec![
                        args(&[
                            b"XREVRANGE",
                            n,
                            end.as_bytes(),
                            b"-",
                            b"COUNT",
                            count.as_bytes(),
                        ]),
                        args(&[b"XINFO", b"GROUPS", n]),
                    ],
                )
                .await?;
            match replies.first() {
                // In a pipeline, an error is a reply: a key whose type
                // changed is said as any read's.
                Some(RespValue::Error { code, message }) => {
                    return Err(Error::Db(Box::new(kerno_core::error::DbError {
                        message: RespValue::error_text(message),
                        code: code.clone(),
                        ..Default::default()
                    })));
                }
                Some(page) => {
                    page_items("XREVRANGE", page, PAGE as usize)?;
                }
                None => {}
            }
            Body::Entries {
                entries: replies.first().map(entries).unwrap_or_default(),
                groups: replies.get(1).map(groups).unwrap_or_default(),
            }
        }
        KeyKind::Other(word) => Body::Other(other_read(&reader, db, n, word, header.memory).await?),
    };
    Ok(Some(Read {
        header,
        body,
        place,
    }))
}

/// The read of a module type, when the server's table counts it as one
/// and the key is not too large; else why not.
async fn other_read(
    reader: &Reader,
    db: u32,
    name: &[u8],
    word: &str,
    memory: Option<i64>,
) -> kerno_core::Result<Result<String, String>> {
    let command = match word {
        "ReJSON-RL" => args(&[b"JSON.GET", name]),
        "MBbloom--" => args(&[b"BF.INFO", name]),
        "TSDB-TYPE" => args(&[b"TS.RANGE", name, b"-", b"+", b"COUNT", b"1000"]),
        "vectorset" => args(&[b"VCARD", name]),
        _ => {
            return Ok(Err(format!(
                "Type {word}: shown as the server's TYPE says, not read (Kerno has no read for it)."
            )));
        }
    };
    if let Err(why) = reader.reads(&command) {
        return Ok(Err(format!("Type {word}: not read: {why}.")));
    }
    if word == "ReJSON-RL" && memory.is_some_and(|bytes| bytes > DOCUMENT_LIMIT) {
        return Ok(Err(format!(
            "A JSON document of {}: not read whole, which Kerno never does above {}.",
            byte_size(memory.unwrap_or(0) as u64),
            byte_size(DOCUMENT_LIMIT as u64)
        )));
    }
    let reply = reader.run(db, command).await?;
    // What `MEMORY USAGE` said is the server's word: the document itself is
    // checked too (D-181), and a time series' page as any page.
    match (word, &reply) {
        ("ReJSON-RL", RespValue::Bulk(bytes)) if bytes.len() as i64 > DOCUMENT_LIMIT => {
            return Ok(Err(format!(
                "A JSON document of {}: not read whole, which Kerno never does above {}.",
                byte_size(bytes.len() as u64),
                byte_size(DOCUMENT_LIMIT as u64)
            )));
        }
        ("TSDB-TYPE", _) => {
            page_items("TS.RANGE", &reply, PAGE as usize)?;
        }
        ("MBbloom--", reply) => {
            let fields = match reply {
                RespValue::Map(pairs) => pairs.len(),
                other => other.items().map_or(0, |items| items.len() / 2),
            };
            if fields > INFO_FIELDS {
                return Err(Error::Protocol(format!(
                    "BF.INFO answered {} where a server answers a few fields: Kerno holds no \
                     reply that large",
                    reply.shape()
                )));
            }
        }
        _ => {}
    }
    Ok(Ok(match word {
        "ReJSON-RL" => {
            let text = text_of(&bulk(&reply));
            pretty_json(&text).unwrap_or(text)
        }
        "TSDB-TYPE" => reply
            .items()
            .unwrap_or_default()
            .iter()
            .filter_map(|sample| {
                let [at, value] = sample.items()? else {
                    return None;
                };
                Some(format!(
                    "{}\t{}",
                    super::label(&bulk(at)),
                    super::label(&bulk(value))
                ))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => pairs(&reply)
            .iter()
            .map(|(field, value)| format!("{}: {}", super::label(field), super::label(value)))
            .collect::<Vec<_>>()
            .join("\n"),
    }))
}

// Edits (part R4, D-173) -----------------------------------------------------------------

/// An edit of the key tab: one command each, asked before it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// The whole value: a string, a JSON document.
    Value,
    /// A field, an item, a member or an entry added.
    Add,
    /// Row `n` of the page changed: its value, its score.
    Change(usize),
    /// Row `n` of the page removed.
    Remove(usize),
    Rename,
    Ttl,
    Duplicate,
    Delete,
}

/// What a write's reply does to the tab.
#[derive(Debug, Clone)]
enum Then {
    /// The page reads again; `zero` is said when nothing was written.
    Page { zero: Option<String> },
    /// The key itself changed: the tree reads its database again too.
    Key { zero: Option<String> },
    /// `RENAMENX` to this name: 0 asks whether to replace that key.
    Rename(Vec<u8>),
    /// Renamed to this name: the tab follows the key.
    Renamed(Vec<u8>),
}

/// The reply of a write, handed to the tab.
fn after(view: WeakEntity<KeyTab>, then: Then, command: Vec<Vec<u8>>) -> After {
    Rc::new(move |reply, window, cx| {
        let _ = view.update(cx, |this, cx| {
            this.written(reply, then.clone(), &command, window, cx)
        });
    })
}

impl KeyTab {
    /// Where its edits go.
    fn place(&self) -> Where {
        Where {
            connections: self.connections.clone(),
            connection: self.target.connection.clone(),
            db: self.db,
        }
    }

    fn kind(&self) -> Option<&KeyKind> {
        self.header.as_ref().map(|header| &header.kind)
    }

    fn is_json(&self) -> bool {
        matches!(self.kind(), Some(KeyKind::Other(word)) if word == "ReJSON-RL")
    }

    /// The edits of the toolbar's menu for this key's type, with their
    /// labels.
    pub fn edits(&self) -> Vec<(Edit, &'static str)> {
        let mut edits = Vec::new();
        match self.kind() {
            Some(KeyKind::String) => edits.push((Edit::Value, "Edit the value…")),
            Some(KeyKind::Hash) => edits.push((Edit::Add, "Add a field…")),
            Some(KeyKind::List) => edits.push((Edit::Add, "Add an item…")),
            Some(KeyKind::Set | KeyKind::ZSet) => edits.push((Edit::Add, "Add a member…")),
            Some(KeyKind::Stream) => edits.push((Edit::Add, "Add an entry…")),
            Some(KeyKind::Other(_)) if self.is_json() => {
                edits.push((Edit::Value, "Replace the document…"))
            }
            _ => {}
        }
        edits.extend([
            (Edit::Rename, "Rename…"),
            (Edit::Ttl, "Set or remove the expiry…"),
            (Edit::Duplicate, "Duplicate…"),
            (Edit::Delete, "Delete the key"),
        ]);
        edits
    }

    /// The edits of a row's menu, with their labels.
    pub fn row_edits(&self, row: usize) -> Vec<(Edit, &'static str)> {
        match self.kind() {
            Some(KeyKind::Hash) => vec![
                (Edit::Change(row), "Edit the value…"),
                (Edit::Remove(row), "Remove the field"),
            ],
            Some(KeyKind::List) => vec![
                (Edit::Change(row), "Edit the item…"),
                (Edit::Remove(row), "Remove the item"),
            ],
            Some(KeyKind::Set) => vec![(Edit::Remove(row), "Remove the member")],
            Some(KeyKind::ZSet) => vec![
                (Edit::Change(row), "Change the score…"),
                (Edit::Remove(row), "Remove the member"),
            ],
            Some(KeyKind::Stream) => vec![(Edit::Remove(row), "Delete the entry")],
            _ => Vec::new(),
        }
    }

    /// Why `edit` cannot be done now, when it cannot: a read-only
    /// connection (as the SQL data tab says it), a key not read, a value
    /// larger than its page, a remove Redis has no command for.
    pub fn why_not(&self, edit: Edit, cx: &App) -> Option<String> {
        if let Some(why) = self.place().read_only_reason(cx) {
            return Some(why);
        }
        match self.state {
            State::Ready => {}
            State::Gone => return Some(GONE.into()),
            _ => return Some("The key is still being read.".into()),
        }
        let length = self.header.as_ref().and_then(|h| h.length).unwrap_or(0);
        let row_exists = |row: usize| self.rows(&self.body).len() > row;
        match (edit, self.kind(), &self.body) {
            (Edit::Value, Some(KeyKind::String), Body::Hll) => Some(
                "A HyperLogLog is changed with its own commands (PFADD, PFMERGE) in the console."
                    .into(),
            ),
            (Edit::Value, Some(KeyKind::String), Body::String { offset, bytes })
                if *offset != 0 || bytes.len() as u64 != length =>
            {
                Some(format!(
                    "The value is {}, more than one page ({}): Kerno edits a string whole, so \
                     change this one in the console.",
                    byte_size(length),
                    byte_size(STRING_PAGE)
                ))
            }
            (Edit::Value, Some(KeyKind::String), Body::String { .. }) => None,
            (Edit::Value, _, Body::Other(Ok(_))) if self.is_json() => None,
            (Edit::Value, _, Body::Other(Err(why))) if self.is_json() => {
                Some(format!("The document was not read: {why}"))
            }
            (Edit::Value, ..) => Some("This key has no single value to edit here.".into()),
            (
                Edit::Add,
                Some(
                    KeyKind::Hash | KeyKind::List | KeyKind::Set | KeyKind::ZSet | KeyKind::Stream,
                ),
                _,
            ) => None,
            (Edit::Add, ..) => Some("Nothing is added to this type of key here.".into()),
            (Edit::Change(row) | Edit::Remove(row), ..) if !row_exists(row) => {
                Some("That row is no longer on the page.".into())
            }
            (Edit::Remove(_), Some(KeyKind::List), _) => Some(edit::NO_REMOVE_BY_INDEX.into()),
            (
                Edit::Change(_) | Edit::Remove(_),
                Some(KeyKind::Hash | KeyKind::List | KeyKind::ZSet),
                _,
            )
            | (Edit::Remove(_), Some(KeyKind::Set | KeyKind::Stream), _) => None,
            (Edit::Change(_), ..) => Some("This row has no value to change.".into()),
            (Edit::Remove(_), ..) => Some("This row cannot be removed here.".into()),
            (Edit::Rename | Edit::Ttl | Edit::Duplicate | Edit::Delete, ..) => None,
        }
    }

    /// Starts `edit`: its form (returned, which the tests fill), or for a
    /// removal its confirmation at once. Refused in words when
    /// [`KeyTab::why_not`] says why.
    pub fn edit(
        &mut self,
        edit: Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        if let Some(why) = self.why_not(edit, cx) {
            window.push_notification(Notification::warning(SharedString::from(why)), cx);
            return None;
        }
        let name = self.name.clone();
        let at = self.place();
        let view = cx.entity().downgrade();
        let page = |zero: Option<&str>| Then::Page {
            zero: zero.map(str::to_string),
        };
        // A form whose review asks for its plan, then `then` with the reply.
        let form = |title: &str,
                    fields: Vec<Field>,
                    then: Then,
                    build: Box<edit::Build>,
                    window: &mut Window,
                    cx: &mut App|
         -> Option<Entity<EditForm>> {
            let (at, view) = (at.clone(), view.clone());
            Some(edit::open_form(
                title.to_string(),
                fields,
                window,
                cx,
                move |entered| build(entered),
                move |plan, window, cx| {
                    let then = match &then {
                        Then::Rename(_) => Then::Rename(plan.command[2].clone()),
                        then => then.clone(),
                    };
                    let after = after(view.clone(), then, plan.command.clone());
                    edit::ask_and_write(plan, &at, window, cx, after)
                },
            ))
        };
        let direct = |plan: Plan,
                      then: Then,
                      window: &mut Window,
                      cx: &mut App|
         -> Option<Entity<EditForm>> {
            let after = after(view.clone(), then, plan.command.clone());
            edit::ask_and_write(plan, &at, window, cx, after);
            None
        };
        let row = |row: usize| self.row_bytes(row);
        // Every edit of the key as it is is sent only if it is still of the
        // type the tab read, and its value, field, item or score still the
        // one shown (D-180).
        let kind = self.kind().cloned();
        let typed = {
            let (name, kind) = (name.clone(), kind.clone());
            move |reads: Vec<super::Check>| edit::guard(&name, kind.as_ref(), reads)
        };
        match edit {
            Edit::Delete => direct(
                edit::delete(&name).guarded(typed(Vec::new())),
                Then::Key { zero: None },
                window,
                cx,
            ),
            Edit::Rename => form(
                "Rename the key",
                vec![Field::name("New name", &name)],
                Then::Rename(Vec::new()),
                Box::new(move |e| {
                    edit::rename(&name, e[0].bytes()).map(|plan| plan.guarded(typed(Vec::new())))
                }),
                window,
                cx,
            ),
            Edit::Duplicate => {
                let copy = [name.as_slice(), b":copy"].concat();
                let shown = edit::shown(&copy);
                form(
                    "Duplicate the key",
                    vec![Field::name("Name of the copy", &copy)],
                    Then::Key {
                        zero: Some(format!(
                            "A key with that name exists ({shown} or the one typed): COPY wrote \
                             nothing."
                        )),
                    },
                    Box::new(move |e| edit::duplicate(&name, e[0].bytes())),
                    window,
                    cx,
                )
            }
            Edit::Ttl => {
                let seconds = (self.header.as_ref())
                    .and_then(Header::ttl_left)
                    .map(|ms| (ms / 1000).max(1).to_string())
                    .unwrap_or_default();
                form(
                    "Set or remove the expiry",
                    vec![
                        Field::choice("Expiry", edit::TTL_CHOICES.to_vec(), 0),
                        Field::line(
                            "Seconds from now, or a date as YYYY-MM-DD HH:MM (UTC)",
                            &seconds,
                        ),
                    ],
                    Then::Key { zero: None },
                    Box::new(move |e| {
                        edit::ttl(&name, e[0].choice(), &e[1].text())
                            .map(|plan| plan.guarded(typed(Vec::new())))
                    }),
                    window,
                    cx,
                )
            }
            Edit::Value if self.is_json() => {
                let Body::Other(Ok(text)) = &self.body else {
                    return None;
                };
                form(
                    "Replace the document",
                    vec![Field::value("Document (JSON)", text.as_bytes(), true)],
                    page(None),
                    Box::new(move |e| {
                        serde_json::from_slice::<serde_json::Value>(e[0].bytes())
                            .map_err(|error| format!("The document is not JSON ({error})."))?;
                        Ok(edit::set_document(&name, e[0].bytes()).guarded(typed(Vec::new())))
                    }),
                    window,
                    cx,
                )
            }
            Edit::Value => {
                let Body::String { bytes, .. } = &self.body else {
                    return None;
                };
                let was = bytes.len();
                let read = edit::check(&[b"GET", &name], Expect::Bytes(bytes.clone()));
                form(
                    "Edit the value",
                    vec![Field::value("Value", bytes, true)],
                    page(None),
                    Box::new(move |e| {
                        let guard = typed(vec![read.clone()]);
                        Ok(edit::set_string(&name, e[0].bytes(), was).guarded(guard))
                    }),
                    window,
                    cx,
                )
            }
            Edit::Add => match self.kind().cloned() {
                Some(KeyKind::Hash) => form(
                    "Add a field",
                    vec![Field::name("Field", b""), Field::value("Value", b"", false)],
                    page(Some(
                        "That field exists already: HSETNX wrote nothing. Edit its value instead.",
                    )),
                    Box::new(move |e| edit::add_field(&name, e[0].bytes(), e[1].bytes())),
                    window,
                    cx,
                ),
                Some(KeyKind::List) => form(
                    "Add an item",
                    vec![
                        Field::choice("Where", edit::PUSH_CHOICES.to_vec(), 1),
                        Field::value("Item", b"", false),
                    ],
                    page(None),
                    Box::new(move |e| Ok(edit::push(&name, e[0].choice() == 1, e[1].bytes()))),
                    window,
                    cx,
                ),
                Some(KeyKind::Set) => form(
                    "Add a member",
                    vec![Field::value("Member", b"", false)],
                    page(Some("Already a member: SADD wrote nothing.")),
                    Box::new(move |e| Ok(edit::add_member(&name, e[0].bytes()))),
                    window,
                    cx,
                ),
                Some(KeyKind::ZSet) => form(
                    "Add a member",
                    vec![
                        Field::value("Member", b"", false),
                        Field::line("Score", "0"),
                    ],
                    page(Some(
                        "Already a member: ZADD NX wrote nothing. Change its score instead.",
                    )),
                    Box::new(move |e| edit::add_scored(&name, e[0].bytes(), &e[1].text())),
                    window,
                    cx,
                ),
                _ => form(
                    "Add an entry",
                    vec![
                        Field::line("Id (* lets the server give the next one)", "*"),
                        Field::value("Fields: field=value, one per line (text)", b"", false),
                    ],
                    page(None),
                    Box::new(move |e| {
                        edit::add_entry(&name, &e[0].text(), &String::from_utf8_lossy(e[1].bytes()))
                    }),
                    window,
                    cx,
                ),
            },
            Edit::Change(at_row) => {
                let (first, second) = row(at_row)?;
                match self.kind().cloned() {
                    Some(KeyKind::Hash) => {
                        let read =
                            edit::check(&[b"HGET", &name, &first], Expect::Bytes(second.clone()));
                        form(
                            "Edit the field's value",
                            vec![Field::value("Value", &second, true)],
                            page(None),
                            Box::new(move |e| {
                                Ok(edit::set_field(&name, &first, e[0].bytes(), &second)
                                    .guarded(typed(vec![read.clone()])))
                            }),
                            window,
                            cx,
                        )
                    }
                    Some(KeyKind::List) => {
                        let index = self.place.start + at_row as u64;
                        let read = edit::check(
                            &[b"LINDEX", &name, index.to_string().as_bytes()],
                            Expect::Bytes(second.clone()),
                        );
                        form(
                            "Edit the item",
                            vec![Field::value("Item", &second, true)],
                            page(None),
                            Box::new(move |e| {
                                Ok(edit::set_item(&name, index, e[0].bytes(), &second)
                                    .guarded(typed(vec![read.clone()])))
                            }),
                            window,
                            cx,
                        )
                    }
                    _ => {
                        let reads: Vec<_> = (String::from_utf8_lossy(&second).parse::<f64>())
                            .ok()
                            .map(|score| {
                                edit::check(&[b"ZSCORE", &name, &first], Expect::Score(score))
                            })
                            .into_iter()
                            .collect();
                        form(
                            "Change the score",
                            vec![Field::line("Score", &String::from_utf8_lossy(&second))],
                            page(None),
                            Box::new(move |e| {
                                edit::set_score(&name, &first, &e[0].text(), &second)
                                    .map(|plan| plan.guarded(typed(reads.clone())))
                            }),
                            window,
                            cx,
                        )
                    }
                }
            }
            Edit::Remove(at_row) => {
                let (first, second) = row(at_row)?;
                let (plan, read) = match self.kind() {
                    Some(KeyKind::Hash) => (
                        edit::remove_field(&name, &first),
                        edit::check(&[b"HGET", &name, &first], Expect::Bytes(second)),
                    ),
                    Some(KeyKind::Set) => (
                        edit::remove_member(&name, &first),
                        edit::check(&[b"SISMEMBER", &name, &first], Expect::Int(1)),
                    ),
                    Some(KeyKind::ZSet) => (
                        edit::remove_scored(&name, &first),
                        edit::check(&[b"ZSCORE", &name, &first], Expect::Present),
                    ),
                    _ => (
                        edit::delete_entry(&name, &String::from_utf8_lossy(&first)),
                        edit::check(&[b"XRANGE", &name, &first, &first], Expect::Items),
                    ),
                };
                direct(plan.guarded(typed(vec![read])), page(None), window, cx)
            }
        }
    }

    /// Row `row` of the page as bytes: a hash's field and value, a list's
    /// item (twice), a set's member, a sorted set's member and score, a
    /// stream entry's id.
    fn row_bytes(&self, row: usize) -> Option<(Vec<u8>, Vec<u8>)> {
        match &self.body {
            Body::Pairs(pairs) => pairs.get(row).cloned(),
            Body::Items(items) => items.get(row).map(|item| (item.clone(), item.clone())),
            Body::Entries { entries, .. } => entries
                .get(row)
                .map(|(id, _)| (id.as_bytes().to_vec(), Vec::new())),
            _ => None,
        }
    }

    /// A write's reply: its error said in plain words, a write that did
    /// nothing said, a `RENAMENX` refused by a taken name asked again as
    /// `RENAME`; then the page, and for a key-level edit the tree, read
    /// again.
    fn written(
        &mut self,
        reply: kerno_core::Result<RespValue>,
        then: Then,
        command: &[Vec<u8>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = match reply {
            Ok(value) => value,
            Err(error) => {
                edit::failed(&error, window, cx);
                self.refresh(window, cx);
                return;
            }
        };
        let nothing = matches!(value, RespValue::Int(0) | RespValue::Nil);
        let key_level = !matches!(then, Then::Page { .. });
        match then {
            Then::Page { zero: Some(said) } | Then::Key { zero: Some(said) } if nothing => {
                window.push_notification(Notification::warning(SharedString::from(said)), cx)
            }
            Then::Rename(to) if nothing => {
                let mut guard = edit::guard(&self.name, self.kind(), Vec::new());
                guard.keys.push(to.clone());
                let plan = edit::rename_over(&self.name, &to).guarded(guard);
                let after = after(
                    cx.entity().downgrade(),
                    Then::Renamed(to),
                    plan.command.clone(),
                );
                edit::ask_and_write(plan, &self.place(), window, cx, after);
                return;
            }
            Then::Rename(to) | Then::Renamed(to) => self.name = to,
            _ => {}
        }
        // The tree, and the Keys tabs of the database (K90 R7), follow.
        if key_level {
            let (connection, db) = (self.target.connection.clone(), self.db);
            let change = super::keys_tab::change_of(command, &value);
            let _ = self.navigator.update(cx, |navigator, cx| {
                navigator.redis_key_changed(&connection, db, change, cx)
            });
        }
        self.refresh(window, cx);
    }
}

impl Focusable for KeyTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// What a page's footer says of where it is.
fn place_text(header: &Header, body: &Body, place: &Place) -> String {
    let length = header.length.unwrap_or(0);
    let range = |start: u64, shown: usize, what: &str| {
        if shown == 0 {
            format!("No {what}")
        } else {
            format!(
                "{} {}–{} of {}",
                capitalised(what),
                thousands(start + 1),
                thousands(start + shown as u64),
                thousands(length)
            )
        }
    };
    match body {
        Body::String { offset, bytes } => format!(
            "Bytes {}–{} of {}",
            thousands(if bytes.is_empty() { 0 } else { offset + 1 }),
            thousands(offset + bytes.len() as u64),
            thousands(length)
        ),
        Body::Items(items) if header.kind == KeyKind::List => {
            range(place.start, items.len(), "items")
        }
        Body::Pairs(items) if header.kind == KeyKind::ZSet => {
            range(place.start, items.len(), "ranks")
        }
        Body::Items(items) => format!(
            "Page {} · {} members on it · {} in the set",
            place.cursors.len() + 1,
            thousands(items.len() as u64),
            thousands(length)
        ),
        Body::Pairs(items) => format!(
            "Page {} · {} fields on it · {} in the hash",
            place.cursors.len() + 1,
            thousands(items.len() as u64),
            thousands(length)
        ),
        Body::Entries { entries, .. } => format!(
            "{} entries, page {} from the newest · {} in the stream",
            thousands(entries.len() as u64),
            place.ids.len() + 1,
            thousands(length)
        ),
        _ => String::new(),
    }
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The menu of row `index` of the page: its edits, each greyed with its
/// reason where it cannot be done, and the copy of its value.
fn row_menu(
    view: &Entity<KeyTab>,
    index: usize,
    value: Vec<u8>,
    menu: PopupMenu,
    cx: &mut App,
) -> PopupMenu {
    let tab = view.read(cx);
    let edits: Vec<(Edit, &str, Option<String>)> = (tab.row_edits(index).into_iter())
        .map(|(edit, label)| (edit, label, tab.why_not(edit, cx)))
        .collect();
    let menu = edits.into_iter().fold(menu, |menu, (edit, label, why)| {
        let view = view.clone();
        menu.item(
            PopupMenuItem::new(SharedString::from(match &why {
                Some(why) => format!("{label} ({})", edit::short(why)),
                None => label.to_string(),
            }))
            .disabled(why.is_some())
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.edit(edit, window, cx);
                })
            }),
        )
    });
    menu.separator().item(
        PopupMenuItem::new("Copy the value")
            .on_click(move |_, window, cx| KeyTab::copy(text_of(&value), window, cx)),
    )
}

/// The words of a value in a row: one line, cut.
/// Drawn as a key name is (`KeyName::display`, D-179): a field, a member or
/// a value that hides or reorders text, or looks like another, is escaped
/// (a line feed reads `\n`, on its one line).
fn cell(bytes: &[u8]) -> SharedString {
    SharedString::from(super::head(bytes, 400).0)
}

impl Render for KeyTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The kit's editor paints its text above a dialog's overlay: a
        // dialog open over the tab (the value viewer) hides it meanwhile.
        let covered = window.has_active_dialog(cx);
        let theme = cx.theme().clone();
        let (muted, border, mono) = (
            theme.muted_foreground,
            theme.border,
            theme.mono_font_family.clone(),
        );
        let title = self.title();
        let header = self.header.clone();
        let facts = header.as_ref().map(|header| {
            let mut facts = vec![match (&header.kind, &self.body) {
                (_, Body::Hll) => "HyperLogLog".to_string(),
                (kind, _) => kind_word(kind).to_string(),
            }];
            if let Some(length) = header.length {
                facts.push(match header.kind {
                    KeyKind::String => byte_size(length),
                    KeyKind::Hash => format!("{} fields", thousands(length)),
                    KeyKind::Stream => format!("{} entries", thousands(length)),
                    _ => format!("{} items", thousands(length)),
                });
            }
            if let Some(encoding) = &header.encoding {
                facts.push(format!("encoding {encoding}"));
            }
            if let Some(memory) = header.memory {
                facts.push(format!("{} in memory", byte_size(memory.max(0) as u64)));
            }
            facts.push(match header.ttl_left() {
                Some(ms) if ms > 0 => format!("expires in {}", ttl_text(ms)),
                Some(_) => "expiring".into(),
                None => "no TTL".into(),
            });
            facts.join(" · ")
        });
        let view = cx.entity();
        let move_button = |id: &'static str, label: &'static str, to: Move, this: &Self| {
            let view = view.clone();
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .disabled(!this.can(to) || this.state == State::Loading)
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.go(to, window, cx));
                })
        };
        let toolbar = h_flex()
            .gap_1()
            .child(
                Button::new("redis-key-refresh")
                    .ghost()
                    .xsmall()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child({
                let view = view.clone();
                Button::new("redis-key-copy")
                    .ghost()
                    .xsmall()
                    .label("Copy")
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, cx| {
                        let tab = view.read(cx);
                        let (text, json) = (tab.page_text(), tab.page_json());
                        let commands = tab.page_commands();
                        let why = tab.why_no_commands();
                        menu.item(
                            PopupMenuItem::new("Copy as text").on_click(move |_, window, cx| {
                                Self::copy(text.clone(), window, cx)
                            }),
                        )
                        .item(
                            PopupMenuItem::new("Copy as JSON").on_click(move |_, window, cx| {
                                Self::copy(json.clone(), window, cx)
                            }),
                        )
                        .item(
                            PopupMenuItem::new(SharedString::from(match &why {
                                Some(why) => format!("Copy as redis-cli commands ({why})"),
                                None => "Copy as redis-cli commands".to_string(),
                            }))
                            .disabled(commands.is_none())
                            .on_click(move |_, window, cx| {
                                if let Some(commands) = commands.clone() {
                                    Self::copy(commands, window, cx)
                                }
                            }),
                        )
                    })
            })
            .child({
                // The key's edits (D-173), each greyed with its reason
                // where it cannot be done (a read-only connection).
                let view = view.clone();
                Button::new("redis-key-edit")
                    .ghost()
                    .xsmall()
                    .label("Edit")
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, cx| {
                        let tab = view.read(cx);
                        let edits: Vec<(Edit, &str, Option<String>)> = (tab.edits().into_iter())
                            .map(|(edit, label)| (edit, label, tab.why_not(edit, cx)))
                            .collect();
                        edits.into_iter().fold(menu, |menu, (edit, label, why)| {
                            let view = view.clone();
                            menu.item(
                                PopupMenuItem::new(SharedString::from(match &why {
                                    Some(why) => format!("{label} ({})", edit::short(why)),
                                    None => label.to_string(),
                                }))
                                .disabled(why.is_some())
                                .on_click(
                                    move |_, window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.edit(edit, window, cx);
                                        })
                                    },
                                ),
                            )
                        })
                    })
            });
        let head = v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        div()
                            .id("redis-key-name")
                            .test_support()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .child(title.clone())
                            .test_text(title.to_string()),
                    )
                    .child(toolbar),
            )
            .children(facts.map(|facts| {
                div()
                    .id("redis-key-facts")
                    .test_support()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(facts.clone()))
                    .test_text(facts)
            }));
        let body = match &self.state {
            State::Waiting | State::Loading if self.header.is_none() => div()
                .text_sm()
                .text_color(muted)
                .child("Reading the key…")
                .into_any_element(),
            State::Gone => div()
                .id("redis-key-gone")
                .test_support()
                .text_sm()
                .child(GONE)
                .test_text(GONE)
                .into_any_element(),
            State::Failed(why) => div()
                .id("redis-key-failed")
                .test_support()
                .text_sm()
                .text_color(theme.danger)
                .child(SharedString::from(why.clone()))
                .test_text(why.clone())
                .into_any_element(),
            _ => self.render_body(covered, cx).into_any_element(),
        };
        let footer = header
            .as_ref()
            .map(|header| place_text(header, &self.body, &self.place))
            .filter(|text| !text.is_empty());
        let paged = header.as_ref().is_some_and(|header| {
            !matches!(self.body, Body::Hll | Body::Other(_) | Body::Nothing)
                && (header.length.unwrap_or(0)
                    > match header.kind {
                        KeyKind::String => STRING_PAGE,
                        _ => u64::from(PAGE),
                    }
                    || self.can(Move::Next)
                    || self.can(Move::Previous))
        });
        let (newer, older) = match header.as_ref().map(|header| &header.kind) {
            Some(KeyKind::Stream) => ("Newer", "Older"),
            _ => ("Previous", "Next"),
        };
        v_flex()
            .id("redis-key-tab")
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .p_3()
            .gap_2()
            .bg(theme.background)
            .child(head)
            .child(div().h(px(1.)).bg(border))
            .child(div().flex_1().min_h_0().child(body))
            .when(paged || footer.is_some(), |this| {
                this.child(
                    h_flex()
                        .gap_1()
                        .justify_between()
                        .child(h_flex().gap_1().when(paged, |row| {
                            row.child(move_button("redis-key-first", "First", Move::First, self))
                                .child(move_button(
                                    "redis-key-previous",
                                    newer,
                                    Move::Previous,
                                    self,
                                ))
                                .child(move_button("redis-key-next", older, Move::Next, self))
                                .when(
                                    header.as_ref().is_some_and(|h| {
                                        matches!(
                                            h.kind,
                                            KeyKind::String | KeyKind::List | KeyKind::ZSet
                                        )
                                    }),
                                    |row| {
                                        row.child(move_button(
                                            "redis-key-last",
                                            "Last",
                                            Move::Last,
                                            self,
                                        ))
                                    },
                                )
                        }))
                        .children(footer.map(|footer| {
                            div()
                                .id("redis-key-place")
                                .test_support()
                                .text_xs()
                                .text_color(muted)
                                .child(SharedString::from(footer.clone()))
                                .test_text(footer)
                        })),
                )
            })
            .child({
                let said = self
                    .place()
                    .read_only_reason(cx)
                    .unwrap_or_else(|| edit::NO_UNDO.to_string());
                div()
                    .id("redis-key-edit-said")
                    .test_support()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(said.clone()))
                    .test_text(said)
            })
    }
}

impl KeyTab {
    fn render_body(&self, covered: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, mono) = (theme.muted_foreground, theme.mono_font_family.clone());
        let view = cx.entity();
        match &self.body {
            Body::Nothing => div().into_any_element(),
            Body::Hll => div()
                .id("redis-key-hll")
                .test_support()
                .text_sm()
                .child(HLL_NOT_COUNTED)
                .test_text(HLL_NOT_COUNTED)
                .into_any_element(),
            Body::Other(read) => {
                let (text, failed) = match read {
                    Ok(text) => (text.clone(), false),
                    Err(why) => (why.clone(), true),
                };
                div()
                    .id("redis-key-other")
                    .test_support()
                    .size_full()
                    .overflow_y_scroll()
                    .text_sm()
                    .when(!failed, |this| this.font_family(mono.clone()))
                    .when(failed, |this| this.text_color(muted))
                    .child(SharedString::from(text.clone()))
                    .test_text(text)
                    .into_any_element()
            }
            Body::String { bytes, .. } => {
                let views = self.views();
                let selected = views.iter().position(|v| *v == self.view).unwrap_or(0);
                let hint = std::str::from_utf8(bytes).ok().and_then(unix_time_hint);
                // The viewer says which bytes of the value it shows.
                let place = self
                    .header
                    .as_ref()
                    .map(|header| place_text(header, &self.body, &self.place))
                    .unwrap_or_default();
                let (title, value) = (format!("{} · {place}", self.title()), bytes.clone());
                v_flex()
                    .size_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_between()
                            .child(
                                TabBar::new("redis-string-views")
                                    .underline()
                                    .selected_index(selected)
                                    .on_click(cx.listener(
                                        move |this, index: &usize, window, cx| {
                                            if let Some(view) = this.views().get(*index) {
                                                this.set_view(*view, window, cx);
                                            }
                                        },
                                    ))
                                    .children(views.iter().map(|view| {
                                        Tab::new().label(match view {
                                            View::Text => "Text",
                                            View::Json => "JSON",
                                            View::Hex => "Hex",
                                        })
                                    })),
                            )
                            .child(
                                Button::new("redis-string-viewer")
                                    .ghost()
                                    .xsmall()
                                    .label("Open in the value viewer")
                                    .on_click(move |_, window, cx| {
                                        Self::view_value(
                                            &view,
                                            title.clone(),
                                            value.clone(),
                                            window,
                                            cx,
                                        )
                                    }),
                            ),
                    )
                    .children(hint.map(|hint| {
                        div()
                            .id("redis-string-time")
                            .test_support()
                            .text_xs()
                            .text_color(muted)
                            .child(SharedString::from(hint.clone()))
                            .test_text(hint)
                    }))
                    .child(div().flex_1().min_h_0().when(!covered, |this| {
                        this.child(
                            Editor::new(&self.editor)
                                .h_full()
                                .bordered(false)
                                .appearance(false)
                                .readonly(true)
                                .font_features(gpui_kit::FontFeatures::disable_ligatures()),
                        )
                    }))
                    .into_any_element()
            }
            body => {
                let rows = self.rows(body);
                let count = rows.len();
                let headers = self.headers();
                let border = theme.border;
                let first_width = px(if headers.0 == "#" || headers.0 == "Rank" {
                    90.
                } else {
                    220.
                });
                let view = view.clone();
                v_flex()
                    .size_full()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_3()
                            .text_xs()
                            .text_color(muted)
                            .child(div().w(first_width).flex_none().child(headers.0))
                            .child(div().flex_1().child(headers.1)),
                    )
                    .child(
                        div().flex_1().min_h_0().child(
                            uniform_list("redis-key-rows", count, move |range, _, _| {
                                range
                                    .map(|index| {
                                        let (first, second, value) = rows[index].clone();
                                        let view = view.clone();
                                        h_flex()
                                            .id(("redis-key-row", index))
                                            .w_full()
                                            .gap_3()
                                            .h(px(22.))
                                            .text_sm()
                                            .border_b_1()
                                            .border_color(border)
                                            .cursor_pointer()
                                            .child(
                                                div()
                                                    .w(first_width)
                                                    .flex_none()
                                                    .truncate()
                                                    .font_family(mono.clone())
                                                    .child(first.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(mono.clone())
                                                    .child(second),
                                            )
                                            // A double click shows the value whole.
                                            .on_click({
                                                let (view, value) = (view.clone(), value.clone());
                                                move |event, window, cx| {
                                                    if event.click_count() >= 2 {
                                                        KeyTab::view_value(
                                                            &view,
                                                            first.to_string(),
                                                            value.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                }
                                            })
                                            // The row's edits and its copy.
                                            .context_menu(move |menu, _, cx| {
                                                row_menu(&view, index, value.clone(), menu, cx)
                                            })
                                    })
                                    .collect()
                            })
                            .size_full(),
                        ),
                    )
                    .when_some(self.groups_line(), |this, line| {
                        this.child(
                            div()
                                .id("redis-stream-groups")
                                .test_support()
                                .text_xs()
                                .text_color(muted)
                                .child(SharedString::from(line.clone()))
                                .test_text(line),
                        )
                    })
                    .into_any_element()
            }
        }
    }

    /// The column names of the rows.
    fn headers(&self) -> (&'static str, &'static str) {
        match (self.header.as_ref().map(|h| &h.kind), &self.body) {
            (Some(KeyKind::Hash), _) => ("Field", "Value"),
            (Some(KeyKind::ZSet), _) => ("Score", "Member"),
            (Some(KeyKind::List), _) => ("#", "Item"),
            (Some(KeyKind::Stream), _) => ("Id", "Fields"),
            _ => ("Member", ""),
        }
    }

    /// The rows of the page: first column, second column, the value the
    /// viewer shows on a double click.
    pub fn rows(&self, body: &Body) -> Vec<(SharedString, SharedString, Vec<u8>)> {
        let zset = self
            .header
            .as_ref()
            .is_some_and(|h| h.kind == KeyKind::ZSet);
        match body {
            Body::Pairs(pairs) if zset => pairs
                .iter()
                .map(|(member, score)| (cell(score), cell(member), member.clone()))
                .collect(),
            // A value that looks like a Unix time says its date, as the
            // grid's cells do.
            Body::Pairs(pairs) => pairs
                .iter()
                .map(|(field, value)| {
                    let hint = std::str::from_utf8(value).ok().and_then(unix_time_hint);
                    let shown = match hint {
                        Some(hint) => format!("{}   ({hint})", cell(value)).into(),
                        None => cell(value),
                    };
                    (cell(field), shown, value.clone())
                })
                .collect(),
            Body::Items(items)
                if self
                    .header
                    .as_ref()
                    .is_some_and(|h| h.kind == KeyKind::List) =>
            {
                items
                    .iter()
                    .enumerate()
                    .map(|(at, item)| {
                        let index = self.place.start + at as u64;
                        (
                            SharedString::from(thousands(index)),
                            cell(item),
                            item.clone(),
                        )
                    })
                    .collect()
            }
            Body::Items(items) => items
                .iter()
                .map(|item| (cell(item), SharedString::default(), item.clone()))
                .collect(),
            Body::Entries { entries, .. } => entries
                .iter()
                .map(|(id, fields)| {
                    let text: Vec<String> = fields
                        .iter()
                        .map(|(f, v)| format!("{}={}", text_of(f), text_of(v)))
                        .collect();
                    let text = text.join("  ");
                    (
                        SharedString::from(id.clone()),
                        cell(text.as_bytes()),
                        text.into_bytes(),
                    )
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// A stream's consumer groups, read only.
    pub fn groups_line(&self) -> Option<String> {
        let Body::Entries { groups, .. } = &self.body else {
            return None;
        };
        Some(if groups.is_empty() {
            "No consumer group".into()
        } else {
            let groups: Vec<String> = groups
                .iter()
                .map(|group| {
                    format!(
                        "{} (pending {}, {} consumer{}, last delivered {})",
                        group.name,
                        group.pending,
                        group.consumers,
                        if group.consumers == 1 { "" } else { "s" },
                        group.last_delivered
                    )
                })
                .collect();
            format!("Consumer groups: {}", groups.join(" · "))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_and_replies_read_as_the_server_writes_them() {
        assert_eq!(double_text(f64::INFINITY), "inf");
        assert_eq!(double_text(f64::NEG_INFINITY), "-inf");
        assert_eq!(double_text(1.5), "1.5");
        // RESP3's [member, score] pairs and RESP2's flat list.
        let resp3 = RespValue::Array(vec![RespValue::Array(vec![
            RespValue::Bulk(b"a".to_vec()),
            RespValue::Double(f64::NEG_INFINITY),
        ])]);
        assert_eq!(scored(&resp3), vec![(b"a".to_vec(), b"-inf".to_vec())]);
        let resp2 = RespValue::Array(vec![
            RespValue::Bulk(b"a".to_vec()),
            RespValue::Bulk(b"1".to_vec()),
        ]);
        assert_eq!(scored(&resp2), vec![(b"a".to_vec(), b"1".to_vec())]);
        assert_eq!(text_of(b"\xff\xfe"), "\\xff\\xfe");
    }

    /// The review of D-179: a field, a member or a value is drawn as a key
    /// name is, so one that hides or reorders text, or looks like another,
    /// is escaped in its row; a console's string, simple reply and error
    /// too. Seen failing with `cell` as it was (the override drawn).
    #[test]
    fn a_row_and_a_console_reply_draw_bytes_as_a_key_name() {
        use super::super::console::summary;
        for hostile in ["a\u{202e}b", "user:\u{115f}1", "e\u{301}", "x\u{e0041}"] {
            assert!(cell(hostile.as_bytes()).contains("\\x"), "{hostile:?}");
            let bulk = RespValue::Bulk(hostile.as_bytes().to_vec());
            assert!(summary(&bulk).contains("\\x"), "{hostile:?}");
            let simple = RespValue::Simple(hostile.into());
            assert!(summary(&simple).contains("\\x"), "{hostile:?}");
            let error = RespValue::Error {
                code: Some("ERR".into()),
                message: format!("unknown command '{hostile}'"),
            };
            assert!(summary(&error).contains("\\x"), "{hostile:?}");
        }
        assert_eq!(cell("clé".as_bytes()).as_ref(), "clé");
        assert_eq!(cell(b"two\nlines").as_ref(), "two\\nlines");
        // Cut at 400 bytes between two characters, never inside one.
        let long = format!("a{}", "é".repeat(300));
        assert_eq!(
            cell(long.as_bytes()).as_ref(),
            format!("a{}", "é".repeat(199))
        );
    }
}
