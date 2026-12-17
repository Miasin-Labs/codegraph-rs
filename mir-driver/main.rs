//! `RUSTC_WORKSPACE_WRAPPER` that writes the MIR control-flow graph of every local function, closure
//! and async block of a crate as JSON, for codegraph's MIR layer (`src/mir/`).
//!
//! Invoked by cargo as `<driver> <rustc> <args...>`. Three modes:
//! - `--cfg codegraph_mir_probe*` among the args (a one-file refresh): the bodies defined in
//!   `CODEGRAPH_MIR_FILE` go to `CODEGRAPH_MIR_PROBE_OUT` and compilation stops.
//! - `CODEGRAPH_MIR_OUT` set (a full sync): every body of the crate goes to
//!   `<dir>/<crate>-<extra-filename>.json`, then compilation goes on (dependents need its metadata).
//! - otherwise the real rustc runs.
//!
//! The source is embedded in codegraph and compiled with plain `rustc` against the toolchain's
//! `rustc-dev` component: it has no dependencies, so building it never needs the network.
#![feature(rustc_private)]

extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_interface;
extern crate rustc_middle;
extern crate rustc_span;
#[macro_use]
extern crate rustc_public;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::ControlFlow;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};

use rustc_hir::def::DefKind;
use rustc_hir::{CoroutineDesugaring, CoroutineKind, CoroutineSource};
use rustc_middle::ty::print::{with_no_trimmed_paths, with_no_visible_paths, with_resolve_crate_name};
use rustc_middle::ty::{self as mty, TyCtxt};
use rustc_public::rustc_internal;
use rustc_span::DesugaringKind;
use rustc_span::hygiene::MacroKind;
use rustc_span::hygiene::{AstPass, ExpnKind};
use rustc_public::mir::mono::Instance;
use rustc_public::mir::visit::{Location, PlaceContext, statement_location};
use rustc_public::mir::{
    AssertMessage, BasicBlock, Body, Local, MirVisitor, Operand, Place, ProjectionElem, Rvalue,
    StatementKind, TerminatorKind, UnwindAction, VarDebugInfoContents,
};
use rustc_public::ty::{GenericArgs, RigidTy, Span, Ty, TyConst, TyConstKind, TyKind};
use rustc_public::visitor::{Visitable, Visitor};
use rustc_public::{CrateDef, CrateItem, ItemKind};

/// The project root call targets are kept under (`CODEGRAPH_MIR_ROOT`, canonical).
fn project_root() -> Option<&'static Path> {
    static ROOT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| std::env::var_os("CODEGRAPH_MIR_ROOT").map(|root| canonical(Path::new(&root))))
        .as_deref()
}

/// At most this many implementations are listed for a call rustc cannot resolve.
const MAX_IMPLS: usize = 64;

/// The flag cargo passes (through `cargo rustc -- --cfg`) to the one unit a probe compiles.
const PROBE_CFG: &str = "codegraph_mir_probe";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let probe = args.windows(2).any(|w| w[0] == "--cfg" && w[1].starts_with(PROBE_CFG));
    let mode = if probe {
        let file = std::env::var("CODEGRAPH_MIR_FILE").expect("a probe needs CODEGRAPH_MIR_FILE");
        let out = std::env::var("CODEGRAPH_MIR_PROBE_OUT").expect("a probe needs CODEGRAPH_MIR_PROBE_OUT");
        Some(Mode::File { file: canonical(Path::new(&file)), out: PathBuf::from(out) })
    } else {
        match (std::env::var_os("CODEGRAPH_MIR_OUT"), crate_name(&args)) {
            (Some(dir), Some(name)) => {
                let unit = match unit_suffix(&args) {
                    Some(suffix) => format!("{name}{suffix}"),
                    None => name.to_string(),
                };
                Some(Mode::All { out: PathBuf::from(dir).join(format!("{unit}.json")) })
            }
            _ => None,
        }
    };
    let Some(mode) = mode else {
        let err = Command::new(&args[1]).args(&args[2..]).exec();
        eprintln!("codegraph-mir-driver: cannot run {}: {err}", args[1]);
        exit(1);
    };
    // rustc panics when its diagnostic context is dropped after `trimmed_def_paths` ran without any
    // diagnostic printed (`Session::record_trimmed_def_paths`); the labels below print trimmed
    // paths. A set `RUSTC_LOG` skips that check.
    // SAFETY: nothing else runs yet; rustc starts its threads inside `run!`.
    unsafe { std::env::set_var("RUSTC_LOG", "off") };
    let crate_label = crate_name(&args).unwrap_or("").to_string();
    let test = args.iter().any(|a| a == "--test");
    let result = run_with_tcx!(&args[1..], |tcx: TyCtxt<'_>| -> ControlFlow<()> {
        match &mode {
            Mode::File { file, out } => {
                write_unit(out, &crate_label, test, bodies(tcx, Some(file)));
                ControlFlow::Break(())
            }
            Mode::All { out } => {
                write_unit(out, &crate_label, test, bodies(tcx, None));
                ControlFlow::Continue(())
            }
        }
    });
    match result {
        Ok(()) | Err(rustc_public::CompilerError::Interrupted(())) => {}
        Err(rustc_public::CompilerError::Skipped) => {}
        Err(_) => exit(1),
    }
}

enum Mode {
    File { file: PathBuf, out: PathBuf },
    All { out: PathBuf },
}

