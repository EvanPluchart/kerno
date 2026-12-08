//! The key browser in the navigator (sketch A): reading the databases and
//! the `SCAN` pages of a Redis connection, its rows and its menus. The
//! navigator calls these where its SQL tree would run; every read goes
//! through [`Reader`] on the connection's own session (read-only, D-164).

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tree::TreeEntry;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WeakEntity,
    Window, div, px,
};
use kerno_core::describe;
use kerno_core::keyvalue::{AdminRead, KeyKind, KeyName, RespValue, cli_quote};
use std::rc::Rc;

use super::edit::{self, After, EditForm, Field, Plan, Where};
use super::tree::{self, KeyFilter, Row, kind_word, thousands, ttl_text};
use super::{Expect, Guard, PAGE, Reader};
use crate::bridge;
use crate::navigator::model::{self, RowId};
use crate::navigator::view::{Navigator, NavigatorEvent, line_text};
use crate::state::AppState;
use crate::tabs::Target;
use gpui_kit::assets::IconName as Glyph;

/// What a menu entry of the key browser does.
type Act = Box<dyn Fn(&mut Navigator, &mut Window, &mut Context<Navigator>)>;

/// The largest string "Copy value" copies from the tree.
const COPY_LIMIT: u64 = 1024 * 1024;

impl Navigator {
    /// The reader of `connection`'s own session, when it is connected and
    /// is a Redis one.
    pub(crate) fn redis_reader(&self, connection: &str, cx: &App) -> Option<Reader> {
        Reader::new(self.meta_session(connection, cx)?)
    }

    /// Lists the databases of a Redis connection (`INFO keyspace`, and
    /// `CONFIG GET databases` when the user may), then reads the first page
    /// of the connection's own database.
    pub(crate) fn load_redis(&mut self, connection: &str, generation: u64, cx: &mut Context<Self>) {
        let Some(reader) = self.redis_reader(connection, cx) else {
            return;
        };
        let keyspace = bridge::spawn(cx, {
            let reader = reader.clone();
            async move {
                let info = reader
                    .admin(0, AdminRead::Info(Some("keyspace".into())))
                    .await?;
                // Refused to a user without `@admin`: 16 are listed then.
                let count = reader
                    .admin(0, AdminRead::ConfigGet("databases".into()))
                    .await
                    .ok()
                    .and_then(|reply| tree::database_count(&reply));
                Ok::<_, kerno_core::Error>((info.text().unwrap_or_default().to_string(), count))
            }
        });
        let connection = connection.to_string();
        cx.spawn(async move |this, cx| {
            let outcome = keyspace.await;
            let _ = this.update(cx, |this, cx| {
                let Some(tree) = this.redis_live(&connection, generation) else {
                    return;
                };
                let first = match outcome {
                    Ok((info, count)) => {
                        tree.set_databases(&info, count);
                        let default = tree.default;
                        tree.is_open(&tree::database_id(default)).then_some(default)
                    }
                    Err(error) => {
                        this.set_redis_failed(&connection, describe(&error).to_string());
                        None
                    }
                };
                this.set_redis_loaded(&connection, cx);
                if let Some(db) = first {
                    this.redis_load_more(&connection, db, cx);
                }
                this.sync(cx);
            });
        })
        .detach();
    }

    /// Reads `SCAN` pages of `db` until [`PAGE`] keys not seen yet are
    /// found or the scan ends (a filter's `MATCH` can leave many pages
    /// empty): each page off the UI thread, the rows shown as they come,
    /// and a Stop between two pages.
    pub(crate) fn redis_load_more(&mut self, connection: &str, db: u32, cx: &mut Context<Self>) {
        let Some(browse) = self.browse_generation(connection) else {
            return;
        };
        let Some(scan) = self
            .redis_tree_mut(connection)
            .and_then(|tree| tree.begin(db))
        else {
            return;
        };
        self.sync(cx);
        let connection = connection.to_string();
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, cx| {
                    let reader = this.redis_reader(&connection, cx)?;
                    let tree = this.redis_live(&connection, browse)?;
                    let database = tree.database(db)?;
                    let pattern = database.filter.as_ref().map(KeyFilter::pattern);
                    let cursor = database.scan.cursor;
                    Some(bridge::spawn(
                        cx,
                        reader.scan(db, cursor, pattern, None, PAGE),
                    ))
                });
                let Some(page) = next.ok().flatten() else {
                    return;
                };
                let page = page.await;
                let more = this.update(cx, |this, cx| {
                    let Some(tree) = this.redis_live(&connection, browse) else {
                        return false;
                    };
                    let more = match page {
                        Ok(page) => {
                            tree.refused(db, scan, page.refused);
                            tree.page(db, scan, page.cursor, page.keys, PAGE as usize)
                        }
                        Err(error) => {
                            tree.failed(db, scan, describe(&error).to_string());
                            false
                        }
                    };
                    this.sync(cx);
                    more
                });
                if !more.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Reads `db` again from its first page (and its count).
    pub(crate) fn redis_refresh(&mut self, connection: &str, db: u32, cx: &mut Context<Self>) {
        if let Some(tree) = self.redis_tree_mut(connection) {
            tree.restart(db);
            tree.set_open(&tree::database_id(db), true);
        }
        self.redis_load_more(connection, db, cx);
    }

