//! Project lookups behind Rust receiver inference: what a type path names,
//! what a callee's signature returns, and which of several same-named
//! definitions a file means.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::bindings::assignment;
use super::crates::{crate_reaches, project_crate_dir};
use super::types::{Named, named_type, signature_return};
use crate::resolution::line_index::Lines;
use crate::resolution::name_matcher::rust_call::{PRELUDE_TRAITS, PRELUDE_TYPES};
use crate::resolution::name_matcher::rust_generics::{
    generic_bounds,
    impl_block_at,
    impl_blocks,
    supertraits,
};
use crate::resolution::name_matcher::rust_path::{
    crate_key,
    fn_definition,
    is_local_module_of_file,
    type_definition,
};
use crate::resolution::name_matcher::std_methods::is_std_method_name;
use crate::resolution::name_matcher::{LocalUse, UseBinding, UseLeaf};
use crate::resolution::types::{ResolutionContext, UnresolvedRef};
use crate::types::{Language, Node, NodeKind, Visibility};

/// How many `use`/alias hops a type path is followed through.
const MAX_HOPS: u8 = 6;

/// The crates of the standard library.
pub(super) const STD_CRATES: &[&str] = &["alloc", "core", "std"];

/// How many `Deref` targets a method call is followed through (`Session` → `EarlySession`).
pub(in crate::resolution::name_matcher) const MAX_AUTODEREF: u8 = 3;

/// A type or trait the std prelude brings into every module: std's wherever nothing in scope
/// shadows it, never a namesake another crate defines (rust-lang/rust's `#![no_core]` test
/// fixtures declare `Vec`, `Option`, `Default`).
fn is_prelude_name(name: &str) -> bool {
    PRELUDE_TYPES.contains(&name) || PRELUDE_TRAITS.contains(&name)
}

/// `impl Deref for Name<..> { type Target = Written; }` in a file: each type's target as
/// written.
fn deref_targets(file: &str, context: &dyn ResolutionContext) -> HashMap<String, String> {
    static IMPL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\bimpl\b[^{;]*?\bDeref\s+for\s+&?([A-Za-z_][A-Za-z0-9_]*)[^{;]*\{")
            .expect("valid deref impl regex")
    });
    static TARGET_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\btype\s+Target\s*=\s*([^;]+);").expect("valid deref target regex")
    });
    let Some(source) = context.read_file_arc(file) else {
        return HashMap::new();
    };
    let mut targets = HashMap::new();
    for captures in IMPL_RE.captures_iter(&source) {
        let (Some(name), Some(whole)) = (captures.get(1), captures.get(0)) else {
            continue;
        };
        let body = &source[whole.end()..];
        let body = &body[..body.find("\nimpl").unwrap_or(body.len())];
        if let Some(target) = TARGET_RE.captures(body).and_then(|c| c.get(1)) {
            targets
                .entry(name.as_str().to_string())
                .or_insert_with(|| target.as_str().trim().to_string());
        }
    }
    targets
}
/// How many supertrait levels a trait method is looked up through.
const MAX_SUPERTRAIT_DEPTH: u8 = 4;

/// A type a Rust file names, pinned down as far as the file allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::resolution::name_matcher) struct RustType {
    /// The type's own name (`CodeGraph`).
    pub(in crate::resolution::name_matcher) name: String,
    home: Home,
    /// A trait object or a generic's bound: the method runs whichever
    /// implementation the value has.
    dispatch: Option<Dispatch>,
}

/// How a call on a trait-typed value picks its implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::resolution::name_matcher) enum Dispatch {
    /// `dyn Trait` (behind `&`, `Box`, `Arc`, …): a vtable, at run time.
    Dynamic,
    /// A generic `T: Trait` or `impl Trait`: monomorphized per caller.
    Generic,
}

impl Dispatch {
    pub(in crate::resolution::name_matcher) fn as_str(self) -> &'static str {
        match self {
            Dispatch::Dynamic => "dynamic",
            Dispatch::Generic => "generic",
        }
    }
}

