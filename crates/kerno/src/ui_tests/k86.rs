//! K86 (D-152): the app's own guard, on texts a server reads otherwise than
//! Kerno used to. On a read-only connection the hidden write is refused and
//! the scratch row is still there; what would leave the read-only session
//! is refused, and the server still refuses a write afterwards; on a
//! production connection the app asks; on a read-only or careful connection
//! the server reads each statement first, and one it takes as several is
//! not sent.

use super::*;

/// A scratch table of three rows, dropped when the test ends.
struct Rows {
    engine: Engine,
    table: &'static str,
}

impl Rows {
    fn new(engine: Engine, table: &'static str) -> Self {
        assert!(table.starts_with("kerno_test_k86_"));
        on_server(engine, &format!("DROP TABLE IF EXISTS {table}"));
        on_server(
            engine,
            &format!("CREATE TABLE {table} (id int primary key, a int)"),
        );
        on_server(
            engine,
            &format!("INSERT INTO {table} VALUES (1, 0), (2, 0), (3, 0)"),
        );
        Self { engine, table }
    }

    /// `count(*)`, `sum(a)`.
    fn state(&self) -> String {
        on_server(
            self.engine,
            &format!("SELECT concat(count(*), ',', sum(a)) FROM {}", self.table),
        )
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        on_server(self.engine, &format!("DROP TABLE IF EXISTS {}", self.table));
    }
}

/// Runs `text` as a script in a new query tab of `app`, to its end.
fn run(app: &Fixture, cx: &mut TestAppContext, text: &str) {
    app.press(cx, &["secondary-t"]);
    let tab = app.tab(cx);
    app.step(cx, |window, cx| {
        tab.update(cx, |tab, cx| {
            tab.editor().update(cx, |editor, cx| {
                editor.set_value(text, window, cx);
                editor.set_selected_range(0..0, cx);
            });
            tab.run_script(false, window, cx);
        })
    });
    app.wait_until(cx, "the end of the run", |app, cx| {
        !app.running(cx) || app.has(cx, "sql-preview")
    });
}

fn failures(app: &Fixture, cx: &mut TestAppContext) -> Vec<String> {
    let tab = app.tab(cx);
    cx.update(|cx| tab.read(cx).failures())
}

fn read_only(engine: Engine) -> ConnectionConfig {
    ConnectionConfig {
        read_only: true,
        ..testing::config(engine)
    }
}

/// PostgreSQL ends a `--` comment at a carriage return: before K86 the app
/// read this as one SELECT, and the server left the read-only session and
/// deleted a row.
const HIDDEN_PG: &str = "select 1 as a -- x\r; commit; set session characteristics as \
                         transaction read write; commit; delete from kerno_test_k86_hidden \
                         where id = 2; select 1\n, 2";

#[gpui_kit::test]
fn a_hidden_write_on_a_read_only_postgresql_connection_never_runs(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let rows = Rows::new(Engine::Postgres, "kerno_test_k86_hidden");
    let app = connected_as(cx, read_only(Engine::Postgres));
    run(&app, cx, HIDDEN_PG);
    assert_eq!(rows.state(), "3,0");
    let said = failures(&app, cx);
    assert!(
        said.iter()
            .any(|failure| failure.contains("read-only connection")),
        "{said:?}"
    );
}

/// What would leave the read-only session is refused in words, and the
/// session stays read-only on the server: a function that writes is still
/// refused by it.
#[gpui_kit::test]
fn a_read_only_postgresql_session_cannot_be_left(cx: &mut TestAppContext) {
    if !testing::available(Engine::Postgres) {
        return;
    }
    let rows = Rows::new(Engine::Postgres, "kerno_test_k86_leave");
    on_server(
        Engine::Postgres,
        "DROP FUNCTION IF EXISTS kerno_test_k86_bump()",
    );
    on_server(
        Engine::Postgres,
        "CREATE FUNCTION kerno_test_k86_bump() RETURNS int LANGUAGE sql \
         AS $$ UPDATE kerno_test_k86_leave SET a = a + 1 RETURNING 1 $$",
    );
    let app = connected_as(cx, read_only(Engine::Postgres));
    for leave in [
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        "SET default_transaction_read_only = off",
        "SET transaction_read_only = off",
        "BEGIN READ WRITE",
        "START TRANSACTION READ WRITE",
        "SELECT set_config('default_transaction_read_only', 'off', false)",
    ] {
        run(&app, cx, leave);
        let said = failures(&app, cx);
        assert!(
            said.iter().any(|failure| failure.contains("able to write")),
            "{leave}: {said:?}"
        );
        run(&app, cx, "select kerno_test_k86_bump()");
        let said = failures(&app, cx);
        assert!(
            said.iter()
                .any(|failure| failure.contains("read-only transaction")),
            "after {leave}: {said:?}"
        );
    }
    assert_eq!(rows.state(), "3,0");
    on_server(
        Engine::Postgres,
        "DROP FUNCTION IF EXISTS kerno_test_k86_bump()",
    );
}

