//! Oracle's plans (K89, part O3, D-161), as DBeaver Community's
//! `OracleExecutionPlan` reads them (Apache-2.0): `EXPLAIN PLAN` writes the
//! estimated plan into `PLAN_TABLE`, whose rows are the tree (`ID`,
//! `PARENT_ID`); the actual one is `V$SQL_PLAN_STATISTICS_ALL` after the
//! statement ran with `GATHER_PLAN_STATISTICS`. The raw text is
//! `DBMS_XPLAN`'s.
//!
//! [`explain`] writes a text the session recognises ([`Kind::of`]): it runs
//! it, reads the plan and gives one result: `DBMS_XPLAN`'s lines, then one
//! line, [`NODES`] and the plan's rows as JSON, which [`parse`] reads.
//! Kerno names Oracle's own `SYS.PLAN_TABLE$` (a user's schema may hold a
//! `PLAN_TABLE`), and reads it back under `SYS`.

use kerno_core::plan::{Json, Plan, PlanNode};
use kerno_core::sql::{LexRules, TokenKind, lex};
use kerno_core::{Error, Result};

/// What starts the text of an estimated plan.
pub(crate) const ESTIMATED: &str =
    "EXPLAIN PLAN SET STATEMENT_ID = 'KERNO_PLAN' INTO SYS.PLAN_TABLE$ FOR ";

/// What starts the text of an actual plan: a comment, so that the text is
/// read as the statement it runs (a write is a write).
pub(crate) const ACTUAL: &str = "/* Kerno: the plan with what each step did */\n";

/// The line before the plan's rows, after `DBMS_XPLAN`'s text.
pub(crate) const NODES: &str = "Kerno plan rows: ";

/// The two plans the session runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Estimated,
    Actual,
}

impl Kind {
    /// The plan `sql` asks for, if it is the text of [`explain`].
    pub(crate) fn of(sql: &str) -> Option<Kind> {
        if sql.starts_with(ESTIMATED) {
            Some(Kind::Estimated)
        } else if sql.starts_with(ACTUAL) {
            Some(Kind::Actual)
        } else {
            None
        }
    }
}

/// The text [`crate::OracleDialect::explain`] gives: `EXPLAIN PLAN …
/// FOR`, or the statement with the hint `GATHER_PLAN_STATISTICS` after its
/// first word (it runs: `analyze` runs the statement as PostgreSQL's
/// `EXPLAIN ANALYZE` does).
pub(crate) fn explain(sql: &str, analyze: bool) -> String {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    if !analyze {
        return format!("{ESTIMATED}{sql}");
    }
    let first = lex(sql, LexRules::ORACLE).into_iter().find(|token| {
        token.kind == TokenKind::Word && is_statement_word(&sql[token.range.clone()])
    });
    match first {
        Some(word) => format!(
            "{ACTUAL}{} /*+ GATHER_PLAN_STATISTICS */{}",
            &sql[..word.range.end],
            &sql[word.range.end..]
        ),
        None => format!("{ACTUAL}{sql}"),
    }
}

fn is_statement_word(word: &str) -> bool {
    ["SELECT", "INSERT", "UPDATE", "DELETE", "MERGE"]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w))
}

/// The query of the estimated plan's rows.
pub(crate) const ESTIMATED_ROWS: &str = "SELECT id, parent_id, operation, options, object_owner, \
     object_name, cost, cardinality, bytes, time, access_predicates, filter_predicates, \
     NULL, NULL, NULL FROM SYS.PLAN_TABLE$ WHERE statement_id = 'KERNO_PLAN' ORDER BY id";

/// `DBMS_XPLAN`'s text of the estimated plan.
pub(crate) const ESTIMATED_TEXT: &str = "SELECT plan_table_output FROM \
     TABLE(SYS.DBMS_XPLAN.DISPLAY('SYS.PLAN_TABLE$', 'KERNO_PLAN', 'TYPICAL'))";

/// What the estimated plan leaves in `PLAN_TABLE$` (a temporary table: the
/// session's own) is removed after it was read.
pub(crate) const ESTIMATED_DONE: &str =
    "DELETE FROM SYS.PLAN_TABLE$ WHERE statement_id = 'KERNO_PLAN'";

