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
    /// `psr-4`/`psr-0` mappings, for finding a class's file.
    class_dirs: Vec<ClassDir>,
}

#[derive(Debug, PartialEq, Eq)]
struct ClassDir {
    prefix: String,
    /// Relative to the package root.
    dir: String,
    /// psr-0 keeps the whole qualified name in the path; psr-4 drops the prefix.
    psr0: bool,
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
        let mut namespaces = Vec::new();
        let mut class_dirs = Vec::new();
        for standard in ["psr-4", "psr-0"] {
            let Some(map) = section.get(standard).and_then(Value::as_object) else {
                continue;
            };
            for (prefix, dirs) in map {
                let prefix = prefix.trim_end_matches('\\').to_string();
                let dirs = match dirs {
                    Value::Array(dirs) => dirs.iter().filter_map(Value::as_str).collect(),
                    dirs => dirs.as_str().into_iter().collect::<Vec<_>>(),
                };
                for dir in dirs {
                    class_dirs.push(ClassDir {
                        prefix: prefix.clone(),
                        dir: dir
                            .trim_start_matches("./")
                            .trim_end_matches('/')
                            .to_string(),
                        psr0: standard == "psr-0",
                    });
                }
                namespaces.push(prefix);
            }
        }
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
        Autoload {
            namespaces,
            files,
            class_dirs,
        }
    }

    /// The files under `package_dir` that may declare the class `fqn`.
    pub(crate) fn class_files(&self, package_dir: &Path, fqn: &str) -> Vec<PathBuf> {
        self.class_dirs
            .iter()
            .filter_map(|class_dir| {
                let relative = if class_dir.psr0 {
                    fqn.starts_with(class_dir.prefix.as_str()).then_some(fqn)?
                } else if class_dir.prefix.is_empty() {
                    fqn
                } else {
                    fqn.strip_prefix(class_dir.prefix.as_str())?
                        .strip_prefix('\\')?
                };
                let mut file = package_dir.join(&class_dir.dir);
                file.extend(relative.split('\\'));
                file.set_extension("php");
                Some(file)
            })
            .collect()
    }
}
