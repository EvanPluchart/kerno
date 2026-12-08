//! Redis and Valkey in the app (K90, part R2, D-164; out of preview in
//! D-183): the dialog, the key browser of the tree, a tab per key, and the
//! SQL surfaces a Redis connection hides. Every test runs on both test
//! servers, `kerno-redis` (Valkey 9.2.1) and `kerno-redis8` (Redis 8.12.0),
//! each named in what it asserts; a server that is down is skipped with its
//! `SKIPPED` line. Scratch keys are named `kerno_test:*`, in database 3, and
//! removed by the test that made them, also when it fails.

use kerno_core::TxState;
use kerno_core::config::{TlsConfig, TlsMode};
use kerno_core::keyvalue::{CommandClass, KeyKind, RespValue, cli_split};
use kerno_core::testing::{
    REDIS_READONLY_PASSWORD, REDIS_READONLY_USER, REDIS_SCRATCH_DB, RedisTarget,
};

use super::tool_wizards::paints;
use super::*;
use crate::navigator::view::Navigator;
use crate::redis::READ_ONLY;
use crate::redis::key_tab::{Body, KeyTab, Move, State};
use crate::redis::tree::{KeyFilter, RedisTree};

/// The Redis connection of `target` as `user`, on database 0, read-only:
/// the tests of R2 and R3 ran on sessions forced read-only and keep their
/// promise so (D-173 lifted the forced flag); [`writable`] makes one that
/// writes.
pub(super) fn redis_config(target: &RedisTarget, user: &str) -> ConnectionConfig {
    ConnectionConfig {
        name: target.name.into(),
        read_only: true,
        host: "127.0.0.1".into(),
        port: target.params.port,
        user: user.into(),
        database: Some("0".into()),
        tls: TlsConfig {
            mode: TlsMode::Disable,
            ..TlsConfig::default()
        },
        ..ConnectionConfig::new(Engine::Redis)
    }
}

/// The app with `config` saved with `password`, connected, its tree read.
pub(super) fn connected_redis(
    cx: &mut TestAppContext,
    config: ConnectionConfig,
    password: &str,
) -> Fixture {
    connected_redis_by_hand(cx, config, password, false)
}

/// [`connected_redis`]; with `keys`, the Keys tab a connect by hand opens
/// (K90 R7) is let open, else the connect is started as one that is not by
/// hand, so the tests written before it see the app as it was.
pub(super) fn connected_redis_by_hand(
    cx: &mut TestAppContext,
    config: ConnectionConfig,
    password: &str,
    keys: bool,
) -> Fixture {
    let storage = memory_storage();
    let id = storage.save_connection(None, &config).unwrap();
    let app = open(cx, storage);
    let secrets = cx.update(|cx| AppState::get(cx).secrets.clone());
    let typed = Secrets {
        password: Some(Secret::new(password)),
        ..Secrets::default()
    };
    kerno_core::secrets::save_secrets(secrets.as_ref(), &id, &typed).unwrap();
    if keys {
        app.step(cx, |window, cx| {
            window.double_click(("connection", 0usize), cx)
        });
    } else {
        // Started as a connect that is not by hand. (Marked by a double
        // click, then unmarked, the mark was taken back too late when the
        // server answered at once: a Keys tab of db0 opened, seen on
        // GitHub's Linux runner.)
        cx.update(|cx| {
            app.connections
                .update(cx, |connections, cx| connections.connect(&id, cx))
        });
    }
    app.wait_until(cx, "the connection", |app, cx| {
        assert!(
            !matches!(app.status(cx, 0), Status::Failed { .. }),
            "{}: {:?}",
            config.name,
            app.status(cx, 0)
        );
        matches!(app.status(cx, 0), Status::Connected { .. })
    });
    app.wait_until(cx, "the databases", |app, cx| {
        with_tree(app, cx, |tree| !tree.databases().is_empty())
    });
    app
}

/// `config` with Read-only off.
pub(super) fn writable(config: ConnectionConfig) -> ConnectionConfig {
    ConnectionConfig {
        read_only: false,
        ..config
    }
}

pub(super) fn id_of(app: &Fixture, cx: &mut TestAppContext) -> String {
    cx.update(|cx| app.connections.read(cx).saved()[0].id.clone())
}

pub(super) fn navigator_of(app: &Fixture, cx: &mut TestAppContext) -> Entity<Navigator> {
    cx.update(|cx| app.workspace.read(cx).navigator(cx))
}

/// Reads the key browser of the first connection.
fn with_tree<R>(app: &Fixture, cx: &mut TestAppContext, read: impl FnOnce(&RedisTree) -> R) -> R {
    let id = id_of(app, cx);
    let navigator = navigator_of(app, cx);
    cx.update(|cx| read(navigator.read(cx).redis_tree(&id).expect("a key browser")))
}

/// Every label the key browser shows, its lines included (the sidebar's
/// outline leaves lines out).
fn labels(app: &Fixture, cx: &mut TestAppContext) -> Vec<String> {
    fn walk(items: &[crate::navigator::model::Item], out: &mut Vec<String>) {
        for item in items {
            out.push(item.label.clone());
            if item.expanded {
                walk(&item.children, out);
            }
        }
    }
    with_tree(app, cx, |tree| {
        let mut out = Vec::new();
        walk(&tree.items(), &mut out);
        out
    })
}

/// Does something to the navigator, as a click does.
fn on_navigator(
    app: &Fixture,
    cx: &mut TestAppContext,
    act: impl FnOnce(&mut Navigator, &str, &mut gpui_kit::Window, &mut gpui_kit::Context<Navigator>),
) {
    let id = id_of(app, cx);
    let navigator = navigator_of(app, cx);
    app.step(cx, |window, cx| {
        navigator.update(cx, |navigator, cx| act(navigator, &id, window, cx))
    });
}

/// Waits for database `db`'s scan to read its pages and stop.
fn wait_scan(app: &Fixture, cx: &mut TestAppContext, db: u32, what: &str) {
    app.wait_until(cx, what, |app, cx| {
        with_tree(app, cx, |tree| {
            let scan = &tree.database(db).expect("the database").scan;
            assert!(scan.error.is_none(), "{what}: {:?}", scan.error);
            scan.pages > 0 && scan.running.is_none()
        })
    });
}

/// Runs `commands` on `target` directly as `kerno` (read-write), past the
/// app: the tests' own setup and checks.
fn on_redis(target: &RedisTarget, db: u32, commands: Vec<Vec<&[u8]>>) -> Vec<RespValue> {
    use kerno_core::Driver as _;
    let mut params = target.params.clone();
    params.database = Some(db.to_string());
    let commands: Vec<Vec<Vec<u8>>> = commands
        .into_iter()
        .map(|args| args.into_iter().map(<[u8]>::to_vec).collect())
        .collect();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let session = kerno_redis::RedisDriver.connect(&params).await.unwrap();
            let kv = session.key_value().unwrap();
            let mut replies = Vec::new();
            for args in &commands {
                replies.push(kv.run(db, args, true).await.unwrap());
            }
            session.close().await;
            replies
        })
    })
    .join()
    .unwrap()
}

/// Removes the scratch keys `names` when dropped: also when the test fails.
pub(super) struct Scratch<'a> {
    pub(super) target: &'a RedisTarget,
    pub(super) names: Vec<&'static [u8]>,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let mut del: Vec<&[u8]> = vec![b"DEL"];
        del.extend(self.names.iter().copied());
        on_redis(self.target, REDIS_SCRATCH_DB, vec![del]);
    }
}

/// The key tab showing `name` of `db`, opened as the tree opens it.
fn open_key(app: &Fixture, cx: &mut TestAppContext, db: u32, name: &[u8]) -> Entity<KeyTab> {
    let target = Target {
        connection: id_of(app, cx),
        database: Some(db.to_string()),
        schema: None,
    };
    let name = name.to_vec();
    let tab = app.step(cx, |window, cx| {
        app.workspace.update(cx, |workspace, cx| {
            workspace.open_redis_key(target, name, window, cx)
        })
    });
    wait_key(app, cx, &tab, "the key");
    tab
}

pub(super) fn wait_key(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<KeyTab>, what: &str) {
    app.wait_until(cx, what, |_, cx| {
        let state = cx.update(|cx| tab.read(cx).state.clone());
        assert!(!matches!(state, State::Failed(_)), "{what}: {state:?}");
        matches!(state, State::Ready | State::Gone)
    });
}

fn go(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<KeyTab>, to: Move) {
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.go(to, window, cx))
    });
    wait_key(app, cx, tab, "the page");
}

pub(super) fn body(cx: &mut TestAppContext, tab: &Entity<KeyTab>) -> Body {
    cx.update(|cx| tab.read(cx).body.clone())
}

fn items(body: &Body) -> Vec<Vec<u8>> {
    match body {
        Body::Items(items) => items.clone(),
        other => panic!("not items: {other:?}"),
    }
}

fn pairs(body: &Body) -> Vec<(Vec<u8>, Vec<u8>)> {
    match body {
        Body::Pairs(pairs) => pairs.clone(),
        other => panic!("not pairs: {other:?}"),
    }
}

/// The plan's R2 list: a connection opens on its databases, 16 of them
/// with the servers' default count, 0, 1 and 2 holding keys and the
/// others muted and closed; its own database (0) open and read. As
/// `kerno_readonly`, who may not run `CONFIG GET`, the same 16. Seen
/// failing: before `Connector::bootstrap` skipped SQL for Redis (every
/// connect refused), and with a `TOUCH` added to the key tab (refused by
/// the session's own read-only table).
#[gpui_kit::test]
fn a_redis_connection_opens_on_its_databases(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        for (user, password) in [
            ("kerno", testing::DB_PASSWORD),
            (REDIS_READONLY_USER, REDIS_READONLY_PASSWORD),
        ] {
            let name = format!("{} as {user}", target.name);
            let app = connected_redis(cx, redis_config(&target, user), password);
            wait_scan(&app, cx, 0, &name);
            with_tree(&app, cx, |tree| {
                assert_eq!(tree.databases().len(), 16, "{name}");
                for db in [0, 1, 2] {
                    assert!(!tree.database(db).unwrap().is_empty(), "{name}: db{db}");
                }
                assert!(tree.database(5).unwrap().is_empty(), "{name}");
                assert!(tree.is_open("rdb:0") && !tree.is_open("rdb:1"), "{name}");
                assert!(tree.database(0).unwrap().seen() >= 1000, "{name}");
                assert_eq!(tree.database(2).unwrap().keys, Some(1001), "{name}");
            });
            let rows = app.tree(cx);
            assert!(
                rows.iter().any(|row| row.trim() == "db15"),
                "{name}: {rows:?}"
            );
            // The default database is marked as the SQL tree marks it.
            assert!(app.has(cx, ("node-default", 1usize)), "{name}: {rows:?}");
            // The status bar of a key tab names the server from HELLO.
            let tab = open_key(&app, cx, 0, b"kerno:seed_done");
            let server = if target.name == "kerno-redis" {
                "Valkey 9.2.1"
            } else {
                "Redis 8.12.0"
            };
            let status = app.status_bar(cx);
            for said in ["db0", server, "read-only"] {
                assert!(status.contains(&said.to_string()), "{name}: {status:?}");
            }
            drop(tab);
        }
    }
}

/// The plan's R2 list: database 0's keys grouped by prefix (`cache:`,
/// `user:`, `app:`, `queue:`, `kerno:`, `big:`), read by `SCAN` pages of
/// 1,000 found keys with "Load more", until every key is seen once: as many
/// as `DBSIZE` says. Seen failing: each page read at the same cursor (the
/// scan never ends); "Load more" stopping after one page (a pattern few
/// keys match: 1 seen, not done).
#[gpui_kit::test]
fn keys_are_grouped_by_prefix_and_loaded_by_pages(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        wait_scan(&app, cx, 0, name);
        let rows = labels(&app, cx);
        assert!(
            rows.iter().any(|row| row.ends_with("keys seen so far")),
            "{name}: {rows:?}"
        );
        let total = match &on_redis(&target, 0, vec![vec![b"DBSIZE"]])[0] {
            RespValue::Int(total) => *total as usize,
            other => panic!("{other:?}"),
        };
        let mut rounds = 1;
        while !with_tree(&app, cx, |tree| tree.database(0).unwrap().scan.done) {
            assert!(rounds <= 101, "{name}: more rounds than 1,000-key pages");
            let before = with_tree(&app, cx, |tree| tree.database(0).unwrap().seen());
            on_navigator(&app, cx, |navigator, id, _, cx| {
                navigator.redis_load_more(id, 0, cx)
            });
            wait_scan(&app, cx, 0, name);
            let after = with_tree(&app, cx, |tree| tree.database(0).unwrap().seen());
            let done = with_tree(&app, cx, |tree| tree.database(0).unwrap().scan.done);
            assert!(
                after - before >= 1000 || done,
                "{name}: {before} then {after}"
            );
            rounds += 1;
        }
        let seen = with_tree(&app, cx, |tree| tree.database(0).unwrap().seen());
        assert_eq!(seen, total, "{name}: every key once");
        let complete = format!(
            "Scan complete: {} keys seen",
            crate::redis::tree::thousands(total as u64)
        );
        assert!(labels(&app, cx).contains(&complete), "{name}");
        let rows = app.tree(cx);
        for group in ["cache:", "user:", "app:", "queue:", "kerno:", "big:"] {
            assert!(
                with_tree(&app, cx, |tree| tree
                    .group_count(0, group.as_bytes())
                    .is_some()),
                "{name}: {group} in {rows:?}"
            );
            assert!(rows.contains(&format!("  {group}")), "{name}: {rows:?}");
        }
        assert_eq!(
            with_tree(&app, cx, |tree| tree.group_count(0, b"big:")),
            Some(5),
            "{name}: big:string, :list, :hash, :set, :zset"
        );
        let cache = with_tree(&app, cx, |tree| tree.group_count(0, b"cache:session:"));
        assert!(
            cache.is_some_and(|count| count >= 20_000),
            "{name}: {cache:?}"
        );
        // Another separator in Settings groups the same keys again.
        app.step(cx, |_, cx| {
            AppState::update_settings(cx, |settings| settings.redis_separator = "_".into())
        });
        let regrouped = with_tree(&app, cx, |tree| {
            (
                tree.group_count(0, b"cache:"),
                tree.database(0).unwrap().seen(),
            )
        });
        assert_eq!(regrouped, (None, total), "{name}");
        // A pattern few keys match: one "Load more" reads on through the
        // pages it leaves empty, to the scan's end.
        on_navigator(&app, cx, |navigator, id, _, cx| {
            let filter = KeyFilter {
                text: "kerno:*".into(),
                pattern: true,
            };
            navigator.redis_set_key_filter(id, 0, Some(filter), cx)
        });
        wait_scan(&app, cx, 0, name);
        let (done, seen) = with_tree(&app, cx, |tree| {
            let db = tree.database(0).unwrap();
            (db.scan.done, db.seen())
        });
        assert!(
            done && (23..1000).contains(&seen),
            "{name}: {seen} seen, done {done}"
        );
    }
}

/// The plan's R2 list: the filter finds a key whose name holds glob
/// characters as written (escaped), the "pattern" toggle reads them as a
/// glob. Seen failing: the text sent unescaped (both keys found).
#[gpui_kit::test]
fn the_filter_finds_a_key_with_glob_characters(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let starred: &'static [u8] = b"kerno_test:star*[x]?";
        let other: &'static [u8] = b"kerno_test:starXXxY";
        let _scratch = Scratch {
            target: &target,
            names: vec![starred, other],
        };
        on_redis(
            &target,
            REDIS_SCRATCH_DB,
            vec![vec![b"SET", starred, b"1"], vec![b"SET", other, b"2"]],
        );
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let db = REDIS_SCRATCH_DB;
        for (text, pattern, found) in [
            ("star*[x]?", false, vec![starred]),
            ("kerno_test:star*", true, vec![starred, other]),
        ] {
            on_navigator(&app, cx, |navigator, id, _, cx| {
                let filter = KeyFilter {
                    text: text.into(),
                    pattern,
                };
                navigator.redis_set_key_filter(id, db, Some(filter), cx)
            });
            wait_scan(&app, cx, db, name);
            while !with_tree(&app, cx, |tree| tree.database(db).unwrap().scan.done) {
                on_navigator(&app, cx, |navigator, id, _, cx| {
                    navigator.redis_load_more(id, db, cx)
                });
                wait_scan(&app, cx, db, name);
            }
            for key in [starred, other] {
                assert_eq!(
                    with_tree(&app, cx, |tree| tree.key(db, key).is_some()),
                    found.contains(&key),
                    "{name}: {text} (pattern {pattern}): {}",
                    String::from_utf8_lossy(key)
                );
            }
            let rows = labels(&app, cx);
            let line = if pattern {
                format!("Keys matching the pattern {text}")
            } else {
                format!("Keys containing “{text}”")
            };
            assert!(rows.contains(&line), "{name}: {rows:?}");
        }
    }
}

/// The plan's R2 list: the seed's key whose name holds spaces, a line feed
/// and two bytes that are not UTF-8 is shown escaped, opened by its exact
/// bytes, and its value shows; "Copy name for redis-cli" is read back by
/// `redis-cli`'s splitting as the same bytes. Seen failing: the key's name
/// shown lossily (a replacement character in the title).
#[gpui_kit::test]
fn the_odd_key_opens_and_its_value_shows(cx: &mut TestAppContext) {
    let _servers = shared();
    let odd: &[u8] = b"kerno:odd name with spaces\nand a newline \xff\xfe";
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        on_navigator(&app, cx, |navigator, id, _, cx| {
            let filter = KeyFilter {
                text: "odd name".into(),
                pattern: false,
            };
            navigator.redis_set_key_filter(id, 0, Some(filter), cx)
        });
        app.wait_until(cx, "the odd key", |app, cx| {
            with_tree(app, cx, |tree| tree.key(0, odd).is_some())
        });
        app.toggle(cx, &["db0", "kerno:"]);
        let shown = "odd name with spaces\\nand a newline \\xff\\xfe";
        let row = app.tree_row(cx, &["db0", "kerno:", shown]);
        // A double click opens it, by its bytes.
        app.step(cx, |window, cx| {
            window.within("navigator").double_click(("node", row), cx)
        });
        let tab = app.wait_tab(cx);
        wait_key(&app, cx, &tab, name);
        let title = cx.update(|cx| tab.read(cx).title().to_string());
        assert_eq!(title, KeyName(odd.to_vec()).display(), "{name}");
        assert!(!title.contains('\u{fffd}'), "{name}: {title}");
        match body(cx, &tab) {
            Body::String { bytes, .. } => {
                assert_eq!(bytes, b"a key whose name is not UTF-8", "{name}")
            }
            other => panic!("{name}: {other:?}"),
        }
        let shown = cx.update(|cx| tab.read(cx).shown_text(cx));
        assert_eq!(shown, "a key whose name is not UTF-8", "{name}");
        // Its redis-cli name reads back as its bytes.
        let quoted = kerno_core::keyvalue::cli_quote(odd);
        assert_eq!(
            cli_split(&format!("GET {quoted}")).unwrap()[1],
            odd,
            "{name}"
        );
    }
}

impl Fixture {
    /// The key tab that became active.
    fn wait_tab(&self, cx: &mut TestAppContext) -> Entity<KeyTab> {
        self.wait_until(cx, "a key tab", |app, cx| {
            cx.update(|cx| !app.workspace.read(cx).redis_key_tabs().is_empty())
        });
        cx.update(|cx| {
            self.workspace
                .read(cx)
                .redis_key_tabs()
                .last()
                .cloned()
                .unwrap()
        })
    }
}

use kerno_core::keyvalue::KeyName;

/// A string of 1 MiB read 64 KiB at a time: its first and its last page,
/// never the whole value. Seen failing: `STRING_PAGE` doubled (a first page
/// of 131,072 bytes).
#[gpui_kit::test]
fn a_long_string_is_read_by_pages(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, 0, b"big:string");
        let header = cx.update(|cx| tab.read(cx).header.clone().unwrap());
        assert_eq!(
            (header.kind.clone(), header.length),
            (KeyKind::String, Some(1_048_576))
        );
        let Body::String { offset, bytes } = body(cx, &tab) else {
            panic!("{name}: not a string");
        };
        assert_eq!((offset, bytes.len()), (0, 65_536), "{name}");
        assert!(bytes.starts_with(b"0123456789abcdef"), "{name}");
        go(&app, cx, &tab, Move::Last);
        let Body::String { offset, bytes } = body(cx, &tab) else {
            panic!("{name}: not a string");
        };
        assert_eq!((offset, bytes.len()), (983_040, 65_536), "{name}");
        let place = cx.update(|cx| tab.read(cx).place.clone());
        assert_eq!(place.start, 983_040, "{name}");
        assert!(
            paints(&app, cx, "Bytes 983,041–1,048,576 of 1,048,576"),
            "{name}"
        );
        // The page goes to the value viewer, whole.
        assert!(!cx.update(|cx| tab.read(cx).can(Move::Next)), "{name}");
        let commands = cx.update(|cx| tab.read(cx).why_no_commands());
        assert!(
            commands.is_some_and(|why| why.contains("only part")),
            "{name}"
        );
    }
}

/// A hash by `HSCAN` pages of about 1,000 fields: the first page, then
/// every page to the end, a million fields in all, never held at once. Seen
/// failing: Next read at the page's own cursor (the same page again).
#[gpui_kit::test]
fn a_large_hash_is_read_by_cursor_pages(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, 0, b"big:hash");
        let first = pairs(&body(cx, &tab));
        assert!(
            (900..=1100).contains(&first.len()),
            "{name}: {}",
            first.len()
        );
        assert!(first.iter().all(|(field, value)| {
            field.strip_prefix(b"field-") == value.strip_prefix(b"value-")
        }));
        let mut fields: std::collections::HashSet<Vec<u8>> =
            first.into_iter().map(|(field, _)| field).collect();
        let mut pages = 1;
        while cx.update(|cx| tab.read(cx).can(Move::Next)) {
            go(&app, cx, &tab, Move::Next);
            let page = pairs(&body(cx, &tab));
            assert!(page.len() <= 1100, "{name}: {}", page.len());
            fields.extend(page.into_iter().map(|(field, _)| field));
            pages += 1;
            assert!(pages <= 1100, "{name}: no end");
        }
        assert_eq!(fields.len(), 1_000_000, "{name}");
        // Previous goes back by the cursors kept.
        go(&app, cx, &tab, Move::Previous);
        assert!(cx.update(|cx| tab.read(cx).can(Move::Next)), "{name}");
    }
}

/// The plan's R2 list: `big:list` by index pages of 1,000 (sketch C): its
/// first page from `item-1`, its last ending with element 1,000,000 =
/// `item-1000000`. Seen failing: Last read from the length itself (an empty
/// page).
#[gpui_kit::test]
fn a_large_list_is_read_by_index_pages(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, 0, b"big:list");
        let first = items(&body(cx, &tab));
        assert_eq!(
            (first.len(), first[0].as_slice()),
            (1000, &b"item-1"[..]),
            "{name}"
        );
        go(&app, cx, &tab, Move::Last);
        let last = items(&body(cx, &tab));
        assert_eq!(last.len(), 1000, "{name}");
        assert_eq!(last.last().unwrap(), b"item-1000000", "{name}");
        assert!(
            paints(&app, cx, "Items 999,001–1,000,000 of 1,000,000"),
            "{name}"
        );
        go(&app, cx, &tab, Move::Previous);
        assert_eq!(items(&body(cx, &tab))[0], b"item-998001", "{name}");
    }
}

/// A set by `SSCAN` pages, a member seen on an earlier page shown once; a
/// sorted set by rank with its scores (`inf` as the server writes it). Seen
/// failing (hanging, ended by the run's bound): Next read at the page's own
/// cursor; the sorted set's Last from the length was in the same run and
/// not seen alone.
#[gpui_kit::test]
fn sets_and_sorted_sets_are_read_by_pages(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let set = open_key(&app, cx, 0, b"big:set");
        let mut members = items(&body(cx, &set)).len();
        while cx.update(|cx| set.read(cx).can(Move::Next)) {
            go(&app, cx, &set, Move::Next);
            members += items(&body(cx, &set)).len();
        }
        assert_eq!(members, 100_000, "{name}: each member once");
        let zset = open_key(&app, cx, 0, b"big:zset");
        let first = pairs(&body(cx, &zset));
        assert_eq!(first[0], (b"player-1".to_vec(), b"0.5".to_vec()), "{name}");
        go(&app, cx, &zset, Move::Last);
        let last = pairs(&body(cx, &zset));
        assert_eq!(
            last.last().unwrap(),
            &(b"player-100000".to_vec(), b"50000".to_vec()),
            "{name}"
        );
        let leaders = open_key(&app, cx, 0, b"kerno:zset:leaderboard");
        let ranks = pairs(&body(cx, &leaders));
        assert_eq!(ranks[0], (b"floor".to_vec(), b"-inf".to_vec()), "{name}");
        assert_eq!(
            ranks.last().unwrap(),
            &(b"ceiling".to_vec(), b"inf".to_vec()),
            "{name}"
        );
    }
}

/// The plan's R2 list: a stream newest first (sketch C): its newest id
/// `1764369010000-0`, older pages back to the first entry, and its
/// consumer groups with their pending counts, read only. Seen failing: Next
/// allowed until a short page (an empty eleventh page).
#[gpui_kit::test]
fn a_stream_is_read_newest_first_with_its_groups(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, 0, b"kerno:stream:orders");
        let Body::Entries { entries, groups } = body(cx, &tab) else {
            panic!("{name}: not a stream");
        };
        assert_eq!(entries[0].0, "1764369010000-0", "{name}");
        assert_eq!(entries.len(), 1000, "{name}");
        let pending: Vec<(String, i64)> =
            groups.iter().map(|g| (g.name.clone(), g.pending)).collect();
        assert_eq!(
            pending,
            [("billing".to_string(), 3), ("mailer".to_string(), 3)],
            "{name}"
        );
        let line = cx.update(|cx| tab.read(cx).groups_line()).unwrap();
        assert!(
            line.starts_with("Consumer groups: billing (pending 3"),
            "{name}: {line}"
        );
        let mut oldest = entries.last().unwrap().0.clone();
        let mut pages = 1;
        while cx.update(|cx| tab.read(cx).can(Move::Next)) {
            go(&app, cx, &tab, Move::Next);
            let Body::Entries { entries, .. } = body(cx, &tab) else {
                panic!("{name}");
            };
            assert!(
                entries[0].0 < oldest,
                "{name}: {} after {oldest}",
                entries[0].0
            );
            oldest = entries.last().unwrap().0.clone();
            pages += 1;
        }
        assert_eq!((pages, oldest.as_str()), (10, "1764369000001-0"), "{name}");
    }
}

/// Redis 8's module types shown as the server's `TYPE` says, each read when
/// its read is one by the server's table (JSON, Bloom, TimeSeries), the
/// vector set not (its reads update it: on Kerno's list, D-169); a
/// HyperLogLog's count is not read (`PFCOUNT` writes). Seen failing: the
/// module reads not checked against
/// the table first (VCARD refused by the reader: the tab fails).
#[gpui_kit::test]
fn module_types_and_hyperloglogs_say_what_is_read(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let hll = open_key(&app, cx, 0, b"kerno:hll:visitors");
        assert_eq!(body(cx, &hll), Body::Hll, "{name}");
        assert!(paints(&app, cx, "Its count is not read"), "{name}");
        if target.name != "kerno-redis8" {
            continue;
        }
        let json = open_key(&app, cx, 0, b"kerno:json:user");
        match body(cx, &json) {
            Body::Other(Ok(text)) => assert!(text.contains("\"city\": \"Paris\""), "{text}"),
            other => panic!("{name}: {other:?}"),
        }
        let bloom = open_key(&app, cx, 0, b"kerno:bloom:seen");
        assert!(matches!(body(cx, &bloom), Body::Other(Ok(text)) if text.contains("Capacity")));
        let ts = open_key(&app, cx, 0, b"kerno:ts:temperature");
        assert!(
            matches!(body(cx, &ts), Body::Other(Ok(text)) if text.contains("1764369000000\t21.5"))
        );
        let vset = open_key(&app, cx, 0, b"kerno:vset:items");
        match body(cx, &vset) {
            Body::Other(Err(why)) => assert!(why.contains("read-only connection"), "{why}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}

/// A key's TTL counts down in its tab; once it expired the tab says so in
/// plain words, and a key deleted under it says the same at Refresh.
/// Seen failing: the countdown not ticking (no "gone").
#[gpui_kit::test]
fn a_key_that_expires_says_it_is_gone(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let short: &'static [u8] = b"kerno_test:short";
        let _scratch = Scratch {
            target: &target,
            names: vec![short],
        };
        on_redis(
            &target,
            REDIS_SCRATCH_DB,
            vec![vec![b"SET", short, b"soon", b"PX", b"2500"]],
        );
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, short);
        assert!(paints(&app, cx, "expires in"), "{name}");
        // The key expires on the server; the tab's ticker runs on the test
        // clock, moved by hand.
        std::thread::sleep(Duration::from_millis(2600));
        app.wait_until(cx, "the expiry", |_, cx| {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.update(|cx| tab.read(cx).state == State::Gone)
        });
        assert!(paints(&app, cx, "no longer exists"), "{name}");
        // Deleted, then refreshed.
        on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"SET", short, b"x"]]);
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.refresh(window, cx))
        });
        wait_key(&app, cx, &tab, name);
        assert_eq!(cx.update(|cx| tab.read(cx).state.clone()), State::Ready);
        on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"DEL", short]]);
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.refresh(window, cx))
        });
        wait_key(&app, cx, &tab, name);
        assert_eq!(cx.update(|cx| tab.read(cx).state.clone()), State::Gone);
    }
}

