//! `kerno connections`, `kerno schema` and `kerno query` (K83), run as the
//! built binary against the test servers and SQLite files made here. Each
//! run has its own data folder, file secret store and home: the keychain,
//! the user's data and `~/.pgpass` are never reached. Every command is put
//! first, so no run opens a window.

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kerno_core::config::{ConnectionConfig, Engine, Secret, Secrets};
use kerno_core::environment::PRODUCTION;
use kerno_core::secrets::{FileSecretStore, save_secrets};
use kerno_core::storage::{AppPaths, SETTINGS_KEY, Storage};
use kerno_core::testing::{self, DB_PASSWORD};
use kerno_core::{Driver, Session, exec};
use serde_json::Value;

/// The longest a run of the binary may take before it is stopped.
const RUN_LIMIT: Duration = Duration::from_secs(60);

const SERVERS: [Engine; 3] = [Engine::Postgres, Engine::MySql, Engine::MariaDb];

/// A data folder, a file secret store and a home of the test's own.
struct Home {
    dir: tempfile::TempDir,
}

/// What a run of the binary did.
#[derive(Debug)]
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {self:?}"))
    }

    fn ok(self) -> Self {
        assert_eq!(self.code, 0, "{self:?}");
        self
    }

    fn failed(self, code: i32, says: &str) -> Self {
        assert_eq!(self.code, code, "{self:?}");
        assert!(
            self.stderr.contains(says),
            "stderr lacks {says:?}: {self:?}"
        );
        self
    }
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn paths(&self) -> AppPaths {
        AppPaths::under(self.dir.path().join("data"))
    }

    /// Saves `config` with `password` in the file store; returns its id.
    fn save(&self, config: &ConnectionConfig, password: Option<&str>) -> String {
        let paths = self.paths();
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let storage = Storage::open(&paths.database()).unwrap();
        let id = storage.save_connection(None, config).unwrap();
        if let Some(password) = password {
            let secrets = Secrets {
                password: Some(Secret::new(password)),
                ..Secrets::default()
            };
            save_secrets(&FileSecretStore::new(&paths.data_dir), &id, &secrets).unwrap();
        }
        id
    }

    /// The test server of `engine`, saved under `name` with its password.
    fn server(&self, engine: Engine, name: &str) -> String {
        let config = ConnectionConfig {
            name: name.into(),
            ..testing::config(engine)
        };
        self.save(&config, Some(DB_PASSWORD))
    }

    /// A SQLite file of this home, saved under `name`.
    fn sqlite(&self, name: &str) -> PathBuf {
        // Windows takes no control character in a file name; the connection keeps its name.
        let stem = if cfg!(windows) {
            name.replace(char::is_control, "_")
        } else {
            name.to_string()
        };
        let file = self.dir.path().join(format!("{stem}.sqlite"));
        kerno_sqlite::new_database_file(&file).unwrap();
        let config = ConnectionConfig {
            name: name.into(),
            file: Some(file.clone()),
            ..ConnectionConfig::new(Engine::Sqlite)
        };
        self.save(&config, None);
        file
    }

    fn start(&self, program: &str, args: &[&str], stdin: Option<&str>) -> Child {
        let home = self.dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut command = Command::new(program);
        command
            .args(args)
            .env("KERNO_DATA_DIR", self.paths().data_dir)
            .env("KERNO_SECRET_STORE", "file")
            .env("KERNO_NO_UPDATE_CHECK", "1")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env_remove("PGPASSFILE")
            .env_remove("KERNO_SSH_CONFIG")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(text) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        child
    }

    fn run(&self, args: &[&str]) -> Run {
        finish(self.start(env!("CARGO_BIN_EXE_kerno"), args, None))
    }

    fn run_with_stdin(&self, args: &[&str], stdin: &str) -> Run {
        finish(self.start(env!("CARGO_BIN_EXE_kerno"), args, Some(stdin)))
    }
}

/// Waits for `child`, at most [`RUN_LIMIT`]: past it the child is stopped
/// (by its own handle) and the test fails.
fn finish(mut child: Child) -> Run {
    let read = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let stdout = read(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let stderr = read(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > RUN_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("kerno ran longer than {RUN_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Run {
        code: status.code().unwrap_or(-1),
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    }
}

fn driver(engine: Engine) -> Arc<dyn Driver> {
    match engine {
        Engine::Postgres => Arc::new(kerno_postgres::PostgresDriver),
        Engine::MySql | Engine::MariaDb => Arc::new(kerno_mysql::MysqlDriver),
        Engine::Sqlite => Arc::new(kerno_sqlite::SqliteDriver),
        Engine::SqlServer => Arc::new(kerno_mssql::MssqlDriver),
        Engine::Oracle => Arc::new(kerno_oracle::OracleDriver),
        Engine::Redis => unreachable!("Redis is not among these tests' servers"),
    }
}

/// Runs `sql` on the test server of `engine` directly, past the command
/// line (which refuses `DROP`).
fn on_server(engine: Engine, sql: &str) -> Vec<Vec<Option<String>>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let session: Arc<dyn Session> = driver(engine)
            .connect(&testing::params(engine))
            .await
            .unwrap();
        let collected = exec::collect(session.clone(), sql).await.unwrap();
        session.close().await;
        collected
            .results
            .first()
            .map(|result| result.rows())
            .unwrap_or_default()
    })
}

/// A scratch table (or sequence), dropped when the test ends, also when it
/// fails.
struct Scratch {
    engine: Engine,
    drop: String,
}

impl Scratch {
    fn new(engine: Engine, name: &'static str) -> Self {
        Self::of(engine, "TABLE", name)
    }

    fn of(engine: Engine, kind: &str, name: &'static str) -> Self {
        assert!(name.starts_with("kerno_test_k83_"));
        let drop = format!("DROP {kind} IF EXISTS {name}");
        on_server(engine, &drop);
        Self { engine, drop }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        on_server(self.engine, &self.drop);
    }
}

/// The engines whose test server is up (and the lock on them taken).
fn servers() -> Vec<Engine> {
    let up: Vec<Engine> = SERVERS
        .into_iter()
        .filter(|engine| testing::available(*engine))
        .collect();
    if !up.is_empty() {
        testing::exclusive_run();
    }
    up
}

/// Active statements on the PostgreSQL test server whose text holds
/// `marker`, other than the one asking.
fn active_with(marker: &str) -> usize {
    on_server(
        Engine::Postgres,
        &format!(
            "SELECT count(*) FROM pg_stat_activity WHERE state = 'active' \
             AND pid <> pg_backend_pid() AND query LIKE '%{marker}%'"
        ),
    )[0][0]
        .as_deref()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn connections_are_listed_without_a_secret() {
    let home = Home::new();
    let mut shop = ConnectionConfig {
        name: "Shop".into(),
        group: Some("Clients/Shop".into()),
        read_only: true,
        environment: PRODUCTION.into(),
        ..testing::config(Engine::Postgres)
    };
    shop.options
        .insert("sslpassword".into(), "k83_option_secret".into());
    shop.password_source = kerno_core::config::PasswordSource::Command {
        program: "op".into(),
        args: vec!["read".into(), "k83_command_secret".into()],
        timeout_secs: 10,
    };
    let id = home.save(&shop, Some(DB_PASSWORD));
    let file = home.sqlite("Notes");

    let text = home.run(&["connections"]).ok();
    let json = home.run(&["connections", "--json"]).ok();
    for run in [&text, &json] {
        for secret in [DB_PASSWORD, "k83_option_secret", "k83_command_secret"] {
            assert!(
                !run.stdout.contains(secret) && !run.stderr.contains(secret),
                "{run:?}"
            );
        }
    }
    assert!(
        text.stdout.contains("Shop") && text.stdout.contains("read-only"),
        "{text:?}"
    );
    assert!(text.stdout.contains("Production"), "{text:?}");
    let list = json.json();
    let shop = &list[0];
    assert_eq!(shop["name"], "Shop");
    assert_eq!(shop["id"], id.as_str());
    assert_eq!(shop["engine"], "postgres");
    assert_eq!(shop["host"], "127.0.0.1");
    assert_eq!(shop["port"], 55432);
    assert_eq!(shop["database"], "kerno");
    assert_eq!(shop["user"], "kerno");
    assert_eq!(shop["environment"], "production");
    assert_eq!(shop["read_only"], true);
    assert_eq!(shop["folder"], "Clients/Shop");
    assert_eq!(list[1]["file"], file.display().to_string());
    assert_eq!(list[1]["host"], Value::Null);
}

/// The command line never writes Kerno's data: no store made where there is
/// none, an older one refused rather than brought up to date, the store's
/// bytes the same after a run.
#[test]
fn kerno_s_data_is_only_read() {
    let empty = Home::new();
    let listed = empty.run(&["connections"]).ok();
    assert_eq!(listed.stdout, "No saved connections.\n");
    assert!(listed.stderr.contains("has no data in"), "{listed:?}");
    assert!(!empty.paths().data_dir.exists(), "a data folder was made");

    let home = Home::new();
    home.sqlite("Notes");
    let store = home.paths().database();
    let before = std::fs::read(&store).unwrap();
    home.run(&["connections"]).ok();
    home.run(&["query", "Notes", "select 1"]).ok();
    assert_eq!(
        std::fs::read(&store).unwrap(),
        before,
        "the store was written"
    );

    // An older store: refused, as it was, no copy taken.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let params = kerno_core::config::ConnectParams {
            engine: Engine::Sqlite,
            file: Some(store.clone()),
            ..testing::params(Engine::Postgres)
        };
        let session = driver(Engine::Sqlite).connect(&params).await.unwrap();
        let version = exec::collect(session.clone(), "PRAGMA user_version")
            .await
            .unwrap();
        let version: i64 = version.results[0].rows()[0][0]
            .as_deref()
            .unwrap()
            .parse()
            .unwrap();
        exec::collect(
            session.clone(),
            &format!("PRAGMA user_version = {}", version - 1),
        )
        .await
        .unwrap();
        session.close().await;
    });
    let before = std::fs::read(&store).unwrap();
    home.run(&["connections"])
        .failed(1, "must be updated first");
    assert_eq!(std::fs::read(&store).unwrap(), before);
    assert!(!home.paths().data_dir.join("backups").exists());
}

/// A URL that reaches saved connections: one brings its rules and its URL
/// password is the one used (not the saved password command); several are
/// refused, each named.
#[test]
fn a_url_reaching_saved_connections() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    let failing = ConnectionConfig {
        name: "Fails".into(),
        read_only: true,
        password_source: kerno_core::config::PasswordSource::Command {
            program: "false".into(),
            args: Vec::new(),
            timeout_secs: 5,
        },
        ..testing::config(Engine::Postgres)
    };
    home.save(&failing, None);
    let url = format!("postgres://kerno:{DB_PASSWORD}@127.0.0.1:55432/kerno");
    let read = home
        .run(&["query", &url, "select 1 as one", "--format", "csv"])
        .ok();
    assert_eq!(read.stdout, "one\r\n1\r\n");
    // Its rules: read-only refuses --write.
    home.run(&[
        "query",
        &url,
        "insert into kerno_test_k83_none values (1)",
        "--write",
    ])
    .failed(1, "Connection “Fails” is read-only");
    let twin = ConnectionConfig {
        name: "Twin".into(),
        ..testing::config(Engine::Postgres)
    };
    home.save(&twin, Some(DB_PASSWORD));
    let several = home
        .run(&["query", &url, "select 1"])
        .failed(1, "use one of these names");
    assert!(several.stderr.contains("Fails") && several.stderr.contains("Twin"));
    assert!(!several.stderr.contains(DB_PASSWORD), "{several:?}");
}

