//! One file's refresh: `cargo rustc` of the target that holds it, with the
//! driver writing that file's bodies and stopping the compile.
//!
//! The target is built as its test harness (`--profile test`), so `#[cfg
//! (test)]` code has graphs too. Its own build directory (`.codegraph/mir/
//! probe-target`) keeps a running workspace sync from blocking it. A
//! unique `--cfg codegraph_mir_probe_<n>` marks the one unit the driver
//! stops in and makes cargo rebuild it: an interrupted compile still ends
//! with success, so the same flags would find it fresh next time. A file no cargo target holds
//! is compiled on its own (`rustc` on the file as a crate root, its tests first).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::store::{Body, FileBodies, Store};
use super::{MirOptions, cargo, driver, mir_dir};
use crate::layer::hash_file;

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
    /// The probed file when the crate holds it (the driver lists only that one).
    #[serde(default)]
    files: Vec<String>,
    bodies: Vec<Box<RawValue>>,
}

impl ProbeFile {
    /// The bodies, or `None` when the crate does not hold the file.
    fn into_bodies(self) -> Result<Option<Vec<Body>>, String> {
        if self.files.is_empty() && self.bodies.is_empty() {
            return Ok(None);
        }
        self.bodies
            .into_iter()
            .map(|record| Body::parse(record).map_err(|error| error.to_string()))
            .collect::<Result<Vec<Body>, String>>()
            .map(Some)
    }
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
    let (toolchain, driver_path) =
        driver::toolchain_with_driver(options.toolchain.as_deref(), &options.driver_home).map_err(
            |error| match error {
                driver::DriverError::NoToolchain(why) | driver::DriverError::Build(why) => why,
            },
        )?;
    crate::directory::ensure_data_dir(project_root).map_err(|error| error.to_string())?;
    let dir = mir_dir(project_root);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let hash = hash_file(&absolute).ok_or_else(|| format!("cannot read {relative}"))?;
    let package = absolute
        .parent()
        .and_then(|parent| cargo::workspace_of(&toolchain.name, parent).ok())
        .and_then(|workspace| {
            let targets = cargo::targets_for(&toolchain.name, &workspace, &absolute).ok()?;
            (!targets.is_empty()).then_some((workspace, targets))
        });
    // A file no cargo target holds (a loose script, a fixture the tests compile by hand) is
    // compiled on its own as a crate root: when no package's directory holds it, or when a
    // workspace sync compiled every target and never met it (cargo's targets would then each
    // be compiled for nothing).
    let outside = match &package {
        None => true,
        Some(_) => missed_by_sync(project_root, relative),
    };
    if outside {
        match standalone(
            &toolchain,
            project_root,
            &driver_path,
            &dir,
            &absolute,
            options,
        ) {
            Ok((bodies, how)) => {
                return store_bodies(project_root, relative, &absolute, hash, bodies, how);
            }
            Err(error) if package.is_none() => return Err(error),
            Err(_) => {}
        }
    }
    let Some((workspace, targets)) = package else {
        unreachable!("returned above")
    };
    let mut last_error = String::new();
    for target in &targets {
        match compile(
            &toolchain,
            project_root,
            &workspace,
            &driver_path,
            &dir,
            &absolute,
            target,
            options,
        ) {
            Ok(None) => {
                last_error = format!(
                    "{} {} does not hold it",
                    target.package,
                    target.selector.join(" ")
                );
            }
            Ok(Some(bodies)) => {
                return store_bodies(
                    project_root,
                    relative,
                    &absolute,
                    hash,
                    bodies,
                    target.selector.clone(),
                );
            }
            Err(error) => last_error = error,
        }
    }
    if !outside
        && let Ok((bodies, how)) = standalone(
            &toolchain,
            project_root,
            &driver_path,
            &dir,
            &absolute,
            options,
        )
    {
        return store_bodies(project_root, relative, &absolute, hash, bodies, how);
    }
    Err(last_error)
}

/// A workspace sync ran to the end and no unit it compiled has `relative` among its files.
fn missed_by_sync(project_root: &Path, relative: &str) -> bool {
    let Ok(Some(store)) = Store::open(project_root, false) else {
        return false;
    };
    let synced = store
        .meta(super::sync::SYNCED_AT_KEY)
        .ok()
        .flatten()
        .is_some();
    synced
        && store
            .files()
            .is_ok_and(|files| !files.contains_key(relative))
}

