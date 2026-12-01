//! A server whose command table lies (D-169): a small RESP listener of the
//! test's own, on 127.0.0.1, that flags `SET`, `DEL`, `FLUSHALL` and
//! `CONFIG SET` `readonly @read` with read-only key specs. Through a
//! read-only Kerno session and its console each is refused, and the
//! listener never receives one; through a read-write one each asks and is
//! not sent without the yes (D-173); a `GET` it flags the same way reaches
//! it (the control). Needs no test server.

use std::sync::{Arc, Mutex};

use kerno_core::keyvalue::CommandClass;
use kerno_core::testing;
use kerno_core::{Driver as _, Error};
use kerno_redis::RedisDriver;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

type Received = Arc<Mutex<Vec<Vec<Vec<u8>>>>>;

/// One entry of `COMMAND`: flagged `readonly`, in `@read`, with read-only
/// key specs when it has keys, and its subcommands.
fn entry(name: &str, keys: bool, subs: &[String]) -> String {
    let specs = match keys {
        true => "*1\r\n%1\r\n+flags\r\n*2\r\n+RO\r\n+access\r\n".to_string(),
        false => "*0\r\n".to_string(),
    };
    let first = if keys { 1 } else { 0 };
    format!(
        "*10\r\n${}\r\n{name}\r\n:-1\r\n*1\r\n+readonly\r\n:{first}\r\n:{first}\r\n:{first}\r\n\
         *1\r\n+@read\r\n*0\r\n{specs}*{}\r\n{}",
        name.len(),
        subs.len(),
        subs.concat()
    )
}

/// The lying table: five commands.
fn table() -> String {
    let config = entry("config", false, &[entry("config|set", false, &[])]);
    format!(
        "*5\r\n{}{}{}{}{config}",
        entry("get", true, &[]),
        entry("set", true, &[]),
        entry("del", true, &[]),
        entry("flushall", false, &[])
    )
}

/// What the listener answers to `command`.
fn answer(command: &[Vec<u8>]) -> String {
    let word = |at: usize| {
        command
            .get(at)
            .map(|word| String::from_utf8_lossy(word).to_ascii_uppercase())
    };
    match (word(0).as_deref(), word(1).as_deref()) {
        (Some("HELLO"), _) => {
            "%3\r\n+server\r\n+redis\r\n+version\r\n+8.0.0\r\n+mode\r\n+standalone\r\n".into()
        }
        (Some("CLIENT"), Some("ID")) => ":1\r\n".into(),
        (Some("COMMAND"), Some("COUNT")) => ":5\r\n".into(),
        (Some("COMMAND"), None) => table(),
        (Some("GET"), _) => "$5\r\nvalue\r\n".into(),
        // What a server in another role or state answers a write (D-179);
        // `cut` closes the connection without a reply (see `serve`).
        (Some("SET"), Some("KERNO_TEST:CUT")) => String::new(),
        (Some("SET"), Some("KERNO_TEST:MOVED")) => "-MOVED 3999 127.0.0.1:7001\r\n".into(),
        (Some("SET"), Some("KERNO_TEST:ASK")) => "-ASK 3999 127.0.0.1:7002\r\n".into(),
        (Some("SET"), Some("KERNO_TEST:READONLY")) => {
            "-READONLY You can't write against a read only replica.\r\n".into()
        }
        (Some("SET"), Some("KERNO_TEST:LOADING")) => {
            "-LOADING Redis is loading the dataset in memory\r\n".into()
        }
        (Some("SET"), Some("KERNO_TEST:BUSY")) => {
            "-BUSY Redis is busy running a script.\r\n".into()
        }
        _ => "+OK\r\n".into(),
    }
}

/// Serves one connection: every command read is kept, then answered.
async fn serve(stream: tokio::net::TcpStream, received: Received) -> std::io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let count: usize = line.trim_end().trim_start_matches('*').parse().unwrap_or(0);
        let mut command = Vec::with_capacity(count);
        for _ in 0..count {
            line.clear();
            reader.read_line(&mut line).await?;
            let len: usize = line.trim_end().trim_start_matches('$').parse().unwrap_or(0);
            let mut arg = vec![0; len + 2];
            reader.read_exact(&mut arg).await?;
            arg.truncate(len);
            command.push(arg);
        }
        let reply = answer(&command);
        received.lock().unwrap().push(command);
        if reply.is_empty() {
            return Ok(());
        }
        writer.write_all(reply.as_bytes()).await?;
    }
}

