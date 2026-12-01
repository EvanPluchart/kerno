//! A SQL Server session: one TDS connection, held by the task that runs a
//! statement on it (K88, D-154).
//!
//! tiberius cancels with an attention packet sent through the client
//! itself (`Client::cancel_query(&mut self)`), which a result stream being
//! read borrows. So [`Session::cancel`] only signals: the task reading the
//! stream races its next row against that signal and the consumer leaving,
//! drops the stream on either, and sends the attention from where it holds
//! the client. A row is never read before [`ExecSink::end_row`] returned.
//! tiberius-ng 0.13.2 then misses the server's acknowledgement, which comes in
//! a message of its own: the session replaces the connection (D-154).

use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::TryStreamExt;
use kerno_core::config::ConnectParams;
use kerno_core::dialect::Dialect;
use kerno_core::exec::{ExecSink, Notice};
use kerno_core::schema::{
    Change, DatabaseInfo, Dependent, ExtensionInfo, ObjectRef, SchemaInfo, SchemaObjects,
    ServerInfo, TableRef, TableStructure,
};
use kerno_core::sql::{Catalog, LexRules, TokenKind, lex};
use kerno_core::{AdminView, Column, DbError, Engine, Error, Result, Session, TxState};
use tiberius::{ColumnType, QueryItem, Row};
use tokio::sync::{Mutex, Notify};

use crate::connect::{self, MssqlClient, server_error};
use crate::dialect::MssqlDialect;
use crate::{admin, ddl, introspect, plan, types};

/// How long the server has to acknowledge a cancel before the connection is
/// replaced.
const ATTENTION_WAIT: Duration = Duration::from_secs(10);

/// What the session last learnt of the server, after each statement.
#[derive(Debug, Clone, Default)]
struct State {
    tx: TxState,
    database: Option<String>,
}

/// [`Session::cancel`]'s signal to the task running a statement.
#[derive(Default)]
struct Cancel {
    running: AtomicBool,
    asked: AtomicBool,
    notify: Notify,
}

impl Cancel {
    fn start(&self) {
        self.asked.store(false, Ordering::Release);
        self.running.store(true, Ordering::Release);
    }

    fn stop(&self) {
        self.running.store(false, Ordering::Release);
    }

    /// Asks the running statement to stop; nothing when none runs.
    fn ask(&self) {
        if self.running.load(Ordering::Acquire) {
            self.asked.store(true, Ordering::Release);
            self.notify.notify_waiters();
        }
    }

    fn is_asked(&self) -> bool {
        self.asked.load(Ordering::Acquire)
    }

