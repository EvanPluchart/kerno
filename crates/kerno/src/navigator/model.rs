//! The schema tree as plain data: what is loaded, what is open and what the
//! filter lets through. Nothing here touches the UI or a server; the view
//! asks for [`Load`]s, runs them and gives the answers back.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use kerno_core::config::{DatabasesShown, ObjectFilter};
use kerno_core::schema::{
    ConstraintKind, DatabaseInfo, ExtensionInfo, ObjectRef, RelationKind, RoutineKind, SchemaInfo,
    SchemaObjects, TableRef, TableStructure, TypeShape,
};

/// Separates the segments of a node id. Not a character names contain.
const SEP: char = '\u{1f}';

/// A folder of objects of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Tables,
    Views,
    MaterializedViews,
    Functions,
    Procedures,
    /// Oracle's packages (D-163).
    Packages,
    Routines,
    Sequences,
    /// SQL Server's synonyms (K88 S4).
    Synonyms,
    Types,
    Triggers,
    Events,
    Extensions,
    Columns,
    Constraints,
    ForeignKeys,
    Indexes,
    References,
    /// The server's own schemas of a database (`sys`, `pg_catalog`, SQL
    /// Server's fixed roles' …), folded under one node (D-160).
    SystemSchemas,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::Tables => "Tables",
            Group::Views => "Views",
            Group::MaterializedViews => "Materialized views",
            Group::Functions => "Functions",
            Group::Procedures => "Procedures",
            Group::Packages => "Packages",
            Group::Routines => "Routines",
            Group::Sequences => "Sequences",
            Group::Synonyms => "Synonyms",
            Group::Types => "Types",
            Group::Triggers => "Triggers",
            Group::Events => "Events",
            Group::Extensions => "Extensions",
            Group::Columns => "Columns",
            Group::Constraints => "Constraints",
            Group::ForeignKeys => "Foreign keys",
            Group::Indexes => "Indexes",
            Group::References => "References",
            Group::SystemSchemas => "System schemas",
        }
    }

    /// The last segment of a folder's node id.
    fn segment(self) -> String {
        self.label().to_lowercase().replace(' ', "-")
    }
}

/// What a node stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    /// A database, schema, table, view, routine, sequence, type, trigger,
    /// event or index.
    Object(ObjectRef),
    /// A folder of objects.
    Group(Group),
    /// A column of a table or view.
    Column { table: TableRef, name: String },
    /// A PostgreSQL extension installed in the database.
    Extension { name: String },
    /// A value of a PostgreSQL enum type.
    EnumValue { ty: TableRef, value: String },
    /// A primary key, unique, check or exclusion constraint of a table.
    Constraint { table: TableRef, name: String },
    /// A foreign key, under the table that holds it ("Foreign keys") or
    /// under the table it points at ("References"): `other` is the table
    /// at the other end.
    ForeignKey { name: String, other: TableRef },
    /// A SQL Server synonym: `target` as the server keeps it; `opens` the
    /// table or view of the same schema it stands for, when it is one.
    Synonym {
        name: String,
        target: String,
        opens: Option<(TableRef, RelationKind)>,
    },
    /// A procedure or function an Oracle package declares (D-163): its
    /// package's source holds it.
    PackageMember { package: TableRef, name: String },
}

/// The hint of an object that does not compile as it stands (Oracle's
/// `INVALID`, D-163): its menu offers Compile.
pub const INVALID: &str = "invalid";

impl Node {
    /// Whether the catalog lists the node as not compiling (D-163).
    pub fn is_invalid(&self) -> bool {
        self.hint.as_deref() == Some(INVALID)
    }
}

/// Whether `object` is an Oracle package (`kerno_oracle::package_ref`): its
/// specification and body, not a routine to call.
pub fn is_package(object: &ObjectRef) -> bool {
    matches!(
        object,
        ObjectRef::Routine { identity_arguments, .. } if identity_arguments == kerno_oracle::PACKAGE
    )
}

/// The children of a node.
#[derive(Debug, Clone, PartialEq)]
pub enum Children {
    /// The node never has children.
    None,
    /// Not asked for yet.
    Unloaded,
    /// Asked for; the answer is on its way.
    Loading,
    /// What the server answered.
    Loaded(Vec<Node>),
    /// Why the server did not answer.
    Failed(String),
    /// A database this account may not open: why, said without asking the
    /// server (K62).
    Closed(&'static str),
}

/// What a database that takes no connection says under it (`template0`).
/// Both lines are short: whole at the sidebar's default width.
pub const NO_CONNECTIONS: &str = "This database takes no connection.";
/// What a database the account has no CONNECT privilege on says under it.
pub const NOT_ALLOWED: &str = "This account may not connect here.";

/// One node of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Unique and stable across reloads: the path from the root.
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    /// Shown dimmed after the label: row estimate and size, a column's
    /// type, a count.
    pub hint: Option<String>,
    /// System objects and the like are drawn dimmed.
    pub muted: bool,
    /// The database whose session answers for this node.
    pub database: String,
    /// The schema (or MySQL database) this node is in, when it is in one.
    pub schema: Option<String>,
    pub children: Children,
    pub expanded: bool,
}

impl Node {
    /// Whether the node is a PostgreSQL enum type: the only type whose
    /// children (its values) are known, even when it has none.
    pub fn is_enum(&self) -> bool {
        matches!(self.kind, NodeKind::Object(ObjectRef::Type(_)))
            && matches!(self.children, Children::Loaded(_))
    }

    /// Whether the node is a database this account may not open (K62).
    pub fn is_closed(&self) -> bool {
        matches!(self.children, Children::Closed(_))
    }
}

/// Something to fetch from the server for the node `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Load {
    pub id: String,
    pub database: String,
    pub what: LoadKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadKind {
    Schemas,
    Objects { schema: String },
    Structure { table: TableRef },
    Extensions,
}

/// Where [`Tree::reveal`] got to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reveal {
    /// The node is there, and the way to it is open.
    Found,
    /// A node on the way is loading: try again once it is loaded. Holds
    /// the load to run, when this call started one.
    Waiting(Option<Load>),
    /// The node is not on the server (or a node on the way failed to load).
    Missing,
}

/// The server's answer to a [`Load`].
#[derive(Debug)]
pub enum Loaded {
    Schemas(Vec<SchemaInfo>),
    Objects(Box<SchemaObjects>),
    Structure(Box<TableStructure>),
    Extensions(Vec<ExtensionInfo>),
}

/// A row of the tree as the view shows it, the filter applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub label: String,
    pub expanded: bool,
    pub children: Vec<Item>,
}

/// The tree of one connection.
#[derive(Debug, Default)]
pub struct Tree {
    /// Whether databases hold schemas (PostgreSQL) or tables (MySQL).
    has_schemas: bool,
    /// The engine has no stored routines or events (SQLite): no folders
    /// for them.
    no_routines: bool,
    /// Folders of kinds the engine has no object of (SQL Server's
    /// materialized views, everyone else's synonyms).
    hidden: Vec<Group>,
    roots: Vec<Node>,
    filter: String,
    /// The connection's object filters, by [`filter_key`].
    object_filters: BTreeMap<String, ObjectFilter>,
    /// The database the connection's session is in, when it is listed.
    default: Option<String>,
    /// The databases as the server listed them.
    listed: Vec<DatabaseInfo>,
    /// Which of them the connection shows (K62).
    shown: DatabasesShown,
}

impl Tree {
    pub fn new(has_schemas: bool) -> Self {
        Self {
            has_schemas,
            // Synonyms are SQL Server's: shown where the dialect says so.
            hidden: vec![Group::Synonyms],
            ..Self::default()
        }
    }

    /// The tree of an engine with or without stored routines and events
    /// (see [`kerno_core::Dialect::has_routines`]).
    pub fn with_routines(mut self, routines: bool) -> Self {
        self.no_routines = !routines;
        self
    }

    /// The tree without the folders of `groups` (see
    /// [`kerno_core::Dialect::has_synonyms`]).
    pub fn hiding(mut self, groups: Vec<Group>) -> Self {
        self.hidden = groups;
        self
    }

    /// Replaces the tree with the server's databases: `current` (the
    /// database of the connection, its default) first and opened, then the
    /// user databases, then the system ones. The returned load fetches what
    /// is in `current`.
    pub fn set_databases(
        &mut self,
        databases: Vec<DatabaseInfo>,
        current: Option<&str>,
    ) -> Option<Load> {
        self.listed = databases.clone();
        let (system, user): (Vec<_>, Vec<_>) = databases
            .into_iter()
            .partition(|database| database.is_system);
        let (default, others): (Vec<_>, Vec<_>) = user
            .into_iter()
            .chain(system)
            .partition(|database| Some(database.name.as_str()) == current);
        self.default = default.first().map(|database| database.name.clone());
        self.roots = default
            .into_iter()
            .chain(others)
            .map(|database| Node {
                id: format!("db:{}", database.name),
                kind: NodeKind::Object(ObjectRef::Database(database.name.clone())),
                hint: database.size_bytes.map(compact_bytes),
                muted: database.is_system || !database.can_connect,
                schema: (!self.has_schemas).then(|| database.name.clone()),
                database: database.name.clone(),
                label: database.name,
                // Said at once, without a session that would only fail.
                children: if !database.allows_connections {
                    Children::Closed(NO_CONNECTIONS)
                } else if !database.can_connect {
                    Children::Closed(NOT_ALLOWED)
                } else {
                    Children::Unloaded
                },
                expanded: false,
            })
            .collect();
        let id = format!("db:{}", self.default.clone()?);
        self.expand(&id)
    }

    /// Shows only the databases `shown` keeps (K62): they stay loaded, so
    /// a change shows at once.
    pub fn set_databases_shown(&mut self, shown: DatabasesShown) {
        self.shown = shown;
    }

    /// The databases the connection's choice hides.
    fn hidden_by_choice(&self) -> HashSet<&str> {
        let shown: HashSet<&str> = self
            .shown
            .shown(&self.listed, self.default.as_deref())
            .into_iter()
            .map(|database| database.name.as_str())
            .collect();
        self.listed
            .iter()
            .map(|database| database.name.as_str())
            .filter(|name| !shown.contains(name))
            .collect()
    }

    /// The database the connection's session is in, when it is listed.
    pub fn default_database(&self) -> Option<&str> {
        self.default.as_deref()
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        find(&self.roots, id)
    }

    /// The ids of the open nodes the user sees open (each under open ones,
    /// whatever the filter hides), every node after the one above it (K77).
    pub fn open_ids(&self) -> Vec<String> {
        fn walk(nodes: &[Node], open: &mut Vec<String>) {
            for node in nodes.iter().filter(|node| node.expanded) {
                open.push(node.id.clone());
                if let Children::Loaded(children) = &node.children {
                    walk(children, open);
                }
            }
        }
        let mut open = Vec::new();
        walk(&self.roots, &mut open);
        open
    }

