//! Kerno's SQL Server driver (K88, D-154, D-157), on tiberius-ng: SQL
//! logins, TLS through rustls with ring, streaming with cancel (part S1);
//! the catalog (S2); the dialect, DDL, plans, edits and admin views (S3).

mod admin;
mod connect;
mod ddl;
mod dialect;
mod introspect;
mod plan;
mod session;
mod types;

use std::sync::Arc;

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::{Driver, Engine, Result, Session};

pub use connect::{AUTHENTICATION_OPTION, ENTRA_ID_TOKEN, INSTANCE_OPTION};
pub use dialect::{MODULE_RENAME, MssqlDialect, SCHEMA_RENAME};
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
