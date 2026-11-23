//! The C and C++ syntax graph: statements, `if`/`switch`/loops, `break`/`continue`, `goto` and
//! labels, `return`, and C++ `try`/`catch`/`throw`.

use std::collections::HashMap;

use tree_sitter::{Language, Node, Parser};

use super::{
    EXIT,
    Event,
    Graph,
    Walked,
    innermost,
    named_children,
    node_lines,
    preorder,
    text,
    text_of,
};
use crate::flow::{FlowError, Selector};

pub(super) fn graph_c(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    graph(tree_sitter_c::LANGUAGE.into(), source, relative, selector)
}

pub(super) fn graph_cpp(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    graph(tree_sitter_cpp::LANGUAGE.into(), source, relative, selector)
}

fn graph(
    language: Language,
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .map_err(|error| FlowError::NotFound(format!("tree-sitter: {error}")))?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| FlowError::NotFound(format!("{relative}: does not parse")))?;
    let mut functions = Vec::new();
    preorder(tree.root_node(), |node, event| {
        if event == Event::Enter && node.kind() == "function_definition" {
            functions.push(node);
        }
    });
    let target = match selector {
        Selector::Line(line, col) => innermost(functions.into_iter(), *line, *col)
            .ok_or_else(|| FlowError::NotFound(format!("no function around {relative}:{line}")))?,
        Selector::Name(wanted) => functions
            .into_iter()
            .find(|f| name_matches(fn_name(source, *f).as_deref(), wanted))
            .ok_or_else(|| FlowError::NotFound(format!("no function {wanted} in {relative}")))?,
    };
    let mut walker = Walker {
        source,
        graph: Graph::new(),
        labels: HashMap::new(),
    };
    let entry = walker.graph.block("goto", "");
    let body = target
        .child_by_field_name("body")
        .map(named_children)
        .unwrap_or_default();
    if let Some(end) = walker.seq(body, entry, Jumps::default()) {
        walker.graph.link(end, EXIT, "fall off");
        let block = &walker.graph.blocks[end];
        if block.kind == "goto" && block.label.is_empty() {
            walker
                .graph
                .set(end, "return", "return (falls off the end)".into());
        }
    }
    Ok(Walked {
        function: fn_name(source, target).unwrap_or_default(),
        line: node_lines(target).0,
        entry,
        blocks: walker.graph.blocks,
    })
}

/// The declared name (`f`, `Class::f`, `ns::Class::~Class`). The function declarator can sit
/// under reference and pointer declarators (`const T& Class::name(...)`), whose inner declarator
/// is not a field.
fn fn_name(source: &[u8], node: Node) -> Option<String> {
    let top = node.child_by_field_name("declarator")?;
    let mut declarator = None;
    preorder(top, |n, event| {
        if event == Event::Enter && declarator.is_none() && n.kind() == "function_declarator" {
            declarator = Some(n);
        }
    });
    let name = declarator?.child_by_field_name("declarator")?;
    Some(text(source, name, 200))
}

/// `name` (a function's declared name) answers to `wanted`: the same last segment, and when
/// `wanted` is qualified, the same name or one ending in it.
fn name_matches(name: Option<&str>, wanted: &str) -> bool {
    let name = name.unwrap_or_default();
    let last = name.rsplit("::").next().unwrap_or_default();
    let wanted_last = wanted.rsplit("::").next().unwrap_or_default();
    (last == wanted || last == wanted_last)
        && (name == wanted || !wanted.contains("::") || name.ends_with(wanted))
}

/// Where `break` and `continue` go.
#[derive(Clone, Copy, Default)]
struct Jumps {
    brk: Option<usize>,
    cont: Option<usize>,
}

struct Walker<'s> {
    source: &'s [u8],
    graph: Graph,
    /// `goto` targets by label name.
    labels: HashMap<String, usize>,
}

