//! Directory Management
//!
//! Manages the `.codegraph/` directory structure for CodeGraph data.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{CodeGraphError, Result};

/// Default CodeGraph directory name.
pub const CODEGRAPH_DIR: &str = ".codegraph";

/// The machine-wide CodeGraph directory that holds per-user state (the MIR
/// drivers built per toolchain, the Rust dependency method names):
/// `$CODEGRAPH_HOME` when set and non-empty, else `~/.codegraph`. Distinct
/// from a project's own `.codegraph/` index directory ([`get_codegraph_dir`]).
pub fn codegraph_home() -> PathBuf {
    codegraph_home_for(std::env::var_os("CODEGRAPH_HOME"))
}

fn codegraph_home_for(configured: Option<std::ffi::OsString>) -> PathBuf {
    match configured {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(CODEGRAPH_DIR),
    }
}

static WARNED_INVALID_CODEGRAPH_DIR: AtomicBool = AtomicBool::new(false);

/// Active project data-directory name. `CODEGRAPH_DIR` may select a sibling
/// index (for example `.codegraph-ci`) but must remain one plain path segment.
pub fn codegraph_dir_name() -> String {
    codegraph_dir_name_for(std::env::var("CODEGRAPH_DIR").ok().as_deref())
}

fn codegraph_dir_name_for(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return CODEGRAPH_DIR.to_string();
    };
    let invalid = raw == "."
        || raw.contains("..")
        || raw.contains('/')
        || raw.contains('\\')
        || Path::new(raw).is_absolute();
    if invalid {
        if !WARNED_INVALID_CODEGRAPH_DIR.swap(true, Ordering::Relaxed) {
            eprintln!(
                "[codegraph] Ignoring invalid CODEGRAPH_DIR=\"{raw}\": it must be a plain directory name; using \"{CODEGRAPH_DIR}\""
            );
        }
        CODEGRAPH_DIR.to_string()
    } else {
        raw.to_string()
    }
}

/// Whether a path segment is any CodeGraph-owned data directory.
pub fn is_codegraph_data_dir(name: &str) -> bool {
    name == CODEGRAPH_DIR
        || name == codegraph_dir_name()
        || name.starts_with(&format!("{CODEGRAPH_DIR}-"))
}

const GITIGNORE_CONTENT: &str = "# CodeGraph data files — local to each machine, not for committing.\n\
# This directory ignores everything in it, itself included, so the database,\n\
# locks and logs never show up in git and never block `git worktree remove`.\n\
*\n";

/// The template an earlier version wrote. It ended in `!.gitignore`, which left the
/// file itself untracked (and `git worktree remove` refusing the worktree).
const OLD_GITIGNORE_CONTENT: &str = "# CodeGraph data files — local to each machine, not for committing.\n\
# Ignore everything in .codegraph/ except this file itself, so transient\n\
# files (the database, locks, logs) never show up in git.\n\
*\n\
!.gitignore\n";

/// Name of the directory a linked worktree's index lives in, inside git's per-worktree
/// admin directory.
const WORKTREE_INDEX_DIR: &str = "codegraph";

/// The project's own `.codegraph/` (`root/.codegraph`), wherever the index really is.
pub fn local_codegraph_dir(project_root: &Path) -> PathBuf {
    project_root.join(codegraph_dir_name())
}