/// What the command line still says or refuses on what a server lacks or
/// was asked for: MySQL before 5.6.5 has no read-only session (said at each
/// run), a `--database` that does not exist is named, a function on the
/// list is refused on each engine.
#[test]
fn what_a_server_lacks_and_what_acts_outside_the_rows() {
    let home = Home::new();
    for (name, params) in testing::legacy_mysql() {
        let config = ConnectionConfig {
            name: name.into(),
            port: params.port,
            ..testing::config(Engine::MySql)
        };
        home.save(&config, Some(DB_PASSWORD));
        let run = home.run(&["query", name, "select 1"]).ok();
        let said = run.stderr.contains("has no read-only sessions");
        let old = matches!(name, "kerno-mysql51" | "kerno-mysql55");
        assert_eq!(said, old, "{name}: {run:?}");
    }
    for engine in servers() {
        let label = engine.label();
        home.server(engine, label);
        let sleep = match engine {
            Engine::Postgres => "select pg_sleep(0)",
            _ => "select sleep(0)",
        };
        home.run(&["query", label, sleep])
            .failed(1, "sleep(), which acts outside");
        home.run(&["query", label, sleep, "--write"])
            .failed(1, "sleep(), which acts outside");
        let run = home
            .run(&[
                "query",
                label,
                "--database",
                "kerno_test_k83_nowhere",
                "select 1",
            ])
            .failed(1, "kerno_test_k83_nowhere");
        assert!(!run.stderr.contains("“kerno”"), "{label}: {run:?}");
        if engine != Engine::Postgres {
            let shown = home
                .run(&["query", label, "show create table customers"])
                .ok();
            assert!(shown.stdout.contains("CREATE TABLE"), "{label}: {shown:?}");
        }
    }
    home.sqlite("Notes");
    home.run(&["query", "Notes", "select load_extension('x')"])
        .failed(1, "load_extension(), which acts outside");
}

#[test]
fn unknown_and_ambiguous_names_and_usage_errors() {
    let home = Home::new();
    home.sqlite("Twice");
    home.sqlite("twice");
    home.run(&["query", "Nobody", "select 1"])
        .failed(1, "No saved connection is named “Nobody”");
    let ambiguous = home
        .run(&["schema", "TWICE"])
        .failed(1, "Several saved connections are named “TWICE”");
    assert!(ambiguous.stderr.contains("Twice") && ambiguous.stderr.contains("twice"));
    // The exact name wins over the others that differ by case.
    home.run(&["query", "twice", "select 1"]).ok();
    home.run(&["query", "twice"]).failed(2, "give the SQL");
    home.run(&["query", "twice", "select 1", "--format", "xml"])
        .failed(2, "--format is table");
    let help = home.run(&["query", "--help"]).ok();
    assert!(help.stdout.contains("Examples:"), "{help:?}");
    let top = home.run(&["--help"]).ok();
    assert!(top.stdout.contains("kerno connections"), "{top:?}");
}

/// K90 (D-164): Redis is offered in the app, but the command line speaks
/// SQL: a saved Redis connection is listed, and refused in words by
/// `schema` and `query`, by its name and by its URL, before anything
/// connects (the host does not exist).
#[test]
fn a_redis_connection_is_refused_in_words() {
    let home = Home::new();
    let config = ConnectionConfig {
        name: "Cache".into(),
        host: "cache.invalid".into(),
        ..ConnectionConfig::new(Engine::Redis)
    };
    home.save(&config, None);
    let listed = home.run(&["connections"]).ok();
    assert!(listed.stdout.contains("Cache"), "{listed:?}");
    let words = "run SQL only: open Redis connections in the app";
    home.run(&["query", "Cache", "GET k"]).failed(1, words);
    home.run(&["schema", "Cache"]).failed(1, words);
    home.run(&["query", "redis://cache.invalid:6379/0", "GET k"])
        .failed(1, words);
}

#[test]
fn schema_shows_each_level() {
    let home = Home::new();
    for engine in servers() {
        let name = engine.label();
        home.server(engine, name);
        let databases = home.run(&["schema", name, "--json"]).ok().json();
        let kerno = (databases["databases"].as_array().unwrap().iter())
            .find(|database| database["name"] == "kerno")
            .unwrap_or_else(|| panic!("{name}: {databases}"));
        assert_eq!(kerno["default"], true, "{name}");
        let text = home.run(&["schema", name]).ok();
        assert!(text.stdout.contains("default"), "{text:?}");

        let (scope, table) = match engine {
            Engine::Postgres => {
                let schemas = home
                    .run(&["schema", name, "--database", "kerno", "--json"])
                    .ok()
                    .json();
                let names: Vec<&str> = (schemas["schemas"].as_array().unwrap().iter())
                    .filter_map(|schema| schema["name"].as_str())
                    .collect();
                assert!(names.contains(&"shop"), "{schemas}");
                (["--schema", "shop"], "customers")
            }
            _ => {
                // No schemas inside a database: said, and a usage error.
                home.run(&["schema", name, "--schema", "kerno"])
                    .failed(2, "no schemas inside a database");
                (["--database", "kerno"], "customers")
            }
        };
        let mut args = vec!["schema", name, "--json"];
        args.extend(scope);
        let relations = home.run(&args).ok().json();
        let customers = (relations["relations"].as_array().unwrap().iter())
            .find(|relation| relation["name"] == table)
            .unwrap_or_else(|| panic!("{name}: {relations}"));
        assert_eq!(customers["kind"], "table");
        args.extend(["--table", table]);
        let structure = home.run(&args).ok().json();
        let id = (structure["columns"].as_array().unwrap().iter())
            .find(|column| column["name"] == "id")
            .unwrap();
        assert_eq!(id["key"], "primary", "{name}: {structure}");
        assert_eq!(id["nullable"], false);
        assert!(!structure["indexes"].as_array().unwrap().is_empty());
        let text_args: Vec<&str> = args
            .iter()
            .copied()
            .filter(|arg| *arg != "--json")
            .collect();
        let text = home.run(&text_args).ok();
        assert!(
            text.stdout.contains("COLUMN") && text.stdout.contains("primary"),
            "{text:?}"
        );
        let mut missing = args.clone();
        *missing.last_mut().unwrap() = "kerno_test_k83_missing";
        // An unknown table: Kerno's words, or the server's naming it.
        home.run(&missing).failed(1, "kerno_test_k83_missing");
    }
    if testing::available(Engine::Postgres) {
        // The orders' foreign key to the customers.
        let orders = home
            .run(&[
                "schema",
                "PostgreSQL",
                "--schema",
                "shop",
                "--table",
                "orders",
                "--json",
            ])
            .ok()
            .json();
        let key = &orders["foreign_keys"][0];
        assert_eq!(key["references"]["table"], "customers", "{orders}");
        assert_eq!(key["columns"][0], "customer_id");
    }
    // SQLite: its one database, `main`, holds the tables.
    home.sqlite("Notes");
    home.run(&[
        "query",
        "Notes",
        "--write",
        "create table kerno_test_k83_notes (id integer primary key, body text)",
    ])
    .ok();
    let databases = home.run(&["schema", "Notes", "--json"]).ok().json();
    assert_eq!(databases["databases"][0]["name"], "main");
    let relations = home
        .run(&["schema", "Notes", "--database", "main", "--json"])
        .ok()
        .json();
    assert_eq!(relations["relations"][0]["name"], "kerno_test_k83_notes");
    let table = home
        .run(&[
            "schema",
            "Notes",
            "--database",
            "main",
            "--table",
            "kerno_test_k83_notes",
            "--json",
        ])
        .ok()
        .json();
    assert_eq!(table["columns"][1]["name"], "body");
}

/// A row with a NULL and an empty string, then each format.
#[test]
fn every_format_tells_null_from_empty() {
    let home = Home::new();
    let mut targets: Vec<&str> = servers().iter().map(|engine| engine.label()).collect();
    for engine in servers() {
        home.server(engine, engine.label());
    }
    home.sqlite("Notes");
    targets.push("Notes");
    let sql = "select 1 as id, null as missing, '' as blank";
    for name in targets {
        let json = home
            .run(&["query", name, sql, "--format", "json"])
            .ok()
            .json();
        assert_eq!(json["rows"][0]["missing"], Value::Null, "{name}: {json}");
        assert_eq!(json["rows"][0]["blank"], "", "{name}: {json}");
        assert_eq!(json["truncated"], false, "{name}");
        assert_eq!(json["columns"][2]["name"], "blank");
        let ndjson = home.run(&["query", name, sql, "--format", "ndjson"]).ok();
        let row: Value = serde_json::from_str(ndjson.stdout.trim()).unwrap();
        assert_eq!(row["missing"], Value::Null);
        assert_eq!(row["blank"], "");
        let csv = home.run(&["query", name, sql, "--format", "csv"]).ok();
        assert_eq!(csv.stdout, "id,missing,blank\r\n1,,\"\"\r\n", "{name}");
        let tsv = home.run(&["query", name, sql, "--format", "tsv"]).ok();
        assert_eq!(tsv.stdout, "id\tmissing\tblank\n1\t\t\"\"\n", "{name}");
        let table = home.run(&["query", name, sql]).ok();
        let lines: Vec<&str> = table.stdout.lines().collect();
        assert_eq!(lines[0], "id  missing  blank", "{name}");
        assert_eq!(lines[1], "1   NULL", "{name}: {table:?}");
    }
}

/// Ten rows, three shown: said in JSON's field, elsewhere on stderr.
#[test]
fn the_row_cap_is_said() {
    let home = Home::new();
    let mut targets: Vec<&str> = servers().iter().map(|engine| engine.label()).collect();
    for engine in servers() {
        home.server(engine, engine.label());
    }
    home.sqlite("Notes");
    targets.push("Notes");
    let sql = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 10) \
               select i from n";
    for name in targets {
        let json = home
            .run(&["query", name, sql, "--format", "json", "--max-rows", "3"])
            .ok()
            .json();
        assert_eq!(json["rows"].as_array().unwrap().len(), 3, "{name}: {json}");
        assert_eq!(json["truncated"], true, "{name}");
        assert_eq!(json["row_count"], 3);
        let csv = home
            .run(&["query", name, sql, "--format", "csv", "--max-rows=3"])
            .ok();
        assert_eq!(csv.stdout.lines().count(), 4, "{name}: {csv:?}");
        assert!(
            csv.stderr.contains("only the first 3 rows"),
            "{name}: {csv:?}"
        );
        let all = home
            .run(&["query", name, sql, "--format", "csv", "--max-rows", "10"])
            .ok();
        assert_eq!(all.stdout.lines().count(), 11, "{name}");
        assert!(all.stderr.is_empty(), "{name}: {all:?}");
    }
}

