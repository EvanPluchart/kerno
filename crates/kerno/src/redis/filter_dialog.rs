//! "Filter keys…" of a Redis database: what the key names must contain, or
//! a pattern as `SCAN MATCH` reads it. The text is sent as an argument,
//! never put into a command's text.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, TestSupportExt as _,
    Window, div, px,
};

use super::tree::KeyFilter;

/// Receives the filter saved; `None` when its text is empty.
type OnSave = dyn Fn(Option<KeyFilter>, &mut Window, &mut App);

pub struct KeyFilterDialog {
    text: Entity<InputState>,
    pattern: bool,
    on_save: Rc<OnSave>,
    _enter: Subscription,
}

/// Opens the key filter of database `db`.
pub fn open(
    db: u32,
    filter: KeyFilter,
    window: &mut Window,
    cx: &mut App,
    on_save: impl Fn(Option<KeyFilter>, &mut Window, &mut App) + 'static,
) -> Entity<KeyFilterDialog> {
    let view = cx.new(|cx| {
        let text = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("session:9f2c, or cache:* as a pattern")
                .default_value(filter.text.clone())
        });
        let enter = cx.subscribe_in(
            &text,
            window,
            |this: &mut KeyFilterDialog, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save(window, cx);
                }
            },
        );
        KeyFilterDialog {
            text,
            pattern: filter.pattern,
            on_save: Rc::new(on_save),
            _enter: enter,
        }
    });
    let shown = view.clone();
    let title = SharedString::from(format!("Filter the keys of db{db}"));
    window.open_dialog(cx, move |dialog, _, _| {
        let view = shown.clone();
        dialog
            .title(title.clone())
            .w(px(480.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, _| content.child(view.clone()))
    });
    let text = view.read(cx).text.clone();
    window.defer(cx, move |window, cx| {
        text.update(cx, |text, cx| text.focus(window, cx))
    });
    view
}

impl KeyFilterDialog {
    /// The filter as typed.
    pub fn filter(&self, cx: &App) -> KeyFilter {
        KeyFilter {
            text: self.text.read(cx).value().to_string(),
            pattern: self.pattern,
        }
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.filter(cx);
        window.close_dialog(cx);
        (self.on_save)((!filter.text.is_empty()).then_some(filter), window, cx);
    }
}

impl Render for KeyFilterDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let said = if self.pattern {
            "A pattern as Redis reads it: * stands for any characters, ? for one, [abc] for one of \
             them; \\ before one of them finds it as written."
        } else {
            "Keys whose name contains this text, exactly as typed (* ? [ ] are found as written)."
        };
        v_flex()
            .id("redis-filter-dialog")
            .test_support()
            .gap_3()
            .pt_1()
            .child(Input::new(&self.text).id("redis-filter-text"))
            .child(
                Checkbox::new("redis-filter-pattern")
                    .label("Pattern")
                    .checked(self.pattern)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.pattern = *checked;
                        cx.notify();
                    })),
            )
            .child(div().text_xs().text_color(muted).child(said))
            .child(div().text_xs().text_color(muted).child(
                "The server reads the keys page by page to filter them: a filter that matches few \
                 keys of a large database reads many pages, each shown as it comes.",
            ))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("redis-filter-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("redis-filter-apply")
                            .primary()
                            .label("Filter")
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}