/// Copy as text, JSON, and the redis-cli commands that recreate a key (only
/// when the whole key is on its page): a small hash with an odd field is
/// read back by redis-cli's splitting as `HSET` and its fields. Seen
/// failing: the commands built from the shown text (the odd field's bytes
/// lost).
#[gpui_kit::test]
fn a_key_is_copied_as_text_json_and_commands(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let small: &'static [u8] = b"kerno_test:copy";
        let _scratch = Scratch {
            target: &target,
            names: vec![small],
        };
        on_redis(
            &target,
            REDIS_SCRATCH_DB,
            vec![vec![b"HSET", small, b"a b", b"1", b"odd\xff", b"say \"x\""]],
        );
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, small);
        let (text, json, commands) = cx.update(|cx| {
            let tab = tab.read(cx);
            (tab.page_text(), tab.page_json(), tab.page_commands())
        });
        assert!(text.contains("a b\t1"), "{name}: {text}");
        assert!(json.contains("\"a b\": \"1\""), "{name}: {json}");
        let commands = commands.expect("a key on one page");
        let mut args = cli_split(&commands).unwrap();
        assert_eq!(args.remove(0), b"HSET", "{name}");
        assert_eq!(args.remove(0), small, "{name}");
        let mut fields: Vec<(Vec<u8>, Vec<u8>)> = args
            .chunks(2)
            .map(|pair| (pair[0].clone(), pair[1].clone()))
            .collect();
        fields.sort();
        assert_eq!(
            fields,
            [
                (b"a b".to_vec(), b"1".to_vec()),
                (b"odd\xff".to_vec(), b"say \"x\"".to_vec())
            ],
            "{name}"
        );
    }
}

/// Reads only, by construction: every command the preview sent in the
/// tests of this file, on both servers (a whole browsing session: the
/// databases, scans with and without a filter, every type's pages, the
/// module reads), is a read or a connection-local command by each server's
/// own table on a read-only connection, and its fixed reads are the ones
/// it allows, each of the administration's sent (R5, D-175: every view and
/// each of Valkey's command logs opened). This test browses too, so that it
/// holds alone. Seen failing:
/// `Reader::check` letting every command pass and the forced read-only
/// session off, with a `TOUCH` added to the key tab ("TOUCH big:string is
/// Refused").
#[gpui_kit::test]
fn the_preview_sends_nothing_but_reads(cx: &mut TestAppContext) {
    // Alone: the recorder is the process's, and other tests write.
    let _servers = alone();
    use crate::redis::record::{self, Sent};
    for target in testing::redis_targets() {
        let name = target.name;
        let before = record::all().len();
        // A read-write connection (D-173): browsing still sends only reads.
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        wait_scan(&app, cx, 0, name);
        on_navigator(&app, cx, |navigator, id, _, cx| {
            navigator.redis_load_more(id, 0, cx)
        });
        wait_scan(&app, cx, 0, name);
        on_navigator(&app, cx, |navigator, id, _, cx| {
            let filter = KeyFilter {
                text: "kerno:*".into(),
                pattern: true,
            };
            navigator.redis_set_key_filter(id, 0, Some(filter), cx)
        });
        wait_scan(&app, cx, 0, name);
        for key in [
            &b"big:string"[..],
            b"big:hash",
            b"big:list",
            b"big:set",
            b"big:zset",
            b"kerno:stream:orders",
            b"kerno:hll:visitors",
            b"kerno:json:user",
            b"kerno:vset:items",
            b"kerno:bloom:seen",
            b"kerno:ts:temperature",
        ] {
            let tab = open_key(&app, cx, 0, key);
            for to in [Move::Next, Move::Last, Move::Previous, Move::First] {
                if cx.update(|cx| tab.read(cx).can(to)) {
                    go(&app, cx, &tab, to);
                }
            }
        }
        // Every view of the administration (R5, D-175), each of Valkey's
        // command logs: its fixed reads only.
        open_admin(&app, cx);
        for (section, pane) in [
            (REDIS_SERVER, Pane::RedisServer),
            (REDIS_CLIENTS, Pane::RedisClients),
            (REDIS_SLOW_LOG, Pane::RedisSlowLog),
            (REDIS_CONFIG, Pane::RedisConfig),
            (REDIS_DATABASES, Pane::RedisDatabases),
        ] {
            assert_eq!(admin_section(&app, cx, section, pane), "ready", "{name}");
        }
        if name == "kerno-redis" {
            for kind in crate::redis::COMMANDLOG_KINDS {
                app.on_admin(cx, |tab, window, cx| {
                    tab.set_log(Log::Commandlog(kind), window, cx)
                });
                app.wait_admin(cx, Pane::RedisSlowLog);
            }
        }
        // Each server's own table judges what was sent to it.
        let server = if name == "kerno-redis" {
            "Valkey"
        } else {
            "Redis"
        };
        let table = {
            use kerno_core::Driver as _;
            let params = target.params.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async move {
                        let session = kerno_redis::RedisDriver.connect(&params).await.unwrap();
                        let table = session.key_value().unwrap().commands().clone();
                        session.close().await;
                        table
                    })
            })
            .join()
            .unwrap()
        };
        let sent = record::all().split_off(before);
        assert!(sent.len() > 50, "{name}: {} sent", sent.len());
        // Kerno's list of known writers never blocks a view (D-169): each
        // command the views send is still sent, and none is on the list.
        let mut views = vec![
            &["SCAN"][..],
            &["TYPE"],
            &["PTTL"],
            &["GETRANGE"],
            &["HSCAN"],
            &["LRANGE"],
            &["SSCAN"],
            &["ZRANGE"],
            &["XREVRANGE"],
            &["XINFO", "GROUPS"],
            &["MEMORY", "USAGE"],
            &["OBJECT", "ENCODING"],
        ];
        if name == "kerno-redis8" {
            views.extend([&["JSON.GET"][..], &["TS.RANGE"], &["BF.INFO"]]);
        }
        for view in views {
            let line: Vec<Vec<u8>> = view.iter().map(|w| w.as_bytes().to_vec()).collect();
            assert!(
                !kerno_core::keyvalue::is_known_writer(&line),
                "{name}: {view:?} is on Kerno's list of writers"
            );
            let reached = sent.iter().any(|sent| match sent {
                Sent::Command(to, args) => {
                    to == server
                        && args.len() >= line.len()
                        && args
                            .iter()
                            .zip(&line)
                            .all(|(a, w)| a.eq_ignore_ascii_case(w))
                }
                Sent::Admin(..)
                | Sent::Confirmed(..)
                | Sent::Written(..)
                | Sent::Lock(..)
                | Sent::Said(_) => false,
            });
            assert!(reached, "{name}: no {view:?} was sent");
        }
        use kerno_core::keyvalue::AdminRead;
        let mut reads = vec![
            AdminRead::Info(Some("everything".into())),
            AdminRead::Info(Some("keyspace".into())),
            AdminRead::ClientList,
            AdminRead::ConfigGet("*".into()),
        ];
        match name {
            "kerno-redis" => reads.extend(
                crate::redis::COMMANDLOG_KINDS
                    .map(|kind| AdminRead::CommandlogGet(crate::redis::LOG_COUNT, kind.into())),
            ),
            _ => reads.push(AdminRead::SlowlogGet(crate::redis::LOG_COUNT)),
        }
        for read in reads {
            let reached = (sent.iter())
                .any(|sent| matches!(sent, Sent::Admin(to, done) if to == server && *done == read));
            assert!(reached, "{name}: no {read:?} was sent");
        }
        for sent in sent {
            match sent {
                Sent::Command(to, _)
                | Sent::Confirmed(to, _)
                | Sent::Written(to, _)
                | Sent::Admin(to, _)
                | Sent::Lock(to, _)
                    if to != server => {}
                // Browsing never writes, nor locks for a write.
                Sent::Written(_, args) | Sent::Lock(_, args) => panic!(
                    "{name}: {} was written",
                    kerno_core::keyvalue::cli_line(&args)
                ),
                Sent::Command(_, args) => {
                    let class = table.classify(&args, true);
                    assert!(
                        matches!(class, CommandClass::Read | CommandClass::ConnectionLocal),
                        "{name}: {} is {class:?}",
                        kerno_core::keyvalue::cli_line(&args)
                    );
                }
                // A console's command sent once the user said yes (R3,
                // D-171): only what the table makes ask on a read-only
                // connection.
                // Or, on a read-write one, a command that changes nothing
                // (D-180's `CONFIG GET`, run by another test).
                Sent::Confirmed(_, args) => {
                    let class = table.classify(&args, true);
                    assert!(
                        matches!(class, CommandClass::Dangerous(_)) || table.changes_nothing(&args),
                        "{name}: {} is {class:?}",
                        kerno_core::keyvalue::cli_line(&args)
                    );
                }
                Sent::Admin(_, read) => {
                    assert!(crate::redis::allowed_admin(&read), "{name}: {read:?}")
                }
                Sent::Said(_) => {}
            }
        }
    }
}

/// Every SQL surface is hidden for a Redis connection, and each still
/// shows for a PostgreSQL one (the regression a shared path would cause):
/// the connection's menu (SQL editor, scripts, tools, MCP block), the
/// toolbar, the palette; Cmd+T opens no query tab and says why; Open table
/// refuses in words; a query tab cannot be switched onto it. The
/// administration is offered on all four (D-175: the connection's menu,
/// the toolbar's dashboard, the palette, the status bar). Seen failing:
/// `without_sql` returning the entries as they are.
#[gpui_kit::test]
fn sql_surfaces_are_hidden_for_a_redis_connection(cx: &mut TestAppContext) {
    let _servers = shared();
    use crate::navigator::actions::ToolEntry;
    use crate::sidebar::{Entry, SidebarAction};
    use crate::workspace::toolbar::{Item, hidden_for};
    // Open dashboard is a Redis connection's too (D-175).
    fn has_sql(entries: &[Entry]) -> bool {
        entries.iter().any(|entry| match entry {
            Entry::Item(action, _) => match action {
                SidebarAction::Tool(entry) => *entry != ToolEntry::Dashboard,
                action => matches!(
                    action,
                    SidebarAction::NewSqlEditor | SidebarAction::CopyMcpConfig
                ),
            },
            Entry::Submenu(label, items) => {
                label.as_ref() == crate::sidebar::TOOLS
                    || label.as_ref() == crate::sidebar::SCRIPTS
                    || has_sql(items)
            }
            _ => false,
        })
    }
    let palette = |redis: bool| -> Vec<&'static str> {
        crate::workspace::palette_groups_for("", &[], redis)
            .into_iter()
            .flat_map(|(_, commands)| commands)
            .map(|command| command.id)
            .collect()
    };
    for id in [
        "new_query_tab",
        "quick_open",
        "backup_database",
        "view_diagram",
    ] {
        assert!(palette(false).contains(&id), "{id}");
        assert!(!palette(true).contains(&id), "{id}");
    }
    assert!(palette(true).contains(&"refresh_object") && palette(true).contains(&"new_connection"));
    // A Redis server's administration is its own (D-175).
    assert!(palette(true).contains(&"open_admin") && palette(false).contains(&"open_admin"));
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let id = id_of(&app, cx);
        let sidebar = cx.update(|cx| app.workspace.read(cx).sidebar());
        let menu = cx.update(|cx| {
            sidebar
                .read(cx)
                .menu_of(&Subject::Connection(id.clone()), cx)
        });
        assert!(!has_sql(&menu), "{name}: {menu:?}");
        assert!(
            menu.iter().any(|entry| matches!(
                entry,
                Entry::Item(SidebarAction::Tool(ToolEntry::Dashboard), None)
            )),
            "{name}: {menu:?}"
        );
        assert!(
            !menu
                .windows(2)
                .any(|pair| matches!(pair, [Entry::Separator, Entry::Separator])),
            "{name}"
        );
        app.click(cx, ("connection", 0usize));
        let facts = cx.update(|cx| app.workspace.read(cx).toolbar_facts(cx));
        assert!(facts.redis, "{name}");
        for item in [Item::NewEditor, Item::Commit, Item::Tools, Item::Search] {
            assert!(hidden_for(item, facts), "{name}: {item:?}");
            assert!(!app.has(cx, item.element_id()), "{name}: {item:?} drawn");
        }
        assert!(!hidden_for(Item::Dashboard, facts), "{name}");
        assert!(app.has(cx, Item::Dashboard.element_id()), "{name}");
        assert!(app.has(cx, Item::Connect.element_id()), "{name}");
        // Cmd+T opens a console there, never a query tab (D-171).
        let tabs = app.titles(cx).len();
        let said = notification_count(&app, cx);
        app.press(cx, &["secondary-t"]);
        assert_eq!(app.titles(cx).len(), tabs + 1, "{name}");
        assert!(
            cx.update(|cx| app.workspace.read(cx).active_query_tab().is_none()),
            "{name}: a query tab opened"
        );
        assert_eq!(
            cx.update(|cx| app.workspace.read(cx).redis_console_tabs().len()),
            1,
            "{name}: a console"
        );
        app.press(cx, &["secondary-p"]);
        assert_eq!(
            notification_count(&app, cx),
            said + 1,
            "{name}: no tables, said"
        );
        // A key tab's status bar opens the server's administration (D-175).
        let _tab = open_key(&app, cx, 0, b"kerno:seed_done");
        let facts = cx.update(|cx| app.workspace.read(cx).status_facts_for_tests(cx));
        let entries = crate::tabs::status_menu(crate::tabs::StatusItem::Connection, "", &facts);
        assert!(
            entries.iter().any(|entry| matches!(
                entry,
                crate::tabs::Entry::Item(crate::tabs::TabAction::Administration, _)
            )),
            "{name}"
        );
        // A query tab cannot be moved onto it.
        app.step(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                workspace.open_query("Query".into(), "", None, window, cx)
            })
        });
        let choices = cx.update(|cx| {
            app.workspace
                .read(cx)
                .active_query_tab()
                .map(|tab| tab.read(cx).choices(cx).connections)
        });
        assert!(
            choices.is_some_and(|choices| choices.iter().all(|(choice, _, _)| *choice != id)),
            "{name}"
        );
    }
    // PostgreSQL keeps them all.
    if testing::available(Engine::Postgres) {
        let app = connected(cx, Engine::Postgres);
        let id = id_of(&app, cx);
        let sidebar = cx.update(|cx| app.workspace.read(cx).sidebar());
        let menu = cx.update(|cx| sidebar.read(cx).menu_of(&Subject::Connection(id), cx));
        assert!(has_sql(&menu), "{menu:?}");
        app.click(cx, ("connection", 0usize));
        let facts = cx.update(|cx| app.workspace.read(cx).toolbar_facts(cx));
        assert!(!facts.redis && !hidden_for(Item::NewEditor, facts));
        let tabs = app.titles(cx).len();
        app.press(cx, &["secondary-t"]);
        assert_eq!(app.titles(cx).len(), tabs + 1);
    }
}

/// The dialog: the Redis card says "Redis and Valkey" (and is
/// found by typing "valkey"); a URL fills the fields; the user may be left
/// empty; the read-only and TLS words say what a read-only connection and Redis's
/// TLS are; the test names the server; saving connects it. Seen failing:
/// the card's subtitle left out of the engine filter (no card for
/// "valkey").
#[gpui_kit::test]
fn a_redis_connection_is_made_in_the_dialog(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = open(cx, memory_storage());
        app.press(cx, &["secondary-n"]);
        assert!(app.has(cx, "engine-redis"), "{name}");
        app.click(cx, "engine-filter");
        app.type_text(cx, "valkey");
        assert!(
            app.has(cx, "engine-redis"),
            "{name}: the card found by Valkey"
        );
        assert!(
            !app.has(cx, "engine-postgres"),
            "{name}: the filter applies"
        );
        app.click(cx, "engine-redis");
        assert!(app.has(cx, "engine-subtitle-redis"), "{name}");
        assert!(paints(&app, cx, "Redis and Valkey"), "{name}");
        assert!(
            !app.has(cx, "conn-database-load"),
            "{name}: no database list"
        );
        app.click(cx, "conn-url");
        let url = format!(
            "redis://:{}@127.0.0.1:{}/2",
            testing::DB_PASSWORD,
            target.params.port
        );
        app.type_text(cx, &url);
        app.click(cx, "conn-url-apply");
        assert!(app.has(cx, "conn-redis-read-only"), "{name}");
        // R4's sentence alone: the preview's "nothing writes" is gone (D-173).
        assert!(
            paints(&app, cx, "connect as a user without write permission")
                && !paints(&app, cx, "nothing in this version of Kerno writes"),
            "{name}"
        );
        app.click_label(cx, "SSL / TLS");
        app.click_label(cx, "prefer");
        assert!(
            paints(&app, cx, "cannot turn a plain connection into TLS"),
            "{name}"
        );
        app.click_label(cx, "disable");
        app.click_label(cx, "General");
        // The `default` user, logged in by its password alone.
        app.click(cx, "conn-test");
        app.wait_until(cx, "the test", |app, cx| {
            assert!(!app.has(cx, "conn-test-failed"), "{name}: the test failed");
            app.has(cx, "conn-test-passed")
        });
        let server = if name == "kerno-redis" {
            "Valkey 9.2.1"
        } else {
            "Redis 8.12.0"
        };
        assert!(paints(&app, cx, server), "{name}");
        app.click(cx, "conn-save-connect");
        app.wait_until(cx, "the connection", |app, cx| {
            let listed = cx.update(|cx| !app.connections.read(cx).saved().is_empty());
            listed && matches!(app.status(cx, 0), Status::Connected { .. })
        });
        let stored = app.first_stored();
        assert_eq!(
            (
                stored.engine,
                stored.user.as_str(),
                stored.database.as_deref()
            ),
            (Engine::Redis, "", Some("2")),
            "{name}"
        );
        app.wait_until(cx, "db2 read", |app, cx| {
            with_tree(app, cx, |tree| {
                tree.database(2).is_some_and(|db| db.seen() > 0)
            })
        });
    }
}

/// A key tab whose connection was closed says so in plain words, with the
/// way back; reconnected, Refresh reads it again. Seen failing: with a
/// `TOUCH` added to the key tab (refused); no mutation of its own.
#[gpui_kit::test]
fn a_closed_connection_is_said_with_the_way_back(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, 0, b"kerno:seed_done");
        let id = id_of(&app, cx);
        app.step(cx, |_, cx| {
            app.connections
                .update(cx, |connections, cx| connections.disconnect(&id, cx))
        });
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.refresh(window, cx))
        });
        let state = cx.update(|cx| tab.read(cx).state.clone());
        assert!(
            matches!(&state, State::Failed(why) if why.contains("connect it")),
            "{name}: {state:?}"
        );
        app.step(cx, |_, cx| {
            app.connections
                .update(cx, |connections, cx| connections.connect(&id, cx))
        });
        app.wait_until(cx, "the connection", |app, cx| {
            matches!(app.status(cx, 0), Status::Connected { .. })
        });
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.refresh(window, cx))
        });
        wait_key(&app, cx, &tab, name);
    }
}

/// `kerno <url>` with Redis's schemes: a `valkeys://` URL opens an unsaved
/// connection with an empty user (the server's `default`) and a checked
/// certificate; a `redis://` URL handed to a running instance through its
/// socket opens there, connects with the password alone, and its database
/// is browsed. Unix only: on Windows the password does not cross the pipe.
/// Seen failing: `rediss://` and `valkeys://` asking for no TLS.
#[gpui_kit::test]
fn a_redis_url_opens_in_kerno_and_in_a_running_instance(cx: &mut TestAppContext) {
    let _servers = shared();
    if cfg!(windows) {
        return;
    }
    use kerno_core::instance;
    for target in testing::redis_targets() {
        let name = target.name;
        let app = open(cx, memory_storage());
        let tls = format!("valkeys://127.0.0.1:{}/0", target.params.port);
        let parsed = kerno_core::config::parse_connection_url(&tls).unwrap();
        let (workspace, connections) = (app.workspace.clone(), app.connections.clone());
        app.step(cx, |window, cx| {
            crate::open_url::open(&workspace, &connections, &parsed, window, cx)
        });
        let first = cx.update(|cx| app.connections.read(cx).saved()[0].clone());
        assert_eq!(first.config.engine, Engine::Redis, "{name}");
        assert_eq!(first.config.user, "", "{name}");
        assert_eq!(first.config.tls.mode, TlsMode::VerifyFull, "{name}");
        assert!(cx.update(|cx| app.connections.read(cx).is_unsaved(&first.id)));

        let socket = instance::socket_path(app._data_dir.path()).unwrap();
        let listener = instance::listen(&socket).unwrap().expect("nobody listens");
        app.step(cx, |window, cx| {
            crate::open_url::listen(listener, &workspace, &connections, window, cx)
        });
        let plain = format!(
            "redis://:{}@127.0.0.1:{}/2",
            testing::DB_PASSWORD,
            target.params.port
        );
        let windows = cx.update(|cx| cx.windows().len());
        instance::send(&socket, &plain).unwrap();
        app.wait_until(cx, "the second URL", |app, cx| {
            cx.update(|cx| app.connections.read(cx).saved().len() == 2)
        });
        app.wait_until(cx, "its connection", |app, cx| {
            let status = app.status(cx, 1);
            assert!(
                !matches!(status, Status::Failed { .. }),
                "{name}: {status:?}"
            );
            matches!(status, Status::Connected { .. })
        });
        let (id, navigator) = (
            cx.update(|cx| app.connections.read(cx).saved()[1].id.clone()),
            navigator_of(&app, cx),
        );
        app.wait_until(cx, "db2 read", |_, cx| {
            cx.update(|cx| {
                navigator
                    .read(cx)
                    .redis_tree(&id)
                    .and_then(|tree| tree.database(2))
                    .is_some_and(|db| db.seen() > 0)
            })
        });
        assert_eq!(
            cx.update(|cx| cx.windows().len()),
            windows,
            "{name}: the same window"
        );
    }
}

/// The pickers of a SQL connection (a schema or data compare's two sides, a
/// script run on several connections) never offer a Redis one, and still
/// offer a SQL one: no server needed, they list what is saved. Seen
/// failing: the compare's list without its `is_sql` filter.
#[gpui_kit::test]
fn the_sql_pickers_never_offer_a_redis_connection(cx: &mut TestAppContext) {
    let _servers = shared();
    let storage = memory_storage();
    storage
        .save_connection(None, &testing::config(Engine::Postgres))
        .unwrap();
    let redis = ConnectionConfig {
        name: "cache".into(),
        host: "127.0.0.1".into(),
        ..ConnectionConfig::new(Engine::Redis)
    };
    storage.save_connection(None, &redis).unwrap();
    let app = open(cx, storage);
    let (connections, workspace) = (app.connections.clone(), app.workspace.downgrade());
    app.step(cx, |window, cx| {
        crate::compare_dialog::open(connections.clone(), workspace.clone(), None, window, cx)
    });
    // Rows are numbered side * 1000 + the connection's place in the list.
    for side in [0usize, 1000] {
        assert!(app.has(cx, ("compare-connection", side)), "PostgreSQL");
        assert!(!app.has(cx, ("compare-connection", side + 1)), "Redis");
    }
    app.press(cx, &["escape"]);
    app.step(cx, |window, cx| {
        crate::data_compare_dialog::open(connections.clone(), workspace.clone(), None, window, cx)
    });
    for side in [0usize, 1000] {
        assert!(app.has(cx, ("data-compare-connection", side)), "PostgreSQL");
        assert!(!app.has(cx, ("data-compare-connection", side + 1)), "Redis");
    }
    app.press(cx, &["escape"]);
    app.press(cx, &["secondary-t"]);
    let tab = app.tab(cx);
    let workspace = app.workspace.clone();
    app.step(cx, |window, cx| {
        crate::multi_run::open(&workspace, &tab, connections.clone(), window, cx)
    });
    assert!(app.has(cx, ("multi-connection", 0usize)), "PostgreSQL");
    assert!(!app.has(cx, ("multi-connection", 1usize)), "Redis");
}

// The console (K90 part R3, D-171) ---------------------------------------------------

/// The Redis tests share the servers; a looping script holds a whole server
/// for its busy threshold (5 s): that test runs alone, the others together.
static SERVERS: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(super) fn shared() -> std::sync::RwLockReadGuard<'static, ()> {
    SERVERS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn alone() -> std::sync::RwLockWriteGuard<'static, ()> {
    SERVERS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

use crate::redis::console::{ConsoleTab, CopyAs, NO_KEYS_ON_PRODUCTION, NOT_OPEN, Outcome};

/// A console on database `db` of the first connection.
fn open_console(app: &Fixture, cx: &mut TestAppContext, db: u32) -> Entity<ConsoleTab> {
    let target = Target {
        connection: id_of(app, cx),
        database: Some(db.to_string()),
        schema: None,
    };
    app.step(cx, |window, cx| {
        app.workspace.update(cx, |workspace, cx| {
            workspace.open_redis_console(target, "", window, cx)
        })
    })
}

/// Runs `lines` in `tab`, as Run all does, and waits for the run's end.
fn run_lines(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<ConsoleTab>, lines: &[&str]) {
    start_lines(app, cx, tab, lines);
    wait_run(app, cx, tab, &format!("{lines:?}"));
}

/// Starts `lines` in `tab` without waiting.
fn start_lines(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<ConsoleTab>, lines: &[&str]) {
    let lines: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.run_lines(lines, window, cx))
    });
}

fn wait_run(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<ConsoleTab>, what: &str) {
    app.wait_until(cx, what, |_, cx| cx.update(|cx| !tab.read(cx).running()));
}

fn outcomes(cx: &mut TestAppContext, tab: &Entity<ConsoleTab>) -> Vec<(String, Outcome)> {
    cx.update(|cx| {
        (tab.read(cx).blocks.iter())
            .map(|block| (block.line.clone(), block.outcome.clone()))
            .collect()
    })
}

/// The rows of block `index`'s reply as text, each indented by its depth.
fn tree_of(cx: &mut TestAppContext, tab: &Entity<ConsoleTab>, index: usize) -> Vec<String> {
    cx.update(|cx| {
        (tab.read(cx).rows(index).into_iter())
            .map(|row| format!("{}{}{}", "  ".repeat(row.depth), row.prefix, row.text))
            .collect()
    })
}

/// Whether a command whose arguments hold `needle` was sent to `server`.
fn sent_with(server: &str, needle: &[u8]) -> bool {
    use crate::redis::record::{self, Sent};
    record::all().iter().any(|sent| match sent {
        Sent::Command(to, args)
        | Sent::Confirmed(to, args)
        | Sent::Written(to, args)
        | Sent::Lock(to, args) => {
            to == server
                && args
                    .iter()
                    .any(|arg| arg.windows(needle.len()).any(|w| w == needle))
        }
        Sent::Admin(..) | Sent::Said(_) => false,
    })
}

pub(super) fn server_of(target: &RedisTarget) -> &'static str {
    match target.name {
        "kerno-redis" => "Valkey",
        _ => "Redis",
    }
}

/// The plan's R3: a console opens from the database's menu, the toolbar,
/// the palette and Cmd+T on a Redis connection, each on its own connection
/// to that database; a SQL connection's toolbar and palette have none. Seen
/// failing: `new_editor_on` still refusing a Redis connection (Cmd+T opened
/// nothing).
#[gpui_kit::test]
fn a_console_opens_from_each_entry_point(cx: &mut TestAppContext) {
    use crate::workspace::toolbar::{Item, hidden_for};
    let _servers = shared();
    let palette = |redis: bool| -> Vec<&'static str> {
        crate::workspace::palette_groups_for("", &[], redis)
            .into_iter()
            .flat_map(|(_, commands)| commands)
            .map(|command| command.id)
            .collect()
    };
    assert!(palette(true).contains(&"new_redis_console"));
    assert!(!palette(false).contains(&"new_redis_console"));
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let consoles = |cx: &mut TestAppContext| {
            cx.update(|cx| app.workspace.read(cx).redis_console_tabs().len())
        };
        // The database's menu.
        on_navigator(&app, cx, |navigator, id, _, cx| {
            navigator.redis_new_console(id, 2, cx)
        });
        assert_eq!(consoles(cx), 1, "{name}");
        let first = cx.update(|cx| app.workspace.read(cx).redis_console_tabs()[0].clone());
        assert_eq!(cx.update(|cx| first.read(cx).database()), 2, "{name}");
        // The toolbar.
        app.click(cx, ("connection", 0usize));
        let facts = cx.update(|cx| app.workspace.read(cx).toolbar_facts(cx));
        assert!(!hidden_for(Item::NewConsole, facts), "{name}");
        app.click(cx, Item::NewConsole.element_id());
        assert_eq!(consoles(cx), 2, "{name}");
        // Cmd+T on a Redis connection: a console, no query tab.
        app.click(cx, ("connection", 0usize));
        app.press(cx, &["secondary-t"]);
        assert_eq!(consoles(cx), 3, "{name}");
        assert!(
            cx.update(|cx| app.workspace.read(cx).active_query_tab().is_none()),
            "{name}"
        );
        // The palette's command.
        app.step(cx, |window, cx| {
            window.dispatch_action(Box::new(crate::actions::NewConsole), cx)
        });
        assert_eq!(consoles(cx), 4, "{name}");
        let status = app.status_bar(cx);
        let server = match name {
            "kerno-redis" => "Valkey 9.2.1",
            _ => "Redis 8.12.0",
        };
        for said in ["db0", server, "read-only"] {
            assert!(status.contains(&said.to_string()), "{name}: {status:?}");
        }
        // Each runs on the database it names.
        run_lines(&app, cx, &first, &["CLIENT INFO"]);
        let info = match &outcomes(cx, &first)[0].1 {
            Outcome::Reply(reply) => reply.text().unwrap_or_default().to_string(),
            other => panic!("{name}: {other:?}"),
        };
        assert!(info.contains(" db=2 "), "{name}: {info}");
    }
    if testing::available(Engine::Postgres) {
        let app = connected(cx, Engine::Postgres);
        app.click(cx, ("connection", 0usize));
        let facts = cx.update(|cx| app.workspace.read(cx).toolbar_facts(cx));
        assert!(hidden_for(Item::NewConsole, facts));
        assert!(!app.has(cx, Item::NewConsole.element_id()));
    }
}

