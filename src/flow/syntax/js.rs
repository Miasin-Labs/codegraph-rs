//! The JavaScript and TypeScript syntax graph: statements, `if`, `for`, `for … in`/`of` (and
//! `for await`), `while`, `do … while` (the body runs before the test), `switch` with fall
//! through, labelled statements, `try`/`catch`/`finally`, `return`, `throw`, `break`/`continue`
//! through `finally`, and calls that never return. Nested functions, arrow functions and classes
//! are not walked: they have graphs of their own. Optional chaining does not branch.

use tree_sitter::{Language, Node, Parser};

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
const NEVER_RETURN: &[&str] = &["process.exit", "process.abort"];

/// Functions: each has a graph of its own.
const FUNCTIONS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "generator_function",
    "arrow_function",
    "method_definition",
];

/// Classes: their methods have graphs of their own.
const CLASSES: &[&str] = &["class_declaration", "abstract_class_declaration", "class"];

/// Objects and namespaces: with classes, what names the functions inside them.
const OWNERS: &[&str] = &["object", "internal_module", "module"];

/// What may raise: calls, `new`, property and element access, `await`, `yield` (a generator's
/// `throw`), `throw`.
const RAISES: &[&str] = &[
    "call_expression",
    "new_expression",
    "member_expression",
    "subscript_expression",
    "await_expression",
    "yield_expression",
    "throw_statement",
];

/// Loops: a label in front of one names the loop.
const LOOPS: &[&str] = &[
    "for_statement",
    "for_in_statement",
    "while_statement",
    "do_statement",
];

pub(super) fn graph_js(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    graph(
        tree_sitter_javascript::LANGUAGE.into(),
        source,
        relative,
        selector,
    )
}

pub(super) fn graph_ts(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    graph(
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        source,
        relative,
        selector,
    )
}

pub(super) fn graph_tsx(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    graph(
        tree_sitter_typescript::LANGUAGE_TSX.into(),
        source,
        relative,
        selector,
    )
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
    match target.child_by_field_name("body") {
        // An arrow function's expression body is what it returns.
        Some(body) if body.kind() != "statement_block" => {
            walker.graph.cover(entry, body);
            let label = format!("return {}", text(source, body, 60));
            walker.graph.set(entry, "return", label);
            walker.graph.link(entry, EXIT, "return");
        }
        body => {
            let statements = body.map(named_children).unwrap_or_default();
            if let Some(end) = walker.seq(statements, entry) {
                walker.graph.link(end, EXIT, "fall off");
                let block = &walker.graph.blocks[end];
                if block.kind == "goto" && block.label.is_empty() {
                    walker
                        .graph
                        .set(end, "return", "return (falls off the end)".into());
                }
            }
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

/// Every function with a body in source order, with its names: `m`, `C.m`, `outer.C.m`. A
/// function expression or arrow function is named by what it is bound to (`const f = () => ..`,
/// `obj.f = function ..`, `{ f: .. }`, a class field), an object literal's methods by the
/// variable holding the object (`obj.method`); an unnamed one is `<anonymous>`.
fn functions<'t>(root: Node<'t>, source: &[u8]) -> Vec<Named<'t>> {
    let mut functions = Vec::new();
    // The owners around the current node: the owner's id and its name's segments.
    let mut owners: Vec<(usize, Vec<String>)> = Vec::new();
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
        let kind = node.kind();
        let own_name = || {
            node.child_by_field_name("name")
                .map(|n| text(source, n, 200))
        };
        if FUNCTIONS.contains(&kind) {
            if node.child_by_field_name("body").is_none() {
                return;
            }
            let name = match kind {
                "function_declaration" | "generator_function_declaration" | "method_definition" => {
                    own_name()
                }
                _ => bound_name(source, parent).or_else(own_name),
            };
            let segments = name
                .as_deref()
                .map_or_else(|| vec!["<anonymous>".to_string()], segments);
            let path: Vec<String> = owners
                .iter()
                .flat_map(|(_, owner)| owner.iter().cloned())
                .chain(segments.iter().cloned())
                .collect();
            functions.push((node, dotted_forms(&path)));
            if name.is_some() {
                owners.push((node.id(), segments));
            }
        } else if (CLASSES.contains(&kind) || OWNERS.contains(&kind))
            && let Some(name) = own_name().or_else(|| bound_name(source, parent))
        {
            owners.push((node.id(), segments(&name)));
        }
    });
    functions
}

