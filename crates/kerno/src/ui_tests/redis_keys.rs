//! The Keys tab of a Redis or Valkey database (K90 R7, D-192), against both
//! test servers (`redis_targets()`). Database 0, 1 and 5 are only read (the
//! seed's keys); every key a test writes is `kerno_test:keys:*` in database
//! [`REDIS_SCRATCH_DB`], removed at the end.

use kerno_core::keyvalue::{KeyKind, RespValue};
use kerno_core::testing::{self, REDIS_SCRATCH_DB};

use super::redis::{
    Scratch, body, connected_redis, connected_redis_by_hand, exists, id_of, on_scratch,
    redis_config, review, server_of, shared, wait_key, writable,
};
use super::tool_wizards::paints;
use super::*;
use crate::redis::browse::KeyEdit;
use crate::redis::key_tab::{Body, KeyTab};
use crate::redis::keys_tab::{KeysTab, NOT_OPEN, SEARCH_PAUSE, STEP_PAUSE};
use crate::redis::record::{self, Sent};

fn target_of(app: &Fixture, cx: &mut TestAppContext, db: u32) -> Target {
    Target {
        connection: id_of(app, cx),
        database: Some(db.to_string()),
        schema: None,
    }
}

/// The Keys tab of `db`, as the database's double click opens it, its
/// first keys read.
fn open_keys(app: &Fixture, cx: &mut TestAppContext, db: u32) -> Entity<KeysTab> {
    let target = target_of(app, cx, db);
    let tab = app.step(cx, |window, cx| {
        app.workspace.update(cx, |workspace, cx| {
            workspace.open_redis_keys(target, window, cx)
        })
    });
    wait_read(app, cx, &tab, "the keys");
    tab
}

/// Waits until the tab's scan read a page and stopped, without an error.
fn wait_read(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<KeysTab>, what: &str) {
    app.wait_until(cx, what, |_, cx| {
        cx.update(|cx| {
            let scan = &tab.read(cx).list.scan;
            assert!(scan.error.is_none(), "{what}: {:?}", scan.error);
            scan.pages > 0 && scan.running.is_none()
        })
    });
}

fn keys_tabs(app: &Fixture, cx: &mut TestAppContext) -> Vec<Entity<KeysTab>> {
    cx.update(|cx| app.workspace.read(cx).redis_keys_tabs())
}

fn rows(cx: &mut TestAppContext, tab: &Entity<KeysTab>) -> Vec<Vec<u8>> {
    cx.update(|cx| tab.read(cx).list.rows().to_vec())
}

fn count_line(cx: &mut TestAppContext, tab: &Entity<KeysTab>) -> String {
    cx.update(|cx| tab.read(cx).list.count_line())
}

fn value(cx: &mut TestAppContext, tab: &Entity<KeysTab>) -> Option<Entity<KeyTab>> {
    cx.update(|cx| tab.read(cx).value().cloned())
}

/// Waits until the value pane shows `name`, read.
fn wait_shown(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<KeysTab>, name: &[u8]) {
    let what = String::from_utf8_lossy(name).to_string();
    app.wait_until(cx, &what, |_, cx| {
        value(cx, tab).is_some_and(|value| cx.update(|cx| value.read(cx).name() == name))
    });
    let value = value(cx, tab).expect("a value pane");
    wait_key(app, cx, &value, &what);
}

/// Replaces the search's text (⌘F selects it) and lets its pause pass.
fn search(app: &Fixture, cx: &mut TestAppContext, tab: &Entity<KeysTab>, text: &str) {
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.focus_search(window, cx))
    });
    app.type_text(cx, text);
    cx.executor().advance_clock(SEARCH_PAUSE);
    cx.run_until_parked();
    wait_read(app, cx, tab, text);
}

