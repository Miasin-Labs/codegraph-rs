//! Where `mod` declarations put files the path layout cannot place.
//!
//! [`super::layout`] reads a file's module from its path, which is how a
//! crate under `src/` is laid out. Three kinds of declaration break that,
//! and rustc follows each:
//!
//! - `#[path = "deps_test/fixture.rs"] mod fixture;` loads the file at the
//!   path, relative to the declaring file's directory (inside an inline
//!   `mod`, below that module's directory). A file loaded so is read like a
//!   `mod.rs`: its own `mod x;` are its siblings.
//! - A crate root outside `src/` (`tests/a.rs`, `examples/b.rs`,
//!   `benches/c.rs`, `build.rs`) declares `mod common;` as
//!   `tests/common.rs` or `tests/common/mod.rs`, a module of that crate.
//! - `include!("a/cases.rs")` makes the file text of the including module.
//!
//! A file declared from several crate roots (`tests/common/mod.rs`) is a
//! module of each of them. Every declaration of the project is read once
//! per resolution pass.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::cfg::path_attribute;
use super::layout::{ModuleLocation, inline_modules, path_location};
use crate::resolution::line_index::Lines;
use crate::resolution::types::ResolutionContext;
use crate::types::{Language, Node, NodeKind};

/// How deep a chain of declaring files is followed.
const MAX_DEPTH: usize = 32;

/// The files `mod` declarations place somewhere the path layout does not.
#[derive(Debug, Default)]
pub(super) struct Mounts {
    /// Each such file's modules, in declaration order.
    by_file: HashMap<String, Vec<ModuleLocation>>,
    /// The files mounted at each module.
    by_location: HashMap<ModuleLocation, Vec<String>>,
}

impl Mounts {
    /// The modules `file` is, when declarations place it elsewhere than
    /// its path says.
    pub(super) fn of_file(&self, file: &str) -> Option<&[ModuleLocation]> {
        self.by_file.get(file).map(Vec::as_slice)
    }

    /// The files declarations mount at `location`.
    pub(super) fn at(&self, location: &ModuleLocation) -> &[String] {
        self.by_location.get(location).map_or(&[], Vec::as_slice)
    }
}

/// The project's mounts, derived once per resolution pass.
pub(super) fn mounts(context: &dyn ResolutionContext) -> Arc<Mounts> {
    let derived =
        context.get_file_derived("", "rust-module-mounts", &mut || Arc::new(build(context)));
    derived.downcast::<Mounts>().unwrap_or_default()
}

/// One `mod name;` declaration or `include!("…")`: the file it loads and
/// the module path from the declaring file's module to it (inline `mod`s,
/// then `name`; an inclusion adds no module of its own).
struct Declaration {
    parent: String,
    child: String,
    path: Vec<String>,
}

fn build(context: &dyn ResolutionContext) -> Mounts {
    let files: HashSet<String> = context
        .get_all_files()
        .into_iter()
        .filter(|file| file.ends_with(".rs"))
        .collect();
    let mut declarations = mod_declarations(context, &files);
    declarations.extend(inclusions(context, &files, &declarations));
    place(&declarations)
}

/// The project's `mod name;` declarations, each with the file it loads.
fn mod_declarations(context: &dyn ResolutionContext, files: &HashSet<String>) -> Vec<Declaration> {
    let mut by_parent: HashMap<String, Vec<Node>> = HashMap::new();
    for node in context.get_nodes_by_kind(NodeKind::Module) {
        if node.language == Language::Rust {
            by_parent
                .entry(node.file_path.clone())
                .or_default()
                .push(node);
        }
    }
    let mut parents: Vec<&String> = by_parent.keys().collect();
    parents.sort();
    // Each declaration with its `#[path]`, if any.
    let mut declared: Vec<(Declaration, Option<String>)> = Vec::new();
    for parent in parents {
        let Some(source) = context.read_file_arc(parent) else {
            continue;
        };
        let lines = Lines::of(&source);
        for node in &by_parent[parent] {
            if !is_file_declaration(node, &lines) {
                continue;
            }
            let mut path = inline_modules(&node.qualified_name);
            path.push(node.name.clone());
            let declaration = Declaration {
                parent: parent.clone(),
                child: String::new(),
                path,
            };
            declared.push((
                declaration,
                path_attribute(context, parent, node.start_line),
            ));
        }
    }
    // `#[path]` targets first: they decide which files read like `mod.rs`.
    let path_targets: HashSet<String> = declared
        .iter()
        .filter_map(|(declaration, attribute)| {
            let inline = &declaration.path[..declaration.path.len() - 1];
            let dir = attribute_dir(&declaration.parent, inline, false);
            normalize(&join(&dir, attribute.as_deref()?))
        })
        .collect();
    let mut declarations: Vec<Declaration> = Vec::new();
    for (mut declaration, attribute) in declared {
        let (inline, name) = declaration.path.split_at(declaration.path.len() - 1);
        let mod_rs = reads_like_mod_rs(&declaration.parent, &path_targets);
        let child = match attribute {
            Some(attribute) => normalize(&join(
                &attribute_dir(&declaration.parent, inline, mod_rs),
                &attribute,
            )),
            None => {
                let dir = join_all(&module_dir(&declaration.parent, mod_rs), inline);
                let name = &name[0];
                [format!("{name}.rs"), format!("{name}/mod.rs")]
                    .into_iter()
                    .filter_map(|file| normalize(&join(&dir, &file)))
                    .find(|file| files.contains(file))
            }
        };
        let Some(child) = child.filter(|child| files.contains(child)) else {
            continue;
        };
        declaration.child = child;
        declarations.push(declaration);
    }
    declarations
}