    fn node_mut(&mut self, id: &str) -> Option<&mut Node> {
        find_mut(&mut self.roots, id)
    }

    /// Opens a node. Returns what to fetch when its children are not known.
    pub fn expand(&mut self, id: &str) -> Option<Load> {
        let has_schemas = self.has_schemas;
        let node = self.node_mut(id)?;
        node.expanded = true;
        if !matches!(node.children, Children::Unloaded | Children::Failed(_)) {
            return None;
        }
        let load = load_for(node, has_schemas)?;
        node.children = Children::Loading;
        Some(load)
    }

    pub fn collapse(&mut self, id: &str) {
        if let Some(node) = self.node_mut(id) {
            node.expanded = false;
        }
    }

    /// The ids of the open nodes under the node `id`, as [`Self::open_ids`]
    /// gives them: what a refresh of `id` opens again (K80).
    pub fn open_ids_under(&self, id: &str) -> Vec<String> {
        let mut open = self.open_ids();
        open.retain(|open| open != id && leads_to(id, open));
        open
    }

    /// Fetches the children of a node again; what is open below it closes
    /// (the navigator opens it again, K80).
    pub fn refresh(&mut self, id: &str) -> Option<Load> {
        let has_schemas = self.has_schemas;
        let node = self.node_mut(id)?;
        // A closed database is never read (K62).
        if matches!(node.children, Children::Loading | Children::Closed(_)) {
            return None;
        }
        let load = load_for(node, has_schemas)?;
        node.children = Children::Loading;
        node.expanded = true;
        Some(load)
    }

    /// The node whose children a refresh of `id` fetches: `id` itself when
    /// it loads its own children, otherwise the nearest ancestor that does
    /// (a table inside the "Tables" folder is refreshed with its schema).
    pub fn refresh_target(&self, id: &str) -> Option<String> {
        let mut id = id.to_string();
        loop {
            let node = self.node(&id)?;
            if load_for(node, self.has_schemas).is_some() {
                return Some(id);
            }
            id.truncate(id.rfind(SEP)?);
        }
    }

    /// Stores the answer to a load.
    pub fn finish(&mut self, id: &str, outcome: Result<Loaded, String>) {
        let (has_schemas, routines) = (self.has_schemas, !self.no_routines);
        let hidden = self.hidden.clone();
        let Some(node) = self.node_mut(id) else {
            return;
        };
        node.children = match outcome {
            Err(message) => Children::Failed(message),
            Ok(Loaded::Schemas(schemas)) => Children::Loaded(
                schema_nodes(node, schemas)
                    .into_iter()
                    .filter(|child| {
                        !matches!(child.kind, NodeKind::Group(kind) if hidden.contains(&kind))
                    })
                    .collect(),
            ),
            Ok(Loaded::Objects(objects)) => {
                let mut groups = object_groups(node, *objects, has_schemas);
                if !routines {
                    groups.retain(|group| {
                        !matches!(group.kind, NodeKind::Group(Group::Routines | Group::Events))
                    });
                }
                groups.retain(
                    |group| !matches!(group.kind, NodeKind::Group(kind) if hidden.contains(&kind)),
                );
                Children::Loaded(groups)
            }
            Ok(Loaded::Structure(structure)) => {
                Children::Loaded(structure_nodes(node, *structure, has_schemas))
            }
            Ok(Loaded::Extensions(extensions)) => {
                let nodes = extension_nodes(node, extensions);
                // The folder is read when opened: its count shows from then.
                node.hint = Some(nodes.len().to_string());
                Children::Loaded(nodes)
            }
        };
    }

    /// Shows only what matches `filter` (and what leads to it).
    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.trim().to_lowercase();
    }

    /// Hides the objects the connection's filters leave out (see
    /// [`ObjectFilter`]): they stay loaded, so a change shows at once.
    pub fn set_object_filters(&mut self, filters: BTreeMap<String, ObjectFilter>) {
        self.object_filters = filters;
    }

    /// The filter on the children of the node `id` (on the databases when
    /// `None`), when it hides anything.
    fn active_filter(&self, id: Option<&str>) -> Option<&ObjectFilter> {
        let key = id.map_or_else(|| "databases".to_string(), children_key);
        self.object_filters
            .get(&key)
            .filter(|filter| !filter.is_inactive())
    }

    /// How many children of the node `id` (of the databases when `None`)
    /// its filter hides; `None` when no filter applies to them.
    pub fn hidden_below(&self, id: Option<&str>) -> Option<usize> {
        let filter = self.active_filter(id)?;
        let hidden = self.hidden_by_choice();
        let children = match id {
            None => &self.roots,
            Some(id) => match &self.node(id)?.children {
                Children::Loaded(children) => children,
                _ => return Some(0),
            },
        };
        Some(
            children
                .iter()
                // What the connection's choice hides is not counted twice.
                .filter(|child| id.is_some() || !hidden.contains(child.label.as_str()))
                .filter(|child| filter_name(child).is_some_and(|name| !filter.shows(name)))
                .count(),
        )
    }

    /// The rows to show.
    pub fn items(&self) -> Vec<Item> {
        let hidden = self.hidden_by_choice();
        let shown = |node: &&Node| {
            let filter = self.active_filter(None);
            !hidden.contains(node.label.as_str())
                && filter_name(node)
                    .is_none_or(|name| filter.is_none_or(|filter| filter.shows(name)))
        };
        let mut items: Vec<Item> = self
            .roots
            .iter()
            .filter(shown)
            .filter_map(|node| item(node, &self.filter, self))
            .collect();
        // The databases have no folder to say they are filtered.
        if let Some(hidden) = self.hidden_below(None).filter(|hidden| *hidden > 0) {
            items.push(Item {
                id: format!("databases{SEP}note"),
                label: format!(
                    "{hidden} database{} hidden by a filter",
                    if hidden == 1 { "" } else { "s" }
                ),
                expanded: false,
                children: Vec::new(),
            });
        }
        // What the connection's choice hides, and the way to change it.
        if !hidden.is_empty() {
            items.push(Item {
                id: HIDDEN_NOTE.to_string(),
                label: format!(
                    "{} database{} hidden",
                    hidden.len(),
                    if hidden.len() == 1 { "" } else { "s" }
                ),
                expanded: false,
                children: Vec::new(),
            });
        }
        items
    }

    /// The ids from the root down to the node of a table or view in
    /// `database` (on MySQL the database is the table's schema).
    pub fn relation_path(
        &self,
        database: &str,
        table: &TableRef,
        kind: RelationKind,
    ) -> Vec<String> {
        let database = if self.has_schemas {
            database
        } else {
            &table.schema
        };
        let mut container = format!("db:{database}");
        let mut path = vec![container.clone()];
        if self.has_schemas {
            // A system schema is under its folder, known once the
            // database's schemas are read (D-160).
            let system = format!("{container}{SEP}{}", Group::SystemSchemas.segment());
            let folded = format!("{system}{SEP}schema:{}", table.schema);
            if self.node(&folded).is_some() {
                path.push(system);
                container = folded;
            } else {
                container = format!("{container}{SEP}schema:{}", table.schema);
            }
            path.push(container.clone());
        }
        let folder = match kind {
            RelationKind::View => Group::Views,
            RelationKind::MaterializedView => Group::MaterializedViews,
            _ => Group::Tables,
        };
        let folder = format!("{container}{SEP}{}", folder.segment());
        path.push(format!("{folder}{SEP}rel:{}", table.name));
        path.insert(path.len() - 1, folder);
        path
    }

    /// The id `id` stands for in the tree as it is now: the same, or, for an
    /// id saved before the system schemas were folded (D-160), the one under
    /// their folder.
    pub fn current_id(&self, id: &str) -> String {
        if self.node(id).is_some() {
            return id.to_string();
        }
        let Some((database, rest)) = id.split_once(SEP) else {
            return id.to_string();
        };
        if !database.starts_with("db:") || !rest.starts_with("schema:") {
            return id.to_string();
        }
        let system = Group::SystemSchemas.segment();
        let folded = format!("{database}{SEP}{system}{SEP}{rest}");
        let schema = rest.split(SEP).next().unwrap_or(rest);
        match self.node(&format!("{database}{SEP}{system}{SEP}{schema}")) {
            Some(_) => folded,
            None => id.to_string(),
        }
    }

    /// Opens the way to the last node of `path` (DBeaver's "link with
    /// editor"), one load at a time: call it again when a load it waits
    /// for has finished.
    pub fn reveal(&mut self, path: &[String]) -> Reveal {
        let Some((target, above)) = path.split_last() else {
            return Reveal::Missing;
        };
        for id in above {
            match self.node(id).map(|node| &node.children) {
                None | Some(Children::Failed(_)) => return Reveal::Missing,
                Some(Children::Loading) => {
                    self.expand(id);
                    return Reveal::Waiting(None);
                }
                Some(_) => {}
            }
            if let Some(load) = self.expand(id) {
                return Reveal::Waiting(Some(load));
            }
        }
        if self.node(target).is_some() {
            Reveal::Found
        } else {
            Reveal::Missing
        }
    }
}

fn find<'a>(nodes: &'a [Node], id: &str) -> Option<&'a Node> {
    let node = nodes.iter().find(|node| leads_to(&node.id, id))?;
    if node.id == id {
        return Some(node);
    }
    match &node.children {
        Children::Loaded(children) => find(children, id),
        _ => None,
    }
}

fn find_mut<'a>(nodes: &'a mut [Node], id: &str) -> Option<&'a mut Node> {
    let node = nodes.iter_mut().find(|node| leads_to(&node.id, id))?;
    if node.id == id {
        return Some(node);
    }
    match &mut node.children {
        Children::Loaded(children) => find_mut(children, id),
        _ => None,
    }
}

/// Whether `target` is `id` or below it.
fn leads_to(id: &str, target: &str) -> bool {
    target
        .strip_prefix(id)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(SEP))
}

fn load_for(node: &Node, has_schemas: bool) -> Option<Load> {
    let what = match &node.kind {
        NodeKind::Object(ObjectRef::Database(_)) if has_schemas => LoadKind::Schemas,
        NodeKind::Object(ObjectRef::Database(name)) => LoadKind::Objects {
            schema: name.clone(),
        },
        NodeKind::Object(ObjectRef::Schema(name)) => LoadKind::Objects {
            schema: name.clone(),
        },
        NodeKind::Object(ObjectRef::Relation(table, _)) => LoadKind::Structure {
            table: table.clone(),
        },
        NodeKind::Group(Group::Extensions) => LoadKind::Extensions,
        _ => return None,
    };
    Some(Load {
        id: node.id.clone(),
        database: node.database.clone(),
        what,
    })
}

/// A child of `parent` with nothing below it yet.
fn child(parent: &Node, segment: &str, kind: NodeKind, label: impl Into<String>) -> Node {
    Node {
        id: format!("{}{SEP}{segment}", parent.id),
        kind,
        label: label.into(),
        hint: None,
        muted: false,
        database: parent.database.clone(),
        schema: parent.schema.clone(),
        children: Children::None,
        expanded: false,
    }
}

