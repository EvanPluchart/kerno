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
        // The second pass: any set_config, RESET and DISCARD of everything.
        "SELECT set_config('default_transaction_' || 'read_only', 'off', false)",
        "select pg_catalog . \"set_config\" ('kerno.x', 'y', false)",
        "RESET ALL",
        "DISCARD ALL",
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

/// The scratch schema (PostgreSQL) or database (MySQL) of K86's second
/// pass, out of the fixture's own: a table `t` of three rows, a function
/// `leave()` of the user's own that turns the session's read-only mode off,
/// and `bump()` that writes. Dropped when the test ends, also when it fails.
struct Scratch(Engine, &'static str);

impl Scratch {
    fn new(engine: Engine, name: &'static str) -> Self {
        assert!(name.starts_with("kerno_test_k86b_"));
        let scratch = Self(engine, name);
        scratch.drop_it();
        let statements: Vec<String> = match engine {
            Engine::Postgres => vec![
                format!("CREATE SCHEMA {name}"),
                format!("CREATE TABLE {name}.t (id int primary key, a int)"),
                format!(
                    "CREATE FUNCTION {name}.leave() RETURNS int LANGUAGE plpgsql AS $$ \
                     BEGIN PERFORM set_config('default_transaction_read_only', 'off', false); \
                     RETURN 1; END $$"
                ),
                format!(
                    "CREATE FUNCTION {name}.bump() RETURNS int LANGUAGE sql AS $$ UPDATE \
                     {name}.t SET a = a + 1 RETURNING 1 $$"
                ),
            ],
            _ => vec![
                format!("CREATE DATABASE {name}"),
                format!("CREATE TABLE {name}.t (id int primary key, a int)"),
                format!(
                    "CREATE FUNCTION {name}.leave() RETURNS int DETERMINISTIC NO SQL BEGIN \
                     SET @@session.transaction_read_only = 0; RETURN 1; END"
                ),
                format!(
                    "CREATE FUNCTION {name}.bump() RETURNS int DETERMINISTIC MODIFIES SQL \
                     DATA BEGIN UPDATE {name}.t SET a = a + 1; RETURN 1; END"
                ),
            ],
        };
        for sql in statements {
            on_server(engine, &sql);
        }
        on_server(
            engine,
            &format!("INSERT INTO {name}.t VALUES (1, 0), (2, 0), (3, 0)"),
        );
        scratch
    }

    fn drop_it(&self) {
        let name = self.1;
        on_server(
            self.0,
            &match self.0 {
                Engine::Postgres => format!("DROP SCHEMA IF EXISTS {name} CASCADE"),
                _ => format!("DROP DATABASE IF EXISTS {name}"),
            },
        );
    }

    /// `count(*)`, `sum(a)`.
    fn state(&self) -> String {
        let name = self.1;
        on_server(
            self.0,
            &format!("SELECT concat(count(*), ',', sum(a)) FROM {name}.t"),
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.drop_it();
    }
}

fn says(app: &Fixture, cx: &mut TestAppContext, words: &str) -> bool {
    failures(app, cx)
        .iter()
        .any(|failure| failure.to_lowercase().replace('-', " ").contains(words))
}

/// K86, second pass: a function of the user's own that turns the session's
/// read-only mode off. The session sets it back after the statement and says
/// so, the script stops there, and the server refuses the next write. On
/// PostgreSQL and MariaDB 11 such a function really leaves it (the write
/// after it ran before K86's second pass); on MySQL 8.4 it changes the
/// variable only, which Kerno reads, and the server kept refusing.
#[gpui_kit::test]
fn a_function_that_leaves_the_read_only_session_is_caught(cx: &mut TestAppContext) {
    const SCRATCH: &str = "kerno_test_k86b_leave";
    for engine in [Engine::Postgres, Engine::MySql, Engine::MariaDb] {
        if !testing::available(engine) {
            continue;
        }
        let scratch = Scratch::new(engine, SCRATCH);
        let app = connected_as(cx, read_only(engine));
        run(
            &app,
            cx,
            &format!("select {SCRATCH}.leave();\nselect {SCRATCH}.bump()"),
        );
        assert!(
            says(&app, cx, "turned it back on"),
            "{engine:?}: {:?}",
            failures(&app, cx)
        );
        assert_eq!(scratch.state(), "3,0", "{engine:?}");
        // With "continue on error" (a run on several connections) too: the
        // statement after it is not run.
        let tab = app.tab(cx);
        app.step(cx, |window, cx| {
            tab.update(cx, |tab, cx| {
                tab.editor().update(cx, |editor, cx| {
                    let text = format!("select {SCRATCH}.leave();\nselect {SCRATCH}.bump()");
                    editor.set_value(&text, window, cx);
                    editor.set_selected_range(0..0, cx);
                });
                tab.run_script(true, window, cx);
            })
        });
        app.wait_until(cx, "the end of the run", |app, cx| !app.running(cx));
        let said = failures(&app, cx);
        assert_eq!(said.len(), 1, "{engine:?}: {said:?}");
        assert!(
            said[0].contains("turned it back on"),
            "{engine:?}: {said:?}"
        );
        run(&app, cx, &format!("select {SCRATCH}.bump()"));
        assert!(
            says(&app, cx, "read only transaction"),
            "{engine:?}: {:?}",
            failures(&app, cx)
        );
        assert_eq!(scratch.state(), "3,0", "{engine:?}");
    }
}

/// K86, second pass: a comment MySQL runs ends at the `*/` outside its
/// strings. Kerno read this as one SELECT (the comment ending inside
/// `'*/'`), the server refused to prepare it, and the text protocol ran
/// what followed: on a read-only connection a SET … READ WRITE and a
/// DELETE. Now it is refused, and a plain connection asks before the DELETE.
#[gpui_kit::test]
fn a_comment_the_server_runs_hides_no_write(cx: &mut TestAppContext) {
    const SCRATCH: &str = "kerno_test_k86b_comment";
    if !testing::available(Engine::MySql) {
        return;
    }
    let scratch = Scratch::new(Engine::MySql, SCRATCH);
    let app = connected_as(cx, read_only(Engine::MySql));
    run(
        &app,
        cx,
        &format!(
            "select 1 /*! , '*/' */ ; set session transaction read write; delete from \
             {SCRATCH}.t; -- '"
        ),
    );
    assert_eq!(scratch.state(), "3,0");
    assert!(!failures(&app, cx).is_empty());
    // A plain connection: no server check, so Kerno's own reading is all;
    // it sees the DELETE without a WHERE, and asks.
    let app = connected(cx, Engine::MySql);
    run(
        &app,
        cx,
        &format!("select 1 /*! , '*/' */ ; delete from {SCRATCH}.t; -- '"),
    );
    assert!(app.has(cx, "sql-preview"));
    app.click(cx, "sql-cancel");
    assert_eq!(scratch.state(), "3,0");
}

/// K86, second pass: on a careful connection the server's refusal to read
/// a text is the statement's error, marked in the editor as a run's would
/// be, and the text is not sent; what the server cannot read before it runs
/// it is sent only when Kerno reads it plainly as one statement.
#[gpui_kit::test]
fn the_server_check_fails_closed_on_a_careful_connection(cx: &mut TestAppContext) {
    if testing::available(Engine::Postgres) {
        let app = connected_as(cx, read_only(Engine::Postgres));
        run(&app, cx, "select * fro t");
        assert!(says(&app, cx, "syntax error"), "{:?}", failures(&app, cx));
        let tab = app.tab(cx);
        assert_eq!(cx.update(|cx| tab.read(cx).error_marks(cx)), 1);
    }
    if testing::available(Engine::MySql) {
        let app = connected_as(cx, read_only(Engine::MySql));
        run(&app, cx, "USE kerno");
        assert_eq!(failures(&app, cx), Vec::<String>::new());
        run(&app, cx, "USE kerno /*!99999 , other */");
        assert!(
            says(&app, cx, "cannot read this kind of statement"),
            "{:?}",
            failures(&app, cx)
        );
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
