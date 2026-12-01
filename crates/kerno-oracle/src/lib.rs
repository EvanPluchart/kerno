//! Kerno's Oracle driver (K89, D-155), on `oracledb`, Oracle's own thin
//! driver (blocking): one owner thread per session, a connect descriptor of
//! Kerno's, streaming with LOBs, a read-only session on 23ai, server
//! messages, Kerno's auto-commit, and Stop (`CANCEL SQL`, or the interrupt
//! marker written by Kerno's relay), the catalog from the `ALL_*` views
//! (part O2), the dialect, DDL through `DBMS_METADATA`, plans and the admin
//! views (O3, D-161).

mod admin;
mod connect;
mod ddl;
mod dialect;
mod introspect;
mod plan;
mod relay;
mod session;
mod types;

use std::sync::Arc;

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::{Driver, Engine, Result, Session};

pub use connect::WALLET_OPTION;
pub use dialect::{
    CreateUser, MASK, NO_CASCADE, NO_RENAME, NewUser, OracleDialect, PACKAGE, READ_ONLY_SESSION,
    RECYCLE_BIN, RENAME_BY_OWNER, TABLESPACES_SQL, UserChange, alter_user_sql, compile_sql,
    create_user_sql, package_ref,
};
pub use session::{OracleSession, WAIT_GRACE, change_expired_password};

/// What an Oracle user reads of its own password's state: its account status
/// (`EXPIRED(GRACE)` in the grace period) and the day it expires (D-178).
pub const PASSWORD_EXPIRY_SQL: &str =
    "SELECT account_status, TO_CHAR(expiry_date, 'YYYY-MM-DD') FROM user_users";
pub use types::CELL_LIMIT;

/// Opens Oracle sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct OracleDriver;

#[async_trait]
impl Driver for OracleDriver {
    fn engines(&self) -> &'static [Engine] {
        &[Engine::Oracle]
    }

    async fn connect(&self, params: &ConnectParams) -> Result<Arc<dyn Session>> {
        Ok(Arc::new(OracleSession::connect(params).await?))
    }
}
