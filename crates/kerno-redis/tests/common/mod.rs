//! What the Redis tests share: both servers, sessions as each user, and
//! scratch keys in database 3 that are removed whatever happens.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use kerno_core::config::ConnectParams;
use kerno_core::keyvalue::KeyValue;
use kerno_core::testing::{self, RedisTarget};
use kerno_core::{Driver, Session};
use kerno_redis::RedisDriver;

/// Both servers that are up, each printed with what is asserted.
pub fn targets() -> Vec<RedisTarget> {
    testing::redis_targets()
}

/// A session of `params`.
pub async fn connect(params: &ConnectParams) -> Arc<dyn Session> {
    RedisDriver.connect(params).await.expect("connect")
}

/// The session's key-value side.
pub fn kv(session: &Arc<dyn Session>) -> &dyn KeyValue {
    session
        .key_value()
        .expect("a Redis session has a key-value side")
}

pub fn args(words: &[&str]) -> Vec<Vec<u8>> {
    words.iter().map(|w| w.as_bytes().to_vec()).collect()
}

/// Commands sent by hand (RESP), as `kerno`, in database 3, outside
/// Kerno's code: for setup, checks and cleanups that must not depend on
/// what is tested. The replies' bytes.
pub fn raw(port: u16, commands: &[Vec<Vec<u8>>]) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("reach the server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut out = Vec::new();
    let mut push = |args: &[Vec<u8>]| {
        out.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
        for arg in args {
            out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            out.extend_from_slice(arg);
            out.extend_from_slice(b"\r\n");
        }
    };
    push(&args(&["AUTH", "kerno", testing::DB_PASSWORD]));
    push(&args(&["SELECT", &testing::REDIS_SCRATCH_DB.to_string()]));
    for command in commands {
        push(command);
    }
    push(&args(&["QUIT"]));
    stream.write_all(&out).unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    answer
}

/// Scratch keys of one test in database 3: removed when made and when the
/// test ends, failed or not; with `scripts`, a script left running is
/// killed too (only the test that runs scripts asks: a kill would stop
/// another test's).
pub struct Scratch {
    port: u16,
    keys: Vec<Vec<u8>>,
    pub scripts: bool,
}

impl Scratch {
    pub fn new(target: &RedisTarget, keys: &[&[u8]]) -> Self {
        let scratch = Self {
            port: target.params.port,
            keys: keys.iter().map(|key| key.to_vec()).collect(),
            scripts: false,
        };
        scratch.clean();
        scratch
    }

    fn clean(&self) {
        let mut del = vec![b"DEL".to_vec()];
        del.extend(self.keys.iter().cloned());
        raw(self.port, &[del]);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A test that fails while its script loops must not leave the
        // server busy for the others (the trial's lesson).
        if self.scripts {
            raw(
                self.port,
                &[args(&["SCRIPT", "KILL"]), args(&["FUNCTION", "KILL"])],
            );
        }
        self.clean();
    }
}
