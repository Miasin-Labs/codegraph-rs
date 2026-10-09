//! What Laravel adds around a route's controller action, appended to the
//! route's decorators after its own middleware:
//!
//! - the controller's middleware, which Laravel runs as the route's:
//!   `$this->middleware(..)` (with `->only(..)`/`->except(..)` or an options
//!   array) and `$this->authorizeResource(Model::class)` in its constructor,
//!   or a `HasMiddleware` controller's static `middleware()` list
//!   (`'auth'`, `new Middleware('can:..', only: [..])`);
//! - `authorize:Request` for a parameter typed with a project `FormRequest`
//!   whose `authorize()` does more than `return true;` — Laravel calls it
//!   before the action and answers 403 when it fails;
//! - `bind:$param` for a parameter Laravel binds implicitly to a record it
//!   loads by the path's key from the whole table: typed with a project
//!   Eloquent model and named like a path placeholder (`{contact}`, or the
//!   snake case of the name), neither resolved through the placeholder
//!   before it (`scopeBindings()`, or a `{child:field}` key) nor by the
//!   model's own `resolveRouteBinding`.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use tree_sitter::{Node as Syntax, Tree};

use super::{Route, Scan, Scanner};
use crate::extraction::grammars::create_parser;
use crate::resolution::frameworks::laravel::eloquent;
use crate::resolution::php_classes::{self, ClassName, Lineage};
use crate::resolution::types::ResolutionContext;
use crate::types::{Language, Node};

const FORM_REQUEST: &str = "Illuminate\\Foundation\\Http\\FormRequest";

/// `authorizeResource`'s abilities per resource action; the actions
/// before `show` take no model (the policy gets the class).
const RESOURCE_ABILITIES: &[(&str, &str)] = &[
    ("index", "viewAny"),
    ("create", "create"),
    ("store", "create"),
    ("show", "view"),
    ("edit", "update"),
    ("update", "update"),
    ("destroy", "delete"),
];

static LOGGED_IN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:true|\(bool\)(?:\$this->user\(\)|auth\(\)->user\(\))|\$this->user\(\)!==?null|auth\(\)->check\(\)|Auth::check\(\))$",
    )
    .expect("valid logged-in regex")
});

static PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{(\w+)(:\w+)?\??\}").expect("valid placeholder regex"));

/// Middleware a controller applies to some of its actions.
struct Applied {
    middleware: String,
    only: Option<Vec<String>>,
    except: Vec<String>,
}

impl Applied {
    fn applies_to(&self, action: &str) -> bool {
        self.only
            .as_ref()
            .is_none_or(|only| only.iter().any(|kept| kept == action))
            && !self.except.iter().any(|dropped| dropped == action)
    }
}

/// Controller files parsed once per pass.
pub(super) struct Actions<'c> {
    context: &'c dyn ResolutionContext,
    parsed: HashMap<String, Option<(String, Tree)>>,
}

impl<'c> Actions<'c> {
    pub(super) fn new(context: &'c dyn ResolutionContext) -> Self {
        Self {
            context,
            parsed: HashMap::new(),
        }
    }

    /// What Laravel adds around `route`'s action (declared in `file`).
    pub(super) fn decorators(&mut self, route: &Route, file: &str) -> Vec<String> {
        let Some(handler) = route.handler.as_deref() else {
            return Vec::new();
        };
        let line = route.start.row as u32 + 1;
        let Some((lineage, method)) = super::handler(handler, file, line, self.context) else {
            return Vec::new();
        };
        let mut added: Vec<String> = self
            .controller_middleware(&lineage)
            .into_iter()
            .filter(|applied| applied.applies_to(&method.name))
            .map(|applied| applied.middleware)
            .collect();
        added.extend(self.parameters(&method, route));
        added
    }

    /// `f` on the declaration of `node` (a class or method node) in its
    /// file's syntax tree.
    fn declaration<T>(
        &mut self,
        node: &Node,
        kind: &str,
        f: impl FnOnce(&Scanner<'_>, Syntax<'_>) -> T,
    ) -> Option<T> {
        let context = self.context;
        let (source, tree) = self
            .parsed
            .entry(node.file_path.clone())
            .or_insert_with(|| {
                let source = context.read_file(&node.file_path)?;
                let tree = create_parser(Language::Php)?.parse(&source, None)?;
                Some((source, tree))
            })
            .as_ref()?;
        let scanner = Scanner {
            file: &node.file_path,
            source,
            scan: Scan::default(),
        };
        let declaration = declarations(tree.root_node(), kind)
            .into_iter()
            .filter(|found| {
                found
                    .child_by_field_name("name")
                    .is_some_and(|name| scanner.text(name) == node.name)
            })
            .min_by_key(|found| {
                (found.start_position().row as u32 + 1).abs_diff(node.start_line)
            })?;
        Some(f(&scanner, declaration))
    }

