//! Rust names resolved the way rustc scopes them, end to end: index a small
//! crate, read the edges back. Each crate reproduces a shape where the
//! compiler (rust-analyzer's SCIP index) disagreed with tree-sitter
//! resolution on real projects (codegraph-rs, rms, serde_json, reqwest,
//! tokio): a `use`d std/dependency type taken for a same-named project
//! type, the first same-named struct picked regardless of `use`, a
//! same-named item of another module, a dependency's method or a wrapper's
//! delegation taken for a project method or for the caller itself.

use std::fs;
use std::path::Path;

use codegraph::db::{DatabaseConnection, get_database_path};
use codegraph::{CodeGraph, IndexOptions};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

/// Every `calls`/`references`/`implements` edge as `source -kind-> target
/// @file`.
fn edges(root: &Path) -> Vec<String> {
    let conn = DatabaseConnection::open(get_database_path(root)).unwrap();
    let db = conn.get_db().unwrap();
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT s.qualified_name || ' -' || e.kind || '-> ' || t.qualified_name || ' @' || t.file_path
             FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
             WHERE e.kind IN ('calls', 'references', 'implements') ORDER BY 1",
        )
        .unwrap();
    stmt.query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

async fn index_crate(files: &[(&str, &str)]) -> (tempfile::TempDir, Vec<String>) {
    let dir = tempfile::TempDir::new().unwrap();
    write(
        &dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    for (path, content) in files {
        write(&dir.path().join(path), content);
    }
    let cg = CodeGraph::init_sync(dir.path()).unwrap();
    cg.index_all(&IndexOptions::default()).await.unwrap();
    cg.close();
    let edges = edges(dir.path());
    (dir, edges)
}

fn has(edges: &[String], expected: &str) -> bool {
    edges.iter().any(|edge| edge == expected)
}

/// No edge from `source` of `kind` lands on a node whose qualified name is
/// `target` (in any file).
fn none_to(edges: &[String], source: &str, kind: &str, target: &str) -> bool {
    let prefix = format!("{source} -{kind}-> {target} @");
    !edges.iter().any(|edge| edge.starts_with(&prefix))
}

/// `use crate::error::Result;` names `error.rs`'s alias, not a nearer
/// module's; `use axum::extract::State;`, `fmt::Formatter` and
/// `fmt::Result` name no project item whatever the project calls
/// `State`/`Formatter`/`Result`.
#[tokio::test(flavor = "current_thread")]
async fn a_use_decides_what_a_bare_type_names() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod calendar;\npub mod error;\npub mod feeds;\npub mod ser;\n"),
        (
            "src/error.rs",
            "pub struct Error;\npub type Result<T> = std::result::Result<T, Error>;\n",
        ),
        (
            "src/calendar.rs",
            "pub type Result<T> = std::result::Result<T, String>;\n\
             pub enum State { On }\n",
        ),
        ("src/ser.rs", "pub trait Formatter { fn begin(&mut self); }\n"),
        (
            "src/feeds.rs",
            "use std::fmt;\n\
             use axum::extract::State;\n\
             use crate::error::Result;\n\
             pub struct Feed;\n\
             pub fn load(state: State<u32>) -> Result<Feed> { let _ = state; Ok(Feed) }\n\
             impl fmt::Display for Feed {\n\
             \x20   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, \"feed\") }\n\
             }\n",
        ),
    ])
    .await;
    assert!(
        has(&edges, "load -references-> Result @src/error.rs"),
        "{edges:#?}"
    );
    assert!(none_to(&edges, "load", "references", "State"), "{edges:#?}");
    for target in ["Formatter", "Result"] {
        assert!(
            !edges
                .iter()
                .any(|edge| edge.starts_with("Feed::fmt -references->")
                    && edge.contains(&format!("> {target} @"))),
            "fmt:: path taken for the project's {target}: {edges:#?}"
        );
    }
}

/// A bare PascalCase name is not the first same-named struct of the project:
/// the one the module binds (its own, or `use`d) is, and one it defines in
/// an inline test module beats another file's namesake.
#[tokio::test(flavor = "current_thread")]
async fn a_struct_name_resolves_in_its_module_not_by_first_match() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub mod a_types;\npub mod graph;\npub mod walk;\npub mod share;\n",
        ),
        (
            "src/a_types.rs",
            "pub struct Node;\npub mod tests { pub struct Remote; }\n",
        ),
        ("src/graph.rs", "pub struct Node;\n"),
        (
            "src/walk.rs",
            "use crate::graph::Node;\npub fn visit(n: &Node) { let _ = n; }\n",
        ),
        (
            "src/share.rs",
            "pub fn serve() {}\n\
             #[cfg(test)]\n\
             mod tests {\n\
             \x20   pub struct Remote;\n\
             \x20   fn peer(r: &Remote) { let _ = r; }\n\
             }\n",
        ),
    ])
    .await;
    assert!(
        has(&edges, "visit -references-> Node @src/graph.rs"),
        "{edges:#?}"
    );
    assert!(
        has(
            &edges,
            "tests::peer -references-> tests::Remote @src/share.rs"
        ) || has(&edges, "peer -references-> tests::Remote @src/share.rs"),
        "{edges:#?}"
    );
}

/// Integration tests name the library by its crate name; `crate_name::a::B`
/// in a type or a call is followed from the library's root.
#[tokio::test(flavor = "current_thread")]
async fn a_workspace_crate_path_resolves_from_that_crate_root() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod types;\npub mod other;\n"),
        (
            "src/types.rs",
            "pub struct Node;\nimpl Node { pub fn new() -> Node { Node } }\n",
        ),
        ("src/other.rs", "pub struct Node;\n"),
        (
            "tests/api.rs",
            "use demo::types::Node;\n\
             fn build() -> Node { Node::new() }\n\
             fn path() -> demo::types::Node { demo::types::Node::new() }\n",
        ),
    ])
    .await;
    assert!(
        has(&edges, "build -references-> Node @src/types.rs"),
        "{edges:#?}"
    );
    assert!(
        has(&edges, "path -references-> Node @src/types.rs"),
        "{edges:#?}"
    );
    assert!(
        has(&edges, "build -calls-> Node::new @src/types.rs"),
        "{edges:#?}"
    );
}

