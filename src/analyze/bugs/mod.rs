//! `codegraph analyze bugs`: logic-bug detectors over the index and the
//! sources, beyond what a call graph shows.
//!
//! Two families, both reported as [`Finding`]s:
//!
//! - **Deviance** ([`deviance`]): beliefs mined from the code itself, after
//!   Engler et al., "Bugs as Deviant Behavior" — what most call sites of a
//!   function do with its result, which calls usually accompany it, what
//!   most arms of a `match` do. A site that departs from a strong belief is a
//!   likely bug, with the agreeing sites as evidence. No spec needed.
//! - **Lint** ([`lint`]): classic bug shapes read from the syntax, per
//!   language rule tables — a loop whose condition nothing in its body can
//!   change, branches with identical bodies, stores overwritten before any
//!   read, comparisons of a value with itself, constant conditions.
//!
//! - **Rule** (`crate::analyze::rules`): YAML rules — weggli patterns and
//!   tree-sitter queries with semantic predicates — run by
//!   `codegraph analyze rules`; their findings share this type so ranking
//!   and review packets work the same.
//! - **Compiler** ([`compiler`]): rustc's and clippy's type-aware lints
//!   (a curated, bug-oriented set) from `cargo clippy`, ranked by whether a
//!   request handler reaches them. Opt-in (`--detector compiler`): it builds
//!   the project.
//!
//! Both build on what is precise: resolved call edges from the index (a
//! caller, a callee, and the line and column of each call site — every
//! language the indexer resolves) and tree-sitter syntax re-parsed per file.
//! The analysis crate's IR carries no lines, `match` or `break`, so it is not
//! used here.

pub mod compiler;
mod deviance;
mod lint;
mod project;
pub(crate) mod reach;
mod review;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

pub use compiler::{CompilerState, CompilerStatus};
pub(crate) use deviance::ecosystem;
pub use project::{CallSite, FnSpan, LibraryCall, Project, RouteHandler};
pub use review::{ReviewPacket, review_packets};
use serde::{Deserialize, Serialize};

use crate::codegraph::CodeGraph;
use crate::resolution::line_index::LineStarts;

/// Which detector family found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Detector {
    Deviance,
    Lint,
    /// A YAML rule (`codegraph analyze rules`).
    Rule,
    /// A rustc or clippy lint (`--detector compiler`; opt-in).
    Compiler,
    /// Undefined behaviour Miri reported on a real execution
    /// (`codegraph analyze miri`).
    Miri,
    /// A CodeQL query result (`codegraph analyze codeql`, `--detector
    /// codeql`; opt-in: it runs the CodeQL CLI).
    #[serde(rename = "codeql")]
    CodeQL,
}

/// A place that supports (or contradicts) a finding: another call site that
/// uses the result, the sibling arms of a match, the store that is lost.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    pub file: String,
    pub line: u32,
    pub note: String,
}

/// One suspected bug.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub detector: Detector,
    /// Stable id of the rule (`result-discarded`, `loop-no-progress`, a
    /// YAML rule's `id`…).
    pub rule: Cow<'static, str>,
    pub file: String,
    pub line: u32,
    pub col: u32,
    /// The enclosing function or method (qualified name), when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    pub message: String,
    /// How strongly the code's own behaviour backs the finding, 0..=1
    /// (deviance: the belief's agreement; lint: the rule's precision class).
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// A rule finding's stable id ([`crate::analyze::rules::verdicts`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The verdict on it, when it has been judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<crate::analyze::rules::verdicts::Verdict>,
}

