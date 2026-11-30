//! `kerno-cli`: Kerno's command line (`connections`, `schema`, `query`,
//! K83) in a console program. On Windows `kerno.exe` is a windowed program,
//! which a console does not wait for and cannot print from (D-131); this one
//! is built for the console, so scripts get its output, its exit status and
//! Ctrl-C. Elsewhere `kerno` itself takes the same commands.

use std::io::Write as _;
use std::sync::Arc;

fn main() {
    // Run by `ssh` to ask a question for an OpenSSH tunnel: answer, end.
    if let Some(code) = kerno_core::openssh::answer_askpass() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        let _ = writeln!(std::io::stdout(), "kerno {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // Redis's connections are refused in words before a driver is looked
    // for (the command line speaks SQL); its driver is here as everywhere.
    let drivers: [Arc<dyn kerno_core::Driver>; 6] = [
        Arc::new(kerno_postgres::PostgresDriver),
        Arc::new(kerno_mysql::MysqlDriver),
        Arc::new(kerno_sqlite::SqliteDriver),
        Arc::new(kerno_mssql::MssqlDriver),
        Arc::new(kerno_oracle::OracleDriver),
        Arc::new(kerno_redis::RedisDriver),
    ];
    std::process::exit(kerno_core::cli::main(&args, &drivers));
}
