//! Library models for taint: which library calls are sources, sinks,
//! sanitizers (barriers and barrier guards), and how data moves through
//! them (summaries, neutrals) — imported from CodeQL's Models-as-Data
//! ([`mad`], MIT-licensed, `github/codeql`) instead of written by hand.
//!
//! A model names a callable (namespace — a Java package, C++ namespace,
//! Rust module path, Python/JS module — plus a type and a method or
//! function name, an optional arity) and positions on its calls
//! ([`Pos`]: the receiver, an argument, the result). The vendored data
//! (`data/*.tsv`, attribution in `data/NOTICE`) is a generated subset of
//! the upstream models; `codegraph models import-codeql <checkout>`
//! regenerates it, and `CODEGRAPH_MODELS_DIR` loads another import at run
//! time instead (e.g. with the generated summaries). `CODEGRAPH_MODELS=0`
//! turns every model off; `CODEGRAPH_MODEL_SUMMARIES=0` keeps the
//! sources/sinks but not the summaries.
//!
//! The same files hold type facts ([`facts`]: what a framework's types
//! forward and return, e.g. Laravel's Eloquent, `models import-laravel`).
//! Models load in layers, each `<language>[-<anything>].tsv` files: the
//! vendored data (or `CODEGRAPH_MODELS_DIR`), then `~/.codegraph/models/`,
//! then the project's `.codegraph/models/` ([`for_project`]); a later
//! layer's rows replace the earlier rows of the same key.
//!
//! Rules use models by kind (`sinks: [{model: sql-injection}]`, see
//! [`kinds`]); calls are matched to models through the index's resolution
//! and, where it has none (library code the index holds no node for), the
//! file's imports and declared types ([`matcher`]).

mod facts;
pub mod kinds;
pub mod laravel;
pub mod mad;
pub mod matcher;
mod report;
pub(super) mod site;
mod store;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

pub use facts::{Fact, FactRole, TypeFacts};
pub use report::model_match_report;
pub use store::{parse_facts, parse_models, write_facts, write_models};

use crate::types::Language;

/// The languages models exist for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModelLanguage {
    Java,
    /// C and C++ (CodeQL's `cpp` models cover both).
    Cpp,
    Python,
    /// JavaScript and TypeScript.
    JavaScript,
    Rust,
    /// Type facts only (taint does not lower PHP).
    Php,
}

impl ModelLanguage {
    pub const ALL: [ModelLanguage; 6] = [
        ModelLanguage::Java,
        ModelLanguage::Cpp,
        ModelLanguage::Python,
        ModelLanguage::JavaScript,
        ModelLanguage::Rust,
        ModelLanguage::Php,
    ];

    /// The languages CodeQL has models for that taint lowers.
    pub const CODEQL: [ModelLanguage; 5] = [
        ModelLanguage::Java,
        ModelLanguage::Cpp,
        ModelLanguage::Python,
        ModelLanguage::JavaScript,
        ModelLanguage::Rust,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ModelLanguage::Java => "java",
            ModelLanguage::Cpp => "cpp",
            ModelLanguage::Python => "python",
            ModelLanguage::JavaScript => "javascript",
            ModelLanguage::Rust => "rust",
            ModelLanguage::Php => "php",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.as_str() == text)
    }

    /// CodeQL's directory name for the language (`github/codeql/<dir>`).
    pub fn from_codeql_dir(dir: &str) -> Option<Self> {
        Some(match dir {
            "java" => ModelLanguage::Java,
            "cpp" => ModelLanguage::Cpp,
            "python" => ModelLanguage::Python,
            "javascript" => ModelLanguage::JavaScript,
            "rust" => ModelLanguage::Rust,
            _ => return None,
        })
    }

    /// The taint models a file of `language` uses.
    pub fn of(language: Language) -> Option<Self> {
        Some(match language {
            Language::Java => ModelLanguage::Java,
            Language::C | Language::Cpp => ModelLanguage::Cpp,
            Language::Python => ModelLanguage::Python,
            Language::Javascript | Language::Typescript | Language::Tsx | Language::Jsx => {
                ModelLanguage::JavaScript
            }
            Language::Rust => ModelLanguage::Rust,
            _ => return None,
        })
    }

    /// Separator between namespace, type and name when written out.
    pub fn separator(self) -> &'static str {
        match self {
            ModelLanguage::Cpp | ModelLanguage::Rust => "::",
            ModelLanguage::Php => "\\",
            _ => ".",
        }
    }
}