/// `cfg_rt! { mod builder; pub use self::builder::Builder; }`: a re-export
/// inside a macro call is followed like any other, and `cfg` alternatives
/// (`#[cfg(test)] use mocks::spawn;` beside the real one) resolve to one of
/// them, never to a third namesake.
#[tokio::test(flavor = "current_thread")]
async fn uses_inside_macro_calls_and_cfg_alternatives_are_followed() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "macro_rules! cfg_rt { ($($item:item)*) => { $($item)* } }\n\
             pub mod runtime;\npub mod other;\npub mod user;\npub mod blocking;\npub mod mocks;\npub mod third;\n",
        ),
        (
            "src/runtime/mod.rs",
            "cfg_rt! {\n    mod builder;\n    pub use self::builder::Builder;\n}\n",
        ),
        (
            "src/runtime/builder.rs",
            "pub struct Builder;\nimpl Builder { pub fn new() -> Builder { Builder } }\n",
        ),
        ("src/other.rs", "pub struct Builder;\n"),
        ("src/blocking.rs", "pub fn spawn() {}\n"),
        ("src/mocks.rs", "pub fn spawn() {}\n"),
        ("src/third.rs", "pub fn spawn() {}\n"),
        (
            "src/user.rs",
            "use crate::runtime::Builder;\n\
             #[cfg(not(test))]\nuse crate::blocking::spawn;\n\
             #[cfg(test)]\nuse crate::mocks::spawn;\n\
             pub fn make() -> Builder { spawn(); Builder::new() }\n",
        ),
    ])
    .await;
    assert!(
        has(&edges, "make -references-> Builder @src/runtime/builder.rs"),
        "{edges:#?}"
    );
    assert!(
        has(&edges, "make -calls-> Builder::new @src/runtime/builder.rs"),
        "{edges:#?}"
    );
    assert!(
        has(&edges, "make -calls-> spawn @src/blocking.rs")
            || has(&edges, "make -calls-> spawn @src/mocks.rs"),
        "{edges:#?}"
    );
    assert!(
        !has(&edges, "make -calls-> spawn @src/third.rs"),
        "{edges:#?}"
    );
}

/// A binary's `main.rs` shares the root module path with `lib.rs` but not
/// its `use`s; a fn nested in another fn sees the file's `use`s, not a
/// module named after the outer fn.
#[tokio::test(flavor = "current_thread")]
async fn main_rs_and_nested_fns_see_their_own_scope() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub mod error;\npub mod summary;\npub use error::Result;\n\
             use std::path::Path;\n\
             pub fn outer(root: &Path) {\n\
             \x20   fn walk(dir: &Path) { let _ = dir; }\n\
             \x20   walk(root)\n\
             }\n",
        ),
        (
            "src/error.rs",
            "pub type Result<T> = std::result::Result<T, ()>;\n",
        ),
        ("src/summary.rs", "pub type Path = Vec<u32>;\n"),
        (
            "src/main.rs",
            "use anyhow::Result;\nfn main() -> Result<()> { Ok(()) }\n",
        ),
    ])
    .await;
    assert!(
        none_to(&edges, "main", "references", "Result"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "outer::walk", "references", "Path")
            && none_to(&edges, "walk", "references", "Path"),
        "{edges:#?}"
    );
    assert!(none_to(&edges, "outer", "references", "Path"), "{edges:#?}");
}

/// `Self::Output` in `impl Future for T` is the trait's associated type,
/// not the impl's `type Output`; a generic parameter (`R`) is no project
/// type named `R`; `T::Value` with `T: Trait` is the trait's declaration;
/// `include!(…)` is a macro, not a project fn named `include`.
#[tokio::test(flavor = "current_thread")]
async fn generics_associated_types_and_macros_resolve_to_their_namespace() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod io;\npub mod config;\npub mod files;\n"),
        (
            "src/io.rs",
            "pub struct R;\n\
             pub struct Take<R> { inner: R }\n\
             impl<R: std::io::Read> Take<R> {\n\
             \x20   pub fn get_ref(&self) -> &R { &self.inner }\n\
             }\n\
             pub struct Ready;\n\
             impl std::future::Future for Ready {\n\
             \x20   type Output = u8;\n\
             \x20   fn poll(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> { std::task::Poll::Ready(1) }\n\
             }\n",
        ),
        (
            "src/config.rs",
            "pub trait ConfigValue { type Value; }\n\
             pub struct Config<T: ConfigValue>(Option<T::Value>);\n\
             impl<T: ConfigValue> Config<T> { pub fn new(v: Option<T::Value>) -> Self { Config(v) } }\n",
        ),
        (
            "src/files.rs",
            "pub fn include(path: &str) -> &str { path }\n\
             pub const TEXT: &str = include!(\"text.rs\");\n",
        ),
        ("src/text.rs", "\"text\"\n"),
    ])
    .await;
    assert!(
        none_to(&edges, "Take::get_ref", "references", "R"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "Ready::poll", "references", "Ready::Output"),
        "{edges:#?}"
    );
    assert!(
        has(
            &edges,
            "Config::new -references-> ConfigValue::Value @src/config.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "TEXT", "references", "include"),
        "{edges:#?}"
    );
}

/// `self.m()` runs `m` on the enclosing impl's type: its inherent method
/// before a trait impl's, and a trait impl's `m` that calls `Type::m(self)`
/// delegates to the inherent `m` rather than recursing.
#[tokio::test(flavor = "current_thread")]
async fn self_calls_prefer_the_inherent_method_and_delegation_is_not_recursion() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub mod extractor;\npub mod declarations;\npub mod context;\n",
        ),
        (
            "src/context.rs",
            "pub trait Context { fn create(&mut self) -> u32; }\n",
        ),
        (
            "src/extractor.rs",
            "use crate::context::Context;\n\
             pub struct Extractor;\n\
             impl Context for Extractor {\n\
             \x20   fn create(&mut self) -> u32 { Extractor::create(self) }\n\
             }\n",
        ),
        (
            "src/declarations.rs",
            "use crate::extractor::Extractor;\n\
             impl Extractor {\n\
             \x20   pub(crate) fn create(&mut self) -> u32 { 1 }\n\
             \x20   pub(crate) fn build(&mut self) -> u32 { self.create() }\n\
             }\n",
        ),
    ])
    .await;
    assert!(
        has(
            &edges,
            "Extractor::build -calls-> Extractor::create @src/declarations.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        has(
            &edges,
            "Extractor::create -calls-> Extractor::create @src/declarations.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        !has(
            &edges,
            "Extractor::create -calls-> Extractor::create @src/extractor.rs"
        ),
        "{edges:#?}"
    );
}