/// `include!("a/b.rs")` of the files no `mod` declaration reaches outside
/// a `src/` tree and that are no crate root: such a file compiles only as
/// the text of the module that includes it. Only the files of directories
/// above such a file are read for the macro.
fn inclusions(
    context: &dyn ResolutionContext,
    files: &HashSet<String>,
    declarations: &[Declaration],
) -> Vec<Declaration> {
    let declared: HashSet<&str> = declarations.iter().map(|d| d.child.as_str()).collect();
    let orphans: HashSet<&String> = files
        .iter()
        .filter(|file| {
            path_location(file).crate_key == **file
                && !is_crate_root(file)
                && !declared.contains(file.as_str())
        })
        .collect();
    let mut above: HashSet<String> = HashSet::new();
    for orphan in &orphans {
        let mut dir = parent_dir(orphan);
        while !dir.is_empty() && above.insert(dir.clone()) {
            dir = parent_dir(&dir);
        }
        above.insert(String::new());
    }
    // (An included file can include more: `mod m { include!("m/a.rs"); }`.)
    let mut includers: Vec<&String> = files
        .iter()
        .filter(|file| above.contains(&parent_dir(file)))
        .collect();
    includers.sort();
    let mut found = Vec::new();
    for includer in includers {
        let Some(source) = context.read_file_arc(includer) else {
            continue;
        };
        for (index, line) in source.lines().enumerate() {
            let Some(written) = included_path(line) else {
                continue;
            };
            let Some(child) = normalize(&join(&parent_dir(includer), written)) else {
                continue;
            };
            if !orphans.contains(&child) || child == *includer {
                continue;
            }
            let line = u32::try_from(index + 1).unwrap_or(u32::MAX);
            // Inside an inline `mod`, the text joins that module.
            let path = context
                .scopes_enclosing_line(includer, line)
                .into_iter()
                .find(|scope| scope.kind == NodeKind::Module && scope.language == Language::Rust)
                .map(|module| {
                    let mut path = inline_modules(&module.qualified_name);
                    path.push(module.name);
                    path
                })
                .unwrap_or_default();
            found.push(Declaration {
                parent: includer.clone(),
                child,
                path,
            });
        }
    }
    found
}

/// `include!("a/b.rs");` -> `a/b.rs`.
fn included_path(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("include!")?.trim_start();
    let quoted = rest.strip_prefix('(')?.trim_start().strip_prefix('"')?;
    let (path, _) = quoted.split_once('"')?;
    path.ends_with(".rs").then_some(path)
}

/// Each declared file's modules, kept where they differ from its path's.
fn place(declarations: &[Declaration]) -> Mounts {
    let mut declarers: HashMap<&str, Vec<&Declaration>> = HashMap::new();
    for declaration in declarations {
        declarers
            .entry(declaration.child.as_str())
            .or_default()
            .push(declaration);
    }
    let mut placed = Placed {
        declarers: &declarers,
        done: HashMap::new(),
        visiting: HashSet::new(),
    };
    let mut mounts = Mounts::default();
    let mut children: Vec<&str> = declarers.keys().copied().collect();
    children.sort_unstable();
    for child in children {
        let locations = placed.locations(child, 0);
        if locations == [path_location(child)] {
            continue;
        }
        for location in &locations {
            mounts
                .by_location
                .entry(location.clone())
                .or_default()
                .push(child.to_string());
        }
        mounts.by_file.insert(child.to_string(), locations);
    }
    mounts
}

/// The modules each declared file is, from its declarers' modules.
struct Placed<'d> {
    declarers: &'d HashMap<&'d str, Vec<&'d Declaration>>,
    done: HashMap<String, Vec<ModuleLocation>>,
    visiting: HashSet<String>,
}