/// The plan's R3: replies as trees with their types and counts, on both
/// servers: `HGETALL` a map, `ZRANGE … WITHSCORES` doubles with `inf` and
/// `-inf`, `XINFO STREAM` nested, the odd key read by its quoted bytes (a
/// binary name round-trips through redis-cli's quoting). A node copies as
/// text, JSON and redis-cli arguments. Seen failing: a map's key left out of
/// its row (`→` missing).
#[gpui_kit::test]
fn a_command_runs_and_its_reply_is_a_tree(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, 0);
        run_lines(
            &app,
            cx,
            &tab,
            &[
                "HGETALL kerno:hash:user",
                "ZRANGE kerno:zset:leaderboard 0 -1 WITHSCORES",
                "XINFO STREAM kerno:stream:orders",
                "GET \"kerno:odd name with spaces\\nand a newline \\xff\\xfe\"",
            ],
        );
        let done = outcomes(cx, &tab);
        assert_eq!(done.len(), 4, "{name}: {done:?}");
        for (line, outcome) in &done {
            assert!(
                matches!(outcome, Outcome::Reply(_)),
                "{name}: {line}: {outcome:?}"
            );
        }
        let hash = tree_of(cx, &tab, 0);
        assert_eq!(hash[0], "(map) 4 entries", "{name}: {hash:?}");
        assert!(
            hash.contains(&"  \"name\" → \"Ada\"".to_string()),
            "{name}: {hash:?}"
        );
        let zset = tree_of(cx, &tab, 1).join("\n");
        for said in ["(double) -inf", "(double) inf", "\"ana\"", "(double) 812"] {
            assert!(zset.contains(said), "{name}: {zset}");
        }
        let stream = tree_of(cx, &tab, 2).join("\n");
        assert!(
            stream.contains("\"length\" → (integer) 10000"),
            "{name}: {stream}"
        );
        assert!(
            stream.contains("\"first-entry\" → (array) 2 items"),
            "{name}: {stream}"
        );
        assert_eq!(
            tree_of(cx, &tab, 3),
            ["\"a key whose name is not UTF-8\""],
            "{name}"
        );
        // A list, a set (RESP3's set kind), a verbatim text one line a
        // row, a large reply paged, and on Redis 8 a JSON document.
        let mut more = vec![
            "LRANGE kerno:list:recent 0 -1",
            "SMEMBERS kerno:set:tags",
            "INFO server",
            "LRANGE big:list 0 9999",
        ];
        if name == "kerno-redis8" {
            more.push("JSON.GET kerno:json:user");
        }
        run_lines(&app, cx, &tab, &more);
        let list = tree_of(cx, &tab, 4);
        assert_eq!(list[0], "(array) 5 items", "{name}: {list:?}");
        assert_eq!(list[1], "  1) \"one\"", "{name}");
        let set = tree_of(cx, &tab, 5);
        assert_eq!(set[0], "(set) 3 members", "{name}: {set:?}");
        let info = tree_of(cx, &tab, 6);
        assert!(info[0].starts_with("(verbatim txt) "), "{name}: {info:?}");
        assert!(
            info.iter()
                .any(|row| row.trim_start().ends_with("tcp_port:6379")),
            "{name}: {info:?}"
        );
        let big = cx.update(|cx| tab.read(cx).rows(7));
        assert_eq!(big[0].text, "(array) 10,000 items", "{name}");
        assert_eq!(big.len(), 1 + 100 + 1, "{name}");
        assert_eq!(big.last().unwrap().more, Some(9_900), "{name}");
        if name == "kerno-redis8" {
            let json = tree_of(cx, &tab, 8);
            assert!(
                json[0].starts_with('"') && json[0].contains("Ada"),
                "{name}: {json:?}"
            );
        }
        // Copied three ways.
        let copied = |cx: &mut TestAppContext, how| {
            cx.update(|cx| tab.read(cx).copy_text(0, &[], how).unwrap())
        };
        let json: serde_json::Value = serde_json::from_str(&copied(cx, CopyAs::Json)).unwrap();
        assert_eq!(json["name"], "Ada", "{name}");
        let args = cli_split(&copied(cx, CopyAs::Cli)).unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair == [b"name".to_vec(), b"Ada".to_vec()]),
            "{name}"
        );
        assert!(
            copied(cx, CopyAs::Text).contains("\"email\" → \"ada@example.com\""),
            "{name}"
        );
        // A timing per block, and Clear.
        assert!(cx.update(|cx| tab.read(cx).blocks.iter().all(|b| b.elapsed.is_some())));
        app.step(cx, |_, cx| tab.update(cx, |tab, cx| tab.clear(cx)));
        assert!(outcomes(cx, &tab).is_empty(), "{name}");
    }
}

/// The plan's R3 and D-167: on a read-only session, opened as `kerno`
/// (whose server would take any write), a write is refused in the
/// classifier's words, with what this version does not do, and nothing is
/// sent (the recorder; the key does not exist after). `AUTH`, `RESET`,
/// `SELECT`, `CLIENT REPLY OFF`, `MONITOR`, `SUBSCRIBE` and `BLPOP` (a pop
/// is a write) are refused too, the run going on with "continue on error";
/// without it the run stops at the first. A closed connection says how to
/// open it. Seen failing: the door's gate letting every command through
/// (`SET` sent, the driver's own refusal said instead).
#[gpui_kit::test]
fn a_write_is_refused_in_words_and_never_sent(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let key: &'static [u8] = b"kerno_test:console:refused";
        let _scratch = Scratch {
            target: &target,
            names: vec![key],
        };
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        run_lines(
            &app,
            cx,
            &tab,
            &["SET kerno_test:console:refused 1", "DBSIZE"],
        );
        let done = outcomes(cx, &tab);
        assert_eq!(done.len(), 1, "{name}: stopped at the first: {done:?}");
        match &done[0].1 {
            Outcome::Refused(why) => {
                assert!(
                    why.starts_with("Not sent: SET can change keys"),
                    "{name}: {why}"
                );
                assert!(why.ends_with(READ_ONLY), "{name}: {why}");
            }
            other => panic!("{name}: {other:?}"),
        }
        assert!(
            !sent_with(server_of(&target), b"kerno_test:console:refused"),
            "{name}"
        );
        let exists = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"EXISTS", key]]);
        assert_eq!(exists, [RespValue::Int(0)], "{name}");
        app.step(cx, |_, cx| {
            tab.update(cx, |tab, _| tab.continue_on_error = true)
        });
        let refused = [
            "AUTH kerno kerno_test_pw",
            "RESET",
            "SELECT 1",
            "CLIENT REPLY OFF",
            "MONITOR",
            "SUBSCRIBE kerno_test:channel",
            "BLPOP kerno_test:console:list 0",
        ];
        let mut lines = refused.to_vec();
        lines.push("DBSIZE");
        run_lines(&app, cx, &tab, &lines);
        let done = outcomes(cx, &tab);
        for (line, outcome) in &done[1..=refused.len()] {
            assert!(
                matches!(outcome, Outcome::Refused(why) if why.starts_with("Not sent: ")),
                "{name}: {line}: {outcome:?}"
            );
        }
        assert!(
            matches!(done.last().unwrap().1, Outcome::Reply(RespValue::Int(_))),
            "{name}"
        );
        // Refused everywhere, AUTH says nothing of this version; BLPOP (a
        // write) does.
        let said = |at: usize| match &done[at].1 {
            Outcome::Refused(why) => why.clone(),
            other => panic!("{other:?}"),
        };
        assert!(!said(1).ends_with(READ_ONLY), "{name}: {}", said(1));
        assert!(said(refused.len()).ends_with(READ_ONLY), "{name}");
        // The password of the AUTH line is not shown.
        assert!(
            done[1].0.contains("***") && !done[1].0.contains("kerno_test_pw"),
            "{name}: {}",
            done[1].0
        );
        // A closed connection: said, with the way back.
        let id = id_of(&app, cx);
        app.step(cx, |_, cx| {
            app.connections
                .update(cx, |connections, cx| connections.disconnect(&id, cx))
        });
        run_lines(&app, cx, &tab, &["DBSIZE"]);
        assert!(
            matches!(&outcomes(cx, &tab).last().unwrap().1,
                Outcome::Failed { message, .. } if message == NOT_OPEN),
            "{name}"
        );
    }
}

/// The plan's rule: `EVAL_RO` asks first through the confirmation, and runs
/// once confirmed (the server refuses writes inside it); `KEYS` asks (a no
/// sends nothing), and on a connection whose environment asks twice
/// (production) it is refused before any dialog and never sent. Seen
/// failing: `KEYS` asked on production too (the dialog opened).
#[gpui_kit::test]
fn eval_ro_asks_and_keys_is_refused_on_production(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, 0);
        start_lines(&app, cx, &tab, &["EVAL_RO \"return 41 + 1\" 0"]);
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            outcomes(cx, &tab)[0].1,
            Outcome::Reply(RespValue::Int(42)),
            "{name}"
        );
        start_lines(&app, cx, &tab, &["KEYS kerno:seed*"]);
        assert!(app.has(cx, "sql-confirm"), "{name}: KEYS asks");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        let rows = tree_of(cx, &tab, 1);
        assert!(
            rows.contains(&"  1) \"kerno:seed_done\"".to_string()),
            "{name}: {rows:?}"
        );
        // Declined: not sent.
        start_lines(&app, cx, &tab, &["KEYS kerno_test:declined*"]);
        app.click(cx, "sql-cancel");
        wait_run(&app, cx, &tab, name);
        assert_eq!(outcomes(cx, &tab)[2].1, Outcome::Declined, "{name}");
        assert!(
            !sent_with(server_of(&target), b"kerno_test:declined"),
            "{name}"
        );

        // Production: refused, no dialog, nothing sent.
        let production = ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..redis_config(&target, "kerno")
        };
        let app = connected_redis(cx, production, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, 0);
        start_lines(&app, cx, &tab, &["KEYS kerno_test:production*"]);
        // Production asks before every run (its rules), then refuses KEYS
        // without a second ask.
        assert!(app.has(cx, "sql-confirm"), "{name}: the environment's ask");
        app.click(cx, "sql-confirm");
        assert!(!app.has(cx, "sql-confirm"), "{name}: no ask for KEYS");
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            outcomes(cx, &tab)[0].1,
            Outcome::Refused(format!("Not sent: {NO_KEYS_ON_PRODUCTION}")),
            "{name}"
        );
        assert!(
            !sent_with(server_of(&target), b"kerno_test:production"),
            "{name}"
        );
    }
}

/// The plan's R3: the key tree keeps working while the console blocks;
/// Stop (Cmd+.) on `XREAD BLOCK 0` releases it (`CLIENT UNBLOCK`) as
/// `kerno`, and as `kerno_readonly` (refused `CLIENT UNBLOCK`) closes the
/// console's connection, said so, the next line opening a new one; the run
/// stops there. The Stop button shows while the command runs. (`BLPOP` pops:
/// refused on a read-only session, its Stop is R4's.) Seen failing: Cmd+.
/// not routed to the console (the read never ended).
#[gpui_kit::test]
fn a_blocking_read_is_stopped(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        for (user, password, said) in [
            (
                "kerno",
                testing::DB_PASSWORD,
                "The blocked command was released before it returned anything",
            ),
            (
                REDIS_READONLY_USER,
                REDIS_READONLY_PASSWORD,
                "Kerno closed the console's connection instead",
            ),
        ] {
            let name = format!("{} as {user}", target.name);
            let app = connected_redis(cx, redis_config(&target, user), password);
            let key = open_key(&app, cx, 0, b"kerno:hash:user");
            let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
            start_lines(
                &app,
                cx,
                &tab,
                &["XREAD BLOCK 0 STREAMS kerno_test:console:never $", "PING"],
            );
            app.wait_until(cx, "the read blocks", |_, cx| {
                cx.update(|cx| tab.read(cx).command_in_flight())
            });
            assert!(app.has(cx, "console-stop"), "{name}: Stop shown");
            // The tree's own connection still answers.
            app.step(cx, |window, cx| {
                key.update(cx, |key, cx| key.refresh(window, cx))
            });
            wait_key(&app, cx, &key, &name);
            assert!(matches!(body(cx, &key), Body::Pairs(_)), "{name}");
            // Cmd+. on the console, the active tab.
            app.press(cx, &["secondary-."]);
            wait_run(&app, cx, &tab, &name);
            let blocks = cx.update(|cx| tab.read(cx).blocks.clone());
            assert_eq!(blocks.len(), 1, "{name}: the run stopped: {blocks:?}");
            assert!(
                matches!(blocks[0].outcome, Outcome::Stopped(_)),
                "{name}: {blocks:?}"
            );
            app.wait_until(cx, "the Stop's answer", |_, cx| {
                cx.update(|cx| tab.read(cx).blocks[0].stop.is_some())
            });
            let stop = cx.update(|cx| tab.read(cx).blocks[0].stop_text().unwrap());
            assert!(stop.contains(said), "{name}: {stop}");
            run_lines(&app, cx, &tab, &["PING"]);
            assert_eq!(
                outcomes(cx, &tab)[1].1,
                Outcome::Reply(RespValue::Simple("PONG".into())),
                "{name}"
            );
        }
    }
}

/// Sends `SCRIPT KILL` (a console's Stop) when dropped, so that a failed
/// test never leaves a looping script holding the server (it happened once,
/// M13).
struct KillScript<'a>(&'a RedisTarget);

impl Drop for KillScript<'_> {
    fn drop(&mut self) {
        use kerno_core::Driver as _;
        let params = self.0.params.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    if let Ok(session) = kerno_redis::RedisDriver.connect(&params).await {
                        if let Some(kv) = session.key_value() {
                            let kill = vec![b"SCRIPT".to_vec(), b"KILL".to_vec()];
                            let _ = kv.run(0, &kill, true).await;
                        }
                        session.close().await;
                    }
                })
        })
        .join();
    }
}

/// The plan's R3: a looping `EVAL_RO` (confirmed) is stopped by `SCRIPT
/// KILL` at the server's busy threshold, said so; the console is usable
/// after. Runs alone: the script holds the whole server. Seen failing: the
/// console's Stop asking nothing of the server (the script ran on).
#[gpui_kit::test]
fn a_busy_script_is_stopped_at_the_threshold(cx: &mut TestAppContext) {
    let _servers = alone();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        let _kill = KillScript(&target);
        start_lines(&app, cx, &tab, &["EVAL_RO \"while true do end\" 0"]);
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the script runs", |_, cx| {
            cx.update(|cx| tab.read(cx).command_in_flight())
        });
        let started = std::time::Instant::now();
        app.step(cx, |_, cx| tab.update(cx, |tab, cx| tab.stop(cx)));
        wait_run(&app, cx, &tab, name);
        app.wait_until(cx, "the Stop's answer", |_, cx| {
            cx.update(|cx| tab.read(cx).blocks[0].stop.is_some())
        });
        let blocks = cx.update(|cx| tab.read(cx).blocks.clone());
        let stop = blocks[0].stop_text().unwrap_or_default();
        assert!(
            stop.contains("The server stopped the script"),
            "{name}: {stop}"
        );
        assert!(started.elapsed() < Duration::from_secs(10), "{name}");
        assert!(
            matches!(&blocks[0].outcome, Outcome::Failed { message, .. } if message.contains("Script killed")),
            "{name}: {:?}",
            blocks[0].outcome
        );
        run_lines(&app, cx, &tab, &["PING"]);
        assert!(
            matches!(outcomes(cx, &tab)[1].1, Outcome::Reply(_)),
            "{name}"
        );
    }
}

/// The plan's R3: the history keeps each line run, per connection, with
/// its status and duration, searchable; a line holding a password is kept
/// masked, its error left out, and the tab's stored text is masked too.
/// Seen failing: `mask_line` returning the line as typed (`hunter2` in the
/// history); the review's (D-179) lines with a no-break space or a vertical
/// tab, which the split takes for one word and the server for no command,
/// with `odd_space_secret` false (`hunter2` in the history).
#[gpui_kit::test]
fn the_history_keeps_a_line_and_never_a_password(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        app.step(cx, |_, cx| {
            tab.update(cx, |tab, _| tab.continue_on_error = true)
        });
        run_lines(
            &app,
            cx,
            &tab,
            &[
                "DBSIZE",
                "CONFIG SET requirepass hunter2",
                "ACL SETUSER kerno_test_user on >hunter2",
                // Pasted with a no-break space, typed with a vertical tab
                // (the review, D-179): one word to the console's split, and
                // refused as no command, yet the user's password.
                "AUTH\u{a0}kerno\u{a0}hunter2",
                "AUTH\u{b}kerno hunter2",
                // A password typed without its `>` (refused here: read-only).
                "ACL SETUSER kerno_test_user on hunter2",
                // A second password glued by a no-break space to the value
                // of the first (the coordinator's review of D-179).
                "CONFIG SET requirepass a\u{a0}masterauth hunter2",
            ],
        );
        let id = id_of(&app, cx);
        let storage = app.storage.clone();
        app.wait_until(cx, "the history", |_, _| {
            storage.history(Some(&id), "", 50).unwrap().len() >= 7
        });
        // The server does not read such a line as AUTH either: an unknown
        // command (asked past Kerno, on a connection of the test's own,
        // never with a real password).
        let mut raw = Raw::open(&target, "kerno_test_odd_space");
        let odd = raw.send(&["AUTH\u{a0}kerno\u{a0}nope".as_bytes()]);
        assert!(
            odd.as_ref()
                .is_some_and(|reply| reply[0].contains("unknown command")),
            "{name}: {odd:?}"
        );
        let history = storage.history(Some(&id), "", 50).unwrap();
        let dbsize = (history.iter())
            .find(|entry| entry.sql == "DBSIZE")
            .expect("DBSIZE");
        assert_eq!(
            dbsize.status,
            kerno_core::storage::HistoryStatus::Ok,
            "{name}"
        );
        assert_eq!(dbsize.database.as_deref(), Some("3"), "{name}");
        for entry in &history {
            assert!(!entry.sql.contains("hunter2"), "{name}: {entry:?}");
            assert!(
                !entry
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("hunter2"),
                "{name}: {entry:?}"
            );
        }
        // Masked, and its message (which may quote the line) left out.
        assert!(
            (history.iter())
                .any(|entry| entry.sql == "CONFIG SET requirepass \"***\"" && entry.error.is_none()),
            "{name}: {history:?}"
        );
        assert_eq!(
            storage.history(Some(&id), "requirepass", 50).unwrap().len(),
            1,
            "{name}"
        );
        // The text kept for the next launch.
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| {
                tab.append_line("AUTH kerno hunter2", window, cx)
            })
        });
        let kept = cx.update(|cx| tab.read(cx).stored_text(cx));
        assert!(
            kept.ends_with("AUTH \"***\" \"***\"") && !kept.contains("hunter2"),
            "{name}: {kept}"
        );
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| {
                tab.append_line("AUTH\u{a0}kerno\u{a0}hunter2", window, cx)
            })
        });
        let kept = cx.update(|cx| tab.read(cx).stored_text(cx));
        assert!(!kept.contains("hunter2"), "{name}: {kept}");
    }
}

/// The plan's R3: a console comes back after a restart with its text and
/// its database; the database picker moved it there by a new connection,
/// never `SELECT`. Seen failing: `RedisConsole` left out of the snapshot (no
/// tab after the restart).
#[gpui_kit::test]
fn a_console_comes_back_after_a_restart(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, 0);
        app.step(cx, |_, cx| {
            tab.update(cx, |tab, cx| tab.set_database(2, cx))
        });
        run_lines(&app, cx, &tab, &["CLIENT INFO"]);
        let info = match &outcomes(cx, &tab)[0].1 {
            Outcome::Reply(reply) => reply.text().unwrap_or_default().to_string(),
            other => panic!("{name}: {other:?}"),
        };
        assert!(info.contains(" db=2 "), "{name}: {info}");
        assert!(!sent_with(server_of(&target), b"SELECT"), "{name}");
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.append_line("DBSIZE", window, cx))
        });
        // Stored after the save's delay (the test clock moves it).
        let storage = app.storage.clone();
        let stored_console = |tabs: &[TabSnapshot]| {
            tabs.iter().any(
                |tab| matches!(tab, TabSnapshot::RedisConsole { text, .. } if text == "DBSIZE"),
            )
        };
        app.wait_until(cx, "the stored tabs", |_, cx| {
            cx.executor().advance_clock(Duration::from_millis(500));
            stored_console(&storage.tabs::<TabSnapshot>().unwrap())
        });
        let stored: Vec<TabSnapshot> = storage.tabs().unwrap();
        assert!(
            matches!(&stored[..], [TabSnapshot::RedisConsole { target, .. }] if target.database.as_deref() == Some("2")),
            "{name}: {stored:?}"
        );
        let restarted = open(cx, app.storage.clone());
        assert_eq!(
            restarted.titles(cx),
            [format!("Console — {name} · db2")],
            "{name}"
        );
        let tab = cx.update(|cx| restarted.workspace.read(cx).redis_console_tabs()[0].clone());
        assert_eq!(cx.update(|cx| tab.read(cx).text(cx)), "DBSIZE", "{name}");
    }
}

/// The plan's R3: completion of command names (with their arguments and
/// summary from `COMMAND DOCS`), of a container's subcommands, and of key
/// names the tree has read, at a key's place only; the command word of each
/// line highlighted; the hint under the editor. Seen failing: the key names
/// offered at every place (a `SET` value completing as a key).
#[gpui_kit::test]
fn the_console_completes_names_subcommands_and_keys(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        wait_scan(&app, cx, 0, name);
        let tab = open_console(&app, cx, 0);
        let complete = |cx: &mut TestAppContext, before: &str| {
            cx.update(|cx| tab.read(cx).completions_for(before, cx).1)
        };
        app.wait_until(cx, "the documentation", |_, cx| {
            complete(cx, "HGETA").iter().any(|(label, detail, _)| {
                label == "HGETALL" && detail.contains("key") && detail.contains("hash")
            })
        });
        let subs = complete(cx, "CLIENT L");
        assert!(
            subs.iter().any(|(label, ..)| label == "LIST"),
            "{name}: {subs:?}"
        );
        // A key the tree has read (its first page), by its first letters.
        let seen = with_tree(&app, cx, |tree| {
            let mut names: Vec<Vec<u8>> = tree
                .database(0)
                .unwrap()
                .names()
                .map(<[u8]>::to_vec)
                .collect();
            names.sort();
            names
                .into_iter()
                .find(|name| name.starts_with(b"user:"))
                .expect("a user key read")
        });
        let seen = String::from_utf8(seen).unwrap();
        let keys = complete(cx, &format!("GET {}", &seen[..seen.len() - 1]));
        assert!(
            keys.iter().any(|(label, ..)| *label == seen),
            "{name}: {seen}: {keys:?}"
        );
        assert!(
            complete(cx, &format!("SET {seen} {}", &seen[..seen.len() - 1])).is_empty(),
            "{name}"
        );
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| {
                tab.append_line("HGETALL k\n  GET x", window, cx)
            })
        });
        assert_eq!(
            cx.update(|cx| tab.read(cx).marked_words(cx)),
            [0..7, 12..15],
            "{name}"
        );
        let hint = cx.update(|cx| tab.read(cx).hint(cx)).unwrap_or_default();
        assert!(hint.starts_with("HGETALL key — "), "{name}: {hint}");
    }
}

/// The plan's R3: a console's own connection is closed with its tab
/// (Cmd+W), also while a read blocks on it, and when its database picker
/// moves it: the server no longer lists that client. Seen failing:
/// `ConsoleTab::close` keeping its door (the client still listed).
#[gpui_kit::test]
fn the_console_s_connection_is_closed_with_its_tab(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let listed = |id: i64| {
            let id = id.to_string();
            let reply = on_redis(
                &target,
                0,
                vec![vec![b"CLIENT", b"LIST", b"ID", id.as_bytes()]],
            );
            !reply[0].text().unwrap_or_default().trim().is_empty()
        };
        let client_id = |app: &Fixture, cx: &mut TestAppContext, tab: &Entity<ConsoleTab>| {
            run_lines(app, cx, tab, &["CLIENT ID"]);
            match outcomes(cx, tab).last().map(|(_, outcome)| outcome.clone()) {
                Some(Outcome::Reply(RespValue::Int(id))) => id,
                other => panic!("{name}: {other:?}"),
            }
        };
        let wait_gone = |app: &Fixture, cx: &mut TestAppContext, id: i64, what: &str| {
            app.wait_until(cx, what, |_, _| {
                std::thread::sleep(Duration::from_millis(100));
                !listed(id)
            });
        };
        for blocking in [false, true] {
            let what = format!("{name}, blocking {blocking}");
            let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
            let id = client_id(&app, cx, &tab);
            assert!(listed(id), "{what}");
            if blocking {
                start_lines(
                    &app,
                    cx,
                    &tab,
                    &["XREAD BLOCK 0 STREAMS kerno_test:console:never $"],
                );
                app.wait_until(cx, "the read blocks", |_, cx| {
                    cx.update(|cx| tab.read(cx).command_in_flight())
                });
            }
            app.press(cx, &["secondary-w"]);
            assert_eq!(
                cx.update(|cx| app.workspace.read(cx).redis_console_tabs().len()),
                0,
                "{what}"
            );
            wait_gone(&app, cx, id, &what);
        }
        // The picker: a new connection there, the old one closed.
        let tab = open_console(&app, cx, 0);
        let id = client_id(&app, cx, &tab);
        app.step(cx, |_, cx| {
            tab.update(cx, |tab, cx| tab.set_database(2, cx))
        });
        let moved = client_id(&app, cx, &tab);
        assert_ne!(moved, id, "{name}");
        wait_gone(&app, cx, id, name);
    }
}

/// The plan's R3: Cmd+Enter runs the cursor's line, or the lines of the
/// selection; Cmd+Shift+Enter runs them all, from the focused editor. Seen
/// failing: the console's arm left out of `run_statement` (nothing ran).
#[gpui_kit::test]
fn the_keyboard_runs_a_line_the_selection_and_all(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        app.step(cx, |window, cx| {
            let editor = tab.read(cx).editor().clone();
            editor.update(cx, |editor, cx| {
                editor.set_value("PING\nDBSIZE", window, cx)
            });
            let focus = editor.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        });
        let lines = |cx: &mut TestAppContext| -> Vec<String> {
            outcomes(cx, &tab)
                .into_iter()
                .map(|(line, _)| line)
                .collect()
        };
        app.press(cx, &["secondary-enter"]);
        wait_run(&app, cx, &tab, name);
        assert_eq!(lines(cx), ["PING"], "{name}: the cursor's line");
        app.press(cx, &["secondary-a", "secondary-enter"]);
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            lines(cx),
            ["PING", "PING", "DBSIZE"],
            "{name}: the selection"
        );
        app.press(cx, &["secondary-shift-enter"]);
        wait_run(&app, cx, &tab, name);
        assert_eq!(lines(cx).len(), 5, "{name}: all");
    }
}

// Writes (K90 part R4, D-173) ----------------------------------------------------------

/// Every write `Written` to `server` whose arguments hold `needle`.
fn written_with(server: &str, needle: &[u8]) -> Vec<Vec<Vec<u8>>> {
    use crate::redis::record::{self, Sent};
    record::all()
        .into_iter()
        .filter_map(|sent| match sent {
            Sent::Written(to, args)
                if to == server
                    && args
                        .iter()
                        .any(|arg| arg.windows(needle.len()).any(|w| w == needle)) =>
            {
                Some(args)
            }
            _ => None,
        })
        .collect()
}

/// Whether `key` of the scratch database exists, asked past the app.
pub(super) fn exists(target: &RedisTarget, key: &[u8]) -> bool {
    on_redis(target, REDIS_SCRATCH_DB, vec![vec![b"EXISTS", key]]) == [RespValue::Int(1)]
}

