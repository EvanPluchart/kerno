//! What introspection returns: the objects of a database, described the
//! same way for every engine.
//!
//! "Schema" means a PostgreSQL schema or a MySQL database: the namespace
//! that directly contains tables.

use crate::result::TypeKind;

/// A database on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseInfo {
    /// Database name.
    pub name: String,
    /// Owner, when the engine has one.
    pub owner: Option<String>,
    /// Character set / encoding.
    pub encoding: Option<String>,
    /// Default collation.
    pub collation: Option<String>,
    /// Size on disk, when the user may see it.
    pub size_bytes: Option<u64>,
    /// Built-in database (`template0`, `mysql`, `information_schema`, ...).
    pub is_system: bool,
    /// Comment.
    pub comment: Option<String>,
    /// The database takes connections at all (PostgreSQL's `datallowconn`;
    /// `template0` does not). Always `true` on MySQL, MariaDB and SQLite.
    pub allows_connections: bool,
    /// The account may open a session in it: it takes connections and the
    /// account has the CONNECT privilege on it (K62). Always `true` on
    /// MySQL, MariaDB and SQLite, which list only what the account sees.
    pub can_connect: bool,
}

/// Both flags `true`: what every engine but PostgreSQL says of each of its
/// databases.
impl Default for DatabaseInfo {
    fn default() -> Self {
        Self {
            name: String::new(),
            owner: None,
            encoding: None,
            collation: None,
            size_bytes: None,
            is_system: false,
            comment: None,
            allows_connections: true,
            can_connect: true,
        }
    }
}

/// A schema of the connected database (PostgreSQL only).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchemaInfo {
    /// Schema name.
    pub name: String,
    /// Owner.
    pub owner: Option<String>,
    /// Built-in schema (`pg_catalog`, `information_schema`, ...).
    pub is_system: bool,
    /// Comment.
    pub comment: Option<String>,
}

/// A table-like object, addressed by schema and name.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct TableRef {
    /// PostgreSQL schema or MySQL database.
    pub schema: String,
    /// Object name.
    pub name: String,
}

impl TableRef {
    /// A reference to `schema.name`.
    pub fn new(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
        }
    }
}

/// The flavour of a table-like object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationKind {
    /// Ordinary table.
    Table,
    /// Partitioned table (the parent).
    PartitionedTable,
    /// Foreign table.
    ForeignTable,
    /// View.
    View,
    /// Materialized view.
    MaterializedView,
}

impl RelationKind {
    /// Whether rows can be written through the object.
    pub fn is_table(self) -> bool {
        matches!(
            self,
            Self::Table | Self::PartitionedTable | Self::ForeignTable
        )
    }
}

/// A table, view or materialized view, as listed in the navigator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationInfo {
    /// Name.
    pub name: String,
    /// Flavour.
    pub kind: RelationKind,
    /// Planner's row estimate; `None` when the table was never analysed.
    pub row_estimate: Option<u64>,
    /// Total size on disk including indexes.
    pub size_bytes: Option<u64>,
    /// Comment.
    pub comment: Option<String>,
    /// Storage engine (MySQL).
    pub engine: Option<String>,
    /// Partition of another table: hidden from the top level of the tree.
    pub is_partition: bool,
}

/// What a routine is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoutineKind {
    /// Returns a value.
    Function,
    /// Called with `CALL`.
    Procedure,
    /// Aggregate function.
    Aggregate,
    /// Window function.
    Window,
}

/// A function or procedure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineInfo {
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: RoutineKind,
    /// Argument list as the engine prints it, without parentheses.
    pub arguments: String,
    /// Return type, for functions.
    pub returns: Option<String>,
    /// Implementation language.
    pub language: Option<String>,
    /// What tells overloads apart when asking for the source: the argument
    /// type list on PostgreSQL, empty on MySQL (no overloading).
    pub identity_arguments: String,
    /// Comment.
    pub comment: Option<String>,
}