/// The user's schemas, then the server's own folded under "System schemas"
/// (SQL Server has a dozen in every database: `sys`, `INFORMATION_SCHEMA`,
/// `guest` and the fixed roles'), as DBeaver keeps them apart (D-160).
fn schema_nodes(database: &Node, schemas: Vec<SchemaInfo>) -> Vec<Node> {
    let (system, user): (Vec<_>, Vec<_>) = schemas.into_iter().partition(|schema| schema.is_system);
    let schema_node = |parent: &Node, schema: SchemaInfo| Node {
        muted: schema.is_system,
        schema: Some(schema.name.clone()),
        children: Children::Unloaded,
        ..child(
            parent,
            &format!("schema:{}", schema.name),
            NodeKind::Object(ObjectRef::Schema(schema.name.clone())),
            schema.name,
        )
    };
    let mut nodes: Vec<Node> = user
        .into_iter()
        .map(|schema| schema_node(database, schema))
        .collect();
    if !system.is_empty() {
        let mut group = Node {
            muted: true,
            hint: Some(system.len().to_string()),
            ..child(
                database,
                &Group::SystemSchemas.segment(),
                NodeKind::Group(Group::SystemSchemas),
                Group::SystemSchemas.label(),
            )
        };
        let children = (system.into_iter())
            .map(|schema| schema_node(&group, schema))
            .collect();
        group.children = Children::Loaded(children);
        nodes.push(group);
    }
    nodes.push(Node {
        children: Children::Unloaded,
        ..child(
            database,
            "extensions",
            NodeKind::Group(Group::Extensions),
            Group::Extensions.label(),
        )
    });
    nodes
}

/// The installed extensions, with their version (K27): the ones that are
/// only available are in the extensions manager, not in the tree.
fn extension_nodes(group: &Node, extensions: Vec<ExtensionInfo>) -> Vec<Node> {
    extensions
        .into_iter()
        .filter_map(|extension| {
            let version = extension.installed_version?;
            Some(Node {
                hint: Some(version),
                ..child(
                    group,
                    &format!("ext:{}", extension.name),
                    NodeKind::Extension {
                        name: extension.name.clone(),
                    },
                    extension.name,
                )
            })
        })
        .collect()
}

/// A folder holding `children`, with their number as its hint.
/// The table a synonym stands for, read from its target as SQL Server
/// keeps it (`[shop].[customers]`, `customers`): `None` past two parts (an
/// object of another database or server).
fn synonym_target(target: &str, schema: &str) -> Option<TableRef> {
    let mut parts = Vec::new();
    let mut rest = target.trim();
    while !rest.is_empty() {
        let (part, after) = match rest.strip_prefix('[') {
            Some(quoted) => {
                // `]]` is a `]` inside a bracketed name.
                let mut name = String::new();
                let mut chars = quoted.char_indices().peekable();
                let mut end = None;
                while let Some((at, c)) = chars.next() {
                    if c == ']' {
                        if chars.peek().is_some_and(|(_, next)| *next == ']') {
                            chars.next();
                            name.push(']');
                            continue;
                        }
                        end = Some(at + 1);
                        break;
                    }
                    name.push(c);
                }
                (name, &quoted[end?..])
            }
            None => {
                let end = rest.find('.').unwrap_or(rest.len());
                (rest[..end].to_string(), &rest[end..])
            }
        };
        parts.push(part);
        rest = after.strip_prefix('.').unwrap_or(after);
        if !after.is_empty() && !after.starts_with('.') {
            return None;
        }
    }
    match parts.as_slice() {
        [name] => Some(TableRef::new(schema.to_string(), name.clone())),
        [owner, name] => Some(TableRef::new(owner.clone(), name.clone())),
        _ => None,
    }
}

fn group(parent: &Node, kind: Group, build: impl FnOnce(&Node) -> Vec<Node>) -> Node {
    let mut node = child(parent, &kind.segment(), NodeKind::Group(kind), kind.label());
    let children = build(&node);
    node.hint = Some(children.len().to_string());
    // An empty folder is there to say so, and for its "Create…" entry.
    node.muted = children.is_empty();
    node.children = if children.is_empty() {
        Children::None
    } else {
        Children::Loaded(children)
    };
    node
}

fn object_groups(parent: &Node, objects: SchemaObjects, has_schemas: bool) -> Vec<Node> {
    let schema = parent.schema.clone().unwrap_or_default();
    let SchemaObjects {
        relations,
        routines,
        sequences,
        types,
        triggers,
        events,
        synonyms,
        packages,
        invalid,
    } = objects;
    // What does not compile is marked where it is listed (D-163).
    let invalid_as = |kinds: &[&str], name: &str| {
        invalid
            .iter()
            .any(|object| object.name == name && kinds.contains(&object.kind.as_str()))
    };
    let mark = |mut node: Node, kinds: &[&str], name: &str| {
        if invalid_as(kinds, name) {
            node.hint = Some(INVALID.into());
        }
        node
    };

    let relations_of = |kinds: &'static [RelationKind], group_kind: Group| {
        let (relations, mark) = (&relations, &mark);
        let schema = schema.clone();
        group(parent, group_kind, move |folder| {
            relations
                .iter()
                // A partition is reached through the table it belongs to.
                .filter(|relation| kinds.contains(&relation.kind) && !relation.is_partition)
                .map(|relation| {
                    let table = TableRef::new(schema.clone(), relation.name.clone());
                    let hint = match (relation.row_estimate, relation.size_bytes) {
                        (Some(rows), Some(bytes)) => Some(format!(
                            "{} · {}",
                            compact_count(rows),
                            compact_bytes(bytes)
                        )),
                        (Some(rows), None) => Some(compact_count(rows)),
                        (None, Some(bytes)) => Some(compact_bytes(bytes)),
                        (None, None) => None,
                    };
                    let node = Node {
                        hint,
                        children: Children::Unloaded,
                        ..child(
                            folder,
                            &format!("rel:{}", relation.name),
                            NodeKind::Object(ObjectRef::Relation(table, relation.kind)),
                            relation.name.clone(),
                        )
                    };
                    let kinds: &[&str] = match relation.kind {
                        RelationKind::View => &["VIEW"],
                        RelationKind::MaterializedView => &["MATERIALIZED VIEW"],
                        _ => &[],
                    };
                    mark(node, kinds, &relation.name)
                })
                .collect()
        })
    };
    let routines_of = |kinds: &'static [RoutineKind], group_kind: Group| {
        let (routines, mark) = (&routines, &mark);
        let schema = schema.clone();
        group(parent, group_kind, move |folder| {
            routines
                .iter()
                .filter(|routine| kinds.contains(&routine.kind))
                .map(|routine| {
                    let node = Node {
                        hint: routine.returns.clone(),
                        ..child(
                            folder,
                            // Overloads share a name: the argument types tell them apart.
                            &format!("routine:{}({})", routine.name, routine.identity_arguments),
                            NodeKind::Object(ObjectRef::Routine {
                                schema: schema.clone(),
                                name: routine.name.clone(),
                                kind: routine.kind,
                                identity_arguments: routine.identity_arguments.clone(),
                            }),
                            format!("{}({})", routine.name, routine.arguments),
                        )
                    };
                    mark(node, &["FUNCTION", "PROCEDURE"], &routine.name)
                })
                .collect()
        })
    };
    let sequences_group = group(parent, Group::Sequences, |folder| {
        sequences
            .iter()
            .map(|sequence| Node {
                hint: sequence.last_value.clone(),
                ..child(
                    folder,
                    &format!("seq:{}", sequence.name),
                    NodeKind::Object(ObjectRef::Sequence(TableRef::new(
                        schema.clone(),
                        sequence.name.clone(),
                    ))),
                    sequence.name.clone(),
                )
            })
            .collect()
    });
    let triggers_group = group(parent, Group::Triggers, |folder| {
        triggers
            .iter()
            .map(|trigger| {
                let node = Node {
                    hint: Some(format!("on {}", trigger.table)),
                    muted: !trigger.enabled,
                    ..child(
                        folder,
                        &format!("trigger:{}.{}", trigger.table, trigger.name),
                        NodeKind::Object(ObjectRef::Trigger {
                            table: TableRef::new(schema.clone(), trigger.table.clone()),
                            name: trigger.name.clone(),
                        }),
                        trigger.name.clone(),
                    )
                };
                mark(node, &["TRIGGER"], &trigger.name)
            })
            .collect()
    });

    const TABLES: &[RelationKind] = &[
        RelationKind::Table,
        RelationKind::PartitionedTable,
        RelationKind::ForeignTable,
    ];
    let mut groups = vec![
        relations_of(TABLES, Group::Tables),
        relations_of(&[RelationKind::View], Group::Views),
    ];
    if has_schemas {
        groups.push(relations_of(
            &[RelationKind::MaterializedView],
            Group::MaterializedViews,
        ));
        groups.push(routines_of(
            &[
                RoutineKind::Function,
                RoutineKind::Aggregate,
                RoutineKind::Window,
            ],
            Group::Functions,
        ));
        groups.push(routines_of(&[RoutineKind::Procedure], Group::Procedures));
        // Oracle's packages, each with the routines its specification
        // declares (DBeaver's `OraclePackage`); no folder where there are none.
        if !packages.is_empty() {
            groups.push(group(parent, Group::Packages, |folder| {
                packages
                    .iter()
                    .map(|package| {
                        let mut node = child(
                            folder,
                            &format!("package:{}", package.name),
                            NodeKind::Object(kerno_oracle::package_ref(&schema, &package.name)),
                            package.name.clone(),
                        );
                        node.hint = (!package.has_body).then(|| "no body".to_string());
                        let members: Vec<Node> = (package.members.iter())
                            .map(|member| Node {
                                hint: member.returns.clone(),
                                ..child(
                                    &node,
                                    &format!(
                                        "member:{}({})",
                                        member.name, member.identity_arguments
                                    ),
                                    NodeKind::PackageMember {
                                        package: TableRef::new(
                                            schema.clone(),
                                            package.name.clone(),
                                        ),
                                        name: member.name.clone(),
                                    },
                                    format!("{}({})", member.name, member.arguments),
                                )
                            })
                            .collect();
                        if !members.is_empty() {
                            node.children = Children::Loaded(members);
                        }
                        mark(node, &["PACKAGE", "PACKAGE BODY"], &package.name)
                    })
                    .collect()
            }));
        }
        groups.push(sequences_group);
        // Hidden by the tree where the engine has none (`Tree::hiding`).
        groups.push(group(parent, Group::Synonyms, |folder| {
            synonyms
                .iter()
                .map(|synonym| {
                    let opens = synonym_target(&synonym.target, &schema).and_then(|table| {
                        let relation = relations.iter().find(|relation| {
                            relation.name == table.name && table.schema == schema
                        })?;
                        Some((table, relation.kind))
                    });
                    let node = Node {
                        hint: Some(format!("for {}", synonym.target)),
                        ..child(
                            folder,
                            &format!("synonym:{}", synonym.name),
                            NodeKind::Synonym {
                                name: synonym.name.clone(),
                                target: synonym.target.clone(),
                                opens,
                            },
                            synonym.name.clone(),
                        )
                    };
                    mark(node, &["SYNONYM"], &synonym.name)
                })
                .collect()
        }));
        groups.push(group(parent, Group::Types, |folder| {
            types
                .iter()
                .map(|kind| {
                    let ty = TableRef::new(schema.clone(), kind.name.clone());
                    let invalid_type = invalid_as(&["TYPE", "TYPE BODY"], &kind.name);
                    let mut node = Node {
                        hint: Some(
                            match &kind.shape {
                                TypeShape::Enum(_) => "enum",
                                TypeShape::Composite(_) => "composite",
                                TypeShape::Domain { .. } => "domain",
                                TypeShape::Range(_) => "range",
                                TypeShape::Other => "type",
                            }
                            .into(),
                        ),
                        ..child(
                            folder,
                            &format!("type:{}", kind.name),
                            NodeKind::Object(ObjectRef::Type(ty.clone())),
                            kind.name.clone(),
                        )
                    };
                    // An enum lists its values, in order.
                    if let TypeShape::Enum(values) = &kind.shape {
                        let values = values
                            .iter()
                            .map(|value| {
                                child(
                                    &node,
                                    &format!("value:{value}"),
                                    NodeKind::EnumValue {
                                        ty: ty.clone(),
                                        value: value.clone(),
                                    },
                                    value.clone(),
                                )
                            })
                            .collect();
                        node.children = Children::Loaded(values);
                    }
                    if invalid_type {
                        node.hint = Some(INVALID.into());
                    }
                    node
                })
                .collect()
        }));
        groups.push(triggers_group);
    } else {
        groups.push(routines_of(
            &[
                RoutineKind::Function,
                RoutineKind::Procedure,
                RoutineKind::Aggregate,
                RoutineKind::Window,
            ],
            Group::Routines,
        ));
        groups.push(triggers_group);
        groups.push(group(parent, Group::Events, |folder| {
            events
                .iter()
                .map(|event| Node {
                    hint: Some(event.status.to_lowercase()),
                    ..child(
                        folder,
                        &format!("event:{}", event.name),
                        NodeKind::Object(ObjectRef::Event(TableRef::new(
                            schema.clone(),
                            event.name.clone(),
                        ))),
                        event.name.clone(),
                    )
                })
                .collect()
        }));
        // MariaDB has sequences; MySQL does not, and gets no empty folder.
        if !sequences.is_empty() {
            groups.push(sequences_group);
        }
    }
    groups
}