/// What a model says of a callable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    /// Its `output` is untrusted data of `kind` (a threat model).
    Source,
    /// Its `input` must not receive tainted data of vulnerability `kind`.
    Sink,
    /// Data flows from `input` to `output`.
    Summary,
    /// CodeQL needs no summary for it (a `neutralModel` of kind
    /// `summary`). Kept for listing only: CodeQL's built-in taint steps
    /// still run through such calls (`Integer.parseInt`), so codegraph
    /// keeps its default propagation for them.
    Neutral,
    /// Its `output` is clean for vulnerability `kind`.
    Barrier,
    /// Its result tests `input`: when the result is `accepting`, `input`
    /// is clean for vulnerability `kind`.
    Guard,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Source => "source",
            Role::Sink => "sink",
            Role::Summary => "summary",
            Role::Neutral => "neutral",
            Role::Barrier => "barrier",
            Role::Guard => "guard",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "source" => Role::Source,
            "sink" => Role::Sink,
            "summary" => Role::Summary,
            "neutral" => Role::Neutral,
            "barrier" => Role::Barrier,
            "guard" => Role::Guard,
            _ => return None,
        })
    }
}

/// A position on a call, as codegraph's taint represents it. CodeQL's
/// access paths map onto these ([`mad::access`]); content below a
/// position (an element, a field, a map value) is collapsed onto it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Pos {
    /// The call's result.
    Ret,
    /// The receiver (`this`, `self`, a C++ qualifier).
    Recv,
    /// The `n`-th positional argument (0-based, receiver excluded), or
    /// the keyword argument named `keyword` (Python `path=`).
    Arg { n: u8, keyword: Option<String> },
    /// Every argument from the `n`-th on.
    ArgsFrom(u8),
    /// The member read itself (`os.environ`, `sys.argv`): a source that is
    /// no call.
    Read,
}

impl Pos {
    pub fn arg(n: u8) -> Self {
        Pos::Arg { n, keyword: None }
    }

    /// Written form: `ret`, `recv`, `arg0`, `arg0=path`, `arg1+`, `read`.
    pub fn render(&self) -> String {
        match self {
            Pos::Ret => "ret".into(),
            Pos::Recv => "recv".into(),
            Pos::Arg {
                n,
                keyword: Some(keyword),
            } => format!("arg{n}={keyword}"),
            Pos::Arg { n, keyword: None } => format!("arg{n}"),
            Pos::ArgsFrom(n) => format!("arg{n}+"),
            Pos::Read => "read".into(),
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "ret" => return Some(Pos::Ret),
            "recv" => return Some(Pos::Recv),
            "read" => return Some(Pos::Read),
            _ => {}
        }
        let rest = text.strip_prefix("arg")?;
        if let Some(n) = rest.strip_suffix('+') {
            return n.parse().ok().map(Pos::ArgsFrom);
        }
        let (n, keyword) = match rest.split_once('=') {
            Some((n, keyword)) => (n, Some(keyword.to_string())),
            None => (rest, None),
        };
        Some(Pos::Arg {
            n: n.parse().ok()?,
            keyword,
        })
    }
}