/// A sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceInfo {
    /// Name.
    pub name: String,
    /// Value type.
    pub data_type: Option<String>,
    /// Start, increment, bounds and last value as text (they may exceed i64
    /// on some engines and are only displayed).
    pub start: Option<String>,
    /// Increment.
    pub increment: Option<String>,
    /// Minimum.
    pub min: Option<String>,
    /// Maximum.
    pub max: Option<String>,
    /// Last value handed out, when readable.
    pub last_value: Option<String>,
    /// Whether the sequence wraps around.
    pub cycles: bool,
    /// Table column that owns the sequence (`table.column`).
    pub owned_by: Option<String>,
}

/// The shape of a user-defined type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeShape {
    /// Enumeration, with its labels in order.
    Enum(Vec<String>),
    /// Composite type, with `(attribute, type)` pairs.
    Composite(Vec<(String, String)>),
    /// Domain over a base type, with its check constraints.
    Domain {
        /// Underlying type.
        base: String,
        /// `CHECK` definitions.
        checks: Vec<String>,
    },
    /// Range type over a subtype.
    Range(String),
    /// Anything else.
    Other,
}

/// A user-defined type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeInfo {
    /// Name.
    pub name: String,
    /// Shape.
    pub shape: TypeShape,
    /// Comment.
    pub comment: Option<String>,
}

/// A trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerInfo {
    /// Name.
    pub name: String,
    /// Table the trigger is on.
    pub table: String,
    /// `BEFORE`, `AFTER` or `INSTEAD OF`.
    pub timing: String,
    /// Events, for example `INSERT OR UPDATE`.
    pub events: String,
    /// `ROW` or `STATEMENT`.
    pub level: String,
    /// Whether the trigger fires.
    pub enabled: bool,
    /// Function called (PostgreSQL) or the statement body (MySQL).
    pub action: String,
}

/// A scheduled event (MySQL, MariaDB).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventInfo {
    /// Name.
    pub name: String,
    /// `ENABLED`, `DISABLED`, ...
    pub status: String,
    /// Schedule in words (`EVERY 1 DAY`, `AT 2030-01-01 03:00:00`).
    pub schedule: String,
    /// Comment.
    pub comment: Option<String>,
}

/// An extension (PostgreSQL).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtensionInfo {
    /// Name.
    pub name: String,
    /// Installed version, `None` when only available.
    pub installed_version: Option<String>,
    /// Version `CREATE EXTENSION` would install.
    pub default_version: Option<String>,
    /// Schema holding the extension's objects, when installed.
    pub schema: Option<String>,
    /// Description: the comment of its control file.
    pub comment: Option<String>,
    /// Every version the server has files for, oldest first.
    pub versions: Vec<String>,
    /// The versions the installed one can be updated to (the server's
    /// update paths from it); empty when not installed.
    pub update_targets: Vec<String>,
    /// The extensions it requires (of the installed version, else of the
    /// default one).
    pub requires: Vec<String>,
    /// Whether its objects can be moved to another schema after install.
    pub relocatable: bool,
    /// The schema its control file fixes, when it fixes one: it is
    /// installed there and nowhere else.
    pub fixed_schema: Option<String>,
    /// Whether only a superuser may install it, unless [`Self::trusted`].
    pub superuser: bool,
    /// Whether a user with `CREATE` on the database may install it although
    /// it asks for a superuser (PostgreSQL 13 and later; `false` before).
    pub trusted: bool,
}

/// Where an extension stands in a database (K27).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtensionState {
    Installed,
    /// Installed, and the server has a path to its default version.
    UpdateAvailable,
    Available,
}

impl ExtensionInfo {
    pub fn state(&self) -> ExtensionState {
        match (&self.installed_version, &self.default_version) {
            (None, _) => ExtensionState::Available,
            (Some(installed), Some(default))
                if installed != default && self.update_targets.contains(default) =>
            {
                ExtensionState::UpdateAvailable
            }
            (Some(_), _) => ExtensionState::Installed,
        }
    }

    /// Whether installing it takes a superuser.
    pub fn needs_superuser(&self) -> bool {
        self.superuser && !self.trusted
    }
}

