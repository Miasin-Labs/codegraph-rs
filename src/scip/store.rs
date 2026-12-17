//! `.codegraph/scip/scip.db`: per indexed file its hash, every definition of a callable symbol,
//! and every reference to one.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use super::proto::{Document, callable_name};
use crate::db::CompilerCall;
use crate::error::{CodeGraphError, Result};

/// Bump when what a row means changes: the store is then rebuilt.
pub const STORE_VERSION: u32 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
    path TEXT PRIMARY KEY,
    hash TEXT NOT NULL,
    language TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS defs (
    symbol TEXT NOT NULL,
    path TEXT NOT NULL,
    line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_defs_symbol ON defs(symbol);
CREATE TABLE IF NOT EXISTS refs (
    path TEXT NOT NULL,
    line INTEGER NOT NULL,
    symbol TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_refs_symbol ON refs(symbol);
CREATE INDEX IF NOT EXISTS idx_refs_path ON refs(path, line);
";

const TABLES: &[&str] = &["files", "defs", "refs"];

/// `.codegraph/scip/scip.db`.
pub fn db_path(project_root: &Path) -> PathBuf {
    super::scip_dir(project_root).join("scip.db")
}

/// The store a read uses: the project's own, else (a seeded linked worktree) the main
/// checkout's, which is only ever read.
pub fn read_db_path(project_root: &Path) -> PathBuf {
    let own = db_path(project_root);
    if own.is_file() {
        return own;
    }
    crate::directory::borrowed_layer_root(project_root).map_or(own, |main| db_path(&main))
}

fn db_error(error: rusqlite::Error) -> CodeGraphError {
    CodeGraphError::other(format!("scip store: {error}"))
}

/// Open (creating it) the project's store.
pub fn open(project_root: &Path) -> Result<Connection> {
    std::fs::create_dir_all(super::scip_dir(project_root))
        .map_err(|error| CodeGraphError::other(format!("scip store: {error}")))?;
    crate::layer::open_store(&db_path(project_root), SCHEMA, STORE_VERSION, TABLES)
        .map_err(db_error)
}

/// One indexer's documents, with the hash of each file as it was before the indexer read it.
pub(crate) struct Indexed<'a> {
    pub language: &'a str,
    pub documents: Vec<Document<'a>>,
}

/// Replace what `language`'s indexer recorded with `indexed`. `hashes` are the files' hashes
/// before the indexer ran; a document whose file changed since, or is outside them, is not
/// stored. Returns (documents, references) stored.
pub(crate) fn replace(
    conn: &mut Connection,
    indexed: &Indexed<'_>,
    hashes: &BTreeMap<String, String>,
    project_root: &Path,
) -> Result<(usize, usize)> {
    let tx = conn.transaction().map_err(db_error)?;
    let old: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT path FROM files WHERE language = ?1")
            .map_err(db_error)?;
        stmt.query_map([indexed.language], |row| row.get(0))
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)?
    };
    for path in &old {
        for table in ["files", "defs", "refs"] {
            tx.execute(&format!("DELETE FROM {table} WHERE path = ?1"), [path])
                .map_err(db_error)?;
        }
    }
    let (mut documents, mut references) = (0, 0);
    {
        let mut file = tx
            .prepare("INSERT OR REPLACE INTO files (path, hash, language) VALUES (?1, ?2, ?3)")
            .map_err(db_error)?;
        let mut def = tx
            .prepare("INSERT INTO defs (symbol, path, line) VALUES (?1, ?2, ?3)")
            .map_err(db_error)?;
        let mut reference = tx
            .prepare("INSERT INTO refs (path, line, symbol) VALUES (?1, ?2, ?3)")
            .map_err(db_error)?;
        for document in &indexed.documents {
            let Some(before) = hashes.get(document.path) else {
                continue;
            };
            let now = crate::layer::hash_file(&project_root.join(document.path));
            if now.as_deref() != Some(before.as_str()) {
                continue;
            }
            file.execute(params![document.path, before, indexed.language])
                .map_err(db_error)?;
            documents += 1;
            for occurrence in &document.occurrences {
                if occurrence.definition {
                    def.execute(params![occurrence.symbol, document.path, occurrence.line])
                        .map_err(db_error)?;
                } else {
                    reference
                        .execute(params![document.path, occurrence.line, occurrence.symbol])
                        .map_err(db_error)?;
                    references += 1;
                }
            }
        }
    }
    tx.commit().map_err(db_error)?;
    Ok((documents, references))
}

/// Every reference to a project function in a file still as indexed, into a definition in a
/// file still as indexed: what the index can take as resolved.
pub fn current_calls(project_root: &Path) -> Result<Vec<CompilerCall>> {
    let path = read_db_path(project_root);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let conn = crate::db::ro::open_read_only(&path, std::time::Duration::from_secs(2))
        .map_err(db_error)?;
    if crate::layer::meta(&conn, "version")
        .map_err(db_error)?
        .as_deref()
        != Some(STORE_VERSION.to_string().as_str())
    {
        return Ok(Vec::new());
    }
    let current: HashSet<String> = {
        let mut stmt = conn
            .prepare("SELECT path, hash FROM files")
            .map_err(db_error)?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)?;
        rows.into_iter()
            .filter(|(path, hash)| {
                crate::layer::hash_file(&project_root.join(path)).as_deref() == Some(hash.as_str())
            })
            .map(|(path, _)| path)
            .collect()
    };
    let mut stmt = conn
        .prepare(
            "SELECT r.path, r.line, d.symbol, d.path, d.line
             FROM refs r JOIN defs d ON d.symbol = r.symbol",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, u32>(4)?,
            ))
        })
        .map_err(db_error)?;
    let mut calls = Vec::new();
    for row in rows {
        let (path, line, symbol, target_path, target_line) = row.map_err(db_error)?;
        if !current.contains(&path) || !current.contains(&target_path) {
            continue;
        }
        if let Some(target) = callable_name(&symbol) {
            calls.push(CompilerCall {
                path,
                line,
                target: target.to_string(),
                target_path,
                target_line,
            });
        }
    }
    Ok(calls)
}
