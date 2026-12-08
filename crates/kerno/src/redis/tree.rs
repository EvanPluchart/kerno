//! The key browser of a Redis or Valkey connection in the sidebar's tree
//! (M13 sketch A), as plain data: the server's databases with their key
//! counts, and under each the keys read so far by `SCAN` pages, grouped by
//! prefix on a separator. The navigator runs the reads ([`super::Reader`])
//! and gives the pages back; nothing here touches a server or the UI.
//!
//! A `SCAN` guarantees neither order nor uniqueness: keys are merged by
//! name, and a count is always "seen so far", never a total the scan does
//! not know. Key names are bytes: a row's id holds them in hex, its label
//! shows them escaped when they are not printable UTF-8.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Instant;

use kerno_core::keyvalue::{KeyInfo, KeyKind, KeyName, RespValue};

use super::PAGE;
use crate::navigator::model::Item;

/// Separates the segments of a row's local id (as the SQL tree's).
const SEP: char = '\u{1f}';

/// The number of databases listed when the server does not say (`CONFIG
/// GET databases` needs `@admin`): the servers' default.
pub const DEFAULT_DATABASES: u32 = 16;

/// The pages one "Load more" reads at most (D-181): a filter that matches
/// few keys of a large database reads many empty pages, legitimately, and a
/// broken or hostile server can answer empty pages for ever; past these, it
/// pauses and says so, and Load more reads on.
pub const PAGES_PER_LOAD: u64 = 256;

/// What the user asked the keys of a database to match.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyFilter {
    /// As typed.
    pub text: String,
    /// The text is a glob (`*`, `?`, `[…]`) as `SCAN MATCH` reads it; else
    /// a part of the name, found as written.
    pub pattern: bool,
}

impl KeyFilter {
    /// The `MATCH` pattern it sends: the text escaped and in `*…*` unless
    /// it is a pattern.
    pub fn pattern(&self) -> Vec<u8> {
        if self.pattern {
            return self.text.as_bytes().to_vec();
        }
        let mut pattern = b"*".to_vec();
        pattern.extend(super::literal_pattern(self.text.as_bytes()));
        pattern.push(b'*');
        pattern
    }

    /// How the database's line says it.
    pub fn shown(&self) -> String {
        if self.pattern {
            format!("Keys matching the pattern {}", self.text)
        } else {
            format!("Keys containing “{}”", self.text)
        }
    }
}

/// A key as the tree knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub kind: KeyKind,
    /// Milliseconds left when it was read; `None`: it does not expire.
    pub ttl_ms: Option<i64>,
    /// When its TTL was read.
    pub read: Instant,
}

/// A prefix group: what is below it.
#[derive(Debug, Default)]
struct Group {
    groups: BTreeMap<Vec<u8>, Group>,
    /// Full names of the keys directly in it.
    keys: BTreeSet<Vec<u8>>,
    /// Keys seen below it, at every depth.
    count: usize,
}

/// A database's `SCAN` as far as it got: the pages merged by name, a key
/// seen twice kept once, a late page of an older scan dropped. The tree
/// groups its keys by prefix; the Keys tab lists them (K90 R7).
#[derive(Debug, Default)]
pub struct Scan {
    /// The next page's cursor.
    pub cursor: u64,
    /// The server said the scan is over (cursor 0 after a page).
    pub done: bool,
    /// Every key seen, by name: in bytewise order.
    keys: BTreeMap<Vec<u8>, Key>,
    /// Keys the scan listed whose type this user may not read (`NOPERM`):
    /// counted where the scan's progress is said, never shown as keys.
    refused: HashSet<Vec<u8>>,
    /// A "Load more" in flight: its pages until it found enough.
    pub running: Option<Running>,
    /// Why the last page failed.
    pub error: Option<String>,
    /// The last "Load more" read [`PAGES_PER_LOAD`] pages without finding
    /// what it looked for, and paused.
    pub paused: bool,
    /// Pages read.
    pub pages: u64,
    /// Given when the scan starts: a late page of an older scan is dropped.
    pub generation: u64,
}

