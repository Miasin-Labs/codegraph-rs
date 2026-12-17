# Resolution

How references become edges (`src/resolution/`). Binding rules: CLAUDE.md
"Resolution"; measurements: docs/evidence.md.

## Call targets (all languages)

**A call lands only on what it can run** (`resolution/call_target.rs`, all
languages): `admits` keeps a call off `import`/`export` bindings (even
same-file), off a field/property/constant/variable unless it is in the
caller's file or the import resolver found it (never from PHP/Java), and off a
language outside the caller's runtime (`share_runtime`: web, JVM, .NET, native
C-ABI incl. Rust/Swift, …; `unknown` excludes nothing). Exact/fuzzy filter
candidates so the next one wins; other strategies' picks fall through.
Framework resolvers (the deliberate bridges: Tauri, Swift/ObjC, RN, LWC) are
exempt; the JSX/Vue template synthesizers keep to the template's runtime.

`call_reaches` adds what a call's written shape allows: a bare C/C++ `f()` runs a method only
through the implicit `this`, and a Swift `init` runs only for the type the call names
(`Foo.init`, or the enclosing type for `self.init`, extensions included); `.init(..)` and
`value.init(..)` name no type the index knows and land nowhere, as does `self.init` on a type
whose initializer Swift synthesizes.

## Swift type calls

**`Self.m()` runs the enclosing type's `m`** (`receiver/own.rs::match_swift_self_type_call`),
an extension's type included, or nothing.

**Argument labels pick among Swift overloads** (`resolution/swift_labels.rs`): a call records
its labels (`argumentLabels`: `_` unlabeled, `{}` a trailing closure); of several same-named
candidates, those whose written parameters the labels fit are kept (defaulted parameters may be
left out, a variadic takes further unlabeled arguments, a trailing closure fills a function
type). When none or all fit, the candidates stay as they were.

## Name guesses

**Name guesses are measured against a compiler**
(`tools/resolution-precision/`). Re-run it before changing a guess.

## Constructed receivers

**`new X(…).m()` resolves to `X::m`** (`name_matcher/constructed.rs`;
Java/Kotlin/C#/JS/TS/PHP): the one method of project class `X`, the caller's
file first, then the imported class; else nothing (older strategies still
run).

## Rust bare names

**A bare Rust name resolves as rustc scopes it** (`rust_path/bare.rs`): a type
reference, bare call or `impl` trait resolves through the module tree — the
fn-local `use`s holding it, the file's own `use`s, then the module's items and
globs — to the one project item it binds; nothing when a `use` binds another
crate's item (`use axum::extract::State`, `use std::path::Path`, directly or
through a re-export: `Resolution::External`); one of the `cfg` alternatives
(`#[cfg(test)] use mocks::f;` beside the real `use`) by nearness, never a
third namesake. Only a name nothing binds (a prelude item, a local, a macro's
item) reaches the name rules. A generic parameter shadows every item
(`rust_generics.rs`: one scan per file, kept by the context's
`get_file_derived` — a wrapping context must delegate it), `name!(…)` resolves
only to a `Macro`, and a bare name never names an impl's associated item.
`main.rs` does not see `lib.rs`'s `use`s (the layout gives both one module
path). A path's first segment is a module only where it is in scope — a child
`mod` of that module, its file, or a `use` of a project path
(`is_local_module`): tokio's `crate::loom::std` does not make `use
std::task::Context` elsewhere a project path. `use` path segments that are no
child module are looked up as re-exports (`crate::loom::sync` through
`pub(crate) use self::std::*;` — `walk_modules`). A `use` that reaches a real
project module (not a one-file crate's) lacking the item — declared inside a
macro call, like tokio's `cfg_rt! { pub struct JoinHandle }` — names nothing
(`BareBinding::Unindexed`), never a namesake elsewhere. An inline `mod`'s own
item shadows a file-level `use` of that name (`fn ptr` in `mod tests` beside
`use core::ptr`).

## Rust cfg alternatives

**`cfg` alternatives are decided as a build decides them**
(`rust_path/cfg.rs`): each item's `#[cfg(…)]` attributes are read once per
file; among alternatives (several `use`s or twins binding one name), those the
host build never compiles drop out — unconfigured cfgs (`loom`, `miri`,
`docsrs`, `tokio_unstable`) are off, target predicates answer for 64-bit
linux, and a `mod` declaration's cfg covers its files; `test` never decides
(`cargo test` and `cargo build` are both real builds). Still tied, a `use` alternative
the crate's *default features* do not compile drops out (tokio's `parking_lot`
`Mutex`/`MutexGuard` vs the std ones); `cfg` twins of one item are never
decided by features. An import of another crate's item competes the same way
(`#[cfg(not(feature = …))] pub use std::sync::MutexGuard`). A name bound once
keeps its binding whatever guards it, and a reference in code the build leaves
out keeps every alternative.

