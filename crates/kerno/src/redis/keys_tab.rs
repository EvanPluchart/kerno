//! The Keys tab of a Redis or Valkey database (K90 R7, D-192): a search, the
//! type chips and the keys read so far on the left, the chosen key's value
//! on the right through a [`KeyTab`]. The list reads `SCAN` pages through
//! the door ([`super::Reader::scan`]), the search as `MATCH` and a type chip
//! as `TYPE`, both on the server; its model, [`KeyList`], is plain data and
//! tested without a window.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{self, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::{
    ResizablePanelEvent, ResizableState, h_resizable, resizable_panel,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TestSupportExt as _, UniformListScrollHandle, WeakEntity, Window, div, px, uniform_list,
};
use kerno_core::describe;
use kerno_core::keyvalue::{KeyInfo, KeyKind, KeyName, RespValue, cli_quote};

use super::PAGE;
use super::browse::KeyEdit;
use super::edit::{self, EditForm, Where};
use super::key_tab::KeyTab;
use super::tree::{Key, KeyFilter, PAGES_PER_LOAD, Scan, kind_word, thousands, ttl_text};
use crate::bridge;
use crate::connections::manager::{Connections, ConnectionsEvent, Status};
use crate::navigator::view::Navigator;
use crate::query::tab::TabStatus;
use crate::settings::REDIS_KEYS_WIDTHS;
use crate::state::AppState;
use crate::tabs::Target;
use crate::theme;

/// How long the search waits after the last key typed before it scans.
pub const SEARCH_PAUSE: Duration = Duration::from_millis(300);

/// How long Up and Down wait before the key they reach is read: fast
/// arrows send one read, for the key they stop on.
pub const STEP_PAUSE: Duration = Duration::from_millis(150);

/// What the list says when the connection is not open.
pub const NOT_OPEN: &str =
    "The connection is not open: connect it (its row in the sidebar), then Refresh.";

/// The narrowest the value pane gets beside the list.
const VALUE_MIN: f32 = 320.;

/// A type chip of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    All,
    /// One of [`super::SCAN_TYPES`]: the server filters (`SCAN … TYPE`).
    Kind(&'static str),
    /// A module's type: filtered from the keys read, the server has no
    /// word for "any other type".
    Other,
}

impl Chip {
    /// The chips shown, "Other" last once a module type was seen.
    pub fn all(other: bool) -> Vec<Chip> {
        let mut chips = vec![Chip::All];
        chips.extend(super::SCAN_TYPES.iter().copied().map(Chip::Kind));
        if other {
            chips.push(Chip::Other);
        }
        chips
    }

    pub fn label(self) -> &'static str {
        match self {
            Chip::All => "All",
            Chip::Kind("string") => "String",
            Chip::Kind("hash") => "Hash",
            Chip::Kind("list") => "List",
            Chip::Kind("set") => "Set",
            Chip::Kind("zset") => "ZSet",
            Chip::Kind("stream") => "Stream",
            Chip::Kind(other) => other,
            Chip::Other => "Other",
        }
    }

    pub fn matches(self, kind: &KeyKind) -> bool {
        match self {
            Chip::All => true,
            Chip::Kind(word) => KeyKind::from_type(word) == *kind,
            Chip::Other => matches!(kind, KeyKind::Other(_)),
        }
    }
}

/// A key written from anywhere in the app, as a list follows it without a
/// scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChange {
    Deleted(Vec<u8>),
    Renamed { from: Vec<u8>, to: Vec<u8> },
    Copied { from: Vec<u8>, to: Vec<u8> },
    Created { name: Vec<u8>, kind: KeyKind },
    Expiry { name: Vec<u8>, ttl_ms: Option<i64> },
}

impl KeyChange {
    /// Whether the key `name` is one the write changed.
    pub fn touches(&self, name: &[u8]) -> bool {
        match self {
            KeyChange::Deleted(key)
            | KeyChange::Created { name: key, .. }
            | KeyChange::Expiry { name: key, .. } => key == name,
            KeyChange::Renamed { from, to } | KeyChange::Copied { from, to } => {
                from == name || to == name
            }
        }
    }
}

/// What a key-level write did, from its command and the server's reply:
/// `None` when it wrote nothing (`0`, nil) or is not a key-level command.
pub fn change_of(command: &[Vec<u8>], reply: &RespValue) -> Option<KeyChange> {
    let nothing = matches!(reply, RespValue::Int(0) | RespValue::Nil);
    let arg = |at: usize| command.get(at).cloned();
    let number =
        |at: usize| -> Option<i64> { std::str::from_utf8(command.get(at)?).ok()?.parse().ok() };
    let word = command.first()?.to_ascii_uppercase();
    match word.as_slice() {
        // Gone either way: deleted now, or before (0).
        b"UNLINK" | b"DEL" => Some(KeyChange::Deleted(arg(1)?)),
        _ if nothing => None,
        b"RENAME" | b"RENAMENX" => Some(KeyChange::Renamed {
            from: arg(1)?,
            to: arg(2)?,
        }),
        b"COPY" => Some(KeyChange::Copied {
            from: arg(1)?,
            to: arg(2)?,
        }),
        b"PERSIST" => Some(KeyChange::Expiry {
            name: arg(1)?,
            ttl_ms: None,
        }),
        b"EXPIRE" => Some(KeyChange::Expiry {
            name: arg(1)?,
            ttl_ms: Some(number(2)?.saturating_mul(1000)),
        }),
        b"EXPIREAT" => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis() as i64;
            Some(KeyChange::Expiry {
                name: arg(1)?,
                ttl_ms: Some(number(2)?.saturating_mul(1000) - now),
            })
        }
        _ => None,
    }
}

/// The key a new-key write made (`SET … NX`, `HSET`, `RPUSH`, …: the first
/// command of [`super::edit::new_key`]), `None` when it wrote nothing.
pub fn created(command: &[Vec<u8>], reply: &RespValue) -> Option<KeyChange> {
    if matches!(reply, RespValue::Int(0) | RespValue::Nil) {
        return None;
    }
    let kind = match command.first()?.to_ascii_uppercase().as_slice() {
        b"SET" => KeyKind::String,
        b"HSET" => KeyKind::Hash,
        b"RPUSH" => KeyKind::List,
        b"SADD" => KeyKind::Set,
        b"ZADD" => KeyKind::ZSet,
        b"XADD" => KeyKind::Stream,
        b"JSON.SET" => KeyKind::Other("ReJSON-RL".into()),
        _ => return None,
    };
    Some(KeyChange::Created {
        name: command.get(1)?.clone(),
        kind,
    })
}

/// A key's type as `TYPE` answers it (`zset`), for its badge's colours.
fn type_word(kind: &KeyKind) -> &str {
    match kind {
        KeyKind::String => "string",
        KeyKind::Hash => "hash",
        KeyKind::List => "list",
        KeyKind::Set => "set",
        KeyKind::ZSet => "zset",
        KeyKind::Stream => "stream",
        KeyKind::Other(word) => word,
    }
}

/// The word a key's type badge shows.
pub fn badge(kind: &KeyKind) -> String {
    match kind {
        KeyKind::String => "STRING".into(),
        KeyKind::Hash => "HASH".into(),
        KeyKind::List => "LIST".into(),
        KeyKind::Set => "SET".into(),
        KeyKind::ZSet => "ZSET".into(),
        KeyKind::Stream => "STREAM".into(),
        KeyKind::Other(word) => match word.as_str() {
            "ReJSON-RL" => "JSON".into(),
            "MBbloom--" => "BLOOM".into(),
            "TSDB-TYPE" => "TIMESERIES".into(),
            word => word.chars().take(12).collect::<String>().to_uppercase(),
        },
    }
}

/// One element of a `SCAN MATCH` glob: every one but `*` takes one byte.
enum Token {
    Star,
    Any,
    Byte(u8),
    Class {
        negated: bool,
        ranges: Vec<(u8, u8)>,
    },
}