    /// The middleware the controller of `lineage` applies: a `HasMiddleware`
    /// static `middleware()`, else what its constructor (and the parent
    /// constructors it calls) registers.
    fn controller_middleware(&mut self, lineage: &Lineage) -> Vec<Applied> {
        for member in &lineage.members {
            let listed = self.declaration(member, "class_declaration", |scanner, class| {
                method_in(scanner, class, "middleware")
                    .filter(|method| is_static(scanner, *method))
                    .map(|method| static_middleware(scanner, method))
            });
            if let Some(Some(listed)) = listed {
                return listed;
            }
        }
        let mut applied = Vec::new();
        for member in &lineage.members {
            let found = self.declaration(member, "class_declaration", |scanner, class| {
                method_in(scanner, class, "__construct")
                    .map(|constructor| constructor_middleware(scanner, constructor))
            });
            if let Some(Some((registered, calls_parent))) = found {
                applied.extend(registered);
                if !calls_parent {
                    break;
                }
            }
        }
        applied
    }

    /// `authorize:` and `bind:` decorators for the parameters of `method`.
    fn parameters(&mut self, method: &Node, route: &Route) -> Vec<String> {
        let typed = self
            .declaration(method, "method_declaration", |scanner, declaration| {
                typed_parameters(scanner, declaration)
            })
            .unwrap_or_default();
        let placeholders: Vec<(String, bool)> = PLACEHOLDER_RE
            .captures_iter(&route.path)
            .map(|found| (found[1].to_string(), found.get(2).is_some()))
            .collect();
        let mut added = Vec::new();
        for (written, param) in typed {
            let Some(ClassName::Project(class)) = php_classes::resolve_class_name(
                &written,
                &method.file_path,
                method.start_line,
                self.context,
            ) else {
                continue;
            };
            let lineage = php_classes::lineage(*class, self.context);
            if is_form_request(&lineage) {
                if let Some(authorize) =
                    php_classes::find_method(&lineage, "authorize", self.context)
                {
                    let trivial = self
                        .declaration(&authorize, "method_declaration", returns_only_true)
                        .unwrap_or(false);
                    if !trivial {
                        added.push(format!("authorize:{written}"));
                    }
                }
            } else if eloquent::Eloquent::of(self.context).is_model(&lineage) {
                let name = param.trim_start_matches('$');
                let snake = snake_case(name);
                let Some(at) = placeholders
                    .iter()
                    .position(|(placeholder, _)| *placeholder == name || *placeholder == snake)
                else {
                    continue;
                };
                let keyed = placeholders[at].1;
                let scoped = at > 0
                    && route.scope_bindings != Some(false)
                    && (route.scope_bindings == Some(true) || keyed);
                let custom = ["resolveRouteBinding", "resolveRouteBindingQuery"]
                    .iter()
                    .any(|resolver| {
                        php_classes::find_method(&lineage, resolver, self.context).is_some()
                    });
                if !scoped && !custom {
                    added.push(format!("bind:{param}"));
                }
            }
        }
        added
    }
}

fn is_form_request(lineage: &Lineage) -> bool {
    lineage.external_parent.as_deref().is_some_and(|parent| {
        parent
            .trim_start_matches('\\')
            .eq_ignore_ascii_case(FORM_REQUEST)
    })
}

/// Every node of `kind` under `root`.
fn declarations<'t>(root: Syntax<'t>, kind: &str) -> Vec<Syntax<'t>> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == kind {
            found.push(node);
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    found.sort_by_key(|node| node.start_byte());
    found
}

/// The method `name` declared in `class`'s body.
fn method_in<'t>(scanner: &Scanner<'_>, class: Syntax<'t>, name: &str) -> Option<Syntax<'t>> {
    let body = class.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let found = body.named_children(&mut cursor).find(|member| {
        member.kind() == "method_declaration"
            && member
                .child_by_field_name("name")
                .is_some_and(|found| scanner.text(found) == name)
    });
    found
}

