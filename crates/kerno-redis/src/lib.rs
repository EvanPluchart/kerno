//! Kerno's Redis and Valkey driver (K90, D-162), on the `redis` crate's
//! async client: Kerno's own TCP or tunnel stream and its own TLS (ring),
//! no response timeout, one connection per database in use and one per
//! console, the server's kind and version from `HELLO`, its command table
//! read once and every command checked against it on the arguments sent,
//! and Stop from a side connection. The app's Redis surface (parts R2 to
//! R5 of M13) is `crates/kerno/src/redis/`.

#[cfg(test)]
mod classify_tests;
mod connect;
mod console;
mod dialect;
mod session;
mod value;

use std::sync::Arc;

use async_trait::async_trait;
use kerno_core::config::ConnectParams;
use kerno_core::{Driver, Engine, Result, Session};

pub use console::RedisConsole;
pub use dialect::RedisDialect;
pub use session::RedisSession;

/// Opens Redis and Valkey sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct RedisDriver;

#[async_trait]
impl Driver for RedisDriver {
    fn engines(&self) -> &'static [Engine] {
        &[Engine::Redis]
    }

    async fn connect(&self, params: &ConnectParams) -> Result<Arc<dyn Session>> {
        Ok(Arc::new(RedisSession::connect(params).await?))
    }
}
