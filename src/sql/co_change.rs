//! `co_change()`: the files git history shows changing together, which the
//! call graph cannot see (a schema and its migration, a type and its test).
//!
//! Read from `git log` when the function runs: nothing is stored, so there
//! is nothing to keep in step with the repository.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::ValueRef;
use serde_json::{Value, json};

use super::user_error;

/// Commits two files share before the pair is listed, when no count is given.
const DEFAULT_TOGETHER: usize = 3;
/// Commits read from the history, when no count is given, and the most read.
const DEFAULT_COMMITS: usize = 2000;
const MAX_COMMITS: usize = 50_000;
/// A commit touching more files than this says nothing about coupling (a
/// rename, a reformat, a vendored drop) and is skipped.
const MAX_FILES_IN_COMMIT: usize = 40;
/// Pairs answered.
const MAX_PAIRS: usize = 1000;
/// Starts a commit in the log format below.
const COMMIT_MARK: char = '\u{1}';

/// Two files and how often they changed in the same commit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pair {
    pub(crate) a: String,
    pub(crate) b: String,
    /// Commits that changed both.
    pub(crate) together: usize,
    /// Commits that changed `a`, and `b`.
    pub(crate) commits_a: usize,
    pub(crate) commits_b: usize,
}

impl Pair {
    /// The share of the busier file's commits that also changed the other.
    pub(crate) fn confidence(&self) -> f64 {
        self.together as f64 / self.commits_a.max(self.commits_b).max(1) as f64
    }
}

/// The pairs of `log` (the output of [`history`]) that share at least
/// `at_least` commits, the most shared first.
pub(crate) fn pairs(log: &str, at_least: usize) -> Vec<Pair> {
    let mut commits: Vec<Vec<&str>> = Vec::new();
    for line in log.lines() {
        if line.starts_with(COMMIT_MARK) {
            commits.push(Vec::new());
        } else if !line.is_empty()
            && let Some(files) = commits.last_mut()
        {
            files.push(line);
        }
    }
    let mut changed: HashMap<&str, usize> = HashMap::new();
    let mut shared: HashMap<(&str, &str), usize> = HashMap::new();
    for files in &mut commits {
        files.sort_unstable();
        files.dedup();
        if files.len() > MAX_FILES_IN_COMMIT {
            continue;
        }
        for (at, &a) in files.iter().enumerate() {
            *changed.entry(a).or_default() += 1;
            for &b in &files[at + 1..] {
                *shared.entry((a, b)).or_default() += 1;
            }
        }
    }
    let mut found: Vec<Pair> = shared
        .into_iter()
        .filter(|&(_, together)| together >= at_least)
        .map(|((a, b), together)| Pair {
            a: a.to_string(),
            b: b.to_string(),
            together,
            commits_a: changed.get(a).copied().unwrap_or(0),
            commits_b: changed.get(b).copied().unwrap_or(0),
        })
        .collect();
    found.sort_by(|x, y| {
        y.together
            .cmp(&x.together)
            .then(y.confidence().total_cmp(&x.confidence()))
            .then_with(|| (&x.a, &x.b).cmp(&(&y.a, &y.b)))
    });
    found.truncate(MAX_PAIRS);
    found
}

/// The newest `commits` non-merge commits under `root`, each a marked line
/// followed by the paths it changed, relative to `root`.
fn history(root: &Path, commits: usize) -> Result<String, String> {
    let output = crate::git_env::git()
        .current_dir(root)
        .args([
            "log",
            "--no-merges",
            "--relative",
            "--name-only",
            "--format=%x01%H",
            "-n",
            &commits.to_string(),
        ])
        .output()
        .map_err(|error| format!("running git: {error}"))?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        let why = why.lines().next().unwrap_or("git log failed").trim();
        return Err(format!("git log in {}: {why}", root.display()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn count_arg(
    ctx: &Context<'_>,
    at: usize,
    default: usize,
    most: usize,
    what: &str,
) -> rusqlite::Result<usize> {
    if at >= ctx.len() {
        return Ok(default);
    }
    match ctx.get_raw(at) {
        ValueRef::Null => Ok(default),
        ValueRef::Integer(count) if count >= 1 => {
            Ok(usize::try_from(count).unwrap_or(most).min(most))
        }
        _ => Err(user_error(format!(
            "co_change: {what} is a positive integer"
        ))),
    }
}

/// Register `co_change([min_together[, commits]])` on `conn` for the
/// project at `root`. The history is read once per statement and count.
pub(super) fn register(conn: &Connection, root: &Path) -> rusqlite::Result<()> {
    type Read = (usize, Arc<Result<String, String>>);
    let root: PathBuf = root.to_path_buf();
    let read: OnceLock<Read> = OnceLock::new();
    conn.create_scalar_function("co_change", -1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        if ctx.len() > 2 {
            return Err(user_error("co_change([min_together[, commits]])".into()));
        }
        let at_least = count_arg(ctx, 0, DEFAULT_TOGETHER, usize::MAX, "min_together")?;
        let commits = count_arg(ctx, 1, DEFAULT_COMMITS, MAX_COMMITS, "commits")?;
        let (cached, log) = read.get_or_init(|| (commits, Arc::new(history(&root, commits))));
        let fresh;
        let log = if *cached == commits {
            log.as_ref()
        } else {
            fresh = history(&root, commits);
            &fresh
        };
        let log = log
            .as_ref()
            .map_err(|error| user_error(format!("co_change: {error}")))?;
        let rows: Vec<Value> = pairs(log, at_least)
            .into_iter()
            .map(|pair| {
                json!({
                    "a": pair.a,
                    "b": pair.b,
                    "together": pair.together,
                    "commitsA": pair.commits_a,
                    "commitsB": pair.commits_b,
                    "confidence": pair.confidence(),
                })
            })
            .collect();
        serde_json::to_string(&rows)
            .map(Some)
            .map_err(|error| user_error(error.to_string()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(commits: &[&[&str]]) -> String {
        commits
            .iter()
            .enumerate()
            .map(|(at, files)| format!("{COMMIT_MARK}c{at}\n\n{}\n", files.join("\n")))
            .collect()
    }

    #[test]
    fn pairs_count_shared_commits_and_rank_by_them() {
        let log = log(&[
            &["src/a.rs", "src/b.rs"],
            &["src/a.rs", "src/b.rs", "src/c.rs"],
            &["src/b.rs", "src/a.rs"],
            &["src/c.rs"],
            &["src/a.rs"],
        ]);
        let found = pairs(&log, 1);
        assert_eq!(
            found[0],
            Pair {
                a: "src/a.rs".into(),
                b: "src/b.rs".into(),
                together: 3,
                commits_a: 4,
                commits_b: 3,
            }
        );
        assert!((found[0].confidence() - 0.75).abs() < 1e-9);
        assert_eq!(found.len(), 3);
        assert_eq!(pairs(&log, 3).len(), 1);
        assert!(pairs(&log, 4).is_empty());
    }

    #[test]
    fn a_bulk_commit_is_not_coupling() {
        let many: Vec<String> = (0..=MAX_FILES_IN_COMMIT)
            .map(|at| format!("f{at:03}.rs"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let log = log(&[&many, &many, &many]);
        assert!(pairs(&log, 1).is_empty());
    }
}