/// What to run and what to report.
#[derive(Debug, Clone, Default)]
pub struct BugsOptions {
    /// Run only these detector families (all when empty).
    pub detectors: Vec<Detector>,
    /// Report only findings in these files (project-relative), e.g. the
    /// files changed since a git base. Beliefs are still learned from the
    /// whole project.
    pub only_files: Option<Vec<String>>,
    /// Include findings inside test code.
    pub include_tests: bool,
    /// Time the taint rules' pass may take (a default when `None`); spent,
    /// it reports what it found and says the rest was not followed.
    pub taint_budget: Option<std::time::Duration>,
    /// How long the compiler detector waits for `cargo clippy`
    /// ([`compiler::DEFAULT_WAIT`] when `None`); a run still going is picked
    /// up by the next call.
    pub compiler_wait: Option<std::time::Duration>,
    /// Taint follows calls into dependency shards through their summaries
    /// (`None`: library models only). The CLI may build a missing
    /// summary; MCP only reads.
    pub dependency_summaries: Option<crate::deps::summaries::compose::Access>,
    /// The CodeQL detector's languages, suites and wait (defaults when
    /// `None`); it runs only when [`Detector::CodeQL`] is named.
    pub codeql: Option<crate::analyze::codeql::CodeqlOptions>,
}

/// Result of [`bugs_report`].
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BugsReport {
    pub files_scanned: usize,
    pub functions: usize,
    pub call_sites: usize,
    /// Most confident first.
    pub findings: Vec<Finding>,
    /// Findings left out by `top`.
    pub findings_omitted: usize,
    /// Findings left out because they were judged `fp` or `wontfix`.
    pub hidden: usize,
    /// Findings per rule (before `top`).
    pub by_rule: BTreeMap<String, usize>,
    /// Files not analysed, by reason (unsupported language, unreadable…).
    pub skipped: BTreeMap<String, usize>,
    pub note: String,
    /// The compiler run behind the compiler findings, when that detector
    /// ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiler: Option<CompilerStatus>,
    /// The CodeQL run behind the `codeql::` findings, when that detector
    /// ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codeql: Option<crate::analyze::codeql::CodeqlStatus>,
    /// Rule descriptors known beyond the rule ids (CodeQL's query
    /// metadata, YAML rules' tags), for SARIF out.
    #[serde(skip)]
    pub rule_docs: BTreeMap<String, crate::analyze::sarif::write::RuleDoc>,
}

impl BugsReport {
    /// Keep the `top` most confident findings.
    pub fn limit(&mut self, top: usize) {
        let before = self.findings.len();
        self.findings.truncate(top);
        self.findings_omitted = before - self.findings.len();
    }
}

/// Run the detectors over the project indexed at `project_root`.
pub fn bugs_report(
    cg: &CodeGraph,
    project_root: &Path,
    options: &BugsOptions,
) -> Result<BugsReport, String> {
    bugs_report_with(cg, project_root, options, None)
}

/// [`bugs_report`], checking the project's library calls against
/// `beliefs` too (ecosystem beliefs mined from the cargo cache by
/// `codegraph deps beliefs build`) when given and deviance is selected.
pub fn bugs_report_with(
    cg: &CodeGraph,
    project_root: &Path,
    options: &BugsOptions,
    beliefs: Option<&crate::deps::beliefs::LoadedBeliefs>,
) -> Result<BugsReport, String> {
    let mut project = Project::load(cg, project_root)?;
    let (mut findings, extras) = detect_all(&mut project, options);
    let mut note = String::from(
        "Deviance findings are departures from what the rest of the code does, with the \
         agreeing sites as evidence; lint findings are syntactic bug shapes. Both are leads to \
         confirm by reading the code (`codegraph analyze review`), not proofs.",
    );
    let deviance = options.detectors.is_empty() || options.detectors.contains(&Detector::Deviance);
    if let Some(beliefs) = beliefs.filter(|_| deviance) {
        let (mut departures, applied) = ecosystem::detect(cg, &mut project, beliefs)?;
        retain_selected(&mut project, &mut departures, options);
        findings.extend(departures);
        rank(&mut findings);
        note.push_str(&format!(
            " Ecosystem findings (`ecosystem-*`) depart from {} beliefs mined from {} crates of \
             the cargo cache ({} library call sites here{}).",
            beliefs.set.beliefs.len(),
            beliefs.set.crates,
            applied.sites,
            if applied.partial {
                "; the toolchain pass ran out of time"
            } else {
                ""
            },
        ));
    }
    let mut report = report(&project, project.files_parsed(), findings, &note);
    report.rule_docs = extras.rule_docs;
    if let Some(codeql) = extras.codeql {
        report.note.push_str(
            " CodeQL findings (`codeql::…`) are CodeQL query results mapped onto the graph \
             (enclosing function, taint path as evidence, reachability from entry points); \
             ",
        );
        report.note.push_str(&codeql.summary());
        report.note.push('.');
        report.codeql = Some(codeql);
    }
    if let Some(compiler) = extras.compiler {
        report.note.push_str(
            " Compiler findings are rustc/clippy lints; the ones that are bugs only on \
             untrusted input rank by how close a request handler (or a library's public API) \
             is, with the call path as evidence. ",
        );
        report.note.push_str(&compiler.summary());
        report.note.push('.');
        report.compiler = Some(compiler);
    }
    Ok(report)
}

