//! One file's refresh: `cargo rustc` of the target that holds it, with the
//! driver writing that file's bodies and stopping the compile.
//!
//! The target is built as its test harness (`--profile test`), so `#[cfg
//! (test)]` code has graphs too. Its own build directory (`.codegraph/mir/
//! probe-target`) keeps a running workspace sync from blocking it. A
//! unique `--cfg codegraph_mir_probe_<n>` marks the one unit the driver
//! stops in and makes cargo rebuild it: an interrupted compile still ends
//! with success, so the same flags would find it fresh next time.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::store::{Body, FileBodies, Store};
use super::{MirOptions, cargo, driver, mir_dir};
use crate::compiler::run::hash_file;

/// What a refresh did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    /// Bodies stored for the file.
    pub bodies: usize,
    /// The `cargo rustc` target selection that compiled it.
    pub target: Vec<String>,
}

#[derive(Deserialize)]
struct ProbeFile {
    bodies: Vec<Box<RawValue>>,
}

/// Recompile `relative` (project-relative) and store its bodies.
pub fn refresh_file(
    project_root: &Path,
    relative: &str,
    options: &MirOptions,
) -> Result<ProbeOutcome, String> {
    let absolute = project_root
        .join(relative)
        .canonicalize()
        .map_err(|error| format!("{relative}: {error}"))?;
    let toolchain = driver::toolchain(options.toolchain.as_deref())?;
    let driver_path = driver::ensure(&toolchain, &options.driver_home)?;
    let dir = absolute.parent().unwrap_or(project_root);
    let workspace = cargo::workspace_of(&toolchain, dir)?;
    let targets = cargo::targets_for(&toolchain, &workspace, &absolute)?;
    if targets.is_empty() {
        return Err(format!(
            "no cargo target of {} holds {relative}",
            workspace.display()
        ));
    }
    crate::directory::ensure_data_dir(project_root).map_err(|error| error.to_string())?;
    let dir = mir_dir(project_root);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let hash = hash_file(&absolute).ok_or_else(|| format!("cannot read {relative}"))?;
    let mut last_error = String::new();
    for target in &targets {
        match compile(
            &toolchain,
            &workspace,
            &driver_path,
            &dir,
            &absolute,
            target,
            options,
        ) {
            Ok(bodies) if bodies.is_empty() && target != targets.last().expect("non-empty") => {
                last_error = format!(
                    "{} {} compiles none of it",
                    target.package,
                    target.selector.join(" ")
                );
            }
            Ok(bodies) => {
                if hash_file(&absolute).as_ref() != Some(&hash) {
                    return Err(format!("{relative} changed while it compiled"));
                }
                let count = bodies.len();
                let mut store = Store::open(project_root, true)
                    .map_err(|error| error.to_string())?
                    .expect("created");
                let files = BTreeMap::from([(relative.to_string(), FileBodies { hash, bodies })]);
                store
                    .replace_files(&files)
                    .map_err(|error| error.to_string())?;
                return Ok(ProbeOutcome {
                    bodies: count,
                    target: target.selector.clone(),
                });
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn compile(
    toolchain: &driver::Toolchain,
    workspace: &Path,
    driver_path: &Path,
    dir: &Path,
    file: &Path,
    target: &cargo::FileTarget,
    options: &MirOptions,
) -> Result<Vec<Body>, String> {
    let nonce = format!("{}_{}", std::process::id(), crate::utils::now_ms());
    let out = dir.join(format!("probe-{nonce}.json"));
    let log = dir.join("probe.log");
    let log_file =
        std::fs::File::create(&log).map_err(|error| format!("{}: {error}", log.display()))?;
    let mut command = cargo::command(toolchain, workspace, driver_path, &dir.join("probe-target"));
    command
        .args(["rustc", "-p", &target.package])
        .args(&target.selector)
        .args(["--profile", "test", "--", "--cfg"])
        .arg(format!("codegraph_mir_probe_{nonce}"))
        .env("CODEGRAPH_MIR_FILE", file)
        .env("CODEGRAPH_MIR_PROBE_OUT", &out)
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));
    let exit = crate::utils::run_bounded(&mut command, options.probe_budget)
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    let text = std::fs::read_to_string(&out);
    let _ = std::fs::remove_file(&out);
    match (exit, text) {
        (None, _) => Err(format!("compiling {} ran out of time", file.display())),
        (Some(_), Ok(text)) => {
            let probe: ProbeFile =
                serde_json::from_str(&text).map_err(|error| error.to_string())?;
            probe
                .bodies
                .into_iter()
                .map(|record| Body::parse(record).map_err(|error| error.to_string()))
                .collect()
        }
        (Some(_), Err(_)) => Err(format!(
            "{} {} did not compile:\n{}",
            target.package,
            target.selector.join(" "),
            cargo::tail(&log, 15)
        )),
    }
}