/// Where a type is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Home {
    /// Only the name is known (a type in scope without a `use` naming it),
    /// with the modules the file glob-imports (`use crate::fixture::*`).
    Anywhere { globs: Vec<String> },
    /// The type node the module tree found: `qualified` in `file`.
    Defined { file: String, qualified: String },
    /// A crate of the project, and the module its path names, if any.
    Project {
        scope: CrateScope,
        module: Option<String>,
    },
    /// A crate outside the project (`std`, `tree_sitter`), or a slice,
    /// tuple, or pointer: no project method runs on it. `krate` is the
    /// crate a path named (`tree_sitter` for `tree_sitter::Node`), when one
    /// did, and `path` the type's path inside it (`["bytes", "Regex"]`).
    External {
        krate: Option<String>,
        path: Vec<String>,
    },
    /// A generic parameter (`T` of `impl<T: Read + Unpin>`): only what its
    /// bounds declare runs on it — the project traits among them.
    Bounded { traits: Vec<RustType> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CrateScope {
    /// The crate with this key (`crate::`, `super::`, a local module).
    Key(String),
    /// Another crate of the workspace, by its source directory.
    Dir(String),
}

impl CrateScope {
    fn contains(&self, context: &dyn ResolutionContext, file_path: &str) -> bool {
        match self {
            CrateScope::Key(key) => crate_key(context, file_path) == *key,
            CrateScope::Dir(dir) => file_path.starts_with(dir.as_str()),
        }
    }
}

/// How near a definition is to what a reference names; smaller is nearer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    outside_home: bool,
    outside_module: bool,
    other_file: bool,
    outside_globs: bool,
    other_crate: bool,
    /// Directories the definition's file does not share with the
    /// reference's (integration-test files are one-file crates, so this
    /// separates `tests/a/fixture.rs` from `tests/b/fixture.rs`).
    distance: usize,
}

impl RustType {
    /// A type known by name alone; a prelude type or trait is std's.
    fn anywhere(name: &str) -> Self {
        let home = if is_prelude_name(name) {
            Home::External {
                krate: Some("std".to_string()),
                path: vec![name.to_string()],
            }
        } else {
            Home::Anywhere { globs: Vec::new() }
        };
        RustType {
            name: name.to_string(),
            home,
            dispatch: None,
        }
    }

    pub(super) fn external(name: &str) -> Self {
        RustType {
            name: name.to_string(),
            home: Home::External {
                krate: None,
                path: Vec::new(),
            },
            dispatch: None,
        }
    }

    /// The generic parameter `param`, bounded by the project traits
    /// `traits` (other bounds run no project method).
    pub(super) fn bounded(param: &str, traits: Vec<RustType>) -> Self {
        RustType {
            name: param.to_string(),
            home: Home::Bounded { traits },
            dispatch: Some(Dispatch::Generic),
        }
    }

    /// This type reached through `dyn`/`impl` (`dispatch`), when it is a
    /// project trait; any other type is returned as it is.
    pub(super) fn dispatched(
        mut self,
        dispatch: Dispatch,
        context: &dyn ResolutionContext,
    ) -> Self {
        if self.is_project_trait(context) {
            self.dispatch = Some(dispatch);
        }
        self
    }

    /// How a call on this type picks its implementation, when it is a
    /// trait object or a generic.
    pub(in crate::resolution::name_matcher) fn dispatch(&self) -> Option<Dispatch> {
        self.dispatch
    }

    /// The module tree placed this type on a project trait.
    pub(super) fn is_project_trait(&self, context: &dyn ResolutionContext) -> bool {
        self.trait_node(context).is_some()
    }

    /// The variant `variant` of this type, when the module tree placed it on a project enum
    /// (`hir::ExprKind::Block` through `use rustc_hir as hir;` and `pub use hir::*;`).
    pub(in crate::resolution::name_matcher) fn variant(
        &self,
        variant: &str,
        context: &dyn ResolutionContext,
    ) -> Option<Node> {
        let Home::Defined { file, qualified } = &self.home else {
            return None;
        };
        let wanted = format!("{qualified}::{variant}");
        context
            .get_nodes_in_file_named(file, variant)
            .into_iter()
            .find(|node| node.kind == NodeKind::EnumMember && node.qualified_name == wanted)
    }

    /// The project trait the module tree placed this type on.
    fn trait_node(&self, context: &dyn ResolutionContext) -> Option<Node> {
        match &self.home {
            Home::Defined { file, qualified } => context
                .get_nodes_by_name_and_kind(&self.name, NodeKind::Trait)
                .into_iter()
                .find(|node| node.file_path == *file && node.qualified_name == *qualified),
            _ => None,
        }
    }

    /// The type at `path` (its name last) of the crate `krate` outside the
    /// project.
    pub(super) fn in_crate(krate: &str, path: Vec<String>) -> Option<Self> {
        Some(RustType {
            name: path.last()?.clone(),
            home: Home::External {
                krate: Some(krate.to_string()),
                path,
            },
            dispatch: None,
        })
    }

    /// The crate outside the project a path placed this type in
    /// (`tree_sitter` for `tree_sitter::Node`), if one did.
    pub(in crate::resolution::name_matcher) fn external_crate(&self) -> Option<&str> {
        match &self.home {
            Home::External { krate, .. } => krate.as_deref(),
            _ => None,
        }
    }