/// A report of `findings` (already filtered and ranked) over `project`.
pub(crate) fn report(
    project: &Project,
    files_scanned: usize,
    findings: Vec<Finding>,
    note: &str,
) -> BugsReport {
    let mut by_rule = BTreeMap::new();
    for finding in &findings {
        *by_rule.entry(finding.rule.to_string()).or_default() += 1;
    }
    BugsReport {
        files_scanned,
        functions: project.function_count(),
        call_sites: project.call_sites().len(),
        findings,
        findings_omitted: 0,
        hidden: 0,
        by_rule,
        skipped: project.skipped().clone(),
        note: note.to_string(),
        compiler: None,
        codeql: None,
        rule_docs: BTreeMap::new(),
    }
}

/// Which findings to turn into review packets.
#[derive(Debug, Clone, Default)]
pub struct ReviewSelection {
    /// Only this rule.
    pub rule: Option<String>,
    /// Only findings at this file (project-relative), and line when given.
    pub at: Option<(String, Option<u32>)>,
    /// At most this many packets, most confident first.
    pub top: usize,
}

/// Run the detectors (and `rules`, when given) and build a
/// [`ReviewPacket`] for each selected finding.
pub fn bugs_review(
    cg: &CodeGraph,
    project_root: &Path,
    options: &BugsOptions,
    selection: &ReviewSelection,
    rules: Option<&crate::analyze::rules::RuleSet>,
) -> Result<Vec<ReviewPacket>, String> {
    bugs_review_with(cg, project_root, options, selection, rules, None)
}