/// The commands sent to `server` after the first `from` entries of the
/// recorder that name `needle` in an argument.
fn sent_since(from: usize, server: &str, needle: &[u8]) -> Vec<Sent> {
    record::all()
        .into_iter()
        .skip(from)
        .filter(|sent| match sent {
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
        .collect()
}

/// The plan's R7 opening: a double click on a database opens its Keys tab,
/// a second one shows the same tab; the tab lists the seed's keys of db1
/// with their types and the expiry; the connection's "Browse keys" opens
/// its own database's tab; the status bar says the database and the
/// read-only switch. Seen failing: the database row's double click left to
/// expand it (`redis_open_row` without its `Row::Database` arm): no tab.
#[gpui_kit::test]
fn a_double_click_on_a_database_opens_its_keys_once(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let double_click = |cx: &mut TestAppContext| {
            let row = app.tree_row(cx, &["db1"]);
            app.step(cx, |window, cx| {
                window.within("navigator").double_click(("node", row), cx)
            });
        };
        double_click(cx);
        let tabs = keys_tabs(&app, cx);
        assert_eq!(tabs.len(), 1, "{name}");
        let tab = tabs[0].clone();
        wait_read(&app, cx, &tab, name);
        assert!(app.titles(cx).contains(&"db1 · Keys".to_string()), "{name}");
        assert_eq!(
            rows(cx, &tab),
            [&b"db1:greeting"[..], b"db1:settings", b"db1:ttl:token"],
            "{name}"
        );
        cx.update(|cx| {
            let list = &tab.read(cx).list;
            assert_eq!(list.key(b"db1:greeting").unwrap().kind, KeyKind::String);
            assert_eq!(list.key(b"db1:settings").unwrap().kind, KeyKind::Hash);
            assert!(
                list.key(b"db1:ttl:token").unwrap().ttl_ms.is_some(),
                "{name}"
            );
            assert!(
                list.key(b"db1:greeting").unwrap().ttl_ms.is_none(),
                "{name}"
            );
        });
        assert_eq!(count_line(cx, &tab), "Scan complete: 3 keys", "{name}");
        assert!(paints(&app, cx, "db1:settings"), "{name}: drawn");
        assert!(app.has(cx, "redis-keys-choose"), "{name}");
        let status = app.status_bar(cx);
        for said in ["db1", "read-only"] {
            assert!(
                status.iter().any(|s| s.contains(said)),
                "{name}: {status:?}"
            );
        }
        // A second double click shows the same tab.
        let count = app.titles(cx).len();
        double_click(cx);
        assert_eq!(keys_tabs(&app, cx).len(), 1, "{name}");
        assert_eq!(app.titles(cx).len(), count, "{name}");
        // The connection's menu: its own database's keys.
        let id = id_of(&app, cx);
        app.sidebar_does(cx, Subject::Connection(id), SidebarAction::BrowseKeys);
        assert!(app.titles(cx).contains(&"db0 · Keys".to_string()), "{name}");
        assert_eq!(keys_tabs(&app, cx).len(), 2, "{name}");
    }
}

/// The plan's R7: a connect by hand with no tab of the connection open
/// opens its database's Keys tab, once; a connect that is not by hand (as
/// an automatic reconnect or the restore makes) opens nothing. Seen
/// failing: `take_by_hand` answering yes for every connect (the plain
/// connect opened a tab).
#[gpui_kit::test]
fn a_connect_by_hand_opens_the_default_database_s_keys(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let config = redis_config(&target, "kerno");
        let app = connected_redis_by_hand(cx, config, testing::DB_PASSWORD, true);
        app.wait_until(cx, "the Keys tab", |app, cx| keys_tabs(app, cx).len() == 1);
        assert_eq!(app.titles(cx), ["db0 · Keys"], "{name}");
        let id = id_of(&app, cx);
        let reconnect = |cx: &mut TestAppContext, by_hand: bool| {
            app.step(cx, |_, cx| {
                app.connections.update(cx, |connections, cx| {
                    connections.disconnect(&id, cx);
                    match by_hand {
                        true => connections.connect_by_hand(&id, cx),
                        false => connections.connect(&id, cx),
                    }
                })
            });
            app.wait_until(cx, "the connection", |app, cx| {
                matches!(app.status(cx, 0), Status::Connected { .. })
            });
        };
        // With its tab open: no second one.
        reconnect(cx, true);
        assert_eq!(app.titles(cx), ["db0 · Keys"], "{name}");
        // Closed, then a connect not by hand: nothing opens.
        app.press(cx, &["secondary-w"]);
        assert!(app.titles(cx).is_empty(), "{name}");
        reconnect(cx, false);
        assert!(app.titles(cx).is_empty(), "{name}");
        // By hand again: the tab, once.
        reconnect(cx, true);
        assert_eq!(app.titles(cx), ["db0 · Keys"], "{name}");
    }
}

