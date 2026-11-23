//! A C or C++ file's compile command (its `compile_commands.json` entry)
//! and the file's LLVM IR, compiled by clang with those flags.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use regex::Regex;
use serde::Deserialize;

use super::{CLANG_BUDGET, LlvmError, run_captured, within};
use crate::utils::lexical_resolve;

/// How a file is compiled: the compiler's argv (no launcher) run in
/// `directory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileCommand {
    pub directory: PathBuf,
    pub argv: Vec<String>,
}

/// Programs a build puts in front of the compiler (Meson writes `sccache
/// c++ …` into the database, CMake's `*_COMPILER_LAUNCHER` the same): the
/// compiler is the word after them.
const LAUNCHERS: &[&str] = &["ccache", "sccache", "distcc", "icecc", "buildcache"];

/// Flags followed by a value that only name outputs.
const DROP_WITH_VALUE: &[&str] = &["-o", "-MF", "-MT", "-MQ"];

/// Flags that make outputs, warnings, optimization or instrumentation: none
/// changes the source's control flow, and `-O0 -g` must stay in charge.
static DROP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(-c|-MD|-MMD|-MP|-O\S*|-g\S*|-W\S*|-pedantic\S*|-flto\S*|-fsanitize\S*|-fprofile\S*)$",
    )
    .expect("valid regex")
});

/// A flag clang does not know (a GCC-built project's code-generation flags).
static REJECTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:unknown argument:|unsupported option) '([^']+)'").expect("valid regex")
});

/// How long generating a Linux tree's database may take.
const KERNEL_DATABASE_BUDGET: Duration = Duration::from_secs(600);

/// The compile command of `file` (absolute, symlinks resolved) from the
/// nearest `compile_commands.json`: in the file's directory or an
/// ancestor, or in a `build*/` directory there.
pub fn compile_command(file: &Path) -> Option<CompileCommand> {
    compile_command_by(file, None)
}

/// [`compile_command`], with no database generation past `deadline`.
pub(super) fn compile_command_by(
    file: &Path,
    deadline: Option<std::time::Instant>,
) -> Option<CompileCommand> {
    kernel_database(file, deadline);
    for directory in file.ancestors().skip(1) {
        let mut databases = vec![directory.join("compile_commands.json")];
        databases.extend(build_databases(directory));
        for path in databases {
            if !path.is_file() {
                continue;
            }
            if let Some(found) = database(&path).get(file) {
                return Some(found.clone());
            }
        }
    }
    None
}

/// `build*/compile_commands.json` under `directory`, in path order.
fn build_databases(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("build"))
        .map(|entry| entry.path().join("compile_commands.json"))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found
}

/// A built Linux tree has no `compile_commands.json` until `make
/// compile_commands.json`; write it from the build's `.cmd` files (about a
/// second; git-ignored) so a built file compiles with its real flags.
fn kernel_database(file: &Path, deadline: Option<std::time::Instant>) {
    for directory in file.ancestors().skip(1) {
        let script = directory.join("scripts/clang-tools/gen_compile_commands.py");
        if !script.is_file() || !directory.join("Kbuild").is_file() {
            continue;
        }
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        let built = file.with_file_name(format!(".{stem}.o.cmd")).is_file();
        if built && !directory.join("compile_commands.json").exists() {
            let mut generate = Command::new("python3");
            generate
                .arg(&script)
                .current_dir(directory)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ =
                crate::utils::run_bounded(&mut generate, within(KERNEL_DATABASE_BUDGET, deadline));
        }
        return;
    }
}

#[derive(Deserialize)]
struct Entry {
    directory: String,
    file: String,
    #[serde(default)]
    arguments: Vec<String>,
    #[serde(default)]
    command: Option<String>,
}

type Database = Arc<HashMap<PathBuf, CompileCommand>>;

/// The database at `path` by resolved file path, read again when it changes.
fn database(path: &Path) -> Database {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Option<SystemTime>, Database)>>> =
        LazyLock::new(Mutex::default);
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok();
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((stamp, commands)) = cache.get(path)
        && *stamp == modified
    {
        return Arc::clone(commands);
    }
    let commands = Arc::new(read_database(path));
    cache.insert(path.to_path_buf(), (modified, Arc::clone(&commands)));
    commands
}

fn read_database(path: &Path) -> HashMap<PathBuf, CompileCommand> {
    let entries: Vec<Entry> = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut commands = HashMap::new();
    for entry in entries {
        let argv = if entry.arguments.is_empty() {
            entry
                .command
                .as_deref()
                .and_then(shlex::split)
                .unwrap_or_default()
        } else {
            entry.arguments
        };
        let argv = without_launcher(argv);
        if argv.is_empty() {
            continue;
        }
        let directory = PathBuf::from(&entry.directory);
        commands.insert(
            resolve(&directory, &entry.file),
            CompileCommand { directory, argv },
        );
    }
    commands
}