/// The plan's R4: on a read-write connection a line that writes asks
/// first, with the line as it will be sent (read back as the same bytes),
/// what the server says the command does, and nothing is sent before the
/// yes; a no sends nothing; `RENAME` over a key that exists says it
/// replaces it; production asks twice, nothing sent after the first click;
/// `kerno_readonly` gets the server's `NOPERM` in plain words; `KEYS` on a
/// read-write production connection is refused before any write ask; a
/// connection made read-only while the ask is open sends nothing at the
/// yes. Seen failing: the door's read-write gate letting a `Write` run (no
/// dialog: "asked"), and the confirmation not told it writes (production
/// not said, one click).
#[gpui_kit::test]
fn a_console_write_asks_then_sends_what_it_showed(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let (a, b, binary): (&'static [u8], &'static [u8], &'static [u8]) = (
            b"kerno_test:console:write:a",
            b"kerno_test:console:write:b",
            b"kerno_test:console:write:\xff bin",
        );
        let _scratch = Scratch {
            target: &target,
            names: vec![a, b, binary],
        };
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        start_lines(&app, cx, &tab, &["SET kerno_test:console:write:a hello"]);
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        assert!(
            paints(&app, cx, "SET kerno_test:console:write:a hello"),
            "{name}: the line shown"
        );
        assert!(!exists(&target, a), "{name}: nothing before the yes");
        assert!(written_with(server, a).is_empty(), "{name}");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            outcomes(cx, &tab)[0].1,
            Outcome::Reply(RespValue::Okay),
            "{name}"
        );
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", a]]);
        assert_eq!(got, [RespValue::Bulk(b"hello".to_vec())], "{name}");
        assert_eq!(
            written_with(server, a),
            [cli_split("SET kerno_test:console:write:a hello").unwrap()],
            "{name}: sent as shown"
        );
        // A binary key and value: shown quoted, sent as their bytes.
        let line = "SET \"kerno_test:console:write:\\xff bin\" \"\\x00\\xfe\"";
        start_lines(&app, cx, &tab, &[line]);
        assert!(paints(&app, cx, line), "{name}: {line}");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", binary]]);
        assert_eq!(got, [RespValue::Bulk(b"\x00\xfe".to_vec())], "{name}");
        // A no: nothing sent, the run ends.
        start_lines(&app, cx, &tab, &["DEL kerno_test:console:write:a", "PING"]);
        app.click(cx, "sql-cancel");
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            outcomes(cx, &tab).last().unwrap().1,
            Outcome::Declined,
            "{name}"
        );
        assert!(exists(&target, a), "{name}: declined, still there");
        // RENAME over a key that exists says so.
        on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"SET", b, b"taken"]]);
        start_lines(
            &app,
            cx,
            &tab,
            &["RENAME kerno_test:console:write:a kerno_test:console:write:b"],
        );
        app.wait_until(cx, "the ask", |app, cx| app.has(cx, "sql-confirm"));
        assert!(
            paints(&app, cx, "RENAME replaces it"),
            "{name}: the taken name said"
        );
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", b]]);
        assert_eq!(got, [RespValue::Bulk(b"hello".to_vec())], "{name}");
        // Made read-only while the ask is open: the yes sends nothing.
        start_lines(&app, cx, &tab, &["SET kerno_test:console:write:b stale"]);
        assert!(app.has(cx, "sql-confirm"), "{name}");
        let id = id_of(&app, cx);
        app.step(cx, |_, cx| {
            app.connections.update(cx, |connections, cx| {
                connections.set_read_only(&id, true, cx)
            })
        });
        app.wait_until(cx, "the connection again", |app, cx| {
            matches!(app.status(cx, 0), Status::Connected { .. })
        });
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        assert!(
            matches!(&outcomes(cx, &tab).last().unwrap().1, Outcome::Refused(why) if why.contains("read-only")),
            "{name}: {:?}",
            outcomes(cx, &tab).last()
        );
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", b]]);
        assert_eq!(
            got,
            [RespValue::Bulk(b"hello".to_vec())],
            "{name}: not written"
        );
        assert!(written_with(server, b"stale").is_empty(), "{name}");

        // Production: its run's ask, then the write asked twice, nothing
        // sent before the last click.
        let production = ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..writable(redis_config(&target, "kerno"))
        };
        let app = connected_redis(cx, production, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        start_lines(
            &app,
            cx,
            &tab,
            &["SET kerno_test:console:write:a production"],
        );
        app.click(cx, "sql-confirm");
        assert!(app.has(cx, "sql-production"), "{name}: production said");
        app.click(cx, "sql-confirm");
        assert!(app.has(cx, "sql-confirm"), "{name}: asked a second time");
        assert!(!exists(&target, a), "{name}: nothing after the first click");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", a]]);
        assert_eq!(got, [RespValue::Bulk(b"production".to_vec())], "{name}");
        // KEYS on a read-write production connection: refused, no write ask.
        start_lines(&app, cx, &tab, &["KEYS kerno_test:*"]);
        app.click(cx, "sql-confirm");
        assert!(!app.has(cx, "sql-confirm"), "{name}: no ask for KEYS");
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            outcomes(cx, &tab).last().unwrap().1,
            Outcome::Refused(format!("Not sent: {NO_KEYS_ON_PRODUCTION}")),
            "{name}"
        );

        // A user the server allows no write: its NOPERM, in plain words.
        let config = writable(redis_config(&target, REDIS_READONLY_USER));
        let app = connected_redis(cx, config, REDIS_READONLY_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        start_lines(&app, cx, &tab, &["SET kerno_test:console:write:a nope"]);
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        match &outcomes(cx, &tab)[0].1 {
            Outcome::Failed { message, reading } => {
                assert!(
                    message.contains("NOPERM") || message.contains("permission"),
                    "{name}: {message}"
                );
                let reading = reading.clone().unwrap_or_default();
                assert!(reading.contains("permission"), "{name}: {reading}");
            }
            other => panic!("{name}: {other:?}"),
        }
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", a]]);
        assert_eq!(
            got,
            [RespValue::Bulk(b"production".to_vec())],
            "{name}: refused by the server"
        );
    }
}

/// The plan's R4: `MULTI` opens a transaction kept in the console (the
/// status bar says so), each line after it is queued and nothing is sent;
/// `EXEC` asks once with `MULTI`, the queued commands and `EXEC`, then
/// runs them in one round trip; `DISCARD` drops them; a key `WATCH`ed and
/// changed by another client makes `EXEC` run nothing; closing the tab with
/// an open transaction asks and discards. Seen failing: the lines after
/// `MULTI` not kept in the tab (the `SET` asked as a write and the run
/// never ended).
#[gpui_kit::test]
fn multi_and_exec_run_in_the_console(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let (key, watched): (&'static [u8], &'static [u8]) =
            (b"kerno_test:console:multi", b"kerno_test:console:watched");
        let _scratch = Scratch {
            target: &target,
            names: vec![key, watched],
        };
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        run_lines(
            &app,
            cx,
            &tab,
            &[
                "MULTI",
                "SET kerno_test:console:multi 1",
                "INCR kerno_test:console:multi",
                "GET kerno_test:console:multi",
            ],
        );
        assert!(
            outcomes(cx, &tab)
                .iter()
                .all(|(_, outcome)| matches!(outcome, Outcome::Queued(_))),
            "{name}: {:?}",
            outcomes(cx, &tab)
        );
        assert_eq!(cx.update(|cx| tab.read(cx).queued()), Some(3), "{name}");
        assert!(!exists(&target, key), "{name}: nothing sent yet");
        assert!(written_with(server, key).is_empty(), "{name}");
        let status = cx.update(|cx| tab.read(cx).status(cx).transaction);
        assert_eq!(status, TxState::Open, "{name}");
        start_lines(&app, cx, &tab, &["EXEC"]);
        for line in [
            "MULTI",
            "SET kerno_test:console:multi 1",
            "INCR kerno_test:console:multi",
            "EXEC",
        ] {
            assert!(paints(&app, cx, line), "{name}: {line} shown");
        }
        assert!(!exists(&target, key), "{name}: nothing before the yes");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        let exec = outcomes(cx, &tab).last().unwrap().1.clone();
        assert_eq!(
            exec,
            Outcome::Reply(RespValue::Array(vec![
                RespValue::Okay,
                RespValue::Int(2),
                RespValue::Bulk(b"2".to_vec()),
            ])),
            "{name}"
        );
        assert_eq!(cx.update(|cx| tab.read(cx).queued()), None, "{name}");
        // DISCARD: nothing sent.
        run_lines(
            &app,
            cx,
            &tab,
            &["MULTI", "DEL kerno_test:console:multi", "DISCARD"],
        );
        assert_eq!(cx.update(|cx| tab.read(cx).queued()), None, "{name}");
        assert!(exists(&target, key), "{name}: discarded, not deleted");
        // WATCH, a change by another client: EXEC runs nothing (nil).
        run_lines(
            &app,
            cx,
            &tab,
            &[
                "WATCH kerno_test:console:watched",
                "MULTI",
                "SET kerno_test:console:multi 99",
            ],
        );
        on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"SET", watched, b"x"]]);
        start_lines(&app, cx, &tab, &["EXEC"]);
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        assert_eq!(
            outcomes(cx, &tab).last().unwrap().1,
            Outcome::Reply(RespValue::Nil),
            "{name}"
        );
        let got = on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"GET", key]]);
        assert_eq!(got, [RespValue::Bulk(b"2".to_vec())], "{name}: not run");
        // EXEC without MULTI: refused here, nothing sent.
        run_lines(&app, cx, &tab, &["EXEC"]);
        assert!(
            matches!(&outcomes(cx, &tab).last().unwrap().1, Outcome::Refused(why) if why.contains("without MULTI")),
            "{name}"
        );
        // Closing the tab with an open transaction asks, then discards.
        run_lines(&app, cx, &tab, &["MULTI", "DEL kerno_test:console:multi"]);
        app.press(cx, &["secondary-w"]);
        assert!(app.shows_label(cx, "Discard and close"), "{name}");
        app.click(cx, "ok");
        assert_eq!(
            cx.update(|cx| app.workspace.read(cx).redis_console_tabs().len()),
            0,
            "{name}"
        );
        assert!(exists(&target, key), "{name}: the queued DEL never sent");
    }
}

/// The plan's R4 (moved from R3): `BLPOP` pops, so it asks on a read-write
/// connection; once sent, Stop releases it (`CLIENT UNBLOCK`) and the
/// console is usable after. Seen failing: the driver not counting the pop
/// as blocking (Stop said it cannot stop it; the pop never ended).
#[gpui_kit::test]
fn a_blocking_pop_is_stopped(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        start_lines(&app, cx, &tab, &["BLPOP kerno_test:console:never 0"]);
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the pop blocks", |_, cx| {
            cx.update(|cx| tab.read(cx).command_in_flight())
        });
        app.step(cx, |_, cx| tab.update(cx, |tab, cx| tab.stop(cx)));
        wait_run(&app, cx, &tab, name);
        app.wait_until(cx, "the Stop's answer", |_, cx| {
            cx.update(|cx| tab.read(cx).blocks[0].stop.is_some())
        });
        let stop = cx.update(|cx| tab.read(cx).blocks[0].stop_text().unwrap());
        assert!(
            stop.contains("released before it returned anything"),
            "{name}: {stop}"
        );
        run_lines(&app, cx, &tab, &["PING"]);
        assert_eq!(
            outcomes(cx, &tab)[1].1,
            Outcome::Reply(RespValue::Simple("PONG".into())),
            "{name}"
        );
    }
}

// The key tab's edits (K90 part R4, D-173) ---------------------------------------------

use crate::redis::edit::{EditForm, Mode, NO_REMOVE_BY_INDEX};
use crate::redis::key_tab::Edit;

/// Starts `edit` in `tab`; its form, when it opens one.
fn start_edit(
    app: &Fixture,
    cx: &mut TestAppContext,
    tab: &Entity<KeyTab>,
    edit: Edit,
) -> Option<Entity<EditForm>> {
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.edit(edit, window, cx))
    })
}

/// Fills `form` (field, text), reviews it, and checks the confirmation
/// shows `line`, the exact command; nothing is sent yet.
pub(super) fn review(
    app: &Fixture,
    cx: &mut TestAppContext,
    form: Entity<EditForm>,
    fill: &[(usize, &str)],
    line: &str,
) {
    app.step(cx, |window, cx| {
        form.update(cx, |form, cx| {
            for (at, text) in fill {
                form.set_text(*at, text, window, cx);
            }
        })
    });
    app.click(cx, "redis-edit-review");
    assert!(app.has(cx, "sql-confirm"), "asked: {line}");
    assert!(paints(app, cx, line), "shown: {line}");
}

/// Says yes, and waits until `done` holds on the server and the tab read
/// itself again.
fn yes_until(
    app: &Fixture,
    cx: &mut TestAppContext,
    tab: &Entity<KeyTab>,
    what: &str,
    done: impl Fn() -> bool,
) {
    app.click(cx, "sql-confirm");
    app.wait_until(cx, what, |_, _| done());
    wait_key(app, cx, tab, what);
}

/// The row of the page whose first part is `first`.
fn row_of(cx: &mut TestAppContext, tab: &Entity<KeyTab>, first: &[u8]) -> usize {
    match body(cx, tab) {
        Body::Pairs(pairs) => pairs.iter().position(|(a, _)| a == first),
        Body::Items(items) => items.iter().position(|item| item == first),
        Body::Entries { entries, .. } => entries.iter().position(|(id, _)| id.as_bytes() == first),
        _ => None,
    }
    .unwrap_or_else(|| panic!("no row {}", first.escape_ascii()))
}

/// A command run past the app in the scratch database.
pub(super) fn on_scratch(target: &RedisTarget, words: &[&[u8]]) -> RespValue {
    on_redis(target, REDIS_SCRATCH_DB, vec![words.to_vec()]).remove(0)
}

/// The last write the door sent to `server` with `key`: what the
/// confirmation allowed.
fn last_written(server: &str, key: &[u8]) -> Vec<Vec<u8>> {
    written_with(server, key).pop().expect("a write")
}

/// The plan's R4, every type: each edit sends exactly the command its
/// confirmation shows (the recorder, against the line read back) and the
/// server holds the new value (the typed read). Strings keep their TTL
/// (`KEEPTTL`); a list is not offered removal by position, said why; the
/// TTL set in seconds and removed; a key renamed with `RENAMENX`, over a
/// taken name only after a second ask (`RENAME`); duplicated (`COPY`) and
/// deleted (`UNLINK`); on Redis 8 a JSON document replaced. Seen failing:
/// `set_string` without `KEEPTTL`, and the rename sent as `RENAME` at once
/// (each time the confirmation's line was not the one expected).
#[gpui_kit::test]
fn each_edit_of_each_type_sends_the_command_it_shows(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let keys: [&'static [u8]; 10] = [
            b"kerno_test:edit:string",
            b"kerno_test:edit:hash",
            b"kerno_test:edit:hash2",
            b"kerno_test:edit:list",
            b"kerno_test:edit:set",
            b"kerno_test:edit:set:copy",
            b"kerno_test:edit:zset",
            b"kerno_test:edit:stream",
            b"kerno_test:edit:json",
            b"kerno_test:edit:taken",
        ];
        let _scratch = Scratch {
            target: &target,
            names: keys.to_vec(),
        };
        on_scratch(&target, &[b"SET", keys[0], b"hello", b"EX", b"600"]);
        on_scratch(&target, &[b"HSET", keys[1], b"a", b"1", b"b", b"\xff"]);
        on_scratch(&target, &[b"RPUSH", keys[3], b"x", b"y", b"z"]);
        on_scratch(&target, &[b"SADD", keys[4], b"m1", b"m2"]);
        on_scratch(&target, &[b"ZADD", keys[6], b"1", b"p", b"2", b"q"]);
        on_scratch(&target, &[b"XADD", keys[7], b"1-0", b"f", b"v"]);
        on_scratch(&target, &[b"SET", keys[9], b"taken"]);
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);

        // A string, whole: its TTL kept.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[0]);
        let form = start_edit(&app, cx, &tab, Edit::Value).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "world")],
            "SET kerno_test:edit:string world KEEPTTL",
        );
        assert_eq!(
            on_scratch(&target, &[b"GET", keys[0]]),
            RespValue::Bulk(b"hello".to_vec()),
            "{name}: nothing before the yes"
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"GET", keys[0]]) == RespValue::Bulk(b"world".to_vec())
        });
        assert!(
            matches!(on_scratch(&target, &[b"PTTL", keys[0]]), RespValue::Int(ms) if ms > 0),
            "{name}: the TTL kept"
        );
        assert_eq!(
            last_written(server, keys[0]),
            cli_split("SET kerno_test:edit:string world KEEPTTL").unwrap(),
            "{name}"
        );
        // Its expiry: in seconds, then removed.
        let form = start_edit(&app, cx, &tab, Edit::Ttl).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(1, "100")],
            "EXPIRE kerno_test:edit:string 100",
        );
        yes_until(
            &app,
            cx,
            &tab,
            name,
            || matches!(on_scratch(&target, &[b"TTL", keys[0]]), RespValue::Int(s) if s > 90 && s <= 100),
        );
        let form = start_edit(&app, cx, &tab, Edit::Ttl).expect("a form");
        app.step(cx, |_, cx| {
            form.update(cx, |form, cx| form.choose(0, 2, cx))
        });
        review(&app, cx, form, &[], "PERSIST kerno_test:edit:string");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"TTL", keys[0]]) == RespValue::Int(-1)
        });

        // A hash: a field added, one changed, one removed.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[1]);
        let form = start_edit(&app, cx, &tab, Edit::Add).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "c"), (1, "3")],
            "HSETNX kerno_test:edit:hash c 3",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"HGET", keys[1], b"c"]) == RespValue::Bulk(b"3".to_vec())
        });
        let row = row_of(cx, &tab, b"a");
        let form = start_edit(&app, cx, &tab, Edit::Change(row)).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "10")],
            "HSET kerno_test:edit:hash a 10",
        );
        assert!(
            paints(&app, cx, "Kerno read “1” there"),
            "{name}: the value read"
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"HGET", keys[1], b"a"]) == RespValue::Bulk(b"10".to_vec())
        });
        let row = row_of(cx, &tab, b"b");
        assert!(start_edit(&app, cx, &tab, Edit::Remove(row)).is_none());
        assert!(paints(&app, cx, "HDEL kerno_test:edit:hash b"), "{name}");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"HEXISTS", keys[1], b"b"]) == RespValue::Int(0)
        });
        // Renamed: RENAMENX; over a taken name, asked again as RENAME.
        let form = start_edit(&app, cx, &tab, Edit::Rename).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "kerno_test:edit:hash2")],
            "RENAMENX kerno_test:edit:hash kerno_test:edit:hash2",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"EXISTS", keys[2]]) == RespValue::Int(1)
        });
        assert_eq!(
            cx.update(|cx| tab.read(cx).name().to_vec()),
            keys[2],
            "{name}"
        );
        let form = start_edit(&app, cx, &tab, Edit::Rename).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "kerno_test:edit:taken")],
            "RENAMENX kerno_test:edit:hash2 kerno_test:edit:taken",
        );
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the second ask", |app, cx| {
            app.has(cx, "sql-confirm") && paints(app, cx, "RENAME kerno_test:edit:hash2")
        });
        assert_eq!(
            on_scratch(&target, &[b"GET", keys[9]]),
            RespValue::Bulk(b"taken".to_vec()),
            "{name}: not replaced before the second yes"
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"TYPE", keys[9]]) == RespValue::Simple("hash".into())
        });

        // A list: pushed, an item set; no removal by position, said why.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[3]);
        let form = start_edit(&app, cx, &tab, Edit::Add).expect("a form");
        review(&app, cx, form, &[(1, "w")], "RPUSH kerno_test:edit:list w");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"LLEN", keys[3]]) == RespValue::Int(4)
        });
        let form = start_edit(&app, cx, &tab, Edit::Change(0)).expect("a form");
        review(&app, cx, form, &[(0, "X")], "LSET kerno_test:edit:list 0 X");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"LINDEX", keys[3], b"0"]) == RespValue::Bulk(b"X".to_vec())
        });
        let why = cx.update(|cx| tab.read(cx).why_not(Edit::Remove(0), cx));
        assert_eq!(why.as_deref(), Some(NO_REMOVE_BY_INDEX), "{name}");
        // Deleted.
        assert!(start_edit(&app, cx, &tab, Edit::Delete).is_none());
        assert!(paints(&app, cx, "UNLINK kerno_test:edit:list"), "{name}");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"EXISTS", keys[3]]) == RespValue::Int(0)
        });
        assert_eq!(
            cx.update(|cx| tab.read(cx).state.clone()),
            State::Gone,
            "{name}"
        );

        // A set: a member added, one removed, the key duplicated.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[4]);
        let form = start_edit(&app, cx, &tab, Edit::Add).expect("a form");
        review(&app, cx, form, &[(0, "m3")], "SADD kerno_test:edit:set m3");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"SISMEMBER", keys[4], b"m3"]) == RespValue::Int(1)
        });
        let row = row_of(cx, &tab, b"m1");
        assert!(start_edit(&app, cx, &tab, Edit::Remove(row)).is_none());
        assert!(paints(&app, cx, "SREM kerno_test:edit:set m1"), "{name}");
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"SISMEMBER", keys[4], b"m1"]) == RespValue::Int(0)
        });
        let form = start_edit(&app, cx, &tab, Edit::Duplicate).expect("a form");
        review(
            &app,
            cx,
            form,
            &[],
            "COPY kerno_test:edit:set kerno_test:edit:set:copy",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"SCARD", keys[5]]) == RespValue::Int(2)
        });

        // A sorted set: added, its score changed, removed.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[6]);
        let form = start_edit(&app, cx, &tab, Edit::Add).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "r"), (1, "3")],
            "ZADD kerno_test:edit:zset NX 3 r",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"ZSCORE", keys[6], b"r"]) != RespValue::Nil
        });
        let row = row_of(cx, &tab, b"p");
        let form = start_edit(&app, cx, &tab, Edit::Change(row)).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "5")],
            "ZADD kerno_test:edit:zset XX 5 p",
        );
        yes_until(&app, cx, &tab, name, || {
            matches!(on_scratch(&target, &[b"ZSCORE", keys[6], b"p"]), RespValue::Double(s) if s == 5.0)
                || on_scratch(&target, &[b"ZSCORE", keys[6], b"p"])
                    == RespValue::Bulk(b"5".to_vec())
        });
        let row = row_of(cx, &tab, b"q");
        assert!(start_edit(&app, cx, &tab, Edit::Remove(row)).is_none());
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"ZSCORE", keys[6], b"q"]) == RespValue::Nil
        });

        // A stream: an entry added, one deleted by its id.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[7]);
        let form = start_edit(&app, cx, &tab, Edit::Add).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(1, "g=h")],
            "XADD kerno_test:edit:stream \"*\" g h",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"XLEN", keys[7]]) == RespValue::Int(2)
        });
        let row = row_of(cx, &tab, b"1-0");
        assert!(start_edit(&app, cx, &tab, Edit::Remove(row)).is_none());
        assert!(
            paints(&app, cx, "XDEL kerno_test:edit:stream 1-0"),
            "{name}"
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"XLEN", keys[7]]) == RespValue::Int(1)
        });

        // Redis 8: a JSON document replaced whole, checked as JSON first.
        if name == "kerno-redis8" {
            on_scratch(&target, &[b"JSON.SET", keys[8], b"$", b"{\"a\":1}"]);
            let tab = open_key(&app, cx, REDIS_SCRATCH_DB, keys[8]);
            let form = start_edit(&app, cx, &tab, Edit::Value).expect("a form");
            app.step(cx, |window, cx| {
                form.update(cx, |form, cx| form.set_text(0, "{not json", window, cx))
            });
            assert!(cx.update(|cx| form.read(cx).plan(cx).is_err()), "{name}");
            review(
                &app,
                cx,
                form,
                &[(0, "{\"a\":2}")],
                "JSON.SET kerno_test:edit:json \"$\" \"{\\\"a\\\":2}\"",
            );
            yes_until(&app, cx, &tab, name, || {
                on_scratch(&target, &[b"JSON.GET", keys[8]])
                    == RespValue::Bulk(b"{\"a\":2}".to_vec())
            });
        }
    }
}

/// The plan's R4: the odd key (spaces, a newline, `\xff\xfe`) is edited,
/// renamed and deleted by its bytes; a value that is not UTF-8 opens as
/// hex and is sent as the bytes typed. Seen failing: the form's hex read
/// as text (the confirmation's line held `"01 fe ff"`).
#[gpui_kit::test]
fn the_odd_key_is_edited_renamed_and_deleted_by_its_bytes(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let (odd, renamed): (&'static [u8], &'static [u8]) = (
            b"kerno_test:edit:odd name\nand \xff\xfe",
            b"kerno_test:edit:odd \xfe renamed",
        );
        let _scratch = Scratch {
            target: &target,
            names: vec![odd, renamed],
        };
        on_scratch(&target, &[b"SET", odd, b"\x00\xff"]);
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, odd);
        let form = start_edit(&app, cx, &tab, Edit::Value).expect("a form");
        let mode = cx.update(|cx| form.read(cx).mode(0));
        assert_eq!(
            mode,
            Mode::Hex,
            "{name}: bytes that are not UTF-8 open as hex"
        );
        review(
            &app,
            cx,
            form,
            &[(0, "01 fe ff")],
            "SET \"kerno_test:edit:odd name\\nand \\xff\\xfe\" \"\\x01\\xfe\\xff\" KEEPTTL",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"GET", odd]) == RespValue::Bulk(b"\x01\xfe\xff".to_vec())
        });
        let form = start_edit(&app, cx, &tab, Edit::Rename).expect("a form");
        app.step(cx, |window, cx| {
            form.update(cx, |form, cx| form.set_mode(0, Mode::Hex, window, cx))
        });
        let typed = crate::redis::edit::hex(renamed);
        review(
            &app,
            cx,
            form,
            &[(0, &typed)],
            "RENAMENX \"kerno_test:edit:odd name\\nand \\xff\\xfe\" \"kerno_test:edit:odd \\xfe renamed\"",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"EXISTS", renamed]) == RespValue::Int(1)
        });
        assert_eq!(
            cx.update(|cx| tab.read(cx).name().to_vec()),
            renamed,
            "{name}"
        );
        assert!(start_edit(&app, cx, &tab, Edit::Delete).is_none());
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"EXISTS", renamed]) == RespValue::Int(0)
        });
    }
}

/// The plan's R4 and CLAUDE.md §1: on a read-only connection opened as
/// `kerno` (whose server would take any write) every edit of the key tab
/// and of the tree is refused before any dialog, its entry says why, and
/// nothing is sent (the recorder; the key unchanged). On production a
/// delete asks twice and nothing is sent before the second click; a no
/// sends nothing. Seen failing: `why_not` not reading the connection's
/// switch (no reason for Add).
#[gpui_kit::test]
fn edits_are_refused_on_read_only_and_asked_twice_on_production(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let key: &'static [u8] = b"kerno_test:edit:guarded";
        let _scratch = Scratch {
            target: &target,
            names: vec![key],
        };
        on_scratch(&target, &[b"HSET", key, b"f", b"v"]);
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, key);
        for edit in [
            Edit::Add,
            Edit::Change(0),
            Edit::Remove(0),
            Edit::Rename,
            Edit::Ttl,
            Edit::Duplicate,
            Edit::Delete,
        ] {
            let why = cx
                .update(|cx| tab.read(cx).why_not(edit, cx))
                .unwrap_or_default();
            assert!(
                why.contains("is a read-only connection"),
                "{name}: {edit:?}: {why}"
            );
            assert!(
                start_edit(&app, cx, &tab, edit).is_none(),
                "{name}: {edit:?}"
            );
            assert!(!app.has(cx, "sql-confirm"), "{name}: {edit:?}");
        }
        assert!(
            paints(&app, cx, "is a read-only connection"),
            "{name}: said"
        );
        // The tree's entries too.
        let id = id_of(&app, cx);
        let navigator = navigator_of(&app, cx);
        for what in [
            crate::redis::browse::KeyEdit::Rename,
            crate::redis::browse::KeyEdit::Delete,
        ] {
            let form = app.step(cx, |window, cx| {
                navigator.update(cx, |navigator, cx| {
                    navigator.redis_edit_key(&id, REDIS_SCRATCH_DB, key.to_vec(), what, window, cx)
                })
            });
            assert!(form.is_none() && !app.has(cx, "sql-confirm"), "{name}");
        }
        let form = app.step(cx, |window, cx| {
            navigator.update(cx, |navigator, cx| {
                navigator.redis_new_key(&id, REDIS_SCRATCH_DB, Vec::new(), window, cx)
            })
        });
        assert!(form.is_none(), "{name}");
        assert!(
            written_with(server, key).is_empty(),
            "{name}: nothing written"
        );
        assert_eq!(
            on_scratch(&target, &[b"HGET", key, b"f"]),
            RespValue::Bulk(b"v".to_vec()),
            "{name}"
        );

        // Production: a delete asks twice; a no sends nothing.
        let production = ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..writable(redis_config(&target, "kerno"))
        };
        let app = connected_redis(cx, production, testing::DB_PASSWORD);
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, key);
        start_edit(&app, cx, &tab, Edit::Delete);
        app.click(cx, "sql-cancel");
        assert!(exists(&target, key), "{name}: declined");
        start_edit(&app, cx, &tab, Edit::Delete);
        assert!(app.has(cx, "sql-production"), "{name}: production said");
        app.click(cx, "sql-confirm");
        assert!(app.has(cx, "sql-confirm"), "{name}: asked a second time");
        assert!(
            exists(&target, key),
            "{name}: nothing after the first click"
        );
        yes_until(&app, cx, &tab, name, || !exists(&target, key));
    }
}

