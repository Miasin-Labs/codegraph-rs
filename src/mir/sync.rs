//! `codegraph mir sync`: one `cargo check --workspace --all-targets` with
//! the driver as `RUSTC_WORKSPACE_WRAPPER`, then the graphs it wrote go
//! into the store.
//!
//! Cargo rebuilds only the units whose inputs changed (`.codegraph/mir/
//! target` is the layer's own build directory); the driver writes a unit's
//! graphs to `.codegraph/mir/units/<crate>-<hash>.json` when it compiles
//! it, and cargo's `compiler-artifact` messages name every unit of the
//! run, fresh or rebuilt. A file's graphs are replaced only when it read
//! the same before and after the run; a library compiled both plainly and
//! as its test harness keeps the plain body and adds the test-only ones.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::lock::StoreLock;
use super::store::{Body, FileBodies, Store};
use super::{MirOptions, cargo, driver, hash_file, mir_dir};
use crate::utils::sha256_hex;

/// Store meta key: when the last workspace sync finished (epoch ms).
pub const SYNCED_AT_KEY: &str = "synced_at";
/// Store meta key: when the cargo run whose units were last stored ended
/// (epoch ms); unit files older than that are stored already.
const INGESTED_AT_KEY: &str = "ingested_at";

/// The project's Rust files' content hashes and a fingerprint of them, the
/// manifests and `tool`: what a sync's graphs were built from.
struct Inputs {
    fingerprint: String,
    files: BTreeMap<String, String>,
}

/// Hash `rust_files` (project-relative) and every manifest above them, with
/// `tool` (the driver's stamp).
fn hash_inputs(project_root: &Path, rust_files: &[String], tool: &str) -> Inputs {
    let files: BTreeMap<String, String> = rust_files
        .iter()
        .filter_map(|path| Some((path.clone(), hash_file(&project_root.join(path))?)))
        .collect();
    let mut manifests: Vec<String> = vec!["Cargo.toml".into(), "Cargo.lock".into()];
    for path in rust_files {
        // Each crate's manifest sits above its `src/`.
        if let Some((crate_dir, _)) = path.split_once("/src/") {
            manifests.push(format!("{crate_dir}/Cargo.toml"));
        }
    }
    manifests.sort();
    manifests.dedup();
    let mut summary = format!("{tool}\n");
    for (path, hash) in &files {
        summary.push_str(&format!("{path}\0{hash}\n"));
    }
    for manifest in &manifests {
        if let Some(hash) = hash_file(&project_root.join(manifest)) {
            summary.push_str(&format!("{manifest}\0{hash}\n"));
        }
    }
    Inputs {
        fingerprint: sha256_hex(summary.as_bytes()),
        files,
    }
}

pub(crate) fn lock_path(project_root: &Path) -> PathBuf {
    mir_dir(project_root).join("sync.lock")
}

fn units_dir(project_root: &Path) -> PathBuf {
    mir_dir(project_root).join("units")
}

/// The cargo log of the last sync.
pub fn log_path(project_root: &Path) -> PathBuf {
    mir_dir(project_root).join("cargo.log")
}

/// How a sync ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "status", content = "detail")]
pub enum SyncStatus {
    /// cargo ran (some crates may have failed: see `failedCrates`).
    Ran,
    /// No Rust file, manifest or toolchain changed since the last sync.
    Cached,
    /// Another sync holds the project's MIR lock.
    Busy,
    /// The budget ran out; the crates that finished were stored.
    TimedOut,
    /// No toolchain with `rustc-dev` (why).
    NoToolchain(String),
    /// cargo or the driver could not run (why).
    Failed(String),
    /// No Rust file of the project is in a cargo package (why): there is
    /// nothing to compile, which is not a failure.
    NothingToCompile(String),
}

/// What a sync did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirOutcome {
    pub status: SyncStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<String>,
    /// Cargo workspaces checked (every one holding a Rust file of the
    /// project).
    pub workspaces: usize,
    /// Crates (targets) cargo checked or found fresh.
    pub units: usize,
    /// Crates that did not compile: their files keep their previous graphs.
    pub failed_crates: Vec<String>,
    pub files_updated: usize,
    /// Files edited while cargo ran: not stored.
    pub files_changed_meanwhile: usize,
    pub bodies_written: usize,
    pub bodies_total: usize,
    /// Bodies rustc compiled but the driver could not convert, by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bodies_skipped: Vec<String>,
    pub duration_ms: u64,
}

