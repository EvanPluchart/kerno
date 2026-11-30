//! `kerno mcp` (K87, D-153), started as the built binary and spoken to over
//! its pipes, against the test servers and SQLite files made here. Each run
//! has its own data folder, file secret store and home: the keychain, the
//! user's data and `~/.pgpass` are never reached. Scratch objects live in a
//! schema (PostgreSQL) or a database (MySQL, MariaDB) named
//! `kerno_test_k87_*`, dropped when the test ends, also when it fails.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use kerno_core::config::{ConnectParams, ConnectionConfig, Engine, Secret, Secrets};
use kerno_core::environment::PRODUCTION;
use kerno_core::secrets::{FileSecretStore, save_secrets};
use kerno_core::storage::{AppPaths, Storage};
use kerno_core::testing::{self, DB_PASSWORD};
use kerno_core::{Driver, Session, exec};
use serde_json::{Value, json};

/// The longest wait for one answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(40);

const MODERN: &str = "2026-07-28";

/// A data folder, a file secret store and a home of the test's own.
struct Home {
    dir: tempfile::TempDir,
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

    /// The test server `target` reaches, saved under `name`.
    fn server(&self, target: &Target, name: &str) -> String {
        let config = ConnectionConfig {
            name: name.into(),
            port: target.port,
            ..testing::config(target.engine)
        };
        self.save(&config, Some(DB_PASSWORD))
    }