/// The plan's R7 right pane: a click shows the hash; Up shows the key
/// above after the arrows' pause; two fast Downs read only the last key
/// (nothing sent for the one passed over); Enter and a double click open
/// the key in its own tab. Seen failing: the arrows choosing at once
/// (`soon` ignored): `db1:settings` was read on the way down.
#[gpui_kit::test]
fn a_click_and_the_arrows_show_a_key_and_fast_arrows_read_once(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, 1);
        assert!(value(cx, &tab).is_none(), "{name}");
        app.click(cx, ("redis-keys-row", 1usize));
        wait_shown(&app, cx, &tab, b"db1:settings");
        let shown = value(cx, &tab).unwrap();
        match body(cx, &shown) {
            Body::Pairs(pairs) => assert!(
                pairs.contains(&(b"theme".to_vec(), b"dark".to_vec())),
                "{name}: {pairs:?}"
            ),
            other => panic!("{name}: {other:?}"),
        }
        assert!(
            app.has(cx, "redis-key-name"),
            "{name}: the value pane drawn"
        );
        // Up, after the pause.
        app.press(cx, &["up"]);
        cx.executor().advance_clock(STEP_PAUSE);
        wait_shown(&app, cx, &tab, b"db1:greeting");
        let shown = value(cx, &tab).unwrap();
        match body(cx, &shown) {
            Body::String { bytes, .. } => assert_eq!(bytes, b"hello from database 1"),
            other => panic!("{name}: {other:?}"),
        }
        // Two fast Downs: one read, of the last.
        let from = record::all().len();
        app.press(cx, &["down", "down"]);
        cx.executor().advance_clock(STEP_PAUSE);
        wait_shown(&app, cx, &tab, b"db1:ttl:token");
        assert_eq!(
            sent_since(from, server, b"db1:settings"),
            Vec::<Sent>::new(),
            "{name}"
        );
        assert!(
            !sent_since(from, server, b"db1:ttl:token").is_empty(),
            "{name}"
        );
        // Enter opens the key in its own tab; a double click another.
        app.press(cx, &["enter"]);
        let names = |cx: &mut TestAppContext| -> Vec<Vec<u8>> {
            cx.update(|cx| {
                (app.workspace.read(cx).redis_key_tabs().iter())
                    .map(|tab| tab.read(cx).name().to_vec())
                    .collect()
            })
        };
        assert_eq!(names(cx), [b"db1:ttl:token".to_vec()], "{name}");
        // The Keys tab shown again: the same one.
        assert_eq!(open_keys(&app, cx, 1), tab, "{name}");
        app.step(cx, |window, cx| {
            window.double_click(("redis-keys-row", 0usize), cx)
        });
        assert_eq!(
            names(cx),
            [b"db1:ttl:token".to_vec(), b"db1:greeting".to_vec()],
            "{name}"
        );
    }
}