/// [`bugs_review`], with the ecosystem beliefs' findings among those
/// reviewed (see [`bugs_report_with`]).
pub fn bugs_review_with(
    cg: &CodeGraph,
    project_root: &Path,
    options: &BugsOptions,
    selection: &ReviewSelection,
    rules: Option<&crate::analyze::rules::RuleSet>,
    beliefs: Option<&crate::deps::beliefs::LoadedBeliefs>,
) -> Result<Vec<ReviewPacket>, String> {
    let mut project = Project::load(cg, project_root)?;
    let (mut findings, extras) = detect_all(&mut project, options);
    let mut docs = extras.rule_docs;
    let deviance = options.detectors.is_empty() || options.detectors.contains(&Detector::Deviance);
    if let Some(beliefs) = beliefs.filter(|_| deviance) {
        let (mut departures, _) = ecosystem::detect(cg, &mut project, beliefs)?;
        retain_selected(&mut project, &mut departures, options);
        findings.extend(departures);
        rank(&mut findings);
    }
    if let Some(rules) = rules {
        findings.extend(crate::analyze::rules::detect(
            cg,
            &mut project,
            rules,
            options,
        )?);
        docs.extend(crate::analyze::rules::rule_docs(rules));
    }
    // A CodeQL result and a rule finding at one place and class are one
    // finding, both engines as evidence.
    crate::analyze::codeql::merge_corroborated(&mut findings, &classes_of(&docs));
    // UB the last `analyze miri` run proved: reviewed first (they are
    // proofs), and shown beside the static findings in their functions.
    let miri = crate::analyze::miri::saved_findings(project_root);
    let wants_miri = options.detectors.is_empty() || options.detectors.contains(&Detector::Miri);
    if wants_miri && !miri.is_empty() {
        let mut proven = miri.clone();
        retain_selected(&mut project, &mut proven, options);
        findings.extend(proven);
    }
    rank(&mut findings);
    findings.retain(|finding| {
        selection
            .rule
            .as_deref()
            .is_none_or(|rule| finding.rule == rule)
            && selection.at.as_ref().is_none_or(|(file, line)| {
                &finding.file == file && line.is_none_or(|line| finding.line == line)
            })
    });
    findings.truncate(selection.top.max(1));
    let mut packets = review_packets(&mut project, &findings, &|finding| {
        let mut questions = compiler::review_questions(finding);
        questions.extend(crate::analyze::codeql::review_questions(finding));
        if let Some(rules) = rules {
            questions.extend(crate::analyze::rules::review_questions(rules, finding));
        }
        questions
    });
    for packet in &mut packets {
        packet.confirmed_by = review::confirmations(&project, &packet.finding, &miri);
    }
    Ok(packets)
}

/// The selected detectors' findings, filtered by `options`, most confident
/// first.
pub(crate) fn detect(project: &mut Project, options: &BugsOptions) -> Vec<Finding> {
    detect_all(project, options).0
}

/// What the opt-in detectors report beside their findings.
#[derive(Default)]
pub(crate) struct DetectExtras {
    pub compiler: Option<CompilerStatus>,
    pub codeql: Option<crate::analyze::codeql::CodeqlStatus>,
    pub rule_docs: BTreeMap<String, crate::analyze::sarif::write::RuleDoc>,
}

/// Rule id → the CWEs its descriptor's tags name.
pub(crate) fn classes_of(
    docs: &BTreeMap<String, crate::analyze::sarif::write::RuleDoc>,
) -> BTreeMap<String, Vec<String>> {
    docs.iter()
        .map(|(id, doc)| {
            (
                id.clone(),
                crate::analyze::sarif::cwes_of_tags(doc.tags.iter().map(String::as_str)),
            )
        })
        .filter(|(_, cwes)| !cwes.is_empty())
        .collect()
}

/// [`detect`], plus where the compiler and CodeQL runs stand when those
/// families were asked for.
pub(crate) fn detect_all(
    project: &mut Project,
    options: &BugsOptions,
) -> (Vec<Finding>, DetectExtras) {
    // `Rule` findings come from the rules engine: asking for only those
    // runs neither family here. The compiler family builds the project, so
    // it runs only when named.
    let wants = |detector| options.detectors.is_empty() || options.detectors.contains(&detector);
    let mut findings = Vec::new();
    if wants(Detector::Deviance) {
        findings.extend(deviance::detect(project));
    }
    if wants(Detector::Lint) {
        findings.extend(lint::detect(project));
    }
    let mut extras = DetectExtras::default();
    if options.detectors.contains(&Detector::Compiler) {
        let (found, compiler) = compiler::detect(project, options);
        findings.extend(found);
        extras.compiler = Some(compiler);
    }
    if options.detectors.contains(&Detector::CodeQL) {
        let codeql_options = options.codeql.clone().unwrap_or_default();
        let run = crate::analyze::codeql::detect(project, &codeql_options);
        findings.extend(run.findings);
        extras.rule_docs.extend(
            run.rules
                .iter()
                .map(|(id, meta)| (id.clone(), crate::analyze::codeql::rule_doc(id, meta))),
        );
        extras.codeql = Some(run.status);
    }
    retain_selected(project, &mut findings, options);
    rank(&mut findings);
    (findings, extras)
}