    /// Resolves once a stop is asked. Cancel-safe: each call checks again.
    async fn asked(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.asked.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

/// How a statement's stream ended.
enum Ran {
    /// To its end, with this many result sets.
    Done(usize),
    /// The server's error, or the connection's.
    Failed(tiberius::error::Error),
    /// Asked to stop, or the consumer left: the server must be told.
    Interrupted,
}

/// One connection to a SQL Server.
pub struct MssqlSession {
    /// `None` once closed or broken.
    client: Mutex<Option<MssqlClient>>,
    cancel: Cancel,
    /// `SET SHOWPLAN_XML ON` was sent by [`Session::one_statement`] and its
    /// `OFF` has not come back yet (that call was dropped half way).
    showplan: AtomicBool,
    state: StdMutex<State>,
    server: ServerInfo,
    dialect: MssqlDialect,
    /// What the session was opened with, to open it again after a cancel
    /// (the password is kept in memory, as the session's own connection is).
    params: ConnectParams,
    /// What a replaced connection lost, when nobody was left to hear it (the
    /// consumer had gone): said by the next statement.
    unheard: StdMutex<Option<Notice>>,
}

fn closed() -> Error {
    Error::Closed("the session was closed".into())
}

/// A failure of a statement in `sql`: the server's error with its position,
/// a lost connection, or another failure of tiberius.
fn statement_error(error: tiberius::error::Error, sql: &str) -> Error {
    use tiberius::error::Error as Tds;
    match error {
        Tds::Server(token) => server_error(&token, Some(sql)),
        Tds::Io { message, .. } => Error::Closed(message),
        other => Error::Protocol(other.to_string()),
    }
}

/// The values of a row, for the session's own small queries.
fn cells(row: &Row) -> Vec<Option<String>> {
    row.cells().map(|(_, value)| types::text(value)).collect()
}

/// Runs one of the session's own statements and returns its first row.
async fn first_row(client: &mut MssqlClient, sql: &str) -> Result<Vec<Option<String>>> {
    let row = client
        .simple_query(sql.to_string())
        .await
        .map_err(|error| statement_error(error, sql))?
        .into_row()
        .await
        .map_err(|error| statement_error(error, sql))?;
    Ok(row.as_ref().map(cells).unwrap_or_default())
}

/// What follows every statement: the rows its last statement changed (the
/// server keeps the count for the next batch), the transaction, the database
/// (`USE`). tiberius does not pass on the counts of a batch's `DONE` tokens.
const AFTER: &str = "SELECT ROWCOUNT_BIG(), @@TRANCOUNT, XACT_STATE(), DB_NAME()";

/// The state [`AFTER`] read, and the count; `None` when it ran not (`SET
/// NOEXEC`, `PARSEONLY`, `FMTONLY` or `SHOWPLAN_*` set by the user: no row,
/// or a plan), and the last state known stays (D-156).
fn after(row: &[Option<String>]) -> Option<(Option<u64>, State)> {
    let number = |index: usize| -> Option<i64> { row.get(index)?.as_deref()?.parse().ok() };
    if row.len() != 4 || number(1).is_none() {
        return None;
    }
    let tx = match (number(1), number(2)) {
        (_, Some(-1)) => TxState::Failed,
        (Some(open), _) if open > 0 => TxState::Open,
        _ => TxState::Idle,
    };
    let count = number(0).and_then(|count| u64::try_from(count).ok());
    let database = row.get(3).cloned().flatten();
    Some((count, State { tx, database }))
}

impl MssqlSession {
    /// Opens a session.
    pub(crate) async fn connect(params: &ConnectParams) -> Result<Self> {
        let mut client = connect::open(params).await?;
        let version = first_row(
            &mut client,
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128))",
        )
        .await?;
        let version = version.into_iter().next().flatten().unwrap_or_default();
        let (_, state) = after(&first_row(&mut client, AFTER).await?).unwrap_or_default();
        let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
        let mut part = || parts.next().unwrap_or(0);
        Ok(Self {
            client: Mutex::new(Some(client)),
            cancel: Cancel::default(),
            showplan: AtomicBool::new(false),
            state: StdMutex::new(state),
            server: ServerInfo {
                version: format!("SQL Server {version}"),
                version_number: (part(), part(), part()),
            },
            dialect: MssqlDialect,
            params: params.clone(),
            unheard: StdMutex::new(None),
        })
    }