/// The plan's R7 left pane: the search goes to the server as `SCAN …
/// MATCH`, the Hash chip as `SCAN … TYPE hash` (only hashes listed); a
/// search nothing matches is said back with a way out. Seen failing: the
/// list's `kind()` answering `None` (no `TYPE` sent, strings listed), and
/// `pattern()` answering `None` (no `MATCH` sent).
#[gpui_kit::test]
fn the_search_sends_match_and_a_chip_sends_type(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, 0);
        let from = record::all().len();
        search(&app, cx, &tab, "kerno:hash:");
        let matched = sent_since(from, server, b"kerno:hash:");
        assert!(
            matched
                .iter()
                .any(|sent| matches!(sent, Sent::Command(_, args)
                if args[0] == b"SCAN" && args.iter().any(|arg| arg == b"MATCH"))),
            "{name}: {matched:?}"
        );
        let listed = rows(cx, &tab);
        assert!(listed.contains(&b"kerno:hash:user".to_vec()), "{name}");
        assert!(
            listed.iter().all(|row| row.starts_with(b"kerno:hash:")),
            "{name}"
        );
        // The Hash chip, on a wider search.
        search(&app, cx, &tab, "kerno:");
        let from = record::all().len();
        app.click(cx, ("redis-keys-chip", 2usize));
        wait_read(&app, cx, &tab, "the hashes");
        let typed = record::all().into_iter().skip(from).any(|sent| {
            matches!(&sent, Sent::Command(to, args) if to == server
                && args[0] == b"SCAN"
                && args.ends_with(&[b"TYPE".to_vec(), b"hash".to_vec()]))
        });
        assert!(typed, "{name}: SCAN … TYPE hash sent");
        let listed = rows(cx, &tab);
        assert!(listed.contains(&b"kerno:ttl:hash".to_vec()), "{name}");
        assert!(!listed.contains(&b"kerno:string:plain".to_vec()), "{name}");
        cx.update(|cx| {
            let list = &tab.read(cx).list;
            for row in list.rows() {
                assert_eq!(list.key(row).unwrap().kind, KeyKind::Hash, "{name}");
            }
        });
        // Nothing matches: said back, and cleared.
        search(&app, cx, &tab, "kerno_none_such");
        assert!(app.has(cx, "redis-keys-no-match"), "{name}");
        assert!(
            paints(&app, cx, "No hash contains “kerno_none_such”"),
            "{name}"
        );
        app.click(cx, "redis-keys-clear");
        wait_read(&app, cx, &tab, "cleared");
        assert_eq!(cx.update(|cx| tab.read(cx).search_text(cx)), "", "{name}");
        assert!(rows(cx, &tab).len() >= 1000, "{name}");
    }
}

/// The plan's R7 count line: the first read stops at 1,000 keys found and
/// offers Load more, which reads 1,000 more; Stop ends a long read (a
/// stream chip over 100,000 keys) after the page in flight, and Load more
/// reads on to the end. Seen failing: `KeysTab::stop` doing nothing (the
/// read went to the end).
#[gpui_kit::test]
fn load_more_reads_on_and_stop_ends_the_read(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, 0);
        let seen = |cx: &mut TestAppContext| cx.update(|cx| tab.read(cx).list.scan.seen());
        let first = seen(cx);
        assert!(first >= 1000, "{name}: {first}");
        let line = count_line(cx, &tab);
        assert!(
            line.contains(" of ") && line.ends_with("keys read"),
            "{name}: {line}"
        );
        app.click(cx, "redis-keys-more");
        wait_read(&app, cx, &tab, "more");
        assert!(seen(cx) >= first + 1000, "{name}");
        // A stream chip reads page after page; Stop ends it.
        app.click(cx, ("redis-keys-chip", 6usize));
        app.wait_until(cx, "two pages", |_, cx| {
            cx.update(|cx| {
                let scan = &tab.read(cx).list.scan;
                scan.pages >= 2 || scan.done
            })
        });
        app.click(cx, "redis-keys-stop");
        wait_read(&app, cx, &tab, "stopped");
        cx.update(|cx| {
            let scan = &tab.read(cx).list.scan;
            assert!(!scan.done && !scan.paused, "{name}: {} pages", scan.pages);
        });
        assert!(count_line(cx, &tab).contains("found so far"), "{name}");
        // Load more, to the end.
        let mut rounds = 0;
        while !cx.update(|cx| tab.read(cx).list.scan.done) {
            rounds += 1;
            assert!(rounds < 10, "{name}");
            app.click(cx, "redis-keys-more");
            wait_read(&app, cx, &tab, "to the end");
        }
        assert!(
            rows(cx, &tab).contains(&b"kerno:stream:orders".to_vec()),
            "{name}"
        );
        assert!(count_line(cx, &tab).starts_with("Scan complete"), "{name}");
    }
}

