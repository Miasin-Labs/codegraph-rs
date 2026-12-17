//! Read-only SQL over a project's index: one query surface for agents.
//!
//! A statement runs on its own read-only connection to `.codegraph/codegraph.db`
//! ([`crate::db::ro`]: it creates no file), with the MIR store attached as
//! `mir` and the LLVM store as `llvm` when the project has them. Temporary views name what agents ask for
//! most ([`VIEWS`]); SQL functions read what the tables only point at
//! (`file_text`, `file_lines`, `flow`, `mir_graph`). A statement must be one read-only
//! statement; it stops at a row budget (`truncated`) or at its deadline
//! (`timedOut`, with the rows read so far), and no further database can be
//! attached. It waits for another process's write to the index (an index or
//! a sync holding `.codegraph/codegraph.lock`) so it never reads a half
//! written index, and fails as busy when that write outlasts its deadline.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Error as SqlError, InterruptHandle};
use serde_json::Value;

use crate::flow::{EXIT, FlowGraph, FlowOptions, Level, Selector, flow};
use crate::mir::MirOptions;

mod callgraph;
mod co_change;
mod dependency_api;
mod flow_views;
mod recursion;

/// The views every connection gets, over the tables of the index and the MIR
/// store. `calls` names both ends of each call edge; `mir_bodies` and
/// `mir_calls` say whether the file on disk is unchanged since rustc
/// compiled it (read from disk, so an index read without a sync still says). `stale_files` lists
/// the indexed files whose content on disk is no longer the one the index stored
/// (`changed`), or that cannot be read (`missing`).
const VIEWS: &str = "
CREATE TEMP VIEW stale_files AS
SELECT f.path,
       CASE WHEN disk_hash(f.path) IS NULL THEN 'missing' ELSE 'changed' END AS reason
FROM main.files f
WHERE disk_hash(f.path) IS NOT f.content_hash;
CREATE TEMP VIEW calls AS
SELECT e.source AS caller_id, s.name AS caller, s.file_path AS caller_file,
       e.target AS callee_id, t.name AS callee, t.qualified_name AS callee_qualified,
       t.kind AS callee_kind, t.file_path AS callee_file, t.start_line AS callee_line,
       e.line, e.col,
       json_extract(e.metadata, '$.confidence') AS confidence,
       json_extract(e.metadata, '$.resolvedBy') AS resolved_by,
       json_extract(e.metadata, '$.synthesizedBy') AS synthesized_by
FROM main.edges e
JOIN main.nodes s ON s.id = e.source
JOIN main.nodes t ON t.id = e.target
WHERE e.kind = 'calls';
";

const MIR_VIEWS: &str = "
CREATE TEMP VIEW mir_bodies AS
SELECT b.rowid AS id, b.path, b.name, b.kind, b.is_async, b.parent,
       b.def_line, b.def_col, b.body_line, b.body_col, b.body_end_line, b.body_end_col,
       (f.hash IS disk_hash(b.path)) AS current,
       mir_graph(b.graph) AS graph
FROM mir.bodies b
JOIN mir.files f ON f.path = b.path;
CREATE TEMP VIEW mir_calls AS
SELECT c.path, c.caller, c.caller_line, c.line, c.target, c.target_path, c.target_line,
       c.dispatch, (f.hash IS disk_hash(c.path)) AS current
FROM mir.calls c
JOIN mir.files f ON f.path = c.path;
";

/// The views over the LLVM store (C/C++): every function a translation unit
/// defines in the project, the calls it makes (`target_*` is the project
/// function a call lands on, NULL for one outside the project; `dispatch` is
/// `indirect` for a call through a pointer or a virtual slot), and every unit
/// with its first error. `current` as in the MIR views.
const LLVM_VIEWS: &str = "
CREATE TEMP VIEW llvm_bodies AS
SELECT b.rowid AS id, b.path, b.name, b.symbol AS mangled, b.line AS def_line, b.end_line,
       b.unit, (f.hash IS disk_hash(b.path)) AS current,
       mir_graph(b.graph) AS graph
