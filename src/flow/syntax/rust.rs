//! The Rust syntax graph: statements, `if`/`match`/loops, `?` and diverging macros as exits,
//! `let .. else`, labelled `break`/`continue`. Closures, async blocks and nested items are not
//! walked: they have graphs of their own.

use tree_sitter::{Node, Parser};

use super::{EXIT, Event, Graph, Walked, innermost, named_children, node_lines, preorder, text};
use crate::flow::{FlowError, Selector};

/// Macros that never return.
const DIVERGING_MACROS: &[&str] = &["panic", "unreachable", "todo", "unimplemented", "bail"];

/// Code that does not run where it is written.
const OWN_GRAPH: &[&str] = &[
    "closure_expression",
    "async_block",
    "function_item",
    "impl_item",
    "trait_item",
    "mod_item",
];

/// Expressions with control flow of their own.
const CONTROL: &[&str] = &[
    "if_expression",
    "match_expression",
    "loop_expression",
    "while_expression",
    "for_expression",
    "block",
    "return_expression",
    "break_expression",
    "continue_expression",
];

/// `x = match ..`, `(if ..)`: the control expression inside decides the paths.
const CONTROL_WRAPPERS: &[&str] = &[
    "assignment_expression",
    "compound_assignment_expr",
    "parenthesized_expression",
];

pub(super) fn graph(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .map_err(|error| FlowError::NotFound(format!("tree-sitter-rust: {error}")))?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| FlowError::NotFound(format!("{relative}: does not parse")))?;
    let (target, forms) = select(functions(tree.root_node(), source), relative, selector)?;
    let mut walker = Walker {
        source,
        graph: Graph::new(),
        loops: Vec::new(),
    };
    let entry = walker.graph.block("goto", "");
    let body = target.child_by_field_name("body");
    if let Some(end) = walker.body(body, entry) {
        walker.graph.link(end, EXIT, "fall off");
        // The body's last statement, when it is a value, is what the function returns.
        let tail = body.and_then(|body| {
            named_children(body)
                .into_iter()
                .rfind(|n| !matches!(n.kind(), "line_comment" | "block_comment"))
        });
        if let Some(tail) = tail
            && walker.graph.blocks[end].kind == "goto"
            && !matches!(tail.kind(), "expression_statement" | "let_declaration")
        {
            let label = format!("return {}", text(source, tail, 60));
            walker.graph.set(end, "return", label);
        }
    }
    Ok(Walked {
        function: forms[forms.len() - 1].clone(),
        line: node_lines(target).0,
        entry,
        blocks: walker.graph.blocks,
    })
}

/// The function `selector` picks: the innermost around a line, or the one a name matches.
fn select<'t>(
    functions: Vec<(Node<'t>, Vec<String>)>,
    relative: &str,
    selector: &Selector,
) -> Result<(Node<'t>, Vec<String>), FlowError> {
    let wanted = match selector {
        Selector::Line(line, _) => {
            let node = innermost(functions.iter().map(|f| f.0), *line).ok_or_else(|| {
                FlowError::NotFound(format!("no function around {relative}:{line}"))
            })?;
            return Ok(functions
                .into_iter()
                .find(|f| f.0.id() == node.id())
                .expect("the innermost function is one of them"));
        }
        Selector::Name(wanted) => wanted,
    };
    let mut found = matching(functions, wanted);
    match found.len() {
        0 => Err(FlowError::NotFound(format!(
            "no function {wanted} in {relative}"
        ))),
        1 => Ok(found.remove(0)),
        _ => Err(FlowError::Ambiguous(
            found
                .iter()
                .map(|(node, forms)| {
                    format!("{} (line {})", forms[forms.len() - 1], node_lines(*node).0)
                })
                .collect(),
        )),
    }
}