    fn state(&self) -> State {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_state(&self, state: State) {
        *self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
    }

    /// Opens a new connection in place of one a cancel left out of step,
    /// in the database the session was in; the notice says what went with
    /// the old one. `guard` stays empty when the server cannot be reached.
    async fn reopen(&self, guard: &mut Option<MssqlClient>) -> Notice {
        let was = self.state();
        let notice = |message: String| Notice {
            severity: "WARNING".into(),
            message,
            code: None,
            detail: None,
        };
        let mut fresh = match connect::open(&self.params).await {
            Ok(fresh) => fresh,
            Err(error) => {
                return notice(format!(
                    "The statement was cancelled, and the connection could not be opened again: \
                     {error}"
                ));
            }
        };
        if let Some(database) = &was.database {
            let back = format!("USE {}", self.dialect.quote_ident(database));
            if first_row(&mut fresh, &back).await.is_err() {
                return notice(format!(
                    "The statement was cancelled; the new connection could not open database \
                     “{database}”."
                ));
            }
        }
        *guard = Some(fresh);
        let rolled_back = match was.tx {
            TxState::Idle => "",
            TxState::Open | TxState::Failed => " The open transaction was rolled back.",
        };
        self.set_state(State {
            tx: TxState::Idle,
            database: was.database,
        });
        notice(format!(
            "The statement was cancelled. Kerno opened a new connection to SQL Server: the old \
             one cannot be used after a cancel yet, so its temporary tables and session settings \
             are gone.{rolled_back}"
        ))
    }

    /// Turns `SHOWPLAN_XML` off when an earlier check left it on.
    async fn showplan_off(&self, client: &mut MssqlClient) -> Result<()> {
        if self.showplan.load(Ordering::Acquire) {
            first_row(client, "SET SHOWPLAN_XML OFF").await?;
            self.showplan.store(false, Ordering::Release);
        }
        Ok(())
    }

    /// Every row of every result of one of Kerno's own catalog queries
    /// (K88 S2/S3), as text. Not raced against [`Session::cancel`]: the
    /// catalog reads are short, and the navigator stops its own sessions.
    pub(crate) async fn catalog(&self, sql: &str) -> Result<Vec<Vec<Vec<Option<String>>>>> {
        let mut guard = self.client.lock().await;
        let client = guard.as_mut().ok_or_else(closed)?;
        self.showplan_off(client).await?;
        let read = async {
            let results = client.simple_query(sql.to_string()).await?;
            results.into_results().await
        };
        match read.await {
            Ok(results) => Ok((results.iter())
                .map(|rows| rows.iter().map(cells).collect())
                .collect()),
            Err(error) => {
                let error = statement_error(error, sql);
                if matches!(error, Error::Closed(_)) {
                    *guard = None;
                }
                Err(error)
            }
        }
    }
}

/// The columns of a result set, their type names made exact by its first
/// row when there is one.
fn describe(columns: &[tiberius::Column], first: Option<&Row>) -> Vec<Column> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let ty = column.column_type();
            let value = first
                .and_then(|row| row.cells().nth(index))
                .map(|(_, value)| value);
            Column::new(column.name(), types::type_name(ty, value), types::kind(ty))
        })
        .collect()
}

/// Streams what `sql` returns into `sink`, stopping at once when `cancel`
/// is asked or the consumer leaves.
async fn stream(client: &mut MssqlClient, sql: &str, sink: &mut ExecSink, cancel: &Cancel) -> Ran {
    let started = tokio::select! {
        biased;
        () = cancel.asked() => return Ran::Interrupted,
        () = sink.stopped() => return Ran::Interrupted,
        started = client.simple_query(sql.to_string()) => started,
    };
    let mut rows = match started {
        Ok(rows) => rows,
        Err(error) => return Ran::Failed(error),
    };
    // The result set being read: its columns until its first row announces
    // them, its column types, its rows so far.
    let mut current: Option<(Option<Vec<tiberius::Column>>, Vec<ColumnType>, u64)> = None;
    let mut results = 0;
    loop {
        let item = tokio::select! {
            biased;
            () = cancel.asked() => return Ran::Interrupted,
            () = sink.stopped() => return Ran::Interrupted,
            item = rows.try_next() => item,
        };
        // tiberius gives a batch's first error after the whole response: what
        // the server ran after it (SQL Server goes on after most errors) came
        // first, and the result being read is complete (D-156).
        let finished = !matches!(&item, Ok(Some(QueryItem::Row(_))));
        if finished && let Some((pending, _, count)) = current.take() {
            if let Some(columns) = pending
                && sink.columns(describe(&columns, None)).await.is_err()
            {
                return Ran::Interrupted;
            }
            if sink.complete(Some(count)).await.is_err() {
                return Ran::Interrupted;
            }
        }
        match item {
            Err(error) => return Ran::Failed(error),
            Ok(None) => return Ran::Done(results),
            Ok(Some(QueryItem::Metadata(meta))) => {
                results += 1;
                let types = meta.columns().iter().map(|c| c.column_type()).collect();
                current = Some((Some(meta.columns().to_vec()), types, 0));
            }
            Ok(Some(QueryItem::Row(row))) => {
                let Some((pending, types, count)) = current.as_mut() else {
                    return Ran::Failed(tiberius::error::Error::Protocol(
                        "a row came before its columns".into(),
                    ));
                };
                if let Some(columns) = pending.take()
                    && sink.columns(describe(&columns, Some(&row))).await.is_err()
                {
                    return Ran::Interrupted;
                }
                let builder = sink.row();
                for ((_, value), ty) in row.cells().zip(types.iter()) {
                    types::push(builder, *ty, value);
                }
                // The next row is read only once this one is taken.
                let taken = tokio::select! {
                    biased;
                    () = cancel.asked() => false,
                    taken = sink.end_row() => taken.is_ok(),
                };
                if !taken {
                    return Ran::Interrupted;
                }
                *count += 1;
            }
        }
    }
}

