//! Laravel routes, read from the syntax tree of the file that declares them.
//!
//! A route's URI, name and middleware come from its `Route::` call chain and
//! every group around it: `Route::prefix('a')->middleware('auth')->group(fn)`,
//! `Route::group(['prefix' => 'a'], fn)`. A route file that another file
//! mounts — `withRouting(api: ...)` in `bootstrap/app.php`, a provider's
//! `->group(base_path('routes/api.php'))`, a `require` inside a group — gets
//! the mount's prefix and middleware in [`post_extract`], which reads the
//! mounting files again.
//!
//! The route node is named `METHOD /full/path`; its `decorators` are the
//! route's middleware as written, outermost group first, then what Laravel
//! adds around its controller action ([`actions`]: the controller's
//! middleware, `authorize:` FormRequests, `bind:$param` model bindings). Each route
//! references its handler as `Class@method` (`Class` as written, or
//! `\Namespace\Class` under a group namespace), which [`resolve_handler`]
//! resolves through the route file's imports.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use tree_sitter::{Node as Syntax, Tree};

use crate::ensure_sufficient_stack;
use crate::extraction::grammars::create_parser;
use crate::resolution::php_classes::{self, ClassName, Lineage};
use crate::resolution::types::{
    FrameworkExtractionResult,
    ResolutionContext,
    ResolvedBy,
    ResolvedRef,
    UnresolvedRef,
};
use crate::types::{EdgeKind, Language, Node, NodeKind};

mod actions;

const VERBS: &[&str] = &["get", "post", "put", "patch", "delete", "options", "any"];

/// The actions `Route::resource` registers, with their methods and the URI
/// after the resource's base (`{}` = the resource parameter).
const RESOURCE_ACTIONS: &[(&str, &str, &str)] = &[
    ("index", "GET", ""),
    ("create", "GET", "/create"),
    ("store", "POST", ""),
    ("show", "GET", "/{}"),
    ("edit", "GET", "/{}/edit"),
    ("update", "PUT|PATCH", "/{}"),
    ("destroy", "DELETE", "/{}"),
];

/// What a group gives the routes declared inside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Group {
    /// URI prefix, without surrounding slashes.
    prefix: String,
    middleware: Vec<String>,
    /// Route-name prefix (`vault.`).
    name: String,
    controller: Option<String>,
    namespace: Option<String>,
    /// `scopeBindings()` (`true`) or `withoutScopedBindings()` (`false`).
    scope_bindings: Option<bool>,
}

impl Group {
    /// The group `inner`'s attributes open inside `self`.
    fn nest(&self, inner: &Group) -> Group {
        Group {
            prefix: join_uri(&self.prefix, &inner.prefix),
            middleware: [self.middleware.as_slice(), inner.middleware.as_slice()].concat(),
            name: format!("{}{}", self.name, inner.name),
            controller: inner.controller.clone().or_else(|| self.controller.clone()),
            namespace: match (&self.namespace, &inner.namespace) {
                (_, Some(inner)) if inner.starts_with('\\') => Some(inner.clone()),
                (Some(outer), Some(inner)) => Some(format!("{outer}\\{inner}")),
                (outer, inner) => inner.clone().or_else(|| outer.clone()),
            },
            scope_bindings: inner.scope_bindings.or(self.scope_bindings),
        }
    }

    /// A handler class written as a string, under this group's namespace.
    fn namespaced(&self, class: &str) -> String {
        match &self.namespace {
            Some(namespace) if !class.starts_with('\\') => {
                format!("\\{}\\{class}", namespace.trim_start_matches('\\'))
            }
            _ => class.to_string(),
        }
    }
}

/// One route as declared.
struct Route {
    /// `GET`, `PUT|PATCH`, `ANY`.
    methods: String,
    /// The URI as the declaring call writes it; with the line, it keeps the
    /// node id independent of the groups and mounts around the route.
    written: String,
    path: String,
    name: Option<String>,
    middleware: Vec<String>,
    handler: Option<String>,
    scope_bindings: Option<bool>,
    start: tree_sitter::Point,
    end: tree_sitter::Point,
    start_byte: usize,
    end_byte: usize,
}

/// Routes declared in a file and the route files it mounts.
#[derive(Default)]
struct Scan {
    routes: Vec<Route>,
    mounts: Vec<(String, Group)>,
}

struct Scanner<'s> {
    file: &'s str,
    source: &'s str,
    scan: Scan,
}

/// One `->name(args)` of a call chain.
struct Link<'t> {
    name: String,
    args: Vec<Arg<'t>>,
}

struct Arg<'t> {
    name: Option<String>,
    value: Syntax<'t>,
}

/// The routes of `file`, parsed as `tree`, with the references to their
/// handlers. Groups count; mounts by other files are applied in
/// [`post_extract`].
pub(super) fn extract(file: &str, source: &str, tree: &Tree) -> FrameworkExtractionResult {
    let scan = scan(file, source, tree.root_node(), &Group::default());
    let nodes = route_nodes(file, &scan.routes);
    let references = scan
        .routes
        .iter()
        .zip(&nodes)
        .filter_map(|(route, node)| {
            Some(UnresolvedRef {
                from_node_id: node.id.clone(),
                reference_name: route.handler.clone()?,
                reference_kind: EdgeKind::References,
                line: node.start_line,
                column: node.start_column,
                file_path: file.to_string(),
                language: Language::Php,
                candidates: None,
                metadata: None,
            })
        })
        .collect();
    FrameworkExtractionResult { nodes, references }
}

