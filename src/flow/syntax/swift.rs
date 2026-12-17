//! The Swift syntax graph: statements, `if`/`guard`/`switch`, loops with labels, `do`/`catch`,
//! `throw`, a `try` that leaves the function or reaches its `catch`, and `fatalError`-like calls
//! as exits. The fallback when swiftc cannot compile the file (an app's `import SwiftUI` on
//! Linux). Closures and nested declarations are not walked: a closure has a graph of its own,
//! picked by a line inside it (`closure@12`), which is where a SwiftUI view's `if`s live.

use tree_sitter::{Node, Parser};

use super::{
    EXIT,
    Event,
    Graph,
    Walked,
    answers_dotted,
    dotted_forms,
    named_children,
    node_lines,
    preorder,
    select,
    simplify,
    text,
};
use crate::flow::{FlowError, Selector};

/// Calls that never return.
const DIVERGING_CALLS: &[&str] = &["fatalError", "preconditionFailure"];

/// Code that does not run where it is written.
const OWN_GRAPH: &[&str] = &[
    "lambda_literal",
    "function_declaration",
    "init_declaration",
    "deinit_declaration",
    "class_declaration",
    "protocol_declaration",
];

/// Statements that are no value: a body ending in anything else returns it implicitly when it
/// is the body's only statement.
const STATEMENTS: &[&str] = &[
    "if_statement",
    "guard_statement",
    "switch_statement",
    "for_statement",
    "while_statement",
    "repeat_while_statement",
    "do_statement",
    "control_transfer_statement",
    "property_declaration",
    "assignment",
    "statement_label",
];

pub(super) fn graph(
    source: &[u8],
    relative: &str,
    selector: &Selector,
) -> Result<Walked, FlowError> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_swift::LANGUAGE.into())
        .map_err(|error| FlowError::NotFound(format!("tree-sitter-swift: {error}")))?;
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
        scopes: Vec::new(),
        catches: Vec::new(),
        label: None,
    };
    let entry = walker.graph.block("goto", "");
    let body = body_of(target);
    if let Some(end) = walker.statements(body, entry) {
        walker.graph.link(end, EXIT, "fall off");
        // A body of one expression returns it.
        let only = body
            .map(named_children)
            .and_then(|statements| match statements[..] {
                [only] => Some(only),
                _ => None,
            });
        if let Some(only) = only
            && walker.graph.blocks[end].kind == "goto"
            && !STATEMENTS.contains(&only.kind())
        {
            let label = format!("return {}", text(source, only, 60));
            walker.graph.set(end, "return", label);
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

/// The statements a function, initializer, computed property or closure runs.
fn body_of(node: Node) -> Option<Node> {
    let holder = match node.kind() {
        "property_declaration" => {
            let computed = node.child_by_field_name("computed_value")?;
            named_children(computed)
                .into_iter()
                .find(|c| c.kind() == "computed_getter")
                .unwrap_or(computed)
        }
        "lambda_literal" => node,
        _ => node.child_by_field_name("body")?,
    };
    named_children(holder)
        .into_iter()
        .find(|c| c.kind() == "statements")
}

/// Every function, initializer, computed property and closure with a body, in source order,
/// with its names: `name`, `Type.name`, `Outer.Type.name`; a closure is `closure@<line>`.
fn functions<'t>(root: Node<'t>, source: &[u8]) -> Vec<(Node<'t>, Vec<String>)> {
    let mut functions = Vec::new();
    // The types around the current node: the type node's id and its name.
    let mut owners: Vec<(usize, String)> = Vec::new();
    preorder(root, |node, event| {
        if event == Event::Leave {
            if owners.last().is_some_and(|(id, _)| *id == node.id()) {
                owners.pop();
            }
            return;
        }
        let name = match node.kind() {
            "function_declaration" if node.child_by_field_name("body").is_some() => node
                .child_by_field_name("name")
                .map(|name| text(source, name, 200)),
            "init_declaration" if node.child_by_field_name("body").is_some() => {
                Some("init".to_string())
            }
            "deinit_declaration" => Some("deinit".to_string()),
            "property_declaration" if node.child_by_field_name("computed_value").is_some() => node
                .child_by_field_name("name")
                .map(|name| text(source, name, 200)),
            "lambda_literal" => Some(format!("closure@{}", node_lines(node).0)),
            "class_declaration" | "protocol_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    owners.push((node.id(), short_type(&text(source, name, 200))));
                }
                None
            }
            _ => None,
        };
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            let mut path: Vec<String> = owners.iter().map(|(_, owner)| owner.clone()).collect();
            path.push(name);
            functions.push((node, dotted_forms(&path)));
        }
    });
    functions
}