## Rust call syntax

**Rust call syntax decides what a call can run**
(`name_matcher/rust_call.rs`): a bare `f()` targets a function, tuple struct,
const/static or enum variant, never a method or field; a name bound locally
(param, `let`, closure, match arm) shadows project items, and one a `use`
binds to another crate's path (`use axum::routing::get; get(h)`) is that
crate's, never a project fn; `Ok/Err/Some/None/drop/size_of…` stay std unless
the file defines or imports a project item of that name. The same scope rules
gate bare-named references (`match_rust_reference`): an `impl`/derive/
supertrait target must be a trait, an enum variant needs a `use`, and the
prelude types (`String`, `Vec`, `Option`, `Result`, `Box`) are std's unless
imported. An untyped or dropped receiver whose method std defines anywhere
(`STD_METHOD_NAMES`, 1,842 names generated from rust-src by
`tests/std_method_names.rs`; regenerate with
`CODEGRAPH_REGENERATE_STD_METHODS=1 cargo test --test std_method_names --
--ignored` after a toolchain bump) stays unresolved. One whose method a direct
dependency defines (`ResolutionContext::is_rust_dependency_method`) may only
land on a project method whose owning type the calling file names
(`name_matcher/dependency_names.rs`; `recv.m()` needs exactly one such
method): `node.walk()` in a file that never names `ModuleLocation` stays
unresolved, `tile.window()` next to `Tile` still resolves.

## Rust receiver inference

**Method lookup auto-derefs through project `Deref` impls** (`lookup.rs::deref_target`,
`rust_method.rs`, `links.rs`): a project type without the method runs its `impl Deref for T {
type Target = U; }` target's, up to `MAX_AUTODEREF` (3) steps, read once per file from the
type's own file (`sess.dcx()` on rustc's `Session` is `EarlySession::dcx`). Methods of `impl
dyn Trait + '_ { .. }` belong to `Trait` (extraction, `impl_self_type_name`). A line's `=>` inside
a still-open bracket is a macro arm (`find_attr!(tcx, id, A(s) => *s)`), which binds only its own
pattern (`bindings.rs::arm_pattern`).

**Rust `recv.m()` resolves on the receiver's inferred type, `Type::m()` only
on a project type named `Type`** (`name_matcher/rust_method.rs`, inference in
`name_matcher/receiver/rust/`). A type the project doesn't define runs no
project method, and a common std method name is never guessed; only
project-specific names a project type lacks reach the old name-similarity
fallbacks. Don't reintroduce word-overlap guessing for Rust. Types flow
through chains (`links.rs`): the head is `self`, a local/param/static, a
`Type::assoc(..)`/free-fn call (indexed signature return type), then each
field's declared type, each project method's return type (`Self` = the owner),
and what std wrappers/containers/iterators hand out (`adaptors.rs`:
`RefCell::borrow_mut`, `Mutex::lock` → `LockResult<T>` opened by
`unwrap/expect/?` or run through for parking_lot, `Option`/ `Result` adaptors,
`Vec::get/first/pop`, `HashMap::get/values/entry`, `iter().find/next`). Locals
bound by `let (a, b) =`, `for x in`, a closure param of an iterator/`Option`
combinator (`closures.rs`), a tuple-variant pattern (`variants.rs`), or
`self.0` of a tuple struct are typed the same way, and so is a newtype pattern
`W(x): W<T>` (param, `let`, closure): `x` gets `W`'s one field — a project
tuple struct's declared field, or from the static table in
`receiver/rust/newtypes.rs` (axum `State`/ `Json`/`Path`/…, actix
`web::Json`/…; never `web::Data`). A call made directly on a lock result runs
on the guarded `T` (`through_guard`) unless it is a `Result` method.