/// Same-named types of different modules keep their own methods: the
/// `Sender` `mpsc::channel()` returns is `mpsc`'s, and a method called on a
/// field of another module's `Semaphore` is that one's, not the caller's.
#[tokio::test(flavor = "current_thread")]
async fn a_type_keeps_the_module_the_module_tree_places_it_in() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod sync;\npub mod app;\n"),
        (
            "src/sync/mod.rs",
            "pub mod mpsc;\npub mod broadcast;\npub mod semaphore;\npub mod batch_semaphore;\n",
        ),
        (
            "src/sync/mpsc.rs",
            "pub struct Sender;\n\
             impl Sender { pub fn send(&self) {} pub fn capacity(&self) -> usize { 0 } }\n\
             pub fn channel() -> (Sender, u8) { (Sender, 0) }\n",
        ),
        (
            "src/sync/broadcast.rs",
            "pub struct Sender;\nimpl Sender { pub fn send(&self) {} }\n",
        ),
        (
            "src/sync/batch_semaphore.rs",
            "pub struct Semaphore;\nimpl Semaphore { pub fn acquire(&self) {} }\n",
        ),
        (
            "src/sync/semaphore.rs",
            "use super::batch_semaphore as ll;\n\
             pub struct Semaphore { ll_sem: ll::Semaphore }\n\
             impl Semaphore { pub fn acquire(&self) { self.ll_sem.acquire() } }\n",
        ),
        (
            "src/app.rs",
            "use crate::sync::mpsc;\n\
             pub fn go() { let (tx, _rx) = mpsc::channel(); tx.send(); let _ = tx.capacity(); }\n",
        ),
    ])
    .await;
    assert!(
        has(&edges, "go -calls-> Sender::send @src/sync/mpsc.rs"),
        "{edges:#?}"
    );
    assert!(
        !has(&edges, "go -calls-> Sender::send @src/sync/broadcast.rs"),
        "{edges:#?}"
    );
    assert!(
        has(
            &edges,
            "Semaphore::acquire -calls-> Semaphore::acquire @src/sync/batch_semaphore.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        !has(
            &edges,
            "Semaphore::acquire -calls-> Semaphore::acquire @src/sync/semaphore.rs"
        ),
        "{edges:#?}"
    );
}

/// A call on a receiver of unknown type inside `fn m` is not `m` itself (a
/// wrapper delegates to what it wraps); a tuple (`(StatusCode, body)`) or
/// another crate's builder chain runs no project method.
#[tokio::test(flavor = "current_thread")]
async fn wrappers_tuples_and_dependency_chains_run_no_guessed_project_method() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod wrap;\npub mod error;\npub mod routes;\npub mod state;\n"),
        (
            "src/wrap.rs",
            "pub struct Wrapper<T> { inner: T }\n\
             impl<T: Poll> Wrapper<T> {\n\
             \x20   pub fn poll_ready(&mut self) -> bool { self.inner.poll_ready() }\n\
             }\n\
             pub trait Poll { fn poll_ready(&mut self) -> bool; }\n",
        ),
        (
            "src/error.rs",
            "pub struct AppError;\n\
             pub trait IntoResponse { fn into_response(self) -> u16; }\n\
             impl IntoResponse for AppError { fn into_response(self) -> u16 { 500 } }\n\
             pub fn reply() -> u16 { let _e = AppError; (200, \"ok\").into_response() }\n",
        ),
        (
            "src/state.rs",
            "pub struct AppState;\nimpl AppState { pub fn with_state(self) -> Self { self } }\n",
        ),
        (
            "src/routes.rs",
            "use axum::Router;\n\
             use crate::state::AppState;\n\
             pub fn app(state: AppState) { let _ = Router::new().route(\"/\", 1).with_state(state); }\n",
        ),
    ])
    .await;
    assert!(
        !has(
            &edges,
            "Wrapper::poll_ready -calls-> Wrapper::poll_ready @src/wrap.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "reply", "calls", "AppError::into_response"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "app", "calls", "AppState::with_state"),
        "{edges:#?}"
    );
}

/// An axum route's namespaced handler (`get(api::list)`) names the fn of
/// that module, not the first project fn called `list`.
#[tokio::test(flavor = "current_thread")]
async fn a_namespaced_route_handler_resolves_in_its_module() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub mod api;\npub mod admin;\n\
             pub fn router() { let _ = axum::Router::new().route(\"/items\", get(api::list)); }\n",
        ),
        ("src/admin.rs", "pub async fn list() {}\n"),
        ("src/api.rs", "pub async fn list() {}\n"),
    ])
    .await;
    assert!(
        edges
            .iter()
            .any(|edge| edge.ends_with("-references-> list @src/api.rs")),
        "{edges:#?}"
    );
    assert!(
        !edges
            .iter()
            .any(|edge| edge.ends_with("-references-> list @src/admin.rs")),
        "{edges:#?}"
    );
}

/// A module called `std` somewhere in the crate (tokio's
/// `crate::loom::std`) is not in scope elsewhere: `use std::task::Context`
/// and `use std::sync::atomic::AtomicUsize` stay std's, whatever project
/// types share the names, and `AtomicUsize::new` is not the project's.
#[tokio::test(flavor = "current_thread")]
async fn a_std_path_is_std_even_beside_a_module_named_std() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "mod loom;\npub mod task;\npub mod time;\n"),
        (
            "src/loom/mod.rs",
            "mod std;\npub(crate) use self::std::*;\n",
        ),
        (
            "src/loom/std/mod.rs",
            "pub(crate) struct AtomicUsize(usize);\n\
             impl AtomicUsize {\n\
             \x20   pub(crate) fn new(v: usize) -> AtomicUsize { AtomicUsize(v) }\n\
             }\n",
        ),
        ("src/task.rs", "pub struct Context;\n"),
        (
            "src/time.rs",
            "use std::sync::atomic::AtomicUsize;\n\
             use std::task::Context;\n\
             pub fn poll_tick(cx: &mut Context<'_>) { let _ = cx; }\n\
             pub fn counter() -> AtomicUsize { AtomicUsize::new(0) }\n",
        ),
    ])
    .await;
    assert!(
        none_to(&edges, "poll_tick", "references", "Context"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "counter", "calls", "AtomicUsize::new"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "counter", "references", "AtomicUsize"),
        "{edges:#?}"
    );
}

