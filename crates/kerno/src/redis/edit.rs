//! The key edits of a Redis connection (M13 R4, D-173): each one command,
//! shown as it will be sent and asked through the app's confirmation, sent
//! with the [`Yes`](super::Yes) only. Redis has no undo, so there are no
//! pending edits: an edit is sent when the user says yes, or not at all.
//!
//! A form ([`EditForm`]) takes what the edit needs (a name, a value, a
//! score), each byte string typed as text, as hex (any bytes: a value that
//! is not UTF-8 opens as hex and is never re-encoded) or, for a document,
//! as JSON checked before it is sent. Its Review button builds the command
//! and opens the confirmation; nothing is sent from the form.

use std::rc::Rc;

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, TestSupportExt as _,
    Window, div, px,
};
use kerno_core::keyvalue::{KeyKind, RespValue};
use kerno_core::{Result, describe};

use super::{Check, Expect, Guard, Guarded, Question, Reader, shown_line};
use crate::bridge;
use crate::connections::manager::{Connections, Status};

/// What the key tab and the tree say of their edits.
pub const NO_UNDO: &str = "Redis has no undo: each edit is one command, shown and asked before \
                           it is sent, and done once you said yes.";

/// What an edit sends and how it is asked.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub title: String,
    pub explanation: String,
    pub command: Vec<Vec<u8>>,
    pub action: &'static str,
    pub destructive: bool,
    /// What must still hold for the command to be sent (D-180): an edit of
    /// a value that exists, or a new key that must not.
    pub guard: Option<Guard>,
}

impl Plan {
    /// This plan, sent only if `guard` still holds.
    pub fn guarded(self, guard: Guard) -> Self {
        Self {
            guard: Some(guard),
            ..self
        }
    }
}

/// A [`Guard`] on `name`'s type and on reads of what the dialog showed.
pub fn guard(name: &[u8], kind: Option<&KeyKind>, reads: Vec<Check>) -> Guard {
    let mut checks: Vec<Check> = kind
        .map(|kind| Check {
            read: vec![word("TYPE"), name.to_vec()],
            expect: Expect::Kind(kind.clone()),
        })
        .into_iter()
        .collect();
    checks.extend(reads);
    Guard {
        keys: vec![name.to_vec()],
        checks,
    }
}

/// A read of a [`Check`] from its words and bytes.
pub fn check(read: &[&[u8]], expect: Expect) -> Check {
    Check {
        read: read.iter().map(|part| part.to_vec()).collect(),
        expect,
    }
}

/// What a write refused because the key changed says (D-180).
pub const CHANGED: &str = "Changed since Kerno read it, so nothing was written";

/// The error code a changed key's refusal carries to [`failed_text`].
const CHANGED_CODE: &str = "KERNO-CHANGED";

/// What the key holds now, in words, from the reply a check read instead.
fn changed_now(now: Option<&RespValue>) -> String {
    match now {
        None => "another client wrote to it between Kerno's check and the write (EXEC ran \
                 nothing)"
            .into(),
        Some(RespValue::Nil) => "it is no longer there".into(),
        Some(RespValue::Bulk(bytes)) => format!("it now holds {}", quoted(bytes)),
        Some(RespValue::Simple(word)) if word == "none" => "the key no longer exists".into(),
        Some(RespValue::Simple(word)) => {
            format!("the key is now of type {}", shown(word.as_bytes()))
        }
        Some(RespValue::Double(number)) => format!("it now holds {number}"),
        Some(RespValue::Int(0)) => "it is no longer there".into(),
        Some(RespValue::Int(_)) => "a key with that name exists now".into(),
        Some(RespValue::Array(items)) if items.is_empty() => "it is no longer there".into(),
        Some(_) => "the server answers something else now".into(),
    }
}

/// Where an edit goes: a connection and one of its databases.
#[derive(Clone)]
pub struct Where {
    pub connections: Entity<Connections>,
    pub connection: String,
    pub db: u32,
}

impl Where {
    /// The connection's door, when it is open.
    pub fn reader(&self, cx: &App) -> Option<Reader> {
        let connections = self.connections.read(cx);
        if !matches!(
            connections.status(&self.connection),
            Status::Connected { .. }
        ) {
            return None;
        }
        connections
            .meta_session(&self.connection)
            .and_then(Reader::new)
    }

    /// Why nothing can be edited here, when nothing can: a read-only
    /// connection, said as the SQL data tab says it.
    pub fn read_only_reason(&self, cx: &App) -> Option<String> {
        let saved = self.connections.read(cx).get(&self.connection)?;
        saved.config.read_only.then(|| {
            format!(
                "“{}” is a read-only connection: Kerno sends it nothing that writes. To write, \
                 turn Read-only off in the connection's settings.",
                saved.config.name
            )
        })
    }
}

/// A reason short enough for a menu entry: its first sentence or clause.
pub fn short(why: &str) -> &str {
    let end = [". ", ": "]
        .iter()
        .filter_map(|cut| why.find(cut))
        .min()
        .unwrap_or(why.len());
    why[..end].trim_end_matches('.')
}

/// What a yes given after the connection was closed or opened again says.
pub const REOPENED: &str = "The connection was closed or opened again while you were asked: \
                            nothing was sent. Try again.";

/// Whether a write on `at` asks twice now (its environment, that
/// environment's rules, its role): read when a dialog opens and again at its
/// yes (K90 review, D-179).
pub fn asks_twice(at: &Where, cx: &App) -> bool {
    let environments = &crate::state::AppState::get(cx).settings.environments;
    (at.connections.read(cx).get(&at.connection))
        .is_some_and(|saved| saved.config.rules(environments).confirm_writes_twice)
}