/// Every function with a body, in source order, with the names it answers to: `name`, then
/// `Type::name`, `Trait::name` and `module::name` for each owner, innermost first.
fn functions<'t>(root: Node<'t>, source: &[u8]) -> Vec<(Node<'t>, Vec<String>)> {
    let mut functions = Vec::new();
    // The owners around the current node: the owner node's id and the prefixes it gives.
    let mut owners: Vec<(usize, Vec<String>)> = Vec::new();
    preorder(root, |node, event| {
        if event == Event::Leave {
            if owners.last().is_some_and(|(id, _)| *id == node.id()) {
                owners.pop();
            }
            return;
        }
        match node.kind() {
            "function_item" if node.child_by_field_name("body").is_some() => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(source, n, 200))
                    .unwrap_or_default();
                let mut forms = vec![name.clone()];
                for (_, prefixes) in owners.iter().rev() {
                    forms.extend(prefixes.iter().map(|p| format!("{p}::{name}")));
                }
                functions.push((node, forms));
            }
            "impl_item" => {
                let prefixes = ["type", "trait"]
                    .into_iter()
                    .filter_map(|field| node.child_by_field_name(field))
                    .map(|ty| short_type(source, ty))
                    .filter(|ty| !ty.is_empty())
                    .collect();
                owners.push((node.id(), prefixes));
            }
            "trait_item" | "mod_item" => {
                let prefixes = node
                    .child_by_field_name("name")
                    .map(|n| text(source, n, 200))
                    .into_iter()
                    .collect();
                owners.push((node.id(), prefixes));
            }
            _ => {}
        }
    });
    functions
}

/// `Runner<T>` / `crate::a::Runner` -> `Runner`.
fn short_type(source: &[u8], node: Node) -> String {
    let text = text(source, node, 400);
    let last = text.rsplit("::").next().unwrap_or_default();
    last.split(|c: char| c == '<' || c.is_whitespace())
        .next()
        .unwrap_or_default()
        .to_string()
}

/// The functions `query` names: one of their forms exactly, or a form's trailing `Owner::name`
/// when a longer path is given.
fn matching<'t>(
    functions: Vec<(Node<'t>, Vec<String>)>,
    query: &str,
) -> Vec<(Node<'t>, Vec<String>)> {
    let tail: Vec<&str> = query.split("::").collect();
    let short = (tail.len() > 2).then(|| tail[tail.len() - 2..].join("::"));
    functions
        .into_iter()
        .filter(|(_, forms)| {
            forms
                .iter()
                .any(|form| form == query || short.as_ref() == Some(form))
        })
        .collect()
}

/// A loop `break` and `continue` can reach.
struct Loop {
    label: Option<String>,
    after: usize,
    header: usize,
}

struct Walker<'s> {
    source: &'s [u8],
    graph: Graph,
    /// The loops around the current statement, innermost last.
    loops: Vec<Loop>,
}