fn tokens(pattern: &[u8]) -> Vec<Token> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < pattern.len() {
        let byte = pattern[at];
        at += 1;
        out.push(match byte {
            b'*' => Token::Star,
            b'?' => Token::Any,
            b'\\' if at < pattern.len() => {
                at += 1;
                Token::Byte(pattern[at - 1])
            }
            b'[' => {
                let negated = pattern.get(at) == Some(&b'^');
                at += usize::from(negated);
                let mut ranges = Vec::new();
                // As the server reads it: up to `]` or the pattern's end.
                while at < pattern.len() && pattern[at] != b']' {
                    let mut low = pattern[at];
                    if low == b'\\' && at + 1 < pattern.len() {
                        at += 1;
                        low = pattern[at];
                    }
                    if pattern.get(at + 1) == Some(&b'-') && at + 2 < pattern.len() {
                        let high = pattern[at + 2];
                        ranges.push((low.min(high), low.max(high)));
                        at += 3;
                    } else {
                        ranges.push((low, low));
                        at += 1;
                    }
                }
                at += 1;
                Token::Class { negated, ranges }
            }
            byte => Token::Byte(byte),
        });
    }
    out
}

/// Whether `name` matches `pattern` as `SCAN MATCH` reads it (`*`, `?`,
/// `[…]`, `[^…]`, `\`): for a key the app wrote, never sent to the server.
/// The last star is the one tried again, so it is linear in the name.
pub fn glob(pattern: &[u8], name: &[u8]) -> bool {
    let tokens = tokens(pattern);
    let takes = |token: &Token, byte: u8| match token {
        Token::Star => false,
        Token::Any => true,
        Token::Byte(want) => *want == byte,
        Token::Class { negated, ranges } => {
            ranges
                .iter()
                .any(|(low, high)| (*low..=*high).contains(&byte))
                != *negated
        }
    };
    let (mut t, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match tokens.get(t) {
            Some(Token::Star) => {
                star = Some((t, n));
                t += 1;
            }
            Some(token) if takes(token, name[n]) => {
                t += 1;
                n += 1;
            }
            _ => match star {
                Some((at, from)) => {
                    t = at + 1;
                    n = from + 1;
                    star = Some((at, from + 1));
                }
                None => return false,
            },
        }
    }
    tokens[t..].iter().all(|token| matches!(token, Token::Star))
}

/// "1 key", "1,001 keys".
pub fn keys(count: usize) -> String {
    match count {
        1 => "1 key".into(),
        count => format!("{} keys", thousands(count as u64)),
    }
}

/// The keys of a database the Keys tab lists: its scan, the search and the
/// chip it was read with, the rows in bytewise order, the chosen key.
#[derive(Debug)]
pub struct KeyList {
    pub db: u32,
    /// The keys the server says the database holds (`INFO keyspace`).
    pub total: Option<u64>,
    pub scan: Scan,
    generation: u64,
    pub search: Option<KeyFilter>,
    pub chip: Chip,
    /// The names shown, sorted: rebuilt when the scan or a filter changes,
    /// never on each frame.
    rows: Vec<Vec<u8>>,
    pub selected: Option<Vec<u8>>,
    /// A module's type was read: the "Other" chip shows.
    pub seen_other: bool,
}

impl KeyList {
    pub fn new(db: u32, total: Option<u64>) -> Self {
        Self {
            db,
            total,
            scan: Scan::default(),
            generation: 0,
            search: None,
            chip: Chip::All,
            rows: Vec::new(),
            selected: None,
            seen_other: false,
        }
    }

    /// A new scan (a refresh, a search, a chip): what was read goes, a page
    /// of the scan before is dropped. Its generation.
    pub fn restart(&mut self) -> u64 {
        self.generation += 1;
        self.scan = Scan::new(self.generation);
        self.rows.clear();
        self.generation
    }

    /// A new search: the scan read again, `None` when it did not change.
    pub fn set_search(&mut self, search: Option<KeyFilter>) -> Option<u64> {
        let search = search.filter(|search| !search.text.is_empty());
        if search == self.search {
            return None;
        }
        let kind = self.selected_kind();
        self.search = search;
        self.forget_hidden(kind);
        Some(self.restart())
    }

    pub fn set_chip(&mut self, chip: Chip) -> Option<u64> {
        if chip == self.chip {
            return None;
        }
        let kind = self.selected_kind();
        self.chip = chip;
        self.forget_hidden(kind);
        Some(self.restart())
    }

    fn selected_kind(&self) -> Option<KeyKind> {
        let name = self.selected.as_deref()?;
        self.key(name).map(|key| key.kind.clone())
    }

    /// The chosen key, of type `kind`, is no longer chosen once the new
    /// search or chip leaves it out: its value is not shown beside a list
    /// without it.
    fn forget_hidden(&mut self, kind: Option<KeyKind>) {
        if let (Some(name), Some(kind)) = (&self.selected, kind)
            && !self.shows(name, &kind)
        {
            self.selected = None;
        }
    }

    /// The `MATCH` the scan sends.
    pub fn pattern(&self) -> Option<Vec<u8>> {
        self.search.as_ref().map(KeyFilter::pattern)
    }