FROM llvm.bodies b
JOIN llvm.files f ON f.path = b.path;
CREATE TEMP VIEW llvm_calls AS
SELECT b.path, b.name AS caller, b.symbol AS caller_mangled, b.line AS caller_line,
       c.line, c.col, c.callee_name AS target, c.callee AS target_mangled,
       t.path AS target_path, t.line AS target_line,
       CASE WHEN c.callee IS NULL THEN 'indirect' END AS dispatch,
       (f.hash IS disk_hash(b.path)) AS current
FROM llvm.calls c
JOIN llvm.bodies b ON b.key = c.caller
JOIN llvm.files f ON f.path = b.path
LEFT JOIN llvm.bodies t ON t.key = c.callee_key;
CREATE TEMP VIEW llvm_units AS
SELECT u.path, u.ok, u.error, u.compiled_at,
       (f.hash IS disk_hash(u.path)) AS current
FROM llvm.units u
LEFT JOIN llvm.files f ON f.path = u.path;
";

/// The view over the SCIP store: every reference a semantic indexer (rust-analyzer,
/// scip-typescript, …) recorded to a function or method, with where that symbol is defined in the
/// project (`target_*` NULL for one outside it). `current` as in the MIR views.
const SCIP_VIEWS: &str = "
CREATE TEMP VIEW scip_refs AS
SELECT r.path, r.line, r.symbol, d.path AS target_path, d.line AS target_line,
       f.language, (f.hash IS disk_hash(r.path)) AS current
FROM scip.refs r
JOIN scip.files f ON f.path = r.path
LEFT JOIN scip.defs d ON d.symbol = r.symbol;
";

/// Limits of one statement.
#[derive(Debug, Clone)]
pub struct SqlOptions {
    /// At most this many rows.
    pub max_rows: usize,
    /// The statement is interrupted after this long (a duration past what an
    /// `Instant` can hold means no deadline).
    pub timeout: Duration,
    /// `flow()` may compile: recompile a changed Rust file, run clang for
    /// C/C++. The CLI sets it; the Python binding never builds.
    pub compile: bool,
    /// Set by the caller to stop the statement early (a cancelled call).
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for SqlOptions {
    fn default() -> Self {
        SqlOptions {
            max_rows: 500,
            timeout: Duration::from_secs(10),
            compile: false,
            cancel: None,
        }
    }
}

/// What a statement returned.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// More rows were left unread (row budget).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// The deadline (or a cancel) stopped the statement: `rows` are what it
    /// had produced.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
}

impl SqlRows {
    /// Tab-separated rows under a header line, then a line saying why rows
    /// stopped, if they did.
    pub fn text(&self) -> String {
        let cell = |value: &Value| match value {
            Value::Null => "NULL".to_string(),
            Value::String(text) => text.replace('\t', " ").replace('\n', "\\n"),
            other => other.to_string(),
        };
        let mut lines = vec![self.columns.join("\t")];
        if self.columns.len() == 1 {
            // One column (a file's text, a graph): each value as it is.
            lines.extend(self.rows.iter().map(|row| match &row[0] {
                Value::String(text) => text.clone(),
                other => cell(other),
            }));
        } else {
            lines.extend(
                self.rows
                    .iter()
                    .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("\t")),
            );
        }
        if self.timed_out {
            lines.push(format!(
                "(stopped at the deadline after {} rows)",
                self.rows.len()
            ));
        } else if self.truncated {
            lines.push(format!(
                "(first {} rows; more were left unread)",
                self.rows.len()
            ));
        }
        lines.join("\n")
    }
}

/// Why a statement did not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlFailure {
    /// The project has no index.
    NoIndex(PathBuf),
    /// Not exactly one statement, or one that would write.
    NotOneQuery(String),
    /// SQLite's own message (syntax, unknown table or column, a function's error).
    Sql(String),
    /// Another process was still writing the index at the deadline.
    Busy(String),
}

impl std::fmt::Display for SqlFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SqlFailure::NoIndex(root) => write!(
                f,
                "no codegraph index in {} (`codegraph init` builds one)",
                root.display()
            ),
            SqlFailure::NotOneQuery(why) | SqlFailure::Sql(why) | SqlFailure::Busy(why) => {
                write!(f, "{why}")
            }
        }
    }
}