/// The name a function expression, class expression or object is bound to by `parent`.
fn bound_name(source: &[u8], parent: Option<Node>) -> Option<String> {
    let parent = parent?;
    let field = match parent.kind() {
        "variable_declarator" => "name",
        "assignment_expression" => "left",
        "pair" => "key",
        "field_definition" => "property",
        "public_field_definition" => "name",
        _ => return None,
    };
    Some(text(source, parent.child_by_field_name(field)?, 200))
}

/// `Foo.prototype.bar` -> `Foo`, `bar`; `this.x` -> `x`; `"key"` -> `key`.
fn segments(name: &str) -> Vec<String> {
    name.trim_matches(|c| matches!(c, '"' | '\'' | '`'))
        .split('.')
        .filter(|s| !matches!(*s, "prototype" | "this" | ""))
        .map(str::to_string)
        .collect()
}

/// A statement's statements: a block's, or the one statement.
fn body_of(node: Option<Node>) -> Vec<Node> {
    match node {
        Some(node) if node.kind() == "statement_block" => named_children(node),
        Some(node) => vec![node],
        None => Vec::new(),
    }
}

/// What a loop header covers and how it leaves.
struct LoopHead {
    label: String,
    lines: (u32, u32),
    /// The loop can end by its test (`done`): not `for (;;)` or `while (true)`.
    done: bool,
    raises: bool,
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
        self.seq(body_of(clause.child_by_field_name("body")), cur)
    }
}