/// tokio's loom facade: `crate::loom::sync::Mutex` is a re-export through
/// `pub(crate) use self::std::*;` of an inline `mod sync`, whose `cfg`
/// alternatives are the std-backed `Mutex` and (with a feature) the
/// `parking_lot` one; `cfg(loom)` mocks are never compiled. The default
/// build's `Mutex::lock` is the target, not `crate::sync::Mutex`'s, and
/// the default build's `MutexGuard` is std's.
#[tokio::test(flavor = "current_thread")]
async fn loom_facade_types_resolve_to_the_default_build() {
    let mutex = "pub(crate) struct Mutex<T>(T);\n\
                 impl<T> Mutex<T> {\n\
                 \x20   pub(crate) fn new(t: T) -> Mutex<T> { Mutex(t) }\n\
                 \x20   pub(crate) fn lock(&self) -> &T { &self.0 }\n\
                 }\n";
    let parking_lot = format!("{mutex}pub(crate) struct MutexGuard;\n");
    let mocked = format!("pub(crate) mod sync {{\n{mutex}}}\n");
    let (_dir, edges) = index_crate(&[
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [features]\ndefault = []\nparking_lot = []\n",
        ),
        ("src/lib.rs", "mod loom;\npub mod sync;\nmod util;\n"),
        (
            "src/loom/mod.rs",
            "#[cfg(not(all(test, loom)))]\nmod std;\n\
             #[cfg(not(all(test, loom)))]\npub(crate) use self::std::*;\n\
             #[cfg(all(test, loom))]\nmod mocked;\n\
             #[cfg(all(test, loom))]\npub(crate) use self::mocked::*;\n",
        ),
        (
            "src/loom/std/mod.rs",
            "mod mutex;\n\
             #[cfg(feature = \"parking_lot\")]\nmod parking_lot;\n\
             pub(crate) mod sync {\n\
             \x20   #[cfg(feature = \"parking_lot\")]\n\
             \x20   pub(crate) use crate::loom::std::parking_lot::{Mutex, MutexGuard};\n\
             \x20   #[cfg(not(feature = \"parking_lot\"))]\n\
             \x20   pub(crate) use crate::loom::std::mutex::Mutex;\n\
             \x20   #[cfg(not(feature = \"parking_lot\"))]\n\
             \x20   pub(crate) use std::sync::MutexGuard;\n\
             }\n",
        ),
        ("src/loom/std/mutex.rs", mutex),
        ("src/loom/std/parking_lot.rs", &parking_lot),
        ("src/loom/mocked.rs", &mocked),
        ("src/sync/mod.rs", "mod mutex;\npub use mutex::Mutex;\n"),
        (
            "src/sync/mutex.rs",
            "pub struct Mutex<T>(T);\n\
             impl<T> Mutex<T> {\n\
             \x20   pub fn new(t: T) -> Mutex<T> { Mutex(t) }\n\
             \x20   pub async fn lock(&self) -> &T { &self.0 }\n\
             }\n",
        ),
        (
            "src/util.rs",
            "use crate::loom::sync::{Mutex, MutexGuard};\n\
             pub(crate) struct Domain { map: Mutex<u8> }\n\
             impl Domain {\n\
             \x20   pub(crate) fn new() -> Domain { Domain { map: Mutex::new(0) } }\n\
             \x20   pub(crate) fn get(&self) -> u8 { *self.map.lock() }\n\
             \x20   pub(crate) fn guard(g: MutexGuard<'_, u8>) { let _ = g; }\n\
             }\n",
        ),
    ])
    .await;
    assert!(
        has(
            &edges,
            "Domain::get -calls-> Mutex::lock @src/loom/std/mutex.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        has(
            &edges,
            "Domain::new -calls-> Mutex::new @src/loom/std/mutex.rs"
        ),
        "{edges:#?}"
    );
    for wrong in [
        "src/loom/mocked.rs",
        "src/sync/mutex.rs",
        "src/loom/std/parking_lot.rs",
    ] {
        assert!(
            !edges
                .iter()
                .any(|edge| edge.starts_with("Domain::") && edge.ends_with(&format!("@{wrong}"))),
            "{wrong}: {edges:#?}"
        );
    }
}

/// A binding inside a block that closed before the call is out of scope:
/// `let l = { let l = std_thing(); Wrapper::from_std(l) };` types `l` by
/// the block's tail.
#[tokio::test(flavor = "current_thread")]
async fn a_block_scoped_binding_does_not_type_a_later_call() {
    let (_dir, edges) = index_crate(&[(
        "src/lib.rs",
        "pub struct Listener;\n\
         impl Listener {\n\
         \x20   pub fn from_std(l: std::net::TcpListener) -> Listener { let _ = l; Listener }\n\
         \x20   pub fn accept(&self) {}\n\
         }\n\
         pub fn serve() {\n\
         \x20   let listener = {\n\
         \x20       let listener = std::net::TcpListener::bind(\"127.0.0.1:0\").unwrap();\n\
         \x20       Listener::from_std(listener)\n\
         \x20   };\n\
         \x20   listener.accept();\n\
         }\n",
    )])
    .await;
    assert!(
        has(&edges, "serve -calls-> Listener::accept @src/lib.rs"),
        "{edges:#?}"
    );
}

/// A `use` naming an item of a project module the index holds no node for
/// (declared inside a macro call, like tokio's `cfg_rt! { pub struct
/// JoinHandle … }`) names nothing: never a namesake elsewhere, such as a
/// test mock's. An inline module's own fn shadows the file's `use` of a
/// same-named module.
#[tokio::test(flavor = "current_thread")]
async fn a_use_of_an_unindexed_item_names_no_namesake() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub mod join;\npub mod mocks;\npub mod set;\n",
        ),
        (
            "src/join.rs",
            "macro_rules! cfg_rt { ($($i:item)*) => { $($i)* } }\n\
             cfg_rt! {\n\
             \x20   pub struct JoinHandle;\n\
             }\n",
        ),
        ("src/mocks.rs", "pub struct JoinHandle;\n"),
        (
            "src/set.rs",
            "use crate::join::JoinHandle;\n\
             use core::ptr::{self, NonNull};\n\
             pub fn insert(h: JoinHandle) { let _ = h; }\n\
             pub fn raw(p: NonNull<u8>) -> NonNull<u8> { p }\n\
             #[cfg(test)]\n\
             mod tests {\n\
             \x20   use super::*;\n\
             \x20   fn ptr(v: &u8) -> u8 { *v }\n\
             \x20   #[test]\n\
             \x20   fn reads() { let a = 1; assert_eq!(ptr(&a), 1); }\n\
             }\n",
        ),
    ])
    .await;
    assert!(
        none_to(&edges, "insert", "references", "JoinHandle"),
        "{edges:#?}"
    );
    assert!(
        has(&edges, "tests::reads -calls-> tests::ptr @src/set.rs"),
        "{edges:#?}"
    );
}