impl MirOutcome {
    fn new(status: SyncStatus) -> Self {
        MirOutcome {
            status,
            toolchain: None,
            workspaces: 0,
            units: 0,
            failed_crates: Vec::new(),
            files_updated: 0,
            files_changed_meanwhile: 0,
            bodies_written: 0,
            bodies_total: 0,
            bodies_skipped: Vec::new(),
            duration_ms: 0,
        }
    }
}

/// Check the workspace and store every graph. `rust_files` are the
/// project's Rust files (project-relative, as the index lists them).
pub fn sync(project_root: &Path, rust_files: &[String], options: &MirOptions) -> MirOutcome {
    let started = Instant::now();
    // Taking the lock creates `.codegraph/mir/`: a project with no Rust
    // files and no store gets neither.
    if rust_files.is_empty() && !super::store::db_path(project_root).is_file() {
        return MirOutcome::new(SyncStatus::NothingToCompile(
            "the project has no Rust files".to_string(),
        ));
    }
    let Ok(Some(_lock)) = StoreLock::try_acquire(&lock_path(project_root)) else {
        return MirOutcome::new(SyncStatus::Busy);
    };
    let mut outcome = match run(project_root, rust_files, options) {
        Ok(outcome) => outcome,
        Err(why) => MirOutcome::new(why),
    };
    outcome.duration_ms = started.elapsed().as_millis() as u64;
    outcome
}

fn run(
    project_root: &Path,
    rust_files: &[String],
    options: &MirOptions,
) -> Result<MirOutcome, SyncStatus> {
    let failed = |error: crate::error::CodeGraphError| SyncStatus::Failed(error.to_string());
    // The index's Rust files and every file an earlier sync stored (one the
    // index has not seen yet still counts once its graphs are stored).
    let mut known: Vec<String> = rust_files.to_vec();
    if let Some(store) = Store::open(project_root, false).map_err(failed)? {
        known.extend(store.files().map_err(failed)?.into_keys());
    }
    known.sort();
    known.dedup();
    // Neither a toolchain nor a store is needed to find nothing to compile.
    if known.is_empty() {
        return Err(SyncStatus::NothingToCompile(
            "the project has no Rust files".to_string(),
        ));
    }
    let toolchain =
        driver::toolchain(options.toolchain.as_deref()).map_err(SyncStatus::NoToolchain)?;
    let driver_path =
        driver::ensure(&toolchain, &options.driver_home).map_err(SyncStatus::Failed)?;
    let stamp = driver::stamp(&toolchain);
    let mut store = Store::open(project_root, true)
        .map_err(failed)?
        .expect("created");
    let before = hash_inputs(project_root, &known, &format!("mir {stamp}"));
    if !options.force
        && store.meta("fingerprint").map_err(failed)?.as_deref()
            == Some(before.fingerprint.as_str())
    {
        let mut outcome = MirOutcome::new(SyncStatus::Cached);
        outcome.toolchain = Some(toolchain.name);
        outcome.bodies_total = store.body_count().map_err(failed)?;
        return Ok(outcome);
    }
    let dir = mir_dir(project_root);
    let units = units_dir(project_root);
    // Units cargo finds fresh keep the graphs an older driver wrote.
    if store.meta("driver").map_err(failed)?.as_deref() != Some(stamp.as_str()) {
        let _ = std::fs::remove_dir_all(dir.join("target"));
        let _ = std::fs::remove_dir_all(&units);
    }
    std::fs::create_dir_all(&units).map_err(|error| SyncStatus::Failed(error.to_string()))?;
    let ingested_before = store
        .meta(INGESTED_AT_KEY)
        .map_err(failed)?
        .and_then(|ms| ms.parse::<u64>().ok())
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms));
    let started = SystemTime::now();
    let workspaces = cargo::workspaces(&toolchain, project_root, &known);
    if workspaces.is_empty() {
        return Err(SyncStatus::NothingToCompile(format!(
            "none of the project's {} Rust files is in a cargo package",
            known.len()
        )));
    }
    let run = check_workspaces(project_root, &workspaces, &toolchain, &driver_path, options)?;
    let messages = run.messages;
    // Every unit file of this run is written by now.
    let checked = SystemTime::now();
    let after = hash_inputs(project_root, &known, &format!("mir {stamp}"));
    let mut outcome = MirOutcome::new(if run.timed_out {
        SyncStatus::TimedOut
    } else if messages.units.is_empty() {
        SyncStatus::Failed(cargo::tail(&log_path(project_root), 12))
    } else {
        SyncStatus::Ran
    });
    outcome.workspaces = workspaces.len();
    outcome.toolchain = Some(toolchain.name.clone());
    outcome.units = messages.units.len();
    outcome.failed_crates = messages.failed.iter().cloned().collect();
    let files = collect(
        project_root,
        &units,
        &messages.units,
        &before.files,
        &after.files,
        ingested_before,
        started,
        &mut outcome,
    )
    .map_err(failed)?;
    outcome.files_updated = files.len();
    outcome.bodies_written = store.replace_files(&files).map_err(failed)?;
    record_run(&mut store, project_root, &stamp, &toolchain.name, checked).map_err(failed)?;
    let complete = run.succeeded && !run.timed_out && before.files == after.files;
    if complete {
        store
            .set_meta("fingerprint", &after.fingerprint)
            .map_err(failed)?;
        remove_other_units(&units, &messages.units);
    }
    outcome.bodies_total = store.body_count().map_err(failed)?;
    Ok(outcome)
}

