//! SQL Server's plans (K88, part S3): `SET SHOWPLAN_XML ON` compiles a
//! statement and returns its estimated plan without running it; `SET
//! STATISTICS XML ON` runs it and returns the plan with what each operator
//! really did. Both are one XML document (`ShowPlanXML`, Microsoft's
//! showplan schema): statements (`StmtSimple`, `StmtCond`, …) holding
//! operators (`RelOp`), each operator's inputs nested inside it.
//!
//! The setting must be alone in its batch (error 1067 for `SHOWPLAN_XML`),
//! so [`crate::dialect::MssqlDialect::explain`] writes it before the
//! statement and the session runs the three apart ([`reading`]).

use kerno_core::plan::{Plan, PlanNode};
use kerno_core::{Error, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// The two settings, estimated and actual.
const SHOWPLAN: &str = "SHOWPLAN_XML";
const STATISTICS: &str = "STATISTICS XML";

/// What [`crate::dialect::MssqlDialect::explain`] puts before a statement.
pub(crate) fn prefix(analyze: bool) -> String {
    format!("SET {} ON;", if analyze { STATISTICS } else { SHOWPLAN })
}

/// The setting `sql` starts with, as [`prefix`] wrote it, and the statement
/// after it; `None` and `sql` itself for any other text. A user's own `SET
/// SHOWPLAN_XML ON; …` reads the same way: what SQL Server refuses in one
/// batch (1067) then gives the plan it was written for.
pub(crate) fn reading(sql: &str) -> (Option<&'static str>, &str) {
    for setting in [SHOWPLAN, STATISTICS] {
        let words = format!("SET {setting} ON;");
        if sql.len() >= words.len()
            && sql.is_char_boundary(words.len())
            && sql[..words.len()].eq_ignore_ascii_case(&words)
        {
            return (Some(setting), sql[words.len()..].trim_start());
        }
    }
    (None, sql)
}

/// What one operator or statement is, while its element is open.
struct Open {
    node: PlanNode,
    /// The depth its element opened at: it closes with that element.
    depth: usize,
    /// An operator (`RelOp`), not a statement.
    operator: bool,
    /// Its operator ran in batch mode: its time is its own, not its inputs'.
    batch_mode: bool,
    /// Its own predicate, seek and join conditions, as `(label, text)`.
    conditions: Vec<(String, String)>,
}

/// The value of the attribute `name` of `element`, unescaped.
fn attribute(element: &BytesStart<'_>, name: &str) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name.as_bytes())
        .and_then(|a| a.normalized_value(XmlVersion::Implicit1_0).ok())
        .map(|value| value.into_owned())
}

fn float(element: &BytesStart<'_>, name: &str) -> Option<f64> {
    attribute(element, name)?.parse().ok()
}

/// `[shop].[orders]` → `shop.orders`.
fn bare(name: &str) -> String {
    name.trim_start_matches('[')
        .trim_end_matches(']')
        .replace("]]", "]")
}

/// The elements whose first `ScalarOperator` says the operator's condition,
/// and its label.
const CONDITIONS: [(&str, &str); 5] = [
    ("Predicate", "Filter"),
    ("SeekPredicates", "Seek"),
    ("ProbeResidual", "Join condition"),
    ("Residual", "Residual"),
    ("HashKeysProbe", "Hash keys"),
];

/// Reads a plan as SQL Server prints it: the root is the statement (its
/// cost, rows and type), or a node holding each statement when the text had
/// several. Costs are SQL Server's estimated subtree costs, its inputs
/// included; from `STATISTICS XML`, rows are summed over the threads and the time
/// is the slowest thread's (`ActualElapsedms`, SQL Server 2016 SP1 and
/// later; none before).
pub(crate) fn parse(output: &str) -> Result<Plan> {
    let start = output
        .find("<ShowPlanXML")
        .ok_or_else(|| Error::Protocol("the output is not a SQL Server XML plan".into()))?;
    let mut reader = Reader::from_str(&output[start..]);
    let bad = |error: quick_xml::Error| {
        Error::Protocol(format!("the XML plan is not well formed: {error}"))
    };
    let mut stack: Vec<Open> = Vec::new();
    let mut statements: Vec<PlanNode> = Vec::new();
    // The condition being read: its label and the depth it opened at.
    let mut condition: Option<(&'static str, usize)> = None;
    let mut depth = 0usize;
    let (mut planning, mut execution) = (None::<f64>, None::<f64>);
    loop {
        let event = reader.read_event().map_err(bad)?;
        let (element, empty) = match &event {
            Event::Start(element) => (element, false),
            Event::Empty(element) => (element, true),
            Event::End(_) => {
                depth -= 1;
                if condition.is_some_and(|(_, at)| at == depth) {
                    condition = None;
                }
                close(&mut stack, &mut statements, depth);
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let name = element.local_name();
        let name = std::str::from_utf8(name.as_ref()).unwrap_or_default();
        let opened_at = depth;
        match name {
            _ if name.starts_with("Stmt") => {
                let operation = attribute(element, "StatementType").unwrap_or_else(|| name.into());
                stack.push(Open {
                    node: PlanNode {
                        operation,
                        estimated_cost: float(element, "StatementSubTreeCost"),
                        estimated_rows: float(element, "StatementEstRows"),
                        details: attribute(element, "StatementText")
                            .map(|text| vec![("Statement".to_string(), text.trim().to_string())])
                            .unwrap_or_default(),
                        ..PlanNode::default()
                    },
                    depth: opened_at,
                    operator: false,
                    batch_mode: false,
                    conditions: Vec::new(),
                });
            }
            "RelOp" => {
                let physical = attribute(element, "PhysicalOp").unwrap_or_default();
                let logical = attribute(element, "LogicalOp").unwrap_or_default();
                let mut details = Vec::new();
                if !logical.is_empty() && logical != physical {
                    details.push(("Logical operation".to_string(), logical));
                }
                for (attribute_name, label) in [
                    ("EstimateIO", "Estimated I/O cost"),
                    ("EstimateCPU", "Estimated CPU cost"),
                    ("EstimatedExecutionMode", "Execution mode"),
                ] {
                    if let Some(value) = attribute(element, attribute_name) {
                        details.push((label.to_string(), value));
                    }
                }
                if attribute(element, "Parallel").as_deref() == Some("1") {
                    details.push(("Parallel".to_string(), "yes".to_string()));
                }
                stack.push(Open {
                    node: PlanNode {
                        operation: physical,
                        estimated_cost: float(element, "EstimatedTotalSubtreeCost"),
                        estimated_rows: float(element, "EstimateRows"),
                        details,
                        ..PlanNode::default()
                    },
                    depth: opened_at,
                    operator: true,
                    batch_mode: false,
                    conditions: Vec::new(),
                });
            }
            "RunTimeCountersPerThread" => {
                if let Some(open) = stack.last_mut().filter(|open| open.operator) {
                    let node = &mut open.node;
                    let add = |sum: Option<f64>, value: Option<f64>| match (sum, value) {
                        (Some(sum), Some(value)) => Some(sum + value),
                        (sum, value) => sum.or(value),
                    };
                    node.actual_rows = add(node.actual_rows, float(element, "ActualRows"));
                    node.loops = add(node.loops, float(element, "ActualExecutions"));
                    if let Some(ms) = float(element, "ActualElapsedms") {
                        node.actual_ms = Some(node.actual_ms.map_or(ms, |most| most.max(ms)));
                    }
                    if attribute(element, "ActualExecutionMode").as_deref() == Some("Batch") {
                        open.batch_mode = true;
                    }
                }
            }
            "Object" => {
                if let Some(open) = stack.last_mut().filter(|open| open.operator)
                    && open.node.target.is_none()
                {
                    let parts: Vec<String> = ["Schema", "Table"]
                        .iter()
                        .filter_map(|part| attribute(element, part))
                        .map(|part| bare(&part))
                        .collect();
                    if !parts.is_empty() {
                        open.node.target = Some(parts.join("."));
                    }
                    if let Some(index) = attribute(element, "Index") {
                        open.node.details.push(("Index".into(), bare(&index)));
                    }
                    if let Some(alias) = attribute(element, "Alias") {
                        open.node.details.push(("Alias".into(), bare(&alias)));
                    }
                }
            }
            "QueryPlan" => {
                if let Some(ms) = float(element, "CompileTime") {
                    planning = Some(planning.unwrap_or(0.0) + ms);
                }
            }
            "QueryTimeStats" => {
                if let Some(ms) = float(element, "ElapsedTime") {
                    execution = Some(execution.unwrap_or(0.0) + ms);
                }
            }
            "ScalarOperator" => {
                if let Some((label, _)) = condition
                    && let Some(text) = attribute(element, "ScalarString")
                    && let Some(open) = stack.last_mut().filter(|open| open.operator)
                    && !open.conditions.iter().any(|(l, _)| l == label)
                {
                    open.conditions.push((label.to_string(), text));
                }
            }
            "Warnings" => {
                if let Some(open) = stack.last_mut().filter(|open| open.operator) {
                    open.node.details.push(("Warnings".into(), "yes".into()));
                }
            }
            _ => {
                if condition.is_none()
                    && let Some((_, label)) =
                        CONDITIONS.iter().find(|(element, _)| *element == name)
                {
                    condition = Some((label, opened_at));
                }
            }
        }
        if empty {
            if condition.is_some_and(|(_, at)| at == opened_at) {
                condition = None;
            }
            close(&mut stack, &mut statements, opened_at);
        } else {
            depth += 1;
        }
    }
    let root = match statements.len() {
        0 => return Err(Error::Protocol("the XML plan holds no statement".into())),
        1 => statements.remove(0),
        _ => PlanNode {
            operation: "Batch".into(),
            children: statements,
            ..PlanNode::default()
        },
    };
    Ok(Plan {
        root,
        planning_ms: planning,
        execution_ms: execution,
    })
}

/// Closes the node opened at `depth`, if the element ending there opened
/// one: its conditions go with its details, and it goes to its parent, or
/// to the statements when it has none.
fn close(stack: &mut Vec<Open>, statements: &mut Vec<PlanNode>, depth: usize) {
    if !stack.last().is_some_and(|open| open.depth == depth) {
        return;
    }
    let Some(mut open) = stack.pop() else {
        return;
    };
    open.node.details.extend(open.conditions);
    // A batch-mode operator's time is its own: its inputs' times are added
    // so that a time includes the inputs', as everywhere else.
    if open.batch_mode
        && let Some(ms) = open.node.actual_ms
    {
        let inputs: f64 = (open.node.children.iter())
            .filter_map(PlanNode::inclusive_ms)
            .sum();
        open.node.actual_ms = Some(ms + inputs);
    }
    match stack.last_mut() {
        Some(parent) => parent.node.children.push(open.node),
        None => statements.push(open.node),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESTIMATED: &str = include_str!("../tests/explain/estimated.xml");
    const ACTUAL: &str = include_str!("../tests/explain/actual.xml");

    /// The operators from the root, depth first, with their target.
    fn outline(node: &PlanNode, depth: usize, lines: &mut Vec<String>) {
        lines.push(format!(
            "{}{}{}",
            "  ".repeat(depth),
            node.operation,
            node.target
                .as_ref()
                .map(|t| format!(" on {t}"))
                .unwrap_or_default()
        ));
        for child in &node.children {
            outline(child, depth + 1, lines);
        }
    }

    #[test]
    fn an_estimated_plan_is_a_tree_of_its_operators() {
        let plan = parse(ESTIMATED).unwrap();
        let mut lines = Vec::new();
        outline(&plan.root, 0, &mut lines);
        assert_eq!(
            lines,
            [
                "SELECT",
                "  Sort",
                "    Compute Scalar",
                "      Stream Aggregate",
                "        Sort",
                "          Nested Loops",
                "            Clustered Index Scan on shop.orders",
                "            Clustered Index Seek on shop.customers",
            ]
        );
        let root = &plan.root;
        assert_eq!(root.estimated_cost, Some(0.113072));
        assert_eq!(root.estimated_rows, Some(53.4992));
        assert!(root.details[0].1.starts_with("SELECT c.full_name"));
        assert!(root.details[0].1.contains("'paid'"), "{:?}", root.details);
        let scan = &root.children[0].children[0].children[0].children[0].children[0].children[0];
        assert_eq!(scan.estimated_cost, Some(0.0480413));
        assert!(
            scan.details
                .contains(&("Index".into(), "orders_pkey".into()))
        );
        assert!(
            scan.details
                .iter()
                .any(|(label, text)| label == "Filter" && text.contains("paid")),
            "{:?}",
            scan.details
        );
        assert!(scan.actual_rows.is_none() && scan.actual_ms.is_none());
        assert!(plan.planning_ms.is_some());
        assert_eq!(plan.execution_ms, None);
        // The costliest operator of its own is the scan.
        assert_eq!(plan.slowest(), Some(vec![0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn an_actual_plan_says_what_each_operator_did() {
        let plan = parse(ACTUAL).unwrap();
        let sort = &plan.root.children[0];
        assert_eq!(sort.operation, "Sort");
        assert_eq!(sort.actual_rows, Some(50.0));
        assert_eq!(sort.loops, Some(1.0));
        assert!(sort.actual_ms.is_some());
        let seek = &sort.children[0].children[0].children[0].children[0].children[1];
        assert_eq!(seek.operation, "Clustered Index Seek");
        assert_eq!(seek.target.as_deref(), Some("shop.customers"));
        // The inner side of the loop ran once per outer row.
        assert!(seek.loops.unwrap() > 1.0, "{:?}", seek.loops);
        assert!(plan.execution_ms.is_some());
        assert!(plan.slowest().is_some());
    }

    #[test]
    fn several_statements_hang_under_the_batch_and_other_text_is_refused() {
        let doc = "<ShowPlanXML xmlns=\"x\"><BatchSequence><Batch><Statements>\
                   <StmtSimple StatementType=\"SELECT\" StatementSubTreeCost=\"1\">\
                   <QueryPlan><RelOp PhysicalOp=\"Constant Scan\" EstimatedTotalSubtreeCost=\"1\"/>\
                   </QueryPlan></StmtSimple>\
                   <StmtSimple StatementType=\"DELETE\"/></Statements></Batch></BatchSequence>\
                   </ShowPlanXML>";
        let plan = parse(doc).unwrap();
        assert_eq!(plan.root.operation, "Batch");
        assert_eq!(plan.root.children.len(), 2);
        assert_eq!(plan.root.children[0].children[0].operation, "Constant Scan");
        assert_eq!(plan.root.children[1].operation, "DELETE");
        assert!(parse("Seq Scan on t").is_err());
        assert!(parse("<ShowPlanXML><BatchSequence/></ShowPlanXML>").is_err());
    }

    #[test]
    fn the_setting_is_read_off_the_statement() {
        assert_eq!(
            reading("SET SHOWPLAN_XML ON;\nSELECT 1"),
            (Some("SHOWPLAN_XML"), "SELECT 1")
        );
        assert_eq!(
            reading(&format!("{}\nDELETE t", prefix(true))),
            (Some("STATISTICS XML"), "DELETE t")
        );
        assert_eq!(reading("SELECT 1"), (None, "SELECT 1"));
        assert_eq!(
            reading("SET SHOWPLAN_XML OFF;"),
            (None, "SET SHOWPLAN_XML OFF;")
        );
        assert_eq!(reading("é"), (None, "é"));
    }
}