/// MySQL with `ANSI_QUOTES`, which the app never read: `"…"` is a name to
/// the server, so the text after it is statements.
#[gpui_kit::test]
fn a_hidden_write_on_a_read_only_mysql_connection_never_runs(cx: &mut TestAppContext) {
    if !testing::available(Engine::MySql) {
        return;
    }
    let rows = Rows::new(Engine::MySql, "kerno_test_k86_ansi");
    let mut config = read_only(Engine::MySql);
    config
        .options
        .insert("sql_mode".into(), "ANSI_QUOTES".into());
    let app = connected_as(cx, config);
    run(
        &app,
        cx,
        "select 1 as \"a\\\"; set session transaction read write; delete from \
         kerno_test_k86_ansi where id = 2; -- \"",
    );
    assert_eq!(rows.state(), "3,0");
    run(&app, cx, "SET SESSION TRANSACTION READ WRITE");
    let said = failures(&app, cx);
    assert!(
        said.iter().any(|failure| failure.contains("able to write")),
        "{said:?}"
    );
    run(&app, cx, "select @@session.transaction_read_only as ro");
    assert_eq!(app.result_rows(cx), [["1"]]);
}

/// On a production connection the app asks before a write: the hidden
/// delete (PostgreSQL) and a WHERE that MySQL reads as a comment are shown,
/// and nothing runs when the user cancels.
#[gpui_kit::test]
fn production_asks_before_the_hidden_write(cx: &mut TestAppContext) {
    let production = |engine| ConnectionConfig {
        environment: kerno_core::environment::PRODUCTION.into(),
        ..testing::config(engine)
    };
    if testing::available(Engine::Postgres) {
        let rows = Rows::new(Engine::Postgres, "kerno_test_k86_hidden_prod");
        let app = connected_as(cx, production(Engine::Postgres));
        run(
            &app,
            cx,
            &HIDDEN_PG.replace("kerno_test_k86_hidden", "kerno_test_k86_hidden_prod"),
        );
        assert!(app.has(cx, "sql-preview"));
        app.click(cx, "sql-cancel");
        assert_eq!(rows.state(), "3,0");
    }
    if testing::available(Engine::MySql) {
        let rows = Rows::new(Engine::MySql, "kerno_test_k86_comment");
        let app = connected_as(cx, production(Engine::MySql));
        run(
            &app,
            cx,
            "update kerno_test_k86_comment set a = 9 --\u{b} where id = 3",
        );
        assert!(app.has(cx, "sql-preview"));
        app.click(cx, "sql-cancel");
        assert_eq!(rows.state(), "3,0");
    }
}

/// The second line: on a read-only connection the server reads each
/// statement first, and one it takes as several is not sent (here a
/// `DELIMITER` keeps two in one); on a plain local connection nothing is
/// asked of the server and the text runs as before.
#[gpui_kit::test]
fn the_server_reads_each_statement_on_a_careful_connection(cx: &mut TestAppContext) {
    if !testing::available(Engine::MySql) {
        return;
    }
    let text = "DELIMITER //\nselect 1 as one; select 2 as two //";
    let app = connected_as(cx, read_only(Engine::MySql));
    run(&app, cx, text);
    let said = failures(&app, cx);
    assert!(
        said.iter()
            .any(|failure| failure.contains("several statements")),
        "{said:?}"
    );
    let app = connected(cx, Engine::MySql);
    run(&app, cx, text);
    assert_eq!(failures(&app, cx), Vec::<String>::new());
}