/// `--crate-name` of a real compilation (cargo's `___` probes of the compiler excluded).
fn crate_name(args: &[String]) -> Option<&str> {
    if args.iter().any(|a| a.starts_with("--print")) {
        return None;
    }
    let name = args.windows(2).find(|w| w[0] == "--crate-name").map(|w| w[1].as_str())?;
    (name != "___").then_some(name)
}

/// The `-C extra-filename=-<hash>` cargo gives each unit: it names the unit's output files.
/// The unit's `-<hash>` suffix: `-C extra-filename`, or for a unit cargo
/// names by directory (a build script: `--out-dir .../<hash>/out`) that
/// directory's hash. codegraph derives the same name from the artifact paths
/// cargo reports (`src/mir/sync.rs::unit_name`).
fn unit_suffix(args: &[String]) -> Option<String> {
    if let Some(extra) = args.iter().find_map(|a| a.strip_prefix("extra-filename=")).filter(|e| !e.is_empty()) {
        return Some(extra.to_string());
    }
    let out_dir = args.windows(2).find(|w| w[0] == "--out-dir").map(|w| Path::new(&w[1]))?;
    let hash = out_dir.parent().filter(|_| out_dir.file_name().is_some_and(|name| name == "out"))?.file_name()?;
    Some(format!("-{}", hash.to_string_lossy()))
}

fn write_unit(out: &Path, crate_name: &str, test: bool, bodies: Bodies) {
    let skipped: Vec<Json> = bodies.skipped.into_iter().map(Json::from).collect();
    let files: Vec<Json> = bodies.files.into_iter().map(Json::from).collect();
    let unit = obj! {
        "crate" => crate_name,
        "test" => test,
        "files" => Json::Arr(files),
        "bodies" => Json::Arr(bodies.records),
        "skipped" => Json::Arr(skipped),
    };
    let mut text = String::new();
    unit.write(&mut text);
    let temp = out.with_extension("json.tmp");
    if let Err(error) = std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, out)) {
        eprintln!("codegraph-mir-driver: cannot write {}: {error}", out.display());
        exit(2);
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn span_file(span: &Span) -> PathBuf {
    canonical(Path::new(&span.get_filename()))
}

fn span_json(span: &Span) -> Json {
    let l = span.get_lines();
    Json::from([l.start_line, l.start_col, l.end_line, l.end_col])
}

/// What kind of body an item is, asked of rustc itself: `rustc_public` cannot represent every
/// type yet (an async closure's `ty().kind()` panics), and the kind must never cost a crate its
/// graphs.
struct ItemKinds<'tcx> {
    tcx: TyCtxt<'tcx>,
}

impl<'tcx> ItemKinds<'tcx> {
    fn def_id(&self, item: &CrateItem) -> rustc_hir::def_id::DefId {
        rustc_public::rustc_internal::internal(self.tcx, item.def_id())
    }

    /// `fn`, `closure` (an async closure included) or `coroutine` (an async block or an `async
    /// fn`'s body).
    fn kind(&self, item: &CrateItem) -> &'static str {
        let id = self.def_id(item);
        match self.tcx.def_kind(id) {
            DefKind::Closure if self.tcx.coroutine_kind(id).is_some() => "coroutine",
            DefKind::Closure => "closure",
            _ => "fn",
        }
    }

    fn is_async_fn(&self, item: &CrateItem) -> bool {
        let id = self.def_id(item);
        matches!(self.tcx.def_kind(id), DefKind::Fn | DefKind::AssocFn) && self.tcx.asyncness(id).is_async()
    }

    /// What libtest generates and no source spells: the harness's `main`, and the closure
    /// `#[test]`/`#[bench]` wraps each test in (it has the test's whole item as its span, so it
    /// would shadow the test at its lines).
    fn is_test_harness_main(&self, item: &CrateItem) -> bool {
        let span = self.tcx.def_span(self.def_id(item));
        match span.ctxt().outer_expn_data().kind {
            ExpnKind::AstPass(AstPass::TestHarness) => true,
            ExpnKind::Macro(MacroKind::Attr, name) => {
                self.kind(item) == "closure" && matches!(name.as_str(), "test" | "bench")
            }
            _ => false,
        }
    }

    /// The coroutine that holds an `async fn`'s code (its parent is the fn).
    fn is_async_fn_body(&self, item: &CrateItem) -> bool {
        let id = self.def_id(item);
        matches!(
            self.tcx.coroutine_kind(id),
            Some(CoroutineKind::Desugared(CoroutineDesugaring::Async, CoroutineSource::Fn))
        )
    }
}

