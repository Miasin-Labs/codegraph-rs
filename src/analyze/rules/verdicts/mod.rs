//! Verdicts on rule findings: the part of the rules base that grows with
//! use. A person or a model judges a finding `tp`, `fp` or `wontfix`
//! (`codegraph findings judge`, the MCP `rules` tool's `judge`); later
//! sweeps show the verdict, hide `fp`/`wontfix` findings, and `codegraph
//! findings stats` turns the verdicts of every project into each rule's
//! precision.
//!
//! A finding's id ([`finding_id`]) is a hash of the rule id, the file, the
//! enclosing function's qualified name and the reported code with its
//! whitespace removed — not the line, so it survives edits elsewhere in the
//! file and line shifts; a second identical match in one function gets an
//! occurrence number. Projects are keyed by their git remote ([`project_key`]),
//! so a verdict made in one clone or worktree holds in the others.
//!
//! The store ([`VerdictStore`]) is `findings.db` in
//! [`crate::directory::codegraph_home`] (`CODEGRAPH_FINDINGS_DB` overrides):
//! every finding a sweep reported (so `judge` takes just the id) and every
//! verdict, with paths, qualified names and hashes — never source text.

mod store;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
pub use store::{RuleStats, StoreError, VerdictRow, VerdictStore};

use super::RuleSet;
use crate::analyze::bugs::{BugsReport, Finding};

/// Code of a match hashed into its id, at most (a match that is a whole
/// function is identified by its start, not changed by every edit in it).
const SNIPPET_CHARS: usize = 256;

/// A judgment of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// A real bug.
    Tp,
    /// Not a bug.
    Fp,
    /// Real, but it stays (accepted risk, dead code…).
    Wontfix,
}

impl Verdict {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "tp" => Some(Self::Tp),
            "fp" => Some(Self::Fp),
            "wontfix" => Some(Self::Wontfix),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tp => "tp",
            Self::Fp => "fp",
            Self::Wontfix => "wontfix",
        }
    }

    /// Findings judged so are left out of a sweep unless asked for.
    pub fn hides(self) -> bool {
        self != Self::Tp
    }
}

/// The store: `CODEGRAPH_FINDINGS_DB`, else `findings.db` in the
/// machine-wide CodeGraph directory.
pub fn store_path() -> PathBuf {
    match std::env::var_os("CODEGRAPH_FINDINGS_DB") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => crate::directory::codegraph_home().join("findings.db"),
    }
}

/// The store's key for the project at `root`: its git remote, else its
/// repository's main checkout, plus where the project sits in the checkout;
/// outside git, its canonical root.
pub fn project_key(root: &Path) -> String {
    let root = crate::atlas::canonical_root(root);
    let git = crate::atlas::read_git_facts(&root);
    let repo = git
        .remote
        .or_else(|| git.repo_root.map(|repo| repo.display().to_string()));
    let (Some(checkout), Some(repo)) = (git.checkout_root, repo) else {
        return root.display().to_string();
    };
    match root.strip_prefix(&checkout) {
        Ok(inner) if !inner.as_os_str().is_empty() => format!("{repo}/{}", inner.display()),
        _ => repo,
    }
}

/// 12 hex digits of the SHA-256 of `parts`, each ended by a NUL.
pub(crate) fn short_hash<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())[..12].to_string()
}

/// The id of a finding of `rule` reporting `code` in `function` of `file`.
pub fn finding_id(rule: &str, file: &str, function: Option<&str>, code: &str) -> String {
    let code: String = code
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(SNIPPET_CHARS)
        .collect();
    short_hash([rule, file, function.unwrap_or(""), code.as_str()])
}

/// Give the second and later findings of one id their own: the id with
/// its occurrence number, in source order.
pub(crate) fn number_repeats(findings: &mut [Finding]) {
    let mut order: Vec<usize> = (0..findings.len()).collect();
    order.sort_by_key(|&i| (findings[i].line, findings[i].col));
    let mut seen: HashMap<String, usize> = HashMap::new();
    for i in order {
        let Some(id) = findings[i].id.clone() else {
            continue;
        };
        let count = seen.entry(id.clone()).or_default();
        if *count > 0 {
            findings[i].id = Some(short_hash([id.as_str(), count.to_string().as_str()]));
        }
        *count += 1;
    }
}

/// Record a sweep's findings in the store, attach each one's verdict, and
/// leave out the `fp`/`wontfix` ones unless `all` (counted in
/// [`BugsReport::hidden`]). A store that cannot be written (another
/// process holds it) is read instead; the problem is returned for the
/// caller to show.
pub fn apply(report: &mut BugsReport, rules: &RuleSet, root: &Path, all: bool) -> Option<String> {
    let project = project_key(root);
    let path = store_path();
    let mut problem = None;
    let store = match VerdictStore::open(&path) {
        Ok(mut store) => {
            if let Err(e) = store.record_seen(&project, &report.findings, rules) {
                problem = Some(format!("findings not recorded: {e}"));
            }
            Some(store)
        }
        Err(e) => {
            problem = Some(format!("findings not recorded: {e}"));
            VerdictStore::open_read_only(&path).ok().flatten()
        }
    };
    let Some(store) = store else {
        return problem;
    };
    let ids: Vec<&str> = report
        .findings
        .iter()
        .filter_map(|f| f.id.as_deref())
        .collect();
    let verdicts = match store.verdicts_of(&project, &ids) {
        Ok(verdicts) => verdicts,
        Err(e) => return Some(format!("verdicts not read: {e}")),
    };
    for finding in &mut report.findings {
        finding.verdict = finding.id.as_ref().and_then(|id| verdicts.get(id).copied());
    }
    if !all {
        let before = report.findings.len();
        report
            .findings
            .retain(|f| !f.verdict.is_some_and(Verdict::hides));
        report.hidden = before - report.findings.len();
        if report.hidden > 0 {
            report.by_rule.clear();
            for finding in &report.findings {
                *report.by_rule.entry(finding.rule.to_string()).or_default() += 1;
            }
        }
    }
    problem
}

/// Judge the finding `id` (or a unique prefix of it, 6 digits or more) of
/// the project at `root`, as reported by its last sweep.
pub fn judge(
    root: &Path,
    id: &str,
    verdict: Verdict,
    note: Option<&str>,
    by: &str,
) -> Result<VerdictRow, String> {
    let mut store = VerdictStore::open(&store_path()).map_err(|e| e.to_string())?;
    store
        .judge(&project_key(root), id, verdict, note, by)
        .map_err(|e| e.to_string())
}

/// The verdicts in the store, newest first, of `rule` and `verdict` when
/// given.
pub fn list(rule: Option<&str>, verdict: Option<Verdict>) -> Result<Vec<VerdictRow>, String> {
    match VerdictStore::open_read_only(&store_path()) {
        Ok(Some(store)) => store.list(rule, verdict).map_err(|e| e.to_string()),
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// Each judged rule's verdicts across projects and its precision, with
/// the provenance and current version of those among `rules`.
pub fn stats(rules: &RuleSet) -> Result<Vec<RuleStats>, String> {
    let store = match VerdictStore::open_read_only(&store_path()) {
        Ok(Some(store)) => store,
        Ok(None) => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let current: HashMap<&str, &str> = rules
        .rules
        .iter()
        .map(|rule| (rule.id.as_str(), rule.version.as_str()))
        .collect();
    let mut stats = store.stats(&current).map_err(|e| e.to_string())?;
    for row in &mut stats {
        row.provenance = rules
            .get(&row.rule)
            .and_then(|rule| rule.provenance.clone());
    }
    Ok(stats)
}

#[cfg(test)]
mod tests;