    /// The `TYPE` the scan sends.
    pub fn kind(&self) -> Option<&'static str> {
        match self.chip {
            Chip::Kind(kind) => Some(kind),
            _ => None,
        }
    }

    /// Whether the list shows every key the scan reads.
    pub fn filtered(&self) -> bool {
        self.search.is_some() || self.chip != Chip::All
    }

    /// A page of the scan `generation`; whether to read the next one.
    pub fn page(&mut self, generation: u64, next: u64, keys: Vec<KeyInfo>) -> bool {
        if generation == self.generation {
            self.seen_other |= keys.iter().any(|key| matches!(key.kind, KeyKind::Other(_)));
        }
        let (more, added) = self.scan.page(generation, next, keys, PAGE as usize);
        if !added.is_empty() {
            self.rebuild();
        }
        more
    }

    fn rebuild(&mut self) {
        let chip = self.chip;
        self.rows = (self.scan.keys())
            .filter(|(_, key)| chip.matches(&key.kind))
            .map(|(name, _)| name.to_vec())
            .collect();
    }

    pub fn rows(&self) -> &[Vec<u8>] {
        &self.rows
    }

    pub fn key(&self, name: &[u8]) -> Option<&Key> {
        self.scan.key(name)
    }

    /// Where the chosen key is in the rows.
    pub fn selected_row(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        self.rows
            .binary_search_by(|row| row.as_slice().cmp(selected))
            .ok()
    }

    /// The row `by` rows from the chosen one (the first when none is), held
    /// at the ends.
    pub fn step(&self, by: isize) -> Option<Vec<u8>> {
        let last = self.rows.len().checked_sub(1)?;
        let row = match self.selected_row() {
            Some(row) => row.saturating_add_signed(by).min(last),
            None => 0,
        };
        self.rows.get(row).cloned()
    }

    /// Whether a key the app wrote belongs in the list as it is filtered.
    fn shows(&self, name: &[u8], kind: &KeyKind) -> bool {
        self.chip.matches(kind)
            && (self.search.as_ref()).is_none_or(|search| glob(&search.pattern(), name))
    }

    /// A key written from anywhere in the app: the list follows it without
    /// a scan. A deleted chosen key gives its place to the next row (the
    /// one before at the end).
    pub fn apply(&mut self, change: &KeyChange) {
        let read = Instant::now();
        match change {
            KeyChange::Deleted(name) => {
                if self.selected.as_deref() == Some(name) {
                    let row = self.selected_row();
                    self.selected = row.and_then(|row| {
                        (self.rows.get(row + 1))
                            .or_else(|| row.checked_sub(1).and_then(|row| self.rows.get(row)))
                            .cloned()
                    });
                }
                self.scan.forget(name);
            }
            KeyChange::Renamed { from, to } => {
                let key = self.scan.key(from).cloned();
                self.scan.forget(from);
                if let Some(key) = key.filter(|key| self.shows(to, &key.kind)) {
                    self.scan.insert(to.clone(), key);
                }
                if self.selected.as_ref() == Some(from) {
                    self.selected = Some(to.clone());
                }
            }
            KeyChange::Copied { from, to } => {
                if let Some(key) = self.scan.key(from).cloned()
                    && self.shows(to, &key.kind)
                {
                    self.scan.insert(to.clone(), key);
                }
            }
            KeyChange::Created { name, kind } => {
                if self.shows(name, kind) {
                    let key = Key {
                        kind: kind.clone(),
                        ttl_ms: None,
                        read,
                    };
                    self.scan.insert(name.clone(), key);
                }
            }
            KeyChange::Expiry { name, ttl_ms } => {
                if let Some(key) = self.scan.key(name).cloned() {
                    let key = Key {
                        ttl_ms: *ttl_ms,
                        read,
                        ..key
                    };
                    self.scan.insert(name.clone(), key);
                }
            }
        }
        self.rebuild();
    }

    /// The line under the list: how far the scan got, in words.
    pub fn count_line(&self) -> String {
        let scan = &self.scan;
        let (seen, shown) = (scan.seen(), self.rows.len());
        let holds = match self.total {
            Some(total) => format!(" · db{} holds {}", self.db, keys(total as usize)),
            None => String::new(),
        };
        let said = match (&scan.running, scan.done) {
            (Some(running), _) => format!(
                "Reading keys… {} found in {} pages",
                thousands(running.found as u64),
                running.pages
            ),
            (None, true) if shown == 0 && self.filtered() => "No key matches".into(),
            (None, true) if shown == 0 => format!("db{} has no key", self.db),
            (None, true) if self.filtered() => format!("Scan complete: {shown} found"),
            (None, true) => format!("Scan complete: {}", keys(shown)),
            (None, false) if scan.pages == 0 && scan.error.is_none() => "Reading keys…".into(),
            (None, false) if self.filtered() => {
                format!("{} found so far{holds}", thousands(shown as u64))
            }
            (None, false) => match self.total {
                Some(total) => format!(
                    "{} of {} read",
                    thousands(seen as u64),
                    keys(total as usize)
                ),
                None => format!("{} read so far", keys(seen)),
            },
        };
        let said = match self.chip {
            Chip::Other => {
                format!("{said}. Other types are picked from the keys read, not by the server")
            }
            _ => said,
        };
        let said = match scan.refused_count() {
            0 => said,
            refused => format!(
                "{said}; {} more that this user may not read (NOPERM), not listed",
                thousands(refused as u64)
            ),
        };
        match scan.paused {
            true => format!(
                "{said}. Kerno paused after {PAGES_PER_LOAD} pages without finding {} new keys: \
                 Load more reads on",
                thousands(u64::from(PAGE))
            ),
            false => said,
        }
    }
}

/// What a menu entry of the tab does.
type Run = Box<dyn Fn(&mut KeysTab, &mut Window, &mut Context<KeysTab>)>;