/// After a run's graphs are stored: forget deleted files, and note the
/// driver, the toolchain, when the run's cargo ended and when it finished.
fn record_run(
    store: &mut Store,
    project_root: &Path,
    stamp: &str,
    toolchain: &str,
    checked: SystemTime,
) -> crate::error::Result<()> {
    store.retain_files(|path| project_root.join(path).is_file())?;
    store.set_meta("driver", stamp)?;
    store.set_meta("toolchain", toolchain)?;
    let checked_ms = checked
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    store.set_meta(INGESTED_AT_KEY, &checked_ms.to_string())?;
    store.set_meta(SYNCED_AT_KEY, &crate::utils::now_ms().to_string())
}

/// `cargo check --workspace --all-targets` with the driver writing every
/// unit's graphs; `None` when the budget ran out.
/// How the cargo runs of a sync ended.
struct Checked {
    messages: Messages,
    /// Every workspace's cargo exited successfully.
    succeeded: bool,
    /// The budget ran out before every workspace was checked.
    timed_out: bool,
}

/// `cargo check --workspace --all-targets` of every cargo workspace the
/// project's Rust files belong to, one after the other within the budget,
/// with the driver writing every unit's graphs. Each workspace builds in its
/// own `.codegraph/mir/target/<workspace>`; cargo's messages go to
/// `cargo-<workspace>.jsonl` and every run's diagnostics to `cargo.log`.
fn check_workspaces(
    project_root: &Path,
    workspaces: &[PathBuf],
    toolchain: &driver::Toolchain,
    driver_path: &Path,
    options: &MirOptions,
) -> Result<Checked, SyncStatus> {
    let dir = mir_dir(project_root);
    let failed = |path: &Path, error: std::io::Error| {
        SyncStatus::Failed(format!("{}: {error}", path.display()))
    };
    let log = log_path(project_root);
    let mut log_file = File::create(&log).map_err(|error| failed(&log, error))?;
    let started = Instant::now();
    let mut checked = Checked {
        messages: Messages::default(),
        succeeded: true,
        timed_out: false,
    };
    for workspace in workspaces {
        let Some(budget) = options.sync_budget.checked_sub(started.elapsed()) else {
            checked.timed_out = true;
            break;
        };
        let name = workspace_name(project_root, workspace);
        let messages_path = dir.join(format!("cargo-{name}.jsonl"));
        let messages_file =
            File::create(&messages_path).map_err(|error| failed(&messages_path, error))?;
        use std::io::Write as _;
        let _ = writeln!(log_file, "== {}", workspace.display());
        let stderr = log_file.try_clone().map_err(|error| failed(&log, error))?;
        let mut command = cargo::command(
            toolchain,
            project_root,
            workspace,
            driver_path,
            &dir.join("target").join(&name),
        );
        command
            .args([
                "check",
                "--workspace",
                "--all-targets",
                "--keep-going",
                "--message-format=json",
            ])
            .env("CODEGRAPH_MIR_OUT", units_dir(project_root))
            .stdout(Stdio::from(messages_file))
            .stderr(Stdio::from(stderr));
        let exit = crate::utils::run_bounded(&mut command, budget)
            .map_err(|error| SyncStatus::Failed(format!("cannot run cargo: {error}")))?;
        checked.messages.extend(Messages::read(&messages_path));
        match exit {
            Some(status) => checked.succeeded &= status.success(),
            None => {
                checked.timed_out = true;
                break;
            }
        }
    }
    Ok(checked)
}

/// A workspace's directory name under `.codegraph/mir/target/`: its path
/// from the project root with `/` as `-` (`_` for the root itself).
fn workspace_name(project_root: &Path, workspace: &Path) -> String {
    let relative = workspace
        .strip_prefix(project_root)
        .unwrap_or(workspace)
        .to_string_lossy()
        .replace(['/', '\\'], "-");
    if relative.is_empty() {
        "_".to_string()
    } else {
        relative
    }
}