/// Why a yes no longer holds for what was asked, its session aside: the
/// connection was made read-only (only for a write: a read asked about
/// still runs), or a write asked once would now be asked twice
/// (production, a stricter rule, a role) and was not.
pub fn settings_changed(at: &Where, asked_twice: bool, writes: bool, cx: &App) -> Option<String> {
    if let Some(why) = at.read_only_reason(cx).filter(|_| writes) {
        return Some(why);
    }
    (writes && !asked_twice && asks_twice(at, cx)).then(|| {
        "The connection's environment now asks twice before a write, and you were asked once: \
         nothing was sent. Try again."
            .into()
    })
}

/// Why a yes given in a dialog no longer holds, when it does not: what
/// [`settings_changed`] says, or the connection closed or opened again (a
/// new session, perhaps to another server) while the dialog was open.
/// Asked at the yes, before anything is sent.
pub fn changed_since(
    at: &Where,
    asked: &Reader,
    asked_twice: bool,
    writes: bool,
    cx: &App,
) -> Option<String> {
    if let Some(why) = settings_changed(at, asked_twice, writes, cx) {
        return Some(why);
    }
    match at.reader(cx) {
        Some(live) if live.same_session(asked) => None,
        _ => Some(REOPENED.into()),
    }
}

/// What a write's reply does next.
pub type After = Rc<dyn Fn(Result<RespValue>, &mut Window, &mut App)>;

/// Asks for `plan` on `at` and sends it with the yes, off the UI thread;
/// `after` gets the server's reply. A read-only connection is refused
/// before any dialog, in words.
pub fn ask_and_write(plan: Plan, at: &Where, window: &mut Window, cx: &mut App, after: After) {
    if let Some(why) = at.read_only_reason(cx) {
        window.push_notification(Notification::warning(SharedString::from(why)), cx);
        return;
    }
    let Some(reader) = at.reader(cx) else {
        window.push_notification(
            Notification::warning(
                "The connection is not open: connect it (its row in the sidebar), then try again.",
            ),
            cx,
        );
        return;
    };
    let saved = at
        .connections
        .read(cx)
        .get(&at.connection)
        .map(|saved| saved.config.clone());
    let lock = match &plan.guard {
        Some(_) => " Kerno sends it only if the key is still as it read it.",
        None => "",
    };
    let question = Question {
        title: plan.title,
        explanation: format!("{} Redis has no undo.{lock}", plan.explanation),
        commands: vec![plan.command],
        action: plan.action,
        destructive: plan.destructive,
        writes: true,
        connection: saved.as_ref().map(|c| c.name.clone()).unwrap_or_default(),
        environment: (saved.as_ref())
            .map(|c| c.environment.clone())
            .unwrap_or_default(),
        role: saved.and_then(|c| c.role()),
    };
    let (db, at, asked_twice) = (at.db, at.clone(), asks_twice(at, cx));
    let guard = plan.guard;
    super::ask(
        question,
        window,
        cx,
        move |yes, window, cx| {
            if let Some(why) = changed_since(&at, &reader, asked_twice, true, cx) {
                window.push_notification(Notification::warning(SharedString::from(why)), cx);
                return;
            }
            let task = match guard.clone() {
                Some(guard) => {
                    let written = reader.write_if_unchanged(db, yes, guard);
                    bridge::spawn(cx, async move {
                        match written.await? {
                            Guarded::Written(reply) => Ok(reply),
                            Guarded::Changed(now) => Err(kerno_core::Error::Db(Box::new(
                                kerno_core::error::DbError {
                                    message: changed_now(now.as_ref()),
                                    code: Some(CHANGED_CODE.into()),
                                    ..Default::default()
                                },
                            ))),
                        }
                    })
                }
                None => bridge::spawn(cx, reader.write(db, yes)),
            };
            let after = after.clone();
            window
                .spawn(cx, async move |cx| {
                    let reply = task.await;
                    let _ = cx.update(|window, cx| after(reply, window, cx));
                })
                .detach();
        },
        |_| {},
    );
}

/// What a failed write says, plain words first.
pub fn failed(error: &kerno_core::Error, window: &mut Window, cx: &mut App) {
    let said = failed_text(error);
    super::record::said(&said);
    window.push_notification(Notification::error(SharedString::from(said)), cx);
}

/// What a lost connection or an unreadable reply says of a write: the
/// server may have run it (K90 review, D-179).
pub const MAYBE_WRITTEN: &str = "Kerno cannot tell whether the server ran it: the connection was \
                                 lost, or its reply could not be read. Read the key again before \
                                 you try again";

/// The words of [`failed`].
pub fn failed_text(error: &kerno_core::Error) -> String {
    match error {
        kerno_core::Error::Db(db) if db.code.as_deref() == Some(CHANGED_CODE) => format!(
            "{CHANGED}: {}. Check its new value, then edit it again.",
            db.message
        ),
        kerno_core::Error::Db(db) if db.code.as_deref() == Some("NOPERM") => format!(
            "The server refused it: this user may not run that command ({}). Ask the server's \
             administrator for this permission, or connect as a user who has it.",
            db.message
        ),
        // Sent, perhaps run: never "not written".
        kerno_core::Error::Closed(_) | kerno_core::Error::Protocol(_) => {
            format!("{MAYBE_WRITTEN} ({}).", describe(error))
        }
        other => format!("Not written: {}", describe(other)),
    }
}

// The form -------------------------------------------------------------------------

/// How a field's bytes are typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Text,
    Hex,
    /// Text that must be JSON.
    Json,
}

/// What a field is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A name (a key, a field, a member): one line, text or hex.
    Name,
    /// A value: several lines, text or hex, or JSON when `json`.
    Value { json: bool },
    /// A number or an id: one line of text.
    Line,
    /// One of these choices.
    Choice(Vec<&'static str>),
}

/// A field of a form.
#[derive(Debug, Clone)]
pub struct Field {
    pub label: &'static str,
    pub kind: Kind,
    /// What it holds at first (bytes; a choice's index as its first byte).
    pub initial: Vec<u8>,
}