/// Every route node, named and decorated as Laravel runs the route — those
/// that differ from the index. Files that `bootstrap/app.php` or a service
/// provider mounts (and the files those `require`) get the mount's prefix
/// and middleware; every route gets what Laravel adds around its
/// controller action ([`actions`]).
pub(super) fn post_extract(context: &dyn ResolutionContext) -> Vec<Node> {
    let mut queue: Vec<(String, Group)> = Vec::new();
    for file in context.get_all_files() {
        if is_mount_root(&file) {
            if let Some(scan) = scan_file(context, &file, &Group::default()) {
                queue.extend(scan.mounts);
            }
        }
    }
    let mut route_files: Vec<String> = context
        .get_nodes_by_kind(NodeKind::Route)
        .into_iter()
        .filter(|node| node.language == Language::Php)
        .map(|node| node.file_path)
        .collect();
    route_files.sort();
    route_files.dedup();
    let mut actions = actions::Actions::new(context);
    let mut seen = HashSet::new();
    let mut updates = Vec::new();
    let mut next = 0;
    // Mounted files first, so a file keeps its first mount's group.
    let mut unmounted = route_files.into_iter();
    loop {
        let (file, group) = match queue.get(next) {
            Some(mounted) => {
                next += 1;
                mounted.clone()
            }
            None => match unmounted.next() {
                Some(file) => (file, Group::default()),
                None => break,
            },
        };
        if !seen.insert(file.clone()) {
            continue;
        }
        let Some(mut scan) = scan_file(context, &file, &group) else {
            continue;
        };
        let indexed: HashMap<String, Node> = context
            .get_nodes_in_file(&file)
            .into_iter()
            .filter(|node| node.kind == NodeKind::Route)
            .map(|node| (node.id.clone(), node))
            .collect();
        for route in &mut scan.routes {
            let added = actions.decorators(route, &file);
            route.middleware.extend(added);
        }
        for node in route_nodes(&file, &scan.routes) {
            let changed = indexed.get(&node.id).is_some_and(|old| {
                (
                    &old.name,
                    &old.qualified_name,
                    &old.decorators,
                    &old.signature,
                ) != (
                    &node.name,
                    &node.qualified_name,
                    &node.decorators,
                    &node.signature,
                )
            });
            if changed {
                updates.push(node);
            }
        }
        queue.extend(scan.mounts);
    }
    updates
}

/// Whether `name` is a route handler reference (`Class@method`).
pub(super) fn is_handler_ref(name: &str) -> bool {
    name.split_once('@')
        .is_some_and(|(class, method)| is_class_path(class) && is_identifier(method))
}

/// The controller method a route's `Class@method` reference names: the
/// class the route file's imports and namespace give `Class`, else (a
/// string handler under a namespace set elsewhere) a controller named so.
pub(super) fn resolve_handler(
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference.reference_kind != EdgeKind::References {
        return None;
    }
    let (_, target) = handler(
        &reference.reference_name,
        &reference.file_path,
        reference.line,
        context,
    )?;
    Some(ResolvedRef {
        original: reference.clone(),
        target_node_id: target.id,
        confidence: 0.9,
        resolved_by: ResolvedBy::Framework,
    })
}

/// The controller class and method a route's `Class@method` (declared in
/// `file` at `line`) runs: the class the file's imports and namespace
/// give `Class`, else (a string handler under a namespace set elsewhere) a
/// controller named so.
fn handler(
    reference: &str,
    file: &str,
    line: u32,
    context: &dyn ResolutionContext,
) -> Option<(Lineage, Node)> {
    if !is_handler_ref(reference) {
        return None;
    }
    let (class, method) = reference.split_once('@')?;
    let class = match php_classes::resolve_class_name(class, file, line, context) {
        Some(ClassName::Project(class)) => *class,
        _ => controller_with(class.rsplit('\\').next()?, method, context)?,
    };
    let lineage = php_classes::lineage(class, context);
    let method = php_classes::find_method(&lineage, method, context)?;
    Some((lineage, method))
}

/// The controller class named `controller` in a `Controllers` directory
/// that declares `method`.
fn controller_with(
    controller: &str,
    method: &str,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    context
        .get_nodes_by_name(controller)
        .into_iter()
        .filter(|class| class.kind == NodeKind::Class && class.file_path.contains("Controllers"))
        .find(|class| {
            context
                .get_nodes_in_file_named(&class.file_path, method)
                .into_iter()
                .any(|node| node.kind == NodeKind::Method)
        })
}

fn is_mount_root(file: &str) -> bool {
    file.ends_with(".php")
        && (file == "bootstrap/app.php"
            || file.ends_with("/bootstrap/app.php")
            || file.starts_with("app/Providers/")
            || file.contains("/app/Providers/"))
}