/// The directory that holds the project's index.
///
/// `root/.codegraph` when it has a `codegraph.db` (an explicit `codegraph init`, also in a
/// worktree). Otherwise, for a LINKED git worktree, git's per-worktree admin directory
/// (`<common .git>/worktrees/<name>/codegraph/`): git deletes it with the worktree, it never
/// shows in `git status`, and it works the same for a worktree inside or outside the main
/// checkout. A linked worktree that has a `root/.codegraph` directory without an index there
/// (an `init` that did not finish) keeps using it. Any other project: `root/.codegraph`.
pub fn get_codegraph_dir(project_root: &Path) -> PathBuf {
    let local = local_codegraph_dir(project_root);
    if local.join("codegraph.db").exists() {
        return local;
    }
    match linked_worktree_admin_dir(project_root) {
        Some(admin) if !is_real_dir(&local) => admin.join(WORKTREE_INDEX_DIR),
        _ => local,
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

/// The git admin directory of `dir` when `dir` is the top level of a LINKED worktree
/// (`git worktree add`): its `.git` is a file `gitdir: <admin dir>` and the admin directory
/// holds a `commondir` file. Filesystem checks only, never a `git` process. A submodule, a
/// clone with a separate git dir, and a worktree whose admin directory is gone are not linked
/// worktrees.
pub fn linked_worktree_admin_dir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    if !fs::metadata(&dot_git).ok()?.is_file() {
        return None;
    }
    let admin = git_file_target(dir, &dot_git)?;
    admin.join("commondir").is_file().then_some(admin)
}

/// The repository's common git directory, read from a linked worktree's admin directory's
/// `commondir` file (a path relative to the admin directory, or absolute).
pub fn common_dir_of(admin_dir: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(admin_dir.join("commondir")).ok()?;
    let target = text.lines().next()?.trim();
    (!target.is_empty()).then(|| crate::utils::lexical_resolve(admin_dir, target))
}

/// The main checkout of the repository a linked worktree belongs to: the parent of the common
/// directory when that is a `.git` directory. `None` for a bare repository.
pub fn main_checkout_of(admin_dir: &Path) -> Option<PathBuf> {
    let common = common_dir_of(admin_dir)?;
    if common.file_name()? != ".git" {
        return None;
    }
    common.parent().map(Path::to_path_buf)
}

/// The main checkout whose compiler stores (MIR, LLVM) a project reads: `Some` when
/// `project_root` is a linked worktree using an index kept in git's admin directory (a seeded
/// index), which never builds stores of its own. `None` for every other project, an explicit
/// `.codegraph/` in a worktree included.
pub fn borrowed_layer_root(project_root: &Path) -> Option<PathBuf> {
    let admin = linked_worktree_admin_dir(project_root)?;
    if get_codegraph_dir(project_root) != admin.join(WORKTREE_INDEX_DIR) {
        return None;
    }
    main_checkout_of(&admin)
}

/// Whether `project_root/.codegraph` itself holds an index (not git's admin directory).
pub fn has_local_index(project_root: &Path) -> bool {
    local_codegraph_dir(project_root)
        .join("codegraph.db")
        .exists()
}

/// Check if a project has been initialized with CodeGraph.
/// Requires both `.codegraph/` directory AND `codegraph.db` to exist.
pub fn is_initialized(project_root: &Path) -> bool {
    let dir = get_codegraph_dir(project_root);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => dir.join("codegraph.db").exists(),
        _ => false,
    }
}

/// Find the nearest parent directory containing `.codegraph/`.
///
/// Walks up from the given path to find a CodeGraph-initialized project,
/// similar to how git finds `.git/` directories.
///
/// The walk stops at a linked git worktree's top level (initialized or not): a
/// linked worktree is its own project root, and its index is seeded from the
/// main checkout's. It still crosses other checkout boundaries (a clone or a
/// submodule nested in an indexed project), so there it finds the outer
/// checkout's index. That is fine for reading (with the worktree notice),
/// never for writing: commands that write an index resolve it through
/// [`crate::sync::worktree::find_writable_codegraph_root`], which refuses an
/// index that [`checkout_below_index_root`] says belongs to another checkout.
pub fn find_nearest_codegraph_root(start_path: &Path) -> Option<PathBuf> {
    let mut current = crate::utils::lexical_resolve(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        &start_path.to_string_lossy(),
    );
    loop {
        if is_initialized(&current) {
            return Some(current);
        }
        // A linked worktree is its own project root: it never reads the main
        // checkout's index, it is seeded from it (`crate::sync::seed`).
        if linked_worktree_admin_dir(&current).is_some() {
            return Some(current);
        }
        {
            let parent = current.parent()?;
            current = parent.to_path_buf()
        }
    }
}