    /// Opens or closes a row of the key browser; a database opened for the
    /// first time reads its first page.
    pub(crate) fn redis_set_open(
        &mut self,
        connection: &str,
        local: &str,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let first = self
            .redis_tree_mut(connection)
            .and_then(|tree| tree.set_open(local, open));
        if let Some(db) = first {
            self.redis_load_more(connection, db, cx);
        }
    }

    /// What a double click or Enter does on a row of the key browser: a key
    /// opens in its tab, a database its Keys tab, "Load more" reads more;
    /// the others open or close.
    /// Returns whether it handled the row.
    pub(crate) fn redis_open_row(
        &mut self,
        connection: &str,
        local: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        match tree::parse(local) {
            Some(Row::Key { db, name }) => {
                self.redis_open_key(connection, db, name, cx);
                true
            }
            Some(Row::More(db)) => {
                self.redis_load_more(connection, db, cx);
                true
            }
            // K90 R7: a database opens its Keys tab; its chevron and the
            // arrows still open and close it.
            Some(Row::Database(db)) => {
                self.redis_browse_keys(connection, db, cx);
                true
            }
            _ => false,
        }
    }

    /// Opens the Keys tab of database `db` (K90 R7, D-192).
    pub(crate) fn redis_browse_keys(&mut self, connection: &str, db: u32, cx: &mut Context<Self>) {
        cx.emit(NavigatorEvent::OpenKeys {
            target: Target {
                connection: connection.to_string(),
                database: Some(db.to_string()),
                schema: None,
            },
        });
    }

    pub(crate) fn redis_open_key(
        &mut self,
        connection: &str,
        db: u32,
        name: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let kind = self
            .redis_tree(connection)
            .and_then(|tree| tree.key(db, &name))
            .map(|key| key.kind.clone());
        cx.emit(NavigatorEvent::OpenKey {
            target: Target {
                connection: connection.to_string(),
                database: Some(db.to_string()),
                schema: None,
            },
            name,
            kind,
        });
    }

    /// Opens a command console on database `db` (D-171).
    pub(crate) fn redis_new_console(&mut self, connection: &str, db: u32, cx: &mut Context<Self>) {
        cx.emit(NavigatorEvent::NewConsole {
            target: Target {
                connection: connection.to_string(),
                database: Some(db.to_string()),
                schema: None,
            },
        });
    }

    /// Asks the scan of `db` to stop after the page in flight.
    pub(crate) fn redis_stop(&mut self, connection: &str, db: u32, cx: &mut Context<Self>) -> bool {
        let stopped = self
            .redis_tree_mut(connection)
            .is_some_and(|tree| tree.stop(db));
        self.sync(cx);
        stopped
    }

    /// Filters `db`'s keys by what the dialog says (`None`: every key):
    /// the scan starts again with its `MATCH`.
    pub(crate) fn redis_set_key_filter(
        &mut self,
        connection: &str,
        db: u32,
        filter: Option<KeyFilter>,
        cx: &mut Context<Self>,
    ) {
        if let Some(database) = self
            .redis_tree_mut(connection)
            .and_then(|tree| tree.database_mut(db))
        {
            database.filter = filter.filter(|filter| !filter.text.is_empty());
        }
        self.redis_refresh(connection, db, cx);
    }

