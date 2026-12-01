//! Oracle's form for a user who logs in, and for the change of the user a
//! schema is (K89 O5c, D-178): name, password typed twice and never shown,
//! default and temporary tablespace from the server's list, a quota, the
//! usual privileges and roles, the account locked or not, the password
//! expired or not. It writes the statements twice ([`kerno_oracle::CreateUser`]):
//! with the password, sent to the server, and with `"***"`, the only text any
//! other surface (the confirmation's preview, a notification, the history, a
//! log) is given. "Create schema" stays `NO AUTHENTICATION` (D-161).

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::radio::RadioGroup;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    TestSupportExt as _, Window, div, px,
};
use kerno_core::{Session, exec};
use kerno_oracle::{CreateUser, NewUser, UserChange};

use crate::bridge;
use crate::tabs::fit_window;

/// Runs once the form is confirmed, with the statements it wrote.
type OnDone = dyn Fn(CreateUser, &mut Window, &mut App);

/// What the form does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// `CREATE USER` and its grants.
    Create,
    /// `ALTER USER` of this user.
    Alter(String),
}

/// The privileges and roles offered as boxes, in this order; `CREATE
/// SESSION` is always granted (the user logs in).
pub const GRANTS: [&str; 10] = [
    "CREATE TABLE",
    "CREATE VIEW",
    "CREATE SEQUENCE",
    "CREATE PROCEDURE",
    "CREATE TRIGGER",
    "CREATE TYPE",
    "CREATE SYNONYM",
    "CONNECT",
    "RESOURCE",
    "DB_DEVELOPER_ROLE",
];

/// The account's state on a change: as it is, locked or unlocked.
const ACCOUNT: [&str; 3] = ["Unchanged", "Locked", "Unlocked"];

/// The server's tablespaces: `(name, temporary)`.
enum Tablespaces {
    Loading,
    Failed(String),
    Ready(Vec<(String, bool)>),
}

pub struct UserForm {
    mode: Mode,
    name: Entity<InputState>,
    password: Entity<InputState>,
    again: Entity<InputState>,
    quota: Entity<InputState>,
    tablespaces: Tablespaces,
    default_tablespace: Option<String>,
    temporary_tablespace: Option<String>,
    grants: Vec<&'static str>,
    locked: bool,
    expired: bool,
    /// On a change: 0 unchanged, 1 lock, 2 unlock.
    account: usize,
    on_done: Rc<OnDone>,
    _loading: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the form on the connection's session `session`.
pub fn open(
    session: Arc<dyn Session>,
    mode: Mode,
    window: &mut Window,
    cx: &mut App,
    on_done: impl Fn(CreateUser, &mut Window, &mut App) + 'static,
) -> Entity<UserForm> {
    let title = match &mode {
        Mode::Create => "Create user".to_string(),
        Mode::Alter(name) => format!("Change user “{name}”"),
    };
    let view = cx.new(|cx| UserForm::new(session, mode, Rc::new(on_done), window, cx));
    let shown = view.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let view = shown.clone();
        dialog
            .title(SharedString::from(title.clone()))
            .w(px(600.))
            // Enter does not run anything: the button does, after the preview.
            .on_ok(|_, _, _| false)
            .content(move |content, _, _| content.child(view.clone()))
    });
    let first = {
        let form = view.read(cx);
        match form.mode {
            Mode::Create => form.name.clone(),
            Mode::Alter(_) => form.password.clone(),
        }
    };
    window.defer(cx, move |window, cx| {
        first.read(cx).focus_handle(cx).focus(window, cx)
    });
    view
}

