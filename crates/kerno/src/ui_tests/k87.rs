//! K87 (docs/plans/M12.md, D-153): a connection's menu and the palette copy
//! the `.mcp.json` block that starts `kerno mcp` for it, and say what it
//! is; a production connection asks once first.

use gpui_kit::ClipboardItem;
use kerno_core::environment::PRODUCTION;
use serde_json::{Value, json};

use super::*;

fn clipboard(cx: &mut TestAppContext) -> String {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default()
}

#[gpui_kit::test]
fn a_connection_s_mcp_configuration_is_copied(cx: &mut TestAppContext) {
    let storage = memory_storage();
    let shop = ConnectionConfig {
        name: "Shop".into(),
        ..testing::config(Engine::Postgres)
    };
    let shop = storage.save_connection(None, &shop).unwrap();
    let live = ConnectionConfig {
        name: "Live".into(),
        environment: PRODUCTION.into(),
        ..testing::config(Engine::Postgres)
    };
    let live = storage.save_connection(None, &live).unwrap();
    let app = open(cx, storage);

    // After Copy ▸ in the connection's menu.
    let entries = crate::sidebar::menu(
        &Subject::Connection(shop.clone()),
        &crate::connections::manager::Status::Disconnected,
        &[],
        None,
        0,
        false,
        false,
    );
    let labels: Vec<String> = (entries.iter())
        .filter_map(|entry| match entry {
            crate::sidebar::Entry::Item(action, _) => Some(action.label()),
            crate::sidebar::Entry::Submenu(label, _) => Some(label.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        labels[labels.len() - 2..],
        ["Copy", "Copy MCP configuration"]
    );
    app.right_click(cx, ("connection", 0usize), None);
    assert!(app.shows_label(cx, "Copy MCP configuration"));
    app.press(cx, &["escape"]);

    let program = std::env::current_exe().unwrap().display().to_string();
    app.sidebar_does(cx, Subject::Connection(shop), SidebarAction::CopyMcpConfig);
    assert!(!app.dialog_open(cx));
    let copied: Value = serde_json::from_str(&clipboard(cx)).unwrap();
    assert_eq!(
        copied,
        json!({ "mcpServers": { "kerno": {
            "type": "stdio",
            "command": program,
            "args": ["mcp", "--connection", "Shop"],
        }}})
    );
    assert_eq!(super::notification_count(&app, cx), 1);
    let said = crate::sidebar::mcp_copied("Shop");
    for words in ["MCP configuration of “Shop”", ".mcp.json", "only reads"] {
        assert!(said.contains(words), "{said}");
    }

    // Production asks first; Cancel copies nothing.
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    let ask = |app: &Fixture, cx: &mut TestAppContext| {
        app.sidebar_does(
            cx,
            Subject::Connection(live.clone()),
            SidebarAction::CopyMcpConfig,
        );
        assert!(app.dialog_open(cx));
    };
    ask(&app, cx);
    app.click(cx, "cancel");
    assert_eq!(clipboard(cx), "before");
    ask(&app, cx);
    app.click(cx, "ok");
    let copied: Value = serde_json::from_str(&clipboard(cx)).unwrap();
    assert_eq!(
        copied["mcpServers"]["kerno"]["args"],
        json!(["mcp", "--connection", "Live"])
    );
}

/// The palette's command does what the menu entry does, on the selected
/// connection.
#[gpui_kit::test]
fn the_palette_copies_the_selected_connection_s(cx: &mut TestAppContext) {
    let storage = memory_storage();
    let shop = ConnectionConfig {
        name: "Shop".into(),
        ..testing::config(Engine::Postgres)
    };
    let id = storage.save_connection(None, &shop).unwrap();
    let app = open(cx, storage);
    let navigator = cx.update(|cx| app.workspace.read(cx).navigator(cx));
    cx.update(|cx| navigator.update(cx, |navigator, cx| navigator.select_connection(&id, cx)));
    app.dispatch(cx, crate::actions::CopyConnectionMcpConfig);
    let copied: Value = serde_json::from_str(&clipboard(cx)).unwrap();
    assert_eq!(
        copied["mcpServers"]["kerno"]["args"],
        json!(["mcp", "--connection", "Shop"])
    );
}