    /// The type's path inside [`Self::external_crate`] (`["Node"]`,
    /// `["bytes", "Regex"]`).
    pub(in crate::resolution::name_matcher) fn external_path(&self) -> &[String] {
        match &self.home {
            Home::External { path, .. } if !path.is_empty() => path,
            _ => std::slice::from_ref(&self.name),
        }
    }

    /// The module tree found the definition this type names.
    pub(in crate::resolution::name_matcher) fn is_defined(&self) -> bool {
        matches!(self.home, Home::Defined { .. })
    }

    fn is_external(&self) -> bool {
        matches!(self.home, Home::External { .. })
    }

    /// The project defines this type (not merely a same-named one).
    pub(in crate::resolution::name_matcher) fn is_project_type(
        &self,
        context: &dyn ResolutionContext,
    ) -> bool {
        match &self.home {
            Home::Bounded { traits } => !traits.is_empty(),
            _ => !self.is_external() && is_rust_project_type(&self.name, context),
        }
    }

    /// [`Self::is_project_type`], for a type known by name or crate alone only when a crate the
    /// caller can reach (its own, a workspace crate) defines one.
    pub(in crate::resolution::name_matcher) fn is_reachable_project_type(
        &self,
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> bool {
        if !self.is_project_type(context) {
            return false;
        }
        if !matches!(self.home, Home::Anywhere { .. } | Home::Project { .. }) {
            return true;
        }
        context
            .get_nodes_by_name(&self.name)
            .iter()
            .filter(|node| {
                node.language == Language::Rust
                    && matches!(
                        node.kind,
                        NodeKind::Struct | NodeKind::Enum | NodeKind::Union | NodeKind::Trait
                    )
            })
            .any(|node| crate_reaches(&reference.file_path, &node.file_path, context))
    }

    /// The methods `Self::method` the project defines that match the type's
    /// home best, all tied (an inherent method and a trait impl's in the
    /// type's module, two impls of one file). An external type's methods
    /// are project methods only when no project type shares its name (an
    /// extension trait implemented for `Vec`).
    pub(in crate::resolution::name_matcher) fn methods<'a>(
        &self,
        method: &str,
        nodes: &'a [Node],
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Vec<&'a Node> {
        if let Home::Bounded { traits } = &self.home {
            // What the bounds declare: `T: Read + Seek` runs `Read::read`.
            let mut declared: Vec<&'a Node> = Vec::new();
            for bound in traits {
                for node in bound.methods(method, nodes, reference, context) {
                    if !declared.iter().any(|known| known.id == node.id) {
                        declared.push(node);
                    }
                }
            }
            return declared;
        }
        if let Some(declared) = self.trait_node(context) {
            return self.trait_methods(&declared, method, nodes, reference, context, 0);
        }
        let placed = self.external_crate();
        if self.is_external() && placed.is_none() && is_rust_project_type(&self.name, context) {
            return Vec::new();
        }
        let mut methods = methods_of(self, nodes, method, reference, context);
        if matches!(self.home, Home::Anywhere { .. } | Home::Project { .. }) {
            // A type known by name or by its crate alone is the caller's crate's or a workspace
            // crate's, never one a crate outside the workspace defines (a `tests/run-make/*`
            // crate's `Arena` for rustc's macro-generated `hir::Arena`).
            methods.retain(|node| crate_reaches(&reference.file_path, &node.file_path, context));
        }
        if self.is_external() {
            // Only a trait impl can add a method to another crate's type,
            // and a trait impl's method is never `pub`: a `pub` one is an
            // inherent method of a project namesake the index holds no
            // declaration of (tokio's `UnixDatagram` is declared inside a
            // `cfg_net_unix!` call, `mio::net::UnixDatagram::bind` is mio's).
            methods.retain(|node| {
                node.visibility
                    .is_none_or(|visibility| visibility == Visibility::Private)
            });
            // The trait impl must be reachable: in the caller's crate or a library crate, never
            // a one-file crate (rust-lang/rust's `tests/ui/*.rs` implement traits for `Vec`).
            let caller_crate = crate_key(context, &reference.file_path);
            methods.retain(|node| {
                let impl_crate = crate_key(context, &node.file_path);
                impl_crate == caller_crate || !impl_crate.ends_with(".rs")
            });
            // A method call on a std type runs std's own method of that name before any trait's.
            if placed.is_some_and(|krate| STD_CRATES.contains(&krate)) && is_std_method_name(method)
            {
                methods.clear();
            }
        }
        if let Some(krate) = placed {
            // The impl must name this same foreign type where it is
            // written (`use std::net::SocketAddr; impl Tr for SocketAddr`),
            // not a project namesake (tokio's unix `SocketAddr`).
            methods.retain(|candidate| {
                let owner = resolve_type(&self.name, &candidate.file_path, reference, context);
                match &owner.home {
                    Home::External {
                        krate: Some(other), ..
                    } => same_crate_family(krate, other),
                    Home::Anywhere { .. } => !is_rust_project_type(&self.name, context),
                    _ => false,
                }
            });
        }
        if let Home::Defined { file, qualified } = &self.home {
            // `Sender::send` of `broadcast.rs` is another `Sender`'s: keep
            // the methods whose impl names this type where it is written.
            let owned: Vec<Option<bool>> = methods
                .iter()
                .map(|candidate| {
                    type_definition(&self.name, &candidate.file_path, context)
                        .map(|owner| owner.file_path == *file && owner.qualified_name == *qualified)
                })
                .collect();
            let known = owned.contains(&Some(true));
            let mut keep = owned.iter().map(|owns| {
                if known {
                    *owns == Some(true)
                } else {
                    *owns != Some(false)
                }
            });
            methods.retain(|_| keep.next().unwrap_or(false));
            // An inherent method runs before a trait impl's of the same
            // name.
            let inherent = |node: &&Node| {
                impl_block_at(&node.file_path, node.start_line, context)
                    .is_some_and(|block| block.trait_path.is_none())
            };
            if methods.iter().any(inherent) {
                methods.retain(inherent);
            }
        }
        self.nearest(methods, reference, context)
    }

