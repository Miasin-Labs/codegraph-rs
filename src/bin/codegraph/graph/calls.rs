use codegraph::federation::{CrossCallers, Followed, ForeignSymbol, GraphSet};
use codegraph::resolution::unresolved_calls::{
    PossibleCallers,
    UnresolvedCall,
    possible_callers,
    unresolved_calls,
};

use super::{
    CodeGraph,
    HashSet,
    OpenOptions,
    SearchOptions,
    bold,
    cyan,
    dim,
    error_msg,
    info,
    is_initialized,
    process,
    resolve_project_path,
    white,
};

// =============================================================================
// callers / callees
//
// CLI parity with the MCP graph tools (codegraph_callers/callees/impact) so
// the traversal queries work in scripts, CI, and git hooks without a running
// MCP server.
// =============================================================================

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CallDirection {
    Callers,
    Callees,
}

impl CallDirection {
    fn noun(self) -> &'static str {
        match self {
            CallDirection::Callers => "callers",
            CallDirection::Callees => "callees",
        }
    }
    fn heading(self) -> &'static str {
        match self {
            CallDirection::Callers => "Callers",
            CallDirection::Callees => "Callees",
        }
    }
}

/// Is `name` an exact match for `symbol` (allowing `.`/`::` qualification)?
pub(crate) fn is_exact_symbol_match(name: &str, symbol: &str) -> bool {
    name == symbol
        || name.ends_with(&format!(".{symbol}"))
        || name.ends_with(&format!("::{symbol}"))
}

/// One distinct definition: its identifying node fields plus the ids of every
/// node that maps to it (same `(filePath, qualifiedName)`), so same-file
/// overloads stay together while same-named defs in different files stay apart.
pub(crate) struct DefinitionGroup {
    pub qualified_name: String,
    pub kind: String,
    pub file_path: String,
    pub start_line: u32,
    pub node_ids: Vec<String>,
}

/// Group matched nodes into DISTINCT DEFINITIONS — one group per
/// `(file_path, qualified_name)`. Optionally narrow to
/// a `file` path/suffix first; if the filter matches nothing, keep all groups
/// and report it via the returned `filtered_out` flag.
pub(crate) fn group_definitions(
    nodes: &[codegraph::Node],
    file_filter: Option<&str>,
) -> (Vec<DefinitionGroup>, bool) {
    let mut pool: Vec<&codegraph::Node> = nodes.iter().collect();
    let mut filtered_out = false;
    if let Some(filter) = file_filter {
        let wanted = filter.strip_prefix("./").unwrap_or(filter);
        let narrowed: Vec<&codegraph::Node> = pool
            .iter()
            .copied()
            .filter(|n| {
                n.file_path == wanted
                    || n.file_path.ends_with(wanted)
                    || n.file_path.ends_with(&format!("/{wanted}"))
            })
            .collect();
        if narrowed.is_empty() {
            filtered_out = true;
        } else {
            pool = narrowed;
        }
    }

    // Preserve first-seen order.
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, DefinitionGroup> =
        std::collections::HashMap::new();
    for n in pool {
        let key = format!("{}|{}", n.file_path, n.qualified_name);
        match groups.get_mut(&key) {
            Some(group) => group.node_ids.push(n.id.clone()),
            None => {
                order.push(key.clone());
                groups.insert(
                    key,
                    DefinitionGroup {
                        qualified_name: n.qualified_name.clone(),
                        kind: n.kind.as_str().to_string(),
                        file_path: n.file_path.clone(),
                        start_line: n.start_line,
                        node_ids: vec![n.id.clone()],
                    },
                );
            }
        }
    }
    let ordered = order
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .collect();
    (ordered, filtered_out)
}