/// Orders extension versions as numbers where they are (`1.10` after `1.9`),
/// as text elsewhere.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &str| -> Vec<(u64, String)> {
        v.split(['.', '-'])
            .map(|part| (part.parse().unwrap_or(u64::MAX), part.to_string()))
            .collect()
    };
    parts(a).cmp(&parts(b))
}

/// Everything a schema contains, for the navigator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchemaObjects {
    /// Tables, views and materialized views.
    pub relations: Vec<RelationInfo>,
    /// Functions and procedures.
    pub routines: Vec<RoutineInfo>,
    /// Sequences.
    pub sequences: Vec<SequenceInfo>,
    /// User-defined types.
    pub types: Vec<TypeInfo>,
    /// Triggers of the schema's tables.
    pub triggers: Vec<TriggerInfo>,
    /// Scheduled events.
    pub events: Vec<EventInfo>,
    /// Synonyms: other names of objects (SQL Server, K88).
    pub synonyms: Vec<SynonymInfo>,
    /// Packages: routines grouped under one name (Oracle, K89).
    pub packages: Vec<PackageInfo>,
    /// Objects the server keeps but cannot use until they compile again
    /// (Oracle's `INVALID`, K89).
    pub invalid: Vec<InvalidObject>,
}

/// A package (Oracle's `CREATE PACKAGE`): a specification naming routines,
/// usually with a body that implements them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    /// Name.
    pub name: String,
    /// Whether it has a body.
    pub has_body: bool,
    /// The routines its specification declares, overloads included.
    pub members: Vec<RoutineInfo>,
}

/// An object that does not compile as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidObject {
    /// Its kind as the server names it (`VIEW`, `PACKAGE BODY`, …).
    pub kind: String,
    /// Its name, in the schema listed.
    pub name: String,
}

/// A synonym: a name that stands for another object (SQL Server's `CREATE
/// SYNONYM`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynonymInfo {
    /// Name.
    pub name: String,
    /// The object it stands for, as the server keeps it (`[shop].[customers]`,
    /// up to four parts).
    pub target: String,
}

/// How a column gets its value when none is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnGeneration {
    /// `GENERATED ALWAYS AS IDENTITY`.
    IdentityAlways,
    /// `GENERATED BY DEFAULT AS IDENTITY`.
    IdentityByDefault,
    /// `AUTO_INCREMENT`, or a PostgreSQL `serial` default.
    AutoIncrement,
    /// Computed and stored from this expression.
    Stored(String),
    /// Computed on read from this expression.
    Virtual(String),
    /// Set by the server at every write of its row, to tell versions apart
    /// (SQL Server's `rowversion`, K88): never written; an edit checks the
    /// row still has the version it was read with (see
    /// [`TableStructure::edit_key`]).
    RowVersion,
}

/// A column of a table or view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    /// Name.
    pub name: String,
    /// Full type as the engine prints it (`numeric(10,2)`, `varchar(190)`,
    /// `bigint unsigned`).
    pub data_type: String,
    /// Family of the type.
    pub kind: TypeKind,
    /// Whether NULL is allowed.
    pub nullable: bool,
    /// Default expression, as SQL.
    pub default: Option<String>,
    /// Identity / auto-increment / generated column.
    pub generation: Option<ColumnGeneration>,
    /// What the column is set to when its row is updated (MySQL and MariaDB
    /// `ON UPDATE CURRENT_TIMESTAMP`), as SQL; always `None` on PostgreSQL.
    pub on_update: Option<String>,
    /// Left out of `SELECT *` (MySQL 8.0.23+ and MariaDB 10.3.3+
    /// `INVISIBLE`); always `false` on PostgreSQL.
    pub invisible: bool,
    /// Position in the primary key (1-based), when part of it.
    pub primary_key_position: Option<u32>,
    /// Comment.
    pub comment: Option<String>,
    /// Collation, when not the default.
    pub collation: Option<String>,
    /// Labels, for enum (and MySQL set) columns.
    pub enum_values: Vec<String>,
}