#[test]
fn writes_need_write_and_destruction_is_refused() {
    let home = Home::new();
    let mut targets: Vec<(Option<Engine>, &str)> = Vec::new();
    for engine in servers() {
        home.server(engine, engine.label());
        targets.push((Some(engine), engine.label()));
    }
    home.sqlite("Notes");
    targets.push((None, "Notes"));
    const TABLE: &str = "kerno_test_k83_write";
    for (engine, name) in targets {
        let _scratch = engine.map(|engine| Scratch::new(engine, TABLE));
        let create = format!("create table {TABLE} (id int primary key, note varchar(20))");
        home.run(&["query", name, &create])
            .failed(1, "only reads, and `kerno query` runs read-only");
        home.run(&["query", name, &create, "--write"]).ok();
        let insert = format!("insert into {TABLE} (id, note) values (1, 'one'), (2, 'two')");
        home.run(&["query", name, &insert])
            .failed(1, "Add --write to run it");
        let inserted = home.run(&["query", name, &insert, "--write"]).ok();
        assert_eq!(inserted.stdout, "2 rows affected.\n", "{name}");
        let read = home
            .run(&[
                "query",
                name,
                &format!("select note from {TABLE} order by id"),
                "--format",
                "csv",
            ])
            .ok();
        assert_eq!(read.stdout, "note\r\none\r\ntwo\r\n", "{name}");
        for destructive in [
            format!("delete from {TABLE}"),
            format!("update {TABLE} set note = 'x'"),
            format!("drop table {TABLE}"),
            format!("truncate table {TABLE}"),
        ] {
            // SQLite has no TRUNCATE; the refusal comes first all the same.
            home.run(&["query", name, &destructive, "--write"])
                .failed(1, "can remove data for good");
        }
        let still = home
            .run(&[
                "query",
                name,
                &format!("select count(*) as n from {TABLE}"),
                "--format",
                "csv",
            ])
            .ok();
        assert_eq!(still.stdout, "n\r\n2\r\n", "{name}");
        home.run(&[
            "query",
            name,
            &format!("select 1; delete from {TABLE} where id = 1"),
        ])
        .failed(1, "holds 2 statements");
        home.run(&[
            "query",
            name,
            &format!("delete from {TABLE} where id = 1"),
            "--write",
        ])
        .ok();
    }
}

/// With --write, what changes rows is counted in a transaction: past
/// --max-changes it is rolled back and refused, saying how many; within it,
/// kept, JSON saying `rows_changed`. On MySQL and MariaDB a table that cannot
/// roll back, a view, and CREATE TABLE … SELECT are refused before they run.
#[test]
fn changes_past_the_limit_are_rolled_back() {
    let home = Home::new();
    let mut targets: Vec<(Option<Engine>, String)> = Vec::new();
    for engine in servers() {
        home.server(engine, engine.label());
        targets.push((Some(engine), engine.label().to_string()));
    }
    home.sqlite("Notes");
    targets.push((None, "Notes".into()));
    const TABLE: &str = "kerno_test_k83_changes";
    const COPY: &str = "kerno_test_k83_changes_copy";
    for (engine, name) in &targets {
        let name = name.as_str();
        let _scratch = engine.map(|engine| Scratch::new(engine, TABLE));
        let _copy = engine.map(|engine| Scratch::new(engine, COPY));
        let _made = engine.map(|engine| Scratch::new(engine, "kerno_test_k83_changes_copy_2"));
        let run = |args: &[&str]| home.run(&[&["query", name], args].concat());
        run(&[
            &format!("create table {TABLE} (id int primary key, a int)"),
            "--write",
        ])
        .ok();
        let values: Vec<String> = (1..=150).map(|id| format!("({id}, 0)")).collect();
        let fill = format!("insert into {TABLE} values {}", values.join(", "));
        // 150 rows listed: past the default cap of 100, refused before it runs.
        run(&[&fill, "--write"]).failed(1, "lists 150 rows");
        run(&[&fill, "--write", "--max-changes", "150"]).ok();
        let total = || {
            run(&[
                &format!("select sum(a) as s, count(*) as n from {TABLE}"),
                "--format",
                "csv",
            ])
            .ok()
            .stdout
        };
        let untouched = total();
        assert_eq!(untouched, "s,n\r\n0,150\r\n", "{name}");
        let every = format!("update {TABLE} set a = 1 where id > 0");
        let refused = run(&[&every, "--write"])
            .failed(1, "changed 150 rows, more than --max-changes allows (100)");
        assert!(
            refused.stderr.contains("--max-changes 150"),
            "{name}: {refused:?}"
        );
        assert_eq!(total(), untouched, "{name}: the change was kept");
        // Asked for: kept, and said.
        let kept = run(&[
            &every,
            "--write",
            "--max-changes",
            "150",
            "--format",
            "json",
        ])
        .ok();
        assert_eq!(kept.json()["rows_changed"], 150, "{name}: {kept:?}");
        assert_eq!(total(), "s,n\r\n150,150\r\n", "{name}");
        // A dry run: --max-changes 0 says how many, keeps none.
        run(&[
            &format!("delete from {TABLE} where id <= 5"),
            "--write",
            "--max-changes",
            "0",
        ])
        .failed(1, "changed 5 rows");
        run(&[&format!("delete from {TABLE} where id <= 5"), "--write"]).ok();
        let copy = format!("insert into {COPY} select * from {TABLE}");
        let create_copy = format!("create table {COPY} (id int primary key, a int)");
        run(&[&create_copy, "--write"]).ok();
        run(&[&copy, "--write"]).failed(1, "changed 145 rows");
        let copied = run(&[
            &format!("select count(*) as n from {COPY}"),
            "--format",
            "csv",
        ])
        .ok();
        assert_eq!(copied.stdout, "n\r\n0\r\n", "{name}");
        let as_select = format!("create table {COPY}_2 as select * from {TABLE}");
        match engine {
            Some(Engine::MySql | Engine::MariaDb) => {
                run(&[&as_select, "--write"]).failed(1, "CREATE TABLE … SELECT at once");
            }
            _ => {
                run(&[&as_select, "--write"]).failed(1, "changed 145 rows");
                // Rolled back: the table was not made either.
                run(&[&format!("select 1 from {COPY}_2")]).failed(1, "");
            }
        }
    }
    // MySQL and MariaDB: a table that cannot roll back, and a view.
    for engine in servers()
        .into_iter()
        .filter(|engine| *engine != Engine::Postgres)
    {
        let name = engine.label();
        const PLAIN: &str = "kerno_test_k83_myisam";
        const VIEW: &str = "kerno_test_k83_view";
        let _plain = Scratch::new(engine, PLAIN);
        let _view = Scratch::of(engine, "VIEW", VIEW);
        on_server(
            engine,
            &format!("CREATE TABLE {PLAIN} (id int primary key, a int) ENGINE=MyISAM"),
        );
        on_server(
            engine,
            &format!("INSERT INTO {PLAIN} VALUES (1, 0), (2, 0)"),
        );
        on_server(
            engine,
            &format!("CREATE VIEW {VIEW} AS SELECT id, a FROM {PLAIN}"),
        );
        for target in [PLAIN, VIEW] {
            home.run(&[
                "query",
                name,
                &format!("update {target} set a = 1 where id = 1"),
                "--write",
            ])
            .failed(1, "could not be undone");
        }
        let rows = on_server(engine, &format!("SELECT sum(a) FROM {PLAIN}"));
        assert_eq!(rows[0][0].as_deref(), Some("0"), "{name}");
        // An INSERT … VALUES is not counted: it runs on such a table.
        home.run(&[
            "query",
            name,
            &format!("insert into {PLAIN} values (3, 0)"),
            "--write",
        ])
        .ok();
    }
}

/// The review of 720143e: what the deny-list and the counted writes must
/// read whole or refuse. A name written with escapes, a call after `ON`, an
/// INSERT whose query is in brackets, a CREATE TABLE … AS (…), a MyISAM
/// table in brackets.
#[test]
fn what_the_guard_cannot_read_whole_is_refused() {
    let home = Home::new();
    let up = servers();
    if up.contains(&Engine::Postgres) {
        let engine = Engine::Postgres;
        home.server(engine, "pg");
        const TABLE: &str = "kerno_test_k83_whole";
        let _scratch = Scratch::new(engine, TABLE);
        let _made = Scratch::new(engine, "kerno_test_k83_whole_made");
        on_server(
            engine,
            &format!("CREATE TABLE {TABLE} (id int primary key, a int)"),
        );
        for sql in [
            "select U&\"pg\\005Fsleep\"(0)",
            "select U&\"pg!005Fsleep\" UESCAPE '!' (0)",
        ] {
            home.run(&["query", "pg", sql])
                .failed(1, "written with escapes");
        }
        home.run(&[
            "query",
            "pg",
            "select 1 as hit from (select 1) a join (select 1) b on pg_sleep(0)::text = ''",
        ])
        .failed(1, "calls pg_sleep()");
        let count = || on_server(engine, &format!("SELECT count(*) FROM {TABLE}"))[0][0].clone();
        let bracketed = format!("insert into {TABLE} (select g, 0 from generate_series(1, 150) g)");
        home.run(&["query", "pg", &bracketed, "--write"])
            .failed(1, "changed 150 rows");
        assert_eq!(count().as_deref(), Some("0"));
        let made =
            "create table kerno_test_k83_whole_made as (select g from generate_series(1, 150) g)";
        home.run(&["query", "pg", made, "--write"])
            .failed(1, "changed 150 rows");
        home.run(&["query", "pg", "select 1 from kerno_test_k83_whole_made"])
            .failed(1, "");
    }
    for engine in up.into_iter().filter(|engine| *engine != Engine::Postgres) {
        let name = engine.label();
        home.server(engine, name);
        const PLAIN: &str = "kerno_test_k83_whole_myisam";
        const OTHER: &str = "kerno_test_k83_whole_other";
        let _plain = Scratch::new(engine, PLAIN);
        let _other = Scratch::new(engine, OTHER);
        on_server(
            engine,
            &format!("CREATE TABLE {PLAIN} (id int primary key, a int) ENGINE=MyISAM"),
        );
        on_server(
            engine,
            &format!("INSERT INTO {PLAIN} VALUES (1, 0), (2, 0)"),
        );
        on_server(
            engine,
            &format!("CREATE TABLE {OTHER} (id int primary key) ENGINE=InnoDB"),
        );
        on_server(engine, &format!("INSERT INTO {OTHER} VALUES (1)"));
        let hidden =
            format!("update {OTHER} join ({PLAIN}) on true set {PLAIN}.a = 1 where {PLAIN}.id > 0");
        home.run(&["query", name, &hidden, "--write"])
            .failed(1, "does not read");
        // A table the server does not know is refused by its own reading
        // first, before Kerno's look-up would refuse it.
        let missing = "update kerno_test_k83_whole_nowhere set a = 1 where id = 1";
        home.run(&["query", name, missing, "--write"])
            .failed(1, "refused this statement");
        let rows = on_server(engine, &format!("SELECT sum(a) FROM {PLAIN}"));
        assert_eq!(rows[0][0].as_deref(), Some("0"), "{name}");
        home.run(&[
            "query",
            name,
            "select 1 from (select 1) a join (select 1) b on sleep(0) = 0",
        ])
        .failed(1, "calls sleep()");
    }
}

