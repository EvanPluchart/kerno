//! The Redis driver against both test servers, Valkey 9.2.1 and Redis
//! 8.12.0 (`kerno-redis`, `kerno-redis8`): connect as each user and every
//! failure in words, the read-only guard, keys as bytes, Stop, TLS and the
//! tunnel. Each test runs on every server that is up and names it.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Scratch, args, connect, kv, raw, targets};
use kerno_core::config::{ConnectParams, ConnectionConfig, Secret, TlsConfig, TlsMode};
use kerno_core::error::{FailureKind, explain};
use kerno_core::keyvalue::{
    Console, KeyKind, KeyName, RespValue, ServerKind, StopOutcome, is_known_writer,
};
use kerno_core::ssh::{Tunnel, TunnelRequest};
use kerno_core::testing::{self, RedisTarget};
use kerno_core::{Driver, Error};
use kerno_redis::RedisDriver;

/// A busy script holds a whole server: the test that runs one takes this
/// for writing, every other test for reading, so that none of their timings
/// meets it.
static SERVER: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

async fn shared() -> tokio::sync::RwLockReadGuard<'static, ()> {
    SERVER.read().await
}

async fn alone() -> tokio::sync::RwLockWriteGuard<'static, ()> {
    SERVER.write().await
}

fn readonly_user(target: &RedisTarget) -> ConnectParams {
    ConnectParams {
        user: testing::REDIS_READONLY_USER.into(),
        password: Some(Secret::new(testing::REDIS_READONLY_PASSWORD)),
        ..target.params.clone()
    }
}

fn read_only(params: &ConnectParams) -> ConnectParams {
    ConnectParams {
        read_only: true,
        ..params.clone()
    }
}

/// Whether `key` exists in database 3, asked by hand.
fn exists(port: u16, key: &[u8]) -> bool {
    let answer = raw(port, &[vec![b"EXISTS".to_vec(), key.to_vec()]]);
    // +OK (AUTH), +OK (SELECT), :n (EXISTS), +OK (QUIT).
    String::from_utf8_lossy(&answer).contains("\r\n:1\r\n")
}

fn field(info: &RespValue, name: &str) -> String {
    let text = info.text().unwrap_or_default();
    text.split_whitespace()
        .find_map(|item| item.strip_prefix(&format!("{name}=")))
        .unwrap_or_default()
        .to_string()
}

/// What `explain` makes of a failure, for `params`.
fn words(error: &Error, params: &ConnectParams) -> kerno_core::error::Explained {
    let config = ConnectionConfig {
        host: params.host.clone(),
        port: params.port,
        user: params.user.clone(),
        database: params.database.clone(),
        ..ConnectionConfig::new(params.engine)
    };
    explain(&error.to_string(), &config)
}

async fn failure(params: &ConnectParams) -> Error {
    match RedisDriver.connect(params).await {
        Ok(_) => panic!("{}:{} connected", params.host, params.port),
        Err(error) => error,
    }
}

