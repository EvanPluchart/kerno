//! What differs between engines in the SQL Kerno writes.

use crate::config::Engine;
use crate::error::{Error, Result};
use crate::maintenance::{Maintenance, MaintenanceSql};
use crate::plan::Plan;
use crate::result::TypeKind;
use crate::schema::{ColumnGeneration, ColumnInfo, ObjectRef, RelationKind, RoutineKind, TableRef};
use crate::sql::LexRules;
use crate::sql::edits::CellValue;
use crate::sql::params::is_number;
use crate::table_draft::{
    AutoIncrement, ColumnDraft, ForeignKeyDraft, TableChange, TableDraft, present,
};

/// How a new database is made (DBeaver's create-database dialogs:
/// `PostgreDatabaseManager`, `MySQLDatabaseManager`); `None` keeps the
/// server's default. Which fields an engine takes is in
/// [`Dialect::database_options_sql`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatabaseOptions {
    /// PostgreSQL: the role that owns it.
    pub owner: Option<String>,
    /// PostgreSQL: the database it is copied from.
    pub template: Option<String>,
    /// PostgreSQL `ENCODING`; MySQL and MariaDB `CHARACTER SET`.
    pub encoding: Option<String>,
    /// PostgreSQL `LC_COLLATE`; MySQL and MariaDB `COLLATE`.
    pub collation: Option<String>,
    /// PostgreSQL `LC_CTYPE`.
    pub ctype: Option<String>,
    /// PostgreSQL: where its files go.
    pub tablespace: Option<String>,
}

impl DatabaseOptions {
    /// The names of the options, as [`Dialect::database_options_sql`]
    /// lists them; `ctype` takes its values from `collation`.
    pub const FIELDS: [&'static str; 5] =
        ["owner", "template", "encoding", "collation", "tablespace"];
}

/// What [`Dialect::write_rights_sql`] answers when the login holds none of
/// the rights Kerno knows to write.
pub const NO_WRITE_RIGHTS: &str = "none";

/// The SQL dialect of an engine. Pure functions: no I/O.
pub trait Dialect: Send + Sync {
    /// Engine this dialect belongs to.
    fn engine(&self) -> Engine;

    /// Whether databases contain schemas (PostgreSQL) or tables directly (MySQL).
    fn has_schemas(&self) -> bool;

    /// Lexical rules of the engine.
    fn lex_rules(&self) -> LexRules;

    /// Quotes an identifier, always, so reserved words and odd characters are safe.
    fn quote_ident(&self, ident: &str) -> String;

    /// A string literal holding `text`.
    fn quote_string(&self, text: &str) -> String;

    /// A literal for raw bytes.
    fn quote_bytes(&self, bytes: &[u8]) -> String;

    /// `schema.name`, quoted.
    fn table_name(&self, table: &TableRef) -> String {
        format!(
            "{}.{}",
            self.quote_ident(&table.schema),
            self.quote_ident(&table.name)
        )
    }

    /// The column type for values of `kind`, when a table is created to
    /// hold imported data. Kinds without a natural type are text.
    fn type_for(&self, kind: TypeKind) -> &'static str;

    /// The clause that limits a `SELECT` to `limit` rows starting at `offset`.
    fn limit_offset(&self, limit: u64, offset: u64) -> String {
        if offset == 0 {
            format!("LIMIT {limit}")
        } else {
            format!("LIMIT {limit} OFFSET {offset}")
        }
    }

    /// `select` limited to `limit` rows starting at `offset`. `select` ends
    /// with what goes before the clause (a space, a line end), and `ordered`
    /// says whether it has an `ORDER BY` of its own. The default appends
    /// [`Dialect::limit_offset`]; SQL Server's `OFFSET … FETCH` needs an
    /// `ORDER BY`, so it writes one when there is none.
    fn paged(&self, select: &str, ordered: bool, limit: u64, offset: u64) -> String {
        let _ = ordered;
        format!("{select}{}", self.limit_offset(limit, offset))
    }

    /// Whether a derived table may have two columns of one name (the outer
    /// query names neither): PostgreSQL's may; MySQL and MariaDB refuse it
    /// (error 1060), SQL Server too (8156). The default refuses.
    fn derived_table_takes_duplicate_names(&self) -> bool {
        false
    }

    /// Whether a statement's own `ORDER BY` without a limit still orders a
    /// derived table made of it: PostgreSQL keeps it; MySQL and MariaDB drop
    /// it. The default drops it (SQL Server refuses it outright, error 1033).
    fn derived_table_keeps_order(&self) -> bool {
        false
    }

    /// Wraps `sql` so the server returns its plan as JSON. With `analyze`
    /// the statement is executed and actual timings are included.
    fn explain(&self, sql: &str, analyze: bool) -> String;

    /// Reads what the statement written by [`Dialect::explain`] returned:
    /// `output` is the text of its single cell, `analyze` the flag it was
    /// asked with. An error means the output has a shape this dialect does
    /// not know; the raw text is then all there is to show.
    fn parse_plan(&self, output: &str, analyze: bool) -> Result<Plan> {
        let _ = (output, analyze);
        Err(Error::Unsupported("reading query plans".into()))
    }

    /// Why the server cannot give the plan [`Dialect::explain`] asks for
    /// (too old a release), in words for the user; `None` when it can.
    fn explain_unavailable(&self, analyze: bool) -> Option<String> {
        let _ = analyze;
        None
    }

    /// Why this server cannot import a remote schema (`IMPORT FOREIGN
    /// SCHEMA`), in words naming the release it needs; `None` when it can
    /// (K84: PostgreSQL before 9.5).
    fn import_foreign_schema_unavailable(&self) -> Option<String> {
        None
    }

    /// The statement that makes every later transaction of a session
    /// read-only. A read-only connection runs it again after its bootstrap
    /// statements, so nothing run at connect can leave the session writable.
    /// `None` when the server has no read-only sessions (MySQL before
    /// 5.6.5): Kerno's own refusal of writes is then all there is.
    fn read_only_session_sql(&self) -> Option<&'static str> {
        Some("SET SESSION TRANSACTION READ ONLY")
    }