impl<'t> Walker<'_, 't> {
    fn text(&self, node: Node, limit: usize) -> String {
        text(self.source, node, limit)
    }

    /// A condition without its parentheses.
    fn condition(&self, node: Node, limit: usize) -> String {
        let inner = if node.kind() == "parenthesized_expression" {
            node.named_child(0).unwrap_or(node)
        } else {
            node
        };
        self.text(inner, limit)
    }

    /// Whether `node` may raise, outside the code nested in it that has a graph of its own.
    fn may_raise(&self, node: Node) -> bool {
        let mut stack = vec![node];
        let mut cursor = node.walk();
        while let Some(n) = stack.pop() {
            let kind = n.kind();
            if n.id() != node.id() && (FUNCTIONS.contains(&kind) || CLASSES.contains(&kind)) {
                continue;
            }
            if RAISES.contains(&kind) {
                return true;
            }
            stack.extend(n.named_children(&mut cursor));
        }
        false
    }

    /// The call of an expression statement that never returns (`process.exit(1)`): its callee.
    fn never_returns(&self, node: Node) -> Option<String> {
        let call = node
            .named_child(0)
            .filter(|c| c.kind() == "call_expression")?;
        let callee = self.text(call.child_by_field_name("function")?, 60);
        NEVER_RETURN.contains(&callee.as_str()).then_some(callee)
    }

    /// Statements in order. Code after a statement no path leaves starts an `unreachable` block.
    fn seq(&mut self, statements: Vec<Node<'t>>, cur: usize) -> Option<usize> {
        let mut cur = Some(cur);
        for node in statements {
            if matches!(node.kind(), "comment" | "empty_statement") {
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
        crate::ensure_sufficient_stack(|| self.stmt_inner(node, cur, Vec::new()))
    }

    /// One statement; `labels` name it when it is a loop.
    fn stmt_inner(&mut self, node: Node<'t>, cur: usize, labels: Vec<String>) -> Option<usize> {
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "statement_block" => self.seq(named_children(node), cur),
            "if_statement" => self.if_statement(node, cur),
            "for_statement" => self.for_statement(node, cur, labels),
            "for_in_statement" => {
                let (left, right) = (field("left")?, field("right")?);
                let operator = field("operator").map_or("of".to_string(), |o| self.text(o, 4));
                let mut cursor = node.walk();
                let awaits = node.children(&mut cursor).any(|c| c.kind() == "await");
                let label = format!(
                    "for {}{} {operator} {}",
                    if awaits { "await " } else { "" },
                    self.text(left, 30),
                    self.text(right, 60)
                );
                let head = LoopHead {
                    label,
                    lines: node_lines(right),
                    done: true,
                    // `for … of` runs the iterator's code on each step.
                    raises: operator == "of" || self.may_raise(right),
                };
                self.walk_loop(cur, head, None, field("body"), labels)
            }
            "while_statement" => {
                let cond = field("condition")?;
                let tested = self.condition(cond, 60);
                let head = LoopHead {
                    done: !matches!(tested.as_str(), "true" | "1"),
                    label: format!("while {tested}"),
                    lines: node_lines(cond),
                    raises: self.may_raise(cond),
                };
                self.walk_loop(cur, head, None, field("body"), labels)
            }
            "do_statement" => self.do_statement(node, cur, labels),
            "switch_statement" => self.switch_statement(node, cur),
            "labeled_statement" => self.labeled(node, cur, labels),
            "try_statement" => self.try_statement(node, cur),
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
            "throw_statement" => {
                self.graph.cover(cur, node);
                // The statement without its `;`.
                let end = node
                    .named_child(0)
                    .map_or(node.end_byte(), |value| value.end_byte());
                let label = text_of(&self.source[node.start_byte()..end], 60);
                self.graph.set(cur, "raise", label);
                self.jump(cur, Jump::Raise, "throw");
                None
            }
            kind @ ("break_statement" | "continue_statement") => {
                self.graph.cover(cur, node);
                let label = field("label").map(|l| self.text(l, 60));
                let word = if kind == "break_statement" {
                    "break"
                } else {
                    "continue"
                };
                self.graph.blocks[cur].label = match &label {
                    Some(name) => format!("{word} {name}"),
                    None => word.to_string(),
                };
                let jump = if kind == "break_statement" {
                    Jump::Break(label)
                } else {
                    Jump::Continue(label)
                };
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
            "with_statement" => {
                let object = field("object")?;
                let raises = self.may_raise(object);
                let at = self.plain(object, cur, raises);
                self.stmt(field("body")?, at)
            }
            // Functions and classes have graphs of their own; types are not code.
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "function_signature"
            | "ambient_declaration" => Some(cur),
            _ => {
                let raises = self.may_raise(node);
                Some(self.plain(node, cur, raises))
            }
        }
    }

    fn if_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let cond = node.child_by_field_name("condition")?;
        let label = format!("if {}", self.condition(cond, 60));
        let test = self.graph.head(cur, cond, "switch", label);
        let after = self.graph.block("goto", "");
        let then = self.graph.block("goto", "");
        self.graph.link(test, then, "true");
        if let Some(consequence) = node.child_by_field_name("consequence")
            && let Some(end) = self.stmt(consequence, then)
        {
            self.graph.link(end, after, "");
        }
        let other = self.graph.block("goto", "");
        self.graph.link(test, other, "false");
        let raises = self.may_raise(cond);
        self.may_raise_at(test, raises);
        let alternative = node.child_by_field_name("alternative").and_then(|clause| {
            named_children(clause)
                .into_iter()
                .find(|c| c.kind() != "comment")
        });
        let end = match alternative {
            Some(alternative) => self.stmt(alternative, other),
            None => Some(other),
        };
        if let Some(end) = end {
            self.graph.link(end, after, "");
        }
        self.graph.if_reached(after)
    }

    /// `for (init; test; update)`: the initializer runs before the header, the update after the
    /// body (where `continue` goes).
    fn for_statement(&mut self, node: Node<'t>, cur: usize, labels: Vec<String>) -> Option<usize> {
        let field = |name: &str| {
            node.child_by_field_name(name)
                .filter(|n| n.is_named() && n.kind() != "empty_statement")
        };
        let mut cur = cur;
        if let Some(init) = field("initializer") {
            let raises = self.may_raise(init);
            cur = self.plain(init, cur, raises);
        }
        let cond = field("condition");
        let line = node_lines(node).0;
        let head = match cond {
            Some(cond) => LoopHead {
                label: format!("for {}", self.text(cond, 60)),
                lines: node_lines(cond),
                done: true,
                raises: self.may_raise(cond),
            },
            None => LoopHead {
                label: "for (;;)".to_string(),
                lines: (line, line),
                done: false,
                raises: false,
            },
        };
        self.walk_loop(cur, head, field("increment"), field("body"), labels)
    }

    /// A loop: a header branching into the body (`loop`) and past it (`done`); `continue` goes
    /// to the update when there is one, else to the header.
    fn walk_loop(
        &mut self,
        cur: usize,
        head: LoopHead,
        update: Option<Node<'t>>,
        body: Option<Node<'t>>,
        labels: Vec<String>,
    ) -> Option<usize> {
        let header = self.graph.block("switch", &head.label);
        self.graph.cover_lines(header, head.lines.0, head.lines.1);
        self.graph.link(cur, header, "");
        let after = self.graph.block("goto", "");
        let inner = self.graph.block("goto", "");
        self.graph.link(header, inner, "loop");
        if head.done {
            self.graph.link(header, after, "done");
        }
        self.may_raise_at(header, head.raises);
        let cont = match update {
            Some(update) => {
                let block = self.graph.block("goto", "");
                self.graph.cover(block, update);
                let raises = self.may_raise(update);
                self.may_raise_at(block, raises);
                self.graph.link(block, header, "");
                block
            }
            None => header,
        };
        self.frames.push(Frame::Loop {
            labels,
            brk: after,
            cont,
        });
        let end = match body {
            Some(body) => self.stmt(body, inner),
            None => Some(inner),
        };
        self.frames.pop();
        if let Some(end) = end {
            self.graph.link(end, cont, "next");
        }
        self.graph.if_reached(after)
    }

    /// `do … while`: the body first, then the test, which loops back to the body.
    fn do_statement(&mut self, node: Node<'t>, cur: usize, labels: Vec<String>) -> Option<usize> {
        let cond = node.child_by_field_name("condition")?;
        let start = self.graph.block("goto", "");
        self.graph.link(cur, start, "");
        let tested = self.condition(cond, 60);
        let test = self.graph.block("switch", &format!("do … while {tested}"));
        self.graph.cover(test, cond);
        let after = self.graph.block("goto", "");
        self.frames.push(Frame::Loop {
            labels,
            brk: after,
            cont: test,
        });
        let end = match node.child_by_field_name("body") {
            Some(body) => self.stmt(body, start),
            None => Some(start),
        };
        self.frames.pop();
        if let Some(end) = end {
            self.graph.link(end, test, "");
        }
        self.graph.link(test, start, "loop");
        if !matches!(tested.as_str(), "true" | "1") {
            self.graph.link(test, after, "done");
        }
        let raises = self.may_raise(cond);
        self.may_raise_at(test, raises);
        self.graph.if_reached(after)
    }

    /// `switch`: a `case` edge per clause, falling through to the next; `break` leaves the
    /// switch, `continue` goes to the loop around it.
    fn switch_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let value = node.child_by_field_name("value")?;
        let label = format!("switch {}", self.condition(value, 60));
        let test = self.graph.head(cur, value, "switch", label);
        let after = self.graph.block("goto", "");
        let (mut fall, mut has_default) = (None, false);
        let cases = node
            .child_by_field_name("body")
            .map(named_children)
            .unwrap_or_default();
        let raises = self.may_raise(value);
        let cases: Vec<Node> = cases
            .into_iter()
            .filter(|c| matches!(c.kind(), "switch_case" | "switch_default"))
            .collect();
        // Edges to every case first, then an exception from the tested value.
        let arms: Vec<usize> = cases.iter().map(|_| self.graph.block("goto", "")).collect();
        for (&case, &arm) in cases.iter().zip(&arms) {
            let edge = match case.child_by_field_name("value") {
                Some(value) => {
                    self.graph.cover(arm, value);
                    format!("case {}", self.text(value, 30))
                }
                None => {
                    has_default = true;
                    let line = node_lines(case).0;
                    self.graph.cover_lines(arm, line, line);
                    "default".to_string()
                }
            };
            self.graph.link(test, arm, &edge);
        }
        if !has_default {
            self.graph.link(test, after, "no case");
        }
        self.may_raise_at(test, raises);
        self.frames.push(Frame::Switch { brk: after });
        for (case, arm) in cases.into_iter().zip(arms) {
            if let Some(fall) = fall {
                self.graph.link(fall, arm, "fall through");
            }
            let mut cursor = case.walk();
            let statements = case.children_by_field_name("body", &mut cursor).collect();
            fall = self.seq(statements, arm);
        }
        self.frames.pop();
        if let Some(fall) = fall {
            self.graph.link(fall, after, "");
        }
        self.graph.if_reached(after)
    }

    /// `name: stmt`: a loop takes the label (`continue name` goes on with it); any other
    /// statement is left by `break name`.
    fn labeled(&mut self, node: Node<'t>, cur: usize, mut labels: Vec<String>) -> Option<usize> {
        if let Some(label) = node.child_by_field_name("label") {
            labels.push(self.text(label, 60));
        }
        let body = node.child_by_field_name("body")?;
        if body.kind() == "labeled_statement" || LOOPS.contains(&body.kind()) {
            return crate::ensure_sufficient_stack(|| self.stmt_inner(body, cur, labels));
        }
        let after = self.graph.block("goto", "");
        self.frames.push(Frame::Labeled { labels, brk: after });
        let end = self.stmt(body, cur);
        self.frames.pop();
        if let Some(end) = end {
            self.graph.link(end, after, "");
        }
        self.graph.if_reached(after)
    }

    /// `try`: every statement of the body that may raise has an `exception` edge to the `catch`
    /// block; `finally` runs on every way out.
    fn try_statement(&mut self, node: Node<'t>, cur: usize) -> Option<usize> {
        let handler = node.child_by_field_name("handler");
        let finally = node.child_by_field_name("finalizer");
        if let Some(clause) = finally {
            self.frames.push(Frame::Cleanup {
                code: Cleanup::Finally(clause),
                copies: Vec::new(),
            });
        }
        let catch = handler.map(|clause| {
            let label = match clause.child_by_field_name("parameter") {
                Some(parameter) => format!("catch ({})", self.text(parameter, 60)),
                None => "catch".to_string(),
            };
            let block = self.graph.block("goto", &label);
            let line = node_lines(clause).0;
            self.graph.cover_lines(block, line, line);
            block
        });
        let start = self.graph.block("goto", "try");
        let line = node_lines(node).0;
        self.graph.cover_lines(start, line, line);
        self.graph.link(cur, start, "");
        let body = self.graph.block("goto", "");
        self.graph.link(start, body, "");
        if let Some(dispatch) = catch {
            self.frames.push(Frame::Handler { dispatch });
        }
        let end = self.seq(body_of(node.child_by_field_name("body")), body);
        if catch.is_some() {
            self.frames.pop();
        }
        let mut ends: Vec<usize> = end.into_iter().collect();
        if let (Some(clause), Some(catch)) = (handler, catch) {
            let body = self.graph.block("goto", "");
            self.graph.link(catch, body, "");
            ends.extend(self.seq(body_of(clause.child_by_field_name("body")), body));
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
}