impl std::error::Error for SqlFailure {}

/// What a statement that would write is told.
const READ_ONLY: &str =
    "the index is read-only: SELECT, WITH ... SELECT, VALUES, EXPLAIN or a read-only PRAGMA";

/// Run `sql` on the index of `project_root`.
pub fn query(project_root: &Path, sql: &str, options: &SqlOptions) -> Result<SqlRows, SqlFailure> {
    let deadline = Instant::now().checked_add(options.timeout);
    wait_for_writer(project_root, deadline, options.cancel.as_deref())?;
    let in_function = Arc::new(AtomicBool::new(false));
    let conn = open(project_root, options.compile, deadline, &in_function)?;
    let stmt_error = |error: SqlError| match error {
        SqlError::MultipleStatement => {
            SqlFailure::NotOneQuery("one statement per query (no `;` between statements)".into())
        }
        other => match failure(&other) {
            SqlFailure::Sql(text) => SqlFailure::Sql(explain_missing_layer(project_root, text)),
            failure => failure,
        },
    };
    let mut stmt = conn.prepare(sql).map_err(stmt_error)?;
    if !stmt.readonly() {
        return Err(SqlFailure::NotOneQuery(READ_ONLY.into()));
    }
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let mut answer = SqlRows {
        columns,
        ..SqlRows::default()
    };

    let interrupt = conn.get_interrupt_handle();
    let stopped = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel::<()>();
        let cancel = options.cancel.as_deref();
        let stopped = &stopped;
        let in_function = &*in_function;
        scope.spawn(move || {
            watch(
                &finished,
                deadline,
                cancel,
                stopped,
                in_function,
                &interrupt,
            )
        });
        let result = read_rows(&mut stmt, options, &mut answer);
        drop(done);
        result
    });
    match result {
        Ok(()) => Ok(answer),
        Err(_) if stopped.load(Ordering::Relaxed) => {
            answer.timed_out = true;
            Ok(answer)
        }
        Err(error) => Err(failure(&error)),
    }
}

/// A statement's error as a failure. SQLite counts ATTACH read-only (it
/// changes the connection, not a file), so the attached-database limit
/// refuses it when it runs: it is a write as far as the index goes.
fn failure(error: &SqlError) -> SqlFailure {
    let text = message(error);
    if text.starts_with("too many attached databases") {
        SqlFailure::NotOneQuery(READ_ONLY.into())
    } else {
        SqlFailure::Sql(text)
    }
}

/// A compiler layer's views exist only once its store does: say why one is
/// missing (its first sync is still running, or nothing built it) instead of
/// SQLite's bare "no such table".
fn explain_missing_layer(project_root: &Path, text: String) -> String {
    let Some(table) = text.strip_prefix("no such table: ") else {
        return text;
    };
    let table = table.trim();
    let (layer, lock, builds) = if table.starts_with("mir_") || table.starts_with("mir.") {
        (
            "MIR",
            crate::mir::sync::lock_path(project_root),
            "Rust files in a cargo package",
        )
    } else if table.starts_with("llvm_") || table.starts_with("llvm.") {
        (
            "LLVM",
            crate::llvm::sync::lock_path(project_root),
            "C/C++ files in a compile database or a CMake/Meson project",
        )
    } else if table.starts_with("scip_") || table.starts_with("scip.") {
        (
            "SCIP",
            crate::scip::sync::lock_path(project_root),
            "an installed indexer: rust-analyzer, scip-typescript, scip-python or scip-go",
        )
    } else {
        return text;
    };
    let why = if crate::layer::StoreLock::is_held(&lock) {
        format!(
            "the {layer} layer's first sync is running; its views appear once it has stored the project"
        )
    } else {
        format!("the {layer} layer has stored nothing for this project (it needs {builds})")
    };
    format!("{text}: {why}")
}

