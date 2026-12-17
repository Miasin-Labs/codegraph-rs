//! `codegraph llvm sync`: every translation unit of the project's compile database compiled to
//! LLVM IR by clang with its own flags, several at a time, and every function the project
//! defines stored with its graph and the calls it makes.
//!
//! A unit is compiled again only when its fingerprint moved: the clang version, its compiler,
//! directory and shaped flags, its own content and the files its last compile read (project
//! files by content, others by size and modification time). A unit that does not compile keeps
//! its earlier rows and records its first error; the sync goes on. A function defined in many
//! units (an inline function or a template of a project header) is built once per sync, by the
//! first unit that reaches it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::compile::{self, CompileCommand};
use super::configure::{self, CONFIGURE_BUDGET, Configure};
use super::ir::{Module, demangle_symbols};
use super::store::{self, Compiled, NewBody, NewCall, Store, UnitState};
use super::{LlvmError, llvm_dir, within};
pub use crate::layer::SyncStatus;
use crate::layer::{StoreLock, hash_file};

/// Default budget of a whole sync.
const DEFAULT_BUDGET: Duration = Duration::from_secs(1800);

/// Why a project with C or C++ files has nothing to compile.
const NO_DATABASE: &str = "no compile_commands.json; generate one with your build \
     (cmake -DCMAKE_EXPORT_COMPILE_COMMANDS=ON, bear, compiledb)";

/// The hash recorded for a file written while the compile that read it ran: it matches no
/// content, so the rows of that file never count as current.
const CHANGED_MEANWHILE: &str = "changed while compiling";

/// Knobs of a sync.
#[derive(Debug, Clone)]
pub struct LlvmOptions {
    /// Budget of the whole sync (`CODEGRAPH_LLVM_BUDGET_MS`); each clang also stops at
    /// `CLANG_BUDGET`.
    pub budget: Duration,
    /// Units compiled at once (`CODEGRAPH_LLVM_JOBS`, else the available parallelism).
    pub jobs: usize,
    /// Compile every unit (and configure a generated build again) even when nothing changed.
    pub force: bool,
}

impl LlvmOptions {
    pub fn from_env() -> LlvmOptions {
        let number = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        let parallelism = std::thread::available_parallelism().map_or(1, usize::from);
        LlvmOptions {
            budget: number("CODEGRAPH_LLVM_BUDGET_MS")
                .map_or(DEFAULT_BUDGET, Duration::from_millis),
            jobs: number("CODEGRAPH_LLVM_JOBS")
                .map_or(parallelism, |jobs| jobs as usize)
                .max(1),
            force: false,
        }
    }
}

/// A unit that did not compile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailedUnit {
    pub path: String,
    /// clang's first error line.
    pub error: String,
}

/// What a sync did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlvmOutcome {
    pub status: SyncStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clang: Option<String>,
    /// The compile databases read, in the order they count.
    pub databases: Vec<PathBuf>,
    /// Translation units: the project's indexed C/C++ files the databases compile.
    pub units: usize,
    /// Units this sync compiled (their inputs changed), project-relative.
    pub compiled: Vec<String>,
    /// Units that do not compile with their inputs as they are (this sync or an earlier one):
    /// their rows are those of their last compile.
    pub failed: Vec<FailedUnit>,
    pub bodies_written: usize,
    pub bodies_total: usize,
    pub calls_total: usize,
    pub duration_ms: u64,
}

impl LlvmOutcome {
    fn new(status: SyncStatus) -> LlvmOutcome {
        LlvmOutcome {
            status,
            clang: None,
            databases: Vec::new(),
            units: 0,
            compiled: Vec::new(),
            failed: Vec::new(),
            bodies_written: 0,
            bodies_total: 0,
            calls_total: 0,
            duration_ms: 0,
        }
    }
}

pub(crate) fn lock_path(project_root: &Path) -> PathBuf {
    llvm_dir(project_root).join("sync.lock")
}

/// Compile every changed unit and store what it defines. `files` are the project's C and C++
/// files as the index lists them (project-relative).
pub fn sync(project_root: &Path, files: &[String], options: &LlvmOptions) -> LlvmOutcome {
    let started = Instant::now();
    let mut outcome = match run(project_root, files, options, started) {
        Ok(outcome) => outcome,
        Err(status) => LlvmOutcome::new(status),
    };
    outcome.duration_ms = started.elapsed().as_millis() as u64;
    outcome
}

/// One translation unit: a project file and how the build compiles it.
struct Unit {
    /// Project-relative.
    path: String,
    /// Absolute, symlinks resolved (the database's key).
    file: PathBuf,
    command: CompileCommand,
}