/// An index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    /// Name.
    pub name: String,
    /// Indexed columns or expressions, in order.
    pub columns: Vec<String>,
    /// Unique index.
    pub unique: bool,
    /// Backs the primary key.
    pub primary: bool,
    /// Backs a primary key, unique or exclusion constraint and goes with it:
    /// it is dropped by dropping the constraint. MySQL's unique keys are
    /// plain indexes (listed as constraints too) and are not marked.
    pub backs_constraint: bool,
    /// Access method (`btree`, `gin`, `FULLTEXT`, ...).
    pub method: String,
    /// Partial-index predicate.
    pub predicate: Option<String>,
    /// Full `CREATE INDEX` statement, when the engine can print it.
    pub definition: Option<String>,
}

/// The kind of a table constraint other than a foreign key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConstraintKind {
    /// Primary key.
    PrimaryKey,
    /// Unique constraint.
    Unique,
    /// Check constraint.
    Check,
    /// Exclusion constraint (PostgreSQL).
    Exclusion,
}

/// A primary key, unique, check or exclusion constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintInfo {
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: ConstraintKind,
    /// Constrained columns, in order (empty for expression checks).
    pub columns: Vec<String>,
    /// Definition as SQL (`CHECK ((price >= 0))`, `UNIQUE (email)`).
    pub definition: String,
}

/// A foreign key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyInfo {
    /// Constraint name.
    pub name: String,
    /// Table holding the referencing columns.
    pub table: TableRef,
    /// Referencing columns, in order.
    pub columns: Vec<String>,
    /// Referenced table.
    pub referenced_table: TableRef,
    /// Referenced columns, matching `columns` by position.
    pub referenced_columns: Vec<String>,
    /// `ON UPDATE` action (`NO ACTION`, `CASCADE`, ...).
    pub on_update: String,
    /// `ON DELETE` action.
    pub on_delete: String,
}

/// The full structure of one table or view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableStructure {
    /// Columns, in table order.
    pub columns: Vec<ColumnInfo>,
    /// Indexes.
    pub indexes: Vec<IndexInfo>,
    /// Primary key, unique, check and exclusion constraints.
    pub constraints: Vec<ConstraintInfo>,
    /// Foreign keys from this table to others.
    pub foreign_keys: Vec<ForeignKeyInfo>,
    /// Foreign keys from other tables to this one.
    pub referenced_by: Vec<ForeignKeyInfo>,
    /// Triggers on the table.
    pub triggers: Vec<TriggerInfo>,
    /// Table comment.
    pub comment: Option<String>,
}

impl TableStructure {
    /// The columns that identify a row for editing: the primary key, or
    /// failing that the first unique index whose columns are all NOT NULL.
    /// `None` means rows cannot be addressed and the table is read-only in
    /// the data view.
    pub fn row_identity(&self) -> Option<Vec<String>> {
        let mut primary: Vec<(u32, &str)> = self
            .columns
            .iter()
            .filter_map(|c| c.primary_key_position.map(|p| (p, c.name.as_str())))
            .collect();
        if !primary.is_empty() {
            primary.sort_unstable();
            return Some(
                primary
                    .into_iter()
                    .map(|(_, name)| name.to_string())
                    .collect(),
            );
        }
        let not_null = |name: &String| self.columns.iter().any(|c| &c.name == name && !c.nullable);
        self.indexes
            .iter()
            .filter(|index| index.unique && index.predicate.is_none() && !index.columns.is_empty())
            .find(|index| index.columns.iter().all(not_null))
            .map(|index| index.columns.clone())
    }

    /// [`Self::row_identity`] and, when there is one, the
    /// [`ColumnGeneration::RowVersion`] column after it: what an edit's
    /// `WHERE` matches, so that a row changed since it was read is changed
    /// by no statement and the apply says so. `None` as `row_identity`.
    pub fn edit_key(&self) -> Option<Vec<String>> {
        let mut key = self.row_identity()?;
        key.extend(
            (self.columns.iter())
                .filter(|c| c.generation == Some(ColumnGeneration::RowVersion))
                .map(|c| c.name.clone()),
        );
        Some(key)
    }
}