/// Each `tests/*.rs` is its own crate: a `#[path]` module is a module of
/// the crate declaring it (relative to the declaring file, read like a
/// `mod.rs`), an `include!`d file is text of its includer's module, and a
/// bare name never binds into another test crate's namesake.
#[tokio::test(flavor = "current_thread")]
async fn test_crates_follow_path_modules_and_inclusions() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod util;\npub mod scope;\n"),
        ("src/util.rs", "pub fn normalize_path() {}\n"),
        ("src/scope.rs", "pub fn normalize_path() {}\n"),
        (
            "tests/a.rs",
            "#[path = \"a/fixture.rs\"]\nmod fixture;\nuse fixture::*;\n\
             fn case_a() { write(); now_ms(); }\n",
        ),
        (
            "tests/a/fixture.rs",
            "pub fn write() {}\npub fn now_ms() {}\n",
        ),
        (
            "tests/b.rs",
            "fn write() {}\nfn now_ms() {}\nfn case_b() { write(); }\n",
        ),
        ("tests/c.rs", "fn case_c() { now_ms(); }\n"),
        ("tests/x.rs", "#[path = \"x/mod.rs\"]\nmod x;\n"),
        ("tests/x/mod.rs", "pub(crate) mod fixture;\nmod cases;\n"),
        (
            "tests/x/fixture.rs",
            "pub(crate) use demo::util::normalize_path;\n",
        ),
        (
            "tests/x/cases.rs",
            "use crate::x::fixture::*;\nfn case_x() { normalize_path(); }\n",
        ),
        (
            "tests/inc.rs",
            "#[path = \"inc/support.rs\"]\nmod support;\n\
             include!(\"inc/cases.rs\");\n\
             mod nested {\n    use super::*;\n    include!(\"inc/nested/more.rs\");\n}\n",
        ),
        ("tests/inc/support.rs", "pub fn write() {}\n"),
        (
            "tests/inc/cases.rs",
            "fn case_inc() { support::write(); }\n",
        ),
        (
            "tests/inc/nested/more.rs",
            "fn case_more() { support::write(); }\n",
        ),
        (
            "tests/p.rs",
            "#[path = \"common/shared.rs\"]\nmod shared;\nuse shared::node;\n\
             fn case_p() { node(); }\n",
        ),
        (
            "tests/q.rs",
            "#[path = \"common/shared.rs\"]\nmod shared;\nfn case_q() { shared::node(); }\n",
        ),
        ("tests/common/shared.rs", "pub fn node() {}\n"),
        (
            "tests/callbacks.rs",
            "fn node() {}\nfn callbacks() { node(); }\n",
        ),
    ])
    .await;
    for expected in [
        "case_a -calls-> write @tests/a/fixture.rs",
        "case_a -calls-> now_ms @tests/a/fixture.rs",
        "case_b -calls-> write @tests/b.rs",
        "case_x -calls-> normalize_path @src/util.rs",
        "case_inc -calls-> write @tests/inc/support.rs",
        "case_more -calls-> write @tests/inc/support.rs",
        "case_p -calls-> node @tests/common/shared.rs",
        "case_q -calls-> node @tests/common/shared.rs",
    ] {
        assert!(has(&edges, expected), "missing {expected}: {edges:#?}");
    }
    assert!(none_to(&edges, "case_c", "calls", "now_ms"), "{edges:#?}");
    assert!(
        !has(&edges, "case_x -calls-> normalize_path @src/scope.rs"),
        "{edges:#?}"
    );
}

/// A fn declared in a fn's body is visible in that body alone: a nested
/// `walk` of one fn is never another fn's `walk`.
#[tokio::test(flavor = "current_thread")]
async fn fn_local_items_are_visible_only_in_their_fn() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod dir;\n"),
        (
            "src/dir.rs",
            "pub fn list() -> u8 {\n    fn walk(depth: u8) -> u8 { if depth > 0 { walk(depth - 1) } else { 0 } }\n    walk(3)\n}\n\
             pub fn size() -> u8 {\n    fn walk() -> u8 { 1 }\n    walk()\n}\n\
             pub fn other() -> u8 { walk() }\n",
        ),
    ])
    .await;
    for expected in [
        "list -calls-> list::walk @src/dir.rs",
        "list::walk -calls-> list::walk @src/dir.rs",
        "size -calls-> size::walk @src/dir.rs",
    ] {
        assert!(has(&edges, expected), "missing {expected}: {edges:#?}");
    }
    assert!(
        !has(&edges, "list -calls-> size::walk @src/dir.rs"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "other", "calls", "list::walk"),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "other", "calls", "size::walk"),
        "{edges:#?}"
    );
}

/// Method lookup on a project type: an inherent method runs before a trait
/// impl's of the same name, and a method the type leaves to a trait runs
/// the trait's default body — never another implementor's override.
#[tokio::test(flavor = "current_thread")]
async fn trait_defaults_and_inherent_methods_are_found_on_the_type() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod ex;\npub mod c;\npub mod t;\npub mod r;\npub mod policy;\n"),
        (
            "src/ex.rs",
            "pub trait Extractor {\n    fn kind(&self) -> u8 { 0 }\n    fn visit(&self);\n}\n",
        ),
        (
            "src/c.rs",
            "use crate::ex::Extractor;\npub struct C;\n\
             impl Extractor for C {\n    fn kind(&self) -> u8 { 1 }\n    fn visit(&self) {}\n}\n",
        ),
        (
            "src/t.rs",
            "use crate::ex::Extractor;\npub struct T;\n\
             impl Extractor for T {\n    fn visit(&self) { self.kind(); }\n}\n",
        ),
        (
            "src/r.rs",
            "pub struct R;\n\
             impl R {\n    fn probe(&self) -> bool { true }\n    pub fn run(&self) { self.probe(); }\n}\n",
        ),
        (
            "src/policy.rs",
            "use crate::r::R;\npub trait Policy { fn probe(&self) -> bool; }\n\
             impl Policy for R {\n    fn probe(&self) -> bool { R::probe(self) }\n}\n",
        ),
    ])
    .await;
    for expected in [
        "T::visit -calls-> Extractor::kind @src/ex.rs",
        "R::run -calls-> R::probe @src/r.rs",
        "R::probe -calls-> R::probe @src/r.rs",
    ] {
        assert!(has(&edges, expected), "missing {expected}: {edges:#?}");
    }
    assert!(
        !has(&edges, "T::visit -calls-> C::kind @src/c.rs"),
        "{edges:#?}"
    );
    assert!(
        !has(&edges, "R::run -calls-> R::probe @src/policy.rs"),
        "{edges:#?}"
    );
}

