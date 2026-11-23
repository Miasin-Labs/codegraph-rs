//! Running cargo for the MIR layer: the command shape both passes share,
//! bounded by a deadline (the whole process group is killed when it
//! passes), and the targets that hold a file.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

use super::driver::Toolchain;

/// `cargo +<toolchain>` in `workspace`, building in `target_dir` with the
/// driver as `RUSTC_WORKSPACE_WRAPPER`.
pub(super) fn command(
    toolchain: &Toolchain,
    workspace: &Path,
    driver: &Path,
    target_dir: &Path,
) -> Command {
    let mut command = Command::new("cargo");
    command
        .arg(format!("+{}", toolchain.name))
        .current_dir(workspace)
        .env("RUSTC_WORKSPACE_WRAPPER", driver)
        .env("CARGO_TARGET_DIR", target_dir)
        // A shared unit cache (patched cargo's `-Zunit-cache`) keys units by
        // `rustc -vV`, which two locally built toolchains can share while
        // their std differs: never read or fill it from these builds.
        .env("CARGO_UNSTABLE_UNIT_CACHE", "false")
        .envs(rust_checkout_env(workspace))
        .stdin(Stdio::null());
    command
}

/// The environment bootstrap (`./x`) gives the compiler crates, for a
/// workspace that is a rust-lang/rust checkout: their sources read these
/// with `env!`, and their build scripts refuse to run outside bootstrap
/// unless `RUSTC_BOOTSTRAP` is set. Empty for any other workspace.
fn rust_checkout_env(workspace: &Path) -> Vec<(&'static str, String)> {
    if !workspace.join("x.py").is_file() || !workspace.join("src/bootstrap").is_dir() {
        return Vec::new();
    }
    let read = |path: &str| {
        std::fs::read_to_string(workspace.join(path))
            .map(|text| text.trim().to_string())
            .unwrap_or_default()
    };
    vec![
        ("RUSTC_BOOTSTRAP", "1".to_string()),
        ("CFG_RELEASE", read("src/version")),
        ("CFG_RELEASE_CHANNEL", read("src/ci/channel")),
        ("RUSTC_INSTALL_BINDIR", "bin".to_string()),
    ]
}

/// The last lines of a log.
pub(super) fn tail(log: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let kept: Vec<&str> = text.lines().rev().take(lines).collect();
    kept.into_iter().rev().collect::<Vec<_>>().join("\n")
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_root: PathBuf,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
    src_path: PathBuf,
}

/// A cargo target that may compile a file: `cargo rustc -p <package>
/// <selector>` builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileTarget {
    pub package: String,
    pub selector: Vec<String>,
}

/// The workspace root of `project_root` (`cargo metadata --no-deps`).
pub(super) fn workspace_of(toolchain: &Toolchain, project_root: &Path) -> Result<PathBuf, String> {
    Ok(metadata(toolchain, project_root)?.workspace_root)
}

fn metadata(toolchain: &Toolchain, dir: &Path) -> Result<Metadata, String> {
    let output = Command::new("cargo")
        .arg(format!("+{}", toolchain.name))
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("cargo metadata failed: {}", stderr.trim()));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| format!("cargo metadata: {error}"))
}

/// The targets whose module tree may hold `file` (absolute), the likeliest
/// first: a target whose root is the file, then by how deep the target's
/// directory is, a library before binaries, tests and examples sharing it.
/// Build scripts are never chosen.
pub(super) fn targets_for(
    toolchain: &Toolchain,
    workspace: &Path,
    file: &Path,
) -> Result<Vec<FileTarget>, String> {
    let metadata = metadata(toolchain, workspace)?;
    let mut found: Vec<(bool, usize, u8, FileTarget)> = Vec::new();
    for package in &metadata.packages {
        for target in &package.targets {
            let Some(dir) = target.src_path.parent() else {
                continue;
            };
            if !file.starts_with(dir) {
                continue;
            }
            let kind = target.kind.first().map(String::as_str).unwrap_or("");
            let (rank, selector) = match kind {
                "lib" | "rlib" | "dylib" | "proc-macro" | "cdylib" | "staticlib" => {
                    (0, vec!["--lib".to_string()])
                }
                "bin" => (1, vec!["--bin".to_string(), target.name.clone()]),
                "test" => (2, vec!["--test".to_string(), target.name.clone()]),
                "bench" => (3, vec!["--bench".to_string(), target.name.clone()]),
                "example" => (4, vec!["--example".to_string(), target.name.clone()]),
                _ => continue,
            };
            let exact = target.src_path == file;
            found.push((
                exact,
                dir.components().count(),
                rank,
                FileTarget {
                    package: package.name.clone(),
                    selector,
                },
            ));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    let mut targets: Vec<FileTarget> = Vec::new();
    for (_, _, _, target) in found {
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    Ok(targets)
}
