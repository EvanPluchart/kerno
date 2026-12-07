//! What the Oracle driver's tests share: the server's readiness, direct
//! connections (oracledb itself, no relay) for the setup and the checks, and
//! scratch objects dropped when a test ends, also when it fails.

use std::sync::Arc;

use kerno_core::config::ConnectParams;
use kerno_core::exec::{self, Collected};
use kerno_core::{Driver, Engine, Session, testing};
use kerno_oracle::OracleDriver;

pub const ORA: Engine = Engine::Oracle;

/// The compose file's `ORACLE_PASSWORD` (SYS and SYSTEM of the test server).
pub const SYSTEM_PASSWORD: &str = "kerno_test_pw";

/// The test server's Easy Connect string, for direct connections.
pub const EASY: &str = "127.0.0.1:51521/FREEPDB1";

/// Whether `kerno-oracle` is up and seeded (`SKIPPED` when it is down;
/// a panic when it is up but its seed has not finished).
pub fn ready() -> bool {
    if !testing::available(ORA) {
        return false;
    }
    let seeded = direct("kerno", testing::DB_PASSWORD)
        .query_row(
            &format!("SELECT 1 FROM {}", testing::ORACLE_SEED_MARKER),
            &[],
        )
        .is_ok();
    assert!(
        seeded,
        "kerno-oracle is up, but its seed has not finished: wait for `healthy`"
    );
    true
}

/// A connection of oracledb's own, straight to the server.
pub fn direct(user: &str, password: &str) -> oracledb::Connection {
    let config = oracledb::Config::default()
        .set_credentials(user, password)
        .set_connect_string(EASY)
        .expect("the Easy Connect string");
    oracledb::connect(config).unwrap_or_else(|error| panic!("connect {user}: {error}"))
}

pub fn system() -> oracledb::Connection {
    direct("system", SYSTEM_PASSWORD)
}

/// Runs `sql` as SYSTEM, errors ignored (cleanup, `DROP … IF EXISTS`).
pub fn as_system(sql: &str) {
    let _ = system().execute(sql, &[]);
}

/// Statements run as SYSTEM now, and others when dropped.
pub struct Scratch {
    cleanup: Vec<String>,
}

impl Scratch {
    /// Runs `cleanup` first (an earlier run may have left them), then
    /// `setup` (each must succeed).
    pub fn new(cleanup: &[&str], setup: &[&str]) -> Scratch {
        let system = system();
        for sql in cleanup {
            let _ = system.execute(sql, &[]);
        }
        for sql in setup {
            system
                .execute(sql, &[])
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        system.commit().unwrap();
        Scratch {
            cleanup: cleanup.iter().map(|sql| sql.to_string()).collect(),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let Ok(system) = std::panic::catch_unwind(system) else {
            eprintln!("cleanup not run: {:?}", self.cleanup);
            return;
        };
        for sql in &self.cleanup {
            if let Err(error) = system.execute(sql, &[]) {
                eprintln!("cleanup {sql}: {error}");
            }
        }
    }
}

pub async fn connect(params: &ConnectParams) -> kerno_core::Result<Arc<dyn Session>> {
    OracleDriver.connect(params).await
}

pub async fn open() -> Arc<dyn Session> {
    connect(&testing::params(ORA))
        .await
        .expect("connect to kerno-oracle")
}

/// A session of `user` (password `kerno_test_pw`).
pub async fn open_as(user: &str) -> Arc<dyn Session> {
    let params = ConnectParams {
        user: user.into(),
        ..testing::params(ORA)
    };
    connect(&params)
        .await
        .unwrap_or_else(|error| panic!("connect {user}: {error}"))
}

pub async fn collect(session: &Arc<dyn Session>, sql: &str) -> Collected {
    exec::collect(session.clone(), sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
}

/// Every row of the first result of `sql`.
pub async fn rows(session: &Arc<dyn Session>, sql: &str) -> Vec<Vec<Option<String>>> {
    collect(session, sql)
        .await
        .results
        .first()
        .map(|result| result.rows())
        .unwrap_or_default()
}

pub async fn one(session: &Arc<dyn Session>, sql: &str) -> Option<String> {
    rows(session, sql)
        .await
        .into_iter()
        .next()?
        .into_iter()
        .next()?
}

/// The error `sql` fails with.
pub async fn failure(session: &Arc<dyn Session>, sql: &str) -> kerno_core::Error {
    match exec::collect(session.clone(), sql).await {
        Ok(_) => panic!("{sql} ran"),
        Err(error) => error,
    }
}

/// The ORA code of an error.
pub fn code(error: &kerno_core::Error) -> Option<String> {
    error.db().and_then(|db| db.code.clone())
}

/// A value as SYSTEM sees it.
pub fn seen(sql: &str) -> Option<String> {
    system()
        .query_row(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .get::<Option<String>>(0)
        .unwrap()
}

/// The session `sid` as the server names it, `sid,serial#`: the server gives
/// a freed SID to the next session, so a session is known by both.
pub fn identity(sid: &str) -> String {
    seen(&format!(
        "SELECT sid || ',' || serial# FROM v$session WHERE sid = {sid}"
    ))
    .unwrap_or_else(|| panic!("no session {sid}"))
}

/// Whether the session `identity` (`sid,serial#`) is no longer on the
/// server (or is being killed): another session that took its SID since
/// does not count.
pub fn gone(identity: &str) -> bool {
    let (sid, serial) = identity.split_once(',').expect("sid,serial#");
    seen(&format!(
        "SELECT MAX(status) FROM v$session WHERE sid = {sid} AND serial# = {serial}"
    ))
    .is_none_or(|status| status == "KILLED")
}

/// Waits until `check` holds, at most `limit`.
pub async fn until(what: &str, limit: std::time::Duration, mut check: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !check() {
        assert!(start.elapsed() < limit, "{what} after {limit:?}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// The session id of `session`, as the server has it.
pub async fn sid(session: &Arc<dyn Session>) -> String {
    one(session, "SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual")
        .await
        .unwrap()
}

/// What the session `sid` is doing, from SYSTEM: its status and event.
pub fn activity(sid: &str) -> String {
    let sql =
        format!("SELECT status || ' ' || event FROM v$session WHERE sid = {sid} AND type = 'USER'");
    match system().query_row(&sql, &[]) {
        Ok(row) => row.get::<Option<String>>(0).unwrap().unwrap_or_default(),
        Err(_) => "GONE".into(),
    }
}