/// `Type::m()` runs the `m` of the type the path names where it is written:
/// a derived `Default` is no other same-named type's `impl Default`.
#[tokio::test(flavor = "current_thread")]
async fn a_type_path_call_runs_the_named_types_method() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod deps;\n"),
        (
            "src/deps/mod.rs",
            "pub mod builder;\npub mod beliefs;\npub use builder::BuildOptions;\n",
        ),
        (
            "src/deps/builder.rs",
            "#[derive(Default)]\npub struct BuildOptions { pub jobs: u8 }\n\
             impl BuildOptions {\n    pub fn quick() -> Self { BuildOptions { jobs: 1 } }\n}\n",
        ),
        (
            "src/deps/beliefs.rs",
            "pub struct BuildOptions;\n\
             impl Default for BuildOptions {\n    fn default() -> Self { BuildOptions }\n}\n",
        ),
        (
            "tests/deps.rs",
            "use demo::deps::BuildOptions;\n\
             fn case() { let _ = BuildOptions::default(); let _ = BuildOptions::quick(); }\n",
        ),
    ])
    .await;
    assert!(
        has(
            &edges,
            "case -calls-> BuildOptions::quick @src/deps/builder.rs"
        ),
        "{edges:#?}"
    );
    assert!(
        none_to(&edges, "case", "calls", "BuildOptions::default"),
        "{edges:#?}"
    );
}

/// A value of another crate's type runs none of the project's methods,
/// whatever the project calls its own types: a lifetime argument
/// (`Node<'t>`) holds no project type, so what its methods return stays
/// that crate's; and `cls`/`this` are ordinary Rust locals, not `self`.
#[tokio::test(flavor = "current_thread")]
async fn values_of_another_crates_type_run_no_project_method() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "pub mod types;\npub mod scan;\npub mod ordered;\n"),
        (
            "src/types.rs",
            "pub struct Node;\nimpl Node {\n    pub fn byte_range(&self) -> u8 { 0 }\n    pub fn walk(&self) {}\n}\n",
        ),
        (
            "src/ordered.rs",
            "pub struct OrderedMap;\nimpl OrderedMap {\n    pub fn is_empty(&self) -> bool { true }\n}\n",
        ),
        (
            "src/scan.rs",
            "use crate::types::Node;\n\
             pub type Syntax<'tree> = tree_sitter::Node<'tree>;\n\
             pub fn scan(node: Syntax<'_>, own: Node) -> u8 {\n\
             \x20   let child = node.child(0).unwrap();\n\
             \x20   let body = node.child_by_field_name(\"body\").unwrap();\n\
             \x20   body.walk();\n\
             \x20   let _ = child.byte_range();\n\
             \x20   own.byte_range()\n\
             }\n\
             pub fn split(name: &str) -> bool {\n\
             \x20   let parts: Vec<&str> = name.split(\"::\").collect();\n\
             \x20   let cls = parts[0];\n\
             \x20   let this = parts[1];\n\
             \x20   cls.is_empty() || this.is_empty()\n\
             }\n",
        ),
    ])
    .await;
    let scan_edges: Vec<&String> = edges
        .iter()
        .filter(|edge| edge.starts_with("scan -calls-> "))
        .collect();
    assert_eq!(
        scan_edges,
        ["scan -calls-> Node::byte_range @src/types.rs"],
        "only `own` is the project's `Node`: {edges:#?}"
    );
    assert!(
        none_to(&edges, "split", "calls", "OrderedMap::is_empty"),
        "{edges:#?}"
    );
}

/// rust-lang/rust's shape: the workspace lists one crate, the rest are its path
/// dependencies; `tcx.dcx().emit_err(..)` crosses three crates, `sess.dcx()` runs through
/// `impl Deref for Session`, `self` in `impl dyn Lowerer` is the trait object, and a macro
/// arm (`find_attr!(tcx, .., A(s) => *s)`) rebinds nothing.
#[tokio::test(flavor = "current_thread")]
async fn path_dependency_crates_deref_and_dyn_impls_resolve_chains() {
    let errors = "pub struct ErrorGuaranteed;\n\
        pub struct DiagCtxtHandle<'a> { inner: &'a u8 }\n\
        impl<'a> DiagCtxtHandle<'a> {\n    pub fn emit_err(self) -> ErrorGuaranteed { ErrorGuaranteed }\n}\n";
    let middle = "use errors::DiagCtxtHandle;\n\
        pub struct TyCtxt<'tcx> { gcx: &'tcx u8 }\n\
        impl<'tcx> TyCtxt<'tcx> {\n    pub fn dcx(self) -> DiagCtxtHandle<'tcx> { todo!() }\n}\n\
        pub struct EarlySession;\n\
        impl EarlySession {\n    pub fn dcx(&self) -> DiagCtxtHandle<'_> { todo!() }\n}\n\
        pub struct Session { early: EarlySession }\n\
        impl std::ops::Deref for Session {\n    type Target = EarlySession;\n    fn deref(&self) -> &EarlySession { &self.early }\n}\n";
    let analysis = "use errors::DiagCtxtHandle;\nuse middle::{Session, TyCtxt};\n\
        pub fn check(tcx: TyCtxt<'_>, sess: &Session) {\n\
            if let Some(a) = find_attr!(tcx, 0, TrackCaller(s) => *s) {}\n\
            tcx.dcx().emit_err();\n    sess.dcx().emit_err();\n}\n\
        pub trait Lowerer<'tcx> {\n    fn dcx(&self) -> DiagCtxtHandle<'_>;\n}\n\
        impl<'tcx> dyn Lowerer<'tcx> + '_ {\n    pub fn lower(&self) {\n        self.dcx().emit_err();\n    }\n}\n";
    let (_dir, edges) = index_crate(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"compiler/analysis\"]\n"),
        (
            "compiler/errors/Cargo.toml",
            "[package]\nname = \"errors\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        ("compiler/errors/src/lib.rs", errors),
        (
            "compiler/middle/Cargo.toml",
            "[package]\nname = \"middle\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nerrors = { path = \"../errors\" }\n",
        ),
        ("compiler/middle/src/lib.rs", middle),
        (
            "compiler/analysis/Cargo.toml",
            "[package]\nname = \"analysis\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nerrors = { path = \"../errors\" }\nmiddle = { path = \"../middle\" }\n",
        ),
        ("compiler/analysis/src/lib.rs", analysis),
    ])
    .await;
    let emit = "DiagCtxtHandle::emit_err @compiler/errors/src/lib.rs";
    for expected in [
        "check -calls-> TyCtxt::dcx @compiler/middle/src/lib.rs".to_string(),
        "check -calls-> EarlySession::dcx @compiler/middle/src/lib.rs".to_string(),
        format!("check -calls-> {emit}"),
        format!("Lowerer::lower -calls-> {emit}"),
    ] {
        assert!(has(&edges, &expected), "missing {expected}: {edges:#?}");
    }
    let from_check = edges
        .iter()
        .filter(|edge| *edge == &format!("check -calls-> {emit}"))
        .count();
    assert_eq!(from_check, 2, "{edges:#?}");
}

