use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use codegraph::analyze::bugs::{
    BugsOptions,
    BugsReport,
    CompilerState,
    CompilerStatus,
    Detector,
    ReviewPacket,
    ReviewSelection,
    bugs_report_with,
    bugs_review_with,
};
use codegraph::analyze::codeql::{CodeqlOptions, CodeqlState, CodeqlStatus};
use codegraph::analyze::rules::{
    CheckReport,
    RuleSet,
    ScoreOptions,
    ScoreReport,
    check_rules,
    collect_rule_texts,
    rule_docs,
    rules_report,
    saved_rule_texts,
    score_rules,
    verdicts,
};
use codegraph::analyze::sarif::write::{ToolInfo, to_sarif};

use super::{
    CodeGraph,
    OpenOptions,
    analysis_reports,
    bold,
    cyan,
    dim,
    error_msg,
    format_number,
    green,
    info,
    is_initialized,
    print_report_json,
    process,
    red,
    resolve_project_path,
    warn,
    white,
    yellow,
};

/// codegraph analyze bugs [--base REV] [--detector deviance|lint|compiler|codeql] [--tests]
#[allow(clippy::too_many_arguments)]
pub(crate) fn cmd_analyze_bugs(
    base: Option<&str>,
    detectors: &[String],
    waits: Waits<'_>,
    include_tests: bool,
    ecosystem: bool,
    top: Option<usize>,
    sarif: Option<&str>,
    path_arg: Option<&str>,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);

    let body = || -> Result<(), String> {
        if !is_initialized(&project_path) {
            return Err(format!(
                "CodeGraph not initialized in {}",
                project_path.display()
            ));
        }
        let options = bugs_options(&project_path, base, detectors, waits, include_tests, false)?;
        let top = findings_limit(top, json);

        let cg =
            CodeGraph::open(&project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;
        // Ecosystem beliefs, when `deps beliefs build` made them (read-only).
        let beliefs = ecosystem
            .then(|| {
                codegraph::deps::beliefs::load(
                    &codegraph::deps::DepsHome::from_env(),
                    Some(&project_path),
                )
            })
            .flatten();
        let report = bugs_report_with(&cg, &project_path, &options, beliefs.as_ref());
        cg.close();
        let mut report = report?;
        if write_sarif(&report, &project_path, sarif)? {
            return Ok(());
        }
        if let Some(top) = top {
            report.limit(top);
        }

        if json {
            return print_report_json("bugs", &report);
        }
        print_compiler_status(report.compiler.as_ref());
        print_codeql_status(report.codeql.as_ref());
        print_findings(&report, base, "Suspected bugs");
        Ok(())
    };

    if let Err(msg) = body() {
        error_msg(&format!("analyze bugs failed: {msg}"));
        process::exit(1);
    }
}

/// How many findings `analyze bugs|rules` report: `--top` when given; else
/// every finding for `--json` (a consumer filters them itself) and the 50
/// most confident for a person reading them.
pub(crate) fn findings_limit(top: Option<usize>, json: bool) -> Option<usize> {
    match top {
        None if !json => Some(50),
        top => top,
    }
}

/// `--compiler-wait` and `--codeql-wait`, as given.
#[derive(Clone, Copy, Default)]
pub(crate) struct Waits<'a> {
    pub compiler: Option<&'a str>,
    pub codeql: Option<&'a str>,
}

