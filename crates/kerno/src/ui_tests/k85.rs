//! K85 (docs/plans/M12.md, D-151): a JSON key takes a colour of its own in
//! the value viewers, the kit's `property` token: apart from the strings,
//! the numbers and the text, in both themes; a theme without the token
//! draws keys in the editor's text colour.

use std::rc::Rc;

use gpui_kit::Hsla;
use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_kit::component::{Rope, Theme};

use super::*;

/// The neutral document of K81's tests.
const DOC: &str = r#"{"customer": "Ada", "price": 600, "paid": true, "coupon": null}"#;

/// The colour the viewers' highlighter gives the byte at `offset` of
/// [`DOC`] under `theme`: the kit's JSON grammar, as `viewer::value_editor`
/// builds it (`set_highlighter("json")`), styled by the theme's
/// `highlight_theme` (see `coverage::sql_keywords_strings_and_comments_are_highlighted`).
fn colour_at(theme: &HighlightTheme, word: &str) -> Option<Hsla> {
    let mut highlighter = SyntaxHighlighter::new("json");
    highlighter.update(None, &Rope::from(DOC), None);
    let offset = DOC.find(word).unwrap();
    highlighter
        .styles(&(0..DOC.len()), theme)
        .into_iter()
        .find(|(range, _)| range.contains(&offset))
        .and_then(|(_, style)| style.color)
}

/// A key's colour is the theme's `property`, and differs from a string's,
/// a number's and the editor's text colour, in the light and the dark
/// theme.
#[gpui_kit::test]
fn json_keys_take_their_own_colour_in_both_themes(cx: &mut TestAppContext) {
    let app = open(cx, memory_storage());
    let mut keys = Vec::new();
    for dark in [false, true] {
        if dark {
            app.dispatch(cx, actions::UseDarkTheme);
        }
        let theme = cx.update(|cx| {
            assert_eq!(cx.theme().is_dark(), dark);
            cx.theme().highlight_theme.clone()
        });
        let key = colour_at(&theme, "customer");
        let string = colour_at(&theme, "Ada");
        let number = colour_at(&theme, "600");
        let text = theme.style.editor_foreground;
        assert!(key.is_some(), "dark {dark}");
        assert_eq!(
            key,
            theme
                .style
                .syntax
                .style("property")
                .and_then(|style| style.color),
            "dark {dark}"
        );
        for (what, other) in [("string", string), ("number", number), ("text", text)] {
            assert_ne!(key, other, "dark {dark}: a key looks like {what}");
        }
        keys.push(key);
    }
    assert_ne!(keys[0], keys[1], "each theme has its own");
}

/// A theme without the token (as a custom theme would come): keys in the
/// editor's text colour, as before K85, still apart from the strings.
#[gpui_kit::test]
fn a_theme_without_the_key_token_draws_keys_as_text(cx: &mut TestAppContext) {
    let _app = open(cx, memory_storage());
    let theme = cx.update(|cx| {
        let mut config = (*cx.theme().light_theme).clone();
        config.name = "Without keys".into();
        if let Some(highlight) = config.highlight.as_mut() {
            highlight.syntax.property = None;
        }
        Theme::global_mut(cx).apply_config(&Rc::new(config));
        cx.theme().highlight_theme.clone()
    });
    assert_eq!(theme.name, "Without keys");
    // No colour of its own: the editor draws it in its text colour.
    assert_eq!(colour_at(&theme, "customer"), None);
    assert!(colour_at(&theme, "Ada").is_some());
}