/// What cargo's JSON messages say about the run.
#[derive(Default)]
struct Messages {
    /// `<crate>-<hash>` of every unit built or found fresh.
    units: Vec<String>,
    /// Targets that reported an error.
    failed: std::collections::BTreeSet<String>,
}

#[derive(Deserialize)]
struct Message {
    reason: String,
    #[serde(default)]
    filenames: Vec<PathBuf>,
    target: Option<MessageTarget>,
    message: Option<CompilerMessage>,
}

#[derive(Deserialize)]
struct MessageTarget {
    name: String,
}

#[derive(Deserialize)]
struct CompilerMessage {
    level: String,
}

impl Messages {
    fn extend(&mut self, other: Messages) {
        for unit in other.units {
            if !self.units.contains(&unit) {
                self.units.push(unit);
            }
        }
        self.failed.extend(other.failed);
    }

    fn read(path: &Path) -> Messages {
        let mut messages = Messages::default();
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for line in text.lines() {
            let Ok(message) = serde_json::from_str::<Message>(line) else {
                continue;
            };
            match message.reason.as_str() {
                "compiler-artifact" => {
                    let unit = message.filenames.iter().find_map(|file| unit_name(file));
                    if let Some(unit) = unit.filter(|unit| !messages.units.contains(unit)) {
                        messages.units.push(unit);
                    }
                }
                "compiler-message" => {
                    let error = message.message.is_some_and(|m| m.level == "error");
                    if let Some(target) = message.target.filter(|_| error) {
                        messages.failed.insert(target.name);
                    }
                }
                _ => {}
            }
        }
        messages
    }
}

/// The unit an artifact belongs to, as the driver names its graphs:
/// `lib<crate>-<hash>.rmeta` or `<crate>-<hash>` (a test or binary) →
/// `<crate>-<hash>`; a file cargo names by directory instead
/// (`build/<pkg>/<hash>/out/build_script_build`) → `<stem>-<hash>`.
fn unit_name(file: &Path) -> Option<String> {
    let is_hash = |text: &str| text.len() == 16 && text.bytes().all(|b| b.is_ascii_hexdigit());
    let stem = file.file_stem()?.to_string_lossy().into_owned();
    let stem = stem.strip_prefix("lib").map(str::to_string).unwrap_or(stem);
    if stem.rsplit_once('-').is_some_and(|(_, hash)| is_hash(hash)) {
        return Some(stem);
    }
    let out = file.parent()?;
    let hash = out.parent()?.file_name()?.to_string_lossy();
    (out.file_name()? == "out" && is_hash(&hash)).then(|| format!("{stem}-{hash}"))
}

/// The units whose graphs are not stored yet: those the driver wrote since
/// the cargo run of the last ingest ended (cargo found the others fresh, so their files
/// still read as they did then), with every other unit of the same crate (a
/// library and its test harness are stored together). All of them when
/// nothing was ingested yet.
fn units_to_read<'a>(
    units_dir: &Path,
    units: &'a [String],
    ingested_before: Option<SystemTime>,
) -> Vec<&'a String> {
    let Some(since) = ingested_before else {
        return units.iter().collect();
    };
    let crate_of = |unit: &str| {
        unit.rsplit_once('-')
            .map_or(unit, |(name, _)| name)
            .to_string()
    };
    let written = |unit: &String| {
        std::fs::metadata(units_dir.join(format!("{unit}.json")))
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified >= since)
    };
    let crates: HashSet<String> = units
        .iter()
        .filter(|unit| written(unit))
        .map(|unit| crate_of(unit))
        .collect();
    units
        .iter()
        .filter(|unit| crates.contains(&crate_of(unit)))
        .collect()
}

/// The unit files the driver wrote for this run's units.
#[derive(Deserialize)]
struct UnitFile {
    test: bool,
    /// The unit's own source files (absolute), bodies or not.
    #[serde(default)]
    files: Vec<String>,
    bodies: Vec<Box<RawValue>>,
    /// Bodies the driver could not convert (`rustc_public` panics on types it
    /// does not lower yet, such as async closures).
    #[serde(default)]
    skipped: Vec<String>,
}

