//! `.codegraph/mir/mir.db`: the graphs, one set per file, each set with
//! the file's content hash at the time it was compiled.
//!
//! A body row holds where the body is (its definition's and its body's
//! spans, 1-based lines and columns) and its graph: the driver's JSON
//! record, deflated. A call row holds one call the compiler resolved to a
//! function of the project (from a body's blocks), so callers are a lookup.
//! The store is the layer's own small database, not the project schema: it
//! is rebuilt whenever [`STORE_VERSION`] changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::error::{CodeGraphError, Result};

/// Bump when what a row means changes: the store is then rebuilt.
pub const STORE_VERSION: u32 = 2;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files (
    path TEXT PRIMARY KEY,
    hash TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS bodies (
    path TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    is_async INTEGER NOT NULL,
    parent TEXT,
    def_line INTEGER NOT NULL,
    def_col INTEGER NOT NULL,
    def_end_line INTEGER NOT NULL,
    def_end_col INTEGER NOT NULL,
    body_line INTEGER NOT NULL,
    body_col INTEGER NOT NULL,
    body_end_line INTEGER NOT NULL,
    body_end_col INTEGER NOT NULL,
    graph BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bodies_path ON bodies(path, body_line);
CREATE INDEX IF NOT EXISTS idx_bodies_name ON bodies(name);
CREATE TABLE IF NOT EXISTS calls (
    path TEXT NOT NULL,
    caller TEXT NOT NULL,
    caller_line INTEGER NOT NULL,
    line INTEGER NOT NULL,
    target TEXT NOT NULL,
    target_path TEXT NOT NULL,
    target_line INTEGER NOT NULL,
    dispatch TEXT
);
CREATE INDEX IF NOT EXISTS idx_calls_target ON calls(target_path, target_line);
CREATE INDEX IF NOT EXISTS idx_calls_path ON calls(path);
";

/// `.codegraph/mir/mir.db`.
pub fn db_path(project_root: &Path) -> PathBuf {
    super::mir_dir(project_root).join("mir.db")
}

/// Where a body is, without its graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyRow {
    pub rowid: i64,
    /// Project-relative path.
    pub path: String,
    /// The definition's path as rustc prints it (`krate::m::<impl T>::f`,
    /// closures as `f::{closure#0}`).
    pub name: String,
    /// `fn`, `closure` or `coroutine` (an async block).
    pub kind: String,
    pub is_async: bool,
    pub parent: Option<String>,
    pub def: [u32; 4],
    pub body: [u32; 4],
}

/// One body as the driver wrote it: where it is, and its whole record.
pub struct Body {
    pub header: BodyHeader,
    /// The driver's JSON record (graph, dataflow and the header fields).
    pub record: Box<RawValue>,
}

/// The fields of a driver record the store indexes.
#[derive(Debug, Clone, Deserialize)]
pub struct BodyHeader {
    pub name: String,
    pub kind: String,
    #[serde(rename = "async")]
    pub is_async: bool,
    pub parent: Option<String>,
    /// Absolute path as rustc saw it.
    pub file: String,
    pub def: [u32; 4],
    pub body: [u32; 4],
}

impl Body {
    pub fn parse(record: Box<RawValue>) -> Result<Body> {
        let header = serde_json::from_str(record.get())?;
        Ok(Body { header, record })
    }
}

/// One file's bodies and the content hash they describe.
pub struct FileBodies {
    pub hash: String,
    pub bodies: Vec<Body>,
}

pub struct Store {
    conn: Connection,
    /// The project root, canonical: the driver's paths are, and calls are
    /// stored by project-relative path.
    root: PathBuf,
}

/// One call of a project function, by a body of the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRow {
    /// The caller's file (project-relative).
    pub path: String,
    /// The calling function as rustc names it; a closure's call is its
    /// enclosing function's.
    pub caller: String,
    /// The caller's definition line.
    pub caller_line: u32,
    /// The line of the call.
    pub line: u32,
    /// `None`: rustc's own target. `dyn`/`generic`: the target is one of
    /// the implementations a dispatched call may run.
    pub dispatch: Option<String>,
}

fn db_error(error: rusqlite::Error) -> CodeGraphError {
    CodeGraphError::other(format!("mir store: {error}"))
}