    /// For a server without read-only sessions: a query whose one cell is
    /// [`NO_WRITE_RIGHTS`] when the login holds none of the rights Kerno
    /// knows to write, and otherwise says which one it holds ("is a member
    /// of db_owner", "has …", "may …"). A careful connection runs it on each
    /// session's database and warns when the login can write (D-158, D-160).
    /// Anything else (no row, NULL, another text, an error) proves nothing.
    /// "None" never proves the login cannot write either.
    fn write_rights_sql(&self) -> Option<&'static str> {
        None
    }

    /// The call of the procedure `routine` with `values` (already written:
    /// `:a, NULL`), as [`crate::sql::generate::call_routine`] writes it.
    fn procedure_call_sql(&self, routine: &str, values: &str) -> String {
        format!("CALL {routine}({values});\n")
    }

    /// The call of the function `routine`, which returns `returns` (as
    /// [`crate::schema::RoutineInfo::returns`] says): as a table where
    /// functions may return rows (PostgreSQL), as a value otherwise. MySQL's
    /// (no schemas) is written by [`crate::sql::generate::call_routine`]
    /// itself.
    fn function_call_sql(&self, routine: &str, values: &str, returns: Option<&str>) -> String {
        let _ = returns;
        format!("SELECT * FROM {routine}({values});\n")
    }

    /// The statement a "Create …" entry of the tree opens for this engine,
    /// when it has its own: `what` is `function`, `procedure` or `trigger`,
    /// `name` the new object's (with its schema), `on` the trigger's table.
    /// `None`: the app's PostgreSQL or MySQL template.
    fn create_template_sql(&self, what: &str, name: &str, on: &str) -> Option<String> {
        let _ = (what, name, on);
        None
    }

    /// The statement that makes `schema` the session's own, for an engine
    /// with schemas: PostgreSQL's `search_path`. `None` where the session
    /// has no such setting (T-SQL: the default schema is the user's).
    fn schema_path_sql(&self, schema: &str) -> Option<String> {
        Some(format!("SET search_path TO {}", self.quote_ident(schema)))
    }

    /// The statement a query tab, its export and a connection's default
    /// schema run to work in `schema`: PostgreSQL's `search_path` with
    /// `public` after it; `None` where [`Dialect::schema_path_sql`] is.
    /// Oracle's is its `CURRENT_SCHEMA` (D-163: PostgreSQL's was sent to it).
    fn working_schema_sql(&self, schema: &str) -> Option<String> {
        self.schema_path_sql(schema)
            .map(|_| format!("SET search_path TO {}, public", self.quote_ident(schema)))
    }

    /// Whether the engine has materialized views (SQL Server's indexed
    /// views are views): the tree shows their folder.
    fn has_materialized_views(&self) -> bool {
        true
    }

    /// Whether the engine has synonyms (SQL Server): the tree shows their
    /// folder ([`crate::schema::SchemaObjects::synonyms`]).
    fn has_synonyms(&self) -> bool {
        false
    }

    /// Whether a drop can take what depends on the object along
    /// (`CASCADE`): T-SQL has no such clause.
    fn drops_with_cascade(&self) -> bool {
        true
    }

    /// The drop of `object` with what depends on it: PostgreSQL's
    /// [`Dialect::drop_sql`] then ` CASCADE`, by default. Oracle writes its
    /// own words (`CASCADE CONSTRAINTS`, D-163) and refuses the kinds it
    /// drops nothing along with.
    fn drop_cascade_sql(&self, object: &ObjectRef) -> Result<String> {
        self.drop_sql(object).map(|sql| sql + " CASCADE")
    }

    /// What a drop of `object` does that "removed for good" would not say
    /// (Oracle's recycle bin, D-163); `None` by default.
    fn drop_note(&self, object: &ObjectRef) -> Option<&'static str> {
        let _ = object;
        None
    }

    /// Whether the estimated plan ([`Dialect::explain`] without `analyze`)
    /// runs no code at all, whatever the statement calls: then it is a read
    /// with nothing to confirm (D-158). False by default: PostgreSQL's
    /// planner runs an `IMMUTABLE` function it folds and MariaDB's `EXPLAIN`
    /// runs the stored functions of a `WHERE` or a derived table (D-160),
    /// so their plans are classed and confirmed as the text sent.
    fn estimated_plan_runs_nothing(&self) -> bool {
        false
    }

    /// What the server says on the side that the driver does not pass on,
    /// in words for the messages panel; `None` when every message shows.
    fn unshown_messages(&self) -> Option<&'static str> {
        None
    }

    /// `expr` as text, for matching a pattern against a column of any
    /// type. The default is the standard cast to a character string of no
    /// given length.
    fn cast_to_text(&self, expr: &str) -> String {
        format!("CAST({expr} AS CHAR)")
    }

    /// A literal holding `value`, to store in `column` or compare with it.
    ///
    /// Text is written as a string literal and left to the server to
    /// convert to the column's type, except that plain numbers for numeric
    /// columns and the usual spellings of booleans are written bare.
    /// Dialects override this for types whose literal needs another form.
    fn literal(&self, value: &CellValue, column: &ColumnInfo) -> String {
        default_literal(self, value, column)
    }

    /// Why `value` cannot be written to `column` or matched against it, in
    /// words, when the driver's text of a cell is not the value itself (SQL
    /// Server's `≈` money past what a float holds, K88); `None` when it can.
    /// Pending edits refuse such a value before anything runs.
    fn unwritable(&self, value: &CellValue, column: &ColumnInfo) -> Option<String> {
        let _ = (value, column);
        None
    }

    /// Why no value of a column of type `type_name` can be written back or
    /// compared as text, in words; `None` when they can (the default). SQL
    /// Server's `sql_variant` keeps each value's own base type, which a
    /// literal would change to `nvarchar` (D-170): edits, pastes, filters on
    /// a value, CSV imports and generated statements refuse such a value
    /// ([`crate::sql::edits::kept_type`]). NULL has no base type: it is
    /// written as usual.
    fn opaque_values(&self, type_name: &str) -> Option<&'static str> {
        let _ = type_name;
        None
    }

    /// The expression the table view selects `column` with, `AS` its own
    /// name, when the driver would not read the column exactly as it is
    /// (SQL Server's `money`, which tiberius gives as a float); `None` for
    /// the column itself. The default reads every column as it is.
    fn select_column(&self, column: &ColumnInfo) -> Option<String> {
        let _ = column;
        None
    }

    /// An `INSERT` that gives every column its default.
    fn insert_defaults(&self, table: &TableRef) -> String {
        format!("INSERT INTO {} DEFAULT VALUES", self.table_name(table))
    }

    /// [`Dialect::insert_defaults`] for a table of `columns`: an engine
    /// without `DEFAULT VALUES` names a column (Oracle, K89). The default
    /// needs none.
    fn insert_defaults_for(&self, table: &TableRef, columns: &[ColumnInfo]) -> String {
        let _ = columns;
        self.insert_defaults(table)
    }

    /// The columns an edit finds a row of a table without a primary or
    /// unique key by (see [`crate::sql::edits::edit_identity`]): the row
    /// locator ([`Dialect::row_locator`]) and what else the edit compares,
    /// or `None` where such rows cannot be addressed (the default: the table
    /// is read-only in the data view).
    fn keyless_identity(&self, structure: &crate::schema::TableStructure) -> Option<Vec<String>> {
        let _ = structure;
        None
    }

    /// The statement that renames `object` to `new_name`, in the schema it
    /// is in. `Unsupported` when the engine cannot rename that kind of
    /// object. The default is the standard `ALTER <kind> <name> RENAME TO`.
    fn rename_sql(&self, object: &ObjectRef, new_name: &str) -> Result<String> {
        default_rename_sql(self, object, new_name)
    }

    /// The statement that drops `object`, and only it: no `CASCADE` and no
    /// `IF EXISTS`, so the server says what depends on it or that it is
    /// gone. `Unsupported` when the engine has no such kind of object.
    fn drop_sql(&self, object: &ObjectRef) -> Result<String> {
        default_drop_sql(self, object)
    }

    /// The statement that reads the server's estimate of the number of
    /// rows of `table`, without counting them: one row, one integer cell,
    /// or no row when the table is not found. PostgreSQL gives -1 for a
    /// table never analysed: count it exactly then.
    fn estimated_rows_sql(&self, table: &TableRef) -> String;

    /// The statement [`crate::Session::cancel_session`] runs for the session
    /// `id` (column 0 of [`crate::AdminView::Sessions`]): what the client
    /// shows before running it. `Config` when `id` is not a session id.
    fn cancel_session_sql(&self, id: &str) -> Result<String> {
        let _ = id;
        Err(Error::Unsupported("signalling other sessions".into()))
    }

    /// The statement [`crate::Session::terminate_session`] runs for the
    /// session `id`, as [`Dialect::cancel_session_sql`].
    fn terminate_session_sql(&self, id: &str) -> Result<String> {
        let _ = id;
        Err(Error::Unsupported("signalling other sessions".into()))
    }

    /// The statement of the maintenance `tool` for `target`. `Unsupported`
    /// when the engine has no such tool for that kind of object. A tool on
    /// [`ObjectRef::Database`] acts on the database the session is
    /// connected to: run it on a session opened on that database.
    fn maintenance_sql(&self, tool: &Maintenance, target: &ObjectRef) -> Result<MaintenanceSql> {
        let _ = (tool, target);
        Err(Error::Unsupported("maintenance tools".into()))
    }

    /// The tools [`Dialect::maintenance_sql`] writes for `target`, at their
    /// default options, in menu order.
    fn maintenance_tools(&self, target: &ObjectRef) -> Vec<Maintenance> {
        Maintenance::all()
            .into_iter()
            .filter(|tool| self.maintenance_sql(tool, target).is_ok())
            .collect()
    }

    /// The statement that removes every row of `table`.
    fn truncate_sql(&self, table: &TableRef) -> String {
        format!("TRUNCATE TABLE {}", self.table_name(table))
    }

    /// The statement that creates the schema `name` in the connected
    /// database. `Unsupported` on engines whose databases have no schemas.
    fn create_schema_sql(&self, name: &str) -> Result<String> {
        Ok(format!("CREATE SCHEMA {}", self.quote_ident(name)))
    }

    /// The statement that creates the database `name` with the server's
    /// defaults.
    fn create_database_sql(&self, name: &str) -> Result<String> {
        self.create_database_with_sql(name, &DatabaseOptions::default())
    }

    /// The statement that creates the database `name` with `options`.
    /// `Unsupported` for an option the engine does not have.
    fn create_database_with_sql(&self, name: &str, options: &DatabaseOptions) -> Result<String> {
        if *options != DatabaseOptions::default() {
            return Err(Error::Unsupported(
                "this engine takes no option when creating a database".into(),
            ));
        }
        Ok(format!("CREATE DATABASE {}", self.quote_ident(name)))
    }

    /// The query that lists what [`DatabaseOptions`] can hold on this
    /// server: rows of `(option, value, applies_to)` where `option` is one
    /// of [`DatabaseOptions::FIELDS`], and `applies_to` the encoding a
    /// collation belongs to (`NULL`: any). `None` when the engine has no
    /// option.
    fn database_options_sql(&self) -> Option<&'static str> {
        None
    }

    /// The query that describes a table or view for its Properties page:
    /// one row, one column per property, named for people (`Owner`,
    /// `Estimated rows`, …), `NULL` where the server does not know. No row
    /// when the object is not found; `None` when the engine has no such query.
    fn properties_sql(&self, _table: &TableRef, _kind: RelationKind) -> Option<String> {
        None
    }

    /// The query that describes a database for its Properties page, shaped
    /// as [`Dialect::properties_sql`]'s; `None` when the engine has none.
    fn database_properties_sql(&self, _database: &str) -> Option<String> {
        None
    }

    /// The same for a schema; `None` on engines without schemas.
    fn schema_properties_sql(&self, _schema: &str) -> Option<String> {
        None
    }

    /// The query that names the table a result's columns come from (see
    /// [`crate::editable::resolve`]): one row per column of the table, with
    /// its schema, its name, its kind as PostgreSQL's `relkind` letters it
    /// (`r`, `p`, `f`, `v`, `m`), the column's number and the column's
    /// name; no row when the table is not found. `None` when the engine
    /// does not describe where columns come from.
    fn origin_sql(&self, _source: &crate::editable::Source) -> Option<String> {
        None
    }

    /// The query that names the columns of the tables numbered `tables`
    /// (K59): one row per column, with the table's number, its schema, its
    /// name, the column's number and the column's name. `None` on engines
    /// whose results name their tables themselves.
    fn origin_names_sql(&self, _tables: &[u32]) -> Option<String> {
        None
    }

    /// The script that replaces `object` by the definition in `ddl`: what
    /// [`crate::Session::ddl`] printed for it, edited by the user. The
    /// script is run one statement at a time, as the editor splits it.
    /// `Unsupported` for objects whose source cannot be edited this way;
    /// the answer depends on the kind of object only, never on `ddl`.
    fn replace_source_sql(&self, object: &ObjectRef, ddl: &str) -> Result<String> {
        let _ = (object, ddl);
        Err(Error::Unsupported(
            "editing the source of this kind of object".into(),
        ))
    }

    /// The statement that installs the extension `name` in the connected
    /// database: in `schema` and at `version` when given (the server's
    /// current schema and default version otherwise), with the extensions
    /// it requires when `cascade`. `Unsupported` on engines without
    /// extensions.
    fn create_extension_sql(
        &self,
        name: &str,
        schema: Option<&str>,
        version: Option<&str>,
        cascade: bool,
    ) -> Result<String> {
        let _ = (name, schema, version, cascade);
        Err(Error::Unsupported("extensions".into()))
    }

    /// The statement that updates the installed extension `name` to
    /// `version`, or to its default version when `None`. `Unsupported` on
    /// engines without extensions.
    fn update_extension_sql(&self, name: &str, version: Option<&str>) -> Result<String> {
        let _ = (name, version);
        Err(Error::Unsupported("extensions".into()))
    }

    /// The statement that moves the objects of the extension `name` to
    /// `schema`. `Unsupported` on engines without extensions.
    fn move_extension_sql(&self, name: &str, schema: &str) -> Result<String> {
        let _ = (name, schema);
        Err(Error::Unsupported("extensions".into()))
    }

    /// The statement that removes the extension `name`, and only it (no
    /// `CASCADE`). `Unsupported` on engines without extensions.
    fn drop_extension_sql(&self, name: &str) -> Result<String> {
        let _ = name;
        Err(Error::Unsupported("extensions".into()))
    }

    /// The statement that creates the enum type `ty` with `values` in
    /// order. `Unsupported` where enums are column types, not objects.
    fn create_enum_sql(&self, ty: &TableRef, values: &[String]) -> Result<String> {
        let _ = (ty, values);
        Err(Error::Unsupported("enum types".into()))
    }

    /// The statement that adds `value` to the enum type `ty`: last, or
    /// just before the value `before`.
    fn add_enum_value_sql(
        &self,
        ty: &TableRef,
        value: &str,
        before: Option<&str>,
    ) -> Result<String> {
        let _ = (ty, value, before);
        Err(Error::Unsupported("enum types".into()))
    }

    /// The statement that renames the value `from` of the enum type `ty`.
    fn rename_enum_value_sql(&self, ty: &TableRef, from: &str, to: &str) -> Result<String> {
        let _ = (ty, from, to);
        Err(Error::Unsupported("enum types".into()))
    }

    /// The statements that create the table `draft` describes: `CREATE
    /// TABLE` with its primary and foreign keys, then its indexes, then its
    /// comments. Types and defaults are written as typed: they are SQL the
    /// user wrote, shown before anything runs.
    fn create_table_sql(&self, draft: &TableDraft) -> Result<Vec<String>> {
        Ok(default_create_table_sql(self, draft))
    }

    /// The statements that apply `changes` (see
    /// [`crate::table_draft::changes`]) to `table`, in order. The default is
    /// one standard `ALTER TABLE` per action, `CREATE INDEX` / `DROP INDEX`,
    /// `COMMENT ON`, and identity columns for auto-increment.
    fn alter_table_sql(&self, table: &TableRef, changes: &[TableChange]) -> Result<Vec<String>> {
        default_alter_table_sql(self, table, changes)
    }

    /// The statement that adds a check, unique or exclusion constraint to
    /// `table`, `definition` as [`crate::schema::ConstraintInfo::definition`]
    /// prints it (`CHECK (price >= 0)`, `UNIQUE (email)`).
    fn add_constraint_sql(&self, table: &TableRef, name: &str, definition: &str) -> String {
        format!(
            "ALTER TABLE {} ADD CONSTRAINT {} {definition}",
            self.table_name(table),
            self.quote_ident(name)
        )
    }

    /// The statement that drops the constraint `name` of `table`.
    fn drop_constraint_sql(&self, table: &TableRef, name: &str) -> String {
        format!(
            "ALTER TABLE {} DROP CONSTRAINT {}",
            self.table_name(table),
            self.quote_ident(name)
        )
    }

    /// The isolation levels a session can be set to, weakest first (the
    /// main toolbar's transaction mode lists them). The default is the
    /// standard's four.
    fn isolation_levels(&self) -> &'static [IsolationLevel] {
        &IsolationLevel::ALL
    }

    /// The statement that gives the session's next transactions `level`;
    /// never the server's default for other sessions.
    fn set_isolation_sql(&self, level: IsolationLevel) -> String {
        format!("SET SESSION TRANSACTION ISOLATION LEVEL {}", level.sql())
    }

    /// The statement that reads the level back: one row, one column, a
    /// name [`IsolationLevel::parse`] reads.
    fn isolation_sql(&self) -> &'static str {
        "SELECT @@transaction_isolation"
    }

    /// The statement that opens a transaction. The default is the
    /// standard's `START TRANSACTION`.
    fn begin_sql(&self) -> &'static str {
        "START TRANSACTION"
    }

    /// The statement that marks the savepoint `name` in the open
    /// transaction. The default is the standard's `SAVEPOINT`; T-SQL says
    /// `SAVE TRANSACTION`.
    fn savepoint_sql(&self, name: &str) -> String {
        format!("SAVEPOINT {name}")
    }

    /// The statement that takes the transaction back to the savepoint
    /// `name`, which stays.
    fn rollback_to_savepoint_sql(&self, name: &str) -> String {
        format!("ROLLBACK TO SAVEPOINT {name}")
    }

    /// The statement that lets the savepoint `name` go; `None` where a
    /// savepoint ends with its transaction (T-SQL).
    fn release_savepoint_sql(&self, name: &str) -> Option<String> {
        Some(format!("RELEASE SAVEPOINT {name}"))
    }

    /// Whether the database stores routines (functions, procedures) and,
    /// where the engine has them, scheduled events. SQLite has neither.
    fn has_routines(&self) -> bool {
        true
    }

    /// Whether `CREATE` and `ALTER` statements take part in a transaction
    /// (PostgreSQL, SQLite) rather than committing it (MySQL).
    fn transactional_ddl(&self) -> bool {
        false
    }

    /// Whether the engine stores an empty text as NULL (Oracle: `SELECT ''`
    /// and a bound `''` are NULL; an empty CLOB is not): the grid, the cell
    /// editor and pending edits say so instead of pretending to store an
    /// empty string (K89). The default keeps them apart.
    fn empty_string_is_null(&self) -> bool {
        false
    }

    /// The pseudo-column that finds a row of a table without a primary or
    /// unique key (Oracle's `ROWID`, as DBeaver's `oracle.support.rowid`),
    /// or `None` where rows have none (K89). The default has none.
    fn row_locator(&self) -> Option<&'static str> {
        None
    }
}