impl Placed<'_> {
    fn locations(&mut self, file: &str, depth: usize) -> Vec<ModuleLocation> {
        if let Some(done) = self.done.get(file) {
            return done.clone();
        }
        let Some(declarers) = self.declarers.get(file) else {
            return vec![path_location(file)];
        };
        // A declaration cycle, or a chain too deep to be real: the path
        // layout answers.
        if depth > MAX_DEPTH || !self.visiting.insert(file.to_string()) {
            return vec![path_location(file)];
        }
        let mut locations: Vec<ModuleLocation> = Vec::new();
        for declaration in declarers {
            for parent in self.locations(&declaration.parent, depth + 1) {
                let mut location = parent;
                location.module.extend(declaration.path.iter().cloned());
                if !locations.contains(&location) {
                    locations.push(location);
                }
            }
        }
        self.visiting.remove(file);
        self.done.insert(file.to_string(), locations.clone());
        locations
    }
}

/// `mod name;`, not `mod name { … }`: its text ends at a `;`.
fn is_file_declaration(node: &Node, lines: &Lines) -> bool {
    let Some(index) = (node.end_line as usize).checked_sub(1) else {
        return false;
    };
    if index >= lines.len() {
        return false;
    }
    let line = lines.raw_text(index..index + 1);
    line.get(..node.end_column as usize)
        .unwrap_or(line)
        .trim_end()
        .ends_with(';')
}

/// A file whose `mod x;` are its siblings: a crate root, a `mod.rs`, or a
/// file loaded through `#[path]`.
fn reads_like_mod_rs(file: &str, path_targets: &HashSet<String>) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    name == "mod.rs" || path_targets.contains(file) || is_crate_root(file)
}

/// A file Cargo builds as a crate root: `src/lib.rs`, `src/main.rs`,
/// `src/bin/*.rs`, `src/bin/*/main.rs`, `build.rs`, and the `*.rs` or
/// `*/main.rs` directly under `tests/`, `examples/` and `benches/`.
pub(super) fn is_crate_root(file: &str) -> bool {
    let parts: Vec<&str> = file.split('/').collect();
    let Some((&name, dirs)) = parts.split_last() else {
        return false;
    };
    match dirs {
        [.., "src"] => matches!(name, "lib.rs" | "main.rs"),
        [.., "src", "bin"] | [.., "tests" | "examples" | "benches"] => true,
        [.., "src", "bin", _] | [.., "tests" | "examples" | "benches", _] => name == "main.rs",
        _ => name == "build.rs",
    }
}

/// The directory a file's child modules live in: its own for a file read
/// like `mod.rs`, else one named after it (`a/b.rs` -> `a/b`).
fn module_dir(file: &str, mod_rs: bool) -> String {
    let dir = parent_dir(file);
    if mod_rs {
        return dir;
    }
    let name = file.rsplit('/').next().unwrap_or(file);
    join(&dir, name.strip_suffix(".rs").unwrap_or(name))
}

/// The directory a `#[path]` in `file` is relative to: the file's own at
/// its top level, inside inline `mod`s the module's directory.
fn attribute_dir(file: &str, inline: &[String], mod_rs: bool) -> String {
    if inline.is_empty() {
        return parent_dir(file);
    }
    join_all(&module_dir(file, mod_rs), inline)
}

fn parent_dir(file: &str) -> String {
    file.rsplit_once('/')
        .map_or_else(String::new, |(dir, _)| dir.to_string())
}

fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() {
        rest.to_string()
    } else {
        format!("{dir}/{rest}")
    }
}

fn join_all(dir: &str, segments: &[String]) -> String {
    segments
        .iter()
        .fold(dir.to_string(), |dir, segment| join(&dir, segment))
}

/// `a/./b/../c.rs` -> `a/c.rs`; `None` when it climbs out of the project.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_target_files_are_crate_roots() {
        for root in [
            "src/lib.rs",
            "src/main.rs",
            "src/bin/tool.rs",
            "src/bin/tool/main.rs",
            "tests/api.rs",
            "tests/api/main.rs",
            "examples/demo.rs",
            "benches/speed.rs",
            "build.rs",
            "analysis/build.rs",
            "analysis/tests/flow.rs",
        ] {
            assert!(is_crate_root(root), "{root}");
        }
        for module in [
            "src/graph.rs",
            "src/bin/tool/args.rs",
            "tests/api/fixture.rs",
            "tests/common/mod.rs",
        ] {
            assert!(!is_crate_root(module), "{module}");
        }
    }

    #[test]
    fn normalizes_relative_paths() {
        assert_eq!(
            normalize("tests/./a/../b.rs").as_deref(),
            Some("tests/b.rs")
        );
        assert_eq!(normalize("../outside.rs"), None);
    }
}