/// The words of statements that change how the server reads the next ones:
/// [`Session::one_statement`] would leave its own check half done.
const READING_SETTINGS: [&str; 7] = [
    "SHOWPLAN_XML",
    "SHOWPLAN_ALL",
    "SHOWPLAN_TEXT",
    "STATISTICS",
    "PARSEONLY",
    "NOEXEC",
    "FMTONLY",
];

/// How many statements the server read in the plans `SET SHOWPLAN_XML ON`
/// gave for a batch: the elements under each `Batch`'s own `Statements`
/// (`StmtSimple`, `StmtCond`, `StmtUseDb`, …). A procedure called or an
/// `IF`'s branches hold statements of their own, one level down: they are
/// parts of the statement that holds them. A view, procedure, function or
/// trigger created or altered is followed, at the same level, by one element
/// per statement of its body, without a `StatementText` and of its own
/// `CREATE/ALTER …` type (seen on SQL Server 2022: `CREATE VIEW v AS SELECT
/// 1` gives two, a procedure of two statements three): those are its parts
/// too (D-174; they made a careful connection refuse every `CREATE VIEW`,
/// D-172). Any other element without a text still counts.
fn top_statements(xml: &str) -> usize {
    let attribute = |tag: &str, name: &str| -> Option<String> {
        let at = tag.find(&format!(" {name}="))? + name.len() + 2;
        let quote = tag[at..].chars().next()?;
        let value = &tag[at + 1..];
        Some(value[..value.find(quote)?].to_string())
    };
    let mut path: Vec<&str> = Vec::new();
    let mut count = 0;
    // The type of the module whose body statements may follow.
    let mut module: Option<String> = None;
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        // The tag ends at the first `>` outside its attributes' quotes.
        let mut quote = None;
        let Some(end) = rest.char_indices().find_map(|(at, c)| {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), c) if c == open => quote = None,
                (None, '>') => return Some(at),
                _ => {}
            }
            None
        }) else {
            break;
        };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        if tag.starts_with(['?', '!']) {
            continue;
        }
        if tag.starts_with('/') {
            path.pop();
            continue;
        }
        let name = tag
            .split([' ', '\t', '\n', '\r', '/'])
            .next()
            .unwrap_or_default();
        if name.starts_with("Stmt") && path.ends_with(&["Batch", "Statements"]) {
            let kind = attribute(tag, "StatementType");
            let part =
                attribute(tag, "StatementText").is_none() && module.is_some() && kind == module;
            if !part {
                count += 1;
                module = kind.filter(|kind| kind.starts_with("CREATE/ALTER "));
            }
        }
        if !tag.ends_with('/') {
            path.push(name);
        }
    }
    count
}

#[async_trait]
impl Session for MssqlSession {
    fn engine(&self) -> Engine {
        Engine::SqlServer
    }

    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    fn server(&self) -> &ServerInfo {
        &self.server
    }