    /// The method `method` a project trait this type implements provides,
    /// when the type itself defines none: `impl LanguageExtractor for Ts {}`
    /// leaves `ts.get_return_type()` to the trait's default body. The impl
    /// is looked for where the type, the trait or the call is written;
    /// `None` unless exactly one trait provides the method.
    pub(in crate::resolution::name_matcher) fn provided_method<'a>(
        &self,
        method: &str,
        nodes: &'a [Node],
        context: &dyn ResolutionContext,
        reference: &UnresolvedRef,
    ) -> Option<&'a Node> {
        let Home::Defined { file, qualified } = &self.home else {
            return None;
        };
        let mut provided = nodes.iter().filter(|node| {
            if node.name != method {
                return false;
            }
            let Some(declared) = declaring_trait(node, context) else {
                return false;
            };
            [file, &declared.file_path, &reference.file_path]
                .into_iter()
                .any(|at| {
                    impl_blocks(at, context).iter().any(|block| {
                        block.self_name == self.name
                            && block.trait_path.as_deref().is_some_and(|path| {
                                implements(path, at, &declared, context)
                                    && type_definition(&self.name, at, context).is_none_or(|own| {
                                        own.file_path == *file && own.qualified_name == *qualified
                                    })
                            })
                    })
                })
        });
        match (provided.next(), provided.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    }

    /// The methods named `method` the trait `declared` (this type's node)
    /// declares in its body — `impl Semaphore for bounded::Semaphore { fn
    /// close }` beside it is also a `Semaphore::close`, an implementation —
    /// else those its project supertraits declare (`trait IntoUrl:
    /// IntoUrlSealed`), nearest first.
    fn trait_methods<'a>(
        &self,
        declared: &Node,
        method: &str,
        nodes: &'a [Node],
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
        depth: u8,
    ) -> Vec<&'a Node> {
        let mut methods = methods_of(self, nodes, method, reference, context);
        methods.retain(|node| {
            node.file_path == declared.file_path
                && declared.start_line <= node.start_line
                && node.start_line <= declared.end_line
        });
        if !methods.is_empty() || depth >= MAX_SUPERTRAIT_DEPTH {
            return methods;
        }
        for bound in supertraits(&self.name, &declared.file_path, context) {
            let supertrait = resolve_type(&bound, &declared.file_path, reference, context);
            let Some(node) = supertrait.trait_node(context) else {
                continue;
            };
            for found in
                supertrait.trait_methods(&node, method, nodes, reference, context, depth + 1)
            {
                if !methods.iter().any(|known| known.id == found.id) {
                    methods.push(found);
                }
            }
        }
        methods
    }

    /// The one method [`Self::methods`] finds, `None` when none or several.
    #[cfg(test)]
    pub(in crate::resolution::name_matcher) fn method<'a>(
        &self,
        method: &str,
        nodes: &'a [Node],
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<&'a Node> {
        match self.methods(method, nodes, reference, context).as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// The field `Self::field` the project declares, best match first.
    pub(super) fn field<'a>(
        &self,
        field: &str,
        nodes: &'a [Node],
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<&'a Node> {
        let exact = format!("{}::{field}", self.name);
        let suffix = format!("::{exact}");
        let mut fields: Vec<&Node> = nodes
            .iter()
            .filter(|node| {
                node.language == Language::Rust
                    && node.kind == NodeKind::Field
                    && (node.qualified_name == exact || node.qualified_name.ends_with(&suffix))
            })
            .collect();
        self.sort_by_home(&mut fields, reference, context);
        fields.first().copied()
    }

    /// What `*value` is for a value of this project type: the `Target` of an `impl Deref for`
    /// it written in the file declaring it (`Session` → `EarlySession`), resolved there.
    pub(in crate::resolution::name_matcher) fn deref_target(
        &self,
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<RustType> {
        if self.dispatch.is_some() || !self.is_project_type(context) {
            return None;
        }
        let nodes = context.get_nodes_by_name(&self.name);
        let declaration = self.struct_declaration(&nodes, reference, context)?;
        let file = declaration.file_path.clone();
        let targets = context.get_file_derived(&file, "rust-deref-targets", &mut || {
            Arc::new(deref_targets(&file, context))
        });
        let written = targets
            .downcast_ref::<HashMap<String, String>>()?
            .get(&self.name)?
            .clone();
        let path = written.split('<').next().unwrap_or(&written).trim();
        let target = resolve_type(path, &file, reference, context);
        (target.is_project_type(context) && target.name != self.name).then_some(target)
    }

    /// The project's `struct` declaration of this type: the one nearest the
    /// reference, `None` when none is or two tie.
    pub(super) fn struct_declaration<'a>(
        &self,
        nodes: &'a [Node],
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Option<&'a Node> {
        let suffix = format!("::{}", self.name);
        let structs: Vec<&Node> = nodes
            .iter()
            .filter(|node| {
                node.language == Language::Rust
                    && node.kind == NodeKind::Struct
                    && (node.qualified_name == self.name || node.qualified_name.ends_with(&suffix))
            })
            .collect();
        match self.nearest(structs, reference, context).as_slice() {
            [declaration] => Some(declaration),
            _ => None,
        }
    }

    /// Sort `nodes` (definitions named like this type or its members) by
    /// how well they match its home, then by nearness to `reference`.
    fn sort_by_home(
        &self,
        nodes: &mut [&Node],
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) {
        let here = crate_key(context, &reference.file_path);
        nodes.sort_by_cached_key(|node| self.rank(node, &reference.file_path, &here, context));
    }

    fn rank(&self, node: &Node, file: &str, here: &str, context: &dyn ResolutionContext) -> Rank {
        let path = node.file_path.as_str();
        let (in_home, in_module, in_globs) = match &self.home {
            Home::Project { scope, module } => (
                scope.contains(context, path),
                module
                    .as_deref()
                    .is_some_and(|module| file_is_module(path, module)),
                false,
            ),
            Home::Anywhere { globs } => (
                true,
                false,
                globs.iter().any(|module| file_is_module(path, module)),
            ),
            Home::Defined { file: defined, .. } => (
                crate_key(context, path) == crate_key(context, defined),
                path == defined,
                false,
            ),
            Home::External { .. } | Home::Bounded { .. } => (true, false, false),
        };
        let shared = path
            .split('/')
            .zip(file.split('/'))
            .take_while(|(a, b)| a == b)
            .count();
        Rank {
            outside_home: !in_home,
            outside_module: !in_module,
            other_file: path != file,
            outside_globs: !in_globs,
            other_crate: crate_key(context, path) != here,
            distance: path.split('/').count().saturating_sub(shared),
        }
    }

    /// The nearest of `nodes` (all tied for nearest).
    fn nearest<'a>(
        &self,
        mut nodes: Vec<&'a Node>,
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Vec<&'a Node> {
        let here = crate_key(context, &reference.file_path);
        let Some(best) = nodes
            .iter()
            .map(|node| self.rank(node, &reference.file_path, &here, context))
            .min()
        else {
            return nodes;
        };
        nodes.retain(|node| self.rank(node, &reference.file_path, &here, context) == best);
        nodes
    }
}

