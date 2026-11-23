//! [`VerdictStore`]: the SQLite store behind finding verdicts, with the
//! atlas's conventions — the writer creates it owner-only, runs it in WAL
//! mode with a bounded busy timeout and migrates it (`PRAGMA user_version`);
//! a reader never creates or changes a file.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;

use super::Verdict;
use crate::analyze::bugs::Finding;
use crate::analyze::rules::RuleSet;

/// Schema version this build writes.
const CURRENT_VERSION: i64 = 1;
/// How long a writer waits for another writer before giving up.
const WRITE_BUSY_TIMEOUT: Duration = Duration::from_millis(1_500);
const READ_BUSY_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("findings database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("findings database: {0}")]
    Io(#[from] std::io::Error),
    #[error(
        "the findings database is at schema v{found}, newer than this build's v{CURRENT_VERSION}"
    )]
    TooNew { found: i64 },
    #[error(
        "no finding `{0}` in this project's sweeps (ids are listed by `codegraph analyze rules`)"
    )]
    NotFound(String),
    #[error("`{0}` names {1} findings; give more of the id")]
    Ambiguous(String, usize),
}

/// A verdict and the finding it judged (where its last sweep reported it).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictRow {
    pub project: String,
    pub id: String,
    pub rule: String,
    pub file: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    pub verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub by: String,
    /// RFC 3339.
    pub at: String,
    /// The version of the rule judged.
    pub rule_version: String,
}

/// One rule's verdicts across projects.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleStats {
    pub rule: String,
    pub tp: usize,
    pub fp: usize,
    pub wontfix: usize,
    /// tp / (tp + fp); `wontfix` counts for neither.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<f64>,
    /// Projects with verdicts on the rule.
    pub projects: usize,
    /// Findings sweeps reported that have no verdict yet.
    pub unjudged: usize,
    /// Verdicts made on another version of the rule than the one loaded.
    pub older: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
}

pub struct VerdictStore {
    conn: Connection,
}