/// The graph of every local body (only those defined in `only`, when given). An `async fn` only
/// builds its coroutine: its record carries the coroutine's body, and the coroutine has none of
/// its own. A body `rustc_public` cannot convert (it panics on types it does not lower yet) is
/// left out and named in the unit's `skipped` list, never the crate's whole output.
fn bodies(tcx: TyCtxt<'_>, only: Option<&Path>) -> Bodies {
    let kinds = ItemKinds { tcx };
    let items: Vec<CrateItem> = rustc_public::all_local_items()
        .into_iter()
        .filter(|item| item.kind() == ItemKind::Fn && item.has_body())
        .collect();
    let mut async_bodies: HashMap<rustc_public::DefId, CrateItem> = HashMap::new();
    for item in &items {
        if let Some(parent) = item.def_id().parent()
            && kinds.is_async_fn_body(item)
        {
            async_bodies.entry(parent).or_insert(*item);
        }
    }
    let lifted: HashSet<rustc_public::DefId> = async_bodies.values().map(|item| item.def_id()).collect();
    let mut out = Bodies::default();
    for source in tcx.sess.source_map().files().iter() {
        if source.cnum != rustc_span::def_id::LOCAL_CRATE {
            continue;
        }
        let Some(path) = source.name.clone().into_local_path() else { continue };
        let path = canonical(&path);
        if only.is_none_or(|only| only == path) && path.is_absolute() && path.is_file() {
            out.files.push(path.to_string_lossy().into_owned());
        }
    }
    for item in &items {
        if lifted.contains(&item.def_id()) || kinds.is_test_harness_main(item) {
            continue;
        }
        let file = span_file(&item.span());
        if only.is_some_and(|only| only != file) || !file.is_absolute() || !file.is_file() {
            continue;
        }
        let body_item = async_bodies.get(&item.def_id()).copied().unwrap_or(*item);
        match quietly(|| record(&kinds, item, body_item, file.clone())) {
            Some(record) => out.records.push(record),
            None => out.skipped.push(item.name()),
        }
    }
    out
}

#[derive(Default)]
struct Bodies {
    /// The crate's own source files (absolute), bodies or not: a file of only
    /// `mod`s or constants is compiled too, and codegraph marks it current.
    files: Vec<String>,
    records: Vec<Json>,
    /// Bodies whose conversion panicked, by name.
    skipped: Vec<String>,
}

/// `f()`, or `None` when it panics; the panic prints nothing (rustc's hook would report an
/// internal compiler error for what is a gap in `rustc_public`).
fn quietly<T>(f: impl FnOnce() -> T) -> Option<T> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(hook);
    result.ok()
}

/// One body's record: its graph, its dataflow and where it is defined. `body_item` is the item
/// whose MIR holds the code (the coroutine of an `async fn`).
fn record(kinds: &ItemKinds<'_>, item: &CrateItem, body_item: CrateItem, file: PathBuf) -> Json {
    let body = body_item.expect_body();
    let kind = kinds.kind(item);
    let cfg = Cfg {
        body: &body,
        file: file.clone(),
        names: local_names(&body),
        tcx: kinds.tcx,
        caller: kinds.def_id(&body_item),
        drop_flags: drop_flags(&body),
    };
    let cleanup = cleanup_blocks(&body);
    let blocks: Vec<Json> = body
        .blocks
        .iter()
        .enumerate()
        .map(|(id, block)| {
            // Compact: a block's id is its position; absent fields are null, false or empty.
            let (kind, label, succ) = cfg.terminator(block);
            let succ: Vec<Json> = succ
                .into_iter()
                .map(|(to, label)| if label.is_empty() { obj! {"to" => to} } else { obj! {"to" => to, "label" => label} })
                .collect();
            let mut fields = vec![("kind", Json::from(kind)), ("succ", Json::from(succ))];
            if !label.is_empty() {
                fields.push(("label", Json::from(label)));
            }
            if let Some(lines) = cfg.lines(block) {
                fields.push(("lines", Json::from(lines)));
            }
            if let Some(test) = cfg.test_span(block) {
                fields.push(("test", Json::from(test)));
            }
            if cleanup.contains(&id) {
                fields.push(("cleanup", Json::Bool(true)));
            }
            if let Some(target) = cfg.call_target(block) {
                fields.extend(target);
                // The call's own line (a block's lines also cover the statements before it).
                fields.push(("at", Json::from(block.terminator.source_info.span.get_lines().start_line)));
            }
            if cfg.is_drop_flag_switch(block) {
                fields.push(("drop_flag", Json::Bool(true)));
            }
            let (desugar, callsite) = cfg.origin(&block.terminator.source_info.span);
            if let Some(desugar) = desugar {
                fields.push(("desugar", Json::from(desugar)));
            }
            if let Some(line) = callsite.filter(|_| cfg.lines(block).is_none()) {
                fields.push(("callsite", Json::from(line)));
            }
            Json::Obj(fields)
        })
        .collect();
    let def = item.span();
    obj! {
        "name" => item.name(),
        "kind" => kind,
        "async" => kinds.is_async_fn(item),
        "parent" => item.def_id().parent().map(|p| p.name()),
        "file" => file.to_string_lossy().into_owned(),
        "def" => span_json(&def),
        "body" => span_json(&item.expect_body().span),
        "entry" => 0usize,
        "blocks" => blocks,
        "dataflow" => cfg.dataflow(def.get_lines().start_line),
        // The blocks carry the facts `flow()` reads instead of the source text:
        // `drop_flag`, `desugar`, `callsite`, `impls`/`dispatch`.
        "facts" => 1usize,
    }
}