/// A database object the navigator can act on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ObjectRef {
    /// Table, view or materialized view.
    Relation(TableRef, RelationKind),
    /// Function or procedure; `identity_arguments` picks the overload.
    Routine {
        /// Schema.
        schema: String,
        /// Name.
        name: String,
        /// Kind.
        kind: RoutineKind,
        /// Argument types that identify the overload (PostgreSQL).
        identity_arguments: String,
    },
    /// Sequence.
    Sequence(TableRef),
    /// User-defined type.
    Type(TableRef),
    /// Trigger on a table.
    Trigger {
        /// Table the trigger is on.
        table: TableRef,
        /// Trigger name.
        name: String,
    },
    /// Scheduled event.
    Event(TableRef),
    /// Index on a table.
    Index {
        /// Table the index is on.
        table: TableRef,
        /// Index name.
        name: String,
    },
    /// Schema.
    Schema(String),
    /// Database.
    Database(String),
}

impl ObjectRef {
    /// The object's own name, without its schema or table.
    pub fn name(&self) -> &str {
        match self {
            ObjectRef::Relation(table, _)
            | ObjectRef::Sequence(table)
            | ObjectRef::Type(table)
            | ObjectRef::Event(table) => &table.name,
            ObjectRef::Routine { name, .. }
            | ObjectRef::Trigger { name, .. }
            | ObjectRef::Index { name, .. }
            | ObjectRef::Schema(name)
            | ObjectRef::Database(name) => name,
        }
    }
}

/// What the navigator drops, renames or empties, for
/// [`crate::Session::dependents`] (C11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// `DROP`, with `CASCADE` or not, of an object.
    Drop { object: ObjectRef, cascade: bool },
    /// `DROP EXTENSION`, with `CASCADE` or not (extensions are not
    /// [`ObjectRef`]s).
    DropExtension { name: String, cascade: bool },
    /// `TRUNCATE … CASCADE` of a table.
    TruncateCascade(TableRef),
    /// A rename of an object.
    Rename(ObjectRef),
}

/// What happens to a [`Dependent`] when the change runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tie {
    /// Dropped with it (`DROP … CASCADE`).
    Dropped,
    /// Emptied with it (`TRUNCATE … CASCADE`).
    Emptied,
    /// The server refuses the change while it exists.
    Blocks,
    /// Stays, but stops working.
    Breaks,
    /// Its source text names the object: found by a text search, not
    /// parsed, so it may or may not break.
    Mentions,
}

/// An object a change reaches besides its own target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependent {
    /// What it is, in words: "view", "foreign key", "column", "function"…
    pub kind: String,
    /// Its name, qualified: "shop.order_totals", "orders_customer_id_fkey
    /// on shop.orders".
    pub name: String,
    pub tie: Tie,
}