impl Scan {
    /// A scan not read yet, given its generation.
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            ..Self::default()
        }
    }

    /// Starts a "Load more": its generation, `None` when one runs already
    /// or the scan is over.
    pub fn begin(&mut self) -> Option<u64> {
        if self.running.is_some() || self.done {
            return None;
        }
        self.error = None;
        self.paused = false;
        self.running = Some(Running {
            found: 0,
            pages: 0,
            stop: false,
        });
        Some(self.generation)
    }

    /// Asks the "Load more" to stop after the page in flight.
    pub fn stop(&mut self) -> bool {
        match self.running.as_mut() {
            Some(running) => {
                running.stop = true;
                true
            }
            None => false,
        }
    }

    /// A page of the scan `generation` arrived: its keys merged by name.
    /// Returns whether to read the next page (the "Load more" has not found
    /// `wanted` new keys yet, was not stopped, and the scan goes on), and
    /// the names it added.
    pub fn page(
        &mut self,
        generation: u64,
        next: u64,
        keys: Vec<KeyInfo>,
        wanted: usize,
    ) -> (bool, Vec<Vec<u8>>) {
        if self.generation != generation {
            return (false, Vec::new());
        }
        let read = Instant::now();
        let mut added = Vec::new();
        for key in keys {
            let entry = Key {
                kind: key.kind,
                ttl_ms: key.ttl_ms,
                read,
            };
            if self.keys.insert(key.name.0.clone(), entry).is_none() {
                added.push(key.name.0);
            }
        }
        // The cursor sent, answered again: a server that does so would keep
        // Kerno reading the same page for ever (D-180's hostile server).
        let stuck = next != 0 && next == self.cursor;
        self.cursor = next;
        self.pages += 1;
        self.done = next == 0;
        if stuck {
            self.running = None;
            self.error = Some(format!(
                "The server answered the scan with the cursor Kerno sent ({next}): reading on would \
                 read the same page for ever, so Kerno stopped. The keys found so far are listed."
            ));
            return (false, added);
        }
        let Some(running) = &mut self.running else {
            return (false, added);
        };
        running.found += added.len();
        running.pages += 1;
        let looking = !self.done && !running.stop && running.found < wanted;
        let more = looking && running.pages < PAGES_PER_LOAD;
        if !more {
            self.paused = looking;
            self.running = None;
        }
        (more, added)
    }

    /// Keys of a page of the scan `generation` that this user may not
    /// read: before [`Scan::page`] of the same page.
    pub fn refused(&mut self, generation: u64, names: Vec<KeyName>) {
        if self.generation == generation {
            self.refused.extend(names.into_iter().map(|name| name.0));
        }
    }

    /// How many keys this user may not read the scan listed.
    pub fn refused_count(&self) -> usize {
        self.refused.len()
    }

    /// A page of the scan `generation` failed.
    pub fn failed(&mut self, generation: u64, why: String) {
        if self.generation == generation {
            self.running = None;
            self.error = Some(why);
        }
    }

    /// The key `name`, when it was seen.
    pub fn key(&self, name: &[u8]) -> Option<&Key> {
        self.keys.get(name)
    }

    /// Every key seen, in bytewise order of their names.
    pub fn keys(&self) -> impl Iterator<Item = (&[u8], &Key)> {
        self.keys.iter().map(|(name, key)| (name.as_slice(), key))
    }

    /// Keys seen so far.
    pub fn seen(&self) -> usize {
        self.keys.len()
    }

    /// The key `name` known now, without a scan: written from the app (a
    /// new key, a copy, a rename's new name), or read again. Whether it was
    /// not listed before.
    pub fn insert(&mut self, name: Vec<u8>, key: Key) -> bool {
        self.keys.insert(name, key).is_none()
    }

    /// The key `name` gone (deleted, renamed away): whether it was listed.
    pub fn forget(&mut self, name: &[u8]) -> bool {
        self.keys.remove(name).is_some()
    }
}

/// A "Load more" while it reads pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Running {
    /// New keys it found so far.
    pub found: usize,
    /// Pages it read so far.
    pub pages: u64,
    /// The user asked it to stop: no page after the one in flight.
    pub stop: bool,
}

/// One database of the server.
#[derive(Debug)]
pub struct Database {
    pub index: u32,
    /// `INFO keyspace`'s count when it was read; `None`: the server lists
    /// no keys there (an empty database).
    pub keys: Option<u64>,
    pub scan: Scan,
    /// The keys seen, grouped by prefix.
    root: Group,
    pub filter: Option<KeyFilter>,
}

impl Database {
    fn new(index: u32, keys: Option<u64>) -> Self {
        Self {
            index,
            keys,
            scan: Scan::default(),
            root: Group::default(),
            filter: None,
        }
    }

    /// Whether `INFO keyspace` lists no key here.
    pub fn is_empty(&self) -> bool {
        self.keys.unwrap_or(0) == 0
    }

    /// The scan has not read a page yet.
    pub fn unread(&self) -> bool {
        self.scan.pages == 0 && self.scan.running.is_none() && self.scan.error.is_none()
    }

    /// Keys seen so far.
    pub fn seen(&self) -> usize {
        self.scan.seen()
    }

    /// The names of the keys seen so far: what a console completes key
    /// names from, never a scan of its own (D-171).
    pub fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.scan.keys().map(|(name, _)| name)
    }
}