impl Walker<'_> {
    fn text(&self, node: Node, limit: usize) -> String {
        text(self.source, node, limit)
    }

    fn label_block(&mut self, name: String) -> usize {
        if let Some(&block) = self.labels.get(&name) {
            return block;
        }
        let block = self.graph.block("goto", &format!("{name}:"));
        self.labels.insert(name, block);
        block
    }

    /// Statements in order. Code after a statement no path leaves starts an `unreachable` block
    /// (a plain one at a label, which `goto` reaches).
    fn seq(&mut self, nodes: Vec<Node>, cur: usize, jumps: Jumps) -> Option<usize> {
        let mut cur = Some(cur);
        for node in nodes {
            if !node.is_named() || node.kind() == "comment" {
                continue;
            }
            let at = match cur {
                Some(at) => at,
                None if node.kind() == "labeled_statement" => self.graph.block("goto", ""),
                None => self.graph.block("goto", "unreachable"),
            };
            cur = self.stmt(node, at, jumps);
        }
        cur
    }

    /// A loop: a header branching into the body (`loop`) and past it (`done`).
    fn walk_loop(
        &mut self,
        cur: usize,
        label: String,
        at: Node,
        body: Option<Node>,
    ) -> Option<usize> {
        let header = self.graph.block("switch", &label);
        self.graph.cover(header, at);
        self.graph.link(cur, header, "");
        let after = self.graph.block("goto", "");
        let inner = self.graph.block("goto", "");
        self.graph.link(header, inner, "loop");
        self.graph.link(header, after, "done");
        let jumps = Jumps {
            brk: Some(after),
            cont: Some(header),
        };
        if let Some(end) = self.seq(body.map(body_of).unwrap_or_default(), inner, jumps) {
            self.graph.link(end, header, "next");
        }
        Some(after)
    }

    fn stmt(&mut self, node: Node, cur: usize, jumps: Jumps) -> Option<usize> {
        crate::ensure_sufficient_stack(|| self.stmt_inner(node, cur, jumps))
    }

    fn stmt_inner(&mut self, node: Node, cur: usize, jumps: Jumps) -> Option<usize> {
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "compound_statement" => self.seq(named_children(node), cur, jumps),
            "if_statement" => self.if_statement(node, cur, jumps),
            "while_statement" => {
                let cond = field("condition")?;
                let label = format!("while {}", self.text(cond, 60));
                self.walk_loop(cur, label, cond, field("body"))
            }
            "do_statement" => {
                let cond = field("condition")?;
                let label = format!("do … while {}", self.text(cond, 60));
                self.walk_loop(cur, label, cond, field("body"))
            }
            "for_statement" | "for_range_loop" => {
                let cond = field("condition").or_else(|| field("right"));
                if let Some(init) = field("initializer") {
                    self.graph.cover(cur, init);
                }
                let label = match cond {
                    Some(cond) => format!("for {}", self.text(cond, 60)),
                    None => "for (;;)".to_string(),
                };
                self.walk_loop(cur, label, cond.unwrap_or(node), field("body"))
            }
            "switch_statement" => self.switch_statement(node, cur, jumps),
            "break_statement" => self.jump(node, cur, "break", jumps.brk),
            "continue_statement" => self.jump(node, cur, "continue", jumps.cont),
            "return_statement" => {
                self.graph.cover(cur, node);
                let label = match node.named_child(0) {
                    Some(value) => format!("return {}", self.text(value, 60)),
                    None => "return".to_string(),
                };
                self.graph.set(cur, "return", label);
                self.graph.link(cur, EXIT, "return");
                None
            }
            "throw_statement" => {
                self.graph.cover(cur, node);
                // The statement without its `;`.
                let end = node
                    .named_child(0)
                    .map_or(node.start_byte() + "throw".len(), |e| e.end_byte());
                let label = text_of(&self.source[node.start_byte()..end], 60);
                self.graph.set(cur, "raise", label);
                self.graph.link(cur, EXIT, "throw");
                None
            }
            "goto_statement" => self.goto(node, cur),
            "labeled_statement" => self.labeled(node, cur, jumps),
            "try_statement" => self.try_statement(node, cur, jumps),
            _ => {
                self.graph.cover(cur, node);
                Some(cur)
            }
        }
    }

    /// `break` or `continue`: the path ends here, at `target` when inside a loop or `switch`.
    fn jump(&mut self, node: Node, cur: usize, word: &str, target: Option<usize>) -> Option<usize> {
        self.graph.cover(cur, node);
        self.graph.blocks[cur].label = word.to_string();
        if let Some(target) = target {
            self.graph.link(cur, target, word);
        }
        None
    }

    fn goto(&mut self, node: Node, cur: usize) -> Option<usize> {
        self.graph.cover(cur, node);
        let name = node
            .child_by_field_name("label")
            .map(|l| self.text(l, 60))
            .unwrap_or_default();
        self.graph.blocks[cur].label = format!("goto {name}");
        let target = self.label_block(name);
        self.graph.link(cur, target, "goto");
        None
    }

    /// `name: stmt`: the label's block starts at the label line and goes on with the statement.
    fn labeled(&mut self, node: Node, cur: usize, jumps: Jumps) -> Option<usize> {
        let name = node
            .child_by_field_name("label")
            .map(|l| self.text(l, 60))
            .unwrap_or_default();
        let target = self.label_block(name);
        let line = node_lines(node).0;
        self.graph.blocks[target].lines = Some([line, line]);
        self.graph.link(cur, target, "");
        let rest = named_children(node)
            .into_iter()
            .filter(|c| c.kind() != "statement_identifier")
            .collect();
        self.seq(rest, target, jumps)
    }

    fn if_statement(&mut self, node: Node, cur: usize, jumps: Jumps) -> Option<usize> {
        let cond = node.child_by_field_name("condition")?;
        let label = format!("if {}", self.text(cond, 60));
        let test = self.graph.head(cur, cond, "switch", label);
        let after = self.graph.block("goto", "");
        let then = self.graph.block("goto", "");
        self.graph.link(test, then, "true");
        let consequence = node
            .child_by_field_name("consequence")
            .map(body_of)
            .unwrap_or_default();
        if let Some(end) = self.seq(consequence, then, jumps) {
            self.graph.link(end, after, "");
        }
        match node.child_by_field_name("alternative") {
            Some(alternative) => {
                let alternative = if alternative.kind() == "else_clause" {
                    named_children(alternative)
                        .into_iter()
                        .find(|c| c.kind() != "comment")
                } else {
                    Some(alternative)
                };
                let other = self.graph.block("goto", "");
                self.graph.link(test, other, "false");
                let nodes = alternative.map(body_of).unwrap_or_default();
                if let Some(end) = self.seq(nodes, other, jumps) {
                    self.graph.link(end, after, "");
                }
            }
            None => self.graph.link(test, after, "false"),
        }
        self.graph.if_reached(after)
    }

    fn switch_statement(&mut self, node: Node, cur: usize, jumps: Jumps) -> Option<usize> {
        let cond = node.child_by_field_name("condition")?;
        let label = format!("switch {}", self.text(cond, 60));
        let test = self.graph.head(cur, cond, "switch", label);
        let after = self.graph.block("goto", "");
        let inner = Jumps {
            brk: Some(after),
            ..jumps
        };
        let (mut fall, mut has_default) = (None, false);
        let cases = node
            .child_by_field_name("body")
            .map(named_children)
            .unwrap_or_default();
        for case in cases.into_iter().filter(|c| c.kind() == "case_statement") {
            let value = case.child_by_field_name("value");
            let arm = self.graph.block("goto", "");
            let edge = match value {
                Some(value) => {
                    self.graph.cover(arm, value);
                    format!("case {}", self.text(value, 30))
                }
                None => {
                    has_default = true;
                    let line = node_lines(case).0;
                    self.graph.blocks[arm].lines = Some([line, line]);
                    "default".to_string()
                }
            };
            self.graph.link(test, arm, &edge);
            if let Some(fall) = fall {
                self.graph.link(fall, arm, "fall through");
            }
            let value_id = value.map(|v| v.id());
            let statements = named_children(case)
                .into_iter()
                .filter(|c| Some(c.id()) != value_id)
                .collect();
            fall = self.seq(statements, arm, inner);
        }
        if let Some(fall) = fall {
            self.graph.link(fall, after, "");
        }
        if !has_default {
            self.graph.link(test, after, "no case");
        }
        self.graph.if_reached(after)
    }

    fn try_statement(&mut self, node: Node, cur: usize, jumps: Jumps) -> Option<usize> {
        let after = self.graph.block("goto", "");
        let start = self.graph.block("goto", "try");
        let line = node_lines(node).0;
        self.graph.blocks[start].lines = Some([line, line]);
        self.graph.link(cur, start, "");
        let body = self.graph.block("goto", "");
        self.graph.link(start, body, "");
        let statements = node
            .child_by_field_name("body")
            .map(body_of)
            .unwrap_or_default();
        if let Some(end) = self.seq(statements, body, jumps) {
            self.graph.link(end, after, "");
        }
        for clause in named_children(node)
            .into_iter()
            .filter(|c| c.kind() == "catch_clause")
        {
            let label = match clause.child_by_field_name("parameters") {
                Some(params) => format!("catch {}", self.text(params, 60)),
                None => "catch".to_string(),
            };
            let caught = self.graph.block("goto", &label);
            let line = node_lines(clause).0;
            self.graph.blocks[caught].lines = Some([line, line]);
            self.graph.link(start, caught, "exception");
            let statements = clause
                .child_by_field_name("body")
                .map(body_of)
                .unwrap_or_default();
            if let Some(end) = self.seq(statements, caught, jumps) {
                self.graph.link(end, after, "");
            }
        }
        self.graph.if_reached(after)
    }
}

/// A compound statement's statements, or the one statement.
fn body_of(node: Node) -> Vec<Node> {
    if node.kind() == "compound_statement" {
        named_children(node)
    } else {
        vec![node]
    }
}