/// codegraph callers <symbol> / codegraph callees <symbol>
pub(crate) fn cmd_call_graph(
    direction: CallDirection,
    symbol: &str,
    path_arg: Option<&str>,
    file_arg: Option<&str>,
    limit: usize,
    depth: u32,
    json: bool,
) {
    let project_path = resolve_project_path(path_arg);

    let body = || -> Result<(), String> {
        if !is_initialized(&project_path) {
            error_msg(&format!(
                "CodeGraph not initialized in {}",
                project_path.display()
            ));
            process::exit(1);
        }

        let cg =
            CodeGraph::open(&project_path, &OpenOptions::default()).map_err(|e| e.to_string())?;
        let matches = cg
            .search_nodes(
                symbol,
                Some(&SearchOptions {
                    limit: Some(50),
                    ..Default::default()
                }),
            )
            .map_err(|e| e.to_string())?;
        // A path naming a dependency or a linked project
        // (`serde_json::from_str`) is answered from that graph.
        let fed = super::federated::reader();
        if !matches
            .iter()
            .any(|m| is_exact_symbol_match(&m.node.name, symbol))
        {
            if let Some(fed) = &fed {
                let foreign = super::federated::foreign_symbols(fed, &project_path, symbol);
                if !foreign.is_empty() {
                    print_foreign_calls(direction, fed, &project_path, &foreign, limit, json)?;
                    cg.close();
                    return Ok(());
                }
            }
        }
        if matches.is_empty() {
            info(&format!("Symbol \"{symbol}\" not found"));
            cg.close();
            return Ok(());
        }

        // Which matched nodes answer for the typed symbol: exact-name matches
        // when the name exists several times, else the single top hit.
        let mut chosen: Vec<codegraph::Node> = matches
            .iter()
            .filter(|m| is_exact_symbol_match(&m.node.name, symbol) || matches.len() == 1)
            .map(|m| m.node.clone())
            .collect();
        if chosen.is_empty() {
            if let Some(first) = matches.first() {
                chosen.push(first.node.clone());
            }
        }

        let (groups, filtered_out) = group_definitions(&chosen, file_arg);
        let filter_note = if filtered_out {
            file_arg.map(|f| {
                format!(
                    "no definition of \"{symbol}\" matches file \"{f}\" — showing all definitions instead"
                )
            })
        } else {
            None
        };

        let fetch = |node_id: &str| -> Result<Vec<codegraph::NodeRef>, String> {
            match direction {
                CallDirection::Callers => cg.get_callers(node_id, Some(depth)),
                CallDirection::Callees => cg.get_callees(node_id, Some(depth)),
            }
            .map_err(|e| e.to_string())
        };

        // Collect one deduped edge set per distinct definition.
        let mut per_def: Vec<(&DefinitionGroup, Related)> = Vec::new();
        for group in &groups {
            let mut seen: HashSet<String> = HashSet::new();
            let mut related: Related = Vec::new();
            for id in &group.node_ids {
                for c in fetch(id)? {
                    if seen.insert(c.node.id.clone()) {
                        let guess = c
                            .edge
                            .guess()
                            .map(|(confidence, by)| (confidence, by.map(str::to_string)));
                        // The row this one hangs off: the callee a caller
                        // calls, the caller a callee is called by.
                        let via = match direction {
                            CallDirection::Callers => c.edge.target.clone(),
                            CallDirection::Callees => c.edge.source.clone(),
                        };
                        related.push(RelatedCall {
                            id: c.node.id.clone(),
                            via,
                            name: c.node.name.clone(),
                            kind: c.node.kind.as_str().to_string(),
                            file_path: c.node.file_path.clone(),
                            start_line: c.node.start_line,
                            line: c.edge.line,
                            guess,
                        });
                    }
                }
            }
            related.truncate(limit);
            per_def.push((group, related));
        }
        // Callers: the unresolved calls that name each definition.
        let possible: Vec<Option<PossibleCallers>> = groups
            .iter()
            .map(|group| {
                let node = chosen.iter().find(|node| {
                    group.node_ids.contains(&node.id)
                        && matches!(
                            node.kind,
                            codegraph::NodeKind::Function | codegraph::NodeKind::Method
                        )
                });
                match (direction, node) {
                    (CallDirection::Callers, Some(node)) => possible_callers(&cg, node, 5)
                        .map(|possible| (possible.count > 0).then_some(possible))
                        .map_err(|e| e.to_string()),
                    _ => Ok(None),
                }
            })
            .collect::<Result<_, String>>()?;
        // The calls of each definition that resolved to nothing.
        let unresolved: Vec<Vec<UnresolvedCall>> = groups
            .iter()
            .map(|group| match direction {
                CallDirection::Callees => {
                    unresolved_calls(&cg, &group.node_ids).map_err(|e| e.to_string())
                }
                CallDirection::Callers => Ok(Vec::new()),
            })
            .collect::<Result<_, String>>()?;
        // Callees in other graphs (dependency shards, linked projects),
        // per definition, followed into those graphs — listed after the
        // project's own.
        let externals: Vec<Vec<Followed>> = groups
            .iter()
            .map(|group| {
                if direction != CallDirection::Callees {
                    return Ok(Vec::new());
                }
                let mut seen: HashSet<(String, String)> = HashSet::new();
                let mut edges = cg
                    .get_external_edges(&group.node_ids)
                    .map_err(|e| e.to_string())?;
                edges.retain(|edge| {
                    matches!(
                        edge.kind,
                        codegraph::EdgeKind::Calls | codegraph::EdgeKind::Instantiates
                    ) && seen.insert((edge.target_graph_key.clone(), edge.target_node_id.clone()))
                });
                edges.truncate(limit);
                Ok(match &fed {
                    Some(fed) => fed.follow_all(&edges),
                    None => edges.iter().map(Followed::recorded).collect(),
                })
            })
            .collect::<Result<_, String>>()?;
        // Callers in the other projects that use this code, per definition.
        let others: Vec<Option<CrossCallers>> = groups
            .iter()
            .map(|group| {
                let fed = fed
                    .as_ref()
                    .filter(|_| direction == CallDirection::Callers)?;
                let targets: Vec<codegraph::Node> = chosen
                    .iter()
                    .filter(|node| group.node_ids.contains(&node.id))
                    .cloned()
                    .collect();
                let cross = fed.callers_across(
                    &super::federated::project_graph(&project_path),
                    &targets,
                    None,
                    limit,
                );
                (!cross.is_empty()).then_some(cross)
            })
            .collect();
        let external_json = |followed: &[Followed]| -> Vec<serde_json::Value> {
            followed
                .iter()
                .map(super::federated::followed_json)
                .collect()
        };
        let print_external = |followed: &[Followed], indent: &str| {
            if followed.is_empty() {
                return;
            }
            println!(
                "{}",
                bold(&format!("{indent}In other graphs ({}):", followed.len()))
            );
            for line in super::federated::followed_lines(followed, &format!("{indent}  ")) {
                println!("{line}");
            }
            println!();
        };
        let add_others = |obj: &mut serde_json::Value, cross: &Option<CrossCallers>| {
            if let Some(cross) = cross {
                let (groups, skipped) = super::federated::cross_callers_json(cross);
                obj["otherProjects"] = groups;
                obj["skippedProjects"] = skipped;
            }
        };
        let print_others = |cross: &Option<CrossCallers>| {
            if let Some(cross) = cross {
                super::federated::print_section(&super::federated::callers_text(
                    cross,
                    "Callers in other projects",
                ));
            }
        };

        let single = groups.len() == 1;

        if json {
            let related_json = |related: &Related| -> Vec<serde_json::Value> {
                related
                    .iter()
                    .map(|call| {
                        let mut row = serde_json::json!({
                            "name": call.name,
                            "kind": call.kind,
                            "filePath": call.file_path,
                            "startLine": call.start_line,
                        });
                        if let Some(line) = call.line {
                            row["line"] = serde_json::json!(line);
                        }
                        if depth > 1 {
                            row["id"] = serde_json::json!(call.id);
                            row["via"] = serde_json::json!(call.via);
                        }
                        if let Some((confidence, by)) = &call.guess {
                            row["confidence"] = serde_json::json!(confidence);
                            if let Some(by) = by {
                                row["resolvedBy"] = serde_json::json!(by);
                            }
                        }
                        row
                    })
                    .collect()
            };

            let mut obj = serde_json::Map::new();
            obj.insert("symbol".to_string(), serde_json::json!(symbol));
            if let Some(note) = &filter_note {
                obj.insert("note".to_string(), serde_json::json!(note));
            }
            if single {
                // Familiar flat envelope: `{ symbol, callers|callees }`.
                let related = per_def.first().map(|(_, r)| r.clone()).unwrap_or_default();
                if depth > 1 {
                    if let Some((group, _)) = per_def.first() {
                        obj.insert("ids".to_string(), serde_json::json!(group.node_ids));
                    }
                }
                obj.insert(
                    direction.noun().to_string(),
                    serde_json::Value::Array(related_json(&related)),
                );
                if let Some(calls) = unresolved.first().filter(|calls| !calls.is_empty()) {
                    obj.insert("unresolved".to_string(), unresolved_json(calls, limit));
                }
                if let Some(Some(possible)) = possible.first() {
                    obj.insert("possibleCallers".to_string(), possible_json(possible));
                }
                if let Some(external) = externals.first().filter(|edges| !edges.is_empty()) {
                    obj.insert(
                        "external".to_string(),
                        serde_json::Value::Array(external_json(external)),
                    );
                }
                if let Some(Some(cross)) = others.first() {
                    let (groups, skipped) = super::federated::cross_callers_json(cross);
                    obj.insert("otherProjects".to_string(), groups);
                    obj.insert("skippedProjects".to_string(), skipped);
                }
            } else {
                // Multiple distinct definitions: nest edges under their def so
                // attribution survives (a flat union cannot express it).
                let defs: Vec<serde_json::Value> = per_def
                    .iter()
                    .zip(&externals)
                    .zip(&others)
                    .zip(&unresolved)
                    .zip(&possible)
                    .map(
                        |(
                            ((((group, related), external), cross), unresolved_calls),
                            possible_callers,
                        )| {
                            let mut def = serde_json::json!({
                                "definition": {
                                    "ids": group.node_ids,
                                    "qualifiedName": group.qualified_name,
                                    "kind": group.kind,
                                    "filePath": group.file_path,
                                    "startLine": group.start_line,
                                },
                                direction.noun(): related_json(related),
                            });
                            if !external.is_empty() {
                                def["external"] = serde_json::Value::Array(external_json(external));
                            }
                            if !unresolved_calls.is_empty() {
                                def["unresolved"] = unresolved_json(unresolved_calls, limit);
                            }
                            if let Some(possible) = possible_callers {
                                def["possibleCallers"] = possible_json(possible);
                            }
                            add_others(&mut def, cross);
                            def
                        },
                    )
                    .collect();
                obj.insert("definitions".to_string(), serde_json::Value::Array(defs));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::Value::Object(obj))
                    .map_err(|e| e.to_string())?
            );
        } else if single {
            let related = per_def.first().map(|(_, r)| r.clone()).unwrap_or_default();
            let external = externals.first().cloned().unwrap_or_default();
            let cross = others.first().cloned().flatten();
            let unresolved_calls = unresolved.first().map_or(&[][..], Vec::as_slice);
            let possible_callers = possible.first().and_then(Option::as_ref);
            if related.is_empty()
                && external.is_empty()
                && cross.is_none()
                && unresolved_calls.is_empty()
                && possible_callers.is_none()
            {
                info(&format!("No {} found for \"{symbol}\"", direction.noun()));
            } else if related.is_empty() {
                println!();
                print_unresolved(unresolved_calls, "");
                print_possible(possible_callers, "");
                print_external(&external, "");
                print_others(&cross);
            } else {
                println!(
                    "{}",
                    bold(&format!(
                        "\n{} of \"{symbol}\" ({}):\n",
                        direction.heading(),
                        related.len()
                    ))
                );
                for call in &related {
                    let loc = if call.start_line != 0 {
                        format!(":{}", call.start_line)
                    } else {
                        String::new()
                    };
                    println!(
                        "{}{}",
                        cyan(&format!("{:<12}", call.kind)),
                        white(&call.name)
                    );
                    println!(
                        "{}",
                        dim(&format!(
                            "  {}{loc}{}",
                            call.file_path,
                            guess_note(&call.guess)
                        ))
                    );
                    println!();
                }
                print_unresolved(unresolved_calls, "");
                print_possible(possible_callers, "");
                print_external(&external, "");
                print_others(&cross);
            }
            if let Some(note) = &filter_note {
                println!("{}", dim(&format!("Note: {note}")));
            }
        } else {
            // Multiple distinct definitions: one attributed section each so a
            // consumer never mistakes one definition's edges for another's.
            println!(
                "{}",
                bold(&format!(
                    "\n{} of \"{symbol}\" — {} distinct definitions (narrow with --file):\n",
                    direction.heading(),
                    groups.len()
                ))
            );
            for (((((group, related), external), cross), unresolved_calls), possible_callers) in
                per_def
                    .iter()
                    .zip(&externals)
                    .zip(&others)
                    .zip(&unresolved)
                    .zip(&possible)
            {
                let head_loc = if group.start_line != 0 {
                    format!(":{}", group.start_line)
                } else {
                    String::new()
                };
                println!(
                    "{}",
                    bold(&format!(
                        "{} ({}) — {}{}",
                        group.qualified_name, group.kind, group.file_path, head_loc
                    ))
                );
                if related.is_empty() {
                    println!("{}", dim(&format!("  (no {})", direction.noun())));
                } else {
                    for call in related {
                        let loc = if call.start_line != 0 {
                            format!(":{}", call.start_line)
                        } else {
                            String::new()
                        };
                        println!(
                            "  {}{} {}",
                            cyan(&format!("{:<12}", call.kind)),
                            white(&call.name),
                            dim(&format!(
                                "{}{loc}{}",
                                call.file_path,
                                guess_note(&call.guess)
                            ))
                        );
                    }
                }
                println!();
                print_unresolved(unresolved_calls, "  ");
                print_possible(possible_callers.as_ref(), "  ");
                print_external(external, "  ");
                print_others(cross);
            }
            if let Some(note) = &filter_note {
                println!("{}", dim(&format!("Note: {note}")));
            }
        }

        cg.close();
        Ok(())
    };

    if let Err(msg) = body() {
        error_msg(&format!("{} failed: {msg}", direction.noun()));
        process::exit(1);
    }
}