/// `Allow(..)` reached through `use super::prelude::*`, whose `pub(super) use
/// crate::target_checking::Policy::{Allow, Error}` re-exports enum variants, is that
/// enum's variant even beside another enum's `Allow`.
#[tokio::test(flavor = "current_thread")]
async fn enum_variants_reexported_through_a_glob_resolve() {
    let (_dir, edges) = index_crate(&[
        ("src/lib.rs", "mod attributes;\nmod other;\nmod target_checking;\n"),
        (
            "src/target_checking.rs",
            "pub(crate) enum Target { Enum }\npub(crate) enum Policy { Allow(Target), Error(Target) }\n",
        ),
        ("src/other.rs", "pub(crate) enum Other { Allow }\n"),
        ("src/attributes/mod.rs", "mod prelude;\nmod must_not_suspend;\n"),
        (
            "src/attributes/prelude.rs",
            "pub(super) use crate::target_checking::Policy::{Allow, Error};\n\
             pub(super) use crate::target_checking::Target;\n",
        ),
        (
            "src/attributes/must_not_suspend.rs",
            "use super::prelude::*;\n\n\
             pub(crate) fn targets() -> [crate::target_checking::Policy; 2] {\n\
                 [Allow(Target::Enum), Error(Target::Enum)]\n}\n",
        ),
    ])
    .await;
    for expected in [
        "targets -calls-> Policy::Allow @src/target_checking.rs",
        "targets -calls-> Policy::Error @src/target_checking.rs",
    ] {
        assert!(has(&edges, expected), "missing {expected}: {edges:#?}");
    }
}

/// rust-lang/rust's `#![no_core]` test fixtures define `Vec`, `Option` and `Default`: the
/// prelude's names in library code stay std's, never a fixture's namesake.
#[tokio::test(flavor = "current_thread")]
async fn prelude_types_never_land_on_another_crates_namesake() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub struct Bag {\n    items: Vec<u8>,\n}\n\
             impl Bag {\n    pub fn add(&mut self) {\n        self.items.push(1);\n    }\n}\n\
             pub fn build() -> Vec<u8> {\n    let mut v = Vec::new();\n    v.push(1);\n    \
             let mut w: Vec<u8> = vec![];\n    w.push(2);\n    \
             let mut c = Vec::with_capacity(2);\n    c.push(3);\n    \
             let o: Option<u8> = Default::default();\n    o.map(|x| x);\n    v\n}\n",
        ),
        (
            "tests/ui/no_core.rs",
            "#![no_core]\npub struct Vec;\nimpl Vec {\n    pub fn new() -> Vec { Vec }\n    \
             pub fn push(&mut self, _: u8) {}\n}\npub enum Option { None }\nimpl Option {\n    \
             pub fn map(self) {}\n}\npub trait Default {\n    fn default() -> Self;\n}\n",
        ),
    ])
    .await;
    let into_fixture: Vec<&String> = edges
        .iter()
        .filter(|edge| edge.ends_with("@tests/ui/no_core.rs") && !edge.starts_with("Vec::"))
        .collect();
    assert!(into_fixture.is_empty(), "{into_fixture:#?}");
}

/// rust-lang/rust's `tests/ui/sized/coinductive-2.rs` implements its own `Collection` trait for
/// `Vec` with a `push`: `v.push(..)` in another crate runs `Vec::push`, never that fixture's;
/// the crate's own extension trait on `Vec` still resolves.
#[tokio::test(flavor = "current_thread")]
async fn trait_methods_on_std_types_stay_in_reach() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "trait VecExt {\n    fn second(&self) -> u8;\n}\n\
             impl VecExt for Vec<u8> {\n    fn second(&self) -> u8 { 0 }\n}\n\
             pub fn fill() {\n    let mut v: Vec<u8> = Vec::new();\n    v.push(1);\n    \
             v.second();\n}\n",
        ),
        (
            "tests/ui/coinductive.rs",
            "trait Collection<T> {\n    fn push(&mut self, v: T);\n}\n\
             impl<T> Collection<T> for Vec<T> {\n    fn push(&mut self, v: T) {}\n}\n",
        ),
    ])
    .await;
    let into_fixture: Vec<&String> = edges
        .iter()
        .filter(|edge| edge.starts_with("fill ") && edge.ends_with("@tests/ui/coinductive.rs"))
        .collect();
    assert!(into_fixture.is_empty(), "{into_fixture:#?}");
    assert!(
        edges
            .iter()
            .any(|edge| edge.starts_with("fill -calls-> ") && edge.contains("second @src/lib.rs")),
        "{edges:#?}"
    );
}