/// The plan's R4: "New key…" of a database or a group makes a key of each
/// type with its first value, the name started with the group's prefix; a
/// name that is taken is refused before any ask (`EXISTS`), and the new
/// key opens in its tab. Seen failing: the `EXISTS` read skipped (the ask
/// opened for the taken name; the refusal never came).
#[gpui_kit::test]
fn a_new_key_of_each_type_is_made_from_the_tree(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let mut kinds: Vec<(usize, &'static [u8], &str, &str, &str)> = vec![
            (
                0,
                b"kerno_test:new:string",
                "",
                "v",
                "SET kerno_test:new:string v NX",
            ),
            (
                1,
                b"kerno_test:new:hash",
                "f",
                "v",
                "HSET kerno_test:new:hash f v",
            ),
            (
                2,
                b"kerno_test:new:list",
                "",
                "i",
                "RPUSH kerno_test:new:list i",
            ),
            (
                3,
                b"kerno_test:new:set",
                "",
                "m",
                "SADD kerno_test:new:set m",
            ),
            (
                4,
                b"kerno_test:new:zset",
                "1.5",
                "m",
                "ZADD kerno_test:new:zset 1.5 m",
            ),
            (
                5,
                b"kerno_test:new:stream",
                "",
                "f=v",
                "XADD kerno_test:new:stream \"*\" f v",
            ),
        ];
        if name == "kerno-redis8" {
            kinds.push((
                6,
                b"kerno_test:new:json",
                "",
                "{\"a\":1}",
                "JSON.SET kerno_test:new:json \"$\" \"{\\\"a\\\":1}\" NX",
            ));
        }
        let _scratch = Scratch {
            target: &target,
            names: kinds.iter().map(|(_, key, ..)| *key).collect(),
        };
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let id = id_of(&app, cx);
        let navigator = navigator_of(&app, cx);
        for (kind, key, second, value, line) in &kinds {
            let form = app
                .step(cx, |window, cx| {
                    navigator.update(cx, |navigator, cx| {
                        navigator.redis_new_key(
                            &id,
                            REDIS_SCRATCH_DB,
                            b"kerno_test:new:".to_vec(),
                            window,
                            cx,
                        )
                    })
                })
                .expect("a form");
            let typed = String::from_utf8(key.to_vec()).unwrap();
            app.step(cx, |window, cx| {
                form.update(cx, |form, cx| {
                    form.choose(1, *kind, cx);
                    form.set_text(0, &typed, window, cx);
                    form.set_text(2, second, window, cx);
                    form.set_text(3, value, window, cx);
                })
            });
            app.click(cx, "redis-edit-review");
            app.wait_until(cx, "the ask", |app, cx| app.has(cx, "sql-confirm"));
            assert!(paints(&app, cx, line), "{name}: {line}");
            app.click(cx, "sql-confirm");
            app.wait_until(cx, line, |_, _| exists(&target, key));
        }
        // The last one opened in its tab.
        app.wait_until(cx, "the new key's tab", |app, cx| {
            cx.update(|cx| app.workspace.read(cx).redis_key_tabs().len()) > 0
        });
        // A taken name: refused before any ask.
        let form = app
            .step(cx, |window, cx| {
                navigator.update(cx, |navigator, cx| {
                    navigator.redis_new_key(&id, REDIS_SCRATCH_DB, Vec::new(), window, cx)
                })
            })
            .expect("a form");
        app.step(cx, |window, cx| {
            form.update(cx, |form, cx| {
                form.set_text(0, "kerno_test:new:string", window, cx);
                form.set_text(3, "other", window, cx);
            })
        });
        use gpui_kit::component::WindowExt as _;
        let before = app.step(cx, |window, cx| window.notifications(cx).len());
        app.click(cx, "redis-edit-review");
        app.wait_until(cx, "the refusal", |app, cx| {
            app.step(cx, |window, cx| window.notifications(cx).len()) > before
        });
        assert!(!app.has(cx, "sql-confirm"), "{name}");
        assert_eq!(
            on_scratch(&target, &[b"GET", b"kerno_test:new:string"]),
            RespValue::Bulk(b"v".to_vec()),
            "{name}"
        );
    }
}

// The administration tab (K90 part R5, D-175) ------------------------------------------

use crate::admin::tab::{
    Pane, REDIS_CLIENTS, REDIS_CONFIG, REDIS_DATABASES, REDIS_SERVER, REDIS_SLOW_LOG, Signal,
};
use crate::redis::admin::Log;

/// A connection of the test's own to `target`, past Kerno, as `kerno`,
/// named `name`: RESP spoken by hand, one command at a time, so that the
/// test knows its id and can ask whether the server still answers it.
struct Raw {
    reader: std::io::BufReader<std::net::TcpStream>,
    writer: std::net::TcpStream,
    id: i64,
}

impl Raw {
    fn open(target: &RedisTarget, name: &str) -> Self {
        let stream =
            std::net::TcpStream::connect((target.params.host.as_str(), target.params.port))
                .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut raw = Self {
            reader: std::io::BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
            id: 0,
        };
        let login: [&[u8]; 3] = [b"AUTH", b"kerno", testing::DB_PASSWORD.as_bytes()];
        assert_eq!(raw.send(&login), Some(vec!["OK".into()]));
        assert_eq!(
            raw.send(&[b"CLIENT", b"SETNAME", name.as_bytes()]),
            Some(vec!["OK".into()])
        );
        raw.id = raw.send(&[b"CLIENT", b"ID"]).unwrap()[0].parse().unwrap();
        raw
    }

    /// One command; its reply's scalars, flattened (`None` once the server
    /// closed the connection).
    fn send(&mut self, words: &[&[u8]]) -> Option<Vec<String>> {
        use std::io::Write as _;
        let mut request = format!("*{}\r\n", words.len()).into_bytes();
        for word in words {
            request.extend(format!("${}\r\n", word.len()).into_bytes());
            request.extend_from_slice(word);
            request.extend(b"\r\n");
        }
        self.writer.write_all(&request).ok()?;
        let mut out = Vec::new();
        self.read(&mut out)?;
        Some(out)
    }

    fn read(&mut self, out: &mut Vec<String>) -> Option<()> {
        use std::io::{BufRead as _, Read as _};
        let mut line = String::new();
        if self.reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        let (kind, rest) = line.split_at(1);
        match kind {
            "*" => {
                for _ in 0..rest.parse::<i64>().ok()?.max(0) {
                    self.read(out)?;
                }
            }
            "$" if rest == "-1" => out.push(String::new()),
            "$" => {
                let mut bytes = vec![0; rest.parse::<usize>().ok()? + 2];
                self.reader.read_exact(&mut bytes).ok()?;
                bytes.truncate(bytes.len() - 2);
                out.push(String::from_utf8_lossy(&bytes).into_owned());
            }
            _ => out.push(rest.to_string()),
        }
        Some(())
    }

    /// Whether the server still answers it.
    fn alive(&mut self) -> bool {
        self.send(&[b"PING"]) == Some(vec!["PONG".into()])
    }
}

/// The administration tab of the first connection, opened as the palette's
/// Server Administration opens it.
fn open_admin(app: &Fixture, cx: &mut TestAppContext) -> Entity<crate::admin::tab::AdminTab> {
    app.dispatch(cx, actions::OpenAdmin);
    app.admin(cx)
}

/// Shows sub-tab `section` and waits for its list to be read or refused.
fn admin_section(app: &Fixture, cx: &mut TestAppContext, section: usize, pane: Pane) -> String {
    app.on_admin(cx, |tab, window, cx| tab.select(section, window, cx));
    let tab = app.admin(cx);
    let mut state = String::new();
    app.wait_until(cx, "the list", |_, cx| {
        state = cx.update(|cx| tab.read(cx).state(pane));
        assert!(!state.starts_with("failed"), "{pane:?}: {state}");
        state == "ready" || state.starts_with("refused")
    });
    state
}

/// The column named `header` of a list.
fn column_of(headers: &[String], header: &str) -> usize {
    (headers.iter())
        .position(|name| name == header)
        .unwrap_or_else(|| panic!("no {header}: {headers:?}"))
}

/// Copies the cell (`row`, `column`) of a list, by its cells' id, as Cmd+C
/// does.
fn copy_admin_cell(
    app: &Fixture,
    cx: &mut TestAppContext,
    id: &'static str,
    row: usize,
    column: usize,
) -> String {
    app.click(cx, (id, (row << 12) | column));
    app.press(cx, &["secondary-c"]);
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default()
}

/// The plan's R5: each view of a Redis server's administration filled for
/// `kerno`, on both servers, opened from each entry point (the connection's
/// menu, the status bar, the toolbar's dashboard, the palette). The server:
/// `INFO everything` by section, the figures on top with the server from
/// `HELLO`, Redis 8's modules; the clients with this tab's own and Kerno's
/// marked; the slow log (Valkey's `COMMANDLOG`); the configuration with
/// `requirepass` (really set on both servers) masked in the list, in a copy
/// and never in the recorder; the databases' keys. Seen failing: the
/// configuration's mask left out ("kerno_test_pw" shown and copied), and
/// `INFO` read as a map (one `module` line on Redis 8).
#[gpui_kit::test]
fn each_administration_view_is_filled_on_both_servers(cx: &mut TestAppContext) {
    use crate::redis::record;
    use crate::sidebar::SidebarAction;
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let id = id_of(&app, cx);
        // Each entry point opens the same tab.
        app.sidebar_does(
            cx,
            Subject::Connection(id.clone()),
            SidebarAction::Tool(crate::navigator::actions::ToolEntry::Dashboard),
        );
        let tab = app.admin(cx);
        assert_eq!(
            app.titles(cx).last().cloned(),
            Some(format!("{name} · administration"))
        );
        let _key = open_key(&app, cx, 0, b"kerno:seed_done");
        app.right_click(cx, "status-connection", None);
        super::click_menu_entry(&app, cx, "Administration");
        assert_eq!(app.admin(cx), tab, "{name}: the status bar");
        let _key = open_key(&app, cx, 0, b"kerno:seed_done");
        app.click(cx, crate::workspace::toolbar::Item::Dashboard.element_id());
        assert_eq!(app.admin(cx), tab, "{name}: the toolbar");
        let _key = open_key(&app, cx, 0, b"kerno:seed_done");
        assert_eq!(open_admin(&app, cx), tab, "{name}: the palette");

        // The server.
        assert_eq!(
            admin_section(&app, cx, REDIS_SERVER, Pane::RedisServer),
            "ready"
        );
        let (headers, rows) = app.admin_shown(cx, Pane::RedisServer);
        assert_eq!(headers, ["Section", "Field", "Value"], "{name}");
        assert!(
            rows.iter()
                .any(|row| row[0] == "Server" && row[1] == "uptime_in_seconds"),
            "{name}"
        );
        assert!(
            rows.iter()
                .any(|row| row[0] == "Keyspace" && row[1] == "db2"),
            "{name}"
        );
        // A field whose name says auth is masked as the configuration's are.
        assert!(
            (rows.iter()).any(|row| row[1] == "acl_access_denied_auth" && row[2] == "***"),
            "{name}"
        );
        assert!(
            !format!("{rows:?}").contains(testing::DB_PASSWORD),
            "{name}"
        );
        let summary = cx.update(|cx| tab.read(cx).summary().unwrap().to_vec());
        let server = match name {
            "kerno-redis" => "Valkey 9.2.1, standalone",
            _ => "Redis 8.12.0, standalone",
        };
        assert_eq!(summary[0], ("Server", server.to_string()), "{name}");
        let labels: Vec<&str> = summary.iter().map(|(label, _)| *label).collect();
        for label in [
            "Up for",
            "Clients",
            "Memory used",
            "Memory limit",
            "Hit rate",
            "Role",
        ] {
            assert!(labels.contains(&label), "{name}: {labels:?}");
        }
        assert!(
            app.has(cx, "admin-summary"),
            "{name}: the figures on screen"
        );
        if name == "kerno-redis8" {
            let modules = (rows.iter())
                .filter(|row| row[0] == "Modules" && row[1] == "module")
                .count();
            assert!(modules >= 5, "{name}: {modules} modules");
        }

        // The clients: this tab's own and Kerno's marked.
        assert_eq!(
            admin_section(&app, cx, REDIS_CLIENTS, Pane::RedisClients),
            "ready"
        );
        let (headers, rows) = app.admin_shown(cx, Pane::RedisClients);
        for header in [
            "Id",
            "Address",
            "Name",
            "User",
            "Database",
            "Age",
            "Idle",
            "Flags",
            "Command",
            "Memory size",
            "Opened by",
        ] {
            column_of(&headers, header);
        }
        let opened = column_of(&headers, "Opened by");
        let own: Vec<_> = rows
            .iter()
            .filter(|row| row[opened] == "this tab")
            .collect();
        assert_eq!(own.len(), 1, "{name}: {rows:?}");
        assert!(own[0][0].ends_with(" · this tab"), "{name}: {own:?}");
        assert_eq!(
            own[0][column_of(&headers, "Command")],
            "CLIENT LIST",
            "{name}"
        );
        assert!(
            rows.iter().any(|row| row[opened] == "Kerno"),
            "{name}: the tree's"
        );

        // The slow log: Valkey's command log, Redis's slow log.
        assert_eq!(
            admin_section(&app, cx, REDIS_SLOW_LOG, Pane::RedisSlowLog),
            "ready"
        );
        let (log, commandlog) = cx.update(|cx| tab.read(cx).log());
        match name {
            "kerno-redis" => assert_eq!((log, commandlog), (Log::Commandlog("slow"), true)),
            _ => assert_eq!((log, commandlog), (Log::Slowlog, false)),
        }
        assert_eq!(app.has(cx, "admin-log"), commandlog, "{name}");

        // The configuration: requirepass is set, and never shown.
        let real = on_redis(&target, 0, vec![vec![b"CONFIG", b"GET", b"requirepass"]]);
        assert_eq!(
            real[0].field("requirepass").and_then(RespValue::text),
            Some(testing::DB_PASSWORD),
            "{name}"
        );
        assert_eq!(
            admin_section(&app, cx, REDIS_CONFIG, Pane::RedisConfig),
            "ready"
        );
        let (headers, rows) = app.admin_shown(cx, Pane::RedisConfig);
        assert_eq!(headers, ["Parameter", "Value"], "{name}");
        assert!(rows.iter().any(|row| row[0] == "maxmemory"), "{name}");
        let secret = rows.iter().position(|row| row[0] == "requirepass").unwrap();
        assert_eq!(rows[secret][1], kerno_core::keyvalue::MASK, "{name}");
        assert!(
            !format!("{rows:?}").contains(testing::DB_PASSWORD),
            "{name}: a secret on screen"
        );
        // Found with the filter, then copied as Cmd+C copies it.
        app.admin_filter(cx, "requirepass");
        let (_, rows) = app.admin_shown(cx, Pane::RedisConfig);
        assert_eq!(
            rows,
            [["requirepass", kerno_core::keyvalue::MASK]],
            "{name}"
        );
        let copied = copy_admin_cell(&app, cx, "admin-redis-config-cell", 0, 1);
        assert_eq!(copied, kerno_core::keyvalue::MASK, "{name}: the copy");
        let copied = copy_admin_cell(&app, cx, "admin-redis-config-cell", 0, 0);
        assert_eq!(copied, "requirepass", "{name}");

        // The databases.
        assert_eq!(
            admin_section(&app, cx, REDIS_DATABASES, Pane::RedisDatabases),
            "ready"
        );
        let (headers, rows) = app.admin_shown(cx, Pane::RedisDatabases);
        assert_eq!(
            headers,
            ["Database", "Keys", "Expires", "Average TTL"],
            "{name}"
        );
        assert!(
            rows.iter().any(|row| row[0] == "2" && row[1] == "1001"),
            "{name}: {rows:?}"
        );

        // Nothing the recorder holds carries the password (what the views
        // send at all is `the_preview_sends_nothing_but_reads`'s).
        let server = server_of(&target);
        assert!(
            !sent_with(server, testing::DB_PASSWORD.as_bytes()),
            "{name}"
        );
        for sent in record::all() {
            if let record::Sent::Admin(_, read) = sent {
                assert!(
                    !format!("{read:?}").contains(testing::DB_PASSWORD),
                    "{name}"
                );
            }
        }
    }
}

/// The plan's R5: for `kerno_readonly` (no `@admin`) each list the server
/// refuses says what it refused and what permission gives it, never an
/// empty list or a raw `NOPERM`; its `+info` still gives the server and the
/// databases. Seen failing with the refusal read as any other failure
/// ("could not be read").
#[gpui_kit::test]
fn each_refused_view_says_what_permission_gives_it(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let config = redis_config(&target, REDIS_READONLY_USER);
        let app = connected_redis(cx, config, REDIS_READONLY_PASSWORD);
        open_admin(&app, cx);
        assert_eq!(
            admin_section(&app, cx, REDIS_SERVER, Pane::RedisServer),
            "ready"
        );
        assert_eq!(
            admin_section(&app, cx, REDIS_DATABASES, Pane::RedisDatabases),
            "ready"
        );
        let slowlog = match name {
            "kerno-redis" => "+commandlog|get",
            _ => "+slowlog|get",
        };
        for (section, pane, permission) in [
            (REDIS_CLIENTS, Pane::RedisClients, "+client|list"),
            (REDIS_SLOW_LOG, Pane::RedisSlowLog, slowlog),
            (REDIS_CONFIG, Pane::RedisConfig, "+config|get"),
        ] {
            let state = admin_section(&app, cx, section, pane);
            assert!(state.starts_with("refused: "), "{name}: {state}");
            assert!(state.contains(REDIS_READONLY_USER), "{name}: {state}");
            assert!(
                state.contains(&format!("A user with {permission}")),
                "{name}: {state}"
            );
            assert!(!state.contains("[NOPERM]"), "{name}: {state}");
            assert!(
                app.has(cx, ("admin-refused", pane as usize)),
                "{name}: {pane:?}"
            );
        }
    }
}

/// The plan's R5: a client the test opened is terminated with `CLIENT KILL
/// ID <its id>`, shown in the ask, nothing sent before the yes (the client
/// still answers, nothing recorded), then gone from the server and from the
/// list; on production two clicks, the client alive after the first; on a
/// read-only connection refused with its reason and no ask; this tab's own
/// connection refused; a Kerno connection's ask says what happens to it.
/// Seen failing: the ask told it does not write (production asked once).
#[gpui_kit::test]
fn a_client_the_test_opened_is_terminated_after_the_ask(cx: &mut TestAppContext) {
    let _servers = shared();
    let pid = std::process::id();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        // The row of the client named `victim`, refreshing until it shows.
        let row_of = |app: &Fixture, cx: &mut TestAppContext, victim: &str| {
            let rows = app.admin_rows_until(cx, Pane::RedisClients, victim, |rows| {
                rows.iter().any(|row| row[2] == victim)
            });
            rows.iter().position(|row| row[2] == victim).unwrap()
        };
        // How many times its kill was sent.
        let kills = |id: i64| {
            let line = crate::redis::client_kill(id as u64);
            (crate::redis::record::all().into_iter())
                .filter(|sent| {
                    matches!(sent, crate::redis::record::Sent::Written(to, args)
                        if to == server && *args == line)
                })
                .count()
        };

        let victim = format!("kerno_test_kill_{pid}_{}", target.params.port);
        let mut client = Raw::open(&target, &victim);
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        open_admin(&app, cx);
        admin_section(&app, cx, REDIS_CLIENTS, Pane::RedisClients);
        let row = row_of(&app, cx, &victim);
        app.click(cx, ("admin-redis-clients-cell", row << 12));
        assert_eq!(app.admin_why_not(cx), None, "{name}");
        app.click(cx, "admin-terminate");
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        let line = format!("CLIENT KILL ID {}", client.id);
        assert_eq!(app.admin_asked(cx), Some(line.clone()), "{name}");
        assert!(paints(&app, cx, &line), "{name}: the command shown");
        assert!(client.alive(), "{name}: nothing before the yes");
        assert_eq!(kills(client.id), 0, "{name}");
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the end", |app, cx| app.admin_message(cx).is_some());
        assert_eq!(
            app.admin_message(cx),
            Some((false, format!("Terminated client {}.", client.id))),
            "{name}"
        );
        assert!(!client.alive(), "{name}: the server closed it");
        assert_eq!(kills(client.id), 1, "{name}");
        app.admin_rows_until(cx, Pane::RedisClients, "gone from the list", |rows| {
            !rows.iter().any(|row| row[2] == victim)
        });

        // This tab's own connection: refused. A Kerno connection: said.
        let (headers, rows) = app.admin_shown(cx, Pane::RedisClients);
        let opened = column_of(&headers, "Opened by");
        let own = rows
            .iter()
            .position(|row| row[opened] == "this tab")
            .unwrap();
        app.click(cx, ("admin-redis-clients-cell", own << 12));
        assert_eq!(app.admin_why_not(cx), Some("this tab's session"), "{name}");
        let kerno = rows.iter().position(|row| row[opened] == "Kerno").unwrap();
        app.click(cx, ("admin-redis-clients-cell", kerno << 12));
        app.click(cx, "admin-terminate");
        assert!(paints(&app, cx, "one of Kerno's connections"), "{name}");
        app.click(cx, "sql-cancel");
        assert!(!app.has(cx, "sql-confirm"), "{name}");

        // Production: asked twice, nothing sent after the first click.
        let victim = format!("kerno_test_kill_prod_{pid}_{}", target.params.port);
        let mut client = Raw::open(&target, &victim);
        let production = ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..writable(redis_config(&target, "kerno"))
        };
        let app = connected_redis(cx, production, testing::DB_PASSWORD);
        open_admin(&app, cx);
        admin_section(&app, cx, REDIS_CLIENTS, Pane::RedisClients);
        let row = row_of(&app, cx, &victim);
        app.click(cx, ("admin-redis-clients-cell", row << 12));
        app.click(cx, "admin-terminate");
        app.click(cx, "sql-confirm");
        assert!(app.has(cx, "sql-production"), "{name}: production said");
        assert!(app.has(cx, "sql-confirm"), "{name}: asked a second time");
        assert!(client.alive(), "{name}: nothing after the first click");
        assert_eq!(kills(client.id), 0, "{name}");
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the end", |app, cx| app.admin_message(cx).is_some());
        assert!(!client.alive(), "{name}");

        // Read-only: refused with its reason, no ask, nothing sent.
        let victim = format!("kerno_test_kill_ro_{pid}_{}", target.params.port);
        let mut client = Raw::open(&target, &victim);
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        open_admin(&app, cx);
        admin_section(&app, cx, REDIS_CLIENTS, Pane::RedisClients);
        let row = row_of(&app, cx, &victim);
        app.click(cx, ("admin-redis-clients-cell", row << 12));
        assert_eq!(
            app.admin_why_not(cx),
            Some("read-only connection"),
            "{name}"
        );
        let id = client.id.to_string();
        app.on_admin(cx, |tab, window, cx| {
            tab.ask(Signal::Terminate, id, window, cx)
        });
        assert!(!app.has(cx, "sql-confirm"), "{name}: no ask");
        assert!(client.alive(), "{name}");
        assert_eq!(kills(client.id), 0, "{name}");
    }
}

/// The plan's R5: a slow command of the test's own shows in the slow log
/// (Valkey's command log) with its password masked: a busy `EVAL` past the
/// server's threshold (read, never changed) whose arguments end with `AUTH
/// <secret>`; its script, longer than the 128 bytes the server keeps,
/// shown cut. The secret is in no list, copy or recorded command. Seen
/// failing with `mask_secrets` left out of `logged_command` (the secret
/// shown and copied).
#[gpui_kit::test]
fn a_slow_command_shows_with_its_password_masked(cx: &mut TestAppContext) {
    let _servers = shared();
    let pid = std::process::id();
    for target in testing::redis_targets() {
        let name = target.name;
        let marker = format!("kerno_test_slow_{pid}_{}", target.params.port);
        let secret = format!("kerno_test_secret_{pid}");
        let mut raw = Raw::open(&target, &marker);
        let threshold: i64 = raw
            .send(&[b"CONFIG", b"GET", b"slowlog-log-slower-than"])
            .unwrap()[1]
            .parse()
            .unwrap();
        if !(0..=100_000).contains(&threshold) {
            println!("SKIPPED {name}: slowlog-log-slower-than is {threshold}");
            continue;
        }
        // A loop of plain Lua, longer each time until it takes twice the
        // threshold: `TIME` is frozen inside a script until the server's
        // busy threshold (5 s, every client refused meanwhile: seen), so it
        // cannot time the loop. Each try holds the server tens of ms.
        let script = "-- Kerno's test: a loop that runs past the slow log's threshold, padded \
                      past the 128 bytes a log keeps of an argument.\n\
                      for i = 1, tonumber(ARGV[1]) do end return 1";
        let mut turns: u64 = 1_000_000;
        loop {
            let started = std::time::Instant::now();
            let reply = raw.send(&[
                b"EVAL",
                script.as_bytes(),
                b"0",
                turns.to_string().as_bytes(),
                marker.as_bytes(),
                b"AUTH",
                secret.as_bytes(),
            ]);
            assert_eq!(reply, Some(vec!["1".into()]), "{name}");
            let took = started.elapsed().as_micros() as i64;
            if took > 2 * threshold {
                break;
            }
            assert!(turns < 200_000_000, "{name}: {turns} turns took {took} µs");
            turns *= 2;
        }
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        open_admin(&app, cx);
        admin_section(&app, cx, REDIS_SLOW_LOG, Pane::RedisSlowLog);
        let rows = app.admin_rows_until(cx, Pane::RedisSlowLog, "the slow EVAL", |rows| {
            rows.iter()
                .any(|row| row.iter().any(|cell| cell.contains(&marker)))
        });
        let (headers, _) = app.admin_shown(cx, Pane::RedisSlowLog);
        let command = column_of(&headers, "Command");
        let at = (rows.iter())
            .position(|row| row[command].contains(&marker))
            .unwrap();
        let shown = &rows[at][command];
        assert!(
            shown.starts_with("EVAL \"-- Kerno's test: "),
            "{name}: {shown}"
        );
        assert!(
            shown.contains("\u{2026}("),
            "{name}: the script cut: {shown}"
        );
        assert!(
            shown.ends_with(&format!("{marker} AUTH \"***\"")),
            "{name}: {shown}"
        );
        assert!(!format!("{rows:?}").contains(&secret), "{name}");
        assert_eq!(
            rows[at][column_of(&headers, "Client name")],
            marker,
            "{name}"
        );
        app.admin_filter(cx, &marker);
        // One row per try that passed the threshold, each masked.
        let (_, shown) = app.admin_shown(cx, Pane::RedisSlowLog);
        assert!(!shown.is_empty(), "{name}");
        for row in &shown {
            assert!(row[command].ends_with("AUTH \"***\""), "{name}: {row:?}");
        }
        let copied = copy_admin_cell(&app, cx, "admin-redis-log-cell", 0, command);
        assert!(
            copied.contains(&marker) && !copied.contains(&secret),
            "{name}: {copied}"
        );
        assert!(!sent_with(server_of(&target), secret.as_bytes()), "{name}");
    }
}

// The review of R3 to R5 (D-179) ----------------------------------------------------------

