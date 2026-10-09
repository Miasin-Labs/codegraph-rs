//! `codegraph findings …` — verdicts on rule findings
//! ([`codegraph::analyze::rules::verdicts`]).

use codegraph::analyze::rules::verdicts::{self, Verdict};
use codegraph::analyze::rules::{RuleSet, saved_rule_texts};
use codegraph::directory::is_initialized;

use super::{
    FindingsCommands,
    bold,
    dim,
    green,
    info,
    print_json,
    process,
    resolve_project_path,
    success,
    white,
    yellow,
};

pub(crate) fn cmd_findings(command: FindingsCommands, json: bool) {
    let result = match command {
        FindingsCommands::Judge {
            id,
            verdict,
            note,
            by,
            path,
        } => cmd_judge(&id, &verdict, note.as_deref(), by, path.as_deref(), json),
        FindingsCommands::List { rule, verdict } => {
            cmd_list(rule.as_deref(), verdict.as_deref(), json)
        }
        FindingsCommands::Stats => cmd_stats(json),
    };
    if let Err(message) = result {
        eprintln!("error: {message}");
        process::exit(1);
    }
}

fn parse_verdict(text: &str) -> Result<Verdict, String> {
    Verdict::parse(text).ok_or_else(|| format!("verdict `{text}`: one of tp, fp, wontfix"))
}

fn cmd_judge(
    id: &str,
    verdict: &str,
    note: Option<&str>,
    by: Option<String>,
    path: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let verdict = parse_verdict(verdict)?;
    let by = by
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "unknown".to_string());
    let root = resolve_project_path(path);
    let row = verdicts::judge(&root, id, verdict, note, &by)?;
    if json {
        return print_json(&row);
    }
    success(&format!(
        "{} {} {} {}",
        row.verdict.as_str(),
        row.id,
        row.rule,
        location(&row.file, row.line, row.function.as_deref())
    ));
    Ok(())
}

fn location(file: &str, line: u32, function: Option<&str>) -> String {
    format!(
        "{}{}",
        white(&format!("{file}:{line}")),
        function
            .map(|f| dim(&format!(" (in {f})")))
            .unwrap_or_default()
    )
}

fn verdict_label(verdict: Verdict) -> String {
    let text = format!("{:<7}", verdict.as_str());
    match verdict {
        Verdict::Tp => green(&text),
        Verdict::Fp | Verdict::Wontfix => yellow(&text),
    }
}

fn cmd_list(rule: Option<&str>, verdict: Option<&str>, json: bool) -> Result<(), String> {
    let verdict = verdict.map(parse_verdict).transpose()?;
    let rows = verdicts::list(rule, verdict)?;
    if json {
        return print_json(&rows);
    }
    if rows.is_empty() {
        info(
            "No verdicts yet (judge a finding with `codegraph findings judge <id> tp|fp|wontfix`)",
        );
        return Ok(());
    }
    let mut project = None;
    for row in &rows {
        if project != Some(&row.project) {
            println!("{}", bold(&format!("\n{}", row.project)));
            project = Some(&row.project);
        }
        println!(
            "  {} {} {} {}",
            verdict_label(row.verdict),
            dim(&row.id),
            yellow(&row.rule),
            location(&row.file, row.line, row.function.as_deref())
        );
        println!(
            "          {}",
            dim(&format!(
                "{} by {}{}",
                &row.at[..10],
                row.by,
                row.note
                    .as_deref()
                    .map(|note| format!(": {note}"))
                    .unwrap_or_default()
            ))
        );
    }
    println!();
    Ok(())
}

/// The built-in rules and the saved rules of the project here, for their
/// provenance and current versions.
fn known_rules() -> RuleSet {
    let root = resolve_project_path(None);
    let saved = if is_initialized(&root) {
        saved_rule_texts(&root)
    } else {
        Vec::new()
    };
    let mut rules = RuleSet::load(&[], &[], true);
    rules.add_shadowed(&saved);
    rules
}

fn cmd_stats(json: bool) -> Result<(), String> {
    let stats = verdicts::stats(&known_rules())?;
    if json {
        return print_json(&stats);
    }
    if stats.is_empty() {
        info("No findings recorded yet (`codegraph analyze rules` records them)");
        return Ok(());
    }
    println!(
        "{}",
        bold("\nRule precision from verdicts (tp / (tp + fp))\n")
    );
    for row in &stats {
        let precision = row
            .precision
            .map_or("-".to_string(), |p| format!("{:.0}%", p * 100.0));
        println!(
            "  {}  {}  {}",
            bold(&format!("{precision:>4}")),
            yellow(&row.rule),
            dim(&format!(
                "{} tp, {} fp, {} wontfix in {} project{}; {} unjudged",
                row.tp,
                row.fp,
                row.wontfix,
                row.projects,
                if row.projects == 1 { "" } else { "s" },
                row.unjudged
            ))
        );
        if row.older > 0 {
            println!(
                "        {}",
                dim(&format!(
                    "{} verdicts are on an older version of the rule",
                    row.older
                ))
            );
        }
        if let Some(provenance) = &row.provenance {
            println!("        {}", dim(&format!("from: {provenance}")));
        }
    }
    println!();
    Ok(())
}