/// `Store<T>` / `Outer.Store` -> `Store`.
fn short_type(text: &str) -> String {
    let last = text.rsplit('.').next().unwrap_or_default();
    last.split(|c: char| c == '<' || c.is_whitespace())
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A loop or `switch` that `break` (and, for a loop, `continue`) can reach.
struct Scope {
    label: Option<String>,
    after: usize,
    /// Where `continue` goes; `None` for a `switch`.
    next: Option<usize>,
}

struct Walker<'s> {
    source: &'s [u8],
    graph: Graph,
    /// The loops and switches around the current statement, innermost last.
    scopes: Vec<Scope>,
    /// The `catch` dispatch of each `do` around the current statement, innermost last.
    catches: Vec<usize>,
    /// A `label:` waiting for the loop it names.
    label: Option<String>,
}

impl Walker<'_> {
    fn text(&self, node: Node, limit: usize) -> String {
        text(self.source, node, limit)
    }

    /// The source between `from`'s end-of-keyword and the body's `{` (or `else`): a header's
    /// condition text.
    fn header(&self, node: Node, keyword: &str, until: &[&str]) -> String {
        let mut cursor = node.walk();
        let end = node
            .children(&mut cursor)
            .find(|c| until.contains(&c.kind()))
            .map_or(node.end_byte(), |c| c.start_byte());
        let start = (node.start_byte() + keyword.len()).min(end);
        super::text_of(&self.source[start..end], 60)
    }

    /// Where a thrown error goes from here: the innermost `do`'s `catch`, else out of the
    /// function.
    fn throw_target(&self) -> usize {
        self.catches.last().copied().unwrap_or(EXIT)
    }

    /// The `try`s (not `try?`/`try!`) and the first diverging call in a statement, outside
    /// closures and nested declarations.
    fn early_exits<'t>(&self, node: Node<'t>) -> (usize, Option<Node<'t>>) {
        let (mut tries, mut diverges) = (0, None);
        let mut stack = vec![node];
        let mut cursor = node.walk();
        while let Some(n) = stack.pop() {
            if n.id() != node.id() && OWN_GRAPH.contains(&n.kind()) {
                continue;
            }
            match n.kind() {
                "try_operator" if self.text(n, 4) == "try" => tries += 1,
                "call_expression" if diverges.is_none() && self.diverges(n) => diverges = Some(n),
                _ => {}
            }
            stack.extend(n.children(&mut cursor));
        }
        (tries, diverges)
    }

    fn diverges(&self, call: Node) -> bool {
        call.named_child(0)
            .filter(|callee| callee.kind() == "simple_identifier")
            .is_some_and(|callee| DIVERGING_CALLS.contains(&self.text(callee, 40).as_str()))
    }

    /// A statement with no control flow of its own: its `try` edge and a diverging call.
    fn plain(&mut self, node: Node, cur: usize) -> Option<usize> {
        self.graph.cover(cur, node);
        let (tries, diverges) = self.early_exits(node);
        if tries > 0 {
            let label = if self.catches.is_empty() {
                "throws"
            } else {
                "catch"
            };
            let target = self.throw_target();
            self.graph.link(cur, target, label);
        }
        let Some(diverges) = diverges else {
            return Some(cur);
        };
        let name = diverges
            .named_child(0)
            .map(|callee| self.text(callee, 30))
            .unwrap_or_default();
        self.graph
            .set(cur, "raise", format!("{name} never returns"));
        self.graph.link(cur, EXIT, "never returns");
        None
    }

    /// A `statements` node's statements, or none. `None`: no path leaves them.
    fn statements(&mut self, node: Option<Node>, cur: usize) -> Option<usize> {
        let Some(node) = node else {
            return Some(cur);
        };
        let mut cur = Some(cur);
        for child in named_children(node) {
            if matches!(child.kind(), "comment" | "multiline_comment") {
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

    /// The `statements` child of `node` (a block's body), if any.
    fn block_of<'t>(node: Node<'t>) -> Option<Node<'t>> {
        named_children(node)
            .into_iter()
            .find(|c| c.kind() == "statements")
    }

    fn stmt(&mut self, node: Node, cur: usize) -> Option<usize> {
        crate::ensure_sufficient_stack(|| self.stmt_inner(node, cur))
    }

    fn stmt_inner(&mut self, node: Node, cur: usize) -> Option<usize> {
        let kind = node.kind();
        if kind == "statement_label" {
            self.label = Some(self.text(node, 60).trim_end_matches(':').to_string());
            return Some(cur);
        }
        let label = self.label.take();
        match kind {
            "if_statement" => self.if_statement(node, cur),
            "guard_statement" => self.guard(node, cur),
            "switch_statement" => self.switch(node, cur, label),
            "for_statement" => {
                let header = self.header(node, "for", &["{", "statements"]);
                self.walk_loop(node, cur, format!("for {header}"), label)
            }
            "while_statement" => {
                let header = self.header(node, "while", &["{", "statements"]);
                self.walk_loop(node, cur, format!("while {header}"), label)
            }
            "repeat_while_statement" => self.repeat_while(node, cur, label),
            "do_statement" => self.do_catch(node, cur),
            "control_transfer_statement" => self.transfer(node, cur),
            _ if OWN_GRAPH.contains(&kind) && kind != "lambda_literal" => Some(cur),
            _ => self.plain(node, cur),
        }
    }

    fn if_statement(&mut self, node: Node, cur: usize) -> Option<usize> {
        let condition = self.header(node, "if", &["{", "statements"]);
        let cur = self.plain_conditions(node, cur)?;
        let test = self
            .graph
            .head(cur, node, "switch", format!("if {condition}"));
        self.graph.blocks[test].lines = Some([node_lines(node).0; 2]);
        let after = self.graph.block("goto", "");
        let (mut then, mut otherwise, mut seen_else) = (None, None, false);
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "else" => seen_else = true,
                "statements" if !seen_else => then = Some(child),
                "statements" | "if_statement" if seen_else => otherwise = Some(child),
                _ => {}
            }
        }
        let start = self.graph.block("goto", "");
        self.graph.link(test, start, "true");
        if let Some(end) = self.statements(then, start) {
            self.graph.link(end, after, "");
        }
        let other = self.graph.block("goto", "");
        self.graph.link(test, other, "false");
        let end = match otherwise {
            Some(alternative) if alternative.kind() == "if_statement" => {
                self.stmt(alternative, other)
            }
            alternative => self.statements(alternative, other),
        };
        if let Some(end) = end {
            self.graph.link(end, after, "");
        }
        self.graph.if_reached(after)
    }

    /// A condition list's `try` edges, before its branch.
    fn plain_conditions(&mut self, node: Node, cur: usize) -> Option<usize> {
        let mut cursor = node.walk();
        let conditions: Vec<Node> = node
            .children_by_field_name("condition", &mut cursor)
            .collect();
        if conditions.iter().any(|c| self.early_exits(*c).0 > 0) {
            for condition in conditions {
                self.plain(condition, cur)?;
            }
        }
        Some(cur)
    }

    fn guard(&mut self, node: Node, cur: usize) -> Option<usize> {
        let condition = self.header(node, "guard", &["else"]);
        let cur = self.plain_conditions(node, cur)?;
        let test = self
            .graph
            .head(cur, node, "switch", format!("guard {condition}"));
        self.graph.blocks[test].lines = Some([node_lines(node).0; 2]);
        let after = self.graph.block("goto", "");
        self.graph.link(test, after, "true");
        let other = self.graph.block("goto", "");
        self.graph.link(test, other, "else");
        // A `guard`'s else must leave the scope; a path that does not is followed on anyway.
        if let Some(end) = self.statements(Self::block_of(node), other) {
            self.graph.link(end, after, "");
        }
        Some(after)
    }

    fn switch(&mut self, node: Node, cur: usize, label: Option<String>) -> Option<usize> {
        let value = node.child_by_field_name("expr")?;
        let cur = self.plain_conditions(node, cur)?;
        let label_text = format!("switch {}", self.text(value, 60));
        let test = self.graph.head(cur, value, "switch", label_text);
        let after = self.graph.block("goto", "");
        self.scopes.push(Scope {
            label,
            after,
            next: None,
        });
        let entries: Vec<Node> = named_children(node)
            .into_iter()
            .filter(|c| c.kind() == "switch_entry")
            .collect();
        for entry in entries {
            let start = self.graph.block("goto", "");
            let patterns: Vec<String> = named_children(entry)
                .into_iter()
                .filter(|c| c.kind() == "switch_pattern")
                .map(|p| self.text(p, 30))
                .collect();
            let case = if patterns.is_empty() {
                "default".to_string()
            } else {
                format!("case {}", patterns.join(", "))
            };
            self.graph.link(test, start, &case);
            if let Some(end) = self.statements(Self::block_of(entry), start) {
                self.graph.link(end, after, "");
            }
        }
        self.scopes.pop();
        self.graph.if_reached(after)
    }

    /// `for`/`while`: a header branching into the body (`loop`) and past it (`done`).
    fn walk_loop(
        &mut self,
        node: Node,
        cur: usize,
        header_label: String,
        label: Option<String>,
    ) -> Option<usize> {
        let header = self.graph.block("switch", &header_label);
        let line = node_lines(node).0;
        self.graph.cover_lines(header, line, line);
        self.graph.link(cur, header, "");
        let after = self.graph.block("goto", "");
        let inner = self.graph.block("goto", "");
        self.graph.link(header, inner, "loop");
        self.graph.link(header, after, "done");
        self.scopes.push(Scope {
            label,
            after,
            next: Some(header),
        });
        let end = self.statements(Self::block_of(node), inner);
        self.scopes.pop();
        if let Some(end) = end {
            self.graph.link(end, header, "next");
        }
        self.graph.if_reached(after)
    }

    /// `repeat { .. } while c`: the body first, then the test.
    fn repeat_while(&mut self, node: Node, cur: usize, label: Option<String>) -> Option<usize> {
        let body = self.graph.block("goto", "");
        self.graph.link(cur, body, "");
        let condition = node
            .child_by_field_name("condition")
            .map(|c| self.text(c, 60))
            .unwrap_or_default();
        let test = self
            .graph
            .block("switch", &format!("repeat while {condition}"));
        let line = node_lines(node).1;
        self.graph.cover_lines(test, line, line);
        let after = self.graph.block("goto", "");
        self.scopes.push(Scope {
            label,
            after,
            next: Some(test),
        });
        let end = self.statements(Self::block_of(node), body);
        self.scopes.pop();
        if let Some(end) = end {
            self.graph.link(end, test, "");
        }
        self.graph.link(test, body, "true");
        self.graph.link(test, after, "false");
        self.graph.if_reached(after)
    }

    /// `do { .. } catch P { .. } catch { .. }`: a thrown error goes to a dispatch testing the
    /// catches in order; without a catch-all it goes on out (`not caught`).
    fn do_catch(&mut self, node: Node, cur: usize) -> Option<usize> {
        let catches: Vec<Node> = named_children(node)
            .into_iter()
            .filter(|c| c.kind() == "catch_block")
            .collect();
        let after = self.graph.block("goto", "");
        let dispatch = self.graph.block("switch", "catch");
        if let Some(first) = catches.first() {
            let line = node_lines(*first).0;
            self.graph.cover_lines(dispatch, line, line);
        }
        if !catches.is_empty() {
            self.catches.push(dispatch);
        }
        let end = self.statements(Self::block_of(node), cur);
        if !catches.is_empty() {
            self.catches.pop();
        }
        if let Some(end) = end {
            self.graph.link(end, after, "");
        }
        if !self.graph.reached[dispatch] {
            self.graph.set(dispatch, "goto", String::new());
            self.graph.blocks[dispatch].lines = None;
            return self.graph.if_reached(after);
        }
        let mut caught_all = false;
        for catch in catches {
            let pattern = catch.child_by_field_name("error");
            caught_all |= pattern.is_none();
            let case = pattern.map_or("catch".to_string(), |p| {
                format!("catch {}", self.text(p, 40))
            });
            let start = self.graph.block("goto", "");
            self.graph.link(dispatch, start, &case);
            if let Some(end) = self.statements(Self::block_of(catch), start) {
                self.graph.link(end, after, "");
            }
        }
        if !caught_all {
            let target = self.throw_target();
            self.graph.link(dispatch, target, "not caught");
        }
        self.graph.if_reached(after)
    }

    /// `return`, `throw`, `break [label]`, `continue [label]`.
    fn transfer(&mut self, node: Node, cur: usize) -> Option<usize> {
        let cur = self.plain(node, cur)?;
        let word = node
            .child(0)
            .map(|keyword| self.text(keyword, 10))
            .unwrap_or_default();
        let result = node.child_by_field_name("result").map(|r| self.text(r, 60));
        match word.as_str() {
            "return" => {
                let label = result.map_or("return".to_string(), |r| format!("return {r}"));
                self.graph.set(cur, "return", label);
                self.graph.link(cur, EXIT, "return");
            }
            "throw" => {
                let thrown = node
                    .named_children(&mut node.walk())
                    .filter(|c| c.kind() != "throw_keyword")
                    .map(|c| self.text(c, 50))
                    .next()
                    .unwrap_or_default();
                self.graph.set(cur, "raise", format!("throw {thrown}"));
                let target = self.throw_target();
                self.graph.link(cur, target, "throw");
            }
            "break" | "continue" => {
                let target = self
                    .scopes
                    .iter()
                    .rev()
                    .find(|scope| match &result {
                        Some(name) => scope.label.as_deref() == Some(name),
                        None => word == "break" || scope.next.is_some(),
                    })
                    .and_then(|scope| {
                        if word == "break" {
                            Some(scope.after)
                        } else {
                            scope.next
                        }
                    });
                self.graph.blocks[cur].label = match &result {
                    Some(name) => format!("{word} {name}"),
                    None => word.clone(),
                };
                if let Some(target) = target {
                    self.graph.link(cur, target, &word);
                }
            }
            _ => return Some(cur),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(source: &str, wanted: &str) -> Walked {
        let selector = match wanted.parse() {
            Ok(line) => Selector::Line(line, None),
            Err(_) => Selector::Name(wanted.to_string()),
        };
        graph(source.as_bytes(), "a.swift", &selector).unwrap_or_else(|e| panic!("{e}"))
    }

    /// Every edge as `from-label -[edge]-> to-label`.
    fn edges(walked: &Walked) -> Vec<String> {
        let label = |id: i64| walked.blocks[id as usize].label.clone();
        walked
            .blocks
            .iter()
            .flat_map(|block| {
                block.succ.iter().map(move |edge| {
                    format!("{} -[{}]-> {}", block.label, edge.label, label(edge.to))
                })
            })
            .collect()
    }

    const SOURCE: &str = r#"import SwiftUI
struct Store {
    func pick(_ n: Int, xs: [Int]) throws -> Int {
        guard n > 0 else { return 0 }
        if n == 1 {
            return 1
        } else if n == 2 {
            print(2)
        }
        switch n {
        case 3: return 3
        default: break
        }
        outer: for x in xs {
            for y in xs { if x == y { continue outer } }
        }
        do {
            try load()
        } catch Failure.bad {
            return 4
        }
        try save()
        fatalError("unreachable")
    }
    var body: some View {
        VStack {
            if flag { Text("a") } else { Text("b") }
        }
    }
}
"#;

    #[test]
    fn guards_ifs_switches_and_exits_are_branches() {
        let walked = walk(SOURCE, "Store.pick");
        assert_eq!(walked.function, "Store.pick");
        let edges = edges(&walked);
        for wanted in [
            "guard n > 0 -[else]-> return 0",
            "return 0 -[return]-> exit",
            "if n == 1 -[true]-> return 1",
            "if n == 1 -[false]-> if n == 2",
            "switch n -[case 3]-> return 3",
            "continue outer -[continue]-> for x in xs",
            "catch -[catch Failure.bad]-> return 4",
            "catch -[not caught]-> exit",
            "fatalError never returns -[never returns]-> exit",
        ] {
            assert!(
                edges.iter().any(|e| e == wanted),
                "missing {wanted}: {edges:#?}"
            );
        }
        // A `try` outside `do` leaves the function, one inside reaches the catch.
        assert!(
            edges.iter().any(|e| e.ends_with("-[throws]-> exit")),
            "{edges:#?}"
        );
        assert!(
            edges.iter().any(|e| e.ends_with("-[catch]-> catch")),
            "{edges:#?}"
        );
    }

    #[test]
    fn a_line_in_a_view_builder_closure_picks_the_closure() {
        let body = walk(SOURCE, "body");
        assert_eq!(body.function, "Store.body");
        let closure = walk(SOURCE, "27");
        assert_eq!(closure.function, "Store.closure@26");
        let edges = edges(&closure);
        assert!(
            edges.iter().any(|e| e.starts_with("if flag -[true]->")),
            "{edges:#?}"
        );
    }
}