/// rustc's log from its first error on (at most 15 lines): the error that stopped the build, where
/// the log's end holds only the summary.
fn first_error(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let first = lines
        .iter()
        .position(|line| line.starts_with("error"))
        .unwrap_or(0);
    lines[first..]
        .iter()
        .take(15)
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Store `bodies` as the graphs of `relative`, unless the file changed while it compiled.
fn store_bodies(
    project_root: &Path,
    relative: &str,
    absolute: &Path,
    hash: String,
    bodies: Vec<Body>,
    target: Vec<String>,
) -> Result<ProbeOutcome, String> {
    if hash_file(absolute).as_ref() != Some(&hash) {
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
    Ok(ProbeOutcome {
        bodies: count,
        target,
    })
}

/// The ways a file outside every cargo target is tried as a crate root: its tests and its code,
/// newest edition first.
const STANDALONE: [(&str, &[&str]); 4] = [
    ("2024", &["--test"]),
    ("2024", &["--crate-type", "lib"]),
    ("2021", &["--test"]),
    ("2021", &["--crate-type", "lib"]),
];

/// `file` compiled by the driver as a crate of its own (no dependencies but the standard
/// library), the first way of [`STANDALONE`] that compiles.
fn standalone(
    toolchain: &driver::Toolchain,
    project_root: &Path,
    driver_path: &Path,
    dir: &Path,
    file: &Path,
    options: &MirOptions,
) -> Result<(Vec<Body>, Vec<String>), String> {
    let rustc = toolchain.sysroot.join("bin").join("rustc");
    let name: String = file
        .file_stem()
        .map(|stem| {
            stem.to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect()
        })
        .unwrap_or_else(|| "standalone".to_string());
    let crate_name = if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{name}")
    } else {
        name
    };
    let log = dir.join("probe.log");
    let mut last_error = String::new();
    for (edition, kind) in STANDALONE {
        let nonce = format!("{}_{}", std::process::id(), crate::utils::now_ms());
        let out = dir.join(format!("probe-{nonce}.json"));
        let log_file =
            std::fs::File::create(&log).map_err(|error| format!("{}: {error}", log.display()))?;
        let mut command = std::process::Command::new(driver_path);
        command
            .arg(&rustc)
            .arg(file)
            .args([
                "--edition",
                edition,
                "--crate-name",
                &crate_name,
                "--emit=metadata",
                "--cap-lints",
                "allow",
            ])
            .args(kind)
            .arg("--out-dir")
            .arg(dir.join("probe-target"))
            .arg("--cfg")
            .arg(format!("codegraph_mir_probe_{nonce}"))
            .env("CODEGRAPH_MIR_FILE", file)
            .env("CODEGRAPH_MIR_PROBE_OUT", &out)
            .env(cargo::ROOT_VAR, project_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file));
        let exit = crate::utils::run_bounded(&mut command, options.within(options.probe_budget))
            .map_err(|error| format!("cannot run the driver: {error}"))?;
        let text = std::fs::read_to_string(&out);
        let _ = std::fs::remove_file(&out);
        let how: Vec<String> = ["rustc", "--edition", edition]
            .iter()
            .map(|s| s.to_string())
            .chain(kind.iter().map(|s| s.to_string()))
            .collect();
        match (exit, text) {
            (None, _) => return Err(format!("compiling {} ran out of time", file.display())),
            (Some(_), Ok(text)) => {
                let probe: ProbeFile =
                    serde_json::from_str(&text).map_err(|error| error.to_string())?;
                let bodies = probe.into_bodies()?.unwrap_or_default();
                return Ok((bodies, how));
            }
            (Some(_), Err(_)) => last_error = first_error(&log),
        }
    }
    Err(format!(
        "{} is in no cargo target and does not compile on its own:\n{last_error}",
        file.display()
    ))
}

#[allow(clippy::too_many_arguments)]
fn compile(
    toolchain: &driver::Toolchain,
    project_root: &Path,
    workspace: &Path,
    driver_path: &Path,
    dir: &Path,
    file: &Path,
    target: &cargo::FileTarget,
    options: &MirOptions,
) -> Result<Option<Vec<Body>>, String> {
    let nonce = format!("{}_{}", std::process::id(), crate::utils::now_ms());
    let out = dir.join(format!("probe-{nonce}.json"));
    let log = dir.join("probe.log");
    let log_file =
        std::fs::File::create(&log).map_err(|error| format!("{}: {error}", log.display()))?;
    let mut command = cargo::command(
        toolchain,
        project_root,
        workspace,
        driver_path,
        &dir.join("probe-target"),
    );
    command
        .args(["rustc", "-p", &target.package])
        .args(&target.selector)
        .args(["--profile", "test", "--", "--cfg"])
        .arg(format!("codegraph_mir_probe_{nonce}"))
        .env("CODEGRAPH_MIR_FILE", file)
        .env("CODEGRAPH_MIR_PROBE_OUT", &out)
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));
    let exit = crate::utils::run_bounded(&mut command, options.within(options.probe_budget))
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    let text = std::fs::read_to_string(&out);
    let _ = std::fs::remove_file(&out);
    match (exit, text) {
        (None, _) => Err(format!("compiling {} ran out of time", file.display())),
        (Some(_), Ok(text)) => serde_json::from_str::<ProbeFile>(&text)
            .map_err(|error| error.to_string())?
            .into_bodies(),
        (Some(_), Err(_)) => Err(format!(
            "{} {} did not compile:\n{}",
            target.package,
            target.selector.join(" "),
            first_error(&log)
        )),
    }
}