/// One library model.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Model {
    pub role: Role,
    /// Java package, C++ namespace, Rust module path (`std::process`),
    /// Python/JS module (`urllib.parse`, `fs`, `global`); empty for C
    /// functions.
    pub namespace: String,
    /// The type's simple name (`Statement`, `Command`); empty for a free
    /// function or a module member.
    pub type_name: String,
    /// It also holds for the type's subtypes (overrides, implementations).
    pub subtypes: bool,
    /// Method or function name; a constructor is named like its type
    /// (Java, C++, Python classes) or `new` (Rust).
    pub name: String,
    /// Parameters, when the model names a signature.
    pub arity: Option<u8>,
    /// Sinks, summaries, guards: the position read.
    pub input: Option<Pos>,
    /// Sources, summaries, barriers: the position written.
    pub output: Option<Pos>,
    /// Source threat model (`remote`, `environment`…), sink or barrier
    /// vulnerability kind (`sql-injection`…), summary `taint`/`value`.
    pub kind: String,
    /// Guards: the result that makes the input clean.
    pub accepting: Option<bool>,
    /// CodeQL generated it (`*-generated` provenance), not a person.
    pub generated: bool,
    /// Content below a position (an element, a field) was collapsed onto
    /// it: the model is coarser than CodeQL's.
    pub approximate: bool,
}

impl Model {
    /// `java.sql.Statement.executeQuery`, `std::process::Command::new`.
    pub fn callable(&self, language: ModelLanguage) -> String {
        let sep = language.separator();
        let mut out = String::new();
        for part in [&self.namespace, &self.type_name, &self.name] {
            if part.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push_str(sep);
            }
            out.push_str(part);
        }
        out
    }
}

/// One language's models and type facts, indexed.
#[derive(Debug, Default)]
pub struct LanguageModels {
    pub models: Vec<Model>,
    by_name: HashMap<String, Vec<usize>>,
    pub facts: TypeFacts,
}

impl LanguageModels {
    pub fn new(models: Vec<Model>) -> Self {
        Self::with_facts(
            ModelLanguage::Java,
            Rows {
                models,
                facts: Vec::new(),
            },
        )
    }

    fn with_facts(language: ModelLanguage, rows: Rows) -> Self {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, model) in rows.models.iter().enumerate() {
            by_name.entry(model.name.clone()).or_default().push(index);
        }
        Self {
            models: rows.models,
            by_name,
            facts: TypeFacts::new(rows.facts, language.separator()),
        }
    }

    /// Every model of a callable named `name`.
    pub fn named(&self, name: &str) -> impl Iterator<Item = &Model> + use<'_> {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .map(|&index| &self.models[index])
    }

    pub fn has_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }
}

/// One language's rows as read, before indexing.
#[derive(Debug, Default, Clone)]
struct Rows {
    models: Vec<Model>,
    facts: Vec<Fact>,
}

/// What a row is about: a later layer's rows replace an earlier layer's
/// rows of the same key; the other columns (`subtypes`, `kind`, flags) are
/// what the row says about it.
type Key = (
    String,
    String,
    String,
    String,
    Option<u8>,
    Option<Pos>,
    Option<Pos>,
);

fn overlay<T>(earlier: &mut Vec<T>, later: Vec<T>, key: impl Fn(&T) -> Key) {
    let replaced: HashSet<Key> = later.iter().map(&key).collect();
    earlier.retain(|row| !replaced.contains(&key(row)));
    earlier.extend(later);
}

impl Rows {
    fn read(text: &str) -> Self {
        Rows {
            models: parse_models(text),
            facts: parse_facts(text),
        }
    }

    fn overlay(&mut self, later: Rows) {
        overlay(&mut self.models, later.models, |m| {
            (
                m.role.as_str().to_string(),
                m.namespace.clone(),
                m.type_name.clone(),
                m.name.clone(),
                m.arity,
                m.input.clone(),
                m.output.clone(),
            )
        });
        overlay(&mut self.facts, later.facts, |f| {
            (
                f.role.as_str().to_string(),
                f.namespace.clone(),
                f.type_name.clone(),
                f.name.clone(),
                f.arity,
                f.input.clone(),
                f.output.clone(),
            )
        });
    }
}

/// Every language's rows of one layer.
type Layer = HashMap<ModelLanguage, Rows>;