/// Interrupt the statement at `deadline` or when `cancel` is set, unless
/// `finished` says it ended first. A `flow()` call bounds its own compile by
/// the deadline, so the deadline waits for it to return (`in_function`):
/// a statement whose last row a slow `flow()` produced then ends whole
/// instead of being reported stopped.
fn watch(
    finished: &mpsc::Receiver<()>,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
    stopped: &AtomicBool,
    in_function: &AtomicBool,
    interrupt: &InterruptHandle,
) {
    while finished.recv_timeout(Duration::from_millis(25)) == Err(mpsc::RecvTimeoutError::Timeout) {
        let cancelled = cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
        let expired = deadline.is_some_and(|deadline| Instant::now() >= deadline)
            && !in_function.load(Ordering::Relaxed);
        if cancelled || expired {
            stopped.store(true, Ordering::Relaxed);
            interrupt.interrupt();
            return;
        }
    }
}

fn read_rows(
    stmt: &mut rusqlite::Statement<'_>,
    options: &SqlOptions,
    answer: &mut SqlRows,
) -> rusqlite::Result<()> {
    let width = answer.columns.len();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if answer.rows.len() == options.max_rows {
            answer.truncated = true;
            break;
        }
        let mut values = Vec::with_capacity(width);
        for index in 0..width {
            values.push(json_value(row.get_ref(index)?));
        }
        answer.rows.push(values);
    }
    Ok(())
}

fn json_value(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::from(n),
        ValueRef::Real(x) => Value::from(x),
        ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(bytes) => Value::from(format!("<{} byte blob>", bytes.len())),
    }
}

/// SQLite's message without rusqlite's wrapping.
fn message(error: &SqlError) -> String {
    match error {
        SqlError::SqliteFailure(_, Some(text)) => text.clone(),
        SqlError::UserFunctionError(inner) => inner.to_string(),
        other => other.to_string(),
    }
}