/// A transaction isolation level of the SQL standard, as DBeaver lists them
/// (`JDBCTransactionIsolation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl IsolationLevel {
    /// Every level, weakest first.
    pub const ALL: [IsolationLevel; 4] = [
        Self::ReadUncommitted,
        Self::ReadCommitted,
        Self::RepeatableRead,
        Self::Serializable,
    ];

    /// Its name in SQL: `READ COMMITTED`.
    pub fn sql(self) -> &'static str {
        match self {
            Self::ReadUncommitted => "READ UNCOMMITTED",
            Self::ReadCommitted => "READ COMMITTED",
            Self::RepeatableRead => "REPEATABLE READ",
            Self::Serializable => "SERIALIZABLE",
        }
    }

    /// Its name in menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadUncommitted => "Read uncommitted",
            Self::ReadCommitted => "Read committed",
            Self::RepeatableRead => "Repeatable read",
            Self::Serializable => "Serializable",
        }
    }

    /// The level a server names: PostgreSQL says `read committed`, MySQL
    /// and MariaDB `READ-COMMITTED`. `None` for a name of no standard level.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim().replace('-', " ").to_ascii_uppercase();
        Self::ALL.into_iter().find(|level| level.sql() == name)
    }
}

/// `("a", "b")`: names quoted, in a parenthesised list.
pub fn column_list<D: Dialect + ?Sized>(dialect: &D, names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| dialect.quote_ident(n)).collect();
    format!("({})", names.join(", "))
}