/// Retries `stop` until what it stops has reached the server: a Stop
/// before the command arrives finds nothing there to release.
async fn stop_when_running(console: &dyn Console) -> (StopOutcome, Instant) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let asked = Instant::now();
        match console.stop().await {
            StopOutcome::NothingRunning if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            outcome => return (outcome, asked),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_user_connects_and_the_server_is_named_from_hello() {
    let _server = shared().await;
    for target in targets() {
        let session = connect(&target.params).await;
        let named = session.server().named(session.engine());
        let (kind, major) = match target.name {
            "kerno-redis" => (ServerKind::Valkey, "Valkey 9."),
            _ => (ServerKind::Redis, "Redis 8."),
        };
        assert!(named.starts_with(major), "{}: {named}", target.name);
        assert_eq!(kv(&session).server_kind(), &kind, "{}", target.name);
        assert_eq!(session.database().as_deref(), Some("db 3"));
        assert_eq!(kv(&session).commands().broken(), None, "{}", target.name);
        session.ping().await.unwrap();
        let info = kv(&session)
            .run(3, &args(&["CLIENT", "INFO"]), false)
            .await
            .unwrap();
        assert_eq!(field(&info, "name"), "kerno", "{}: {info:?}", target.name);
        assert_eq!(field(&info, "lib-name"), "kerno", "{}", target.name);
        assert_eq!(field(&info, "resp"), "3", "{}", target.name);
        assert_eq!(field(&info, "db"), "3", "{}", target.name);
        // Another database, on a connection of its own.
        let other = kv(&session)
            .run(1, &args(&["CLIENT", "INFO"]), false)
            .await
            .unwrap();
        assert_eq!(field(&other, "db"), "1", "{}", target.name);
        assert_ne!(field(&other, "id"), field(&info, "id"), "{}", target.name);
        // A read-only Kerno connection has CLIENT NO-TOUCH on (flag T).
        for params in [
            read_only(&target.params),
            read_only(&readonly_user(&target)),
        ] {
            let session = connect(&params).await;
            let info = kv(&session)
                .run(3, &args(&["CLIENT", "INFO"]), false)
                .await
                .unwrap();
            assert!(
                field(&info, "flags").contains('T'),
                "{}: {info:?}",
                target.name
            );
            assert_eq!(field(&info, "user"), params.user, "{}", target.name);
            session.close().await;
        }
        // The default user, by its password alone.
        let default = ConnectParams {
            user: String::new(),
            ..target.params.clone()
        };
        let session = connect(&default).await;
        let info = kv(&session)
            .run(3, &args(&["CLIENT", "INFO"]), false)
            .await
            .unwrap();
        assert_eq!(field(&info, "user"), "default", "{}", target.name);
        println!("{}: {named}", target.name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_connect_failure_is_said_in_its_words() {
    let _server = shared().await;
    for target in targets() {
        let name = target.name;
        let base = target.params.clone();
        let cases: Vec<(&str, ConnectParams, FailureKind)> = vec![
            (
                "wrong password",
                ConnectParams {
                    password: Some(Secret::new("not-the-password-0xA1")),
                    ..base.clone()
                },
                FailureKind::Authentication,
            ),
            (
                "unknown user",
                ConnectParams {
                    user: "kerno_no_such_user".into(),
                    ..base.clone()
                },
                FailureKind::Authentication,
            ),
            (
                "database out of range",
                ConnectParams {
                    database: Some("16".into()),
                    ..base.clone()
                },
                FailureKind::NoDatabase,
            ),
            (
                "host not found",
                ConnectParams {
                    host: "kerno-no-such-host.invalid".into(),
                    ..base.clone()
                },
                FailureKind::HostNotFound,
            ),
        ];
        for (what, params, kind) in cases {
            let error = failure(&params).await;
            let said = words(&error, &params);
            assert_eq!(said.kind, kind, "{name}, {what}: {error} → {said:?}");
            assert!(!error.to_string().contains("not-the-password"), "{error}");
            assert!(!error.to_string().contains(testing::DB_PASSWORD), "{error}");
            println!("{name}, {what}: {}", said.headline);
        }
        // No password, for a user and for the default user: asked for.
        for user in ["kerno", ""] {
            let params = ConnectParams {
                user: user.into(),
                password: None,
                ..base.clone()
            };
            let error = failure(&params).await;
            assert!(
                matches!(error, Error::PasswordRequired),
                "{name}, “{user}”: {error}"
            );
            assert!(words(&error, &params).headline.contains("needs a password"));
        }
        // The password in no Debug of what holds it.
        let session = kerno_redis::RedisSession::connect(&base).await.unwrap();
        for text in [format!("{base:?}"), format!("{session:?}")] {
            assert!(!text.contains(testing::DB_PASSWORD), "{text}");
        }
    }
    // Server-independent: a port nothing listens on, a server that never
    // answers, one that is no Redis, the TLS port spoken in plain.
    let Some(target) = targets().into_iter().next() else {
        return;
    };
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let refused = ConnectParams {
        port: free.local_addr().unwrap().port(),
        ..target.params.clone()
    };
    drop(free);
    let error = failure(&refused).await;
    assert_eq!(
        words(&error, &refused).kind,
        FailureKind::Refused,
        "{error}"
    );

    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut never = ConnectParams {
        port: silent.local_addr().unwrap().port(),
        ..target.params.clone()
    };
    never.options.insert("connect_timeout".into(), "1".into());
    let held = tokio::spawn(async move {
        let mut kept = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            kept.push(stream);
        }
    });
    let started = Instant::now();
    let error = failure(&never).await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(words(&error, &never).kind, FailureKind::TimedOut, "{error}");
    held.abort();

    let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let not_redis = ConnectParams {
        port: http.local_addr().unwrap().port(),
        ..target.params.clone()
    };
    let answers = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt as _;
        while let Ok((mut stream, _)) = http.accept().await {
            let _ = stream
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
    });
    let error = failure(&not_redis).await;
    let said = words(&error, &not_redis);
    assert!(
        said.headline.contains("not a Redis or Valkey server"),
        "{error} → {said:?}"
    );
    answers.abort();

    if target.name == "kerno-redis" {
        let plain_to_tls = ConnectParams {
            port: testing::REDIS_TLS_PORT,
            ..target.params.clone()
        };
        let error = failure(&plain_to_tls).await;
        let said = words(&error, &plain_to_tls);
        assert_eq!(said.kind, FailureKind::Tls, "{error} → {said:?}");
    }
}

/// The guard's main promise: a read-only Kerno connection opened as `kerno`,
/// whose server would take the write, sends none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_connection_sends_no_write_the_server_would_take() {
    let _server = shared().await;
    for target in targets() {
        let key = format!("kerno_test:read_only:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&key]);
        let session = connect(&read_only(&target.params)).await;
        let set = vec![b"SET".to_vec(), key.clone(), b"1".to_vec()];
        let refused = kv(&session).run(3, &set, true).await.unwrap_err();
        assert!(
            matches!(refused, Error::ReadOnly(_)),
            "{}: {refused}",
            target.name
        );
        let get = vec![b"GET".to_vec(), key.clone()];
        let refused = kv(&session).run_many(3, &[get, set.clone()], true).await;
        assert!(matches!(refused, Err(Error::ReadOnly(_))), "{refused:?}");
        let console = kv(&session).console(3).await.unwrap();
        let refused = console.run(&set, true).await.unwrap_err();
        assert!(matches!(refused, Error::ReadOnly(_)), "{refused}");
        for words in [
            &["EVAL", "redis.call('SET', KEYS[1], '1')", "1"][..],
            &["MULTI"],
            &["FLUSHDB"],
            &["PFADD"],
            &["TOUCH"],
            &["PFCOUNT"],
        ] {
            let mut line = args(words);
            if words.len() == 1 || words[0] == "EVAL" {
                line.push(key.clone());
            }
            let refused = console.run(&line, true).await;
            assert!(
                matches!(refused, Err(Error::ReadOnly(_))),
                "{words:?}: {refused:?}"
            );
        }
        // Refused on every connection, read-only or not.
        for words in [
            &["AUTH", "kerno", testing::DB_PASSWORD][..],
            &["SELECT", "0"],
            &["RESET"],
        ] {
            let refused = console.run(&args(words), true).await;
            assert!(
                matches!(refused, Err(Error::Unsupported(_))),
                "{words:?}: {refused:?}"
            );
        }
        assert!(
            !exists(target.params.port, &key),
            "{}: the key was written",
            target.name
        );
        console.close().await;
        session.close().await;
        println!("{}: no write sent", target.name);
    }
}

/// Kerno's list of known writers cannot rot in silence (D-169): every
/// command and subcommand each server's own `COMMAND` flags `write` or
/// puts in `@write` is on it, read by the matcher the classifier uses
/// (a container's own entry apart: its subcommands are checked). Seen
/// failing: `SET` taken out of the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_writer_the_server_flags_is_on_kerno_s_list() {
    let _server = shared().await;
    for target in targets() {
        let session = connect(&target.params).await;
        let table = kv(&session).commands().clone();
        session.close().await;
        let names: Vec<&str> = table.commands().map(|info| info.name.as_str()).collect();
        let mut missing: Vec<String> = table
            .commands()
            .filter(|info| {
                let container = names
                    .iter()
                    .any(|name| name.starts_with(&format!("{}|", info.name)));
                let writes = info.flags.iter().any(|flag| flag == "write")
                    || info.categories.iter().any(|category| category == "@write");
                writes && !container
            })
            .filter(|info| {
                let line: Vec<Vec<u8>> = info
                    .name
                    .split('|')
                    .map(|w| w.as_bytes().to_vec())
                    .collect();
                !is_known_writer(&line)
            })
            .map(|info| info.name.to_ascii_uppercase())
            .collect();
        missing.sort();
        assert!(
            missing.is_empty(),
            "{}: flagged as writers by the server, missing from KNOWN_WRITERS: {}",
            target.name,
            missing.join(" ")
        );
        println!("{}: every flagged writer is on the list", target.name);
    }
}

/// The K90 review (D-179): on a READ-WRITE connection, by each server's own
/// table, every command the review named as one that must ask does
/// (`Write` or `Dangerous`: the app asks before either), the classic way to
/// write a file on the server (`CONFIG SET dir`, then `SAVE`) included;
/// `OBJECT FREQ` is a read. Only the table is read: nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_command_the_review_named_asks_on_a_read_write_connection() {
    use kerno_core::keyvalue::CommandClass;
    let _server = shared().await;
    for target in targets() {
        let session = connect(&target.params).await;
        let table = kv(&session).commands().clone();
        session.close().await;
        for line in [
            "COPY kerno_test:a kerno_test:b REPLACE",
            "RESTORE kerno_test:a 0 x REPLACE",
            "SORT kerno_test:a STORE kerno_test:b",
            "GEORADIUS kerno_test:a 0 0 1 m STORE kerno_test:b",
            "BITOP AND kerno_test:a kerno_test:b",
            "MOVE kerno_test:a 1",
            "RENAME kerno_test:a kerno_test:b",
            "FUNCTION LOAD REPLACE x",
            "FUNCTION FLUSH",
            "EVAL \"return redis.call('FLUSHALL')\" 0",
            "SCRIPT FLUSH",
            "ACL SETUSER kerno_test_user on",
            "REPLICAOF NO ONE",
            "SLAVEOF NO ONE",
            "FAILOVER",
            "SHUTDOWN NOSAVE",
            "DEBUG SLEEP 0",
            "CONFIG SET dir /tmp",
            "CONFIG SET dbfilename x",
            "SAVE",
            "BGSAVE",
            "FLUSHALL",
            "SWAPDB 0 1",
            "CLIENT KILL ID 1",
            "PUBLISH c m",
        ] {
            let class = table.classify(&kerno_core::keyvalue::cli_split(line).unwrap(), false);
            assert!(
                matches!(class, CommandClass::Write | CommandClass::Dangerous(_)),
                "{}: {line} is {class:?}",
                target.name
            );
        }
        let freq = table.classify(&args(&["OBJECT", "FREQ", "kerno_test:a"]), false);
        assert!(
            matches!(freq, CommandClass::Read),
            "{}: {freq:?}",
            target.name
        );
    }
}

