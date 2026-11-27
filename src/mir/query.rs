//! Looking a body up: by name or by line in a file, answered only from
//! graphs compiled from the file as it reads now; a file that moved on is
//! recompiled first ([`super::probe`]) when the caller allows it.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use super::MirOptions;
use super::probe::{ProbeOutcome, refresh_file};
use super::store::{BodyRow, Store};
use crate::layer::hash_file;

/// Which body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// A rustc path or a suffix of one (`resolve_all`, `parallel::resolve_all`,
    /// `Type::method`, `<T as Trait>::method`, `outer::{closure#0}`).
    Name(String),
    /// The innermost function, closure or async block around a 1-based
    /// line (and column: closures on one line).
    Line(u32, Option<u32>),
}

impl Selector {
    /// `LINE`, `LINE:COL`, else a name.
    pub fn parse(text: &str) -> Selector {
        let position = |text: &str| text.parse::<u32>().ok().filter(|n| *n > 0);
        match text.split_once(':') {
            Some((line, col)) if position(line).is_some() && position(col).is_some() => {
                Selector::Line(position(line).unwrap_or(0), position(col))
            }
            _ => match position(text) {
                Some(line) => Selector::Line(line, None),
                None => Selector::Name(text.to_string()),
            },
        }
    }
}

/// A found body: its graph in the shape `mir_graph()` returns.
#[derive(Debug, Clone)]
pub struct BodyLookup {
    pub row: BodyRow,
    pub graph: Value,
    /// The file was recompiled first.
    pub refreshed: Option<ProbeOutcome>,
}

/// Why there is no body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "reason", content = "detail")]
pub enum LookupError {
    /// The project has no MIR store (`codegraph mir sync` creates it),
    /// `.codegraph/mir.off` or `CODEGRAPH_MIR=0`.
    Off,
    NotFound(String),
    /// Several bodies fit: each as `name  path:line`.
    Ambiguous(Vec<String>),
    /// The file changed since it was compiled and was not (or could not
    /// be) recompiled.
    Stale(String),
}

impl std::fmt::Display for LookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LookupError::Off => write!(
                f,
                "the MIR layer is off for this project (`codegraph mir sync` turns it on)"
            ),
            LookupError::NotFound(why) | LookupError::Stale(why) => write!(f, "{why}"),
            LookupError::Ambiguous(candidates) => {
                write!(f, "several bodies match; pass --file or a longer path:")?;
                for candidate in candidates {
                    write!(f, "\n  {candidate}")?;
                }
                Ok(())
            }
        }
    }
}

/// Whether `relative`'s graphs were compiled from the file as it reads now.
pub fn is_current(store: &Store, project_root: &Path, relative: &str) -> bool {
    let stored = store.file_hash(relative).ok().flatten();
    stored.is_some() && stored == hash_file(&project_root.join(relative))
}

/// Find a body. With `file` (project-relative) only that file's bodies
/// count. With `refresh`, every file a lookup depends on that moved on is
/// recompiled first; otherwise such a file is an error.
pub fn lookup(
    project_root: &Path,
    file: Option<&str>,
    selector: &Selector,
    options: &MirOptions,
    refresh: bool,
) -> Result<BodyLookup, LookupError> {
    // A file that is recompiled on demand needs no earlier sync: its refresh
    // creates the store.
    // A seeded linked worktree reads the main checkout's store and never compiles (no
    // per-worktree cargo build): a file it changed answers from the syntax graph.
    let borrowed = crate::directory::borrowed_layer_root(project_root).is_some();
    let refresh = refresh && !borrowed;
    let create = refresh && file.is_some();
    let open = || -> Result<Store, LookupError> {
        if borrowed {
            return Store::open_read_only(project_root).ok_or(LookupError::Off);
        }
        Store::open(project_root, create)
            .map_err(|error| LookupError::NotFound(error.to_string()))?
            .ok_or(LookupError::Off)
    };
    if !super::mir_layer_allowed() || super::off_marker(project_root).exists() {
        return Err(LookupError::Off);
    }
    let mut store = open()?;
    let mut refreshed = None;
    let files: Vec<String> = match (file, selector) {
        (Some(file), _) => vec![file.to_string()],
        (None, Selector::Line(..)) => {
            return Err(LookupError::NotFound("a line needs --file".into()));
        }
        (None, Selector::Name(name)) => {
            let mut files: Vec<String> = named(&store, name)?
                .into_iter()
                .map(|row| row.path)
                .collect();
            files.dedup();
            files
        }
    };
    for path in &files {
        if is_current(&store, project_root, path) {
            continue;
        }
        if borrowed {
            return Err(LookupError::Stale(format!(
                "{path} changed in this worktree since the main checkout compiled it"
            )));
        }
        if !refresh {
            return Err(LookupError::Stale(format!(
                "{path} changed since it was compiled: run `codegraph mir sync`"
            )));
        }
        let outcome = refresh_file(project_root, path, options).map_err(|why| {
            LookupError::Stale(format!("{path} changed and could not be recompiled: {why}"))
        })?;
        refreshed = Some(outcome);
        store = open()?;
    }
    let row = match selector {
        Selector::Name(name) => {
            let rows: Vec<BodyRow> = named(&store, name)?
                .into_iter()
                .filter(|row| file.is_none_or(|file| row.path == file))
                .collect();
            single(rows, || format!("no compiled body is named `{name}`"))?
        }
        Selector::Line(line, col) => {
            let file = file.unwrap_or_default();
            let rows = store
                .bodies_in(file)
                .map_err(|error| LookupError::NotFound(error.to_string()))?;
            single(around(&rows, *line, *col), || {
                format!(
                    "no compiled function, closure or async block of {file} contains line {line}"
                )
            })?
        }
    };
    let record = store
        .graph(row.rowid)
        .map_err(|error| LookupError::NotFound(error.to_string()))?;
    let graph = expand(&row, record, project_root);
    Ok(BodyLookup {
        row,
        graph,
        refreshed,
    })
}