/// The K90 review (D-179): a yes is spent once, and only under what it was
/// given for. Two clicks that reach the button before the dialog is drawn
/// again send the write once (held by GPUI: the closed dialog's button
/// answers no second click, also without a guard in `ConfirmView`); a write
/// asked once is not sent when its connection's environment came to ask
/// twice while the dialog was open (here the rules of its environment,
/// edited in Settings); the administration's kill is not sent on a session
/// opened while it was asked (the connection opened again, which could be
/// another server after its host was edited). Seen failing: without the
/// twice rule in `settings_changed` (sent after one click: `Int(2)`), and
/// with `terminate_client` spending the yes on the session `turn` opened
/// (the test's own client killed: "Terminated client N.").
#[gpui_kit::test]
fn a_yes_is_spent_once_and_only_where_it_was_given(cx: &mut TestAppContext) {
    let _servers = shared();
    let pid = std::process::id();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let list: &'static [u8] = b"kerno_test:review:twice";
        let _scratch = Scratch {
            target: &target,
            names: vec![list],
        };
        let length = || on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"LLEN", list]]);
        let config = writable(redis_config(&target, "kerno"));
        let environment = config.environment.clone();
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);

        // Two clicks in one frame: one write.
        start_lines(&app, cx, &tab, &["RPUSH kerno_test:review:twice once"]);
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        app.step(cx, |window, cx| {
            use gpui_kit::{InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
            let at = window.try_find("sql-confirm").unwrap().bounds().center();
            // No frame drawn between the two clicks.
            for _ in 0..2 {
                let down = MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                };
                window.dispatch_event(down.to_platform_input(), cx);
                let up = MouseUpEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                };
                window.dispatch_event(up.to_platform_input(), cx);
            }
        });
        wait_run(&app, cx, &tab, name);
        assert_eq!(length(), [RespValue::Int(1)], "{name}: sent once");
        assert_eq!(written_with(server, b"once").len(), 1, "{name}");

        // The environment's rules ask twice now: the one click sends nothing.
        start_lines(&app, cx, &tab, &["RPUSH kerno_test:review:twice stricter"]);
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        assert!(!app.has(cx, "sql-production"), "{name}: asked once");
        cx.update(|cx| {
            AppState::update_settings(cx, |settings| {
                for def in &mut settings.environments {
                    if def.id == environment {
                        def.rules.confirm_writes_twice = true;
                    }
                }
            })
        });
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        assert!(
            matches!(&outcomes(cx, &tab).last().unwrap().1, Outcome::Refused(why) if why.contains("asks twice")),
            "{name}: {:?}",
            outcomes(cx, &tab).last()
        );
        assert_eq!(length(), [RespValue::Int(1)], "{name}: not sent");
        assert!(written_with(server, b"stricter").is_empty(), "{name}");

        // The administration's kill, asked on one session, the connection
        // opened again before the yes: nothing sent, the client alive.
        let victim = format!("kerno_test_kill_again_{pid}_{}", target.params.port);
        let mut client = Raw::open(&target, &victim);
        let app = connected_redis(
            cx,
            writable(redis_config(&target, "kerno")),
            testing::DB_PASSWORD,
        );
        open_admin(&app, cx);
        admin_section(&app, cx, REDIS_CLIENTS, Pane::RedisClients);
        let rows = app.admin_rows_until(cx, Pane::RedisClients, &victim, |rows| {
            rows.iter().any(|row| row[2] == victim)
        });
        let row = rows.iter().position(|row| row[2] == victim).unwrap();
        app.click(cx, ("admin-redis-clients-cell", row << 12));
        app.click(cx, "admin-terminate");
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        let id = id_of(&app, cx);
        app.step(cx, |_, cx| {
            app.connections.update(cx, |connections, cx| {
                connections.disconnect(&id, cx);
                connections.connect(&id, cx);
            })
        });
        app.wait_until(cx, "the connection again", |app, cx| {
            matches!(app.status(cx, 0), Status::Connected { .. })
        });
        admin_section(&app, cx, REDIS_CLIENTS, Pane::RedisClients);
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the end", |app, cx| app.admin_message(cx).is_some());
        assert_eq!(
            app.admin_message(cx),
            Some((
                true,
                format!("Client {}: {}", client.id, crate::redis::edit::REOPENED)
            )),
            "{name}"
        );
        assert!(client.alive(), "{name}: not killed");
        let line = crate::redis::client_kill(client.id as u64);
        assert!(
            !crate::redis::record::all().iter().any(|sent| {
                matches!(sent, crate::redis::record::Sent::Written(to, args)
                    if to == server && *args == line)
            }),
            "{name}: nothing written"
        );
    }
}

/// The K90 review (D-179): what the confirmation shows can all be read. A
/// transaction of 40 commands is taller than the preview (240 px): its last
/// lines, `EXEC` included, are reached by scrolling the preview, never cut
/// out of sight. Declined, then discarded: nothing sent. Seen failing with
/// the preview's `overflow_hidden` as it was (the scroll moved nothing).
#[gpui_kit::test]
fn a_long_confirmation_scrolls_to_its_last_line(cx: &mut TestAppContext) {
    let _servers = shared();
    let Some(target) = testing::redis_targets().into_iter().next() else {
        return;
    };
    let config = writable(redis_config(&target, "kerno"));
    let app = connected_redis(cx, config, testing::DB_PASSWORD);
    let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
    let mut lines = vec!["MULTI".to_string()];
    lines.extend((0..40).map(|i| format!("SET kerno_test:review:long:{i} v")));
    lines.push("EXEC".into());
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    start_lines(&app, cx, &tab, &lines);
    assert!(app.has(cx, "sql-confirm"), "asked");
    // The statement's bottom against the preview's: below it is out of sight.
    let below = |app: &Fixture, cx: &mut TestAppContext| {
        app.step(cx, |window, _| {
            let preview = window.try_find("sql-preview").unwrap().bounds();
            let text = (gpui_kit::base::test_support::texts(window).into_iter())
                .find(|text| text.text().starts_with("MULTI\n"))
                .expect("the statement");
            text.bounds().bottom() - preview.bottom()
        })
    };
    assert!(
        below(&app, cx) > gpui_kit::px(100.),
        "taller than the preview"
    );
    app.step(cx, |window, cx| {
        let delta =
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(-5000.)));
        window.scroll("sql-preview", delta, cx)
    });
    assert!(
        below(&app, cx) <= gpui_kit::px(0.),
        "the last line in sight: {:?}",
        below(&app, cx)
    );
    app.click(cx, "sql-cancel");
    run_lines(&app, cx, &tab, &["DISCARD"]);
    assert!(!sent_with(server_of(&target), b"kerno_test:review:long"));
}

/// The K90 review (D-179, D-167's "not tried"): "Copy as redis-cli
/// commands" read back by `cli_split` and run under another name makes the
/// same key: the same `DUMP` (string, hash, list, set; a sorted set by its
/// members and scores), its time to live kept. Odd bytes in names, fields
/// and values; scores `inf`, `-inf`, `0.1`, `1e300`. Held.
#[gpui_kit::test]
fn a_key_copied_as_commands_comes_back_the_same(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let originals: [&'static [u8]; 5] = [
            b"kerno_test:rt:string",
            b"kerno_test:rt:hash",
            b"kerno_test:rt:list",
            b"kerno_test:rt:set",
            b"kerno_test:rt:zset",
        ];
        let copies: [&'static [u8]; 5] = [
            b"kerno_test:rt2:string",
            b"kerno_test:rt2:hash",
            b"kerno_test:rt2:list",
            b"kerno_test:rt2:set",
            b"kerno_test:rt2:zset",
        ];
        let mut names = originals.to_vec();
        names.extend(copies);
        let _scratch = Scratch {
            target: &target,
            names,
        };
        let string: &[u8] = b"\x00\xff \"q\" \\ \n\xe2\x80\xae end";
        on_redis(
            &target,
            REDIS_SCRATCH_DB,
            vec![
                vec![b"SET", originals[0], string, b"PX", b"600000"],
                vec![
                    b"HSET",
                    originals[1],
                    b"f\xff",
                    b"v\x00",
                    b"auth",
                    b"x",
                    b"",
                    b"empty",
                ],
                vec![b"RPUSH", originals[2], b"a", b"a", b"\xff\xfe", b""],
                vec![b"SADD", originals[3], b"1", b"2", b"x\ny"],
                vec![
                    b"ZADD",
                    originals[4],
                    b"inf",
                    b"top",
                    b"-inf",
                    b"bottom",
                    b"0.1",
                    b"tenth",
                    b"1e300",
                    b"huge",
                ],
            ],
        );
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        for (original, copy) in originals.into_iter().zip(copies) {
            let tab = open_key(&app, cx, REDIS_SCRATCH_DB, original);
            let commands = cx.update(|cx| tab.read(cx).page_commands());
            let commands = commands.unwrap_or_else(|| panic!("{name}: {original:?}"));
            let lines: Vec<Vec<Vec<u8>>> = (commands.lines())
                .map(|line| {
                    let mut args = cli_split(line).unwrap();
                    assert_eq!(args[1], original, "{name}: {line}");
                    args[1] = copy.to_vec();
                    args
                })
                .collect();
            let run = (lines.iter())
                .map(|args| args.iter().map(Vec::as_slice).collect())
                .collect();
            on_redis(&target, REDIS_SCRATCH_DB, run);
            let read = |words: &[&[u8]], key: &[u8]| {
                let mut words = words.to_vec();
                words.insert(1, key);
                on_scratch(&target, &words)
            };
            let compare: &[&[u8]] = match original.ends_with(b"zset") {
                true => &[b"ZRANGE", b"0", b"-1", b"WITHSCORES"],
                false => &[b"DUMP"],
            };
            assert_eq!(
                read(compare, original),
                read(compare, copy),
                "{name}: {original:?}\n{commands}"
            );
            let ttl = |key: &[u8]| match read(&[b"PTTL"], key) {
                RespValue::Int(ms) => ms,
                other => panic!("{other:?}"),
            };
            assert_eq!(ttl(original) > 0, ttl(copy) > 0, "{name}: {original:?}");
        }
    }
}

// A server of the test's own (D-179, D-181) ----------------------------------------------

/// What a [`Fake`] answers a command it was given an answer for; `None`
/// leaves it to the connect's answers (`+OK` for the rest).
type Answer = dyn Fn(&[Vec<u8>]) -> Option<Vec<u8>> + Send + Sync;

/// Valkey 9.2.1's own `COMMAND` reply, as the classifier's tests read it:
/// the fake classifies every command as the real server does.
const VALKEY_TABLE: &[u8] =
    include_bytes!("../../../../tests/fixtures/redis/command.valkey-9.2.1.resp3");

/// A server of the test's own (D-179's slow server, D-181's hostile one): a
/// RESP listener on 127.0.0.1 port 0 that answers Kerno's connect as Valkey
/// 9.2.1 (its saved command table), its tree's first reads (database 0 holds
/// one key), then each command as its `answer` says. What it received, and
/// how many of its connections were closed. It holds the servers' shared
/// lock while it lives: what it is sent goes in the process's recorder,
/// labelled Valkey, which a test run alone reads.
struct Fake {
    port: u16,
    received: Arc<std::sync::Mutex<Vec<Vec<Vec<u8>>>>>,
    closed: Arc<std::sync::atomic::AtomicUsize>,
    _servers: std::sync::RwLockReadGuard<'static, ()>,
}

fn resp_bulk(bytes: &[u8]) -> Vec<u8> {
    let mut out = format!("${}\r\n", bytes.len()).into_bytes();
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
    out
}

fn resp_array(items: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let items: Vec<Vec<u8>> = items.into_iter().collect();
    let mut out = format!("*{}\r\n", items.len()).into_bytes();
    for item in items {
        out.extend(item);
    }
    out
}

fn resp_int(number: i64) -> Vec<u8> {
    format!(":{number}\r\n").into_bytes()
}

impl Fake {
    fn start(answer: impl Fn(&[Vec<u8>]) -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
        use std::io::{BufRead as _, Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let received: Arc<std::sync::Mutex<Vec<Vec<Vec<u8>>>>> = Arc::default();
        let closed: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        // The table's own count, from its header (`*274\r\n`).
        let count: usize = std::str::from_utf8(
            &VALKEY_TABLE[1..VALKEY_TABLE.iter().position(|b| *b == b'\r').unwrap()],
        )
        .unwrap()
        .parse()
        .unwrap();
        let answer: Arc<Answer> = Arc::new(move |command: &[Vec<u8>]| {
            if let Some(reply) = answer(command) {
                return Some(reply);
            }
            let word = |at: usize| {
                command
                    .get(at)
                    .map(|w| String::from_utf8_lossy(w).to_ascii_uppercase())
            };
            Some(match (word(0).as_deref(), word(1).as_deref()) {
                (Some("HELLO"), _) => {
                    b"%3\r\n+server\r\n+valkey\r\n+version\r\n+9.2.1\r\n+mode\r\n+standalone\r\n"
                        .to_vec()
                }
                (Some("CLIENT"), Some("ID")) => resp_int(7),
                (Some("COMMAND"), Some("COUNT")) => resp_int(count as i64),
                (Some("COMMAND"), Some("DOCS")) => b"%0\r\n".to_vec(),
                (Some("COMMAND"), None) => VALKEY_TABLE.to_vec(),
                (Some("INFO"), _) => resp_bulk(b"# Keyspace\r\ndb0:keys=1,expires=0,avg_ttl=0\r\n"),
                (Some("CONFIG"), Some("GET")) => b"%1\r\n$9\r\ndatabases\r\n$2\r\n16\r\n".to_vec(),
                (Some("DBSIZE"), _) => resp_int(1),
                (Some("SCAN"), _) => b"*2\r\n$1\r\n0\r\n*0\r\n".to_vec(),
                _ => b"+OK\r\n".to_vec(),
            })
        });
        let (kept, ended) = (received.clone(), closed.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (kept, ended, answer) = (kept.clone(), ended.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().unwrap();
                    let mut reader = std::io::BufReader::new(stream);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            ended.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            return;
                        }
                        let count: usize =
                            line.trim_end().trim_start_matches('*').parse().unwrap_or(0);
                        let mut command = Vec::with_capacity(count);
                        for _ in 0..count {
                            line.clear();
                            let _ = reader.read_line(&mut line);
                            let len: usize =
                                line.trim_end().trim_start_matches('$').parse().unwrap_or(0);
                            let mut arg = vec![0; len + 2];
                            let _ = reader.read_exact(&mut arg);
                            arg.truncate(len);
                            command.push(arg);
                        }
                        kept.lock().unwrap().push(command.clone());
                        let reply = answer(&command).unwrap_or_default();
                        if writer.write_all(&reply).is_err() {
                            ended.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            return;
                        }
                    }
                });
            }
        });
        Self {
            port,
            received,
            closed,
            _servers: shared(),
        }
    }

    /// The commands it received whose first word is `word`.
    fn sent(&self, word: &str) -> Vec<Vec<Vec<u8>>> {
        (self.received.lock().unwrap().iter())
            .filter(|c| {
                c.first()
                    .is_some_and(|w| w.eq_ignore_ascii_case(word.as_bytes()))
            })
            .cloned()
            .collect()
    }

    /// Kerno's connection to it, as `kerno`, read-only or not.
    fn config(&self, read_only: bool) -> ConnectionConfig {
        ConnectionConfig {
            name: "fake".into(),
            read_only,
            host: "127.0.0.1".into(),
            port: self.port,
            user: "kerno".into(),
            database: Some("0".into()),
            tls: TlsConfig {
                mode: TlsMode::Disable,
                ..TlsConfig::default()
            },
            ..ConnectionConfig::new(Engine::Redis)
        }
    }
}

/// The K90 review (D-179, D-167's "not tried"): against a server that takes
/// 2 s to answer a `GET`, the window never waits: running the line returns
/// at once with the line in flight and Stop shown, Stop ends the run with
/// what Redis allows said, and closing the tab with a line in flight closes
/// the console's connection. Held.
#[gpui_kit::test]
fn a_slow_server_never_holds_the_window(cx: &mut TestAppContext) {
    let slow = Fake::start(|command| {
        command[0].eq_ignore_ascii_case(b"GET").then(|| {
            std::thread::sleep(Duration::from_secs(2));
            resp_bulk(b"slow")
        })
    });
    let config = slow.config(true);
    let app = connected_redis(cx, config, "any");
    let tab = open_console(&app, cx, 0);
    let gets = || {
        (slow.received.lock().unwrap().iter())
            .filter(|c| c.first().is_some_and(|w| w.eq_ignore_ascii_case(b"GET")))
            .count()
    };
    // The window answers while the server takes its 2 s.
    let started = std::time::Instant::now();
    start_lines(&app, cx, &tab, &["GET kerno_test:slow"]);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    app.wait_until(cx, "the GET in flight", |_, cx| {
        cx.update(|cx| tab.read(cx).command_in_flight())
    });
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert!(cx.update(|cx| tab.read(cx).running()));
    // Stop: the run ends, said; nothing after the line.
    app.step(cx, |_, cx| tab.update(cx, |tab, cx| tab.stop(cx)));
    wait_run(&app, cx, &tab, "the stop");
    assert!(
        !matches!(outcomes(cx, &tab).last().unwrap().1, Outcome::Running),
        "{:?}",
        outcomes(cx, &tab).last()
    );
    // Closed with a line in flight: its connection goes.
    let closed = slow.closed.load(std::sync::atomic::Ordering::SeqCst);
    start_lines(&app, cx, &tab, &["GET kerno_test:slow"]);
    app.wait_until(cx, "the second GET in flight", |_, cx| {
        cx.update(|cx| tab.read(cx).command_in_flight())
    });
    let started = std::time::Instant::now();
    app.press(cx, &["secondary-w"]);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        cx.update(|cx| app.workspace.read(cx).redis_console_tabs().len()),
        0
    );
    app.wait_until(cx, "the console's connection closed", |_, _| {
        std::thread::sleep(Duration::from_millis(50));
        slow.closed.load(std::sync::atomic::Ordering::SeqCst) > closed
    });
    assert_eq!(gets(), 2, "each line sent once");
}

// After the review (D-180) ---------------------------------------------------------------

/// D-180 (the review's open question 1): the confirmation shows the command
/// as it is sent. A key, field or value that is the word `auth` shows as
/// typed, in the ask and in the history; a password stays masked where the
/// command takes one, and the ask says so in a sentence (declined here:
/// nothing sent). Seen failing with the shape's match taken out of
/// `mask_secrets` (`HDEL kerno_test:review:auth "***"` shown).
#[gpui_kit::test]
fn the_confirmation_shows_the_command_as_it_is_sent(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let hash: &'static [u8] = b"kerno_test:review:auth";
        let _scratch = Scratch {
            target: &target,
            names: vec![hash],
        };
        let app = connected_redis(
            cx,
            writable(redis_config(&target, "kerno")),
            testing::DB_PASSWORD,
        );
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        let line = "HSET kerno_test:review:auth auth x role admin";
        start_lines(&app, cx, &tab, &[line]);
        assert!(paints(&app, cx, line), "{name}: shown as typed");
        assert!(!paints(&app, cx, crate::redis::PASSWORD_HIDDEN), "{name}");
        app.click(cx, "sql-confirm");
        wait_run(&app, cx, &tab, name);
        let got = on_redis(
            &target,
            REDIS_SCRATCH_DB,
            vec![vec![b"HGET", hash, b"auth"]],
        );
        assert_eq!(got, [RespValue::Bulk(b"x".to_vec())], "{name}");
        let (storage, id) = (app.storage.clone(), id_of(&app, cx));
        app.wait_until(cx, "the history", |_, _| {
            (storage.history(Some(&id), "", 50).unwrap().iter()).any(|entry| entry.sql == line)
        });
        // A password, where the command takes one: masked, and said.
        start_lines(&app, cx, &tab, &["CONFIG SET masterauth kerno_test_secret"]);
        assert!(
            paints(&app, cx, "CONFIG SET masterauth \"***\""),
            "{name}: masked"
        );
        assert!(
            paints(&app, cx, crate::redis::PASSWORD_HIDDEN),
            "{name}: said"
        );
        app.click(cx, "sql-cancel");
        wait_run(&app, cx, &tab, name);
        assert!(
            !sent_with(server_of(&target), b"kerno_test_secret"),
            "{name}"
        );
    }
}

/// How many times the door `WATCH`ed `key` on `server` (D-180). (`MULTI`,
/// `EXEC` and `UNWATCH` name no key: other tests' run beside these.)
fn watches(server: &str, key: &[u8]) -> usize {
    use crate::redis::record::{self, Sent};
    (record::all().into_iter())
        .filter(|sent| {
            matches!(sent, Sent::Lock(to, args)
                if to == server && args[0] == b"WATCH" && args.iter().any(|arg| arg == key))
        })
        .count()
}

/// D-180 (the review's open question 4): an edit of a value that exists is
/// written only if the value is still the one the dialog showed, under the
/// server's own lock (`WATCH`, the read, `MULTI`, the one command, `EXEC`)
/// on a connection of its own. Another client's change between the read and
/// the yes: nothing written, said with the new value, the other client's
/// change kept; a key whose type changed: the same; unchanged: written, once.
/// Both servers. Seen failing with the guard's comparison made true (the
/// other client's value replaced by the edit).
#[gpui_kit::test]
fn an_edit_of_a_value_changed_since_it_was_read_writes_nothing(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let (hash, string): (&'static [u8], &'static [u8]) = (
            b"kerno_test:review:lock:hash",
            b"kerno_test:review:lock:string",
        );
        let _scratch = Scratch {
            target: &target,
            names: vec![hash, string],
        };
        on_scratch(&target, &[b"HSET", hash, b"f", b"read"]);
        on_scratch(&target, &[b"SET", string, b"read"]);
        let app = connected_redis(
            cx,
            writable(redis_config(&target, "kerno")),
            testing::DB_PASSWORD,
        );

        // A field another client changed after the tab read it.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, hash);
        on_scratch(&target, &[b"HSET", hash, b"f", b"theirs"]);
        let form = start_edit(&app, cx, &tab, Edit::Change(0)).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "mine")],
            "HSET kerno_test:review:lock:hash f mine",
        );
        assert!(
            paints(&app, cx, "only if the key is still as it read it"),
            "{name}: the lock said"
        );
        let said = notification_count(&app, cx);
        app.click(cx, "sql-confirm");
        // The refusal's words are `edit::failed_text`'s (its unit test).
        app.wait_until(cx, "the refusal", |app, cx| {
            notification_count(app, cx) > said && watches(server, hash) == 1
        });
        assert_eq!(
            on_scratch(&target, &[b"HGET", hash, b"f"]),
            RespValue::Bulk(b"theirs".to_vec()),
            "{name}: their change kept"
        );
        assert!(written_with(server, b"mine").is_empty(), "{name}");
        assert_eq!(watches(server, hash), 1, "{name}: refused under the lock");
        // Read again, unchanged: written once, inside MULTI and EXEC.
        wait_key(&app, cx, &tab, name);
        let form = start_edit(&app, cx, &tab, Edit::Change(0)).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "mine")],
            "HSET kerno_test:review:lock:hash f mine",
        );
        yes_until(&app, cx, &tab, name, || {
            on_scratch(&target, &[b"HGET", hash, b"f"]) == RespValue::Bulk(b"mine".to_vec())
        });
        assert_eq!(written_with(server, b"mine").len(), 1, "{name}");
        assert_eq!(watches(server, hash), 2, "{name}: written under the lock");

        // A string whose key became a list: SET would have replaced it.
        let tab = open_key(&app, cx, REDIS_SCRATCH_DB, string);
        on_scratch(&target, &[b"DEL", string]);
        on_scratch(&target, &[b"RPUSH", string, b"listed"]);
        let form = start_edit(&app, cx, &tab, Edit::Value).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "mine")],
            "SET kerno_test:review:lock:string mine KEEPTTL",
        );
        let said = notification_count(&app, cx);
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the refusal", |app, cx| {
            notification_count(app, cx) > said
        });
        assert_eq!(watches(server, string), 1, "{name}: refused at its type");
        assert!(written_with(server, string).is_empty(), "{name}");
        assert_eq!(
            on_scratch(&target, &[b"LINDEX", string, b"0"]),
            RespValue::Bulk(b"listed".to_vec()),
            "{name}: the list kept"
        );
    }
}

/// Clicks the confirmation's button as one gesture, past the fixture's
/// helper (which waits out the armed button's pause as a person would).
fn click_at_once(app: &Fixture, cx: &mut TestAppContext) {
    app.step(cx, |window, cx| window.click("sql-confirm", cx));
}

/// Clicks the confirmation until its write is armed (production's run ask,
/// then the write's first click).
fn arm(app: &Fixture, cx: &mut TestAppContext, what: &str) {
    for _ in 0..3 {
        if app.has(cx, "sql-cooling") {
            return;
        }
        app.click(cx, "sql-confirm");
    }
    assert!(app.has(cx, "sql-cooling"), "{what}: armed");
}

/// D-180 (the review's open question 5): on production the gesture that
/// arms a write cannot also send it. A second click at once (a
/// double-click) is not taken, nor a key pressed at once, nor a click just
/// short of the pause; a click once the pause is over sends it, once. Seen
/// failing with the pause taken out (`cooling` never set: sent by the
/// double-click's second click).
#[gpui_kit::test]
fn production_s_second_yes_takes_a_second_gesture(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let list: &'static [u8] = b"kerno_test:review:arm";
        let _scratch = Scratch {
            target: &target,
            names: vec![list],
        };
        let length = || on_redis(&target, REDIS_SCRATCH_DB, vec![vec![b"LLEN", list]]);
        let production = ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..writable(redis_config(&target, "kerno"))
        };
        let app = connected_redis(cx, production, testing::DB_PASSWORD);
        let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
        start_lines(&app, cx, &tab, &["RPUSH kerno_test:review:arm armed"]);
        arm(&app, cx, name);
        click_at_once(&app, cx);
        app.press(cx, &["space"]);
        app.press(cx, &["enter"]);
        cx.executor()
            .advance_clock(crate::sql_confirm::ARM_PAUSE - Duration::from_millis(50));
        cx.run_until_parked();
        click_at_once(&app, cx);
        assert!(app.has(cx, "sql-confirm"), "{name}: still asked");
        assert_eq!(length(), [RespValue::Int(0)], "{name}: nothing sent");
        assert!(written_with(server, b"armed").is_empty(), "{name}");
        cx.executor().advance_clock(Duration::from_millis(60));
        cx.run_until_parked();
        assert!(!app.has(cx, "sql-cooling"), "{name}: the pause is over");
        click_at_once(&app, cx);
        wait_run(&app, cx, &tab, name);
        app.settle_dialogs(cx);
        assert!(!app.has(cx, "sql-confirm"), "{name}: closed");
        assert_eq!(length(), [RespValue::Int(1)], "{name}: sent once");
        assert_eq!(written_with(server, b"armed").len(), 1, "{name}");
    }
}

// What D-180 merged unproved, proved on both servers (D-181) -----------------------------

/// Whether `server` was sent, past a yes given as to a read, a command
/// whose arguments hold `needle`.
fn confirmed_with(server: &str, needle: &[u8]) -> bool {
    use crate::redis::record::{self, Sent};
    record::all().iter().any(|sent| {
        matches!(sent, Sent::Confirmed(to, args)
            if to == server && args.iter().any(|arg| arg.windows(needle.len()).any(|w| w == needle)))
    })
}

/// Clicks the confirmation's yes until it closes, as a person would; never
/// more than `most` times, and never seeing a write armed.
fn yes_unarmed(app: &Fixture, cx: &mut TestAppContext, most: usize, what: &str) -> usize {
    let mut clicks = 0;
    while app.has(cx, "sql-confirm") {
        assert!(!app.has(cx, "sql-cooling"), "{what}: asked as a write");
        assert!(clicks < most, "{what}: asked more than {most} times");
        app.click(cx, "sql-confirm");
        clicks += 1;
    }
    clicks
}

/// D-180's items 2, 3 and 6, through the app on both servers, read-write
/// (D-181: written on 2026-12-01 and never run against a server). Item 2: a
/// dangerous command that changes nothing (`CONFIG GET`, `ACL LIST`) asks as
/// an administration command, never as a write: one ask (two on production,
/// the environment's run ask and its own, never the armed second yes), the
/// yes recorded as a read's; its reply reaches no history entry and not the
/// tab's stored text. Item 3: `EVAL_RO` asks on read-write with the
/// busy-loop reason, a no sends nothing, a yes runs it. Item 6: each command
/// that makes the server write a file or load code asks with its sentence;
/// all declined (the servers' configuration never changes), none sent. Seen
/// failing under three mutations, one at a time: `changes_nothing`'s arm of
/// the gate taken out (`CONFIG GET` asked as a write: armed on production);
/// the `_RO` scripts' ask taken out on read-write (`EVAL_RO` ran unasked);
/// `server_side_effect` answering `None` (no sentence painted).
#[gpui_kit::test]
fn reads_scripts_and_server_side_effects_ask_as_what_they_are(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        for production in [false, true] {
            let config = ConnectionConfig {
                environment: match production {
                    true => kerno_core::environment::PRODUCTION.into(),
                    false => kerno_core::environment::LOCAL.into(),
                },
                ..writable(redis_config(&target, "kerno"))
            };
            let app = connected_redis(cx, config, testing::DB_PASSWORD);
            let tab = open_console(&app, cx, REDIS_SCRATCH_DB);
            // Item 2: a read asked as a read. The policy's value is no part
            // of the line: found in the history, it could only be the reply.
            for line in ["CONFIG GET maxmemory-policy", "ACL LIST"] {
                start_lines(&app, cx, &tab, &[line]);
                assert!(app.has(cx, "sql-confirm"), "{name}: {line} asks");
                // Asked as what it is, never as a write (whose ask ends
                // "Redis has no undo: once sent, it is done.").
                if production {
                    app.click(cx, "sql-confirm");
                }
                assert!(
                    paints(
                        &app,
                        cx,
                        "changes nothing, but it is an administration command"
                    ),
                    "{name}: {line}"
                );
                assert!(!paints(&app, cx, "once sent, it is done"), "{name}: {line}");
                assert_eq!(yes_unarmed(&app, cx, 1, line), 1, "{name}: {line}");
                wait_run(&app, cx, &tab, line);
                assert!(
                    matches!(outcomes(cx, &tab).last().unwrap().1, Outcome::Reply(_)),
                    "{name}: {line}: {:?}",
                    outcomes(cx, &tab).last()
                );
            }
            assert!(
                confirmed_with(server, b"maxmemory-policy"),
                "{name}: recorded as a read's yes"
            );
            assert!(
                written_with(server, b"maxmemory-policy").is_empty(),
                "{name}: never as a write"
            );
            let reply = match &outcomes(cx, &tab)[0].1 {
                Outcome::Reply(reply) => crate::redis::console::as_text(reply),
                other => panic!("{name}: {other:?}"),
            };
            assert!(reply.contains("noeviction"), "{name}: {reply}");
            let (storage, id) = (app.storage.clone(), id_of(&app, cx));
            app.wait_until(cx, "the history", |_, _| {
                (storage.history(Some(&id), "", 50).unwrap().iter())
                    .any(|entry| entry.sql == "ACL LIST")
            });
            for entry in storage.history(Some(&id), "", 50).unwrap() {
                let text = format!("{} {}", entry.sql, entry.error.unwrap_or_default());
                assert!(!text.contains("noeviction"), "{name}: {text}");
                assert!(!text.contains("kerno_readonly on"), "{name}: {text}");
            }
            let kept = cx.update(|cx| tab.read(cx).stored_text(cx));
            assert!(!kept.contains("noeviction"), "{name}: {kept}");

            // Item 3: EVAL_RO asks on read-write; no, then yes.
            // Its own word per pass: the recorder keeps every pass's sends.
            let word = format!("kerno_test_ro_{production}");
            let script = &format!("EVAL_RO \"return '{word}'\" 0");
            start_lines(&app, cx, &tab, &[script]);
            if production {
                app.click(cx, "sql-confirm");
            }
            assert!(
                paints(&app, cx, "runs a script: the server refuses its writes"),
                "{name}: asked, with the busy-loop reason"
            );
            assert!(
                !paints(&app, cx, "once sent, it is done"),
                "{name}: no write"
            );
            app.click(cx, "sql-cancel");
            wait_run(&app, cx, &tab, name);
            assert_eq!(outcomes(cx, &tab).last().unwrap().1, Outcome::Declined);
            assert!(!sent_with(server, word.as_bytes()), "{name}: declined");
            start_lines(&app, cx, &tab, &[script]);
            assert_eq!(
                yes_unarmed(&app, cx, 2, script),
                1 + usize::from(production),
                "{name}"
            );
            wait_run(&app, cx, &tab, name);
            assert_eq!(
                outcomes(cx, &tab).last().unwrap().1,
                Outcome::Reply(RespValue::Bulk(word.into_bytes())),
                "{name}"
            );

            // Item 6: what makes the server write a file or load code.
            for (line, sentence) in [
                ("CONFIG SET dir /kerno_test_nowhere", "writes its files"),
                ("SAVE", "write a file"),
                ("BGSAVE", "write a file"),
                ("BGREWRITEAOF", "write a file"),
                ("DEBUG SLEEP 0", "DEBUG can make"),
                ("MODULE LOAD /kerno_test_nowhere.so", "as code"),
                ("REPLICAOF 127.0.0.1 1", "another server's data"),
            ] {
                start_lines(&app, cx, &tab, &[line]);
                // Production's run ask first, then the write's own.
                if production {
                    app.click(cx, "sql-confirm");
                }
                assert!(app.has(cx, "sql-confirm"), "{name}: {line} asks");
                assert!(paints(&app, cx, sentence), "{name}: {line}");
                app.click(cx, "sql-cancel");
                wait_run(&app, cx, &tab, line);
                assert_eq!(
                    outcomes(cx, &tab).last().unwrap().1,
                    Outcome::Declined,
                    "{name}: {line}"
                );
            }
            let sent = |word: &[u8]| {
                use crate::redis::record::{self, Sent};
                record::all().iter().any(|sent| match sent {
                    Sent::Command(to, args)
                    | Sent::Confirmed(to, args)
                    | Sent::Written(to, args) => to == server && args[0].eq_ignore_ascii_case(word),
                    _ => false,
                })
            };
            for word in [
                &b"SAVE"[..],
                b"BGSAVE",
                b"BGREWRITEAOF",
                b"DEBUG",
                b"MODULE",
                b"REPLICAOF",
            ] {
                assert!(!sent(word), "{name}: {}", String::from_utf8_lossy(word));
            }
            assert!(!sent_with(server, b"kerno_test_nowhere"), "{name}");
        }
    }
}