/// What a row of the key browser stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Database(u32),
    /// A prefix group: its full prefix, separators included.
    Group {
        db: u32,
        prefix: Vec<u8>,
    },
    Key {
        db: u32,
        name: Vec<u8>,
    },
    /// "Load more" under a database.
    More(u32),
    /// A line of text: what the scan found, its filter, its error.
    Line(u32),
}

/// The key browser of one connection.
#[derive(Debug)]
pub struct RedisTree {
    databases: Vec<Database>,
    /// The connection's own database, shown first open.
    pub default: u32,
    /// What separates a key's prefixes (a setting, `:` by default).
    separator: Vec<u8>,
    /// The open databases and groups, by local id.
    open: HashSet<String>,
    /// The sidebar's filter, lowercase.
    filter: String,
    /// The last generation given to a scan.
    generation: u64,
}

impl RedisTree {
    pub fn new(default: u32, separator: &str) -> Self {
        Self {
            databases: Vec::new(),
            default,
            separator: separator.as_bytes().to_vec(),
            open: HashSet::new(),
            filter: String::new(),
            generation: 0,
        }
    }

    /// The databases from `INFO keyspace` (`db0:keys=…,expires=…`) and the
    /// server's count of databases (`None`: not said, [`DEFAULT_DATABASES`]
    /// listed, and any database `INFO` names beyond them). The connection's
    /// own database opens, unless it is empty.
    pub fn set_databases(&mut self, keyspace: &str, count: Option<u32>) {
        let keys = parse_keyspace(keyspace);
        let listed = keys
            .keys()
            .map(|db| db + 1)
            .chain([count.unwrap_or(DEFAULT_DATABASES), self.default + 1])
            .max()
            .unwrap_or(DEFAULT_DATABASES);
        self.databases = (0..listed)
            .map(|index| Database::new(index, keys.get(&index).copied()))
            .collect();
        if self.database(self.default).is_some_and(|db| !db.is_empty()) {
            self.open.insert(database_id(self.default));
        }
    }

    pub fn databases(&self) -> &[Database] {
        &self.databases
    }

    pub fn database(&self, index: u32) -> Option<&Database> {
        self.databases.iter().find(|db| db.index == index)
    }

    pub fn database_mut(&mut self, index: u32) -> Option<&mut Database> {
        self.databases.iter_mut().find(|db| db.index == index)
    }

    /// Whether the keys are grouped on `separator`.
    pub fn separator_is(&self, separator: &str) -> bool {
        self.separator == separator.as_bytes()
    }

    /// Groups the keys again on another separator; what was read stays.
    pub fn set_separator(&mut self, separator: &str) {
        if separator.as_bytes() == self.separator {
            return;
        }
        self.separator = separator.as_bytes().to_vec();
        let separator = self.separator.clone();
        for db in &mut self.databases {
            let mut root = Group::default();
            for (name, _) in db.scan.keys() {
                insert(&mut root, name, &separator);
            }
            db.root = root;
        }
        self.open.retain(|id| !id.contains(SEP));
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
    }

    pub fn is_open(&self, local: &str) -> bool {
        self.open.contains(local)
    }

    /// Opens or closes a database or a group. Returns the database whose
    /// first page should be read now: one opened before any was.
    pub fn set_open(&mut self, local: &str, open: bool) -> Option<u32> {
        if !open {
            self.open.remove(local);
            return None;
        }
        self.open.insert(local.to_string());
        match parse(local)? {
            Row::Database(db) => self
                .database(db)
                .filter(|db| db.unread())
                .map(|db| db.index),
            _ => None,
        }
    }

    /// Starts a new scan of `db` (a refresh, a filter): what was read goes.
    /// Returns its generation.
    pub fn restart(&mut self, db: u32) -> u64 {
        self.generation += 1;
        let generation = self.generation;
        let prefix = format!("{}{SEP}", database_id(db));
        self.open.retain(|id| !id.starts_with(&prefix));
        if let Some(database) = self.database_mut(db) {
            database.scan = Scan::new(generation);
            database.root = Group::default();
        }
        generation
    }

    /// Starts a "Load more" on `db`: its scan's generation, `None` when one
    /// runs already or the scan is over.
    pub fn begin(&mut self, db: u32) -> Option<u64> {
        self.database_mut(db)?.scan.begin()
    }

    /// Asks the "Load more" of `db` to stop after the page in flight.
    pub fn stop(&mut self, db: u32) -> bool {
        self.database_mut(db).is_some_and(|db| db.scan.stop())
    }