/// The project trait whose body declares the method `node`.
fn declaring_trait(node: &Node, context: &dyn ResolutionContext) -> Option<Node> {
    if node.language != Language::Rust || node.kind != NodeKind::Method {
        return None;
    }
    let (owner, _) = node.qualified_name.rsplit_once("::")?;
    let owner = owner.rsplit("::").next().unwrap_or(owner);
    context
        .get_nodes_in_file_named(&node.file_path, owner)
        .into_iter()
        .find(|candidate| {
            candidate.kind == NodeKind::Trait
                && candidate.start_line <= node.start_line
                && node.start_line <= candidate.end_line
        })
}

/// The trait path `written` in `file` names the trait `declared`.
fn implements(written: &str, file: &str, declared: &Node, context: &dyn ResolutionContext) -> bool {
    if written.rsplit("::").next() != Some(declared.name.as_str()) {
        return false;
    }
    match type_definition(written, file, context) {
        Some(found) => {
            found.file_path == declared.file_path && found.qualified_name == declared.qualified_name
        }
        // Nothing in scope binds the name: a prelude trait is std's (`impl Iterator for
        // BitIter` is never rustdoc-gui's `scroll_traits::Iterator`), any other one a trait of a
        // crate the impl can reach.
        None => !is_prelude_name(written) && crate_reaches(file, &declared.file_path, context),
    }
}