/// The scan of database 0 once it stopped: its error, its pages, its keys.
fn scan_end(app: &Fixture, cx: &mut TestAppContext, what: &str) -> (Option<String>, u64, usize) {
    app.wait_until(cx, what, |app, cx| {
        with_tree(app, cx, |tree| {
            let scan = &tree.database(0).expect("database 0").scan;
            scan.pages > 0 && scan.running.is_none() || scan.error.is_some()
        })
    });
    with_tree(app, cx, |tree| {
        let db = tree.database(0).expect("database 0");
        (db.scan.error.clone(), db.scan.pages, db.seen())
    })
}

/// A fake whose `SCAN` answers `reply`, the rest as a quiet server.
fn scanning(reply: impl Fn(&[Vec<u8>]) -> Vec<u8> + Send + Sync + 'static) -> Fake {
    Fake::start(move |command| {
        command[0]
            .eq_ignore_ascii_case(b"SCAN")
            .then(|| reply(command))
    })
}

/// A `SCAN` reply: its cursor and its names.
fn scan_reply(cursor: &[u8], names: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    [
        b"*2\r\n".to_vec(),
        resp_bulk(cursor),
        resp_array(names.into_iter().map(|n| resp_bulk(&n))),
    ]
    .concat()
}

/// D-181, the hostile server's scans, through the app's tree: pages that
/// stay empty while the cursor moves on for ever stop after
/// [`crate::redis::tree::PAGES_PER_LOAD`] pages, said, "Load more" offered;
/// Stop ends them sooner; a page of 200,000 names (about 10 MiB) is refused
/// before any key's type is asked; a cursor that is not a number and a reply
/// of the wrong shape stop the scan in words, never with the reply's bytes.
#[gpui_kit::test]
fn a_hostile_scan_stops_in_words(cx: &mut TestAppContext) {
    use crate::redis::tree::PAGES_PER_LOAD;
    // Empty pages, the cursor always moving on.
    let empty = |pause: u64| {
        scanning(move |command| {
            std::thread::sleep(Duration::from_millis(pause));
            let cursor: u64 = String::from_utf8_lossy(&command[1]).parse().unwrap_or(0);
            scan_reply((cursor + 1).to_string().as_bytes(), [])
        })
    };
    let fake = empty(0);
    let app = connected_redis(cx, fake.config(true), "any");
    let (error, pages, _) = scan_end(&app, cx, "the bounded load");
    assert_eq!(error, None);
    assert_eq!(pages, PAGES_PER_LOAD);
    assert_eq!(fake.sent("SCAN").len() as u64, PAGES_PER_LOAD);
    let rows = labels(&app, cx);
    assert!(rows.iter().any(|row| row == "Load more"), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("pages without finding")),
        "{rows:?}"
    );
    // Load more reads on, as far again.
    let id = id_of(&app, cx);
    let navigator = navigator_of(&app, cx);
    app.step(cx, |_, cx| {
        navigator.update(cx, |navigator, cx| navigator.redis_load_more(&id, 0, cx))
    });
    scan_end(&app, cx, "the second load");
    assert_eq!(fake.sent("SCAN").len() as u64, 2 * PAGES_PER_LOAD);

    // Stop, while slow empty pages come: the load ends at the page in
    // flight.
    let fake = empty(20);
    let app = connected_redis(cx, fake.config(true), "any");
    let id = id_of(&app, cx);
    let navigator = navigator_of(&app, cx);
    app.step(cx, |_, cx| {
        navigator.update(cx, |navigator, _| {
            navigator
                .redis_tree_mut(&id)
                .expect("a key browser")
                .stop(0)
        })
    });
    let (_, pages, _) = scan_end(&app, cx, "the stop");
    assert!(pages < 10, "{pages}");

    // One page of 200,000 names of 50 bytes: refused, no TYPE asked.
    let fake = scanning(|_| {
        scan_reply(
            b"7",
            (0..200_000).map(|at| format!("kerno_test:{at:039}").into_bytes()),
        )
    });
    let app = connected_redis(cx, fake.config(true), "any");
    let (error, _, seen) = scan_end(&app, cx, "the large page");
    let error = error.expect("refused");
    assert!(error.contains("200,000"), "{error}");
    assert!(error.len() < 600, "{error}");
    assert_eq!(seen, 0);
    assert!(fake.sent("TYPE").is_empty());

    // A cursor that is not a number; replies of the wrong shape.
    for (reply, said) in [
        (scan_reply(b"next", []), "not a number"),
        (resp_int(5), "the integer 5"),
        (
            resp_bulk(&vec![b'x'; 10 << 20]),
            "a string of 10,485,760 bytes",
        ),
    ] {
        let fake = scanning(move |_| reply.clone());
        let app = connected_redis(cx, fake.config(true), "any");
        let (error, _, _) = scan_end(&app, cx, said);
        let error = error.expect("stopped");
        assert!(error.contains(said), "{error}");
        assert!(error.len() < 600, "{said}: {} bytes", error.len());
    }
}

/// The key tab of `name` in database 0, opened as the tree opens it, once
/// its read ended (failed or not).
fn open_key_as_is(app: &Fixture, cx: &mut TestAppContext, name: &[u8]) -> (Entity<KeyTab>, State) {
    let target = Target {
        connection: id_of(app, cx),
        database: Some("0".into()),
        schema: None,
    };
    let name = name.to_vec();
    let tab = app.step(cx, |window, cx| {
        app.workspace.update(cx, |workspace, cx| {
            workspace.open_redis_key(target, name, window, cx)
        })
    });
    let state = read_end(app, cx, &tab);
    (tab, state)
}

fn read_end(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<KeyTab>) -> State {
    app.wait_until(cx, "the read", |_, cx| {
        let state = cx.update(|cx| tab.read(cx).state.clone());
        matches!(state, State::Ready | State::Gone | State::Failed(_))
    });
    cx.update(|cx| tab.read(cx).state.clone())
}

/// The number `command`'s argument `at` says.
fn arg_number(command: &[Vec<u8>], at: usize) -> i64 {
    String::from_utf8_lossy(&command[at]).parse().unwrap()
}

/// D-181's memory proofs and hostile replies, through the key tab, on a
/// fake server that says how large its keys are and serves what is asked:
/// a 512 MB string is read 64 KiB at a time (never `GET`, never a larger
/// range, its whole-value edit not offered); a 1,000,000-field hash and a
/// 10,000,000-item list hold one page of 1,000 in the tab, the last page
/// of the list read by its index. A page larger than asked, a cursor that
/// is not a number, a reply of the wrong shape, and a key whose type changes
/// after `TYPE` or between two pages fail in words. Seen failing: with the
/// page checks taken out (5,000 items held, a cursor read as 0 ending the
/// paging silently) and with `WRONGTYPE` said raw.
#[gpui_kit::test]
fn the_key_tab_holds_a_page_whatever_the_server_says(cx: &mut TestAppContext) {
    use crate::redis::key_tab::STRING_PAGE;
    // The hash between two pages becomes a string: its second HSCAN fails.
    let fake = Fake::start(|command| {
        let word = |at: usize| {
            (command.get(at))
                .map(|word| String::from_utf8_lossy(word).into_owned())
                .unwrap_or_default()
        };
        let (verb, key) = (word(0).to_ascii_uppercase(), word(1));
        let wrongtype =
            b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n".to_vec();
        let kind = |key: &str| match key {
            "kerno_test:string" => "string",
            "kerno_test:hash" | "kerno_test:hash:changes" | "kerno_test:hash:cursor" => "hash",
            "kerno_test:list" | "kerno_test:list:large-page" | "kerno_test:list:shape" => "list",
            "kerno_test:was-hash" => "hash",
            _ => "none",
        };
        Some(match (verb.as_str(), key.as_str()) {
            ("TYPE", key) => format!("+{}\r\n", kind(key)).into_bytes(),
            ("PTTL", _) => resp_int(-1),
            ("OBJECT", _) | ("MEMORY", _) => b"_\r\n".to_vec(),
            ("STRLEN", _) => resp_int(512 << 20),
            ("GETRANGE", _) => {
                let (from, to) = (arg_number(command, 2), arg_number(command, 3));
                assert!(
                    to - from < STRING_PAGE as i64,
                    "a range of {}",
                    to - from + 1
                );
                resp_bulk(&vec![b'x'; (to - from + 1) as usize])
            }
            ("HLEN", "kerno_test:was-hash") => wrongtype,
            ("HLEN", _) => resp_int(1_000_000),
            ("HSCAN", "kerno_test:hash:cursor") => {
                [b"*2\r\n".to_vec(), resp_bulk(b"next"), resp_array([])].concat()
            }
            ("HSCAN", "kerno_test:hash:changes") if arg_number(command, 2) > 0 => wrongtype,
            ("HSCAN", _) => {
                let cursor = arg_number(command, 2);
                let fields = (cursor..cursor + 1000)
                    .flat_map(|at| [resp_bulk(format!("field:{at}").as_bytes()), resp_bulk(b"v")]);
                let next = (cursor + 1000).to_string();
                [
                    b"*2\r\n".to_vec(),
                    resp_bulk(next.as_bytes()),
                    resp_array(fields),
                ]
                .concat()
            }
            ("LLEN", _) => resp_int(10_000_000),
            ("LRANGE", "kerno_test:list:large-page") => {
                resp_array((0..5000).map(|_| resp_bulk(b"v")))
            }
            ("LRANGE", "kerno_test:list:shape") => resp_int(3),
            ("LRANGE", _) => {
                let (from, to) = (arg_number(command, 2), arg_number(command, 3));
                assert!(to - from < 1000, "a range of {}", to - from + 1);
                resp_array((from..=to).map(|at| resp_bulk(at.to_string().as_bytes())))
            }
            _ => return None,
        })
    });
    let app = connected_redis(cx, fake.config(false), "any");

    // 512 MB: one page of 64 KiB, no GET, no edit of the whole value.
    let (tab, state) = open_key_as_is(&app, cx, b"kerno_test:string");
    assert_eq!(state, State::Ready);
    match body(cx, &tab) {
        Body::String { bytes, offset } => {
            assert_eq!((bytes.len() as u64, offset), (STRING_PAGE, 0))
        }
        other => panic!("{other:?}"),
    }
    go(&app, cx, &tab, Move::Last);
    match body(cx, &tab) {
        Body::String { bytes, offset } => {
            assert_eq!(offset, (512 << 20) - STRING_PAGE);
            assert_eq!(bytes.len() as u64, STRING_PAGE);
        }
        other => panic!("{other:?}"),
    }
    assert!(fake.sent("GET").is_empty());
    assert!(
        cx.update(|cx| tab.read(cx).why_not(Edit::Value, cx))
            .is_some()
    );

    // A million fields: a page of 1,000 at a time.
    let (tab, state) = open_key_as_is(&app, cx, b"kerno_test:hash");
    assert_eq!(state, State::Ready);
    assert_eq!(pairs(&body(cx, &tab)).len(), 1000);
    go(&app, cx, &tab, Move::Next);
    go(&app, cx, &tab, Move::Next);
    assert_eq!(pairs(&body(cx, &tab)).len(), 1000);
    assert_eq!(pairs(&body(cx, &tab))[0].0, b"field:2000");

    // Ten million items: the last page by its index.
    let (tab, state) = open_key_as_is(&app, cx, b"kerno_test:list");
    assert_eq!(state, State::Ready);
    go(&app, cx, &tab, Move::Last);
    let shown = items(&body(cx, &tab));
    assert_eq!(shown.len(), 1000);
    assert_eq!(shown[0], b"9999000");
    let ranges = fake.sent("LRANGE");
    assert!(
        ranges
            .iter()
            .all(|range| arg_number(range, 3) - arg_number(range, 2) < 1000)
    );

    // What fails, and in which words.
    for (key, said) in [
        (&b"kerno_test:list:large-page"[..], "5,000 items"),
        (b"kerno_test:list:shape", "the integer 3"),
        (b"kerno_test:hash:cursor", "not a number"),
        (b"kerno_test:was-hash", "changed type"),
    ] {
        let (_, state) = open_key_as_is(&app, cx, key);
        match state {
            State::Failed(why) => assert!(why.contains(said), "{why}"),
            other => panic!("{key:?}: {other:?}"),
        }
    }
    let (tab, state) = open_key_as_is(&app, cx, b"kerno_test:hash:changes");
    assert_eq!(state, State::Ready);
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.go(Move::Next, window, cx))
    });
    match read_end(&app, cx, &tab) {
        State::Failed(why) => assert!(why.contains("changed type"), "{why}"),
        other => panic!("{other:?}"),
    }
}

/// D-181: an edit refused by a server in another role or state, through
/// the key tab's edit path (`WATCH`, the guard's reads, `MULTI`, the
/// command, `EXEC`) on a fake server that answers as Redis does: a cluster's
/// `MOVED` and `ASK` at `WATCH`, a loading or busy server's `LOADING` and
/// `BUSY` at the guard's first read (`WATCH` passes both); a replica's `READONLY` when the write is
/// queued, `EXEC` then answering `EXECABORT`. Each is said in the plain words
/// of D-179 (the queued command's own error, not `EXECABORT`'s), nothing is
/// run (no `EXEC` after a refused `WATCH`), and each key was asked once.
/// Seen failing before the fix: the replica's refusal said as "EXECABORT
/// Transaction discarded because of previous errors".
#[gpui_kit::test]
fn an_edit_refused_by_the_server_s_role_is_said_in_words(cx: &mut TestAppContext) {
    // The keys WATCH reached: a loading or busy server lets WATCH through
    // (its `loading` and `allow_busy` flags) and refuses the guard's TYPE.
    let watched: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let fake = Fake::start(move |command| {
        let verb = String::from_utf8_lossy(&command[0]).to_ascii_uppercase();
        let key = command
            .get(1)
            .map(|k| String::from_utf8_lossy(k).into_owned());
        let at_watch = |key: &str| -> Option<&'static str> {
            Some(match key {
                "kerno_test:moved" => "-MOVED 3999 127.0.0.1:7001\r\n",
                "kerno_test:ask" => "-ASK 3999 127.0.0.1:7002\r\n",
                _ => return None,
            })
        };
        Some(match (verb.as_str(), key.as_deref()) {
            ("WATCH", Some(key)) => match at_watch(key) {
                Some(error) => error.as_bytes().to_vec(),
                None => {
                    watched.lock().unwrap().push(key.to_string());
                    b"+OK\r\n".to_vec()
                }
            },
            ("TYPE", Some(key)) if watched.lock().unwrap().iter().any(|k| k == key) => match key {
                "kerno_test:loading" => {
                    b"-LOADING Redis is loading the dataset in memory\r\n".to_vec()
                }
                "kerno_test:busy" => b"-BUSY Redis is busy running a script.\r\n".to_vec(),
                _ => b"+string\r\n".to_vec(),
            },
            ("TYPE", _) => b"+string\r\n".to_vec(),
            ("PTTL", _) => resp_int(-1),
            ("OBJECT", _) | ("MEMORY", _) => b"_\r\n".to_vec(),
            ("STRLEN", _) => resp_int(4),
            ("GETRANGE", _) | ("GET", _) => resp_bulk(b"read"),
            ("SET", _) => b"-READONLY You can't write against a read only replica.\r\n".to_vec(),
            ("EXEC", _) => {
                b"-EXECABORT Transaction discarded because of previous errors.\r\n".to_vec()
            }
            _ => return None,
        })
    });
    let app = connected_redis(cx, fake.config(false), "any");
    for (key, said) in [
        ("kerno_test:moved", "another node (127.0.0.1:7001)"),
        ("kerno_test:ask", "another node (127.0.0.1:7002)"),
        ("kerno_test:loading", "still loading its data"),
        ("kerno_test:busy", "busy running a script"),
        ("kerno_test:readonly", "read-only replica"),
    ] {
        let tab = open_key(&app, cx, 0, key.as_bytes());
        let form = start_edit(&app, cx, &tab, Edit::Value).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(0, "mine")],
            &format!("SET {key} mine KEEPTTL"),
        );
        let before = notification_count(&app, cx);
        app.click(cx, "sql-confirm");
        app.wait_until(cx, said, |app, cx| notification_count(app, cx) > before);
        // The notification's words, as the edit said them (other tests'
        // edits beside these say theirs).
        let words: Vec<String> = (crate::redis::record::all().into_iter())
            .filter_map(|sent| match sent {
                crate::redis::record::Sent::Said(words) => Some(words),
                _ => None,
            })
            .collect();
        assert!(words.iter().any(|w| w.contains(said)), "{key}: {words:?}");
        assert!(
            !words.iter().any(|w| w.contains("EXECABORT")),
            "{key}: {words:?}"
        );
        let sets = fake.sent("SET").len();
        let watched = (fake.sent("WATCH").iter())
            .filter(|watch| watch[1] == key.as_bytes())
            .count();
        assert_eq!(watched, 1, "{key}");
        let expected = usize::from(key == "kerno_test:readonly");
        assert_eq!(
            sets, expected,
            "{key}: queued once, and only on the replica"
        );
    }
    assert_eq!(
        fake.sent("EXEC").len(),
        1,
        "only the replica's transaction reached EXEC"
    );
}

/// D-181: the console keeps at most [`crate::redis::console::KEPT_ITEMS`]
/// items and [`crate::redis::console::KEPT_BYTES`] bytes of a reply, says
/// when it cut one and what to do, and copies what it kept; a reply under
/// the bound is kept whole. On a fake server: a list of 1,000,000 items and a
/// string of 24 MiB. Seen failing with the bound taken out (the million
/// items kept and copied).
#[gpui_kit::test]
fn the_console_keeps_a_bounded_reply(cx: &mut TestAppContext) {
    use crate::redis::console::{KEPT_BYTES, KEPT_ITEMS};
    let fake = Fake::start(|command| {
        let key = command.get(1).map(Vec::as_slice);
        match (command[0].to_ascii_uppercase().as_slice(), key) {
            (b"LRANGE", Some(b"kerno_test:million")) => {
                Some(resp_array((0..1_000_000).map(|_| resp_bulk(b"v"))))
            }
            (b"LRANGE", _) => Some(resp_array((0..1000).map(|_| resp_bulk(b"v")))),
            (b"GET", _) => Some(resp_bulk(&vec![b'x'; 24 << 20])),
            _ => None,
        }
    });
    let app = connected_redis(cx, fake.config(true), "any");
    let tab = open_console(&app, cx, 0);
    run_lines(
        &app,
        cx,
        &tab,
        &[
            "LRANGE kerno_test:million 0 -1",
            "GET kerno_test:large",
            "LRANGE kerno_test:small 0 -1",
        ],
    );
    let done = outcomes(cx, &tab);
    match &done[0].1 {
        Outcome::Reply(RespValue::Array(items)) => assert_eq!(items.len(), KEPT_ITEMS),
        other => panic!("{other:?}"),
    }
    match &done[1].1 {
        Outcome::Reply(RespValue::Bulk(bytes)) => assert_eq!(bytes.len(), KEPT_BYTES),
        other => panic!("{other:?}"),
    }
    match &done[2].1 {
        Outcome::Reply(RespValue::Array(items)) => assert_eq!(items.len(), 1000),
        other => panic!("{other:?}"),
    }
    let cut =
        |at: usize, cx: &mut TestAppContext| cx.update(|cx| tab.read(cx).blocks[at].cut.clone());
    let said = cut(0, cx).expect("the list said cut");
    assert!(said.contains("1,000,000 items"), "{said}");
    assert!(said.contains("narrow the command"), "{said}");
    assert!(paints(&app, cx, &said));
    assert!(cut(1, cx).expect("the string said cut").contains("24 MB"));
    assert_eq!(cut(2, cx), None);
    let copied = cx.update(|cx| tab.read(cx).copy_text(0, &[], CopyAs::Text).unwrap());
    // Its summary line, then each item kept.
    assert_eq!(copied.lines().count(), 1 + KEPT_ITEMS);
}

/// D-181, the coordinator's review of the bound: a reply wrapped in RESP3
/// attributes (`|`) is cut as any other, its attributes and its reply
/// counted; an error line of 10 MiB answering a command is kept to its
/// first 2,048 bytes, in the block and in the history. Seen failing before
/// the fix: the attribute passed whole (`other => other`), and the error was
/// kept and recorded whole.
#[gpui_kit::test]
fn a_wrapped_reply_and_a_long_error_are_bounded(cx: &mut TestAppContext) {
    use crate::redis::console::KEPT_ITEMS;
    use kerno_core::keyvalue::ERROR_TEXT;
    let fake = Fake::start(|command| {
        let key = command.get(1).map(Vec::as_slice);
        match (command[0].to_ascii_uppercase().as_slice(), key) {
            (b"HGETALL", Some(b"kerno_test:wrapped")) => Some(
                [
                    b"|1\r\n+note\r\n+wrapped\r\n".to_vec(),
                    resp_array((0..1_000_000).map(|_| resp_bulk(b"v"))),
                ]
                .concat(),
            ),
            (b"STRLEN", Some(b"kerno_test:error")) => {
                Some([b"-ERR ".to_vec(), vec![b'x'; 10 << 20], b"\r\n".to_vec()].concat())
            }
            _ => None,
        }
    });
    let app = connected_redis(cx, fake.config(true), "any");
    let tab = open_console(&app, cx, 0);
    app.step(cx, |_, cx| {
        tab.update(cx, |tab, _| tab.continue_on_error = true)
    });
    run_lines(
        &app,
        cx,
        &tab,
        &["HGETALL kerno_test:wrapped", "STRLEN kerno_test:error"],
    );
    let done = outcomes(cx, &tab);
    let held = |value: &RespValue| match value {
        RespValue::Attribute { data, .. } => data.items().map_or(0, <[RespValue]>::len),
        RespValue::Array(items) => items.len(),
        other => panic!("{other:?}"),
    };
    match &done[0].1 {
        Outcome::Reply(value) => assert!(held(value) < KEPT_ITEMS, "{}", held(value)),
        other => panic!("{other:?}"),
    }
    assert!(cx.update(|cx| tab.read(cx).blocks[0].cut.is_some()));
    match &done[1].1 {
        Outcome::Failed { message, .. } => {
            assert!(message.len() < ERROR_TEXT + 200, "{} bytes", message.len());
            assert!(message.contains("more bytes"), "{}", &message[..100]);
        }
        other => panic!("{other:?}"),
    }
    let (storage, id) = (app.storage.clone(), id_of(&app, cx));
    app.wait_until(cx, "the history", |_, _| {
        storage.history(Some(&id), "", 10).unwrap().len() >= 2
    });
    for entry in storage.history(Some(&id), "", 10).unwrap() {
        let error = entry.error.unwrap_or_default();
        assert!(error.len() < ERROR_TEXT + 200, "{} bytes", error.len());
    }
}

/// D-181: 10,000 lines queued in a console's `MULTI` are kept in the
/// console, not sent; `EXEC` asks once with all of them (the confirmation
/// says how many lines lie below), and the yes sends them in one
/// transaction, each once. On a fake server, read-write; the time each step
/// takes is printed. D-184: a frame draws at most
/// [`crate::redis::console::BLOCKS_SHOWN`] lines' blocks, the earlier ones
/// said and offered: the bound is a count of blocks painted (a time bound
/// would flake under the load of the shared machine); a frame took 350 ms
/// with the 10,002 blocks drawn (debug). Seen failing with every block drawn
/// (10,000 painted).
#[gpui_kit::test]
fn ten_thousand_queued_lines_ask_once_and_are_sent_once(cx: &mut TestAppContext) {
    let fake = Fake::start(|command| {
        command[0]
            .eq_ignore_ascii_case(b"EXEC")
            .then(|| resp_array((0..10_000).map(|_| b"+OK\r\n".to_vec())))
    });
    let app = connected_redis(cx, fake.config(false), "any");
    let tab = open_console(&app, cx, 0);
    let lines: Vec<String> = std::iter::once("MULTI".to_string())
        .chain((0..10_000).map(|at| format!("SET kerno_test:queued:{at} v")))
        .chain(std::iter::once("EXEC".to_string()))
        .collect();
    let started = std::time::Instant::now();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    start_lines(&app, cx, &tab, &refs);
    app.wait_until(cx, "the ask", |app, cx| app.has(cx, "sql-confirm"));
    println!("queued and asked in {:?}", started.elapsed());
    let queued_painted = |app: &Fixture, cx: &mut TestAppContext| {
        let started = std::time::Instant::now();
        let count = app.step(cx, |window, _| {
            (gpui_kit::base::test_support::texts(window).into_iter())
                .filter(|text| text.text().starts_with("Queued: sent with EXEC"))
                .count()
        });
        println!("a frame in {:?}", started.elapsed());
        count
    };
    let drawn = queued_painted(&app, cx);
    assert!(
        (1..=crate::redis::console::BLOCKS_SHOWN).contains(&drawn),
        "{drawn}"
    );
    assert!(app.has(cx, "console-earlier"));
    assert!(fake.sent("SET").is_empty(), "nothing sent before the yes");
    assert!(paints(&app, cx, "more lines below"));
    let started = std::time::Instant::now();
    app.click(cx, "sql-confirm");
    wait_run(&app, cx, &tab, "the transaction");
    println!("sent and answered in {:?}", started.elapsed());
    let drawn = queued_painted(&app, cx);
    assert!(drawn < crate::redis::console::BLOCKS_SHOWN, "{drawn}");
    // Show earlier lines (its button, at the top of the results): as many
    // again.
    app.step(cx, |_, cx| tab.update(cx, |tab, cx| tab.show_earlier(cx)));
    let drawn = queued_painted(&app, cx);
    assert!(drawn <= 2 * crate::redis::console::BLOCKS_SHOWN, "{drawn}");
    assert!(drawn > crate::redis::console::BLOCKS_SHOWN, "{drawn}");
    assert_eq!(fake.sent("SET").len(), 10_000);
    assert_eq!(fake.sent("MULTI").len(), 1);
    assert_eq!(fake.sent("EXEC").len(), 1);
    match &outcomes(cx, &tab).last().unwrap().1 {
        Outcome::Reply(RespValue::Array(replies)) => assert_eq!(replies.len(), 10_000),
        other => panic!("{other:?}"),
    }
}