fn scan_file(context: &dyn ResolutionContext, file: &str, group: &Group) -> Option<Scan> {
    let source = context.read_file(file)?;
    let tree = create_parser(Language::Php)?.parse(&source, None)?;
    Some(scan(file, &source, tree.root_node(), group))
}

fn scan(file: &str, source: &str, root: Syntax<'_>, group: &Group) -> Scan {
    let mut scanner = Scanner {
        file,
        source,
        scan: Scan::default(),
    };
    scanner.walk(root, group);
    scanner.scan
}

fn route_nodes(file: &str, routes: &[Route]) -> Vec<Node> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    routes
        .iter()
        .map(|route| {
            let line = route.start.row as u32 + 1;
            let mut node = Node::new(
                format!("route:{file}:{line}:{}:{}", route.methods, route.written),
                NodeKind::Route,
                format!("{} {}", route.methods, route.path),
                format!("{file}::route:{}", route.path),
                file,
                Language::Php,
                line,
                route.end.row as u32 + 1,
            );
            node.start_column = route.start.column as u32;
            node.end_column = route.end.column as u32;
            node.start_byte = Some(route.start_byte as u32);
            node.end_byte = Some(route.end_byte as u32);
            node.signature = signature(route);
            node.decorators = (!route.middleware.is_empty()).then(|| route.middleware.clone());
            node.updated_at = now;
            node
        })
        .collect()
}

