//! The rustc driver of the MIR layer: its source is embedded here
//! (`mir-driver/main.rs`) and compiled with plain `rustc` against the
//! chosen toolchain's `rustc-dev` component, once per toolchain build,
//! into `<codegraph home>/mir-driver/<stamp>/`.
//!
//! The stamp covers the source and the toolchain's `librustc_driver`
//! (name, size and modification time): a toolchain rebuilt from the same
//! commit keeps `rustc -vV` but gets a new library, and a driver linked
//! against the old one no longer loads.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::layer::StoreLock;
use crate::utils::sha256_hex;

/// The driver's source.
pub const SOURCE: &str = include_str!("../../mir-driver/main.rs");
/// Toolchains tried, in order, when none is configured: a relink-don't-
/// rebuild compiler first (cargo then re-checks a dependent crate only when
/// the public API it uses changed), then nightly builds.
const DEFAULT_TOOLCHAINS: [&str; 3] = ["rustc-rdr-dev", "rustc-master", "nightly"];
/// How long a build waits for another process building the same driver.
const BUILD_WAIT: Duration = Duration::from_secs(600);

/// A rustup toolchain that has the compiler's own crates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub name: String,
    pub sysroot: PathBuf,
}

/// The toolchain and the driver built for it: `configured`, else the first of
/// [`DEFAULT_TOOLCHAINS`] with the `rustc-dev` component whose driver builds (a toolchain whose
/// compiler and `rustc-dev` crates come from different builds has the files but cannot link
/// them). With none, the first failure.
pub fn toolchain_with_driver(
    configured: Option<&str>,
    home: &Path,
) -> Result<(Toolchain, PathBuf), DriverError> {
    let candidates: Vec<&str> = match configured {
        Some(name) => vec![name],
        None => DEFAULT_TOOLCHAINS.to_vec(),
    };
    let mut first_failure = None;
    for name in candidates {
        let Ok(toolchain) = toolchain(Some(name)) else {
            continue;
        };
        match ensure(&toolchain, home) {
            Ok(driver) => return Ok((toolchain, driver)),
            Err(why) => {
                first_failure.get_or_insert(why);
            }
        }
    }
    Err(match first_failure {
        Some(why) => DriverError::Build(why),
        None => DriverError::NoToolchain(toolchain(configured).err().unwrap_or_default()),
    })
}

/// Why no driver could be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    /// No candidate toolchain has the `rustc-dev` component.
    NoToolchain(String),
    /// Every candidate's driver failed to build; the first one's error.
    Build(String),
}

/// The toolchain to build with: `configured`, else the first of
/// [`DEFAULT_TOOLCHAINS`] that has the `rustc-dev` component.
pub fn toolchain(configured: Option<&str>) -> Result<Toolchain, String> {
    let candidates: Vec<&str> = match configured {
        Some(name) => vec![name],
        None => DEFAULT_TOOLCHAINS.to_vec(),
    };
    for name in &candidates {
        let Some(sysroot) = sysroot(name) else {
            continue;
        };
        if has_rustc_dev(&sysroot) {
            return Ok(Toolchain {
                name: (*name).to_string(),
                sysroot,
            });
        }
    }
    Err(format!(
        "no toolchain with the rustc-dev component (tried {}): `rustup component add rustc-dev \
         llvm-tools --toolchain nightly`, or set CODEGRAPH_MIR_TOOLCHAIN",
        candidates.join(", ")
    ))
}

