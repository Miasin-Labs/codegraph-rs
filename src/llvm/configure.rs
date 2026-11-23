//! A CMake or Meson project without a compile database gets one: the LLVM layer configures it
//! with clang into its own build directory, `.codegraph/llvm/cmake/` (or `meson/`), bounded. A
//! configure that fails or runs out of time leaves no directory behind, and a directory counts
//! only once its configure finished (a marker file), so an interrupted one is configured again.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{llvm_dir, run_captured};
use crate::layer::hash_file;

/// How long configuring a project may take.
pub(super) const CONFIGURE_BUDGET: Duration = Duration::from_secs(600);

/// Written into a build directory once its configure succeeded.
const CONFIGURED: &str = ".codegraph-configured";

/// `.codegraph/llvm/configure.failed`: the hash of the build file whose configure failed, and
/// why.
const FAILED: &str = "configure.failed";

/// The build systems the layer can configure, by the file at the project root.
const SYSTEMS: [(&str, &str); 2] = [("cmake", "CMakeLists.txt"), ("meson", "meson.build")];

/// What configuring did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Configure {
    /// The database it wrote.
    Configured(PathBuf),
    /// Why it failed: the tool's first error line, or its budget.
    Failed(String),
    /// The project has no `CMakeLists.txt` or `meson.build` at its root.
    NoBuildSystem,
}

/// The compile database a finished configure of `root` wrote, if any.
pub(super) fn generated_database(root: &Path) -> Option<PathBuf> {
    SYSTEMS.iter().find_map(|(system, _)| {
        let dir = llvm_dir(root).join(system);
        let database = dir.join("compile_commands.json");
        (dir.join(CONFIGURED).is_file() && database.is_file()).then_some(database)
    })
}

/// Whether the project has a build system the layer can configure.
pub(super) fn configurable(root: &Path) -> bool {
    SYSTEMS.iter().any(|(_, file)| root.join(file).is_file())
}

/// Configure the project with clang into the layer's build directory (CMake with Ninja when
/// it is installed, else Meson) within `budget`, and return its database. A build file that
/// failed to configure is not configured again until it changes (or `force`): the background
/// syncs after every index sync would otherwise run the same failing configure each time.
pub(super) fn configure(root: &Path, budget: Duration, force: bool) -> Configure {
    let Some((system, file)) = SYSTEMS.iter().find(|(_, file)| root.join(file).is_file()) else {
        return Configure::NoBuildSystem;
    };
    let stamp = hash_file(&root.join(file)).unwrap_or_default();
    let failed_before = llvm_dir(root).join(FAILED);
    if !force
        && let Ok(text) = std::fs::read_to_string(&failed_before)
        && let Some((hash, why)) = text.split_once('\n')
        && hash == stamp
    {
        return Configure::Failed(format!(
            "{why} (as when {file} last changed; `codegraph llvm sync --force` configures again)"
        ));
    }
    let layer = llvm_dir(root);
    let dir = layer.join(system);
    // A directory left by an interrupted configure is no database.
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(error) = std::fs::create_dir_all(&layer) {
        return Configure::Failed(format!("cannot create {}: {error}", layer.display()));
    }
    let mut command = Command::new(system);
    if *system == "cmake" {
        command.arg("-S").arg(root).arg("-B").arg(&dir).args([
            "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON",
            "-DCMAKE_C_COMPILER=clang",
            "-DCMAKE_CXX_COMPILER=clang++",
        ]);
        if have_ninja() {
            command.args(["-G", "Ninja"]);
        }
    } else {
        command
            .arg("setup")
            .arg(&dir)
            .arg(root)
            .env("CC", "clang")
            .env("CXX", "clang++");
    }
    command.current_dir(&layer);
    let outcome = match run_captured(&mut command, None, budget) {
        Err(error) => Err(format!("cannot run {system}: {error}")),
        Ok(run) if run.success.is_none() => Err(format!(
            "{system} ran out of time ({} s) configuring the project",
            budget.as_secs()
        )),
        Ok(run) if run.success == Some(true) => Ok(()),
        Ok(run) => Err(format!(
            "{system} could not configure the project: {}",
            first_error(&run.stderr)
                .or_else(|| first_error(&run.stdout))
                .unwrap_or_else(|| "no error message".to_string())
        )),
    };
    let database = dir.join("compile_commands.json");
    let finished = outcome.and_then(|()| {
        if !database.is_file() {
            return Err(format!(
                "{system} configured the project but wrote no compile_commands.json"
            ));
        }
        std::fs::write(dir.join(CONFIGURED), "")
            .map_err(|error| format!("cannot write {}: {error}", dir.display()))
    });
    match finished {
        Ok(()) => {
            let _ = std::fs::remove_file(&failed_before);
            Configure::Configured(database)
        }
        Err(why) => {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::write(&failed_before, format!("{stamp}\n{why}"));
            Configure::Failed(why)
        }
    }
}

/// The first error a tool reports: the line that says error, with the
/// indented lines right below it that CMake puts the message on
/// (`CMake Error at …:159 (message):` / `  Could not find toolchain file: …`).
fn first_error(output: &str) -> Option<String> {
    let mut lines = output.lines();
    let first = lines
        .by_ref()
        .find(|line| line.to_ascii_lowercase().contains("error"))?;
    let mut message = first.trim().to_string();
    for line in lines
        .take_while(|line| line.is_empty() || line.starts_with(' '))
        .take(4)
    {
        if !line.trim().is_empty() {
            message.push(' ');
            message.push_str(line.trim());
        }
    }
    Some(message)
}

fn have_ninja() -> bool {
    run_captured(
        Command::new("ninja").arg("--version"),
        None,
        Duration::from_secs(30),
    )
    .is_ok_and(|run| run.success == Some(true))
}

#[cfg(test)]
mod tests {
    use super::first_error;

    #[test]
    fn a_cmake_error_keeps_the_message_below_its_line() {
        let output = "-- The C compiler identification is Clang\nCMake Error at /usr/share/cmake/Modules/CMakeDetermineSystem.cmake:159 (message):\n  Could not find toolchain file:\n\n   \"cmake/linux/toolchain-x86_64.cmake\"\nCall Stack (most recent call first):\n  CMakeLists.txt:18 (project)\n";
        assert_eq!(
            first_error(output).unwrap(),
            "CMake Error at /usr/share/cmake/Modules/CMakeDetermineSystem.cmake:159 (message): \
             Could not find toolchain file: \"cmake/linux/toolchain-x86_64.cmake\""
        );
        assert_eq!(
            first_error("meson.build:3:0: ERROR: Dependency \"gtk\" not found\n").unwrap(),
            "meson.build:3:0: ERROR: Dependency \"gtk\" not found"
        );
        assert_eq!(first_error("all fine\n"), None);
    }
}