impl Field {
    pub fn name(label: &'static str, initial: &[u8]) -> Self {
        Self {
            label,
            kind: Kind::Name,
            initial: initial.to_vec(),
        }
    }

    pub fn value(label: &'static str, initial: &[u8], json: bool) -> Self {
        Self {
            label,
            kind: Kind::Value { json },
            initial: initial.to_vec(),
        }
    }

    pub fn line(label: &'static str, initial: &str) -> Self {
        Self {
            label,
            kind: Kind::Line,
            initial: initial.as_bytes().to_vec(),
        }
    }

    pub fn choice(label: &'static str, choices: Vec<&'static str>, initial: usize) -> Self {
        Self {
            label,
            kind: Kind::Choice(choices),
            initial: vec![initial as u8],
        }
    }
}

/// What a field holds once read: its bytes, or the index of its choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entered {
    Bytes(Vec<u8>),
    Choice(usize),
}

impl Entered {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Choice(_) => &[],
        }
    }

    pub fn choice(&self) -> usize {
        match self {
            Self::Choice(at) => *at,
            Self::Bytes(_) => 0,
        }
    }

    /// The bytes as text (a number, an id).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(self.bytes()).trim().to_string()
    }
}

/// Builds an edit's plan from what the fields hold, or says why not.
pub type Build = dyn Fn(&[Entered]) -> std::result::Result<Plan, String>;

/// Receives the plan the user reviews.
pub type OnReview = dyn Fn(Plan, &mut Window, &mut App);

enum State {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
    Choice(usize),
}

struct FormField {
    field: Field,
    state: State,
    mode: Mode,
    /// Why the mode could not change (hex that is not text).
    note: Option<String>,
}

/// A small form for one edit; its Review button opens the confirmation.
pub struct EditForm {
    fields: Vec<FormField>,
    build: Rc<Build>,
    on_review: Rc<OnReview>,
    _subscriptions: Vec<Subscription>,
}

/// Opens a form titled `title` with `fields`; Review gives the plan to
/// `on_review` (which asks), once `build` makes one.
pub fn open_form(
    title: String,
    fields: Vec<Field>,
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(&[Entered]) -> std::result::Result<Plan, String> + 'static,
    on_review: impl Fn(Plan, &mut Window, &mut App) + 'static,
) -> Entity<EditForm> {
    let view = cx.new(|cx| {
        let mut subscriptions = Vec::new();
        let fields = fields
            .into_iter()
            .map(|field| {
                let (mode, text) = initial_text(&field);
                let state = match &field.kind {
                    Kind::Choice(_) => {
                        State::Choice(usize::from(field.initial.first().copied().unwrap_or(0)))
                    }
                    Kind::Value { .. } => {
                        let area = cx.new(|cx| {
                            TextareaState::new(window, cx)
                                .auto_grow(3, 10)
                                .default_value(text)
                        });
                        subscriptions
                            .push(cx.subscribe(&area, |_, _, _: &InputEvent, cx| cx.notify()));
                        State::Area(area)
                    }
                    Kind::Name | Kind::Line => {
                        let line = cx.new(|cx| InputState::new(window, cx).default_value(text));
                        subscriptions
                            .push(cx.subscribe(&line, |_, _, _: &InputEvent, cx| cx.notify()));
                        State::Line(line)
                    }
                };
                FormField {
                    field,
                    state,
                    mode,
                    note: None,
                }
            })
            .collect();
        EditForm {
            fields,
            build: Rc::new(build),
            on_review: Rc::new(on_review),
            _subscriptions: subscriptions,
        }
    });
    let shown = view.clone();
    let title = SharedString::from(title);
    window.open_dialog(cx, move |dialog, _, _| {
        let view = shown.clone();
        dialog
            .title(title.clone())
            .w(px(560.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, _| content.child(view.clone()))
    });
    view
}

/// A field's mode and text at first: hex for bytes that are not UTF-8.
fn initial_text(field: &Field) -> (Mode, String) {
    match (&field.kind, std::str::from_utf8(&field.initial)) {
        (Kind::Choice(_), _) => (Mode::Text, String::new()),
        (Kind::Name | Kind::Value { .. }, Err(_)) => (Mode::Hex, hex(&field.initial)),
        (_, Ok(text)) => (Mode::Text, text.to_string()),
        (Kind::Line, Err(_)) => (Mode::Text, String::from_utf8_lossy(&field.initial).into()),
    }
}

/// Bytes as hex pairs, a space between them.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The bytes of hex digits, spaces and line breaks ignored.
pub fn unhex(text: &str) -> std::result::Result<Vec<u8>, String> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return Err("the hex has an odd number of digits".into());
    }
    digits
        .chunks(2)
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| format!("“{}” is not a hex byte", String::from_utf8_lossy(pair)))
        })
        .collect()
}

impl EditForm {
    fn text(&self, at: usize, cx: &App) -> String {
        match &self.fields[at].state {
            State::Line(line) => line.read(cx).value().to_string(),
            State::Area(area) => area.read(cx).value().to_string(),
            State::Choice(_) => String::new(),
        }
    }

    /// Sets field `at`'s text (as typed, in its mode); for tests and the
    /// mode switch.
    pub fn set_text(&mut self, at: usize, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        match &self.fields[at].state {
            State::Line(line) => line.update(cx, |line, cx| line.set_value(text, window, cx)),
            State::Area(area) => area.update(cx, |area, cx| area.set_value(text, window, cx)),
            State::Choice(_) => {}
        }
        cx.notify();
    }

    /// How field `at` is typed; for tests.
    #[cfg(test)]
    pub fn mode(&self, at: usize) -> Mode {
        self.fields[at].mode
    }

    /// Picks choice `index` of field `at`.
    pub fn choose(&mut self, at: usize, index: usize, cx: &mut Context<Self>) {
        if let State::Choice(choice) = &mut self.fields[at].state {
            *choice = index;
        }
        cx.notify();
    }