/// Two crate names a path may place one type in: equal, or both of the
/// toolchain (`std::net::SocketAddr` is `core::net::SocketAddr`).
fn same_crate_family(a: &str, b: &str) -> bool {
    const TOOLCHAIN: &[&str] = &["std", "core", "alloc"];
    a == b || (TOOLCHAIN.contains(&a) && TOOLCHAIN.contains(&b))
}

fn is_type_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Struct | NodeKind::Enum | NodeKind::Union | NodeKind::Trait | NodeKind::TypeAlias
    )
}

/// `name` is a struct, enum, union, trait, or type alias the project defines.
fn is_rust_project_type(name: &str, context: &dyn ResolutionContext) -> bool {
    context
        .get_nodes_by_name(name)
        .iter()
        .any(|node| node.language == Language::Rust && is_type_kind(node.kind))
}

/// `file_path` holds module `module` (`…/module.rs` or `…/module/mod.rs`).
pub(in crate::resolution::name_matcher) fn file_is_module(file_path: &str, module: &str) -> bool {
    let mut parts = file_path.rsplit('/');
    let file = parts.next().unwrap_or_default();
    let stem = file.strip_suffix(".rs").unwrap_or(file);
    stem == module || (stem == "mod" && parts.next() == Some(module))
}

/// What a written type means in `file`.
pub(super) fn resolve_named(
    named: Named<'_>,
    self_ty: Option<&RustType>,
    file: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<RustType> {
    match named {
        Named::SelfType => self_ty.cloned(),
        Named::Structural(name) => Some(RustType::external(name)),
        Named::Path(path) => Some(
            generic_param(path, file, reference, context)
                .unwrap_or_else(|| resolve_type(path, file, reference, context)),
        ),
    }
}

/// `path` written in the reference's own file is a generic parameter of an
/// item around the reference (`R` in `impl<R: AsyncRead> … { self.inner:
/// R }`): the type its project-trait bounds make it. A generic shadows any
/// project type of its name.
pub(in crate::resolution::name_matcher) fn generic_param(
    path: &str,
    file: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<RustType> {
    if path.contains("::") || file != reference.file_path {
        return None;
    }
    let bounds = generic_bounds(path, reference, context)?;
    let traits = bounds
        .iter()
        .map(|bound| resolve_type(bound, file, reference, context))
        .filter(|bound| bound.is_project_trait(context))
        .collect();
    Some(RustType::bounded(path, traits))
}

/// What the type path `path`, written in `file`, names: `use` declarations
/// and type aliases followed, the crate its first segment names recorded.
pub(in crate::resolution::name_matcher) fn resolve_type(
    path: &str,
    file: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> RustType {
    let mut path = path.to_string();
    let mut file = file.to_string();
    for _ in 0..MAX_HOPS {
        let resolved = resolve_path(&path, &file, context);
        match resolved {
            Resolved::Type(ty) => match alias_target(&ty, reference, context) {
                Some((target, alias_file)) => {
                    path = target;
                    file = alias_file;
                }
                None => return ty,
            },
            Resolved::Rewritten(rewritten) => path = rewritten,
        }
    }
    RustType::anywhere(path.rsplit("::").next().unwrap_or_default())
}

enum Resolved {
    Type(RustType),
    /// The path with a `use`d first segment replaced by what it imports.
    Rewritten(String),
}

fn resolve_path(path: &str, file: &str, context: &dyn ResolutionContext) -> Resolved {
    let segments: Vec<&str> = path.split("::").filter(|part| !part.is_empty()).collect();
    let name = segments.last().copied().unwrap_or_default();
    let Some((&root, rest)) = segments.split_first() else {
        return Resolved::Type(RustType::anywhere(name));
    };
    if let Some(mut full) = use_path(root, file, context) {
        // `use a::b::Name [as root];` then `root::…`: continue from `a::b::Name`.
        full.extend(rest.iter().map(|part| part.to_string()));
        if full != segments {
            return Resolved::Rewritten(full.join("::"));
        }
    }
    if rest.is_empty() {
        let home = match type_definition(name, file, context) {
            Some(node) => Home::Defined {
                file: node.file_path,
                qualified: node.qualified_name,
            },
            None if is_prelude_name(name) => Home::External {
                krate: Some("std".to_string()),
                path: vec![name.to_string()],
            },
            None => Home::Anywhere {
                globs: glob_modules(file, context),
            },
        };
        return Resolved::Type(RustType {
            name: name.to_string(),
            home,
            dispatch: None,
        });
    }
    let module = (segments.len() >= 3).then(|| segments[segments.len() - 2].to_string());
    let home = match root {
        "crate" | "$crate" | "self" | "super" => Home::Project {
            scope: CrateScope::Key(crate_key(context, file)),
            module,
        },
        "Self" => Home::Anywhere { globs: Vec::new() },
        _ => match project_crate_dir(root, context) {
            Some(dir) => Home::Project {
                scope: CrateScope::Dir(dir),
                module,
            },
            None if is_local_module(root, file, context) => Home::Project {
                scope: CrateScope::Key(crate_key(context, file)),
                module: module.or_else(|| Some(root.to_string())),
            },
            None => Home::External {
                krate: Some(root.to_string()),
                path: rest.iter().map(|segment| segment.to_string()).collect(),
            },
        },
    };
    // A project path the module tree follows to its type pins the file, a file of the crate
    // the path names (`crate::Arena` is never another crate's `Arena`).
    let home = match home {
        Home::Project { scope, module } => match type_definition(path, file, context)
            .filter(|node| scope.contains(context, &node.file_path))
        {
            Some(node) => Home::Defined {
                file: node.file_path,
                qualified: node.qualified_name,
            },
            None => Home::Project { scope, module },
        },
        home => home,
    };
    Resolved::Type(RustType {
        name: name.to_string(),
        home,
        dispatch: None,
    })
}

/// The crate outside the project, and the path inside it, that `path`
/// written in `file` names — `use` declarations followed: `from_str` after
/// `use serde_json::from_str;` is (`serde_json`, [`from_str`]), and
/// `Node::new` after `use tree_sitter::Node;` is (`tree_sitter`, [`Node`,
/// `new`]). `None` for a project path (`crate::`, a workspace crate, a
/// local module) or a bare name no `use` places.
pub(in crate::resolution::name_matcher) fn external_path(
    path: &str,
    file: &str,
    context: &dyn ResolutionContext,
) -> Option<(String, Vec<String>)> {
    let mut segments: Vec<String> = path
        .split("::")
        .map(str::trim)
        .filter(|part| !part.is_empty() && !part.starts_with('<'))
        .map(str::to_string)
        .collect();
    for _ in 0..MAX_HOPS {
        let (root, rest) = segments.split_first()?;
        if let Some(mut full) = use_path(root, file, context) {
            full.extend(rest.iter().cloned());
            if full != segments {
                segments = full;
                continue;
            }
        }
        if rest.is_empty()
            || matches!(
                root.as_str(),
                "crate" | "$crate" | "self" | "super" | "Self"
            )
            || project_crate_dir(root, context).is_some()
            || is_local_module(root, file, context)
        {
            return None;
        }
        return Some((root.clone(), rest.to_vec()));
    }
    None
}

/// The modules `file` glob-imports: `use crate::fixture::*` -> `fixture`.
fn glob_modules(file: &str, context: &dyn ResolutionContext) -> Vec<String> {
    context
        .get_rust_use_leaves(file)
        .iter()
        .filter(|found| found.leaf.binding == UseBinding::Glob)
        .filter_map(|found| found.leaf.path.last().cloned())
        .filter(|module| !matches!(module.as_str(), "crate" | "self" | "super"))
        .collect()
}

/// The full path a `use` in `file` binds `name` to (`use a::b as name`,
/// or `use a::name::{self}` for a module).
fn use_path(name: &str, file: &str, context: &dyn ResolutionContext) -> Option<Vec<String>> {
    let binds = |leaf: &UseLeaf| match &leaf.binding {
        UseBinding::Name(bound) | UseBinding::Module(bound) => bound == name,
        UseBinding::Glob => false,
    };
    let declared = context
        .get_rust_use_leaves(file)
        .iter()
        .map(|found| &found.leaf)
        .find(|leaf| binds(leaf))
        .cloned();
    declared
        .or_else(|| {
            fn_local_uses(file, context)
                .iter()
                .find(|local| binds(&local.leaf))
                .map(|local| local.leaf.clone())
        })
        .map(|leaf| leaf.path)
}

/// `use` declarations written inside fn bodies, which the index keeps no
/// Import node for.
pub(in crate::resolution::name_matcher) fn fn_local_uses(
    file: &str,
    context: &dyn ResolutionContext,
) -> Arc<[LocalUse]> {
    context.get_rust_fn_local_uses(file)
}

/// `root` is a module in scope in `file` (a 2018-edition relative path):
/// a same-named module elsewhere in the crate is not (tokio's
/// `crate::loom::std` leaves `std::sync::Arc` std's).
fn is_local_module(root: &str, file: &str, context: &dyn ResolutionContext) -> bool {
    is_local_module_of_file(context, file, root)
}

/// When the definition `ty` names is a type alias: the aliased type as
/// written, and the file it is written in.
fn alias_target(
    ty: &RustType,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<(String, String)> {
    if ty.is_external() {
        return None;
    }
    let nodes = context.get_nodes_by_name(&ty.name);
    let mut types: Vec<&Node> = nodes
        .iter()
        .filter(|node| node.language == Language::Rust && is_type_kind(node.kind))
        .collect();
    ty.sort_by_home(&mut types, reference, context);
    let alias = types
        .first()
        .filter(|node| node.kind == NodeKind::TypeAlias)?;
    let target = aliased_text(alias, context)?;
    match named_type(&target)? {
        Named::Path(path) => Some((path.to_string(), alias.file_path.clone())),
        Named::SelfType | Named::Structural(_) => None,
    }
}

/// The text right of `=` in `type Name<..> = Type;`.
fn aliased_text(alias: &Node, context: &dyn ResolutionContext) -> Option<String> {
    let source = context.read_file_arc(&alias.file_path)?;
    let start = alias.start_line.saturating_sub(1) as usize;
    let length = (alias.end_line.max(alias.start_line) as usize).saturating_sub(start);
    let lines = Lines::of(&source);
    let declaration = lines
        .span()
        .slice(start..lines.str_lines_len())
        .slice(0..length.max(1))
        .join(" ");
    let equals = assignment(&declaration)?;
    Some(
        declaration[equals + 1..]
            .split(';')
            .next()?
            .trim()
            .to_string(),
    )
}

/// Methods named `method` on the type `ty` (`Ty::method`), best match first.
fn methods_of<'a>(
    ty: &RustType,
    nodes: &'a [Node],
    method: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Vec<&'a Node> {
    let exact = format!("{}::{method}", ty.name);
    let suffix = format!("::{exact}");
    let mut methods: Vec<&Node> = nodes
        .iter()
        .filter(|node| {
            node.language == Language::Rust
                && node.kind == NodeKind::Method
                && (node.qualified_name == exact || node.qualified_name.ends_with(&suffix))
        })
        .collect();
    ty.sort_by_home(&mut methods, reference, context);
    methods
}

/// The return type written on the associated fn `owner::name`, with the
/// file it is written in.
pub(super) fn assoc_fn_return(
    owner: &RustType,
    name: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<(String, String)> {
    let nodes = context.get_nodes_by_name(name);
    let candidates = methods_of(owner, &nodes, name, reference, context);
    agreed_return(
        owner.nearest(candidates, reference, context),
        Some(&owner.name),
    )
}

/// The return type written on the free fn at `path` (`load`, `graph::load`)
/// called from the reference's file, with the file it is written in.
pub(super) fn free_fn_return(
    path: &str,
    reference: &UnresolvedRef,
    context: &dyn ResolutionContext,
) -> Option<(String, String)> {
    // The module tree names the fn: `mpsc::channel`, not `oneshot::channel`.
    if let Some(defined) = fn_definition(path, &reference.file_path, context) {
        return agreed_return(vec![&defined], None);
    }
    // A path or `use` pins the fn's crate and module like a type's.
    let home = resolve_type(path, &reference.file_path, reference, context);
    if home.is_external() {
        return None;
    }
    let nodes = context.get_nodes_by_name(&home.name);
    let candidates: Vec<&Node> = nodes
        .iter()
        .filter(|node| node.language == Language::Rust && node.kind == NodeKind::Function)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    agreed_return(home.nearest(candidates, reference, context), None)
}

/// The return type the candidates agree on (`Self` and `owner` alike), and
/// the first one's file.
fn agreed_return(candidates: Vec<&Node>, owner: Option<&str>) -> Option<(String, String)> {
    let returns: Option<Vec<&str>> = candidates
        .iter()
        .map(|node| node.signature.as_deref().and_then(signature_return))
        .collect();
    let returns = returns?;
    let first = *returns.first()?;
    let same = |text: &str| match owner {
        Some(owner) if text == "Self" => owner.to_string(),
        _ => text.to_string(),
    };
    let distinct: HashSet<String> = returns.iter().map(|text| same(text)).collect();
    let file = candidates.first()?.file_path.clone();
    (distinct.len() == 1).then(|| (first.to_string(), file))
}