/// Whether `dir` is the top level of its own git checkout.
///
/// A checkout marks its top level with a `.git` entry: a directory for a
/// repository's working tree (the main checkout, or a clone nested inside
/// another project), a `gitdir:` file for a linked worktree (`git worktree
/// add`) or a clone with a separate git dir. Code above that entry belongs to
/// a different checkout, so an index found above it is someone else's.
///
/// A submodule is the exception. Its `.git` file points into the
/// superproject's `.git/modules/`; the superproject checks it out and indexes
/// its files (`git ls-files --recurse-submodules`), so a submodule stays part
/// of the superproject's checkout, like any plain subdirectory.
///
/// Filesystem checks only — one `stat`, plus reading a `.git` file when there
/// is one — never a `git` process.
pub fn is_git_checkout_root(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    match fs::metadata(&dot_git) {
        Ok(meta) if meta.is_dir() => true,
        Ok(meta) if meta.is_file() => !links_a_submodule(dir, &dot_git),
        _ => false,
    }
}

/// Whether the `.git` file `dot_git` in `dir` links a submodule's working
/// tree rather than a linked worktree or a separate-git-dir clone.
fn links_a_submodule(dir: &Path, dot_git: &Path) -> bool {
    let Some(git_dir) = git_file_target(dir, dot_git) else {
        return false;
    };
    // Every linked worktree's private git dir holds a `commondir` file (and
    // lives in `<common>/worktrees/<name>`); a submodule's git dir is a whole
    // repository and has neither.
    if git_dir.join("commondir").is_file()
        || git_dir.parent().and_then(Path::file_name) == Some(std::ffi::OsStr::new("worktrees"))
    {
        return false;
    }
    git_dir
        .components()
        .any(|component| component.as_os_str() == "modules")
}

/// The git dir a `.git` file points at (`gitdir: <path>`, relative paths
/// taken from the directory holding the file).
fn git_file_target(dir: &Path, dot_git: &Path) -> Option<PathBuf> {
    use std::io::Read;

    // A gitfile is one short line; never read more than a path's worth.
    let mut text = String::new();
    fs::File::open(dot_git)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    Some(crate::utils::lexical_resolve(dir, target))
}

/// The git checkout nested below `index_root` that `start_path` is in, if any.
///
/// Walks up from `start_path` to `index_root` (exclusive) and returns the
/// innermost checkout top level ([`is_git_checkout_root`]) passed on the way.
/// `Some` means the index at `index_root` belongs to a different checkout than
/// the one `start_path` is in — a worktree nested inside the main checkout, a
/// clone nested inside another project. `None` means `start_path` is a plain
/// subdirectory of `index_root`'s own checkout (a monorepo package, a
/// not-yet-created path), or that `index_root` is not above it at all.
///
/// Only an index that itself lives in a git checkout belongs to one. An index
/// over a plain directory (a multi-repo workspace such as `~/work/.codegraph`
/// above `~/work/a` and `~/work/b`) covers the repos inside it, so they are
/// never "another checkout".
pub fn checkout_below_index_root(start_path: &Path, index_root: &Path) -> Option<PathBuf> {
    let start = real_path_lenient(start_path);
    let root = real_path_lenient(index_root);
    if !start.starts_with(&root) || !root.ancestors().any(is_git_checkout_root) {
        return None;
    }
    start
        .ancestors()
        .take_while(|dir| *dir != root)
        .find(|dir| is_git_checkout_root(dir))
        .map(Path::to_path_buf)
}