    /// A page of `db`'s scan `generation` arrived: its keys merged by name
    /// ([`Scan::page`]) and grouped. Returns whether to read the next page.
    pub fn page(
        &mut self,
        db: u32,
        generation: u64,
        next: u64,
        keys: Vec<KeyInfo>,
        wanted: usize,
    ) -> bool {
        let separator = self.separator.clone();
        let Some(database) = self.database_mut(db) else {
            return false;
        };
        let (more, added) = database.scan.page(generation, next, keys, wanted);
        for name in &added {
            insert(&mut database.root, name, &separator);
        }
        more
    }

    /// Keys of a page of `db`'s scan `generation` that this user may not
    /// read: before [`RedisTree::page`] of the same page.
    pub fn refused(&mut self, db: u32, generation: u64, names: Vec<KeyName>) {
        if let Some(database) = self.database_mut(db) {
            database.scan.refused(generation, names);
        }
    }

    /// A page of `db`'s scan `generation` failed.
    pub fn failed(&mut self, db: u32, generation: u64, why: String) {
        if let Some(database) = self.database_mut(db) {
            database.scan.failed(generation, why);
        }
    }

    /// The key `name` of `db`, when it was seen.
    pub fn key(&self, db: u32, name: &[u8]) -> Option<&Key> {
        self.database(db)?.scan.key(name)
    }

    /// The keys seen below `prefix` in `db` ("seen so far").
    pub fn group_count(&self, db: u32, prefix: &[u8]) -> Option<usize> {
        let group = self.group(db, prefix)?;
        Some(group.count)
    }

    fn group(&self, db: u32, prefix: &[u8]) -> Option<&Group> {
        let steps = segments(prefix, &self.separator);
        // A prefix that does not end with the separator names no group.
        if steps.concat() != prefix {
            return None;
        }
        let mut group = &self.database(db)?.root;
        for step in steps {
            group = group.groups.get(step)?;
        }
        Some(group)
    }

    /// The rows to show, local ids. A closed database or group holds one
    /// placeholder child (its chevron), never its keys.
    pub fn items(&self) -> Vec<Item> {
        let filter = self.filter.as_str();
        self.databases
            .iter()
            .filter_map(|db| {
                let id = database_id(db.index);
                // The sidebar's filter looks at what was read, as the SQL
                // tree's: a database shows when a key below it matches.
                let open = self.open.contains(&id) || !filter.is_empty();
                let children = if open {
                    self.database_rows(db)
                } else {
                    vec![placeholder(&id)]
                };
                if !filter.is_empty()
                    && !children.iter().any(|item| {
                        matches!(parse(&item.id), Some(Row::Key { .. } | Row::Group { .. }))
                    })
                {
                    return None;
                }
                Some(Item {
                    label: format!("db{}", db.index),
                    id,
                    expanded: open,
                    children,
                })
            })
            .collect()
    }

    fn database_rows(&self, db: &Database) -> Vec<Item> {
        let id = database_id(db.index);
        let mut rows = Vec::new();
        if let Some(filter) = &db.filter {
            rows.push(line(&id, "filter", &filter.shown()));
        }
        rows.extend(self.group_rows(db.index, &db.root, &[]));
        if !self.filter.is_empty() {
            return rows;
        }
        let seen = db.seen();
        let scan = &db.scan;
        let said = match (&scan.running, scan.done, seen) {
            (Some(running), ..) => format!(
                "Reading keys… {} found in {} pages",
                thousands(running.found as u64),
                running.pages
            ),
            (None, true, 0) if db.filter.is_some() => "No key matches".to_string(),
            (None, true, 0) => "No keys".to_string(),
            (None, true, _) => format!("Scan complete: {} keys seen", thousands(seen as u64)),
            (None, false, 0) if scan.pages == 0 && scan.error.is_none() => "Reading keys…".into(),
            (None, false, _) => format!("{} keys seen so far", thousands(seen as u64)),
        };
        let said = match scan.refused_count() {
            0 => said,
            refused => format!(
                "{said}; {} more that this user may not read (NOPERM), not listed",
                thousands(refused as u64)
            ),
        };
        let said = match scan.paused {
            true => format!(
                "{said}. Kerno paused after {PAGES_PER_LOAD} pages without finding {} new keys: \
                 Load more reads on",
                thousands(u64::from(PAGE))
            ),
            false => said,
        };
        rows.push(line(&id, "seen", &said));
        if let Some(error) = &scan.error {
            rows.push(line(&id, "error", error));
        }
        if !scan.done && scan.running.is_none() && scan.pages > 0 {
            rows.push(line(&id, "more", "Load more"));
        }
        rows
    }

