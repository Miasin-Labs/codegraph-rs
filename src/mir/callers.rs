//! Who calls a function, as the compiler resolved each call: the MIR layer's
//! call rows (`Store::callers_of`), answered only from files compiled as they
//! read now. A call through a trait object or a generic bound counts for each
//! implementation it may run, marked with its `dispatch`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use serde::Serialize;

use super::MirOptions;
use super::query::{LookupError, Selector, is_current, lookup};
use super::store::Store;

/// One caller in the tree: `via` is the id of the function it calls.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Caller {
    /// The caller as rustc names it.
    pub name: String,
    pub file_path: String,
    /// The caller's definition line.
    pub start_line: u32,
    /// The line of the call.
    pub line: u32,
    pub id: String,
    pub via: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Callers {
    pub function: String,
    pub file_path: String,
    pub start_line: u32,
    pub id: String,
    pub callers: Vec<Caller>,
    /// Files with calls stored from an older version: not consulted (a
    /// `codegraph mir sync` compiles them again).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stale_files: Vec<String>,
}

fn id(path: &str, line: u32) -> String {
    format!("{path}:{line}")
}

/// The callers of `selector` in `file`, `depth` levels up (breadth first,
/// each function once). A closure stands for its enclosing function.
pub fn callers(
    project_root: &Path,
    file: &str,
    selector: &Selector,
    options: &MirOptions,
    refresh: bool,
    depth: u32,
) -> Result<Callers, LookupError> {
    let found = lookup(project_root, Some(file), selector, options, refresh)?;
    let store = Store::open(project_root, false)
        .map_err(|error| LookupError::NotFound(error.to_string()))?
        .ok_or(LookupError::Off)?;
    let (function, line) = match found.row.name.find("::{closure#") {
        Some(end) => {
            let outer = &found.row.name[..end];
            let line = store
                .bodies_in(&found.row.path)
                .map_err(|error| LookupError::NotFound(error.to_string()))?
                .into_iter()
                .find(|row| row.name == outer)
                .map_or(found.row.def[0], |row| row.def[0]);
            (outer.to_string(), line)
        }
        None => (found.row.name.clone(), found.row.def[0]),
    };
    let root_id = id(&found.row.path, line);
    let mut current: HashMap<String, bool> = HashMap::new();
    let mut stale_files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([root_id.clone()]);
    let mut queue: VecDeque<(String, u32, String, u32)> =
        VecDeque::from([(found.row.path.clone(), line, root_id.clone(), 1)]);
    let mut out = Vec::new();
    while let Some((path, line, via, level)) = queue.pop_front() {
        let rows = store
            .callers_of(&path, line)
            .map_err(|error| LookupError::NotFound(error.to_string()))?;
        for row in rows {
            let fresh = *current
                .entry(row.path.clone())
                .or_insert_with(|| is_current(&store, project_root, &row.path));
            if !fresh {
                if !stale_files.contains(&row.path) {
                    stale_files.push(row.path.clone());
                }
                continue;
            }
            let caller_id = id(&row.path, row.caller_line);
            let expand = seen.insert(caller_id.clone()) && level < depth;
            if expand {
                queue.push_back((
                    row.path.clone(),
                    row.caller_line,
                    caller_id.clone(),
                    level + 1,
                ));
            }
            out.push(Caller {
                name: row.caller,
                file_path: row.path,
                start_line: row.caller_line,
                line: row.line,
                id: caller_id,
                via: via.clone(),
                dispatch: row.dispatch,
            });
        }
    }
    stale_files.sort();
    Ok(Callers {
        function,
        file_path: found.row.path,
        start_line: line,
        id: root_id,
        callers: out,
        stale_files,
    })
}
