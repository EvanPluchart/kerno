//! TCPS against `kerno-oracle`'s second listener (K89 O5c, D-178): port
//! 52484, a server certificate signed by the test CA for `DNS:localhost` only
//! (`scripts/test-env.sh`, `tests/fixtures/oracle-tcps/tcps.sh`).

use std::time::{Duration, Instant};

use super::common::*;
use kerno_core::config::{ConnectParams, TlsMode};
use kerno_core::error::{FailureKind, explain};
use kerno_core::exec::{self, ExecEvent, RowLimit};
use kerno_core::{Error, Secret, testing};

/// The test server's TCPS port on this computer.
const TCPS_PORT: u16 = testing::ORACLE_TCPS_PORT;

/// KERNO over TCPS to `host`, at `mode`, trusting `ca` (a file of
/// `tests/fixtures/generated/tls`).
fn tcps(host: &str, mode: TlsMode, ca: Option<&str>) -> ConnectParams {
    let mut params = testing::params(ORA);
    params.host = host.into();
    params.port = TCPS_PORT;
    params.tls.mode = mode;
    params.tls.ca_file = ca.map(|file| testing::generated(&format!("tls/{file}")));
    params
}

/// Whether the TCPS listener is up (a container made before K89 O5c has
/// none: the tests say so and skip).
fn tcps_ready() -> bool {
    if !ready() {
        return false;
    }
    let up = std::net::TcpStream::connect_timeout(
        &([127, 0, 0, 1], TCPS_PORT).into(),
        Duration::from_secs(2),
    )
    .is_ok();
    if !up {
        eprintln!(
            "SKIPPED: kerno-oracle has no TCPS listener on {TCPS_PORT}: recreate it \
             (scripts/test-env.sh up --oracle)"
        );
    }
    up
}

/// How the app words a failure of `params`.
fn words(error: &Error, params: &ConnectParams) -> kerno_core::error::Explained {
    let mut config = testing::config(ORA);
    config.host = params.host.clone();
    config.port = params.port;
    explain(&error.to_string(), &config)
}

/// D-155 said that require, verify-ca and verify-full all check the
/// certificate and the name over TCPS. Proved on the listener: each level
/// connects to `localhost` with the test CA and reads `tcps` from the server;
/// each refuses `127.0.0.1` (the certificate names `localhost` only), a CA
/// that signed nothing, and no CA at all (the test CA is no public
/// authority): require is not "encrypt without checking" on Oracle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_tcps_level_checks_the_certificate_and_the_name() {
    if !tcps_ready() {
        return;
    }
    for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
        let session = connect(&tcps("localhost", mode, Some("ca.crt")))
            .await
            .unwrap_or_else(|error| panic!("{mode:?}: {error}"));
        assert_eq!(
            one(
                &session,
                "SELECT SYS_CONTEXT('USERENV', 'NETWORK_PROTOCOL') FROM dual"
            )
            .await
            .as_deref(),
            Some("tcps"),
            "{mode:?}"
        );
        assert_eq!(session.database().as_deref(), Some("FREEPDB1"));
        session.close().await;
        for (params, why) in [
            (
                tcps("127.0.0.1", mode, Some("ca.crt")),
                "not valid for name",
            ),
            (
                tcps("localhost", mode, Some("wrong-ca.crt")),
                "UnknownIssuer",
            ),
            (tcps("localhost", mode, None), "UnknownIssuer"),
        ] {
            let error = connect(&params).await.err().expect("refused");
            assert!(matches!(error, Error::Tls(_)), "{mode:?}: {error}");
            assert!(error.to_string().contains(why), "{mode:?}: {error}");
            let explained = words(&error, &params);
            assert_eq!(explained.kind, FailureKind::Tls, "{mode:?}: {explained:?}");
        }
    }
}