/// Every stored-to-be body of the run's units, by project-relative file,
/// for the files that read the same before and after the run.
fn collect(
    project_root: &Path,
    units_dir: &Path,
    units: &[String],
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    ingested_before: Option<SystemTime>,
    started: SystemTime,
    outcome: &mut MirOutcome,
) -> crate::error::Result<BTreeMap<String, FileBodies>> {
    let mut unlisted: HashMap<String, Option<String>> = HashMap::new();
    let root = project_root.canonicalize()?;
    let mut parsed: Vec<UnitFile> = units_to_read(units_dir, units, ingested_before)
        .into_iter()
        .filter_map(|unit| {
            let text = std::fs::read_to_string(units_dir.join(format!("{unit}.json"))).ok()?;
            serde_json::from_str(&text).ok()
        })
        .collect();
    // A library's plain build first: its test harness adds only test code.
    parsed.sort_by_key(|unit| unit.test);
    let mut files: BTreeMap<String, FileBodies> = BTreeMap::new();
    let mut seen: HashSet<(String, String, [u32; 4])> = HashSet::new();
    let mut changed: HashSet<String> = HashSet::new();
    let mut current = |relative: &str| -> Option<String> {
        match before.get(relative) {
            Some(hash) if after.get(relative) == Some(hash) => Some(hash.clone()),
            Some(_) => None,
            None => unlisted
                .entry(relative.to_string())
                .or_insert_with(|| unlisted_hash(&project_root.join(relative), started))
                .clone(),
        }
    };
    let relative_to_root = |file: &str| -> Option<String> {
        let relative = Path::new(file).strip_prefix(&root).ok()?;
        Some(relative.to_string_lossy().replace('\\', "/"))
    };
    for unit in parsed {
        for name in unit.skipped {
            if !outcome.bodies_skipped.contains(&name) {
                outcome.bodies_skipped.push(name);
            }
        }
        // Every source file of the unit, so one without bodies is current too.
        for file in &unit.files {
            let Some(relative) = relative_to_root(file) else {
                continue;
            };
            match current(&relative) {
                Some(hash) => {
                    files.entry(relative).or_insert_with(|| FileBodies {
                        hash,
                        bodies: Vec::new(),
                    });
                }
                None => {
                    changed.insert(relative);
                }
            }
        }
        for record in unit.bodies {
            let body = Body::parse(record)?;
            let Some(relative) = relative_to_root(&body.header.file) else {
                continue;
            };
            let Some(hash) = current(&relative) else {
                changed.insert(relative);
                continue;
            };
            if !seen.insert((relative.clone(), body.header.name.clone(), body.header.body)) {
                continue;
            }
            files
                .entry(relative)
                .or_insert_with(|| FileBodies {
                    hash,
                    bodies: Vec::new(),
                })
                .bodies
                .push(body);
        }
    }
    outcome.files_changed_meanwhile = changed.len();
    Ok(files)
}

/// A file nothing listed before the run, as it reads now: only when it was
/// last written before cargo started (else it may have changed meanwhile).
fn unlisted_hash(path: &Path, started: SystemTime) -> Option<String> {
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()?;
    (modified < started).then(|| hash_file(path)).flatten()
}

/// Drop unit files no unit of a complete run has (crates renamed or
/// removed, targets whose hash changed).
fn remove_other_units(units_dir: &Path, units: &[String]) {
    let keep: HashSet<String> = units.iter().map(|unit| format!("{unit}.json")).collect();
    let Ok(entries) = std::fs::read_dir(units_dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !keep.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_messages_name_every_unit_and_the_targets_that_failed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cargo.jsonl");
        let lines = [
            r#"{"reason":"compiler-artifact","target":{"name":"dep"},"filenames":["/t/debug/deps/libdep-0123456789abcdef.rmeta"],"fresh":true}"#,
            r#"{"reason":"compiler-artifact","target":{"name":"app"},"filenames":["/t/debug/deps/app-fedcba9876543210"]}"#,
            r#"{"reason":"compiler-artifact","target":{"name":"build-script-build"},"filenames":["/t/debug/build/x-1/build_script_build-00112233445566ff","/t/debug/build/x-1/build-script-build"]}"#,
            r#"{"reason":"compiler-artifact","target":{"name":"build-script-build"},"filenames":["/t/debug/build/y/a0b1c2d3e4f5a6b7/out/build_script_build"]}"#,
            r#"{"reason":"compiler-message","target":{"name":"broken"},"message":{"level":"error"}}"#,
            r#"{"reason":"compiler-message","target":{"name":"app"},"message":{"level":"warning"}}"#,
            r#"{"reason":"build-finished","success":false}"#,
            "not json",
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let messages = Messages::read(&path);
        assert_eq!(
            messages.units,
            [
                "dep-0123456789abcdef",
                "app-fedcba9876543210",
                "build_script_build-00112233445566ff",
                "build_script_build-a0b1c2d3e4f5a6b7"
            ]
        );
        assert_eq!(messages.failed.into_iter().collect::<Vec<_>>(), ["broken"]);
    }
}