/// Bodies whose rustc path matches `name`; functions win over closures
/// and async blocks that also match.
fn named(store: &Store, name: &str) -> Result<Vec<BodyRow>, LookupError> {
    let last = name.rsplit("::").next().unwrap_or(name);
    let rows: Vec<BodyRow> = store
        .bodies_named(last)
        .map_err(|error| LookupError::NotFound(error.to_string()))?
        .into_iter()
        .filter(|row| matches(&row.name, name))
        .collect();
    if rows.iter().any(|row| row.kind == "fn") && !name.contains('{') {
        return Ok(rows.into_iter().filter(|row| row.kind == "fn").collect());
    }
    Ok(rows)
}

fn single(rows: Vec<BodyRow>, missing: impl FnOnce() -> String) -> Result<BodyRow, LookupError> {
    match rows.len() {
        0 => Err(LookupError::NotFound(missing())),
        1 => Ok(rows.into_iter().next().expect("one row")),
        _ => Err(LookupError::Ambiguous(
            rows.iter()
                .map(|row| format!("{}  {}:{}", row.name, row.path, row.def[0]))
                .collect(),
        )),
    }
}

/// The innermost bodies around `line` (`col`): a body whose own body span
/// holds it and that holds no other such body. A line of a signature
/// (inside the definition, before the body) selects that function.
fn around(rows: &[BodyRow], line: u32, col: Option<u32>) -> Vec<BodyRow> {
    let holds = |span: &[u32; 4]| match col {
        Some(col) => (span[0], span[1]) <= (line, col) && (line, col) <= (span[2], span[3]),
        None => span[0] <= line && line <= span[2],
    };
    let inside: Vec<&BodyRow> = rows.iter().filter(|row| holds(&row.body)).collect();
    // A body holding another is not the innermost; with the same span, a body that is another's
    // parent is not either (`#[tokio::test]` gives the fn and its async block one span). Unrelated
    // bodies with one span (the same derive on one line, once per item) all stay: they are the
    // candidates.
    let contains =
        |a: &[u32; 4], b: &[u32; 4]| (a[0], a[1]) <= (b[0], b[1]) && (b[2], b[3]) <= (a[2], a[3]);
    let encloses = |outer: &BodyRow, inner: &BodyRow| {
        if outer.body == inner.body {
            inner.name.len() > outer.name.len()
                && inner.name.starts_with(&outer.name)
                && inner.name[outer.name.len()..].starts_with("::")
        } else {
            contains(&outer.body, &inner.body)
        }
    };
    let innermost: Vec<BodyRow> = inside
        .iter()
        .filter(|row| !inside.iter().any(|other| encloses(row, other)))
        .map(|row| (*row).clone())
        .collect();
    if !innermost.is_empty() {
        return innermost;
    }
    rows.iter()
        .filter(|row| row.kind == "fn" && row.def[0] <= line && line <= row.def[2])
        .cloned()
        .collect()
}