/// `CONSTRAINT n FOREIGN KEY (…) REFERENCES s.t (…) ON UPDATE … ON DELETE …`.
pub fn foreign_key_sql<D: Dialect + ?Sized>(dialect: &D, key: &ForeignKeyDraft) -> String {
    format!(
        "CONSTRAINT {} FOREIGN KEY {} REFERENCES {} {} ON UPDATE {} ON DELETE {}",
        dialect.quote_ident(&key.name),
        column_list(dialect, &key.columns),
        dialect.table_name(&key.referenced_table),
        column_list(dialect, &key.referenced_columns),
        key.on_update,
        key.on_delete
    )
}

/// `name type [DEFAULT e] [GENERATED BY DEFAULT AS IDENTITY] [NOT NULL]`.
fn column_sql<D: Dialect + ?Sized>(dialect: &D, column: &ColumnDraft) -> String {
    let mut sql = format!(
        "{} {}",
        dialect.quote_ident(&column.name),
        column.data_type.trim()
    );
    if column.auto_increment.is_on() {
        sql.push_str(&format!(" {}", identity_sql(column.auto_increment)));
    } else if let Some(default) = present(&column.default) {
        sql.push_str(&format!(" DEFAULT {default}"));
    }
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    sql
}

/// `GENERATED ALWAYS AS IDENTITY` or `GENERATED BY DEFAULT AS IDENTITY`.
fn identity_sql(kind: AutoIncrement) -> &'static str {
    if kind == AutoIncrement::Always {
        "GENERATED ALWAYS AS IDENTITY"
    } else {
        "GENERATED BY DEFAULT AS IDENTITY"
    }
}

/// The literal of a comment for `COMMENT ON`, `NULL` to remove it.
fn comment_literal<D: Dialect + ?Sized>(dialect: &D, comment: &Option<String>) -> String {
    present(comment).map_or_else(|| "NULL".into(), |text| dialect.quote_string(text))
}

fn column_comment_sql<D: Dialect + ?Sized>(
    dialect: &D,
    table: &TableRef,
    column: &str,
    comment: &Option<String>,
) -> String {
    format!(
        "COMMENT ON COLUMN {}.{} IS {}",
        dialect.table_name(table),
        dialect.quote_ident(column),
        comment_literal(dialect, comment)
    )
}

fn create_index_sql<D: Dialect + ?Sized>(
    dialect: &D,
    table: &TableRef,
    index: &crate::table_draft::IndexDraft,
) -> String {
    format!(
        "CREATE {}INDEX {} ON {} {}",
        if index.unique { "UNIQUE " } else { "" },
        dialect.quote_ident(&index.name),
        dialect.table_name(table),
        column_list(dialect, &index.columns)
    )
}

/// What [`Dialect::create_table_sql`] writes by default.
pub fn default_create_table_sql<D: Dialect + ?Sized>(
    dialect: &D,
    draft: &TableDraft,
) -> Vec<String> {
    let table = &draft.table;
    let mut items: Vec<String> = draft
        .columns
        .iter()
        .map(|column| column_sql(dialect, column))
        .collect();
    if !draft.primary_key.is_empty() {
        items.push(format!(
            "PRIMARY KEY {}",
            column_list(dialect, &draft.primary_key)
        ));
    }
    items.extend(
        draft
            .foreign_keys
            .iter()
            .map(|k| foreign_key_sql(dialect, k)),
    );
    let mut statements = vec![format!(
        "CREATE TABLE {} (\n    {}\n)",
        dialect.table_name(table),
        items.join(",\n    ")
    )];
    statements.extend(
        draft
            .indexes
            .iter()
            .map(|index| create_index_sql(dialect, table, index)),
    );
    if present(&draft.comment).is_some() {
        statements.push(format!(
            "COMMENT ON TABLE {} IS {}",
            dialect.table_name(table),
            comment_literal(dialect, &draft.comment)
        ));
    }
    for column in draft
        .columns
        .iter()
        .filter(|c| present(&c.comment).is_some())
    {
        statements.push(column_comment_sql(
            dialect,
            table,
            &column.name,
            &column.comment,
        ));
    }
    statements
}