A type the module tree finds is pinned to its definition (`Home::Defined`,
`type_definition`/`fn_definition` in `rust_path/`): its methods are those
whose impl names that same type where written (`broadcast::Sender::send` is
not `mpsc::Sender`'s), an inherent (`pub`) method beats a trait impl's (never
`pub`), and ties go to the name rules' nearness — never to the calling fn
itself (`Type::m(self)` in a trait impl's `m` delegates to the inherent `m`).
`self.m()` is typed on the enclosing impl (a `Deref` wrapper `Self` like `Arc`
is left to the name rules), and `recv.m()` inside `fn m` with an untyped
receiver is never `m` (wrappers delegate). A method of another crate's type no
adaptor knows returns that crate's type (`Router::new().route(..)
.with_state(s)` runs no project method; extension-trait methods on it still
resolve), and a tuple receiver runs none.

The first unknown or external link ends the chain — never guess the rest — and
a generic parameter (`T`, `Self::Item`) is unknown, not a type, unless its
bounds name project traits (below). A binding inside a block that closed
before the call is out of scope (`let l = { let l = std_thing();
W::from_std(l) };` types `l` by the block's tail); a closed block's binding is
used only when the one in scope spells no type. A `Type::m` whose `Type` a
`use`/path puts in another crate runs no project namesake's method
(`AtomicUsize::new` after `use std::sync::atomic::AtomicUsize`), and an
external type runs only non-`pub` (trait-impl) project methods whose impl
names that same foreign type where it is written.

## Rust trait dispatch

**Trait objects and bounded generics dispatch** (`receiver/rust/`,
`rust_generics.rs`): a receiver typed `dyn Trait` (behind `&`, `Box`, `Arc`,
`Pin`…), `impl Trait`, or a generic `T` whose bounds (inline or `where`,
innermost item first, read once per file) name project traits resolves to the
one trait *declaration* of that method in the trait's body (else a
supertrait's, `trait IntoUrl: IntoUrlSealed`), as rustc does — `resolvedBy:
"trait-dispatch"`, metadata `dispatch: "dynamic" | "generic"`; `T::m(..)` too.
Two bounds declaring it, or a bound of another crate, is no target; an
implementation is never picked. The implementations hang off the declaration
as the existing `interface-impl` dispatch edges (the synthesizer's, now also
for Rust `enum`s; there is no third representation), capped at
`MAX_RUST_IMPLEMENTATIONS` (64) per trait method, same file first, the kept
ones carrying `implementations` + `capped`. A callers query reaches the
declaration through `calls` and its implementations one hop further, over
`interface-impl` edges.

(An external type carries the crate its path named: `Home::External { krate }`.)

Inference runs per reference, so anything it reads per file must be cached:
`use` leaves and fn-local `use` leaves come from the contexts' per-file caches
(`get_rust_use_leaves`, `get_rust_fn_local_uses`), line boundaries from
`line_index.rs`.

## Rust module paths

**A workspace's crates include its members' path dependencies** (`frameworks/cargo_workspace.rs`):
as in Cargo, a `path = ".."` dependency inside the project is a member (rust-lang/rust lists only
`compiler/rustc`), followed transitively, mapped by package and `[lib]` name. **A `use` path may
end at an enum** (`module_tree.rs::enum_variant`): `pub(super) use crate::x::Policy::{Allow,
Error}` binds the variants, through globs too (`use super::prelude::*`), and a variant the module
tree bound is in scope for a bare call. **A crate `use`d under another name binds its root** (`use rustc_hir as hir;`
then `hir::def::DefKind`, `module_tree.rs`); the resolver's prefilter lets a Rust path through
when a `use` of its file binds the first segment (`snapshot/policy.rs::matches_any_import`). A variant reached through a type path
(`hir::ExprKind::Block(..)`) is the variant of the enum the path resolves to
(`rust_method::match_resolved_type_path`, `RustType::variant`).

**Rust module paths resolve by walking the module tree**
(`name_matcher/rust_path/`): `crate::`/`self::`/`super::` from the caller's
module (file + inline `mod`s), and `m::f`/`m::Type::new` only when `m` is a
module *in scope there* — a child `mod m` (file, `mod.rs` or inline), or a
`use` (renames, globs, `pub`/`pub(crate)` re-exports) resolved in the module
namespace (`Namespace::Module`); a `mod` hidden in a macro call (`cfg_rt! {
mod m; }`) is stood in for by its File node, and `use`/`pub use` lines at a
file's top level inside a macro call (`cfg_rt! { pub use
self::builder::Builder; }`) count as the module's (`macro_level_uses`, derived
once per file the same way); a re-export the tree still cannot follow guesses
only the one item of that name in the named module or a child of it. A path
whose first segment is a workspace crate (`codegraph::types::Node`,
`tokio::sync::Mutex` in tokio's tests) starts at that crate's root; `T::Value`
(a generic over a project trait) is the one project trait's associated type of
that name; `Self::Output` in a trait impl names the trait's type, so an impl
alias is not its target. Inline modules of the caller come from its enclosing
`mod` scope or real `mod`s in its qualified name (`outer::walk`,
`usize::index_into` are no modules). A fn-local `use` (`LocalUse`, cached with
its line) binds only inside the fns enclosing that line, and shadows the
module's names there. `use std::fmt` + a project `fmt` elsewhere stays std's;
a private free item is never reached from outside its module; exactly one
target or nothing, and a scoped path gets no same-crate shape guess. The
resolver's prefilter is `has_any_possible_match_by`.

## Rust dependency method names

**Dependency method names** (`src/resolution/rust_deps/`): `Cargo.lock`'s
direct deps (plus crates they `pub use`, 2 hops: `clap` → `clap_builder`) are
found vendored or in `$CARGO_HOME/registry/src/*` and `git/checkouts` (never
fetched), and their public `self` methods read with tree-sitter-rust (bounded:
4k files / 32 MiB per crate, 20 s per run, `CODEGRAPH_RUST_DEPS_BUDGET_MS`).
One versioned text artifact per crate version, shared by every project in
`~/.codegraph/deps/crates/` (dir 0700, files 0600, temp+rename;
`CODEGRAPH_DEPS_DIR` moves the root); vendored sources go to the project's
`.codegraph/deps/`. Artifacts are built only when
`IndexOptions::dependency_scan` is set (CLI `init/index/sync`, and the sync
before a `query`); resolution only reads them. Bump the scanner version in
`rust_deps/store.rs` whenever `scan.rs` changes what it records. These names
feed the in-project refusal rule, which must hold from the first index and
load cheaply on every resolver start. `CODEGRAPH_RUST_DEPS=0` turns it all
off; a missing lockfile, source, or artifact leaves that crate's names out.
This pass only reads and writes its `.api` files in `crates/` and leaves
anything else there alone.

## PHP static calls

**PHP `Class::m()` resolves on the class the file names, never by word
overlap** (`resolution/php_classes.rs`; extraction keeps the scope:
`Contact::find`, `self::m`, `parent::m`, `$class::m`, `\A\B::m`). The name
goes through the file's `use` imports, else its namespace, to one project
class (namespaces come from a per-file scan, `get_file_derived`); `m` is
looked up on it, the traits it uses, then up its `extends` chain. `parent::`
starts at the enclosing class's parent. A class the project doesn't define
(facades `Auth`/`Route`/`Arr`, vendor classes) runs nothing — no other
strategy guesses. An Eloquent model's undeclared `m` (`Model::where`, a local
scope `scopeM`, the forwarded Builder API) resolves to nothing: there are no
library models. PHP instance calls with an unknown receiver no longer
take the sole same-named project method.

## PHP receiver types

**PHP `$x->m()` resolves on the receiver's type, never by word overlap**
(`name_matcher/receiver/php/`). The receiver extraction keeps
(`this->contact->tasks()`, `User::query()`, `(new X)`; `$this->m()` is a bare
`m` without `phpFunction`) is read as a chain: its head typed from `$this`, a
parameter or property type (hints, promoted parameters,
`@var`/`@param`/`@property(-read)`), the latest assignment or `foreach` before
the line (a closure sees the names it `use`s, an arrow fn all), `new X`,
`X::m()`; each link by a project method's declared or `@return` type
(`static`/`self` = the receiver), or a property's type. A
union types only if one member is a project class. The facts come from one
tree-sitter parse per file (`get_file_derived` "php-type-facts"); per
reference only lookups. A typed receiver runs its class lineage's method, else
an interface's declaration, else nothing; an untyped one (or an unknown `m` on
`$this` in a trait) goes to the name rules, which no longer guess PHP methods
by receiver word overlap.

## PHP functions

**PHP `f()` resolves by PHP's function-name rules, never by name guess**
(`resolution/php_functions.rs`, run first in `resolver/engine.rs` for refs
extraction marks `phpFunction` — `$this->m()` is also named bare `m`, so only
the marker says "function call"). `use function A\f [as g]` binds the name
alone; else `N\f` in namespace `N`, then global `f`; `\A\f()` is absolute,
`A\f()` namespace/import-relative; names compare case-insensitively. Only a
PHP `function` node is a target (methods of anonymous classes are methods:
`methods_are_top_level`); a built-in or vendor helper (`empty`, `count`,
`now`, `request`, `config`) stays unresolved as written.

## Laravel routes

**Laravel routes are read from the syntax tree**
(`frameworks/laravel/routes.rs`; framework resolvers get the parsed tree
through `FrameworkResolver::extract_parsed`, the others still read text). A
route node is `METHOD /full/path` (group
`prefix`/`name`/`middleware`/`controller`/`namespace`, chained or array form;
resources expand to one node per action, `PUT|PATCH` style), its `decorators`
are its middleware as written, outer groups first (`can()` → `can:a,m`);
`post_extract` applies the prefix/middleware of files `bootstrap/app.php`
(`withRouting`) or a provider (`->group(base_path(..))`) mount, and `require`d
route files. Node ids hold the URI as the route call writes it, so mounts
never change them. Handlers are `Class@method`, resolved through the route
file's imports.