/// The statement the session ran last, right after it: its cursor.
pub(crate) const LAST_CURSOR: &str = "SELECT prev_sql_id, TO_CHAR(prev_child_number) \
     FROM SYS.V_$SESSION WHERE sid = SYS_CONTEXT('USERENV', 'SID')";

/// The actual plan's rows, for the cursor `:1`, child `:2`; times in
/// microseconds.
pub(crate) const ACTUAL_ROWS: &str = "SELECT id, parent_id, operation, options, object_owner, \
     object_name, cost, cardinality, bytes, time, access_predicates, filter_predicates, \
     last_output_rows, last_elapsed_time, last_starts FROM SYS.V_$SQL_PLAN_STATISTICS_ALL \
     WHERE sql_id = :1 AND child_number = TO_NUMBER(:2) ORDER BY id";

/// `DBMS_XPLAN`'s text of the actual plan.
pub(crate) const ACTUAL_TEXT: &str = "SELECT plan_table_output FROM \
     TABLE(SYS.DBMS_XPLAN.DISPLAY_CURSOR(:1, TO_NUMBER(:2), 'ALLSTATS LAST'))";

/// Why the actual plan cannot be read, in words.
pub(crate) const ACTUAL_REFUSED: &str = "The actual plan needs the right to read V$SESSION and \
     V$SQL_PLAN_STATISTICS_ALL (SELECT_CATALOG_ROLE, or a grant on them); this user has not got \
     it. The statement ran; the estimated plan needs no such right.";

/// The plan's rows as the one line after `DBMS_XPLAN`'s text.
pub(crate) fn nodes_line(rows: &[Vec<Option<String>>]) -> String {
    const NAMES: [&str; 15] = [
        "id",
        "parent",
        "operation",
        "options",
        "owner",
        "object",
        "cost",
        "rows",
        "bytes",
        "time",
        "access",
        "filter",
        "actual_rows",
        "actual_us",
        "starts",
    ];
    let nodes: Vec<Json> = rows
        .iter()
        .map(|row| {
            let mut node = Json::Object(Default::default());
            if let Some(fields) = node.as_object_mut() {
                for (name, value) in NAMES.iter().zip(row) {
                    if let Some(value) = value {
                        fields.insert((*name).into(), Json::String(value.clone()));
                    }
                }
            }
            node
        })
        .collect();
    format!("{NODES}{}", Json::Array(nodes))
}