/// A function that writes, which the client cannot see: the server's
/// read-only session refuses it, with `--write` too, since a read never
/// opens a session that writes.
#[test]
fn the_session_is_read_only_on_the_server() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    home.server(Engine::Postgres, "pg");
    let shown = home
        .run(&[
            "query",
            "pg",
            "show transaction_read_only",
            "--format",
            "csv",
        ])
        .ok();
    assert_eq!(shown.stdout, "transaction_read_only\r\non\r\n");
    let _scratch = Scratch::of(Engine::Postgres, "SEQUENCE", "kerno_test_k83_seq");
    on_server(Engine::Postgres, "CREATE SEQUENCE kerno_test_k83_seq");
    // `nextval` itself is on the command line's list...
    let next = "select nextval('kerno_test_k83_seq') as n";
    home.run(&["query", "pg", next, "--write"])
        .failed(1, "calls nextval()");
    // ...but a function of the database's own that calls it is not: the
    // server's read-only session refuses it, with --write too.
    let _function = Scratch::of(Engine::Postgres, "FUNCTION", "kerno_test_k83_bump");
    on_server(
        Engine::Postgres,
        "CREATE FUNCTION kerno_test_k83_bump() RETURNS bigint LANGUAGE sql \
         AS $$ SELECT nextval('kerno_test_k83_seq') $$",
    );
    let bump = "select kerno_test_k83_bump() as n";
    home.run(&["query", "pg", bump])
        .failed(1, "read-only transaction");
    home.run(&["query", "pg", bump, "--write"])
        .failed(1, "read-only transaction");
    let untouched = "select last_value as n, is_called from kerno_test_k83_seq";
    let read = home
        .run(&["query", "pg", untouched, "--format", "csv"])
        .ok();
    assert_eq!(read.stdout, "n,is_called\r\n1,f\r\n");
}

/// MySQL and MariaDB: the session is read-only on the server too, for a
/// read with `--write` as well; only a write opens one that writes.
#[test]
fn mysql_sessions_are_read_only_on_the_server() {
    let home = Home::new();
    for engine in servers() {
        if engine == Engine::Postgres {
            continue;
        }
        let name = engine.label();
        home.server(engine, name);
        let sql = "select @@session.transaction_read_only as ro";
        let read = home.run(&["query", name, sql, "--format", "csv"]).ok();
        assert_eq!(read.stdout, "ro\r\n1\r\n", "{name}");
        let write = home
            .run(&["query", name, sql, "--format", "csv", "--write"])
            .ok();
        assert_eq!(write.stdout, "ro\r\n1\r\n", "{name}");
        const TABLE: &str = "kerno_test_k83_rw";
        let _scratch = Scratch::new(engine, TABLE);
        on_server(engine, &format!("CREATE TABLE {TABLE} (ro int)"));
        let insert = format!("insert into {TABLE} values (@@session.transaction_read_only)");
        home.run(&["query", name, &insert, "--write"]).ok();
        let written = format!("select ro from {TABLE}");
        let written = home.run(&["query", name, &written, "--format", "csv"]).ok();
        assert_eq!(written.stdout, "ro\r\n0\r\n", "{name}");
    }
}

/// The command line's second line, below Kerno's reading of the text: the
/// server itself reads it first and refuses more than one statement
/// (`Session::one_statement`), running nothing, a single statement included.
#[test]
fn the_server_takes_one_statement_and_runs_none() {
    const TABLE: &str = "kerno_test_k83_one";
    let home = Home::new();
    let file = home.sqlite("Notes");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // A server's fields, which the file engine ignores.
    let lite = kerno_core::config::ConnectParams {
        engine: Engine::Sqlite,
        file: Some(file),
        ..testing::params(Engine::Postgres)
    };
    let mut targets = vec![(Engine::Sqlite, lite)];
    targets.extend(
        servers()
            .into_iter()
            .map(|engine| (engine, testing::params(engine))),
    );
    for (engine, params) in targets {
        let _scratch = (engine != Engine::Sqlite).then(|| Scratch::new(engine, TABLE));
        let session = runtime.block_on(driver(engine).connect(&params)).unwrap();
        let run = |sql: &str| {
            runtime
                .block_on(exec::collect(session.clone(), sql))
                .unwrap()
        };
        let check = |sql: &str| runtime.block_on(session.one_statement(sql));
        let count = || run(&format!("SELECT count(*) FROM {TABLE}")).results[0].rows();
        run(&format!("CREATE TABLE {TABLE} (id int)"));
        let insert = format!("INSERT INTO {TABLE} VALUES (1)");
        assert!(check(&insert).unwrap_or_else(|error| panic!("{engine:?}: {error}")));
        assert!(check(&format!("{insert} -- the end")).unwrap());
        for two in [format!("{insert}; {insert}"), format!("SELECT 1; {insert}")] {
            assert!(!check(&two).unwrap(), "{engine:?}: {two}");
        }
        // A mistake in one statement is not "several": the server says why.
        assert!(check("SELECT FROM WHERE 1 +").is_err(), "{engine:?}");
        // What it costs, on this computer (D-152 gives the numbers).
        let started = Instant::now();
        for _ in 0..50 {
            assert!(check(&format!("SELECT id FROM {TABLE} WHERE id > 0")).unwrap());
        }
        let each = started.elapsed() / 50;
        eprintln!("one_statement on {engine:?}: {each:?} each");
        assert!(each < Duration::from_millis(50), "{engine:?}: {each:?}");
        assert_eq!(
            count(),
            vec![vec![Some("0".to_string())]],
            "{engine:?}: it ran"
        );
        runtime.block_on(session.close());
    }
}

/// What a server runs or reads otherwise than Kerno's reading of the text
/// (review of K83): a comment MySQL runs, a `--` that a control character
/// ends, a `DELIMITER`, a quote that `NO_BACKSLASH_ESCAPES` does not
/// escape, a SQLite pragma that sets in brackets.
#[test]
fn what_a_server_reads_otherwise_is_refused() {
    let home = Home::new();
    const TABLE: &str = "kerno_test_k83_otherwise";
    let rows = |engine| on_server(engine, &format!("SELECT id, a FROM {TABLE} ORDER BY id"));
    for engine in servers() {
        if engine == Engine::Postgres {
            continue;
        }
        let name = engine.label();
        home.server(engine, name);
        let plain = ConnectionConfig {
            name: format!("{name} plain"),
            options: [("sql_mode".to_string(), "NO_BACKSLASH_ESCAPES".to_string())].into(),
            ..testing::config(engine)
        };
        home.save(&plain, Some(DB_PASSWORD));
        let _scratch = Scratch::new(engine, TABLE);
        // What the `DELIMITER` below would rename it to.
        let _renamed = Scratch::new(engine, "kerno_test_k83_otherwise_2");
        on_server(
            engine,
            &format!("CREATE TABLE {TABLE} (id int primary key, a int)"),
        );
        on_server(
            engine,
            &format!("INSERT INTO {TABLE} VALUES (1, 0), (2, 0), (3, 0)"),
        );
        let before = rows(engine);
        for (sql, says) in [
            (
                format!("update {TABLE} set a = 1 /*! where 1 = 1 */"),
                "comment the server runs",
            ),
            (
                format!("update {TABLE} set a = 1 where id = 1 /*!50000 or 1 = 1 */"),
                "comment the server runs",
            ),
            (
                format!("update {TABLE} set a = 9 --\u{b} where id = 3"),
                // The comment MySQL reads is Kerno's too now (K86): no WHERE is left.
                "can remove data for good",
            ),
            (
                format!(
                    "DELIMITER //\ninsert into {TABLE} values (4, 0); rename table {TABLE} to {TABLE}_2 //"
                ),
                "holds 2 statements",
            ),
        ] {
            home.run(&["query", name, &sql, "--write"]).failed(1, says);
        }
        // Without --write, on a session whose quotes the backslash does not
        // escape: the rest of the text would run, read-write.
        let hidden = format!(
            "select 'a\\'; set session transaction read write; delete from {TABLE} where id = 2; -- '"
        );
        let plain = format!("{name} plain");
        // The classifier reads it every way the session's settings allow
        // (K86) and sees the write before the split sees three statements.
        home.run(&["query", &plain, &hidden])
            .failed(1, "only reads");
        home.run(&["query", &plain, &hidden, "--write"])
            .failed(1, "cannot tell what this statement changes");
        assert_eq!(rows(engine), before, "{name}");
    }
    if servers().contains(&Engine::Postgres) {
        let engine = Engine::Postgres;
        home.server(engine, "pg");
        let _scratch = Scratch::new(engine, TABLE);
        on_server(
            engine,
            &format!("CREATE TABLE {TABLE} (id int primary key, a int)"),
        );
        on_server(
            engine,
            &format!("INSERT INTO {TABLE} VALUES (1, 0), (2, 0), (3, 0)"),
        );
        let before = rows(engine);
        // PostgreSQL ends `--` at a carriage return: `or 1 = 1` is SQL there.
        let widened = format!("update {TABLE} set a = 7 where id = 3 -- x\r or 1 = 1\n and id > 0");
        home.run(&["query", "pg", &widened, "--write"])
            .failed(1, "control character");
        assert_eq!(rows(engine), before);
        // The server reads every statement before it runs.
        home.run(&["query", "pg", "select 1 +"])
            .failed(1, "refused this statement before it ran");
        // A file with Windows line ends runs.
        let script = home.dir.path().join("windows.sql");
        let text =
            format!("-- the rows\r\nselect count(*) as n -- all of them\r\nfrom {TABLE}\r\n");
        std::fs::write(&script, text).unwrap();
        let counted = home
            .run(&[
                "query",
                "pg",
                "--file",
                script.to_str().unwrap(),
                "--format",
                "csv",
            ])
            .ok();
        assert_eq!(counted.stdout, "n\r\n3\r\n");
    }
    let file = home.sqlite("Notes");
    for setter in ["pragma user_version(5)", "pragma main.schema_version(99)"] {
        home.run(&["query", "Notes", setter, "--write"])
            .failed(1, "cannot tell what this statement changes");
    }
    let version = home
        .run(&["query", "Notes", "pragma user_version", "--format", "csv"])
        .ok();
    assert_eq!(version.stdout, "user_version\r\n0\r\n");
    home.run(&["query", "Notes", "pragma table_info(t)"]).ok();
    assert!(file.exists());
}

/// The command line's guard, through the binary: what it cannot tell is
/// refused before anything is sent (F1 of the review, D-149).
#[test]
fn what_kerno_cannot_tell_is_refused() {
    let home = Home::new();
    home.sqlite("Notes");
    for (sql, without, with) in [
        (
            "call p()",
            "only reads",
            "cannot tell what this statement changes",
        ),
        (
            "with d as (delete from t where id = 1 returning *) select * from d",
            "only reads",
            "cannot tell what this statement changes",
        ),
        (
            "select * from t for update",
            "only reads",
            "cannot tell what this statement changes",
        ),
        (
            "begin",
            "only reads",
            "cannot tell what this statement changes",
        ),
        (
            "pragma journal_mode = off",
            "only reads",
            "cannot tell what this statement changes",
        ),
        (
            "delete from t where 1 = 1",
            "only reads",
            "holds for every row",
        ),
        (
            "update t set a = 1 where id = id",
            "only reads",
            "holds for every row",
        ),
    ] {
        home.run(&["query", "Notes", sql]).failed(1, without);
        home.run(&["query", "Notes", sql, "--write"])
            .failed(1, with);
    }
    home.run(&["query", "Notes", "pragma table_list"]).ok();
}