    /// `DB_NAME()` after the last statement: it follows `USE`.
    fn database(&self) -> Option<String> {
        self.state().database
    }

    /// `@@TRANCOUNT` and `XACT_STATE()` after the last statement: a
    /// transaction that can only roll back (`XACT_STATE() = -1`) is failed.
    fn tx_state(&self) -> TxState {
        self.state().tx
    }

    async fn execute(&self, sql: &str, sink: &mut ExecSink) -> Result<()> {
        let mut guard = self.client.lock().await;
        let client = guard.as_mut().ok_or_else(closed)?;
        self.showplan_off(client).await?;
        let unheard = self
            .unheard
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(lost) = unheard {
            sink.notice(lost).await?;
        }
        // A plan's setting, alone in its batch as SQL Server wants (S3).
        let (plan_setting, sql) = plan::reading(sql);
        if let Some(setting) = plan_setting {
            first_row(client, &format!("SET {setting} ON")).await?;
        }
        self.cancel.start();
        // A stop asked before the statement started found nothing running
        // to signal: read here, once a cancel can reach it, and nothing is
        // sent (D-158).
        let ran = match sink.stop_asked() {
            true => None,
            false => Some(stream(client, sql, sink, &self.cancel).await),
        };
        self.cancel.stop();
        let outcome = match ran {
            None => Err(Error::Cancelled),
            Some(Ran::Done(results)) => Ok(results),
            Some(Ran::Failed(error)) => Err(statement_error(error, sql)),
            Some(Ran::Interrupted) => {
                let acknowledged =
                    tokio::time::timeout(ATTENTION_WAIT, client.cancel_query()).await;
                if !matches!(acknowledged, Ok(Ok(()))) {
                    // ponytail: SQL Server answers an attention after the
                    // response it ends, in a message of its own; tiberius-ng
                    // 0.13.2 looks for it in that response only, and the
                    // connection is then one answer behind for good. The
                    // statement did stop; a new connection replaces this one,
                    // and the consumer is told what it lost. The fix belongs to
                    // tiberius-ng (`flush_done_attention`, D-154).
                    *guard = None;
                    let lost = self.reopen(&mut guard).await;
                    if sink.is_stopped() || sink.notice(lost.clone()).await.is_err() {
                        *self
                            .unheard
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(lost);
                    }
                }
                Err(Error::Cancelled)
            }
        };
        let Some(client) = guard.as_mut() else {
            return Err(closed());
        };
        if matches!(&outcome, Err(Error::Closed(_))) {
            *guard = None;
            return outcome.map(drop);
        }
        if let Some(setting) = plan_setting
            && let Err(error) = first_row(client, &format!("SET {setting} OFF")).await
        {
            *guard = None;
            return Err(error);
        }
        let state = match first_row(client, AFTER).await {
            Ok(row) => after(&row),
            Err(error) => {
                *guard = None;
                return Err(error);
            }
        };
        let count = state.and_then(|(count, state)| {
            self.set_state(state);
            count
        });
        // A statement without a result set: the count the server kept.
        if let Ok(0) = outcome {
            sink.complete(count).await?;
        }
        outcome.map(drop)
    }

    async fn cancel(&self) -> Result<()> {
        self.cancel.ask();
        Ok(())
    }