/// ` [exact-match 0.4]` for an edge resolved by a guess, else nothing.
/// A caller or callee of the queried definition (with `--depth`, of a row
/// above it: `via`).
#[derive(Clone)]
struct RelatedCall {
    id: String,
    via: String,
    name: String,
    kind: String,
    file_path: String,
    start_line: u32,
    /// The call site's line.
    line: Option<u32>,
    /// How a guessed edge was resolved (confidence, by what).
    guess: Option<(f64, Option<String>)>,
}

type Related = Vec<RelatedCall>;

fn guess_note(guess: &Option<(f64, Option<String>)>) -> String {
    match guess {
        Some((confidence, Some(by))) => format!(" [{by} {confidence}]"),
        Some((confidence, None)) => format!(" [{confidence}]"),
        None => String::new(),
    }
}

/// The calls that resolved to nothing, one line per status.
fn print_unresolved(calls: &[UnresolvedCall], indent: &str) {
    if calls.is_empty() {
        return;
    }
    println!(
        "{}",
        bold(&format!("{indent}Unresolved calls ({}):", calls.len()))
    );
    for (status, external) in [("unknown", false), ("external", true)] {
        let entries: Vec<String> = calls
            .iter()
            .filter(|call| call.external == external)
            .map(|call| {
                let lines: Vec<String> = call.lines.iter().map(u32::to_string).collect();
                format!("{} ({})", call.name, lines.join(", "))
            })
            .collect();
        if !entries.is_empty() {
            println!(
                "{indent}  {}{}",
                cyan(&format!("{status:<10}")),
                entries.join(", ")
            );
        }
    }
    println!();
}

