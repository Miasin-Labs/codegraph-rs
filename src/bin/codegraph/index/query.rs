use super::{
    CodeGraph,
    NodeKind,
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

/// codegraph query <search>
pub(crate) fn cmd_query(
    search: &str,
    path_arg: Option<&str>,
    limit: usize,
    kind: Option<&str>,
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

        // An unknown kind matches no rows: short-circuit to an empty result set.
        let (kinds, kind_invalid) = match kind {
            Some(k) => match k.parse::<NodeKind>() {
                Ok(nk) => (Some(vec![nk]), false),
                Err(_) => (None, true),
            },
            None => (None, false),
        };
        let raw_results = if kind_invalid {
            Vec::new()
        } else {
            cg.search_nodes(
                search,
                Some(&SearchOptions {
                    limit: Some(limit),
                    kinds,
                    ..Default::default()
                }),
            )
            .map_err(|e| e.to_string())?
        };

        // Mirror the MCP search down-rank so the CLI also surfaces the
        // hand-written implementation before protobuf/gRPC scaffolding
        // when both share a name. See extraction/generated-detection.
        let mut results = raw_results;
        let paths = results
            .iter()
            .map(|result| result.node.file_path.clone())
            .collect::<Vec<_>>();
        let generated = cg
            .generated_file_predicate(&paths)
            .map_err(|error| error.to_string())?;
        results.sort_by_key(|result| generated.is_generated(&result.node.file_path));

        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&results).map_err(|e| e.to_string())?
            );
        } else if results.is_empty() {
            info(&format!("No results found for \"{search}\""));
        } else {
            println!("{}", bold(&format!("\nSearch Results for \"{search}\":\n")));

            // Human display only: relevance relative to the best hit (top = 100%).
            // Raw scores stack FTS bm25 + name/kind/path bonuses and routinely
            // exceed 1.0, so an absolute percent reads as nonsense like "(11012%)".
            // JSON output keeps the raw score.
            let max_score = results.iter().map(|r| r.score).fold(f64::EPSILON, f64::max);

            for result in &results {
                let node = &result.node;
                let location = format!("{}:{}", node.file_path, node.start_line);
                let score = dim(&format!("({:.0}%)", (result.score / max_score) * 100.0));

                println!(
                    "{}{} {score}",
                    cyan(&format!("{:<12}", node.kind.as_str())),
                    white(&node.name)
                );
                println!("{}", dim(&format!("  {location}")));
                if let Some(signature) = &node.signature {
                    println!("{}", dim(&format!("  {signature}")));
                }
                if let Some(decorators) = node
                    .decorators
                    .as_ref()
                    .filter(|_| node.kind == NodeKind::Route)
                {
                    println!(
                        "{}",
                        dim(&format!("  decorators: {}", decorators.join(", ")))
                    );
                }
                println!();
            }
        }

        cg.close();
        Ok(())
    };

    if let Err(msg) = body() {
        error_msg(&format!("Search failed: {msg}"));
        process::exit(1);
    }
}