    /// Switches field `at` to `mode`, its text converted: hex that is not
    /// UTF-8 stays hex, and says why.
    pub fn set_mode(&mut self, at: usize, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let was = self.fields[at].mode;
        if was == mode {
            return;
        }
        let text = self.text(at, cx);
        let converted = match (was, mode) {
            (Mode::Hex, _) => match unhex(&text).map(String::from_utf8) {
                Ok(Ok(text)) => Some(text),
                Ok(Err(_)) => {
                    self.fields[at].note =
                        Some("These bytes are not UTF-8 text: they stay as hex.".into());
                    cx.notify();
                    return;
                }
                Err(why) => {
                    self.fields[at].note = Some(format!("Not switched: {why}."));
                    cx.notify();
                    return;
                }
            },
            (_, Mode::Hex) => Some(hex(text.as_bytes())),
            _ => None,
        };
        self.fields[at].mode = mode;
        self.fields[at].note = None;
        if let Some(text) = converted {
            self.set_text(at, &text, window, cx);
        }
        cx.notify();
    }

    /// What the fields hold, or why one cannot be read.
    pub fn entered(&self, cx: &App) -> std::result::Result<Vec<Entered>, String> {
        (0..self.fields.len())
            .map(|at| {
                let field = &self.fields[at];
                if let State::Choice(choice) = field.state {
                    return Ok(Entered::Choice(choice));
                }
                let text = self.text(at, cx);
                let bytes = match field.mode {
                    Mode::Hex => {
                        unhex(&text).map_err(|why| format!("{}: {why}.", field.field.label))?
                    }
                    Mode::Json => {
                        serde_json::from_str::<serde_json::Value>(&text).map_err(|error| {
                            format!("{}: this is not JSON ({error}).", field.field.label)
                        })?;
                        text.into_bytes()
                    }
                    Mode::Text => text.into_bytes(),
                };
                Ok(Entered::Bytes(bytes))
            })
            .collect()
    }

    /// The plan the fields make now, or why there is none.
    pub fn plan(&self, cx: &App) -> std::result::Result<Plan, String> {
        (self.build)(&self.entered(cx)?)
    }

    /// Review: the form closes and the confirmation opens.
    pub fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(plan) = self.plan(cx) else {
            return;
        };
        let on_review = self.on_review.clone();
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| on_review(plan, window, cx));
    }
}

impl Render for EditForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let plan = self.plan(cx);
        let fields = self.fields.iter().enumerate().map(|(at, field)| {
            let modes: Vec<(Mode, &str)> = match field.field.kind {
                Kind::Name => vec![(Mode::Text, "Text"), (Mode::Hex, "Hex")],
                Kind::Value { json: false } => vec![(Mode::Text, "Text"), (Mode::Hex, "Hex")],
                Kind::Value { json: true } => vec![
                    (Mode::Text, "Text"),
                    (Mode::Json, "JSON"),
                    (Mode::Hex, "Hex"),
                ],
                Kind::Line | Kind::Choice(_) => Vec::new(),
            };
            let selected = modes.iter().position(|(mode, _)| *mode == field.mode);
            let switch = (!modes.is_empty()).then(|| {
                let tabs = modes.clone();
                TabBar::new(("redis-edit-mode", at))
                    .underline()
                    .selected_index(selected.unwrap_or(0))
                    .on_click(cx.listener(move |this, index: &usize, window, cx| {
                        if let Some((mode, _)) = tabs.get(*index) {
                            this.set_mode(at, *mode, window, cx);
                        }
                    }))
                    .children(modes.iter().map(|(_, label)| Tab::new().label(*label)))
            });
            let input = match &field.state {
                State::Line(line) => Input::new(line)
                    .id(("redis-edit-field", at))
                    .into_any_element(),
                State::Area(area) => div()
                    .id(("redis-edit-field", at))
                    .test_support()
                    .child(Textarea::new(area))
                    .into_any_element(),
                State::Choice(choice) => {
                    let Kind::Choice(choices) = &field.field.kind else {
                        unreachable!("a choice field")
                    };
                    TabBar::new(("redis-edit-choice", at))
                        .selected_index(*choice)
                        .on_click(cx.listener(move |this, index: &usize, _, cx| {
                            this.choose(at, *index, cx)
                        }))
                        .children(choices.iter().map(|label| Tab::new().label(*label)))
                        .into_any_element()
                }
            };
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(field.field.label),
                        )
                        .children(switch),
                )
                .child(input)
                .children(field.note.clone().map(|note| {
                    div()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(SharedString::from(note))
                }))
        });
        let preview = match &plan {
            Ok(plan) => shown_line(&plan.command),
            Err(why) => why.clone(),
        };
        v_flex()
            .id("redis-edit-form")
            .test_support()
            .gap_3()
            .pt_1()
            .children(fields)
            .child(
                div()
                    .id("redis-edit-preview")
                    .test_support()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .text_sm()
                    .map(|this| match plan.is_ok() {
                        true => this.font_family(theme.mono_font_family.clone()),
                        false => this.text_color(theme.muted_foreground),
                    })
                    .child(SharedString::from(preview.clone()))
                    .test_text(preview),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(NO_UNDO),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("redis-edit-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("redis-edit-review")
                            .primary()
                            .label("Review…")
                            .disabled(plan.is_err())
                            .on_click(cx.listener(|this, _, window, cx| this.review(window, cx))),
                    ),
            )
    }
}

// The plans --------------------------------------------------------------------------

fn word(word: &str) -> Vec<u8> {
    word.as_bytes().to_vec()
}

/// A name as the dialogs and notifications say it: cut past
/// [`super::NAME_SHOWN`] bytes, the rest said (D-184).
pub fn shown(name: &[u8]) -> String {
    super::label(name)
}

