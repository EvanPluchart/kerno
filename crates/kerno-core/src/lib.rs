//! Kerno's engine-neutral core: the driver trait, the value and type model,
//! connection settings, SSH tunnels and SQL helpers. No UI dependency.

pub mod aggregate;
pub mod ai;
pub mod browse;
pub mod cli;
pub mod compare;
pub mod config;
pub mod connector;
pub mod data_compare;
pub mod dbeaver;
pub mod dialect;
pub mod driver;
pub mod editable;
pub mod environment;
pub mod erd;
pub mod error;
pub mod exec;
pub mod export;
pub mod export_file;
pub mod find;
pub mod format;
pub mod home;
pub mod import;
pub mod instance;
pub mod keyvalue;
pub mod links;
pub mod local_path;
pub mod local_time;
pub mod maintenance;
pub mod openssh;
pub mod password;
pub mod pending;
pub mod plan;
pub mod private;
pub mod result;
pub mod schema;
pub mod schema_doc;
pub mod secrets;
pub mod sort;
pub mod sql;
pub mod ssh;
pub mod storage;
pub mod table_draft;
pub mod test_data;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod tls;
pub mod tnsnames;
pub mod tools;
pub mod transfer;
pub mod update;
pub mod vim;
pub mod xlsx;

/// Makes ring rustls's process default, once, before any TLS. Every crate of
/// the workspace that speaks TLS uses ring; a client library that builds its
/// configuration from the process default (`mysql_async`, `tiberius-ng`,
/// `oracledb`, `ureq`) finds it set, and none falls back to another provider
/// (D-068, K88). Since `oracledb` (K89, D-155) rustls also holds aws-lc in
/// any build that has the Oracle driver, and a bare
/// `rustls::ClientConfig::builder()` panics there unless a default is set. The
/// app calls it at start; drivers call it before they connect, for their tests
/// and the command line. Harmless when a default is already installed.
pub fn install_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

pub use config::{
    ConnectParams, ConnectionConfig, Engine, Secret, Secrets, SshAuth, SshClient, SshConfig,
    TlsConfig, TlsMode,
};
pub use connector::{Connector, HostKeyStore};
pub use dialect::{Dialect, IsolationLevel};
pub use driver::{AdminView, Driver, Session, TxState};
pub use error::{DbError, Described, Error, Result, describe};
pub use exec::{ExecEvent, ExecSink, Execution, Notice, RowDemand, RowLimit};
pub use plan::{Plan, PlanNode};
pub use result::{BatchBuilder, Column, ColumnOrigin, ResultStore, RowBatch, TypeKind};