    /// The server reads the text without running it (`SET SHOWPLAN_XML ON`:
    /// SQL Server compiles each statement of the batch and returns its plan,
    /// running none, `USE`, `SET` and `WAITFOR` included) and says how many
    /// statements it holds (K88, D-154). A batch holds several statements by
    /// design and needs no `;` between them: only the server's count tells.
    /// A text that sets how statements are read (`SHOWPLAN_*`, `STATISTICS`,
    /// `PARSEONLY`, `NOEXEC`, `FMTONLY`) is refused, never checked.
    async fn one_statement(&self, sql: &str) -> Result<bool> {
        let changes_reading = LexRules::MSSQL.readings().into_iter().any(|rules| {
            lex(sql, rules).iter().any(|token| {
                token.kind == TokenKind::Word
                    && READING_SETTINGS
                        .iter()
                        .any(|word| sql[token.range.clone()].eq_ignore_ascii_case(word))
            })
        });
        if changes_reading {
            return Err(DbError::message(
                "Kerno does not check a statement that changes how SQL Server reads statements \
                 (SHOWPLAN, STATISTICS, PARSEONLY, NOEXEC, FMTONLY)",
            )
            .into());
        }
        // A cancel asked while the server reads the text stops the text
        // there: it was dropped, and the statement then ran whole while the
        // app said it was cancelled (review of K88, D-156).
        self.cancel.start();
        let mut guard = self.client.lock().await;
        let Some(client) = guard.as_mut() else {
            self.cancel.stop();
            return Err(closed());
        };
        self.showplan.store(true, Ordering::Release);
        let read = async {
            first_row(client, "SET SHOWPLAN_XML ON").await?;
            let plans = client
                .simple_query(sql.to_string())
                .await
                .map_err(|error| statement_error(error, sql))?
                .into_results()
                .await
                .map_err(|error| statement_error(error, sql))?;
            let xml: String = (plans.iter().flatten())
                .flat_map(|row| cells(row).into_iter().flatten())
                .collect();
            Ok(top_statements(&xml))
        };
        let read: Result<usize> = read.await;
        let cancelled = self.cancel.is_asked();
        self.cancel.stop();
        if let Err(error) = self.showplan_off(client).await {
            *guard = None;
            return Err(error);
        }
        if cancelled {
            return Err(Error::Cancelled);
        }
        Ok(read? == 1)
    }

    async fn ping(&self) -> Result<()> {
        let mut guard = self.client.lock().await;
        let client = guard.as_mut().ok_or_else(closed)?;
        first_row(client, "SELECT 1").await.map(drop)
    }

    async fn close(&self) {
        if let Some(client) = self.client.lock().await.take() {
            let _ = client.close().await;
        }
    }

    async fn databases(&self) -> Result<Vec<DatabaseInfo>> {
        introspect::databases(self).await
    }

    async fn schemas(&self) -> Result<Vec<SchemaInfo>> {
        introspect::schemas(self).await
    }

    async fn objects(&self, schema: &str) -> Result<SchemaObjects> {
        introspect::objects(self, schema).await
    }

    async fn table_structure(&self, table: &TableRef) -> Result<TableStructure> {
        introspect::table_structure(self, table).await
    }

    async fn ddl(&self, object: &ObjectRef) -> Result<String> {
        ddl::ddl(self, object).await
    }

    /// SQL Server has no extensions.
    async fn extensions(&self) -> Result<Vec<ExtensionInfo>> {
        Ok(Vec::new())
    }

    async fn completion_catalog(&self) -> Result<Catalog> {
        introspect::completion_catalog(self).await
    }

    async fn dependents(&self, change: &Change) -> Result<Vec<Dependent>> {
        introspect::dependents(self, change).await
    }

    fn admin_query(&self, view: AdminView) -> Option<String> {
        Some(admin::query(view))
    }

    /// There is no cancel of another session's statement in T-SQL.
    async fn cancel_session(&self, id: &str) -> Result<()> {
        self.dialect.cancel_session_sql(id).map(drop)
    }