/// Keep the findings `options` selects: in `only_files`, outside test code
/// unless `include_tests`.
pub(crate) fn retain_selected(
    project: &mut Project,
    findings: &mut Vec<Finding>,
    options: &BugsOptions,
) {
    // Test items the syntax marks, and suppression comments, are read from
    // the parsed file.
    let files: HashSet<String> = findings.iter().map(|f| f.file.clone()).collect();
    let mut line_starts: HashMap<String, LineStarts> = HashMap::new();
    for file in files {
        if let Some(parsed) = project.parsed(&file) {
            line_starts.insert(file, LineStarts::new(&parsed.source));
        }
    }
    let project = &*project;
    findings.retain(|finding| {
        let suppressed = project
            .parsed_cached(&finding.file)
            .zip(line_starts.get(&finding.file))
            .is_some_and(|(parsed, starts)| {
                suppressed_at(&parsed.source, starts, finding.line, &finding.rule)
            });
        if suppressed {
            return false;
        }
        options
            .only_files
            .as_ref()
            .is_none_or(|files| files.iter().any(|file| file == &finding.file))
            && (options.include_tests || !project.is_test_location(finding))
    });
}

/// Whether `line` (1-based) or the line above it carries a suppression
/// comment for `rule`: `codegraph: ignore <rule-id>[, <rule-id>…]`, followed
/// by the reason (`// codegraph: ignore rust-http-client-follows-redirects —
/// the providers' downloads redirect`). The comment syntax is the
/// language's own; only the marker is read.
fn suppressed_at(source: &str, starts: &LineStarts, line: u32, rule: &str) -> bool {
    const MARKER: &str = "codegraph: ignore";
    [line.saturating_sub(1), line]
        .into_iter()
        .filter(|&at| at > 0)
        .any(|at| {
            let start = starts.line_start(at).min(source.len());
            let end = starts
                .line_start(at + 1)
                .saturating_sub(1)
                .min(source.len());
            let Some(text) = source.get(start..end.max(start)) else {
                return false;
            };
            text.match_indices(MARKER).any(|(i, _)| {
                text[i + MARKER.len()..]
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|word| !word.is_empty())
                    .take_while(|word| {
                        // `clippy::indexing_slicing` is one id.
                        word.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
                    })
                    .any(|word| word == rule)
            })
        })
}

/// Most confident first, then by place.
pub(crate) fn rank(findings: &mut [Finding]) {
    findings.sort_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then_with(|| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)))
            .then_with(|| a.rule.cmp(&b.rule))
    });
}

#[cfg(test)]
mod suppression_tests {
    use super::*;

    #[test]
    fn a_suppression_comment_names_the_rule_on_its_line_or_the_line_above() {
        let source = "fn a() {\n\
                      // codegraph: ignore rule-a, rule-b — both are fine here\n\
                      call();\n\
                      other(); // codegraph: ignore rule-c\n\
                      last();\n}\n";
        let starts = LineStarts::new(source);
        let at = |line, rule| suppressed_at(source, &starts, line, rule);
        assert!(at(3, "rule-a") && at(3, "rule-b"));
        assert!(!at(3, "rule-c"), "another rule stays reported");
        assert!(at(4, "rule-c"), "a trailing comment covers its own line");
        assert!(!at(5, "rule-a"), "only the next line is covered");
        assert!(!at(3, "rule"), "ids match whole");
        assert!(!at(99, "rule-a"), "past the end");

        let source = "fn b(v: &[u8]) -> u8 {\n\
                      // codegraph: ignore clippy::indexing_slicing — checked by the caller\n\
                      v[3]\n}\n";
        let starts = LineStarts::new(source);
        assert!(suppressed_at(
            source,
            &starts,
            3,
            "clippy::indexing_slicing"
        ));
        assert!(!suppressed_at(source, &starts, 3, "clippy::unwrap_used"));
    }
}