    /// Runs a key of the tree (F5, Cmd+C, Enter…) on a row of the key
    /// browser. Returns whether the row was one.
    pub(crate) fn redis_perform(
        &mut self,
        action: crate::navigator::actions::Action,
        row: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::navigator::actions::Action;
        let Some(RowId::Object { connection, local }) = model::parse_row(row) else {
            return false;
        };
        if self.redis_tree(connection).is_none() {
            return false;
        }
        let (connection, row) = (connection.to_string(), tree::parse(local));
        match (action, row) {
            (
                Action::Refresh,
                Some(Row::Database(db) | Row::Group { db, .. } | Row::Key { db, .. }),
            ) => self.redis_refresh(&connection, db, cx),
            (Action::CopyName, Some(row)) => {
                if let Some(text) = copied_name(&row) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            (Action::OpenData | Action::OpenStructure, Some(Row::Key { db, name })) => {
                self.redis_open_key(&connection, db, name, cx)
            }
            // The tree's keys for renaming and dropping (F2, Delete) do the
            // key's edits, asked first (D-173).
            (Action::Rename, Some(Row::Key { db, name })) => {
                self.redis_edit_key(&connection, db, name, KeyEdit::Rename, window, cx);
            }
            (Action::Drop | Action::DropCascade, Some(Row::Key { db, name })) => {
                self.redis_edit_key(&connection, db, name, KeyEdit::Delete, window, cx);
            }
            // Nothing else applies to keys.
            (_, Some(Row::Key { .. })) => window.push_notification(
                Notification::warning(
                    "This does not apply to a Redis key: open the key (Enter) to see what can be \
                     done with it.",
                ),
                cx,
            ),
            _ => {}
        }
        true
    }

    /// The menu of a row of the key browser (§3): what applies to it, and
    /// nothing that writes.
    pub(crate) fn redis_menu(
        view: &Entity<Self>,
        row: &str,
        mut menu: PopupMenu,
        _window: &mut Window,
        cx: &mut App,
    ) -> PopupMenu {
        let Some(RowId::Object { connection, local }) = model::parse_row(row) else {
            return menu;
        };
        let navigator = view.read(cx);
        let Some(tree) = navigator.redis_tree(connection) else {
            return menu;
        };
        let connection = connection.to_string();
        let item = |label: &str, act: Act| {
            let view = view.clone();
            PopupMenuItem::new(SharedString::from(label.to_string()))
                .on_click(move |_, window, cx| view.update(cx, |this, cx| act(this, window, cx)))
        };
        let copy = |text: String| {
            Box::new(
                move |_: &mut Navigator, _: &mut Window, cx: &mut Context<Navigator>| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                },
            ) as Act
        };
        let refresh = |db: u32, connection: String| {
            Box::new(
                move |this: &mut Navigator, _: &mut Window, cx: &mut Context<Navigator>| {
                    this.redis_refresh(&connection, db, cx)
                },
            ) as Act
        };
        let load_more = |db: u32, connection: String| {
            Box::new(
                move |this: &mut Navigator, _: &mut Window, cx: &mut Context<Navigator>| {
                    this.redis_load_more(&connection, db, cx)
                },
            ) as Act
        };
        // An entry that writes: greyed with the reason on a read-only
        // connection (D-173), as the SQL data tab says it.
        let read_only = Where {
            connections: navigator.connections().clone(),
            connection: connection.clone(),
            db: 0,
        }
        .read_only_reason(cx);
        let editing = |label: &str, why: Option<String>, act: Act| match why {
            Some(why) => PopupMenuItem::new(SharedString::from(format!(
                "{label} ({})",
                edit::short(&why)
            )))
            .disabled(true),
            None => item(label, act),
        };
        let more_possible = |db: u32| {
            tree.database(db)
                .is_some_and(|database| !database.scan.done && database.scan.running.is_none())
        };
        match tree::parse(local) {
            Some(Row::Database(db)) => {
                let filtered = tree.database(db).and_then(|d| d.filter.clone());
                let browse = {
                    let connection = connection.clone();
                    Box::new(
                        move |this: &mut Navigator, _: &mut Window, cx: &mut Context<Navigator>| {
                            this.redis_browse_keys(&connection, db, cx)
                        },
                    ) as Act
                };
                menu = menu
                    .item(item("Browse keys", browse))
                    .separator()
                    .item(item("Refresh", refresh(db, connection.clone())))
                    .item({
                        let (view, connection, filtered) =
                            (view.clone(), connection.clone(), filtered.clone());
                        PopupMenuItem::new("Filter keys…").on_click(move |_, window, cx| {
                            open_filter(&view, &connection, db, filtered.clone(), window, cx)
                        })
                    })
                    .when(filtered.is_some(), |menu| {
                        let connection = connection.clone();
                        menu.item(item(
                            "Clear the key filter",
                            Box::new(move |this, _, cx| {
                                this.redis_set_key_filter(&connection, db, None, cx)
                            }),
                        ))
                    })
                    .when(more_possible(db), |menu| {
                        menu.item(item("Load more keys", load_more(db, connection.clone())))
                    })
                    .separator()
                    .item(item("Copy name", copy(format!("db{db}"))))
                    .separator()
                    .item({
                        let connection = connection.clone();
                        item(
                            "New console",
                            Box::new(move |this, _, cx| {
                                this.redis_new_console(&connection, db, cx)
                            }),
                        )
                    })
                    .item(editing(
                        "New key…",
                        read_only.clone(),
                        Box::new({
                            let connection = connection.clone();
                            move |this, window, cx| {
                                this.redis_new_key(&connection, db, Vec::new(), window, cx);
                            }
                        }),
                    ));
            }
            Some(Row::Group { db, prefix }) => {
                menu = menu
                    .item(item("Refresh", refresh(db, connection.clone())))
                    .when(more_possible(db), |menu| {
                        menu.item(item("Load more keys", load_more(db, connection.clone())))
                    })
                    .separator()
                    .item(item("Copy prefix", copy(KeyName(prefix.clone()).display())))
                    .item(item("Copy prefix for redis-cli", copy(cli_quote(&prefix))))
                    .separator()
                    .item(editing(
                        "New key here…",
                        read_only.clone(),
                        Box::new({
                            let connection = connection.clone();
                            move |this, window, cx| {
                                this.redis_new_key(&connection, db, prefix.clone(), window, cx);
                            }
                        }),
                    ));
            }
            Some(Row::Key { db, name }) => {
                let kind = tree.key(db, &name).map(|key| key.kind.clone());
                let opened = {
                    let (connection, name) = (connection.clone(), name.clone());
                    Box::new(
                        move |this: &mut Navigator, _: &mut Window, cx: &mut Context<Navigator>| {
                            this.redis_open_key(&connection, db, name.clone(), cx)
                        },
                    ) as Act
                };
                menu = menu
                    .item(item("Open", opened))
                    .separator()
                    .item(item("Copy name", copy(KeyName(name.clone()).display())))
                    .item(item("Copy name for redis-cli", copy(cli_quote(&name))));
                menu = match kind {
                    Some(KeyKind::String) => {
                        let (connection, name) = (connection.clone(), name.clone());
                        menu.item(item(
                            "Copy value",
                            Box::new(move |this, window, cx| {
                                this.redis_copy_value(&connection, db, name.clone(), window, cx)
                            }),
                        ))
                    }
                    _ => menu.item(
                        PopupMenuItem::new("Copy value (open the key to copy its values)")
                            .disabled(true),
                    ),
                };
                menu = menu
                    .separator()
                    .item(item("Refresh", refresh(db, connection.clone())))
                    .separator();
                for what in [
                    KeyEdit::Rename,
                    KeyEdit::Ttl,
                    KeyEdit::Duplicate,
                    KeyEdit::Delete,
                ] {
                    let (connection, name) = (connection.clone(), name.clone());
                    menu = menu.item(editing(
                        what.label(),
                        read_only.clone(),
                        Box::new(move |this, window, cx| {
                            this.redis_edit_key(&connection, db, name.clone(), what, window, cx);
                        }),
                    ));
                }
            }
            Some(Row::More(db)) => {
                menu = menu.item(item("Load more keys", load_more(db, connection.clone())));
            }
            Some(Row::Line(db))
                if tree
                    .database(db)
                    .is_some_and(|database| database.scan.running.is_some()) =>
            {
                let connection = connection.clone();
                menu = menu.item(item(
                    "Stop reading keys",
                    Box::new(move |this, _, cx| {
                        this.redis_stop(&connection, db, cx);
                    }),
                ));
            }
            Some(Row::Line(_)) | None => {}
        }
        menu
    }