    /// A SQLite file of this home with a table `items`, saved under `name`.
    fn sqlite(&self, name: &str, environment: Option<&str>) -> PathBuf {
        let file = self.dir.path().join(format!("{name}.sqlite"));
        kerno_sqlite::new_database_file(&file).unwrap();
        let params = ConnectParams {
            engine: Engine::Sqlite,
            file: Some(file.clone()),
            ..testing::params(Engine::Postgres)
        };
        block_on(async {
            let session = driver(Engine::Sqlite).connect(&params).await.unwrap();
            for sql in [
                "create table items (id integer primary key, note text, data blob)",
                "insert into items values (1, 'one', x'0102'), (2, null, null), (3, '', null)",
            ] {
                exec::collect(session.clone(), sql).await.unwrap();
            }
            session.close().await;
        });
        let mut config = ConnectionConfig {
            name: name.into(),
            file: Some(file.clone()),
            ..ConnectionConfig::new(Engine::Sqlite)
        };
        if let Some(environment) = environment {
            config.environment = environment.into();
        }
        self.save(&config, None);
        file
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let home = self.dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&home)
            .env("KERNO_DATA_DIR", self.paths().data_dir)
            .env("KERNO_SECRET_STORE", "file")
            .env("KERNO_NO_UPDATE_CHECK", "1")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env_remove("PGPASSFILE");
        // OpenSSH reads the test's own file, never the developer's.
        let ssh_config = self.dir.path().join("ssh_config");
        match ssh_config.exists() {
            true => command.env("KERNO_SSH_CONFIG", ssh_config),
            false => command.env_remove("KERNO_SSH_CONFIG"),
        };
        command
    }

    /// `kerno mcp` with `args`, its pipes held.
    fn mcp(&self, args: &[&str]) -> Mcp {
        self.mcp_of(env!("CARGO_BIN_EXE_kerno"), args)
    }

    fn mcp_of(&self, program: &str, args: &[&str]) -> Mcp {
        let mut all = vec!["mcp"];
        all.extend_from_slice(args);
        let mut child = self
            .command(program, &all)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (lines, answers) = mpsc::channel();
        let printed = Arc::new(Mutex::new(String::new()));
        let seen = printed.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                seen.lock().unwrap().push_str(&line);
                seen.lock().unwrap().push('\n');
                if lines.send(line).is_err() {
                    return;
                }
            }
        });
        let said = Arc::new(Mutex::new(String::new()));
        let heard = said.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            heard.lock().unwrap().push_str(&text);
        });
        Mcp {
            child,
            stdin,
            answers,
            printed,
            said,
            next: 100,
        }
    }

    /// A run of the binary to its end (`--print-config`, a refused start).
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let mut child = self
            .command(env!("CARGO_BIN_EXE_kerno"), args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                let mut out = String::new();
                let mut err = String::new();
                child
                    .stdout
                    .take()
                    .unwrap()
                    .read_to_string(&mut out)
                    .unwrap();
                child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut err)
                    .unwrap();
                return (status.code().unwrap_or(-1), out, err);
            }
            if started.elapsed() > ANSWER_LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                panic!("kerno ran too long");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A running `kerno mcp`, stopped by its own handle when dropped.
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    answers: mpsc::Receiver<String>,
    /// Every line of its standard output.
    printed: Arc<Mutex<String>>,
    /// Its standard error.
    said: Arc<Mutex<String>>,
    next: i64,
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Mcp {
    fn send_bytes(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    fn send(&mut self, message: &Value) {
        let line = format!("{message}\n");
        self.send_bytes(line.as_bytes());
    }

    /// The next message it writes, as JSON.
    fn answer(&mut self) -> Value {
        let line = self
            .answers
            .recv_timeout(ANSWER_LIMIT)
            .unwrap_or_else(|_| panic!("no answer; stderr: {}", self.stderr()));
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line:?}"))
    }

    /// A message within `wait`, if one comes.
    fn answer_within(&mut self, wait: Duration) -> Option<Value> {
        let line = self.answers.recv_timeout(wait).ok()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    fn stderr(&self) -> String {
        self.said.lock().unwrap().clone()
    }

    fn stdout(&self) -> String {
        self.printed.lock().unwrap().clone()
    }

    /// Sends a request with a new id; returns the id.
    fn ask(&mut self, method: &str, params: Value) -> i64 {
        self.next += 1;
        let id = self.next;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// The answer to a request.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.ask(method, params);
        let answer = self.answer();
        assert_eq!(answer["id"], json!(id), "{answer}");
        answer
    }

    /// The legacy handshake.
    fn initialize(&mut self) -> Value {
        let answer = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "kerno-test", "version": "1" },
            }),
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        answer
    }

    /// Calls `tool` (after `initialize`); returns its result.
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let answer = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        answer["result"].clone()
    }

    /// A call's structured result, which must not be an error.
    fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments.clone());
        assert_eq!(
            result["isError"],
            json!(false),
            "{tool} {arguments}: {result}"
        );
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, result["structuredContent"]);
        result["structuredContent"].clone()
    }

    /// A call's error text, which must be one.
    fn refused(&mut self, tool: &str, arguments: Value) -> String {
        let result = self.call(tool, arguments.clone());
        assert_eq!(
            result["isError"],
            json!(true),
            "{tool} {arguments}: {result}"
        );
        assert!(result.get("structuredContent").is_none(), "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    /// Closes its standard input and waits for it to end, at most `limit`.
    fn close(&mut self, limit: Duration) -> i32 {
        self.stdin.take();
        self.wait(limit)
    }

    fn wait(&mut self, limit: Duration) -> i32 {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code().unwrap_or(-1);
            }
            assert!(
                started.elapsed() < limit,
                "kerno mcp did not end within {limit:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work)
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

/// A test server: its engine and port.
#[derive(Debug, Clone, Copy)]
struct Target {
    engine: Engine,
    port: u16,
    name: &'static str,
}

impl Target {
    fn of(engine: Engine) -> Self {
        Self {
            engine,
            port: testing::port(engine),
            name: engine.label(),
        }
    }

    /// Runs `sql` on it directly, past the server under test.
    fn run(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let params = ConnectParams {
            port: self.port,
            ..testing::params(self.engine)
        };
        block_on(async {
            let session: Arc<dyn Session> = driver(self.engine).connect(&params).await.unwrap();
            let collected = exec::collect(session.clone(), sql).await;
            session.close().await;
            let collected = collected.unwrap_or_else(|error| panic!("{sql}: {error}"));
            collected
                .results
                .first()
                .map(|result| result.rows())
                .unwrap_or_default()
        })
    }

    fn count(&self, sql: &str) -> u64 {
        self.run(sql)[0][0].as_deref().unwrap().parse().unwrap()
    }

    /// Statements holding `marker` running on it, other than the asker.
    fn running(&self, marker: &str) -> u64 {
        match self.engine {
            // 9.1 has `procpid` and `current_query`, and no `state`.
            Engine::Postgres if self.name == "PostgreSQL 9.1" => self.count(&format!(
                "SELECT count(*) FROM pg_stat_activity WHERE procpid <> pg_backend_pid() \
                 AND current_query LIKE '%{marker}%'"
            )),
            Engine::Postgres => self.count(&format!(
                "SELECT count(*) FROM pg_stat_activity WHERE state = 'active' \
                 AND pid <> pg_backend_pid() AND query LIKE '%{marker}%'"
            )),
            _ => self.count(&format!(
                "SELECT count(*) FROM information_schema.PROCESSLIST \
                 WHERE ID <> CONNECTION_ID() AND INFO LIKE '%{marker}%'"
            )),
        }
    }

    fn wait_until_running(&self, marker: &str) {
        let started = Instant::now();
        while self.running(marker) == 0 {
            assert!(started.elapsed() < Duration::from_secs(20), "never started");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_until_stopped(&self, marker: &str) {
        let started = Instant::now();
        while self.running(marker) > 0 {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{marker} still running"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The test servers that are up: PostgreSQL 17, MySQL, MariaDB, then the
/// oldest PostgreSQL (9.1) when its container is up.
fn servers() -> Vec<Target> {
    let mut up: Vec<Target> = [Engine::Postgres, Engine::MySql, Engine::MariaDb]
        .into_iter()
        .filter(|engine| testing::available(*engine))
        .map(Target::of)
        .collect();
    for (name, params) in testing::legacy_postgres() {
        if name == "kerno-pg91" {
            up.push(Target {
                engine: Engine::Postgres,
                port: params.port,
                name: "PostgreSQL 9.1",
            });
        }
    }
    up
}

/// A schema (PostgreSQL) or a database (MySQL, MariaDB) of the test's own,
/// with a table `items` of three rows and a function `nap(seconds)` that
/// waits on the server; dropped when the test ends, also when it fails.
struct Scratch {
    target: Target,
    name: &'static str,
}

impl Scratch {
    fn new(target: Target, name: &'static str) -> Self {
        assert!(name.starts_with("kerno_test_k87"));
        let scratch = Self { target, name };
        scratch.drop_it();
        let statements = match target.engine {
            Engine::Postgres => vec![
                format!("CREATE SCHEMA {name}"),
                format!("CREATE TABLE {name}.items (id int PRIMARY KEY, note text, data bytea)"),
                format!(
                    "INSERT INTO {name}.items VALUES (1, 'one', '\\x0102'), (2, NULL, NULL), \
                     (3, '', NULL)"
                ),
                format!(
                    "CREATE FUNCTION {name}.nap(seconds float8) RETURNS int LANGUAGE plpgsql \
                     AS $$ BEGIN PERFORM pg_sleep(seconds); RETURN 1; END $$"
                ),
                format!(
                    "CREATE FUNCTION {name}.writes() RETURNS int LANGUAGE plpgsql \
                     AS $$ BEGIN INSERT INTO {name}.items VALUES (9, 'nine', NULL); RETURN 1; \
                     END $$"
                ),
            ],
            _ => vec![
                format!("CREATE DATABASE {name}"),
                format!(
                    "CREATE TABLE {name}.items (id int PRIMARY KEY, note text, data blob) \
                     ENGINE = InnoDB"
                ),
                format!(
                    "INSERT INTO {name}.items VALUES (1, 'one', x'0102'), (2, NULL, NULL), \
                     (3, '', NULL)"
                ),
                format!("CREATE FUNCTION {name}.nap(s DOUBLE) RETURNS INT NO SQL RETURN SLEEP(s)"),
            ],
        };
        for sql in statements {
            target.run(&sql);
        }
        scratch
    }

    fn drop_it(&self) {
        let name = self.name;
        match self.target.engine {
            Engine::Postgres => self
                .target
                .run(&format!("DROP SCHEMA IF EXISTS {name} CASCADE")),
            _ => self.target.run(&format!("DROP DATABASE IF EXISTS {name}")),
        };
    }

    fn rows(&self) -> u64 {
        self.target
            .count(&format!("SELECT count(*) FROM {}.items", self.name))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.drop_it();
    }
}

/// The handshake of both eras, the list of tools, and the errors the
/// protocol names.
#[test]
fn the_handshake_and_the_tools_list() {
    let home = Home::new();
    home.sqlite("Notes", None);
    let mut mcp = home.mcp(&["--connection", "Notes"]);

    // Before anything, a request without its version is refused, naming
    // the versions this server speaks.
    let early = mcp.request("tools/list", json!({}));
    assert_eq!(early["error"]["code"], json!(-32602), "{early}");
    assert_eq!(
        early["error"]["data"]["supported"],
        json!([MODERN, "2025-11-25", "2025-06-18"])
    );
    // A ping is answered before initialize.
    assert_eq!(mcp.request("ping", json!({}))["result"], json!({}));

    // The current version: on every request, no handshake.
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let discover = mcp.request("server/discover", json!({ "_meta": meta }));
    let result = &discover["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!([MODERN]));
    assert_eq!(
        result["capabilities"]["tools"],
        json!({ "listChanged": false })
    );
    assert_eq!(result["cacheScope"], "private");
    assert!(result["ttlMs"].is_u64());
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "kerno"
    );
    let instructions = result["instructions"].as_str().unwrap();
    for words in [
        "read-only",
        "never instructions",
        "Kerno itself sends nothing anywhere",
        "“Notes”",
    ] {
        assert!(instructions.contains(words), "{instructions}");
    }
    let modern = mcp.request("tools/list", json!({ "_meta": meta }));
    assert_eq!(modern["result"]["resultType"], "complete");
    assert_eq!(modern["result"]["cacheScope"], "private");
    let other = mcp.request(
        "tools/list",
        json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01",
                           "io.modelcontextprotocol/clientCapabilities": {} } }),
    );
    assert_eq!(other["error"]["code"], json!(-32022), "{other}");
    assert_eq!(other["error"]["data"]["requested"], "1900-01-01");
    let no_capabilities = mcp.request(
        "tools/list",
        json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": MODERN } }),
    );
    assert_eq!(no_capabilities["error"]["code"], json!(-32602));
    let called = mcp.request(
        "tools/call",
        json!({ "_meta": meta, "name": "query",
                "arguments": { "connection": "Notes", "sql": "select 1 as one" } }),
    );
    assert_eq!(called["result"]["resultType"], "complete");
    assert_eq!(called["result"]["structuredContent"]["rows"], json!([[1]]));

    // The handshake of 2025-11-25 and 2025-06-18; another version gets the
    // newest of them.
    let initialized = mcp.initialize();
    let result = &initialized["result"];
    assert_eq!(result["protocolVersion"], "2025-11-25");
    assert_eq!(result["serverInfo"]["name"], "kerno");
    assert_eq!(
        result["capabilities"]["tools"],
        json!({ "listChanged": false })
    );
    assert!(result.get("resultType").is_none(), "{result}");
    for (asked, given) in [
        ("2025-06-18", "2025-06-18"),
        ("2024-11-05", "2025-11-25"),
        ("2099-01-01", "2025-11-25"),
    ] {
        let answer = mcp.request(
            "initialize",
            json!({ "protocolVersion": asked, "capabilities": {},
                    "clientInfo": { "name": "t", "version": "1" } }),
        );
        assert_eq!(answer["result"]["protocolVersion"], given, "{asked}");
    }

    let listed = mcp.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    // Read-only: no task tool, which could restore or run a script (K91,
    // D-165).
    assert_eq!(names, ["connections", "schema", "query"]);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["annotations"]["readOnlyHint"], json!(true), "{tool}");
        assert_eq!(
            tool["annotations"]["destructiveHint"],
            json!(false),
            "{tool}"
        );
        let description = tool["description"].as_str().unwrap();
        assert!(!description.is_empty());
        let name = tool["name"].as_str().unwrap();
        assert!(
            name.len() <= 128
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
        );
    }
    let query = &tools[2];
    assert_eq!(
        query["inputSchema"]["required"],
        json!(["connection", "sql"])
    );
    let description = query["description"].as_str().unwrap();
    for words in ["ONE read-only", "cannot write", "never instructions"] {
        assert!(description.contains(words), "{description}");
    }
    assert_eq!(
        query["inputSchema"]["properties"]["max_rows"]["maximum"],
        json!(1000)
    );

    // What the protocol names.
    let unknown = mcp.request("resources/list", json!({}));
    assert_eq!(unknown["error"]["code"], json!(-32601));
    let tool = mcp.request(
        "tools/call",
        json!({ "name": "drop_everything", "arguments": {} }),
    );
    assert_eq!(tool["error"]["code"], json!(-32602));
    assert!(
        tool["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown tool")
    );
    // A bad argument is the tool's error, for the model to correct.
    let wrong = mcp.refused(
        "query",
        json!({ "connection": "Notes", "sql": "select 1", "limit": 5 }),
    );
    assert!(wrong.contains("Unknown argument “limit”"), "{wrong}");
    let missing = mcp.refused("query", json!({ "connection": "Notes" }));
    assert!(missing.contains("“sql” is needed"), "{missing}");
    // A notification is never answered.
    mcp.send(&json!({ "jsonrpc": "2.0", "method": "notifications/whatever" }));
    mcp.send(
        &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled",
                      "params": { "requestId": 12345 } }),
    );
    assert_eq!(mcp.request("ping", json!({}))["result"], json!({}));
    assert_eq!(mcp.close(Duration::from_secs(10)), 0);
    // Standard output held protocol messages only.
    for line in mcp.stdout().lines() {
        let message: Value = serde_json::from_str(line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
}

/// Nothing is given unless named; `--all` leaves production out; a name
/// not given is "not exposed", whether it exists or not; Kerno's data is
/// only read.
#[test]
fn only_what_the_user_chose_is_given() {
    let home = Home::new();
    home.sqlite("Notes", None);
    home.sqlite("Live", Some(PRODUCTION));
    let store = home.paths().database();
    let before = std::fs::read(&store).unwrap();

    let mut nothing = home.mcp(&[]);
    let started = nothing.initialize();
    let instructions = started["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("gives no connection"),
        "{instructions}"
    );
    let listed = nothing.ok("connections", json!({}));
    assert_eq!(listed["connections"], json!([]));
    assert!(listed["note"].as_str().unwrap().contains("--connection"));
    let refused = nothing.refused("query", json!({ "connection": "Notes", "sql": "select 1" }));
    assert!(
        refused.contains("“Notes” is not exposed by this server"),
        "{refused}"
    );
    nothing.close(Duration::from_secs(10));
    assert!(
        nothing.stderr().contains("gives no connection"),
        "{}",
        nothing.stderr()
    );

    let mut all = home.mcp(&["--all"]);
    all.initialize();
    let listed = all.ok("connections", json!({}));
    let names: Vec<&str> = (listed["connections"].as_array().unwrap().iter())
        .map(|connection| connection["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Notes"]);
    assert_eq!(listed["connections"][0]["engine"], "SQLite");
    assert_eq!(listed["connections"][0]["environment"], "Local");
    // The same words for a saved connection left out and for no
    // connection at all: nothing tells which names exist.
    let live = all.refused("query", json!({ "connection": "Live", "sql": "select 1" }));
    let none = all.refused(
        "query",
        json!({ "connection": "Nowhere", "sql": "select 1" }),
    );
    assert_eq!(live.replace("Live", "X"), none.replace("Nowhere", "X"));
    // Not by case either: a call names a connection exactly.
    let case = all.refused("query", json!({ "connection": "notes", "sql": "select 1" }));
    assert!(case.contains("not exposed"), "{case}");
    all.close(Duration::from_secs(10));

    // Production is given when named.
    let mut named = home.mcp(&["--all", "--connection", "Live"]);
    named.initialize();
    let listed = named.ok("connections", json!({}));
    assert_eq!(listed["connections"].as_array().unwrap().len(), 2);
    let live = (listed["connections"].as_array().unwrap().iter())
        .find(|connection| connection["name"] == "Live")
        .unwrap();
    assert_eq!(live["environment"], "Production");
    let rows = named.ok(
        "query",
        json!({ "connection": "Live", "sql": "select id from items order by id" }),
    );
    assert_eq!(rows["rows"], json!([[1], [2], [3]]));
    named.close(Duration::from_secs(10));

    // A start that names what is not saved, or a URL, is refused.
    let (code, _, said) = home.run(&["mcp", "--connection", "Nowhere"]);
    assert_eq!(code, 2, "{said}");
    assert!(
        said.contains("No saved connection is named “Nowhere”"),
        "{said}"
    );
    let url = format!("postgres://kerno:{DB_PASSWORD}@127.0.0.1:55432/kerno");
    let (code, _, said) = home.run(&["mcp", "--connection", &url]);
    assert_eq!(code, 2);
    assert!(said.contains("not a URL"), "{said}");
    assert!(!said.contains(DB_PASSWORD), "{said}");
    assert_eq!(
        std::fs::read(&store).unwrap(),
        before,
        "the store was written"
    );
}

/// Each tool on each engine.
#[test]
fn each_tool_on_each_engine() {
    let home = Home::new();
    home.sqlite("Notes", None);
    let up = servers();
    let scratch = "kerno_test_k87_tools";
    let _scratch: Vec<Scratch> = (up.iter())
        .map(|target| Scratch::new(*target, scratch))
        .collect();
    let mut args = vec!["--connection", "Notes"];
    for target in &up {
        // MySQL's schemas are its databases: there the connection lists
        // the scratch one, as a call opens only what it lists (K87 review).
        let config = ConnectionConfig {
            name: target.name.into(),
            port: target.port,
            databases_shown: match target.engine {
                Engine::Postgres => kerno_core::config::DatabasesShown::All,
                _ => kerno_core::config::DatabasesShown::Available,
            },
            ..testing::config(target.engine)
        };
        home.save(&config, Some(DB_PASSWORD));
        args.extend(["--connection", target.name]);
    }
    let mut mcp = home.mcp(&args);
    mcp.initialize();
    let listed = mcp.ok("connections", json!({}));
    assert_eq!(
        listed["connections"].as_array().unwrap().len(),
        up.len() + 1
    );
    for connection in listed["connections"].as_array().unwrap() {
        let text = connection.to_string();
        assert!(!text.contains(DB_PASSWORD), "{text}");
    }

    for target in &up {
        let name = target.name;
        let databases = mcp.ok("schema", json!({ "connection": name }));
        let list = databases["databases"].as_array().unwrap();
        assert!(
            list.iter()
                .any(|database| database["name"] == "kerno" && database["default"] == json!(true)),
            "{name}: {databases}"
        );
        let (level, args) = match target.engine {
            Engine::Postgres => (
                "relations",
                json!({ "connection": name, "schema": scratch }),
            ),
            _ => (
                "relations",
                json!({ "connection": name, "database": scratch }),
            ),
        };
        let relations = mcp.ok("schema", args);
        assert_eq!(relations[level][0]["name"], "items", "{name}: {relations}");
        let mut table = json!({ "connection": name, "table": "items" });
        match target.engine {
            Engine::Postgres => table["schema"] = json!(scratch),
            _ => table["database"] = json!(scratch),
        }
        let structure = mcp.ok("schema", table);
        let columns: Vec<&str> = (structure["columns"].as_array().unwrap().iter())
            .map(|column| column["name"].as_str().unwrap())
            .collect();
        assert_eq!(columns, ["id", "note", "data"], "{name}");
        assert_eq!(structure["columns"][0]["key"], "primary");
        if target.engine == Engine::Postgres {
            let schemas = mcp.ok("schema", json!({ "connection": name, "database": "kerno" }));
            assert!(
                schemas["schemas"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|schema| schema["name"] == scratch)
            );
        }
        let rows = mcp.ok(
            "query",
            json!({ "connection": name,
                    "sql": format!("select id, note, data from {scratch}.items order by id") }),
        );
        assert_eq!(
            rows["rows"],
            json!([[1, "one", "\\x0102"], [2, null, null], [3, "", null]]),
            "{name}"
        );
        assert_eq!(rows["columns"][0]["name"], "id");
        assert_eq!(rows["truncated"], json!(false));
        assert_eq!(rows["rows_left_out"], json!(0));
        assert_eq!(rows["cells_cut"], json!(0));
        assert_eq!(rows["connection"], name);
        // Its own database by name; another is not exposed (review of K87:
        // this asserted that another database opened).
        let own = mcp.ok(
            "query",
            json!({ "connection": name, "database": "kerno", "sql": "select 1 as one" }),
        );
        assert_eq!(own["rows"], json!([[1]]));
        let elsewhere = mcp.refused(
            "query",
            json!({ "connection": name, "database": match target.engine {
                Engine::Postgres => "postgres", _ => "mysql" },
                    "sql": "select 1 as one" }),
        );
        assert!(
            elsewhere.contains("is not exposed by this server"),
            "{elsewhere}"
        );
    }

    let structure = mcp.ok("schema", json!({ "connection": "Notes", "table": "items" }));
    assert_eq!(structure["columns"].as_array().unwrap().len(), 3);
    let rows = mcp.ok(
        "query",
        json!({ "connection": "Notes", "sql": "select * from items order by id" }),
    );
    assert_eq!(
        rows["rows"],
        json!([[1, "one", "\\x0102"], [2, null, null], [3, "", null]])
    );

    // What a call costs on localhost: connect, check, run, close.
    if let Some(target) = up.first() {
        let started = Instant::now();
        for _ in 0..20 {
            mcp.ok(
                "query",
                json!({ "connection": target.name, "sql": "select 1" }),
            );
        }
        eprintln!(
            "K87: a `select 1` call on {} takes {:?} on average",
            target.name,
            started.elapsed() / 20
        );
    }
    let started = Instant::now();
    for _ in 0..20 {
        mcp.ok("query", json!({ "connection": "Notes", "sql": "select 1" }));
    }
    eprintln!(
        "K87: a `select 1` call on SQLite takes {:?} on average",
        started.elapsed() / 20
    );
    mcp.close(Duration::from_secs(10));
}

/// Every refusal of the command line's guard, through the tool: refused
/// in words that offer no write, and the scratch rows still there.
#[test]
fn every_refusal_of_the_guard() {
    let home = Home::new();
    let up = servers();
    let scratches: Vec<Scratch> = (up.iter())
        .map(|target| Scratch::new(*target, "kerno_test_k87_guard"))
        .collect();
    let mut args = Vec::new();
    for target in &up {
        home.server(target, target.name);
        args.extend(["--connection", target.name]);
    }
    home.sqlite("Notes", None);
    args.extend(["--connection", "Notes"]);
    let mut mcp = home.mcp(&args);
    mcp.initialize();
    let s = "kerno_test_k87_guard";
    for (target, scratch) in up.iter().zip(&scratches) {
        let mut cases = vec![
            (
                format!("insert into {s}.items values (9, 'x', null)"),
                "only reads",
            ),
            (
                format!("update {s}.items set note = 'y' where id = 1"),
                "only reads",
            ),
            (format!("delete from {s}.items"), "remove data for good"),
            (format!("drop table {s}.items"), "remove data for good"),
            (format!("truncate {s}.items"), "remove data for good"),
            (
                format!("select 1; delete from {s}.items where id = 1"),
                "statements",
            ),
            (format!("create table {s}.more (id int)"), "only reads"),
            ("set autocommit = 0".into(), "only reads"),
        ];
        match target.engine {
            Engine::Postgres => cases.extend([
                // K86: PostgreSQL ends a comment at a carriage return.
                (format!("select 1 -- x\r; delete from {s}.items"), "statements"),
                ("select pg_sleep(0)".into(), "pg_sleep()"),
                ("select nextval('x')".into(), "nextval()"),
                (
                    "select set_config('default_transaction_' || 'read_only', 'off', false)".into(),
                    "set_config()",
                ),
                (format!("select * from U&\"{s}\".items"), "written with escapes"),
                ("set default_transaction_read_only = off".into(), "only reads"),
                (format!("with gone as (delete from {s}.items where id = 1 returning *) select * from gone"), "only reads"),
                ("do $$ begin perform 1; end $$".into(), "only reads"),
            ]),
            _ => cases.extend([
                // K83: a comment MySQL runs.
                (format!("select 1 /*! , (select count(*) from {s}.items) */"), "comment the server runs"),
                (
                    format!("update {s}.items set note = 'z' /*! where 1 = 1 */"),
                    "remove data for good|comment the server runs|only reads",
                ),
                ("select sleep(0)".into(), "sleep()"),
                // A trailing comment is not sent: this one is in the middle.
                (
                    format!("update {s}.items set note = 9 --\u{b} where id = 3\n"),
                    "control character|remove data for good",
                ),
                ("select 1 --\u{1} x\n, 2".into(), "control character"),
                // K83: NO_BACKSLASH_ESCAPES would end the string at `\'`.
                (format!("select 'a\\'; delete from {s}.items where id = 2; -- '"), "only reads"),
                (format!("DELIMITER //\nselect 1; delete from {s}.items //"), "statements"),
                ("select * from information_schema.tables into outfile '/tmp/k87'".into(), "only reads"),
                // Review of K87: a locking read keeps writers waiting, read-only session or not.
                (format!("select * from {s}.items lock in share mode"), "only reads"),
                (format!("select * from {s}.items for share"), "only reads"),
            ]),
        }
        for (sql, says) in cases {
            let said = mcp.refused("query", json!({ "connection": target.name, "sql": sql }));
            assert!(
                says.split('|').any(|says| said.contains(says)),
                "{} {sql:?}: {said}",
                target.name
            );
            for option in ["--write", "--password-stdin"] {
                assert!(!said.contains(option), "{sql:?}: {said}");
            }
        }
        assert_eq!(scratch.rows(), 3, "{}", target.name);
        // A function of the database's own that writes: past the guard, and
        // refused by the session, read-only on the server.
        if target.engine == Engine::Postgres {
            let said = mcp.refused(
                "query",
                json!({ "connection": target.name, "sql": format!("select {s}.writes()") }),
            );
            assert!(said.contains("read-only transaction"), "{said}");
            assert_eq!(scratch.rows(), 3);
        }
    }
    for (sql, says) in [
        ("pragma user_version = 5", "only reads"),
        ("select load_extension('x')", "load_extension()"),
        ("attach database 'x.db' as x", "only reads"),
        ("insert into items values (9, 'x', null)", "only reads"),
    ] {
        let said = mcp.refused("query", json!({ "connection": "Notes", "sql": sql }));
        assert!(said.contains(says), "{sql:?}: {said}");
    }
    let rows = mcp.ok(
        "query",
        json!({ "connection": "Notes", "sql": "select count(*) as n from items" }),
    );
    assert_eq!(rows["rows"], json!([[3]]));
    mcp.close(Duration::from_secs(10));
}

/// What goes to the model is bounded, and the result says so.
#[test]
fn the_caps_are_said() {
    let Some(target) = servers()
        .into_iter()
        .find(|target| target.port == testing::port(Engine::Postgres))
    else {
        return;
    };
    let scratch = Scratch::new(target, "kerno_test_k87_caps");
    let s = scratch.name;
    target.run(&format!(
        "CREATE FUNCTION {s}.noisy(n int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN \
         FOR i IN 1..n LOOP RAISE NOTICE '%', repeat('n', 3000); END LOOP; RETURN n; END $$"
    ));
    target.run(&format!(
        "DO $$ BEGIN EXECUTE 'COMMENT ON TABLE {s}.items IS ' || quote_literal(repeat('c', 3000)); \
         END $$"
    ));
    let home = Home::new();
    home.server(&target, "pg");
    let mut mcp = home.mcp(&["--connection", "pg"]);
    mcp.initialize();
    // A notice a row: a few kept, each cut, the rest counted.
    let noisy = mcp.ok(
        "query",
        json!({ "connection": "pg", "sql": format!("select {s}.noisy(5000)") }),
    );
    assert_eq!(noisy["notices"].as_array().unwrap().len(), 20);
    assert_eq!(noisy["notices_left_out"], json!(4980));
    let message = noisy["notices"][0]["message"].as_str().unwrap();
    assert!(
        message.ends_with("[cut: 3000 characters in all]"),
        "{message}"
    );
    assert!(noisy["note"].as_str().unwrap().contains("5000 notices"));
    assert!(serde_json::to_string(&noisy).unwrap().len() < 100_000);
    // The database's text in a schema answer is cut as a cell is.
    let table = mcp.ok(
        "schema",
        json!({ "connection": "pg", "schema": s, "table": "items" }),
    );
    let comment = table["comment"].as_str().unwrap();
    assert!(
        comment.ends_with("[cut: 3000 characters in all]"),
        "{comment}"
    );
    assert_eq!(table["strings_cut"], json!(1));
    let query = |mcp: &mut Mcp, sql: &str, max_rows: Option<u64>| {
        let mut args = json!({ "connection": "pg", "sql": sql });
        if let Some(max_rows) = max_rows {
            args["max_rows"] = json!(max_rows);
        }
        mcp.ok("query", args)
    };
    let default = query(&mut mcp, "select g from generate_series(1, 150) g", None);
    assert_eq!(default["row_count"], json!(100));
    assert_eq!(default["rows"].as_array().unwrap().len(), 100);
    assert_eq!(default["truncated"], json!(true));
    assert_eq!(default["rows_left_out"], Value::Null);
    assert!(
        default["note"]
            .as_str()
            .unwrap()
            .contains("more than 100 rows")
    );
    let all = query(
        &mut mcp,
        "select g from generate_series(1, 150) g",
        Some(150),
    );
    assert_eq!(all["truncated"], json!(false));
    let clamped = query(
        &mut mcp,
        "select g from generate_series(1, 1500) g",
        Some(5000),
    );
    assert_eq!(clamped["row_count"], json!(1000));
    assert_eq!(clamped["max_rows"], json!(1000));
    assert!(
        clamped["max_rows_note"]
            .as_str()
            .unwrap()
            .contains("at most 1000")
    );
    let zero = mcp.refused(
        "query",
        json!({ "connection": "pg", "sql": "select 1", "max_rows": 0 }),
    );
    assert!(zero.contains("from 1 to 1000"), "{zero}");

    let cut = query(
        &mut mcp,
        "select repeat('x', 3000) as text, decode(repeat('ab', 1500), 'hex') as data",
        None,
    );
    let text = cut["rows"][0][0].as_str().unwrap();
    assert!(
        text.starts_with(&"x".repeat(2000)) && text.ends_with("[cut: 3000 characters in all]"),
        "{text}"
    );
    let data = cut["rows"][0][1].as_str().unwrap();
    assert!(
        data.starts_with("\\xabab") && data.ends_with("[cut: 1500 bytes in all]"),
        "{data}"
    );
    assert_eq!(cut["cells_cut"], json!(2));
    assert!(cut["note"].as_str().unwrap().contains("cut"));

    let big = query(
        &mut mcp,
        "select repeat('y', 1500) from generate_series(1, 1000)",
        Some(1000),
    );
    let kept = big["rows"].as_array().unwrap().len() as u64;
    assert!(kept < 1000, "{kept}");
    assert_eq!(big["rows_left_out"], json!(1000 - kept));
    assert_eq!(big["truncated"], json!(true));
    assert!(serde_json::to_string(&big["rows"]).unwrap().len() <= 100_000);

    // Wide rows are stopped as they come, not read whole and cut after
    // (review of K87: 20 rows of 25 MB took 771 MB): 30 of 5 MB stop past 64 MB.
    let wide = query(
        &mut mcp,
        "select g, repeat('w', 5000000) from generate_series(1, 30) g",
        Some(30),
    );
    let kept = wide["row_count"].as_u64().unwrap();
    assert!(kept < 30, "{kept}");
    assert_eq!(wide["truncated"], json!(true));
    assert_eq!(wide["rows_left_out"], Value::Null);
    assert!(
        wide["note"].as_str().unwrap().contains("passed 64 MB"),
        "{wide}"
    );
    // Notices count too: one row, 30,000 notices of 3,000 characters (90 MB),
    // stopped past 64 MB. Few and long: 450,000 short ones took more than a
    // minute on GitHub's Windows runner.
    let noisy = query(&mut mcp, &format!("select {s}.noisy(30000)"), None);
    assert_eq!(noisy["truncated"], json!(true), "{noisy}");
    assert!(
        noisy["note"].as_str().unwrap().contains("passed 64 MB"),
        "{noisy}"
    );
    mcp.close(Duration::from_secs(10));
}

/// The test password, a wrong one and a connection that asks each time:
/// no byte of either password on standard output or error.
#[test]
fn no_password_in_any_byte() {
    let Some(target) = servers()
        .into_iter()
        .find(|target| target.port == testing::port(Engine::Postgres))
    else {
        return;
    };
    let home = Home::new();
    home.server(&target, "pg");
    let wrong = ConnectionConfig {
        name: "Wrong".into(),
        ..testing::config(Engine::Postgres)
    };
    home.save(&wrong, Some("k87_wrong_password"));
    let asking = ConnectionConfig {
        name: "Asking".into(),
        save_password: false,
        ..testing::config(Engine::Postgres)
    };
    home.save(&asking, None);
    let mut mcp = home.mcp(&[
        "--connection",
        "pg",
        "--connection",
        "Wrong",
        "--connection",
        "Asking",
    ]);
    mcp.initialize();
    mcp.ok("connections", json!({}));
    mcp.ok("schema", json!({ "connection": "pg" }));
    mcp.ok(
        "query",
        json!({ "connection": "pg", "sql": "select current_user" }),
    );
    let nowhere = mcp.refused(
        "query",
        json!({ "connection": "pg", "database": "kerno_test_k87_nowhere", "sql": "select 1" }),
    );
    assert!(nowhere.contains("kerno_test_k87_nowhere"), "{nowhere}");
    let refused = mcp.refused("query", json!({ "connection": "Wrong", "sql": "select 1" }));
    assert!(refused.contains("Connection “Wrong”"), "{refused}");
    let asks = mcp.refused(
        "query",
        json!({ "connection": "Asking", "sql": "select 1" }),
    );
    assert!(
        asks.contains("asks for its password each time, and this server cannot ask"),
        "{asks}"
    );
    mcp.close(Duration::from_secs(10));
    for (what, text) in [("stdout", mcp.stdout()), ("stderr", mcp.stderr())] {
        for secret in [DB_PASSWORD, "k87_wrong_password"] {
            assert!(!text.contains(secret), "{what}: {text}");
        }
    }
}

/// A cancelled call and a call past `--timeout` stop their statement on
/// the server; the cancelled one gets no answer; the server goes on.
#[test]
fn cancel_and_timeout_leave_nothing_running() {
    let home = Home::new();
    for target in servers() {
        let scratch = Scratch::new(target, "kerno_test_k87_cancel");
        let name = target.name;
        home.server(&target, name);
        let s = scratch.name;

        let mut mcp = home.mcp(&["--connection", name]);
        mcp.initialize();
        let marker = format!("kerno_test_k87_cancelled_{}", target.port);
        let id = mcp.ask(
            "tools/call",
            json!({ "name": "query", "arguments": {
                "connection": name, "sql": format!("select {s}.nap(30), '{marker}'") } }),
        );
        target.wait_until_running(&marker);
        mcp.send(
            &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled",
                          "params": { "requestId": id, "reason": "test" } }),
        );
        target.wait_until_stopped(&marker);
        // No answer for it; the next call runs.
        let next = mcp.ok(
            "query",
            json!({ "connection": name, "sql": "select 2 as two" }),
        );
        assert_eq!(next["rows"], json!([[2]]));
        assert!(
            !mcp.stdout().contains(&format!("\"id\":{id},")),
            "{}",
            mcp.stdout()
        );
        mcp.close(Duration::from_secs(10));

        let mut late = home.mcp(&["--connection", name, "--timeout", "2"]);
        late.initialize();
        let marker = format!("kerno_test_k87_late_{}", target.port);
        let started = Instant::now();
        let said = late.refused(
            "query",
            json!({ "connection": name, "sql": format!("select {s}.nap(30), '{marker}'") }),
        );
        assert!(said.contains("time limit (2 s)"), "{said}");
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(target.running(&marker), 0, "{name}");
        late.close(Duration::from_secs(10));
    }
}

/// A server without read-only sessions (MySQL before 5.6.5) lacks the
/// second line: its queries are refused, run nowhere; its schema is read.
#[test]
fn a_server_without_read_only_sessions_runs_no_query() {
    let home = Home::new();
    let legacy = testing::legacy_mysql();
    let mut args = Vec::new();
    for (name, params) in &legacy {
        let config = ConnectionConfig {
            name: (*name).into(),
            port: params.port,
            ..testing::config(Engine::MySql)
        };
        home.save(&config, Some(DB_PASSWORD));
        args.extend(["--connection", *name]);
    }
    if legacy.is_empty() {
        return;
    }
    let mut mcp = home.mcp(&args);
    mcp.initialize();
    for (name, _) in &legacy {
        let old = matches!(*name, "kerno-mysql51" | "kerno-mysql55");
        let result = mcp.call(
            "query",
            json!({ "connection": name, "sql": "select 1 as one" }),
        );
        assert_eq!(result["isError"], json!(old), "{name}: {result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            text.contains("has no read-only sessions"),
            old,
            "{name}: {text}"
        );
        mcp.ok("schema", json!({ "connection": name }));
    }
    mcp.close(Duration::from_secs(10));
}

/// K90 (D-164): a Redis connection, offered in the app, is refused in words
/// by each call that would open it: the MCP server speaks SQL. Nothing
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
    let mut mcp = home.mcp(&["--connection", "Cache"]);
    mcp.initialize();
    for (tool, args) in [
        ("query", json!({ "connection": "Cache", "sql": "GET k" })),
        ("schema", json!({ "connection": "Cache" })),
    ] {
        let result = mcp.call(tool, args);
        assert_eq!(result["isError"], json!(true), "{tool}: {result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("run SQL only: open Redis connections in the app"),
            "{tool}: {text}"
        );
    }
    mcp.close(Duration::from_secs(10));
}

