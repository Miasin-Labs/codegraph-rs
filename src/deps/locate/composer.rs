//! PHP packages live in the project's `vendor/<vendor>/<name>`, and count
//! only when `vendor/composer/installed.json` has the locked version there
//! (the lockfile reader sets `install_path` exactly then).

use std::path::{Path, PathBuf};

use crate::deps::model::ResolvedDep;

pub(super) fn locate(dep: &ResolvedDep, project_root: &Path) -> Option<PathBuf> {
    let dir = project_root.join(dep.install_path.as_ref()?);
    dir.is_dir().then_some(dir)
}