impl UserForm {
    fn new(
        session: Arc<dyn Session>,
        mode: Mode,
        on_done: Rc<OnDone>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = |placeholder: &'static str,
                    secret: bool,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(secret)
            })
        };
        let name = text("KERNO_APP", false, window, cx);
        let (password_hint, again_hint) = match mode {
            Mode::Create => ("Password", "The same password again"),
            Mode::Alter(_) => ("New password (empty: unchanged)", "The new password again"),
        };
        let password = text(password_hint, true, window, cx);
        let again = text(again_hint, true, window, cx);
        let quota = text("None, UNLIMITED or a size such as 100M", false, window, cx);
        let subscriptions = [&name, &password, &again, &quota]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        let listing = bridge::spawn(cx, async move {
            exec::collect(session, kerno_oracle::TABLESPACES_SQL).await
        });
        let loading = cx.spawn(async move |this, cx| {
            let tablespaces = match listing.await {
                Ok(collected) => Tablespaces::Ready(
                    collected
                        .results
                        .into_iter()
                        .next()
                        .map(|result| result.rows())
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|row| {
                            let mut cells = row.into_iter();
                            let name = cells.next()??;
                            let contents = cells.next().flatten().unwrap_or_default();
                            Some((name, contents == "TEMPORARY"))
                        })
                        .collect(),
                ),
                Err(error) => Tablespaces::Failed(kerno_core::describe(&error).to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.tablespaces = tablespaces;
                cx.notify();
            });
        });
        Self {
            mode,
            name,
            password,
            again,
            quota,
            tablespaces: Tablespaces::Loading,
            default_tablespace: None,
            temporary_tablespace: None,
            grants: Vec::new(),
            locked: false,
            expired: false,
            account: 0,
            on_done,
            _loading: loading,
            _subscriptions: subscriptions,
        }
    }

    /// The statements as they stand, or why there are none.
    pub fn statements(&self, cx: &App) -> Result<CreateUser, String> {
        let password = self.password.read(cx).value().to_string();
        if password != self.again.read(cx).value().as_ref() {
            return Err("The two passwords differ.".into());
        }
        let quota = self.quota.read(cx).value().trim().to_string();
        let quota = (!quota.is_empty()).then_some(quota);
        match &self.mode {
            Mode::Create => {
                let name = self.name.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return Err("Type the user's name.".into());
                }
                if password.is_empty() {
                    return Err("Type a password, twice.".into());
                }
                kerno_oracle::create_user_sql(&NewUser {
                    name,
                    password,
                    default_tablespace: self.default_tablespace.clone(),
                    temporary_tablespace: self.temporary_tablespace.clone(),
                    quota,
                    grants: self.grants.iter().map(|grant| grant.to_string()).collect(),
                    locked: self.locked,
                    expired: self.expired,
                })
                .map_err(|error| error.to_string())
            }
            Mode::Alter(name) => {
                let quota = match (quota, &self.default_tablespace) {
                    (Some(quota), Some(tablespace)) => Some((tablespace.clone(), quota)),
                    (Some(_), None) => {
                        return Err("Choose the tablespace the quota is on.".into());
                    }
                    (None, _) => None,
                };
                let change = UserChange {
                    name: name.clone(),
                    password: (!password.is_empty()).then_some(password),
                    locked: match self.account {
                        1 => Some(true),
                        2 => Some(false),
                        _ => None,
                    },
                    expire: self.expired,
                    quota,
                };
                match kerno_oracle::alter_user_sql(&change) {
                    Ok(Some(made)) => Ok(made),
                    Ok(None) => Err("Nothing to change yet.".into()),
                    Err(error) => Err(error.to_string()),
                }
            }
        }
    }

    /// Chooses the default (or, `temporary`, the temporary) tablespace.
    pub fn set_tablespace(
        &mut self,
        temporary: bool,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match temporary {
            true => self.temporary_tablespace = value,
            false => self.default_tablespace = value,
        }
        cx.notify();
    }

    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(made) = self.statements(cx) else {
            return;
        };
        window.close_dialog(cx);
        // The confirmation opens once this dialog has gone.
        let on_done = self.on_done.clone();
        window.defer(cx, move |window, cx| on_done(made, window, cx));
    }

    fn row(&self, label: &'static str, control: impl IntoElement, cx: &App) -> AnyElement {
        h_flex()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .w(px(170.))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(control))
            .into_any_element()
    }

    fn tablespace_menu(&self, temporary: bool, cx: &mut Context<Self>) -> AnyElement {
        let values: Vec<String> = match &self.tablespaces {
            Tablespaces::Ready(all) => all
                .iter()
                .filter(|(_, is_temporary)| *is_temporary == temporary)
                .map(|(name, _)| name.clone())
                .collect(),
            _ => Vec::new(),
        };
        let current = match temporary {
            true => self.temporary_tablespace.clone(),
            false => self.default_tablespace.clone(),
        };
        let view = cx.entity();
        let shown = current.clone().unwrap_or_else(|| match self.mode {
            Mode::Create => "Database default".into(),
            Mode::Alter(_) => "None".into(),
        });
        let none = match self.mode {
            Mode::Create => "Database default",
            Mode::Alter(_) => "None",
        };
        let menu = move |mut menu: PopupMenu, window: &mut Window, _: &mut Context<PopupMenu>| {
            for value in std::iter::once(None).chain(values.iter().cloned().map(Some)) {
                let view = view.clone();
                let label = value.clone().unwrap_or_else(|| none.into());
                menu = menu.item(
                    PopupMenuItem::new(SharedString::from(label))
                        .checked(value == current)
                        .on_click(move |_, _, cx| {
                            let value = value.clone();
                            view.update(cx, |this, cx| this.set_tablespace(temporary, value, cx))
                        }),
                );
            }
            fit_window(menu, window)
        };
        Button::new(if temporary {
            "user-temporary-tablespace"
        } else {
            "user-default-tablespace"
        })
        .outline()
        .small()
        .label(SharedString::from(shown))
        .dropdown_caret(true)
        .disabled(!matches!(self.tablespaces, Tablespaces::Ready(_)))
        .dropdown_menu(menu)
        .into_any_element()
    }
}