impl Walker<'_> {
    fn text(&self, node: Node, limit: usize) -> String {
        text(self.source, node, limit)
    }

    /// The `?` operators and the first diverging macro in an expression, outside closures and
    /// nested items.
    fn early_exits<'t>(&self, node: Node<'t>) -> (usize, Option<Node<'t>>) {
        let (mut tries, mut diverges) = (0, None);
        let mut stack = vec![node];
        let mut cursor = node.walk();
        while let Some(n) = stack.pop() {
            if n.id() != node.id() && OWN_GRAPH.contains(&n.kind()) {
                continue;
            }
            match n.kind() {
                "try_expression" => tries += 1,
                "macro_invocation" if diverges.is_none() && self.diverges(n) => {
                    diverges = Some(n);
                }
                _ => {}
            }
            stack.extend(n.children(&mut cursor));
        }
        (tries, diverges)
    }

    /// A `panic!`-like macro call.
    fn diverges(&self, call: Node) -> bool {
        call.child_by_field_name("macro").is_some_and(|name| {
            let name = self.text(name, 40);
            DIVERGING_MACROS.contains(&name.rsplit("::").next().unwrap_or_default())
        })
    }

    /// A statement or expression with no control flow of its own: its `?` edges and a diverging
    /// macro.
    fn plain(&mut self, node: Node, cur: usize) -> Option<usize> {
        self.graph.cover(cur, node);
        let (tries, diverges) = self.early_exits(node);
        if tries == 1 {
            self.graph.link(cur, EXIT, "? returns the error");
        } else if tries > 1 {
            self.graph
                .link(cur, EXIT, &format!("? returns the error ({tries}×)"));
        }
        let Some(diverges) = diverges else {
            return Some(cur);
        };
        let name = diverges
            .child_by_field_name("macro")
            .map(|m| self.text(m, 30))
            .unwrap_or_default();
        self.graph.set(cur, "raise", format!("{name}!"));
        self.graph.link(cur, EXIT, "panics");
        None
    }

    /// A block's statements, or one expression. `None`: no path leaves it.
    fn body(&mut self, node: Option<Node>, cur: usize) -> Option<usize> {
        let Some(node) = node else {
            return Some(cur);
        };
        if node.kind() != "block" {
            return self.expr(node, cur);
        }
        let mut cur = Some(cur);
        for child in named_children(node) {
            if matches!(child.kind(), "line_comment" | "block_comment" | "label") {
                continue;
            }
            let at = match cur {
                Some(at) => at,
                None => self.graph.block("goto", "unreachable"),
            };
            cur = self.stmt(child, at);
        }
        cur
    }

    fn stmt(&mut self, node: Node, cur: usize) -> Option<usize> {
        crate::ensure_sufficient_stack(|| self.stmt_inner(node, cur))
    }

    fn stmt_inner(&mut self, node: Node, cur: usize) -> Option<usize> {
        let kind = node.kind();
        if kind == "expression_statement" {
            return match node.named_child(0) {
                Some(inner) => self.expr(inner, cur),
                None => Some(cur),
            };
        }
        if kind == "let_declaration" {
            return self.let_declaration(node, cur);
        }
        if OWN_GRAPH.contains(&kind) || kind.ends_with("_item") {
            return Some(cur);
        }
        self.expr(node, cur)
    }

    fn let_declaration(&mut self, node: Node, cur: usize) -> Option<usize> {
        let cur = match node.child_by_field_name("value") {
            Some(value) if CONTROL.contains(&value.kind()) => {
                let cur = self.expr(value, cur)?;
                self.graph.cover(cur, node);
                cur
            }
            _ => self.plain(node, cur)?,
        };
        // let-else: the else block diverges.
        let Some(alternative) = node.child_by_field_name("alternative") else {
            return Some(cur);
        };
        let pattern = node
            .child_by_field_name("pattern")
            .map(|p| self.text(p, 60))
            .unwrap_or_default();
        let test = self
            .graph
            .head(cur, node, "switch", format!("let {pattern} else"));
        let after = self.graph.block("goto", "");
        let other = self.graph.block("goto", "");
        self.graph.link(test, after, "matches");
        self.graph.link(test, other, "else");
        self.body(Some(alternative), other);
        Some(after)
    }

    /// A loop: a header branching into the body (`loop`) and past it (`done`, except `loop {}`).
    fn walk_loop(
        &mut self,
        node: Node,
        cur: usize,
        label: String,
        at: Node,
        inner_body: Option<Node>,
    ) -> Option<usize> {
        let header = self.graph.block("switch", &label);
        self.graph.cover(header, at);
        self.graph.link(cur, header, "");
        let after = self.graph.block("goto", "");
        let inner = self.graph.block("goto", "");
        self.graph.link(header, inner, "loop");
        if node.kind() != "loop_expression" {
            self.graph.link(header, after, "done");
        }
        let name = self.label_of(node);
        self.loops.push(Loop {
            label: name,
            after,
            header,
        });
        let end = self.body(inner_body, inner);
        self.loops.pop();
        if let Some(end) = end {
            self.graph.link(end, header, "next");
        }
        self.graph.if_reached(after)
    }

    /// The `'label` of a loop, `break` or `continue`.
    fn label_of(&self, node: Node) -> Option<String> {
        let mut cursor = node.walk();
        node.children(&mut cursor)
            .find(|c| c.kind() == "label")
            .map(|label| self.text(label, 60))
    }

    fn expr(&mut self, node: Node, cur: usize) -> Option<usize> {
        crate::ensure_sufficient_stack(|| self.expr_inner(node, cur))
    }

    fn expr_inner(&mut self, node: Node, cur: usize) -> Option<usize> {
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "block" => self.body(Some(node), cur),
            "if_expression" => self.if_expression(node, cur),
            "match_expression" => self.match_expression(node, cur),
            "loop_expression" => self.walk_loop(node, cur, "loop".into(), node, field("body")),
            "while_expression" => {
                let cond = field("condition")?;
                let label = format!("while {}", self.text(cond, 60));
                self.walk_loop(node, cur, label, cond, field("body"))
            }
            "for_expression" => {
                let value = field("value")?;
                let pattern = field("pattern").map(|p| self.text(p, 30));
                let label = format!(
                    "for {} in {}",
                    pattern.unwrap_or_default(),
                    self.text(value, 60)
                );
                self.walk_loop(node, cur, label, value, field("body"))
            }
            "return_expression" => {
                let cur = self.plain(node, cur)?;
                let label = match node.named_child(0) {
                    Some(value) => format!("return {}", self.text(value, 60)),
                    None => "return".to_string(),
                };
                self.graph.set(cur, "return", label);
                self.graph.link(cur, EXIT, "return");
                None
            }
            kind @ ("break_expression" | "continue_expression") => {
                self.graph.cover(cur, node);
                let word = if kind == "break_expression" {
                    "break"
                } else {
                    "continue"
                };
                let label = self.label_of(node);
                let target = match &label {
                    None => self.loops.last(),
                    Some(name) => self
                        .loops
                        .iter()
                        .rev()
                        .find(|l| l.label.as_deref() == Some(name)),
                }
                .map(|l| if word == "break" { l.after } else { l.header });
                self.graph.blocks[cur].label = match &label {
                    Some(name) => format!("{word} {name}"),
                    None => word.to_string(),
                };
                if let Some(target) = target {
                    self.graph.link(cur, target, word);
                }
                None
            }
            kind if CONTROL_WRAPPERS.contains(&kind) => {
                match named_children(node)
                    .into_iter()
                    .find(|c| CONTROL.contains(&c.kind()))
                {
                    Some(inner) => self.expr(inner, cur),
                    None => self.plain(node, cur),
                }
            }
            _ => self.plain(node, cur),
        }
    }

    fn if_expression(&mut self, node: Node, cur: usize) -> Option<usize> {
        let cond = node.child_by_field_name("condition")?;
        let cur = if self.early_exits(cond).0 > 0 {
            self.plain(cond, cur)?
        } else {
            cur
        };
        let label = format!("if {}", self.text(cond, 60));
        let test = self.graph.head(cur, cond, "switch", label);
        let after = self.graph.block("goto", "");
        let then = self.graph.block("goto", "");
        self.graph.link(test, then, "true");
        if let Some(end) = self.body(node.child_by_field_name("consequence"), then) {
            self.graph.link(end, after, "");
        }
        let other = self.graph.block("goto", "");
        self.graph.link(test, other, "false");
        match node.child_by_field_name("alternative") {
            Some(alternative) => {
                let inner = if alternative.kind() == "else_clause" {
                    named_children(alternative)
                        .into_iter()
                        .find(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
                } else {
                    Some(alternative)
                };
                let end = match inner {
                    Some(inner) => self.expr(inner, other),
                    None => Some(other),
                };
                if let Some(end) = end {
                    self.graph.link(end, after, "");
                }
            }
            None => self.graph.link(other, after, ""),
        }
        self.graph.if_reached(after)
    }

    fn match_expression(&mut self, node: Node, cur: usize) -> Option<usize> {
        let value = node.child_by_field_name("value")?;
        let cur = if self.early_exits(value).0 > 0 {
            self.plain(value, cur)?
        } else {
            cur
        };
        let label = format!("match {}", self.text(value, 60));
        let test = self.graph.head(cur, value, "switch", label);
        let after = self.graph.block("goto", "");
        let arms = node
            .child_by_field_name("body")
            .map(named_children)
            .unwrap_or_default();
        for arm in arms.into_iter().filter(|a| a.kind() == "match_arm") {
            let start = self.graph.block("goto", "");
            let pattern = arm.child_by_field_name("pattern");
            if let Some(pattern) = pattern {
                self.graph.cover(start, pattern);
            }
            let case = pattern.map(|p| self.text(p, 40)).unwrap_or_default();
            self.graph.link(test, start, &format!("case {case}"));
            let end = match arm.child_by_field_name("value") {
                Some(value) => self.expr(value, start),
                None => Some(start),
            };
            if let Some(end) = end {
                self.graph.link(end, after, "");
            }
        }
        self.graph.if_reached(after)
    }
}