/// Unresolved calls elsewhere that name the definition.
fn print_possible(possible: Option<&PossibleCallers>, indent: &str) {
    let Some(possible) = possible else {
        return;
    };
    println!(
        "{}",
        bold(&format!(
            "{indent}Possible callers ({} unresolved calls name it):",
            possible.count
        ))
    );
    for site in &possible.sites {
        println!(
            "{indent}  {} {}",
            white(&site.name),
            dim(&format!("{}:{}", site.file, site.line))
        );
    }
    if possible.count > possible.sites.len() {
        println!(
            "{indent}  … +{} more",
            possible.count - possible.sites.len()
        );
    }
    println!();
}

fn possible_json(possible: &PossibleCallers) -> serde_json::Value {
    serde_json::json!({
        "count": possible.count,
        "sites": possible
            .sites
            .iter()
            .map(|site| serde_json::json!({ "name": site.name, "file": site.file, "line": site.line }))
            .collect::<Vec<_>>(),
    })
}

fn unresolved_json(calls: &[UnresolvedCall], limit: usize) -> serde_json::Value {
    calls
        .iter()
        .take(limit)
        .map(|call| {
            serde_json::json!({
                "name": call.name,
                "lines": call.lines,
                "status": if call.external { "external" } else { "unknown" },
            })
        })
        .collect()
}