/// The tree [`nodes_line`] describes, from the output of the session's plan
/// (its last line of that form).
pub(crate) fn parse(output: &str, analyze: bool) -> Result<Plan> {
    let line = output
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(NODES))
        .ok_or_else(|| {
            Error::Protocol("this is not the text of an Oracle plan of Kerno's".into())
        })?;
    let nodes: Json = line
        .parse()
        .map_err(|error| Error::Protocol(format!("the plan's rows: {error}")))?;
    let rows = nodes
        .as_array()
        .ok_or_else(|| Error::Protocol("the plan's rows are not a list".into()))?;
    let text = |row: &Json, name: &str| row.get(name).and_then(Json::as_str).map(str::to_string);
    let number =
        |row: &Json, name: &str| text(row, name).and_then(|value| value.parse::<f64>().ok());
    let mut flat: Vec<(Option<i64>, Option<i64>, PlanNode)> = rows
        .iter()
        .map(|row| {
            let operation = match text(row, "options") {
                Some(options) => {
                    format!("{} {options}", text(row, "operation").unwrap_or_default())
                }
                None => text(row, "operation").unwrap_or_default(),
            };
            let target = match (text(row, "owner"), text(row, "object")) {
                (Some(owner), Some(object)) => Some(format!("{owner}.{object}")),
                (None, Some(object)) => Some(object),
                _ => None,
            };
            let mut details = Vec::new();
            for (label, name) in [
                ("Access", "access"),
                ("Filter", "filter"),
                ("Bytes", "bytes"),
                ("Time (s)", "time"),
            ] {
                if let Some(value) = text(row, name) {
                    details.push((label.to_string(), value));
                }
            }
            let node = PlanNode {
                operation,
                target,
                estimated_cost: number(row, "cost"),
                estimated_rows: number(row, "rows"),
                actual_rows: number(row, "actual_rows"),
                actual_ms: number(row, "actual_us").map(|us| us / 1000.0),
                loops: number(row, "starts"),
                details,
                children: Vec::new(),
            };
            let id = number(row, "id").map(|id| id as i64);
            let parent = number(row, "parent").map(|id| id as i64);
            (id, parent, node)
        })
        .collect();
    if flat.is_empty() {
        return Err(Error::Protocol("the plan has no step".into()));
    }
    // Children after their parents (ids grow down the tree): attach from
    // the last row up, each to its parent.
    while flat.len() > 1 {
        let (id, parent, node) = flat.pop().unwrap_or_default();
        let _ = id;
        let Some(at) = flat
            .iter()
            .position(|(id, _, _)| *id == parent && parent.is_some())
        else {
            return Err(Error::Protocol(format!(
                "a step of the plan has no parent ({parent:?})"
            )));
        };
        flat[at].2.children.insert(0, node);
    }
    let root = flat.pop().map(|(_, _, node)| node).unwrap_or_default();
    let execution_ms = analyze.then_some(root.actual_ms).flatten();
    Ok(Plan {
        root,
        planning_ms: None,
        execution_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_of_the_two_plans_are_told_apart() {
        let estimated = explain("SELECT * FROM t;", false);
        assert_eq!(estimated, format!("{ESTIMATED}SELECT * FROM t"));
        assert_eq!(Kind::of(&estimated), Some(Kind::Estimated));
        let actual = explain("  /* c */ update t set a = 1", true);
        assert_eq!(
            actual,
            format!("{ACTUAL}/* c */ update /*+ GATHER_PLAN_STATISTICS */ t set a = 1")
        );
        assert_eq!(Kind::of(&actual), Some(Kind::Actual));
        assert_eq!(Kind::of("SELECT 1 FROM dual"), None);
    }

    #[test]
    fn rows_become_a_tree_with_the_costliest_step_marked() {
        let rows = |values: &[[Option<&str>; 15]]| -> Vec<Vec<Option<String>>> {
            values
                .iter()
                .map(|row| row.iter().map(|v| v.map(str::to_string)).collect())
                .collect()
        };
        let n = None;
        let output = format!(
            "Plan hash value: 1\n{}",
            nodes_line(&rows(&[
                [
                    Some("0"),
                    n,
                    Some("SELECT STATEMENT"),
                    n,
                    n,
                    n,
                    Some("10"),
                    Some("5"),
                    n,
                    n,
                    n,
                    n,
                    Some("5"),
                    Some("3000"),
                    Some("1")
                ],
                [
                    Some("1"),
                    Some("0"),
                    Some("HASH JOIN"),
                    n,
                    n,
                    n,
                    Some("10"),
                    Some("5"),
                    n,
                    n,
                    Some("\"A\".\"ID\"=\"B\".\"ID\""),
                    n,
                    Some("5"),
                    Some("2900"),
                    Some("1")
                ],
                [
                    Some("2"),
                    Some("1"),
                    Some("TABLE ACCESS"),
                    Some("FULL"),
                    Some("SHOP"),
                    Some("A"),
                    Some("2"),
                    Some("100"),
                    n,
                    n,
                    n,
                    n,
                    Some("100"),
                    Some("100"),
                    Some("1")
                ],
                [
                    Some("3"),
                    Some("1"),
                    Some("TABLE ACCESS"),
                    Some("FULL"),
                    Some("SHOP"),
                    Some("B"),
                    Some("7"),
                    Some("900"),
                    n,
                    n,
                    n,
                    Some("\"X\">1"),
                    Some("900"),
                    Some("2500"),
                    Some("1")
                ],
            ]))
        );
        let plan = parse(&output, true).unwrap();
        assert_eq!(plan.root.operation, "SELECT STATEMENT");
        let join = &plan.root.children[0];
        assert_eq!(join.children.len(), 2);
        assert_eq!(join.children[0].target.as_deref(), Some("SHOP.A"));
        assert_eq!(join.children[1].operation, "TABLE ACCESS FULL");
        assert_eq!(
            join.details[0],
            ("Access".into(), "\"A\".\"ID\"=\"B\".\"ID\"".into())
        );
        assert_eq!(plan.execution_ms, Some(3.0));
        // The slowest step by its own time is the scan of B.
        assert_eq!(plan.slowest(), Some(vec![0, 1]));
        assert!(parse("no plan here", false).is_err());
    }
}
