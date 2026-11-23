//! The Python syntax graph: statements, `if`/`elif`, `while`/`for` (and `async for`) with their
//! `else`, `try` with `except`/`else`/`finally`, `with` (enter and exit), `match`, `return`,
//! `raise`, `assert`, `break`/`continue` through `finally`, and calls that never return. Nested
//! functions, lambdas and classes are not walked: they have graphs of their own.

use tree_sitter::{Node, Parser};

use super::jumps::{Cleanup, Frame, Jump, Walk};
use super::{
    EXIT,
    Event,
    Graph,
    Named,
    Walked,
    answers_dotted,
    dotted_forms,
    named_children,
    node_lines,
    preorder,
    select,
    simplify,
    text,
    text_of,
};
use crate::flow::{FlowError, Selector};

/// Calls that never return.
const NEVER_RETURN: &[&str] = &["sys.exit", "os._exit", "os.abort", "exit", "quit"];

/// Code that does not run where it is written.
const OWN_GRAPH: &[&str] = &["function_definition", "lambda", "class_definition"];

/// What may raise: calls, attribute and item access, arithmetic, `await`, `yield` (a generator's
/// `throw`), imports, and the statements that raise.
const RAISES: &[&str] = &[
    "call",
    "attribute",
    "subscript",
    "binary_operator",
    "augmented_assignment",
    "await",
    "yield",
    "import_statement",
    "import_from_statement",
    "raise_statement",
    "assert_statement",
    "delete_statement",
];

pub(super) fn graph(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .map_err(|error| FlowError::NotFound(format!("tree-sitter-python: {error}")))?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| FlowError::NotFound(format!("{relative}: does not parse")))?;
    let (target, forms) = select(
        functions(tree.root_node(), source),
        relative,
        selector,
        answers_dotted,
    )?;
    let mut walker = Walker {
        source,
        graph: Graph::new(),
        frames: Vec::new(),
    };
    let entry = walker.graph.block("goto", "");
    let body = target.child_by_field_name("body");
    if target.kind() == "lambda" {
        if let Some(body) = body {
            walker.graph.cover(entry, body);
            let label = format!("return {}", text(source, body, 60));
            walker.graph.set(entry, "return", label);
            walker.graph.link(entry, EXIT, "return");
        }
    } else if let Some(end) = walker.seq(statements(body), entry) {
        walker.graph.link(end, EXIT, "fall off");
        let block = &walker.graph.blocks[end];
        if block.kind == "goto" && block.label.is_empty() {
            walker
                .graph
                .set(end, "return", "return (falls off the end)".into());
        }
    }
    let mut walked = Walked {
        function: forms[forms.len() - 1].clone(),
        line: node_lines(target).0,
        entry,
        blocks: walker.graph.blocks,
    };
    simplify(&mut walked);
    Ok(walked)
}

/// Every function and lambda in source order, with its names: `m`, `C.m`, `outer.C.m`. A
/// lambda is named by the variable it is assigned to, else `<lambda>`.
fn functions<'t>(root: Node<'t>, source: &[u8]) -> Vec<Named<'t>> {
    let mut functions = Vec::new();
    // The classes and functions around the current node: the node's id and its name.
    let mut owners: Vec<(usize, String)> = Vec::new();
    let mut parents: Vec<Node<'t>> = Vec::new();
    preorder(root, |node, event| {
        if event == Event::Leave {
            parents.pop();
            if owners.last().is_some_and(|(id, _)| *id == node.id()) {
                owners.pop();
            }
            return;
        }
        let parent = parents.last().copied();
        parents.push(node);
        // Keywords share their kinds with the nodes they start (`lambda`, `class`).
        if !node.is_named() {
            return;
        }
        let name = |field: &str| {
            node.child_by_field_name(field)
                .map(|n| text(source, n, 200))
        };
        match node.kind() {
            "function_definition" => {
                let name = name("name").unwrap_or_default();
                functions.push((node, forms(&owners, &name)));
                owners.push((node.id(), name));
            }
            "lambda" => {
                let name = parent
                    .filter(|p| p.kind() == "assignment")
                    .and_then(|p| p.child_by_field_name("left"))
                    .filter(|left| left.kind() == "identifier")
                    .map_or_else(|| "<lambda>".to_string(), |left| text(source, left, 200));
                functions.push((node, forms(&owners, &name)));
            }
            "class_definition" => owners.push((node.id(), name("name").unwrap_or_default())),
            _ => {}
        }
    });
    functions
}

/// The names of `name` inside `owners`.
fn forms(owners: &[(usize, String)], name: &str) -> Vec<String> {
    let path: Vec<String> = owners
        .iter()
        .map(|(_, owner)| owner.clone())
        .chain([name.to_string()])
        .collect();
    dotted_forms(&path)
}