/// What [`Dialect::alter_table_sql`] writes by default.
pub fn default_alter_table_sql<D: Dialect + ?Sized>(
    dialect: &D,
    table: &TableRef,
    changes: &[TableChange],
) -> Result<Vec<String>> {
    let name = dialect.table_name(table);
    let alter = |action: String| format!("ALTER TABLE {name} {action}");
    let q = |ident: &str| dialect.quote_ident(ident);
    let mut statements = Vec::new();
    for change in changes {
        match change {
            TableChange::RenameTable { to } => {
                statements.push(alter(format!("RENAME TO {}", q(to))));
            }
            TableChange::SetTableComment(comment) => statements.push(format!(
                "COMMENT ON TABLE {name} IS {}",
                comment_literal(dialect, comment)
            )),
            TableChange::DropForeignKey(key) | TableChange::DropPrimaryKey(key) => {
                statements.push(alter(format!("DROP CONSTRAINT {}", q(key))));
            }
            TableChange::DropIndex(index) => {
                statements.push(dialect.drop_sql(&ObjectRef::Index {
                    table: table.clone(),
                    name: index.clone(),
                })?)
            }
            TableChange::DropColumn(column) => {
                statements.push(alter(format!("DROP COLUMN {}", q(column))));
            }
            TableChange::RenameColumn { from, to } => {
                statements.push(alter(format!("RENAME COLUMN {} TO {}", q(from), q(to))));
            }
            TableChange::AddColumn(column) => {
                statements.push(alter(format!("ADD COLUMN {}", column_sql(dialect, column))));
                if present(&column.comment).is_some() {
                    statements.push(column_comment_sql(
                        dialect,
                        table,
                        &column.name,
                        &column.comment,
                    ));
                }
            }
            TableChange::AlterColumn {
                name: column,
                from,
                to,
            } => {
                let was = ColumnDraft::from(from);
                let alter_column =
                    |action: &str| alter(format!("ALTER COLUMN {} {action}", q(column)));
                // Identity off first: the default and NULL it may allow
                // come after. A `serial` is a default on a sequence.
                let (was_on, to_on) = (was.auto_increment.is_on(), to.auto_increment.is_on());
                if was_on && !to_on {
                    statements.push(alter_column(
                        if from.generation == Some(ColumnGeneration::AutoIncrement) {
                            "DROP DEFAULT"
                        } else {
                            "DROP IDENTITY"
                        },
                    ));
                }
                if !was
                    .data_type
                    .trim()
                    .eq_ignore_ascii_case(to.data_type.trim())
                {
                    statements.push(alter_column(&format!("TYPE {}", to.data_type.trim())));
                }
                if to_on {
                    // An identity column has no default.
                    if !was_on && present(&was.default).is_some() {
                        statements.push(alter_column("DROP DEFAULT"));
                    }
                } else if present(&was.default) != present(&to.default) {
                    statements.push(alter_column(&match present(&to.default) {
                        Some(default) => format!("SET DEFAULT {default}"),
                        None => "DROP DEFAULT".into(),
                    }));
                }
                if was.nullable != to.nullable {
                    statements.push(alter_column(if to.nullable {
                        "DROP NOT NULL"
                    } else {
                        "SET NOT NULL"
                    }));
                }
                // After NOT NULL, which an identity needs.
                if !was_on && to_on {
                    statements.push(alter_column(&format!(
                        "ADD {}",
                        identity_sql(to.auto_increment)
                    )));
                } else if was_on
                    && to_on
                    && was.auto_increment != to.auto_increment
                    && from.generation != Some(ColumnGeneration::AutoIncrement)
                {
                    statements.push(alter_column(
                        if to.auto_increment == AutoIncrement::Always {
                            "SET GENERATED ALWAYS"
                        } else {
                            "SET GENERATED BY DEFAULT"
                        },
                    ));
                }
                if present(&was.comment) != present(&to.comment) {
                    statements.push(column_comment_sql(dialect, table, column, &to.comment));
                }
            }
            TableChange::AddPrimaryKey(columns) => statements.push(alter(format!(
                "ADD PRIMARY KEY {}",
                column_list(dialect, columns)
            ))),
            TableChange::AddIndex(index) => {
                statements.push(create_index_sql(dialect, table, index));
            }
            TableChange::AddForeignKey(key) => {
                statements.push(alter(format!("ADD {}", foreign_key_sql(dialect, key))));
            }
            TableChange::MoveColumn { .. } => {
                return Err(Error::Unsupported(
                    crate::table_draft::CANNOT_MOVE_COLUMNS.into(),
                ));
            }
        }
    }
    Ok(statements)
}

/// `<kind> <name>` as standard `ALTER` and `DROP` statements name `object`.
///
/// The argument list of a routine is the SQL the server printed for it
/// (see [`ObjectRef::Routine`]) and is written as it is.
fn object_target<D: Dialect + ?Sized>(dialect: &D, object: &ObjectRef) -> Result<String> {
    let qualified = |schema: &str, name: &str| {
        format!(
            "{}.{}",
            dialect.quote_ident(schema),
            dialect.quote_ident(name)
        )
    };
    Ok(match object {
        ObjectRef::Relation(table, kind) => {
            let keyword = match kind {
                RelationKind::Table | RelationKind::PartitionedTable => "TABLE",
                RelationKind::ForeignTable => "FOREIGN TABLE",
                RelationKind::View => "VIEW",
                RelationKind::MaterializedView => "MATERIALIZED VIEW",
            };
            format!("{keyword} {}", dialect.table_name(table))
        }
        ObjectRef::Routine {
            schema,
            name,
            kind,
            identity_arguments,
        } => {
            let keyword = match kind {
                RoutineKind::Function | RoutineKind::Window => "FUNCTION",
                RoutineKind::Procedure => "PROCEDURE",
                RoutineKind::Aggregate => "AGGREGATE",
            };
            format!(
                "{keyword} {}({identity_arguments})",
                qualified(schema, name)
            )
        }
        ObjectRef::Sequence(sequence) => format!("SEQUENCE {}", dialect.table_name(sequence)),
        ObjectRef::Type(user_type) => format!("TYPE {}", dialect.table_name(user_type)),
        ObjectRef::Trigger { table, name } => {
            format!("TRIGGER {}", qualified(&table.schema, name))
        }
        ObjectRef::Index { table, name } => format!("INDEX {}", qualified(&table.schema, name)),
        ObjectRef::Event(_) => return Err(Error::Unsupported("scheduled events".into())),
        ObjectRef::Schema(name) => format!("SCHEMA {}", dialect.quote_ident(name)),
        ObjectRef::Database(name) => format!("DATABASE {}", dialect.quote_ident(name)),
    })
}

/// The statement [`Dialect::rename_sql`] writes by default. A dialect that
/// overrides `rename_sql` for a few kinds of object calls this for the rest.
pub fn default_rename_sql<D: Dialect + ?Sized>(
    dialect: &D,
    object: &ObjectRef,
    new_name: &str,
) -> Result<String> {
    Ok(format!(
        "ALTER {} RENAME TO {}",
        object_target(dialect, object)?,
        dialect.quote_ident(new_name)
    ))
}

/// The statement [`Dialect::drop_sql`] writes by default. A dialect that
/// overrides `drop_sql` for a few kinds of object calls this for the rest.
pub fn default_drop_sql<D: Dialect + ?Sized>(dialect: &D, object: &ObjectRef) -> Result<String> {
    Ok(format!("DROP {}", object_target(dialect, object)?))
}