/// A `LIKE` pattern matching any text that contains `name`, with `!` as
/// its escape character (`… LIKE <pattern> ESCAPE '!'`): the same on both
/// engines whatever they do with backslashes. Quote it as a string.
pub fn like_containing(name: &str) -> String {
    let mut pattern = String::from("%");
    for c in name.chars() {
        if matches!(c, '!' | '%' | '_') {
            pattern.push('!');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// Whether `source` names `name` as a word, ignoring case: an occurrence
/// that no letter, digit, `_` or `$` touches on either side (`order` is in
/// `"order" o`, not in `orders`). A text search: comments and strings count
/// too.
pub fn mentions(source: &str, name: &str) -> bool {
    let (source, name) = (source.to_lowercase(), name.to_lowercase());
    if name.is_empty() {
        return false;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    source.match_indices(&name).any(|(at, _)| {
        let before = source[..at].chars().next_back();
        let after = source[at + name.len()..].chars().next();
        !before.is_some_and(word) && !after.is_some_and(word)
    })
}

/// Version and identity of the connected server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    /// Full version string as the server reports it.
    pub version: String,
    /// `(major, minor, patch)`.
    pub version_number: (u32, u32, u32),
}

impl ServerInfo {
    /// The server as people name it (K22): `PostgreSQL 9.2.23` for
    /// PostgreSQL's banner without its build (`PostgreSQL 9.2.23 on …`,
    /// `PostgreSQL 17.2 (Debian …) on …`, K84), another banner that names
    /// its product as it is; `MySQL 5.1.73` or `MariaDB 11.8.9` for a
    /// version string that names no product first (`5.1.73`,
    /// `11.8.9-MariaDB-ubu2404`); `MySQL 8.0` for one that gives no patch
    /// number (`8.0.mysql_aurora.3.05.2`).
    pub fn named(&self, engine: crate::config::Engine) -> String {
        if let Some(rest) = self.version.strip_prefix("PostgreSQL ")
            && let Some(release) = rest.split([' ', ',']).next().filter(|r| !r.is_empty())
        {
            return format!("PostgreSQL {release}");
        }
        if !self.version.starts_with(|c: char| c.is_ascii_digit()) {
            return self.version.clone();
        }
        let lead = self
            .version
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        if lead.split('.').count() < 3 {
            return format!("{} {lead}", engine.label());
        }
        let (major, minor, patch) = self.version_number;
        format!("{} {major}.{minor}.{patch}", engine.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// K27: an update is offered only where the server has a path to the
    /// default version; versions sort as numbers; a trusted extension needs
    /// no superuser.
    #[test]
    fn extension_states_versions_and_who_may_install() {
        let extension = |installed: Option<&str>, targets: &[&str]| ExtensionInfo {
            name: "citext".into(),
            installed_version: installed.map(str::to_string),
            default_version: Some("1.6".into()),
            update_targets: targets.iter().map(|t| t.to_string()).collect(),
            ..ExtensionInfo::default()
        };
        assert_eq!(extension(None, &[]).state(), ExtensionState::Available);
        assert_eq!(
            extension(Some("1.6"), &[]).state(),
            ExtensionState::Installed
        );
        assert_eq!(
            extension(Some("1.4"), &["1.5", "1.6"]).state(),
            ExtensionState::UpdateAvailable
        );
        // A different version with no way to the default one.
        assert_eq!(
            extension(Some("1.4"), &["1.5"]).state(),
            ExtensionState::Installed
        );

        let mut versions = vec!["1.10", "1.9", "1.5", "1.12", "unpackaged"];
        versions.sort_by(|a, b| compare_versions(a, b));
        assert_eq!(versions, ["1.5", "1.9", "1.10", "1.12", "unpackaged"]);

        let mut earth = ExtensionInfo {
            superuser: true,
            ..ExtensionInfo::default()
        };
        assert!(earth.needs_superuser());
        earth.trusted = true;
        assert!(!earth.needs_superuser());
    }

    #[test]
    fn servers_are_named_with_their_product() {
        use crate::config::Engine;
        let server = |version: &str, number| ServerInfo {
            version: version.into(),
            version_number: number,
        };
        assert_eq!(
            server("5.1.73", (5, 1, 73)).named(Engine::MySql),
            "MySQL 5.1.73"
        );
        assert_eq!(
            server("5.5.5-10.6.4-MariaDB-log", (10, 6, 4)).named(Engine::MariaDb),
            "MariaDB 10.6.4"
        );
        assert_eq!(
            server("8.0.mysql_aurora.3.05.2", (8, 0, 0)).named(Engine::MySql),
            "MySQL 8.0"
        );
        // K84: PostgreSQL's banner without its build, whatever the release.
        for (banner, named) in [
            (
                "PostgreSQL 17.2 on aarch64-unknown-linux-gnu",
                "PostgreSQL 17.2",
            ),
            (
                "PostgreSQL 12.22 (Debian 12.22-1.pgdg120+1) on aarch64-unknown-linux-gnu, \
                 compiled by gcc (Debian 12.2.0-14) 12.2.0, 64-bit",
                "PostgreSQL 12.22",
            ),
            (
                "PostgreSQL 9.2.23 on x86_64-unknown-linux-gnu, compiled by gcc 4.9.2, 64-bit",
                "PostgreSQL 9.2.23",
            ),
            (
                "PostgreSQL 14.1, compiled by Visual C++ build 1914, 64-bit",
                "PostgreSQL 14.1",
            ),
        ] {
            assert_eq!(server(banner, (0, 0, 0)).named(Engine::Postgres), named);
        }
        // Another product's banner is its own name.
        let other = "CockroachDB CCL v23.1.11 (aarch64-apple-darwin21.2, built 2023/09/27)";
        assert_eq!(server(other, (13, 0, 0)).named(Engine::Postgres), other);
    }

    fn column(name: &str, nullable: bool, pk: Option<u32>) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: "int".into(),
            kind: TypeKind::Integer,
            nullable,
            default: None,
            generation: None,
            on_update: None,
            invisible: false,
            primary_key_position: pk,
            comment: None,
            collation: None,
            enum_values: Vec::new(),
        }
    }

    fn unique(name: &str, columns: &[&str], predicate: Option<&str>) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique: true,
            primary: false,
            backs_constraint: false,
            method: "btree".into(),
            predicate: predicate.map(Into::into),
            definition: None,
        }
    }

    #[test]
    fn row_identity_prefers_the_primary_key_in_key_order() {
        let structure = TableStructure {
            columns: vec![
                column("line_no", false, Some(2)),
                column("order_id", false, Some(1)),
                column("email", false, None),
            ],
            indexes: vec![unique("u", &["email"], None)],
            ..TableStructure::default()
        };
        assert_eq!(
            structure.row_identity(),
            Some(vec!["order_id".to_string(), "line_no".to_string()])
        );
    }

    #[test]
    fn row_identity_falls_back_to_a_not_null_unique_index() {
        let structure = TableStructure {
            columns: vec![
                column("a", true, None),
                column("b", false, None),
                column("c", false, None),
            ],
            indexes: vec![
                // Nullable column: two rows may both hold NULL, so not an identity.
                unique("u_nullable", &["a"], None),
                // Partial index: does not cover every row.
                unique("u_partial", &["b"], Some("c > 0")),
                unique("u_ok", &["b", "c"], None),
            ],
            ..TableStructure::default()
        };
        assert_eq!(
            structure.row_identity(),
            Some(vec!["b".to_string(), "c".to_string()])
        );
    }

    /// C11: the rename's text search finds a name as a word, in any case,
    /// quoted or qualified, and not inside a longer name.
    #[test]
    fn a_name_is_mentioned_as_a_word() {
        assert!(mentions("SELECT * FROM shop.Orders o", "orders"));
        assert!(mentions("select * from `kerno`.`orders`", "orders"));
        assert!(mentions("FROM \"orders\"", "orders"));
        assert!(mentions("orders", "orders"));
        assert!(!mentions("SELECT * FROM shop.orders_archive", "orders"));
        assert!(!mentions("SELECT * FROM preorders", "orders"));
        assert!(!mentions("SELECT $orders", "orders"));
        assert!(!mentions("anything", ""));
        // A second occurrence that is a word, after one that is not.
        assert!(mentions("orders_x, orders", "orders"));
    }

    #[test]
    fn like_patterns_escape_their_wildcards() {
        assert_eq!(like_containing("order_totals"), "%order!_totals%");
        assert_eq!(like_containing("a%b!c"), "%a!%b!!c%");
    }

    /// K88: a row version is checked by every edit, after the key; it is no
    /// key itself.
    #[test]
    fn an_edit_also_matches_the_row_version() {
        let mut version = column("rv", false, None);
        version.generation = Some(ColumnGeneration::RowVersion);
        let mut structure = TableStructure {
            columns: vec![column("id", false, Some(1)), version],
            ..TableStructure::default()
        };
        assert_eq!(structure.row_identity(), Some(vec!["id".to_string()]));
        assert_eq!(
            structure.edit_key(),
            Some(vec!["id".to_string(), "rv".to_string()])
        );
        structure.columns[0].primary_key_position = None;
        assert_eq!(structure.edit_key(), None);
    }

    #[test]
    fn no_key_means_no_row_identity() {
        let structure = TableStructure {
            columns: vec![column("a", true, None)],
            indexes: vec![unique("u_nullable", &["a"], None)],
            ..TableStructure::default()
        };
        assert_eq!(structure.row_identity(), None);
    }
}