/// A JSON value, written by hand: the driver links only the compiler's crates.
#[derive(Clone)]
enum Json {
    Null,
    Bool(bool),
    Int(usize),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

macro_rules! obj {
    ($($key:literal => $value:expr),* $(,)?) => {
        Json::Obj(vec![$(($key, Json::from($value))),*])
    };
}
use obj;

impl Json {
    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Str(s) => {
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Json::Obj(fields) => {
                out.push('{');
                for (i, (key, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    Json::Str((*key).to_string()).write(out);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

impl From<bool> for Json {
    fn from(b: bool) -> Json {
        Json::Bool(b)
    }
}
impl From<usize> for Json {
    fn from(n: usize) -> Json {
        Json::Int(n)
    }
}
impl From<&str> for Json {
    fn from(s: &str) -> Json {
        Json::Str(s.to_string())
    }
}
impl From<String> for Json {
    fn from(s: String) -> Json {
        Json::Str(s)
    }
}
impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(o: Option<T>) -> Json {
        o.map_or(Json::Null, Into::into)
    }
}
impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(v: Vec<T>) -> Json {
        Json::Arr(v.into_iter().map(Into::into).collect())
    }
}
impl<const N: usize> From<[usize; N]> for Json {
    fn from(a: [usize; N]) -> Json {
        Json::Arr(a.into_iter().map(Json::Int).collect())
    }
}

/// Blocks reachable from an unwind edge: cleanup blocks only lead to other cleanup blocks.
fn cleanup_blocks(body: &Body) -> HashSet<usize> {
    let mut queue: VecDeque<usize> = body
        .blocks
        .iter()
        .filter_map(|b| match b.terminator.kind.unwind() {
            Some(UnwindAction::Cleanup(t)) => Some(*t),
            _ => None,
        })
        .collect();
    let mut seen = HashSet::new();
    while let Some(b) = queue.pop_front() {
        if seen.insert(b) {
            queue.extend(body.blocks[b].terminator.successors());
        }
    }
    seen
}

/// The locals drop elaboration added: a `bool` no variable names, only ever set to a constant.
/// A switch on one is the end of a scope deciding whether something is still to drop, not a
/// branch of the source.
fn drop_flags(body: &Body) -> HashSet<Local> {
    let named: HashSet<Local> = body
        .var_debug_info
        .iter()
        .filter_map(|info| match &info.value {
            VarDebugInfoContents::Place(p) => Some(p.local),
            _ => None,
        })
        .collect();
    let mut constant_only: HashMap<Local, bool> = HashMap::new();
    for block in &body.blocks {
        for statement in &block.statements {
            if let StatementKind::Assign(place, rvalue) = &statement.kind {
                let constant = place.projection.is_empty() && matches!(rvalue, Rvalue::Use(Operand::Constant(_), ..));
                *constant_only.entry(place.local).or_insert(true) &= constant;
            }
        }
        if let TerminatorKind::Call { destination, .. } = &block.terminator.kind {
            constant_only.insert(destination.local, false);
        }
    }
    let locals = body.locals();
    constant_only
        .into_iter()
        .filter(|(local, constant)| *constant && !named.contains(local) && locals[*local].ty.kind().is_bool())
        .map(|(local, _)| local)
        .collect()
}

fn local_names(body: &Body) -> HashMap<Local, String> {
    body.var_debug_info
        .iter()
        .filter_map(|info| match &info.value {
            VarDebugInfoContents::Place(p) if p.projection.is_empty() => Some((p.local, info.name.clone())),
            _ => None,
        })
        .collect()
}

/// Every place an rvalue or operand touches, and whether the access mutates it (`&mut x`,
/// `&raw mut x`).
struct Places {
    found: Vec<(Place, bool)>,
}

impl MirVisitor for Places {
    fn visit_place(&mut self, place: &Place, ptx: PlaceContext, _location: Location) {
        self.found.push((place.clone(), ptx.is_mutating()));
    }
}

struct Cfg<'a, 'tcx> {
    body: &'a Body,
    file: PathBuf,
    names: HashMap<Local, String>,
    tcx: TyCtxt<'tcx>,
    /// The body's own item: the typing environment calls in it resolve in.
    caller: rustc_hir::def_id::DefId,
    /// Locals rustc's drop elaboration added (see [`drop_flags`]).
    drop_flags: HashSet<Local>,
}

impl Cfg<'_, '_> {
    /// A place as the source spells it: the variable and its field path (`self.cfg.limit`), derefs
    /// dropped; `None` for a compiler temporary. Stops at an index or a variant downcast.
    fn place_path(&self, place: &Place) -> Option<String> {
        let mut path = self.names.get(&place.local)?.clone();
        let mut ty = self.body.locals().get(place.local)?.ty;
        for elem in &place.projection {
            match elem {
                ProjectionElem::Deref => {}
                ProjectionElem::Field(index, _) => {
                    let name = match ty.kind() {
                        TyKind::RigidTy(RigidTy::Adt(def, _)) if def.num_variants() == 1 => {
                            def.variants()[0].fields().get(*index).map(|field| field.name.clone())
                        }
                        TyKind::RigidTy(RigidTy::Tuple(_)) => Some(index.to_string()),
                        _ => None,
                    };
                    let Some(name) = name else { break };
                    path = format!("{path}.{name}");
                }
                _ => break,
            }
            let Ok(next) = elem.ty(ty) else { break };
            ty = next;
        }
        Some(path)
    }

    /// The defs and uses of the function's named variables and their fields, in MIR order, as
    /// `{"line", "col", "var", "kind": "def"|"use", "how", "block"}`. An assignment, a call's result
    /// or a parameter defines a place; so does a call it is passed to as `&mut` (`v.push(x)`) and a
    /// write through a reference or raw pointer to it, wherever that pointer was kept: a temporary,
    /// a copy of one, or a struct field (`s.p = &raw mut x; ... *s.p = 1`), and a call given the
    /// struct that holds it.
    fn dataflow(&self, start_line: usize) -> Vec<Json> {
        type Key = (Local, Vec<usize>);
        /// The field path of a place up to its first deref (where the pointer is kept), or `None`
        /// when it has none.
        fn key_before_deref(place: &Place) -> Option<Key> {
            let mut fields = Vec::new();
            for elem in &place.projection {
                match elem {
                    ProjectionElem::Field(index, _) => fields.push(*index),
                    ProjectionElem::Deref => return Some((place.local, fields)),
                    _ => return None,
                }
            }
            None
        }
        /// The place's own key when it is only fields (no deref).
        fn key(place: &Place) -> Option<Key> {
            let mut fields = Vec::new();
            for elem in &place.projection {
                match elem {
                    ProjectionElem::Field(index, _) => fields.push(*index),
                    _ => return None,
                }
            }
            Some((place.local, fields))
        }
        let body = self.body;
        let mut events = Vec::new();
        // Places that hold `&mut x` or `&raw mut x`, by where they are kept: the variable they point
        // to, and that place's own key (so pointers kept inside it are reachable through it).
        let mut borrows: HashMap<Key, (String, Option<Key>)> = HashMap::new();
        let push = |events: &mut Vec<Json>, block: usize, span: &Span, var: Option<String>, kind: &str, how: &str| {
            let Some(var) = var else { return };
            if span_file(span) != self.file {
                return;
            }
            let l = span.get_lines();
            if l.start_line == 0 {
                return;
            }
            events.push(obj! {"line" => l.start_line, "col" => l.start_col, "var" => var, "kind" => kind, "how" => how, "block" => block});
        };
        for local in 1..=body.arg_locals().len() {
            if let Some(name) = self.names.get(&local) {
                events.push(obj! {"line" => start_line, "col" => 1usize, "var" => name.as_str(), "kind" => "def", "how" => "parameter", "block" => 0usize});
            }
        }
        // What a read of `place` stands for: the variable a kept pointer points to, else the place.
        let through = |borrows: &HashMap<Key, (String, Option<Key>)>, place: &Place| -> Option<String> {
            key_before_deref(place).and_then(|k| borrows.get(&k).map(|(path, _)| path.clone()))
        };
        // Every variable a call given `key` can write: what the pointers kept in it (or in its fields)
        // point to, and, through a pointer to a struct, the pointers kept inside that struct.
        let reachable = |borrows: &HashMap<Key, (String, Option<Key>)>, start: Key| -> Vec<String> {
            let mut found = Vec::new();
            let mut queue = vec![start];
            let mut seen: HashSet<Key> = HashSet::new();
            while let Some((local, fields)) = queue.pop() {
                if !seen.insert((local, fields.clone())) {
                    continue;
                }
                for ((l, f), (path, inner)) in borrows {
                    if *l == local && f.starts_with(&fields) {
                        found.push(path.clone());
                        if let Some(inner) = inner {
                            queue.push(inner.clone());
                        }
                    }
                }
            }
            found.sort();
            found.dedup();
            found
        };
        for (index, block) in body.blocks.iter().enumerate() {
            for (position, statement) in block.statements.iter().enumerate() {
                let StatementKind::Assign(destination, rvalue) = &statement.kind else { continue };
                let span = &statement.source_info.span;
                let mut places = Places { found: Vec::new() };
                places.visit_rvalue(rvalue, statement_location(body, &index, position));
                let destination_key = key(destination);
                for (place, mutating) in &places.found {
                    let target = through(&borrows, place).or_else(|| self.place_path(place));
                    if *mutating {
                        // `&mut x` / `&raw mut x` kept in the destination (a local or a field).
                        if let (Some(k), Some(target)) = (destination_key.clone(), target) {
                            let pointee = key(place).or_else(|| key_before_deref(place).and_then(|k| borrows.get(&k).and_then(|(_, inner)| inner.clone())));
                            borrows.insert(k, (target, pointee));
                        }
                    } else {
                        push(&mut events, index, span, target, "use", "");
                    }
                }
                // A copy or move of a kept pointer, or a struct built around one, still points there.
                match rvalue {
                    Rvalue::Use(Operand::Copy(source) | Operand::Move(source), _) => {
                        if let (Some(from), Some(to)) = (key(source), destination_key.clone()) {
                            let carried: Vec<(Key, (String, Option<Key>))> = borrows
                                .iter()
                                .filter(|((local, fields), _)| *local == from.0 && fields.starts_with(&from.1))
                                .map(|((_, fields), target)| {
                                    let mut moved = to.1.clone();
                                    moved.extend_from_slice(&fields[from.1.len()..]);
                                    ((to.0, moved), target.clone())
                                })
                                .collect();
                            borrows.extend(carried);
                        }
                    }
                    Rvalue::Aggregate(_, operands) => {
                        if let Some(to) = destination_key.clone() {
                            for (field, operand) in operands.iter().enumerate() {
                                if let Operand::Copy(source) | Operand::Move(source) = operand
                                    && let Some(from) = key(source)
                                    && let Some(target) = borrows.get(&from).cloned()
                                {
                                    let mut fields = to.1.clone();
                                    fields.push(field);
                                    borrows.insert((to.0, fields), target);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if destination.projection.iter().any(|e| matches!(e, ProjectionElem::Deref)) {
                    match through(&borrows, destination) {
                        Some(target) => push(&mut events, index, span, Some(target), "def", "through a pointer"),
                        None => push(&mut events, index, span, self.place_path(destination), "def", "field"),
                    }
                } else {
                    let how = if destination.projection.is_empty() { "" } else { "field" };
                    push(&mut events, index, span, self.place_path(destination), "def", how);
                }
            }
            let span = &block.terminator.source_info.span;
            match &block.terminator.kind {
                TerminatorKind::Call { args, destination, .. } => {
                    for arg in args {
                        let (Operand::Copy(place) | Operand::Move(place)) = arg else { continue };
                        // Every pointer the argument holds (itself, fields of a struct, pointers kept
                        // in what it points to) lets the callee write.
                        let held = key(place).map(|k| reachable(&borrows, k)).unwrap_or_default();
                        if held.is_empty() {
                            push(&mut events, index, span, through(&borrows, place).or_else(|| self.place_path(place)), "use", "");
                        }
                        for target in held {
                            push(&mut events, index, span, Some(target), "def", "&mut passed to a call");
                        }
                    }
                    if destination.projection.is_empty() {
                        push(&mut events, index, span, self.place_path(destination), "def", "call result");
                    }
                }
                TerminatorKind::SwitchInt { discr: Operand::Copy(place) | Operand::Move(place), .. } => {
                    push(&mut events, index, span, self.place_path(place), "use", "");
                }
                _ => {}
            }
        }
        events
    }

    fn lines(&self, block: &BasicBlock) -> Option<[usize; 2]> {
        let spans = block
            .statements
            .iter()
            .map(|s| &s.source_info.span)
            .chain([&block.terminator.source_info.span]);
        let mut range: Option<[usize; 2]> = None;
        for span in spans.filter(|s| span_file(s) == self.file) {
            let l = span.get_lines();
            if l.start_line == 0 {
                continue; // a dummy span (compiler-made statements)
            }
            range = Some(match range {
                None => [l.start_line, l.end_line],
                Some([a, b]) => [a.min(l.start_line), b.max(l.end_line)],
            });
        }
        range
    }

    /// What a branch tests, as `[start_line, start_col, end_line, end_col]` in the function's file:
    /// for `a || b` each operand's branch has its own span.
    fn test_span(&self, block: &BasicBlock) -> Option<[usize; 4]> {
        let TerminatorKind::SwitchInt { .. } = block.terminator.kind else { return None };
        let span = &block.terminator.source_info.span;
        (span_file(span) == self.file).then(|| {
            let l = span.get_lines();
            [l.start_line, l.start_col, l.end_line, l.end_col]
        })
    }

    fn place(&self, place: &Place) -> String {
        if let Some(info) = self.body.var_debug_info.iter().find(|i| i.value == VarDebugInfoContents::Place(place.clone())) {
            return info.name.clone();
        }
        let mut s = self.names.get(&place.local).cloned().unwrap_or_else(|| format!("_{}", place.local));
        for elem in &place.projection {
            match elem {
                ProjectionElem::Deref => s = format!("*{s}"),
                ProjectionElem::Field(i, _) => s = format!("{s}.{i}"),
                _ => {}
            }
        }
        s
    }

    fn operand(&self, op: &Operand) -> String {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self.place(p),
            Operand::Constant(c) => format!("{}", c.const_.ty()),
            Operand::RuntimeChecks(_) => "runtime checks".into(),
        }
    }

    fn callee(&self, func: &Operand) -> String {
        let Ok(ty) = func.ty(self.body.locals()) else { return self.operand(func) };
        match ty.kind() {
            TyKind::RigidTy(RigidTy::FnDef(def, args)) => match (!has_params(&args)).then(|| Instance::resolve(def, &args)) {
                Some(Ok(instance)) => short_fn(&instance.trimmed_name()),
                _ => short_fn(&def.trimmed_name()),
            },
            _ => self.operand(func),
        }
    }

    /// The local function a call runs, as rustc resolves it in the caller's typing environment:
    /// an implementation where the types decide it (concrete or bounded), else the declaration
    /// with the project's implementations as `impls` and `dispatch` (`dyn` or `generic`).
    fn call_target(&self, block: &BasicBlock) -> Option<Vec<(&'static str, Json)>> {
        let TerminatorKind::Call { func, .. } = &block.terminator.kind else { return None };
        let ty = func.ty(self.body.locals()).ok()?;
        let TyKind::RigidTy(RigidTy::FnDef(def, args)) = ty.kind() else { return None };
        let tcx = self.tcx;
        let declared: rustc_hir::def_id::DefId = rustc_internal::internal(tcx, def.def_id());
        let resolved = quietly(|| {
            let args = rustc_internal::internal(tcx, &args);
            // `TypingEnv::post_analysis` as built before its rename (`post_analysis_no_rigid_aliases`).
            let typing_env = mty::TypingEnv::new(
                tcx.param_env_normalized_for_post_analysis(self.caller),
                mty::TypingMode::PostAnalysis,
            );
            mty::Instance::try_resolve(tcx, typing_env, declared, args)
        })
        .and_then(|resolved| resolved.ok())
        .flatten();
        let mut fields = Vec::new();
        let target = match resolved {
            Some(instance) if !matches!(instance.def, mty::InstanceKind::Virtual(..)) => instance.def_id(),
            other => {
                let dispatch = if other.is_some() { "dyn" } else { "generic" };
                let impls = self.implementations(declared);
                if !impls.is_empty() {
                    fields.push(("dispatch", Json::from(dispatch)));
                    fields.push(("impls", Json::Arr(impls)));
                }
                declared
            }
        };
        if let Some(target) = self.definition(target) {
            fields.push(("target", target));
        }
        (!fields.is_empty()).then_some(fields)
    }

    /// The project's implementations of a trait method (at most [`MAX_IMPLS`]); none for a method
    /// of no trait.
    fn implementations(&self, method: rustc_hir::def_id::DefId) -> Vec<Json> {
        let tcx = self.tcx;
        let Some(trait_id) = tcx.trait_of_assoc(method) else { return Vec::new() };
        tcx.all_impls(trait_id)
            .filter_map(|imp| tcx.impl_item_implementor_ids(imp).get(&method).copied())
            .filter_map(|item| self.definition(item))
            .take(MAX_IMPLS)
            .collect()
    }

    /// `{name, file, line}` of a project function: one of this crate, or of another crate whose
    /// source is under the project root (`CODEGRAPH_MIR_ROOT`: a workspace member, a path
    /// dependency).
    fn definition(&self, id: rustc_hir::def_id::DefId) -> Option<Json> {
        let tcx = self.tcx;
        let span = tcx.def_span(id);
        let file = span_file(&rustc_internal::stable(span));
        if !id.is_local() && !project_root().is_some_and(|root| file.starts_with(root)) {
            return None;
        }
        let line = tcx.sess.source_map().lookup_char_pos(span.lo()).line;
        // The path it is defined at, as its own crate's bodies are named: another crate's item would
        // print through its public re-export (`krate::Api` for `krate::m::Api`).
        let name = with_resolve_crate_name!(with_no_trimmed_paths!(with_no_visible_paths!(tcx.def_path_str(id))));
        Some(obj! {"name" => name, "file" => file.to_string_lossy().into_owned(), "line" => line})
    }

    /// A switch on a drop flag (see [`drop_flags`]).
    fn is_drop_flag_switch(&self, block: &BasicBlock) -> bool {
        let TerminatorKind::SwitchInt { discr: Operand::Copy(place) | Operand::Move(place), .. } = &block.terminator.kind
        else {
            return false;
        };
        place.projection.is_empty() && self.drop_flags.contains(&place.local)
    }

    /// What wrote the code at `span`: the desugaring it comes from (`?`, `for`, `await`, ...), and,
    /// for code a macro expanded, the line in this file the macro was called on.
    fn origin(&self, span: &Span) -> (Option<&'static str>, Option<usize>) {
        let tcx = self.tcx;
        let internal: rustc_span::Span = rustc_internal::internal(tcx, span);
        let desugar = internal.desugaring_kind().map(|kind| match kind {
            DesugaringKind::QuestionMark => "?",
            DesugaringKind::ForLoop => "for",
            DesugaringKind::WhileLoop => "while",
            DesugaringKind::Await => "await",
            DesugaringKind::Async => "async",
            other => other.descr(),
        });
        let callsite = internal.from_expansion().then(|| internal.source_callsite()).and_then(|call| {
            (span_file(&rustc_internal::stable(call)) == self.file)
                .then(|| tcx.sess.source_map().lookup_char_pos(call.lo()).line)
        });
        (desugar, callsite)
    }
    fn terminator(&self, block: &BasicBlock) -> (&'static str, String, Vec<(usize, String)>) {
        let mut succ = Vec::new();
        let (kind, label) = match &block.terminator.kind {
            TerminatorKind::Goto { target } => {
                succ.push((*target, String::new()));
                ("goto", "goto".to_string())
            }
            TerminatorKind::SwitchInt { discr, targets } => {
                let (label, names) = self.switch(block, discr);
                let mut covered = HashSet::new();
                for (value, target) in targets.branches() {
                    covered.insert(value);
                    let name = names.iter().find(|(v, _)| *v == value).map(|(_, n)| n.clone());
                    succ.push((target, name.unwrap_or_else(|| value.to_string())));
                }
                let rest: Vec<&String> = names.iter().filter(|(v, _)| !covered.contains(v)).map(|(_, n)| n).collect();
                let other = match rest.as_slice() {
                    [only] => (*only).clone(),
                    _ => "otherwise".to_string(),
                };
                succ.push((targets.otherwise(), other));
                ("switch", label)
            }
            TerminatorKind::Return => ("return", "return".into()),
            TerminatorKind::Resume => ("resume", "resume unwinding".into()),
            TerminatorKind::Abort => ("abort", "abort".into()),
            TerminatorKind::Unreachable => ("unreachable", "unreachable".into()),
            TerminatorKind::Drop { place, target, .. } => {
                succ.push((*target, String::new()));
                ("drop", format!("drop {}", self.place(place)))
            }
            TerminatorKind::Call { func, target, .. } => {
                succ.extend(target.map(|t| (t, "ok".to_string())));
                ("call", format!("call {}(..)", self.callee(func)))
            }
            TerminatorKind::Assert { msg, target, .. } => {
                succ.push((*target, String::new()));
                ("assert", assert_label(msg))
            }
            TerminatorKind::InlineAsm { destination, .. } => {
                succ.extend(destination.map(|t| (t, "ok".to_string())));
                ("asm", "inline asm".into())
            }
        };
        if let Some(UnwindAction::Cleanup(t)) = block.terminator.kind.unwind() {
            succ.push((*t, "unwind".into()));
        }
        (kind, label, succ)
    }

    /// The switch label and, when known, a name for each switch value.
    fn switch(&self, block: &BasicBlock, discr: &Operand) -> (String, Vec<(u128, String)>) {
        let switched = self.operand(discr);
        let source = match discr {
            Operand::Copy(p) | Operand::Move(p) => block.statements.iter().rev().find_map(|s| match &s.kind {
                StatementKind::Assign(dest, Rvalue::Discriminant(src)) if dest == p => Some(src.clone()),
                _ => None,
            }),
            _ => None,
        };
        let Some(src) = source else {
            let is_bool = discr.ty(self.body.locals()).is_ok_and(|t| t.kind().is_bool());
            let names = if is_bool { vec![(0, "false".into()), (1, "true".into())] } else { vec![] };
            return (format!("switch on {switched}"), names);
        };
        let ty = src.ty(self.body.locals()).ok();
        let what = match self.place(&src) {
            _ if ty.is_some_and(|t| t.kind().is_coroutine()) => "async state".to_string(),
            name if name.starts_with('_') || name.starts_with('*') => ty.map_or(name, |t| short_path(&t.to_string())),
            name => name,
        };
        (format!("switch on {switched} (discriminant of {what})"), ty.map(variant_names).unwrap_or_default())
    }
}

/// Whether `args` mention a generic parameter, which `Instance::resolve` cannot resolve.
fn has_params(args: &GenericArgs) -> bool {
    struct FindParam;
    impl Visitor for FindParam {
        type Break = ();
        fn visit_ty(&mut self, ty: &Ty) -> ControlFlow<()> {
            if let TyKind::Param(_) = ty.kind() { ControlFlow::Break(()) } else { ty.super_visit(self) }
        }
        fn visit_const(&mut self, c: &TyConst) -> ControlFlow<()> {
            if let TyConstKind::Param(_) = c.kind() { ControlFlow::Break(()) } else { c.super_visit(self) }
        }
    }
    args.visit(&mut FindParam).is_break()
}

fn variant_names(ty: Ty) -> Vec<(u128, String)> {
    match ty.kind() {
        TyKind::RigidTy(RigidTy::Adt(adt, _)) => {
            adt.variants().iter().map(|v| (adt.discriminant_for_variant(v.idx()).val, v.name())).collect()
        }
        // rustc's coroutine layout: 0 unresumed, 1 returned, 2 poisoned, then one per suspend point.
        TyKind::RigidTy(RigidTy::Coroutine(..)) => {
            let fixed = ["start", "returned", "panicked"].into_iter().enumerate();
            fixed.map(|(v, n)| (v as u128, n.to_string())).chain((3..64).map(|v| (v, format!("resume #{}", v - 3)))).collect()
        }
        _ => vec![],
    }
}

/// Index of the `>` closing the `<` at `open`.
fn closing(s: &str, open: usize) -> usize {
    let mut depth = 0;
    let mut prev = ' ';
    for (i, c) in s[open..].char_indices() {
        match c {
            '<' => depth += 1,
            '>' if prev == '-' => {}
            '>' if depth == 1 => return open + i,
            '>' => depth -= 1,
            _ => {}
        }
        prev = c;
    }
    s.len() - 1
}

/// `a::b::<impl T>::f::<X>` -> `T::f`; `m::<impl Tr for T>::f` -> `<T as Tr>::f`.
fn short_fn(name: &str) -> String {
    let mut name = name.to_string();
    // Generic arguments first: one may name an impl's item itself (`starts_with::<{fn item
    // char::<impl char>::is_uppercase}>`), which is not the impl this path runs in.
    let mut from = 0;
    while let Some(found) = name[from..].find("::<") {
        let start = from + found;
        if name[start + 3..].starts_with("impl ") {
            from = start + 3;
            continue;
        }
        let close = closing(&name, start + 2);
        name.replace_range(start..=close, "");
        from = start;
    }
    if let Some(open) = name.rfind("<impl ") {
        let close = closing(&name, open);
        let inner = short_path(&name[open + 6..close]);
        let ty = match inner.split_once(" for ") {
            Some((tr, ty)) => format!("<{ty} as {tr}>"),
            None => inner,
        };
        name = ty + &name[close + 1..];
    }
    name
}

/// `std::result::Result<u32, std::num::ParseIntError>` -> `Result<u32, ParseIntError>`.
fn short_path(path: &str) -> String {
    let mut out = String::new();
    let mut segment = String::new();
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            segment.push(c);
        } else if c == ':' && chars.peek() == Some(&':') {
            chars.next();
            segment.clear();
        } else {
            out.push_str(&segment);
            segment.clear();
            out.push(c);
        }
    }
    out + &segment
}

fn assert_label(msg: &AssertMessage) -> String {
    match msg {
        AssertMessage::BoundsCheck { .. } => "assert index < len".into(),
        AssertMessage::Overflow(op, ..) => format!("assert !overflow ({op:?})"),
        AssertMessage::OverflowNeg(_) => "assert !overflow (Neg)".into(),
        AssertMessage::DivisionByZero(_) | AssertMessage::RemainderByZero(_) => "assert divisor != 0".into(),
        other => format!("assert: {}", other.description().unwrap_or("check")),
    }
}