    async fn terminate_session(&self, id: &str) -> Result<()> {
        let sql = self.dialect.terminate_session_sql(id)?;
        self.catalog(&sql).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_s_statements_are_counted_at_the_top_of_each_batch() {
        let batch = |statements: &str| {
            format!(
                "<?xml version=\"1.0\"?><ShowPlanXML xmlns=\"x\"><BatchSequence><Batch>\
                 <Statements>{statements}</Statements></Batch></BatchSequence></ShowPlanXML>"
            )
        };
        let simple = |text: &str| format!("<StmtSimple StatementText=\"{text}\"></StmtSimple>");
        assert_eq!(top_statements(&batch(&simple("SELECT 1"))), 1);
        assert_eq!(
            top_statements(&batch(&format!(
                "{}{}",
                simple("SELECT 1"),
                simple("DELETE")
            ))),
            2
        );
        // An IF holds its branches; a procedure called, its own statements;
        // a `>` inside an attribute ends nothing.
        let cond = "<StmtCond StatementText=\"IF a > 1\"><Condition/><Then><Statements>\
                    <StmtSimple StatementText=\"SELECT 1\"/></Statements></Then><Else>\
                    <Statements><StmtSimple/></Statements></Else></StmtCond>";
        assert_eq!(top_statements(&batch(cond)), 1);
        let exec = "<StmtSimple StatementText='EXEC p'><StoredProc ProcName=\"p\"><Statements>\
                    <StmtSimple/><StmtSimple/></Statements></StoredProc></StmtSimple>";
        assert_eq!(top_statements(&batch(exec)), 1);
        assert_eq!(top_statements(""), 0);
        // A module's body follows it without a text, of its own type (the
        // server's own XML, SQL Server 2022, D-174); a statement of another
        // type, or with a text, is another statement.
        let typed = |text: Option<&str>, kind: &str| match text {
            Some(text) => {
                format!(
                    "<StmtSimple StatementText=\"{text}\" StatementType=\"{kind}\"></StmtSimple>"
                )
            }
            None => format!("<StmtSimple StatementId=\"2\" StatementType=\"{kind}\"></StmtSimple>"),
        };
        let view = "CREATE/ALTER VIEW";
        let procedure = "CREATE/ALTER PROCEDURE";
        assert_eq!(
            top_statements(&batch(&format!(
                "{}{}",
                typed(Some("CREATE VIEW v AS SELECT 1 AS a&#xa;"), view),
                typed(None, view)
            ))),
            1
        );
        assert_eq!(
            top_statements(&batch(&format!(
                "{}{}{}",
                typed(Some("CREATE PROCEDURE p AS SELECT 1; DELETE t"), procedure),
                typed(None, procedure),
                typed(None, procedure)
            ))),
            1
        );
        assert_eq!(
            top_statements(&batch(&format!(
                "{}{}",
                typed(Some("CREATE TABLE t (a int)"), "CREATE TABLE"),
                typed(Some("; DROP TABLE t"), "DROP OBJECT")
            ))),
            2
        );
        assert_eq!(
            top_statements(&batch(&format!(
                "{}{}",
                typed(Some("CREATE VIEW v AS SELECT 1"), view),
                typed(None, "DELETE")
            ))),
            2
        );
        assert_eq!(
            top_statements(&batch(&format!(
                "{}{}",
                typed(Some("SELECT 1"), "SELECT"),
                typed(None, "SELECT")
            ))),
            2
        );
    }

    #[test]
    fn the_state_after_a_statement_is_read_from_the_server_s_counters() {
        let row = |values: [Option<&str>; 4]| -> Vec<Option<String>> {
            values.iter().map(|v| v.map(str::to_string)).collect()
        };
        let (count, state) = after(&row([Some("3"), Some("0"), Some("0"), Some("kerno")])).unwrap();
        assert_eq!((count, state.tx), (Some(3), TxState::Idle));
        assert_eq!(state.database.as_deref(), Some("kerno"));
        let (_, state) = after(&row([Some("0"), Some("2"), Some("1"), None])).unwrap();
        assert_eq!(state.tx, TxState::Open);
        let (_, state) = after(&row([Some("0"), Some("1"), Some("-1"), None])).unwrap();
        assert_eq!(state.tx, TxState::Failed);
        // The user's `SET NOEXEC ON` or `SHOWPLAN_XML ON`: no row, or a
        // plan. Nothing is known: the last state stays (D-156).
        assert!(after(&[]).is_none());
        assert!(after(&[Some("<ShowPlanXML/>".into())]).is_none());
    }
}