fn sysroot(toolchain: &str) -> Option<PathBuf> {
    let output = Command::new("rustc")
        .arg(format!("+{toolchain}"))
        .args(["--print", "sysroot"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then(|| PathBuf::from(text))
}

/// `rustc-dev` puts `librustc_public-*.rlib` under `lib/rustlib/<host>/lib`.
fn has_rustc_dev(sysroot: &Path) -> bool {
    let Ok(hosts) = std::fs::read_dir(sysroot.join("lib/rustlib")) else {
        return false;
    };
    hosts.filter_map(Result::ok).any(|host| {
        std::fs::read_dir(host.path().join("lib")).is_ok_and(|files| {
            files.filter_map(Result::ok).any(|file| {
                let name = file.file_name().to_string_lossy().into_owned();
                name.starts_with("librustc_public-") && name.ends_with(".rlib")
            })
        })
    })
}

/// The stamp of the driver built from [`SOURCE`] for `toolchain`.
pub fn stamp(toolchain: &Toolchain) -> String {
    let mut summary = format!("{}\n{}\n", toolchain.name, sha256_hex(SOURCE.as_bytes()));
    let mut libraries: Vec<PathBuf> = std::fs::read_dir(toolchain.sysroot.join("lib"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("librustc_driver-"))
                })
                .collect()
        })
        .unwrap_or_default();
    // The `rustc-dev` crates the driver links: a toolchain repaired by reinstalling only them
    // keeps its `librustc_driver`, and must not keep a failed build.
    if let Ok(hosts) = std::fs::read_dir(toolchain.sysroot.join("lib/rustlib")) {
        for host in hosts.filter_map(Result::ok) {
            if let Ok(files) = std::fs::read_dir(host.path().join("lib")) {
                libraries.extend(
                    files
                        .filter_map(Result::ok)
                        .map(|f| f.path())
                        .filter(|path| {
                            path.file_name().is_some_and(|name| {
                                let name = name.to_string_lossy();
                                name.starts_with("librustc_public-") && name.ends_with(".rlib")
                            })
                        }),
                );
            }
        }
    }
    libraries.sort();
    for library in &libraries {
        let meta = std::fs::metadata(library).ok();
        let modified = meta
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos());
        summary.push_str(&format!(
            "{} {} {modified}\n",
            library.display(),
            meta.map_or(0, |meta| meta.len())
        ));
    }
    sha256_hex(summary.as_bytes())[..16].to_string()
}

/// The driver for `toolchain`, built under `home` when missing. A build that failed is not
/// tried again for the same toolchain and driver source (its directory is keyed by both).
pub fn ensure(toolchain: &Toolchain, home: &Path) -> Result<PathBuf, String> {
    let dir = home.join("mir-driver").join(stamp(toolchain));
    let exe = dir.join("codegraph-mir-driver");
    if exe.is_file() {
        return Ok(exe);
    }
    let failed = dir.join("build.failed");
    if let Ok(why) = std::fs::read_to_string(&failed) {
        return Err(why);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let lock_path = dir.join("build.lock");
    let started = std::time::Instant::now();
    let _lock = loop {
        match StoreLock::try_acquire(&lock_path) {
            Ok(Some(lock)) => break lock,
            Ok(None) if started.elapsed() < BUILD_WAIT => {
                std::thread::sleep(Duration::from_millis(200));
            }
            Ok(None) => return Err("another process is building the MIR driver".into()),
            Err(error) => return Err(format!("cannot lock {}: {error}", lock_path.display())),
        }
    };
    if exe.is_file() {
        return Ok(exe);
    }
    let source = dir.join("main.rs");
    std::fs::write(&source, SOURCE)
        .map_err(|error| format!("cannot write {}: {error}", source.display()))?;
    let temp = dir.join("codegraph-mir-driver.tmp");
    let output = Command::new("rustc")
        .arg(format!("+{}", toolchain.name))
        .args([
            "--edition",
            "2024",
            "-O",
            "--crate-name",
            "codegraph_mir_driver",
        ])
        .arg(&source)
        .arg("-o")
        .arg(&temp)
        // The driver links the toolchain's librustc_driver and libLLVM. A
        // locally built toolchain keeps libLLVM only in `lib/` (rustup's
        // rustc-dev also has it under `lib/rustlib/<host>/lib`); the rpath
        // finds them at run time without rustup's LD_LIBRARY_PATH.
        .arg("-L")
        .arg(format!(
            "native={}",
            toolchain.sysroot.join("lib").display()
        ))
        .arg("-C")
        .arg(format!(
            "link-args=-Wl,-rpath,{}",
            toolchain.sysroot.join("lib").display()
        ))
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run rustc: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(20).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        let why = format!(
            "building the MIR driver with {} failed:\n{}",
            toolchain.name,
            tail.join("\n")
        );
        let _ = std::fs::write(&failed, &why);
        return Err(why);
    }
    std::fs::rename(&temp, &exe)
        .map_err(|error| format!("cannot install the MIR driver: {error}"))?;
    Ok(exe)
}