/// The plan's R7 writes, in the scratch database: a key made from the tab
/// (asked first) is listed and chosen, renamed, given an expiry and
/// deleted with the keyboard; the list follows each without a scan (no
/// page read), and after the delete the next row is chosen. On production
/// the delete asks twice. Seen failing: `KeysTab::apply` without
/// `list.apply` (the made key never listed).
#[gpui_kit::test]
fn the_list_follows_each_write_without_a_scan(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let (a, b, c): (&'static [u8], &'static [u8], &'static [u8]) = (
            b"kerno_test:keys:a",
            b"kerno_test:keys:b",
            b"kerno_test:keys:c",
        );
        let _scratch = Scratch {
            target: &target,
            names: vec![a, b, c],
        };
        on_scratch(&target, &[b"SET", c, b"v"]);
        let config = writable(redis_config(&target, "kerno"));
        let app = connected_redis(cx, config, testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, REDIS_SCRATCH_DB);
        search(&app, cx, &tab, "kerno_test:keys:");
        assert_eq!(rows(cx, &tab), [c.to_vec()], "{name}");
        let pages = cx.update(|cx| tab.read(cx).list.scan.pages);
        // New key…
        let form = app
            .step(cx, |window, cx| {
                tab.update(cx, |tab, cx| tab.new_key(window, cx))
            })
            .expect("a form");
        app.step(cx, |window, cx| {
            form.update(cx, |form, cx| {
                form.choose(1, 0, cx);
                form.set_text(0, "kerno_test:keys:a", window, cx);
                form.set_text(3, "v", window, cx);
            })
        });
        app.click(cx, "redis-edit-review");
        app.wait_until(cx, "the ask", |app, cx| app.has(cx, "sql-confirm"));
        assert!(paints(&app, cx, "SET kerno_test:keys:a v NX"), "{name}");
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "made", |_, cx| {
            rows(cx, &tab) == [a.to_vec(), c.to_vec()]
        });
        assert!(exists(&target, a), "{name}");
        wait_shown(&app, cx, &tab, a);
        // Renamed.
        let rename = |cx: &mut TestAppContext, what: KeyEdit, key: &[u8]| {
            let key = key.to_vec();
            app.step(cx, |window, cx| {
                tab.update(cx, |tab, cx| tab.edit_key(key, what, window, cx))
            })
        };
        let form = rename(cx, KeyEdit::Rename, a).expect("a form");
        app.step(cx, |window, cx| {
            form.update(cx, |form, cx| {
                form.set_text(0, "kerno_test:keys:b", window, cx)
            })
        });
        app.click(cx, "redis-edit-review");
        assert!(
            paints(&app, cx, "RENAMENX kerno_test:keys:a kerno_test:keys:b"),
            "{name}"
        );
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "renamed", |_, cx| {
            rows(cx, &tab) == [b.to_vec(), c.to_vec()]
        });
        wait_shown(&app, cx, &tab, b);
        // An expiry.
        let form = rename(cx, KeyEdit::Ttl, b).expect("a form");
        review(
            &app,
            cx,
            form,
            &[(1, "100")],
            "EXPIRE kerno_test:keys:b 100",
        );
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "the expiry", |_, cx| {
            cx.update(|cx| {
                tab.read(cx)
                    .list
                    .key(b)
                    .and_then(|key| key.ttl_ms)
                    .is_some()
            })
        });
        // Deleted with the keyboard, the list focused: the next row chosen.
        app.click(cx, ("redis-keys-row", 0usize));
        app.press(cx, &["delete"]);
        assert!(app.has(cx, "sql-confirm"), "{name}: asked");
        assert!(exists(&target, b), "{name}: nothing before the yes");
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "deleted", |_, cx| rows(cx, &tab) == [c.to_vec()]);
        assert!(!exists(&target, b), "{name}");
        wait_shown(&app, cx, &tab, c);
        assert_eq!(
            cx.update(|cx| tab.read(cx).list.scan.pages),
            pages,
            "{name}: no page read again"
        );

        // Production: asked twice.
        let production = ConnectionConfig {
            environment: kerno_core::environment::PRODUCTION.into(),
            ..writable(redis_config(&target, "kerno"))
        };
        let app = connected_redis(cx, production, testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, REDIS_SCRATCH_DB);
        search(&app, cx, &tab, "kerno_test:keys:");
        assert_eq!(rows(cx, &tab), [c.to_vec()], "{name}");
        let key = c.to_vec();
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| tab.edit_key(key, KeyEdit::Delete, window, cx))
        });
        assert!(app.has(cx, "sql-production"), "{name}: production said");
        app.click(cx, "sql-confirm");
        assert!(app.has(cx, "sql-confirm"), "{name}: asked a second time");
        assert!(exists(&target, c), "{name}: nothing after the first click");
        app.click(cx, "sql-confirm");
        app.wait_until(cx, "deleted", |_, cx| rows(cx, &tab).is_empty());
        assert!(!exists(&target, c), "{name}");
    }
}