    fn group_rows(&self, db: u32, group: &Group, prefix: &[u8]) -> Vec<Item> {
        let filter = self.filter.as_str();
        let mut rows = Vec::new();
        for (segment, child) in &group.groups {
            let mut full = prefix.to_vec();
            full.extend_from_slice(segment);
            let id = group_id(db, &full);
            let open = self.open.contains(&id) || !filter.is_empty();
            let children = if open {
                self.group_rows(db, child, &full)
            } else {
                vec![placeholder(&id)]
            };
            if !filter.is_empty() && children.is_empty() {
                continue;
            }
            rows.push(Item {
                id,
                label: super::label(segment),
                expanded: open,
                children,
            });
        }
        for name in &group.keys {
            let label = key_label(name, prefix);
            if !filter.is_empty()
                && !KeyName(name.clone())
                    .display()
                    .to_lowercase()
                    .contains(filter)
            {
                continue;
            }
            rows.push(Item {
                id: key_id(db, name),
                label,
                expanded: false,
                children: Vec::new(),
            });
        }
        rows
    }
}

/// The key `name` grouped in `root` under its prefixes.
fn insert(root: &mut Group, name: &[u8], separator: &[u8]) {
    let mut group = root;
    group.count += 1;
    for step in steps(name, separator) {
        group = group.groups.entry(step.to_vec()).or_default();
        group.count += 1;
    }
    group.keys.insert(name.to_vec());
}

/// The prefix groups of `name`, each segment with its separator
/// (`cache:session:9f2c` gives `cache:` and `session:`); none without a
/// separator. A name that ends with the separator is a key of its group.
fn steps<'a>(name: &'a [u8], separator: &[u8]) -> Vec<&'a [u8]> {
    let mut steps = segments(name, separator);
    // A name that is all prefix (`cache:`) is a key of the group above it.
    if steps.concat().len() == name.len() {
        steps.pop();
    }
    steps
}

/// Every segment of `name` that ends with the separator: a group's own
/// prefix gives its whole way down.
fn segments<'a>(name: &'a [u8], separator: &[u8]) -> Vec<&'a [u8]> {
    let mut steps = Vec::new();
    if separator.is_empty() {
        return steps;
    }
    let mut start = 0;
    let mut at = 0;
    while at + separator.len() <= name.len() {
        if &name[at..at + separator.len()] == separator {
            let end = at + separator.len();
            steps.push(&name[start..end]);
            start = end;
            at = end;
        } else {
            at += 1;
        }
    }
    steps
}

/// What a key's row says: its name after its group's prefix, escaped when
/// it is not printable UTF-8; the whole name when nothing is left.
fn key_label(name: &[u8], prefix: &[u8]) -> String {
    let rest = name.strip_prefix(prefix).unwrap_or(name);
    match rest.is_empty() {
        true => super::label(name),
        false => super::label(rest),
    }
}

/// `INFO keyspace`'s counts by database (`db0:keys=3,expires=1,…`; the
/// rest of each line, which differs between Valkey and Redis, ignored).
pub fn parse_keyspace(info: &str) -> BTreeMap<u32, u64> {
    info.lines()
        .filter_map(|line| {
            let (db, fields) = line.trim().split_once(':')?;
            let index = db.strip_prefix("db")?.parse().ok()?;
            let keys = fields
                .split(',')
                .find_map(|field| field.strip_prefix("keys="))?
                .parse()
                .ok()?;
            Some((index, keys))
        })
        .collect()
}

/// The number of databases in a `CONFIG GET databases` reply (a map in
/// RESP3, a pair in RESP2).
pub fn database_count(reply: &RespValue) -> Option<u32> {
    reply.field("databases")?.text()?.parse().ok()
}

/// `1234567` as `1,234,567`.
pub fn thousands(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// What a TTL left says beside a key: `23 m`, `1 d`, `40 s`.
pub fn ttl_text(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} m", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86_400),
    }
}

/// The word a key's type is shown with.
pub fn kind_word(kind: &KeyKind) -> &str {
    match kind {
        KeyKind::String => "string",
        KeyKind::Hash => "hash",
        KeyKind::List => "list",
        KeyKind::Set => "set",
        KeyKind::ZSet => "sorted set",
        KeyKind::Stream => "stream",
        KeyKind::Other(word) => word,
    }
}

pub fn database_id(db: u32) -> String {
    format!("rdb:{db}")
}

fn group_id(db: u32, prefix: &[u8]) -> String {
    format!("rdb:{db}{SEP}g:{}", hex(prefix))
}

fn key_id(db: u32, name: &[u8]) -> String {
    format!("rdb:{db}{SEP}k:{}", hex(name))
}

fn line(database: &str, what: &str, label: &str) -> Item {
    Item {
        id: format!("line:{what}{SEP}{database}"),
        label: label.to_string(),
        expanded: false,
        children: Vec::new(),
    }
}