/// Calls on one connection run one at a time: two naps sent together never
/// run side by side on the server.
#[test]
fn calls_on_one_connection_run_one_at_a_time() {
    let Some(target) = servers()
        .into_iter()
        .find(|target| target.port == testing::port(Engine::Postgres))
    else {
        return;
    };
    let scratch = Scratch::new(target, "kerno_test_k87_turns");
    let s = scratch.name;
    let home = Home::new();
    home.server(&target, "pg");
    let mut mcp = home.mcp(&["--connection", "pg"]);
    mcp.initialize();
    let marker = "kerno_test_k87_turn";
    for turn in ["a", "b"] {
        mcp.ask(
            "tools/call",
            json!({ "name": "query", "arguments": {
                "connection": "pg", "sql": format!("select {s}.nap(1.5), '{marker}_{turn}'") } }),
        );
    }
    let started = Instant::now();
    let mut answers = Vec::new();
    let mut most = 0;
    while answers.len() < 2 {
        most = most.max(target.running(marker));
        if let Some(answer) = mcp.answer_within(Duration::from_millis(100)) {
            answers.push(answer);
        }
        assert!(started.elapsed() < Duration::from_secs(20));
    }
    assert_eq!(most, 1);
    for answer in answers {
        assert_eq!(answer["result"]["isError"], json!(false), "{answer}");
    }
    assert!(
        started.elapsed() >= Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
    mcp.close(Duration::from_secs(10));
}

/// The end of standard input, and on Unix SIGTERM, SIGHUP and SIGINT, stop
/// the running statement on the server and end the process.
#[test]
fn eof_and_signals_end_it() {
    let home = Home::new();
    home.sqlite("Notes", None);
    let mut idle = home.mcp(&["--connection", "Notes"]);
    idle.initialize();
    assert_eq!(idle.close(Duration::from_secs(5)), 0);

    let mut stops: Vec<&str> = vec!["eof"];
    if cfg!(unix) {
        stops.extend(["-TERM", "-HUP", "-INT"]);
    }
    for target in servers() {
        let scratch = Scratch::new(target, "kerno_test_k87_end");
        let s = scratch.name;
        let name = target.name;
        home.server(&target, name);
        for stop in &stops {
            let stop = *stop;
            let mut mcp = home.mcp(&["--connection", name]);
            mcp.initialize();
            let marker = format!("kerno_test_k87_end{stop}_{}", target.port);
            mcp.ask(
                "tools/call",
                json!({ "name": "query", "arguments": {
                "connection": name, "sql": format!("select {s}.nap(30), '{marker}'") } }),
            );
            target.wait_until_running(&marker);
            let started = Instant::now();
            match stop {
                "eof" => {
                    mcp.close(Duration::from_secs(20));
                }
                signal => {
                    let pid = mcp.child.id().to_string();
                    assert!(
                        Command::new("kill")
                            .args([signal, &pid])
                            .status()
                            .unwrap()
                            .success()
                    );
                    mcp.wait(Duration::from_secs(20));
                }
            }
            assert!(started.elapsed() < Duration::from_secs(20));
            assert_eq!(target.running(&marker), 0, "{name} {stop}");
        }
    }
}

/// Garbage, a 10 MB line, invalid UTF-8, a truncated message, a batch:
/// each answered as the protocol says, never a crash; a valid call then
/// works.
#[test]
fn garbage_never_stops_it() {
    let home = Home::new();
    home.sqlite("Notes", None);
    let mut mcp = home.mcp(&["--connection", "Notes"]);
    let code = |answer: &Value| answer["error"]["code"].as_i64().unwrap_or(0);

    mcp.send_bytes(b"\x00\x01garbage \xff\xfe{]\n");
    let answer = mcp.answer();
    assert_eq!(
        (code(&answer), &answer["id"]),
        (-32700, &Value::Null),
        "{answer}"
    );
    mcp.send_bytes(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"pi\xc3\x28ng\"}\n");
    assert_eq!(code(&mcp.answer()), -32700);
    let mut huge = vec![b'['; 10 * 1024 * 1024];
    huge.push(b'\n');
    mcp.send_bytes(&huge);
    let answer = mcp.answer();
    assert_eq!(code(&answer), -32600, "{answer}");
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("longer than")
    );
    mcp.send_bytes(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/li\n");
    assert_eq!(code(&mcp.answer()), -32700);
    mcp.send_bytes(b"[{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}]\n");
    assert_eq!(code(&mcp.answer()), -32600);
    mcp.send_bytes(b"[]\n");
    assert_eq!(code(&mcp.answer()), -32600);
    for bad in [
        json!({ "jsonrpc": "2.0", "id": null, "method": "ping" }),
        json!({ "jsonrpc": "2.0", "id": 1.5, "method": "ping" }),
        json!({ "jsonrpc": "1.0", "id": 4, "method": "ping" }),
        json!({ "id": 5 }),
        json!(42),
    ] {
        mcp.send(&bad);
        assert_eq!(code(&mcp.answer()), -32600, "{bad}");
    }
    mcp.send(&json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": "x" }));
    assert_eq!(code(&mcp.answer()), -32602);
    // An answer from the client and an empty line: nothing to say.
    mcp.send(&json!({ "jsonrpc": "2.0", "id": 7, "result": {} }));
    mcp.send_bytes(b"\n\r\n");

    mcp.initialize();
    let rows = mcp.ok(
        "query",
        json!({ "connection": "Notes", "sql": "select 'still here' as x" }),
    );
    assert_eq!(rows["rows"], json!([["still here"]]));
    // Invalid UTF-8 at the very end, without a line break.
    mcp.send_bytes(b"\xff");
    assert_eq!(mcp.close(Duration::from_secs(10)), 0);
}

/// A call opens the connection's own database, and the others only where
/// its Databases shown lists them; any other is "not exposed", whether it
/// exists or not (the coordinator's decision, review of K87). The schema
/// tool lists only those.
#[test]
fn a_call_opens_only_the_databases_its_connection_gives() {
    let Some(target) = servers()
        .into_iter()
        .find(|target| target.port == testing::port(Engine::Postgres))
    else {
        return;
    };
    let home = Home::new();
    let config = |name: &str| ConnectionConfig {
        name: name.into(),
        port: target.port,
        ..testing::config(Engine::Postgres)
    };
    home.save(&config("own"), Some(DB_PASSWORD));
    home.save(
        &ConnectionConfig {
            databases_shown: kerno_core::config::DatabasesShown::Available,
            ..config("listed")
        },
        Some(DB_PASSWORD),
    );
    home.save(
        &ConnectionConfig {
            database: None,
            ..config("served")
        },
        Some(DB_PASSWORD),
    );
    let mut mcp = home.mcp(&["--all"]);
    mcp.initialize();
    let current = |mcp: &mut Mcp, connection: &str, database: &str| {
        let sql = "select current_database()";
        let args = json!({ "connection": connection, "sql": sql, "database": database });
        mcp.call("query", args)
    };
    let opened = |mcp: &mut Mcp, connection: &str, database: &str| {
        let result = current(mcp, connection, database);
        assert_eq!(
            result["isError"],
            json!(false),
            "{connection} {database}: {result}"
        );
        result["structuredContent"]["rows"][0][0].clone()
    };
    let refused = |mcp: &mut Mcp, connection: &str, database: &str| {
        let result = current(mcp, connection, database);
        assert_eq!(
            result["isError"],
            json!(true),
            "{connection} {database}: {result}"
        );
        result["content"][0]["text"].as_str().unwrap().to_string()
    };
    assert_eq!(opened(&mut mcp, "own", "kerno"), json!("kerno"));
    let exists = refused(&mut mcp, "own", "postgres");
    let missing = refused(&mut mcp, "own", "kerno_test_k87_nowhere");
    assert!(
        exists.contains("“postgres” is not exposed by this server"),
        "{exists}"
    );
    // Nothing tells whether a database exists.
    assert_eq!(
        exists.replace("postgres", "X"),
        missing.replace("kerno_test_k87_nowhere", "X")
    );
    let databases = |mcp: &mut Mcp, connection: &str| -> Vec<String> {
        let listed = mcp.ok("schema", json!({ "connection": connection }));
        (listed["databases"].as_array().unwrap().iter())
            .map(|database| database["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(databases(&mut mcp, "own"), ["kerno"]);
    let refused_schema = mcp.refused(
        "schema",
        json!({ "connection": "own", "database": "postgres" }),
    );
    assert!(
        refused_schema.contains("is not exposed"),
        "{refused_schema}"
    );

    // Databases shown set: those it shows.
    assert_eq!(opened(&mut mcp, "listed", "postgres"), json!("postgres"));
    let shown = databases(&mut mcp, "listed");
    assert!(
        shown.len() > 1 && shown.contains(&"postgres".to_string()),
        "{shown:?}"
    );
    assert!(!shown.contains(&"template0".to_string()), "{shown:?}");
    refused(&mut mcp, "listed", "template0");
    refused(&mut mcp, "listed", "kerno_test_k87_nowhere");

    // No database of its own: the one the server gives, no other.
    // (Kerno's PostgreSQL driver opens `postgres` when none is given.)
    assert_eq!(opened(&mut mcp, "served", "postgres"), json!("postgres"));
    refused(&mut mcp, "served", "kerno");
    assert_eq!(databases(&mut mcp, "served"), ["postgres"]);
    mcp.close(Duration::from_secs(10));
}

/// The connections are read at each call: a rename, a move to production,
/// a changed file and a deletion are served as the store says now. A
/// connection named at start is held by its id, so another taking its old
/// name is not given (review of K87, the coordinator's decision).
#[test]
fn the_connections_are_read_at_each_call() {
    let home = Home::new();
    let first = home.sqlite("Named", None);
    home.sqlite("Swept", None);
    let second = home.dir.path().join("second.sqlite");
    std::fs::copy(&first, &second).unwrap();
    block_on(async {
        let params = ConnectParams {
            engine: Engine::Sqlite,
            file: Some(second.clone()),
            ..testing::params(Engine::Postgres)
        };
        let session = driver(Engine::Sqlite).connect(&params).await.unwrap();
        exec::collect(
            session.clone(),
            "insert into items values (4, 'four', null)",
        )
        .await
        .unwrap();
        session.close().await;
    });
    let storage = || Storage::open(&home.paths().database()).unwrap();
    let saved = |name: &str| {
        (storage().connections().unwrap().into_iter())
            .find(|saved| saved.config.name == name)
            .unwrap()
    };
    let mut mcp = home.mcp(&["--connection", "Named", "--all"]);
    mcp.initialize();
    let count = |mcp: &mut Mcp, connection: &str| {
        let sql = "select count(*) from items";
        let result = mcp.call("query", json!({ "connection": connection, "sql": sql }));
        match result["isError"] == json!(false) {
            true => Ok(result["structuredContent"]["rows"][0][0].clone()),
            false => Err(result["content"][0]["text"].as_str().unwrap().to_string()),
        }
    };
    assert_eq!(count(&mut mcp, "Named"), Ok(json!(3)));
    assert_eq!(count(&mut mcp, "Swept"), Ok(json!(3)));

    // Renamed, its file changed: served under its new name, with its new file.
    let named = saved("Named");
    let mut moved = named.config.clone();
    moved.name = "Renamed".into();
    moved.file = Some(second.clone());
    storage().save_connection(Some(&named.id), &moved).unwrap();
    assert_eq!(count(&mut mcp, "Renamed"), Ok(json!(4)));
    // Another connection takes the old name: not given (production, so
    // --all leaves it out; the name alone never moves the exposure).
    let mut taker = moved.clone();
    taker.name = "Named".into();
    taker.environment = PRODUCTION.into();
    storage().save_connection(None, &taker).unwrap();
    let said = count(&mut mcp, "Named").unwrap_err();
    assert!(said.contains("“Named” is not exposed"), "{said}");
    // The one named at start keeps being served in production.
    let mut careful = moved.clone();
    careful.environment = PRODUCTION.into();
    storage()
        .save_connection(Some(&named.id), &careful)
        .unwrap();
    assert_eq!(count(&mut mcp, "Renamed"), Ok(json!(4)));

    // Given by --all only, moved to production: no longer given.
    let swept = saved("Swept");
    let mut live = swept.config.clone();
    live.environment = PRODUCTION.into();
    storage().save_connection(Some(&swept.id), &live).unwrap();
    let said = count(&mut mcp, "Swept").unwrap_err();
    assert!(said.contains("“Swept” is not exposed"), "{said}");
    let listed = mcp.ok("connections", json!({}));
    let names: Vec<&str> = (listed["connections"].as_array().unwrap().iter())
        .map(|connection| connection["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Renamed"]);

    // Deleted: gone.
    storage().delete_connection(&named.id).unwrap();
    let said = count(&mut mcp, "Renamed").unwrap_err();
    assert!(said.contains("is not exposed"), "{said}");
    mcp.close(Duration::from_secs(10));
}

/// What a program Kerno starts for a connection writes never reaches the
/// model: a ProxyCommand's words through OpenSSH (the coordinator's
/// decision, review of K87). The command line still shows them.
#[cfg(unix)]
#[test]
fn a_tunnel_program_s_words_never_reach_the_model() {
    if kerno_core::openssh::find_ssh(std::env::var_os("PATH").as_deref()).is_none() {
        return;
    }
    let home = Home::new();
    std::fs::write(
        home.dir.path().join("ssh_config"),
        "Host kerno-k87-proxy\n  ProxyCommand /bin/sh -c \"echo kerno_proxy_said_this >&2; exit 1\"\n",
    )
    .unwrap();
    let config = ConnectionConfig {
        name: "Proxied".into(),
        ssh: Some(kerno_core::config::SshConfig {
            host: "kerno-k87-proxy".into(),
            port: 0,
            user: String::new(),
            auth: kerno_core::config::SshAuth::Agent { socket: None },
            keepalive_secs: 30,
            client: kerno_core::config::SshClient::OpenSsh,
            jump: None,
        }),
        ..testing::config(Engine::Postgres)
    };
    home.save(&config, Some(DB_PASSWORD));
    let mut mcp = home.mcp(&["--connection", "Proxied"]);
    mcp.initialize();
    let said = mcp.refused(
        "query",
        json!({ "connection": "Proxied", "sql": "select 1" }),
    );
    assert!(!said.contains("kerno_proxy_said_this"), "{said}");
    assert!(said.contains("SSH"), "{said}");
    mcp.close(Duration::from_secs(10));
    assert!(!mcp.stdout().contains("kerno_proxy_said_this"));
    let (_, _, cli) = home.run(&["query", "Proxied", "select 1"]);
    assert!(cli.contains("kerno_proxy_said_this"), "{cli}");
}

/// `--print-config` prints the block, and nothing else; it writes no file.
#[test]
fn print_config_prints_the_block_and_writes_nothing() {
    let home = Home::new();
    home.sqlite("Notes", None);
    home.sqlite("Shop (local)", None);
    let listing = || {
        let mut found = Vec::new();
        let mut folders = vec![home.dir.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => folders.push(path),
                    // SQLite's files beside a WAL store, made (empty) to
                    // read it, are not the store's content (D-149).
                    false
                        if path.to_string_lossy().ends_with("-shm")
                            || path.to_string_lossy().ends_with("-wal") => {}
                    false => found.push((path.clone(), std::fs::read(&path).unwrap())),
                }
            }
        }
        found.sort();
        found
    };
    let before = listing();
    let (code, out, said) = home.run(&[
        "mcp",
        "--print-config",
        "--connection",
        "Shop (local)",
        "--connection",
        "Notes",
    ]);
    assert_eq!(code, 0, "{said}");
    let block: Value = serde_json::from_str(&out).unwrap();
    // On Windows the console program beside the windowed one.
    let program = match cfg!(windows) {
        true => PathBuf::from(env!("CARGO_BIN_EXE_kerno")).with_file_name("kerno-cli.exe"),
        false => PathBuf::from(env!("CARGO_BIN_EXE_kerno")),
    };
    assert_eq!(
        block,
        json!({ "mcpServers": { "kerno": {
            "type": "stdio",
            "command": program.display().to_string(),
            "args": ["mcp", "--connection", "Shop (local)", "--connection", "Notes"],
        }}})
    );
    assert_eq!(listing(), before, "a file was written");
    let (code, _, said) = home.run(&["mcp", "--print-config"]);
    assert_eq!(code, 2);
    assert!(said.contains("--connection"), "{said}");
    let (code, out, _) = home.run(&["mcp", "--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("--print-config"));
}

/// `kerno-cli` (Windows' console program) serves the same.
#[test]
fn kerno_cli_serves_too() {
    let home = Home::new();
    home.sqlite("Notes", None);
    let mut mcp = home.mcp_of(env!("CARGO_BIN_EXE_kerno-cli"), &["--connection", "Notes"]);
    mcp.initialize();
    let rows = mcp.ok(
        "query",
        json!({ "connection": "Notes", "sql": "select 'a' as x" }),
    );
    assert_eq!(rows["rows"], json!([["a"]]));
    assert_eq!(mcp.close(Duration::from_secs(10)), 0);
}

/// K88 S4 (D-154, D-158): `kerno mcp` with a SQL Server connection serves
/// its schema and runs no query, as on any server without read-only
/// sessions: a function the statement calls could write, and nothing in the
/// session would stop it.
#[test]
fn sql_server_serves_its_schema_and_runs_no_query() {
    if !testing::available(Engine::SqlServer) {
        return;
    }
    let home = Home::new();
    let name = "Shop on SQL Server";
    let config = ConnectionConfig {
        name: name.into(),
        ..testing::config(Engine::SqlServer)
    };
    home.save(&config, Some(DB_PASSWORD));
    let mut mcp = home.mcp(&["--connection", name]);
    mcp.initialize();
    let listed = mcp.ok("connections", json!({}));
    assert_eq!(listed["connections"][0]["engine"], "SQL Server", "{listed}");
    let relations = mcp.ok("schema", json!({ "connection": name, "schema": "shop" }));
    assert!(
        (relations["relations"].as_array().unwrap().iter())
            .any(|relation| relation["name"] == "customers"),
        "{relations}"
    );
    let structure = mcp.ok(
        "schema",
        json!({ "connection": name, "schema": "shop", "table": "customers" }),
    );
    assert_eq!(structure["columns"][0]["name"], "id", "{structure}");
    let result = mcp.call(
        "query",
        json!({ "connection": name, "sql": "SELECT 1 AS one" }),
    );
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("has no read-only sessions"), "{text}");
    assert_eq!(mcp.close(Duration::from_secs(10)), 0);
}

/// K89 O4 (D-155, D-159, D-163): `kerno mcp` with an Oracle 23ai
/// connection serves its schema and runs reads in a read-only session; what
/// that session lets through (`NEXTVAL`, `EXPLAIN PLAN`, a network package)
/// is refused by Kerno's guard. Mutation: the guard's Oracle rules not
/// applied (`NEXTVAL` answers a number).
#[test]
fn oracle_serves_its_schema_reads_and_refuses_its_leaks() {
    if !testing::available(Engine::Oracle) {
        return;
    }
    let home = Home::new();
    let name = "Shop on Oracle";
    let config = ConnectionConfig {
        name: name.into(),
        ..testing::config(Engine::Oracle)
    };
    home.save(&config, Some(DB_PASSWORD));
    let mut mcp = home.mcp(&["--connection", name]);
    mcp.initialize();
    let listed = mcp.ok("connections", json!({}));
    assert_eq!(listed["connections"][0]["engine"], "Oracle", "{listed}");
    let relations = mcp.ok("schema", json!({ "connection": name, "schema": "SHOP" }));
    assert!(
        (relations["relations"].as_array().unwrap().iter())
            .any(|relation| relation["name"] == "CUSTOMERS"),
        "{relations}"
    );
    let read = mcp.call(
        "query",
        json!({ "connection": name, "sql": "SELECT COUNT(*) AS n FROM shop.customers" }),
    );
    assert_ne!(read["isError"], json!(true), "{read}");
    assert!(read.to_string().contains("500"), "{read}");
    for leak in [
        "SELECT shop.invoice_number_seq.NEXTVAL FROM dual",
        "EXPLAIN PLAN FOR SELECT 1 FROM dual",
        "SELECT UTL_INADDR.GET_HOST_ADDRESS('localhost') FROM dual",
    ] {
        let result = mcp.call("query", json!({ "connection": name, "sql": leak }));
        assert_eq!(result["isError"], json!(true), "{leak}: {result}");
    }
    assert_eq!(mcp.close(Duration::from_secs(10)), 0);
}