/// Whether rustc's path `name` is what `query` names: the path or a suffix
/// of it (whole segments); a trait method `<a::T as b::Tr>::m` also as
/// `T::m` and `Tr::m`, an inherent one `m::<impl a::T>::f` as `T::f`.
pub fn matches(name: &str, query: &str) -> bool {
    let suffix = |form: &str| form == query || form.ends_with(&format!("::{query}"));
    if suffix(name) {
        return true;
    }
    let trait_method = name
        .strip_prefix('<')
        .and_then(|n| n.rsplit_once(">::"))
        .and_then(|(qualified, method)| Some((qualified.split_once(" as ")?, method)));
    if let Some(((self_ty, tr), method)) = trait_method {
        return suffix(&format!("{}::{method}", last_path(self_ty)))
            || suffix(&format!("{}::{method}", last_path(tr)));
    }
    let inherent = name
        .find("<impl ")
        .and_then(|start| Some((start, name[start..].find(">::")?)));
    let Some((start, end)) = inherent else {
        return false;
    };
    let inner = &name[start + "<impl ".len()..start + end];
    let self_ty = inner.rsplit_once(" for ").map_or(inner, |(_, ty)| ty);
    suffix(&format!(
        "{}::{}",
        last_path(self_ty),
        &name[start + end + 3..]
    ))
}

/// `a::b::T<X>` → `T`.
fn last_path(path: &str) -> &str {
    let path = path.split('<').next().unwrap_or(path);
    path.rsplit("::").next().unwrap_or(path)
}

/// The driver's compact record in full: each block with its `id` and the fields every block has
/// (null, false or empty when the driver left them out) next to the facts it wrote, plus
/// `function`, the absolute `file` and the definition's `line`.
fn expand(row: &BodyRow, mut record: Value, project_root: &Path) -> Value {
    let blocks: Vec<Value> = record
        .get_mut("blocks")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(id, mut block)| {
            let Some(fields) = block.as_object_mut() else {
                return block;
            };
            fields.insert("id".into(), json!(id));
            for key in ["lines", "test", "kind", "target"] {
                fields.entry(key).or_insert(Value::Null);
            }
            fields.entry("label").or_insert(json!(""));
            fields.entry("cleanup").or_insert(json!(false));
            for edge in fields
                .entry("succ")
                .or_insert(json!([]))
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                if let Some(edge) = edge.as_object_mut() {
                    edge.entry("label").or_insert(json!(""));
                }
            }
            block
        })
        .collect();
    json!({
        "function": row.name,
        "kind": row.kind,
        "async": row.is_async,
        "file": project_root.join(&row.path),
        "line": row.def[0],
        "entry": record.get("entry").cloned().unwrap_or(json!(0)),
        "blocks": blocks,
        "dataflow": record.get_mut("dataflow").map(Value::take).unwrap_or(json!([])),
        "facts": record.get("facts").cloned().unwrap_or(json!(0)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_by_whole_trailing_segments_and_impl_forms() {
        let path = "codegraph::resolution::resolver::parallel::resolve_all";
        assert!(matches(path, "resolve_all"));
        assert!(matches(path, "parallel::resolve_all"));
        assert!(!matches(path, "all"));
        let inherent = "codegraph::mir::store::<impl Store>::open";
        assert!(matches(inherent, "Store::open"));
        assert!(!matches(inherent, "Other::open"));
        let generic = "krate::m::<impl krate::m::Wrapper<T>>::get";
        assert!(matches(generic, "Wrapper::get"));
        let trait_impl = "<krate::a::T as krate::b::Tr>::run";
        assert!(matches(trait_impl, "T::run"));
        assert!(matches(trait_impl, "Tr::run"));
        assert!(matches("krate::outer::{closure#0}", "outer::{closure#0}"));
    }

    #[test]
    fn selectors_parse_lines_and_names() {
        assert_eq!(Selector::parse("12"), Selector::Line(12, None));
        assert_eq!(Selector::parse("12:5"), Selector::Line(12, Some(5)));
        assert_eq!(Selector::parse("Type::m"), Selector::Name("Type::m".into()));
        assert_eq!(Selector::parse("0"), Selector::Name("0".into()));
    }

    fn row(rowid: i64, kind: &str, def: [u32; 4], body: [u32; 4]) -> BodyRow {
        BodyRow {
            rowid,
            path: "src/lib.rs".into(),
            name: format!("k::f{rowid}"),
            kind: kind.into(),
            is_async: false,
            parent: None,
            def,
            body,
        }
    }

    #[test]
    fn a_line_selects_the_innermost_body_or_the_signature_s_function() {
        let outer = row(1, "fn", [1, 1, 10, 2], [2, 20, 10, 2]);
        let closure = row(2, "closure", [4, 9, 4, 30], [4, 13, 4, 30]);
        let second = row(3, "closure", [4, 32, 4, 50], [4, 36, 4, 50]);
        let rows = vec![outer.clone(), closure.clone(), second.clone()];
        assert_eq!(around(&rows, 6, None), vec![outer.clone()]);
        assert_eq!(around(&rows, 4, None).len(), 2);
        assert_eq!(around(&rows, 4, Some(20)), vec![closure]);
        assert_eq!(around(&rows, 1, None), vec![outer]);
        assert!(around(&rows, 11, None).is_empty());
    }
}
