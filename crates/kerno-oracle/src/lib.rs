//! Kerno's Oracle driver (K89, D-155), on `oracledb`, Oracle's own thin
//! driver (blocking): one owner thread per session, a connect descriptor of
//! Kerno's, streaming with LOBs, a read-only session on 23ai, server
//! messages, Kerno's auto-commit, and Stop (`CANCEL SQL`, or the interrupt
//! marker written by Kerno's relay). The catalog (part O2), the dialect's
//! DDL and plans (O3) are still to come: those methods say `Unsupported`,
//! each marked `O2:` or `O3:`.

mod connect;
mod dialect;
mod relay;
mod session;
mod types;

use std::sync::Arc;

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::{Driver, Engine, Result, Session};

pub use dialect::{OracleDialect, READ_ONLY_SESSION};
pub use session::{OracleSession, WAIT_GRACE};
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