/// The folders under a table or view, all from its one structure load.
/// A table has DBeaver's six, in the engine's order (`ext.postgresql` and
/// `ext.mysql` plugin.xml); a view has its columns and indexes.
fn structure_nodes(relation: &Node, structure: TableStructure, has_schemas: bool) -> Vec<Node> {
    let NodeKind::Object(ObjectRef::Relation(table, kind)) = &relation.kind else {
        return Vec::new();
    };
    // Another table is named with its schema when it is in another one.
    let name_of = |other: &TableRef| {
        if other.schema == table.schema {
            other.name.clone()
        } else {
            format!("{}.{}", other.schema, other.name)
        }
    };
    let columns = group(relation, Group::Columns, |folder| {
        structure
            .columns
            .iter()
            .map(|column| {
                let mut hint = column.data_type.clone();
                if column.primary_key_position.is_some() {
                    hint.push_str(" · key");
                } else if !column.nullable {
                    hint.push_str(" · not null");
                }
                Node {
                    hint: Some(hint),
                    ..child(
                        folder,
                        &format!("col:{}", column.name),
                        NodeKind::Column {
                            table: table.clone(),
                            name: column.name.clone(),
                        },
                        column.name.clone(),
                    )
                }
            })
            .collect()
    });
    let indexes = group(relation, Group::Indexes, |folder| {
        structure
            .indexes
            .iter()
            .map(|index| {
                let mut hint = index.columns.join(", ");
                if index.primary {
                    hint.push_str(" · primary");
                } else if index.unique {
                    hint.push_str(" · unique");
                }
                Node {
                    hint: Some(hint),
                    ..child(
                        folder,
                        &format!("index:{}", index.name),
                        NodeKind::Object(ObjectRef::Index {
                            table: table.clone(),
                            name: index.name.clone(),
                        }),
                        index.name.clone(),
                    )
                }
            })
            .collect()
    });
    if !kind.is_table() {
        return vec![columns, indexes];
    }
    // DBeaver lists a constraint's columns as its children; here they are
    // its hint, as an index's are.
    let constraints = group(relation, Group::Constraints, |folder| {
        structure
            .constraints
            .iter()
            .map(|constraint| {
                let hint = match constraint.kind {
                    ConstraintKind::PrimaryKey => {
                        format!("{} · primary", constraint.columns.join(", "))
                    }
                    ConstraintKind::Unique => format!("{} · unique", constraint.columns.join(", ")),
                    ConstraintKind::Check | ConstraintKind::Exclusion => {
                        constraint.definition.clone()
                    }
                };
                Node {
                    hint: Some(hint),
                    ..child(
                        folder,
                        &format!("constraint:{}", constraint.name),
                        NodeKind::Constraint {
                            table: table.clone(),
                            name: constraint.name.clone(),
                        },
                        constraint.name.clone(),
                    )
                }
            })
            .collect()
    });
    let foreign_keys = group(relation, Group::ForeignKeys, |folder| {
        structure
            .foreign_keys
            .iter()
            .map(|key| Node {
                hint: Some(format!(
                    "{} → {} ({})",
                    key.columns.join(", "),
                    name_of(&key.referenced_table),
                    key.referenced_columns.join(", ")
                )),
                ..child(
                    folder,
                    &format!("fk:{}", key.name),
                    NodeKind::ForeignKey {
                        name: key.name.clone(),
                        other: key.referenced_table.clone(),
                    },
                    key.name.clone(),
                )
            })
            .collect()
    });
    let references = group(relation, Group::References, |folder| {
        structure
            .referenced_by
            .iter()
            .map(|key| Node {
                hint: Some(format!(
                    "{} ({})",
                    name_of(&key.table),
                    key.columns.join(", ")
                )),
                ..child(
                    folder,
                    // Two tables may each have a key of the same name.
                    &format!("ref:{}.{}.{}", key.table.schema, key.table.name, key.name),
                    NodeKind::ForeignKey {
                        name: key.name.clone(),
                        other: key.table.clone(),
                    },
                    key.name.clone(),
                )
            })
            .collect()
    });
    let triggers = group(relation, Group::Triggers, |folder| {
        structure
            .triggers
            .iter()
            .map(|trigger| Node {
                hint: Some(format!("{} {}", trigger.timing, trigger.events).to_lowercase()),
                muted: !trigger.enabled,
                ..child(
                    folder,
                    &format!("trigger:{}", trigger.name),
                    NodeKind::Object(ObjectRef::Trigger {
                        table: table.clone(),
                        name: trigger.name.clone(),
                    }),
                    trigger.name.clone(),
                )
            })
            .collect()
    });
    if has_schemas {
        vec![
            columns,
            constraints,
            foreign_keys,
            indexes,
            references,
            triggers,
        ]
    } else {
        vec![
            columns,
            constraints,
            foreign_keys,
            references,
            triggers,
            indexes,
        ]
    }
}

/// A line of text under `parent`.
fn note(parent: &Node, text: &str) -> Item {
    Item {
        id: format!("{}{SEP}note", parent.id),
        label: text.into(),
        expanded: false,
        children: Vec::new(),
    }
}

/// The id of the line that says how many databases the connection's
/// choice hides (K62): a click opens the connection's settings.
pub const HIDDEN_NOTE: &str = "hidden\u{1f}note";

/// Whether `id` is a note line rather than a node.
pub fn is_note(id: &str) -> bool {
    id.rsplit(SEP).next() == Some("note")
}

/// The id of the node (or, for a note, of the node) just above `id`.
pub fn parent_of(id: &str) -> Option<&str> {
    id.rfind(SEP).map(|at| &id[..at])
}

// The sidebar's one tree ------------------------------------------------------

/// Separates a connection (or folder) from a row under it in the sidebar's
/// tree; not [`SEP`], which separates the segments of a node id.
const ROW_SEP: char = '\u{1e}';

/// The local ids of the lines a connection shows under it instead of its
/// databases: what is happening, or what went wrong (a headline, what to
/// do next, the server's own words) and a "Try again" button.
pub const LINE_STATUS: &str = "line:status";
pub const LINE_ERROR: &str = "line:error";
pub const LINE_NEXT: &str = "line:next";
pub const LINE_DETAIL: &str = "line:detail";
pub const LINE_RETRY: &str = "line:retry";

/// What a row of the sidebar's tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowId<'a> {
    /// A folder of connections, by path.
    Folder(&'a str),
    /// The line an empty folder shows.
    FolderNote(&'a str),
    /// A saved connection, by id.
    Connection(&'a str),
    /// A row under a connection: a node of its [`Tree`] (or a note of it)
    /// by its id there, or one of the `LINE_*` lines.
    Object { connection: &'a str, local: &'a str },
}

pub fn folder_row(path: &str) -> String {
    format!("f:{path}")
}

pub fn connection_row(id: &str) -> String {
    format!("c:{id}")
}

pub fn object_row(connection: &str, local: &str) -> String {
    format!("c:{connection}{ROW_SEP}{local}")
}

/// What the row `id` (built by the functions above) is.
pub fn parse_row(id: &str) -> Option<RowId<'_>> {
    if let Some(path) = id.strip_prefix("f:") {
        return Some(match path.split_once(ROW_SEP) {
            Some((path, _)) => RowId::FolderNote(path),
            None => RowId::Folder(path),
        });
    }
    let connection = id.strip_prefix("c:")?;
    Some(match connection.split_once(ROW_SEP) {
        Some((connection, local)) => RowId::Object { connection, local },
        None => RowId::Connection(connection),
    })
}

/// Whether a local id is a line of text rather than a node.
pub fn is_line(local: &str) -> bool {
    local.starts_with("line:") || is_note(local)
}

/// A saved connection as the sidebar lists it: id, name, folder.
pub type Listed = (String, String, Option<String>);

/// The rows of the sidebar's one tree, as DBeaver's database navigator:
/// folders then connections, depth first, and under each open connection
/// what `subtree` gives for it (rows with ids local to the connection, the
/// filter already applied). With a `filter` (lowercase), a connection whose
/// name matches is kept, and a folder or connection that does not match is
/// kept when something below it is, shown open.
pub fn sidebar_items(
    folders: &[String],
    saved: &[Listed],
    collapsed: &BTreeSet<String>,
    expanded: &HashSet<String>,
    filter: &str,
    subtree: impl Fn(&str) -> Vec<Item>,
) -> Vec<Item> {
    level(
        None,
        &Level {
            folders,
            saved,
            collapsed,
            expanded,
            filter,
            subtree: &subtree,
        },
    )
}

/// What every level of [`sidebar_items`] reads.
struct Level<'a> {
    folders: &'a [String],
    saved: &'a [Listed],
    collapsed: &'a BTreeSet<String>,
    expanded: &'a HashSet<String>,
    filter: &'a str,
    subtree: &'a dyn Fn(&str) -> Vec<Item>,
}