fn bugs_options(
    project_path: &std::path::Path,
    base: Option<&str>,
    detectors: &[String],
    waits: Waits<'_>,
    include_tests: bool,
    allow_rule: bool,
) -> Result<BugsOptions, String> {
    let detectors = detectors
        .iter()
        .map(|name| match name.as_str() {
            "deviance" => Ok(Detector::Deviance),
            "lint" => Ok(Detector::Lint),
            "compiler" => Ok(Detector::Compiler),
            "codeql" => Ok(Detector::CodeQL),
            "rule" if allow_rule => Ok(Detector::Rule),
            "miri" if allow_rule => Ok(Detector::Miri),
            "rule" => Err(
                "rule findings come from `codegraph analyze rules` (or `analyze review --rules`)"
                    .to_string(),
            ),
            other => Err(format!(
                "unknown detector \"{other}\" — known: deviance, lint, compiler, codeql{}",
                if allow_rule { ", rule, miri" } else { "" }
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let only_files = base
        .map(|base| analysis_reports::changed_files(project_path, base))
        .transpose()?;
    let compiler_wait = positive(waits.compiler, "--compiler-wait")?.map(Duration::from_secs);
    let codeql = positive(waits.codeql, "--codeql-wait")?.map(|secs| CodeqlOptions {
        wait: Duration::from_secs(secs),
        ..CodeqlOptions::default()
    });
    Ok(BugsOptions {
        detectors,
        only_files,
        include_tests,
        taint_budget: None,
        compiler_wait,
        dependency_summaries: cli_dependency_summaries(),
        codeql,
    })
}

/// The CodeQL run's state, on stderr, when that detector ran.
pub(crate) fn print_codeql_status(status: Option<&CodeqlStatus>) {
    let Some(status) = status else {
        return;
    };
    match status.state {
        CodeqlState::Complete if status.failure.is_none() && !status.stale => {
            info(&status.summary());
        }
        _ => eprintln!("{}", yellow(&status.summary())),
    }
    if let Some(failure) = status.failure.as_deref() {
        for line in failure.lines().take(16) {
            eprintln!("  {}", dim(line));
        }
    }
}

/// With `--sarif FILE`, write `report`'s findings (all of them, before
/// `--top`) as SARIF 2.1.0; `true` when that replaced the report (`-`,
/// stdout).
pub(crate) fn write_sarif(
    report: &BugsReport,
    root: &std::path::Path,
    dest: Option<&str>,
) -> Result<bool, String> {
    let Some(dest) = dest else {
        return Ok(false);
    };
    let log = to_sarif(
        &report.findings,
        root,
        &report.rule_docs,
        &ToolInfo::default(),
    );
    let text = serde_json::to_string_pretty(&log).map_err(|e| e.to_string())?;
    if dest == "-" {
        println!("{text}");
        return Ok(true);
    }
    std::fs::write(dest, text + "\n").map_err(|e| format!("cannot write {dest}: {e}"))?;
    // stderr: stdout may carry the `--json` report.
    eprintln!(
        "{}",
        dim(&format!(
            "Wrote {} finding{} as SARIF 2.1.0 to {dest}",
            report.findings.len(),
            if report.findings.len() == 1 { "" } else { "s" }
        ))
    );
    Ok(false)
}

/// The compiler run's state, on stderr, when that detector ran.
fn print_compiler_status(status: Option<&CompilerStatus>) {
    let Some(status) = status else {
        return;
    };
    match status.state {
        CompilerState::Complete if status.built() && !status.stale => {
            info(&status.summary());
        }
        _ => eprintln!("{}", yellow(&status.summary())),
    }
    if let Some(failure) = status.failure.as_deref().filter(|_| !status.built()) {
        for line in failure.lines().take(8) {
            eprintln!("  {}", dim(line));
        }
    }
}

/// `FILE` or `FILE:LINE`.
fn parse_at(at: &str) -> (String, Option<u32>) {
    match at.rsplit_once(':') {
        Some((file, line)) if line.parse::<u32>().is_ok() => (file.to_string(), line.parse().ok()),
        _ => (at.to_string(), None),
    }
}

/// codegraph analyze review [--at FILE[:LINE]] [--rule R] [--base REV] [--rules P]
#[allow(clippy::too_many_arguments)]
pub(crate) fn cmd_analyze_review(
    at: Option<&str>,
    rule: Option<String>,
    base: Option<&str>,
    detectors: &[String],
    waits: Waits<'_>,
    sources: &RuleSources,
    include_tests: bool,
    top: usize,
    path_arg: Option<&str>,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);

    let body = || -> Result<(), String> {
        if !is_initialized(&project_path) {
            return Err(format!(
                "CodeGraph not initialized in {}",
                project_path.display()
            ));
        }
        let options = bugs_options(&project_path, base, detectors, waits, include_tests, true)?;
        let rules = if sources.is_empty() {
            None
        } else {
            Some(load_rules(sources, None, true)?)
        };
        let selection = ReviewSelection {
            rule,
            at: at.map(parse_at),
            top,
        };

        let cg =
            CodeGraph::open(&project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;
        let beliefs = codegraph::deps::beliefs::load(
            &codegraph::deps::DepsHome::from_env(),
            Some(&project_path),
        );
        let packets = bugs_review_with(
            &cg,
            &project_path,
            &options,
            &selection,
            rules.as_ref(),
            beliefs.as_ref(),
        );
        cg.close();
        let packets = packets?;

        if json {
            return print_report_json("review", &packets);
        }
        if packets.is_empty() {
            info("No findings to review");
            return Ok(());
        }
        for (index, packet) in packets.iter().enumerate() {
            print_packet(index + 1, packets.len(), packet);
        }
        Ok(())
    };

    if let Err(msg) = body() {
        error_msg(&format!("analyze review failed: {msg}"));
        process::exit(1);
    }
}

fn print_packet(number: usize, total: usize, packet: &ReviewPacket) {
    let finding = &packet.finding;
    println!(
        "{}",
        bold(&format!(
            "\n── Review {number}/{total}: {} at {}:{} ({:.0}%)",
            finding.rule,
            finding.file,
            finding.line,
            finding.confidence * 100.0
        ))
    );
    if let Some(function) = &finding.function {
        println!("{}", dim(&format!("in {function}")));
    }
    println!("{}\n", finding.message);
    if let Some(snippet) = &packet.function {
        println!(
            "{}",
            white(&format!(
                "{}:{}-{}",
                snippet.file, snippet.start_line, snippet.end_line
            ))
        );
        println!("{}\n", snippet.source);
    }
    for snippet in &packet.evidence {
        println!(
            "{} {}",
            cyan(&format!("{}:{}", snippet.file, snippet.start_line)),
            dim(snippet.note.as_deref().unwrap_or(""))
        );
        println!("{}\n", snippet.source);
    }
    if !packet.callers.is_empty() {
        println!("{}", white("Called from:"));
        for caller in &packet.callers {
            println!(
                "  {} {}",
                caller.name,
                dim(&format!("{}:{}", caller.file, caller.line))
            );
        }
        println!();
    }
    for proof in &packet.confirmed_by {
        println!(
            "{} {} {}",
            red("Confirmed by Miri:"),
            proof.rule,
            dim(&format!("at {}:{}", proof.file, proof.line))
        );
        println!("  {}", proof.message);
        for frame in &proof.evidence {
            println!(
                "  {}",
                dim(&format!("{}:{} {}", frame.file, frame.line, frame.note))
            );
        }
        println!();
    }
    println!("{}", yellow("Decide:"));
    for question in &packet.checklist {
        println!("  {} {question}", green("□"));
    }
}

/// Where `analyze rules`/`review` read rules from.
pub(crate) struct RuleSources {
    pub paths: Vec<String>,
    /// Inline YAML; `-` is stdin.
    pub texts: Vec<String>,
    pub builtin: bool,
    /// Also the project's saved rules (`.codegraph/rules/*.yaml`).
    pub saved: bool,
}

impl RuleSources {
    fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.texts.is_empty() && !self.builtin
    }
}

/// `--score` settings.
pub(crate) struct ScoreArgs {
    pub corpus: String,
    pub sample: Option<String>,
    pub seed: String,
    pub slack: Option<String>,
    pub work: Option<String>,
    pub jobs: String,
    pub deadline: Option<String>,
    pub cursor: Option<String>,
}

/// The `(label, yaml)` texts `sources` name (stdin read once), without the
/// saved rules.
fn source_texts(sources: &RuleSources) -> Result<Vec<(String, String)>, String> {
    let mut texts = Vec::new();
    for (index, text) in sources.texts.iter().enumerate() {
        if text == "-" {
            let mut stdin = String::new();
            std::io::stdin()
                .read_to_string(&mut stdin)
                .map_err(|e| format!("cannot read rules from stdin: {e}"))?;
            texts.push(("<stdin>".to_string(), stdin));
        } else {
            texts.push((format!("<rule-text {}>", index + 1), text.clone()));
        }
    }
    let paths: Vec<PathBuf> = sources.paths.iter().map(PathBuf::from).collect();
    let (texts, errors) = collect_rule_texts(&paths, &texts, sources.builtin);
    if let Some(error) = errors.first() {
        return Err(error.to_string());
    }
    Ok(texts)
}

/// The saved rules of the project at `root`, when `sources` asks for them.
fn saved_texts(sources: &RuleSources, root: Option<&std::path::Path>) -> Vec<(String, String)> {
    match root {
        Some(root) if sources.saved => saved_rule_texts(root),
        _ => Vec::new(),
    }
}

/// The rules `sources` name, plus the saved rules of the project at
/// `root` (each shadowed by a named rule of its id). With `strict`, any
/// rule that does not load is an error listing every problem.
pub(crate) fn load_rules(
    sources: &RuleSources,
    root: Option<&std::path::Path>,
    strict: bool,
) -> Result<RuleSet, String> {
    let saved = saved_texts(sources, root);
    if sources.is_empty() && saved.is_empty() {
        return Err(
            "no rules given: pass rule files or directories (--rules), --rule-text <yaml|->, \
             or --builtin (or save rules to .codegraph/rules/ with the MCP `rules` tool)"
                .to_string(),
        );
    }
    let mut rules = RuleSet::default();
    for (label, text) in source_texts(sources)? {
        rules.add_text(&label, &text);
    }
    rules.add_shadowed(&saved);
    if strict && !rules.errors.is_empty() {
        let list: Vec<String> = rules.errors.iter().map(|e| format!("  {e}")).collect();
        return Err(format!(
            "{} rule problem{} (fix them, or run `codegraph analyze rules --check`):\n{}",
            rules.errors.len(),
            if rules.errors.len() == 1 { "" } else { "s" },
            list.join("\n")
        ));
    }
    Ok(rules)
}

/// codegraph analyze rules [RULES]... [--rules P] [--rule-text Y|-] [--builtin] [--check]
/// [--score CORPUS]
#[allow(clippy::too_many_arguments)]
pub(crate) fn cmd_analyze_rules(
    sources: &RuleSources,
    check: bool,
    score: Option<ScoreArgs>,
    base: Option<&str>,
    include_tests: bool,
    all: bool,
    top: Option<usize>,
    sarif: Option<&str>,
    path_arg: Option<&str>,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);
    let saved_root = is_initialized(&project_path).then_some(project_path.as_path());
    if check {
        let report = match load_rules(sources, saved_root, false) {
            Ok(rules) => check_rules(&rules),
            Err(msg) => {
                error_msg(&format!("analyze rules --check failed: {msg}"));
                process::exit(1);
            }
        };
        if json {
            if let Err(msg) = print_report_json("rules-check", &report) {
                error_msg(&msg);
                process::exit(1);
            }
        } else {
            print_check(&report);
        }
        if !report.ok() {
            process::exit(1);
        }
        return;
    }
    if let Some(score) = score {
        if let Err(msg) = cmd_score(sources, saved_root, &score, json) {
            error_msg(&format!("analyze rules --score failed: {msg}"));
            process::exit(1);
        }
        return;
    }

    let body = || -> Result<(), String> {
        let rules = load_rules(sources, saved_root, true)?;
        if !is_initialized(&project_path) {
            return Err(format!(
                "CodeGraph not initialized in {} (`--check` runs rule examples without an \
                 index)",
                project_path.display()
            ));
        }
        let only_files = base
            .map(|base| analysis_reports::changed_files(&project_path, base))
            .transpose()?;
        let options = BugsOptions {
            detectors: vec![Detector::Rule],
            only_files,
            include_tests,
            taint_budget: None,
            compiler_wait: None,
            dependency_summaries: cli_dependency_summaries(),
            codeql: None,
        };
        let top = findings_limit(top, json);
        let cg =
            CodeGraph::open(&project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;
        let report = rules_report(&cg, &project_path, &rules, &options);
        cg.close();
        let mut report = report?;
        if let Some(problem) = verdicts::apply(&mut report, &rules, &project_path, all) {
            warn(&problem);
        }
        report.rule_docs = rule_docs(&rules);
        if write_sarif(&report, &project_path, sarif)? {
            return Ok(());
        }
        if let Some(top) = top {
            report.limit(top);
        }
        if json {
            return print_report_json("rules", &report);
        }
        print_findings(&report, base, "Rule findings");
        Ok(())
    };
    if let Err(msg) = body() {
        error_msg(&format!("analyze rules failed: {msg}"));
        process::exit(1);
    }
}

fn positive(value: Option<&str>, flag: &str) -> Result<Option<u64>, String> {
    value
        .map(|v| {
            v.trim()
                .parse::<u64>()
                .map_err(|_| format!("{flag} takes a whole number, not `{v}`"))
        })
        .transpose()
}

/// `analyze rules --score`: stage, index and score; print per-rule verdicts.
fn cmd_score(
    sources: &RuleSources,
    saved_root: Option<&std::path::Path>,
    args: &ScoreArgs,
    json: bool,
) -> Result<(), String> {
    let texts = source_texts(sources)?;
    let saved = saved_texts(sources, saved_root);
    if texts.is_empty() && saved.is_empty() {
        return Err(
            "no rules to score: pass --rules, --rule-text or --builtin (or run in a project \
             with saved rules)"
                .to_string(),
        );
    }
    let mut options = ScoreOptions::new(PathBuf::from(&args.corpus));
    options.sample = positive(args.sample.as_deref(), "--sample")?.map(|n| n as usize);
    options.seed = positive(Some(&args.seed), "--seed")?.unwrap_or(1);
    options.slack = positive(args.slack.as_deref(), "--slack")?.map(|n| n as i64);
    options.jobs = positive(Some(&args.jobs), "--jobs")?.unwrap_or(4).max(1) as usize;
    options.deadline =
        positive(args.deadline.as_deref(), "--deadline")?.map(std::time::Duration::from_secs);
    options.work = args.work.as_ref().map(PathBuf::from);
    options.cursor = args.cursor.clone();
    let quiet = json;
    let report = score_rules(&texts, &saved, &options, &|line| {
        if !quiet {
            eprintln!("  {line}");
        }
    })?;
    if json {
        let mut value = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        value["metrics"] = report.metrics.clone();
        return print_report_json("rules-score", &value);
    }
    print_score(&report);
    Ok(())
}

fn pct(value: Option<f64>) -> String {
    value.map_or("-".to_string(), |v| format!("{:.1}%", v * 100.0))
}

fn print_score(report: &ScoreReport) {
    println!(
        "{}",
        bold(&format!(
            "\nRule scores on {} ({} scoring, {} of {} units{})",
            report.corpus,
            report.scoring,
            report.units.done,
            report.units.total,
            if report.units.failed > 0 {
                format!(", {} failed", report.units.failed)
            } else {
                String::new()
            }
        ))
    );
    println!(
        "{}\n",
        dim(&format!(
            "base rate {} over {} positives; units staged in {}",
            pct(report.base_rate),
            report.positives,
            report.work
        ))
    );
    for rule in &report.rules {
        let verdict = match rule.verdict {
            codegraph::analyze::rules::score::Decision::Keep => green("KEEP   "),
            codegraph::analyze::rules::score::Decision::Discard => yellow("DISCARD"),
        };
        let counts = match (rule.fp, rule.off_fix) {
            (Some(fp), _) => format!(
                "{} findings: {} TP, {fp} FP, {} unlabeled",
                rule.findings,
                rule.tp,
                rule.unlabeled.unwrap_or(0)
            ),
            (None, off) => format!(
                "{} findings: {} TP, {} off the fix, {} not discriminating, {} background",
                rule.findings,
                rule.tp,
                off.unwrap_or(0),
                rule.not_discriminating.unwrap_or(0),
                rule.background.unwrap_or(0)
            ),
        };
        println!(
            "{verdict} {} {}",
            white(&rule.id),
            dim(&format!(
                "precision {}, recall {}",
                pct(rule.precision),
                pct(rule.recall)
            ))
        );
        println!("        {counts}");
        println!("        {}", rule.reason);
    }
    for (unit, status) in &report.failures {
        println!("{} {unit}: {status}", yellow("unit"));
    }
    if let Some(cursor) = &report.next_cursor {
        println!(
            "\n{}",
            yellow(&format!(
                "Incomplete ({} units pending): the verdicts are provisional. Resume with \
                 --cursor {cursor}",
                report.units.pending
            ))
        );
    }
    println!();
}

fn print_check(report: &CheckReport) {
    for error in &report.errors {
        println!("{} {error}", yellow("ERROR"));
    }
    for rule in &report.rules {
        let place = match rule.line {
            Some(line) => format!("{}:{line}", rule.source),
            None => rule.source.clone(),
        };
        if rule.passed {
            let bad = rule
                .examples
                .iter()
                .filter(|e| e.example.starts_with("bad"))
                .count();
            println!(
                "{} {} {}",
                green("PASS"),
                white(&rule.id),
                dim(&format!(
                    "({bad} bad, {} good; {place})",
                    rule.examples.len() - bad
                ))
            );
            continue;
        }
        println!("{} {} {}", yellow("FAIL"), white(&rule.id), dim(&place));
        if let Some(error) = &rule.error {
            println!("     {error}");
        }
        for example in rule.examples.iter().filter(|e| !e.passed) {
            let at = example
                .line
                .map(|line| format!("{}:{line}: ", rule.source))
                .unwrap_or_default();
            println!("     {at}{}", example.explain());
        }
    }
    println!(
        "\n{} passed, {} failed{}",
        report.passed,
        report.failed,
        if report.errors.is_empty() {
            String::new()
        } else {
            format!(", {} file error(s)", report.errors.len())
        }
    );
}

pub(crate) fn print_findings(report: &BugsReport, base: Option<&str>, title: &str) {
    if report.findings.is_empty() {
        info(&format!(
            "No findings across {} files and {} call sites{}{}",
            format_number(report.files_scanned as u64),
            format_number(report.call_sites as u64),
            base.map(|b| format!(" (changes since {b})"))
                .unwrap_or_default(),
            if report.hidden > 0 {
                format!(
                    "; {} judged fp or wontfix not shown (--all shows them)",
                    report.hidden
                )
            } else {
                String::new()
            }
        ));
        return;
    }
    let shown = report.findings.len();
    println!(
        "{}",
        bold(&format!(
            "\n{title}: {} of {} ({} files, {} call sites)\n",
            shown,
            shown + report.findings_omitted,
            format_number(report.files_scanned as u64),
            format_number(report.call_sites as u64)
        ))
    );
    for (index, finding) in report.findings.iter().enumerate() {
        println!(
            "{:>3}. {} {} {}",
            index + 1,
            yellow(&finding.rule),
            white(&format!("{}:{}", finding.file, finding.line)),
            dim(&format!(
                "({:.0}%{}){}",
                finding.confidence * 100.0,
                finding
                    .function
                    .as_deref()
                    .map(|f| format!(", in {f}"))
                    .unwrap_or_default(),
                finding
                    .id
                    .as_deref()
                    .map(|id| format!(" {id}"))
                    .unwrap_or_default()
            ))
        );
        if let Some(verdict) = finding.verdict {
            println!("     {}", bold(&format!("judged {}", verdict.as_str())));
        }
        println!("     {}", finding.message);
        for evidence in finding.evidence.iter().take(4) {
            println!(
                "     {} {}",
                cyan(&format!("{}:{}", evidence.file, evidence.line)),
                dim(&evidence.note)
            );
        }
        if finding.evidence.len() > 4 {
            println!(
                "     {}",
                dim(&format!("… {} more", finding.evidence.len() - 4))
            );
        }
    }
    if report.findings_omitted > 0 {
        println!(
            "{}",
            dim(&format!(
                "\n  … {} more (raise --top)",
                report.findings_omitted
            ))
        );
    }
    if report.hidden > 0 {
        println!(
            "{}",
            dim(&format!(
                "  {} judged fp or wontfix not shown (--all shows them)",
                report.hidden
            ))
        );
    }
    println!();
    info(&report.note);
}

/// The CLI's taint follows calls into dependency shards through their
/// summaries, building a missing one on first need within
/// `CODEGRAPH_DEP_SUMMARIES_BUILD_MS` (default 60 s) in all.
fn cli_dependency_summaries() -> Option<codegraph::deps::summaries::compose::Access> {
    let budget = std::env::var("CODEGRAPH_DEP_SUMMARIES_BUILD_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(60_000);
    codegraph::deps::summaries::summaries_enabled().then_some(
        codegraph::deps::summaries::compose::Access::BuildMissing(
            std::time::Duration::from_millis(budget),
        ),
    )
}