/// `argv` from the compiler on: the launchers in front of it dropped.
fn without_launcher(mut argv: Vec<String>) -> Vec<String> {
    let launchers = argv
        .iter()
        .take_while(|word| {
            let name = Path::new(word.as_str())
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            LAUNCHERS.contains(&name.as_ref())
        })
        .count();
    // A launcher alone is the compiler's name (nothing follows it).
    if launchers < argv.len() {
        argv.drain(..launchers);
    }
    argv
}

/// `rel` against `base`, symlinks resolved when the path exists.
pub(super) fn resolve(base: &Path, rel: &str) -> PathBuf {
    std::fs::canonicalize(base.join(rel)).unwrap_or_else(|_| lexical_resolve(base, rel))
}

/// The compile flags clang gets: the command's own, without the compiler,
/// the source file, outputs, warnings, optimization and instrumentation.
fn shaped_args(file: &Path, command: &CompileCommand) -> Vec<String> {
    let name = file.file_name();
    let mut args = Vec::new();
    let mut words = command.argv.iter().skip(1);
    while let Some(arg) = words.next() {
        if DROP_WITH_VALUE.contains(&arg.as_str()) {
            words.next();
            continue;
        }
        let is_source =
            Path::new(arg).file_name() == name && resolve(&command.directory, arg) == file;
        if DROP.is_match(arg) || is_source {
            continue;
        }
        args.push(arg.clone());
    }
    args
}

/// Attempts at compiling: each one after the first drops the flags clang
/// rejected.
const ATTEMPTS: usize = 3;

/// The textual LLVM IR of `file` at `-O0` with debug locations and value
/// names. A GCC-built project (the kernel) passes code-generation flags
/// clang does not know; none changes the control flow, so the flags clang
/// names are dropped and the file compiled again.
pub(super) fn emit_ir(
    file: &Path,
    command: &CompileCommand,
    deadline: Option<std::time::Instant>,
) -> Result<String, LlvmError> {
    let compiler = Path::new(&command.argv[0])
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let extension = file.extension().unwrap_or_default().to_string_lossy();
    let cpp = crate::flow::is_cpp(&extension) || compiler.contains("++");
    let mut args = shaped_args(file, command);
    let mut stderr = String::new();
    for _ in 0..ATTEMPTS {
        let mut clang = Command::new(if cpp { "clang++" } else { "clang" });
        clang
            .args(&args)
            .args([
                "-w",
                "-Qunused-arguments",
                "-fno-color-diagnostics",
                "-O0",
                "-g",
                "-fno-discard-value-names",
                "-S",
                "-emit-llvm",
                "-o",
                "-",
            ])
            .arg(file)
            .current_dir(&command.directory);
        let budget = within(CLANG_BUDGET, deadline);
        let run = run_captured(&mut clang, None, budget)
            .map_err(|error| LlvmError::Tool(format!("cannot run clang: {error}")))?;
        match run.success {
            Some(true) => return Ok(run.stdout),
            None => {
                return Err(LlvmError::Tool(format!(
                    "clang ran out of time ({} s) compiling the file to LLVM IR",
                    budget.as_secs()
                )));
            }
            Some(false) => {}
        }
        let rejected: HashSet<&str> = REJECTED
            .captures_iter(&run.stderr)
            .filter_map(|caps| caps.get(1).map(|m| m.as_str()))
            .collect();
        if rejected.is_empty() {
            stderr = run.stderr;
            break;
        }
        args.retain(|arg| !rejected.contains(arg.as_str()));
        stderr = run.stderr;
    }
    let first = stderr
        .lines()
        .find(|line| line.contains("error"))
        .map(str::trim)
        .map(str::to_string)
        .unwrap_or_else(|| stderr.trim().chars().take(200).collect());
    Err(LlvmError::Compile(format!(
        "clang could not compile the file to LLVM IR: {first}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn a_launcher_in_front_of_the_compiler_is_dropped() {
        assert_eq!(
            without_launcher(words("sccache c++ -c a.cpp")),
            words("c++ -c a.cpp")
        );
        assert_eq!(
            without_launcher(words("/usr/bin/ccache /usr/bin/gcc -c a.c")),
            words("/usr/bin/gcc -c a.c")
        );
        assert_eq!(without_launcher(words("cc -c a.c")), words("cc -c a.c"));
    }

    #[test]
    fn shaped_args_keep_only_what_changes_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.c");
        std::fs::write(&file, "int f(void) { return 0; }\n").unwrap();
        let file = std::fs::canonicalize(&file).unwrap();
        let command = CompileCommand {
            directory: file.parent().unwrap().to_path_buf(),
            argv: words("cc -DX=1 -Iinc -O2 -g3 -Wall -MD -MF a.d -o a.o -c a.c -std=c11"),
        };
        assert_eq!(shaped_args(&file, &command), words("-DX=1 -Iinc -std=c11"));
    }
}