/// The pairs of a map, or of a flat list of pairs (RESP2).
fn pairs(value: &RespValue) -> Vec<(&RespValue, &RespValue)> {
    match value {
        RespValue::Map(pairs) => pairs.iter().map(|(k, v)| (k, v)).collect(),
        RespValue::Array(flat) => flat.chunks(2).map(|p| (&p[0], &p[1])).collect(),
        _ => Vec::new(),
    }
}

/// The commands of a `COMMAND DOCS` reply with an argument, at any depth,
/// named for a password (`auth`, `auth2`, `password`, `authentication`).
fn password_arguments(docs: &RespValue, found: &mut std::collections::BTreeSet<String>) {
    fn named(args: &RespValue) -> bool {
        args.items().unwrap_or_default().iter().any(|arg| {
            let name = arg.field("name").and_then(RespValue::text).unwrap_or("");
            let name = name.to_ascii_lowercase();
            (name.contains("auth") || name.contains("pass"))
                || arg.field("arguments").is_some_and(named)
        })
    }
    for (name, doc) in pairs(docs) {
        let name = name.text().unwrap_or_default().to_ascii_lowercase();
        if doc.field("arguments").is_some_and(named) {
            found.insert(name);
        }
        if let Some(subcommands) = doc.field("subcommands") {
            password_arguments(subcommands, found);
        }
    }
}

