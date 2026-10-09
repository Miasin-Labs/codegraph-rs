//! PHP packages live in the project's `vendor/<vendor>/<name>`, and count
//! only when `vendor/composer/installed.json` has the package (the lockfile
//! reader sets `install_path` exactly then).

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::deps::model::ResolvedDep;

pub(super) fn locate(dep: &ResolvedDep, project_root: &Path) -> Option<PathBuf> {
    let dir = project_root.join(dep.install_path.as_ref()?);
    dir.is_dir().then_some(dir)
}

/// What a package's `composer.json` autoloads.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Autoload {
    /// `psr-4`/`psr-0` namespace prefixes, without the trailing `\`; `""`
    /// for any class (a `classmap`, or a fallback directory).
    pub(crate) namespaces: Vec<String>,
    /// `files`, relative to the package root.
    pub(crate) files: Vec<String>,
}

impl Autoload {
    /// Read `package_dir/composer.json` (empty when it cannot be read).
    pub(crate) fn read(package_dir: &Path) -> Autoload {
        let section = std::fs::read_to_string(package_dir.join("composer.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|manifest| manifest.get("autoload").cloned());
        let Some(section) = section else {
            return Autoload::default();
        };
        let mut namespaces: Vec<String> = ["psr-4", "psr-0"]
            .iter()
            .filter_map(|standard| section.get(*standard).and_then(Value::as_object))
            .flat_map(|map| map.keys())
            .map(|prefix| prefix.trim_end_matches('\\').to_string())
            .collect();
        if section.get("classmap").is_some() {
            namespaces.push(String::new());
        }
        namespaces.dedup();
        let files = section
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|file| file.trim_start_matches("./").to_string())
            .collect();
        Autoload { namespaces, files }
    }
}