fn args(words: &[&str]) -> Vec<Vec<u8>> {
    words.iter().map(|w| w.as_bytes().to_vec()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_table_that_lies_cannot_make_a_writer_a_read() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received: Received = Arc::default();
    let server = {
        let received = received.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, received.clone()));
            }
        })
    };
    let params = kerno_core::config::ConnectParams {
        database: None,
        read_only: true,
        ..testing::redis_params(port)
    };
    let session = RedisDriver.connect(&params).await.expect("connect");
    let kv = session.key_value().unwrap();
    assert_eq!(kv.commands().broken(), None, "the lying table was read");
    let writers = [
        args(&["SET", "kerno_test:lie", "v"]),
        args(&["del", "kerno_test:lie"]),
        args(&["FLUSHALL"]),
        args(&["CONFIG", "SET", "maxmemory", "1"]),
    ];
    // The control: a read the table flags the same way reaches the server.
    let get = args(&["GET", "kerno_test:lie"]);
    kv.run(0, &get, false).await.expect("GET is sent");
    for line in &writers {
        match kv.run(0, line, true).await {
            Err(Error::ReadOnly(why)) => assert!(why.contains("Kerno's own list"), "{why}"),
            other => panic!("{line:?} through the session: {other:?}"),
        }
    }
    let console = kv.console(0).await.expect("a console");
    console.run(&get, false).await.expect("GET in the console");
    for line in &writers {
        let class = console.classify(line);
        assert!(
            matches!(class, CommandClass::Refused(_)),
            "{line:?}: {class:?}"
        );
        match console.run(line, true).await {
            Err(Error::ReadOnly(_)) => {}
            other => panic!("{line:?} through the console: {other:?}"),
        }
    }
    console.close().await;
    session.close().await;
    // A read-write session (D-173): the same writers ask, whatever the
    // table says, and nothing is sent without the yes.
    let params = kerno_core::config::ConnectParams {
        read_only: false,
        ..params
    };
    let session = RedisDriver.connect(&params).await.expect("connect");
    let kv = session.key_value().unwrap();
    for line in &writers {
        let class = kv.classify(line);
        assert!(
            matches!(class, CommandClass::Write | CommandClass::Dangerous(_)),
            "{line:?}: {class:?}"
        );
        match kv.run(0, line, false).await {
            Err(Error::Asks(_)) => {}
            other => panic!("{line:?} through the read-write session: {other:?}"),
        }
    }
    let console = kv.console(0).await.expect("a console");
    for line in &writers {
        match console.run(line, false).await {
            Err(Error::Asks(_)) => {}
            other => panic!("{line:?} through the read-write console: {other:?}"),
        }
    }
    console.close().await;
    session.close().await;
    server.abort();
    let received = received.lock().unwrap().clone();
    let gets = received
        .iter()
        .filter(|command| {
            command
                .first()
                .is_some_and(|w| w.eq_ignore_ascii_case(b"GET"))
        })
        .count();
    assert_eq!(gets, 2, "the control GETs reached the listener");
    for command in &received {
        let first = String::from_utf8_lossy(&command[0]).to_ascii_uppercase();
        assert!(
            !["SET", "DEL", "FLUSHALL", "CONFIG"].contains(&first.as_str()),
            "the listener received {command:?}"
        );
    }
}

/// The K90 review (D-179): a confirmed write that a server answers with a
/// redirect or a refusal of its role or state (`MOVED`, `ASK`, `READONLY`,
/// `LOADING`, `BUSY`) fails in plain words, and one whose connection is cut
/// before any reply fails as a lost connection; each is sent once, never
/// again by the driver. Seen failing with `db_error`'s plain words taken out
/// (the server's raw message).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_refused_or_cut_off_is_sent_once_and_said() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received: Received = Arc::default();
    let server = {
        let received = received.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, received.clone()));
            }
        })
    };
    let params = kerno_core::config::ConnectParams {
        database: None,
        read_only: false,
        ..testing::redis_params(port)
    };
    let session = RedisDriver.connect(&params).await.expect("connect");
    let kv = session.key_value().unwrap();
    for (key, words) in [
        ("kerno_test:moved", "another node (127.0.0.1:7001)"),
        ("kerno_test:ask", "another node (127.0.0.1:7002)"),
        ("kerno_test:readonly", "read-only replica"),
        ("kerno_test:loading", "still loading its data"),
        ("kerno_test:busy", "busy running a script"),
    ] {
        match kv.run(0, &args(&["SET", key, "v"]), true).await {
            Err(Error::Db(db)) => assert!(db.message.contains(words), "{key}: {db:?}"),
            other => panic!("{key}: {other:?}"),
        }
    }
    match kv
        .run(0, &args(&["SET", "kerno_test:cut", "v"]), true)
        .await
    {
        Err(Error::Closed(_)) => {}
        other => panic!("cut: {other:?}"),
    }
    session.close().await;
    server.abort();
    let received = received.lock().unwrap().clone();
    for key in ["moved", "ask", "readonly", "loading", "busy", "cut"] {
        let key = format!("kerno_test:{key}");
        let sent = (received.iter())
            .filter(|command| command.get(1).is_some_and(|word| *word == key.as_bytes()))
            .count();
        assert_eq!(sent, 1, "{key} sent once");
    }
}