fn is_static(scanner: &Scanner<'_>, method: Syntax<'_>) -> bool {
    let mut cursor = method.walk();
    let found = method
        .children(&mut cursor)
        .any(|child| child.kind() == "static_modifier" || scanner.text(child) == "static");
    found
}

/// A `HasMiddleware` controller's `middleware()`: the array it returns.
fn static_middleware(scanner: &Scanner<'_>, method: Syntax<'_>) -> Vec<Applied> {
    let mut applied = Vec::new();
    for statement in declarations(method, "return_statement") {
        let Some(list) = statement.named_child(0) else {
            continue;
        };
        for item in scanner.elements(list).into_iter().map(|(_, item)| item) {
            if item.kind() != "object_creation_expression" {
                applied.extend(named_middleware(scanner, item).into_iter().map(everywhere));
                continue;
            }
            let mut cursor = item.walk();
            let class = item
                .named_children(&mut cursor)
                .find(|child| matches!(child.kind(), "name" | "qualified_name"));
            if !class
                .is_some_and(|class| scanner.text(class).rsplit('\\').next() == Some("Middleware"))
            {
                continue;
            }
            let Some(arguments) = item
                .named_children(&mut item.walk())
                .find(|child| child.kind() == "arguments")
            else {
                continue;
            };
            let args = scanner.arguments(arguments);
            let named = |name: &str, position: usize| {
                args.iter()
                    .find(|arg| arg.name.as_deref() == Some(name))
                    .or_else(|| args.get(position).filter(|arg| arg.name.is_none()))
                    .map(|arg| arg.value)
            };
            let listed = |value: Option<Syntax<'_>>| -> Option<Vec<String>> {
                value.map(|value| strings(scanner, value))
            };
            let only = listed(named("only", 1));
            let except = listed(named("except", 2)).unwrap_or_default();
            for middleware in named("middleware", 0)
                .map(|value| named_middleware(scanner, value))
                .unwrap_or_default()
            {
                applied.push(Applied {
                    middleware,
                    only: only.clone(),
                    except: except.clone(),
                });
            }
        }
    }
    applied
}