/// The one child a closed row holds, for its chevron.
fn placeholder(id: &str) -> Item {
    Item {
        id: format!("{id}{SEP}…"),
        label: String::new(),
        expanded: false,
        children: Vec::new(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// What the local id `local` of a row is.
pub fn parse(local: &str) -> Option<Row> {
    if let Some(rest) = local.strip_prefix("line:") {
        let (what, database) = rest.split_once(SEP)?;
        let db = database.strip_prefix("rdb:")?.parse().ok()?;
        return Some(if what == "more" {
            Row::More(db)
        } else {
            Row::Line(db)
        });
    }
    let rest = local.strip_prefix("rdb:")?;
    let Some((db, below)) = rest.split_once(SEP) else {
        return Some(Row::Database(rest.parse().ok()?));
    };
    let db = db.parse().ok()?;
    if let Some(prefix) = below.strip_prefix("g:") {
        return Some(Row::Group {
            db,
            prefix: unhex(prefix)?,
        });
    }
    let name = below.strip_prefix("k:")?;
    Some(Row::Key {
        db,
        name: unhex(name)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &[u8], kind: KeyKind) -> KeyInfo {
        KeyInfo {
            name: KeyName(name.to_vec()),
            kind,
            ttl_ms: None,
        }
    }

    /// Labels of the rows shown, indented by depth.
    fn outline(items: &[Item]) -> Vec<String> {
        fn walk(items: &[Item], depth: usize, out: &mut Vec<String>) {
            for item in items {
                if item.label.is_empty() {
                    continue;
                }
                out.push(format!("{}{}", "  ".repeat(depth), item.label));
                if item.expanded {
                    walk(&item.children, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(items, 0, &mut out);
        out
    }

    fn tree() -> RedisTree {
        let mut tree = RedisTree::new(0, ":");
        tree.set_databases(
            "# Keyspace\r\ndb0:keys=5,expires=1,avg_ttl=0,subexpiry=0\r\ndb2:keys=1001,expires=0\r\n",
            None,
        );
        tree
    }

    #[test]
    fn the_databases_come_from_the_keyspace_and_the_server_s_count() {
        let tree = tree();
        assert_eq!(tree.databases().len(), 16);
        assert_eq!(tree.database(2).unwrap().keys, Some(1001));
        assert!(tree.database(1).unwrap().is_empty());
        // The connection's own database opens, when it holds keys.
        assert!(tree.is_open("rdb:0"));
        let mut many = RedisTree::new(3, ":");
        many.set_databases("db20:keys=1,expires=0", Some(4));
        assert_eq!(
            many.databases().len(),
            21,
            "a database INFO names is listed"
        );
        assert!(!many.is_open("rdb:3"), "empty: closed");
        assert_eq!(
            database_count(&RespValue::Map(vec![(
                RespValue::Bulk(b"databases".to_vec()),
                RespValue::Bulk(b"16".to_vec())
            )])),
            Some(16)
        );
    }

    /// Keys merged by name across pages (a scan may repeat one), grouped by
    /// prefix with counts seen so far; a key that is all prefix, one
    /// without a separator and the seed's odd key each find their row.
    #[test]
    fn keys_are_merged_by_name_and_grouped_by_prefix() {
        let mut tree = tree();
        let generation = tree.restart(0);
        assert_eq!(tree.begin(0), Some(generation));
        let odd = b"kerno:odd name with spaces\nand a newline \xff\xfe";
        let page = vec![
            key(b"cache:session:a", KeyKind::Hash),
            key(b"cache:session:b", KeyKind::Hash),
            key(b"cache:page:1", KeyKind::String),
            key(b"plain", KeyKind::String),
            key(odd, KeyKind::String),
        ];
        assert!(tree.page(0, generation, 7, page, 1000), "more to find");
        // The next page repeats a key and ends the scan.
        let again = vec![
            key(b"cache:session:a", KeyKind::Hash),
            key(b"cache:", KeyKind::String),
        ];
        assert!(!tree.page(0, generation, 0, again, 1000));
        assert_eq!(tree.database(0).unwrap().seen(), 6);
        assert_eq!(tree.group_count(0, b"cache:"), Some(3));
        assert_eq!(tree.group_count(0, b"cache:session:"), Some(2));
        tree.set_open(&group_id(0, b"cache:"), true);
        tree.set_open(&group_id(0, b"cache:session:"), true);
        tree.set_open(&group_id(0, b"kerno:"), true);
        assert_eq!(
            outline(&tree.items())[..12],
            [
                "db0",
                "  cache:",
                "    page:",
                "    session:",
                "      a",
                "      b",
                "  kerno:",
                "    odd name with spaces\\nand a newline \\xff\\xfe",
                "  cache:",
                "  plain",
                "  Scan complete: 6 keys seen",
                "db1",
            ]
        );
        // A row's id gives back the exact bytes.
        assert_eq!(
            parse(&key_id(0, odd)),
            Some(Row::Key {
                db: 0,
                name: odd.to_vec()
            })
        );
        assert_eq!(
            parse(&group_id(0, b"cache:")),
            Some(Row::Group {
                db: 0,
                prefix: b"cache:".to_vec()
            })
        );
        assert_eq!(parse("rdb:12"), Some(Row::Database(12)));
        assert_eq!(parse(&format!("line:more{SEP}rdb:3")), Some(Row::More(3)));
        // Another separator groups the same keys again.
        tree.set_separator("_");
        assert_eq!(tree.group_count(0, b"cache:"), None);
    }

    /// "Load more" reads pages until it found what it wants, through empty
    /// pages (a MATCH filters after the server reads a page), stops when
    /// asked, and a late page of an older scan changes nothing.
    #[test]
    fn load_more_counts_keys_found_not_pages() {
        let mut tree = tree();
        let generation = tree.restart(2);
        tree.begin(2);
        assert!(tree.page(2, generation, 5, vec![], 2), "an empty page");
        assert!(tree.page(2, generation, 6, vec![key(b"a", KeyKind::Set)], 2));
        assert!(!tree.page(2, generation, 9, vec![key(b"b", KeyKind::Set)], 2));
        assert_eq!(tree.set_open("rdb:2", true), None, "read already");
        let rows = outline(&tree.items());
        assert!(
            rows.contains(&"  2 keys seen so far".to_string()),
            "{rows:?}"
        );
        assert!(rows.contains(&"  Load more".to_string()), "{rows:?}");
        tree.begin(2);
        assert!(tree.stop(2));
        assert!(!tree.page(2, generation, 10, vec![], 1000), "stopped");
        // A refresh starts again: the old scan's page is dropped.
        let newer = tree.restart(2);
        tree.begin(2);
        assert!(!tree.page(2, generation, 0, vec![key(b"c", KeyKind::Set)], 9));
        assert_eq!(tree.database(2).unwrap().seen(), 0);
        tree.failed(2, newer, "the server closed the connection".into());
        assert!(tree.database(2).unwrap().scan.error.is_some());
    }

    /// D-181 (a hostile server): empty pages whose cursor always moves on
    /// end a "Load more" after [`PAGES_PER_LOAD`] pages, said, with Load more
    /// offered; the next one reads as far again. Seen failing with the bound
    /// taken out (page 256 asked for page 257).
    #[test]
    fn a_load_more_pauses_after_its_pages() {
        let mut tree = tree();
        let generation = tree.restart(2);
        tree.begin(2);
        for page in 1..PAGES_PER_LOAD {
            assert!(tree.page(2, generation, page, vec![], 1000), "{page}");
        }
        assert!(!tree.page(2, generation, PAGES_PER_LOAD, vec![], 1000));
        tree.set_open("rdb:2", true);
        let rows = outline(&tree.items());
        assert!(
            rows.iter()
                .any(|row| row.contains("paused after 256 pages")),
            "{rows:?}"
        );
        assert!(rows.contains(&"  Load more".to_string()), "{rows:?}");
        assert!(tree.begin(2).is_some());
        assert!(!tree.database(2).unwrap().scan.paused);
    }

    /// D-180 (a hostile server): a scan answered with the very cursor Kerno
    /// sent stops at once and says why, the keys found kept; a cursor that
    /// moves on through empty pages goes on (a MATCH does that), with Stop
    /// between two pages. Seen failing with the check taken out (`true`:
    /// the same page asked again).
    #[test]
    fn a_scan_whose_cursor_does_not_move_stops() {
        let mut tree = tree();
        let generation = tree.restart(2);
        tree.begin(2);
        assert!(tree.page(2, generation, 5, vec![key(b"a", KeyKind::Set)], 10));
        assert!(!tree.page(2, generation, 5, vec![key(b"a", KeyKind::Set)], 10));
        let scan = &tree.database(2).unwrap().scan;
        assert!(
            scan.error
                .as_deref()
                .unwrap()
                .contains("same page for ever")
        );
        assert!(scan.running.is_none());
        assert_eq!(tree.database(2).unwrap().seen(), 1);
    }

    /// Every row shown reads back as what it is (K90 follow-up, the owner's
    /// gap under "… keys seen so far"): the sidebar draws a row from its
    /// id, and one `parse` cannot read is drawn empty. Seen failing with the
    /// "Load more" row's id built by hand again (`line:more␟0`, no `rdb:`).
    #[test]
    fn every_row_shown_reads_back_from_its_id() {
        fn shown(items: &[Item], out: &mut Vec<Item>) {
            for item in items {
                out.push(item.clone());
                if item.expanded {
                    shown(&item.children, out);
                }
            }
        }
        let mut tree = tree();
        let generation = tree.restart(2);
        tree.begin(2);
        tree.page(2, generation, 9, vec![key(b"cache:a", KeyKind::Set)], 1);
        tree.set_open("rdb:2", true);
        tree.set_open(&group_id(2, b"cache:"), true);
        tree.failed(2, generation, "the server closed the connection".into());
        tree.database_mut(2).unwrap().filter = Some(KeyFilter {
            text: "a".into(),
            pattern: false,
        });
        let mut rows = Vec::new();
        shown(&tree.items(), &mut rows);
        for row in &rows {
            assert!(parse(&row.id).is_some(), "{row:?}");
        }
        let more = rows.iter().find(|row| row.label == "Load more").unwrap();
        assert_eq!(parse(&more.id), Some(Row::More(2)));
        let lines = rows
            .iter()
            .filter(|row| parse(&row.id) == Some(Row::Line(2)));
        assert_eq!(lines.count(), 3, "the filter, what was seen, the error");
    }

    #[test]
    fn the_filter_escapes_the_glob_unless_it_is_a_pattern() {
        let typed = KeyFilter {
            text: "star*[x]?".into(),
            pattern: false,
        };
        assert_eq!(typed.pattern(), b"*star\\*\\[x\\]\\?*".to_vec());
        let glob = KeyFilter {
            text: "cache:*".into(),
            pattern: true,
        };
        assert_eq!(glob.pattern(), b"cache:*".to_vec());
    }

    /// Keys the user may not read (`NOPERM` on `TYPE`) are counted once
    /// each where the scan's progress is said, never shown as keys; a new
    /// scan forgets them (K90 review).
    #[test]
    fn keys_the_user_may_not_read_are_said() {
        let mut tree = tree();
        let generation = tree.restart(0);
        tree.begin(0);
        let refused = || vec![KeyName(b"secret:1".to_vec()), KeyName(b"secret:2".to_vec())];
        tree.refused(0, generation, refused());
        assert!(tree.page(0, generation, 7, vec![key(b"app:1", KeyKind::String)], 1000));
        tree.refused(0, generation, refused());
        tree.page(0, generation, 0, Vec::new(), 1000);
        let rows = outline(&tree.items());
        assert!(
            rows.contains(
                &"  Scan complete: 1 keys seen; 2 more that this user may not read (NOPERM), \
                  not listed"
                    .to_string()
            ),
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|row| row.contains("secret")), "{rows:#?}");
        tree.restart(0);
        assert!(
            !outline(&tree.items())
                .iter()
                .any(|row| row.contains("NOPERM"))
        );
    }

    #[test]
    fn counts_and_times_read_plainly() {
        assert_eq!(thousands(100_029), "100,029");
        assert_eq!(thousands(12), "12");
        assert_eq!(ttl_text(86_400_000), "1 d");
        assert_eq!(ttl_text(1_390_000), "23 m");
        assert_eq!(ttl_text(-5), "0 s");
        assert_eq!(steps(b"a::b", b":"), [&b"a:"[..], &b":"[..]]);
        assert!(steps(b"plain", b":").is_empty());
    }

    /// 100,000 keys of the seed's shape: the rows of a database with a
    /// group of 25,000 open are built fast enough to be built at each
    /// change of the sidebar.
    #[test]
    fn the_rows_of_100_000_keys_are_built_quickly() {
        let mut tree = tree();
        let generation = tree.restart(0);
        tree.begin(0);
        let keys: Vec<KeyInfo> = (0..100_000)
            .map(|n| {
                let name = match n % 4 {
                    0 => format!("cache:session:{n:08x}"),
                    1 => format!("user:{n}:profile"),
                    2 => format!("cache:page:{n}"),
                    _ => format!("queue:jobs:{n}"),
                };
                key(name.as_bytes(), KeyKind::String)
            })
            .collect();
        tree.page(0, generation, 0, keys, usize::MAX);
        tree.set_open(&group_id(0, b"cache:"), true);
        tree.set_open(&group_id(0, b"cache:session:"), true);
        let started = Instant::now();
        let items = tree.items();
        let took = started.elapsed();
        assert_eq!(
            items[0].children.len(),
            4,
            "cache:, queue:, user:, and its line"
        );
        assert!(
            took < std::time::Duration::from_millis(400),
            "{took:?} to build the rows"
        );
    }
}