/// Nothing a value, a column name, a server's message or a connection's
/// name holds reaches the terminal raw (F2 of the review).
#[test]
fn control_characters_never_reach_the_terminal() {
    let raw = |text: &str| {
        text.chars().any(|c| {
            matches!(c, '\u{0}'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    };
    let home = Home::new();
    home.sqlite("Notes\u{1b}]0;title\u{7}");
    let listed = home.run(&["connections"]).ok();
    assert!(!raw(&listed.stdout), "{listed:?}");
    assert!(
        listed.stdout.contains("Notes\\x1b]0;title\\x07"),
        "{listed:?}"
    );
    let sql = "select char(27) || '[2J' || char(0) || char(127) || char(8238) as \"x\u{1b}[31m\"";
    for format in ["table", "tsv", "json", "ndjson"] {
        let run = home
            .run(&["query", "Notes\u{1b}]0;title\u{7}", sql, "--format", format])
            .ok();
        assert!(!raw(&run.stdout) && !raw(&run.stderr), "{format}: {run:?}");
    }
    let json = home
        .run(&["query", "Notes\u{1b}]0;title\u{7}", sql, "--format", "json"])
        .ok()
        .json();
    assert_eq!(
        json["rows"][0]["x\u{1b}[31m"],
        "\u{1b}[2J\u{0}\u{7f}\u{202e}"
    );
    if servers().contains(&Engine::Postgres) {
        home.server(Engine::Postgres, "pg");
        // The server quotes the bad value in its message.
        let failed = home
            .run(&["query", "pg", "select E'\\x1b[2J\\x1b]0;x\\x07'::int"])
            .failed(1, "invalid input syntax");
        assert!(!raw(&failed.stderr), "{failed:?}");
        assert!(failed.stderr.contains("\\x1b[2J"), "{failed:?}");
    }
}

#[test]
fn read_only_and_production_refuse_write() {
    let home = Home::new();
    let read_only = ConnectionConfig {
        name: "Locked".into(),
        read_only: true,
        ..testing::config(Engine::Postgres)
    };
    home.save(&read_only, Some(DB_PASSWORD));
    let production = ConnectionConfig {
        name: "Live".into(),
        environment: PRODUCTION.into(),
        ..testing::config(Engine::Postgres)
    };
    home.save(&production, Some(DB_PASSWORD));
    let careful = ConnectionConfig {
        name: "Careful".into(),
        environment: "careful".into(),
        ..testing::config(Engine::Postgres)
    };
    home.save(&careful, Some(DB_PASSWORD));
    let storage = Storage::open(&home.paths().database()).unwrap();
    let environments = serde_json::json!({ "environments": [{
        "id": "careful", "name": "Careful", "rules": { "confirm_execute": true }
    }]});
    storage.set_setting(SETTINGS_KEY, &environments).unwrap();
    let insert = "insert into kerno_test_k83_never (id) values (1)";
    home.run(&["query", "Locked", insert, "--write"])
        .failed(1, "Connection “Locked” is read-only in Kerno");
    home.run(&["query", "Live", insert, "--write"])
        .failed(1, "environment (Production) asks for a confirmation");
    home.run(&["query", "Careful", insert, "--write"])
        .failed(1, "environment (Careful) asks for a confirmation");
    // Reads still run there, read-only.
    if servers().contains(&Engine::Postgres) {
        for name in ["Locked", "Live", "Careful"] {
            home.run(&["query", name, "select 1"]).ok();
        }
    }
}

#[test]
fn a_timeout_leaves_no_statement_running() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    home.server(Engine::Postgres, "pg");
    let marker = "kerno_test_k83_timeout";
    let _nap = nap("kerno_test_k83_nap_timeout");
    let sql = format!("select kerno_test_k83_nap_timeout(30), '{marker}'");
    let started = Instant::now();
    let child = home.start(
        env!("CARGO_BIN_EXE_kerno"),
        &["query", "pg", &sql, "--timeout", "3"],
        None,
    );
    wait_until_active(marker);
    finish(child).failed(1, "ran past --timeout and was stopped on the server");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(active_with(marker), 0);
}

/// A read with more rows than kept is stopped on the server once the row
/// past the cap arrives: here 3,000 rows of 10 ms each, five kept.
#[test]
fn a_capped_read_is_stopped_on_the_server() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    home.server(Engine::Postgres, "pg");
    let marker = "kerno_test_k83_cap";
    let _nap = nap("kerno_test_k83_nap_cap");
    let sql = format!(
        "select g, kerno_test_k83_nap_cap(0.01), '{marker}' from generate_series(1, 3000) g"
    );
    let started = Instant::now();
    let run = home
        .run(&["query", "pg", &sql, "--max-rows", "5", "--format", "csv"])
        .ok();
    assert_eq!(run.stdout.lines().count(), 6, "{run:?}");
    assert!(run.stderr.contains("only the first 5 rows"), "{run:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(active_with(marker), 0);
}

/// A function of the test's own that waits on the PostgreSQL server, as long
/// as it is told, dropped when the test ends. The command line refuses
/// `pg_sleep` by name, not a function of the database's own (D-149: the
/// list is a guard, not a proof), which is what these tests need.
fn nap(name: &'static str) -> Scratch {
    let scratch = Scratch::of(Engine::Postgres, "FUNCTION", name);
    on_server(
        Engine::Postgres,
        &format!(
            "CREATE FUNCTION {name}(seconds float8) RETURNS void LANGUAGE sql \
             AS $$ SELECT pg_sleep(seconds) $$"
        ),
    );
    scratch
}

/// Waits until a statement holding `marker` runs on the PostgreSQL server.
fn wait_until_active(marker: &str) {
    let waiting = Instant::now();
    while active_with(marker) == 0 {
        assert!(
            waiting.elapsed() < Duration::from_secs(20),
            "the statement never started"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[test]
fn ctrl_c_stops_the_statement_on_the_server() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    home.server(Engine::Postgres, "pg");
    let marker = "kerno_test_k83_interrupt";
    let _nap = nap("kerno_test_k83_nap_interrupt");
    let sql = format!("select kerno_test_k83_nap_interrupt(30), '{marker}'");
    let child = home.start(env!("CARGO_BIN_EXE_kerno"), &["query", "pg", &sql], None);
    let pid = child.id().to_string();
    let waiting = Instant::now();
    wait_until_active(marker);
    let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(sent.success());
    let run = finish(child).failed(1, "Cancelled: the statement was stopped on the server");
    assert!(waiting.elapsed() < Duration::from_secs(25), "{run:?}");
    assert_eq!(active_with(marker), 0);
}

/// How a harness stops a program (SIGTERM) and what a closed terminal
/// sends (SIGHUP) stop the statement on the server too, as Ctrl-C does.
#[cfg(unix)]
#[test]
fn term_and_hangup_stop_the_statement_on_the_server() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    home.server(Engine::Postgres, "pg");
    let _nap = nap("kerno_test_k83_nap_signal");
    for signal in ["-TERM", "-HUP"] {
        let marker = format!("kerno_test_k83_signal{signal}");
        let sql = format!("select kerno_test_k83_nap_signal(30), '{marker}'");
        let child = home.start(env!("CARGO_BIN_EXE_kerno"), &["query", "pg", &sql], None);
        let pid = child.id().to_string();
        wait_until_active(&marker);
        let sent = Command::new("kill").args([signal, &pid]).status().unwrap();
        assert!(sent.success());
        finish(child).failed(1, "Cancelled: the statement was stopped on the server");
        assert_eq!(active_with(&marker), 0, "{signal}");
    }
}

/// `--database` opens another database; it never reaches the arguments of
/// the connection's password command (review of K87: `-o<path>` arrived in
/// the program's argv). The connection's own database still runs it.
#[cfg(unix)]
#[test]
fn a_database_named_for_a_run_never_reaches_a_password_command() {
    use std::os::unix::fs::PermissionsExt as _;
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    let log = home.dir.path().join("arguments.log");
    let program = home.dir.path().join("password.sh");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nprintf '{DB_PASSWORD}\\n'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = ConnectionConfig {
        name: "Vault".into(),
        password_source: kerno_core::config::PasswordSource::Command {
            program: program.display().to_string(),
            args: vec!["${database}".into()],
            timeout_secs: 10,
        },
        ..testing::config(Engine::Postgres)
    };
    home.save(&config, None);
    let own = home
        .run(&[
            "query",
            "Vault",
            "select current_database()",
            "--format",
            "csv",
        ])
        .ok();
    assert!(own.stdout.contains("kerno"), "{own:?}");
    let named = home.run(&["query", "Vault", "select 1", "--database=kerno"]);
    assert_eq!(named.code, 0, "{named:?}");
    for run in [
        home.run(&[
            "query",
            "Vault",
            "select 1",
            "--database=-o/tmp/kerno_test_k87r",
        ]),
        home.run(&["schema", "Vault", "--database", "postgres"]),
    ] {
        run.failed(1, "gets its password from a command");
    }
    let told = std::fs::read_to_string(&log).unwrap();
    assert_eq!(told, "kerno\nkerno\n", "the program was told: {told:?}");
}

#[test]
fn a_password_asked_each_time_comes_on_stdin() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let home = Home::new();
    let asking = ConnectionConfig {
        name: "Asking".into(),
        save_password: false,
        ..testing::config(Engine::Postgres)
    };
    home.save(&asking, None);
    home.run(&["query", "Asking", "select 1"])
        .failed(1, "asks for its password each time");
    let run = home
        .run_with_stdin(
            &[
                "query",
                "Asking",
                "select 1 as one",
                "--password-stdin",
                "--format",
                "csv",
            ],
            &format!("{DB_PASSWORD}\n"),
        )
        .ok();
    assert_eq!(run.stdout, "one\r\n1\r\n");
    // A URL: no saved connection matches it, its password is never shown.
    // A URL to the `postgres` database: no saved connection names it, so
    // it is an unsaved one, asked each time, its password never shown.
    let url = "postgres://kerno:k83_wrong_password@127.0.0.1:55432/postgres?sslmode=disable";
    let wrong = home.run(&["query", url, "select 1"]);
    assert_eq!(wrong.code, 1, "{wrong:?}");
    assert!(!wrong.stderr.contains("k83_wrong_password"), "{wrong:?}");
    assert!(!wrong.stdout.contains("k83_wrong_password"), "{wrong:?}");
    let bare = "postgres://kerno@127.0.0.1:55432/postgres?sslmode=disable";
    home.run(&["query", bare, "select 1"])
        .failed(1, "asks for its password each time");
    home.run_with_stdin(
        &["query", bare, "select 1", "--password-stdin"],
        DB_PASSWORD,
    )
    .ok();
}

/// `kerno-cli` (Windows' console program) takes the same commands.
#[test]
fn kerno_cli_runs_the_same_commands() {
    let home = Home::new();
    home.sqlite("Notes");
    let run = finish(home.start(
        env!("CARGO_BIN_EXE_kerno-cli"),
        &["query", "Notes", "select 'a' as x", "--format", "json"],
        None,
    ))
    .ok();
    assert_eq!(run.json()["rows"][0]["x"], "a");
    let version = finish(home.start(env!("CARGO_BIN_EXE_kerno-cli"), &["--version"], None)).ok();
    assert_eq!(
        version.stdout,
        format!("kerno {}\n", env!("CARGO_PKG_VERSION"))
    );
    let usage = finish(home.start(env!("CARGO_BIN_EXE_kerno-cli"), &["query"], None));
    assert_eq!(usage.code, 2, "{usage:?}");
}

/// K88 S4 (D-154, D-158): a SQL Server connection through the command line.
/// It is listed with its engine; its schema is read level by level; a read
/// runs and says on standard error that only Kerno's checks keep it from
/// writing (SQL Server has no read-only session); a write without
/// `--write`, and a read that writes (`SELECT … INTO`), are refused.
#[test]
fn sql_server_is_listed_described_and_read() {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let home = Home::new();
    let name = "Shop on SQL Server";
    home.server(Engine::SqlServer, name);
    let listed = home.run(&["connections", "--json"]).ok().json();
    assert_eq!(listed[0]["engine"], "sqlserver", "{listed}");
    assert_eq!(listed[0]["port"], testing::port(Engine::SqlServer));

    let databases = home.run(&["schema", name, "--json"]).ok().json();
    assert!(
        (databases["databases"].as_array().unwrap().iter())
            .any(|database| database["name"] == "kerno" && database["default"] == true),
        "{databases}"
    );
    let schemas = home
        .run(&["schema", name, "--database", "kerno", "--json"])
        .ok()
        .json();
    assert!(
        (schemas["schemas"].as_array().unwrap().iter()).any(|schema| schema["name"] == "shop"),
        "{schemas}"
    );
    let relations = home
        .run(&["schema", name, "--schema", "shop", "--json"])
        .ok()
        .json();
    assert!(
        (relations["relations"].as_array().unwrap().iter())
            .any(|relation| relation["name"] == "customers"),
        "{relations}"
    );

    let read = home
        .run(&[
            "query",
            name,
            "SELECT TOP (2) email FROM shop.customers ORDER BY id",
            "--format",
            "csv",
        ])
        .ok();
    assert_eq!(
        read.stdout, "email\r\ncustomer1@example.com\r\ncustomer2@example.com\r\n",
        "{read:?}"
    );
    assert!(
        read.stderr.contains("has no read-only sessions"),
        "{read:?}"
    );
    home.run(&["query", name, "DELETE FROM shop.reviews WHERE id = -1"])
        .failed(1, "Add --write to run it");
    let into = home.run(&[
        "query",
        name,
        "SELECT email INTO kerno_test_s4_into FROM shop.customers",
    ]);
    assert_eq!(into.code, 1, "{into:?}");
}

/// K89 O4 (D-155, D-159, D-163): an Oracle connection through the command
/// line. It is listed with its engine; its schema is read level by level;
/// on 23ai the session is read-only on the server and a read runs; what that
/// session lets through (a sequence's `NEXTVAL`, `EXPLAIN PLAN`, Oracle's
/// network packages) and a write without `--write` are refused by Kerno's
/// own guard, nothing reaching the server. Mutation: the guard's Oracle
/// rules not applied (`NEXTVAL` runs and the sequence moves).
#[test]
fn oracle_is_listed_described_and_read_and_its_leaks_refused() {
    let ora = Engine::Oracle;
    if !testing::available(ora) {
        return;
    }
    let home = Home::new();
    let name = "Shop on Oracle";
    home.server(ora, name);
    let listed = home.run(&["connections", "--json"]).ok().json();
    assert_eq!(listed[0]["engine"], "oracle", "{listed}");
    let databases = home.run(&["schema", name, "--json"]).ok().json();
    assert_eq!(
        databases["databases"][0]["name"],
        testing::ORACLE_SERVICE,
        "{databases}"
    );
    let schemas = home
        .run(&[
            "schema",
            name,
            "--database",
            testing::ORACLE_SERVICE,
            "--json",
        ])
        .ok()
        .json();
    assert!(
        (schemas["schemas"].as_array().unwrap().iter()).any(|schema| schema["name"] == "SHOP"),
        "{schemas}"
    );
    let relations = home
        .run(&["schema", name, "--schema", "SHOP", "--json"])
        .ok()
        .json();
    assert!(
        (relations["relations"].as_array().unwrap().iter())
            .any(|relation| relation["name"] == "CUSTOMERS"),
        "{relations}"
    );
    let read = home
        .run(&[
            "query",
            name,
            "SELECT email FROM shop.customers WHERE id <= 2 ORDER BY id",
            "--format",
            "csv",
        ])
        .ok();
    assert_eq!(
        read.stdout, "EMAIL\r\ncustomer1@example.com\r\ncustomer2@example.com\r\n",
        "{read:?}"
    );
    let sequence = || {
        on_server(
            ora,
            "SELECT last_number FROM all_sequences WHERE sequence_owner = 'SHOP' \
             AND sequence_name = 'INVOICE_NUMBER_SEQ'",
        )
    };
    let before = sequence();
    for leak in [
        "SELECT shop.invoice_number_seq.NEXTVAL FROM dual",
        "EXPLAIN PLAN FOR SELECT 1 FROM dual",
        "SELECT UTL_INADDR.GET_HOST_ADDRESS('localhost') FROM dual",
        "SELECT HTTPURITYPE('http://127.0.0.1:9/').GETCLOB() FROM dual",
        "DELETE FROM shop.reviews WHERE id = -1",
    ] {
        let run = home.run(&["query", name, leak]);
        assert_ne!(run.code, 0, "{leak}: {run:?}");
    }
    assert_eq!(sequence(), before, "the sequence did not move");
}

/// D-187: `kerno task run` of an Oracle Data Pump import says before it
/// runs what the dialog's confirmation says: what a table that exists
/// becomes (its rows lost when replaced), that a trigger written on the
/// source schema's table is made on that table when triggers are kept, and
/// the log the job writes (`<stem>-import.log`, never the export's). It
/// still needs `--write`. A dry run stops after the block; nothing reaches
/// the server's directory. Mutation: the CLI's old announce line (no
/// trigger sentence).
#[test]
fn an_oracle_import_task_says_what_it_will_do_before_it_runs() {
    let ora = Engine::Oracle;
    if !testing::available(ora) {
        return;
    }
    let home = Home::new();
    let id = home.server(ora, "Oracle");
    let dir = tempfile::tempdir().unwrap();
    let import = serde_json::json!({"kind": "data_pump_import", "settings": {
        "schema": "SHOP", "target_schema": "KERNO_TEST_G_CLI", "directory": "DATA_PUMP_DIR",
        "file": "kerno_test_g_cli.dmp", "table_exists": "replace"}});
    let file = tasks_file(dir.path(), &[("Import", &id, "oracle", import)]);
    home.run(&["tasks", "import", file.to_str().unwrap()]).ok();
    home.run(&["task", "run", "Import"])
        .failed(1, "writes to the database: add --write");
    let run = home
        .run(&["task", "run", "Import", "--write", "--dry-run"])
        .ok();
    for said in [
        "A table that exists: drop it and create it again from the file. The rows those tables \
         hold now are lost.",
        "a trigger written ON the source schema's table is made on that table, not on the copy's",
        "The job writes its log, kerno_test_g_cli-import.log, in the directory DATA_PUMP_DIR.",
    ] {
        assert!(run.stderr.contains(said), "{said}\n{run:?}");
    }
    assert!(
        run.stdout.contains("'TABLE_EXISTS_ACTION', 'REPLACE'")
            && run.stdout.contains("'kerno_test_g_cli-import.log'"),
        "{run:?}"
    );
}

// Saved tasks (K91, D-165) --------------------------------------------------

/// Runs `sql` on the test server of `engine`, in `database`.
fn on_database(engine: Engine, database: &str, sql: &str) -> Vec<Vec<Option<String>>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut params = testing::params(engine);
        params.database = Some(database.into());
        let session: Arc<dyn Session> = driver(engine).connect(&params).await.unwrap();
        let collected = exec::collect(session.clone(), sql).await.unwrap();
        session.close().await;
        collected
            .results
            .last()
            .map(|result| result.rows())
            .unwrap_or_default()
    })
}