/// A block's statements (none when absent).
fn statements(block: Option<Node>) -> Vec<Node> {
    block.map(named_children).unwrap_or_default()
}

/// The statements of a clause (`except`, `finally`, `else`): those of its block.
fn clause_statements(clause: Node) -> Vec<Node> {
    statements(clause.child_by_field_name("body").or_else(|| {
        named_children(clause)
            .into_iter()
            .find(|c| c.kind() == "block")
    }))
}

/// A `match` pattern that matches anything: `_` or a bare capture name.
fn irrefutable(pattern: &str) -> bool {
    pattern == "_"
        || (!matches!(pattern, "True" | "False" | "None")
            && pattern
                .chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
            && pattern.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

struct Walker<'s, 't> {
    source: &'s [u8],
    graph: Graph,
    frames: Vec<Frame<'t>>,
}

impl<'t> Walk<'t> for Walker<'_, 't> {
    fn graph(&mut self) -> &mut Graph {
        &mut self.graph
    }

    fn frames(&mut self) -> &mut Vec<Frame<'t>> {
        &mut self.frames
    }

    fn finally_body(&mut self, clause: Node<'t>, cur: usize) -> Option<usize> {
        self.seq(clause_statements(clause), cur)
    }
}

impl<'t> Walker<'_, 't> {
    fn text(&self, node: Node, limit: usize) -> String {
        text(self.source, node, limit)
    }

    /// Whether `node` may raise, outside the code nested in it that has a graph of its own.
    fn may_raise(&self, node: Node) -> bool {
        let mut stack = vec![node];
        let mut cursor = node.walk();
        while let Some(n) = stack.pop() {
            if n.id() != node.id() && OWN_GRAPH.contains(&n.kind()) {
                continue;
            }
            if RAISES.contains(&n.kind()) {
                return true;
            }
            stack.extend(n.named_children(&mut cursor));
        }
        false
    }

    /// The call of an expression statement that never returns (`sys.exit(1)`): its callee.
    fn never_returns(&self, node: Node) -> Option<String> {
        let call = node.named_child(0).filter(|c| c.kind() == "call")?;
        let callee = self.text(call.child_by_field_name("function")?, 60);
        NEVER_RETURN.contains(&callee.as_str()).then_some(callee)
    }

    /// Statements in order. Code after a statement no path leaves starts an `unreachable` block.
    fn seq(&mut self, statements: Vec<Node<'t>>, cur: usize) -> Option<usize> {
        let mut cur = Some(cur);
        for node in statements {
            if node.kind() == "comment" {
                continue;
            }
            let at = match cur {
                Some(at) => at,
                None => self.graph.block("goto", "unreachable"),
            };
            cur = self.stmt(node, at);
        }
        cur
    }

    fn stmt(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        crate::ensure_sufficient_stack(|| self.stmt_inner(node, cur))
    }

    fn stmt_inner(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        match node.kind() {
            "if_statement" => self.if_statement(node, cur),
            "while_statement" | "for_statement" => self.loop_statement(node, cur),
            "try_statement" => self.try_statement(node, cur),
            "with_statement" => self.with_statement(node, cur),
            "match_statement" => self.match_statement(node, cur),
            "return_statement" => {
                let raises = self.may_raise(node);
                let (at, _) = self.own(node, cur, raises);
                let label = match node.named_child(0) {
                    Some(value) => format!("return {}", self.text(value, 60)),
                    None => "return".to_string(),
                };
                self.graph.set(at, "return", label);
                self.jump(at, Jump::Return, "return");
                None
            }
            "raise_statement" => {
                self.graph.cover(cur, node);
                let label = self.text(node, 60);
                self.graph.set(cur, "raise", label);
                self.jump(cur, Jump::Raise, "raise");
                None
            }
            "assert_statement" => {
                let label = self.text(node, 60);
                let test = self.graph.head(cur, node, "assert", label);
                let next = self.graph.block("goto", "");
                self.graph.link(test, next, "ok");
                self.jump(test, Jump::Raise, "fails");
                Some(next)
            }
            kind @ ("break_statement" | "continue_statement") => {
                self.graph.cover(cur, node);
                let jump = if kind == "break_statement" {
                    Jump::Break(None)
                } else {
                    Jump::Continue(None)
                };
                let word = jump.word();
                self.graph.blocks[cur].label = word.to_string();
                self.jump(cur, jump, word);
                None
            }
            "expression_statement" if let Some(callee) = self.never_returns(node) => {
                let at = self
                    .graph
                    .head(cur, node, "raise", format!("{callee} never returns"));
                self.graph.link(at, EXIT, "never returns");
                None
            }
            // A definition has a graph of its own.
            "function_definition" | "class_definition" | "decorated_definition" => Some(cur),
            _ => {
                let raises = self.may_raise(node);
                Some(self.plain(node, cur, raises))
            }
        }
    }

    fn if_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let after = self.graph.block("goto", "");
        let mut clauses = vec![(node, "if")];
        let mut otherwise = None;
        let mut cursor = node.walk();
        for alternative in node.children_by_field_name("alternative", &mut cursor) {
            match alternative.kind() {
                "elif_clause" => clauses.push((alternative, "elif")),
                _ => otherwise = Some(alternative),
            }
        }
        // Where the next test goes: the `false` side of the one before.
        let mut next = cur;
        for (clause, word) in clauses {
            let Some(cond) = clause.child_by_field_name("condition") else {
                continue;
            };
            let label = format!("{word} {}", self.text(cond, 60));
            let test = self.graph.head(next, cond, "switch", label);
            let then = self.graph.block("goto", "");
            self.graph.link(test, then, "true");
            let consequence = statements(clause.child_by_field_name("consequence"));
            if let Some(end) = self.seq(consequence, then) {
                self.graph.link(end, after, "");
            }
            next = self.graph.block("goto", "");
            self.graph.link(test, next, "false");
            let raises = self.may_raise(cond);
            self.may_raise_at(test, raises);
        }
        let end = match otherwise {
            Some(clause) => self.seq(clause_statements(clause), next),
            None => Some(next),
        };
        if let Some(end) = end {
            self.graph.link(end, after, "");
        }
        self.graph.if_reached(after)
    }

    /// `while` and `for`: a header branching into the body (`loop`) and past it (`done`, through
    /// the `else` clause; `while True` has none). `break` skips the `else`.
    fn loop_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let field = |name: &str| node.child_by_field_name(name);
        let (label, tested, forever) = if node.kind() == "while_statement" {
            let cond = field("condition")?;
            let cond_text = self.text(cond, 60);
            let forever = matches!(cond_text.as_str(), "True" | "1");
            (format!("while {cond_text}"), cond, forever)
        } else {
            let (left, right) = (field("left")?, field("right")?);
            let prefix = if node.child(0).is_some_and(|c| c.kind() == "async") {
                "async "
            } else {
                ""
            };
            let label = format!(
                "{prefix}for {} in {}",
                self.text(left, 30),
                self.text(right, 60)
            );
            (label, right, false)
        };
        let header = self.graph.block("switch", &label);
        self.graph.cover(header, tested);
        self.graph.link(cur, header, "");
        let after = self.graph.block("goto", "");
        let inner = self.graph.block("goto", "");
        self.graph.link(header, inner, "loop");
        if !forever {
            match field("alternative") {
                Some(clause) => {
                    let other = self.graph.block("goto", "");
                    self.graph.link(header, other, "done");
                    if let Some(end) = self.seq(clause_statements(clause), other) {
                        self.graph.link(end, after, "");
                    }
                }
                None => self.graph.link(header, after, "done"),
            }
        }
        // Each iteration of a `for` runs the iterator's code.
        let raises = node.kind() == "for_statement" || self.may_raise(tested);
        self.may_raise_at(header, raises);
        self.frames.push(Frame::Loop {
            labels: Vec::new(),
            brk: after,
            cont: header,
        });
        let end = self.seq(statements(field("body")), inner);
        self.frames.pop();
        if let Some(end) = end {
            self.graph.link(end, header, "next");
        }
        self.graph.if_reached(after)
    }

    /// `try`: every statement of the body that may raise has an `exception` edge to the
    /// `except` test, which tries each clause in order (`no match` raises on); `else` follows a
    /// body that did not raise; `finally` runs on every way out.
    fn try_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let clauses = named_children(node);
        let excepts: Vec<Node> = clauses
            .iter()
            .filter(|c| c.kind().starts_with("except"))
            .copied()
            .collect();
        let otherwise = clauses.iter().find(|c| c.kind() == "else_clause").copied();
        let finally = clauses
            .iter()
            .find(|c| c.kind() == "finally_clause")
            .copied();
        if let Some(clause) = finally {
            self.frames.push(Frame::Cleanup {
                code: Cleanup::Finally(clause),
                copies: Vec::new(),
            });
        }
        let dispatch = excepts.first().map(|first| {
            let dispatch = self.graph.block("switch", "except");
            let line = node_lines(*first).0;
            self.graph.cover_lines(dispatch, line, line);
            dispatch
        });
        let start = self.graph.block("goto", "try");
        let line = node_lines(node).0;
        self.graph.cover_lines(start, line, line);
        self.graph.link(cur, start, "");
        let body = self.graph.block("goto", "");
        self.graph.link(start, body, "");
        if let Some(dispatch) = dispatch {
            self.frames.push(Frame::Handler { dispatch });
        }
        let mut end = self.seq(statements(node.child_by_field_name("body")), body);
        if dispatch.is_some() {
            self.frames.pop();
        }
        if let (Some(at), Some(clause)) = (end, otherwise) {
            end = self.seq(clause_statements(clause), at);
        }
        let mut ends: Vec<usize> = end.into_iter().collect();
        if let Some(dispatch) = dispatch {
            let mut catches_all = false;
            for clause in excepts {
                // `except E as e` holds `E as e`: the edge names `E`.
                let caught = clause.child_by_field_name("value").map(|value| {
                    if value.kind() == "as_pattern" {
                        value.named_child(0).unwrap_or(value)
                    } else {
                        value
                    }
                });
                let edge = caught.map_or_else(|| "any".to_string(), |c| self.text(c, 40));
                catches_all |= caught.is_none() || edge == "BaseException";
                let block_start = named_children(clause)
                    .into_iter()
                    .find(|c| c.kind() == "block")
                    .map_or(clause.end_byte(), |b| b.start_byte());
                let header = text_of(&self.source[clause.start_byte()..block_start], 60);
                let arm = self
                    .graph
                    .block("goto", header.trim_end_matches(':').trim_end());
                let line = node_lines(clause).0;
                self.graph.cover_lines(arm, line, line);
                self.graph.link(dispatch, arm, &edge);
                let body = self.graph.block("goto", "");
                self.graph.link(arm, body, "");
                ends.extend(self.seq(clause_statements(clause), body));
            }
            if !catches_all {
                self.jump(dispatch, Jump::Raise, "no match");
            }
        }
        if finally.is_some() {
            ends = self.close_cleanup(ends).into_iter().collect();
        }
        if ends.is_empty() {
            return None;
        }
        let after = self.graph.block("goto", "");
        for at in ends {
            self.graph.link(at, after, "");
        }
        Some(after)
    }

    /// `with`: the enter block, the body, then `__exit__`, which every way out of the body runs.
    fn with_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let clause = named_children(node)
            .into_iter()
            .find(|c| c.kind() == "with_clause");
        let prefix = if node.child(0).is_some_and(|c| c.kind() == "async") {
            "async "
        } else {
            ""
        };
        let items = clause.map(|c| self.text(c, 60)).unwrap_or_default();
        let enter = self.graph.block("goto", &format!("{prefix}with {items}"));
        match clause {
            Some(clause) => self.graph.cover(enter, clause),
            None => self
                .graph
                .cover_lines(enter, node_lines(node).0, node_lines(node).0),
        }
        self.graph.link(cur, enter, "");
        // `__enter__` runs the context manager's code.
        self.may_raise_at(enter, true);
        self.frames.push(Frame::Cleanup {
            code: Cleanup::Exit {
                label: format!("__exit__ {items}"),
                line: node_lines(node).0,
            },
            copies: Vec::new(),
        });
        let body = self.graph.block("goto", "");
        self.graph.link(enter, body, "");
        let end = self.seq(statements(node.child_by_field_name("body")), body);
        let exit = self.close_cleanup(end.into_iter().collect())?;
        let after = self.graph.block("goto", "");
        self.graph.link(exit, after, "");
        Some(after)
    }

    /// `match`: a `case` edge per clause (with its guard), and `no case` unless a clause
    /// matches anything.
    fn match_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let subject = node.child_by_field_name("subject")?;
        let label = format!("match {}", self.text(subject, 60));
        let test = self.graph.head(cur, subject, "switch", label);
        let after = self.graph.block("goto", "");
        let cases = statements(node.child_by_field_name("body"))
            .into_iter()
            .filter(|c| c.kind() == "case_clause");
        let mut exhaustive = false;
        for case in cases {
            let patterns: Vec<Node> = named_children(case)
                .into_iter()
                .filter(|c| c.kind() == "case_pattern")
                .collect();
            let guard = case.child_by_field_name("guard");
            let written: Vec<String> = patterns.iter().map(|p| self.text(*p, 40)).collect();
            let mut label = format!("case {}", written.join(", "));
            if let Some(guard) = guard {
                label = format!("{label} {}", self.text(guard, 40));
            }
            let start = self.graph.block("goto", "");
            if let Some(first) = patterns.first() {
                self.graph.cover(start, *first);
            }
            self.graph.link(test, start, &label);
            let consequence = statements(case.child_by_field_name("consequence"));
            if let Some(end) = self.seq(consequence, start) {
                self.graph.link(end, after, "");
            }
            exhaustive |= guard.is_none() && written.len() == 1 && irrefutable(&written[0]);
        }
        if !exhaustive {
            self.graph.link(test, after, "no case");
        }
        let raises = self.may_raise(subject);
        self.may_raise_at(test, raises);
        self.graph.if_reached(after)
    }
}