/// The files of a layer directory, `<language>[-<anything>].tsv` (`java.tsv`,
/// `php-laravel.tsv`), by name.
fn layer_files(dir: &Path) -> std::io::Result<Vec<(ModelLanguage, PathBuf)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "tsv") {
            continue;
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let language = stem.split('-').next().unwrap_or_default();
        match ModelLanguage::parse(language) {
            Some(language) => files.push((language, path)),
            None => eprintln!(
                "warning: {}: no models for language `{language}`",
                path.display()
            ),
        }
    }
    files.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(files)
}

fn read_layer(dir: &Path) -> std::io::Result<Layer> {
    let mut layer = Layer::new();
    for (language, path) in layer_files(dir)? {
        let rows = Rows::read(&std::fs::read_to_string(&path)?);
        layer.entry(language).or_default().overlay(rows);
    }
    Ok(layer)
}

/// A layer directory that may not exist; unreadable files are warned of.
fn optional_layer(dir: &Path) -> Layer {
    match read_layer(dir) {
        Ok(layer) => layer,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Layer::new(),
        Err(e) => {
            eprintln!("warning: models in {}: {e}", dir.display());
            Layer::new()
        }
    }
}

/// Every language's models.
#[derive(Debug, Default)]
pub struct ModelDb {
    languages: HashMap<ModelLanguage, LanguageModels>,
    /// Where they were read from (`vendored`, directories).
    pub origin: String,
}

/// The vendored data, one file per language: CodeQL's (`models
/// import-codeql`) and the Laravel facts (`models import-laravel`).
const VENDORED: &[(ModelLanguage, &str)] = &[
    (ModelLanguage::Java, include_str!("data/java.tsv")),
    (ModelLanguage::Cpp, include_str!("data/cpp.tsv")),
    (ModelLanguage::Python, include_str!("data/python.tsv")),
    (
        ModelLanguage::JavaScript,
        include_str!("data/javascript.tsv"),
    ),
    (ModelLanguage::Rust, include_str!("data/rust.tsv")),
    (ModelLanguage::Php, include_str!("data/php-laravel.tsv")),
];

/// Attribution of the vendored data: CodeQL's license and source commit.
pub const NOTICE: &str = include_str!("data/NOTICE");

fn vendored_layer() -> Layer {
    VENDORED
        .iter()
        .map(|(language, text)| (*language, Rows::read(text)))
        .collect()
}

impl ModelDb {
    fn from_layers(origin: String, layers: impl IntoIterator<Item = Layer>) -> Self {
        let mut merged = Layer::new();
        for layer in layers {
            for (language, rows) in layer {
                merged.entry(language).or_default().overlay(rows);
            }
        }
        ModelDb {
            languages: merged
                .into_iter()
                .map(|(language, rows)| (language, LanguageModels::with_facts(language, rows)))
                .collect(),
            origin,
        }
    }

    /// The vendored models.
    pub fn vendored() -> Self {
        Self::from_layers("vendored".into(), [vendored_layer()])
    }

    /// The models in `dir`'s `<language>[-<anything>].tsv` files; a
    /// language without a file has none.
    pub fn from_dir(dir: &Path) -> std::io::Result<Self> {
        Ok(Self::from_layers(
            dir.display().to_string(),
            [read_layer(dir)?],
        ))
    }

    /// From explicit models (tests).
    pub fn from_models(models: impl IntoIterator<Item = (ModelLanguage, Vec<Model>)>) -> Self {
        let mut db = ModelDb {
            origin: "explicit".into(),
            ..Default::default()
        };
        for (language, list) in models {
            db.languages.insert(language, LanguageModels::new(list));
        }
        db
    }

    pub fn language(&self, language: ModelLanguage) -> Option<&LanguageModels> {
        self.languages.get(&language)
    }