impl Store {
    /// Open (creating it when `create`) the project's store. `Ok(None)`
    /// when it does not exist and `create` is false.
    pub fn open(project_root: &Path, create: bool) -> Result<Option<Store>> {
        let path = db_path(project_root);
        if !create && !path.is_file() {
            return Ok(None);
        }
        crate::directory::ensure_data_dir(project_root)?;
        std::fs::create_dir_all(super::mir_dir(project_root))?;
        let conn = Connection::open(&path).map_err(db_error)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))
            .map_err(db_error)?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .map_err(db_error)?;
        conn.execute_batch(SCHEMA).map_err(db_error)?;
        let root =
            std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
        let store = Store { conn, root };
        if store.meta("version")?.as_deref() != Some(&STORE_VERSION.to_string()) {
            store
                .conn
                .execute_batch(
                    "DELETE FROM bodies; DELETE FROM calls; DELETE FROM files; DELETE FROM meta;",
                )
                .map_err(db_error)?;
            store.set_meta("version", &STORE_VERSION.to_string())?;
        }
        Ok(Some(store))
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(db_error)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(db_error)?;
        Ok(())
    }

    /// Replace the bodies of every file in `files`, in one transaction.
    /// Returns how many bodies were written.
    pub fn replace_files(&mut self, files: &BTreeMap<String, FileBodies>) -> Result<usize> {
        let now = crate::utils::now_ms();
        let tx = self.conn.transaction().map_err(db_error)?;
        let mut written = 0;
        {
            let mut delete = tx
                .prepare("DELETE FROM bodies WHERE path = ?1")
                .map_err(db_error)?;
            let mut delete_calls = tx
                .prepare("DELETE FROM calls WHERE path = ?1")
                .map_err(db_error)?;
            let mut call = tx
                .prepare(
                    "INSERT INTO calls (path, caller, caller_line, line, target, target_path,
                     target_line, dispatch) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(db_error)?;
            let mut file = tx
                .prepare(
                    "INSERT INTO files (path, hash, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(path) DO UPDATE SET hash = excluded.hash,
                     updated_at = excluded.updated_at",
                )
                .map_err(db_error)?;
            let mut insert = tx
                .prepare(
                    "INSERT INTO bodies (path, name, kind, is_async, parent, def_line, def_col,
                     def_end_line, def_end_col, body_line, body_col, body_end_line, body_end_col,
                     graph) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                )
                .map_err(db_error)?;
            for (path, entry) in files {
                delete.execute([path]).map_err(db_error)?;
                delete_calls.execute([path]).map_err(db_error)?;
                file.execute(params![path, entry.hash, now])
                    .map_err(db_error)?;
                let functions: BTreeMap<&str, u32> = entry
                    .bodies
                    .iter()
                    .map(|body| (body.header.name.as_str(), body.header.def[0]))
                    .collect();
                for body in &entry.bodies {
                    insert_body(&mut insert, path, body)?;
                    for row in calls_of(body, &functions, &self.root) {
                        call.execute(params![
                            path,
                            row.caller,
                            row.caller_line,
                            row.line,
                            row.target,
                            row.target_path,
                            row.target_line,
                            row.dispatch,
                        ])
                        .map_err(db_error)?;
                    }
                    written += 1;
                }
            }
        }
        tx.commit().map_err(db_error)?;
        Ok(written)
    }

    /// Forget files `keep` rejects (deleted from the project).
    pub fn retain_files(&mut self, keep: impl Fn(&str) -> bool) -> Result<usize> {
        let paths: Vec<String> = self
            .files()?
            .into_keys()
            .filter(|path| !keep(path))
            .collect();
        let tx = self.conn.transaction().map_err(db_error)?;
        for path in &paths {
            tx.execute("DELETE FROM bodies WHERE path = ?1", [path])
                .map_err(db_error)?;
            tx.execute("DELETE FROM calls WHERE path = ?1", [path])
                .map_err(db_error)?;
            tx.execute("DELETE FROM files WHERE path = ?1", [path])
                .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(paths.len())
    }

    /// Every file the store describes, with its hash.
    pub fn files(&self) -> Result<BTreeMap<String, String>> {
        let mut statement = self
            .conn
            .prepare("SELECT path, hash FROM files")
            .map_err(db_error)?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// The hash a file's bodies were compiled from.
    pub fn file_hash(&self, path: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT hash FROM files WHERE path = ?1", [path], |row| {
                row.get(0)
            })
            .optional()
            .map_err(db_error)
    }

    pub fn body_count(&self) -> Result<usize> {
        self.conn
            .query_row("SELECT COUNT(*) FROM bodies", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|count| count as usize)
            .map_err(db_error)
    }

    /// The bodies of `path`, in source order.
    pub fn bodies_in(&self, path: &str) -> Result<Vec<BodyRow>> {
        self.rows("WHERE path = ?1 ORDER BY body_line, body_col", path)
    }

    /// Bodies whose rustc path is `name` or ends with `::<last segment of
    /// name>`: the candidates of a name lookup.
    pub fn bodies_named(&self, last_segment: &str) -> Result<Vec<BodyRow>> {
        let pattern = format!("%{}", escape_like(&format!("::{last_segment}")));
        let mut statement = self
            .conn
            .prepare(&format!(
                "{ROW_COLUMNS} WHERE name = ?1 OR name LIKE ?2 ESCAPE '\\' ORDER BY path, body_line, body_col"
            ))
            .map_err(db_error)?;
        let rows = statement
            .query_map(params![last_segment, pattern], row_of)
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    fn rows(&self, filter: &str, path: &str) -> Result<Vec<BodyRow>> {
        let mut statement = self
            .conn
            .prepare(&format!("{ROW_COLUMNS} {filter}"))
            .map_err(db_error)?;
        let rows = statement.query_map([path], row_of).map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// The calls of the function defined at `path:line`, in source order.
    pub fn callers_of(&self, path: &str, line: u32) -> Result<Vec<CallRow>> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT DISTINCT path, caller, caller_line, line, dispatch FROM calls
                 WHERE target_path = ?1 AND target_line = ?2 ORDER BY path, line, caller",
            )
            .map_err(db_error)?;
        let rows = statement
            .query_map(params![path, line], |row| {
                Ok(CallRow {
                    path: row.get(0)?,
                    caller: row.get(1)?,
                    caller_line: row.get(2)?,
                    line: row.get(3)?,
                    dispatch: row.get(4)?,
                })
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// The driver's record of a body.
    pub fn graph(&self, rowid: i64) -> Result<Value> {
        let blob: Vec<u8> = self
            .conn
            .query_row(
                "SELECT graph FROM bodies WHERE rowid = ?1",
                [rowid],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        let bytes = miniz_oxide::inflate::decompress_to_vec(&blob).map_err(|error| {
            CodeGraphError::other(format!("mir store: corrupt graph: {error:?}"))
        })?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

fn insert_body(insert: &mut rusqlite::Statement<'_>, path: &str, body: &Body) -> Result<()> {
    let header = &body.header;
    let graph = miniz_oxide::deflate::compress_to_vec(body.record.get().as_bytes(), 6);
    insert
        .execute(params![
            path,
            header.name,
            header.kind,
            header.is_async,
            header.parent,
            header.def[0],
            header.def[1],
            header.def[2],
            header.def[3],
            header.body[0],
            header.body[1],
            header.body[2],
            header.body[3],
            graph,
        ])
        .map_err(db_error)?;
    Ok(())
}

/// A call row before it is stored.
struct NewCall {
    caller: String,
    caller_line: u32,
    line: u32,
    target: String,
    target_path: String,
    target_line: u32,
    dispatch: Option<String>,
}

#[derive(Deserialize)]
struct CallBlocks {
    #[serde(default)]
    blocks: Vec<CallBlock>,
}

#[derive(Deserialize)]
struct CallBlock {
    at: Option<u32>,
    lines: Option<[u32; 2]>,
    callsite: Option<u32>,
    #[serde(default)]
    cleanup: bool,
    target: Option<CallTarget>,
    dispatch: Option<String>,
    #[serde(default)]
    impls: Vec<CallTarget>,
}

#[derive(Deserialize)]
struct CallTarget {
    name: String,
    file: String,
    line: u32,
}

/// The project functions `body` calls (outside unwind paths): rustc's target,
/// and for a dispatched call each implementation it may run. A closure's
/// calls are its enclosing function's (`functions`: the file's bodies by
/// name), which is what runs it.
fn calls_of(body: &Body, functions: &BTreeMap<&str, u32>, root: &Path) -> Vec<NewCall> {
    let Ok(record) = serde_json::from_str::<CallBlocks>(body.record.get()) else {
        return Vec::new();
    };
    let caller = match body.header.name.find("::{closure#") {
        Some(end) => &body.header.name[..end],
        None => body.header.name.as_str(),
    };
    let caller_line = functions.get(caller).copied().unwrap_or(body.header.def[0]);
    let relative = |file: &str| {
        Path::new(file)
            .strip_prefix(root)
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
    };
    let mut calls = Vec::new();
    for block in record.blocks.iter().filter(|block| !block.cleanup) {
        let Some(target) = &block.target else {
            continue;
        };
        let line = block
            .at
            .or(block.lines.map(|[first, _]| first))
            .or(block.callsite)
            .unwrap_or(body.header.def[0]);
        let dispatched = block.impls.iter().map(|imp| (imp, block.dispatch.clone()));
        for (callee, dispatch) in std::iter::once((target, None)).chain(dispatched) {
            let Some(target_path) = relative(&callee.file) else {
                continue;
            };
            calls.push(NewCall {
                caller: caller.to_string(),
                caller_line,
                line,
                target: callee.name.clone(),
                target_path,
                target_line: callee.line,
                dispatch,
            });
        }
    }
    calls
}

const ROW_COLUMNS: &str = "SELECT rowid, path, name, kind, is_async, parent, def_line, def_col, \
     def_end_line, def_end_col, body_line, body_col, body_end_line, body_end_col FROM bodies";

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<BodyRow> {
    Ok(BodyRow {
        rowid: row.get(0)?,
        path: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        is_async: row.get(4)?,
        parent: row.get(5)?,
        def: [row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?],
        body: [row.get(10)?, row.get(11)?, row.get(12)?, row.get(13)?],
    })
}

fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