/// The plan's R7 and CLAUDE.md §1: on a read-only connection the row menu
/// greys each edit with its reason, New key…, F2 and Delete open nothing,
/// and the recorder holds no write, lock or confirmed command naming the
/// key. Seen failing: the row menu built without the read-only reason (its
/// greyed entries missing).
#[gpui_kit::test]
fn a_read_only_connection_greys_every_edit_and_writes_nothing(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let server = server_of(&target);
        let key: &'static [u8] = b"kerno_test:keys:read-only";
        let _scratch = Scratch {
            target: &target,
            names: vec![key],
        };
        on_scratch(&target, &[b"HSET", key, b"f", b"v"]);
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let from = record::all().len();
        let tab = open_keys(&app, cx, REDIS_SCRATCH_DB);
        search(&app, cx, &tab, "kerno_test:keys:read-only");
        assert_eq!(rows(cx, &tab), [key.to_vec()], "{name}");
        let why = cx
            .update(|cx| tab.read(cx).read_only(cx))
            .expect("read-only");
        let short = crate::redis::edit::short(&why).to_string();
        app.right_click(cx, ("redis-keys-row", 0usize), None);
        for what in [
            KeyEdit::Rename,
            KeyEdit::Ttl,
            KeyEdit::Duplicate,
            KeyEdit::Delete,
        ] {
            let label = format!("{} ({short})", what.label());
            assert!(app.shows_label(cx, &label), "{name}: {label}");
        }
        app.press(cx, &["escape"]);
        app.click(cx, "redis-keys-new");
        assert!(!app.has(cx, "redis-edit-review"), "{name}: no form");
        for what in [
            KeyEdit::Rename,
            KeyEdit::Ttl,
            KeyEdit::Duplicate,
            KeyEdit::Delete,
        ] {
            let form = app.step(cx, |window, cx| {
                tab.update(cx, |tab, cx| tab.edit_key(key.to_vec(), what, window, cx))
            });
            assert!(form.is_none(), "{name}: {what:?}");
        }
        app.click(cx, ("redis-keys-row", 0usize));
        app.press(cx, &["f2", "delete"]);
        assert!(!app.has(cx, "sql-confirm"), "{name}");
        assert!(!app.has(cx, "redis-edit-review"), "{name}");
        let wrote: Vec<Sent> = sent_since(from, server, key)
            .into_iter()
            .filter(|sent| !matches!(sent, Sent::Command(..)))
            .collect();
        assert_eq!(wrote, Vec::<Sent>::new(), "{name}");
        assert_eq!(
            on_scratch(&target, &[b"HGET", key, b"f"]),
            RespValue::Bulk(b"v".to_vec()),
            "{name}"
        );
    }
}

/// The plan's R7 states: an empty database says so with New key…; a
/// connection lost says it in words and the list comes back by itself
/// once connected again. Seen failing: the tab not listening to its
/// connection (it stayed failed after the reconnect).
#[gpui_kit::test]
fn an_empty_database_and_a_lost_connection_are_said(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, 5);
        assert!(rows(cx, &tab).is_empty(), "{name}");
        assert!(app.has(cx, "redis-keys-empty"), "{name}");
        assert!(app.has(cx, "redis-keys-empty-new"), "{name}");
        assert!(paints(&app, cx, "db5 has no key"), "{name}");
        // Lost, then back.
        let tab = open_keys(&app, cx, 1);
        let id = id_of(&app, cx);
        app.step(cx, |_, cx| {
            app.connections
                .update(cx, |connections, cx| connections.disconnect(&id, cx))
        });
        app.click(cx, "redis-keys-refresh");
        assert!(app.has(cx, "redis-keys-failed"), "{name}");
        assert!(paints(&app, cx, NOT_OPEN), "{name}");
        app.step(cx, |_, cx| {
            app.connections
                .update(cx, |connections, cx| connections.connect(&id, cx))
        });
        app.wait_until(cx, "the keys again", |_, cx| rows(cx, &tab).len() == 3);
    }
}

