//! C and C++ graphs from GCC's own control-flow dump (`-fdump-tree-cfg-lineno`), for a file
//! clang cannot compile. The dump is GCC's CFG after lowering at `-O0`, each statement with its
//! source line in a `[file:line:col]` prefix. Only `flow()` reads it; nothing is stored.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use super::graph::{Block, BlockId, EXIT, FlowGraph};
use crate::llvm::{self, CompileCommand, Selector};

/// How long one GCC run may take.
const BUDGET: Duration = Duration::from_secs(300);

/// The control-flow graph of the function `selector` names, built by GCC from the file's compile
/// command. `Ok(None)` when no function in the file matches.
pub(super) fn cfg(
    file: &Path,
    command: &CompileCommand,
    selector: &Selector,
    deadline: Option<Instant>,
) -> Result<Option<FlowGraph>, String> {
    let dump =
        tempfile::tempdir().map_err(|error| format!("cannot make a dump directory: {error}"))?;
    let compiler = if is_cxx(command, file) { "g++" } else { "gcc" };
    let mut gcc = Command::new(compiler);
    gcc.args(gcc_args(command))
        .args([
            "-O0",
            "-g",
            "-w",
            "-c",
            "-fdump-tree-cfg-lineno",
            "-dumpdir",
        ])
        .arg(format!("{}/", dump.path().display()))
        .arg("-o")
        .arg(dump.path().join("out.o"))
        .arg(file)
        .current_dir(&command.directory);
    let run = llvm::run_captured(&mut gcc, None, llvm::within(BUDGET, deadline))
        .map_err(|error| format!("cannot run {compiler}: {error}"))?;
    if run.success != Some(true) {
        let first = run
            .stderr
            .lines()
            .find(|line| line.contains("error"))
            .unwrap_or_default();
        return Err(format!("{compiler} could not compile the file: {first}"));
    }
    let dump_path = std::fs::read_dir(dump.path())
        .map_err(|error| format!("cannot read the dump directory: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "cfg"))
        .ok_or_else(|| format!("{compiler} wrote no CFG dump"))?;
    let text = std::fs::read_to_string(&dump_path)
        .map_err(|error| format!("cannot read the CFG dump: {error}"))?;
    let mut found: Vec<FlowGraph> = parse(&text, &file.display().to_string())
        .into_iter()
        .filter(|graph| selects(graph, selector))
        .collect();
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        _ => Err(format!(
            "several functions match: {}",
            found
                .iter()
                .map(|graph| graph.function.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn is_cxx(command: &CompileCommand, file: &Path) -> bool {
    let extension = file
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    crate::flow::is_cpp(extension)
        || Path::new(&command.argv[0])
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains("++"))
}

/// The compile command's own flags as GCC takes them at `-O0`: no compiler, source, outputs,
/// optimization, warning or instrumentation flags.
fn gcc_args(command: &CompileCommand) -> Vec<String> {
    let mut args = Vec::new();
    let mut words = command.argv.iter().skip(1);
    while let Some(arg) = words.next() {
        if matches!(arg.as_str(), "-o" | "-MF" | "-MT" | "-MQ") {
            words.next();
        } else if !dropped(arg) && !is_source(arg) {
            args.push(arg.clone());
        }
    }
    args
}

fn dropped(arg: &str) -> bool {
    matches!(arg, "-c" | "-MD" | "-MMD" | "-MP")
        || [
            "-O",
            "-g",
            "-W",
            "-pedantic",
            "-flto",
            "-fsanitize",
            "-fprofile",
        ]
        .iter()
        .any(|prefix| arg.starts_with(prefix))
}

fn is_source(arg: &str) -> bool {
    Path::new(arg).extension().is_some_and(|ext| {
        matches!(
            ext.to_str(),
            Some("c" | "cc" | "cpp" | "cxx" | "c++" | "C" | "CC")
        )
    })
}

fn selects(graph: &FlowGraph, selector: &Selector) -> bool {
    match selector {
        Selector::Name(name) => {
            graph.function == *name || graph.function.ends_with(&format!("::{name}"))
        }
        Selector::Line(line) => {
            let spans = graph.blocks.iter().filter_map(|block| block.lines);
            let first = spans.clone().map(|lines| lines[0]).min();
            let last = spans.map(|lines| lines[1]).max();
            matches!((first, last), (Some(a), Some(b)) if a <= *line && *line <= b)
        }
    }
}

/// Every `;; Function NAME (...)` section of the dump, as a graph.
fn parse(text: &str, file: &str) -> Vec<FlowGraph> {
    let mut functions = Vec::new();
    let mut current: Option<(String, Vec<&str>)> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(";; Function ") {
            if let Some((name, body)) = current.take() {
                functions.push(build(name, &body, file));
            }
            let name = rest.split(" (").next().unwrap_or_default().to_string();
            current = Some((name, Vec::new()));
        } else if let Some((_, body)) = current.as_mut() {
            body.push(line);
        }
    }
    if let Some((name, body)) = current {
        functions.push(build(name, &body, file));
    }
    functions
}

fn build(function: String, body: &[&str], file: &str) -> FlowGraph {
    let mut blocks: Vec<Block> = Vec::new();
    let mut labels: HashMap<String, BlockId> = HashMap::new();
    let mut pending: Vec<(usize, String, &'static str)> = Vec::new();
    for raw in body {
        let (line, text) = split_prefix(raw.trim());
        if let Some(id) = block_start(text) {
            blocks.push(Block {
                id,
                kind: "goto".to_string(),
                ..Default::default()
            });
            continue;
        }
        if blocks.is_empty() {
            continue;
        }
        let index = blocks.len() - 1;
        let block = &mut blocks[index];
        if let Some(line) = line {
            block.lines = Some(extend(block.lines, line));
        }
        if let Some(name) = label_name(text) {
            labels.insert(name.to_string(), block.id);
            continue;
        }
        if text.is_empty() || text.starts_with("//") || matches!(text, "{" | "}" | "else") {
            continue;
        }
        for (name, label) in statement(block, text) {
            pending.push((index, name, label));
        }
    }
    for (index, name, label) in pending {
        if let Some(&to) = labels.get(&name) {
            blocks[index].succ.push(Block::edge(to, label));
        }
    }
    for i in 0..blocks.len().saturating_sub(1) {
        if blocks[i].kind == "goto" && blocks[i].succ.is_empty() {
            let next = blocks[i + 1].id;
            blocks[i].succ.push(Block::edge(next, ""));
        }
    }
    let entry: BlockId = blocks.first().map_or(EXIT, |block| block.id);
    let line = blocks
        .iter()
        .filter_map(|block| block.lines)
        .map(|lines| lines[0])
        .min()
        .unwrap_or(0);
    FlowGraph {
        function,
        file: file.to_string(),
        line,
        entry,
        blocks,
        source: "GIMPLE CFG -O0 (gcc -fdump-tree-cfg-lineno)".to_string(),
        negation_folded: true,
        dataflow: None,
        merged_into: Default::default(),
        calls: Vec::new(),
        facts: 0,
    }
}

/// Applies one statement to its block. A switch's targets are labels that may come later in the
/// function, so they are returned for the caller to resolve.
fn statement(block: &mut Block, text: &str) -> Vec<(String, &'static str)> {
    let mut label_targets = Vec::new();
    if let Some(target) = text.strip_prefix("goto ").and_then(bb_ref) {
        let label = match (block.kind.as_str(), block.succ.is_empty()) {
            ("switch", true) => "true",
            ("switch", false) => "false",
            _ => "",
        };
        block.succ.push(Block::edge(target, label));
    } else if text.starts_with("if (") {
        block.kind = "switch".to_string();
        block.label = text.to_string();
    } else if text.starts_with("switch (") {
        block.kind = "switch".to_string();
        block.label = text.to_string();
        for (at, _) in text.match_indices('<') {
            let label = if text[..at].trim_end().ends_with("default:") {
                "default"
            } else {
                "case"
            };
            if let Some(target) = bb_ref(&text[at..]) {
                block.succ.push(Block::edge(target, label));
            } else if let Some(name) = text[at + 1..]
                .split('>')
                .next()
                .filter(|name| name.starts_with('L'))
            {
                label_targets.push((name.to_string(), label));
            }
        }
    } else if text.starts_with("return") {
        block.kind = "return".to_string();
        block.succ.push(Block::edge(EXIT, "return"));
    } else {
        block.steps.push(text.trim_end_matches(';').to_string());
    }
    label_targets
}

/// The name of a `<L0>:` label line.
fn label_name(text: &str) -> Option<&str> {
    let name = text.strip_prefix('<')?.strip_suffix(">:")?;
    name.starts_with('L').then_some(name)
}

fn block_start(text: &str) -> Option<BlockId> {
    text.strip_prefix("<bb ")?.strip_suffix("> :")?.parse().ok()
}

/// The block number of a leading `<bb N>`.
fn bb_ref(text: &str) -> Option<BlockId> {
    text.strip_prefix("<bb ")?.split('>').next()?.parse().ok()
}

/// The source line of a `[file:line:col …]` prefix, and the statement after it.
fn split_prefix(line: &str) -> (Option<u32>, &str) {
    let Some((inside, text)) = line.strip_prefix('[').and_then(|rest| rest.split_once(']')) else {
        return (None, line);
    };
    let location = inside.split(' ').next().unwrap_or_default();
    let number = location.rsplit(':').nth(1).and_then(|n| n.parse().ok());
    (number, text.trim_start())
}

fn extend(span: Option<[u32; 2]>, line: u32) -> [u32; 2] {
    match span {
        None => [line, line],
        Some([first, last]) => [first.min(line), last.max(line)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = r#"
;; Function f (f, funcdef_no=0, decl_uid=2961, cgraph_uid=1, symbol_order=0)

int f (int x)
{
  int D.2966;

  <bb 2> :
  [a.c:1:19] if (x > 0)
    goto <bb 3>; [INV]
  else
    goto <bb 4>; [INV]

  <bb 3> :
  [a.c:1:36 discrim 1] D.2966 = x + 1;
  [a.c:1:36 discrim 1] goto <bb 5>; [INV]

  <bb 4> :
  [a.c:1:48 discrim 2] D.2966 = 0;

  <bb 5> :
<L2>:
  return D.2966;

}
"#;

    #[test]
    fn a_block_without_a_terminator_falls_through_to_the_next() {
        let graphs = parse(
            "\n;; Function g (g, funcdef_no=0)\n\nint g (int x)\n{\n  <bb 2> :\n  [a.c:1:5] x = 1;\n\n  <bb 3> :\n  [a.c:2:5] return x;\n\n}\n",
            "a.c",
        );
        let graph = &graphs[0];
        assert_eq!(graph.blocks[0].succ, vec![Block::edge(3, "")]);
        assert_eq!(graph.blocks[1].succ, vec![Block::edge(EXIT, "return")]);
    }

    #[test]
    fn a_switch_targets_its_labels() {
        let graphs = parse(
            "\n;; Function h (h, funcdef_no=0)\n\nint h (int x)\n{\n  <bb 2> :\n  [a.c:2:3] switch (x) <[a.c:4:5] default: <L1> [INV], [a.c:3:5] case 1: <L0> [INV]>\n\n  <bb 3> :\n[a.c:3:5] <L0>:\n  [a.c:3:20] return 10;\n\n  <bb 4> :\n[a.c:4:5] <L1>:\n  [a.c:4:20] return 0;\n\n}\n",
            "a.c",
        );
        let graph = &graphs[0];
        assert_eq!(
            graph.blocks[0].succ,
            vec![Block::edge(4, "default"), Block::edge(3, "case")]
        );
    }

    #[test]
    fn parses_branch_and_return() {
        let graphs = parse(DUMP, "a.c");
        assert_eq!(graphs.len(), 1);
        let graph = &graphs[0];
        assert_eq!(graph.function, "f");
        assert_eq!(graph.entry, 2);
        assert_eq!(graph.line, 1);
        let block = |id| graph.blocks.iter().find(|b| b.id == id).unwrap();
        assert_eq!(block(2).kind, "switch");
        assert_eq!(
            block(2).succ,
            vec![Block::edge(3, "true"), Block::edge(4, "false")]
        );
        assert_eq!(block(3).lines, Some([1, 1]));
        assert_eq!(block(3).succ, vec![Block::edge(5, "")]);
        assert_eq!(block(5).kind, "return");
        assert_eq!(block(5).succ, vec![Block::edge(EXIT, "return")]);
    }
}