fn level(parent: Option<&str>, all: &Level) -> Vec<Item> {
    let filtering = !all.filter.is_empty();
    let folders = all
        .folders
        .iter()
        .filter(|folder| kerno_core::config::parent_folder(folder) == parent)
        .filter_map(|folder| {
            let children = level(Some(folder), all);
            if filtering && children.is_empty() {
                return None;
            }
            let children = if children.is_empty() {
                vec![line(
                    format!("{}{ROW_SEP}note", folder_row(folder)),
                    "Empty",
                )]
            } else {
                children
            };
            Some(Item {
                id: folder_row(folder),
                label: kerno_core::config::last_folder_name(folder).to_string(),
                expanded: filtering || !all.collapsed.contains(folder),
                children,
            })
        });
    let connections = all
        .saved
        .iter()
        .filter(|(_, _, folder)| folder.as_deref() == parent)
        .filter_map(|(id, name, _)| {
            let open = all.expanded.contains(id);
            let matched = filtering && name.to_lowercase().contains(all.filter);
            // A closed connection still needs a child for its chevron.
            let children: Vec<Item> = if open || filtering {
                (all.subtree)(id)
                    .into_iter()
                    .map(|item| prefixed(id, item))
                    .collect()
            } else {
                vec![line(object_row(id, LINE_STATUS), "")]
            };
            let found = filtering
                && children.iter().any(|child| {
                    !matches!(parse_row(&child.id), Some(RowId::Object { local, .. }) if is_line(local))
                });
            if filtering && !matched && !found {
                return None;
            }
            Some(Item {
                id: connection_row(id),
                label: name.clone(),
                expanded: open || (found && !matched),
                children: if children.is_empty() {
                    vec![line(object_row(id, LINE_STATUS), "")]
                } else {
                    children
                },
            })
        });
    folders.chain(connections).collect()
}

/// A line of text.
fn line(id: String, label: &str) -> Item {
    Item {
        id,
        label: label.into(),
        expanded: false,
        children: Vec::new(),
    }
}

/// A row of a connection's tree with ids of the sidebar's tree.
fn prefixed(connection: &str, item: Item) -> Item {
    Item {
        id: object_row(connection, &item.id),
        label: item.label,
        expanded: item.expanded,
        children: item
            .children
            .into_iter()
            .map(|child| prefixed(connection, child))
            .collect(),
    }
}

fn matches(node: &Node, filter: &str) -> bool {
    !matches!(node.kind, NodeKind::Group(_)) && node.label.to_lowercase().contains(filter)
}

/// The kind of object an object filter applies to, for the children of
/// the node `id`: `schemas` in a PostgreSQL database, else the folder's
/// name (`tables`, `views`, `functions`…).
pub fn children_key(id: &str) -> String {
    let last = id.rsplit(SEP).next().unwrap_or(id);
    // The system schemas' folder holds schemas too (D-160).
    if last.starts_with("db:") || last == Group::SystemSchemas.segment() {
        "schemas".into()
    } else {
        last.to_string()
    }
}

/// The kind of object an object filter applies to for the node `id`
/// itself: `databases` for a root, else what its parent holds.
pub fn filter_key(id: &str) -> String {
    parent_of(id).map_or_else(|| "databases".into(), children_key)
}

/// What an object filter names in a kind, for `key` (see [`filter_key`]):
/// "databases", "materialized views".
pub fn filter_kind_label(key: &str) -> String {
    key.replace('-', " ")
}

/// The name an object filter matches for a node; `None` for what is never
/// filtered (folders, enum values).
pub fn filter_name(node: &Node) -> Option<&str> {
    Some(match &node.kind {
        NodeKind::Object(ObjectRef::Database(name) | ObjectRef::Schema(name)) => name,
        NodeKind::Object(
            ObjectRef::Relation(table, _)
            | ObjectRef::Sequence(table)
            | ObjectRef::Type(table)
            | ObjectRef::Event(table),
        ) => &table.name,
        NodeKind::Object(
            ObjectRef::Routine { name, .. }
            | ObjectRef::Trigger { name, .. }
            | ObjectRef::Index { name, .. },
        ) => name,
        NodeKind::Extension { name, .. }
        | NodeKind::Column { name, .. }
        | NodeKind::Constraint { name, .. }
        | NodeKind::ForeignKey { name, .. }
        | NodeKind::Synonym { name, .. }
        | NodeKind::PackageMember { name, .. } => name,
        NodeKind::Group(_) | NodeKind::EnumValue { .. } => return None,
    })
}

fn item(node: &Node, filter: &str, tree: &Tree) -> Option<Item> {
    // A node that matches keeps everything below it.
    let below = if filter.is_empty() || matches(node, filter) {
        ""
    } else {
        filter
    };
    let children = match &node.children {
        Children::None => Vec::new(),
        Children::Unloaded | Children::Loading => vec![note(node, "Loading…")],
        // One row: the first line; the rest is in its tooltip (C14).
        Children::Failed(message) => vec![note(node, message.lines().next().unwrap_or_default())],
        Children::Closed(why) => vec![note(node, why)],
        Children::Loaded(children) if children.is_empty() => vec![note(node, "Nothing here")],
        Children::Loaded(children) => {
            let object_filter = tree.active_filter(Some(&node.id));
            let shown: Vec<Item> = children
                .iter()
                .filter(|child| {
                    filter_name(child).is_none_or(|name| {
                        object_filter.is_none_or(|object_filter| object_filter.shows(name))
                    })
                })
                .filter_map(|child| item(child, below, tree))
                .collect();
            if shown.is_empty() && object_filter.is_some() {
                vec![note(node, "Everything here is hidden by a filter")]
            } else {
                shown
            }
        }
    };
    let found_below = !below.is_empty() && children.iter().any(|child| !is_note(&child.id));
    if !below.is_empty() && !found_below {
        return None;
    }
    Some(Item {
        id: node.id.clone(),
        label: node.label.clone(),
        // What the filter found is shown without having to open its way.
        expanded: node.expanded || found_below,
        children,
    })
}

/// `1234567` as `1.2M`: a row estimate needs no more precision.
pub fn compact_count(count: u64) -> String {
    // The bounds are where rounding reaches the next unit.
    match count {
        0..=999 => count.to_string(),
        1_000..=999_499 => scaled(count, 1_000, "k"),
        999_500..=999_499_999 => scaled(count, 1_000_000, "M"),
        _ => scaled(count, 1_000_000_000, "B"),
    }
}

/// A size in binary units, as database tools report sizes.
pub fn compact_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    match bytes {
        0..KIB => format!("{bytes} B"),
        b if b < KIB * KIB => scaled(b, KIB, " kB"),
        b if b < KIB * KIB * KIB => scaled(b, KIB * KIB, " MB"),
        b => scaled(b, KIB * KIB * KIB, " GB"),
    }
}

/// One decimal below ten units, none above: `1.2M`, `12M`.
fn scaled(value: u64, unit: u64, suffix: &str) -> String {
    let tenths = (value * 10 + unit / 2) / unit;
    if tenths < 100 {
        format!("{}.{}{suffix}", tenths / 10, tenths % 10)
    } else {
        format!("{}{suffix}", (value + unit / 2) / unit)
    }
}

#[cfg(test)]
mod tests {
    use kerno_core::TypeKind;
    use kerno_core::schema::{
        ColumnInfo, ConstraintInfo, ForeignKeyInfo, IndexInfo, RelationInfo, RoutineInfo,
        TriggerInfo, TypeInfo,
    };

    use super::*;

    fn database(name: &str, is_system: bool) -> DatabaseInfo {
        DatabaseInfo {
            name: name.into(),
            is_system,
            size_bytes: Some(8 * 1024 * 1024),
            ..DatabaseInfo::default()
        }
    }

    fn schema(name: &str, is_system: bool) -> SchemaInfo {
        SchemaInfo {
            name: name.into(),
            is_system,
            ..SchemaInfo::default()
        }
    }

    fn relation(name: &str, kind: RelationKind) -> RelationInfo {
        RelationInfo {
            name: name.into(),
            kind,
            row_estimate: Some(1_000_000),
            size_bytes: Some(190 * 1024 * 1024),
            comment: None,
            engine: None,
            is_partition: false,
        }
    }

    fn routine(name: &str, kind: RoutineKind, arguments: &str) -> RoutineInfo {
        RoutineInfo {
            name: name.into(),
            kind,
            arguments: arguments.into(),
            returns: Some("integer".into()),
            language: None,
            identity_arguments: arguments.into(),
            comment: None,
        }
    }