/// Wait while another process writes the index (it holds the file lock an
/// index or a sync takes), until `deadline`: reading mid-write would see a
/// cleared or half-rebuilt index. This process's own lock is no wait.
fn wait_for_writer(
    project_root: &Path,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> Result<(), SqlFailure> {
    let lock = crate::utils::FileLock::new(
        crate::directory::get_codegraph_dir(project_root).join("codegraph.lock"),
    );
    loop {
        let Some(pid) = lock.live_holder().filter(|pid| *pid != std::process::id()) else {
            return Ok(());
        };
        let cancelled = cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
        if cancelled || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(SqlFailure::Busy(format!(
                "another codegraph process (PID {pid}) is still writing the index (an index or a sync); \
                 the query waited for it until its deadline: try again when it finishes"
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A read-only connection to the project's index with the MIR store, the
/// views and the functions; nothing further can be attached.
fn open(
    project_root: &Path,
    compile: bool,
    deadline: Option<Instant>,
    in_function: &Arc<AtomicBool>,
) -> Result<Connection, SqlFailure> {
    let codegraph_dir = crate::directory::get_codegraph_dir(project_root);
    let index = codegraph_dir.join("codegraph.db");
    if !index.is_file() {
        return Err(SqlFailure::NoIndex(project_root.to_path_buf()));
    }
    let busy = Duration::from_secs(2);
    let setup =
        |error: SqlError| SqlFailure::Sql(format!("opening the index: {}", message(&error)));
    let conn = crate::db::ro::open_read_only(&index, busy).map_err(setup)?;
    register_functions(&conn, project_root, compile, deadline, in_function).map_err(setup)?;
    flow_views::register(&conn, project_root, compile, deadline, in_function).map_err(setup)?;
    callgraph::register(&conn, &index, deadline, in_function).map_err(setup)?;
    recursion::register(&conn, project_root, in_function).map_err(setup)?;
    co_change::register(&conn, project_root).map_err(setup)?;
    dependency_api::register(&conn, project_root).map_err(setup)?;
    conn.execute_batch(VIEWS).map_err(setup)?;
    let mut attached = 0;
    let stores = [
        (
            crate::mir::store::read_db_path(project_root),
            "mir",
            MIR_VIEWS,
        ),
        (
            crate::llvm::store::read_db_path(project_root),
            "llvm",
            LLVM_VIEWS,
        ),
        (
            crate::scip::store::read_db_path(project_root),
            "scip",
            SCIP_VIEWS,
        ),
    ];
    for (store, schema, views) in stores {
        if store.is_file() {
            crate::db::ro::attach_read_only(&conn, &store, schema).map_err(setup)?;
            conn.execute_batch(views).map_err(setup)?;
            attached += 1;
        }
    }
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, attached)
        .map_err(setup)?;
    Ok(conn)
}

fn register_functions(
    conn: &Connection,
    project_root: &Path,
    compile: bool,
    deadline: Option<Instant>,
    in_function: &Arc<AtomicBool>,
) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("mir_graph", 1, flags, |ctx| {
        let blob = ctx.get_raw(0).as_blob()?;
        let bytes = miniz_oxide::inflate::decompress_to_vec(blob)
            .map_err(|error| user_error(format!("mir_graph: not a stored graph ({error:?})")))?;
        String::from_utf8(bytes).map_err(|_| user_error("mir_graph: not UTF-8".into()))
    })?;

    let root = project_root.to_path_buf();
    conn.create_scalar_function("file_text", -1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        file_text(&root, ctx)
    })?;

    let root = project_root.to_path_buf();
    conn.create_scalar_function("file_lines", -1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        file_lines(&root, ctx)
    })?;

    let root = project_root.to_path_buf();
    let busy = Arc::clone(in_function);
    conn.create_scalar_function("flow", -1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        busy.store(true, Ordering::Relaxed);
        let graph = flow_json(&root, compile, deadline, ctx);
        busy.store(false, Ordering::Relaxed);
        graph
    })?;

    let root = project_root.to_path_buf();
    let busy = Arc::clone(in_function);
    conn.create_scalar_function("complexity", 2, FunctionFlags::SQLITE_UTF8, move |ctx| {
        busy.store(true, Ordering::Relaxed);
        let measured = complexity_json(&root, compile, deadline, ctx);
        busy.store(false, Ordering::Relaxed);
        measured
    })?;

    // The hash of a project file as it is on disk now, in the hash the index
    // and the MIR store record (`current` in the MIR views); NULL when the
    // file cannot be read. One read per file per statement.
    let root = project_root.to_path_buf();
    let seen = std::sync::Mutex::new(std::collections::HashMap::<String, Option<String>>::new());
    conn.create_scalar_function("disk_hash", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        let Some(relative) = ctx.get::<Option<String>>(0)? else {
            return Ok(None);
        };
        let mut seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(seen
            .entry(relative)
            .or_insert_with_key(|relative| {
                project_file(&root, relative).and_then(|path| crate::layer::hash_file(&path))
            })
            .clone())
    })?;
    Ok(())
}

fn user_error(message: String) -> SqlError {
    SqlError::UserFunctionError(message.into())
}

/// `file_text(path[, first_line[, last_line]])`: a project file's text, the
/// whole file or 1-based inclusive lines.
fn file_text(root: &Path, ctx: &Context<'_>) -> rusqlite::Result<Option<String>> {
    let Some((text, bounds)) = project_text(root, ctx, "file_text")? else {
        return Ok(None);
    };
    Ok(Some(match bounds {
        // The whole file as it is, its line endings and last newline included.
        None => text,
        Some(_) => selected_lines(&text, bounds)
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n"),
    }))
}