/// A value as a dialog quotes it: cut to 80 characters.
pub fn quoted(value: &[u8]) -> String {
    let text = shown(value);
    match text.chars().count() > 80 {
        true => format!("“{}…”", text.chars().take(80).collect::<String>()),
        false => format!("“{text}”"),
    }
}

/// `UNLINK key`.
pub fn delete(name: &[u8]) -> Plan {
    Plan {
        title: "Delete this key?".into(),
        explanation: format!(
            "Deletes the key {} and its whole value (UNLINK: the server frees the memory in the \
             background).",
            shown(name)
        ),
        command: vec![word("UNLINK"), name.to_vec()],
        action: "Delete",
        destructive: true,
        guard: None,
    }
}

/// `RENAMENX old new`: nothing happens when the new name is taken.
pub fn rename(name: &[u8], to: &[u8]) -> std::result::Result<Plan, String> {
    if to.is_empty() {
        return Err("Type the new name.".into());
    }
    if to == name {
        return Err("The new name is the key's name.".into());
    }
    Ok(Plan {
        title: "Rename this key?".into(),
        explanation: format!(
            "Renames the key {} to {}. RENAMENX does nothing when a key already has that name: \
             Kerno then asks whether to replace it.",
            shown(name),
            shown(to)
        ),
        command: vec![word("RENAMENX"), name.to_vec(), to.to_vec()],
        action: "Rename",
        destructive: false,
        guard: None,
    })
}

/// `RENAME old new` over a key that exists, once RENAMENX said it does.
pub fn rename_over(name: &[u8], to: &[u8]) -> Plan {
    Plan {
        title: "Replace the other key?".into(),
        explanation: format!(
            "A key named {} exists. RENAME replaces it with {}: its value is lost.",
            shown(to),
            shown(name)
        ),
        command: vec![word("RENAME"), name.to_vec(), to.to_vec()],
        action: "Replace it",
        destructive: true,
        guard: None,
    }
}

/// `COPY key new`: nothing happens when the new name is taken.
pub fn duplicate(name: &[u8], to: &[u8]) -> std::result::Result<Plan, String> {
    if to.is_empty() || to == name {
        return Err("Type a name for the copy.".into());
    }
    Ok(Plan {
        title: "Duplicate this key?".into(),
        explanation: format!(
            "Copies the key {} and its value to {} (COPY: nothing is written when that name is \
             taken). The copy has no time to live.",
            shown(name),
            shown(to)
        ),
        command: vec![word("COPY"), name.to_vec(), to.to_vec()],
        action: "Duplicate",
        destructive: false,
        guard: None,
    })
}

/// The choices of the TTL form.
pub const TTL_CHOICES: [&str; 3] = ["In seconds", "At a date (UTC)", "Remove the expiry"];

/// `EXPIRE key s`, `EXPIREAT key t` or `PERSIST key`.
pub fn ttl(name: &[u8], choice: usize, text: &str) -> std::result::Result<Plan, String> {
    let (command, said) = match choice {
        2 => (
            vec![word("PERSIST"), name.to_vec()],
            "Removes the key's expiry: it stays until deleted.".to_string(),
        ),
        0 => {
            let seconds: u64 = text
                .parse()
                .ok()
                .filter(|seconds| *seconds > 0)
                .ok_or("Type a number of seconds, 1 or more.")?;
            (
                vec![word("EXPIRE"), name.to_vec(), word(&seconds.to_string())],
                format!(
                    "The key expires in {seconds} s, then the server deletes it (EXPIRE, in place \
                     of any expiry it had)."
                ),
            )
        }
        _ => {
            let at = unix_seconds(text)?;
            (
                vec![word("EXPIREAT"), name.to_vec(), word(&at.to_string())],
                format!(
                    "The key expires at {text} UTC (Unix time {at}), then the server deletes it; a \
                     time already past deletes it now."
                ),
            )
        }
    };
    Ok(Plan {
        title: "Change the key's expiry?".into(),
        explanation: format!("{} Key: {}.", said, shown(name)),
        command,
        action: "Set",
        destructive: false,
        guard: None,
    })
}