/// Scratch databases, dropped when the test ends, also when it fails.
struct Databases {
    engine: Engine,
    names: Vec<&'static str>,
}

impl Databases {
    fn new(engine: Engine, names: &[&'static str]) -> Self {
        let made = Self {
            engine,
            names: names.to_vec(),
        };
        made.drop_all();
        for name in names {
            assert!(name.starts_with("kerno_test_k91_"));
            on_server(engine, &format!("CREATE DATABASE {name}"));
        }
        made
    }

    fn drop_all(&self) {
        for name in &self.names {
            let force = if self.engine == Engine::Postgres {
                " WITH (FORCE)"
            } else {
                ""
            };
            on_server(
                self.engine,
                &format!("DROP DATABASE IF EXISTS {name}{force}"),
            );
        }
    }
}

impl Drop for Databases {
    fn drop(&mut self) {
        self.drop_all();
    }
}

/// The J15 file holding `tasks`, each `(name, connection id, engine,
/// settings)`.
fn tasks_file(dir: &std::path::Path, tasks: &[(&str, &str, &str, Value)]) -> PathBuf {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|(name, id, engine, settings)| {
            serde_json::json!({"name": name, "connection_id": id, "engine": engine,
                "settings": settings})
        })
        .collect();
    let path = dir.join(format!("tasks-{}.json", tasks.len()));
    let file = serde_json::json!({"kerno_connections": 2, "connections": [], "tasks": tasks});
    std::fs::write(&path, file.to_string()).unwrap();
    path
}

/// The run said what it skipped because a client tool is missing: the
/// test stops there, with a line.
fn no_client(run: &Run) -> bool {
    let missing = run.code != 0
        && [
            "no client",
            "No client",
            "has no pg_",
            "has no mysql",
            "found no",
            "No SQL Server client",
        ]
        .iter()
        .any(|said| run.stderr.contains(said));
    if missing {
        eprintln!("SKIPPED: no usable client tool: {}", run.stderr);
    }
    missing
}