/// What a constructor registers with `$this->middleware(..)` and
/// `$this->authorizeResource(..)`, and whether it calls the parent's.
fn constructor_middleware(scanner: &Scanner<'_>, constructor: Syntax<'_>) -> (Vec<Applied>, bool) {
    let mut applied = Vec::new();
    let mut calls_parent = false;
    for call in declarations(constructor, "scoped_call_expression") {
        let named = |field: &str, text: &str| {
            call.child_by_field_name(field)
                .is_some_and(|node| scanner.text(node).eq_ignore_ascii_case(text))
        };
        calls_parent |= named("scope", "parent") && named("name", "__construct");
    }
    for call in declarations(constructor, "member_call_expression") {
        let on_this = call
            .child_by_field_name("object")
            .is_some_and(|object| scanner.text(object) == "$this");
        let (Some(name), Some(arguments), true) = (
            call.child_by_field_name("name"),
            call.child_by_field_name("arguments"),
            on_this,
        ) else {
            continue;
        };
        let args = scanner.arguments(arguments);
        match scanner.text(name) {
            "middleware" => {
                let (mut only, mut except) = options(scanner, args.get(1).map(|arg| arg.value));
                // `->only(..)` / `->except(..)` chained on the registration.
                let mut link = call;
                while let Some(outer) = link
                    .parent()
                    .filter(|outer| outer.kind() == "member_call_expression")
                {
                    let listed: Vec<String> = outer
                        .child_by_field_name("arguments")
                        .map(|arguments| {
                            scanner
                                .arguments(arguments)
                                .iter()
                                .flat_map(|arg| strings(scanner, arg.value))
                                .collect()
                        })
                        .unwrap_or_default();
                    match outer
                        .child_by_field_name("name")
                        .map(|name| scanner.text(name))
                    {
                        Some("only") => only = Some(listed),
                        Some("except") => except.extend(listed),
                        _ => {}
                    }
                    link = outer;
                }
                for middleware in args
                    .first()
                    .map(|arg| named_middleware(scanner, arg.value))
                    .unwrap_or_default()
                {
                    applied.push(Applied {
                        middleware,
                        only: only.clone(),
                        except: except.clone(),
                    });
                }
            }
            "authorizeResource" => {
                let Some(model) = args.first().and_then(|arg| scanner.class(arg.value)) else {
                    continue;
                };
                let (only, except) = options(scanner, args.get(2).map(|arg| arg.value));
                let parameter = args
                    .get(1)
                    .map(|arg| scanner.string(arg.value))
                    .filter(|parameter| !parameter.is_empty() && parameter != "{null}")
                    .unwrap_or_else(|| snake_case(model.rsplit('\\').next().unwrap_or(&model)));
                for (at, (action, ability)) in RESOURCE_ABILITIES.iter().enumerate() {
                    if only
                        .as_ref()
                        .is_some_and(|only| !only.iter().any(|kept| kept == action))
                    {
                        continue;
                    }
                    let subject = if at < 3 { &model } else { &parameter };
                    applied.push(Applied {
                        middleware: format!("can:{ability},{subject}"),
                        only: Some(vec![action.to_string()]),
                        except: except.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    (applied, calls_parent)
}

/// The `only` / `except` lists of an options array (`['only' => [..]]`).
fn options(scanner: &Scanner<'_>, array: Option<Syntax<'_>>) -> (Option<Vec<String>>, Vec<String>) {
    let mut only = None;
    let mut except = Vec::new();
    for (key, value) in array
        .map(|array| scanner.elements(array))
        .unwrap_or_default()
    {
        match key.map(|key| scanner.string(key)).as_deref() {
            Some("only") => only = Some(strings(scanner, value)),
            Some("except") => except.extend(strings(scanner, value)),
            _ => {}
        }
    }
    (only, except)
}

/// An array's string values, or the string itself.
fn strings(scanner: &Scanner<'_>, value: Syntax<'_>) -> Vec<String> {
    scanner
        .elements_or_self(value)
        .into_iter()
        .map(|value| scanner.string(value))
        .collect()
}

/// Middleware as written, without closures (they have no name to read).
fn named_middleware(scanner: &Scanner<'_>, value: Syntax<'_>) -> Vec<String> {
    scanner
        .elements_or_self(value)
        .into_iter()
        .filter(|value| !matches!(value.kind(), "anonymous_function" | "arrow_function"))
        .flat_map(|value| scanner.middleware_values(value))
        .collect()
}

fn everywhere(middleware: String) -> Applied {
    Applied {
        middleware,
        only: None,
        except: Vec::new(),
    }
}

/// `(type as written, $name)` of each parameter with a class type.
fn typed_parameters(scanner: &Scanner<'_>, method: Syntax<'_>) -> Vec<(String, String)> {
    let Some(parameters) = method.child_by_field_name("parameters") else {
        return Vec::new();
    };
    let mut cursor = parameters.walk();
    parameters
        .named_children(&mut cursor)
        .filter(|parameter| parameter.kind() == "simple_parameter")
        .filter_map(|parameter| {
            let mut ty = parameter.child_by_field_name("type")?;
            if ty.kind() == "optional_type" {
                ty = ty.named_child(0)?;
            }
            (ty.kind() == "named_type").then_some(())?;
            let name = parameter.child_by_field_name("name")?;
            Some((scanner.text(ty).to_string(), scanner.text(name).to_string()))
        })
        .collect()
}

/// Whether `method`'s body is one `return` of `true` or of whether a user
/// is logged in (`(bool) $this->user()`), which the `auth` middleware
/// already answers.
fn returns_only_true(scanner: &Scanner<'_>, method: Syntax<'_>) -> bool {
    let Some(body) = method.child_by_field_name("body") else {
        return false;
    };
    let mut cursor = body.walk();
    let statements: Vec<Syntax<'_>> = body
        .named_children(&mut cursor)
        .filter(|statement| statement.kind() != "comment")
        .collect();
    matches!(statements.as_slice(), [statement]
        if statement.kind() == "return_statement"
            && statement
                .named_child(0)
                .is_some_and(|value| LOGGED_IN_RE.is_match(&scanner.text(value).replace(char::is_whitespace, ""))))
}

/// Laravel's `Str::snake`: `premiumInsight` → `premium_insight`.
fn snake_case(name: &str) -> String {
    let mut snake = String::with_capacity(name.len() + 4);
    for (at, ch) in name.chars().enumerate() {
        if ch.is_uppercase() && at > 0 {
            snake.push('_');
        }
        snake.extend(ch.to_lowercase());
    }
    snake
}