/// Stop over TCPS (D-155, D-163): there is no relay, so a user without
/// `ALTER SYSTEM` is told in words that only disconnecting stops the
/// statement; SYSTEM's `CANCEL SQL` stops it, and its session goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_over_tcps_is_cancel_sql_or_the_words_to_disconnect() {
    if !tcps_ready() {
        return;
    }
    const SLEEP: &str = "BEGIN DBMS_SESSION.SLEEP(20); END;";
    let kerno = connect(&tcps("localhost", TlsMode::VerifyFull, Some("ca.crt")))
        .await
        .unwrap();
    let sid = sid(&kerno).await;
    let execution = exec::run(kerno.clone(), SLEEP.into(), RowLimit::All);
    until("the sleep", Duration::from_secs(20), || {
        activity(&sid).starts_with("ACTIVE")
    })
    .await;
    let identity = identity(&sid);
    let refused = kerno.cancel().await.expect_err("no way to stop it");
    assert!(
        refused.to_string().contains("it goes over TCPS")
            && refused.to_string().contains("disconnect"),
        "{refused}"
    );
    // Disconnecting is the way out: the app lets the session go at once
    // (its call stays blocked in the driver until the server answers), and
    // the server ends the session when the sleep ends: nothing is left.
    let closing = Instant::now();
    kerno.close().await;
    assert!(
        closing.elapsed() < Duration::from_secs(3),
        "{:?}",
        closing.elapsed()
    );
    drop(execution);
    until("the session gone", Duration::from_secs(40), || {
        gone(&identity)
    })
    .await;

    let system = connect(&ConnectParams {
        user: "system".into(),
        password: Some(Secret::new(SYSTEM_PASSWORD)),
        ..tcps("localhost", TlsMode::VerifyFull, Some("ca.crt"))
    })
    .await
    .unwrap();
    let sid = super::common::sid(&system).await;
    let mut execution = exec::run(system.clone(), SLEEP.into(), RowLimit::All);
    until("SYSTEM's sleep", Duration::from_secs(20), || {
        activity(&sid).starts_with("ACTIVE")
    })
    .await;
    let asked = Instant::now();
    system.cancel().await.unwrap();
    let result = loop {
        match tokio::time::timeout(Duration::from_secs(30), execution.next()).await {
            Err(_) => panic!("the sleep was not stopped"),
            Ok(Some(ExecEvent::Finished(result))) => break result,
            Ok(Some(_)) => {}
            Ok(None) => break Ok(()),
        }
    };
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(super::common::sid(&system).await, sid, "the same session");
    system.close().await;
}

/// KERNO over TCPS to `localhost`, verify-full, through the wallet folder
/// `dir` with `password`.
fn through_wallet(dir: &std::path::Path, password: Option<&str>) -> ConnectParams {
    let mut params = tcps("localhost", TlsMode::VerifyFull, None);
    params
        .options
        .insert("wallet".into(), dir.display().to_string());
    params.wallet_password = password.map(Secret::new);
    params
}

/// D-178, a wallet folder: its `ewallet.pem` holding the test CA connects
/// (the folder given as it is: nothing copied); a client's wallet (a
/// certificate and its key encrypted with the wallet password,
/// `scripts/test-env.sh`) is opened with its password and refused with a
/// wrong one, in the driver's words; and opened, it still fails against the
/// test server: when `ewallet.pem` holds a key, oracledb trusts only the web's
/// authorities for the server (`transport.rs` `populate`), so mutual TLS
/// works only with a server whose certificate a public authority signed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wallet_folder_is_read_and_its_password_used() {
    if !tcps_ready() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    std::fs::copy(
        testing::generated("tls/ca.crt"),
        temp.path().join("ewallet.pem"),
    )
    .unwrap();
    let before: Vec<_> = std::fs::read_dir(temp.path()).unwrap().collect();
    let session = connect(&through_wallet(temp.path(), None)).await.unwrap();
    assert_eq!(
        one(
            &session,
            "SELECT SYS_CONTEXT('USERENV', 'NETWORK_PROTOCOL') FROM dual"
        )
        .await
        .as_deref(),
        Some("tcps")
    );
    session.close().await;
    assert_eq!(
        std::fs::read_dir(temp.path()).unwrap().count(),
        before.len(),
        "the folder as it was"
    );

    let client = testing::generated("tls/oracle-client-wallet");
    let wrong = connect(&through_wallet(&client, Some("not the password")))
        .await
        .err()
        .expect("a wrong wallet password");
    assert!(matches!(wrong, Error::Tls(_)), "{wrong}");
    assert!(
        wrong.to_string().contains("password for wallet file"),
        "{wrong}"
    );
    assert!(!wrong.to_string().contains("not the password"), "{wrong}");
    let missing = connect(&through_wallet(&client, None))
        .await
        .err()
        .expect("no wallet password");
    assert!(
        missing.to_string().contains("password for wallet file"),
        "{missing}"
    );
    let opened = connect(&through_wallet(&client, Some("kerno_wallet_pw")))
        .await
        .err()
        .expect("the server's certificate is not a public authority's");
    assert!(
        matches!(opened, Error::Tls(_)) && opened.to_string().contains("UnknownIssuer"),
        "{opened}"
    );
}