/// A hand-written file with fields left out takes the values of each
/// task's engine (the report of 2026-11-30: a PostgreSQL script task got
/// MySQL's beep and could not start); what does not fit is refused, naming
/// the field; an import says what it added, replaced or left alone; the
/// export holds no secret; `kerno tasks` lists them. Commands, not a window.
#[test]
fn tasks_are_imported_listed_and_exported_without_a_window() {
    let home = Home::new();
    let pg = home.server(Engine::Postgres, "Local");
    let my = home.server(Engine::MySql, "Shop");
    let dir = tempfile::tempdir().unwrap();
    home.run(&["tasks"]).ok();
    // A full path of this computer: `/tmp/…` is none on Windows, where the
    // import adds a note saying so.
    let input = dir.path().join("kerno_test_k91.sql");
    let script = serde_json::json!({"kind": "execute_script",
        "settings": {"database": "kerno", "input": input.to_str().unwrap()}});
    let file = tasks_file(
        dir.path(),
        &[
            ("Seed", &pg, "postgres", script.clone()),
            ("Seed shop", &my, "mysql", script.clone()),
        ],
    );
    let run = home.run(&["tasks", "import", file.to_str().unwrap()]).ok();
    assert!(
        run.stdout.contains(&format!(
            "added task “Seed” (Runs {} in “kerno”.)",
            input.display()
        )),
        "{run:?}"
    );
    let again = home.run(&["tasks", "import", file.to_str().unwrap()]).ok();
    assert!(again.stdout.contains("unchanged task “Seed”"), "{again:?}");

    let stored = Storage::open(&home.paths().database())
        .unwrap()
        .tasks()
        .unwrap();
    let beep = |name: &str| match &stored
        .iter()
        .find(|task| task.name == name)
        .unwrap()
        .settings
    {
        kerno_core::tools::TaskSettings::ExecuteScript(options) => options.no_beep,
        other => panic!("{other:?}"),
    };
    assert!(!beep("Seed"), "PostgreSQL's value");
    assert!(beep("Seed shop"), "MySQL's value");

    let listed = home.run(&["tasks", "--json"]).ok().json();
    assert_eq!(listed[0]["name"], "Seed");
    assert_eq!(listed[0]["kind"], "execute_script");
    assert_eq!(listed[0]["connection"], "Local");
    assert_eq!(listed[0]["writes"], true);
    let text = home.run(&["tasks"]).ok();
    assert!(text.stdout.starts_with("NAME"), "{text:?}");

    // What does not fit its engine refuses the file, by the field's name.
    let wrong = serde_json::json!({"kind": "restore", "settings": {"database": "kerno",
        "input": "/tmp/a.dump", "disable_foreign_keys": true}});
    let file = tasks_file(dir.path(), &[("Wrong", &pg, "postgres", wrong)]);
    home.run(&["tasks", "import", file.to_str().unwrap()])
        .failed(
            1,
            "task \"Wrong\": remove \"disable_foreign_keys\": it is a MySQL and MariaDB option, \
         and this task runs on PostgreSQL",
        );
    // A task written for another engine than its connection's.
    let file = tasks_file(
        dir.path(),
        &[
            ("Other", &pg, "mysql", script.clone()),
            ("x", &pg, "postgres", script.clone()),
        ],
    );
    home.run(&["tasks", "import", file.to_str().unwrap()])
        .failed(1, "its connection “Local” is PostgreSQL");
    // A task whose connection is not here.
    let file = tasks_file(
        dir.path(),
        &[
            (
                "Lost",
                "00000000-0000-4000-8000-000000000000",
                "postgres",
                script.clone(),
            ),
            ("Seed", &pg, "postgres", script),
        ],
    );
    let run = home
        .run(&["tasks", "import", file.to_str().unwrap()])
        .failed(1, "1 item of the file was refused");
    assert!(
        run.stdout.contains("refused task “Lost”: its connection"),
        "{run:?}"
    );

    let exported = home
        .run(&[
            "tasks",
            "export",
            "--connection",
            "Local",
            "--with-connections",
        ])
        .ok()
        .json();
    assert_eq!(exported["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(
        exported["tasks"][0]["settings"]["settings"]["no_beep"],
        false
    );
    assert_eq!(exported["connections"][0]["name"], "Local");
    assert!(!exported.to_string().contains(DB_PASSWORD));
    home.run(&["task", "run", "Seed"])
        .failed(1, "The task “Seed” writes to the database: add --write");
    home.run(&["task", "run", "Nothing"])
        .failed(1, "No saved task is named “Nothing”");
    // The console program on Windows takes them too.
    finish(home.start(env!("CARGO_BIN_EXE_kerno-cli"), &["tasks", "--json"], None)).ok();
}

/// A task that writes is refused on a read-only connection and where the
/// environment asks first (production), with --write too; a backup runs
/// there.
#[test]
fn a_task_that_writes_is_refused_where_kerno_would_ask() {
    let home = Home::new();
    let locked = home.save(
        &ConnectionConfig {
            name: "Locked".into(),
            read_only: true,
            ..testing::config(Engine::Postgres)
        },
        Some(DB_PASSWORD),
    );
    let live = home.save(
        &ConnectionConfig {
            name: "Live".into(),
            environment: PRODUCTION.into(),
            ..testing::config(Engine::Postgres)
        },
        Some(DB_PASSWORD),
    );
    let dir = tempfile::tempdir().unwrap();
    let restore = serde_json::json!({"kind": "restore", "settings": {"database": "kerno",
        "input": dir.path().join("x.dump")}});
    let backup = serde_json::json!({"kind": "backup", "settings": {"database": "kerno",
        "output_folder": dir.path(), "file_pattern": "kerno_test_k91_live",
        "content": "schema_only"}});
    let file = tasks_file(
        dir.path(),
        &[
            ("Into locked", &locked, "postgres", restore.clone()),
            ("Into live", &live, "postgres", restore),
            ("Live backup", &live, "postgres", backup),
        ],
    );
    home.run(&["tasks", "import", file.to_str().unwrap()]).ok();
    home.run(&["task", "run", "Into locked", "--write"])
        .failed(1, "Connection “Locked” is read-only in Kerno");
    home.run(&["task", "run", "Into live", "--write"])
        .failed(1, "environment (Production) asks for a confirmation");
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let run = home.run(&["task", "run", "Live backup"]);
    if no_client(&run) {
        return;
    }
    let run = run.ok();
    assert!(
        dir.path().join("kerno_test_k91_live.dump").is_file(),
        "{run:?}"
    );
    // Never replaced without --overwrite.
    home.run(&["task", "run", "Live backup"])
        .failed(1, "already exists: give --overwrite");
    home.run(&["task", "run", "Live backup", "--overwrite"])
        .ok();
}

/// The report of 2026-11-30, end to end on the PostgreSQL test server:
/// yesterday's archive of a server that has an extension this one lacks,
/// restored "Faster" into a local database, replacing what the archive
/// holds, as ONE task and ONE command. Without "leave_out_missing" and with
/// `--exit-on-error`, pg_restore stops at the extension and Kerno says so
/// (not "went on past it"); without `--exit-on-error` it goes on and Kerno
/// says that; with it, the extension is left out before the run and the
/// restore ends well.
#[test]
fn yesterday_s_archive_is_restored_by_one_task_without_what_the_server_lacks() {
    if !servers().contains(&Engine::Postgres) {
        return;
    }
    let (source, target) = ("kerno_test_k91_src", "kerno_test_k91_dst");
    let _databases = Databases::new(Engine::Postgres, &[source, target]);
    on_database(
        Engine::Postgres,
        source,
        "CREATE EXTENSION \"uuid-ossp\"; CREATE TABLE items (id int PRIMARY KEY, name text); \
         INSERT INTO items VALUES (1, 'one'), (2, 'two'), (3, 'three')",
    );
    on_database(
        Engine::Postgres,
        target,
        "CREATE TABLE items (id int PRIMARY KEY, name text); INSERT INTO items VALUES (9, 'old')",
    );
    let home = Home::new();
    let local = home.server(Engine::Postgres, "Local");
    let dir = tempfile::tempdir().unwrap();
    let folder = std::fs::canonicalize(dir.path()).unwrap();
    let archive = folder.join("yesterday.dump");
    let restore = |extra: &str, leave_out: bool| {
        serde_json::json!({"kind": "restore", "settings": {"database": target,
            "input": archive, "jobs": 4, "clean": true, "if_exists": true, "no_owner": true,
            "no_privileges": true, "leave_out_missing": leave_out, "extra_args": extra}})
    };
    let file = tasks_file(
        &folder,
        &[
            (
                "Back up the source",
                &local,
                "postgres",
                serde_json::json!({"kind": "backup", "settings": {"database": source,
                    "output_folder": folder, "file_pattern": "yesterday"}}),
            ),
            (
                "Restore, stopping",
                &local,
                "postgres",
                restore("--exit-on-error", false),
            ),
            ("Restore, going on", &local, "postgres", restore("", false)),
            (
                "Restore yesterday",
                &local,
                "postgres",
                restore("--exit-on-error", true),
            ),
        ],
    );
    home.run(&["tasks", "import", file.to_str().unwrap()]).ok();
    let run = home.run(&["task", "run", "Back up the source"]);
    if no_client(&run) {
        return;
    }
    run.ok();
    // The archive as a server with an extension this one lacks writes it:
    // its table of contents names "kerno-k91" (same length, so the
    // archive stays whole; its strings are not compressed).
    let bytes = std::fs::read(&archive).unwrap();
    let patched: Vec<u8> = {
        let (from, to) = (b"uuid-ossp", b"kerno-k91");
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at..].starts_with(from) {
                out.extend_from_slice(to);
                at += from.len();
            } else {
                out.push(bytes[at]);
                at += 1;
            }
        }
        out
    };
    assert_ne!(patched, bytes, "the archive names the extension");
    std::fs::write(&archive, patched).unwrap();

    let rows = || {
        on_database(
            Engine::Postgres,
            target,
            "SELECT coalesce(string_agg(id::text, ',' ORDER BY id), '') FROM items",
        )[0][0]
            .clone()
            .unwrap()
    };
    // Told to stop at the first error: it did, and Kerno says so.
    let stopped = home
        .run(&["task", "run", "Restore, stopping", "--write"])
        .failed(1, "pg_restore failed");
    assert!(
        stopped.stderr.contains("stopped at that error")
            && !stopped.stderr.contains("went on")
            && stopped.stderr.contains("“kerno-k91”")
            && stopped.stderr.contains("--leave-out-missing"),
        "{stopped:?}"
    );
    // Left to go on: it did, and Kerno says that.
    let went_on = home
        .run(&["task", "run", "Restore, going on", "--write"])
        .failed(1, "pg_restore went to the end past");
    assert!(went_on.stderr.contains("CREATE EXTENSION"), "{went_on:?}");

    on_database(
        Engine::Postgres,
        target,
        "TRUNCATE items; INSERT INTO items VALUES (9, 'old')",
    );
    // A dry run says what it would do, and does nothing.
    home.run(&["task", "run", "Restore yesterday"])
        .failed(1, "add --write");
    let dry = home
        .run(&["task", "run", "Restore yesterday", "--write", "--dry-run"])
        .ok();
    assert!(
        dry.stdout.contains("--use-list=") && dry.stdout.contains("--jobs=4"),
        "{dry:?}"
    );
    assert!(
        dry.stderr.contains("left out: the extension “kerno-k91”")
            && dry
                .stderr
                .contains(&format!("into the database “{target}” of “Local”")),
        "{dry:?}"
    );
    assert_eq!(rows(), "9");
    // The one command.
    let done = home
        .run(&["task", "run", "Restore yesterday", "--write"])
        .ok();
    assert!(
        done.stderr.contains("pg_restore finished (exit status 0)"),
        "{done:?}"
    );
    assert_eq!(rows(), "1,2,3");
    assert_eq!(
        on_database(
            Engine::Postgres,
            target,
            "SELECT count(*)::text FROM pg_extension WHERE extname LIKE 'kerno%'"
        )[0][0]
            .as_deref(),
        Some("0")
    );
    let listed = home.run(&["tasks", "--json"]).ok().json();
    let last = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["name"] == "Restore yesterday")
        .unwrap()
        .clone();
    assert_eq!(last["last_status"], "ok");
    let leftover = std::fs::read_dir(home.paths().data_dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".list"));
    assert!(!leftover, "the list file is removed after the run");
}