/// The plan's R7: the Keys tab comes back after a restart on its database,
/// reads once its connection is open, and the split's width dragged once
/// is kept for every Keys tab (the settings, clamped). Seen failing:
/// `OpenTab::RedisKeys` left out of the snapshot (no tab after the
/// restart).
#[gpui_kit::test]
fn the_keys_tab_comes_back_after_a_restart_with_its_width(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, 1);
        let split = cx.update(|cx| tab.read(cx).split().clone());
        app.step(cx, |window, cx| {
            split.update(cx, |split, cx| split.resize_panel(0, px(420.), window, cx))
        });
        let width = cx.update(|cx| AppState::get(cx).settings.redis_keys_width);
        assert_eq!(width, 420.0, "{name}");
        let storage = app.storage.clone();
        app.wait_until(cx, "the stored tabs", |_, cx| {
            cx.executor().advance_clock(Duration::from_millis(500));
            (storage.tabs::<TabSnapshot>().unwrap().iter())
                .any(|tab| matches!(tab, TabSnapshot::RedisKeys { .. }))
        });
        let restarted = open(cx, app.storage.clone());
        assert_eq!(restarted.titles(cx), ["db1 · Keys"], "{name}");
        let tab = keys_tabs(&restarted, cx)[0].clone();
        // Restored as the active tab, it is drawn: it reads once connected,
        // never activated by hand.
        restarted.step(cx, |_, _| ());
        let id = id_of(&restarted, cx);
        // The restarted app's secret store is new: the password given again.
        let secrets = cx.update(|cx| AppState::get(cx).secrets.clone());
        let typed = Secrets {
            password: Some(Secret::new(testing::DB_PASSWORD)),
            ..Secrets::default()
        };
        kerno_core::secrets::save_secrets(secrets.as_ref(), &id, &typed).unwrap();
        restarted.step(cx, |_, cx| {
            restarted
                .connections
                .update(cx, |connections, cx| connections.connect(&id, cx))
        });
        restarted.wait_until(cx, "the keys", |_, cx| rows(cx, &tab).len() == 3);
        assert_eq!(
            restarted.titles(cx),
            ["db1 · Keys"],
            "{name}: no second tab"
        );
        let split = cx.update(|cx| tab.read(cx).split().clone());
        restarted.step(cx, |_, _| ());
        let left = cx.update(|cx| split.read(cx).sizes().first().copied());
        assert_eq!(left, Some(px(420.)), "{name}");
    }
}

/// The plan's R7 keyboard: the search has the keyboard on open; Esc
/// empties it, a second Esc gives the keyboard to the list (its first key
/// chosen); Down moves on; `/` and ⌘F put the keyboard back in the search.
/// Seen failing: Esc handled by the input alone (the second Esc left the
/// keyboard in the field: Down chose nothing).
#[gpui_kit::test]
fn the_keyboard_moves_between_the_search_and_the_list(cx: &mut TestAppContext) {
    let _servers = shared();
    for target in testing::redis_targets() {
        let name = target.name;
        let app = connected_redis(cx, redis_config(&target, "kerno"), testing::DB_PASSWORD);
        let tab = open_keys(&app, cx, 1);
        let text = |cx: &mut TestAppContext| cx.update(|cx| tab.read(cx).search_text(cx));
        app.type_text(cx, "db1:s");
        assert_eq!(text(cx), "db1:s", "{name}: the search has the keyboard");
        cx.executor().advance_clock(SEARCH_PAUSE);
        wait_read(&app, cx, &tab, "searched");
        assert_eq!(rows(cx, &tab), [b"db1:settings".to_vec()], "{name}");
        app.press(cx, &["escape"]);
        assert_eq!(text(cx), "", "{name}");
        wait_read(&app, cx, &tab, "cleared");
        assert_eq!(rows(cx, &tab).len(), 3, "{name}");
        app.press(cx, &["escape"]);
        wait_shown(&app, cx, &tab, b"db1:greeting");
        app.press(cx, &["down"]);
        cx.executor().advance_clock(STEP_PAUSE);
        wait_shown(&app, cx, &tab, b"db1:settings");
        app.press(cx, &["/"]);
        app.type_text(cx, "x");
        assert_eq!(text(cx), "x", "{name}: / gave the search the keyboard");
        app.press(cx, &["escape", "escape"]);
        app.press(cx, &["secondary-f"]);
        app.type_text(cx, "y");
        assert_eq!(text(cx), "y", "{name}: ⌘F gave the search the keyboard");
    }
}