    /// Copies a string key's value, read whole when it is at most 1 MiB:
    /// a larger one is never read here (its tab pages it).
    pub(crate) fn redis_copy_value(
        &mut self,
        connection: &str,
        db: u32,
        name: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = self.redis_reader(connection, cx) else {
            return;
        };
        let reading = bridge::spawn(cx, async move {
            let length = reader
                .run(db, vec![b"STRLEN".to_vec(), name.clone()])
                .await?;
            let length = match length {
                kerno_core::keyvalue::RespValue::Int(length) => length.max(0) as u64,
                _ => 0,
            };
            if length > COPY_LIMIT {
                return Ok(Err(length));
            }
            let value = reader
                .run(
                    db,
                    vec![b"GETRANGE".to_vec(), name, b"0".to_vec(), b"-1".to_vec()],
                )
                .await?;
            Ok::<_, kerno_core::Error>(Ok(match value {
                kerno_core::keyvalue::RespValue::Bulk(bytes) => bytes,
                _ => Vec::new(),
            }))
        });
        cx.spawn_in(window, async move |_, cx| {
            let outcome = reading.await;
            let _ = cx.update(|window, cx| match outcome {
                Ok(Ok(bytes)) => {
                    let text = match String::from_utf8(bytes) {
                        Ok(text) => text,
                        Err(error) => error.as_bytes().escape_ascii().to_string(),
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                Ok(Err(length)) => window.push_notification(
                    Notification::warning(SharedString::from(format!(
                        "The value is {} bytes: too large to copy from the tree. Open the key to \
                         read it page by page.",
                        thousands(length)
                    ))),
                    cx,
                ),
                Err(error) => window.push_notification(
                    Notification::error(SharedString::from(describe(&error).to_string())),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// A row of the key browser.
    pub(crate) fn render_redis_row(
        &self,
        view: &Entity<Self>,
        base: ListItem,
        index: usize,
        entry: &TreeEntry,
        cx: &App,
    ) -> ListItem {
        let id = entry.item().id.to_string();
        let Some(RowId::Object { connection, local }) = model::parse_row(&id) else {
            return base;
        };
        let Some(tree) = self.redis_tree(connection) else {
            return base;
        };
        let theme = cx.theme();
        let label = entry.item().label.clone();
        let row = tree::parse(local);
        let hint_of = |text: String| {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_right()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(SharedString::from(text))
        };
        let node = |glyph: Glyph, muted: bool, hint: Option<String>, badge: bool| {
            let chevron = if entry.is_folder() {
                Self::chevron(view, ("node-chevron", index).into(), index, entry, cx)
            } else {
                div().flex_none().size_3().into_any_element()
            };
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(chevron)
                .child(
                    Icon::new(glyph)
                        .flex_none()
                        .size_3p5()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(muted, |this| this.text_color(theme.muted_foreground))
                        .child(label.clone())
                        .test_text(label.clone()),
                )
                .when(badge, |this| {
                    this.child(
                        div()
                            .id(("node-default", index))
                            .test_support()
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("default"),
                    )
                })
                .children(hint.map(hint_of))
        };
        match row {
            Some(Row::Database(db)) => {
                let database = tree.database(db);
                let empty = database.is_none_or(|database| database.is_empty());
                let hint = database.and_then(|database| database.keys).map_or_else(
                    || "empty".to_string(),
                    |keys| super::keys_tab::keys(keys as usize),
                );
                Self::clicks(view, base, index).child(node(
                    Glyph::Database,
                    empty,
                    Some(hint),
                    db == tree.default,
                ))
            }
            Some(Row::Group { db, prefix }) => {
                let hint = tree
                    .group_count(db, &prefix)
                    .map(|count| format!("{} seen", thousands(count as u64)));
                Self::clicks(view, base, index).child(node(Glyph::Folder, false, hint, false))
            }
            Some(Row::Key { db, name }) => {
                let key = tree.key(db, &name);
                let glyph = key.map_or(Glyph::KeyRound, |key| kind_glyph(&key.kind));
                let hint = key.map(|key| {
                    let left = key
                        .ttl_ms
                        .map(|ms| ms - key.read.elapsed().as_millis() as i64);
                    match left {
                        Some(ms) => format!("{} · {}", kind_word(&key.kind), ttl_text(ms)),
                        None => kind_word(&key.kind).to_string(),
                    }
                });
                Self::clicks(view, base, index).child(node(glyph, false, hint, false))
            }
            Some(Row::More(db)) => {
                let (view, connection) = (view.clone(), connection.to_string());
                base.child(
                    h_flex().pl(px(20.)).child(
                        Button::new(("redis-load-more", db as usize))
                            .ghost()
                            .xsmall()
                            .label(label)
                            .tooltip("Read the next keys with SCAN (1,000 more)")
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                view.update(cx, |this, cx| {
                                    this.redis_load_more(&connection, db, cx)
                                });
                            }),
                    ),
                )
            }
            Some(Row::Line(db)) => {
                let what = local
                    .strip_prefix("line:")
                    .and_then(|rest| rest.split('\u{1f}').next())
                    .unwrap_or_default();
                let running = tree
                    .database(db)
                    .is_some_and(|database| database.scan.running.is_some());
                match what {
                    "error" => base.child(
                        div()
                            .id(("redis-scan-error", db as usize))
                            .test_support()
                            .min_w_0()
                            .child(line_text(label.clone(), theme.danger))
                            .tooltip(crate::tip::tip(label)),
                    ),
                    "seen" if running => {
                        let (view, connection) = (view.clone(), connection.to_string());
                        base.child(
                            h_flex()
                                .gap_2()
                                .child(line_text(label, theme.muted_foreground))
                                .child(
                                    Button::new(("redis-stop", db as usize))
                                        .ghost()
                                        .xsmall()
                                        .label("Stop")
                                        .tooltip("Stop reading keys after this page")
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            view.update(cx, |this, cx| {
                                                this.redis_stop(&connection, db, cx);
                                            });
                                        }),
                                ),
                        )
                    }
                    "filter" => {
                        let (view, connection) = (view.clone(), connection.to_string());
                        base.child(
                            h_flex()
                                .gap_2()
                                .child(line_text(label, theme.foreground))
                                .child(
                                    Button::new(("redis-filter-clear", db as usize))
                                        .ghost()
                                        .xsmall()
                                        .label("Clear")
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            view.update(cx, |this, cx| {
                                                this.redis_set_key_filter(
                                                    &connection,
                                                    db,
                                                    None,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                    }
                    _ => base.child(
                        div()
                            .id(("redis-seen", db as usize))
                            .test_support()
                            .child(line_text(label.clone(), theme.muted_foreground))
                            .test_text(label.to_string()),
                    ),
                }
            }
            None => base,
        }
    }
}

/// A key edit offered by the tree's key menu (D-173).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEdit {
    Rename,
    Ttl,
    Duplicate,
    Delete,
}

impl KeyEdit {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Rename => "Rename…",
            Self::Ttl => "Set or remove the expiry…",
            Self::Duplicate => "Duplicate…",
            Self::Delete => "Delete",
        }
    }
}

/// What a tree write's reply does next.
#[derive(Debug, Clone)]
enum Next {
    /// The database reads again; `zero` is said when nothing was written.
    Refresh(Option<String>),
    /// `RENAMENX` from the first name to the second: 0 asks whether to
    /// replace that key.
    Rename(Vec<u8>, Vec<u8>),
    /// A new key: opened in its tab once written when `true` (from the
    /// Keys tab, it is chosen in its list instead).
    Open(Vec<u8>, bool),
}

impl Navigator {
    pub(crate) fn redis_where(&self, connection: &str, db: u32) -> Where {
        Where {
            connections: self.connections().clone(),
            connection: connection.to_string(),
            db,
        }
    }

    /// The reply of a write made from the tree: said when it failed or did
    /// nothing, the database read again, and the key tabs of that database
    /// told (a renamed or deleted key's tab says it is gone).
    fn redis_written(
        view: WeakEntity<Self>,
        at: Where,
        next: Next,
        command: Vec<Vec<u8>>,
    ) -> After {
        Rc::new(move |reply, window, cx| {
            let reply = match reply {
                Ok(reply) => reply,
                Err(error) => return edit::failed(&error, window, cx),
            };
            let nothing = matches!(reply, RespValue::Int(0) | RespValue::Nil);
            match &next {
                Next::Refresh(Some(_)) | Next::Open(..) if nothing => {
                    let said = match &next {
                        Next::Refresh(Some(said)) => said.clone(),
                        _ => "A key with that name exists: nothing was written.".into(),
                    };
                    window.push_notification(Notification::warning(SharedString::from(said)), cx);
                }
                Next::Rename(from, to) if nothing => {
                    // Both keys watched; the one renamed still there (D-180).
                    let exists = edit::check(&[b"EXISTS", from], Expect::Int(1));
                    let mut guard = edit::guard(from, None, vec![exists]);
                    guard.keys.push(to.clone());
                    let plan = edit::rename_over(from, to).guarded(guard);
                    let after = Self::redis_written(
                        view.clone(),
                        at.clone(),
                        Next::Refresh(None),
                        plan.command.clone(),
                    );
                    edit::ask_and_write(plan, &at, window, cx, after);
                    return;
                }
                _ => {}
            }
            let change = match &next {
                Next::Open(..) => super::keys_tab::created(&command, &reply),
                _ => super::keys_tab::change_of(&command, &reply),
            };
            let _ = view.update(cx, |this, cx| {
                if let Next::Open(name, true) = &next
                    && !nothing
                {
                    this.redis_open_key(&at.connection, at.db, name.clone(), cx);
                }
                this.redis_key_changed(&at.connection, at.db, change, cx);
            });
        })
    }

    /// A key of `db` was written (`change`, when known): the tree reads the
    /// database again, and the window tells the key tabs and the Keys tabs
    /// of that database (D-173, K90 R7).
    pub(crate) fn redis_key_changed(
        &mut self,
        connection: &str,
        db: u32,
        change: Option<super::keys_tab::KeyChange>,
        cx: &mut Context<Self>,
    ) {
        self.redis_refresh(connection, db, cx);
        let target = Target {
            connection: connection.to_string(),
            database: Some(db.to_string()),
            schema: None,
        };
        cx.emit(NavigatorEvent::RedisChanged { target, change });
    }

    /// Starts an edit of a key from its menu: its form (returned, for the
    /// tests), or for a delete its confirmation at once.
    pub(crate) fn redis_edit_key(
        &mut self,
        connection: &str,
        db: u32,
        name: Vec<u8>,
        what: KeyEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        let key = (self.redis_tree(connection)).and_then(|tree| tree.key(db, &name).cloned());
        let at = self.redis_where(connection, db);
        self.redis_edit_known_key(at, (name, key), what, window, cx)
    }

    /// [`Navigator::redis_edit_key`] of a key whose type and TTL were read
    /// elsewhere (the Keys tab's list, K90 R7): `key` is its name and what
    /// was read of it.
    pub(crate) fn redis_edit_known_key(
        &mut self,
        at: Where,
        key: (Vec<u8>, Option<tree::Key>),
        what: KeyEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        let (name, key) = key;
        if let Some(why) = at.read_only_reason(cx) {
            window.push_notification(Notification::warning(SharedString::from(why)), cx);
            return None;
        }
        let view = cx.entity().downgrade();
        let key = key.as_ref();
        let ttl = key.and_then(|key| key.ttl_ms);
        // Sent only if the key is still of the type the tree read (D-180).
        let kind = key.map(|key| key.kind.clone());
        let guard = edit::guard(&name, kind.as_ref(), Vec::new());
        let review = move |at: Where, view: WeakEntity<Self>, rename: bool, guard: Guard| {
            move |plan: Plan, window: &mut Window, cx: &mut App| {
                let next = match rename {
                    true => Next::Rename(plan.command[1].clone(), plan.command[2].clone()),
                    false => Next::Refresh(Some(
                        "A key with that name exists: nothing was written.".into(),
                    )),
                };
                let command = plan.command.clone();
                let after = Self::redis_written(view.clone(), at.clone(), next, command);
                let plan = plan.guarded(guard.clone());
                edit::ask_and_write(plan, &at, window, cx, after)
            }
        };
        match what {
            KeyEdit::Delete => {
                let plan = edit::delete(&name).guarded(guard);
                let command = plan.command.clone();
                let after = Self::redis_written(view, at.clone(), Next::Refresh(None), command);
                edit::ask_and_write(plan, &at, window, cx, after);
                None
            }
            KeyEdit::Rename => Some(edit::open_form(
                "Rename the key".into(),
                vec![Field::name("New name", &name)],
                window,
                cx,
                {
                    let name = name.clone();
                    move |e| edit::rename(&name, e[0].bytes())
                },
                review(at, view, true, guard.clone()),
            )),
            KeyEdit::Duplicate => Some(edit::open_form(
                "Duplicate the key".into(),
                vec![Field::name(
                    "Name of the copy",
                    &[name.as_slice(), b":copy"].concat(),
                )],
                window,
                cx,
                {
                    let name = name.clone();
                    move |e| edit::duplicate(&name, e[0].bytes())
                },
                review(at, view, false, guard.clone()),
            )),
            KeyEdit::Ttl => Some(edit::open_form(
                "Set or remove the expiry".into(),
                vec![
                    Field::choice("Expiry", edit::TTL_CHOICES.to_vec(), 0),
                    Field::line(
                        "Seconds from now, or a date as YYYY-MM-DD HH:MM (UTC)",
                        &ttl.map(|ms| (ms / 1000).max(1).to_string())
                            .unwrap_or_default(),
                    ),
                ],
                window,
                cx,
                move |e| edit::ttl(&name, e[0].choice(), &e[1].text()),
                review(at, view, false, guard.clone()),
            )),
        }
    }

    /// "New key…" of a database or a group: the form, its name started
    /// with the group's prefix. Its review reads whether the name is taken
    /// first (`EXISTS`): a key is never replaced by a new one.
    pub(crate) fn redis_new_key(
        &mut self,
        connection: &str,
        db: u32,
        prefix: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        let at = self.redis_where(connection, db);
        self.redis_new_key_then(at, prefix, true, window, cx)
    }

    /// [`Navigator::redis_new_key`], the new key opened in its tab or not
    /// (`open`: the Keys tab chooses it in its list instead, K90 R7).
    pub(crate) fn redis_new_key_then(
        &mut self,
        at: Where,
        prefix: Vec<u8>,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditForm>> {
        let db = at.db;
        if let Some(why) = at.read_only_reason(cx) {
            window.push_notification(Notification::warning(SharedString::from(why)), cx);
            return None;
        }
        let view = cx.entity().downgrade();
        Some(edit::open_form(
            format!("New key in db{db}"),
            edit::new_key_fields(&prefix),
            window,
            cx,
            |e| edit::new_key(e[0].bytes(), e[1].choice(), &e[2].text(), e[3].bytes()),
            move |plan, window, cx| {
                let Some(reader) = at.reader(cx) else {
                    return;
                };
                let name = plan.command[1].clone();
                let exists = bridge::spawn(
                    cx,
                    reader.run(at.db, vec![b"EXISTS".to_vec(), name.clone()]),
                );
                let (at, view) = (at.clone(), view.clone());
                window
                    .spawn(cx, async move |cx| {
                        let taken = exists.await;
                        let _ = cx.update(|window, cx| match taken {
                            Ok(RespValue::Int(0)) => {
                                let command = plan.command.clone();
                                let after = Self::redis_written(
                                    view,
                                    at.clone(),
                                    Next::Open(name, open),
                                    command,
                                );
                                edit::ask_and_write(plan, &at, window, cx, after)
                            }
                            Ok(_) => window.push_notification(
                                Notification::warning(SharedString::from(format!(
                                    "A key named {} exists: nothing was written. Open it to \
                                     change it.",
                                    edit::shown(&name)
                                ))),
                                cx,
                            ),
                            Err(error) => edit::failed(&error, window, cx),
                        });
                    })
                    .detach();
            },
        ))
    }
}

/// What "Copy name" copies for a row.
fn copied_name(row: &Row) -> Option<String> {
    match row {
        Row::Database(db) => Some(format!("db{db}")),
        Row::Group { prefix, .. } => Some(KeyName(prefix.clone()).display()),
        Row::Key { name, .. } => Some(KeyName(name.clone()).display()),
        Row::More(_) | Row::Line(_) => None,
    }
}

/// The glyph of a key's type.
pub fn kind_glyph(kind: &KeyKind) -> Glyph {
    match kind {
        KeyKind::String => Glyph::Type,
        KeyKind::Hash => Glyph::Hash,
        KeyKind::List => Glyph::List,
        KeyKind::Set => Glyph::Boxes,
        KeyKind::ZSet => Glyph::ListOrdered,
        KeyKind::Stream => Glyph::Activity,
        KeyKind::Other(_) => Glyph::Braces,
    }
}

/// The dialog of a database's key filter: a text, and whether it is a
/// pattern.
fn open_filter(
    view: &Entity<Navigator>,
    connection: &str,
    db: u32,
    filter: Option<KeyFilter>,
    window: &mut Window,
    cx: &mut App,
) {
    let (view, connection) = (view.clone(), connection.to_string());
    super::filter_dialog::open(
        db,
        filter.unwrap_or_default(),
        window,
        cx,
        move |filter, _, cx| {
            view.update(cx, |this, cx| {
                this.redis_set_key_filter(&connection, db, filter, cx)
            });
        },
    );
}

/// The sidebar's setting of the key separator.
pub fn separator(cx: &App) -> String {
    AppState::get(cx).settings.redis_separator.clone()
}
