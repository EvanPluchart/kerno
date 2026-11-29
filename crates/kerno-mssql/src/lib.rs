//! Kerno's SQL Server driver (K88, D-154), on tiberius-ng: SQL logins, TLS
//! through rustls with ring, streaming with cancel. The catalog (part S2),
//! the dialect's DDL and plans (S3) are still to come: those methods say
//! `Unsupported`, each marked `S2:` or `S3:`.

mod connect;
mod dialect;
mod session;
mod types;

use std::sync::Arc;

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::{Driver, Engine, Result, Session};

pub use dialect::MssqlDialect;
pub use session::MssqlSession;

/// Opens SQL Server sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct MssqlDriver;

#[async_trait]
impl Driver for MssqlDriver {
    fn engines(&self) -> &'static [Engine] {
        &[Engine::SqlServer]
    }

    async fn connect(&self, params: &ConnectParams) -> Result<Arc<dyn Session>> {
        Ok(Arc::new(MssqlSession::connect(params).await?))
    }
}