/// Callers or callees of symbols that live in another graph: inside that
/// graph, and (callers) in every project that uses it.
fn print_foreign_calls(
    direction: CallDirection,
    fed: &GraphSet,
    project_path: &std::path::Path,
    foreign: &[ForeignSymbol],
    limit: usize,
    json: bool,
) -> Result<(), String> {
    let mut defs = Vec::new();
    for found in foreign {
        let traverser = found.graph.traverser();
        let refs = match direction {
            CallDirection::Callers => traverser.get_callers(&found.node.id, 1),
            CallDirection::Callees => traverser.get_callees(&found.node.id, 1),
        }
        .map_err(|e| e.to_string())?;
        let cross = (direction == CallDirection::Callers).then(|| {
            fed.callers_across(
                &found.graph.id,
                std::slice::from_ref(&found.node),
                Some(project_path),
                limit,
            )
        });
        if json {
            let mut def = serde_json::json!({
                "graph": found.graph.label,
                "definition": {
                    "qualifiedName": found.node.qualified_name,
                    "kind": found.node.kind.as_str(),
                    "filePath": found.graph.path_of(&found.node.file_path),
                    "startLine": found.node.start_line,
                },
                direction.noun(): refs.iter().take(limit).map(|r| super::federated::node_json(&r.node)).collect::<Vec<_>>(),
            });
            if let Some(cross) = &cross {
                let (groups, skipped) = super::federated::cross_callers_json(cross);
                def["otherProjects"] = groups;
                def["skippedProjects"] = skipped;
            }
            defs.push(def);
            continue;
        }
        println!(
            "{}",
            bold(&format!(
                "\n{} of {} ({}) in {} — {}:{} ({}):\n",
                direction.heading(),
                found.node.qualified_name,
                found.node.kind.as_str(),
                found.graph.label,
                found.node.file_path,
                found.node.start_line,
                refs.len()
            ))
        );
        for r in refs.iter().take(limit) {
            println!(
                "  {}{} {}",
                cyan(&format!("{:<12}", r.node.kind.as_str())),
                white(&r.node.name),
                dim(&format!(
                    "{} {}:{}",
                    found.graph.label, r.node.file_path, r.node.start_line
                ))
            );
        }
        println!();
        if let Some(cross) = &cross {
            super::federated::print_section(&super::federated::callers_text(
                cross,
                &format!("Callers in projects using {}", found.graph.label),
            ));
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "definitions": defs }))
                .map_err(|e| e.to_string())?
        );
    }
    Ok(())
}