/// Seconds since the Unix epoch of `YYYY-MM-DD`, `YYYY-MM-DD HH:MM` or
/// `YYYY-MM-DD HH:MM:SS`, read as UTC.
pub fn unix_seconds(text: &str) -> std::result::Result<i64, String> {
    let bad = || "Type a date as YYYY-MM-DD HH:MM (UTC).".to_string();
    let (date, time) = text
        .trim()
        .split_once([' ', 'T'])
        .unwrap_or((text.trim(), ""));
    let parts: Vec<i64> = date
        .split('-')
        .map(|part| part.parse().map_err(|_| bad()))
        .collect::<std::result::Result<_, _>>()?;
    let [year, month, day] = parts[..] else {
        return Err(bad());
    };
    let clock: Vec<i64> = match time.trim() {
        "" => vec![0, 0, 0],
        time => time
            .split(':')
            .map(|part| part.parse().map_err(|_| bad()))
            .collect::<std::result::Result<_, _>>()?,
    };
    let (hour, minute, second) = match clock[..] {
        [h, m] => (h, m, 0),
        [h, m, s] => (h, m, s),
        _ => return Err(bad()),
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return Err(bad());
    }
    // Howard Hinnant's days from a civil date.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// `SET key value KEEPTTL`: the whole value replaced, its TTL kept.
pub fn set_string(name: &[u8], value: &[u8], was: usize) -> Plan {
    Plan {
        title: "Replace the value?".into(),
        explanation: format!(
            "Replaces the whole value of {} ({was} bytes when Kerno read it) with {} bytes. Its \
             time to live is kept (KEEPTTL).",
            shown(name),
            value.len()
        ),
        command: vec![word("SET"), name.to_vec(), value.to_vec(), word("KEEPTTL")],
        action: "Replace",
        destructive: false,
        guard: None,
    }
}

/// `JSON.SET key $ document`: the whole document replaced.
pub fn set_document(name: &[u8], document: &[u8]) -> Plan {
    Plan {
        title: "Replace the document?".into(),
        explanation: format!(
            "Replaces the whole JSON document of {} (JSON.SET at the root, $). Its time to live \
             is kept.",
            shown(name)
        ),
        command: vec![
            word("JSON.SET"),
            name.to_vec(),
            word("$"),
            document.to_vec(),
        ],
        action: "Replace",
        destructive: false,
        guard: None,
    }
}

/// `HSETNX key field value`: a field that exists is left as it is.
pub fn add_field(name: &[u8], field: &[u8], value: &[u8]) -> std::result::Result<Plan, String> {
    if field.is_empty() {
        return Err("Type the field's name.".into());
    }
    Ok(Plan {
        title: "Add this field?".into(),
        explanation: format!(
            "Adds the field {} to the hash {} (HSETNX: nothing is written when the field exists).",
            shown(field),
            shown(name)
        ),
        command: vec![
            word("HSETNX"),
            name.to_vec(),
            field.to_vec(),
            value.to_vec(),
        ],
        action: "Add",
        destructive: false,
        guard: None,
    })
}

/// `HSET key field value` over the value read.
pub fn set_field(name: &[u8], field: &[u8], value: &[u8], read: &[u8]) -> Plan {
    Plan {
        title: "Change this field?".into(),
        explanation: format!(
            "Sets the field {} of {} to the new value. Kerno read {} there.",
            shown(field),
            shown(name),
            quoted(read)
        ),
        command: vec![word("HSET"), name.to_vec(), field.to_vec(), value.to_vec()],
        action: "Change",
        destructive: false,
        guard: None,
    }
}

/// `HDEL key field`.
pub fn remove_field(name: &[u8], field: &[u8]) -> Plan {
    Plan {
        title: "Remove this field?".into(),
        explanation: format!(
            "Removes the field {} and its value from the hash {} (a hash left empty is deleted).",
            shown(field),
            shown(name)
        ),
        command: vec![word("HDEL"), name.to_vec(), field.to_vec()],
        action: "Remove",
        destructive: true,
        guard: None,
    }
}

/// The choices of the push form.
pub const PUSH_CHOICES: [&str; 2] = ["At the head (LPUSH)", "At the tail (RPUSH)"];

/// `LPUSH` or `RPUSH key item`.
pub fn push(name: &[u8], tail: bool, item: &[u8]) -> Plan {
    let (verb, end) = match tail {
        true => ("RPUSH", "tail (after the last item)"),
        false => ("LPUSH", "head (before item 0)"),
    };
    Plan {
        title: "Add this item?".into(),
        explanation: format!("Adds the item at the {end} of the list {}.", shown(name)),
        command: vec![word(verb), name.to_vec(), item.to_vec()],
        action: "Add",
        destructive: false,
        guard: None,
    }
}

/// `LSET key index item`, saying the item read there.
pub fn set_item(name: &[u8], index: u64, item: &[u8], read: &[u8]) -> Plan {
    Plan {
        title: "Change this item?".into(),
        explanation: format!(
            "Sets item {index} of the list {}. Kerno read {} there.",
            shown(name),
            quoted(read)
        ),
        command: vec![
            word("LSET"),
            name.to_vec(),
            word(&index.to_string()),
            item.to_vec(),
        ],
        action: "Change",
        destructive: false,
        guard: None,
    }
}

/// Why a list item is not removed by its position.
pub const NO_REMOVE_BY_INDEX: &str = "Redis has no command to remove an item by its position: \
                                      the usual LSET then LREM takes two commands, and Kerno \
                                      sends one per edit. Remove items by value with LREM in \
                                      the console.";

/// `SADD key member`.
pub fn add_member(name: &[u8], member: &[u8]) -> Plan {
    Plan {
        title: "Add this member?".into(),
        explanation: format!(
            "Adds the member to the set {} (nothing changes when it is already a member).",
            shown(name)
        ),
        command: vec![word("SADD"), name.to_vec(), member.to_vec()],
        action: "Add",
        destructive: false,
        guard: None,
    }
}

/// `SREM key member`.
pub fn remove_member(name: &[u8], member: &[u8]) -> Plan {
    Plan {
        title: "Remove this member?".into(),
        explanation: format!(
            "Removes the member {} from the set {} (a set left empty is deleted).",
            quoted(member),
            shown(name)
        ),
        command: vec![word("SREM"), name.to_vec(), member.to_vec()],
        action: "Remove",
        destructive: true,
        guard: None,
    }
}

/// A score as `ZADD` takes it: a number, `inf` or `-inf`.
fn score(text: &str) -> std::result::Result<String, String> {
    let text = text.trim();
    match text.to_ascii_lowercase().as_str() {
        "inf" | "+inf" | "-inf" => Ok(text.to_ascii_lowercase()),
        _ => text
            .parse::<f64>()
            .ok()
            .filter(|score| score.is_finite())
            .map(|_| text.to_string())
            .ok_or_else(|| "Type the score as a number (or inf, -inf).".to_string()),
    }
}

/// `ZADD key NX score member`: a member that exists is left as it is.
pub fn add_scored(name: &[u8], member: &[u8], text: &str) -> std::result::Result<Plan, String> {
    let score = score(text)?;
    Ok(Plan {
        title: "Add this member?".into(),
        explanation: format!(
            "Adds the member with the score {score} to the sorted set {} (NX: nothing is written \
             when it is already a member).",
            shown(name)
        ),
        command: vec![
            word("ZADD"),
            name.to_vec(),
            word("NX"),
            word(&score),
            member.to_vec(),
        ],
        action: "Add",
        destructive: false,
        guard: None,
    })
}

/// `ZADD key XX score member`: only a member that exists.
pub fn set_score(
    name: &[u8],
    member: &[u8],
    text: &str,
    read: &[u8],
) -> std::result::Result<Plan, String> {
    let score = score(text)?;
    Ok(Plan {
        title: "Change this score?".into(),
        explanation: format!(
            "Sets the score of {} in {} to {score} (XX: nothing is written when it is no longer a \
             member). Kerno read the score {}.",
            quoted(member),
            shown(name),
            shown(read)
        ),
        command: vec![
            word("ZADD"),
            name.to_vec(),
            word("XX"),
            word(&score),
            member.to_vec(),
        ],
        action: "Change",
        destructive: false,
        guard: None,
    })
}

/// `ZREM key member`.
pub fn remove_scored(name: &[u8], member: &[u8]) -> Plan {
    Plan {
        title: "Remove this member?".into(),
        explanation: format!(
            "Removes the member {} from the sorted set {} (a sorted set left empty is deleted).",
            quoted(member),
            shown(name)
        ),
        command: vec![word("ZREM"), name.to_vec(), member.to_vec()],
        action: "Remove",
        destructive: true,
        guard: None,
    }
}

/// The fields of a stream entry typed one per line, `field=value`.
fn entry_fields(text: &str) -> std::result::Result<Vec<Vec<u8>>, String> {
    let mut args = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let (field, value) = line
            .split_once('=')
            .ok_or_else(|| format!("“{line}” has no =: type field=value, one per line."))?;
        args.extend([field.trim().as_bytes().to_vec(), value.as_bytes().to_vec()]);
    }
    match args.is_empty() {
        true => Err("Type the entry's fields: field=value, one per line.".into()),
        false => Ok(args),
    }
}