fn run(
    project_root: &Path,
    files: &[String],
    options: &LlvmOptions,
    started: Instant,
) -> Result<LlvmOutcome, SyncStatus> {
    let failed = |error: crate::error::CodeGraphError| SyncStatus::Failed(error.to_string());
    let has_store = store::db_path(project_root).is_file();
    // What is decided before the lock writes nothing: a project with nothing to compile gets
    // no `.codegraph/llvm/`.
    if files.is_empty() && !has_store {
        return Err(SyncStatus::NothingToCompile(
            "the project has no C or C++ files".to_string(),
        ));
    }
    let mut databases = compile::project_databases(project_root);
    let configurable = configure::configurable(project_root);
    if databases.is_empty() && !configurable && !has_store {
        return Err(SyncStatus::NothingToCompile(NO_DATABASE.to_string()));
    }
    let Ok(Some(_lock)) = StoreLock::try_acquire(&lock_path(project_root)) else {
        return Err(SyncStatus::Busy);
    };
    let deadline = started + options.budget;
    let reconfigure = options.force && configure::generated_database(project_root).is_some();
    if configurable && !files.is_empty() && (databases.is_empty() || reconfigure) {
        let budget = within(CONFIGURE_BUDGET, Some(deadline));
        match configure::configure(project_root, budget, options.force) {
            Configure::Configured(_) => databases = compile::project_databases(project_root),
            Configure::Failed(why) => return Err(SyncStatus::Failed(why)),
            Configure::NoBuildSystem => {}
        }
    }
    let root = project_root
        .canonicalize()
        .map_err(|error| SyncStatus::Failed(format!("{}: {error}", project_root.display())))?;
    let units = units_of(&root, files, &databases);
    if units.is_empty() {
        if has_store {
            Store::open(project_root)
                .and_then(|mut store| store.retain_units(|_| false))
                .map_err(failed)?;
        }
        let why = if databases.is_empty() {
            NO_DATABASE.to_string()
        } else {
            format!(
                "none of the project's {} C/C++ files is in {}",
                files.len(),
                databases
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        return Err(SyncStatus::NothingToCompile(why));
    }
    let clang =
        compile::clang_version().map_err(|error| SyncStatus::NoToolchain(error.to_string()))?;
    let mut store = Store::open(project_root).map_err(failed)?;
    let previous = store.units().map_err(failed)?;
    let mut outcome = LlvmOutcome::new(SyncStatus::Ran);
    outcome.clang = Some(clang.clone());
    outcome.databases = databases;
    outcome.units = units.len();

    let context = Context {
        root: &root,
        clang: &clang,
        previous: &previous,
        deadline,
        force: options.force,
        signatures: Mutex::default(),
        claimed: Mutex::default(),
    };
    let timed_out = AtomicBool::new(false);
    let mut write_error = None;
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let (sender, results) = mpsc::channel::<Done>();
        for _ in 0..options.jobs.min(units.len()) {
            let sender = sender.clone();
            let (next, units, context, timed_out) = (&next, &units, &context, &timed_out);
            scope.spawn(move || {
                while let Some(unit) = units.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if Instant::now() >= deadline {
                        timed_out.store(true, Ordering::Relaxed);
                        break;
                    }
                    if sender.send(context.process(unit)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        // The store is written on this thread only, a unit per transaction.
        for done in results {
            let written = match done {
                Done::Cached => Ok(()),
                Done::TimedOut => {
                    timed_out.store(true, Ordering::Relaxed);
                    Ok(())
                }
                Done::Compiled(unit) => {
                    outcome.compiled.push(unit.path.clone());
                    outcome.bodies_written += unit.bodies.len();
                    store.record_compiled(&unit)
                }
                Done::Failed {
                    path,
                    fingerprint,
                    error,
                } => {
                    let written = store.record_failed(&path, &fingerprint, &error);
                    outcome.compiled.push(path);
                    written
                }
            };
            if let Err(error) = written {
                write_error.get_or_insert(error);
            }
        }
    });
    if let Some(error) = write_error {
        return Err(failed(error));
    }
    let listed: HashSet<&str> = units.iter().map(|unit| unit.path.as_str()).collect();
    let forgotten = store
        .retain_units(|path| listed.contains(path))
        .map_err(failed)?;
    store.set_meta("clang", &clang).map_err(failed)?;
    store
        .set_meta("synced_at", &crate::utils::now_ms().to_string())
        .map_err(failed)?;
    outcome.compiled.sort();
    outcome.failed = store
        .failed_units()
        .map_err(failed)?
        .into_iter()
        .map(|(path, error)| FailedUnit { path, error })
        .collect();
    outcome.bodies_total = store.body_count().map_err(failed)?;
    outcome.calls_total = store.call_count().map_err(failed)?;
    outcome.status = if timed_out.load(Ordering::Relaxed) {
        SyncStatus::TimedOut
    } else if outcome.compiled.is_empty() && forgotten == 0 {
        SyncStatus::Cached
    } else {
        SyncStatus::Ran
    };
    Ok(outcome)
}

/// The units of the project: its C/C++ files (as the index lists them) that a database
/// compiles, in path order.
fn units_of(root: &Path, files: &[String], databases: &[PathBuf]) -> Vec<Unit> {
    let commands = compile::commands_of(databases);
    let mut units: Vec<Unit> = files
        .iter()
        .filter_map(|path| {
            let file = root.join(path).canonicalize().ok()?;
            let command = commands.get(&file)?.clone();
            Some(Unit {
                path: path.clone(),
                file,
                command,
            })
        })
        .collect();
    units.sort_by(|a, b| a.path.cmp(&b.path));
    units
}

/// What a worker did with one unit.
enum Done {
    /// Its fingerprint matched: nothing to do.
    Cached,
    /// The sync's budget stopped it: nothing recorded.
    TimedOut,
    Compiled(Compiled),
    Failed {
        path: String,
        fingerprint: String,
        error: String,
    },
}

/// What the workers share.
struct Context<'a> {
    /// The project root, symlinks resolved.
    root: &'a Path,
    clang: &'a str,
    previous: &'a HashMap<String, UnitState>,
    deadline: Instant,
    force: bool,
    /// Each file's signature: a project file's content hash, another file's size and
    /// modification time.
    signatures: Mutex<HashMap<PathBuf, String>>,
    /// The bodies some unit of this sync builds already, by key.
    claimed: Mutex<HashSet<String>>,
}

/// A project function a module defines, before its graph is built.
struct Candidate<'a> {
    define: super::ir::Define<'a>,
    key: String,
    /// Project-relative file and first line of its definition.
    path: String,
    line: u32,
}

impl Context<'_> {
    fn process(&self, unit: &Unit) -> Done {
        let before = self.previous.get(&unit.path);
        let args = compile::shaped_args(&unit.file, &unit.command);
        let fingerprint =
            self.fingerprint(unit, &args, before.map_or(&[][..], |state| &state.deps));
        if !self.force && before.is_some_and(|state| state.fingerprint == fingerprint) {
            return Done::Cached;
        }
        let failure = |error: LlvmError| {
            if Instant::now() >= self.deadline {
                Done::TimedOut
            } else {
                Done::Failed {
                    path: unit.path.clone(),
                    fingerprint: fingerprint.clone(),
                    error: error.to_string(),
                }
            }
        };
        let depfile = match tempfile::NamedTempFile::new() {
            Ok(file) => file,
            Err(error) => return failure(LlvmError::Tool(format!("temporary file: {error}"))),
        };
        let compiled_at = SystemTime::now();
        let ir = match compile::emit_ir(
            &unit.file,
            &unit.command,
            Some(self.deadline),
            Some(depfile.path()),
        ) {
            Ok(ir) => ir,
            Err(error) => return failure(error),
        };
        let mut deps = compile::read_depfile(
            &std::fs::read_to_string(depfile.path()).unwrap_or_default(),
            &unit.command.directory,
        );
        deps.sort();
        deps.dedup();
        match self.ingest(unit, &ir, compiled_at) {
            Ok((defined, bodies, hashes)) => Done::Compiled(Compiled {
                path: unit.path.clone(),
                fingerprint: self.fingerprint(unit, &args, &deps),
                deps: store::encode_deps(&deps),
                defined,
                bodies,
                hashes,
            }),
            Err(error) => failure(error),
        }
    }

    /// Everything a unit's inputs are, hashed.
    fn fingerprint(&self, unit: &Unit, args: &[String], deps: &[PathBuf]) -> String {
        let mut text = format!(
            "{}\n{}\n{}\n{}\n{}\0{}\n",
            self.clang,
            unit.command.argv[0],
            unit.command.directory.display(),
            args.join("\0"),
            unit.path,
            self.signature(&unit.file),
        );
        for dep in deps {
            text.push_str(&format!("{}\0{}\n", dep.display(), self.signature(dep)));
        }
        crate::utils::sha256_hex(text.as_bytes())
    }

    /// A project file's content hash (as the index computes it); another file's size and
    /// modification time (a system header changes with its package); `missing` when it is
    /// gone. Read once per sync.
    fn signature(&self, path: &Path) -> String {
        if let Some(known) = self.lock_signatures().get(path) {
            return known.clone();
        }
        let signature = if path.starts_with(self.root) {
            hash_file(path)
        } else {
            std::fs::metadata(path).ok().map(|meta| {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |since| since.as_nanos());
                format!("{}:{modified}", meta.len())
            })
        }
        .unwrap_or_else(|| "missing".to_string());
        self.lock_signatures()
            .insert(path.to_path_buf(), signature.clone());
        signature
    }

    fn lock_signatures(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, String>> {
        self.signatures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The hash a project file's rows are recorded with: its content hash, unless it was
    /// written after the compile that read it started.
    fn compiled_hash(&self, path: &Path, compiled_at: SystemTime) -> String {
        let written_since = std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified >= compiled_at);
        if written_since {
            CHANGED_MEANWHILE.to_string()
        } else {
            self.signature(path)
        }
    }

    /// `file` relative to the project, when it is a project file (not one of `.codegraph/`).
    fn relative(&self, file: &Path) -> Option<String> {
        let relative = file.strip_prefix(self.root).ok()?;
        let first = relative.components().next()?.as_os_str().to_string_lossy();
        if crate::directory::is_codegraph_data_dir(&first) {
            return None;
        }
        Some(relative.to_string_lossy().replace('\\', "/"))
    }

    /// The project functions of a unit's IR: the keys of all it defines, the bodies it is the
    /// first of this sync to reach (graph and calls), and the hashes of their files.
    #[allow(clippy::type_complexity)]
    fn ingest(
        &self,
        unit: &Unit,
        ir: &str,
        compiled_at: SystemTime,
    ) -> Result<(Vec<String>, Vec<NewBody>, BTreeMap<String, String>), LlvmError> {
        let module = Module::read(ir);
        let mut origins = HashMap::new();
        let mut candidates: Vec<Candidate<'_>> = Vec::new();
        // Internal symbols: the project's by key, others' (a static function of a system
        // header) land on no body.
        let mut local: HashMap<&str, Option<String>> = HashMap::new();
        for define in &module.defines {
            let origin = module
                .origin(define, &mut origins)
                .and_then(|(file, line)| Some((self.relative(&file)?, line)));
            let Some((path, line)) = origin else {
                if define.internal {
                    local.insert(define.symbol, None);
                }
                continue;
            };
            let key = if define.internal {
                format!("{} {path}:{line}", define.symbol)
            } else {
                define.symbol.to_string()
            };
            if define.internal {
                local.insert(define.symbol, Some(key.clone()));
            }
            candidates.push(Candidate {
                define: *define,
                key,
                path,
                line,
            });
        }
        let mine: Vec<&Candidate<'_>> = {
            let mut claimed = self
                .claimed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            candidates
                .iter()
                .filter(|candidate| claimed.insert(candidate.key.clone()))
                .collect()
        };
        let mut symbols: Vec<&str> = Vec::new();
        for candidate in &mine {
            symbols.push(candidate.define.symbol);
            symbols.extend(module.callees(&candidate.define));
        }
        let readable = demangle_symbols(symbols.into_iter())?;
        let shown = |symbol: &str| {
            readable
                .get(symbol)
                .cloned()
                .unwrap_or_else(|| symbol.to_string())
        };
        let mut hashes = BTreeMap::new();
        hashes.insert(
            unit.path.clone(),
            self.compiled_hash(&unit.file, compiled_at),
        );
        let mut bodies = Vec::with_capacity(mine.len());
        for candidate in mine {
            let define = &candidate.define;
            let graph = module.graph(define, &readable, Path::new(&candidate.path));
            let json = serde_json::to_vec(&graph)
                .map_err(|error| LlvmError::Tool(format!("graph JSON: {error}")))?;
            let calls = module
                .calls(define, &graph, candidate.line)
                .into_iter()
                .map(|call| NewCall {
                    line: call.line,
                    col: call.col,
                    callee_key: call
                        .callee
                        .as_deref()
                        .and_then(|symbol| match local.get(symbol) {
                            Some(key) => key.clone(),
                            None => Some(symbol.to_string()),
                        }),
                    callee_name: call.callee.as_deref().map(shown),
                    callee: call.callee,
                })
                .collect();
            if !hashes.contains_key(&candidate.path) {
                let hash = self.compiled_hash(&self.root.join(&candidate.path), compiled_at);
                hashes.insert(candidate.path.clone(), hash);
            }
            bodies.push(NewBody {
                key: candidate.key.clone(),
                symbol: define.symbol.to_string(),
                name: shown(define.symbol),
                path: candidate.path.clone(),
                line: candidate.line,
                end_line: module
                    .last_line(define)
                    .unwrap_or(candidate.line)
                    .max(candidate.line),
                graph: crate::layer::deflate(&json),
                calls,
            });
        }
        let mut defined: Vec<String> = candidates
            .into_iter()
            .map(|candidate| candidate.key)
            .collect();
        defined.sort();
        defined.dedup();
        Ok((defined, bodies, hashes))
    }
}