impl Render for UserForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let statements = self.statements(cx);
        let creates = self.mode == Mode::Create;
        let status = match &self.tablespaces {
            Tablespaces::Loading => Some("Reading the server's tablespaces…".to_string()),
            Tablespaces::Failed(error) => Some(format!(
                "The server's tablespaces could not be read: the user can still be made with the \
                 database's defaults.\n{error}"
            )),
            Tablespaces::Ready(_) => None,
        };
        let grants = GRANTS.map(|grant| {
            let checked = self.grants.contains(&grant);
            Checkbox::new(SharedString::from(format!("user-grant-{grant}")))
                .label(grant)
                .checked(checked)
                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                    this.grants.retain(|g| *g != grant);
                    if *checked {
                        this.grants.push(grant);
                    }
                    cx.notify();
                }))
                .into_any_element()
        });
        let default_menu = self.tablespace_menu(false, cx);
        let temporary_menu = creates.then(|| self.tablespace_menu(true, cx));
        let explanation = match &self.mode {
            Mode::Create => {
                "A user who logs in, with its schema. The password is never shown: the preview \
                 below and the confirmation write it \"***\"."
            }
            Mode::Alter(_) => {
                "Leave a field empty to keep it as it is. A new password is never shown: the \
                 preview below writes it \"***\"."
            }
        };
        let preview = match &statements {
            Ok(made) => made.shown.join(";\n"),
            Err(reason) => reason.clone(),
        };
        let theme = cx.theme();
        v_flex()
            .id("user-form")
            .test_support()
            .gap_3()
            .pt_1()
            .child(div().text_sm().child(explanation))
            .when(creates, |this| {
                this.child(self.row("Name", Input::new(&self.name).small().id("user-name"), cx))
            })
            .child(self.row(
                if creates { "Password" } else { "New password" },
                Input::new(&self.password).small().id("user-password"),
                cx,
            ))
            .child(self.row(
                "Password again",
                Input::new(&self.again).small().id("user-password-again"),
                cx,
            ))
            .child(self.row(
                if creates {
                    "Default tablespace"
                } else {
                    "Quota on tablespace"
                },
                default_menu,
                cx,
            ))
            .children(temporary_menu.map(|menu| self.row("Temporary tablespace", menu, cx)))
            .child(self.row(
                if creates {
                    "Quota on the default"
                } else {
                    "Quota"
                },
                Input::new(&self.quota).small().id("user-quota"),
                cx,
            ))
            .when(creates, |this| {
                this.child(
                    self.row(
                        "Privileges and roles",
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("CREATE SESSION is always granted: the user logs in."),
                            )
                            .child(h_flex().flex_wrap().gap_x_3().gap_y_1().children(grants)),
                        cx,
                    ),
                )
            })
            .map(|this| match &self.mode {
                Mode::Create => this.child(
                    self.row(
                        "Account",
                        h_flex()
                            .gap_3()
                            .child(
                                Checkbox::new("user-locked")
                                    .label("Locked")
                                    .checked(self.locked)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.locked = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("user-expired")
                                    .label("Password expired (changed at first login)")
                                    .checked(self.expired)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.expired = *checked;
                                        cx.notify();
                                    })),
                            ),
                        cx,
                    ),
                ),
                Mode::Alter(_) => this.child(
                    self.row(
                        "Account",
                        h_flex()
                            .gap_3()
                            .child(
                                RadioGroup::horizontal("user-account")
                                    .children(ACCOUNT)
                                    .selected_index(Some(self.account))
                                    .on_click(cx.listener(|this, index: &usize, _, cx| {
                                        this.account = *index;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("user-expired")
                                    .label("Expire the password")
                                    .checked(self.expired)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.expired = *checked;
                                        cx.notify();
                                    })),
                            ),
                        cx,
                    ),
                ),
            })
            .children(status.map(|status| {
                div()
                    .id("user-status")
                    .test_support()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(status))
            }))
            .child(
                div()
                    .id("user-preview")
                    .test_support()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .font_family(theme.mono_font_family.clone())
                    .text_sm()
                    .when(statements.is_err(), |this| {
                        this.text_color(theme.muted_foreground)
                    })
                    .child(SharedString::from(preview.clone()))
                    .test_text(preview),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("user-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("user-review")
                            .primary()
                            .label(if creates { "Create…" } else { "Change…" })
                            .disabled(statements.is_err())
                            .on_click(cx.listener(|this, _, window, cx| this.done(window, cx))),
                    ),
            )
    }
}