    fn column(name: &str, key: bool, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: "integer".into(),
            kind: TypeKind::Integer,
            nullable,
            default: None,
            generation: None,
            on_update: None,
            invisible: false,
            primary_key_position: key.then_some(1),
            comment: None,
            collation: None,
            enum_values: Vec::new(),
        }
    }

    fn objects() -> SchemaObjects {
        SchemaObjects {
            relations: vec![
                relation("orders", RelationKind::Table),
                relation("order_items", RelationKind::Table),
                relation("customers", RelationKind::Table),
                relation("recent_orders", RelationKind::View),
                relation("sales_by_day", RelationKind::MaterializedView),
            ],
            routines: vec![
                routine("total", RoutineKind::Function, "integer"),
                routine("total", RoutineKind::Function, "integer, integer"),
                routine("archive", RoutineKind::Procedure, ""),
            ],
            types: vec![
                TypeInfo {
                    name: "mood".into(),
                    shape: TypeShape::Enum(vec!["sad".into(), "ok".into()]),
                    comment: None,
                },
                TypeInfo {
                    name: "nothing_yet".into(),
                    shape: TypeShape::Enum(Vec::new()),
                    comment: None,
                },
                TypeInfo {
                    name: "address".into(),
                    shape: TypeShape::Composite(Vec::new()),
                    comment: None,
                },
            ],
            ..SchemaObjects::default()
        }
    }

    fn key(name: &str, table: (&str, &str), referenced: (&str, &str)) -> ForeignKeyInfo {
        let ((schema, table), (referenced_schema, referenced)) = (table, referenced);
        let column = if referenced == "orders" {
            "order_id"
        } else {
            "customer_id"
        };
        ForeignKeyInfo {
            name: name.into(),
            table: TableRef::new(schema, table),
            columns: vec![column.into()],
            referenced_table: TableRef::new(referenced_schema, referenced),
            referenced_columns: vec!["id".into()],
            on_update: "NO ACTION".into(),
            on_delete: "NO ACTION".into(),
        }
    }

    /// The structure of `shop.orders`: three columns, a key, a check, a
    /// foreign key, two references and a disabled trigger.
    fn orders_structure() -> TableStructure {
        TableStructure {
            columns: vec![
                column("id", true, false),
                column("customer_id", false, false),
                column("note", false, true),
            ],
            indexes: vec![IndexInfo {
                name: "orders_pkey".into(),
                columns: vec!["id".into()],
                unique: true,
                primary: true,
                backs_constraint: true,
                method: "btree".into(),
                predicate: None,
                definition: None,
            }],
            constraints: vec![
                ConstraintInfo {
                    name: "orders_pkey".into(),
                    kind: ConstraintKind::PrimaryKey,
                    columns: vec!["id".into()],
                    definition: "PRIMARY KEY (id)".into(),
                },
                ConstraintInfo {
                    name: "orders_total_check".into(),
                    kind: ConstraintKind::Check,
                    columns: Vec::new(),
                    definition: "CHECK ((total >= 0))".into(),
                },
            ],
            foreign_keys: vec![key(
                "orders_customer_id_fkey",
                ("shop", "orders"),
                ("shop", "customers"),
            )],
            referenced_by: vec![
                key("orders_fkey", ("shop", "order_items"), ("shop", "orders")),
                key("orders_fkey", ("audit", "log"), ("shop", "orders")),
            ],
            triggers: vec![TriggerInfo {
                name: "orders_log".into(),
                table: "orders".into(),
                timing: "AFTER".into(),
                events: "UPDATE".into(),
                level: "ROW".into(),
                enabled: false,
                action: "EXECUTE FUNCTION shop.log()".into(),
            }],
            ..TableStructure::default()
        }
    }

    /// A PostgreSQL tree with `shop` loaded, as it is after connecting.
    fn loaded() -> (Tree, String) {
        let mut tree = Tree::new(true);
        let load = tree
            .set_databases(
                vec![database("template1", true), database("kerno", false)],
                Some("kerno"),
            )
            .expect("the current database is opened");
        assert_eq!(
            load,
            Load {
                id: "db:kerno".into(),
                database: "kerno".into(),
                what: LoadKind::Schemas
            }
        );
        tree.finish(
            "db:kerno",
            Ok(Loaded::Schemas(vec![
                schema("pg_catalog", true),
                schema("shop", false),
            ])),
        );
        let shop = format!("db:kerno{SEP}schema:shop");
        let load = tree.expand(&shop).expect("a schema loads its objects");
        assert_eq!(
            load.what,
            LoadKind::Objects {
                schema: "shop".into()
            }
        );
        tree.finish(&shop, Ok(Loaded::Objects(Box::new(objects()))));
        (tree, shop)
    }

    /// Labels of the rows, indented by depth, folders that are open marked.
    fn outline(items: &[Item]) -> Vec<String> {
        fn walk(items: &[Item], depth: usize, out: &mut Vec<String>) {
            for item in items {
                let mark = if item.children.is_empty() {
                    ""
                } else if item.expanded {
                    "v "
                } else {
                    "> "
                };
                out.push(format!("{}{mark}{}", "  ".repeat(depth), item.label));
                if item.expanded {
                    walk(&item.children, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(items, 0, &mut out);
        out
    }

    #[test]
    fn databases_then_schemas_then_folders_of_objects() {
        let (tree, shop) = loaded();
        assert_eq!(
            outline(&tree.items()),
            [
                "v kerno",
                "  v shop",
                "    > Tables",
                "    > Views",
                "    > Materialized views",
                "    > Functions",
                "    > Procedures",
                "    Sequences",
                "    > Types",
                "    Triggers",
                // System objects come last.
                "  > System schemas",
                "  > Extensions",
                "> template1",
            ]
        );
        let tables = tree.node(&format!("{shop}{SEP}tables")).unwrap();
        assert_eq!(tables.hint.as_deref(), Some("3"));
        let orders = tree
            .node(&format!("{shop}{SEP}tables{SEP}rel:orders"))
            .unwrap();
        assert_eq!(orders.hint.as_deref(), Some("1.0M · 190 MB"));
        assert_eq!(
            (orders.database.as_str(), orders.schema.as_deref()),
            ("kerno", Some("shop"))
        );
        // Overloads are two nodes.
        let Children::Loaded(functions) = &tree
            .node(&format!("{shop}{SEP}functions"))
            .unwrap()
            .children
        else {
            panic!("functions are loaded with the schema");
        };
        assert_eq!(
            functions
                .iter()
                .map(|node| node.label.as_str())
                .collect::<Vec<_>>(),
            ["total(integer)", "total(integer, integer)"]
        );
        assert_ne!(functions[0].id, functions[1].id);
        // An enum lists its values; it is an enum even without any.
        let types = format!("{shop}{SEP}types");
        let ty = |name: &str| tree.node(&format!("{types}{SEP}type:{name}")).unwrap();
        let Children::Loaded(values) = &ty("mood").children else {
            panic!("an enum's values come with it");
        };
        assert_eq!(
            values.iter().map(|node| &node.kind).collect::<Vec<_>>(),
            [
                &NodeKind::EnumValue {
                    ty: TableRef::new("shop", "mood"),
                    value: "sad".into()
                },
                &NodeKind::EnumValue {
                    ty: TableRef::new("shop", "mood"),
                    value: "ok".into()
                },
            ]
        );
        assert!(ty("mood").is_enum() && ty("nothing_yet").is_enum());
        assert!(!ty("address").is_enum());
        assert!(!values[0].is_enum());
    }

    #[test]
    fn mysql_databases_hold_the_objects_directly() {
        let mut tree = Tree::new(false);
        let load = tree
            .set_databases(vec![database("kerno", false)], Some("kerno"))
            .unwrap();
        assert_eq!(
            load.what,
            LoadKind::Objects {
                schema: "kerno".into()
            }
        );
        tree.finish("db:kerno", Ok(Loaded::Objects(Box::new(objects()))));
        assert_eq!(
            outline(&tree.items()),
            [
                "v kerno",
                "  > Tables",
                "  > Views",
                "  > Routines",
                "  Triggers",
                "  Events"
            ]
        );
        let routines = tree.node(&format!("db:kerno{SEP}routines")).unwrap();
        assert_eq!(routines.hint.as_deref(), Some("3"));
    }

    #[test]
    fn a_table_loads_its_columns_and_indexes_once() {
        let (mut tree, shop) = loaded();
        let orders = format!("{shop}{SEP}tables{SEP}rel:orders");
        tree.expand(&format!("{shop}{SEP}tables"));
        let load = tree.expand(&orders).expect("a table loads its structure");
        assert_eq!(
            load.what,
            LoadKind::Structure {
                table: TableRef::new("shop", "orders")
            }
        );
        // Until the answer arrives the table can be opened and says so.
        assert!(outline(&tree.items()).contains(&"        Loading…".to_string()));
        assert_eq!(tree.expand(&orders), None, "one load at a time");

        tree.finish(&orders, Ok(Loaded::Structure(Box::new(orders_structure()))));
        tree.expand(&format!("{orders}{SEP}columns"));
        let hints: Vec<_> = ["col:id", "col:customer_id", "col:note"]
            .iter()
            .map(|column| {
                tree.node(&format!("{orders}{SEP}columns{SEP}{column}"))
                    .unwrap()
                    .hint
                    .clone()
                    .unwrap()
            })
            .collect();
        assert_eq!(hints, ["integer · key", "integer · not null", "integer"]);
        let index = tree
            .node(&format!("{orders}{SEP}indexes{SEP}index:orders_pkey"))
            .unwrap();
        assert_eq!(index.hint.as_deref(), Some("id · primary"));

        // The same answer fills DBeaver's other folders, in its order.
        let folders = |tree: &Tree| {
            let Children::Loaded(folders) = &tree.node(&orders).unwrap().children else {
                panic!("the table is loaded");
            };
            folders
                .iter()
                .map(|folder| format!("{} {}", folder.label, folder.hint.clone().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            folders(&tree),
            [
                "Columns 3",
                "Constraints 2",
                "Foreign keys 1",
                "Indexes 1",
                "References 2",
                "Triggers 1"
            ]
        );
        // `path` below the table, its segments split by `/`.
        let hint = |path: &str| {
            let path = path.replace('/', &SEP.to_string());
            let node = tree.node(&format!("{orders}{SEP}{path}")).unwrap();
            (node.kind.clone(), node.hint.clone().unwrap())
        };
        assert_eq!(
            hint("constraints/constraint:orders_total_check"),
            (
                NodeKind::Constraint {
                    table: TableRef::new("shop", "orders"),
                    name: "orders_total_check".into()
                },
                "CHECK ((total >= 0))".to_string()
            )
        );
        assert_eq!(hint("constraints/constraint:orders_pkey").1, "id · primary");
        // A key leads to the table at its other end.
        assert_eq!(
            hint("foreign-keys/fk:orders_customer_id_fkey"),
            (
                NodeKind::ForeignKey {
                    name: "orders_customer_id_fkey".into(),
                    other: TableRef::new("shop", "customers")
                },
                "customer_id → customers (id)".to_string()
            )
        );
        // Two tables' keys of one name are two references; another schema
        // is named.
        assert_eq!(
            hint("references/ref:shop.order_items.orders_fkey"),
            (
                NodeKind::ForeignKey {
                    name: "orders_fkey".into(),
                    other: TableRef::new("shop", "order_items")
                },
                "order_items (order_id)".to_string()
            )
        );
        assert_eq!(
            hint("references/ref:audit.log.orders_fkey").1,
            "audit.log (order_id)"
        );
        let trigger = tree
            .node(&format!("{orders}{SEP}triggers{SEP}trigger:orders_log"))
            .unwrap();
        assert_eq!(
            trigger.kind,
            NodeKind::Object(ObjectRef::Trigger {
                table: TableRef::new("shop", "orders"),
                name: "orders_log".into()
            })
        );
        assert_eq!(trigger.hint.as_deref(), Some("after update"));
        assert!(trigger.muted, "a disabled trigger is dimmed");

        // MySQL keeps DBeaver's order for its engine.
        let mut mysql = Tree::new(false);
        mysql.set_databases(vec![database("kerno", false)], Some("kerno"));
        mysql.finish("db:kerno", Ok(Loaded::Objects(Box::new(objects()))));
        let mysql_orders = format!("db:kerno{SEP}tables{SEP}rel:orders");
        mysql.expand(&format!("db:kerno{SEP}tables"));
        mysql.expand(&mysql_orders).unwrap();
        mysql.finish(
            &mysql_orders,
            Ok(Loaded::Structure(Box::new(orders_structure()))),
        );
        let Children::Loaded(folders) = &mysql.node(&mysql_orders).unwrap().children else {
            panic!("the table is loaded");
        };
        assert_eq!(
            folders
                .iter()
                .map(|folder| folder.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Columns",
                "Constraints",
                "Foreign keys",
                "References",
                "Triggers",
                "Indexes"
            ]
        );

        // A view has its columns and indexes only.
        let view = format!("{shop}{SEP}views{SEP}rel:recent_orders");
        tree.expand(&format!("{shop}{SEP}views"));
        tree.expand(&view).unwrap();
        tree.finish(&view, Ok(Loaded::Structure(Box::new(orders_structure()))));
        let Children::Loaded(folders) = &tree.node(&view).unwrap().children else {
            panic!("the view is loaded");
        };
        assert_eq!(
            folders
                .iter()
                .map(|folder| folder.label.as_str())
                .collect::<Vec<_>>(),
            ["Columns", "Indexes"]
        );

        // Closing and opening again asks the server nothing.
        tree.collapse(&orders);
        assert_eq!(tree.expand(&orders), None);
    }

    #[test]
    fn a_failed_load_says_why_and_is_tried_again() {
        let (mut tree, shop) = loaded();
        let orders = format!("{shop}{SEP}tables{SEP}rel:orders");
        tree.expand(&format!("{shop}{SEP}tables"));
        tree.expand(&orders).unwrap();
        tree.finish(&orders, Err("permission denied for table orders".into()));
        assert!(
            outline(&tree.items())
                .contains(&"        permission denied for table orders".to_string())
        );
        tree.collapse(&orders);
        assert!(tree.expand(&orders).is_some(), "opening it again retries");
    }

    #[test]
    fn refresh_reloads_the_nearest_node_that_owns_its_children() {
        let (mut tree, shop) = loaded();
        let orders = format!("{shop}{SEP}tables{SEP}rel:orders");
        // The "Tables" folder came with the schema: refreshing it reloads the schema.
        assert_eq!(
            tree.refresh_target(&format!("{shop}{SEP}tables"))
                .as_deref(),
            Some(shop.as_str())
        );
        // A table owns its columns.
        assert_eq!(
            tree.refresh_target(&orders).as_deref(),
            Some(orders.as_str())
        );
        // What is open under the node is said, for the navigator to open it
        // again (K80); the node's own row stays open.
        let tables = format!("{shop}{SEP}tables");
        tree.expand(&tables);
        tree.expand(&orders);
        tree.collapse(&format!("{shop}{SEP}views"));
        assert_eq!(tree.open_ids_under(&shop), [tables.clone(), orders.clone()]);
        assert_eq!(tree.open_ids_under(&tables), std::slice::from_ref(&orders));
        tree.collapse(&tables);
        assert!(
            tree.open_ids_under(&shop).is_empty(),
            "under a closed folder"
        );
        tree.expand(&tables);
        let load = tree.refresh(&shop).unwrap();
        assert_eq!(
            load.what,
            LoadKind::Objects {
                schema: "shop".into()
            }
        );
        assert_eq!(tree.refresh(&shop), None, "already loading");
        tree.finish(&shop, Ok(Loaded::Objects(Box::new(objects()))));
        assert!(tree.node(&shop).unwrap().expanded);
        assert!(!tree.node(&tables).unwrap().expanded);

        tree.refresh(&shop).unwrap();
        tree.finish(&shop, Ok(Loaded::Objects(Box::default())));
        assert!(tree.node(&shop).unwrap().expanded);
        assert_eq!(
            tree.node(&format!("{shop}{SEP}tables"))
                .unwrap()
                .hint
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn the_filter_keeps_what_matches_and_the_way_to_it() {
        let (mut tree, _) = loaded();
        tree.set_filter("  ORDER ");
        assert_eq!(
            outline(&tree.items()),
            [
                "v kerno",
                "  v shop",
                "    v Tables",
                "      > orders",
                "      > order_items",
                "    v Views",
                "      > recent_orders",
            ]
        );
        // A folder's own name is not a match; a schema's is, and keeps all it holds.
        tree.set_filter("tables");
        assert_eq!(tree.items(), Vec::new());
        tree.set_filter("shop");
        assert_eq!(
            outline(&tree.items())[..3],
            ["v kerno", "  v shop", "    > Tables"]
        );
        tree.set_filter("");
        assert_eq!(outline(&tree.items())[0], "v kerno");
    }

    #[test]
    fn object_filters_hide_by_kind_and_say_how_many() {
        let (mut tree, shop) = loaded();
        let filter = |include: &[&str], exclude: &[&str]| ObjectFilter {
            include: include.iter().map(|s| s.to_string()).collect(),
            exclude: exclude.iter().map(|s| s.to_string()).collect(),
            enabled: true,
        };
        let tables = format!("{shop}{SEP}tables");
        assert_eq!(filter_key(&format!("{tables}{SEP}rel:orders")), "tables");
        assert_eq!(filter_key(&shop), "schemas");
        assert_eq!(filter_key("db:kerno"), "databases");
        assert_eq!(tree.hidden_below(Some(&tables)), None);

        // Tables: one hidden by a mask, the views untouched.
        tree.expand(&tables);
        tree.expand(&format!("{shop}{SEP}views"));
        tree.set_object_filters(BTreeMap::from([(
            "tables".to_string(),
            filter(&[], &["order_*"]),
        )]));
        let lines = outline(&tree.items());
        assert!(lines.contains(&"      > orders".to_string()), "{lines:?}");
        assert!(
            !lines.iter().any(|line| line.contains("order_items")),
            "{lines:?}"
        );
        assert_eq!(tree.hidden_below(Some(&tables)), Some(1));
        // A view is another kind: a mask that would match it is not its.
        tree.set_object_filters(BTreeMap::from([(
            "tables".to_string(),
            filter(&[], &["*orders*"]),
        )]));
        assert!(
            outline(&tree.items())
                .iter()
                .any(|line| line.contains("recent_orders"))
        );

        // Schemas and databases: what is hidden is counted where it was.
        tree.set_object_filters(BTreeMap::from([
            ("schemas".to_string(), filter(&["shop"], &[])),
            ("databases".to_string(), filter(&[], &["template1"])),
        ]));
        let lines = outline(&tree.items());
        assert!(
            !lines.iter().any(|line| line.contains("pg_catalog")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("template1")),
            "{lines:?}"
        );
        assert_eq!(lines.last().unwrap(), "1 database hidden by a filter");
        // A system schema is counted in its folder (D-160).
        let system = format!("db:kerno{SEP}system-schemas");
        assert_eq!(tree.hidden_below(Some("db:kerno")), Some(0));
        assert_eq!(tree.hidden_below(Some(&system)), Some(1));

        // Off, the filter hides nothing and is not counted.
        let mut off = filter(&["nothing"], &[]);
        off.enabled = false;
        tree.set_object_filters(BTreeMap::from([("schemas".to_string(), off)]));
        assert_eq!(tree.hidden_below(Some("db:kerno")), None);
        tree.expand(&system);
        assert!(
            outline(&tree.items())
                .iter()
                .any(|line| line.contains("pg_catalog"))
        );

        // A folder whose every object is hidden says so.
        tree.set_object_filters(BTreeMap::from([(
            "tables".to_string(),
            filter(&["none_such"], &[]),
        )]));
        assert!(
            outline(&tree.items())
                .iter()
                .any(|line| line.contains("Everything here is hidden by a filter"))
        );
    }

    #[test]
    fn names_that_start_alike_are_different_nodes() {
        let mut tree = Tree::new(true);
        tree.set_databases(
            vec![database("app", false), database("app_test", false)],
            None,
        );
        assert_eq!(tree.node("db:app_test").unwrap().label, "app_test");
        assert_eq!(tree.node("db:app").unwrap().label, "app");
        assert_eq!(tree.node("db:ap"), None);
        // Nothing was current, so nothing is open or loading.
        assert_eq!(outline(&tree.items()), ["> app", "> app_test"]);
    }

    #[test]
    fn notes_are_told_apart_from_nodes() {
        let (tree, shop) = loaded();
        let items = tree.items();
        let template = items.iter().find(|item| item.label == "template1").unwrap();
        let note = &template.children[0];
        assert!(is_note(&note.id) && !is_note(&shop));
        assert_eq!(parent_of(&note.id), Some("db:template1"));
    }

    /// D-160: a table of a system schema is revealed through its folder,
    /// and an id saved before the folder existed finds the node under it.
    #[test]
    fn a_system_schema_is_reached_through_its_folder() {
        let (mut tree, _) = loaded();
        let class = TableRef::new("pg_catalog", "pg_class");
        let system = format!("db:kerno{SEP}system-schemas");
        let catalog = format!("{system}{SEP}schema:pg_catalog");
        let path = tree.relation_path("kerno", &class, RelationKind::Table);
        assert_eq!(
            path,
            [
                "db:kerno".to_string(),
                system.clone(),
                catalog.clone(),
                format!("{catalog}{SEP}tables"),
                format!("{catalog}{SEP}tables{SEP}rel:pg_class"),
            ]
        );
        let Reveal::Waiting(Some(load)) = tree.reveal(&path) else {
            panic!("the schema loads its objects");
        };
        assert_eq!(load.id, catalog);
        let objects = SchemaObjects {
            relations: vec![relation("pg_class", RelationKind::Table)],
            ..SchemaObjects::default()
        };
        tree.finish(&catalog, Ok(Loaded::Objects(Box::new(objects))));
        assert_eq!(tree.reveal(&path), Reveal::Found);
        // Saved before the fold: the same node, under the folder now.
        let old = format!("db:kerno{SEP}schema:pg_catalog{SEP}tables");
        assert_eq!(tree.current_id(&old), format!("{catalog}{SEP}tables"));
        let shop = format!("db:kerno{SEP}schema:shop");
        assert_eq!(tree.current_id(&shop), shop);
        assert_eq!(tree.current_id("db:gone"), "db:gone");
    }

    #[test]
    fn reveal_opens_the_way_to_a_table_one_load_at_a_time() {
        let mut tree = Tree::new(true);
        tree.set_databases(vec![database("kerno", false)], None);
        let orders = TableRef::new("shop", "orders");
        let path = tree.relation_path("kerno", &orders, RelationKind::Table);
        assert_eq!(
            path,
            [
                "db:kerno".to_string(),
                format!("db:kerno{SEP}schema:shop"),
                format!("db:kerno{SEP}schema:shop{SEP}tables"),
                format!("db:kerno{SEP}schema:shop{SEP}tables{SEP}rel:orders"),
            ]
        );
        let Reveal::Waiting(Some(load)) = tree.reveal(&path) else {
            panic!("the database loads its schemas first");
        };
        assert_eq!(load.what, LoadKind::Schemas);
        // Asked again before the answer: it waits and loads nothing more.
        assert_eq!(tree.reveal(&path), Reveal::Waiting(None));
        tree.finish("db:kerno", Ok(Loaded::Schemas(vec![schema("shop", false)])));
        let Reveal::Waiting(Some(load)) = tree.reveal(&path) else {
            panic!("then the schema its objects");
        };
        tree.finish(&load.id, Ok(Loaded::Objects(Box::new(objects()))));
        assert_eq!(tree.reveal(&path), Reveal::Found);
        assert_eq!(
            outline(&tree.items())[..4],
            ["v kerno", "  v shop", "    v Tables", "      > orders"]
        );

        // A table that is not there ends it.
        let gone = tree.relation_path("kerno", &TableRef::new("shop", "gone"), RelationKind::Table);
        assert_eq!(tree.reveal(&gone), Reveal::Missing);
        let views = tree.relation_path("kerno", &orders, RelationKind::View);
        assert_eq!(views[2], format!("db:kerno{SEP}schema:shop{SEP}views"));

        // On MySQL the table's schema is its database.
        let mysql = Tree::new(false);
        assert_eq!(
            mysql.relation_path(
                "ignored",
                &TableRef::new("kerno", "orders"),
                RelationKind::Table
            ),
            [
                "db:kerno".to_string(),
                format!("db:kerno{SEP}tables"),
                format!("db:kerno{SEP}tables{SEP}rel:orders"),
            ]
        );
    }

    #[test]
    fn the_default_database_comes_first_then_the_others_closed() {
        let mut tree = Tree::new(true);
        let load = tree.set_databases(
            vec![
                database("kerno", false),
                database("template1", true),
                database("kerno_other", false),
            ],
            Some("kerno_other"),
        );
        assert_eq!(load.map(|load| load.id), Some("db:kerno_other".to_string()));
        assert_eq!(tree.default_database(), Some("kerno_other"));
        assert_eq!(
            outline(&tree.items()),
            ["v kerno_other", "  Loading…", "> kerno", "> template1"]
        );
        // A default the server does not list marks nothing.
        tree.set_databases(vec![database("kerno", false)], Some("gone"));
        assert_eq!(tree.default_database(), None);
    }

    /// K62: the databases of a server as an account allowed into `app_dev`
    /// only sees them.
    fn closed_server() -> Vec<DatabaseInfo> {
        let closed = |name: &str, allows: bool, is_system: bool| DatabaseInfo {
            can_connect: false,
            allows_connections: allows,
            ..database(name, is_system)
        };
        vec![
            database("app_dev", false),
            closed("billing", true, false),
            database("postgres", false),
            closed("template0", false, true),
            database("template1", true),
        ]
    }

    /// K62: a database the account may not open is dimmed, and opening it
    /// says why at once: nothing to load, and a refresh reads nothing.
    #[test]
    fn a_closed_database_says_why_without_a_load() {
        let mut tree = Tree::new(true);
        tree.set_databases(closed_server(), Some("app_dev"));
        let billing = tree.node("db:billing").unwrap();
        assert!(billing.muted && billing.is_closed());
        assert!(!tree.node("db:postgres").unwrap().muted);
        assert_eq!(tree.expand("db:billing"), None);
        assert_eq!(tree.expand("db:template0"), None);
        assert_eq!(tree.refresh("db:billing"), None);
        assert_eq!(
            outline(&tree.items()),
            [
                // The default, being read.
                "v app_dev".to_string(),
                "  Loading…".to_string(),
                "v billing".to_string(),
                format!("  {NOT_ALLOWED}"),
                "> postgres".to_string(),
                "v template0".to_string(),
                format!("  {NO_CONNECTIONS}"),
                "> template1".to_string(),
            ]
        );
    }

    /// K62: the connection's choice hides databases, says how many after
    /// the last one, and changes at once; the default stays, even closed.
    #[test]
    fn the_connections_choice_hides_databases_and_says_how_many() {
        let mut tree = Tree::new(true);
        tree.set_databases(closed_server(), Some("app_dev"));
        let roots = |tree: &Tree| -> Vec<String> {
            tree.items().into_iter().map(|item| item.label).collect()
        };
        assert_eq!(
            roots(&tree),
            ["app_dev", "billing", "postgres", "template0", "template1"]
        );
        tree.set_databases_shown(DatabasesShown::Available);
        assert_eq!(roots(&tree), ["app_dev", "postgres", "3 databases hidden"]);
        let note = tree.items().pop().unwrap();
        assert_eq!(note.id, HIDDEN_NOTE);
        assert!(is_note(&note.id));
        tree.set_databases_shown(DatabasesShown::DefaultOnly);
        assert_eq!(roots(&tree), ["app_dev", "4 databases hidden"]);

        // An object filter on top: what the choice hid is not counted again.
        let mut filters = BTreeMap::new();
        filters.insert(
            "databases".to_string(),
            ObjectFilter {
                include: Vec::new(),
                exclude: vec!["postgres".into(), "template*".into()],
                enabled: true,
            },
        );
        tree.set_object_filters(filters);
        tree.set_databases_shown(DatabasesShown::Available);
        assert_eq!(
            roots(&tree),
            [
                "app_dev",
                "1 database hidden by a filter",
                "3 databases hidden"
            ]
        );

        // A closed default is still there, dimmed.
        let mut tree = Tree::new(true);
        tree.set_databases(closed_server(), Some("billing"));
        tree.set_databases_shown(DatabasesShown::DefaultOnly);
        assert_eq!(roots(&tree), ["billing", "4 databases hidden"]);
        assert!(tree.node("db:billing").unwrap().muted);
    }

    #[test]
    fn row_ids_round_trip() {
        assert_eq!(
            parse_row(&folder_row("Work/Clients")),
            Some(RowId::Folder("Work/Clients"))
        );
        assert_eq!(
            parse_row(&connection_row("c1")),
            Some(RowId::Connection("c1"))
        );
        let local = format!("db:kerno{SEP}schema:shop");
        assert_eq!(
            parse_row(&object_row("c1", &local)),
            Some(RowId::Object {
                connection: "c1",
                local: &local
            })
        );
        assert_eq!(
            parse_row(&format!("{}{ROW_SEP}note", folder_row("Work"))),
            Some(RowId::FolderNote("Work"))
        );
        assert_eq!(parse_row("db:kerno"), None);
        assert!(is_line(LINE_RETRY) && is_line(&format!("db:kerno{SEP}note")));
        assert!(!is_line("db:kerno"));
    }

    /// The labels of the sidebar's rows that are shown, indented by depth,
    /// open rows marked.
    fn sidebar(
        folders: &[&str],
        saved: &[(&str, &str, Option<&str>)],
        collapsed: &[&str],
        expanded: &[&str],
        filter: &str,
        subtree: impl Fn(&str) -> Vec<Item>,
    ) -> Vec<String> {
        let folders: Vec<String> = folders.iter().map(|f| f.to_string()).collect();
        let saved: Vec<Listed> = saved
            .iter()
            .map(|(id, name, folder)| {
                (id.to_string(), name.to_string(), folder.map(str::to_string))
            })
            .collect();
        let collapsed = collapsed.iter().map(|f| f.to_string()).collect();
        let expanded = expanded.iter().map(|id| id.to_string()).collect();
        outline(&sidebar_items(
            &folders, &saved, &collapsed, &expanded, filter, subtree,
        ))
    }

    #[test]
    fn folders_then_connections_depth_first() {
        let rows = sidebar(
            &["Work", "Work/Clients", "Zed"],
            &[
                ("a", "alpha", None),
                ("b", "beta", Some("Work")),
                ("c", "gamma", Some("Work/Clients")),
            ],
            &["Zed"],
            &["b"],
            "",
            |id| vec![line(format!("db:{id}"), "kerno")],
        );
        assert_eq!(
            rows,
            [
                "v Work",
                "  v Clients",
                "    > gamma",
                "  v beta",
                "    kerno",
                // An empty folder still opens and closes.
                "> Zed",
                "> alpha",
            ]
        );
    }

    #[test]
    fn a_filter_keeps_the_way_to_a_match() {
        let (tree, _) = loaded();
        let mut filtered = Tree::new(true);
        filtered.set_databases(vec![database("kerno", false)], None);
        filtered.set_filter("orders");
        let subtree = |id: &str| match id {
            "a" => tree.items(),
            _ => filtered.items(),
        };
        let saved = [
            ("a", "shop db", Some("Work")),
            ("b", "other", None),
            ("c", "idle", None),
        ];
        // A connection's name: kept with all it holds, closed as it was.
        assert_eq!(
            sidebar(&["Work", "Empty"], &saved, &[], &[], "shop", subtree),
            ["v Work", "  > shop db"]
        );
        // Nothing matches below "other" or "idle": both go, and so does the
        // empty folder.
        let mut found = Tree::new(true);
        found.set_databases(vec![database("orders_archive", false)], None);
        let subtree = |id: &str| match id {
            "b" => found.items(),
            _ => Vec::new(),
        };
        assert_eq!(
            sidebar(
                &["Work", "Empty"],
                &saved,
                &["Work"],
                &[],
                "orders",
                subtree
            ),
            ["v other", "  > orders_archive"]
        );
    }

    #[test]
    fn the_sidebar_rows_of_thousands_of_objects_are_built_quickly() {
        // Three connections, each with a schema of 3,000 tables open.
        let mut objects = objects();
        objects.relations = (0..3_000)
            .map(|index| relation(&format!("table_{index}"), RelationKind::Table))
            .collect();
        let trees: Vec<Tree> = (0..3)
            .map(|_| {
                let mut tree = Tree::new(true);
                tree.set_databases(vec![database("kerno", false)], Some("kerno"));
                tree.finish("db:kerno", Ok(Loaded::Schemas(vec![schema("shop", false)])));
                let shop = format!("db:kerno{SEP}schema:shop");
                tree.expand(&shop);
                tree.finish(&shop, Ok(Loaded::Objects(Box::new(objects.clone()))));
                tree.expand(&format!("{shop}{SEP}tables"));
                tree
            })
            .collect();
        let saved: Vec<Listed> = (0..3)
            .map(|index| (index.to_string(), format!("db {index}"), None))
            .collect();
        let expanded = saved.iter().map(|(id, _, _)| id.clone()).collect();
        let started = std::time::Instant::now();
        let items = sidebar_items(&[], &saved, &BTreeSet::new(), &expanded, "", |id| {
            trees[id.parse::<usize>().unwrap()].items()
        });
        let took = started.elapsed();
        eprintln!("sidebar_items over 9,000 tables: {took:?}");
        assert!(outline(&items).len() > 9_000);
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn counts_and_sizes_are_compact() {
        let counts = [
            (0, "0"),
            (999, "999"),
            (1_000, "1.0k"),
            (12_345, "12k"),
            (999_499, "999k"),
            (999_999, "1.0M"),
            (1_000_000, "1.0M"),
            (2_500_000_000, "2.5B"),
        ];
        for (count, text) in counts {
            assert_eq!(compact_count(count), text);
        }
        let sizes = [
            (0, "0 B"),
            (1023, "1023 B"),
            (8192, "8.0 kB"),
            (190 * 1024 * 1024, "190 MB"),
            (3 * 1024 * 1024 * 1024 / 2, "1.5 GB"),
        ];
        for (bytes, text) in sizes {
            assert_eq!(compact_bytes(bytes), text);
        }
    }
}