/// The literal [`Dialect::literal`] writes by default. A dialect that
/// overrides `literal` for a few types calls this for the rest.
pub fn default_literal<D: Dialect + ?Sized>(
    dialect: &D,
    value: &CellValue,
    column: &ColumnInfo,
) -> String {
    let is =
        |spellings: [&str; 2], text: &str| spellings.iter().any(|s| text.eq_ignore_ascii_case(s));
    match value {
        CellValue::Null => "NULL".into(),
        CellValue::Default => "DEFAULT".into(),
        CellValue::Bytes(bytes) => dialect.quote_bytes(bytes),
        CellValue::Expression(sql) => sql.clone(),
        CellValue::Text(text) => match column.kind {
            kind if kind.is_numeric() && is_number(text) => text.trim().to_string(),
            TypeKind::Boolean if is(["t", "true"], text) => "TRUE".into(),
            TypeKind::Boolean if is(["f", "false"], text) => "FALSE".into(),
            _ => dialect.quote_string(text),
        },
    }
}

/// Lower-case hex of `bytes`, for byte literals.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// A plain dialect for unit tests of code that only needs quoting.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) struct AnsiDialect;

    impl Dialect for AnsiDialect {
        fn engine(&self) -> Engine {
            Engine::Postgres
        }
        fn has_schemas(&self) -> bool {
            true
        }
        fn lex_rules(&self) -> LexRules {
            LexRules::POSTGRES
        }
        fn quote_ident(&self, ident: &str) -> String {
            format!("\"{}\"", ident.replace('"', "\"\""))
        }
        fn quote_string(&self, text: &str) -> String {
            format!("'{}'", text.replace('\'', "''"))
        }
        fn quote_bytes(&self, bytes: &[u8]) -> String {
            format!("X'{}'", hex(bytes))
        }
        fn explain(&self, sql: &str, _: bool) -> String {
            format!("EXPLAIN {sql}")
        }
        fn type_for(&self, _: TypeKind) -> &'static str {
            "text"
        }
        fn estimated_rows_sql(&self, _: &TableRef) -> String {
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::AnsiDialect;
    use super::*;

    #[test]
    fn isolation_levels_read_the_names_each_server_gives() {
        use IsolationLevel::*;
        for (name, level) in [
            ("read committed", ReadCommitted),
            ("REPEATABLE-READ", RepeatableRead),
            ("READ-UNCOMMITTED", ReadUncommitted),
            (" Serializable ", Serializable),
            ("REPEATABLE READ", RepeatableRead),
        ] {
            assert_eq!(IsolationLevel::parse(name), Some(level), "{name}");
        }
        assert_eq!(IsolationLevel::parse("snapshot"), None);
        for level in IsolationLevel::ALL {
            assert_eq!(IsolationLevel::parse(level.sql()), Some(level));
        }
        assert_eq!(ReadUncommitted.label(), "Read uncommitted");
    }

    #[test]
    fn the_standard_sets_the_session_s_isolation_level() {
        let dialect = AnsiDialect;
        assert_eq!(dialect.isolation_levels(), IsolationLevel::ALL);
        assert_eq!(
            dialect.set_isolation_sql(IsolationLevel::ReadCommitted),
            "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED"
        );
        assert_eq!(dialect.isolation_sql(), "SELECT @@transaction_isolation");
    }

    fn column(kind: TypeKind) -> ColumnInfo {
        ColumnInfo {
            name: "c".into(),
            data_type: String::new(),
            kind,
            nullable: true,
            default: None,
            generation: None,
            on_update: None,
            invisible: false,
            primary_key_position: None,
            comment: None,
            collation: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn default_literals_by_column_kind() {
        let d = AnsiDialect;
        let text = |value: &str| CellValue::Text(value.into());
        assert_eq!(d.literal(&CellValue::Null, &column(TypeKind::Text)), "NULL");
        assert_eq!(
            d.literal(&CellValue::Default, &column(TypeKind::Text)),
            "DEFAULT"
        );
        assert_eq!(
            d.literal(&CellValue::Bytes(vec![1, 255]), &column(TypeKind::Binary)),
            "X'01ff'"
        );
        // An expression is the user's SQL, whatever the column.
        for kind in [TypeKind::Text, TypeKind::Integer, TypeKind::Boolean] {
            assert_eq!(
                d.literal(&CellValue::Expression("now()".into()), &column(kind)),
                "now()"
            );
        }
        // Numbers are bare only in numeric columns, and only when plain.
        assert_eq!(d.literal(&text("42"), &column(TypeKind::Integer)), "42");
        assert_eq!(
            d.literal(&text("-1.5e3"), &column(TypeKind::Float)),
            "-1.5e3"
        );
        assert_eq!(d.literal(&text("42"), &column(TypeKind::Text)), "'42'");
        assert_eq!(
            d.literal(&text("Infinity"), &column(TypeKind::Float)),
            "'Infinity'"
        );
        assert_eq!(d.literal(&text(""), &column(TypeKind::Integer)), "''");
        // Booleans in the forms the servers print them.
        assert_eq!(d.literal(&text("t"), &column(TypeKind::Boolean)), "TRUE");
        assert_eq!(
            d.literal(&text("False"), &column(TypeKind::Boolean)),
            "FALSE"
        );
        assert_eq!(d.literal(&text("yes"), &column(TypeKind::Boolean)), "'yes'");
        assert_eq!(d.literal(&text("t"), &column(TypeKind::Text)), "'t'");
        // Everything else is a string for the server to convert.
        assert_eq!(
            d.literal(&text("{1,2}"), &column(TypeKind::Array)),
            "'{1,2}'"
        );
        assert_eq!(
            d.literal(&text("2024-02-29"), &column(TypeKind::Date)),
            "'2024-02-29'"
        );
        assert_eq!(
            d.literal(&text("{\"a\": 'x'}"), &column(TypeKind::Json)),
            "'{\"a\": ''x''}'"
        );
    }

    #[test]
    fn insert_defaults_statement() {
        assert_eq!(
            AnsiDialect.insert_defaults(&TableRef::new("s", "t")),
            "INSERT INTO \"s\".\"t\" DEFAULT VALUES"
        );
    }

    fn routine(kind: RoutineKind, identity_arguments: &str) -> ObjectRef {
        ObjectRef::Routine {
            schema: "s".into(),
            name: "f".into(),
            kind,
            identity_arguments: identity_arguments.into(),
        }
    }

    /// One object of every kind, with the words that name it in `ALTER`
    /// and `DROP`.
    fn objects() -> Vec<(ObjectRef, &'static str)> {
        let t = || TableRef::new("s", "t");
        vec![
            (
                ObjectRef::Relation(t(), RelationKind::Table),
                "TABLE \"s\".\"t\"",
            ),
            (
                ObjectRef::Relation(t(), RelationKind::PartitionedTable),
                "TABLE \"s\".\"t\"",
            ),
            (
                ObjectRef::Relation(t(), RelationKind::ForeignTable),
                "FOREIGN TABLE \"s\".\"t\"",
            ),
            (
                ObjectRef::Relation(t(), RelationKind::View),
                "VIEW \"s\".\"t\"",
            ),
            (
                ObjectRef::Relation(t(), RelationKind::MaterializedView),
                "MATERIALIZED VIEW \"s\".\"t\"",
            ),
            (
                routine(RoutineKind::Function, "integer, text"),
                "FUNCTION \"s\".\"f\"(integer, text)",
            ),
            (routine(RoutineKind::Function, ""), "FUNCTION \"s\".\"f\"()"),
            (
                routine(RoutineKind::Window, "integer"),
                "FUNCTION \"s\".\"f\"(integer)",
            ),
            (
                routine(RoutineKind::Procedure, ""),
                "PROCEDURE \"s\".\"f\"()",
            ),
            (
                routine(RoutineKind::Aggregate, "integer"),
                "AGGREGATE \"s\".\"f\"(integer)",
            ),
            (ObjectRef::Sequence(t()), "SEQUENCE \"s\".\"t\""),
            (ObjectRef::Type(t()), "TYPE \"s\".\"t\""),
            (
                ObjectRef::Trigger {
                    table: t(),
                    name: "trg".into(),
                },
                "TRIGGER \"s\".\"trg\"",
            ),
            (
                ObjectRef::Index {
                    table: t(),
                    name: "t idx".into(),
                },
                "INDEX \"s\".\"t idx\"",
            ),
            (
                ObjectRef::Schema("my schema".into()),
                "SCHEMA \"my schema\"",
            ),
            (ObjectRef::Database("db".into()), "DATABASE \"db\""),
        ]
    }

    #[test]
    fn rename_and_drop_name_every_kind_of_object() {
        let d = AnsiDialect;
        for (object, target) in objects() {
            assert_eq!(
                d.rename_sql(&object, "Weird \"name\"").unwrap(),
                format!("ALTER {target} RENAME TO \"Weird \"\"name\"\"\""),
                "{object:?}"
            );
            assert_eq!(
                d.drop_sql(&object).unwrap(),
                format!("DROP {target}"),
                "{object:?}"
            );
        }
        // A new name is an identifier, never SQL.
        assert_eq!(
            d.rename_sql(&ObjectRef::Schema("a".into()), "b; DROP SCHEMA a")
                .unwrap(),
            "ALTER SCHEMA \"a\" RENAME TO \"b; DROP SCHEMA a\""
        );
    }

    #[test]
    fn scheduled_events_are_not_standard() {
        let event = ObjectRef::Event(TableRef::new("s", "e"));
        for result in [
            AnsiDialect.rename_sql(&event, "x"),
            AnsiDialect.drop_sql(&event),
        ] {
            let error = result.unwrap_err();
            assert!(matches!(error, Error::Unsupported(_)), "{error:?}");
            assert_eq!(
                error.to_string(),
                "not supported by this database: scheduled events"
            );
        }
    }

    #[test]
    fn sources_extensions_and_enums_are_engine_specific() {
        let (d, t) = (AnsiDialect, TableRef::new("s", "t"));
        let view = ObjectRef::Relation(t.clone(), RelationKind::View);
        for result in [
            d.replace_source_sql(&view, "CREATE VIEW v AS SELECT 1"),
            d.create_extension_sql("x", Some("s"), Some("1.0"), true),
            d.update_extension_sql("x", None),
            d.move_extension_sql("x", "s"),
            d.drop_extension_sql("x"),
            d.create_enum_sql(&t, &["a".into()]),
            d.add_enum_value_sql(&t, "a", None),
            d.rename_enum_value_sql(&t, "a", "b"),
        ] {
            assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
        }
    }

    #[test]
    fn truncate_and_create_statements() {
        let d = AnsiDialect;
        assert_eq!(
            d.truncate_sql(&TableRef::new("s", "order items")),
            "TRUNCATE TABLE \"s\".\"order items\""
        );
        assert_eq!(
            d.create_schema_sql("my \"schema\"").unwrap(),
            "CREATE SCHEMA \"my \"\"schema\"\"\""
        );
        assert_eq!(
            d.create_database_sql("my db").unwrap(),
            "CREATE DATABASE \"my db\""
        );
        // An engine without options refuses them rather than drop them.
        let options = DatabaseOptions {
            encoding: Some("UTF8".into()),
            ..DatabaseOptions::default()
        };
        assert!(matches!(
            d.create_database_with_sql("x", &options),
            Err(Error::Unsupported(_))
        ));
        assert!(d.database_options_sql().is_none());
        assert!(
            d.properties_sql(&TableRef::new("s", "t"), RelationKind::Table)
                .is_none()
        );
    }

    fn draft_column(name: &str, data_type: &str, nullable: bool) -> ColumnDraft {
        ColumnDraft {
            original: None,
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            default: None,
            comment: None,
            auto_increment: AutoIncrement::Off,
            on_update: None,
            invisible: false,
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn foreign_key() -> ForeignKeyDraft {
        ForeignKeyDraft {
            original: None,
            name: "order customer".into(),
            columns: strings(&["customer_id"]),
            referenced_table: TableRef::new("s", "customers"),
            referenced_columns: strings(&["id"]),
            on_update: "NO ACTION".into(),
            on_delete: "SET NULL".into(),
        }
    }

    #[test]
    fn create_table_writes_keys_inline_then_indexes_and_comments() {
        let mut draft = TableDraft::new(TableRef::new("s", "order items"));
        draft.comment = Some("it's ours".into());
        draft.columns.push(ColumnDraft {
            default: Some("'new'".into()),
            comment: Some("state".into()),
            ..draft_column("status", "varchar(20)", false)
        });
        draft.columns.push(ColumnDraft {
            default: Some("   ".into()),
            ..draft_column("customer_id", "integer", true)
        });
        draft.indexes = vec![crate::table_draft::IndexDraft {
            original: None,
            name: "by status".into(),
            columns: strings(&["status", "customer_id"]),
            unique: true,
        }];
        draft.foreign_keys = vec![foreign_key()];
        assert_eq!(
            AnsiDialect.create_table_sql(&draft).unwrap(),
            strings(&[
                "CREATE TABLE \"s\".\"order items\" (\n    \
                 \"id\" bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n    \
                 \"status\" varchar(20) DEFAULT 'new' NOT NULL,\n    \
                 \"customer_id\" integer,\n    \
                 PRIMARY KEY (\"id\"),\n    \
                 CONSTRAINT \"order customer\" FOREIGN KEY (\"customer_id\") \
                 REFERENCES \"s\".\"customers\" (\"id\") ON UPDATE NO ACTION ON DELETE SET NULL\n)",
                "CREATE UNIQUE INDEX \"by status\" ON \"s\".\"order items\" (\"status\", \"customer_id\")",
                "COMMENT ON TABLE \"s\".\"order items\" IS 'it''s ours'",
                "COMMENT ON COLUMN \"s\".\"order items\".\"status\" IS 'state'",
            ])
        );
        // No key, no index, no comment: the CREATE TABLE alone.
        let bare = TableDraft {
            columns: vec![draft_column("a", "text", true)],
            primary_key: Vec::new(),
            ..TableDraft::new(TableRef::new("s", "t"))
        };
        assert_eq!(
            AnsiDialect.create_table_sql(&bare).unwrap(),
            strings(&["CREATE TABLE \"s\".\"t\" (\n    \"a\" text\n)"])
        );
    }

    fn info(name: &str, data_type: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            ..column(TypeKind::Integer)
        }
    }

    /// The statements one `AlterColumn` from `from` to `to` gives.
    fn alter_column(from: &ColumnInfo, to: ColumnDraft) -> Vec<String> {
        AnsiDialect
            .alter_table_sql(
                &TableRef::new("s", "t"),
                &[TableChange::AlterColumn {
                    name: to.name.clone(),
                    from: from.clone(),
                    to,
                }],
            )
            .unwrap()
    }

    #[test]
    fn alter_table_writes_one_statement_per_action_in_order() {
        let t = TableRef::new("s", "t");
        let index = crate::table_draft::IndexDraft {
            original: None,
            name: "i".into(),
            columns: strings(&["a"]),
            unique: false,
        };
        let changes = [
            TableChange::DropForeignKey("fk".into()),
            TableChange::DropIndex("old index".into()),
            TableChange::DropPrimaryKey("t_pkey".into()),
            TableChange::DropColumn("gone".into()),
            TableChange::RenameColumn {
                from: "a".into(),
                to: "b".into(),
            },
            TableChange::AddColumn(ColumnDraft {
                comment: Some("new".into()),
                default: Some("0".into()),
                ..draft_column("n", "integer", false)
            }),
            TableChange::AddPrimaryKey(strings(&["b", "n"])),
            TableChange::AddIndex(index),
            TableChange::AddForeignKey(foreign_key()),
            TableChange::SetTableComment(None),
            TableChange::SetTableComment(Some("x".into())),
            TableChange::RenameTable {
                to: "Orders".into(),
            },
        ];
        assert_eq!(
            AnsiDialect.alter_table_sql(&t, &changes).unwrap(),
            strings(&[
                "ALTER TABLE \"s\".\"t\" DROP CONSTRAINT \"fk\"",
                "DROP INDEX \"s\".\"old index\"",
                "ALTER TABLE \"s\".\"t\" DROP CONSTRAINT \"t_pkey\"",
                "ALTER TABLE \"s\".\"t\" DROP COLUMN \"gone\"",
                "ALTER TABLE \"s\".\"t\" RENAME COLUMN \"a\" TO \"b\"",
                "ALTER TABLE \"s\".\"t\" ADD COLUMN \"n\" integer DEFAULT 0 NOT NULL",
                "COMMENT ON COLUMN \"s\".\"t\".\"n\" IS 'new'",
                "ALTER TABLE \"s\".\"t\" ADD PRIMARY KEY (\"b\", \"n\")",
                "CREATE INDEX \"i\" ON \"s\".\"t\" (\"a\")",
                "ALTER TABLE \"s\".\"t\" ADD CONSTRAINT \"order customer\" FOREIGN KEY (\"customer_id\") \
                 REFERENCES \"s\".\"customers\" (\"id\") ON UPDATE NO ACTION ON DELETE SET NULL",
                "COMMENT ON TABLE \"s\".\"t\" IS NULL",
                "COMMENT ON TABLE \"s\".\"t\" IS 'x'",
                "ALTER TABLE \"s\".\"t\" RENAME TO \"Orders\"",
            ])
        );
        assert_eq!(
            AnsiDialect.alter_table_sql(&t, &[]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn altering_a_column_writes_only_what_differs() {
        let prefix = "ALTER TABLE \"s\".\"t\" ALTER COLUMN \"c\" ";
        let with = |actions: &[&str]| -> Vec<String> {
            actions.iter().map(|a| format!("{prefix}{a}")).collect()
        };
        let mut from = info("c", "integer", true);
        from.default = Some("1".into());
        from.comment = Some("old".into());
        let same = ColumnDraft::from(&from);

        assert_eq!(
            alter_column(
                &from,
                ColumnDraft {
                    data_type: "bigint".into(),
                    ..same.clone()
                }
            ),
            with(&["TYPE bigint"])
        );
        assert_eq!(
            alter_column(
                &from,
                ColumnDraft {
                    nullable: false,
                    default: None,
                    ..same.clone()
                }
            ),
            with(&["DROP DEFAULT", "SET NOT NULL"])
        );
        assert_eq!(
            alter_column(
                &from,
                ColumnDraft {
                    default: Some("now()".into()),
                    comment: None,
                    ..same.clone()
                }
            ),
            vec![
                format!("{prefix}SET DEFAULT now()"),
                "COMMENT ON COLUMN \"s\".\"t\".\"c\" IS NULL".to_string(),
            ]
        );
        // Identity on: no default, NOT NULL first.
        assert_eq!(
            alter_column(
                &from,
                ColumnDraft {
                    nullable: false,
                    default: None,
                    auto_increment: AutoIncrement::On,
                    ..same.clone()
                }
            ),
            with(&[
                "DROP DEFAULT",
                "SET NOT NULL",
                "ADD GENERATED BY DEFAULT AS IDENTITY"
            ])
        );
        // Identity off, then a default and NULL allowed.
        let mut identity = info("c", "integer", false);
        identity.generation = Some(ColumnGeneration::IdentityAlways);
        assert_eq!(
            alter_column(
                &identity,
                ColumnDraft {
                    auto_increment: AutoIncrement::Off,
                    nullable: true,
                    default: Some("0".into()),
                    ..ColumnDraft::from(&identity)
                }
            ),
            with(&["DROP IDENTITY", "SET DEFAULT 0", "DROP NOT NULL"])
        );
        // Turned on again as it was, or as the other kind.
        let mut off = identity.clone();
        off.generation = None;
        assert_eq!(
            alter_column(
                &off,
                ColumnDraft {
                    auto_increment: AutoIncrement::Always,
                    ..ColumnDraft::from(&off)
                }
            ),
            with(&["ADD GENERATED ALWAYS AS IDENTITY"])
        );
        assert_eq!(
            alter_column(
                &identity,
                ColumnDraft {
                    auto_increment: AutoIncrement::On,
                    ..ColumnDraft::from(&identity)
                }
            ),
            with(&["SET GENERATED BY DEFAULT"])
        );
        // A serial is a default on a sequence.
        let mut serial = info("c", "integer", false);
        serial.generation = Some(ColumnGeneration::AutoIncrement);
        serial.default = Some("nextval('t_c_seq'::regclass)".into());
        assert_eq!(
            alter_column(
                &serial,
                ColumnDraft {
                    auto_increment: AutoIncrement::Off,
                    ..ColumnDraft::from(&serial)
                }
            ),
            with(&["DROP DEFAULT"])
        );
        // A renamed column is altered under its new name.
        let renamed = ColumnDraft {
            name: "d".into(),
            nullable: false,
            ..same
        };
        assert_eq!(
            alter_column(&from, renamed),
            vec!["ALTER TABLE \"s\".\"t\" ALTER COLUMN \"d\" SET NOT NULL".to_string()]
        );
    }

    /// The five callers wrote `limit_offset` after their own separator;
    /// through `paged` they write the same bytes (K88).
    #[test]
    fn the_default_page_is_the_limit_clause_after_the_text() {
        let d = AnsiDialect;
        for (select, limit, offset) in [("SELECT 1\n", 100, 0), ("SELECT * FROM t ", 5, 10)] {
            for ordered in [false, true] {
                assert_eq!(
                    d.paged(select, ordered, limit, offset),
                    format!("{select}{}", d.limit_offset(limit, offset))
                );
            }
        }
        assert_eq!(d.paged("SELECT 1\n", false, 3, 0), "SELECT 1\nLIMIT 3");
        let table = TableRef::new("s", "t");
        assert_eq!(
            crate::ai::sample_sql(&d, &table),
            format!(
                "SELECT * FROM {} {}",
                d.table_name(&table),
                d.limit_offset(crate::ai::SAMPLE_ROWS, 0)
            )
        );
        assert_eq!(
            crate::sql::generate::select_template(&d, &table, &[], 50),
            format!(
                "SELECT *\nFROM {}\n{};",
                d.table_name(&table),
                d.limit_offset(50, 0)
            )
        );
    }

    /// D-163: the statement a tab, its export and a default schema run to
    /// enter a schema is PostgreSQL's, byte for byte, by default (the four
    /// callers wrote it themselves and sent it to Oracle).
    #[test]
    fn the_working_schema_is_postgresql_s_search_path_by_default() {
        // And the drop with cascade is the drop then ` CASCADE`, as the
        // tree wrote it itself before.
        let table = ObjectRef::Relation(TableRef::new("s", "t"), RelationKind::Table);
        assert_eq!(
            AnsiDialect.drop_cascade_sql(&table).unwrap(),
            AnsiDialect.drop_sql(&table).unwrap() + " CASCADE"
        );
        assert_eq!(AnsiDialect.drop_note(&table), None);
        assert_eq!(
            AnsiDialect.working_schema_sql("My Schema").as_deref(),
            Some("SET search_path TO \"My Schema\", public")
        );
    }

    #[test]
    fn hex_encodes_every_byte() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    }
}
