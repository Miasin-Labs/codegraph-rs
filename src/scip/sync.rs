//! `codegraph scip sync`: run each installed indexer for the project's languages and store what
//! it resolved. An indexer reads the whole project each time, so a sync whose inputs (the
//! files' hashes and the indexers found) are unchanged returns at once.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::{Indexer, indexers_for, scip_dir, store};
use crate::layer::StoreLock;

/// Each indexer's time, unless `CODEGRAPH_SCIP_BUDGET_MS` says otherwise.
const DEFAULT_BUDGET: Duration = Duration::from_secs(30 * 60);

pub(crate) fn lock_path(project_root: &Path) -> PathBuf {
    scip_dir(project_root).join("sync.lock")
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "kind", content = "detail")]
pub enum SyncStatus {
    Ran,
    /// Nothing an indexer reads changed since the last run.
    Cached,
    /// Another sync holds the store.
    Busy,
    /// No indexer for the project's languages is installed.
    NoIndexer,
    Failed(String),
}

/// One indexer's run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexerRun {
    pub language: String,
    pub program: String,
    /// Its first error, if it failed or ran out of time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub documents: usize,
    pub references: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScipOutcome {
    pub status: SyncStatus,
    pub indexers: Vec<IndexerRun>,
    pub duration_ms: u64,
}

impl ScipOutcome {
    fn new(status: SyncStatus) -> Self {
        ScipOutcome {
            status,
            indexers: Vec::new(),
            duration_ms: 0,
        }
    }
}

fn budget() -> Duration {
    std::env::var("CODEGRAPH_SCIP_BUDGET_MS")
        .ok()
        .and_then(|ms| ms.trim().parse().ok())
        .map_or(DEFAULT_BUDGET, Duration::from_millis)
}

/// Run the project's indexers and store what they resolved. `files` are the index's files of
/// the languages an indexer reads (project-relative).
pub fn sync(project_root: &Path, files: &[String], force: bool) -> ScipOutcome {
    let started = Instant::now();
    let indexers = indexers_for(project_root);
    if indexers.is_empty() {
        return ScipOutcome::new(SyncStatus::NoIndexer);
    }
    if let Err(error) = std::fs::create_dir_all(scip_dir(project_root)) {
        return ScipOutcome::new(SyncStatus::Failed(error.to_string()));
    }
    let Ok(Some(_lock)) = StoreLock::try_acquire(&lock_path(project_root)) else {
        return ScipOutcome::new(SyncStatus::Busy);
    };
    let mut outcome = match run(project_root, files, &indexers, force) {
        Ok(outcome) => outcome,
        Err(error) => ScipOutcome::new(SyncStatus::Failed(error)),
    };
    outcome.duration_ms = started.elapsed().as_millis() as u64;
    outcome
}

fn run(
    project_root: &Path,
    files: &[String],
    indexers: &[(Indexer, PathBuf)],
    force: bool,
) -> Result<ScipOutcome, String> {
    let mut conn = store::open(project_root).map_err(|error| error.to_string())?;
    let hashes: BTreeMap<String, String> = files
        .iter()
        .filter_map(|path| {
            crate::layer::hash_file(&project_root.join(path)).map(|hash| (path.clone(), hash))
        })
        .collect();
    let mut fingerprint = String::new();
    for (indexer, program) in indexers {
        fingerprint.push_str(&format!("{} {}\n", indexer.language, program.display()));
    }
    for (path, hash) in &hashes {
        fingerprint.push_str(&format!("{path} {hash}\n"));
    }
    let fingerprint = crate::utils::sha256_hex(fingerprint.as_bytes());
    let stored = crate::layer::meta(&conn, "fingerprint").map_err(|error| error.to_string())?;
    if !force && stored.as_deref() == Some(fingerprint.as_str()) {
        return Ok(ScipOutcome::new(SyncStatus::Cached));
    }

    let mut outcome = ScipOutcome::new(SyncStatus::Ran);
    let mut complete = true;
    for (indexer, program) in indexers {
        let run_started = Instant::now();
        let mut run = IndexerRun {
            language: indexer.language.to_string(),
            program: program.display().to_string(),
            error: None,
            documents: 0,
            references: 0,
            duration_ms: 0,
        };
        match index_with(project_root, indexer, program) {
            Ok(bytes) => match super::proto::documents(&bytes) {
                Ok(documents) => {
                    let indexed = store::Indexed {
                        language: indexer.language,
                        documents,
                    };
                    match store::replace(&mut conn, &indexed, &hashes, project_root) {
                        Ok((documents, references)) => {
                            run.documents = documents;
                            run.references = references;
                        }
                        Err(error) => run.error = Some(error.to_string()),
                    }
                }
                Err(error) => run.error = Some(error),
            },
            Err(error) => run.error = Some(error),
        }
        complete &= run.error.is_none();
        run.duration_ms = run_started.elapsed().as_millis() as u64;
        outcome.indexers.push(run);
    }
    if complete {
        crate::layer::set_meta(&conn, "fingerprint", &fingerprint)
            .map_err(|error| error.to_string())?;
    }
    Ok(outcome)
}

/// Run one indexer at the project root, bounded; its SCIP index's bytes.
fn index_with(project_root: &Path, indexer: &Indexer, program: &Path) -> Result<Vec<u8>, String> {
    let dir = scip_dir(project_root);
    let output = dir.join(format!("{}.scip", indexer.language));
    let log = dir.join(format!("{}.log", indexer.language));
    let _ = std::fs::remove_file(&output);
    let log_file = std::fs::File::create(&log).map_err(|error| error.to_string())?;
    let mut command = Command::new(program);
    command
        .args(indexer.args)
        .arg("--output")
        .arg(&output)
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone().map_err(|error| error.to_string())?)
        .stderr(log_file);
    let first_error = || {
        std::fs::read_to_string(&log)
            .ok()
            .and_then(|text| {
                text.lines()
                    .find(|line| line.to_ascii_lowercase().contains("error"))
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("see {}", log.display()))
    };
    match crate::utils::run_bounded(&mut command, budget()) {
        Ok(Some(status)) if status.success() => {}
        Ok(Some(status)) => {
            return Err(format!(
                "{} exited {status}: {}",
                indexer.program,
                first_error()
            ));
        }
        Ok(None) => {
            return Err(format!(
                "{} ran out of time (CODEGRAPH_SCIP_BUDGET_MS)",
                indexer.program
            ));
        }
        Err(error) => return Err(format!("{}: {error}", indexer.program)),
    }
    std::fs::read(&output).map_err(|error| format!("{}: {error}", output.display()))
}
