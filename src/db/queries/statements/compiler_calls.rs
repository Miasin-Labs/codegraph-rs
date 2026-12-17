//! Calls a compiler or a semantic indexer resolved, written over the name rules' call edges.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};

use super::QueryBuilder;
use crate::error::Result;

/// One call a semantic tool resolved: the call at `path:line` runs the function named `target`
/// defined at `target_path:target_line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerCall {
    pub path: String,
    pub line: u32,
    /// The callee's own name (`query` of `codegraph::sql::query`).
    pub target: String,
    pub target_path: String,
    pub target_line: u32,
}

/// Who resolved a set of [`CompilerCall`]s, which decides how far they overrule the name rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallSource {
    /// rustc's MIR: every call of a line, so the line's call edges become exactly these.
    Rustc,
    /// A SCIP indexer: references, not only calls, so a target settles only a call the index
    /// recorded by that name on that line, and never overrules rustc.
    Scip,
}

impl CallSource {
    fn resolved_by(self) -> &'static str {
        match self {
            CallSource::Rustc => "rustc",
            CallSource::Scip => "scip",
        }
    }
}

/// What [`QueryBuilder::apply_compiler_calls`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompilerCallsApplied {
    /// Call lines whose edges are now the tool's.
    pub lines: usize,
    pub edges_added: usize,
    /// Name-rule edges the tool contradicted.
    pub edges_removed: usize,
    pub unresolved_cleared: usize,
}

/// How far a tool's definition line may sit from the node's start (attributes, doc comments).
const TARGET_LINE_SLACK: u32 = 3;

impl QueryBuilder {
    /// Settle the call edges of each line in `calls` by what `source` resolved: the innermost
    /// fn holding the line calls the targets named there (edges marked `resolvedBy` rustc or
    /// scip, provenance `compiler`), a name-rule edge the tool contradicts goes, and the line's
    /// unresolved references to those names are settled. Lines whose caller or targets the
    /// index does not hold are left as they are.
    pub fn apply_compiler_calls(
        &self,
        calls: &[CompilerCall],
        source: CallSource,
    ) -> Result<CompilerCallsApplied> {
        let mut by_line: BTreeMap<(&str, u32), Vec<&CompilerCall>> = BTreeMap::new();
        for call in calls {
            by_line
                .entry((call.path.as_str(), call.line))
                .or_default()
                .push(call);
        }
        let resolved_by = source.resolved_by();
        let mut applied = CompilerCallsApplied::default();
        self.db.transaction(|| {
            let conn = self.db.conn();
            let mut caller_stmt = conn.prepare_cached(
                "SELECT id FROM nodes WHERE file_path = ?1 AND kind IN ('function', 'method')
                   AND start_line <= ?2 AND end_line >= ?2
                 ORDER BY start_line DESC, end_line ASC LIMIT 1",
            )?;
            let mut target_stmt = conn.prepare_cached(
                "SELECT id FROM nodes WHERE file_path = ?1 AND name = ?2
                   AND kind IN ('function', 'method') AND start_line BETWEEN ?3 AND ?4
                 ORDER BY abs(start_line - ?5), start_line LIMIT 1",
            )?;
            let mut existing_stmt = conn.prepare_cached(
                "SELECT e.id, e.target, t.name, e.provenance IS 'compiler'
                 FROM edges e JOIN nodes t ON t.id = e.target
                 WHERE e.source = ?1 AND e.kind = 'calls' AND e.line = ?2
                   AND json_extract(e.metadata, '$.synthesizedBy') IS NULL",
            )?;
            let mut unresolved_stmt = conn.prepare_cached(
                "SELECT count(*) FROM unresolved_refs WHERE from_node_id = ?1 AND line = ?2
                   AND reference_kind = 'calls'
                   AND (reference_name = ?3 OR reference_name LIKE '%.' || ?3
                        OR reference_name LIKE '%::' || ?3)",
            )?;
            let mut delete_edge = conn.prepare_cached("DELETE FROM edges WHERE id = ?1")?;
            let mut mark_edge = conn.prepare_cached(
                "UPDATE edges SET provenance = 'compiler',
                   metadata = json_set(COALESCE(metadata, '{}'), '$.confidence', 1.0,
                                       '$.resolvedBy', ?2)
                 WHERE id = ?1",
            )?;
            let mut insert_edge = conn.prepare_cached(
                "INSERT OR IGNORE INTO edges (source, target, kind, metadata, line, col, provenance)
                 VALUES (?1, ?2, 'calls', json_object('confidence', 1.0, 'resolvedBy', ?4), ?3,
                         NULL, 'compiler')",
            )?;
            let mut clear_unresolved = conn.prepare_cached(
                "DELETE FROM unresolved_refs WHERE from_node_id = ?1 AND line = ?2
                   AND reference_kind = 'calls'
                   AND (reference_name = ?3 OR reference_name LIKE '%.' || ?3
                        OR reference_name LIKE '%::' || ?3)",
            )?;

            for ((path, line), line_calls) in &by_line {
                let Some(caller): Option<String> = caller_stmt
                    .query_row(params![path, line], |row| row.get(0))
                    .optional()?
                else {
                    continue;
                };
                let mut targets: Vec<(String, &str)> = Vec::new();
                for call in line_calls {
                    let found: Option<String> = target_stmt
                        .query_row(
                            params![
                                call.target_path,
                                call.target,
                                call.target_line.saturating_sub(TARGET_LINE_SLACK),
                                call.target_line + TARGET_LINE_SLACK,
                                call.target_line,
                            ],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if let Some(id) = found
                        && !targets.iter().any(|(known, _)| *known == id)
                    {
                        targets.push((id, call.target.as_str()));
                    }
                }
                let existing: Vec<(i64, String, String, bool)> = existing_stmt
                    .query_map(params![caller, line], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<std::result::Result<_, _>>()?;
                if source == CallSource::Scip {
                    // Only a call the index saw by that name, not already settled by rustc.
                    let mut kept = Vec::new();
                    for (target, name) in targets {
                        let settled = existing
                            .iter()
                            .any(|(_, _, have, compiler)| *compiler && have == name);
                        let named_edge = existing.iter().any(|(_, _, have, _)| have == name);
                        let named_ref = unresolved_stmt
                            .query_row(params![caller, line, name], |row| row.get::<_, i64>(0))?
                            > 0;
                        if !settled && (named_edge || named_ref) {
                            kept.push((target, name));
                        }
                    }
                    targets = kept;
                }
                if targets.is_empty() {
                    continue;
                }
                applied.lines += 1;
                for (id, target, name, compiler) in &existing {
                    let contradicts = match source {
                        CallSource::Rustc => true,
                        // A SCIP target speaks for its own name only.
                        CallSource::Scip => {
                            !compiler && targets.iter().any(|(_, wanted)| wanted == name)
                        }
                    };
                    if targets.iter().any(|(wanted, _)| wanted == target) {
                        mark_edge.execute(params![id, resolved_by])?;
                    } else if contradicts {
                        applied.edges_removed += delete_edge.execute(params![id])?;
                    }
                }
                for (target, name) in &targets {
                    if !existing.iter().any(|(_, have, _, _)| have == target) {
                        applied.edges_added +=
                            insert_edge.execute(params![caller, target, line, resolved_by])?;
                    }
                    applied.unresolved_cleared +=
                        clear_unresolved.execute(params![caller, line, name])?;
                }
            }
            Ok(())
        })?;
        Ok(applied)
    }
}