/// `XADD key id field value …`.
pub fn add_entry(name: &[u8], id: &str, fields: &str) -> std::result::Result<Plan, String> {
    let id = match id.trim() {
        "" => "*",
        id => id,
    };
    let mut command = vec![word("XADD"), name.to_vec(), word(id)];
    command.extend(entry_fields(fields)?);
    Ok(Plan {
        title: "Add this entry?".into(),
        explanation: format!(
            "Adds an entry to the stream {} ({}).",
            shown(name),
            match id {
                "*" => "id * : the server gives it the next id".to_string(),
                id => format!("id {id}, which must be after the stream's last"),
            }
        ),
        command,
        action: "Add",
        destructive: false,
        guard: None,
    })
}

/// `XDEL key id`.
pub fn delete_entry(name: &[u8], id: &str) -> Plan {
    Plan {
        title: "Delete this entry?".into(),
        explanation: format!(
            "Deletes the entry {id} from the stream {} (its consumer groups keep their pending \
             lists).",
            shown(name)
        ),
        command: vec![word("XDEL"), name.to_vec(), word(id)],
        action: "Delete",
        destructive: true,
        guard: None,
    }
}

/// The types a new key can be.
pub const NEW_TYPES: [&str; 7] = [
    "String",
    "Hash",
    "List",
    "Set",
    "Sorted set",
    "Stream",
    "JSON",
];

/// The fields of the new-key form: name, type, a second word (a hash's
/// field, a member's score, an entry's id), the value.
pub fn new_key_fields(prefix: &[u8]) -> Vec<Field> {
    vec![
        Field::name("Key name", prefix),
        Field::choice("Type", NEW_TYPES.to_vec(), 0),
        Field::line(
            "Hash field, sorted-set score or stream entry id (* for the next)",
            "",
        ),
        Field::value(
            "Value (a stream's fields: field=value, one per line)",
            b"",
            true,
        ),
    ]
}

