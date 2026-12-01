//! Users who log in (K89 O5c, D-178): what the form writes runs on the
//! server as it is shown, the password aside.

use super::common::*;
use kerno_core::config::ConnectParams;
use kerno_core::{Secret, testing};

/// The statements of `create_user_sql` and `alter_user_sql` run as SYSTEM
/// through Kerno's own session: the user logs in, owns what its quota and
/// grants allow and no more, is locked and unlocked; the tablespaces the
/// form offers are the server's, temporary ones told apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_made_by_the_form_logs_in_within_its_rights() {
    if !ready() {
        return;
    }
    let _user = Scratch::new(&["DROP USER IF EXISTS kerno_test_made CASCADE"], &[]);
    let admin = connect(&ConnectParams {
        user: "system".into(),
        password: Some(Secret::new(SYSTEM_PASSWORD)),
        ..testing::params(ORA)
    })
    .await
    .unwrap();
    let tablespaces = rows(&admin, kerno_oracle::TABLESPACES_SQL).await;
    let has = |name: &str, contents: &str| {
        tablespaces
            .iter()
            .any(|row| row[0].as_deref() == Some(name) && row[1].as_deref() == Some(contents))
    };
    assert!(
        has("USERS", "PERMANENT") && has("TEMP", "TEMPORARY"),
        "{tablespaces:?}"
    );
    let made = kerno_oracle::create_user_sql(&kerno_oracle::NewUser {
        name: "KERNO_TEST_MADE".into(),
        password: "Made_pw_1".into(),
        default_tablespace: Some("USERS".into()),
        temporary_tablespace: Some("TEMP".into()),
        quota: Some("64K".into()),
        grants: vec!["CREATE TABLE".into()],
        locked: false,
        expired: false,
    })
    .unwrap();
    for sql in &made.run {
        collect(&admin, sql).await;
    }
    assert_eq!(
        seen(
            "SELECT default_tablespace || ' ' || temporary_tablespace FROM dba_users \
              WHERE username = 'KERNO_TEST_MADE'"
        )
        .as_deref(),
        Some("USERS TEMP")
    );
    let login = |password: &'static str| ConnectParams {
        user: "kerno_test_made".into(),
        password: Some(Secret::new(password)),
        ..testing::params(ORA)
    };
    let user = connect(&login("Made_pw_1")).await.unwrap();
    collect(&user, "CREATE TABLE t (v VARCHAR2(4000))").await;
    // 64 KiB of quota: rows past it are refused (ORA-01536), not a view
    // (no CREATE VIEW granted).
    let full = failure(
        &user,
        "INSERT INTO t SELECT RPAD('x', 4000, 'x') FROM dual CONNECT BY LEVEL <= 200",
    )
    .await;
    assert_eq!(code(&full).as_deref(), Some("ORA-01536"), "{full}");
    let view = failure(&user, "CREATE VIEW v AS SELECT 1 x FROM dual").await;
    assert_eq!(code(&view).as_deref(), Some("ORA-01031"), "{view}");
    user.close().await;

    let lock = kerno_oracle::alter_user_sql(&kerno_oracle::UserChange {
        name: "KERNO_TEST_MADE".into(),
        locked: Some(true),
        ..Default::default()
    })
    .unwrap()
    .unwrap();
    collect(&admin, &lock.run[0]).await;
    let locked = connect(&login("Made_pw_1")).await.err().expect("locked");
    assert_eq!(code(&locked).as_deref(), Some("ORA-28000"), "{locked}");
    let reopen = kerno_oracle::alter_user_sql(&kerno_oracle::UserChange {
        name: "KERNO_TEST_MADE".into(),
        password: Some("Made_pw_2".into()),
        locked: Some(false),
        quota: Some(("USERS".into(), "UNLIMITED".into())),
        ..Default::default()
    })
    .unwrap()
    .unwrap();
    collect(&admin, &reopen.run[0]).await;
    let again = connect(&login("Made_pw_2")).await.unwrap();
    collect(
        &again,
        "INSERT INTO t SELECT RPAD('x', 4000, 'x') FROM dual CONNECT BY LEVEL <= 200",
    )
    .await;
    again.close().await;
    admin.close().await;
}