impl VerdictStore {
    /// Open for writing, creating the file (0600) and its directory (0700)
    /// when absent, and migrating it.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        crate::atlas::create_private(path)?;
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(WRITE_BUSY_TIMEOUT)?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        let found: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if found > CURRENT_VERSION {
            return Err(StoreError::TooNew { found });
        }
        migrate(&mut conn, found)?;
        Ok(Self { conn })
    }

    /// Open an existing store read-only; `Ok(None)` when there is none yet.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>, StoreError> {
        if !path.is_file() {
            return Ok(None);
        }
        let conn = crate::atlas::ro::open_read_only(path, READ_BUSY_TIMEOUT)?;
        let found: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if found > CURRENT_VERSION {
            return Err(StoreError::TooNew { found });
        }
        Ok((found > 0).then_some(Self { conn }))
    }

    #[cfg(test)]
    pub(super) fn open_in_memory() -> Self {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, 0).unwrap();
        Self { conn }
    }

    /// Record where a sweep of `project` reported each finding with an id.
    pub fn record_seen(
        &mut self,
        project: &str,
        findings: &[Finding],
        rules: &RuleSet,
    ) -> Result<(), StoreError> {
        let now = crate::utils::now_ms();
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO findings (project, id, rule, rule_version, file, line, function, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (project, id) DO UPDATE SET
                     rule = excluded.rule, rule_version = excluded.rule_version,
                     file = excluded.file, line = excluded.line,
                     function = excluded.function, last_seen = excluded.last_seen",
            )?;
            for finding in findings {
                let Some(id) = &finding.id else { continue };
                let version = rules
                    .get(&finding.rule)
                    .map_or("", |rule| rule.version.as_str());
                upsert.execute(params![
                    project,
                    id,
                    finding.rule.as_ref(),
                    version,
                    finding.file,
                    finding.line,
                    finding.function,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The verdicts on `ids` in `project`.
    pub fn verdicts_of(
        &self,
        project: &str,
        ids: &[&str],
    ) -> Result<HashMap<String, Verdict>, StoreError> {
        let mut query = self
            .conn
            .prepare_cached("SELECT verdict FROM verdicts WHERE project = ?1 AND id = ?2")?;
        let mut out = HashMap::new();
        for id in ids {
            let verdict: Option<String> = query
                .query_row(params![project, id], |r| r.get(0))
                .optional()?;
            if let Some(verdict) = verdict.as_deref().and_then(Verdict::parse) {
                out.insert((*id).to_string(), verdict);
            }
        }
        Ok(out)
    }

    /// Judge the finding of `project` whose id is or starts with `id`
    /// (a later verdict replaces an earlier one).
    pub fn judge(
        &mut self,
        project: &str,
        id: &str,
        verdict: Verdict,
        note: Option<&str>,
        by: &str,
    ) -> Result<VerdictRow, StoreError> {
        let id = id.trim().to_ascii_lowercase();
        let matches: Vec<(String, String)> = if id.is_empty() {
            Vec::new()
        } else {
            let mut query = self.conn.prepare(
                "SELECT id, rule_version FROM findings
                 WHERE project = ?1 AND substr(id, 1, length(?2)) = ?2",
            )?;
            let rows = query.query_map(params![project, id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let (full, version) = match matches.as_slice() {
            [] => return Err(StoreError::NotFound(id)),
            [one] => one.clone(),
            many => return Err(StoreError::Ambiguous(id, many.len())),
        };
        self.conn.execute(
            "INSERT INTO verdicts (project, id, verdict, note, judged_by, judged_at, rule_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (project, id) DO UPDATE SET
                 verdict = excluded.verdict, note = excluded.note,
                 judged_by = excluded.judged_by, judged_at = excluded.judged_at,
                 rule_version = excluded.rule_version",
            params![
                project,
                full,
                verdict.as_str(),
                note,
                by,
                crate::utils::now_ms(),
                version
            ],
        )?;
        let mut rows = self.rows(None, None, Some((project, &full)))?;
        Ok(rows.remove(0))
    }

    /// Every verdict, newest first, of `rule` and `verdict` when given.
    pub fn list(
        &self,
        rule: Option<&str>,
        verdict: Option<Verdict>,
    ) -> Result<Vec<VerdictRow>, StoreError> {
        self.rows(rule, verdict, None)
    }

    fn rows(
        &self,
        rule: Option<&str>,
        verdict: Option<Verdict>,
        finding: Option<(&str, &str)>,
    ) -> Result<Vec<VerdictRow>, StoreError> {
        let mut query = self.conn.prepare(
            "SELECT v.project, v.id, f.rule, f.file, f.line, f.function, v.verdict, v.note,
                    v.judged_by, v.judged_at, v.rule_version
             FROM verdicts v JOIN findings f ON f.project = v.project AND f.id = v.id
             WHERE (?1 IS NULL OR f.rule = ?1) AND (?2 IS NULL OR v.verdict = ?2)
               AND (?3 IS NULL OR (v.project = ?3 AND v.id = ?4))
             ORDER BY v.judged_at DESC, f.project, f.file, f.line",
        )?;
        let (project, id) = finding.unzip();
        let params = params![rule, verdict.map(Verdict::as_str), project, id];
        let rows = query.query_map(params, |r| {
            Ok(VerdictRow {
                project: r.get(0)?,
                id: r.get(1)?,
                rule: r.get(2)?,
                file: r.get(3)?,
                line: r.get(4)?,
                function: r.get(5)?,
                verdict: Verdict::parse(&r.get::<_, String>(6)?).unwrap_or(Verdict::Tp),
                note: r.get(7)?,
                by: r.get(8)?,
                at: crate::history::format_rfc3339_ms(r.get(9)?),
                rule_version: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Per rule: its verdicts across projects, and the findings without
    /// one. `current` is each loaded rule's version.
    pub fn stats(&self, current: &HashMap<&str, &str>) -> Result<Vec<RuleStats>, StoreError> {
        let mut by_rule: HashMap<String, RuleStats> = HashMap::new();
        let mut projects: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
        let mut query = self.conn.prepare(
            "SELECT f.rule, f.project, v.verdict, v.rule_version
             FROM findings f LEFT JOIN verdicts v ON v.project = f.project AND v.id = f.id",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let rule: String = row.get(0)?;
            let project: String = row.get(1)?;
            let verdict: Option<String> = row.get(2)?;
            let version: Option<String> = row.get(3)?;
            let stats = by_rule.entry(rule.clone()).or_insert_with(|| RuleStats {
                rule: rule.clone(),
                ..RuleStats::default()
            });
            let Some(verdict) = verdict.as_deref().and_then(Verdict::parse) else {
                stats.unjudged += 1;
                continue;
            };
            match verdict {
                Verdict::Tp => stats.tp += 1,
                Verdict::Fp => stats.fp += 1,
                Verdict::Wontfix => stats.wontfix += 1,
            }
            if current
                .get(rule.as_str())
                .is_some_and(|now| Some(*now) != version.as_deref())
            {
                stats.older += 1;
            }
            projects.entry(rule).or_default().insert(project);
        }
        let mut out: Vec<RuleStats> = by_rule
            .into_values()
            .map(|mut stats| {
                stats.projects = projects.get(&stats.rule).map_or(0, |p| p.len());
                let judged = stats.tp + stats.fp;
                stats.precision = (judged > 0).then_some(stats.tp as f64 / judged as f64);
                stats
            })
            .collect();
        out.sort_by(|a, b| {
            (b.tp + b.fp + b.wontfix)
                .cmp(&(a.tp + a.fp + a.wontfix))
                .then_with(|| a.rule.cmp(&b.rule))
        });
        Ok(out)
    }
}

fn migrate(conn: &mut Connection, found: i64) -> rusqlite::Result<()> {
    const MIGRATIONS: &[fn(&Transaction<'_>) -> rusqlite::Result<()>] = &[v1_findings_and_verdicts];
    for (version, apply) in (1..).zip(MIGRATIONS).filter(|(v, _)| *v > found) {
        let tx = conn.transaction()?;
        apply(&tx)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

/// v1: where sweeps reported each finding, and the verdicts on them.
fn v1_findings_and_verdicts(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS findings (
             project      TEXT NOT NULL,
             id           TEXT NOT NULL,
             rule         TEXT NOT NULL,
             rule_version TEXT NOT NULL,
             file         TEXT NOT NULL,
             line         INTEGER NOT NULL,
             function     TEXT,
             last_seen    INTEGER NOT NULL,
             PRIMARY KEY (project, id)
         );
         CREATE INDEX IF NOT EXISTS idx_findings_rule ON findings(rule);
         CREATE TABLE IF NOT EXISTS verdicts (
             project      TEXT NOT NULL,
             id           TEXT NOT NULL,
             verdict      TEXT NOT NULL CHECK (verdict IN ('tp', 'fp', 'wontfix')),
             note         TEXT,
             judged_by    TEXT NOT NULL,
             judged_at    INTEGER NOT NULL,
             rule_version TEXT NOT NULL,
             PRIMARY KEY (project, id)
         );",
    )
}