/// `path` made absolute with symlinks resolved as far as it exists, so a
/// not-yet-created sub-path still compares equal to its real ancestors.
pub(crate) fn real_path_lenient(path: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let absolute = crate::utils::lexical_resolve(&cwd, &path.to_string_lossy());
    let mut missing = Vec::new();
    let mut existing = absolute.as_path();
    loop {
        if let Ok(real) = fs::canonicalize(existing) {
            return missing
                .iter()
                .rev()
                .fold(real, |real, part| real.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// Create the `.codegraph` directory structure.
/// Note: only errors if `codegraph.db` already exists, not just if `.codegraph/` exists.
///
/// This always makes the project's own `.codegraph/`, also in a linked worktree
/// (an explicit `init` there is a full private index, not a seeded one).
pub fn create_directory(project_root: &Path) -> Result<()> {
    // Only throw if CodeGraph is actually initialized here (db exists)
    if has_local_index(project_root) {
        return Err(CodeGraphError::other(format!(
            "CodeGraph already initialized in {}",
            project_root.display()
        )));
    }

    write_data_dir(&local_codegraph_dir(project_root))?;
    Ok(())
}

/// The project's index directory (`.codegraph/`, or a linked worktree's directory in git's
/// admin directory), created when missing. A `.codegraph/` gets its `.gitignore` (which
/// keeps everything in it out of git).
pub fn ensure_data_dir(project_root: &Path) -> Result<PathBuf> {
    let dir = get_codegraph_dir(project_root);
    if dir == local_codegraph_dir(project_root) {
        write_data_dir(&dir)?;
    } else {
        fs::create_dir_all(&dir)?;
    }
    Ok(dir)
}

fn write_data_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, GITIGNORE_CONTENT)?;
    }
    Ok(())
}

/// Rewrite a `.gitignore` that still has the template an earlier version wrote (the one that
/// left the file itself untracked) with the current one. A file anyone edited is left alone.
/// Called by the writes of an index (`index_all`, `sync`), never by a read.
pub fn refresh_gitignore(project_root: &Path) {
    let dir = get_codegraph_dir(project_root);
    if dir != local_codegraph_dir(project_root) {
        return;
    }
    let gitignore = dir.join(".gitignore");
    if fs::read_to_string(&gitignore).is_ok_and(|text| text == OLD_GITIGNORE_CONTENT) {
        let _ = fs::write(&gitignore, GITIGNORE_CONTENT);
    }
}

/// Result of validating the `.codegraph` directory structure.
#[derive(Debug, Clone)]
pub struct DirectoryValidation {
    pub valid: bool,
    pub errors: Vec<String>,
}

/// Check if the `.codegraph` directory has valid structure.
pub fn validate_directory(project_root: &Path) -> DirectoryValidation {
    let mut errors = Vec::new();
    let dir = get_codegraph_dir(project_root);

    match fs::metadata(&dir) {
        Err(_) => {
            errors.push("CodeGraph directory does not exist".to_string());
            return DirectoryValidation {
                valid: false,
                errors,
            };
        }
        Ok(meta) if !meta.is_dir() => {
            errors.push(".codegraph exists but is not a directory".to_string());
            return DirectoryValidation {
                valid: false,
                errors,
            };
        }
        Ok(_) => {}
    }

    // Auto-repair missing .gitignore (non-critical file)
    let gitignore = dir.join(".gitignore");
    if dir == local_codegraph_dir(project_root)
        && !gitignore.exists()
        && fs::write(&gitignore, GITIGNORE_CONTENT).is_err()
    {
        errors.push(
            ".gitignore missing in .codegraph directory and could not be created".to_string(),
        );
    }

    DirectoryValidation {
        valid: errors.is_empty(),
        errors,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn codegraph_home_honours_the_override_and_defaults_to_the_home_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let chosen = tmp.path().join("cg-home");
        assert_eq!(
            super::codegraph_home_for(Some(chosen.clone().into())),
            chosen
        );
        assert!(super::codegraph_home_for(Some("".into())).ends_with(super::CODEGRAPH_DIR));
        assert!(super::codegraph_home_for(None).ends_with(super::CODEGRAPH_DIR));
    }

    use super::*;

    #[test]
    fn codegraph_dir_override_accepts_only_a_plain_directory_name() {
        assert_eq!(codegraph_dir_name_for(None), ".codegraph");
        assert_eq!(
            codegraph_dir_name_for(Some(" .codegraph-ci ")),
            ".codegraph-ci"
        );
        for invalid in [".", "..", "a/dir", "a\\dir", "/absolute", "foo..bar"] {
            assert_eq!(codegraph_dir_name_for(Some(invalid)), ".codegraph");
        }
        assert!(is_codegraph_data_dir(".codegraph"));
        assert!(is_codegraph_data_dir(".codegraph-ci"));
    }

    #[test]
    fn create_and_validate_directory() {
        let tmp = tempfile::tempdir().unwrap();
        create_directory(tmp.path()).unwrap();
        let dir = get_codegraph_dir(tmp.path());
        assert!(dir.is_dir());
        assert!(dir.join(".gitignore").exists());
        // Not initialized until codegraph.db exists
        assert!(!is_initialized(tmp.path()));
        fs::write(dir.join("codegraph.db"), b"").unwrap();
        assert!(is_initialized(tmp.path()));
        // Second create must fail now that db exists
        assert!(create_directory(tmp.path()).is_err());
    }

    #[test]
    fn find_nearest_root_walks_up() {
        let tmp = tempfile::tempdir().unwrap();
        create_directory(tmp.path()).unwrap();
        fs::write(get_codegraph_dir(tmp.path()).join("codegraph.db"), b"").unwrap();
        let nested = tmp.path().join("a/b/c");
        fs::create_dir_all(&nested).unwrap();
        let found = find_nearest_codegraph_root(&nested).unwrap();
        assert_eq!(
            fs::canonicalize(found).unwrap(),
            fs::canonicalize(tmp.path()).unwrap()
        );
    }

    /// `root/.git` as a repository, `root/.git/worktrees/<name>` as a linked
    /// worktree's admin dir (with the `commondir` git writes there).
    fn fake_repo(root: &Path, worktrees: &[&str]) {
        fs::create_dir_all(root.join(".git")).unwrap();
        for name in worktrees {
            let admin = root.join(".git/worktrees").join(name);
            fs::create_dir_all(&admin).unwrap();
            fs::write(admin.join("commondir"), "../..\n").unwrap();
        }
    }

    fn fake_index(root: &Path) {
        create_directory(root).unwrap();
        fs::write(get_codegraph_dir(root).join("codegraph.db"), b"").unwrap();
    }

    fn real(path: &Path) -> PathBuf {
        fs::canonicalize(path).unwrap()
    }

    #[test]
    fn checkout_roots_are_git_dirs_and_worktree_files_but_not_submodules() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        fake_repo(&main, &["wt"]);
        assert!(is_git_checkout_root(&main));

        // Linked worktree nested inside the main checkout (absolute gitdir).
        let worktree = main.join(".claude/worktrees/wt");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
        )
        .unwrap();
        assert!(is_git_checkout_root(&worktree));

        // Submodule: relative gitdir into the superproject's .git/modules/.
        let submodule = main.join("vendor/lib");
        fs::create_dir_all(main.join(".git/modules/vendor/lib")).unwrap();
        fs::create_dir_all(&submodule).unwrap();
        fs::write(
            submodule.join(".git"),
            "gitdir: ../../.git/modules/vendor/lib\n",
        )
        .unwrap();
        assert!(!is_git_checkout_root(&submodule));

        // A worktree whose admin dir is gone still reads as a worktree, and a
        // gitfile that isn't one (or a separate-git-dir clone) is a boundary.
        let stale = main.join("stale");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join(".git"), "gitdir: /gone/.git/worktrees/stale\n").unwrap();
        assert!(is_git_checkout_root(&stale));
        let odd = main.join("odd");
        fs::create_dir_all(&odd).unwrap();
        fs::write(odd.join(".git"), "not a gitfile\n").unwrap();
        assert!(is_git_checkout_root(&odd));

        // Plain directories are not.
        assert!(!is_git_checkout_root(&main.join("vendor")));
        assert!(!is_git_checkout_root(tmp.path()));
    }

    #[test]
    fn a_nested_worktree_is_a_different_checkout_than_the_index_above_it() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        fake_repo(&main, &["wt"]);
        fake_index(&main);
        let worktree = main.join(".claude/worktrees/wt");
        fs::create_dir_all(worktree.join("src/deep")).unwrap();
        fs::write(
            worktree.join(".git"),
            "gitdir: ../../../.git/worktrees/wt\n",
        )
        .unwrap();

        // The walk stops at the linked worktree (its index is seeded from the main
        // checkout's), but the worktree is still the checkout that sits between.
        let found = find_nearest_codegraph_root(&worktree.join("src/deep")).unwrap();
        assert_eq!(real(&found), real(&worktree));
        for start in [
            worktree.clone(),
            worktree.join("src/deep"),
            worktree.join("not/yet/created"),
        ] {
            assert_eq!(
                checkout_below_index_root(&start, &main),
                Some(real(&worktree)),
                "{}",
                start.display()
            );
        }

        // With its own index the worktree resolves to itself.
        fake_index(&worktree);
        let found = find_nearest_codegraph_root(&worktree.join("src/deep")).unwrap();
        assert_eq!(real(&found), real(&worktree));
        assert_eq!(
            checkout_below_index_root(&worktree.join("src"), &found),
            None
        );
    }

    #[test]
    fn plain_subdirectories_and_submodules_belong_to_the_index_above_them() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        fake_repo(&main, &[]);
        fake_index(&main);
        let package = main.join("packages/app/src");
        fs::create_dir_all(&package).unwrap();
        assert_eq!(checkout_below_index_root(&package, &main), None);
        assert_eq!(checkout_below_index_root(&main, &main), None);
        // Monorepo sub-paths that don't exist yet (issue #238).
        assert_eq!(
            checkout_below_index_root(&main.join("new/dir"), &main),
            None
        );

        let submodule = main.join("vendor/lib");
        fs::create_dir_all(main.join(".git/modules/lib")).unwrap();
        fs::create_dir_all(submodule.join("src")).unwrap();
        fs::write(submodule.join(".git"), "gitdir: ../../.git/modules/lib\n").unwrap();
        assert_eq!(
            checkout_below_index_root(&submodule.join("src"), &main),
            None
        );

        // An index somewhere unrelated is never "above" the start.
        let elsewhere = tmp.path().join("elsewhere");
        fake_index(&elsewhere);
        assert_eq!(checkout_below_index_root(&package, &elsewhere), None);
    }

    #[test]
    fn a_repository_nested_below_an_indexed_checkout_is_a_different_checkout() {
        // A clone (`.git` directory) inside an indexed git project: the
        // index above it belongs to the outer checkout, not to it.
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        fake_repo(&project, &[]);
        fake_index(&project);
        let clone = project.join("vendor").join("repo");
        fake_repo(&clone, &[]);
        fs::create_dir_all(clone.join("src")).unwrap();
        assert_eq!(
            checkout_below_index_root(&clone.join("src"), &project),
            Some(real(&clone))
        );
    }

    #[test]
    fn repositories_in_an_indexed_plain_workspace_belong_to_its_index() {
        // `~/work/.codegraph` over `~/work/a` and `~/work/b`: the workspace
        // index covers the repos inside it, so they may read and write it.
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        fake_index(&workspace);
        let repo = workspace.join("repo");
        fake_repo(&repo, &[]);
        fs::create_dir_all(repo.join("src")).unwrap();
        assert_eq!(
            checkout_below_index_root(&repo.join("src"), &workspace),
            None
        );
    }

    #[test]
    fn a_linked_worktree_resolves_its_admin_dir_and_main_checkout_through_a_relative_commondir() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        // git writes a RELATIVE commondir ("../..") and, for a worktree made with relative
        // paths, a relative gitdir too.
        fake_repo(&main, &["wt"]);
        let admin = main.join(".git/worktrees/wt");
        let nested = main.join(".claude/worktrees/wt");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join(".git"), "gitdir: ../../../.git/worktrees/wt\n").unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            outside.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();

        for worktree in [&nested, &outside] {
            let found = linked_worktree_admin_dir(worktree).unwrap();
            assert_eq!(real(&found), real(&admin), "{}", worktree.display());
            assert_eq!(
                real(&common_dir_of(&found).unwrap()),
                real(&main.join(".git"))
            );
            assert_eq!(real(&main_checkout_of(&found).unwrap()), real(&main));
            // No index anywhere: the index directory is git's admin dir for the worktree.
            assert_eq!(get_codegraph_dir(worktree), found.join("codegraph"));
            assert_eq!(
                borrowed_layer_root(worktree).map(|root| real(&root)),
                Some(real(&main))
            );
            // An explicit index (or a started init) in the worktree wins and borrows nothing.
            let local = worktree.join(".codegraph");
            fs::create_dir_all(&local).unwrap();
            assert_eq!(get_codegraph_dir(worktree), local);
            assert!(borrowed_layer_root(worktree).is_none());
            fs::remove_dir_all(&local).unwrap();
        }

        // The main checkout, a submodule and a plain directory are not linked worktrees.
        assert_eq!(linked_worktree_admin_dir(&main), None);
        assert_eq!(get_codegraph_dir(&main), main.join(".codegraph"));
        assert_eq!(linked_worktree_admin_dir(tmp.path()), None);
        let submodule = main.join("vendor/lib");
        fs::create_dir_all(main.join(".git/modules/lib")).unwrap();
        fs::create_dir_all(&submodule).unwrap();
        fs::write(submodule.join(".git"), "gitdir: ../../.git/modules/lib\n").unwrap();
        assert_eq!(linked_worktree_admin_dir(&submodule), None);
        // A bare repository has no main checkout.
        let bare_admin = tmp.path().join("bare.git/worktrees/w");
        fs::create_dir_all(&bare_admin).unwrap();
        fs::write(bare_admin.join("commondir"), "../..\n").unwrap();
        assert_eq!(main_checkout_of(&bare_admin), None);
    }

    #[test]
    fn the_walk_up_stops_at_a_linked_worktree_even_without_an_index() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        fake_repo(&main, &["wt"]);
        fake_index(&main);
        let worktree = main.join(".claude/worktrees/wt");
        fs::create_dir_all(worktree.join("src/deep")).unwrap();
        fs::write(
            worktree.join(".git"),
            "gitdir: ../../../.git/worktrees/wt\n",
        )
        .unwrap();
        let found = find_nearest_codegraph_root(&worktree.join("src/deep")).unwrap();
        assert_eq!(real(&found), real(&worktree));
        assert!(!is_initialized(&worktree));
    }

    #[test]
    fn an_old_gitignore_template_is_replaced_and_an_edited_one_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        create_directory(tmp.path()).unwrap();
        let gitignore = get_codegraph_dir(tmp.path()).join(".gitignore");
        assert_eq!(fs::read_to_string(&gitignore).unwrap(), GITIGNORE_CONTENT);
        assert!(!GITIGNORE_CONTENT.contains("!.gitignore"));
        fs::write(&gitignore, OLD_GITIGNORE_CONTENT).unwrap();
        refresh_gitignore(tmp.path());
        assert_eq!(fs::read_to_string(&gitignore).unwrap(), GITIGNORE_CONTENT);
        fs::write(&gitignore, "*\n!keep\n").unwrap();
        refresh_gitignore(tmp.path());
        assert_eq!(fs::read_to_string(&gitignore).unwrap(), "*\n!keep\n");
    }
}