/// A database's Keys tab (K90 R7, D-192).
pub struct KeysTab {
    /// The list's: Up, Down, Enter, `/`, F2 and Delete work there.
    focus_handle: FocusHandle,
    connections: Entity<Connections>,
    navigator: WeakEntity<Navigator>,
    target: Target,
    pub list: KeyList,
    search: Entity<InputState>,
    /// The search is a glob as `SCAN MATCH` reads it.
    pattern: bool,
    /// The chosen key's value: one tab, made at the first choice.
    value: Option<Entity<KeyTab>>,
    scroll: UniformListScrollHandle,
    split: Entity<ResizableState>,
    /// Restored and not shown yet: reads nothing.
    hidden: bool,
    /// A scan was started since the tab opened (or was shown).
    read: bool,
    /// New key… was asked from this tab: the key it makes is chosen.
    awaiting_new: bool,
    scanning: Option<Task<()>>,
    counting: Option<Task<()>>,
    searching: Option<Task<()>>,
    stepping: Option<Task<()>>,
    _ticking: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl KeysTab {
    pub fn new(
        target: Target,
        connections: Entity<Connections>,
        navigator: WeakEntity<Navigator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let db = (target.database.as_deref())
            .and_then(|db| db.parse().ok())
            .unwrap_or(0);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search key names"));
        let split = cx.new(|_| ResizableState::default());
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.searching = Some(cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(SEARCH_PAUSE).await;
                        let _ = this.update(cx, |this, cx| this.apply_search(cx));
                    }));
                }
                InputEvent::PressEnter { .. } => {
                    this.searching = None;
                    this.apply_search(cx);
                }
                _ => {}
            }),
            // The width is kept once a drag ends, for every Keys tab.
            cx.subscribe(&split, |_, split, _: &ResizablePanelEvent, cx| {
                if let Some(width) = split.read(cx).sizes().first() {
                    let width = f32::from(*width)
                        .clamp(*REDIS_KEYS_WIDTHS.start(), *REDIS_KEYS_WIDTHS.end());
                    AppState::update_settings(cx, |settings| settings.redis_keys_width = width);
                }
            }),
            // Opened before its connection, or the connection came back: it
            // reads once connected.
            cx.subscribe(&connections, |this, connections, event, cx| {
                if let ConnectionsEvent::StatusChanged { id } = event
                    && *id == this.target.connection
                    && matches!(connections.read(cx).status(id), Status::Connected { .. })
                    && (!this.read || this.list.scan.error.is_some())
                {
                    this.refresh(cx);
                }
            }),
        ];
        let ticking = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = this.update(cx, |this, cx| {
                    if !this.hidden && !this.list.rows().is_empty() {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    return;
                }
            }
        });
        let mut tab = Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            connections,
            navigator,
            target,
            list: KeyList::new(db, None),
            search,
            pattern: false,
            value: None,
            scroll: UniformListScrollHandle::new(),
            split,
            hidden: false,
            read: false,
            awaiting_new: false,
            scanning: None,
            counting: None,
            searching: None,
            stepping: None,
            _ticking: ticking,
            _subscriptions: subscriptions,
        };
        tab.refresh(cx);
        tab
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn title(&self) -> SharedString {
        SharedString::from(format!("db{} · Keys", self.list.db))
    }

    /// The key tab of the value pane, once a key was chosen; for tests.
    #[cfg(test)]
    pub fn value(&self) -> Option<&Entity<KeyTab>> {
        self.value.as_ref()
    }

    /// The search as typed; for tests.
    #[cfg(test)]
    pub fn search_text(&self, cx: &App) -> String {
        self.search.read(cx).value().to_string()
    }

    /// The split of the list and the value; for tests.
    #[cfg(test)]
    pub fn split(&self) -> &Entity<ResizableState> {
        &self.split
    }

    fn place(&self) -> Where {
        Where {
            connections: self.connections.clone(),
            connection: self.target.connection.clone(),
            db: self.list.db,
        }
    }

    /// Why this tab writes nothing (a read-only connection), if so.
    pub fn read_only(&self, cx: &App) -> Option<String> {
        self.place().read_only_reason(cx)
    }

    /// What the status bar says: the value pane's when a key is shown, as
    /// a key tab says it; the database's otherwise.
    pub fn status(&self, cx: &App) -> TabStatus {
        let scanning = self.list.scan.running.is_some();
        if let Some(value) = &self.value {
            let mut status = value.read(cx).status(cx);
            status.running |= scanning;
            return status;
        }
        TabStatus {
            connection: (self.connections.read(cx).get(&self.target.connection))
                .map(|saved| saved.config.name.clone()),
            read_only: super::connection_read_only(&self.connections, &self.target.connection, cx),
            database: Some(format!("db{}", self.list.db)),
            transaction: kerno_core::TxState::Idle,
            running: scanning,
            rows: None,
            elapsed: None,
            notices: 0,
            pending: 0,
        }
    }

    /// Reads nothing until shown (a tab restored at start).
    pub fn defer_until_shown(&mut self, cx: &mut Context<Self>) {
        self.hidden = true;
        // The read the tab started when made is dropped: shown, it reads.
        self.read = false;
        self.cancel(cx);
        if let Some(value) = &self.value {
            value.update(cx, |value, cx| value.defer_until_shown(cx));
        }
    }

    pub fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.hidden) {
            if !self.read {
                self.refresh(cx);
            }
            if let Some(value) = &self.value {
                value.update(cx, |value, cx| value.reveal(window, cx));
            }
        }
    }

    /// Stops the scan and the reads in flight (the tab closed, Cmd+.).
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.list.scan.stop();
        self.list.scan.running = None;
        self.scanning = None;
        self.counting = None;
        self.searching = None;
        self.stepping = None;
        if let Some(value) = &self.value {
            value.update(cx, |value, cx| value.cancel(cx));
        }
        cx.notify();
    }

    /// Reads the keys again from the first page, with the same search and
    /// chip; the chosen key stays chosen when it is still there.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.hidden {
            return;
        }
        self.read = true;
        self.list.restart();
        self.scanning = None;
        self.count(cx);
        self.load_more(cx);
    }

    /// Refresh, the value pane too.
    fn refresh_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
        if let Some(value) = &self.value {
            value.update(cx, |value, cx| value.refresh(window, cx));
        }
    }

    /// `DBSIZE`: what the count line puts the keys read against.
    fn count(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = self.place().reader(cx) else {
            return;
        };
        let db = self.list.db;
        let reading = bridge::spawn(cx, reader.run(db, vec![b"DBSIZE".to_vec()]));
        self.counting = Some(cx.spawn(async move |this, cx| {
            let total = match reading.await {
                Ok(RespValue::Int(total)) => Some(total.max(0) as u64),
                _ => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.list.total = total;
                cx.notify();
            });
        }));
    }

    /// Reads `SCAN` pages until [`PAGE`] keys not seen yet are found or the
    /// scan ends, each page off the UI thread, the rows shown as they come,
    /// and a Stop between two pages.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(generation) = self.list.scan.begin() else {
            return;
        };
        let db = self.list.db;
        cx.notify();
        self.scanning = Some(cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, cx| {
                    if this.list.scan.generation != generation {
                        return None;
                    }
                    let Some(reader) = this.place().reader(cx) else {
                        this.list.scan.failed(generation, NOT_OPEN.into());
                        cx.notify();
                        return None;
                    };
                    let (cursor, pattern) = (this.list.scan.cursor, this.list.pattern());
                    let scan = reader.scan(db, cursor, pattern, this.list.kind(), PAGE);
                    Some(bridge::spawn(cx, scan))
                });
                let Some(page) = next.ok().flatten() else {
                    return;
                };
                let page = page.await;
                let more = this.update(cx, |this, cx| {
                    let more = match page {
                        Ok(page) => {
                            this.list.scan.refused(generation, page.refused);
                            this.list.page(generation, page.cursor, page.keys)
                        }
                        Err(error) => {
                            this.list
                                .scan
                                .failed(generation, describe(&error).to_string());
                            false
                        }
                    };
                    cx.notify();
                    more
                });
                if !more.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    /// Asks the scan to stop after the page in flight.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.list.scan.stop();
        cx.notify();
    }

    pub fn set_chip(&mut self, chip: Chip, cx: &mut Context<Self>) {
        if self.list.set_chip(chip).is_some() {
            self.forget_value();
            self.scanning = None;
            self.load_more(cx);
        }
    }

    /// The value pane empties when the chosen key left the list.
    fn forget_value(&mut self) {
        if self.list.selected.is_none() {
            self.stepping = None;
            self.value = None;
        }
    }

    /// The search as typed, sent to the server as the scan's `MATCH`.
    pub fn apply_search(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().to_string();
        let search = KeyFilter {
            text,
            pattern: self.pattern,
        };
        if self.list.set_search(Some(search)).is_some() {
            self.forget_value();
            self.scanning = None;
            self.load_more(cx);
        }
        cx.notify();
    }

    pub fn set_pattern(&mut self, pattern: bool, cx: &mut Context<Self>) {
        self.pattern = pattern;
        self.apply_search(cx);
    }

    /// Empties the search and the chip: every key read again.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.searching = None;
        self.list.chip = Chip::All;
        self.list.search = None;
        self.refresh(cx);
    }

    /// Puts the keyboard in the search, its text selected (⌘F, `/`).
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.focus(window, cx);
            search.select_all(window, cx);
        });
    }

    fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        if self.list.selected.is_none()
            && let Some(first) = self.list.step(0)
        {
            self.choose(first, false, window, cx);
        }
    }

    /// Chooses the key `name`: its value is read at once, or after
    /// [`STEP_PAUSE`] when `soon` (the arrows), the read before dropped.
    pub fn choose(
        &mut self,
        name: Vec<u8>,
        soon: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list.selected = Some(name);
        if let Some(row) = self.list.selected_row() {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
        if !soon {
            self.stepping = None;
            self.show(window, cx);
            return;
        }
        self.stepping = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(STEP_PAUSE).await;
            let _ = this.update_in(cx, |this, window, cx| this.show(window, cx));
        }));
    }

    /// The chosen key in the value pane: one key tab, the read before it
    /// cancelled by the next.
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.list.selected.clone() else {
            self.value = None;
            return;
        };
        match &self.value {
            Some(value) => value.update(cx, |value, cx| {
                if value.name() != name.as_slice() {
                    value.open_key(name, window, cx);
                }
            }),
            None => {
                let (target, connections) = (self.target.clone(), self.connections.clone());
                let navigator = self.navigator.clone();
                let value =
                    cx.new(|cx| KeyTab::new(target, name, connections, navigator, window, cx));
                self.value = Some(value);
            }
        }
        cx.notify();
    }

    /// Opens `name` in its own tab.
    pub fn open_in_tab(&mut self, name: Vec<u8>, cx: &mut Context<Self>) {
        let (connection, db) = (self.target.connection.clone(), self.list.db);
        let _ = self.navigator.update(cx, |navigator, cx| {
            navigator.redis_open_key(&connection, db, name, cx)
        });
    }

    /// A key edit of the row `name`, asked first, as the tree's (D-173).
    pub fn edit_key(
        &mut self,
        name: Vec<u8>,
        what: KeyEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        let (at, key) = (self.place(), self.list.key(&name).cloned());
        (self.navigator.update(cx, |navigator, cx| {
            navigator.redis_edit_known_key(at, (name, key), what, window, cx)
        }))
        .ok()
        .flatten()
    }

    /// New key…: the tree's form, in this database; the key made is chosen.
    pub fn new_key(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        let at = self.place();
        self.awaiting_new = at.read_only_reason(cx).is_none();
        (self.navigator.update(cx, |navigator, cx| {
            navigator.redis_new_key_then(at, Vec::new(), false, window, cx)
        }))
        .ok()
        .flatten()
    }

    pub fn new_console(&mut self, cx: &mut Context<Self>) {
        let (connection, db) = (self.target.connection.clone(), self.list.db);
        let _ = self.navigator.update(cx, |navigator, cx| {
            navigator.redis_new_console(&connection, db, cx)
        });
    }

    /// A key of this database written anywhere in the app: the list follows
    /// it without a scan, the value pane reads its key again when the write
    /// touched it, and a key made from this tab is chosen.
    pub fn apply(&mut self, change: &KeyChange, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.list.selected.clone();
        self.list.apply(change);
        if let KeyChange::Created { name, .. } = change
            && std::mem::take(&mut self.awaiting_new)
        {
            self.list.selected = Some(name.clone());
        }
        if self.list.selected != before {
            if let Some(row) = self.list.selected_row() {
                self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            }
            self.show(window, cx);
        } else if let Some(value) = &self.value
            && change.touches(value.read(cx).name())
        {
            value.update(cx, |value, cx| value.refresh(window, cx));
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        let selected = self.list.selected.clone();
        match keystroke.key.as_str() {
            "down" | "up" => {
                let by = if keystroke.key == "down" { 1 } else { -1 };
                if let Some(name) = self.list.step(by) {
                    self.choose(name, true, window, cx);
                }
            }
            "enter" => {
                if let Some(name) = selected {
                    self.open_in_tab(name, cx);
                }
            }
            "/" => self.focus_search(window, cx),
            "f2" => {
                if let Some(name) = selected {
                    self.edit_key(name, KeyEdit::Rename, window, cx);
                }
            }
            "delete" | "backspace" => {
                if let Some(name) = selected {
                    self.edit_key(name, KeyEdit::Delete, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The row menu: the tree's key menu, each edit greyed with its reason
    /// on a read-only connection.
    fn row_menu(view: &Entity<Self>, name: Vec<u8>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let tab = view.read(cx);
        let read_only = tab.read_only(cx);
        let kind = tab.list.key(&name).map(|key| key.kind.clone());
        let act = |label: &str, run: Run| {
            let view = view.clone();
            PopupMenuItem::new(SharedString::from(label.to_string()))
                .on_click(move |_, window, cx| view.update(cx, |this, cx| run(this, window, cx)))
        };
        let copy = |text: String| -> Run {
            Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
        };
        let mut menu = menu
            .item(act("Open in a tab", {
                let name = name.clone();
                Box::new(move |this, _, cx| this.open_in_tab(name.clone(), cx))
            }))
            .separator()
            .item(act("Copy name", copy(KeyName(name.clone()).display())))
            .item(act("Copy name for redis-cli", copy(cli_quote(&name))));
        menu = match kind {
            Some(KeyKind::String) => menu.item(act("Copy value", {
                let name = name.clone();
                Box::new(move |this, window, cx| {
                    let (connection, db) = (this.target.connection.clone(), this.list.db);
                    let name = name.clone();
                    let _ = this.navigator.update(cx, |navigator, cx| {
                        navigator.redis_copy_value(&connection, db, name, window, cx)
                    });
                })
            })),
            _ => menu.item(
                PopupMenuItem::new("Copy value (open the key to copy its values)").disabled(true),
            ),
        };
        menu = menu
            .separator()
            .item(act(
                "Refresh",
                Box::new(|this, window, cx| this.refresh_all(window, cx)),
            ))
            .separator();
        for what in [
            KeyEdit::Rename,
            KeyEdit::Ttl,
            KeyEdit::Duplicate,
            KeyEdit::Delete,
        ] {
            menu = match &read_only {
                Some(why) => menu.item(
                    PopupMenuItem::new(SharedString::from(format!(
                        "{} ({})",
                        what.label(),
                        edit::short(why)
                    )))
                    .disabled(true),
                ),
                None => {
                    let name = name.clone();
                    menu.item(act(
                        what.label(),
                        Box::new(move |this, window, cx| {
                            this.edit_key(name.clone(), what, window, cx);
                        }),
                    ))
                }
            };
        }
        menu
    }

    /// The tab's own actions: its toolbar, and a right-click on empty space.
    fn tab_menu(view: &Entity<Self>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let read_only = view.read(cx).read_only(cx);
        let (new_key, refresh, console) = (view.clone(), view.clone(), view.clone());
        menu.item(
            PopupMenuItem::new(SharedString::from(match &read_only {
                Some(why) => format!("New key… ({})", edit::short(why)),
                None => "New key…".to_string(),
            }))
            .disabled(read_only.is_some())
            .on_click(move |_, window, cx| {
                new_key.update(cx, |this, cx| {
                    this.new_key(window, cx);
                })
            }),
        )
        .item(
            PopupMenuItem::new("Refresh").on_click(move |_, window, cx| {
                refresh.update(cx, |this, cx| this.refresh_all(window, cx))
            }),
        )
        .item(
            PopupMenuItem::new("New console")
                .on_click(move |_, _, cx| console.update(cx, |this, cx| this.new_console(cx))),
        )
    }
}

impl Focusable for KeysTab {
    /// The search: what has the keyboard when the tab is shown.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }
}

/// A small text button with an accessible name and a tooltip.
fn tool(id: &'static str, label: &'static str, tip: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .label(label)
        .accessibility_label(label)
        .tooltip(tip)
}

impl Render for KeysTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn is shown: a tab restored as the active one reads (it was
        // never activated).
        if self.hidden {
            cx.defer_in(window, |this, window, cx| this.reveal(window, cx));
        }
        let theme = cx.theme().clone();
        let view = cx.entity();
        let read_only = self.read_only(cx);
        let db = self.list.db;
        let scan = &self.list.scan;
        let rows = self.list.rows().len();
        let toolbar = h_flex()
            .id("redis-keys-toolbar")
            .w_full()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .mr_2()
                    .child(SharedString::from(format!("db{db}"))),
            )
            .child(
                tool(
                    "redis-keys-new",
                    "New key…",
                    "Make a key in this database (asked first)",
                )
                .when_some(read_only.clone(), |button, why| {
                    button.disabled(true).tooltip(SharedString::from(why))
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.new_key(window, cx);
                })),
            )
            .child(
                tool(
                    "redis-keys-refresh",
                    "Refresh",
                    "Read the keys again (the search kept)",
                )
                .on_click(cx.listener(|this, _, window, cx| this.refresh_all(window, cx))),
            )
            .child(
                tool(
                    "redis-keys-console",
                    "New console",
                    "A command console on this database",
                )
                .on_click(cx.listener(|this, _, _, cx| this.new_console(cx))),
            )
            .context_menu({
                let view = view.clone();
                move |menu, _, cx| Self::tab_menu(&view, menu, cx)
            });

        let search = h_flex()
            .id("redis-keys-search")
            .gap_1()
            .tooltip(|window, cx| {
                Tooltip::new("Search key names, on the server (SCAN MATCH)")
                    .action(&crate::actions::SearchKeys, Some("RedisKeys"))
                    .build(window, cx)
            })
            // Esc empties the search, then gives the keyboard to the list;
            // Down goes to the list; Tab moves on as everywhere.
            .capture_action(cx.listener(|this, _: &input::Escape, window, cx| {
                cx.stop_propagation();
                if this.search.read(cx).value().is_empty() {
                    this.focus_list(window, cx);
                } else {
                    this.search
                        .update(cx, |search, cx| search.set_value("", window, cx));
                    this.searching = None;
                    this.apply_search(cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &input::MoveDown, window, cx| {
                cx.stop_propagation();
                this.focus_list(window, cx);
            }))
            .capture_action(cx.listener(|_, _: &input::IndentInline, window, cx| {
                cx.stop_propagation();
                window.focus_next(cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.search).small().cleanable(true)),
            )
            .child(
                theme::chip("redis-keys-pattern", self.pattern)
                    .xsmall()
                    .label("Pattern")
                    .accessibility_label("Read the search as a pattern")
                    .tooltip(
                        "Read the search as a glob pattern (*, ?, […]); off, the name contains it",
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let pattern = !this.pattern;
                        this.set_pattern(pattern, cx)
                    })),
            );

        let chips = h_flex().flex_wrap().gap_1().children(
            Chip::all(self.list.seen_other || self.list.chip == Chip::Other)
                .into_iter()
                .enumerate()
                .map(|(at, chip)| {
                    let tip = match chip {
                        Chip::All => "Every type".to_string(),
                        Chip::Kind(word) => format!(
                            "Only the {}s (SCAN … TYPE {word})",
                            kind_word(&KeyKind::from_type(word))
                        ),
                        Chip::Other => "A module's types, picked from the keys read".to_string(),
                    };
                    theme::chip(("redis-keys-chip", at), self.list.chip == chip)
                        .xsmall()
                        .label(chip.label())
                        .accessibility_label(SharedString::from(format!("{} keys", chip.label())))
                        .tooltip(SharedString::from(tip))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_chip(chip, cx)))
                }),
        );

        let muted = theme.muted_foreground;
        let said = |id: &'static str, text: String| {
            div()
                .id(id)
                .test_support()
                .text_sm()
                .text_color(muted)
                .child(SharedString::from(text.clone()))
                .test_text(text)
        };
        let done = scan.done && scan.running.is_none();
        let body = if rows > 0 {
            let selected = self.list.selected.clone();
            let mono = theme.mono_font_family.clone();
            let (active, hover) = (theme.list_active, theme.list_hover);
            uniform_list(
                "redis-keys-rows",
                rows,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let view = cx.entity();
                    range
                        .map(|index| {
                            let name = this.list.rows()[index].clone();
                            let key = this.list.key(&name);
                            let kind = key.map(|key| key.kind.clone()).unwrap_or(KeyKind::String);
                            let ttl = key.and_then(|key| {
                                key.ttl_ms
                                    .map(|ms| ms - key.read.elapsed().as_millis() as i64)
                            });
                            let word = match &kind {
                                KeyKind::Other(_) => "other",
                                kind => type_word(kind),
                            };
                            let (fill, text) = theme::key_badge(word);
                            let label = super::label(&name);
                            let ttl_said = ttl.map(|ms| match ms {
                                ms if ms > 0 => ttl_text(ms),
                                _ => "expired".to_string(),
                            });
                            let aria = format!(
                                "{label}, {}{}",
                                kind_word(&kind),
                                ttl_said
                                    .as_ref()
                                    .map(|ttl| format!(", expires in {ttl}"))
                                    .unwrap_or_default()
                            );
                            let chosen = selected.as_ref() == Some(&name);
                            h_flex()
                                .id(("redis-keys-row", index))
                                .test_support()
                                .aria_label(SharedString::from(aria))
                                .w_full()
                                .h(px(26.))
                                .px_2()
                                .gap_2()
                                .text_sm()
                                .cursor_pointer()
                                // The chosen row keeps its colour under the pointer.
                                .when(chosen, |row| row.bg(active))
                                .when(!chosen, |row| row.hover(|row| row.bg(hover)))
                                .child(
                                    div().flex_none().w(px(64.)).child(
                                        div()
                                            .px_1()
                                            .rounded_sm()
                                            .text_xs()
                                            .font_semibold()
                                            .text_center()
                                            .truncate()
                                            .bg(theme::pick(fill, cx))
                                            .text_color(theme::pick(text, cx))
                                            .child(SharedString::from(badge(&kind))),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .child(SharedString::from(label.clone()))
                                        .test_text(label),
                                )
                                .children(ttl_said.map(|ttl| {
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(SharedString::from(ttl))
                                }))
                                .on_click({
                                    let (view, name) = (view.clone(), name.clone());
                                    move |event, window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.focus_handle.focus(window, cx);
                                            if event.click_count() >= 2 {
                                                this.open_in_tab(name.clone(), cx);
                                            } else {
                                                this.choose(name.clone(), false, window, cx);
                                            }
                                        })
                                    }
                                })
                                .context_menu({
                                    let view = view.clone();
                                    move |menu, _, cx| Self::row_menu(&view, name.clone(), menu, cx)
                                })
                        })
                        .collect()
                }),
            )
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .into_any_element()
        } else if let Some(error) = scan.error.clone().filter(|_| scan.pages == 0) {
            v_flex()
                .flex_1()
                .items_start()
                .gap_2()
                .p_2()
                .child(
                    div()
                        .id("redis-keys-failed")
                        .test_support()
                        .text_sm()
                        .text_color(theme.danger)
                        .child(SharedString::from(error.clone()))
                        .test_text(error),
                )
                .child(
                    tool("redis-keys-retry", "Retry", "Read the keys again")
                        // A bordered button: the state's way out, not a label.
                        .with_variant(ButtonVariant::Default)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
                .into_any_element()
        } else if done && self.list.filtered() {
            let what = match self.list.chip {
                Chip::All | Chip::Other => "No key".to_string(),
                Chip::Kind(word) => format!("No {}", kind_word(&KeyKind::from_type(word))),
            };
            let said_back = match &self.list.search {
                Some(search) if search.pattern => {
                    format!("{what} matches the pattern {}", search.text)
                }
                Some(search) => format!("{what} contains “{}”", search.text),
                None => format!("db{db} holds no key of this type"),
            };
            v_flex()
                .flex_1()
                .items_start()
                .gap_2()
                .p_2()
                .child(said("redis-keys-no-match", said_back))
                .child(
                    tool(
                        "redis-keys-clear",
                        "Clear the search",
                        "Every key of the database again",
                    )
                    // A bordered button: the state's way out, not a label.
                    .with_variant(ButtonVariant::Default)
                    .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
                )
                .into_any_element()
        } else if done {
            v_flex()
                .flex_1()
                .items_start()
                .gap_2()
                .p_2()
                .child(said("redis-keys-empty", format!("db{db} has no key")))
                .child(
                    tool(
                        "redis-keys-empty-new",
                        "New key…",
                        "Make a key in this database (asked first)",
                    )
                    // A bordered button: the state's way out, not a label.
                    .with_variant(ButtonVariant::Default)
                    .when_some(read_only.clone(), |button, why| {
                        button.disabled(true).tooltip(SharedString::from(why))
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_key(window, cx);
                    })),
                )
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .p_2()
                .child(said("redis-keys-reading", "Reading keys…".into()))
                .into_any_element()
        };

        let count = self.list.count_line();
        let footer = v_flex()
            .gap_1()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("redis-keys-count")
                    .test_support()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(count.clone()))
                    .test_text(count),
            )
            .when_some(
                scan.error.clone().filter(|_| scan.pages > 0),
                |this, error| {
                    this.child(
                        div()
                            .id("redis-keys-error")
                            .test_support()
                            .text_xs()
                            .text_color(theme.danger)
                            .child(SharedString::from(error.clone()))
                            .test_text(error),
                    )
                },
            )
            .child(
                h_flex()
                    .gap_1()
                    .when(scan.running.is_some(), |this| {
                        this.child(
                            tool("redis-keys-stop", "Stop", "Stop reading after this page")
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .when(
                        !scan.done && scan.running.is_none() && scan.pages > 0,
                        |this| {
                            this.child(
                                tool("redis-keys-more", "Load more", "Read the next keys (1,000)")
                                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                            )
                        },
                    ),
            );

        let left = v_flex()
            .id("redis-keys-list")
            .track_focus(&self.focus_handle)
            .key_context("RedisKeysList")
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .min_w_0()
            .child(v_flex().gap_1p5().p_2().child(search).child(chips))
            .child(body)
            .child(footer)
            .context_menu({
                let view = view.clone();
                move |menu, _, cx| Self::tab_menu(&view, menu, cx)
            });

        let right = match &self.value {
            Some(value) => div()
                .id("redis-keys-value")
                .size_full()
                .overflow_y_scroll()
                .child(value.clone()),
            None => {
                let hint =
                    "↑ ↓ move through the keys · Enter opens one in its own tab · / searches";
                // Said only when there is a key to choose.
                div()
                    .id("redis-keys-value")
                    .size_full()
                    .when(rows > 0, |pane| {
                        pane.child(
                            v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .child(said(
                                    "redis-keys-choose",
                                    "Choose a key to see its value".into(),
                                ))
                                .child(div().text_xs().text_color(muted).child(hint)),
                        )
                    })
            }
        };

        let width = AppState::get(cx).settings.redis_keys_width;
        v_flex()
            .id("redis-keys-tab")
            .test_support()
            .key_context("RedisKeys")
            .size_full()
            .bg(theme.background)
            .child(toolbar)
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("redis-keys-split")
                        .with_state(&self.split)
                        .child(
                            resizable_panel()
                                .size(px(width))
                                .size_range(
                                    px(*REDIS_KEYS_WIDTHS.start())..px(*REDIS_KEYS_WIDTHS.end()),
                                )
                                .fixed()
                                .child(left),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(VALUE_MIN)..Pixels::MAX)
                                .child(right),
                        ),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &[u8], kind: KeyKind) -> KeyInfo {
        KeyInfo {
            name: KeyName(name.to_vec()),
            kind,
            ttl_ms: None,
        }
    }

    fn words(words: &[&str]) -> Vec<Vec<u8>> {
        words.iter().map(|word| word.as_bytes().to_vec()).collect()
    }

    fn names(list: &KeyList) -> Vec<&[u8]> {
        list.rows().iter().map(Vec::as_slice).collect()
    }

    /// Pages are merged by name, a key a later page lists again shown once,
    /// the rows in bytewise order whatever order the pages came in (a byte
    /// above 0x7f after `z`). Seen failing with the rows appended in the
    /// pages' order instead of rebuilt from the scan.
    #[test]
    fn pages_merge_once_in_bytewise_order() {
        let mut list = KeyList::new(0, Some(5));
        let generation = list.restart();
        list.scan.begin();
        let first = vec![
            info(b"user:2", KeyKind::Hash),
            info(b"\xffraw", KeyKind::String),
        ];
        assert!(list.page(generation, 7, first));
        let second = vec![
            info(b"user:2", KeyKind::Hash),
            info(b"a", KeyKind::List),
            info(b"Z", KeyKind::Set),
        ];
        list.page(generation, 0, second);
        assert_eq!(names(&list), [&b"Z"[..], b"a", b"user:2", b"\xffraw"]);
        assert_eq!(list.scan.seen(), 4);
    }

    /// A new search or chip starts a new scan: a page of the scan before,
    /// arriving late, is dropped, and the rows start empty. Seen failing
    /// with `set_search` keeping the scan's generation.
    #[test]
    fn a_search_or_a_chip_drops_the_scan_before() {
        let mut list = KeyList::new(0, None);
        let old = list.restart();
        list.page(old, 9, vec![info(b"a", KeyKind::String)]);
        let search = KeyFilter {
            text: "user".into(),
            pattern: false,
        };
        let new = list.set_search(Some(search.clone())).unwrap();
        assert_ne!(new, old);
        assert!(list.rows().is_empty());
        list.page(old, 0, vec![info(b"late", KeyKind::String)]);
        assert!(list.rows().is_empty(), "a late page of the old scan listed");
        assert_eq!(
            list.set_search(Some(search)),
            None,
            "the same search read again"
        );
        assert_eq!(list.pattern(), Some(b"*user*".to_vec()));
        let chip = list.set_chip(Chip::Kind("hash")).unwrap();
        list.page(new, 0, vec![info(b"user:late", KeyKind::Hash)]);
        assert!(list.rows().is_empty());
        list.page(chip, 0, vec![info(b"user:1", KeyKind::Hash)]);
        assert_eq!(names(&list), [&b"user:1"[..]]);
        assert_eq!(list.kind(), Some("hash"));
        assert_eq!(
            list.set_search(Some(KeyFilter::default()))
                .map(|_| list.pattern()),
            Some(None)
        );
    }

    /// The count line in each state of the scan, its denominator honest:
    /// what was read against what the database holds, a filtered list's
    /// matches never put over the database's total. Seen failing with the
    /// filtered line said as "N of TOTAL read".
    #[test]
    fn the_count_line_says_each_state() {
        let mut list = KeyList::new(0, Some(100_033));
        let generation = list.restart();
        assert_eq!(list.count_line(), "Reading keys…");
        let page = |from: usize, to: usize| -> Vec<KeyInfo> {
            (from..to)
                .map(|at| info(format!("k{at}").as_bytes(), KeyKind::String))
                .collect()
        };
        list.scan.begin();
        assert!(list.page(generation, 5, page(0, 600)));
        assert_eq!(list.count_line(), "Reading keys… 600 found in 1 pages");
        // A "Load more" ends once it found a page's worth.
        assert!(!list.page(generation, 6, page(600, 1001)));
        assert_eq!(list.count_line(), "1,001 of 100,033 keys read");
        list.page(generation, 0, Vec::new());
        assert_eq!(list.count_line(), "Scan complete: 1,001 keys");

        let mut search = KeyList::new(0, Some(100_033));
        search.set_search(Some(KeyFilter {
            text: "k1".into(),
            pattern: false,
        }));
        let generation = search.set_chip(Chip::Kind("string")).unwrap();
        search.page(generation, 3, vec![info(b"k1", KeyKind::String)]);
        assert_eq!(
            search.count_line(),
            "1 found so far · db0 holds 100,033 keys"
        );
        search.page(generation, 0, Vec::new());
        assert_eq!(search.count_line(), "Scan complete: 1 found");

        let mut none = KeyList::new(3, Some(0));
        let generation = none.restart();
        none.page(generation, 0, Vec::new());
        assert_eq!(none.count_line(), "db3 has no key");
        let generation = none.set_chip(Chip::Kind("zset")).unwrap();
        none.page(generation, 0, Vec::new());
        assert_eq!(none.count_line(), "No key matches");

        let mut other = KeyList::new(0, None);
        let generation = other.set_chip(Chip::Other).unwrap();
        other.page(
            generation,
            4,
            vec![
                info(b"doc", KeyKind::Other("ReJSON-RL".into())),
                info(b"s", KeyKind::String),
            ],
        );
        assert_eq!(names(&other), [&b"doc"[..]]);
        assert!(other.seen_other);
        assert_eq!(other.kind(), None, "Other is never sent as a TYPE");
        assert_eq!(
            other.count_line(),
            "1 found so far. Other types are picked from the keys read, not by the server"
        );
    }

    fn listed(names: &[&[u8]]) -> KeyList {
        let mut list = KeyList::new(0, None);
        let generation = list.restart();
        list.page(
            generation,
            0,
            names.iter().map(|name| info(name, KeyKind::Hash)).collect(),
        );
        list
    }

    /// A search or a chip that leaves the chosen key out forgets it; one
    /// that keeps it keeps it. Seen failing with `forget_hidden` doing
    /// nothing (the hash still chosen under the String chip).
    #[test]
    fn a_filter_that_leaves_the_chosen_key_out_forgets_it() {
        let mut list = listed(&[b"user:1", b"user:2"]);
        list.selected = Some(b"user:1".to_vec());
        list.set_chip(Chip::Kind("hash"));
        assert_eq!(list.selected.as_deref(), Some(&b"user:1"[..]));
        let mut list = listed(&[b"user:1", b"user:2"]);
        list.selected = Some(b"user:1".to_vec());
        list.set_chip(Chip::Kind("string"));
        assert_eq!(list.selected, None);
        let mut list = listed(&[b"user:1", b"user:2"]);
        list.selected = Some(b"user:1".to_vec());
        let search = |text: &str| KeyFilter {
            text: text.into(),
            pattern: false,
        };
        list.set_search(Some(search("user:")));
        assert_eq!(list.selected.as_deref(), Some(&b"user:1"[..]));
        let mut list = listed(&[b"user:1", b"user:2"]);
        list.selected = Some(b"user:1".to_vec());
        list.set_search(Some(search("cache:")));
        assert_eq!(list.selected, None);
    }

    /// A delete, a rename, a copy, a new key and an expiry made anywhere in
    /// the app change the list without a scan; a chosen key deleted gives
    /// its place to the next row, the one before at the end, none when it
    /// was the only one. Seen failing with the selection cleared on a
    /// delete.
    #[test]
    fn a_write_changes_the_list_and_the_selection() {
        let mut list = listed(&[b"a", b"b", b"c"]);
        list.selected = Some(b"b".to_vec());
        list.apply(&KeyChange::Deleted(b"b".to_vec()));
        assert_eq!(names(&list), [&b"a"[..], b"c"]);
        assert_eq!(list.selected.as_deref(), Some(&b"c"[..]));
        list.apply(&KeyChange::Deleted(b"c".to_vec()));
        assert_eq!(list.selected.as_deref(), Some(&b"a"[..]));
        list.apply(&KeyChange::Deleted(b"a".to_vec()));
        assert_eq!(list.selected, None);

        let mut list = listed(&[b"a", b"b"]);
        list.selected = Some(b"a".to_vec());
        list.apply(&KeyChange::Renamed {
            from: b"a".to_vec(),
            to: b"z".to_vec(),
        });
        assert_eq!(names(&list), [&b"b"[..], b"z"]);
        assert_eq!(list.selected.as_deref(), Some(&b"z"[..]));
        assert_eq!(list.key(b"z").map(|key| &key.kind), Some(&KeyKind::Hash));
        list.apply(&KeyChange::Copied {
            from: b"b".to_vec(),
            to: b"b:copy".to_vec(),
        });
        list.apply(&KeyChange::Created {
            name: b"new".to_vec(),
            kind: KeyKind::String,
        });
        assert_eq!(names(&list), [&b"b"[..], b"b:copy", b"new", b"z"]);
        list.apply(&KeyChange::Expiry {
            name: b"z".to_vec(),
            ttl_ms: Some(60_000),
        });
        assert_eq!(list.key(b"z").and_then(|key| key.ttl_ms), Some(60_000));

        // A key that does not match the search or the chip is not listed.
        let mut list = listed(&[b"user:1"]);
        list.search = Some(KeyFilter {
            text: "user:*".into(),
            pattern: true,
        });
        list.apply(&KeyChange::Created {
            name: b"order:1".to_vec(),
            kind: KeyKind::Hash,
        });
        list.apply(&KeyChange::Created {
            name: b"user:2".to_vec(),
            kind: KeyKind::Hash,
        });
        list.chip = Chip::Kind("hash");
        list.apply(&KeyChange::Created {
            name: b"user:3".to_vec(),
            kind: KeyKind::String,
        });
        assert_eq!(names(&list), [&b"user:1"[..], b"user:2"]);
    }

    /// Up and Down move from the chosen row and stop at the ends; with none
    /// chosen, the first row. Seen failing with `.min(last)` taken out (Down
    /// on the last row chose nothing).
    #[test]
    fn the_arrows_step_through_the_rows() {
        let mut list = listed(&[b"a", b"b", b"c"]);
        assert_eq!(list.step(1).as_deref(), Some(&b"a"[..]));
        list.selected = Some(b"b".to_vec());
        assert_eq!(list.step(1).as_deref(), Some(&b"c"[..]));
        assert_eq!(list.step(-1).as_deref(), Some(&b"a"[..]));
        list.selected = Some(b"c".to_vec());
        assert_eq!(list.step(1).as_deref(), Some(&b"c"[..]));
        list.selected = Some(b"a".to_vec());
        assert_eq!(list.step(-1).as_deref(), Some(&b"a"[..]));
    }

    /// What a key-level write did, from its command and reply: a reply of
    /// 0 or nil wrote nothing, but a key UNLINK did not find is gone all
    /// the same. Seen failing with the 0 of a refused RENAMENX taken as a
    /// rename.
    #[test]
    fn a_write_is_read_from_its_command_and_reply() {
        let one = RespValue::Int(1);
        assert_eq!(
            change_of(&words(&["UNLINK", "k"]), &RespValue::Int(0)),
            Some(KeyChange::Deleted(b"k".to_vec()))
        );
        assert_eq!(
            change_of(&words(&["RENAMENX", "a", "b"]), &one),
            Some(KeyChange::Renamed {
                from: b"a".to_vec(),
                to: b"b".to_vec()
            })
        );
        assert_eq!(
            change_of(&words(&["RENAMENX", "a", "b"]), &RespValue::Int(0)),
            None
        );
        assert_eq!(
            change_of(&words(&["RENAME", "a", "b"]), &RespValue::Okay),
            Some(KeyChange::Renamed {
                from: b"a".to_vec(),
                to: b"b".to_vec()
            })
        );
        assert_eq!(
            change_of(&words(&["COPY", "a", "b"]), &one),
            Some(KeyChange::Copied {
                from: b"a".to_vec(),
                to: b"b".to_vec()
            })
        );
        assert_eq!(
            change_of(&words(&["COPY", "a", "b"]), &RespValue::Int(0)),
            None
        );
        assert_eq!(
            change_of(&words(&["EXPIRE", "k", "60"]), &one),
            Some(KeyChange::Expiry {
                name: b"k".to_vec(),
                ttl_ms: Some(60_000)
            })
        );
        assert_eq!(
            change_of(&words(&["PERSIST", "k"]), &one),
            Some(KeyChange::Expiry {
                name: b"k".to_vec(),
                ttl_ms: None
            })
        );
        let in_an_hour = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let Some(KeyChange::Expiry {
            ttl_ms: Some(ms), ..
        }) = change_of(&words(&["EXPIREAT", "k", &in_an_hour.to_string()]), &one)
        else {
            panic!("EXPIREAT not read");
        };
        assert!((3_590_000..=3_600_000).contains(&ms), "{ms}");
        assert_eq!(
            change_of(&words(&["HSET", "k", "f", "v"]), &one),
            None,
            "a value edit"
        );
        assert_eq!(
            created(&words(&["HSET", "k", "f", "v"]), &one),
            Some(KeyChange::Created {
                name: b"k".to_vec(),
                kind: KeyKind::Hash
            })
        );
        assert_eq!(
            created(&words(&["SET", "k", "v", "NX"]), &RespValue::Nil),
            None
        );
        assert_eq!(
            created(&words(&["JSON.SET", "k", "$", "{}"]), &RespValue::Okay).map(|change| {
                match change {
                    KeyChange::Created { kind, .. } => kind,
                    other => panic!("{other:?}"),
                }
            }),
            Some(KeyKind::Other("ReJSON-RL".into()))
        );
    }

    /// The glob a key the app wrote is matched with, as the server reads
    /// `MATCH`: stars, `?` for one byte, classes with ranges and `^`, `\`
    /// for a byte as written, and the escaped search Kerno sends for a part
    /// of a name. Seen failing with `?` refusing every byte.
    #[test]
    fn a_glob_matches_as_the_server_does() {
        for (pattern, name, hit) in [
            (&b"*"[..], &b""[..], true),
            (b"user:*", b"user:1", true),
            (b"user:*", b"users", false),
            (b"*:1", b"a:b:1", true),
            (b"h?llo", b"hello", true),
            (b"h?llo", b"hllo", false),
            (b"h[ae]llo", b"hallo", true),
            (b"h[^e]llo", b"hello", false),
            (b"h[a-b]llo", b"hbllo", true),
            (b"h[b-a]llo", b"hallo", true),
            (b"a\\*b", b"a*b", true),
            (b"a\\*b", b"axb", false),
            (
                b"*a*a*a*b",
                b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                false,
            ),
            (b"**", b"x", true),
        ] {
            assert_eq!(
                glob(pattern, name),
                hit,
                "{} ~ {}",
                pattern.escape_ascii(),
                name.escape_ascii()
            );
        }
        let search = KeyFilter {
            text: "a*[b]".into(),
            pattern: false,
        };
        assert!(glob(&search.pattern(), b"xa*[b]y"));
        assert!(!glob(&search.pattern(), b"xaZb"));
    }

    /// Module types are badged by their short name. Seen failing with the
    /// `ReJSON-RL` arm taken out ("REJSON-RL").
    #[test]
    fn a_badge_names_the_type() {
        assert_eq!(badge(&KeyKind::ZSet), "ZSET");
        assert_eq!(badge(&KeyKind::Other("ReJSON-RL".into())), "JSON");
        assert_eq!(badge(&KeyKind::Other("vectorset".into())), "VECTORSET");
    }
}