/// D-181 (D-180's "not done"): on a read-only connection nothing the user
/// can reach sends a write. On a fake server whose every command is
/// recorded: three writes pasted into the console and run (refused, each
/// said); then every command of a Redis connection's palette dispatched and
/// every default shortcut of the app pressed, once with the console active
/// and focused and once with a key tab, each followed by Enter (a dialog's
/// default) and Escape twice. Left out: quitting, the read-only switch
/// itself (the user's own way to write), deleting or disconnecting the
/// connection (the rest would run on nothing), and the commands that open
/// the system's file panels or reveal a file. The server received no
/// command on Kerno's list of writers, and the sweep ran the console's
/// lines again, each refused. Seen failing: with the read-only door open
/// the paste asks instead of refusing; with the tabs not made active the
/// sweep ran nothing (it was then checking nothing). With every read-only
/// check open, the sweep still sends no write: a write waits for a yes,
/// and Enter on the confirmation declines. Held: nothing to fix.
#[gpui_kit::test]
fn a_read_only_connection_sends_no_write_from_any_key_or_command(cx: &mut TestAppContext) {
    let fake = Fake::start(|command| {
        let verb = String::from_utf8_lossy(&command[0]).to_ascii_uppercase();
        Some(match verb.as_str() {
            "TYPE" => b"+string\r\n".to_vec(),
            "PTTL" => resp_int(-1),
            "OBJECT" | "MEMORY" => b"_\r\n".to_vec(),
            "STRLEN" => resp_int(4),
            "GETRANGE" | "GET" => resp_bulk(b"read"),
            "SCAN" => [
                b"*2\r\n".to_vec(),
                resp_bulk(b"0"),
                resp_array([resp_bulk(b"kerno_test:key")]),
            ]
            .concat(),
            _ => return None,
        })
    });
    let app = connected_redis(cx, fake.config(true), "any");
    let tab = open_console(&app, cx, 0);
    app.step(cx, |_, cx| {
        tab.update(cx, |tab, _| tab.continue_on_error = true)
    });
    // The tab made active by its entity: a command may have opened another
    // console or split this one, and a run goes to the active console.
    let activate = |app: &Fixture, cx: &mut TestAppContext, id: gpui_kit::EntityId| {
        app.step(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let index = workspace.index_of(id).expect("the tab is open");
                workspace.activate_tab(index, window, cx)
            })
        });
    };
    let focus_console = |app: &Fixture, cx: &mut TestAppContext| {
        activate(app, cx, tab.entity_id());
        app.step(cx, |window, cx| {
            let editor = tab.read(cx).editor().clone();
            let focus = editor.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        })
    };
    // Paste, then Run all.
    focus_console(&app, cx);
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
        "SET kerno_test:pasted 1\nDEL kerno_test:key\nFLUSHALL".into(),
    ));
    app.press(cx, &["secondary-v"]);
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.run_all(window, cx))
    });
    wait_run(&app, cx, &tab, "the pasted lines");
    let done = outcomes(cx, &tab);
    assert_eq!(done.len(), 3, "{done:?}");
    for (line, outcome) in &done {
        assert!(
            matches!(outcome, Outcome::Refused(why) if why.ends_with(READ_ONLY)),
            "{line}: {outcome:?}"
        );
    }
    let key = open_key(&app, cx, 0, b"kerno_test:key");
    let focus_key = |app: &Fixture, cx: &mut TestAppContext| {
        activate(app, cx, key.entity_id());
        app.step(cx, |window, cx| {
            let focus = key.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        })
    };
    let left_out = |id: &str| {
        matches!(
            id,
            "quit"
                | "toggle_read_only"
                | "delete_connection"
                | "disconnect_all"
                | "disconnect_folder"
                | "disconnect_other_connections"
                | "disconnect_tab_connection"
                | "open_keymap_file"
                | "open_sql_file"
                | "open_sql_file_on_connection"
                | "save_file"
                | "save_file_as"
                | "import_connections"
                | "import_from_dbeaver"
                | "export_connections"
                | "import_csv"
                | "import_csv_into_object"
                | "export_data"
                | "export_object"
                | "export_from_query"
                | "reveal_tab_file"
                | "close_tab"
                | "close_all_tabs"
                | "close_other_tabs"
                | "close_tabs_to_the_left"
                | "close_tabs_to_the_right"
        )
    };
    let palette: Vec<&'static crate::actions::Command> =
        (crate::workspace::palette_groups_for("", &[], true).into_iter())
            .flat_map(|(_, commands)| commands)
            .filter(|command| !left_out(command.id))
            .collect();
    let keys: Vec<&'static str> = (crate::actions::COMMANDS.iter())
        .filter(|command| !left_out(command.id))
        .flat_map(|command| command.keys.iter().copied())
        .collect();
    type Focus<'a> = &'a dyn Fn(&Fixture, &mut TestAppContext);
    let surfaces: [Focus; 2] = [&focus_console, &focus_key];
    for focus in surfaces {
        for command in &palette {
            focus(&app, cx);
            app.step(cx, |window, cx| {
                window.dispatch_action((command.action)(), cx)
            });
            app.press(cx, &["enter"]);
            app.press(cx, &["escape"]);
            app.press(cx, &["escape"]);
        }
        for key in &keys {
            focus(&app, cx);
            app.press(cx, &[key]);
            app.press(cx, &["enter"]);
            app.press(cx, &["escape"]);
            app.press(cx, &["escape"]);
        }
    }
    let writes: Vec<String> = (fake.received.lock().unwrap().iter())
        .filter(|command| kerno_core::keyvalue::is_known_writer(command))
        .map(|command| kerno_core::keyvalue::cli_line(command))
        .collect();
    assert!(writes.is_empty(), "{writes:?}");
    println!(
        "{} palette commands and {} shortcuts, twice each",
        palette.len(),
        keys.len()
    );
    let verbs: std::collections::BTreeSet<String> = (fake.received.lock().unwrap().iter())
        .map(|command| String::from_utf8_lossy(&command[0]).to_ascii_uppercase())
        .collect();
    println!("the server received: {verbs:?}");
    // The sweep reached the console's runs (Run all, Run statement and
    // their keys ran its pasted lines again), each refused.
    let done = outcomes(cx, &tab);
    assert!(done.len() > 3, "the sweep ran nothing: {done:?}");
    for (line, outcome) in &done {
        assert!(
            matches!(outcome, Outcome::Refused(_)),
            "{line}: {outcome:?}"
        );
    }
}

// What D-181 left (D-184) ------------------------------------------------------------------

/// The length of the longest text the window's last frame painted.
fn longest_painted(app: &Fixture, cx: &mut TestAppContext) -> usize {
    app.step(cx, |window, _| {
        (gpui_kit::base::test_support::texts(window).into_iter())
            .map(|text| text.text().len())
            .max()
            .unwrap_or(0)
    })
}

/// D-181's "not done": a key name of 10 MiB, a server's to choose, is drawn
/// cut with the bytes left out said, in the tree, the key tab's title and
/// the delete confirmation (its explanation and its command), and no text
/// painted is longer than a few kilobytes; "Copy name" copies it whole, and
/// a declined delete sends nothing; the console's completion offers it cut
/// and inserts it whole, and a console line naming it is sent whole and
/// drawn cut. Seen failing with `label` returning the whole name (the
/// tree's label 10 MiB long), with the confirmation's lines drawn whole, and
/// with the console's line drawn whole.
#[gpui_kit::test]
fn a_key_name_of_ten_mebibytes_is_drawn_cut(cx: &mut TestAppContext) {
    const LONG: usize = 10 * 1024 * 1024;
    let name = [&b"kerno_test:"[..], &vec![b'x'; LONG]].concat();
    let scanned = name.clone();
    let fake = Fake::start(move |command| {
        let verb = String::from_utf8_lossy(&command[0]).to_ascii_uppercase();
        Some(match verb.as_str() {
            "SCAN" => scan_reply(b"0", [scanned.clone()]),
            "TYPE" => b"+string\r\n".to_vec(),
            "PTTL" => resp_int(-1),
            "OBJECT" | "MEMORY" => b"_\r\n".to_vec(),
            "STRLEN" => resp_int(4),
            "GETRANGE" | "GET" => resp_bulk(b"read"),
            _ => return None,
        })
    });
    let app = connected_redis(cx, writable(fake.config(false)), "any");
    scan_end(&app, cx, "the scan");
    app.toggle(cx, &["db0", "kerno_test:"]);
    let said = |left: usize| {
        format!(
            "… ({} bytes not shown)",
            crate::redis::tree::thousands(left as u64)
        )
    };
    // The row shows the name after its group's prefix.
    let row_said = said(LONG - crate::redis::NAME_SHOWN);
    let label = (labels(&app, cx).into_iter())
        .find(|label| label.starts_with("xxx"))
        .expect("the key's row");
    assert!(
        label.ends_with(&row_said),
        "{}",
        &label[label.len().saturating_sub(80)..]
    );
    assert!(label.len() < 2048, "{}", label.len());
    // The row is drawn, by that label.
    let path = ["db0", "kerno_test:", label.as_str()];
    app.tree_row(cx, &path);
    assert!(paints(&app, cx, &row_said));
    assert!(longest_painted(&app, cx) < 8192);
    // A key's action, as its menu entry or its key runs it.
    let on_key = |app: &Fixture, cx: &mut TestAppContext, action| {
        app.click_row(cx, &path, false);
        let navigator = navigator_of(app, cx);
        app.step(cx, |window, cx| {
            navigator.update(cx, |navigator, cx| {
                navigator.perform_on_selected(action, window, cx)
            })
        });
    };
    // Copied whole.
    on_key(&app, cx, crate::navigator::actions::Action::CopyName);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.map(|text| text.len()), Some(name.len()));
    // The tab's title.
    let tab = open_key(&app, cx, 0, &name);
    let title = cx.update(|cx| tab.read(cx).title().to_string());
    let title_said = said(name.len() - crate::redis::NAME_SHOWN);
    assert!(
        title.len() < 2048 && title.ends_with(&title_said),
        "{}",
        title.len()
    );
    assert!(longest_painted(&app, cx) < 8192);
    // The delete's confirmation, declined.
    on_key(&app, cx, crate::navigator::actions::Action::Drop);
    app.wait_until(cx, "the ask", |app, cx| app.has(cx, "sql-confirm"));
    assert!(paints(&app, cx, "bytes not shown"));
    assert!(longest_painted(&app, cx) < 8192);
    app.click(cx, "sql-cancel");
    assert!(fake.sent("UNLINK").is_empty() && fake.sent("DEL").is_empty());
    // The console: its completion offers the name cut and inserts it whole;
    // a line naming it is drawn cut above its reply.
    let tab = open_console(&app, cx, 0);
    let offered = cx.update(|cx| tab.read(cx).completions_for("GET kerno_test:", cx).1);
    let (shown, _, insert) = offered.first().expect("the key offered");
    assert!(
        shown.len() < 2048 && shown.contains("bytes not shown"),
        "{}",
        shown.len()
    );
    assert_eq!(cli_split(&format!("GET {insert}")).unwrap()[1], name);
    let line = format!("GET {}", String::from_utf8(name.clone()).unwrap());
    run_lines(&app, cx, &tab, &[line.as_str()]);
    assert_eq!(
        fake.sent("GET").last().map(|get| get[1].len()),
        Some(name.len())
    );
    assert!(paints(&app, cx, "bytes not shown"));
    assert!(longest_painted(&app, cx) < 8192);
}

/// Redis 8.12.0's own `COMMAND` reply: a fake that classifies the module
/// commands (`BF.INFO`) as that server does.
const REDIS8_TABLE: &[u8] =
    include_bytes!("../../../../tests/fixtures/redis/command.redis-8.12.0.resp3");

/// D-181's "not done": a Bloom filter's `BF.INFO` of a hostile size. A map
/// of 100,000 fields is refused in words, never held; five fields, one of
/// them 10 MiB, are drawn each cut with the bytes left out said. Seen
/// failing with the field count's check out (the 100,000 fields held and
/// shown) and with the fields drawn whole (`text_of`).
#[gpui_kit::test]
fn a_module_read_of_a_hostile_size_is_refused_or_cut(cx: &mut TestAppContext) {
    let count: i64 = std::str::from_utf8(
        &REDIS8_TABLE[1..REDIS8_TABLE.iter().position(|b| *b == b'\r').unwrap()],
    )
    .unwrap()
    .parse()
    .unwrap();
    let map = |pairs: Vec<(Vec<u8>, Vec<u8>)>| {
        let mut out = format!("%{}\r\n", pairs.len()).into_bytes();
        for (field, value) in pairs {
            out.extend(resp_bulk(&field));
            out.extend(resp_bulk(&value));
        }
        out
    };
    let fake = Fake::start(move |command| {
        let word = |at: usize| {
            (command.get(at))
                .map(|word| String::from_utf8_lossy(word).to_ascii_uppercase())
                .unwrap_or_default()
        };
        Some(match (word(0).as_str(), word(1).as_str()) {
            ("COMMAND", "") => REDIS8_TABLE.to_vec(),
            ("COMMAND", "COUNT") => resp_int(count),
            ("TYPE", _) => b"+MBbloom--\r\n".to_vec(),
            ("PTTL", _) => resp_int(-1),
            ("OBJECT", _) | ("MEMORY", _) => b"_\r\n".to_vec(),
            ("BF.INFO", "KERNO_TEST:BLOOM:WIDE") => map((0..100_000)
                .map(|at| (format!("field {at}").into_bytes(), b"1".to_vec()))
                .collect()),
            ("BF.INFO", _) => map(vec![
                (b"Capacity".to_vec(), b"100".to_vec()),
                (b"Size".to_vec(), vec![b'9'; 10 << 20]),
                (b"Number of filters".to_vec(), b"1".to_vec()),
                (b"Number of items inserted".to_vec(), b"0".to_vec()),
                (b"Expansion rate".to_vec(), b"2".to_vec()),
            ]),
            _ => return None,
        })
    });
    let app = connected_redis(cx, fake.config(true), "any");
    let (_, state) = open_key_as_is(&app, cx, b"kerno_test:bloom:wide");
    match state {
        State::Failed(why) => {
            assert!(why.contains("BF.INFO") && why.contains("100,000"), "{why}");
            assert!(why.len() < 600, "{}", why.len());
        }
        other => panic!("{other:?}"),
    }
    let (tab, state) = open_key_as_is(&app, cx, b"kerno_test:bloom");
    assert_eq!(state, State::Ready);
    match body(cx, &tab) {
        Body::Other(Ok(text)) => {
            assert!(
                text.contains("Capacity: 100"),
                "{}",
                &text[..200.min(text.len())]
            );
            assert!(text.contains("bytes not shown"), "{}", text.len());
            assert!(text.len() < 8192, "{}", text.len());
        }
        other => panic!("{:?}", std::mem::discriminant(&other)),
    }
    assert!(longest_painted(&app, cx) < 8192);
    assert_eq!(fake.sent("BF.INFO").len(), 2);
}

/// D-181's "by reading only": Kerno quits with a write's confirmation open
/// (a console line; on production with its second click armed), through
/// the app-wide Quit a dialog's keyboard reaches; the fake server received
/// no write, before and after the quit's effects ran.
#[gpui_kit::test]
fn quitting_with_a_confirmation_open_sends_nothing(cx: &mut TestAppContext) {
    let fake = Fake::start(|_| None);
    let writes = || {
        (fake.received.lock().unwrap().iter())
            .filter(|command| kerno_core::keyvalue::is_known_writer(command))
            .map(|command| kerno_core::keyvalue::cli_line(command))
            .collect::<Vec<_>>()
    };
    for environment in ["local", "production"] {
        let mut config = writable(fake.config(false));
        config.environment = environment.into();
        let app = connected_redis(cx, config, "any");
        let (window, workspace) = (app.window.into(), app.workspace.downgrade());
        cx.update(|cx| crate::workspace::handle_quit(window, workspace, cx));
        let tab = open_console(&app, cx, 0);
        start_lines(&app, cx, &tab, &["SET kerno_test:quit v"]);
        app.wait_until(cx, "the console's ask", |app, cx| {
            app.has(cx, "sql-confirm")
        });
        if environment == "production" {
            // Armed: the next click would send it.
            app.click(cx, "sql-confirm");
            assert!(app.has(cx, "sql-confirm"), "{environment}");
        }
        app.dispatch(cx, actions::Quit);
        app.wait_until(cx, "the quit", |app, cx| {
            cx.update(|cx| app.workspace.read(cx).quit_requested())
        });
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(writes().is_empty(), "{environment}: {:?}", writes());
    }
}

// The owner's tree of 2026-12-08: two key browsers one under the other -------

/// One name for three connections, as Kerno gives `user@host` to each one
/// made from a URL.
const SAME_NAME: &str = "user@localhost";

/// The owner's tree of 2026-12-08 (K90 follow-up), `None` when a server is
/// down: a connection above, then a PostgreSQL one, Valkey and Redis 8, all
/// three named alike, then one below. Those three are connected in `order`
/// (indexes of the saved connections, 1 to 3), each key browser's db0 read.
/// Gives the saved connections' ids.
pub(super) fn two_redis_scene(
    cx: &mut TestAppContext,
    order: &[usize],
) -> Option<(Fixture, Vec<String>)> {
    let targets = testing::redis_targets();
    if targets.len() < 2 || !testing::available(Engine::Postgres) {
        return None;
    }
    let named = |name: &str, config: ConnectionConfig| ConnectionConfig {
        name: name.into(),
        ..config
    };
    let configs = [
        named("above", testing::config(Engine::Postgres)),
        named(SAME_NAME, testing::config(Engine::Postgres)),
        named(SAME_NAME, redis_config(&targets[0], "kerno")),
        named(SAME_NAME, redis_config(&targets[1], "kerno")),
        named("below", testing::config(Engine::Postgres)),
    ];
    let storage = memory_storage();
    let ids: Vec<String> = (configs.iter())
        .map(|config| storage.save_connection(None, config).unwrap())
        .collect();
    let app = open(cx, storage);
    let secrets = cx.update(|cx| AppState::get(cx).secrets.clone());
    for id in &ids {
        kerno_core::secrets::save_secrets(secrets.as_ref(), id, &testing::secrets()).unwrap();
    }
    for &index in order {
        app.open_connection_row(cx, index);
        app.wait_until(cx, "the connection", |app, cx| {
            matches!(app.status(cx, index), Status::Connected { .. })
        });
    }
    let navigator = navigator_of(&app, cx);
    app.wait_until(cx, "the trees", |_, cx| {
        cx.update(|cx| {
            let navigator = navigator.read(cx);
            order.iter().all(|&at| !navigator.settling(&ids[at]))
                && [2, 3].iter().all(|&at| {
                    (navigator.redis_tree(&ids[at])).is_some_and(|tree| {
                        tree.database(0)
                            .is_some_and(|db| db.scan.pages > 0 && db.scan.running.is_none())
                    })
                })
        })
    });
    Some((app, ids))
}

/// Every row of the sidebar's tree: id, depth, label.
fn entries(app: &Fixture, cx: &mut TestAppContext) -> Vec<(String, usize, String)> {
    let navigator = navigator_of(app, cx);
    cx.update(|cx| navigator.read(cx).entries(cx))
}

/// What a row of the sidebar's tree painted, scrolled into view.
#[derive(Debug, Clone)]
struct Painted {
    bounds: Bounds<gpui_kit::Pixels>,
    /// The test texts painted inside it.
    texts: Vec<String>,
    /// A "Load more" button is painted inside it.
    load_more: bool,
}

/// Each row of the sidebar's tree as it paints once scrolled into view,
/// page by page; `None` for a row painted nowhere in the tree's area.
fn painted_rows(app: &Fixture, cx: &mut TestAppContext) -> Vec<Option<Painted>> {
    use gpui_kit::base::test_support::texts;
    let navigator = navigator_of(app, cx);
    let count = entries(app, cx).len();
    let mut rows: Vec<Option<Painted>> = vec![None; count];
    let mut next = 0;
    while next < count {
        cx.update(|cx| navigator.update(cx, |navigator, cx| navigator.scroll_to_row(next, cx)));
        app.step(cx, |_, _| ());
        let frame = app.step(cx, |window, _| {
            let area = window.find("navigator-tree").bounds();
            // Whole, top to bottom, in the tree's area.
            let inside = |bounds: &Bounds<gpui_kit::Pixels>| {
                bounds.top() >= area.top() && bounds.bottom() <= area.bottom()
            };
            let texts: Vec<_> = (texts(window).into_iter())
                .filter(|text| text.visible())
                .collect();
            let buttons: Vec<_> = (0..16usize)
                .flat_map(|db| {
                    window
                        .within("navigator-tree")
                        .find_all(("redis-load-more", db))
                })
                .filter(|button| button.visible())
                .collect();
            (0..count)
                .filter_map(|index| {
                    let row = window.within("navigator-tree").try_find(index)?;
                    let bounds = row.bounds();
                    if !row.visible() || !inside(&bounds) {
                        return None;
                    }
                    let holds = |other: Bounds<gpui_kit::Pixels>| bounds.contains(&other.center());
                    let painted = Painted {
                        bounds,
                        texts: (texts.iter())
                            .filter(|text| holds(text.bounds()))
                            .map(|text| text.text().to_string())
                            .collect(),
                        load_more: buttons.iter().any(|button| holds(button.bounds())),
                    };
                    Some((index, painted))
                })
                .collect::<Vec<_>>()
        });
        for (index, painted) in frame {
            rows[index] = Some(painted);
        }
        next = (next + 1..count)
            .find(|&index| rows[index].is_none())
            .unwrap_or(count);
    }
    rows
}

/// Checks that the sidebar's tree holds and paints the owner's tree whole:
/// each connection's rows right under it, each key browser's 16 databases
/// in order, and every row painted in its place once scrolled to, a key
/// browser's with its words ("Load more" a button). `what` names the case.
fn assert_whole(app: &Fixture, cx: &mut TestAppContext, ids: &[String], what: &str) {
    use crate::navigator::model::{RowId, connection_row, parse_row};
    use crate::redis::tree::{Row, parse};
    let rows = entries(app, cx);
    let outline: Vec<String> = (rows.iter())
        .map(|(_, depth, label)| format!("{}{label}", "  ".repeat(*depth)))
        .collect();
    let tops: Vec<usize> = (ids.iter())
        .map(|id| {
            let row = connection_row(id);
            (rows.iter().position(|(of, ..)| *of == row))
                .unwrap_or_else(|| panic!("{what}: no row for {id} in {outline:#?}"))
        })
        .collect();
    assert!(tops.is_sorted(), "{what}: {outline:#?}");
    for (index, id) in ids.iter().enumerate() {
        // Its rows, all of them its own, up to the next connection.
        let end = tops.get(index + 1).copied().unwrap_or(rows.len());
        let own = format!("{}\u{1e}", connection_row(id));
        for (row, depth, label) in &rows[tops[index] + 1..end] {
            assert!(
                row.starts_with(&own) && *depth > 0,
                "{what}: {label:?} under connection {index}: {outline:#?}"
            );
        }
        if index == 2 || index == 3 {
            let databases: Vec<&str> = (rows[tops[index] + 1..end].iter())
                .filter(|(_, depth, _)| *depth == 1)
                .map(|(.., label)| label.as_str())
                .collect();
            let expected: Vec<String> = (0..16).map(|db| format!("db{db}")).collect();
            assert_eq!(databases, expected, "{what}: connection {index}");
        }
    }
    let painted = painted_rows(app, cx);
    for (index, (row, _, label)) in rows.iter().enumerate() {
        let Some(painted) = &painted[index] else {
            panic!("{what}: row {index} {label:?} painted nowhere; {outline:#?}");
        };
        let Some(RowId::Object { connection, local }) = parse_row(row) else {
            continue;
        };
        if label.is_empty() || !ids[2..4].iter().any(|id| id == connection) {
            continue;
        }
        match parse(local) {
            Some(Row::More(_)) => assert!(
                painted.load_more,
                "{what}: row {index} {label:?} paints no button: {painted:?}"
            ),
            _ => assert!(
                painted.texts.contains(label),
                "{what}: row {index} {label:?} paints {painted:?}"
            ),
        }
    }
    // One under the other, each in a slot of the same height.
    let slots: Vec<_> = painted.iter().flatten().map(|row| row.bounds).collect();
    for pair in slots.windows(2) {
        assert!(
            pair[0].size.height == pair[1].size.height,
            "{what}: rows of two heights: {pair:?}"
        );
    }
}

/// The owner's report of 2026-12-08 (K90 follow-up): two key browsers
/// one under the other (Valkey and Redis 8), named as a third connection of
/// another engine, between two other rows, opened in either order and
/// closed and opened again: the tree holds each connection's rows under it
/// and paints every row once scrolled to, the "Load more" under "… keys
/// seen so far" included. Seen failing with the Load more row's id built
/// by hand again (`line:more␟0`, which `tree::parse` cannot read): that row
/// painted nothing, the empty gap he saw under the line.
#[gpui_kit::test]
fn two_key_browsers_one_under_the_other_paint_every_row(cx: &mut TestAppContext) {
    let _servers = shared();
    for order in [[1, 2, 3], [1, 3, 2]] {
        let Some((app, ids)) = two_redis_scene(cx, &order) else {
            return;
        };
        let what = format!("opened in the order {order:?}");
        assert_whole(&app, cx, &ids, &what);
        // Closed and opened again, as the owner's first one was.
        let navigator = navigator_of(&app, cx);
        for index in [2, 3] {
            app.step(cx, |_, cx| {
                let row = crate::navigator::model::connection_row(&ids[index]);
                navigator.update(cx, |navigator, cx| navigator.set_open(&row, false, cx));
            });
            app.open_connection_row(cx, index);
        }
        assert_whole(&app, cx, &ids, &format!("{what}, closed and opened again"));
    }
}

/// Whether the second key browser's connection row is painted whole in the
/// sidebar's tree.
fn second_shown(app: &Fixture, cx: &mut TestAppContext) -> bool {
    app.step(cx, |window, _| {
        let area = window.find("navigator-tree").bounds();
        window
            .within("navigator")
            .try_find(("connection-name", 3usize))
            .is_some_and(|name| {
                let bounds = name.bounds();
                name.visible() && bounds.top() >= area.top() && bounds.bottom() <= area.bottom()
            })
    })
}

/// The owner's report of 2026-12-08, the second connection gone: a key
/// browser read again (Refresh, a reconnection) is put back where the user
/// was (K77), and that put-back never ended for a Redis connection, so every
/// change of the sidebar (each page of a scan among them) scrolled the tree
/// back to where it was then. Scrolled down to the second key browser, the
/// user saw it leave at the next page. Seen failing with
/// `set_redis_loaded` not ending the put-back (the second connection's
/// row scrolled away by a page of its own scan, the first still "settling").
#[gpui_kit::test]
fn a_key_browser_read_again_leaves_the_scroll_to_the_user(cx: &mut TestAppContext) {
    let _servers = shared();
    let Some((app, ids)) = two_redis_scene(cx, &[1, 2, 3]) else {
        return;
    };
    let navigator = navigator_of(&app, cx);
    let read = |cx: &mut TestAppContext, at: usize, pages: u64| {
        cx.update(|cx| {
            (navigator.read(cx).redis_tree(&ids[at])).is_some_and(|tree| {
                (tree.database(0))
                    .is_some_and(|db| db.scan.pages >= pages && db.scan.running.is_none())
            })
        })
    };
    let wheel = |cx: &mut TestAppContext, y: f32| {
        let offset = gpui_kit::point(px(0.), px(y));
        cx.update(|cx| navigator.read(cx).set_scroll_offset(offset, cx));
        app.step(cx, |_, _| ());
    };
    // At the top of the tree, the first key browser is read again, as its
    // Refresh does: the second is out of view.
    wheel(cx, 0.);
    app.step(cx, |_, cx| {
        navigator.update(cx, |navigator, cx| navigator.reload(&ids[2], cx))
    });
    app.wait_until(cx, "the first read again", |_, cx| read(cx, 2, 1));
    assert!(!second_shown(&app, cx), "the second below the view");
    // The user scrolls down to the second one, as a wheel does: in the
    // middle of the view, short of the list's end (where a row less while
    // a page is read would pull the list back by one).
    let second = entries(&app, cx)
        .iter()
        .position(|(id, ..)| *id == crate::navigator::model::connection_row(&ids[3]))
        .expect("the second's row");
    wheel(cx, 300. - (second as f32) * 24.);
    assert!(second_shown(&app, cx), "scrolled to the second");
    let scrolled = cx.update(|cx| navigator.read(cx).scroll_offset(cx));
    // A page of its scan comes in: the sidebar changes.
    app.step(cx, |_, cx| {
        navigator.update(cx, |navigator, cx| {
            navigator.redis_load_more(&ids[3], 0, cx)
        })
    });
    app.wait_until(cx, "the second's next page", |_, cx| read(cx, 3, 2));
    app.step(cx, |_, _| ());
    let now = cx.update(|cx| navigator.read(cx).scroll_offset(cx));
    assert_eq!(now, scrolled, "the tree scrolled by itself");
    assert!(second_shown(&app, cx), "the second left the view");
    assert!(!cx.update(|cx| navigator.read(cx).settling(&ids[2])));
}
