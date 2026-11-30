//! What Oracle sessions leave behind in this process (review of K89,
//! D-159), in a test binary of its own: it counts the process's files and
//! threads, which the other tests' sessions would change while it runs, and
//! its burst of connections stays away from them. Skips with a `SKIPPED`
//! line when `kerno-oracle` is down.

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use kerno_core::exec;
use kerno_core::{Driver, Engine, Session, testing};
use kerno_oracle::OracleDriver;

/// This process's open files and threads.
fn handles() -> (usize, usize) {
    let files = std::fs::read_dir("/dev/fd").map_or(0, |dir| dir.count());
    let threads = match std::fs::read_dir("/proc/self/task") {
        Ok(dir) => dir.count(),
        // macOS: one line per thread after the header.
        Err(_) => std::process::Command::new("ps")
            .args(["-M", "-p", &std::process::id().to_string()])
            .output()
            .map_or(0, |out| {
                String::from_utf8_lossy(&out.stdout).lines().count() - 1
            }),
    };
    (files, threads)
}

async fn open() -> Arc<dyn Session> {
    OracleDriver
        .connect(&testing::params(Engine::Oracle))
        .await
        .expect("connect to kerno-oracle")
}

/// Two hundred sessions opened, used, stopped and closed, half of them
/// dropped without `close`: no thread, socket or relay is left behind
/// (three threads and three sockets per session).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_hundred_sessions_leave_nothing_behind() {
    if !testing::available(Engine::Oracle) {
        return;
    }
    // One session first, so that what stays for the whole run (the
    // runtime's threads, the driver's statics) is counted before.
    open().await.close().await;
    let settle = || async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        handles()
    };
    let before = settle().await;
    for round in 0..200 {
        let session = open().await;
        let collected = exec::collect(session.clone(), "SELECT 'x' FROM dual")
            .await
            .expect("a query");
        assert_eq!(collected.results[0].rows(), [[Some("x".to_string())]]);
        if round % 3 == 0 {
            session.cancel().await.unwrap();
        }
        if round % 2 == 0 {
            session.close().await;
        }
        drop(session);
        // Paced: the server's listener counts its processes late, and a
        // burst of connections gets ORA-12516.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut after = settle().await;
    for _ in 0..20 {
        if after.0 <= before.0 + 4 && after.1 <= before.1 + 2 {
            break;
        }
        after = settle().await;
    }
    assert!(
        after.0 <= before.0 + 4 && after.1 <= before.1 + 2,
        "files and threads before {before:?}, after {after:?}"
    );
}