/// rustc's `Arena` is generated by a macro, so the index holds no definition of it; a
/// `tests/run-make/*` crate outside the workspace defines its own `Arena::alloc`, which no
/// workspace crate can call.
#[tokio::test(flavor = "current_thread")]
async fn a_type_known_by_name_never_lands_outside_the_workspace() {
    let (_dir, edges) = index_crate(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"compiler/middle\"]\n",
        ),
        (
            "compiler/middle/Cargo.toml",
            "[package]\nname = \"middle\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "compiler/middle/src/lib.rs",
            "declare_arena!();\n\
             pub fn intern(arena: &Arena) -> u8 {\n    arena.alloc(1)\n}\n\
             pub struct Ctx<'a> {\n    arena: &'a crate::Arena,\n}\n\
             impl Ctx<'_> {\n    pub fn lower(&self) -> u8 {\n        self.arena.alloc(2)\n    }\n}\n",
        ),
        (
            "tests/run-make/nostd/Cargo.toml",
            "[package]\nname = \"nostd\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "tests/run-make/nostd/src/arena.rs",
            "pub struct Arena;\nimpl Arena {\n    pub fn alloc(&self, v: u8) -> u8 { v }\n}\n",
        ),
    ])
    .await;
    let outside: Vec<&String> = edges
        .iter()
        .filter(|edge| !edge.starts_with("Arena::") && edge.contains("@tests/"))
        .collect();
    assert!(outside.is_empty(), "{outside:#?}");
}

/// `vec![root]` is a `Vec` of `root`'s type: `pop()`, `for` and `if let` then type the element.
#[tokio::test(flavor = "current_thread")]
async fn vec_macro_elements_type_what_comes_out() {
    let (_dir, edges) = index_crate(&[("src/lib.rs", "pub struct Item;\nimpl Item {\n    pub fn ping(&self) {}\n}\npub struct Other;\nimpl Other {\n    pub fn ping(&self) {}\n}\n\npub fn a(root: Item) {\n    let mut stack = vec![root];\n    while let Some(node) = stack.pop() {\n        node.ping();\n    }\n}\n\npub fn b(root: Item) {\n    let stack = vec![root];\n    for node in stack {\n        node.ping();\n    }\n}\n\npub fn c(root: Item) {\n    let mut stack: Vec<Item> = Vec::new();\n    stack.push(root);\n    while let Some(node) = stack.pop() {\n        node.ping();\n    }\n}\n\npub fn d(root: Item) {\n    let first = vec![root].pop();\n    if let Some(node) = first {\n        node.ping();\n    }\n}\n")]).await;
    for caller in ["a", "b", "c", "d"] {
        let expected = format!("{caller} -calls-> Item::ping @src/lib.rs");
        assert!(has(&edges, &expected), "missing {expected}: {edges:#?}");
    }
}

/// `impl Iterator for BitIter` names std's `Iterator`: `bits.iter().enumerate()` never runs
/// a provided method of another crate's trait that happens to be called `Iterator`
/// (rust-lang/rust's `tests/rustdoc-gui` declares `scroll_traits::Iterator`).
#[tokio::test(flavor = "current_thread")]
async fn a_prelude_trait_impl_provides_no_namesake_traits_methods() {
    let (_dir, edges) = index_crate(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"compiler/span\"]\n"),
        (
            "compiler/span/Cargo.toml",
            "[package]\nname = \"span\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "compiler/span/src/lib.rs",
            "pub struct Bits(u8);\npub struct BitIter(u8);\n\
             impl Iterator for BitIter {\n    type Item = u8;\n    \
             fn next(&mut self) -> Option<u8> { None }\n}\n\
             impl Bits {\n    pub fn iter(&self) -> BitIter { BitIter(self.0) }\n}\n\
             pub fn indexed(b: &Bits) -> usize {\n    b.iter().enumerate().count()\n}\n",
        ),
        (
            "tests/gui/Cargo.toml",
            "[package]\nname = \"gui\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "tests/gui/src/lib.rs",
            "pub mod scroll_traits {\n    pub trait Iterator {\n        \
             fn enumerate(self) {}\n        fn count(self) -> usize { 0 }\n    }\n}\n",
        ),
    ])
    .await;
    let outside: Vec<&String> = edges
        .iter()
        .filter(|edge| edge.starts_with("indexed ") && edge.contains("@tests/"))
        .collect();
    assert!(outside.is_empty(), "{outside:#?}");
}

/// rust-lang/rust's `mini_core.rs` calls `libc::printf` (the `libc` crate's), and a
/// `@call(..)` macro arm reads like a call of `call`: neither lands on a `tests/ui` file's own
/// `mod libc` or a C function in a `run-make` test.
#[tokio::test(flavor = "current_thread")]
async fn rust_paths_and_calls_stay_out_of_other_crates_and_c() {
    let (_dir, edges) = index_crate(&[
        (
            "src/lib.rs",
            "pub fn report() {\n    libc::printf();\n    call();\n}\n",
        ),
        (
            "tests/ui/foreign.rs",
            "mod libc {\n    pub fn printf() {}\n}\nfn main() {\n    libc::printf();\n}\n",
        ),
        ("tests/run-make/ffi/test.c", "void call(void) {}\n"),
    ])
    .await;
    let outside: Vec<&String> = edges
        .iter()
        .filter(|edge| edge.starts_with("report ") && edge.contains("@tests/"))
        .collect();
    assert!(outside.is_empty(), "{outside:#?}");
    assert!(
        has(&edges, "main -calls-> libc::printf @tests/ui/foreign.rs"),
        "{edges:#?}"
    );
}

/// rustc's `use rustc_hir as hir;` then `hir::…`: a crate of the workspace under another name.
#[tokio::test(flavor = "current_thread")]
async fn a_crate_used_under_another_name_resolves_its_paths() {
    let (_dir, edges) = index_crate(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        ),
        (
            "a/src/lib.rs",
            "mod hir;\npub use hir::*;\n\
             pub mod ty {\n    pub struct Instance;\n    impl Instance {\n        \
             pub fn new() -> Instance { Instance }\n    }\n    pub fn helper() {}\n}\n",
        ),
        ("a/src/hir.rs", "pub enum ExprKind {\n    Block(u8),\n}\n"),
        (
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
             [dependencies]\na = { path = \"../a\" }\n",
        ),
        (
            "b/src/lib.rs",
            "use a as aa;\n\npub fn go() {\n    aa::ty::Instance::new();\n    aa::ty::helper();\n    \
             aa::ExprKind::Block(1);\n}\n",
        ),
    ])
    .await;
    for expected in [
        "go -calls-> Instance::new @a/src/lib.rs",
        "go -calls-> ty::helper @a/src/lib.rs",
        "go -calls-> ExprKind::Block @a/src/hir.rs",
    ] {
        assert!(has(&edges, expected), "missing {expected}: {edges:#?}");
    }
}