/// The first command of a new key of type `kind`: one that makes it with
/// its first value.
pub fn new_key(
    name: &[u8],
    kind: usize,
    second: &str,
    value: &[u8],
) -> std::result::Result<Plan, String> {
    if name.is_empty() {
        return Err("Type the key's name.".into());
    }
    let (command, what) = match kind {
        0 => (
            vec![word("SET"), name.to_vec(), value.to_vec(), word("NX")],
            "a string (SET … NX: nothing is written when the name is taken)",
        ),
        1 => {
            if second.is_empty() {
                return Err("Type the hash's first field.".into());
            }
            (
                vec![word("HSET"), name.to_vec(), word(second), value.to_vec()],
                "a hash with this field",
            )
        }
        2 => (
            vec![word("RPUSH"), name.to_vec(), value.to_vec()],
            "a list with this item",
        ),
        3 => (
            vec![word("SADD"), name.to_vec(), value.to_vec()],
            "a set with this member",
        ),
        4 => (
            vec![
                word("ZADD"),
                name.to_vec(),
                word(&score(second)?),
                value.to_vec(),
            ],
            "a sorted set with this member",
        ),
        5 => {
            let id = match second {
                "" => "*",
                id => id,
            };
            let mut command = vec![word("XADD"), name.to_vec(), word(id)];
            command.extend(entry_fields(&String::from_utf8_lossy(value))?);
            (command, "a stream with this entry")
        }
        _ => {
            serde_json::from_slice::<serde_json::Value>(value)
                .map_err(|error| format!("The value is not JSON ({error})."))?;
            (
                vec![
                    word("JSON.SET"),
                    name.to_vec(),
                    word("$"),
                    value.to_vec(),
                    word("NX"),
                ],
                "a JSON document (NX: nothing is written when the name is taken)",
            )
        }
    };
    Ok(Plan {
        title: "Create this key?".into(),
        explanation: format!(
            "Creates the key {} as {what}. Kerno checked that no key had that name when you \
             reviewed it, and checks again under the server's lock as it writes.",
            shown(name)
        ),
        command,
        action: "Create",
        destructive: false,
        // The race between that check and the write (D-180).
        guard: Some(guard(
            name,
            None,
            vec![check(&[b"EXISTS", name], Expect::Int(0))],
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_core::keyvalue::cli_split;

    /// The K90 review (D-179): a write whose connection is lost, or whose
    /// reply cannot be read, may have run: the edit says it cannot tell,
    /// never "not written"; a refusal still says not written. Seen failing
    /// with the `Closed | Protocol` arm taken out ("Not written: …").
    #[test]
    fn a_write_cut_off_is_said_unknown_never_failed() {
        use kerno_core::Error;
        for error in [
            Error::Closed("connection reset by peer".into()),
            Error::Protocol("unexpected end of reply".into()),
        ] {
            let said = failed_text(&error);
            assert!(said.starts_with(MAYBE_WRITTEN), "{said}");
            assert!(!said.contains("Not written"), "{said}");
        }
        let refused = failed_text(&Error::ReadOnly("read-only".into()));
        assert!(refused.starts_with("Not written"), "{refused}");
    }

    /// D-180: a write refused because the key changed says so with what it
    /// holds now, never "not written: <a server error>".
    #[test]
    fn a_changed_key_is_said_with_what_it_holds_now() {
        let refused = |now: Option<&RespValue>| {
            failed_text(&kerno_core::Error::Db(Box::new(
                kerno_core::error::DbError {
                    message: changed_now(now),
                    code: Some(CHANGED_CODE.into()),
                    ..Default::default()
                },
            )))
        };
        let said = refused(Some(&RespValue::Bulk(b"theirs".to_vec())));
        assert!(
            said.starts_with(CHANGED) && said.contains("“theirs”"),
            "{said}"
        );
        let said = refused(Some(&RespValue::Simple("list".into())));
        assert!(said.contains("now of type list"), "{said}");
        let said = refused(Some(&RespValue::Simple("none".into())));
        assert!(said.contains("no longer exists"), "{said}");
        assert!(refused(None).contains("EXEC ran nothing"));
        // The guards the plans carry: a new key's EXISTS, read under the lock.
        let plan = new_key(b"k", 0, "", b"v").unwrap();
        assert_eq!(
            plan.guard.unwrap().checks,
            [check(&[b"EXISTS", b"k"], Expect::Int(0))]
        );
    }

    /// The console's words for the same (D-179). Seen failing with its
    /// sentence as it was.
    #[test]
    fn a_console_line_cut_off_is_said_unknown() {
        let error = kerno_core::Error::Closed("connection reset".into());
        let (said, _) = super::super::console::reading_of(&error, None);
        assert!(said.contains("cannot tell whether"), "{said}");
    }

    /// Every plan's command reads back from its shown line as the same
    /// bytes, the odd key and every byte value included: what the
    /// confirmation shows is what is sent. Seen failing with `cli_quote`
    /// leaving `\xff` unescaped.
    #[test]
    fn every_edit_is_shown_as_the_bytes_it_sends() {
        let odd = b"kerno:odd name with spaces\nand a newline \xff\xfe".to_vec();
        let every: Vec<u8> = (0..=255).collect();
        let plans = [
            delete(&odd),
            rename(&odd, &every).unwrap(),
            rename_over(&odd, b"x"),
            duplicate(&odd, b"copy").unwrap(),
            ttl(&odd, 0, "60").unwrap(),
            ttl(&odd, 1, "2030-01-02 03:04").unwrap(),
            ttl(&odd, 2, "").unwrap(),
            set_string(&odd, &every, 3),
            set_document(&odd, b"{\"a\": [1, \"\\u00e9\"]}"),
            add_field(&odd, &every, &every).unwrap(),
            set_field(&odd, b"f", &every, b"old"),
            remove_field(&odd, &every),
            push(&odd, true, &every),
            set_item(&odd, 7, &every, b"old"),
            add_member(&odd, &every),
            remove_member(&odd, &every),
            add_scored(&odd, &every, "-inf").unwrap(),
            set_score(&odd, &every, "1.5", b"2").unwrap(),
            remove_scored(&odd, &every),
            add_entry(&odd, "*", "a=1\nb=x=y").unwrap(),
            delete_entry(&odd, "1-0"),
            new_key(&odd, 0, "", &every).unwrap(),
            new_key(&odd, 5, "", b"f=v").unwrap(),
        ];
        for plan in plans {
            let line = shown_line(&plan.command);
            assert!(super::super::reads_back(&plan.command, &line), "{line}");
            assert_eq!(cli_split(&line).unwrap(), plan.command, "{line}");
        }
    }

    #[test]
    fn values_typed_as_hex_and_dates_read_as_utc() {
        assert_eq!(unhex("ff 00\n4b").unwrap(), b"\xff\x00K".to_vec());
        assert!(unhex("f").is_err() && unhex("zz").is_err());
        assert_eq!(hex(b"\xff\x00K"), "ff 00 4b");
        assert_eq!(unix_seconds("1970-01-01").unwrap(), 0);
        assert_eq!(unix_seconds("2025-11-28 22:46").unwrap(), 1_764_369_960);
        assert_eq!(unix_seconds("2000-02-29T12:00:01").unwrap(), 951_825_601);
        assert!(unix_seconds("2025-13-01").is_err() && unix_seconds("tomorrow").is_err());
        assert_eq!(
            add_entry(b"s", "", "a=1\nb=x=y").unwrap().command,
            [&b"XADD"[..], b"s", b"*", b"a", b"1", b"b", b"x=y"]
                .map(<[u8]>::to_vec)
                .to_vec()
        );
        assert!(add_scored(b"z", b"m", "abc").is_err());
        // A menu entry says the first clause of why it is greyed.
        assert_eq!(
            short("“r” is a read-only connection: Kerno sends it nothing. To write…"),
            "“r” is a read-only connection"
        );
        assert_eq!(
            short(NO_REMOVE_BY_INDEX),
            "Redis has no command to remove an item by its position"
        );
        assert!(new_key(b"j", 6, "", b"{not json").is_err());
        assert_eq!(
            set_string(b"k", b"v", 1).command.last().unwrap(),
            b"KEEPTTL"
        );
    }
}