    /// How many models and facts each language has.
    pub fn counts(&self) -> Vec<(ModelLanguage, usize)> {
        let mut out: Vec<(ModelLanguage, usize)> = self
            .languages
            .iter()
            .map(|(language, models)| (*language, models.models.len() + models.facts.facts.len()))
            .collect();
        out.sort();
        out
    }
}

/// Whether models are on (`CODEGRAPH_MODELS=0` turns them off).
pub fn enabled() -> bool {
    std::env::var("CODEGRAPH_MODELS").map_or(true, |v| v != "0")
}

/// Whether summaries apply (`CODEGRAPH_MODEL_SUMMARIES=0` keeps only the
/// sources, sinks and sanitizers).
pub fn summaries_enabled() -> bool {
    enabled() && std::env::var("CODEGRAPH_MODEL_SUMMARIES").map_or(true, |v| v != "0")
}

/// The first layer: `CODEGRAPH_MODELS_DIR` when set (an unreadable
/// directory falls back to the vendored data, with a warning), else the
/// vendored data.
fn base_layer() -> &'static (String, Layer) {
    static BASE: OnceLock<(String, Layer)> = OnceLock::new();
    BASE.get_or_init(|| {
        if let Some(dir) = std::env::var_os("CODEGRAPH_MODELS_DIR") {
            let dir = Path::new(&dir);
            match read_layer(dir) {
                Ok(layer) => return (dir.display().to_string(), layer),
                Err(e) => eprintln!(
                    "warning: CODEGRAPH_MODELS_DIR {}: {e}; using the vendored models",
                    dir.display()
                ),
            }
        }
        ("vendored".into(), vendored_layer())
    })
}

/// The user's layer: `<codegraph home>/models/*.tsv`.
fn user_dir() -> PathBuf {
    crate::directory::codegraph_home().join("models")
}

/// A project's layer: `<project>/.codegraph/models/*.tsv`.
fn project_dir(root: &Path) -> PathBuf {
    crate::directory::get_codegraph_dir(root).join("models")
}

fn layered(dirs: &[PathBuf]) -> ModelDb {
    let (base_origin, base) = base_layer();
    let mut origin = base_origin.clone();
    let mut layers = vec![base.clone()];
    for dir in dirs {
        let layer = optional_layer(dir);
        if !layer.is_empty() {
            origin.push_str(&format!(" + {}", dir.display()));
            layers.push(layer);
        }
    }
    ModelDb::from_layers(origin, layers)
}

/// The process's models: the first layer, then the user's; `None` when
/// models are off.
pub fn global() -> Option<&'static ModelDb> {
    static DB: OnceLock<ModelDb> = OnceLock::new();
    enabled().then(|| DB.get_or_init(|| layered(&[user_dir()])))
}

/// What a layer's files are now, to tell when they changed.
type Fingerprint = Vec<(PathBuf, Option<SystemTime>, u64)>;

fn fingerprint(dirs: &[PathBuf]) -> Fingerprint {
    let mut out = Fingerprint::new();
    for dir in dirs {
        for (_, path) in layer_files(dir).unwrap_or_default() {
            let meta = std::fs::metadata(&path).ok();
            out.push((
                path,
                meta.as_ref().and_then(|m| m.modified().ok()),
                meta.map_or(0, |m| m.len()),
            ));
        }
    }
    out
}

/// The models of the project at `root`: the first layer, the user's, the
/// project's; a later layer's rows replace the earlier rows of the same
/// key. Read again when a layer file changes; `None` when models are off.
pub fn for_project(root: &Path) -> Option<Arc<ModelDb>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Fingerprint, Arc<ModelDb>)>>> = OnceLock::new();
    if !enabled() {
        return None;
    }
    let dirs = [user_dir(), project_dir(root)];
    let now = fingerprint(&dirs);
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match cache.get(root) {
        Some((seen, db)) if *seen == now => return Some(Arc::clone(db)),
        _ => {}
    }
    let db = Arc::new(layered(&dirs));
    cache.insert(root.to_path_buf(), (now, Arc::clone(&db)));
    Some(db)
}