/// `file_lines(path[, first_line[, last_line]])`: the lines `file_text` selects,
/// each as `N<TAB>text` (the format the agents' own read tools print).
fn file_lines(root: &Path, ctx: &Context<'_>) -> rusqlite::Result<Option<String>> {
    let Some((text, bounds)) = project_text(root, ctx, "file_lines")? else {
        return Ok(None);
    };
    Ok(Some(
        selected_lines(&text, bounds)
            .map(|(number, line)| format!("{number}\t{line}"))
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

/// The lines of `text` that `bounds` selects, numbered from 1 (every line when
/// `bounds` is `None`).
fn selected_lines(
    text: &str,
    bounds: Option<(usize, usize)>,
) -> impl Iterator<Item = (usize, &str)> {
    let (first, last) = bounds.unwrap_or((1, usize::MAX));
    text.lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .filter(move |(number, _)| (first..=last).contains(number))
}

/// A project file's text and the inclusive line range its bounds select.
type ProjectText = (String, Option<(usize, usize)>);

/// The text of the project file `function`'s first argument names, and the
/// inclusive line range its optional bounds select (`None` when both are NULL
/// or absent: the whole file). A NULL bound is no bound.
fn project_text(
    root: &Path,
    ctx: &Context<'_>,
    function: &str,
) -> rusqlite::Result<Option<ProjectText>> {
    if !(1..=3).contains(&ctx.len()) {
        return Err(user_error(format!(
            "{function}(path[, first_line[, last_line]])"
        )));
    }
    let Some(relative) = ctx.get::<Option<String>>(0)? else {
        return Ok(None);
    };
    let path = project_file(root, &relative).ok_or_else(|| {
        user_error(format!(
            "{function}: {relative} is not a path inside the project"
        ))
    })?;
    let text = std::fs::read_to_string(&path)
        .map_err(|error| user_error(format!("{function}: {relative}: {error}")))?;
    let bound = |index: usize| -> rusqlite::Result<Option<i64>> {
        if index >= ctx.len() {
            return Ok(None);
        }
        match ctx.get_raw(index) {
            ValueRef::Null => Ok(None),
            ValueRef::Integer(line) => Ok(Some(line)),
            _ => Err(user_error(format!("{function}: line numbers are integers"))),
        }
    };
    let (first, last) = (bound(1)?, bound(2)?);
    if first.is_none() && last.is_none() {
        return Ok(Some((text, None)));
    }
    let first = first.unwrap_or(1).max(1) as usize;
    let last = last.map_or(usize::MAX, |last| last.max(0) as usize);
    Ok(Some((text, Some((first, last)))))
}

/// `relative` under `root`, when it names a path inside it: no `..`, no
/// absolute path, and no symbolic link that leads out of the project (the
/// real path must stay under the project's real root). A path that does not
/// exist is returned for its reader to report.
fn project_file(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    let lexical = relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !lexical {
        return None;
    }
    let path = root.join(relative);
    match path.canonicalize() {
        Ok(real) => {
            let real_root = root.canonicalize().ok()?;
            real.starts_with(&real_root).then_some(path)
        }
        // A dangling link resolves nowhere: only a missing plain path passes.
        Err(_) if path.symlink_metadata().is_ok() => None,
        Err(_) => Some(path),
    }
}

/// `flow(path, function_or_line[, level[, cleanup]])`: the function's control-flow graph
/// as JSON ([`crate::flow::graph`]), its `file` the project-relative path;
/// NULL for a NULL path or function. `cleanup` 1 keeps unwind paths. A C/C++ function answers
/// from the LLVM store while its file is unchanged; a compile (a changed Rust file, clang
/// for C/C++, swiftc) runs only when the caller compiles and the statement's deadline
/// leaves time.
fn flow_json(
    root: &Path,
    compile: bool,
    deadline: Option<Instant>,
    ctx: &Context<'_>,
) -> rusqlite::Result<Option<String>> {
    if !(2..=4).contains(&ctx.len()) {
        return Err(user_error(
            "flow(path, function_or_line[, level[, cleanup]])".into(),
        ));
    }
    let view = view_args("flow", ctx, 2)?;
    let Some(graph) = flow_graph("flow", root, compile, deadline, ctx, view)? else {
        return Ok(None);
    };
    serde_json::to_string(&graph)
        .map(Some)
        .map_err(|error| user_error(format!("flow: {error}")))
}

/// `complexity(path, function_or_line)`: the function's cyclomatic complexity
/// (independent paths: one, plus one for every extra way out of a block)
/// counted on the graph `flow()` answers, unwind paths left out, as JSON with
/// the graph's `blocks`, `edges`, source `lines` and `source`. A count on
/// rustc MIR or LLVM IR sees what the compiler branches on (a `?`, a `match`
/// arm, a short-circuit), so it can be higher than a count of `if`s.
fn complexity_json(
    root: &Path,
    compile: bool,
    deadline: Option<Instant>,
    ctx: &Context<'_>,
) -> rusqlite::Result<Option<String>> {
    let Some(graph) = flow_graph("complexity", root, compile, deadline, ctx, View::default())?
    else {
        return Ok(None);
    };
    let blocks: Vec<_> = graph
        .blocks
        .iter()
        .filter(|block| !block.cleanup && block.id != EXIT)
        .collect();
    let edges: usize = blocks.iter().map(|block| block.succ.len()).sum();
    let branches: usize = blocks
        .iter()
        .map(|block| block.succ.len().saturating_sub(1))
        .sum();
    let first = blocks.iter().filter_map(|block| block.lines).map(|l| l[0]);
    let last = blocks.iter().filter_map(|block| block.lines).map(|l| l[1]);
    let lines = match (first.min(), last.max()) {
        (Some(first), Some(last)) => serde_json::json!([first, last]),
        _ => Value::Null,
    };
    let measured = serde_json::json!({
        "function": graph.function,
        "file": graph.file,
        "line": graph.line,
        "cyclomatic": branches + 1,
        "blocks": blocks.len(),
        "edges": edges,
        "lines": lines,
        "source": graph.source,
    });
    Ok(Some(measured.to_string()))
}

/// How a graph is viewed: its level and whether unwind paths stay.
#[derive(Debug, Clone, Copy, Default)]
struct View {
    level: Level,
    cleanup: bool,
}

/// The optional `level` at argument `at` and `cleanup` (an integer, 0 or 1) after it; NULL or
/// absent is the default.
fn view_args(function: &str, ctx: &Context<'_>, at: usize) -> rusqlite::Result<View> {
    let raw = |index: usize| (index < ctx.len()).then(|| ctx.get_raw(index));
    let level = match raw(at) {
        None | Some(ValueRef::Null) => Level::default(),
        Some(ValueRef::Text(text)) => String::from_utf8_lossy(text)
            .parse::<Level>()
            .map_err(|error| user_error(format!("{function}: {error}")))?,
        Some(_) => return Err(user_error(format!("{function}: the level is a name"))),
    };
    let cleanup = match raw(at + 1) {
        None | Some(ValueRef::Null) => false,
        Some(ValueRef::Integer(flag)) => flag != 0,
        Some(_) => {
            return Err(user_error(format!(
                "{function}: cleanup is 0 or 1 (keep unwind paths)"
            )));
        }
    };
    Ok(View { level, cleanup })
}

/// The graph `flow(path, function_or_line[, level[, cleanup]])` names, viewed as `view`, its
/// `file` the project-relative path; `None` for a NULL path or function. `function` is the SQL
/// function asking, for its errors.
fn flow_graph(
    function: &str,
    root: &Path,
    compile: bool,
    deadline: Option<Instant>,
    ctx: &Context<'_>,
    view: View,
) -> rusqlite::Result<Option<FlowGraph>> {
    let Some(relative) = ctx.get::<Option<String>>(0)? else {
        return Ok(None);
    };
    if project_file(root, &relative).is_none() {
        return Err(user_error(format!(
            "{function}: {relative} is not a path inside the project"
        )));
    }
    let selector = match ctx.get_raw(1) {
        ValueRef::Null => return Ok(None),
        ValueRef::Integer(line) => line.to_string(),
        ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
        _ => {
            return Err(user_error(format!(
                "{function}: the second argument is a function name or a line number"
            )));
        }
    };
    let selector = Selector::parse(&selector);
    let time_left = deadline.is_none_or(|deadline| Instant::now() < deadline);
    let mut mir = MirOptions::from_env();
    mir.deadline = deadline;
    let options = FlowOptions {
        level: view.level,
        cleanup: view.cleanup,
        refresh: compile && time_left,
        mir,
    };
    // C/C++ answers from the LLVM store first; it compiles only with `refresh`.
    let mut graph = flow(root, &relative, &selector, &options)
        .map_err(|error| user_error(format!("{function}: {error}")))?;
    graph.file = relative;
    Ok(Some(graph))
}