/// `route('vault.show'); middleware: auth, verified` — what a reader of the
/// route wants next to its path.
fn signature(route: &Route) -> Option<String> {
    let parts: Vec<String> = route
        .name
        .iter()
        .map(|name| format!("route('{name}')"))
        .chain(
            (!route.middleware.is_empty())
                .then(|| format!("middleware: {}", route.middleware.join(", "))),
        )
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

impl<'s> Scanner<'s> {
    fn text(&self, node: Syntax<'_>) -> &'s str {
        self.source.get(node.byte_range()).unwrap_or("")
    }

    fn walk(&mut self, node: Syntax<'_>, group: &Group) {
        ensure_sufficient_stack(|| self.walk_inner(node, group));
    }

    fn walk_inner(&mut self, node: Syntax<'_>, group: &Group) {
        match node.kind() {
            "member_call_expression"
            | "nullsafe_member_call_expression"
            | "scoped_call_expression" => {
                if let Some(links) = self.route_chain(node) {
                    self.registration(node, &links, group);
                    return;
                }
                if node
                    .child_by_field_name("name")
                    .is_some_and(|name| self.text(name) == "withRouting")
                {
                    self.with_routing(node);
                }
            }
            "require_expression"
            | "require_once_expression"
            | "include_expression"
            | "include_once_expression" => {
                if let Some(path) = node.named_child(0).and_then(|path| self.path(path)) {
                    self.scan.mounts.push((path, group.clone()));
                }
                return;
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.walk(child, group);
        }
    }

    /// The links of a call chain rooted at the `Route` facade, first call first.
    fn route_chain<'t>(&self, mut node: Syntax<'t>) -> Option<Vec<Link<'t>>> {
        let mut links = Vec::new();
        loop {
            links.push(Link {
                name: self.text(node.child_by_field_name("name")?).to_string(),
                args: self.arguments(node.child_by_field_name("arguments")?),
            });
            match node.kind() {
                "member_call_expression" | "nullsafe_member_call_expression" => {
                    node = node.child_by_field_name("object")?;
                }
                "scoped_call_expression" => {
                    let scope = self.text(node.child_by_field_name("scope")?);
                    if scope.rsplit('\\').next() != Some("Route") {
                        return None;
                    }
                    links.reverse();
                    return Some(links);
                }
                _ => return None,
            }
        }
    }

    fn arguments<'t>(&self, arguments: Syntax<'t>) -> Vec<Arg<'t>> {
        let mut cursor = arguments.walk();
        arguments
            .named_children(&mut cursor)
            .filter(|argument| argument.kind() == "argument")
            .filter_map(|argument| {
                let value =
                    argument.named_child(argument.named_child_count().checked_sub(1)? as u32)?;
                Some(Arg {
                    name: argument
                        .child_by_field_name("name")
                        .map(|name| self.text(name).to_string()),
                    value,
                })
            })
            .collect()
    }

    /// A `Route::…` chain: group attributes up to the call that registers a
    /// route, a resource, or a group.
    fn registration(&mut self, statement: Syntax<'_>, links: &[Link<'_>], outer: &Group) {
        let mut attributes = Group::default();
        for (at, link) in links.iter().enumerate() {
            let first = link.args.first().map(|arg| arg.value);
            match link.name.as_str() {
                "prefix" => {
                    if let Some(prefix) = first.map(|value| self.string(value)) {
                        attributes.prefix = join_uri(&attributes.prefix, &prefix);
                    }
                }
                "middleware" => attributes.middleware.extend(self.middleware(&link.args)),
                "name" | "as" => {
                    if let Some(name) = first.map(|value| self.string(value)) {
                        attributes.name.push_str(&name);
                    }
                }
                "controller" => attributes.controller = first.and_then(|value| self.class(value)),
                "namespace" => attributes.namespace = first.map(|value| self.string(value)),
                "scopeBindings" => attributes.scope_bindings = Some(true),
                "withoutScopedBindings" => attributes.scope_bindings = Some(false),
                "group" => {
                    let mut group = outer.nest(&attributes);
                    if let [options, _, ..] = link.args.as_slice() {
                        group = group.nest(&self.group_options(options.value));
                    }
                    if let Some(body) = link.args.last() {
                        self.group_body(body.value, &group);
                    }
                    return;
                }
                "resource" | "apiResource" => {
                    let group = outer.nest(&attributes);
                    self.resource(statement, link, &links[at + 1..], &group);
                    return;
                }
                "match" => {
                    let Some(methods) = first else { return };
                    let methods = self
                        .elements(methods)
                        .into_iter()
                        .map(|(_, method)| self.string(method).to_uppercase())
                        .collect::<Vec<_>>()
                        .join("|");
                    let args: Vec<Syntax<'_>> =
                        link.args.iter().skip(1).map(|arg| arg.value).collect();
                    self.route(
                        statement,
                        methods,
                        &args,
                        &links[at + 1..],
                        &outer.nest(&attributes),
                    );
                    return;
                }
                verb if VERBS.contains(&verb) => {
                    let args: Vec<Syntax<'_>> = link.args.iter().map(|arg| arg.value).collect();
                    self.route(
                        statement,
                        verb.to_uppercase(),
                        &args,
                        &links[at + 1..],
                        &outer.nest(&attributes),
                    );
                    return;
                }
                _ => {}
            }
        }
    }

    /// `Route::group(['prefix' => …, 'middleware' => …], …)`.
    fn group_options(&self, options: Syntax<'_>) -> Group {
        let mut group = Group::default();
        for (key, value) in self.elements(options) {
            match key.map(|key| self.string(key)).as_deref() {
                Some("prefix") => group.prefix = join_uri("", &self.string(value)),
                Some("middleware") => group.middleware = self.middleware_values(value),
                Some("as") => group.name = self.string(value),
                Some("controller") => group.controller = self.class(value),
                Some("namespace") => group.namespace = Some(self.string(value)),
                Some("scope_bindings") => {
                    group.scope_bindings = Some(self.text(value).eq_ignore_ascii_case("true"));
                }
                _ => {}
            }
        }
        group
    }

    /// A group's routes: a closure's body, or a route file it loads.
    fn group_body(&mut self, body: Syntax<'_>, group: &Group) {
        match body.kind() {
            "anonymous_function" | "arrow_function" => {
                if let Some(body) = body.child_by_field_name("body") {
                    self.walk(body, group);
                }
            }
            _ => {
                if let Some(path) = self.path(body) {
                    self.scan.mounts.push((path, group.clone()));
                }
            }
        }
    }

    fn route(
        &mut self,
        statement: Syntax<'_>,
        methods: String,
        args: &[Syntax<'_>],
        modifiers: &[Link<'_>],
        group: &Group,
    ) {
        let Some(&uri) = args.first() else { return };
        let written = self.string(uri);
        let mut name = None;
        let mut middleware = group.middleware.clone();
        let mut handler = None;
        if let Some(&action) = args.get(1) {
            if action.kind() == "array_creation_expression"
                && self.elements(action).iter().any(|(key, _)| key.is_some())
            {
                for (key, value) in self.elements(action) {
                    match key.map(|key| self.string(key)).as_deref() {
                        Some("uses") => handler = self.handler(value, group),
                        Some("as") => name = Some(self.string(value)),
                        Some("middleware") => middleware.extend(self.middleware_values(value)),
                        _ => {}
                    }
                }
            } else {
                handler = self.handler(action, group);
            }
        }
        let mut without = Vec::new();
        let mut scope_bindings = group.scope_bindings;
        for link in modifiers {
            match link.name.as_str() {
                "scopeBindings" => scope_bindings = Some(true),
                "withoutScopedBindings" => scope_bindings = Some(false),
                _ => self.route_modifier(link, &mut name, &mut middleware, &mut without),
            }
        }
        self.scan.routes.push(Route {
            methods,
            path: format!("/{}", join_uri(&group.prefix, &written)),
            written,
            name: name.map(|name| format!("{}{name}", group.name)),
            middleware: finish_middleware(middleware, &without),
            handler,
            scope_bindings,
            start: statement.start_position(),
            end: statement.end_position(),
            start_byte: statement.start_byte(),
            end_byte: statement.end_byte(),
        });
    }

    fn route_modifier(
        &self,
        link: &Link<'_>,
        name: &mut Option<String>,
        middleware: &mut Vec<String>,
        without: &mut Vec<String>,
    ) {
        match link.name.as_str() {
            "name" => *name = link.args.first().map(|arg| self.string(arg.value)),
            "middleware" => middleware.extend(self.middleware(&link.args)),
            "withoutMiddleware" => without.extend(self.middleware(&link.args)),
            "can" => {
                let mut parts = link.args.iter().map(|arg| {
                    self.elements_or_self(arg.value)
                        .into_iter()
                        .map(|value| self.string(value))
                        .collect::<Vec<_>>()
                        .join(",")
                });
                if let Some(ability) = parts.next() {
                    let models: Vec<String> = parts.filter(|part| !part.is_empty()).collect();
                    middleware.push(if models.is_empty() {
                        format!("can:{ability}")
                    } else {
                        format!("can:{ability},{}", models.join(","))
                    });
                }
            }
            _ => {}
        }
    }

    /// `Route::resource('photos', PhotoController::class)`: one route per
    /// action, as Laravel registers them.
    fn resource(
        &mut self,
        statement: Syntax<'_>,
        link: &Link<'_>,
        modifiers: &[Link<'_>],
        group: &Group,
    ) {
        let [resource, controller, ..] = link.args.as_slice() else {
            return;
        };
        let resource = self.string(resource.value);
        let Some(controller) = self.class(controller.value) else {
            return;
        };
        let mut actions: Vec<&str> = RESOURCE_ACTIONS
            .iter()
            .map(|(action, ..)| *action)
            .filter(|action| link.name == "resource" || !matches!(*action, "create" | "edit"))
            .collect();
        let mut middleware = group.middleware.clone();
        let mut without = Vec::new();
        let mut names: HashMap<String, String> = HashMap::new();
        let mut names_base = None;
        let mut parameters: HashMap<String, String> = HashMap::new();
        let mut scope_bindings = group.scope_bindings;
        let options = link.args.get(2).map(|options| {
            self.elements(options.value)
                .into_iter()
                .filter_map(|(key, value)| Some((self.string(key?), vec![value])))
                .collect::<Vec<_>>()
        });
        let modifiers = modifiers
            .iter()
            .map(|link| {
                let values = link.args.iter().map(|arg| arg.value).collect();
                (link.name.clone(), values)
            })
            .chain(options.into_iter().flatten());
        for (modifier, values) in modifiers {
            let listed = || -> Vec<String> {
                values
                    .iter()
                    .flat_map(|&value| self.elements_or_self(value))
                    .map(|value| self.string(value))
                    .collect()
            };
            match modifier.as_str() {
                "only" => {
                    let only = listed();
                    actions.retain(|action| only.iter().any(|kept| kept == action));
                }
                "except" => {
                    let except = listed();
                    actions.retain(|action| !except.iter().any(|dropped| dropped == action));
                }
                "middleware" => {
                    middleware.extend(
                        values
                            .iter()
                            .flat_map(|&value| self.middleware_values(value)),
                    );
                }
                "withoutMiddleware" => {
                    without.extend(
                        values
                            .iter()
                            .flat_map(|&value| self.middleware_values(value)),
                    );
                }
                "names" => match values.first() {
                    Some(&value) if value.kind() == "array_creation_expression" => {
                        for (key, name) in self.elements(value) {
                            if let Some(key) = key {
                                names.insert(self.string(key), self.string(name));
                            }
                        }
                    }
                    Some(&value) => names_base = Some(self.string(value)),
                    None => {}
                },
                "parameters" => {
                    for (key, name) in values
                        .first()
                        .map(|&value| self.elements(value))
                        .unwrap_or_default()
                    {
                        if let Some(key) = key {
                            parameters.insert(self.string(key), self.string(name));
                        }
                    }
                }
                "scoped" => scope_bindings = Some(true),
                _ => {}
            }
        }

        let (prefix, nested) = resource.rsplit_once('/').unwrap_or(("", &resource));
        let segments: Vec<&str> = nested.split('.').collect();
        let parameter = |segment: &str| {
            parameters
                .get(segment)
                .cloned()
                .unwrap_or_else(|| singular(segment).replace('-', "_"))
        };
        let Some((last, parents)) = segments.split_last() else {
            return;
        };
        let mut base = prefix.to_string();
        for parent in parents {
            base = join_uri(&base, &format!("{parent}/{{{}}}", parameter(parent)));
        }
        base = join_uri(&base, last);
        let parameter = format!("{{{}}}", parameter(last));
        let names_base = names_base.unwrap_or_else(|| nested.to_string());
        let middleware = finish_middleware(middleware, &without);

        for (action, methods, suffix) in RESOURCE_ACTIONS {
            if !actions.contains(action) {
                continue;
            }
            let written = format!("{base}{}", suffix.replace("{}", &parameter));
            let name = names
                .get(*action)
                .cloned()
                .unwrap_or_else(|| format!("{names_base}.{action}"));
            self.scan.routes.push(Route {
                methods: methods.to_string(),
                path: format!("/{}", join_uri(&group.prefix, &written)),
                written,
                name: Some(format!("{}{name}", group.name)),
                middleware: middleware.clone(),
                handler: Some(format!("{controller}@{action}")),
                scope_bindings,
                start: statement.start_position(),
                end: statement.end_position(),
                start_byte: statement.start_byte(),
                end_byte: statement.end_byte(),
            });
        }
    }

    /// `withRouting(web: …, api: …, apiPrefix: …)` in `bootstrap/app.php`:
    /// the `web` files get the `web` middleware group; the `api` files the
    /// `api` group and the `/api` prefix.
    fn with_routing(&mut self, call: Syntax<'_>) {
        let Some(arguments) = call.child_by_field_name("arguments") else {
            return;
        };
        let args = self.arguments(arguments);
        let named = |name: &str| args.iter().find(|arg| arg.name.as_deref() == Some(name));
        let api_prefix =
            named("apiPrefix").map_or_else(|| "api".to_string(), |arg| self.string(arg.value));
        for (kind, group) in [
            (
                "web",
                Group {
                    middleware: vec!["web".to_string()],
                    ..Group::default()
                },
            ),
            (
                "api",
                Group {
                    prefix: join_uri("", &api_prefix),
                    middleware: vec!["api".to_string()],
                    ..Group::default()
                },
            ),
        ] {
            let Some(arg) = named(kind) else { continue };
            for file in self.elements_or_self(arg.value) {
                if let Some(path) = self.path(file) {
                    self.scan.mounts.push((path, group.clone()));
                }
            }
        }
    }

    /// A route action's handler, `Class@method`; `None` for a closure.
    fn handler(&self, action: Syntax<'_>, group: &Group) -> Option<String> {
        match action.kind() {
            "array_creation_expression" => {
                let elements = self.elements(action);
                let class = self.class(elements.first()?.1)?;
                let method = elements.get(1).map_or_else(
                    || "__invoke".to_string(),
                    |(_, method)| self.string(*method),
                );
                Some(format!("{class}@{method}"))
            }
            "class_constant_access_expression" => Some(format!("{}@__invoke", self.class(action)?)),
            "string" | "encapsed_string" => {
                let action = self.string(action);
                Some(match action.split_once('@') {
                    Some((class, method)) => format!("{}@{method}", group.namespaced(class)),
                    None => match &group.controller {
                        Some(controller) => format!("{controller}@{action}"),
                        None => format!("{}@__invoke", group.namespaced(&action)),
                    },
                })
            }
            _ => None,
        }
        .filter(|handler| is_handler_ref(handler))
    }

    /// The class of `Class::class` (or of a class-name string), as written.
    fn class(&self, node: Syntax<'_>) -> Option<String> {
        match node.kind() {
            "class_constant_access_expression" => {
                let (scope, constant) = (node.named_child(0)?, node.named_child(1)?);
                (self.text(constant) == "class").then(|| self.text(scope).to_string())
            }
            "string" => Some(self.string(node)),
            _ => None,
        }
    }

    fn middleware(&self, args: &[Arg<'_>]) -> Vec<String> {
        args.iter()
            .flat_map(|arg| self.middleware_values(arg.value))
            .collect()
    }

    /// Middleware as written: a string's value, any other expression's text.
    fn middleware_values(&self, value: Syntax<'_>) -> Vec<String> {
        self.elements_or_self(value)
            .into_iter()
            .map(|value| match value.kind() {
                "string" | "encapsed_string" => self.string(value),
                _ => self.text(value).to_string(),
            })
            .collect()
    }

    /// An array's `(key, value)` elements.
    fn elements<'t>(&self, array: Syntax<'t>) -> Vec<(Option<Syntax<'t>>, Syntax<'t>)> {
        if array.kind() != "array_creation_expression" {
            return Vec::new();
        }
        let mut cursor = array.walk();
        array
            .named_children(&mut cursor)
            .filter(|element| element.kind() == "array_element_initializer")
            .filter_map(|element| match element.named_child_count() {
                1 => Some((None, element.named_child(0)?)),
                2 => Some((element.named_child(0), element.named_child(1)?)),
                _ => None,
            })
            .collect()
    }

    /// An array's values, or the value itself.
    fn elements_or_self<'t>(&self, value: Syntax<'t>) -> Vec<Syntax<'t>> {
        if value.kind() == "array_creation_expression" {
            self.elements(value)
                .into_iter()
                .map(|(_, value)| value)
                .collect()
        } else {
            vec![value]
        }
    }

    /// A string's value; an expression's parts that are not literal text
    /// read `{expression}`, as a route parameter would.
    fn string(&self, node: Syntax<'_>) -> String {
        match node.kind() {
            "string" | "encapsed_string" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .map(|part| match part.kind() {
                        "string_content" => unescape(self.text(part)),
                        "escape_sequence" => self.text(part).chars().skip(1).collect(),
                        _ => format!("{{{}}}", self.text(part)),
                    })
                    .collect()
            }
            "binary_expression"
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == ".") =>
            {
                let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) else {
                    return String::new();
                };
                self.string(left) + &self.string(right)
            }
            _ => format!("{{{}}}", self.text(node)),
        }
    }

    /// The project-relative file a path expression names: string literals,
    /// `__DIR__`, `dirname(…)`, `base_path(…)` and their concatenations.
    fn path(&self, node: Syntax<'_>) -> Option<String> {
        let path = self.path_value(node)?;
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{}/{path}", base_dir(self.file))
        };
        let mut segments: Vec<&str> = Vec::new();
        for segment in path.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop()?;
                }
                segment => segments.push(segment),
            }
        }
        Some(segments.join("/")).filter(|path| path.ends_with(".php"))
    }

    fn path_value(&self, node: Syntax<'_>) -> Option<String> {
        match node.kind() {
            "string" => Some(self.string(node)),
            "name" if self.text(node) == "__DIR__" => Some(format!("/{}", parent_dir(self.file))),
            "parenthesized_expression" => self.path_value(node.named_child(0)?),
            "binary_expression" => {
                let operator = node.child_by_field_name("operator")?;
                (operator.kind() == ".").then_some(())?;
                Some(
                    self.path_value(node.child_by_field_name("left")?)?
                        + &self.path_value(node.child_by_field_name("right")?)?,
                )
            }
            "function_call_expression" => {
                let function = self.text(node.child_by_field_name("function")?);
                let args = self.arguments(node.child_by_field_name("arguments")?);
                match function.trim_start_matches('\\') {
                    "base_path" => {
                        let rest = match args.first() {
                            Some(arg) => self.path_value(arg.value)?,
                            None => String::new(),
                        };
                        Some(format!("/{}/{rest}", base_dir(self.file)))
                    }
                    "dirname" => {
                        let mut path = self.path_value(args.first()?.value)?;
                        let levels = args
                            .get(1)
                            .map_or(Some(1), |arg| self.text(arg.value).parse::<usize>().ok())?;
                        for _ in 0..levels {
                            path = path
                                .rsplit_once('/')
                                .map_or_else(String::new, |(dir, _)| dir.to_string());
                        }
                        Some(path)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// A route's middleware: each once, those a `withoutMiddleware` names removed.
fn finish_middleware(middleware: Vec<String>, without: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    middleware
        .into_iter()
        .filter(|item| !without.contains(item) && seen.insert(item.clone()))
        .collect()
}

/// `a` and `b` joined as URI segments, without surrounding slashes.
fn join_uri(a: &str, b: &str) -> String {
    [a, b]
        .iter()
        .map(|part| part.trim_matches('/'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// The Laravel base directory of a file in it (`""` at the project root).
fn base_dir(file: &str) -> &str {
    for marker in ["app/Providers/", "bootstrap/", "routes/"] {
        if file.starts_with(marker) {
            return "";
        }
        if let Some(at) = file.find(&format!("/{marker}")) {
            return &file[..at];
        }
    }
    parent_dir(file)
}

fn parent_dir(file: &str) -> &str {
    file.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Single-quoted string content: `\'` and `\\` are its only escapes.
fn unescape(content: &str) -> String {
    content.replace("\\'", "'").replace("\\\\", "\\")
}

/// The singular Laravel derives a resource's parameter from (`photos` →
/// `photo`), for regular English plurals.
fn singular(word: &str) -> String {
    if let Some(stem) = word.strip_suffix("ies") {
        return format!("{stem}y");
    }
    for suffix in ["sses", "shes", "ches", "xes", "zes"] {
        if word.ends_with(suffix) {
            return word[..word.len() - 2].to_string();
        }
    }
    if word.ends_with("ss") || word.ends_with("us") || word.ends_with("is") {
        return word.to_string();
    }
    word.strip_suffix('s').unwrap_or(word).to_string()
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn is_class_path(text: &str) -> bool {
    text.strip_prefix('\\')
        .unwrap_or(text)
        .split('\\')
        .all(is_identifier)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> Tree {
        create_parser(Language::Php)
            .unwrap()
            .parse(source, None)
            .unwrap()
    }

    /// `name [middleware] -> handler` per route.
    fn routes(source: &str) -> Vec<String> {
        let source = format!("<?php\n{source}");
        let result = extract("routes/web.php", &source, &parse(&source));
        result
            .nodes
            .iter()
            .map(|node| {
                let handler = result
                    .references
                    .iter()
                    .find(|reference| reference.from_node_id == node.id)
                    .map_or("-", |reference| reference.reference_name.as_str());
                let middleware = node.decorators.clone().unwrap_or_default().join(" ");
                format!("{} [{middleware}] -> {handler}", node.name)
            })
            .collect()
    }

    #[test]
    fn groups_give_routes_their_prefix_name_and_middleware() {
        let source = "
Route::middleware(['auth:sanctum', 'verified'])->group(function () {
    Route::prefix('vaults')->name('vault.')->group(function () {
        Route::get('', [VaultController::class, 'index'])->name('index');
        Route::middleware('can:vault-viewer,vault')->prefix('{vault}')->group(fn () =>
            Route::get('tasks/completed', [TaskController::class, 'completed'])
        );
    });
    Route::group(['prefix' => 'admin', 'middleware' => 'can:admin', 'as' => 'admin.'], function () {
        Route::controller(UserController::class)->group(function () {
            Route::get('/users/{user}', 'show');
        });
    });
    Route::namespace('Legacy')->group(function () {
        Route::post('/old', 'OldController@store');
    });
});
// Route::get('/commented', [X::class, 'y']);
";
        assert_eq!(
            routes(source),
            [
                "GET /vaults [auth:sanctum verified] -> VaultController@index",
                "GET /vaults/{vault}/tasks/completed [auth:sanctum verified can:vault-viewer,vault] -> TaskController@completed",
                "GET /admin/users/{user} [auth:sanctum verified can:admin] -> UserController@show",
                "POST /old [auth:sanctum verified] -> \\Legacy\\OldController@store",
            ]
        );
        let source = "<?php\nRoute::prefix('v')->name('vault.')->group(function () {\n    Route::get('', [V::class, 'index'])->name('index');\n});\n";
        let node = &extract("routes/web.php", source, &parse(source)).nodes[0];
        assert_eq!(node.id, "route:routes/web.php:3:GET:");
        assert_eq!(node.signature.as_deref(), Some("route('vault.index')"));
    }

    #[test]
    fn routes_read_their_handler_and_modifiers() {
        let source = "
Route::get('/a', 'App\\Http\\Controllers\\AController@show')->middleware('throttle:6,1');
Route::get('/b', ShowDashboard::class)->can('view', 'dashboard');
Route::post('/c', function () { return 1; })->withoutMiddleware('web');
Route::match(['get', 'post'], '/d', ['as' => 'd', 'uses' => 'DController@handle', 'middleware' => ['auth']]);
Route::any('/hook/'.config('hook.secret'), [HookController::class, 'handle']);
Route::middleware('web')->get('/e', [EController::class, 'e'])->withoutMiddleware(['web']);
";
        assert_eq!(
            routes(source),
            [
                "GET /a [throttle:6,1] -> App\\Http\\Controllers\\AController@show",
                "GET /b [can:view,dashboard] -> ShowDashboard@__invoke",
                "POST /c [] -> -",
                "GET|POST /d [auth] -> DController@handle",
                "ANY /hook/{config('hook.secret')} [] -> HookController@handle",
                "GET /e [] -> EController@e",
            ]
        );
    }

    #[test]
    fn resources_expand_to_their_actions() {
        let source = "
Route::prefix('api')->group(function () {
    Route::apiResource('users', UserController::class)->only(['index', 'show']);
    Route::resource('photos.comments', CommentController::class)
        ->except('create', 'edit')
        ->parameters(['comments' => 'note'])
        ->middleware('auth');
    Route::apiResource('categories', CategoryController::class)->names(['index' => 'cats']);
});
";
        assert_eq!(
            routes(source),
            [
                "GET /api/users [] -> UserController@index",
                "GET /api/users/{user} [] -> UserController@show",
                "GET /api/photos/{photo}/comments [auth] -> CommentController@index",
                "POST /api/photos/{photo}/comments [auth] -> CommentController@store",
                "GET /api/photos/{photo}/comments/{note} [auth] -> CommentController@show",
                "PUT|PATCH /api/photos/{photo}/comments/{note} [auth] -> CommentController@update",
                "DELETE /api/photos/{photo}/comments/{note} [auth] -> CommentController@destroy",
                "GET /api/categories [] -> CategoryController@index",
                "POST /api/categories [] -> CategoryController@store",
                "GET /api/categories/{category} [] -> CategoryController@show",
                "PUT|PATCH /api/categories/{category} [] -> CategoryController@update",
                "DELETE /api/categories/{category} [] -> CategoryController@destroy",
            ]
        );
    }

    #[test]
    fn mounts_name_the_route_files_other_files_load() {
        let mounts = |file: &str, source: &str| -> Vec<String> {
            scan(file, source, parse(source).root_node(), &Group::default())
                .mounts
                .into_iter()
                .map(|(file, group)| {
                    format!("{file} /{} [{}]", group.prefix, group.middleware.join(" "))
                })
                .collect()
        };
        assert_eq!(
            mounts(
                "bootstrap/app.php",
                "<?php\nreturn Application::configure(basePath: dirname(__DIR__))\n    ->withRouting(\n        web: __DIR__.'/../routes/web.php',\n        api: __DIR__.'/../routes/api.php',\n        apiPrefix: 'api/v1',\n        then: function () {\n            Route::middleware('api')->prefix('webhooks')->group(base_path('routes/webhooks.php'));\n        },\n    )->create();\n",
            ),
            [
                "routes/web.php / [web]",
                "routes/api.php /api/v1 [api]",
                "routes/webhooks.php /webhooks [api]",
            ]
        );
        assert_eq!(
            mounts(
                "app/Providers/RouteServiceProvider.php",
                "<?php\nclass RouteServiceProvider {\n    public function boot() {\n        $this->routes(function () {\n            Route::middleware('api')->prefix('api')->group(base_path('routes/api.php'));\n        });\n    }\n}\n",
            ),
            ["routes/api.php /api [api]"]
        );
        assert_eq!(
            mounts(
                "routes/web.php",
                "<?php\nRoute::middleware('auth')->group(function () {\n    require __DIR__.'/auth.php';\n});\n",
            ),
            ["routes/auth.php / [auth]"]
        );
    }
}