/// D-180: the masks know each command's shape. Every top-level command of
/// each server's table is in Kerno's (`is_known_command`), and the commands
/// whose `COMMAND DOCS` name an argument for a password are exactly those
/// whose shape the masks read. Only the table and the docs are read. Seen
/// failing with `hset` taken out of the table, and with `migrate`'s shape
/// taken out of the expected list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_masks_know_every_command_and_every_password_argument() {
    let _server = shared().await;
    for target in targets() {
        let session = connect(&target.params).await;
        let kv = kv(&session);
        let table = kv.commands().clone();
        let docs = kv.run(3, &args(&["COMMAND", "DOCS"]), false).await.unwrap();
        session.close().await;
        let unknown: Vec<&str> = (table.commands())
            .map(|info| info.name.as_str())
            .filter(|name| !name.contains('|'))
            .filter(|name| !kerno_core::keyvalue::is_known_command(name.as_bytes()))
            .collect();
        assert!(
            unknown.is_empty(),
            "{}: unknown to the masks: {unknown:?}",
            target.name
        );
        let mut found = std::collections::BTreeSet::new();
        password_arguments(&docs, &mut found);
        // Valkey 9.2 (`kerno-redis`) adds `CLUSTER MIGRATESLOTS … AUTH`.
        let expected: &[&str] = match target.name == "kerno-redis" {
            true => &["auth", "cluster|migrateslots", "hello", "migrate"],
            false => &["auth", "hello", "migrate"],
        };
        let expected: std::collections::BTreeSet<String> =
            expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(found, expected, "{}", target.name);
        println!("{}: the masks read every password argument", target.name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dangerous_command_runs_only_once_the_user_said_yes() {
    let _server = shared().await;
    for target in targets() {
        let (a, b) = (
            format!("kerno_test:asks:a:{}", target.name).into_bytes(),
            format!("kerno_test:asks:b:{}", target.name).into_bytes(),
        );
        let _scratch = Scratch::new(&target, &[&a, &b]);
        let session = connect(&target.params).await;
        let kv = kv(&session);
        // A plain write asks too (D-173): nothing sent without the yes.
        let set_a = vec![b"SET".to_vec(), a.clone(), b"1".to_vec()];
        let asked = kv.run(3, &set_a, false).await.unwrap_err();
        assert!(
            matches!(&asked, Error::Asks(why) if why.contains("SET writes")),
            "{asked}"
        );
        assert!(!exists(target.params.port, &a), "{}", target.name);
        let asked = kv
            .run_many(3, std::slice::from_ref(&set_a), false)
            .await
            .unwrap_err();
        assert!(matches!(&asked, Error::Asks(_)), "{asked}");
        for key in [&a, &b] {
            kv.run(3, &[b"SET".to_vec(), key.clone(), b"1".to_vec()], true)
                .await
                .unwrap();
        }
        let del = vec![b"DEL".to_vec(), a.clone(), b.clone()];
        let asked = kv.run(3, &del, false).await.unwrap_err();
        assert!(
            matches!(&asked, Error::Asks(why) if why.contains("deletes 2 keys")),
            "{asked}"
        );
        assert!(exists(target.params.port, &a) && exists(target.params.port, &b));
        assert_eq!(kv.run(3, &del, true).await.unwrap(), RespValue::Int(2));
        // What holds a connection runs in a console, never on the shared one.
        let blpop = args(&["BLPOP", "kerno_test:never", "0"]);
        let held = tokio::time::timeout(Duration::from_secs(5), kv.run(3, &blpop, true))
            .await
            .expect("refused at once, never sent");
        assert!(
            matches!(&held, Err(Error::Unsupported(why)) if why.contains("console")),
            "{held:?}"
        );
        // The SQL side refuses in words, and sends nothing.
        assert!(matches!(
            session.schemas().await,
            Err(Error::Unsupported(_))
        ));
        assert!(
            session
                .admin_query(kerno_core::AdminView::Sessions)
                .is_none()
        );
    }
}

/// Key names are bytes: the seed's odd name read, written and found again
/// as the same bytes; a scan gives each key's type and time to live.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys_are_bytes_both_ways_and_a_scan_gives_type_and_ttl() {
    let _server = shared().await;
    for target in targets() {
        let odd = format!("kerno_test:odd {} name\nand \u{e9}", target.name)
            .into_bytes()
            .into_iter()
            .chain(*b" \xff\xfe")
            .collect::<Vec<u8>>();
        let hash = format!("kerno_test:bytes:hash:{}", target.name).into_bytes();
        let star = format!("kerno_test:bytes:star*[x]?:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&odd, &hash, &star]);
        let session = connect(&target.params).await;
        let kv = kv(&session);
        let value = b"\x00binary\xff".to_vec();
        kv.run(3, &[b"SET".to_vec(), odd.clone(), value.clone()], true)
            .await
            .unwrap();
        kv.run(
            3,
            &[b"HSET".to_vec(), hash.clone(), b"f".to_vec(), b"v".to_vec()],
            true,
        )
        .await
        .unwrap();
        kv.run(
            3,
            &[b"PEXPIRE".to_vec(), hash.clone(), b"600000".to_vec()],
            true,
        )
        .await
        .unwrap();
        kv.run(3, &[b"SET".to_vec(), star.clone(), b"1".to_vec()], true)
            .await
            .unwrap();
        let got = kv
            .run(3, &[b"GET".to_vec(), odd.clone()], false)
            .await
            .unwrap();
        assert_eq!(got, RespValue::Bulk(value), "{}", target.name);
        // The prefix with the glob characters escaped, as the tree will.
        let mut found = Vec::new();
        let pattern = b"kerno_test:*".to_vec();
        let mut cursor = 0;
        loop {
            let page = kv
                .scan(3, cursor, Some(&pattern), None, 1000)
                .await
                .unwrap();
            found.extend(page.keys);
            cursor = page.cursor;
            if cursor == 0 {
                break;
            }
        }
        let info = |name: &[u8]| {
            found
                .iter()
                .find(|key| key.name.0 == name)
                .unwrap_or_else(|| {
                    panic!(
                        "{}: {:?} not scanned",
                        target.name,
                        name.escape_ascii().to_string()
                    )
                })
                .clone()
        };
        assert_eq!(info(&odd).kind, KeyKind::String);
        assert_eq!(info(&odd).ttl_ms, None);
        assert!(info(&odd).name.display().contains("\\xff\\xfe"));
        assert_eq!(info(&hash).kind, KeyKind::Hash);
        assert!(
            info(&hash).ttl_ms.is_some_and(|ms| ms > 500_000),
            "{:?}",
            info(&hash)
        );
        let mut escaped = Vec::new();
        for byte in &star {
            if b"*?[]\\".contains(byte) {
                escaped.push(b'\\');
            }
            escaped.push(*byte);
        }
        let page = kv.scan(3, 0, Some(&escaped), None, 10_000).await.unwrap();
        let mut names: Vec<KeyName> = page.keys.into_iter().map(|key| key.name).collect();
        let mut cursor = page.cursor;
        while cursor != 0 {
            let page = kv
                .scan(3, cursor, Some(&escaped), None, 10_000)
                .await
                .unwrap();
            names.extend(page.keys.into_iter().map(|key| key.name));
            cursor = page.cursor;
        }
        assert_eq!(names, vec![KeyName(star.clone())], "{}", target.name);
        let answers = kv
            .run_many(
                3,
                &[
                    vec![b"TYPE".to_vec(), hash.clone()],
                    vec![b"HGET".to_vec(), odd.clone(), b"f".to_vec()],
                ],
                false,
            )
            .await
            .unwrap();
        assert_eq!(answers[0].text(), Some("hash"));
        assert!(
            matches!(&answers[1], RespValue::Error { code: Some(code), .. } if code == "WRONGTYPE"),
            "{answers:?}"
        );
    }
}

/// K90 R7: `SCAN … TYPE` asks the server for one type, with `MATCH` and
/// without: a hash and a string of the scratch database, only the hash
/// found when `hash` is asked, only the string when `string` is. Seen
/// failing with the driver's `TYPE` argument left out (the string listed
/// under `hash`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_asks_the_server_for_one_type() {
    let _server = shared().await;
    for target in targets() {
        let hash = format!("kerno_test:r7:type:hash:{}", target.name).into_bytes();
        let string = format!("kerno_test:r7:type:string:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&hash, &string]);
        let session = connect(&target.params).await;
        let kv = kv(&session);
        kv.run(
            3,
            &[b"HSET".to_vec(), hash.clone(), b"f".to_vec(), b"v".to_vec()],
            true,
        )
        .await
        .unwrap();
        kv.run(3, &[b"SET".to_vec(), string.clone(), b"v".to_vec()], true)
            .await
            .unwrap();
        let pattern = b"kerno_test:r7:type:*".to_vec();
        for pattern in [Some(pattern.as_slice()), None] {
            for (kind, wanted, other) in [
                (&b"hash"[..], &hash, &string),
                (&b"string"[..], &string, &hash),
            ] {
                let (mut found, mut cursor) = (Vec::new(), 0);
                loop {
                    let page = kv.scan(3, cursor, pattern, Some(kind), 1000).await.unwrap();
                    found.extend(page.keys);
                    cursor = page.cursor;
                    if cursor == 0 {
                        break;
                    }
                }
                let said = format!(
                    "{}: TYPE {} MATCH {:?}",
                    target.name,
                    String::from_utf8_lossy(kind),
                    pattern.map(String::from_utf8_lossy)
                );
                assert!(
                    found.iter().any(|key| &key.name.0 == wanted),
                    "{said}: not found"
                );
                assert!(
                    !found.iter().any(|key| &key.name.0 == other),
                    "{said}: another type listed"
                );
                let kinds: std::collections::HashSet<&KeyKind> =
                    found.iter().map(|key| &key.kind).collect();
                assert_eq!(kinds.len(), 1, "{said}: {kinds:?}");
            }
        }
        session.close().await;
    }
}

/// A user whose ACL is limited to a key pattern still scans every key, and
/// `TYPE` answers `NOPERM` for the others: the page says which they are
/// instead of dropping them without a word (K90 review). The user is a
/// scratch one, removed whatever happens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_the_user_may_not_read_is_said_not_dropped() {
    struct User(u16);
    impl Drop for User {
        fn drop(&mut self) {
            raw(self.0, &[args(&["ACL", "DELUSER", "kerno_test_k90"])]);
        }
    }
    let _server = shared().await;
    for target in targets() {
        let (mine, other) = (
            b"kerno_test:k90app:1".as_slice(),
            b"kerno_test:k90other:1".as_slice(),
        );
        let _scratch = Scratch::new(&target, &[mine, other]);
        let _user = User(target.params.port);
        raw(
            target.params.port,
            &[
                args(&[
                    "ACL",
                    "SETUSER",
                    "kerno_test_k90",
                    "on",
                    ">kerno_test_k90_pw",
                    "~kerno_test:k90app:*",
                    "+@all",
                ]),
                args(&["SET", "kerno_test:k90app:1", "a"]),
                args(&["SET", "kerno_test:k90other:1", "b"]),
            ],
        );
        let params = ConnectParams {
            user: "kerno_test_k90".into(),
            password: Some(Secret::new("kerno_test_k90_pw")),
            read_only: true,
            ..target.params.clone()
        };
        let session = connect(&params).await;
        let (mut names, mut refused, mut cursor) = (Vec::new(), Vec::new(), 0);
        loop {
            let page = kv(&session)
                .scan(3, cursor, Some(b"kerno_test:k90*"), None, 1000)
                .await
                .unwrap();
            names.extend(page.keys.into_iter().map(|key| key.name));
            refused.extend(page.refused);
            cursor = page.cursor;
            if cursor == 0 {
                break;
            }
        }
        assert_eq!(names, [KeyName(mine.to_vec())], "{}", target.name);
        assert_eq!(refused, [KeyName(other.to_vec())], "{}", target.name);
        session.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_command_is_released_at_once_and_its_console_goes_on() {
    let _server = shared().await;
    for target in targets() {
        let key = format!("kerno_test:blocked:{}", target.name).into_bytes();
        let stream = format!("kerno_test:blocked:stream:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&key, &stream]);
        let session = connect(&target.params).await;
        let console = kv(&session).console(3).await.unwrap();
        for command in [
            vec![b"BLPOP".to_vec(), key.clone(), b"0".to_vec()],
            vec![
                b"XREAD".to_vec(),
                b"BLOCK".to_vec(),
                b"0".to_vec(),
                b"STREAMS".to_vec(),
                stream.clone(),
                b"$".to_vec(),
            ],
        ] {
            let running = {
                let console = console.clone();
                let command = command.clone();
                tokio::spawn(async move {
                    // `BLPOP` pops: a write, sent with the yes (D-173).
                    let reply = console.run(&command, true).await;
                    (reply, Instant::now())
                })
            };
            let (outcome, asked) = stop_when_running(console.as_ref()).await;
            assert_eq!(outcome, StopOutcome::Unblocked, "{}", target.name);
            let (reply, ended) = tokio::time::timeout(Duration::from_secs(5), running)
                .await
                .expect("released, the command ends")
                .unwrap();
            let took = ended.duration_since(asked);
            assert!(
                matches!(reply, Err(Error::Cancelled)),
                "{}: {reply:?}",
                target.name
            );
            assert!(
                took < Duration::from_millis(100),
                "{}: {took:?}",
                target.name
            );
            let pong = console.run(&args(&["PING"]), false).await.unwrap();
            assert_eq!(pong.text(), Some("PONG"));
            println!(
                "{}: {} released in {took:?}",
                target.name,
                String::from_utf8_lossy(&command[0])
            );
        }
        console.close().await;
    }
}

/// One Stop, pressed the moment the command starts, before it may have
/// reached the server: Stop itself asks again until the server sees it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_stop_at_the_start_still_releases_the_command() {
    let _server = shared().await;
    for target in targets() {
        let key = format!("kerno_test:early_stop:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&key]);
        let session = connect(&target.params).await;
        let console = kv(&session).console(3).await.unwrap();
        for round in 0..20 {
            let running = {
                let console = console.clone();
                let command = vec![b"BLPOP".to_vec(), key.clone(), b"0".to_vec()];
                tokio::spawn(async move { console.run(&command, true).await })
            };
            while !console.is_running() {
                tokio::task::yield_now().await;
            }
            let outcome = console.stop().await;
            assert_eq!(
                outcome,
                StopOutcome::Unblocked,
                "{}, round {round}",
                target.name
            );
            let reply = tokio::time::timeout(Duration::from_secs(5), running)
                .await
                .expect("released, the command ends")
                .unwrap();
            assert!(matches!(reply, Err(Error::Cancelled)), "{reply:?}");
        }
        console.close().await;
    }
}

/// `kerno_readonly` may not run `CLIENT UNBLOCK`: Stop closes the console's
/// connection, the server frees the client, and the next command reconnects.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_user_s_stop_closes_and_reopens_the_console_s_connection() {
    let _server = shared().await;
    for target in targets() {
        let stream = format!("kerno_test:ro_stop:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&stream]);
        let session = connect(&read_only(&readonly_user(&target))).await;
        let console = kv(&session).console(3).await.unwrap();
        let before = console.run(&args(&["CLIENT", "ID"]), false).await.unwrap();
        let command = vec![
            b"XREAD".to_vec(),
            b"BLOCK".to_vec(),
            b"0".to_vec(),
            b"STREAMS".to_vec(),
            stream.clone(),
            b"$".to_vec(),
        ];
        let running = {
            let console = console.clone();
            tokio::spawn(async move { console.run(&command, false).await })
        };
        // A Stop before the command reached the server finds nothing; then
        // the release is refused (NOPERM) and the connection closed.
        let (outcome, _) = stop_when_running(console.as_ref()).await;
        let StopOutcome::Disconnected(why) = &outcome else {
            panic!("{}: {outcome:?}", target.name);
        };
        assert!(why.contains("may not run CLIENT UNBLOCK"), "{why}");
        assert!(
            outcome.message().contains("may still finish"),
            "{}",
            outcome.message()
        );
        let reply = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .expect("the closed connection ends the command")
            .unwrap();
        assert!(matches!(reply, Err(Error::Cancelled)), "{reply:?}");
        let id = id_of(before);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let list = String::from_utf8_lossy(&raw(
                target.params.port,
                &[args(&["CLIENT", "LIST", "ID", &id])],
            ))
            .to_string();
            if !list.contains(&format!("id={id} ")) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{}: client {id} still there",
                target.name
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let after = console.run(&args(&["CLIENT", "ID"]), false).await.unwrap();
        assert_ne!(id_of(after), id, "{}: not a new connection", target.name);
        console.close().await;
    }
}

fn id_of(reply: RespValue) -> String {
    match reply {
        RespValue::Int(id) => id.to_string(),
        other => panic!("CLIENT ID answered {other:?}"),
    }
}

/// No response timeout: a reply the server sends after 2 s is delivered
/// (the crate's default, 500 ms, failed the call and lost the value).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_after_two_seconds_is_delivered_and_nothing_is_lost() {
    let _server = shared().await;
    for target in targets() {
        let key = format!("kerno_test:late:{}", target.name).into_bytes();
        let _scratch = Scratch::new(&target, &[&key]);
        let session = connect(&target.params).await;
        let console = kv(&session).console(3).await.unwrap();
        let waiting = {
            let console = console.clone();
            let key = key.clone();
            tokio::spawn(async move {
                console
                    .run(&[b"BLPOP".to_vec(), key, b"10".to_vec()], true)
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(2200)).await;
        raw(
            target.params.port,
            &[vec![b"RPUSH".to_vec(), key.clone(), b"late-value".to_vec()]],
        );
        let reply = waiting.await.unwrap().unwrap();
        assert_eq!(
            reply,
            RespValue::Array(vec![
                RespValue::Bulk(key.clone()),
                RespValue::Bulk(b"late-value".to_vec())
            ]),
            "{}",
            target.name
        );
        assert!(!exists(target.params.port, &key), "{}", target.name);
        console.close().await;
    }
}

/// One long command cannot be stopped, and Stop says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_long_command_cannot_be_stopped_and_stop_says_so() {
    let _server = shared().await;
    for target in targets() {
        let session = connect(&read_only(&target.params)).await;
        let console = kv(&session).console(0).await.unwrap();
        let mut said = None;
        for _ in 0..50 {
            let running = {
                let console = console.clone();
                tokio::spawn(async move {
                    console
                        .run(&args(&["LRANGE", "big:list", "0", "-1"]), false)
                        .await
                })
            };
            tokio::time::sleep(Duration::from_millis(5)).await;
            let outcome = console.stop().await;
            let reply = running.await.unwrap().unwrap();
            assert_eq!(reply.items().map(<[RespValue]>::len), Some(1_000_000));
            if let StopOutcome::CannotStop(why) = outcome {
                said = Some(why);
                break;
            }
        }
        let said = said.unwrap_or_else(|| panic!("{}: Stop never met the command", target.name));
        assert!(said.contains("cannot be stopped"), "{said}");
        console.close().await;
    }
}

/// A script that loops holds the server; Stop's `SCRIPT KILL` ends it at
/// the busy threshold (5 s), unless it wrote first, which Stop then says.
/// Every script here ends by itself within 8 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_script_is_stopped_at_the_threshold_unless_it_wrote() {
    let _server = alone().await;
    for target in targets() {
        let key = format!("kerno_test:script:{}", target.name).into_bytes();
        let mut scratch = Scratch::new(&target, &[&key]);
        scratch.scripts = true;
        let session = connect(&target.params).await;
        let console = kv(&session).console(3).await.unwrap();
        let spin = "local t = redis.call('TIME') while true do local n = redis.call('TIME') \
                    if tonumber(n[1]) - tonumber(t[1]) >= 8 then return 'ran to its end' end end";
        let wrote = "redis.call('SET', KEYS[1], '1') local t = redis.call('TIME') while true do \
                     local n = redis.call('TIME') if tonumber(n[1]) - tonumber(t[1]) >= 6 then \
                     return 'ran to its end' end end";
        for (script, keys) in [
            (spin, vec![b"0".to_vec()]),
            (wrote, vec![b"1".to_vec(), key.clone()]),
        ] {
            let mut command = vec![b"EVAL".to_vec(), script.as_bytes().to_vec()];
            command.extend(keys);
            let started = Instant::now();
            let running = {
                let console = console.clone();
                tokio::spawn(async move { console.run(&command, true).await })
            };
            let (outcome, _) = stop_when_running(console.as_ref()).await;
            let reply = running.await.unwrap();
            let took = started.elapsed();
            if script == spin {
                assert_eq!(outcome, StopOutcome::ScriptKilled, "{}", target.name);
                let error = reply.unwrap_err();
                assert!(
                    error.to_string().contains("killed"),
                    "{}: {error}",
                    target.name
                );
                assert!(took < Duration::from_secs(7), "{}: {took:?}", target.name);
            } else {
                let StopOutcome::CannotStop(why) = &outcome else {
                    panic!("{}: {outcome:?}", target.name);
                };
                assert!(why.contains("already written"), "{why}");
                assert_eq!(reply.unwrap().text(), Some("ran to its end"));
            }
            println!("{}: {outcome:?} after {took:?}", target.name);
        }
        console.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_is_kerno_s_own_and_checks_what_each_level_promises() {
    let _server = shared().await;
    let Some(valkey) = targets()
        .into_iter()
        .find(|target| target.name == "kerno-redis")
    else {
        return;
    };
    let tls = |mode, ca: &str, client: bool| TlsConfig {
        mode,
        ca_file: Some(testing::generated(&format!("tls/{ca}"))),
        cert_file: client.then(|| testing::generated("tls/client.crt")),
        key_file: client.then(|| testing::generated("tls/client.key")),
    };
    let with = |host: &str, tls: TlsConfig| ConnectParams {
        host: host.into(),
        port: testing::REDIS_TLS_PORT,
        tls,
        ..valkey.params.clone()
    };
    for (host, client) in [
        ("localhost", false),
        ("127.0.0.1", false),
        ("localhost", true),
    ] {
        let session = connect(&with(host, tls(TlsMode::VerifyFull, "ca.crt", client))).await;
        session.ping().await.unwrap();
    }
    let wrong_ca = failure(&with(
        "localhost",
        tls(TlsMode::VerifyFull, "wrong-ca.crt", false),
    ))
    .await;
    assert!(
        matches!(&wrong_ca, Error::Tls(text) if text.contains("UnknownIssuer")),
        "{wrong_ca}"
    );
    connect(&with(
        "localhost",
        tls(TlsMode::Require, "wrong-ca.crt", false),
    ))
    .await;

    // A wrong name: through the bastion, which knows the server as
    // `kerno-redis`, a name its certificate does not hold.
    if !testing::ssh_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host_keys = testing::trusted_host_keys(dir.path().join("known_hosts")).await;
    let ssh = testing::ssh(kerno_core::config::SshAuth::Password);
    let secrets = testing::secrets();
    let tunnel = Arc::new(
        Tunnel::open(TunnelRequest {
            ssh: &ssh,
            password: secrets.ssh_password.as_ref(),
            key_passphrase: secrets.ssh_key_passphrase.as_ref(),
            known_hosts: &host_keys.known_hosts,
            learn_into: host_keys.learn_into.as_deref(),
            trusted_fingerprint: host_keys.trusted_fingerprint.as_deref(),
        })
        .await
        .expect("open the tunnel"),
    );
    let through = |host: &str, port, tls| ConnectParams {
        host: host.into(),
        port,
        tunnel: Some(tunnel.clone()),
        tls,
        ..valkey.params.clone()
    };
    let wrong_name = failure(&through(
        "kerno-redis",
        6380,
        tls(TlsMode::VerifyFull, "ca.crt", false),
    ))
    .await;
    assert!(
        matches!(&wrong_name, Error::Tls(text) if text.contains("not valid for name")),
        "{wrong_name}"
    );
    connect(&through(
        "kerno-redis",
        6380,
        tls(TlsMode::VerifyCa, "ca.crt", false),
    ))
    .await;
    // Plain, through the tunnel, to both servers.
    for host in ["kerno-redis", "kerno-redis8"] {
        let plain = TlsConfig {
            mode: TlsMode::Disable,
            ..TlsConfig::default()
        };
        let session = connect(&through(host, 6379, plain)).await;
        session.ping().await.unwrap();
    }
}

/// D-181: every `CONFIG GET *` parameter and every `INFO everything` field
/// of both servers (Redis 8's modules' own parameters and sections
/// included) against the administration's mask (`names_a_secret`, which
/// both its lists use): each name that says it holds a secret is masked,
/// and no value left shown holds a password of the test servers
/// (`requirepass` is `kerno_test_pw` there). The table of D-181 is this
/// test's output (`--show-output`): server, list, name, masked or shown,
/// never a value. Seen failing with the mask reading `pass` only (Valkey's
/// `primaryauth` and both servers' `masterauth` shown).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_parameter_and_field_that_names_a_secret_is_masked() {
    use kerno_core::keyvalue::{AdminRead, names_a_secret};
    let _server = shared().await;
    let says_secret = |name: &str| {
        let name = name.to_ascii_lowercase();
        ["pass", "auth", "secret", "token", "cred"]
            .iter()
            .any(|word| name.contains(word))
    };
    let leaks = |value: &[u8]| {
        [testing::DB_PASSWORD, testing::REDIS_READONLY_PASSWORD]
            .iter()
            .any(|secret| value.windows(secret.len()).any(|w| w == secret.as_bytes()))
    };
    for target in targets() {
        let session = connect(&target.params).await;
        let kv = kv(&session);
        let config = kv.admin(0, AdminRead::ConfigGet("*".into())).await.unwrap();
        let info = kv
            .admin(0, AdminRead::Info(Some("everything".into())))
            .await
            .unwrap();
        session.close().await;
        let text = |value: &RespValue| match value {
            RespValue::Bulk(bytes) => bytes.clone(),
            other => other.text().unwrap_or_default().as_bytes().to_vec(),
        };
        let mut rows: Vec<(&str, String, Vec<u8>)> = match &config {
            RespValue::Map(pairs) => (pairs.iter())
                .map(|(name, value)| {
                    (
                        "config",
                        String::from_utf8_lossy(&text(name)).into(),
                        text(value),
                    )
                })
                .collect(),
            other => (other.items().unwrap_or_default().chunks(2))
                .map(|pair| {
                    (
                        "config",
                        String::from_utf8_lossy(&text(&pair[0])).into(),
                        text(&pair[1]),
                    )
                })
                .collect(),
        };
        let mut section = String::new();
        for line in String::from_utf8_lossy(&text(&info)).lines() {
            if let Some(name) = line.strip_prefix('#') {
                section = name.trim().to_string();
            } else if let Some((field, value)) = line.split_once(':') {
                rows.push((
                    "info",
                    format!("{section}/{field}"),
                    value.as_bytes().to_vec(),
                ));
            }
        }
        rows.sort();
        assert!(rows.len() > 200, "{}: {} rows", target.name, rows.len());
        for (list, name, value) in &rows {
            let field = name.rsplit('/').next().unwrap_or(name);
            let masked = names_a_secret(field.as_bytes()) && !value.is_empty();
            let said = match (masked, value.is_empty()) {
                (true, _) => "masked",
                (false, true) if names_a_secret(field.as_bytes()) => "masked once set (empty)",
                (false, true) => "shown (empty)",
                (false, false) => "shown",
            };
            println!("{}\t{list}\t{name}\t{said}", target.name);
            if says_secret(field) {
                assert!(
                    names_a_secret(field.as_bytes()),
                    "{}: {list} {name} names a secret and is not masked",
                    target.name
                );
            }
            if !masked {
                assert!(
                    !leaks(value),
                    "{}: {list} {name} shows a password",
                    target.name
                );
            }
        }
    }
}