/// "Faster" on MySQL and MariaDB as tasks (K63, K78): the folder of one
/// file per table written by several mysqldump at once, and restored by
/// several clients into another database. The folder backup that blocks
/// writes needs --write and is refused on production.
#[test]
fn a_faster_mysql_backup_and_restore_run_as_tasks() {
    for engine in [Engine::MySql, Engine::MariaDb] {
        if !servers().contains(&engine) {
            continue;
        }
        let (source, target) = ("kerno_test_k91_my_src", "kerno_test_k91_my_dst");
        let _databases = Databases::new(engine, &[source, target]);
        on_database(
            engine,
            source,
            "CREATE TABLE items (id int PRIMARY KEY, name varchar(20)); \
             INSERT INTO items VALUES (1, 'one'), (2, 'two')",
        );
        let home = Home::new();
        let local = home.server(engine, "Local");
        let live = home.save(
            &ConnectionConfig {
                name: "Live".into(),
                environment: PRODUCTION.into(),
                ..testing::config(engine)
            },
            Some(DB_PASSWORD),
        );
        let dir = tempfile::tempdir().unwrap();
        let folder = std::fs::canonicalize(dir.path()).unwrap();
        let tag = engine.label().to_lowercase();
        let backup = |method: &str| {
            serde_json::json!({"kind": "backup", "settings": {"database": source,
                "format": "directory", "output_folder": folder, "file_pattern": "faster",
                "engine": {"jobs": 2, "method": method}}})
        };
        let file = tasks_file(
            &folder,
            &[
                (
                    "Faster backup",
                    &local,
                    tag.as_str(),
                    backup("single_transaction"),
                ),
                (
                    "Locked backup",
                    &live,
                    tag.as_str(),
                    backup("lock_all_tables"),
                ),
                (
                    "Faster restore",
                    &local,
                    tag.as_str(),
                    serde_json::json!({"kind": "restore", "settings": {"database": target,
                        "input": folder.join("faster"), "jobs": 2}}),
                ),
            ],
        );
        home.run(&["tasks", "import", file.to_str().unwrap()]).ok();
        home.run(&["task", "run", "Locked backup"])
            .failed(1, "holds the server's read lock");
        home.run(&["task", "run", "Locked backup", "--write"])
            .failed(1, "environment (Production) asks for a confirmation");
        let run = home.run(&["task", "run", "Faster backup"]);
        if no_client(&run) {
            continue;
        }
        let run = run.ok();
        assert!(folder.join("faster").is_dir(), "{engine:?}: {run:?}");
        home.run(&["task", "run", "Faster backup"])
            .failed(1, "already exists: the backup is written into a new folder");
        let restored = home.run(&["task", "run", "Faster restore", "--write"]).ok();
        assert!(
            restored.stderr.contains("restores the folder"),
            "{restored:?}"
        );
        assert_eq!(
            on_database(engine, target, "SELECT count(*) FROM items")[0][0].as_deref(),
            Some("2"),
            "{engine:?}"
        );
    }
}

/// The guide's task files (`tests/fixtures/tasks/`), pointed at the test
/// servers: each imports, and each task a dry run can build prints its
/// command without running it (a dry run reads the server: its version
/// picks the client). The MySQL folder restore needs a real folder: the
/// tests above run it.
#[test]
fn the_guide_s_task_files_import_and_build_their_commands() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tasks");
    for (file, engine) in [
        ("postgres.json", Engine::Postgres),
        ("mysql.json", Engine::MySql),
        ("mssql.json", Engine::SqlServer),
    ] {
        // SQL Server is not among the servers every command test runs on.
        let up = match engine {
            Engine::SqlServer => testing::available(engine),
            _ => servers().contains(&engine),
        };
        if !up {
            continue;
        }
        let home = Home::new();
        home.server(engine, "Store");
        // The files a project names, here under the test's home.
        let home_dir = home.dir.path().join("home");
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        // With `/` on Windows too: its `\` would be an escape inside the
        // file's JSON text, and Windows reads `C:/…` as the same path.
        let base = home_dir.display().to_string().replace('\\', "/");
        let text = text
            .replace("/var/backups/", &format!("{base}/backups/"))
            .replace("/srv/", &format!("{base}/srv/"));
        let mut json: Value = serde_json::from_str(&text).unwrap();
        let config = testing::config(engine);
        let connection = &mut json["connections"][0];
        connection["host"] = config.host.clone().into();
        connection["port"] = config.port.into();
        connection["user"] = config.user.clone().into();
        connection["database"] = "kerno".into();
        connection["tls"] = serde_json::json!({"mode": "disable"});
        let id = connection["id"].as_str().unwrap().to_string();
        for task in json["tasks"].as_array_mut().unwrap() {
            if task["settings"]["settings"].get("database").is_some() {
                task["settings"]["settings"]["database"] = "kerno".into();
            }
        }
        let path = home.dir.path().join(file);
        std::fs::write(&path, json.to_string()).unwrap();
        let imported = home.run(&["tasks", "import", path.to_str().unwrap()]).ok();
        assert!(imported.stdout.contains("added connection"), "{imported:?}");
        save_secrets(
            &FileSecretStore::new(&home.paths().data_dir),
            &id,
            &Secrets {
                password: Some(Secret::new(DB_PASSWORD)),
                ..Secrets::default()
            },
        )
        .unwrap();
        // The files the restores and scripts read.
        for folder in ["backups/app", "backups/shop", "srv/app", "srv/shop"] {
            std::fs::create_dir_all(home_dir.join(folder)).unwrap();
        }
        for script in [
            "srv/app/seed.sql",
            "srv/shop/seed.sql",
            "backups/shop/shop.sql",
        ] {
            std::fs::write(home_dir.join(script), "select 1;\n").unwrap();
        }
        for dump in ["app.dump", "production.dump"] {
            std::fs::write(
                home_dir.join("backups/app").join(dump),
                b"PGDMP\x01\x0e\x00",
            )
            .unwrap();
        }
        for task in json["tasks"].as_array().unwrap() {
            let name = task["name"].as_str().unwrap();
            // A folder restore needs a real folder; a restore on the server
            // reads its file's sets, which only the server holds.
            if name == "Restore shop, faster" || name == "Restore shop on the server" {
                continue;
            }
            let run = home.run(&["task", "run", name, "--write", "--dry-run"]);
            if no_client(&run) {
                break;
            }
            let run = run.ok();
            assert!(run.stdout.starts_with("$ "), "{name}: {run:?}");
            assert!(
                run.stderr.contains("dry run: nothing was run"),
                "{name}: {run:?}"
            );
        }
        if engine == Engine::SqlServer {
            // D-176: a server backup that is not copy only, or that replaces
            // the sets its file holds, writes: --write, as the server's own
            // restore. All refused before connecting; the path is one the
            // server cannot open, should a refusal ever be missed.
            let backup = json["tasks"][0].clone();
            let mut tasks = Vec::new();
            for (name, copy_only, replace_sets) in [
                ("Back up shop over", true, true),
                ("Back up shop, the chain's base", false, false),
            ] {
                let mut task = backup.clone();
                task["name"] = name.into();
                let settings = &mut task["settings"]["settings"];
                settings["path"] = "/kerno_test_missing/shop.bak".into();
                settings["copy_only"] = copy_only.into();
                settings["replace_sets"] = replace_sets.into();
                tasks.push(task);
            }
            tasks.push(json["tasks"][1].clone());
            json["tasks"] = Value::Array(tasks);
            std::fs::write(&path, json.to_string()).unwrap();
            home.run(&["tasks", "import", path.to_str().unwrap()]).ok();
            for name in [
                "Back up shop over",
                "Back up shop, the chain's base",
                "Restore shop on the server",
            ] {
                let refused = home.run(&["task", "run", name]);
                assert!(
                    refused.code != 0 && refused.stderr.contains("add --write"),
                    "{name}: {refused:?}"
                );
            }
            // D-186: copy only and added, it runs without --write on a local
            // connection (the server then fails to open the path: past the
            // gate), and on production only with --write, the one write D-165
            // lets run there: a backup that is not copy only and a restore
            // stay refused with --write. Mutations: `server_file_on_production`
            // always false (production ran it without --write); the
            // exception dropped (refused with --write).
            let restore_task = json["tasks"][2].clone();
            let base_task = json["tasks"][1].clone();
            let mut task = backup.clone();
            task["name"] = "Back up shop, copy only".into();
            task["settings"]["settings"]["path"] = "/kerno_test_missing/shop.bak".into();
            json["tasks"] = Value::Array(vec![task]);
            std::fs::write(&path, json.to_string()).unwrap();
            home.run(&["tasks", "import", path.to_str().unwrap()]).ok();
            let local = home.run(&["task", "run", "Back up shop, copy only"]);
            assert!(
                local.code != 0
                    && !local.stderr.contains("add --write")
                    && local.stderr.contains("backs up"),
                "{local:?}"
            );
            // The same task on a production connection of its own (an
            // import never replaces a saved connection).
            let production = "0c3d8a52-6c1e-4e7a-9f30-5b2a71d40099";
            let connection = &mut json["connections"][0];
            connection["id"] = production.into();
            connection["name"] = "Production SQL Server".into();
            connection["environment"] = "production".into();
            json["tasks"][0]["name"] = "Back up shop on production".into();
            let mut base = base_task;
            base["name"] = "Back up production, the chain's base".into();
            let mut restore = restore_task;
            restore["name"] = "Restore on production".into();
            json["tasks"]
                .as_array_mut()
                .unwrap()
                .extend([base, restore]);
            for task in json["tasks"].as_array_mut().unwrap() {
                task["connection_id"] = production.into();
            }
            std::fs::write(&path, json.to_string()).unwrap();
            home.run(&["tasks", "import", path.to_str().unwrap()]).ok();
            save_secrets(
                &FileSecretStore::new(&home.paths().data_dir),
                production,
                &Secrets {
                    password: Some(Secret::new(DB_PASSWORD)),
                    ..Secrets::default()
                },
            )
            .unwrap();
            let asked = home.run(&["task", "run", "Back up shop on production"]);
            assert!(
                asked.code != 0
                    && asked.stderr.contains("add --write")
                    && asked.stderr.contains("on a production connection"),
                "{asked:?}"
            );
            let ran = home.run(&["task", "run", "Back up shop on production", "--write"]);
            assert!(
                ran.code != 0
                    && !ran.stderr.contains("asks for a confirmation")
                    && ran
                        .stderr
                        .contains("the file grows with each backup added to it")
                    && ran
                        .stdout
                        .contains("BACKUP DATABASE [kerno] TO DISK = N'/kerno_test_missing"),
                "{ran:?}"
            );
            for name in [
                "Back up production, the chain's base",
                "Restore on production",
            ] {
                let refused = home.run(&["task", "run", name, "--write"]);
                assert!(
                    refused.code != 0 && refused.stderr.contains("asks for a confirmation"),
                    "{name}: {refused:?}"
                );
            }
        }
    }
}
